use super::ring::ends;
use super::*;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};

use windows::core::{factory, Interface};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use crate::stage::MARK;

#[test]
fn the_ring_hugs_the_window_and_stays_on_the_screen() {
    let room = Area::new(0.0, 0.0, 1920.0, 1032.0);
    let o = around(Area::new(300.0, 200.0, 800.0, 500.0), room, 8.0, 3.0, 1.0);
    assert_eq!((o.at, o.radius, o.width), (Area::new(298.0, 198.0, 804.0, 504.0), 11.0, 3.0));
    // Развёрнутое окно: снаружи места нет, рамка целиком внутри.
    assert_eq!(around(room, room, 0.0, 4.0, 1.0), Outline { at: room, radius: 0.0, width: 4.0 });
    // Прижатое к левой половине: наружу выходит только правый край.
    assert_eq!(around(Area::new(0.0, 0.0, 960.0, 1032.0), room, 0.0, 4.0, 1.0).at, Area::new(0.0, 0.0, 963.0, 1032.0));
    // Окно едет за край экрана: рамка не прыгает.
    let mut last = None;
    for x in -40..40 {
        let left = around(Area::new(x as f32, 200.0, 800.0, 500.0), room, 8.0, 6.0, 1.0).at.x;
        assert!(last.is_none_or(|l: f32| (0.0..=2.0).contains(&(left - l))), "{x} {left} {last:?}");
        assert!((x as f32 - left) >= 0.0 && (x as f32 - left) <= 5.0);
        last = Some(left);
    }
    // Рамка в одну точку просто закрывает линию самого окна.
    assert_eq!(around(Area::new(300.0, 200.0, 800.0, 500.0), room, 8.0, 1.0, 1.0).at, Area::new(300.0, 200.0, 800.0, 500.0));
}

#[test]
fn corners_match_what_windows_draws() {
    assert_eq!(radius(DWMWCP_DEFAULT, false, true), 8.0);
    assert_eq!(radius(DWMWCP_DEFAULT, false, false), 0.0);
    assert_eq!(radius(DWMWCP_ROUND, false, false), 8.0);
    assert_eq!((radius(DWMWCP_ROUNDSMALL, false, true), radius(DWMWCP_DONOTROUND, false, true)), (4.0, 0.0));
    for c in [DWMWCP_DEFAULT, DWMWCP_ROUND, DWMWCP_ROUNDSMALL, DWMWCP_DONOTROUND] {
        assert_eq!(radius(c, true, true), 0.0, "{c:?}");
    }
}

#[test]
fn only_programs_get_the_border() {
    let app = Traits { class: "Notepad".into(), style: WS_OVERLAPPEDWINDOW.0, named: true, ..Default::default() };
    assert_eq!(role(&app), Role::App);
    // Диалог программы — тоже окно, а её меню и подсказки нет.
    assert_eq!(role(&Traits { class: "#32770".into(), style: (WS_POPUP | WS_CAPTION).0, owned: true, ..app.clone() }), Role::App);
    assert_eq!(role(&Traits { class: "Popup".into(), style: WS_POPUP.0, owned: true, ..app.clone() }), Role::Passing);
    // Окна без рамки рисуют заголовок сами.
    assert_eq!(role(&Traits { style: WS_POPUP.0, ..app.clone() }), Role::App);
    assert_eq!(role(&Traits { style: WS_POPUP.0, ex: WS_EX_TOOLWINDOW.0, ..app.clone() }), Role::Passing);
    assert_eq!(role(&Traits { full: true, ..app.clone() }), Role::Nobody);
    let named = |class: &str, own: bool| role(&Traits { class: class.into(), own, full: true, ..app.clone() });
    assert_eq!((named("Progman", false), named("WorkerW", false), named("", false)), (Role::Nobody, Role::Nobody, Role::Nobody));
    assert_eq!((named("Shell_TrayWnd", false), named("Windows.UI.Core.CoreWindow", false)), (Role::Passing, Role::Passing));
    assert_eq!((named(crate::window::CLASS, true), named("QuintexSettings", true)), (Role::Passing, Role::Ours));
}

/// Доля второго цвета в точке рамки, заданной в её долях: то же считает видеокарта.
fn share(turn: f32, (x, y): (f32, f32)) -> f32 {
    let [a, b] = ends(turn);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0)
}

/// Точка на расстоянии `t` (0..1) вдоль рамки.
fn along(t: f32) -> (f32, f32) {
    let (side, k) = (((t * 4.0) as usize).min(3), (t * 4.0).fract());
    [(k, 0.0), (1.0, k), (1.0 - k, 1.0), (0.0, 1.0 - k)][side]
}

#[test]
fn colours_flow_around_the_ring_without_seams() {
    for i in 0..200 {
        let turn = i as f32 / 200.0;
        let all: Vec<f32> = (0..400).map(|k| share(turn, along(k as f32 / 400.0))).collect();
        // Соседние точки почти одного цвета, в том числе там, где рамка замыкается.
        for k in 0..400 {
            assert!((all[k] - all[(k + 1) % 400]).abs() < 0.012, "{turn} {k}");
        }
        // Оба цвета видны всегда.
        let (low, high) = all.iter().fold((1.0f32, 0.0f32), |(l, h), v| (l.min(*v), h.max(*v)));
        assert!(low < 0.01 && high > 0.99, "{turn} {low} {high}");
        // И во времени без скачков.
        for k in 0..400 {
            assert!((all[k] - share(turn + 1.0 / 200.0, along(k as f32 / 400.0))).abs() < 0.04, "{turn} {k}");
        }
    }
    for k in 0..40 {
        assert!((share(0.0, along(k as f32 / 40.0)) - share(1.0, along(k as f32 / 40.0))).abs() < 1e-4);
    }
}

#[test]
fn the_ring_follows_its_window_exactly_and_glides_to_another() {
    let line = |x: f32, w: f32| Outline { at: Area::new(x, 100.0, w, 300.0), radius: 10.0, width: 3.0 };
    let step = 1.0 / 75.0;
    let mut t = Travel::default();
    t.follow(Some(((1, false), line(0.0, 500.0))), step, 0.35);
    // Впервые рамка проступает на месте, а не прилетает.
    assert!(t.now() == line(0.0, 500.0) && t.opacity > 0.0 && t.opacity < 0.5);
    while t.follow(Some(((1, false), line(0.0, 500.0))), step, 0.35) {}
    assert_eq!(t.opacity, 1.0);
    for x in [7.0, 60.0, 900.0] {
        t.follow(Some(((1, false), line(x, 500.0))), step, 0.35);
        assert_eq!(t.now(), line(x, 500.0));
    }
    // Другое окно, и оно ещё и едет: отставание тает, рывков нет.
    let (mut x, mut frames, mut was) = (100.0, 0, t.now().at.x);
    while t.follow(Some(((2, false), line(x, 800.0))), step, 0.35) {
        assert!((t.now().at.x - was).abs() < 130.0, "{} {was}", t.now().at.x);
        (was, x, frames) = (t.now().at.x, x + 3.0, frames + 1);
        assert!(frames < 100);
    }
    assert!(frames > 8 && t.now() == line(x, 800.0), "{frames}");
    // Окон нет: рамка гаснет, где стояла.
    while t.follow(None, step, 0.35) {}
    assert!(t.opacity == 0.0 && t.now() == line(x, 800.0));
    // Анимации выключены: всё сразу.
    t.follow(Some(((3, false), line(5.0, 90.0))), 0.0, 0.35);
    assert!(t.opacity == 1.0 && t.now() == line(5.0, 90.0));
    t.follow(Some(((4, false), line(50.0, 90.0))), 0.0, 0.35);
    assert_eq!(t.now(), line(50.0, 90.0));
}

/// Время в сотнях наносекунд от запуска компьютера: им же помечены кадры съёмки.
fn ticks() -> i64 {
    let (mut now, mut rate) = (0, 0);
    unsafe {
        QueryPerformanceCounter(&mut now).unwrap();
        QueryPerformanceFrequency(&mut rate).unwrap();
    }
    (now as i128 * 10_000_000 / rate as i128) as i64
}

unsafe extern "system" fn target_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    use windows::Win32::Graphics::Gdi::*;
    if msg == WM_ERASEBKGND {
        let mut r = RECT::default();
        let _ = GetClientRect(hwnd, &mut r);
        let brush = CreateSolidBrush(COLORREF(0x0060_4030));
        FillRect(HDC(w.0 as *mut _), &r, brush);
        let _ = DeleteObject(brush);
        return LRESULT(1);
    }
    DefWindowProcW(hwnd, msg, w, l)
}

/// Чужая программа для проверок ниже: два окна за краем экрана, команды приходят строками.
#[test]
#[ignore]
fn target_windows() {
    if std::env::var_os("QUINTEX_TARGET").is_none() {
        return;
    }
    unsafe {
        let instance = GetModuleHandleW(None).unwrap();
        let class = WNDCLASSW { lpfnWndProc: Some(target_proc), hInstance: instance.into(), lpszClassName: w!("QuintexTarget"), ..Default::default() };
        RegisterClassW(&class);
        let make = |x: i32, y: i32| {
            let style = WS_EX_APPWINDOW | WS_EX_NOACTIVATE;
            CreateWindowExW(style, class.lpszClassName, w!(""), WS_OVERLAPPEDWINDOW, x, y, 700, 440, None, None, instance, None).unwrap().0 as isize
        };
        let all = [make(-4800, 120), make(-3900, 420)];
        println!("\nhwnd={} {}", all[0], all[1]);
        // Команды выполняет тот же поток, которому принадлежат окна.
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
            let Ok(line) = commands.recv_timeout(Duration::from_millis(5)) else { continue };
            let n: Vec<i32> = line.split(' ').skip(1).filter_map(|n| n.parse().ok()).collect();
            let h = window(all[n[0] as usize]);
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            match line.split(' ').next().unwrap() {
                "show" => _ = ShowWindow(h, SW_SHOWNOACTIVATE),
                "min" => _ = ShowWindow(h, SW_SHOWMINNOACTIVE),
                "top" => SetWindowPos(h, if n[1] == 1 { HWND_TOPMOST } else { HWND_NOTOPMOST }, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).unwrap(),
                "place" => SetWindowPos(h, None, n[1], n[2], n[3], n[4], flags).unwrap(),
                "ride" => {
                    // Мышь присылает движения чаще, чем обновляется экран.
                    for k in 0..200 {
                        let x = -4800 + (400.0 * (k as f32 / 32.0).sin()) as i32;
                        let _ = SetWindowPos(h, None, x, 120, 0, 0, flags | SWP_NOSIZE);
                        println!("at={} {x}", ticks());
                        std::thread::sleep(Duration::from_millis(7));
                    }
                }
                other => panic!("{other}"),
            }
            println!("done=");
        }
    }
}

struct Target {
    child: Child,
    all: [isize; 2],
    lines: std::io::Lines<BufReader<std::process::ChildStdout>>,
}

impl Target {
    fn new() -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "effects::tests::target_windows", "--nocapture"])
            .env("QUINTEX_TARGET", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut t = Self { child, all: [0; 2], lines };
        let both = t.hear("hwnd=");
        let mut both = both.split(' ').map(|n| n.parse().unwrap());
        t.all = [both.next().unwrap(), both.next().unwrap()];
        t
    }

    fn hear(&mut self, what: &str) -> String {
        self.lines.by_ref().map_while(std::io::Result::ok).find_map(|l| l.strip_prefix(what).map(String::from)).unwrap()
    }

    fn say(&mut self, what: &str) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{what}").unwrap();
    }

    /// Говорит и ждёт, пока сделают.
    fn order(&mut self, what: &str) {
        self.say(what);
        self.hear("done=");
    }

    fn frame(&self, i: usize) -> Area {
        area(unsafe { ask(window(self.all[i]), DWMWA_EXTENDED_FRAME_BOUNDS) }.unwrap())
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Снимок окна: BGRA с предумноженной прозрачностью.
struct Photo {
    w: usize,
    h: usize,
    data: Vec<u8>,
    at: i64,
}

impl Photo {
    fn alpha(&self, x: usize, y: usize) -> u8 {
        self.data[(y * self.w + x) * 4 + 3]
    }

    fn colour(&self, x: usize, y: usize) -> [u8; 3] {
        let i = (y * self.w + x) * 4;
        [self.data[i + 2], self.data[i + 1], self.data[i]]
    }

    /// Края всего, что нарисовано, в пикселях снимка: левый, верхний, правый, нижний.
    fn edges(&self) -> Option<[usize; 4]> {
        let mut e = [usize::MAX, usize::MAX, 0, 0];
        for (i, _) in self.data.chunks_exact(4).enumerate().filter(|(_, p)| p[3] > 127) {
            let (x, y) = (i % self.w, i / self.w);
            e = [e[0].min(x), e[1].min(y), e[2].max(x + 1), e[3].max(y + 1)];
        }
        (e[2] > 0).then_some(e)
    }

    fn save(&self, name: &str) {
        let Some(dir) = std::env::var_os("QUINTEX_PHOTO") else { return };
        let mut rgba = self.data.clone();
        rgba.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
        image::save_buffer(std::path::Path::new(&dir).join(name), &rgba, self.w as u32, self.h as u32, image::ColorType::Rgba8).unwrap();
    }
}

struct Camera {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
}

impl Camera {
    fn new(hwnd: HWND) -> Self {
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, None, D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context)).unwrap();
            let device: ID3D11Device = device.unwrap();
            let direct = CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>().unwrap()).unwrap().cast::<windows::Graphics::DirectX::Direct3D11::IDirect3DDevice>().unwrap();
            let item: GraphicsCaptureItem = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().unwrap().CreateForWindow(hwnd).unwrap();
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&direct, DirectXPixelFormat::B8G8R8A8UIntNormalized, 3, item.Size().unwrap()).unwrap();
            let session = pool.CreateCaptureSession(&item).unwrap();
            let _ = session.SetIsCursorCaptureEnabled(false);
            let _ = session.SetIsBorderRequired(false);
            session.StartCapture().unwrap();
            Self { device, context: context.unwrap(), pool, session }
        }
    }

    /// Следующий кадр, если он уже есть.
    fn next(&self) -> Option<Photo> {
        unsafe {
            let frame = self.pool.TryGetNextFrame().ok()?;
            let texture: ID3D11Texture2D = frame.Surface().unwrap().cast::<IDirect3DDxgiInterfaceAccess>().unwrap().GetInterface().unwrap();
            let mut d = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut d);
            (d.Usage, d.BindFlags, d.CPUAccessFlags, d.MiscFlags) = (D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32, 0);
            let mut copy = None;
            self.device.CreateTexture2D(&d, None, Some(&mut copy)).unwrap();
            let copy = copy.unwrap();
            self.context.CopyResource(&copy, &texture);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut map)).unwrap();
            let (w, h) = (d.Width as usize, d.Height as usize);
            let mut data = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                data.extend_from_slice(std::slice::from_raw_parts((map.pData as *const u8).add(y * map.RowPitch as usize), w * 4));
            }
            self.context.Unmap(&copy, 0);
            Some(Photo { w, h, data, at: frame.SystemRelativeTime().unwrap().Duration })
        }
    }

    /// Снимает `time` и отдаёт последний кадр, а каждый показывает `each`.
    fn film(&self, time: Duration, mut each: impl FnMut(&Photo)) -> Option<Photo> {
        let (started, mut last) = (Instant::now(), None);
        while started.elapsed() < time {
            match self.next() {
                Some(p) => {
                    each(&p);
                    last = Some(p);
                }
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        last
    }

    fn last(&self, time: Duration) -> Option<Photo> {
        self.film(time, |_| {})
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// Окно с рамкой у нас самих.
fn ring_window() -> HWND {
    unsafe extern "system" fn find(hwnd: HWND, found: LPARAM) -> BOOL {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == std::process::id() && class_of(hwnd) == "QuintexRing" {
            *(found.0 as *mut HWND) = hwnd;
        }
        TRUE
    }
    let mut found = HWND::default();
    unsafe {
        let _ = EnumWindows(Some(find), LPARAM(&mut found as *mut HWND as isize));
    }
    found
}

/// Ближайшее видимое окно выше этого: невидимых служебных между ними бывает много.
unsafe fn next_above(hwnd: HWND) -> HWND {
    let above = |h: &HWND| GetWindow(*h, GW_HWNDPREV).ok();
    std::iter::successors(above(&hwnd), above).find(|h| IsWindowVisible(*h).as_bool()).unwrap_or_default()
}

fn gradient(p: &mut Plan, front: isize) {
    p.config.border = WindowBorder::Gradient;
    (p.config.border_width, p.config.border_flow, p.front) = (4.0, 0.4, front);
}

fn wait(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// Весь путь на настоящих чужих окнах. Они стоят за краем экрана, и рамка вместе с ними. Кадры складываются
/// в папку из переменной QUINTEX_PHOTO, если она задана.
/// cargo test --profile fast --offline rings_off_screen -- --ignored --nocapture
#[test]
#[ignore]
fn rings_off_screen() {
    let mut t = Target::new();
    let mut effects = Effects::default();
    t.order("show 0");
    t.order("show 1");
    wait(300);
    let front = t.all[0];
    effects.change(t.child.id(), |p| gradient(p, front));
    wait(600);
    let hwnd = ring_window();
    assert!(!hwnd.is_invalid(), "рамки нет");
    let camera = Camera::new(hwnd);
    let photo = camera.last(Duration::from_millis(500)).expect("кадров нет");
    photo.save("ring.png");
    let near = |p: &Photo, a: Area| {
        let e = p.edges().expect("рамки не видно");
        // На точку рамка заходит на окно, остальное снаружи.
        let want = [a.x - 3.0, a.y - 3.0, a.x + a.w + 3.0, a.y + a.h + 3.0].map(|v| v as i32);
        let got = [e[0] as i32 - 5000, e[1] as i32, e[2] as i32 - 5000, e[3] as i32];
        println!("рамка {got:?}, должна быть {want:?}");
        got == want
    };
    assert!(near(&photo, t.frame(0)));
    // Внутри пусто, полосы нужной толщины, углы скруглены.
    let a = t.frame(0);
    let (x, y) = ((a.x + 5000.0) as usize, a.y as usize);
    let (mx, my) = (x + a.w as usize / 2, y + a.h as usize / 2);
    assert_eq!(photo.alpha(mx, my), 0);
    assert_eq!((0..10).map(|k| (photo.alpha(mx, y - 5 + k) > 250) as u8).collect::<Vec<_>>(), [0, 0, 1, 1, 1, 1, 0, 0, 0, 0]);
    assert_eq!((0..10).map(|k| (photo.alpha(x - 5 + k, my) > 250) as u8).collect::<Vec<_>>(), [0, 0, 1, 1, 1, 1, 0, 0, 0, 0]);
    assert!(photo.alpha(x - 3, y - 3) == 0 && photo.alpha(x + 8, y + 8) == 0 && photo.alpha(x + 1, y + 1) > 200, "угол");

    // Клики проходят насквозь, а рамка стоит сразу над своим окном.
    unsafe {
        let hit = |x: f32, y: f32| WindowFromPoint(POINT { x: x as i32, y: y as i32 });
        assert_eq!(hit(a.x + 60.0, a.y + 60.0), window(front));
        assert_ne!(hit(a.x + 60.0, a.y - 2.0), hwnd);
        assert_eq!(next_above(window(front)), hwnd);
        assert_eq!(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0, 0);
    }

    // Рамка ложится на само окно без щелей: складываем оба снимка и ищем просветы от угла к середине.
    let own = Camera::new(window(front)).last(Duration::from_millis(400)).expect("окно не снялось");
    own.save("window.png");
    let gaps = |ring: &Photo, own: &Photo| {
        let (dx, dy) = (own.w as i32 - a.w as i32, own.h as i32 - a.h as i32);
        println!("снимок окна больше видимого на {dx}x{dy}");
        (0..12).map(|k| ((1.0 - ring.alpha(x + k, y + k) as f32 / 255.0) * (1.0 - own.alpha(k, k) as f32 / 255.0) * 100.0) as i32).collect::<Vec<_>>()
    };
    println!("просвет в углу, %: {:?}", gaps(&photo, &own));

    // Углы меняют и сами программы, и наша настройка: рамка об этом узнаёт.
    for (corner, inside) in [(DWMWCP_DONOTROUND, 0), (DWMWCP_ROUNDSMALL, 1), (DWMWCP_DEFAULT, 2)] {
        unsafe {
            use windows::Win32::Graphics::Dwm::DwmSetWindowAttribute;
            DwmSetWindowAttribute(window(front), DWMWA_WINDOW_CORNER_PREFERENCE, (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(), 4).unwrap();
        }
        let photo = camera.last(Duration::from_millis(900)).unwrap();
        photo.save(&format!("corner{inside}.png"));
        // Сколько прозрачных точек по диагонали от наружного угла рамки.
        let clear = (0..10).take_while(|k| photo.alpha(x - 3 + k, y - 3 + k) < 64).count();
        println!("{corner:?}: до рамки по диагонали {clear}");
        assert_eq!(clear, [0, 2, 3][inside], "{corner:?}");
        assert!(inside > 0 || photo.alpha(x - 3, y - 3) == 255, "срезан кончик угла");
    }

    // Окно закрепили поверх остальных: рамка поднимается с ним, а потом возвращается.
    for on in [1, 0] {
        let topmost = |h| unsafe { GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 };
        // Первую такую просьбу фоновой программы Windows пропускает мимо ушей и без нашей рамки.
        for _ in 0..5 {
            if topmost(window(front)) != (on == 1) {
                t.order(&format!("top 0 {on}"));
                t.order(&format!("top 0 {}", 1 - on));
                t.order(&format!("top 0 {on}"));
            }
        }
        // Чужие окна живут своей жизнью и могут на миг вклиниться.
        let since = Instant::now();
        unsafe {
            let state = || (next_above(window(front)) == hwnd, topmost(window(front)), topmost(hwnd));
            let first = state();
            while state() != (true, on == 1, on == 1) && since.elapsed() < Duration::from_secs(3) {
                wait(1);
            }
            println!("закреплено {on}: сразу {first:?}, через {:.0?} {:?}", since.elapsed(), state());
            assert_eq!(state(), (true, on == 1, on == 1), "над окном {}", class_of(next_above(window(front))));
        }
    }

    // Другой размер.
    t.order("place 0 -4700 60 900 700");
    let photo = camera.last(Duration::from_millis(300)).unwrap();
    assert!(near(&photo, t.frame(0)));
    t.order("place 0 -4800 120 700 440");
    wait(300);

    // Окно едет: рамка не отстаёт. Кадр сравниваем с тем, где окно было в миг, когда кадр собрали.
    camera.last(Duration::from_millis(100));
    t.say("ride 0");
    let mut film = Vec::new();
    camera.film(Duration::from_millis(1700), |p| film.extend(p.edges().map(|e| (p.at, e[0] as i32))));
    let mut path: Vec<(i64, i32)> = Vec::new();
    while let Some(line) = t.lines.next().and_then(Result::ok).filter(|l| !l.starts_with("done=")) {
        let Some((at, x)) = line.strip_prefix("at=").and_then(|l| l.split_once(' ')) else { continue };
        path.push((at.parse().unwrap(), x.parse().unwrap()));
    }
    let inset = t.frame(0).x as i32 - path.last().unwrap().1;
    let (mut late, mut frames) = (Vec::new(), 0);
    for (shot, left) in film {
        let x = left - 5000 + 3 - inset;
        // Последний раз окно стояло там, где рамка, и вскоре ушло дальше.
        let Some(i) = path.iter().rposition(|(at, was)| *at <= shot && *was == x) else { continue };
        frames += 1;
        let gone = path.get(i + 1).map_or(shot, |next| next.0);
        late.push(((shot - gone).max(0) as f32) / 1e4);
    }
    late.sort_by(f32::total_cmp);
    let of = |part: f32| late[((late.len() - 1) as f32 * part) as usize];
    println!("движений {}, кадров {frames}, отставание рамки: обычно {:.1} мс, 95% {:.1} мс, худшее {:.1} мс", path.len(), of(0.5), of(0.95), of(1.0));
    assert!(frames > 40 && of(0.5) < 14.0 && of(0.95) < 28.0);

    // Активным стало другое окно: рамка туда переезжает.
    let other = t.all[1];
    effects.change(0, |p| p.front = other);
    let mut lefts = Vec::new();
    let last = camera.film(Duration::from_millis(900), |p| {
        let Some(e) = p.edges() else { return };
        if (500..900).contains(&e[0]) && lefts.last().is_none_or(|x| *x < 500) {
            p.save("glide.png");
        }
        lefts.push(e[0]);
    });
    println!("переезд: {:?}", &lefts[..lefts.len().min(24)]);
    assert!(lefts.iter().filter(|x| (300..1000).contains(*x)).count() >= 4, "рамка прыгнула");
    assert!(near(&last.unwrap(), t.frame(1)));

    // Окно везут наши полёты: рамки нет, а потом она возвращается.
    unsafe {
        SetPropW(window(other), MARK, HANDLE(1 as *mut _)).unwrap();
        t.order("place 1 -3890 420 700 440");
        wait(60);
        assert!(!IsWindowVisible(hwnd).as_bool(), "рамка осталась у спрятанного окна");
        RemovePropW(window(other), MARK).unwrap();
        wait(400);
        assert!(IsWindowVisible(hwnd).as_bool());
    }
    t.order("min 1");
    wait(150);
    assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool(), "рамка осталась у свёрнутого окна");
    t.order("show 1");
    wait(400);
    assert!(unsafe { IsWindowVisible(hwnd) }.as_bool());

    // Выключили: рамка гаснет, поток уходит.
    effects.change(0, |p| p.config.border = WindowBorder::System);
    wait(700);
    assert!(!locked(&effects.plan).alive && ring_window().is_invalid());
    // И снова включается.
    effects.change(t.child.id(), |p| p.config.border = WindowBorder::Gradient);
    wait(500);
    assert!(unsafe { IsWindowVisible(ring_window()) }.as_bool());
    drop(effects);
    assert!(ring_window().is_invalid());
}

/// Краски вращает сама Windows, а при погасшем мониторе она анимации не считает: нужен включённый экран.
/// cargo test --profile fast --offline colours_flow_by_themselves -- --ignored --nocapture
#[test]
#[ignore]
fn colours_flow_by_themselves() {
    let mut t = Target::new();
    let mut effects = Effects::default();
    t.order("show 0");
    let front = t.all[0];
    effects.change(t.child.id(), |p| gradient(p, front));
    wait(600);
    let camera = Camera::new(ring_window());
    let (x, y) = ((t.frame(0).center().0 + 5000.0) as usize, t.frame(0).y as usize - 2);
    let start = camera.last(Duration::from_millis(500)).expect("кадров нет").colour(x, y);
    let later = camera.last(Duration::from_millis(1500)).expect("рамка не переливается или монитор погас").colour(x, y);
    println!("цвет сверху был {start:?}, стал {later:?}");
    assert!(start.iter().zip(later).any(|(a, b)| a.abs_diff(b) > 8));
}

/// Сколько процессорного времени в сотнях наносекунд потратили мы и сама Windows на сборку экрана.
/// Чужой процесс dwm открыть нельзя, но общий список процессов Windows отдаёт всем.
fn spent() -> (u64, u64) {
    type Query = unsafe extern "system" fn(u32, *mut u8, u32, *mut u32) -> i32;
    let mut data = vec![0u64; 1 << 18];
    let (mut ours, mut dwm, mut at) = (0, 0, 0usize);
    unsafe {
        let query: Query = std::mem::transmute(GetProcAddress(GetModuleHandleW(w!("ntdll.dll")).unwrap(), s!("NtQuerySystemInformation")).unwrap());
        assert_eq!(query(5, data.as_mut_ptr().cast(), (data.len() * 8) as u32, std::ptr::null_mut()), 0);
        loop {
            // Запись о процессе: смещение следующей, время в режиме пользователя и ядра, имя, номер.
            let p = data.as_ptr().cast::<u8>().add(at);
            let of = |i: usize| p.add(i).cast::<u64>().read();
            let (len, name) = (p.add(56).cast::<u16>().read() as usize / 2, of(64) as *const u16);
            if of(80) == std::process::id() as u64 {
                ours = of(40) + of(48);
            } else if !name.is_null() && String::from_utf16_lossy(std::slice::from_raw_parts(name, len)) == "dwm.exe" {
                dwm += of(40) + of(48);
            }
            match p.cast::<u32>().read() {
                0 => return (ours, dwm),
                next => at += next as usize,
            }
        }
    }
}

/// Во что обходится рамка, которая стоит на месте и переливается. На экране в это время живёт пользователь,
/// поэтому режимы чередуются много раз и берётся середина.
/// cargo test --profile fast --offline a_steady_ring_costs_nothing -- --ignored --nocapture
#[test]
#[ignore]
fn a_steady_ring_costs_nothing() {
    let mut t = Target::new();
    let mut effects = Effects::default();
    t.order("show 0");
    let front = t.all[0];
    const MODES: [(&str, Option<f32>); 3] = [("рамки нет", None), ("стоит", Some(0.0)), ("переливается", Some(0.4))];
    let mut all = [const { Vec::new() }; MODES.len()];
    for _ in 0..7 {
        for (i, (_, flow)) in MODES.into_iter().enumerate() {
            effects.change(t.child.id(), |p| {
                gradient(p, front);
                match flow {
                    Some(f) => p.config.border_flow = f,
                    None => p.config.border = WindowBorder::System,
                }
            });
            wait(700);
            let (from, started) = (spent(), Instant::now());
            wait(3000);
            let (time, to) = (started.elapsed().as_secs_f64() * 1e7, spent());
            all[i].push(((to.0 - from.0) as f64 / time * 100.0, (to.1 - from.1) as f64 / time * 100.0));
        }
    }
    for (i, (what, _)) in MODES.into_iter().enumerate() {
        let middle = |of: fn(&(f64, f64)) -> f64| {
            let mut v: Vec<f64> = all[i].iter().map(of).collect();
            v.sort_by(f64::total_cmp);
            (v[v.len() / 2], v[0])
        };
        let (ours, dwm) = (middle(|v| v.0), middle(|v| v.1));
        println!("{what}: мы {:.2}% ядра, Windows {:.1}% (меньше всего {:.1}%)", ours.0, dwm.0, dwm.1);
        assert!(ours.0 < 1.0);
    }
}
