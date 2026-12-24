use super::veil::WORN;
use super::*;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes, SetThreadPriority, THREAD_PRIORITY_HIGHEST};

const LEFT: RECT = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
const RIGHT: RECT = RECT { left: 1920, top: 0, right: 3840, bottom: 1080 };

fn plain(hwnd: isize, at: RECT) -> Row {
    Row { hwnd, seen: true, at, ..Default::default() }
}

fn inside(m: RECT) -> RECT {
    RECT { left: m.left + 100, top: 100, right: m.right - 100, bottom: 900 }
}

#[test]
fn dimming_goes_under_the_whole_program() {
    let desktop = Row { desktop: true, full: true, ..plain(90, LEFT) };
    let bar = Row { topmost: true, ..plain(1, LEFT) };
    let dialog = Row { owner: 11, ..plain(10, inside(LEFT)) };
    let rows = [bar, dialog, plain(11, inside(LEFT)), plain(20, inside(LEFT)), desktop];
    // Диалог активен: светлыми остаются и он, и окно, из которого его открыли.
    assert_eq!(berth(&rows, 10), Some(Berth::Under(11)));
    assert_eq!(berth(&rows, 11), Some(Berth::Under(11)));
    assert_eq!(berth(&rows, 20), Some(Berth::Under(20)));
    // Под закреплённым окном могут лежать панель задач и док: их затемнять нельзя.
    assert_eq!(berth(&rows, 1), Some(Berth::Top));
    // Спрятанный владелец (так устроены программы на Delphi) не в счёт.
    let hidden = Row { hwnd: 11, ..Default::default() };
    assert_eq!(berth(&[dialog, plain(20, inside(LEFT)), hidden], 10), Some(Berth::Under(10)));
    assert_eq!((berth(&rows, 77), berth(&[hidden], 11)), (None, None));
    // Окно, владелец которого — рабочий стол, само по себе.
    let rows = [Row { owner: 90, ..plain(12, inside(LEFT)) }, desktop];
    assert_eq!(berth(&rows, 12), Some(Berth::Under(12)));
    // Окна, владеющие друг другом по кругу, нас не повесят.
    let ring = [Row { owner: 2, ..plain(1, LEFT) }, Row { owner: 1, ..plain(2, LEFT) }];
    assert!(berth(&ring, 1).is_some());
}

#[test]
fn a_misplaced_layer_is_noticed() {
    let hidden = |hwnd| Row { hwnd, ..Default::default() };
    let on = |rows: &[Row], ours: &[isize]| settled(rows.iter().copied(), ours);
    assert!(on(&[hidden(5), plain(100, LEFT), plain(20, LEFT)], &[100]));
    // Чужое окно втиснулось между активным и слоем, или слоя ниже нет вовсе.
    assert!(!on(&[plain(20, LEFT), plain(100, LEFT)], &[100]));
    assert!(!on(&[plain(20, LEFT)], &[100]) && !on(&[], &[100]));
    // Активное закреплено: ниже него ещё панель задач, она светлая.
    assert!(on(&[Row { topmost: true, ..plain(1, LEFT) }, plain(100, LEFT)], &[100]));
    // Мониторов два: на месте должны быть оба слоя.
    assert!(on(&[plain(101, LEFT), hidden(7), plain(100, RIGHT), plain(20, LEFT)], &[100, 101]));
    assert!(!on(&[plain(100, LEFT), plain(20, LEFT), plain(101, RIGHT)], &[100, 101]));
}

#[test]
fn a_film_on_the_other_monitor_is_left_alone() {
    let desktop = Row { desktop: true, full: true, ..plain(90, LEFT) };
    let movie = Row { full: true, ..plain(30, RIGHT) };
    let rows = [plain(10, inside(LEFT)), movie, plain(20, inside(RIGHT)), desktop];
    assert!(film(&rows, 10, RIGHT) && !film(&rows, 10, LEFT));
    // Работают на том же мониторе, поверх фильма: затемняется всё, как обычно.
    let rows = [plain(10, inside(RIGHT)), movie, desktop];
    assert!(!film(&rows, 10, RIGHT));
    assert!(!film(&[Row { topmost: true, ..rows[0] }, movie, desktop], 10, RIGHT));
    // Фильм закрыт обычным окном.
    assert!(!film(&[plain(10, inside(LEFT)), plain(20, inside(RIGHT)), movie], 10, RIGHT));
    // Развёрнутое на соседнем мониторе окно заходит сюда невидимым краем, это не считается.
    let zoomed = plain(40, RECT { left: -8, top: -8, right: 1928, bottom: 1040 });
    assert!(film(&[zoomed, movie], 40, RIGHT));
    // Рабочий стол тоже размером с экран.
    assert!(!film(&[plain(10, inside(RIGHT)), desktop], 10, LEFT));
}

#[test]
fn darkness_stays_even_while_layers_change() {
    for level in [0.0, 0.2, 0.5, 0.8] {
        for i in 0..=20 {
            let (new, old) = split(level, i as f32 / 20.0);
            assert!((0.0..=0.8).contains(&new) && (-1e-6..=0.8 + 1e-6).contains(&old), "{level} {new} {old}");
            assert!(((1.0 - new) * (1.0 - old) - (1.0 - level)).abs() < 1e-5, "{level} {new} {old}");
        }
        assert_eq!(split(level, 0.0).0, 0.0);
        assert!(split(level, 1.0).1.abs() < 1e-6);
    }
}

// ----- Настоящие окна: чужой процесс, всё за краем экрана.

const NAMES: [&str; 9] = ["one", "two", "three", "dialog", "stubborn", "opengl", "layered", "bare", "pinned"];
static COLOUR: AtomicU32 = AtomicU32::new(0x0060_4030);

unsafe extern "system" fn target_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => {
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            let brush = CreateSolidBrush(COLORREF(COLOUR.load(Relaxed)));
            FillRect(HDC(w.0 as *mut _), &r, brush);
            let _ = DeleteObject(brush);
            return LRESULT(1);
        }
        // Так поступает WPF: чужая прозрачность ему не нужна.
        WM_STYLECHANGING if class(hwnd) == "QuintexStubborn" && w.0 as i32 == GWL_EXSTYLE.0 => {
            (*(l.0 as *mut STYLESTRUCT)).styleNew &= !WS_EX_LAYERED.0;
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, w, l)
}

fn class(hwnd: HWND) -> String {
    crate::stage::class_of(hwnd)
}

/// Чужая программа для проверок ниже: девять разных окон за краем экрана, команды приходят строками.
#[test]
#[ignore]
fn target_windows() {
    if std::env::var_os("QUINTEX_TARGET").is_none() {
        return;
    }
    unsafe {
        let instance = GetModuleHandleW(None).unwrap();
        for (name, style) in [(w!("QuintexTarget"), WNDCLASS_STYLES(0)), (w!("QuintexStubborn"), WNDCLASS_STYLES(0)), (w!("QuintexGl"), CS_OWNDC)] {
            let class = WNDCLASSW { style, lpfnWndProc: Some(target_proc), hInstance: instance.into(), lpszClassName: name, ..Default::default() };
            RegisterClassW(&class);
        }
        let mut all: Vec<HWND> = Vec::new();
        for (i, name) in NAMES.into_iter().enumerate() {
            let class = match name {
                "stubborn" => w!("QuintexStubborn"),
                "opengl" => w!("QuintexGl"),
                _ => w!("QuintexTarget"),
            };
            let ex = WS_EX_APPWINDOW
                | WS_EX_NOACTIVATE
                | match name {
                    "layered" => WS_EX_LAYERED,
                    "bare" => WS_EX_NOREDIRECTIONBITMAP,
                    "pinned" => WS_EX_TOPMOST,
                    _ => WINDOW_EX_STYLE(0),
                };
            let owner = if name == "dialog" { all[0] } else { HWND::default() };
            let (x, y) = (-4600 + 60 * i as i32, 60 + 40 * i as i32);
            let h = CreateWindowExW(ex, class, w!(""), WS_OVERLAPPEDWINDOW, x, y, 700, 440, owner, None, instance, None).unwrap();
            if name == "layered" {
                SetLayeredWindowAttributes(h, COLORREF(0), 200, LWA_ALPHA).unwrap();
            }
            SetPropW(h, w!("QuintexShadeTest"), HANDLE(1 as *mut _)).unwrap();
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            all.push(h);
        }
        let ids: Vec<String> = all.iter().map(|h| (h.0 as isize).to_string()).collect();
        println!("\nhwnd={}", ids.join(" "));
        let (send, commands) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(std::io::Result::ok) {
                let _ = send.send(line);
            }
            std::process::exit(0);
        });
        let mut msg = MSG::default();
        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            let Ok(line) = commands.recv_timeout(Duration::from_millis(2)) else { continue };
            let (what, n) = line.split_once(' ').unwrap();
            let n: u32 = n.parse().unwrap();
            match what {
                "colour" => {
                    COLOUR.store(n, Relaxed);
                    for h in &all {
                        let _ = RedrawWindow(*h, None, None, RDW_INVALIDATE | RDW_ERASE | RDW_UPDATENOW);
                    }
                }
                _ => std::thread::sleep(Duration::from_millis(n as u64)),
            }
            println!("done={line}");
        }
    }
}

/// Quintex, который упадёт: затемняет и делает прозрачными окна из QUINTEX_HOST, первое из них активно.
#[test]
#[ignore]
fn host() {
    let Ok(front) = std::env::var("QUINTEX_HOST") else { return };
    let mut s = Shade::new();
    s.set(0.5, 0.3, &Motion::default());
    s.active(Some(window(front.parse().unwrap())));
    settle(&mut s);
    println!("\nready=1");
    loop {
        s.frame(0.013);
        std::thread::sleep(Duration::from_millis(100));
    }
}

struct Other(Child, std::io::Lines<BufReader<std::process::ChildStdout>>);

impl Other {
    fn new(test: &str, key: &str, value: &str) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", &format!("shade::tests::{test}"), "--nocapture"])
            .env(key, value)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Self(child, lines)
    }

    fn hear(&mut self, what: &str) -> String {
        self.1.by_ref().map_while(std::io::Result::ok).find_map(|l| l.strip_prefix(what).map(String::from)).unwrap()
    }

    fn say(&mut self, what: &str) {
        writeln!(self.0.stdin.as_mut().unwrap(), "{what}").unwrap();
    }
}

impl Drop for Other {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Targets {
    program: Other,
    all: Vec<isize>,
    /// Стили, с которыми окна родились.
    born: Vec<u32>,
}

impl Targets {
    fn new() -> Self {
        let mut program = Other::new("target_windows", "QUINTEX_TARGET", "1");
        let all: Vec<isize> = program.hear("hwnd=").split(' ').map(|n| n.parse().unwrap()).collect();
        let born = all.iter().map(|h| style(*h)).collect();
        Self { program, all, born }
    }

    fn of(&self, name: &str) -> isize {
        self.all[NAMES.iter().position(|n| *n == name).unwrap()]
    }

    /// Окна, у которых стиль сейчас не тот, с каким они родились.
    fn altered(&self) -> Vec<&'static str> {
        (0..NAMES.len()).filter(|i| style(self.all[*i]) != self.born[*i]).map(|i| NAMES[i]).collect()
    }

    fn marked(&self) -> Vec<&'static str> {
        (0..NAMES.len()).filter(|i| !unsafe { GetPropW(window(self.all[*i]), WORN) }.is_invalid()).map(|i| NAMES[i]).collect()
    }

    /// Все окна рисуют этим цветом, и он в них виден.
    fn paint(&mut self, colour: u32) {
        self.program.say(&format!("colour {colour}"));
        self.program.hear("done=");
        for name in ["one", "two", "three", "dialog"] {
            // Нарисованное доходит до DWM со следующим кадром.
            let (h, started) = (self.of(name), Instant::now());
            while seen(h) != colour && started.elapsed() < Duration::from_secs(1) {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(seen(h), colour, "{name}");
        }
    }
}

fn style(hwnd: isize) -> u32 {
    unsafe { GetWindowLongW(window(hwnd), GWL_EXSTYLE) as u32 }
}

/// Цвет середины окна таким, каким его хранит Windows.
fn seen(hwnd: isize) -> u32 {
    unsafe {
        let screen = GetDC(None);
        let (dc, bitmap) = (CreateCompatibleDC(screen), CreateCompatibleBitmap(screen, 700, 440));
        let was = SelectObject(dc, bitmap);
        // 2 — PW_RENDERFULLCONTENT: картинка из DWM, программа её для нас не рисует.
        assert!(PrintWindow(window(hwnd), dc, PRINT_WINDOW_FLAGS(2)).as_bool());
        let colour = GetPixel(dc, 350, 220).0;
        SelectObject(dc, was);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        colour
    }
}

fn alpha(hwnd: HWND) -> u8 {
    let mut a = 0;
    unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut a), None) }.map_or(255, |_| a)
}

fn pump() {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

/// Крутит кадры, пока всё не встанет. Возвращает их число и самый долгий.
fn settle(s: &mut Shade) -> (u32, Duration) {
    let (started, mut frames, mut worst) = (Instant::now(), 0, Duration::ZERO);
    loop {
        pump();
        let t = Instant::now();
        let busy = s.frame(0.0133);
        worst = worst.max(t.elapsed());
        frames += 1;
        if !busy {
            return (frames, worst);
        }
        assert!(started.elapsed() < Duration::from_secs(5), "никак не успокоится");
        std::thread::sleep(Duration::from_millis(8));
    }
}

/// Первые `count` видимых и не закреплённых окон под этим.
fn beneath(hwnd: isize, count: usize) -> Vec<isize> {
    let next = |h: &HWND| unsafe { GetWindow(*h, GW_HWNDNEXT) }.ok();
    std::iter::successors(next(&window(hwnd)), next)
        .filter(|h| unsafe { IsWindowVisible(*h).as_bool() && !cloaked(*h) && GetWindowLongW(*h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0 })
        .take(count)
        .map(|h| h.0 as isize)
        .collect()
}

fn above(low: isize, high: isize) -> bool {
    let next = |h: &HWND| unsafe { GetWindow(*h, GW_HWNDNEXT) }.ok();
    std::iter::successors(next(&window(high)), next).any(|h| h.0 as isize == low)
}

/// Ставит окно под другое, а без него — выше всех обычных: туда же попадает окно, которое сделали активным.
fn stack(hwnd: isize, after: Option<isize>) {
    let go = |after| unsafe { SetWindowPos(window(hwnd), after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }.unwrap();
    match after {
        Some(h) => go(window(h)),
        None => [HWND_TOPMOST, HWND_NOTOPMOST].map(go).into_iter().collect(),
    }
    // Дочерняя программа должна успеть это заметить.
    std::thread::sleep(Duration::from_millis(30));
}

/// Весь путь на окнах чужой программы. Они за краем экрана, и слои затемнения вместе с ними.
/// cargo test --profile fast --offline darkens_and_fades_off_screen -- --ignored --nocapture
#[test]
#[ignore]
fn darkens_and_fades_off_screen() {
    let mut t = Targets::new();
    let motion = Motion::default();
    let (one, two, three, dialog, pinned) = (t.of("one"), t.of("two"), t.of("three"), t.of("dialog"), t.of("pinned"));
    t.paint(0x0011_2233);
    for h in [three, two, one] {
        stack(h, None);
    }
    let mut s = Shade::new();
    s.set(0.5, 0.3, &motion);
    s.active(Some(window(one)));
    let (frames, worst) = settle(&mut s);
    println!("включение: кадров {frames}, самый долгий {worst:.1?}");
    let layers = |s: &Shade| s.panes.iter().map(|p| p.new.hwnd.0 as isize).collect::<Vec<_>>();
    let alphas = |s: &Shade| s.panes.iter().map(|p| (alpha(p.new.hwnd), alpha(p.old.hwnd))).collect::<Vec<_>>();
    let all = t.all.clone();
    // Оба слоя лежат сразу под окном.
    let right_under = |s: &Shade, h: isize| {
        let (mut ours, mut below) = (layers(s), beneath(h, 2));
        (ours.sort(), below.sort());
        if ours != below {
            let name = |h: isize| all.iter().position(|x| *x == h).map_or_else(|| class(window(h)), |i| NAMES[i].to_string());
            println!("под окном {} лежат {:?}, сидит {}", name(h), beneath(h, 7).into_iter().map(name).collect::<Vec<_>>(), s.sits());
        }
        ours == below
    };
    let hidden = |s: &Shade| s.panes.iter().all(|p| [&p.new, &p.old].iter().all(|l| !unsafe { IsWindowVisible(l.hwnd) }.as_bool()));

    // Слой: сразу под активным, за краем экрана, не ловит мышь и не закреплён.
    assert!(right_under(&s, one) && above(one, dialog));
    assert_eq!(alphas(&s), [(128, 0), (128, 0)]);
    for l in s.panes.iter().flat_map(|p| [&p.new, &p.old]) {
        let mut r = RECT::default();
        unsafe { GetWindowRect(l.hwnd, &mut r) }.unwrap();
        assert!(r.left >= -5000 && r.right <= -3080 && r.right - r.left == 960, "{r:?}");
        let ex = style(l.hwnd.0 as isize);
        assert!(ex & WS_EX_TRANSPARENT.0 != 0 && ex & WS_EX_NOACTIVATE.0 != 0 && ex & WS_EX_TOPMOST.0 == 0);
    }
    assert!(s.panes.iter().all(|p| !unsafe { IsWindowVisible(p.old.hwnd) }.as_bool()));
    // Под этой точкой слой, а под ним чужое окно: мышь достаётся ему.
    let hit = unsafe { WindowFromPoint(POINT { x: -4150, y: 720 }) };
    assert!(!hit.is_invalid() && class(hit) != "QuintexShade", "{}", class(hit));
    assert_ne!(class(unsafe { GetForegroundWindow() }), "QuintexShade");

    // Прозрачны только обычные окна другой группы; у остальных стиль нетронут.
    assert_eq!(t.altered(), ["two", "three"]);
    assert_eq!(t.marked(), ["two", "three"]);
    assert_eq!((alpha(window(two)), alpha(window(three)), alpha(window(t.of("layered")))), (179, 179, 200));
    assert_eq!(seen(two), 0x0011_2233);
    t.paint(0x0033_7711);

    // Активным становится другое: пока слои меняются, фон не светлеет.
    stack(two, None);
    s.active(Some(window(two)));
    let even = |s: &Shade| {
        for (a, b) in alphas(s) {
            let (a, b) = (a as f32 / 255.0, b as f32 / 255.0);
            assert!(((1.0 - a) * (1.0 - b) - 0.5).abs() < 0.01, "{a} {b}");
        }
    };
    s.frame(0.0133);
    even(&s);
    assert!(alphas(&s).iter().all(|a| a.0 > 0 && a.0 < 50), "{:?}", alphas(&s));
    // Прежний слой ниже покинутого окна: оно темнеет не сразу.
    assert!(right_under(&s, two) && above(s.panes[0].old.hwnd.0 as isize, one));
    let (frames, worst) = settle(&mut s);
    println!("смена окна: кадров {frames}, самый долгий {worst:.1?}");
    assert!(right_under(&s, two) && s.panes.iter().all(|p| !unsafe { IsWindowVisible(p.old.hwnd) }.as_bool()));
    assert_eq!(t.altered(), ["one", "three", "dialog"]);
    assert_eq!(seen(two), 0x0033_7711, "вид окна не пережил возвращения стиля");
    t.paint(0x0022_1166);

    // Передумали на полпути, и не раз.
    for h in [one, two, three, two] {
        stack(h, None);
        s.active(Some(window(h)));
        // Окно встаёт наверх не мгновенно и может обогнать слой: тогда его догоняет следующий кадр.
        let mut right = false;
        for _ in 0..3 {
            s.frame(0.0133);
            even(&s);
            right = right_under(&s, h);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(right);
    }
    settle(&mut s);
    assert_eq!(alphas(&s), [(128, 0), (128, 0)]);
    assert_eq!(t.altered(), ["one", "three", "dialog"]);

    // Чужое окно втиснулось между активным и слоем.
    stack(three, Some(two));
    assert_eq!(beneath(two, 1), [three]);
    s.changed(window(two));
    settle(&mut s);
    assert!(right_under(&s, two));

    // Активно закреплённое окно: слой выше всех обычных, но ниже всех закреплённых.
    s.active(Some(window(pinned)));
    settle(&mut s);
    assert!(right_under(&s, pinned) && layers(&s).iter().all(|l| style(*l) & WS_EX_TOPMOST.0 == 0));
    let bar = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.unwrap().0 as isize;
    if style(bar) & WS_EX_TOPMOST.0 != 0 {
        assert!(layers(&s).iter().all(|l| above(*l, bar)), "затемнение поверх панели задач");
    }

    // Рабочий стол: затемнение тает, окна остаются как были.
    s.active(None);
    settle(&mut s);
    assert!(hidden(&s));
    assert_eq!(t.altered(), ["one", "two", "three", "dialog"]);
    s.active(Some(window(pinned)));
    settle(&mut s);
    assert!(!hidden(&s));

    // Выключили: ничего нашего не осталось.
    s.set(0.0, 0.0, &motion);
    settle(&mut s);
    assert!(s.panes.is_empty() && t.altered().is_empty() && t.marked().is_empty());
    t.paint(0x0055_4433);

    // Без анимаций всё встаёт сразу, а выход из программы сразу всё снимает.
    s.set(0.4, 0.5, &Motion { on: false, ..motion });
    let (frames, _) = settle(&mut s);
    println!("без анимаций: кадров {frames}, из них ждали чужую программу");
    assert_eq!((alphas(&s), alpha(window(one))), (vec![(102, 0), (102, 0)], 128));
    let started = Instant::now();
    drop(s);
    println!("выход: {:.1?}", started.elapsed());
    assert!(t.altered().is_empty() && t.marked().is_empty());
    t.paint(0x0012_3456);
}

/// Программа с прозрачностью упала: окна находит и чинит другой процесс.
/// cargo test --profile fast --offline a_crash_leaves_no_trace -- --ignored --nocapture
#[test]
#[ignore]
fn a_crash_leaves_no_trace() {
    let mut t = Targets::new();
    t.paint(0x0011_2233);
    let mut host = Other::new("host", "QUINTEX_HOST", &t.of("one").to_string());
    host.hear("ready=");
    assert_eq!(t.altered(), ["two", "three"]);
    let layers = || rows().iter().filter(|r| class(window(r.hwnd)) == "QuintexShade").count();
    assert!(layers() > 0);
    drop(host);
    assert_eq!((t.altered().len(), t.marked().len(), layers()), (2, 2, 0));
    let started = Instant::now();
    recover();
    println!("починка: {:.1?}", started.elapsed());
    assert!(t.altered().is_empty() && t.marked().is_empty());
    assert_eq!(seen(t.of("two")), 0x0011_2233);
    t.paint(0x0066_5544);
}

/// Зависшая программа не задерживает ни кадры, ни выход, а стиль получает назад, когда оживёт.
/// cargo test --profile fast --offline a_hung_program_does_not_hold_us -- --ignored --nocapture
#[test]
#[ignore]
fn a_hung_program_does_not_hold_us() {
    let mut t = Targets::new();
    let mut s = Shade::new();
    s.set(0.5, 0.3, &Motion::default());
    s.active(Some(window(t.of("one"))));
    settle(&mut s);
    assert_eq!(t.altered(), ["two", "three"]);
    t.program.say("sleep 2500");
    std::thread::sleep(Duration::from_millis(50));
    s.active(Some(window(t.of("two"))));
    let (frames, worst) = settle(&mut s);
    println!("зависшее окно: кадров {frames}, самый долгий {worst:.1?}");
    assert!(worst < Duration::from_millis(12), "{worst:?}");
    let started = Instant::now();
    s.clear();
    let took = started.elapsed();
    println!("выход при зависшей программе: {took:.1?}");
    assert!(took < Duration::from_secs(1));
    // Стиль ещё наш, но на вид окна уже обычные.
    assert_eq!((alpha(window(t.of("two"))), alpha(window(t.of("three")))), (255, 255));
    t.program.hear("done=");
    std::thread::sleep(Duration::from_millis(1200));
    assert!(t.altered().is_empty() && t.marked().is_empty(), "{:?}", t.altered());
}

fn worked() -> Duration {
    let mut f = [FILETIME::default(); 4];
    let [made, gone, kernel, user] = &mut f;
    unsafe { GetThreadTimes(GetCurrentThread(), made, gone, kernel, user) }.unwrap();
    let ticks = |f: &FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
    Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
}

/// Цена в покое и в работе. Поток effects.rs будит нас дважды в секунду, здесь то же самое.
/// cargo test --profile fast --offline costs_nothing_at_rest -- --ignored --nocapture
#[test]
#[ignore]
fn costs_nothing_at_rest() {
    let t = Targets::new();
    let (one, two) = (window(t.of("one")), window(t.of("two")));
    let mut s = Shade::new();
    let motion = Motion::default();
    s.set(0.5, 0.3, &motion);
    s.active(Some(one));
    settle(&mut s);
    let beat = |s: &mut Shade| {
        s.set(0.5, 0.3, &motion);
        assert!(!s.frame(0.012));
    };
    let started = Instant::now();
    (0..500).for_each(|_| beat(&mut s));
    let each = started.elapsed() / 500;
    let (before, started) = (worked(), Instant::now());
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(500));
        pump();
        beat(&mut s);
    }
    let share = (worked() - before).as_secs_f64() / started.elapsed().as_secs_f64() * 100.0;
    println!("покой: {each:.1?} на проверку, за 10 с занято {share:.3}% одного ядра");
    assert!(each < Duration::from_millis(1), "{each:?}");
    let clock = |work: &mut dyn FnMut()| {
        let started = Instant::now();
        work();
        started.elapsed()
    };
    for h in [two, one, two, one] {
        let list = clock(&mut || drop(rows()));
        let sits = clock(&mut || assert!(s.sits()));
        let all = clock(&mut || s.active(Some(h)));
        println!("смена активного окна: {all:.1?}, из них список окон {list:.1?} и проверка места {sits:.1?}");
        settle(&mut s);
    }
    drop(s);
    // Сколько окна нет на экране: стиль уже есть, а прозрачности ещё нет.
    let (id, mut gaps) = (two.0 as isize, Vec::new());
    let hurry = || unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) }.unwrap();
    hurry();
    for _ in 0..20 {
        let watcher = std::thread::spawn(move || {
            hurry();
            while style(id) & WS_EX_LAYERED.0 == 0 {}
            let started = Instant::now();
            while unsafe { GetLayeredWindowAttributes(window(id), None, None, None) }.is_err() {}
            started.elapsed()
        });
        assert_eq!(unsafe { veil::dress(two) }, veil::Fate::Worn);
        gaps.push(watcher.join().unwrap());
        assert!(unsafe { veil::strip(two) });
    }
    println!("без картинки окно: {:.1?}..{:.1?}", gaps.iter().min().unwrap(), gaps.iter().max().unwrap());
    assert!(gaps.iter().filter(|g| **g > Duration::from_millis(1)).count() < 3, "{gaps:?}");
}

#[test]
fn only_simple_windows_become_see_through() {
    use super::veil::{fits, Build};
    let row = plain(5, inside(LEFT));
    let app = Build { style: WS_OVERLAPPEDWINDOW.0, ex: WS_EX_APPWINDOW.0, ..Default::default() };
    assert!(fits(&row, &app));
    assert!(fits(&row, &Build { class_style: (CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW).0, ..app }));
    let ex = |s: WINDOW_EX_STYLE| Build { ex: app.ex | s.0, ..app };
    for (why, b) in [
        ("своя прозрачность", ex(WS_EX_LAYERED)),
        ("картинку рисует сама", ex(WS_EX_NOREDIRECTIONBITMAP)),
        ("двойная отрисовка", ex(WS_EX_COMPOSITED)),
        ("палитра", ex(WS_EX_TOOLWINDOW)),
        ("без заголовка", Build { style: WS_POPUP.0, ..app }),
        ("OpenGL", Build { class_style: CS_OWNDC.0, ..app }),
        ("общий контекст класса", Build { class_style: CS_CLASSDC.0, ..app }),
        ("слюда", Build { backdrop: true, ..app }),
        ("XAML", Build { island: true, ..app }),
        ("наше", Build { own: true, ..app }),
    ] {
        assert!(!fits(&row, &b), "{why}");
    }
    // Стиль, который добавили мы сами, окну не помеха.
    assert!(fits(&row, &Build { worn: true, ..ex(WS_EX_LAYERED) }));
    for r in [Row { seen: false, ..row }, Row { topmost: true, ..row }, Row { full: true, ..row }, Row { desktop: true, ..row }] {
        assert!(!fits(&r, &app), "{r:?}");
    }
}
