//! Переливающаяся рамка. Фигуру и краски один раз отдаём видеокарте, дальше цвета вращает сама Windows:
//! нам для этого просыпаться не нужно.

use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use windows::core::{h, w, Interface, Result, HSTRING};
use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;

use crate::draw::Area;
use crate::palette::Rgb;
use crate::stage::still;

/// Из скольких отрезков сложен полный оборот красок.
const STEPS: usize = 48;
/// Сколько оборотов в секунду при наибольшей скорости.
pub const FASTEST: f32 = 0.4;

/// Рамка в пикселях экрана: наружный край, наружный радиус углов и толщина.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Outline {
    pub at: Area,
    pub radius: f32,
    pub width: f32,
}

/// Концы градиента в долях рамки, когда краски повёрнуты на `turn` оборота. Первый и второй цвет
/// всегда касаются противоположных углов, под каким бы углом ни шёл переход.
pub fn ends(turn: f32) -> [(f32, f32); 2] {
    let (s, c) = (turn * TAU).sin_cos();
    let reach = (s.abs() + c.abs()) / 2.0;
    [(0.5 - c * reach, 0.5 - s * reach), (0.5 + c * reach, 0.5 + s * reach)]
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, w, l)
}

/// Кусок рамки: перерисовывается только узкая полоса, а не всё, что рамка обводит.
struct Part {
    visual: ShapeVisual,
    shape: CompositionSpriteShape,
}

pub struct Ring {
    pub hwnd: HWND,
    maker: Compositor,
    _target: DesktopWindowTarget,
    /// Живёт, пока живы фигуры: через неё они попадают на экран.
    _queue: DispatcherQueueController,
    root: ContainerVisual,
    parts: Vec<Part>,
    figure: CompositionRoundedRectangleGeometry,
    brush: CompositionLinearGradientBrush,
    stops: [CompositionColorGradientStop; 2],
    colours: Option<[Rgb; 2]>,
    /// Где левый верхний угол слоя; None — слой спрятан.
    corner: Option<(i32, i32)>,
    drawn: Option<(Outline, f32)>,
    /// Над каким окном рамка встала и какое тогда было следующим: пока они те же, порядок не менялся.
    stood: (HWND, HWND),
    /// Краски повёрнуты на столько оборотов в этот миг и вращаются с такой скоростью.
    turn: (f32, Instant, f32),
}

/// Все экраны вместе.
fn everywhere() -> (i32, i32, i32, i32) {
    if cfg!(test) {
        // Проверки не должны быть видны на экране.
        return (-5000, 0, 1920, 1080);
    }
    let of = |i| unsafe { GetSystemMetrics(i) };
    (of(SM_XVIRTUALSCREEN), of(SM_YVIRTUALSCREEN), of(SM_CXVIRTUALSCREEN), of(SM_CYVIRTUALSCREEN))
}

impl Ring {
    pub unsafe fn new() -> Result<Self> {
        let options = DispatcherQueueOptions { dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32, threadType: DQTYPE_THREAD_CURRENT, apartmentType: DQTAT_COM_NONE };
        let queue = CreateDispatcherQueueController(options)?;
        let maker = Compositor::new()?;
        let brush = maker.CreateLinearGradientBrush()?;
        brush.SetMappingMode(CompositionMappingMode::Relative)?;
        let stops = [maker.CreateColorGradientStop()?, maker.CreateColorGradientStop()?];
        for (i, s) in stops.iter().enumerate() {
            s.SetOffset(i as f32)?;
            brush.ColorStops()?.Append(s)?;
        }
        let figure = maker.CreateRoundedRectangleGeometry()?;
        let root = maker.CreateContainerVisual()?;
        let mut parts = Vec::new();
        for _ in 0..4 {
            let part = Part { visual: maker.CreateShapeVisual()?, shape: maker.CreateSpriteShapeWithGeometry(&figure)? };
            part.shape.SetStrokeBrush(&brush)?;
            // Иначе у прямых углов срезан кончик.
            part.shape.SetStrokeMiterLimit(2.0)?;
            part.visual.Shapes()?.Append(&part.shape)?;
            root.Children()?.InsertAtTop(&part.visual)?;
            parts.push(part);
        }
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: w!("QuintexRing"), ..Default::default() };
        // Повторная регистрация не ошибка.
        RegisterClassW(&class);
        let style = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(style, class.lpszClassName, w!(""), WS_POPUP, 0, 0, 1, 1, None, None, instance, None)?;
        still(hwnd, true);
        // Иначе панель задач приняла бы слой во весь экран за полноэкранную программу и ушла вниз.
        let _ = SetPropW(hwnd, w!("NonRudeHWND"), HANDLE(1 as *mut _));
        let target = maker.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, true)?;
        target.SetRoot(&root)?;
        Ok(Self { hwnd, maker, _target: target, _queue: queue, root, parts, figure, brush, stops, colours: None, corner: None, drawn: None, stood: Default::default(), turn: (0.125, Instant::now(), 0.0) })
    }

    /// Ставит рамку на экран. Она стоит сразу над окном `front`, чтобы его меню и подсказки были выше неё.
    pub unsafe fn show(&mut self, front: HWND, line: Outline, opacity: f32) -> Result<()> {
        let (x, y, w, h) = everywhere();
        if self.corner != Some((x, y)) {
            SetWindowPos(self.hwnd, None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW)?;
            self.corner = Some((x, y));
            (self.drawn, self.stood) = (None, Default::default());
            self.spin()?;
        }
        self.stand_over(front);
        if self.drawn != Some((line, opacity)) {
            self.draw(line, opacity, (x as f32, y as f32))?;
            self.drawn = Some((line, opacity));
        }
        Ok(())
    }

    pub unsafe fn hide(&mut self) {
        if self.corner.take().is_some() {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            // Спрятанной рамке переливаться незачем.
            let _ = self.spin();
        }
    }

    unsafe fn stand_over(&mut self, front: HWND) {
        let topmost = |h| GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
        let above = |h| GetWindow(h, GW_HWNDPREV).unwrap_or_default();
        let (next, band) = (above(front), topmost(front));
        let level = topmost(self.hwnd) == band;
        if level && (next == self.hwnd || self.stood == (front, next)) {
            return;
        }
        let put = |after| SetWindowPos(self.hwnd, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        if !level {
            let _ = put(if band { HWND_TOPMOST } else { HWND_NOTOPMOST });
        }
        // Встать под окно программы с правами администратора нельзя: тогда пробуем то, что над ним.
        let mut at = next;
        for _ in 0..200 {
            if at == self.hwnd || !at.is_invalid() && put(at).is_ok() {
                break;
            }
            if at.is_invalid() {
                let _ = put(if band { HWND_TOPMOST } else { HWND_TOP });
                break;
            }
            at = above(at);
        }
        self.stood = (front, above(front));
    }

    fn draw(&self, line: Outline, opacity: f32, corner: (f32, f32)) -> Result<()> {
        let (at, half) = (line.at, line.width / 2.0);
        let was = self.drawn.map(|d| d.0);
        self.root.SetOffset(Vector3 { X: at.x - corner.0, Y: at.y - corner.1, Z: 0.0 })?;
        self.root.SetOpacity(opacity)?;
        if was.is_some_and(|w| (w.at.w, w.at.h, w.radius, w.width) == (at.w, at.h, line.radius, line.width)) {
            return Ok(());
        }
        // Линия рисуется по обе стороны фигуры поровну.
        let round = (line.radius - half).max(0.0);
        self.figure.SetOffset(Vector2 { X: half, Y: half })?;
        self.figure.SetSize(Vector2 { X: at.w - line.width, Y: at.h - line.width })?;
        self.figure.SetCornerRadius(Vector2 { X: round, Y: round })?;
        // Углы целиком достаются верхней и нижней полосам.
        let tall = line.radius.max(line.width).ceil().min(at.h / 2.0);
        let middle = at.h - 2.0 * tall;
        let strips = [(0.0, 0.0, at.w, tall), (0.0, at.h - tall, at.w, tall), (0.0, tall, line.width, middle), (at.w - line.width, tall, line.width, middle)];
        for (p, (x, y, w, h)) in self.parts.iter().zip(strips) {
            p.visual.SetOffset(Vector3 { X: x, Y: y, Z: 0.0 })?;
            p.visual.SetSize(Vector2 { X: w, Y: h })?;
            p.shape.SetOffset(Vector2 { X: -x, Y: -y })?;
            p.shape.SetStrokeThickness(line.width)?;
        }
        Ok(())
    }

    /// Новые цвета приходят плавно; `time` — за сколько секунд.
    pub fn paint(&mut self, colours: [Rgb; 2], time: f32) -> Result<()> {
        if self.colours == Some(colours) {
            return Ok(());
        }
        let first = self.colours.replace(colours).is_none();
        for (s, c) in self.stops.iter().zip(colours) {
            let to = Color { A: 255, R: c.0, G: c.1, B: c.2 };
            if first || time <= 0.0 {
                s.StopAnimation(h!("Color"))?;
                s.SetColor(to)?;
            } else {
                let change = self.maker.CreateColorKeyFrameAnimation()?;
                change.InsertKeyFrame(1.0, to)?;
                change.SetDuration(Duration::from_secs_f32(time).into())?;
                s.StartAnimation(h!("Color"), &change)?;
            }
        }
        Ok(())
    }

    /// Краски вращаются со скоростью `speed` оборотов в секунду; 0 — стоят.
    pub fn flow(&mut self, speed: f32) -> Result<()> {
        if self.turn.2 == speed {
            return Ok(());
        }
        // Дальше они идут с того места, где были.
        self.turn = (self.now(), Instant::now(), speed);
        self.spin()
    }

    fn now(&self) -> f32 {
        let (from, since, speed) = self.turn;
        (from + since.elapsed().as_secs_f32() * speed).fract()
    }

    fn spin(&self) -> Result<()> {
        let (from, speed) = (self.now(), self.turn.2);
        for (i, name) in [h!("StartPoint"), h!("EndPoint")].into_iter().enumerate() {
            let point = |k: usize| {
                let p = ends(from + k as f32 / STEPS as f32)[i];
                Vector2 { X: p.0, Y: p.1 }
            };
            if speed <= 0.0 || self.corner.is_none() {
                self.stop(name, point(0), i)?;
                continue;
            }
            let (round, even) = (self.maker.CreateVector2KeyFrameAnimation()?, self.maker.CreateLinearEasingFunction()?);
            for k in 0..=STEPS {
                round.InsertKeyFrameWithEasingFunction(k as f32 / STEPS as f32, point(k), &even)?;
            }
            round.SetDuration(Duration::from_secs_f32(1.0 / speed).into())?;
            round.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
            self.brush.StartAnimation(name, &round)?;
        }
        Ok(())
    }

    fn stop(&self, name: &HSTRING, at: Vector2, end: usize) -> Result<()> {
        self.brush.StopAnimation(name)?;
        if end == 0 { self.brush.SetStartPoint(at) } else { self.brush.SetEndPoint(at) }
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        unsafe {
            let _ = RemovePropW(self.hwnd, w!("NonRudeHWND"));
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
