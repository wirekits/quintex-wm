//! Подсветка места, куда встанет окно, которое тащат мышью: стеклянная плитка цвета акцента.
//! Ездит от места к месту на пружинах. Картинки крошечные и рисуются один раз, а растягивает и двигает их
//! видеокарта, поэтому кадр почти ничего не стоит. Живёт в своём потоке: главный цикл её не тормозит.


use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{Interface, Result, PCWSTR};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{CloseHandle, HANDLE, POINT};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct3D11::{ID3D11Texture2D, D3D11_BOX};
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::draw::Area;
use crate::motion::{glide, mix, Spring};
use crate::palette::Rgb;
use crate::preset::Motion;
use crate::stage::{note, Stage};

/// За сколько секунд доходит передний край и догоняет задний: на ходу плитка вытягивается.
const LEAD: f32 = 0.24;
const TRAIL: f32 = 0.34;
/// Появляется чуть меньше своего места и дорастает до него.
const SHRUNK: f32 = 0.035;
/// Насколько далеко от края расходится свечение и какой толщины кромка, в логических точках.
const HALO: f32 = 12.0;
const RIM: f32 = 2.0;
/// Высота картинки стекла: её растягивают на всю плитку.
const FILM: u32 = 64;
/// Середина картинки кромки, которую тянут между углами.
const MIDDLE: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Goal {
    area: Area,
    color: Rgb,
    radius: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Wish {
    goal: Option<Goal>,
    motion: Motion,
    /// Окно, под которым стоит подсветка.
    under: isize,
    quit: bool,
}

/// То, что главный поток сообщает рисующему, и звонок, который его будит.
struct Post {
    wish: Mutex<Wish>,
    bell: isize,
}

impl Post {
    fn bell(&self) -> HANDLE {
        HANDLE(self.bell as *mut c_void)
    }

    fn read(&self) -> MutexGuard<'_, Wish> {
        self.wish.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self, change: impl FnOnce(&mut Wish)) {
        change(&mut self.read());
        let _ = unsafe { SetEvent(self.bell()) };
    }
}

impl Drop for Post {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.bell()) };
    }
}

pub struct Hint {
    worker: Option<(Arc<Post>, JoinHandle<()>)>,
    under: isize,
}

impl Hint {
    /// Поток и видеокарту готовим сразу: это доли секунды, и первая подсветка иначе опоздала бы.
    /// Пока подсвечивать нечего, поток спит.
    pub fn new() -> Self {
        let mut hint = Self { worker: None, under: 0 };
        hint.start(Wish { goal: None, motion: Motion::default(), under: 0, quit: false });
        hint
    }

    /// Окно, под которым подсветке стоять; 0 — под тем, что сейчас активно.
    pub fn below(&mut self, hwnd: isize) {
        self.under = hwnd;
    }

    /// Зовите хоть на каждое движение мыши: о том же самом второй раз не сообщает.
    pub fn show(&mut self, area: Area, color: Rgb, radius: f32, motion: Motion) {
        let under = if self.under != 0 { self.under } else { unsafe { GetForegroundWindow() }.0 as isize };
        let wish = Wish { goal: Some(Goal { area, color, radius }), motion, under, quit: false };
        // Поток мог уйти из-за ошибки: например, сменилась видеокарта.
        match self.worker.as_ref().filter(|(_, thread)| !thread.is_finished()) {
            Some((post, _)) if *post.read() == wish => {}
            Some((post, _)) => post.write(|w| *w = wish),
            None => self.start(wish),
        }
    }

    pub fn hide(&mut self) {
        if let Some((post, _)) = &self.worker {
            post.write(|w| w.goal = None);
        }
    }

    fn start(&mut self, wish: Wish) {
        let Ok(bell) = (unsafe { CreateEventW(None, false, true, PCWSTR::null()) }) else { return };
        let post = Arc::new(Post { wish: Mutex::new(wish), bell: bell.0 as isize });
        let own = post.clone();
        let thread = std::thread::spawn(move || {
            if let Err(e) = unsafe { run(&own) } {
                note(|| format!("нет подсветки места: {e}"));
            }
        });
        self.worker = Some((post, thread));
    }
}

impl Drop for Hint {
    fn drop(&mut self) {
        // Окно закроет сам поток, ждать его незачем.
        if let Some((post, _)) = &self.worker {
            post.write(|w| w.quit = true);
        }
    }
}

/// Где плитка сейчас: края на пружинах и яркость.
#[derive(Debug, Default)]
struct Pane {
    /// Левый, верхний, правый, нижний.
    edges: [Spring; 4],
    to: [f32; 4],
    leads: [bool; 4],
    light: f32,
}

impl Pane {
    /// true — ещё движется. `step` 0 — анимации выключены.
    fn follow(&mut self, goal: Option<Area>, step: f32, bounce: f32) -> bool {
        if let Some(a) = goal {
            let to = [a.x, a.y, a.x + a.w, a.y + a.h];
            if self.light <= 0.0 {
                let d = a.w.min(a.h) * SHRUNK;
                self.edges = [to[0] + d, to[1] + d, to[2] - d, to[3] - d].map(Spring::new);
                (self.to, self.leads) = (to, [true; 4]);
            }
            if to != self.to {
                // Передним считается край, который смотрит туда, куда едет.
                self.leads = std::array::from_fn(|i| (to[i] > self.edges[i].at) == (i >= 2));
                self.to = to;
            }
        }
        let on = goal.is_some();
        let light = glide(self.light, if on { 1.0 } else { 0.0 }, step, if on { 0.07 } else { 0.10 }, 0.01);
        let mut busy = light != self.light;
        self.light = light;
        for (i, edge) in self.edges.iter_mut().enumerate() {
            busy |= edge.follow(self.to[i], step, if self.leads[i] { LEAD } else { TRAIL }, bounce, 0.2);
        }
        busy
    }

    fn area(&self) -> Area {
        let [l, t, r, b] = self.edges.map(|e| e.at);
        Area::new(l, t, (r - l).max(1.0), (b - t).max(1.0))
    }
}

/// Картинка с предумноженной прозрачностью в порядке, которого ждёт видеокарта.
struct Picture {
    width: u32,
    height: u32,
    dots: Vec<u8>,
}

impl Picture {
    /// `dot` даёт цвет и непрозрачность в середине каждой точки.
    fn new(width: u32, height: u32, dot: impl Fn(f32, f32) -> (Rgb, f32)) -> Self {
        let mut dots = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let (c, alpha) = dot(x as f32 + 0.5, y as f32 + 0.5);
                let part = |v: f32| (v * alpha.clamp(0.0, 1.0)).round() as u8;
                dots.extend([c.2, c.1, c.0].map(|v| part(v as f32)));
                dots.push(part(255.0));
            }
        }
        Self { width, height, dots }
    }
}

const WHITE: Rgb = Rgb(255, 255, 255);

/// Стекло: плёнка цвета акцента с бликом, который сходит на нет книзу, как у панелей.
fn film(color: Rgb) -> Picture {
    Picture::new(4, FILM, |_, y| {
        let t = y / FILM as f32;
        (color.mix(WHITE, mix(0.30, 0.0, t)), mix(0.34, 0.24, t))
    })
}

/// Кромка со свечением вокруг. Возвращает и размер угла: углы не тянутся.
fn rim(color: Rgb, radius: f32, scale: f32) -> (Picture, u32) {
    let (halo, width) = (HALO * scale, (RIM * scale).round().max(1.0));
    let radius = radius.max(0.0);
    // Внутрь свет заходит на `deep`: дальше соседние стороны друг на друга уже не влияют.
    let deep = halo * 0.8;
    let corner = (halo.ceil() + radius.max(deep).max(width) + 1.0).ceil() as u32;
    let side = corner * 2 + MIDDLE;
    let half = side as f32 / 2.0;
    let picture = Picture::new(side, side, |x, y| {
        // Расстояние до края плитки: снаружи больше нуля.
        let off = |v: f32| (v - half).abs() - (half - halo.ceil() - radius);
        let (u, v) = (off(x), off(y));
        let far = u.max(0.0).hypot(v.max(0.0)) + u.max(v).min(0.0) - radius;
        let line = (0.5 - far).clamp(0.0, 1.0) * (far + width + 0.5).clamp(0.0, 1.0);
        // Снаружи ореол, внутри свет, который затухает от кромки.
        let glow = if far > 0.0 { 0.34 * (1.0 - far / halo).max(0.0).powi(2) } else { 0.20 * (1.0 + far / deep).max(0.0).powi(2) };
        let top = (1.0 - y / side as f32).clamp(0.0, 1.0);
        (color.mix(WHITE, line * mix(0.12, 0.55, top)), glow + (0.95 - glow) * line)
    });
    (picture, corner)
}

/// Куда ложится полоса картинки: начало и длина у источника, начало и длина на экране.
fn strips(side: f32, corner: f32, from: f32, len: f32) -> [(f32, f32, f32, f32); 3] {
    let own = corner.min(len / 2.0);
    [(0.0, corner, from, own), (corner, side - 2.0 * corner, from + own, len - 2.0 * own), (side - corner, corner, from + len - own, own)]
}

/// Растягивает и сдвигает: точка (x, y) картинки попадает в (dx + x·sx, dy + y·sy).
fn stretch(sx: f32, sy: f32, dx: f32, dy: f32) -> Matrix3x2 {
    Matrix3x2 { M11: sx, M12: 0.0, M21: 0.0, M22: sy, M31: dx, M32: dy }
}

/// Плитка на сцене.
struct Scene {
    stage: Stage,
    group: IDCompositionVisual3,
    clip: IDCompositionRectangleClip,
    film: IDCompositionVisual2,
    /// Углы и стороны кромки: столбец и ряд каждого куска.
    pieces: Vec<(IDCompositionVisual2, usize, usize)>,
    look: Option<(Rgb, f32)>,
    side: f32,
    corner: f32,
    scale: f32,
}

impl Scene {
    unsafe fn new() -> Result<Self> {
        let stage = Stage::new()?;
        let device = &stage.device;
        let group: IDCompositionVisual3 = device.CreateVisual()?.cast()?;
        // Прозрачность ложится на всю плитку разом: иначе кромка просвечивала бы сквозь стекло.
        group.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_LAYER)?;
        let (pane, film, clip) = (device.CreateVisual()?, device.CreateVisual()?, device.CreateRectangleClip()?);
        pane.SetBorderMode(DCOMPOSITION_BORDER_MODE_SOFT)?;
        pane.SetClip(&clip)?;
        film.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
        pane.AddVisual(&film, true, None)?;
        group.AddVisual(&pane, true, None)?;
        let mut pieces = Vec::new();
        for (column, row) in (0..9).map(|i| (i % 3, i / 3)).filter(|p| *p != (1, 1)) {
            let piece = device.CreateVisual()?;
            piece.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
            // Со сглаженными краями на стыках были бы видны швы.
            piece.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD)?;
            // «Не ниже никого», то есть поверх стекла: `true` без соседа значило бы «под всеми».
            group.AddVisual(&piece, false, None)?;
            pieces.push((piece, column, row));
        }
        stage.root.AddVisual(&group, true, None)?;
        let scale = GetDpiForSystem() as f32 / 96.0;
        Ok(Self { stage, group, clip, film, pieces, look: None, side: 1.0, corner: 1.0, scale })
    }

    unsafe fn surface(&self, p: &Picture) -> Result<IDCompositionSurface> {
        let surface = self.stage.device.CreateSurface(p.width, p.height, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
        let mut at = POINT::default();
        // Место дают внутри общей текстуры, со сдвигом.
        let texture: ID3D11Texture2D = surface.BeginDraw(None, &mut at)?;
        let (x, y) = (at.x as u32, at.y as u32);
        let spot = D3D11_BOX { left: x, top: y, front: 0, right: x + p.width, bottom: y + p.height, back: 1 };
        texture.GetDevice()?.GetImmediateContext()?.UpdateSubresource(&texture, 0, Some(&spot), p.dots.as_ptr().cast(), p.width * 4, 0);
        surface.EndDraw()?;
        Ok(surface)
    }

    /// Рисует картинки заново, если сменились цвет или скругление.
    unsafe fn dress(&mut self, color: Rgb, radius: f32) -> Result<()> {
        if self.look == Some((color, radius)) {
            return Ok(());
        }
        self.film.SetContent(&self.surface(&film(color))?)?;
        let (picture, corner) = rim(color, radius, self.scale);
        let (surface, side) = (self.surface(&picture)?, picture.width as f32);
        for (piece, column, row) in &self.pieces {
            let part = |i: usize| strips(side, corner as f32, 0.0, side)[i];
            let ((x, w, ..), (y, h, ..)) = (part(*column), part(*row));
            piece.SetContent(&surface)?;
            piece.SetClip2(&D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h })?;
        }
        for set in [IDCompositionRectangleClip::SetTopLeftRadiusX2, IDCompositionRectangleClip::SetTopLeftRadiusY2,
            IDCompositionRectangleClip::SetTopRightRadiusX2, IDCompositionRectangleClip::SetTopRightRadiusY2,
            IDCompositionRectangleClip::SetBottomLeftRadiusX2, IDCompositionRectangleClip::SetBottomLeftRadiusY2,
            IDCompositionRectangleClip::SetBottomRightRadiusX2, IDCompositionRectangleClip::SetBottomRightRadiusY2] {
            set(&self.clip, radius.max(0.0))?;
        }
        (self.look, self.side, self.corner) = (Some((color, radius)), side, corner as f32);
        Ok(())
    }

    unsafe fn pose(&self, a: Area, light: f32) -> Result<()> {
        // Стекло чуть уже кромки: его край прячется под ней.
        let glass = a.inset(0.5);
        self.clip.SetLeft2(glass.x)?;
        self.clip.SetTop2(glass.y)?;
        self.clip.SetRight2(glass.x + glass.w)?;
        self.clip.SetBottom2(glass.y + glass.h)?;
        self.film.SetTransform2(&stretch(a.w / 4.0, a.h / FILM as f32, a.x, a.y))?;
        let halo = (HALO * self.scale).ceil();
        let whole = a.inset(-halo);
        let (columns, rows) = (strips(self.side, self.corner, whole.x, whole.w), strips(self.side, self.corner, whole.y, whole.h));
        for (piece, column, row) in &self.pieces {
            let ((x, w, dx, dw), (y, h, dy, dh)) = (columns[*column], rows[*row]);
            let (sx, sy) = (dw / w, dh / h);
            piece.SetTransform2(&stretch(sx, sy, dx - x * sx, dy - y * sy))?;
        }
        self.group.SetOpacity2(light)?;
        self.stage.device.Commit()
    }
}

unsafe fn listen() {
    crate::system::awake();
    let mut msg = MSG::default();
    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
        DispatchMessageW(&msg);
    }
}

unsafe fn run(post: &Post) -> Result<()> {
    let mut scene = Scene::new()?;
    let mut pane = Pane::default();
    let (mut busy, mut last) = (false, Instant::now());
    // Под каким окном стоим; None — спрятаны.
    let mut placed: Option<isize> = None;
    loop {
        if busy {
            let _ = DwmFlush();
            // Без картинки на экране кадров не дождаться: не крутимся вхолостую.
            if last.elapsed() < Duration::from_millis(2) {
                std::thread::sleep(Duration::from_millis(4));
            }
        } else {
            MsgWaitForMultipleObjectsEx(Some(&[post.bell()]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
        listen();
        let wish = *post.read();
        if wish.quit {
            return Ok(());
        }
        // Первый кадр после покоя: сколько мы спали, к движению не относится.
        let passed = if busy { last.elapsed().as_secs_f32().clamp(0.001, 0.04) } else { 1.0 / 75.0 };
        last = Instant::now();
        let step = if wish.motion.on { passed * wish.motion.speed } else { 0.0 };
        busy = pane.follow(wish.goal.map(|g| g.area), step, wish.motion.bounce * 0.55);
        if let Some(g) = wish.goal {
            scene.dress(g.color, g.radius)?;
        }
        if pane.light <= 0.0 {
            if placed.take().is_some() {
                scene.stage.lower();
            }
            // Прятаться больше неоткуда: пружины доедут, когда покажут снова.
            busy = false;
            continue;
        }
        scene.pose(pane.area(), pane.light)?;
        if wish.goal.is_some() && placed != Some(wish.under) {
            scene.stage.raise(wish.under)?;
            placed = Some(wish.under);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::{IntSize, Pixmap};
    use windows::core::w;
    use windows::Win32::Foundation::{BOOL, FILETIME, HWND, LPARAM, LRESULT, RECT, TRUE, WPARAM};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{GetCurrentProcessId, GetThreadTimes};

    const STEP: f32 = 1.0 / 75.0;

    #[test]
    fn the_pane_grows_glides_and_fades() {
        let (a, b) = (Area::new(100.0, 50.0, 800.0, 600.0), Area::new(1000.0, 50.0, 800.0, 300.0));
        for bounce in [0.0, 0.2, 0.55] {
            let mut p = Pane::default();
            assert!(p.follow(Some(a), STEP, bounce));
            // Начинает почти на месте, чуть меньше и почти прозрачной.
            assert!(p.light < 0.3 && p.area().w < 800.0 && p.area().w > 700.0, "{p:?}");
            let frames = (0..300).take_while(|_| p.follow(Some(a), STEP, bounce)).count();
            assert!((10..90).contains(&frames), "{bounce} {frames}");
            assert_eq!((p.area(), p.light), (a, 1.0));
            // На пути к соседу вытягивается, а не прыгает.
            let mut widest = 0.0f32;
            let mut was = p.area();
            let mut frames = 0;
            while p.follow(Some(b), STEP, bounce) && frames < 300 {
                let now = p.area();
                assert!((now.x - was.x).abs() < 200.0 && now.w > 100.0, "{bounce} {was:?} {now:?}");
                widest = widest.max(now.w);
                (was, frames) = (now, frames + 1);
            }
            assert!(frames < 90 && p.area() == b, "{bounce} {frames}");
            assert!(widest > 900.0, "{widest}");
            // Гаснет на месте.
            let frames = (0..300).take_while(|_| p.follow(None, STEP, bounce)).count();
            assert!((10..60).contains(&frames) && p.light == 0.0 && p.area() == b, "{bounce} {frames}");
            // После паузы не едет со старого места, а появляется сразу на новом.
            p.follow(Some(a), STEP, bounce);
            assert!((p.area().x - a.x).abs() < 30.0, "{p:?}");
        }
    }

    #[test]
    fn without_animations_the_pane_just_jumps() {
        let mut p = Pane::default();
        for a in [Area::new(1.0, 2.0, 300.0, 400.0), Area::new(-500.0, 9.0, 30.0, 40.0)] {
            p.follow(Some(a), 0.0, 0.5);
            assert_eq!((p.area(), p.light), (a, 1.0));
        }
        p.follow(None, 0.0, 0.5);
        assert_eq!(p.light, 0.0);
    }

    #[test]
    fn the_rim_is_put_together_without_gaps() {
        for (side, corner) in [(60.0, 22.0), (90.0, 37.0)] {
            for len in [1000.0, 60.5, 30.0, 2.0] {
                let s = strips(side, corner, -7.0, len);
                assert_eq!(s.iter().map(|p| p.1).sum::<f32>(), side);
                assert!((s.iter().map(|p| p.3).sum::<f32>() - len).abs() < 0.001 && s.iter().all(|p| p.3 >= 0.0), "{s:?}");
                assert!(s.windows(2).all(|p| (p[0].2 + p[0].3 - p[1].2).abs() < 0.001 && p[0].0 + p[0].1 == p[1].0), "{s:?}");
            }
        }
        for (radius, scale) in [(0.0, 1.0), (8.0, 1.0), (12.0, 1.5), (30.0, 2.0)] {
            let (p, corner) = rim(Rgb(120, 80, 250), radius, scale);
            assert_eq!(p.dots.len(), (p.width * p.height * 4) as usize);
            let alpha = |x: u32, y: u32| p.dots[((y * p.width + x) * 4 + 3) as usize];
            let (half, halo) = (p.width / 2, (HALO * scale).ceil() as u32);
            // Снаружи пусто, на краю кромка, и вдоль стороны она одинаковая: её можно тянуть.
            assert!(alpha(0, 0) == 0 && alpha(half, 0) <= 2 && alpha(half, halo + 1) > 200, "{radius} {scale}");
            for y in 0..p.height {
                assert_eq!(alpha(corner - 1, y), alpha(half, y), "{radius} {scale} {y}");
                assert_eq!(alpha(y, corner - 1), alpha(y, half), "{radius} {scale} {y}");
            }
        }
    }
    unsafe extern "system" fn plain(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        DefWindowProcW(hwnd, msg, w, l)
    }

    /// Окно за краем экрана, которое будто бы тащат.
    unsafe fn dragged() -> HWND {
        let instance = GetModuleHandleW(None).unwrap();
        let class = WNDCLASSW { lpfnWndProc: Some(plain), hInstance: instance.into(), lpszClassName: w!("QuintexHintTest"), ..Default::default() };
        RegisterClassW(&class);
        let h = CreateWindowExW(WS_EX_APPWINDOW | WS_EX_NOACTIVATE, class.lpszClassName, w!(""), WS_OVERLAPPEDWINDOW, -4600, 160, 500, 300, None, None, instance, None).unwrap();
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        h
    }

    /// Окно подсветки: другой сцены в этом процессе нет.
    fn stage() -> Option<HWND> {
        unsafe extern "system" fn look(hwnd: HWND, found: LPARAM) -> BOOL {
            let mut process = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process == GetCurrentProcessId() && crate::stage::class_of(hwnd) == "QuintexStage" {
                *(found.0 as *mut Option<HWND>) = Some(hwnd);
            }
            TRUE
        }
        let mut found = None;
        let _ = unsafe { EnumWindows(Some(look), LPARAM(&mut found as *mut Option<HWND> as isize)) };
        found
    }

    /// Что видеокарта нарисовала в окне: RGBA.
    unsafe fn shot(hwnd: HWND) -> Pixmap {
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).unwrap();
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let dc = CreateCompatibleDC(None);
        let header = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(dc, &BITMAPINFO { bmiHeader: header, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let old = SelectObject(dc, bitmap);
        assert!(PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(2)).as_bool());
        let _ = GdiFlush();
        let mut data = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(dc);
        data.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
        Pixmap::from_vec(data, IntSize::from_wh(w as u32, h as u32).unwrap()).unwrap()
    }

    /// То же самое, посчитанное без видеокарты: цвет с предумноженной прозрачностью для каждой точки сцены.
    fn painted(a: Area, color: Rgb, radius: f32, scale: f32) -> Pixmap {
        let (glass, (edge, corner)) = (film(color), rim(color, radius, scale));
        let whole = a.inset(-(HALO * scale).ceil());
        let side = edge.width as f32;
        let (columns, rows) = (strips(side, corner as f32, whole.x, whole.w), strips(side, corner as f32, whole.y, whole.h));
        let at = |all: &[(f32, f32, f32, f32); 3], v: f32| all.iter().find(|s| v >= s.2 && v < s.2 + s.3).map(|s| s.0 + (v - s.2) / s.3 * s.1);
        // Растянутую картинку видеокарта сглаживает между соседними точками.
        let smooth = |p: &Picture, u: f32, v: f32| -> [f32; 4] {
            let (u, v) = ((u - 0.5).clamp(0.0, p.width as f32 - 1.0), (v - 0.5).clamp(0.0, p.height as f32 - 1.0));
            let dot = |x: f32, y: f32, i: usize| {
                let (x, y) = ((x as u32).min(p.width - 1), (y as u32).min(p.height - 1));
                p.dots[((y * p.width + x) * 4) as usize + i] as f32
            };
            std::array::from_fn(|i| mix(mix(dot(u, v, i), dot(u + 1.0, v, i), u.fract()), mix(dot(u, v + 1.0, i), dot(u + 1.0, v + 1.0, i), u.fract()), v.fract()))
        };
        let mut pm = Pixmap::new(1920, 1080).unwrap();
        for y in 0..1080 {
            for x in 0..1920 {
                let (sx, sy) = (x as f32 - 5000.0 + 0.5, y as f32 + 0.5);
                let mut dot = [0.0f32; 4];
                let ((cx, cy), inner) = (a.center(), a.inset(0.5));
                let (u, v) = ((sx - cx).abs() - inner.w / 2.0 + radius, (sy - cy).abs() - inner.h / 2.0 + radius);
                let covered = (0.5 - (u.max(0.0).hypot(v.max(0.0)) + u.max(v).min(0.0) - radius)).clamp(0.0, 1.0);
                if covered > 0.0 {
                    dot = smooth(&glass, 2.0, (sy - a.y) / a.h * FILM as f32).map(|v| v * covered);
                }
                if let (Some(u), Some(v)) = (at(&columns, sx), at(&rows, sy)) {
                    let top = smooth(&edge, u, v);
                    dot = std::array::from_fn(|i| top[i] + dot[i] * (1.0 - top[3] / 255.0));
                }
                let out = &mut pm.data_mut()[(y * 1920 + x) * 4..][..4];
                out.copy_from_slice(&[dot[2], dot[1], dot[0], dot[3]].map(|v| v.round() as u8));
            }
        }
        pm
    }

    /// Картинка поверх светлого и тёмного окон с текстом: так её увидит человек.
    fn over_windows(top: &Pixmap) -> Pixmap {
        let mut pm = Pixmap::new(1920, 1080).unwrap();
        for (i, p) in pm.pixels_mut().iter_mut().enumerate() {
            let (x, y) = (i % 1920, i / 1920);
            let (tile, line) = ((x / 480 + y / 540) % 2, y % 26 < 9 && x % 480 > 60 && x % 480 < 200 + (y / 26 * 71) % 230 && x % 17 > 3);
            let v = [[250, 60], [28, 190]][tile][line as usize];
            let mine = top.pixels()[i];
            let mix = |c: u8| (c as u32 + v * (255 - mine.alpha() as u32) / 255).min(255) as u8;
            *p = tiny_skia::ColorU8::from_rgba(mix(mine.red()), mix(mine.green()), mix(mine.blue()), 255).premultiply();
        }
        pm
    }

    /// На ходу плитка стоит между точками; на стыках кусков не должно быть ни просветов, ни швов.
    fn seamless(pm: &Pixmap, what: &str) {
        let bright = |x: usize, y: usize| pm.pixels()[y * 1920 + x].blue() as i32;
        let lit = |v: &dyn Fn(usize) -> i32, n: usize| ((0..n).find(|i| v(*i) > 150), (0..n).rev().find(|i| v(*i) > 150));
        let (Some(left), Some(right)) = lit(&|x| bright(x, 300), 1920) else { panic!("{what}: плитки не видно") };
        let (Some(top), Some(bottom)) = lit(&|y| bright((left + right) / 2, y), 1080) else { panic!("{what}: плитки не видно") };
        for x in left + 26..right - 26 {
            assert!((bright(x, 300) - bright(x + 1, 300)).abs() <= 3, "{what}: шов в стекле, столбец {x}");
        }
        let rim = |v: &dyn Fn(usize) -> i32, from: usize| (from.saturating_sub(2)..from + 5).map(v).max().unwrap_or(0);
        for (all, what) in [
            ((top + 12..bottom - 12).map(|y| rim(&|x| bright(x, y), left)).collect::<Vec<_>>(), "слева"),
            ((left + 12..right - 12).map(|x| rim(&|y| bright(x, y), top)).collect(), "сверху"),
        ] {
            assert!(all.windows(2).all(|p| (p[0] - p[1]).abs() <= 6), "{what}: разрыв кромки");
        }
    }

    fn keep(pm: &Pixmap, name: &str) {
        if let Some(dir) = std::env::var_os("QUINTEX_SHOTS") {
            pm.save_png(std::path::Path::new(&dir).join(name)).unwrap();
        }
    }

    fn pause(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    /// Вся подсветка на настоящей сцене за краем экрана. Картинки ложатся в папку QUINTEX_SHOTS.
    /// cargo test --profile fast --offline glows_off_screen -- --ignored --nocapture
    #[test]
    #[ignore]
    fn glows_off_screen() {
        unsafe {
            let (window, front) = (dragged(), GetForegroundWindow());
            let color = Rgb(139, 124, 255);
            let (a, b) = (Area::new(-4960.0, 40.0, 900.0, 900.0), Area::new(-4040.0, 40.0, 900.0, 440.0));
            let mut hint = Hint::new();
            let started = Instant::now();
            while stage().is_none() && started.elapsed() < Duration::from_secs(3) {
                pause(1);
            }
            println!("готова через {:.0?}", started.elapsed());
            pause(300);
            hint.below(window.0 as isize);
            let started = Instant::now();
            hint.show(a, color, 8.0, Motion::default());
            println!("вызов занял {:.1?}", started.elapsed());
            while !stage().is_some_and(|h| IsWindowVisible(h).as_bool()) && started.elapsed() < Duration::from_secs(3) {
                pause(1);
            }
            println!("на экране через {:.0?}", started.elapsed());
            let own = stage().unwrap();
            pause(500);
            let still = shot(own);
            keep(&still, "hint-still.png");
            // Стоит ровно на месте: внутри стекло, на краю кромка, за свечением пусто.
            let scale = GetDpiForSystem() as f32 / 96.0;
            let wanted = painted(a, color, 8.0, scale);
            keep(&wanted, "hint-wanted.png");
            keep(&over_windows(&wanted), "hint-over-windows.png");
            // Прозрачность снимок теряет, зато цвета на чёрном те же.
            let off: Vec<u8> = still.data().chunks_exact(4).zip(wanted.data().chunks_exact(4)).map(|(a, b)| (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap_or(0)).collect();
            let wrong: Vec<_> = (0..off.len()).filter(|i| off[*i] > 6).map(|i| (i % 1920, i / 1920)).collect();
            println!("расхождение с расчётом: худшее {:?}, заметных точек {}", off.iter().max(), wrong.len());
            assert!(wrong.len() < 60, "{:?}", &wrong[..60]);

            // Под окном, которое тащат, и выше остальных; мышь и клавиатуру не трогает.
            let mut above = GetWindow(own, GW_HWNDPREV).unwrap();
            while above != window && !IsWindowVisible(above).as_bool() {
                above = GetWindow(above, GW_HWNDPREV).unwrap();
            }
            assert_eq!(above, window);
            let style = WINDOW_EX_STYLE(GetWindowLongW(own, GWL_EXSTYLE) as u32);
            assert!(style.contains(WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_LAYERED) && !style.contains(WS_EX_TOPMOST), "{style:?}");
            assert!(GetForegroundWindow() != own && GetForegroundWindow() != window, "{front:?}");

            hint.show(b, color, 8.0, Motion::default());
            for k in 0..4 {
                pause(45);
                let way = shot(own);
                keep(&way, &format!("hint-way-{k}.png"));
                seamless(&way, &format!("кадр {k}"));
            }
            pause(700);
            keep(&shot(own), "hint-there.png");

            // Сколько стоит непрерывная езда: время процессора самого потока.
            let spent = || {
                use std::os::windows::io::AsRawHandle;
                let handle = HANDLE(hint.worker.as_ref().unwrap().1.as_raw_handle());
                let mut t = [FILETIME::default(); 4];
                let [made, gone, kernel, user] = &mut t;
                GetThreadTimes(handle, made, gone, kernel, user).unwrap();
                (kernel.dwLowDateTime + user.dwLowDateTime) as f32 / 10_000.0
            };
            let before = spent();
            for k in 0..12 {
                let to = if k % 2 == 0 { a } else { b };
                hint.worker.as_ref().unwrap().0.write(|w| w.goal = Some(Goal { area: to, color, radius: 8.0 }));
                pause(170);
            }
            println!("две секунды езды: {:.0} мс процессора", spent() - before);
            pause(700);
            let before = spent();
            pause(1000);
            println!("секунда покоя: {:.1} мс процессора", spent() - before);
            assert!(spent() - before < 1.0);

            hint.hide();
            pause(600);
            assert!(!IsWindowVisible(own).as_bool());
            hint.show(b, color, 8.0, Motion { on: false, ..Motion::default() });
            pause(80);
            assert!(IsWindowVisible(own).as_bool());
            keep(&shot(own), "hint-instant.png");
            drop(hint);
            pause(300);
            assert!(stage().is_none());
            let _ = DestroyWindow(window);
        }
    }
}
