//! Закрытое окно чужой программы не пропадает, а тает, сжимается или падает.
//! Когда приходит известие о закрытии, окна уже нет, поэтому живая копия готова заранее. В покое она ничего не стоит:
//! сцена спрятана, и видеокарте рисовать нечего.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::core::Result;
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::draw::Area;
use crate::flight::smooth;
use crate::motion;
use crate::preset::Shut;
use crate::stage::*;

/// Картинку закрытого окна Windows хранит 183 мс — столько длится её собственная анимация. Дольше копия не проживёт,
/// поэтому замедлить уход нельзя, можно только ускорить.
const TIME: f32 = 0.165;
/// Известие о закрытии может прийти чуть позже, чем мы сами увидим, что окна нет.
const LATE: Duration = Duration::from_millis(300);
/// Какая доля окна может быть закрыта другими, чтобы его ещё стоило провожать.
const HIDDEN: f32 = 0.1;

/// Как окну уходить.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Leave {
    pub style: Shut,
    pub speed: f32,
    pub bounce: f32,
    /// Окно дока: копия уходит под ним.
    pub dock: isize,
}

/// Копия открытого окна. На сцене её нет, она только ждёт.
struct Ready {
    double: Double,
    place: Area,
    seen: Instant,
}

/// Окно, которого уже нет.
struct Ghost {
    hwnd: isize,
    double: Double,
    place: Area,
    leave: Leave,
    since: Instant,
}

/// Насколько видно уходящее окно и где его точки. `t` 0 — стоит на месте, 1 — ушло.
fn leaving(leave: Leave, at: Area, t: f32) -> (f32, impl Fn(f32, f32) -> Point) {
    // Перелёт на обратном пути становится замахом.
    let go = 1.0 - motion::back(1.0 - t, leave.bounce * 0.45);
    let (size, down, tilt) = match leave.style {
        Shut::Shrink => (1.0 - 0.3 * go, 0.0, 0.0),
        Shut::Fall => (1.0, 0.45 * at.h * go, 0.07 * go),
        _ => (1.0 - 0.04 * go, 0.0, 0.0),
    };
    let ((x, y), (sin, cos)) = (at.center(), tilt.sin_cos());
    // Под копией Windows гасит то же окно по-своему. Сначала копия непрозрачна и закрывает его.
    let alpha = 1.0 - smooth((t - 0.2) / 0.8);
    (alpha, move |u, v| {
        let (dx, dy) = ((u - 0.5) * at.w * size, (v - 0.5) * at.h * size);
        (x + dx * cos - dy * sin, y + down + dx * sin + dy * cos)
    })
}

/// Окно заметно закрыто теми, что лежат выше: его копия выскочила бы поверх них.
fn covered(at: Area, above: &[Area]) -> bool {
    let common = |a: &Area| {
        let (w, h) = ((at.x + at.w).min(a.x + a.w) - at.x.max(a.x), (at.y + at.h).min(a.y + a.h) - at.y.max(a.y));
        w.max(0.0) * h.max(0.0)
    };
    above.iter().map(common).sum::<f32>() > at.w * at.h * HIDDEN
}

/// Обычные окна программ, которые сейчас на экране, сверху вниз. `only` — одного процесса; 0 — всех.
unsafe fn open(only: u32) -> Vec<(isize, Area)> {
    unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> BOOL {
        // `list` — указатель на Vec ниже, живёт весь вызов EnumWindows.
        if IsWindowVisible(hwnd).as_bool() {
            (*(list.0 as *mut Vec<HWND>)).push(hwnd);
        }
        TRUE
    }
    let mut all: Vec<HWND> = Vec::new();
    let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut Vec<HWND> as isize));
    let ours = |h: HWND| {
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        // Наши собственные окна исчезают сами.
        if only == 0 { pid != std::process::id() } else { pid == only }
    };
    all.into_iter().filter(|h| ours(*h) && flies(*h) && !cloaked(*h)).filter_map(|h| Some((h.0 as isize, place(h)?))).collect()
}

pub struct Closing {
    only: u32,
    ready: HashMap<isize, Ready>,
    ghosts: Vec<Ghost>,
    /// Окна сменились: осмотреться, не дожидаясь срока.
    due: bool,
}

impl Closing {
    /// `only` — следить за одним процессом; 0 — за всеми.
    pub fn new(only: u32) -> Self {
        Self { only, ready: HashMap::new(), ghosts: Vec::new(), due: true }
    }

    pub fn busy(&self) -> bool {
        !self.ghosts.is_empty()
    }

    pub unsafe fn news(&mut self, event: u32, hwnd: isize, stage: &mut Stage, leave: Option<Leave>) {
        match event {
            EVENT_OBJECT_HIDE | EVENT_OBJECT_DESTROY => {
                let Some(leave) = leave else { return self.forget(hwnd, stage) };
                if let Some(ready) = self.ready.remove(&hwnd) {
                    self.see_off(hwnd, ready, stage, leave);
                }
            }
            // Свёрнутое улетает в значок, а спрятанное оболочкой осталось на другом рабочем столе.
            EVENT_SYSTEM_MINIMIZESTART | EVENT_OBJECT_CLOAKED => self.forget(hwnd, stage),
            EVENT_OBJECT_SHOW => {
                // Программа передумала.
                if let Some(i) = self.ghosts.iter().position(|g| g.hwnd == hwnd) {
                    self.ghosts.remove(i).double.remove(stage);
                }
                self.due = true;
            }
            EVENT_SYSTEM_FOREGROUND | EVENT_SYSTEM_MINIMIZEEND | EVENT_OBJECT_UNCLOAKED => self.due = true,
            _ => {}
        }
    }

    unsafe fn see_off(&mut self, hwnd: isize, ready: Ready, stage: &mut Stage, leave: Leave) {
        let (h, since) = (window(hwnd), Instant::now());
        // Окно, которое только прячут, ещё есть, и место у него можно спросить.
        let now = place(h).unwrap_or(ready.place);
        let place = Area::new(now.x, now.y, ready.place.w, ready.place.h);
        if IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() || cloaked(h) {
            return ready.double.remove(stage);
        }
        let ghost = Ghost { hwnd, double: ready.double, place, leave, since };
        let shown = stage
            .raise(leave.dock)
            .and_then(|_| stage.root.AddVisual(&ghost.double.group, true, None))
            .and_then(|_| ghost.pose(0.0))
            .and_then(|_| stage.device.Commit());
        note(|| format!("{hwnd:x} закрыто: {:?}, показано за {:.1?}, {shown:?}", leave.style, since.elapsed()));
        match shown {
            Ok(()) => self.ghosts.push(ghost),
            Err(_) => ghost.double.remove(stage),
        }
    }

    /// Один кадр всех уходящих окон.
    pub unsafe fn fly(&mut self, stage: &Stage) {
        for g in std::mem::take(&mut self.ghosts) {
            // По часам, а не по кадрам: картинка исчезнет в срок, даже если кадр пропал.
            let t = g.since.elapsed().as_secs_f32() * g.leave.speed.max(1.0) / TIME;
            if t < 1.0 && g.pose(t).is_ok() {
                self.ghosts.push(g);
            } else {
                g.double.remove(stage);
            }
        }
    }

    unsafe fn forget(&mut self, hwnd: isize, stage: &Stage) {
        if let Some(r) = self.ready.remove(&hwnd) {
            r.double.remove(stage);
        }
    }

    /// Держит наготове копии окон, которые видно. `everyone` — пора осмотреть все окна, а не только знакомые.
    pub unsafe fn tend(&mut self, stage: &Stage, leave: Option<Leave>, everyone: bool) {
        if leave.is_none() {
            return self.clear(stage);
        }
        let now = Instant::now();
        let mut lost = Vec::new();
        for (hwnd, r) in &mut self.ready {
            match place(window(*hwnd)).filter(|_| IsWindowVisible(window(*hwnd)).as_bool()) {
                Some(at) if (at.w, at.h) == r.double.size => (r.place, r.seen) = (at, now),
                None if now - r.seen < LATE => {}
                // Сменило размер: ниже сделаем копию заново.
                changed => {
                    self.due |= changed.is_some();
                    lost.push(*hwnd);
                }
            }
        }
        if std::mem::take(&mut self.due) || everyone {
            let mut above = Vec::new();
            for (hwnd, at) in open(self.only) {
                let hidden = covered(at, &above);
                above.push(at);
                if hidden {
                    lost.push(hwnd);
                } else if lost.contains(&hwnd) || !self.ready.contains_key(&hwnd) {
                    self.forget(hwnd, stage);
                    lost.retain(|h| *h != hwnd);
                    if let Ok(double) = Self::prepare(stage, hwnd, at) {
                        self.ready.insert(hwnd, Ready { double, place: at, seen: now });
                    }
                }
            }
        }
        lost.into_iter().for_each(|h| self.forget(h, stage));
    }

    /// Копия, снятая со сцены: пока окно открыто, её не должно быть видно.
    unsafe fn prepare(stage: &Stage, hwnd: isize, at: Area) -> Result<Double> {
        let double = Double::new(stage, window(hwnd), (at.w, at.h), (1, 1))?;
        stage.root.RemoveVisual(&double.group)?;
        stage.device.Commit()?;
        Ok(double)
    }

    pub unsafe fn clear(&mut self, stage: &Stage) {
        self.ready.drain().for_each(|(_, r)| r.double.remove(stage));
        self.ghosts.drain(..).for_each(|g| g.double.remove(stage));
    }
}

impl Ghost {
    unsafe fn pose(&self, t: f32) -> Result<()> {
        let (alpha, at) = leaving(self.leave, self.place, t);
        self.double.pose(alpha, at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flight::Flights;
    use crate::preset::{Drag, Fly, Morph, Motion};
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, ChildStdout, Command, Stdio};
    use windows::core::{w, Interface};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, GetProcessTimes};

    const STYLES: [Shut; 3] = [Shut::Fade, Shut::Shrink, Shut::Fall];

    fn leave(style: Shut, bounce: f32) -> Leave {
        Leave { style, speed: 1.0, bounce, dock: 0 }
    }

    #[test]
    fn a_closed_window_starts_in_place_and_melts_away() {
        let at = Area::new(300.0, 120.0, 1000.0, 640.0);
        for style in STYLES {
            for bounce in [0.0, 1.0] {
                let (alpha, start) = leaving(leave(style, bounce), at, 0.0);
                assert_eq!(alpha, 1.0);
                for (u, v) in [(0.0, 0.0), (1.0, 0.0), (0.4, 1.0)] {
                    let p = start(u, v);
                    assert!((p.0 - 300.0 - 1000.0 * u).abs() < 0.01 && (p.1 - 120.0 - 640.0 * v).abs() < 0.01, "{style:?} {p:?}");
                }
                assert!(leaving(leave(style, bounce), at, 1.0).0 < 0.001, "{style:?}");
                // Ни рывков, ни возвращения из прозрачности.
                for k in 0..50 {
                    let ((a, one), (b, two)) = (leaving(leave(style, bounce), at, k as f32 / 50.0), leaving(leave(style, bounce), at, (k + 1) as f32 / 50.0));
                    let (p, q) = (one(0.0, 0.0), two(0.0, 0.0));
                    assert!(b <= a && (p.0 - q.0).hypot(p.1 - q.1) < 40.0, "{style:?} {k} {a} {b} {p:?} {q:?}");
                }
            }
        }
        let bottom = |style| leaving(leave(style, 0.0), at, 1.0).1(0.5, 1.0).1;
        assert!(bottom(Shut::Fall) > 960.0 && bottom(Shut::Shrink) < 700.0 && bottom(Shut::Fade) < 760.0);
    }

    #[test]
    fn a_window_under_others_is_not_seen_off() {
        let at = Area::new(0.0, 0.0, 100.0, 100.0);
        assert!(!covered(at, &[]) && !covered(at, &[Area::new(100.0, 0.0, 50.0, 50.0), Area::new(95.0, 0.0, 80.0, 100.0)]));
        assert!(covered(at, &[Area::new(-10.0, -10.0, 200.0, 200.0)]) && covered(at, &[Area::new(50.0, 50.0, 100.0, 100.0)]));
    }

    unsafe extern "system" fn target_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        DefWindowProcW(hwnd, msg, w, l)
    }

    /// Зелёное окно, которое рисует видеокарта, как у браузеров: за краем экрана обычное рисование Windows пропускает.
    unsafe fn open_target(instance: HINSTANCE) -> Option<(HWND, IDXGISwapChain1)> {
        let h = CreateWindowExW(WS_EX_APPWINDOW | WS_EX_NOACTIVATE, w!("QuintexLeaving"), w!(""), WS_OVERLAPPEDWINDOW, -4600, 160, 1000, 640, None, None, instance, None).ok()?;
        let (mut device, mut context) = (None, None);
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, None, D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context)).ok()?;
        let device = device?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            ..Default::default()
        };
        let factory: IDXGIFactory2 = CreateDXGIFactory1().ok()?;
        let chain = factory.CreateSwapChainForHwnd(&device.cast::<IDXGIDevice>().ok()?, h, &desc, None, None).ok()?;
        let back: ID3D11Texture2D = chain.GetBuffer(0).ok()?;
        let mut view = None;
        device.CreateRenderTargetView(&back, None, Some(&mut view)).ok()?;
        context?.ClearRenderTargetView(&view?, &[0.0, 1.0, 0.0, 1.0]);
        chain.Present(0, DXGI_PRESENT(0)).ok().ok()?;
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        Some((h, chain))
    }

    /// Чужая программа для проверки ниже: окно за краем экрана, команды приходят строками.
    #[test]
    #[ignore]
    fn target_window() {
        if std::env::var_os("QUINTEX_TARGET").is_none() {
            return;
        }
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            let class = WNDCLASSW { lpfnWndProc: Some(target_proc), hInstance: instance, lpszClassName: w!("QuintexLeaving"), ..Default::default() };
            RegisterClassW(&class);
            let thread = GetCurrentThreadId();
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines().map_while(std::io::Result::ok) {
                    let what = ["open", "close", "hide", "show", "min", "exit"].iter().position(|w| *w == line).unwrap();
                    let _ = PostThreadMessageW(thread, WM_APP, WPARAM(what), LPARAM(0));
                }
                std::process::exit(0);
            });
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            println!("\nready=");
            let mut own = None;
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message != WM_APP || !msg.hwnd.is_invalid() {
                    DispatchMessageW(&msg);
                    continue;
                }
                if msg.wParam.0 == 0 {
                    own = open_target(instance);
                }
                let h = own.as_ref().unwrap().0;
                let _ = match msg.wParam.0 {
                    0 => TRUE,
                    1 => DestroyWindow(h).is_ok().into(),
                    2 => ShowWindow(h, SW_HIDE),
                    3 => ShowWindow(h, SW_SHOWNOACTIVATE),
                    4 => ShowWindow(h, SW_SHOWMINNOACTIVE),
                    _ => std::process::exit(0),
                };
                println!("done={}", h.0 as isize);
            }
        }
    }

    struct Target(Child, std::io::Lines<BufReader<ChildStdout>>);

    impl Target {
        fn new() -> Self {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "closing::tests::target_window", "--nocapture"])
                .env("QUINTEX_TARGET", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut t = Self(child, lines);
            t.hear("ready=");
            t
        }

        fn hear(&mut self, what: &str) -> Option<String> {
            self.1.by_ref().map_while(std::io::Result::ok).find_map(|l| l.strip_prefix(what).map(String::from))
        }

        /// Приказ исполнен; у «exit» ответа не бывает.
        fn say(&mut self, what: &str) -> Instant {
            writeln!(self.0.stdin.as_mut().unwrap(), "{what}").unwrap();
            self.hear("done=");
            Instant::now()
        }
    }

    impl Drop for Target {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Снимает нашу сцену: что на ней на самом деле нарисовано.
    struct Eye {
        stage: HWND,
        dc: HDC,
        bits: *const u32,
    }

    impl Eye {
        unsafe fn new() -> Self {
            unsafe extern "system" fn find(hwnd: HWND, out: LPARAM) -> BOOL {
                let mut pid = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid == std::process::id() && class_of(hwnd) == "QuintexStage" {
                    *(out.0 as *mut HWND) = hwnd;
                }
                TRUE
            }
            let mut stage = HWND::default();
            let _ = EnumWindows(Some(find), LPARAM(&mut stage as *mut HWND as isize));
            assert!(!stage.is_invalid());
            let head = BITMAPINFOHEADER { biSize: 40, biWidth: 1920, biHeight: -1080, biPlanes: 1, biBitCount: 32, ..Default::default() };
            let (dc, mut bits) = (CreateCompatibleDC(None), std::ptr::null_mut());
            let bitmap = CreateDIBSection(dc, &BITMAPINFO { bmiHeader: head, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            SelectObject(dc, bitmap);
            Self { stage, dc, bits: bits.cast() }
        }

        /// Яркость зелёного посреди окна и нижний край картинки; None — сцена спрятана.
        unsafe fn look(&self) -> Option<(u32, i32)> {
            if !IsWindowVisible(self.stage).as_bool() || !PrintWindow(self.stage, self.dc, PRINT_WINDOW_FLAGS(2)).as_bool() {
                return None;
            }
            let _ = GdiFlush();
            let green = |y: i32| *self.bits.add((y * 1920 + 900) as usize) >> 8 & 0xff;
            Some((green(480), (0..1080).rev().find(|y| green(*y) > 8).unwrap_or(0)))
        }

        /// Кадры за время `long`: миг, яркость, нижний край. Спрятанная сцена не считается. Один снимок занимает до 40 мс.
        unsafe fn film(&self, since: Instant, long: u64) -> Vec<(f32, u32, i32)> {
            let mut all = Vec::new();
            while since.elapsed() < Duration::from_millis(long) {
                let at = since.elapsed().as_secs_f32() * 1e3;
                match self.look() {
                    Some((light, low)) => all.push((at, light, low)),
                    None => std::thread::sleep(Duration::from_millis(1)),
                }
            }
            all
        }
    }

    fn worked() -> Duration {
        let mut t = [FILETIME::default(); 4];
        let [a, b, c, d] = &mut t;
        let _ = unsafe { GetProcessTimes(GetCurrentProcess(), a, b, c, d) };
        let of = |f: FILETIME| f.dwLowDateTime as u64 | (f.dwHighDateTime as u64) << 32;
        Duration::from_nanos((of(t[2]) + of(t[3])) * 100)
    }

    /// Закрытие настоящих чужих окон за краем экрана: снимается то, что видно на сцене.
    /// cargo test --profile fast --offline is_seen_off_off_screen -- --ignored --nocapture
    #[test]
    #[ignore]
    fn is_seen_off_off_screen() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let pause = |ms| std::thread::sleep(Duration::from_millis(ms));
            let only = |close| Motion { windows: Fly::Off, drag: Drag::Off, close, resize: Morph::Off, ..Motion::default() };
            let mut t = Target::new();
            let mut flights = Flights::default();
            flights.only(t.0.id(), only(Shut::Fade));
            pause(400);
            let eye = Eye::new();
            for style in STYLES {
                flights.only(0, only(style));
                for how in ["close", "hide"] {
                    t.say("open");
                    pause(400);
                    assert!(eye.look().is_none(), "копия видна раньше времени");
                    let film = eye.film(t.say(how), 500);
                    println!("{style:?} {how}: {:?}", film.iter().map(|(at, light, low)| format!("{at:.0}:{light}/{low}")).collect::<Vec<_>>());
                    let lit: Vec<_> = film.iter().filter(|f| f.1 > 8).collect();
                    let (first, last) = (lit.first().unwrap(), lit.last().unwrap());
                    assert!(first.0 < 30.0 && first.1 > 200, "{style:?} {how}: {first:?}");
                    assert!(lit.len() >= 3 && lit.windows(2).all(|w| w[1].1 <= w[0].1 + 2) && last.1 < 160, "{style:?} {how}");
                    assert!(film.last().unwrap().0 < 300.0, "сцена осталась на экране");
                    assert_eq!(film.iter().any(|f| f.2 > 830), style == Shut::Fall, "{style:?}");
                    if how == "hide" {
                        t.say("close");
                    }
                }
            }
            // Сворачивание — не закрытие, и свёрнутое окно закрывается молча.
            t.say("open");
            pause(400);
            for what in ["min", "show", "min", "close"] {
                let film = eye.film(t.say(what), 400);
                assert!(film.is_empty(), "{what}: {film:?}");
            }
            // Программа спрятала окно и тут же показала: копия не должна висеть поверх него.
            t.say("open");
            pause(400);
            t.say("hide");
            pause(40);
            let film = eye.film(t.say("show"), 400);
            println!("передумало: {} кадров", film.len());
            assert!(film.iter().filter(|f| f.1 > 8).all(|f| f.0 < 40.0), "{film:?}");
            // Покой: копия готова, но процессор не занят. Для сравнения — то же без копий.
            let busy = [Shut::Off, Shut::Fade].map(|close| {
                flights.only(0, only(close));
                pause(1200);
                let before = worked();
                pause(10_000);
                worked() - before
            });
            println!("за 10 с покоя процессор занят: без копий {:.1?}, с копией {:.1?}", busy[0], busy[1]);
            assert!(busy[1] < Duration::from_millis(200), "{busy:?}");
            // Выключено.
            flights.only(0, only(Shut::Off));
            pause(300);
            assert!(eye.film(t.say("close"), 300).is_empty());
            // Программа завершилась, не закрыв окна.
            flights.only(0, only(Shut::Shrink));
            t.say("open");
            pause(400);
            t.say("exit");
            let film = eye.film(Instant::now(), 400);
            println!("выход: {:?}", film.iter().map(|(at, light, _)| format!("{at:.0}:{light}")).collect::<Vec<_>>());
            assert!(film.iter().filter(|f| f.1 > 8).count() >= 3);
            let _ = DeleteDC(eye.dc);
        }
    }
}
