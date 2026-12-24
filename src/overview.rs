//! Обзор: все окна разлетаются по экрану живыми копиями, клик выбирает нужное.
//! Настоящие окна на это время прячет оболочка Windows, как и в `flight`. Всё живёт в своём потоке:
//! главный цикл только просит открыть или закрыть.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tiny_skia::Pixmap;
use windows::core::{w, Interface, Result};
use windows::Foundation::Numerics::Matrix4x4;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::{ID3D11Texture2D, D3D11_BOX};
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dwm::{DwmFlush, DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentThread, SetEvent, SetThreadPriority, INFINITE, THREAD_PRIORITY_HIGHEST};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT, VK_ESCAPE};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::blocks::dock::process_path;
use crate::draw::Area;
use crate::flight::Pace;
use crate::icon::Icon;
use crate::motion::{self, Spring};
use crate::palette::Palette;
use crate::preset::{self, Corner, Motion};
use crate::stage::*;
use crate::{apps, label, spread};

/// Класс окна, которое ловит мышь под копиями.
pub const CLASS: &str = "QuintexOverview";

/// За сколько секунд окна разлетаются и возвращаются.
const OPENING: f32 = 0.36;
const CLOSING: f32 = 0.22;
/// Насколько темнеет всё остальное.
const SHADE: f32 = 0.45;
/// Отступ от краёв экрана, просвет между окнами, скругление и ободок, логические точки.
const EDGE: f32 = 40.0;
const GAP: f32 = 34.0;
const ROUND: f32 = 10.0;
const RING: f32 = 3.0;
/// Самая широкая подпись.
const LABEL: f32 = 420.0;
/// Как часто смотрим, не появились ли новые окна, пока всё стоит.
const LOOK: Duration = Duration::from_millis(250);
/// Сколько у показанного окна выключены собственные анимации Windows.
const CALM: Duration = Duration::from_millis(400);
/// Программа, которую попросили закрыться, могла задать вопрос прямо в своём окне: оно снова яркое.
const PATIENCE: Duration = Duration::from_millis(1500);
const HOT_ESCAPE: i32 = 1;

/// Что главный цикл сообщает потоку.
#[derive(Debug, Clone, Copy)]
struct Plan {
    on: bool,
    speed: f32,
    bounce: f32,
    palette: Palette,
    /// Окно дока: оно остаётся поверх обзора.
    dock: isize,
    /// Во весь экран игра или видео: не вмешиваемся.
    asleep: bool,
}

struct Wire {
    plan: Mutex<Plan>,
    /// Сколько раз попросили открыть или закрыть.
    calls: AtomicU32,
    stop: AtomicBool,
    /// Событие Windows: будит поток.
    bell: isize,
    /// Проверки показывают окна только этого процесса; 0 — всех.
    only: u32,
}

impl Wire {
    fn new(only: u32) -> Self {
        let plan = Plan { on: true, speed: 1.0, bounce: 0.0, palette: Palette::default(), dock: 0, asleep: false };
        let bell = unsafe { CreateEventW(None, false, false, None) }.map_or(0, |h| h.0 as isize);
        Self { plan: Mutex::new(plan), calls: AtomicU32::new(0), stop: AtomicBool::new(false), bell, only }
    }

    fn plan(&self) -> MutexGuard<'_, Plan> {
        self.plan.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ring(&self) {
        let _ = unsafe { SetEvent(HANDLE(self.bell as *mut _)) };
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(HANDLE(self.bell as *mut _)) };
    }
}

pub struct Overview {
    wire: Arc<Wire>,
    thread: Option<JoinHandle<()>>,
}

impl Default for Overview {
    fn default() -> Self {
        Self { wire: Arc::new(Wire::new(0)), thread: None }
    }
}

impl Overview {
    /// Раз в полсекунды из главного цикла. `dock` — окно дока, 0 — его нет.
    pub fn set(&mut self, config: preset::Overview, motion: Motion, palette: Palette, dock: isize, asleep: bool) {
        *self.wire.plan() = Plan { on: motion.on, speed: motion.speed, bounce: motion.bounce, palette, dock, asleep };
        // Сцену готовим заранее: иначе первое открытие ждало бы видеокарту.
        if self.thread.is_none() && (config.button && dock != 0 || config.corner != Corner::Off) {
            self.start();
        }
    }

    /// Открывает обзор, а открытый закрывает.
    pub fn open(&mut self) {
        if !self.running() {
            self.start();
        }
        self.wire.calls.fetch_add(1, Relaxed);
        self.wire.ring();
    }

    /// Поток жив: после сбоя кто-то должен показать спрятанные им окна.
    pub fn running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    fn start(&mut self) {
        if crate::system::build() < 22000 || self.wire.bell == 0 {
            return;
        }
        let wire = self.wire.clone();
        self.thread = Some(std::thread::spawn(move || {
            if let Err(e) = unsafe { watch(wire) } {
                note(|| format!("нет обзора: {e}"));
            }
        }));
    }
}

impl Drop for Overview {
    fn drop(&mut self) {
        self.wire.stop.store(true, Relaxed);
        self.wire.ring();
        // Поток возвращает окна на экран. Если explorer завис, выход из программы ждать его не должен.
        let started = Instant::now();
        while self.running() && started.elapsed() < Duration::from_millis(1500) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

unsafe fn watch(wire: Arc<Wire>) -> Result<()> {
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    let mut show = Show::new(wire.clone())?;
    while !wire.stop.load(Relaxed) {
        show.turn()?;
    }
    Ok(())
}

/// Готовая картинка на видеокарте: её может показывать сколько угодно слоёв.
struct Ink {
    surface: IDCompositionSurface,
    size: (f32, f32),
}

impl Ink {
    unsafe fn new(stage: &Stage, pm: &Pixmap) -> Result<Self> {
        let (w, h) = (pm.width(), pm.height());
        let surface = stage.device.CreateSurface(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
        let mut at = POINT::default();
        let texture: ID3D11Texture2D = surface.BeginDraw(None, &mut at)?;
        let mut data = pm.data().to_vec();
        data.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
        let (x, y) = (at.x as u32, at.y as u32);
        let place = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
        texture.GetDevice()?.GetImmediateContext()?.UpdateSubresource(&texture, 0, Some(&place), data.as_ptr().cast(), w * 4, 0);
        surface.EndDraw()?;
        Ok(Self { surface, size: (w as f32, h as f32) })
    }

    /// Сплошной цвет.
    unsafe fn plain(stage: &Stage, c: crate::palette::Rgb) -> Result<Self> {
        let mut pm = Pixmap::new(8, 8).ok_or(windows::core::Error::from(E_FAIL))?;
        pm.fill(tiny_skia::Color::from_rgba8(c.0, c.1, c.2, 255));
        Self::new(stage, &pm)
    }
}

/// Картинка на сцене.
struct Sticker {
    visual: IDCompositionVisual3,
    size: (f32, f32),
}

impl Sticker {
    unsafe fn new(stage: &Stage, ink: &Ink) -> Result<Self> {
        let visual: IDCompositionVisual3 = stage.device.CreateVisual()?.cast()?;
        visual.SetContent(&ink.surface)?;
        visual.SetOpacity2(0.0)?;
        Ok(Self { visual, size: ink.size })
    }

    unsafe fn pose(&self, to: Area, opacity: f32) -> Result<()> {
        let corners = [(to.x, to.y), (to.x + to.w, to.y), (to.x + to.w, to.y + to.h), (to.x, to.y + to.h)];
        let m = quad(Area::new(0.0, 0.0, self.size.0, self.size.1), corners);
        self.visual.SetTransform2((&m as *const Matrix4x4).cast())?;
        self.visual.SetOpacity2(opacity)
    }
}

/// Скруглённая рамка, за которую содержимое не выходит.
struct Frame(IDCompositionRectangleClip);

impl Frame {
    unsafe fn new(stage: &Stage, on: &IDCompositionVisual3) -> Result<Self> {
        let clip = stage.device.CreateRectangleClip()?;
        on.SetClip(&clip)?;
        Ok(Self(clip))
    }

    unsafe fn pose(&self, a: Area, r: f32) -> Result<()> {
        let c = &self.0;
        c.SetLeft2(a.x)?;
        c.SetTop2(a.y)?;
        c.SetRight2(a.x + a.w)?;
        c.SetBottom2(a.y + a.h)?;
        c.SetTopLeftRadiusX2(r)?;
        c.SetTopLeftRadiusY2(r)?;
        c.SetTopRightRadiusX2(r)?;
        c.SetTopRightRadiusY2(r)?;
        c.SetBottomLeftRadiusX2(r)?;
        c.SetBottomLeftRadiusY2(r)?;
        c.SetBottomRightRadiusX2(r)?;
        c.SetBottomRightRadiusY2(r)
    }
}

/// Прячет и показывает настоящие окна. Explorer отвечает за 3 мс, а иногда и за 80, поэтому просим его
/// из отдельного потока: движение его не ждёт.
struct Hands {
    ask: Sender<(isize, bool)>,
    done: Receiver<(isize, bool, bool)>,
    /// Окна, про которые ответа ещё нет.
    owed: Vec<isize>,
}

impl Hands {
    fn new() -> Self {
        let ((ask, asks), (tell, done)) = (channel::<(isize, bool)>(), channel());
        std::thread::spawn(move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            let mut shell = unsafe { Shell::connect() }.ok();
            for (hwnd, on) in asks {
                let h = window(hwnd);
                let cloak = |s: &Option<Shell>| s.as_ref().is_some_and(|s| unsafe { s.cloak(h, on) }.is_ok());
                let mut ok = cloak(&shell);
                if !ok && unsafe { IsWindow(h) }.as_bool() {
                    // Explorer перезапустился.
                    shell = unsafe { Shell::connect() }.ok();
                    ok = cloak(&shell);
                }
                if tell.send((hwnd, on, ok)).is_err() {
                    return;
                }
            }
        });
        Self { ask, done, owed: Vec::new() }
    }

    fn cloak(&mut self, hwnd: isize, on: bool) {
        if self.ask.send((hwnd, on)).is_ok() {
            self.owed.push(hwnd);
        }
    }

    /// Ответы: окно, прятали ли его, вышло ли. Если про окно успели попросить ещё раз, важен только последний.
    fn told(&mut self) -> Vec<(isize, bool, bool)> {
        let all: Vec<_> = self.done.try_iter().collect();
        all.into_iter().filter(|(hwnd, ..)| self.settle(*hwnd)).collect()
    }

    fn settle(&mut self, hwnd: isize) -> bool {
        if let Some(i) = self.owed.iter().position(|h| *h == hwnd) {
            self.owed.remove(i);
        }
        !self.owed.contains(&hwnd)
    }

    /// Дожидается всех ответов.
    fn finish(&mut self) -> Vec<(isize, bool, bool)> {
        let mut last = Vec::new();
        while !self.owed.is_empty() {
            let Ok(one) = self.done.recv() else { break };
            if self.settle(one.0) {
                last.push(one);
            }
        }
        last
    }
}

/// Что с настоящим окном.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Veil {
    Shown,
    Hiding,
    Hidden,
    Showing,
}

/// Место окна на рабочем столе: вместе с невидимыми краями, за которые его растягивают, и без них.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Home {
    window: Area,
    frame: Area,
}

fn area(r: RECT) -> Area {
    Area::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32)
}

impl Home {
    unsafe fn of(h: HWND) -> Option<Self> {
        if IsIconic(h).as_bool() {
            return Self::folded(h);
        }
        let window = place(h)?;
        let mut r = RECT::default();
        let known = DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, (&mut r as *mut RECT).cast(), std::mem::size_of::<RECT>() as u32);
        let frame = area(r);
        Some(Self { window, frame: if known.is_ok() && frame.w > 1.0 && frame.h > 1.0 { frame } else { window } })
    }

    /// Куда свёрнутое окно вернётся.
    unsafe fn folded(h: HWND) -> Option<Self> {
        let mut p = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        GetWindowPlacement(h, &mut p).ok()?;
        let screen = Screen::of(h);
        let dpi = (screen.scale * 96.0).round() as u32;
        let edge = (GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)) as f32;
        if p.flags.contains(WPF_RESTORETOMAXIMIZED) {
            return Some(Self { window: screen.work.inset(-edge), frame: screen.work });
        }
        let window = area(p.rcNormalPosition);
        let hidden = if GetWindowLongW(h, GWL_STYLE) as u32 & WS_THICKFRAME.0 != 0 { edge - 1.0 } else { 0.0 };
        let frame = Area::new(window.x + hidden, window.y, window.w - 2.0 * hidden, window.h - hidden);
        (window.w >= SMALLEST.0 && window.h >= SMALLEST.1).then_some(Self { window, frame })
    }
}

/// Куда ложится вся картинка окна, если его видимая часть занимает `to`.
fn stretched(home: Home, to: Area) -> Area {
    let k = to.w / home.frame.w.max(1.0);
    Area::new(to.x - (home.frame.x - home.window.x) * k, to.y - (home.frame.y - home.window.y) * k, home.window.w * k, home.window.h * k)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Screen {
    id: isize,
    /// Без панели задач и всего, что держит место у краёв.
    work: Area,
    scale: f32,
}

impl Screen {
    unsafe fn of(h: HWND) -> Self {
        if cfg!(test) {
            return Self { id: 0, work: Area::new(-5000.0, 0.0, 1920.0, 1032.0), scale: 1.0 };
        }
        let monitor = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mut dpi, mut same) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
        Self { id: monitor.0 as isize, work: area(info.rcWork), scale: dpi as f32 / 96.0 }
    }

    /// Место под окна. Док без зарезервированного места стоит прямо поверх рабочей области.
    fn room(&self, dock: Option<Area>) -> Area {
        // Верх окна дока — пустота под подпись значка.
        const SPARE: f32 = 36.0;
        let mut a = self.work;
        if let Some(d) = dock.filter(|d| d.x < a.x + a.w && d.x + d.w > a.x && d.center().1 > a.center().1) {
            a.h = a.h.min((d.y + SPARE * self.scale - a.y).max(a.h * 0.5));
        }
        a.inset(EDGE * self.scale)
    }
}

/// Делит место: обычные окна сверху, свёрнутые отдельной полосой под ними и мельче.
fn shared(room: Area, gap: f32, normal: usize, low: usize) -> (Area, Area) {
    if normal == 0 || low == 0 {
        return (room, room);
    }
    let part = 0.14 + 0.3 * low as f32 / (normal + low) as f32;
    let strip = (room.h * part).floor();
    let top = Area { h: room.h - strip - gap * 1.4, ..room };
    (top, Area { y: room.y + room.h - strip, h: strip, ..room })
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Over {
    #[default]
    Nothing,
    Window(isize),
    Cross(isize),
}

impl Over {
    fn window(self) -> Option<isize> {
        match self {
            Over::Nothing => None,
            Over::Window(h) | Over::Cross(h) => Some(h),
        }
    }
}

/// Место крестика у окна, занимающего `a`: правый верхний угол.
fn cross(a: Area, side: f32) -> Area {
    Area::new(a.x + a.w - side * 0.62, a.y - side * 0.38, side, side)
}

/// Что под точкой. Крестик есть только у окна, на которое уже навели, и немного выходит за его край.
fn hit(mut tiles: impl Iterator<Item = (isize, Area, f32)> + Clone, (x, y): Point, over: Over) -> Over {
    if tiles.clone().any(|(h, a, side)| Some(h) == over.window() && cross(a, side).contains(x, y)) {
        return over.window().map_or(Over::Nothing, Over::Cross);
    }
    tiles.find(|(_, a, _)| a.contains(x, y)).map_or(Over::Nothing, |(h, ..)| Over::Window(h))
}

/// Окно в обзоре.
struct Tile {
    hwnd: isize,
    double: Double,
    /// Всё, что относится к окну: ободок, копия, подпись, крестик.
    pack: IDCompositionVisual3,
    ring: IDCompositionVisual3,
    around: Frame,
    inside: Frame,
    home: Home,
    screen: Screen,
    /// Место в обзоре.
    slot: Area,
    /// Середина видимой части и её ширина.
    at: [Spring; 3],
    /// Свёрнуто: на рабочем столе его нет, поэтому оно не летит, а проявляется.
    low: bool,
    veil: Veil,
    /// Свёрнутое окно выбрали: с какого мига оно разворачивается.
    returned: Option<Instant>,
    shown: f32,
    lit: f32,
    tag: Option<Sticker>,
    crosses: Option<[Sticker; 2]>,
    hot: f32,
    /// Попросили закрыться.
    asked: Option<Instant>,
    moving: bool,
}

/// Размер кнопки «закрыть» на экране обычной плотности.
const CROSS: f32 = 30.0;

impl Tile {
    fn stand(&mut self, a: Area) {
        let (x, y) = a.center();
        self.at = [Spring::new(x), Spring::new(y), Spring::new(a.w)];
    }

    /// Ведёт окно туда, где ему сейчас место. true — ещё движется.
    fn follow(&mut self, open: bool, over: Over, step: f32, bounce: f32) -> bool {
        let to = match (open, self.low) {
            (false, true) => self.slot.inset(self.slot.w * 0.05),
            // Ещё не спрятанное окно не трогается с места: под копией видно его само.
            (true, false) if self.veil != Veil::Hidden => self.home.frame,
            (false, false) => self.home.frame,
            _ => self.slot,
        };
        // Пока копии не встали на место, мышь занята: последние полточки пути закрывающемуся обзору не нужны.
        let (time, bounce, rest) = if open { (OPENING, bounce * 0.5, 0.2) } else { (CLOSING, 0.0, 0.5) };
        let ((x, y), mut busy) = (to.center(), false);
        for (s, to) in self.at.iter_mut().zip([x, y, to.w]) {
            busy |= s.follow(to, step, time, bounce, rest);
        }
        self.moving = busy;
        let mut toward = |v: &mut f32, to: f32, time: f32| {
            busy |= *v != to;
            *v = motion::ease(*v, to, step, time);
        };
        let waits = if self.asked.is_some() { 0.45 } else { 1.0 };
        toward(&mut self.shown, if self.low && !open { 0.0 } else { waits }, 0.06);
        let lit = open && over.window() == Some(self.hwnd);
        toward(&mut self.lit, if lit { 1.0 } else { 0.0 }, if lit { 0.045 } else { 0.10 });
        toward(&mut self.hot, if over == Over::Cross(self.hwnd) { 1.0 } else { 0.0 }, 0.045);
        busy
    }

    /// Видимая часть окна на экране.
    fn seen(&self) -> Area {
        let w = self.at[2].at * (1.0 + 0.03 * self.lit);
        let h = w * self.home.frame.h / self.home.frame.w.max(1.0);
        Area::new(self.at[0].at - w / 2.0, self.at[1].at - h / 2.0, w, h)
    }

    /// `part` — насколько обзор раскрыт.
    unsafe fn pose(&self, part: f32) -> Result<()> {
        let (a, scale) = (self.seen(), self.screen.scale);
        let whole = stretched(self.home, a);
        self.double.pose(self.shown, |u, v| (whole.x + whole.w * u, whole.y + whole.h * v))?;
        // У себя дома копия обязана совпасть с окном точка в точку, поэтому углы скругляются только в пути.
        let round = ROUND * scale * part;
        self.inside.pose(a, round)?;
        self.around.pose(a.inset(-RING * scale), round + RING * scale)?;
        self.ring.SetOpacity2(self.lit)?;
        if let Some(t) = &self.tag {
            let (w, h) = t.size;
            let work = self.screen.work;
            let x = (a.center().0 - w / 2.0).clamp(work.x, (work.x + work.w - w).max(work.x));
            let y = (a.y + a.h - h * 0.4 + 8.0 * scale * (1.0 - self.lit)).min(work.y + work.h - h);
            t.pose(Area::new(x.round(), y.round(), w, h), self.lit)?;
        }
        if let Some([calm, hot]) = &self.crosses {
            let at = cross(a, CROSS * scale);
            calm.pose(at, self.lit)?;
            hot.pose(at, self.lit * self.hot)?;
        }
        Ok(())
    }
}

/// Картинки, которые готовятся в стороне: чужая программа может отдавать значок долго.
enum News {
    Crosses([Pixmap; 2]),
    Tag(isize, Pixmap),
}

fn title(h: HWND) -> String {
    let mut text = [0u16; 256];
    // Обычный GetWindowText ждал бы ответа от нашего же главного потока.
    let n = unsafe { InternalGetWindowText(h, &mut text) }.max(0) as usize;
    String::from_utf16_lossy(&text[..n])
}

fn icon(h: HWND) -> Option<Pixmap> {
    let app = || unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(h).ok()?;
        let id = store.GetValue(&PKEY_AppUserModel_ID).ok()?.to_string();
        if id.is_empty() { None } else { apps::picture(&format!("shell:AppsFolder\\{id}")) }
    };
    let program = || {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        apps::picture(&process_path(pid))
    };
    app().or_else(program).map(|p| Icon::new(p).at(64.0).clone())
}

fn describe(windows: Vec<(isize, f32)>, palette: Palette, to: Sender<News>) {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let dense = windows.iter().fold(1.0f32, |a, w| a.max(w.1));
    let mut going = to.send(News::Crosses([false, true].map(|hot| label::cross(palette, dense, hot)))).is_ok();
    for (hwnd, scale) in windows {
        // Обзор уже закрыли.
        if !going {
            return;
        }
        let h = window(hwnd);
        going = to.send(News::Tag(hwnd, label::draw(&title(h), icon(h).as_ref(), palette, scale, LABEL))).is_ok();
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        // Alt не должен открывать системное меню.
        WM_SYSCOMMAND if (w.0 & 0xfff0) == SC_KEYMENU as usize => LRESULT(0),
        // Щелчок не поднимает это окно над доком.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // Alt+F4 и смена разрешения — то же, что Esc.
        WM_CLOSE | WM_DISPLAYCHANGE => {
            let _ = PostMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

/// Пустое окно во весь экран сразу под копиями: ловит мышь и клавиатуру, чтобы они не достались окнам ниже.
unsafe fn catcher() -> Result<HWND> {
    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance.into(),
        lpszClassName: w!("QuintexOverview"),
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        ..Default::default()
    };
    RegisterClassW(&class);
    let mut style = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
    if cfg!(test) {
        // Проверки не должны забрать фокус у пользователя.
        style |= WS_EX_NOACTIVATE;
    }
    let hwnd = CreateWindowExW(style, class.lpszClassName, w!(""), WS_POPUP, 0, 0, 1, 1, None, None, instance, None)?;
    still(hwnd, true);
    Ok(hwnd)
}

struct Show {
    wire: Arc<Wire>,
    hands: Hands,
    stage: Stage,
    catcher: HWND,
    shade: Sticker,
    /// Слой с окнами: внизу — самое нижнее.
    layer: IDCompositionVisual3,
    /// Сверху вниз.
    tiles: Vec<Tile>,
    /// Что-то на экране; раскрыт или уже закрывается; ещё движется.
    up: bool,
    open: bool,
    busy: bool,
    /// Насколько раскрыт, 0..1.
    part: f32,
    ring: Option<(Palette, Ink)>,
    crosses: Option<[Ink; 2]>,
    news: Option<Receiver<News>>,
    mouse: Option<Point>,
    over: Over,
    pressed: Option<Over>,
    /// Какое окно было активно до обзора и какое сейчас.
    before: isize,
    front: isize,
    /// Клавиатуру нам не дали: Esc ловим отдельно.
    hot: bool,
    /// Окна, которые спрятать не вышло: больше не пробуем.
    refused: Vec<isize>,
    /// Окна, которым пора вернуть собственные анимации Windows, и те, что вернуть на экран пока не вышло.
    calm: Vec<(Instant, isize)>,
    stuck: Vec<isize>,
    opened: Instant,
    looked: Instant,
    last: Instant,
    /// Сколько кадров настоящие окна уже показаны под копиями.
    landed: u32,
    pace: Pace,
    /// Самый долгий кадр: сколько в нём заняла наша работа без ожидания экрана.
    work: Duration,
}

impl Show {
    unsafe fn new(wire: Arc<Wire>) -> Result<Self> {
        let stage = Stage::new()?;
        let shade = Sticker::new(&stage, &Ink::plain(&stage, crate::palette::Rgb(0, 0, 0))?)?;
        let layer: IDCompositionVisual3 = stage.device.CreateVisual()?.cast()?;
        stage.root.AddVisual(&shade.visual, true, None)?;
        stage.root.AddVisual(&layer, true, &shade.visual)?;
        let now = Instant::now();
        Ok(Self {
            wire,
            hands: Hands::new(),
            catcher: catcher()?,
            shade,
            layer,
            stage,
            tiles: Vec::new(),
            up: false,
            open: false,
            busy: false,
            part: 0.0,
            ring: None,
            crosses: None,
            news: None,
            mouse: None,
            over: Over::Nothing,
            pressed: None,
            before: 0,
            front: 0,
            hot: false,
            refused: Vec::new(),
            calm: Vec::new(),
            stuck: Vec::new(),
            opened: now,
            looked: now,
            last: now,
            landed: 0,
            pace: Pace::new(),
            work: Duration::ZERO,
        })
    }

    /// Делать нечего, пока не позовут.
    fn quiet(&self) -> bool {
        !self.up && self.calm.is_empty() && self.stuck.is_empty() && self.hands.owed.is_empty()
    }

    /// Ждёт следующего кадра или события и отрабатывает его.
    unsafe fn turn(&mut self) -> Result<()> {
        let running = self.busy;
        if running {
            let _ = DwmFlush();
            // Без картинки на экране кадров не дождаться: не крутимся вхолостую.
            if self.last.elapsed() < Duration::from_millis(2) {
                std::thread::sleep(Duration::from_millis(4));
            }
        } else {
            let quiet = self.quiet();
            let bell = [HANDLE(self.wire.bell as *mut _)];
            MsgWaitForMultipleObjectsEx(Some(&bell), if quiet { INFINITE } else { 100 }, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
        self.listen();
        self.hear();
        if self.wire.calls.swap(0, Relaxed) % 2 == 1 {
            self.toggle()?;
        }
        if self.up {
            let step = if running { self.last.elapsed().as_secs_f32().clamp(0.001, 0.04) } else { 0.012 };
            self.last = Instant::now();
            self.frame(step)?;
            self.work = self.work.max(self.last.elapsed());
        }
        self.rest();
        Ok(())
    }

    unsafe fn listen(&mut self) {
        crate::system::awake();
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let own = msg.hwnd == self.catcher;
            match msg.message {
                WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP if own => {
                    let mut corner = POINT { x: (msg.lParam.0 & 0xffff) as i16 as i32, y: (msg.lParam.0 >> 16 & 0xffff) as i16 as i32 };
                    let _ = windows::Win32::Graphics::Gdi::ClientToScreen(self.catcher, &mut corner);
                    self.pointed(msg.message, (corner.x as f32, corner.y as f32));
                }
                WM_KEYDOWN if own && msg.wParam.0 == VK_ESCAPE.0 as usize => self.leave(None, true),
                WM_HOTKEY => self.leave(None, true),
                _ => {
                    DispatchMessageW(&msg);
                }
            }
        }
    }

    unsafe fn pointed(&mut self, message: u32, at: Point) {
        self.mouse = Some(at);
        self.aim();
        match message {
            WM_LBUTTONDOWN => self.pressed = Some(self.over),
            WM_LBUTTONUP if self.pressed.take() == Some(self.over) && self.open => match self.over {
                Over::Nothing => self.leave(None, true),
                Over::Window(h) => self.leave(Some(h), true),
                Over::Cross(h) => self.ask(h),
            },
            _ => {}
        }
    }

    /// Что сейчас под мышью.
    unsafe fn aim(&mut self) {
        if !cfg!(test) {
            // Мышь ушла на док: окно под ним подсвечивать незачем.
            let mut c = POINT::default();
            if GetCursorPos(&mut c).is_err() || WindowFromPoint(c) != self.catcher {
                self.mouse = None;
            }
        }
        let tiles = self.tiles.iter().map(|t| (t.hwnd, t.slot, CROSS * t.screen.scale));
        let over = self.mouse.filter(|_| self.open).map_or(Over::Nothing, |at| hit(tiles, at, self.over));
        self.busy |= over != self.over;
        self.over = over;
    }

    /// Просит программу закрыть окно: так же, как крестик в его заголовке.
    unsafe fn ask(&mut self, hwnd: isize) {
        if let Some(t) = self.tiles.iter_mut().find(|t| t.hwnd == hwnd && t.asked.is_none()) {
            let _ = PostMessageW(window(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            t.asked = Some(Instant::now());
            self.busy = true;
        }
    }

    unsafe fn toggle(&mut self) -> Result<()> {
        if !self.up {
            return self.begin();
        }
        if self.open {
            self.leave(None, true);
            return Ok(());
        }
        // Передумали на полпути.
        (self.open, self.landed, self.busy) = (true, 0, true);
        (self.opened, self.front) = (Instant::now(), 0);
        self.arrange();
        self.focus();
        Ok(())
    }

    /// Обычные окна программ сверху вниз.
    unsafe fn windows(&self) -> Vec<isize> {
        unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> BOOL {
            // `list` — указатель на Vec ниже, живёт весь вызов EnumWindows.
            (*(list.0 as *mut Vec<HWND>)).push(hwnd);
            TRUE
        }
        let mut all: Vec<HWND> = Vec::new();
        let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut Vec<HWND> as isize));
        all.retain(|h| self.takes(*h));
        all.into_iter().map(|h| h.0 as isize).collect()
    }

    unsafe fn takes(&self, h: HWND) -> bool {
        if cfg!(test) {
            // Проверки не трогают ничего, кроме своих окон.
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if self.wire.only == 0 || pid != self.wire.only {
                return false;
            }
        }
        // Окна другого рабочего стола спрятаны; те, что сейчас летят в док, появятся здесь чуть позже.
        flies(h) && !cloaked(h) && holder(h) != Holder::Flight && (cfg!(test) || !title(h).is_empty())
    }

    unsafe fn begin(&mut self) -> Result<()> {
        let started = Instant::now();
        let plan = *self.wire.plan();
        let list = self.windows();
        if list.is_empty() || plan.asleep {
            return Ok(());
        }
        self.before = GetForegroundWindow().0 as isize;
        if self.ring.as_ref().is_none_or(|(p, _)| *p != plan.palette) {
            self.ring = Some((plan.palette, Ink::plain(&self.stage, plan.palette.accent)?));
        }
        self.stage.raise(plan.dock)?;
        self.refused.clear();
        for hwnd in list {
            self.adopt(hwnd, false)?;
        }
        self.arrange();
        self.stack(None)?;
        let mut r = RECT::default();
        GetWindowRect(self.stage.hwnd, &mut r)?;
        self.shade.pose(area(r).inset(-64.0), 0.0)?;
        for t in &mut self.tiles {
            // Свёрнутому лететь неоткуда: проявляется на месте.
            t.stand(if t.low { t.slot.inset(t.slot.w * 0.07) } else { t.home.frame });
            t.pose(0.0)?;
        }
        // Копии стоят ровно поверх своих окон, теперь те можно прятать.
        self.stage.device.Commit()?;
        SetWindowPos(self.catcher, self.stage.hwnd, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
        (self.up, self.open, self.busy, self.part, self.landed) = (true, true, true, 0.0, 0);
        (self.mouse, self.over, self.pressed, self.front) = (None, Over::Nothing, None, 0);
        (self.opened, self.looked, self.last, self.pace, self.work) = (started, started, Instant::now(), Pace::new(), Duration::ZERO);
        note(|| format!("обзор: окон {}, копии готовы за {:.1?}", self.tiles.len(), started.elapsed()));
        self.frame(0.012)?;
        note(|| format!("обзор: первый шаг через {:.1?}", started.elapsed()));
        self.focus();
        self.describe(self.tiles.iter().map(|t| (t.hwnd, t.screen.scale)).collect(), plan.palette);
        Ok(())
    }

    fn describe(&mut self, windows: Vec<(isize, f32)>, palette: Palette) {
        let (to, from) = channel();
        self.news = Some(from);
        std::thread::spawn(move || describe(windows, palette, to));
    }

    /// Берёт окно в обзор. `fresh` — оно открылось, когда обзор уже был на экране.
    unsafe fn adopt(&mut self, hwnd: isize, fresh: bool) -> Result<bool> {
        let h = window(hwnd);
        let Some(home) = Home::of(h) else { return Ok(false) };
        if self.refused.contains(&hwnd) || !claim(h, false) {
            return Ok(false);
        }
        self.calm.retain(|(_, c)| *c != hwnd);
        // Копию некоторых окон Windows не даёт: они просто остаются на месте.
        let Ok(double) = Double::new(&self.stage, h, (home.window.w, home.window.h), (1, 1)) else {
            disclaim(h);
            self.refused.push(hwnd);
            return Ok(false);
        };
        let layer = || self.stage.device.CreateVisual().and_then(|v| v.cast::<IDCompositionVisual3>());
        let (pack, ring) = (layer()?, layer()?);
        let (around, inside) = (Frame::new(&self.stage, &ring)?, Frame::new(&self.stage, &double.group)?);
        if let Some((_, ink)) = &self.ring {
            let color = Sticker::new(&self.stage, ink)?;
            color.pose(Area::new(-50_000.0, -50_000.0, 100_000.0, 100_000.0), 1.0)?;
            ring.AddVisual(&color.visual, true, None)?;
        }
        ring.SetOpacity2(0.0)?;
        self.stage.root.RemoveVisual(&double.group)?;
        pack.AddVisual(&ring, true, None)?;
        pack.AddVisual(&double.group, true, &ring)?;
        let low = IsIconic(h).as_bool();
        let mut tile = Tile {
            hwnd,
            double,
            pack,
            ring,
            around,
            inside,
            home,
            screen: Screen::of(h),
            slot: home.frame,
            at: Default::default(),
            low,
            veil: Veil::Shown,
            returned: None,
            shown: if low { 0.0 } else { 1.0 },
            lit: 0.0,
            tag: None,
            crosses: None,
            hot: 0.0,
            asked: None,
            moving: true,
        };
        tile.stand(home.frame);
        if fresh {
            self.tiles.insert(0, tile);
        } else {
            self.tiles.push(tile);
        }
        Ok(true)
    }

    /// Раскладывает окна, каждые на своём мониторе.
    unsafe fn arrange(&mut self) {
        let dock = self.wire.plan().dock;
        let mut r = RECT::default();
        let dock = (dock != 0 && GetWindowRect(window(dock), &mut r).is_ok()).then(|| area(r));
        let mut screens: Vec<Screen> = Vec::new();
        for t in &self.tiles {
            if !screens.iter().any(|s| s.id == t.screen.id) {
                screens.push(t.screen);
            }
        }
        for s in screens {
            let of = |low: bool| -> Vec<usize> { (0..self.tiles.len()).filter(|i| self.tiles[*i].screen.id == s.id && self.tiles[*i].low == low).collect() };
            let (normal, low) = (of(false), of(true));
            let gap = GAP * s.scale;
            let (top, strip) = shared(s.room(dock), gap, normal.len(), low.len());
            for (list, room) in [(normal, top), (low, strip)] {
                let frames: Vec<Area> = list.iter().map(|i| self.tiles[*i].home.frame).collect();
                for (i, slot) in list.into_iter().zip(spread::arrange(room, &frames, gap as i32)) {
                    let t = &mut self.tiles[i];
                    if t.low && t.shown == 0.0 {
                        t.stand(slot.inset(slot.w * 0.07));
                    }
                    t.slot = slot;
                }
            }
        }
        self.busy = true;
    }

    /// Кладёт окна друг на друга в том порядке, в каком они стоят на самом деле; `last` — поверх всех.
    unsafe fn stack(&self, last: Option<isize>) -> Result<()> {
        self.layer.RemoveAllVisuals()?;
        let mut under: Option<&IDCompositionVisual3> = None;
        let (top, rest): (Vec<&Tile>, Vec<&Tile>) = self.tiles.iter().rev().partition(|t| Some(t.hwnd) == last);
        for t in rest.into_iter().chain(top) {
            match under {
                Some(u) => self.layer.AddVisual(&t.pack, true, u)?,
                None => self.layer.AddVisual(&t.pack, true, None)?,
            }
            under = Some(&t.pack);
        }
        Ok(())
    }

    /// Забирает клавиатуру: иначе набранное досталось бы окну, которого не видно.
    unsafe fn focus(&mut self) {
        if cfg!(test) {
            return;
        }
        let _ = SetForegroundWindow(self.catcher);
        // Активное окно Windows поднимает над всеми: оно закрыло бы от мыши и док.
        let _ = SetWindowPos(self.catcher, self.stage.hwnd, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        if GetForegroundWindow() != self.catcher && !self.hot {
            self.hot = RegisterHotKey(None, HOT_ESCAPE, MOD_NOREPEAT, VK_ESCAPE.0 as u32).is_ok();
        }
    }

    /// Закрывает обзор. `to` — выбранное окно; `activate` — вывести его вперёд, а без него то, что было активно раньше.
    unsafe fn leave(&mut self, to: Option<isize>, activate: bool) {
        if !std::mem::take(&mut self.open) {
            return;
        }
        (self.landed, self.busy, self.over, self.pressed) = (0, true, Over::Nothing, None);
        if std::mem::take(&mut self.hot) {
            let _ = UnregisterHotKey(None, HOT_ESCAPE);
        }
        if let Some(i) = self.tiles.iter().position(|t| Some(t.hwnd) == to && t.low) {
            self.unfold(i);
        }
        let _ = self.stack(to);
        if activate && !cfg!(test) {
            let next = window(to.unwrap_or(self.before));
            if to.is_some() || GetForegroundWindow() == self.catcher {
                // У окна может быть открыт свой диалог: клавиатура нужна ему.
                let popup = GetLastActivePopup(next);
                let _ = SetForegroundWindow(if IsWindowVisible(popup).as_bool() { popup } else { next });
            }
        }
    }

    /// Разворачивает свёрнутое окно, не показывая его: на своё место летит копия.
    /// Само окно развернётся, когда explorer ответит, что оно спрятано.
    unsafe fn unfold(&mut self, i: usize) {
        let t = &mut self.tiles[i];
        (t.low, t.veil, t.returned) = (false, Veil::Hiding, Some(Instant::now()));
        self.hands.cloak(t.hwnd, true);
    }

    /// Разбирает ответы explorer.
    unsafe fn hear(&mut self) {
        for (hwnd, on, ok) in self.hands.told() {
            let i = self.tiles.iter().position(|t| t.hwnd == hwnd);
            if !on {
                self.revealed(hwnd, ok);
                if let Some(i) = i {
                    self.tiles[i].veil = Veil::Shown;
                }
                continue;
            }
            // Окно, которое тем временем убрали из обзора, уже попросили вернуть.
            let Some(i) = i else { continue };
            let t = &mut self.tiles[i];
            t.veil = if ok { Veil::Hidden } else { Veil::Shown };
            if t.returned.is_some() {
                let _ = ShowWindowAsync(window(hwnd), if cfg!(test) { SW_SHOWNOACTIVATE } else { SW_RESTORE });
            } else if !ok {
                self.refused.push(hwnd);
                self.discard(i);
                self.arrange();
            }
        }
    }

    /// Просит вернуть настоящее окно на экран.
    unsafe fn reveal(&mut self, hwnd: isize, returned: bool) {
        let h = window(hwnd);
        if !IsWindow(h).as_bool() {
            return;
        }
        claim(h, returned);
        // Без этого Windows показала бы появление ещё раз, уже по-своему.
        still(h, true);
        self.hands.cloak(hwnd, false);
    }

    fn revealed(&mut self, hwnd: isize, ok: bool) {
        if ok {
            self.calm.push((Instant::now() + CALM, hwnd));
        } else {
            note(|| format!("{hwnd:x}: обзор не смог вернуть окно, попробует ещё"));
            self.stuck.push(hwnd);
        }
    }

    /// Убирает окно из обзора.
    unsafe fn discard(&mut self, i: usize) {
        let t = self.tiles.remove(i);
        match t.veil {
            Veil::Hiding | Veil::Hidden => self.reveal(t.hwnd, false),
            Veil::Shown if !self.calm.iter().any(|c| c.1 == t.hwnd) => disclaim(window(t.hwnd)),
            Veil::Shown | Veil::Showing => {}
        }
        let _ = self.layer.RemoveVisual(&t.pack);
        let _ = t.pack.RemoveAllVisuals();
        t.double.remove(&self.stage);
        self.busy = true;
    }

    /// Окна, которые закрылись, свернулись или развернулись сами.
    unsafe fn sweep(&mut self) {
        let mut changed = false;
        for i in (0..self.tiles.len()).rev() {
            let t = &mut self.tiles[i];
            let h = window(t.hwnd);
            let gone = !IsWindowVisible(h).as_bool() || t.returned.is_none() && IsIconic(h).as_bool() != t.low;
            if gone {
                self.discard(i);
                changed = true;
                continue;
            }
            if let Some(at) = t.asked {
                if !IsWindowEnabled(h).as_bool() {
                    // Программа спрашивает, сохранить ли: её диалог должен быть виден.
                    let hwnd = t.hwnd;
                    t.asked = None;
                    self.leave(Some(hwnd), true);
                } else if at.elapsed() > PATIENCE {
                    t.asked = None;
                }
            }
        }
        if self.tiles.is_empty() {
            self.leave(None, true);
        } else if changed && self.open {
            self.arrange();
        }
    }

    /// Новые окна и окно, которое стало активным без нас.
    unsafe fn look(&mut self) -> Result<()> {
        if self.looked.elapsed() < LOOK {
            return Ok(());
        }
        self.looked = Instant::now();
        let mut fresh = Vec::new();
        for hwnd in self.windows().into_iter().rev() {
            if !self.tiles.iter().any(|t| t.hwnd == hwnd) && self.adopt(hwnd, true)? {
                fresh.push((hwnd, self.tiles[0].screen.scale));
            }
        }
        if !fresh.is_empty() {
            self.arrange();
            self.stack(None)?;
            // Недорисованные подписи прежних окон готовим заново вместе с новыми.
            fresh.extend(self.tiles.iter().filter(|t| t.tag.is_none()).map(|t| (t.hwnd, t.screen.scale)));
            fresh.sort_by_key(|f| f.0);
            fresh.dedup_by_key(|f| f.0);
            let palette = self.wire.plan().palette;
            self.describe(fresh, palette);
        }
        if cfg!(test) || self.opened.elapsed() < LOOK {
            return Ok(());
        }
        let front = GetForegroundWindow();
        let now = front.0 as isize;
        // Прежнее активное окно закрыли прямо в обзоре: Windows сама выбрала следующее.
        let closed = !IsWindow(window(self.front)).as_bool();
        if self.front == 0 || closed || front == self.catcher {
            self.front = now;
        } else if now != 0 && now != self.front {
            // Окно вывел вперёд кто-то другой, например щелчок в доке.
            self.leave(Some(now), false);
        }
        Ok(())
    }

    /// Прячет настоящие окна под уже готовыми копиями. Каждая копия тронется, как только спрячется её окно.
    unsafe fn hide(&mut self) {
        for t in self.tiles.iter_mut().filter(|t| !t.low && t.veil == Veil::Shown) {
            // Передумали закрывать: окно снова наше.
            self.calm.retain(|c| c.1 != t.hwnd);
            claim(window(t.hwnd), false);
            t.veil = Veil::Hiding;
            self.hands.cloak(t.hwnd, true);
        }
    }

    /// Возвращает на экран окна, чьи копии уже на месте. true — вернулись не все.
    unsafe fn land(&mut self) -> bool {
        for i in 0..self.tiles.len() {
            let t = &mut self.tiles[i];
            let late = t.returned.is_some_and(|at| at.elapsed() < Duration::from_secs(1)) && IsIconic(window(t.hwnd)).as_bool();
            if t.veil == Veil::Hidden && !t.moving && !late {
                t.veil = Veil::Showing;
                let (hwnd, returned) = (t.hwnd, t.returned.is_some());
                self.reveal(hwnd, returned);
            }
        }
        self.tiles.iter().any(|t| t.veil != Veil::Shown)
    }

    /// Настоящее окно могло сменить место или размер.
    unsafe fn refit(&mut self) {
        for t in &mut self.tiles {
            let h = window(t.hwnd);
            let Some(home) = (!t.low && !IsIconic(h).as_bool()).then(|| Home::of(h)).flatten().filter(|now| *now != t.home) else { continue };
            if (home.window.w, home.window.h) != t.double.size {
                let Ok(d) = Double::new(&self.stage, h, (home.window.w, home.window.h), (1, 1)) else { continue };
                let _ = self.stage.root.RemoveVisual(&d.group);
                let framed = Frame::new(&self.stage, &d.group);
                let (Ok(inside), Ok(())) = (framed, t.pack.AddVisual(&d.group, true, &t.double.group)) else { continue };
                let _ = t.pack.RemoveVisual(&t.double.group);
                t.inside = inside;
                std::mem::replace(&mut t.double, d).remove(&self.stage);
            }
            t.home = home;
        }
    }

    /// Развешивает подписи и крестики, которые успели приготовиться.
    unsafe fn hang(&mut self) -> Result<()> {
        let Some(news) = &self.news else { return Ok(()) };
        for one in news.try_iter() {
            match one {
                News::Crosses([calm, hot]) => self.crosses = Some([Ink::new(&self.stage, &calm)?, Ink::new(&self.stage, &hot)?]),
                News::Tag(hwnd, pm) => {
                    let Some(t) = self.tiles.iter_mut().find(|t| t.hwnd == hwnd) else { continue };
                    let tag = Sticker::new(&self.stage, &Ink::new(&self.stage, &pm)?)?;
                    t.pack.AddVisual(&tag.visual, true, &t.double.group)?;
                    if let Some(old) = t.tag.replace(tag) {
                        t.pack.RemoveVisual(&old.visual)?;
                    }
                    self.busy = true;
                }
            }
        }
        if let Some([calm, hot]) = &self.crosses {
            for t in self.tiles.iter_mut().filter(|t| t.crosses.is_none()) {
                let pair = [Sticker::new(&self.stage, calm)?, Sticker::new(&self.stage, hot)?];
                t.pack.AddVisual(&pair[0].visual, true, &t.double.group)?;
                t.pack.AddVisual(&pair[1].visual, true, &pair[0].visual)?;
                t.crosses = Some(pair);
            }
        }
        Ok(())
    }

    unsafe fn frame(&mut self, step: f32) -> Result<()> {
        let plan = *self.wire.plan();
        let step = if plan.on { step * plan.speed } else { 0.0 };
        self.busy = false;
        self.sweep();
        self.refit();
        self.hang()?;
        if self.open {
            self.hide();
            self.look()?;
            self.aim();
        }
        let part = if self.open { 1.0 } else { 0.0 };
        self.busy |= self.part != part;
        self.part = motion::ease(self.part, part, step, 0.08);
        for t in &mut self.tiles {
            self.busy |= t.follow(self.open, self.over, step, plan.bounce);
        }
        let waiting = !self.open && self.land();
        self.shade.visual.SetOpacity2(SHADE * self.part)?;
        for t in &self.tiles {
            t.pose(self.part)?;
        }
        self.stage.device.Commit()?;
        self.pace.frame(self.busy);
        if self.open {
            self.busy |= self.tiles.iter().any(|t| !t.low && t.veil != Veil::Hidden);
            return Ok(());
        }
        // Копии ещё несколько кадров стоят поверх настоящих окон, чтобы те успели нарисоваться.
        self.landed = if self.busy || waiting { 0 } else { self.landed + 1 };
        self.busy = true;
        if self.landed > 3 {
            self.finish();
        }
        Ok(())
    }

    unsafe fn finish(&mut self) {
        while !self.tiles.is_empty() {
            self.discard(0);
        }
        let _ = self.stage.device.Commit();
        self.stage.lower();
        let _ = ShowWindow(self.catcher, SW_HIDE);
        if std::mem::take(&mut self.up) {
            note(|| format!("обзор закрыт: {}, сама работа не дольше {:.1?}", self.pace.told("в движении"), self.work));
        }
        (self.open, self.busy, self.news) = (false, false, None);
    }

    /// Возвращает окнам их собственные анимации и пробует ещё раз показать те, что не удалось.
    unsafe fn rest(&mut self) {
        for hwnd in std::mem::take(&mut self.stuck) {
            self.reveal(hwnd, false);
        }
        self.release(false);
    }

    unsafe fn release(&mut self, all: bool) {
        let now = Instant::now();
        self.calm.retain(|(at, hwnd)| {
            let due = all || *at <= now;
            if due {
                still(window(*hwnd), false);
                disclaim(window(*hwnd));
            }
            !due
        });
    }
}

impl Drop for Show {
    fn drop(&mut self) {
        unsafe {
            if self.hot {
                let _ = UnregisterHotKey(None, HOT_ESCAPE);
            }
            self.finish();
            for (hwnd, on, ok) in self.hands.finish() {
                if !on {
                    self.revealed(hwnd, ok);
                }
            }
            // Окна из `stuck` остаются с меткой: их вернёт сторож или следующий запуск.
            self.release(true);
            let _ = DestroyWindow(self.catcher);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};

    fn near(a: Area, b: Area, by: f32) -> bool {
        (a.x - b.x).abs() < by && (a.y - b.y).abs() < by && (a.w - b.w).abs() < by && (a.h - b.h).abs() < by
    }

    fn apart(all: &[Area]) -> bool {
        all.iter().enumerate().all(|(i, a)| all[..i].iter().all(|b| a.x >= b.x + b.w || b.x >= a.x + a.w || a.y >= b.y + b.h || b.y >= a.y + a.h))
    }

    #[test]
    fn a_copy_at_home_covers_its_window_exactly() {
        let home = Home { window: Area::new(100.0, 50.0, 814.0, 607.0), frame: Area::new(107.0, 50.0, 800.0, 600.0) };
        assert_eq!(stretched(home, home.frame), home.window);
        let half = stretched(home, Area::new(0.0, 0.0, 400.0, 300.0));
        assert_eq!(half, Area::new(-3.5, 0.0, 407.0, 303.5));
    }

    #[test]
    fn folded_windows_get_their_own_strip_below() {
        let room = Area::new(40.0, 40.0, 1840.0, 950.0);
        assert_eq!(shared(room, 34.0, 5, 0).0, room);
        assert_eq!(shared(room, 34.0, 0, 5).1, room);
        for normal in [1, 3, 15, 40] {
            for low in [1, 2, 20] {
                let (top, strip) = shared(room, 34.0, normal, low);
                assert!(top.h > strip.h && top.y == room.y && top.y + top.h + 34.0 <= strip.y, "{normal} {low} {top:?} {strip:?}");
                assert!((strip.y + strip.h - room.y - room.h).abs() < 0.01 && strip.h > 100.0);
                let same = vec![Area::new(200.0, 100.0, 900.0, 600.0); normal.max(low)];
                let mut all = spread::arrange(top, &same[..normal], 34);
                let below = spread::arrange(strip, &same[..low], 34);
                assert!(below.iter().all(|a| a.y > top.y + top.h), "{normal} {low}");
                all.extend(below);
                assert!(all.len() == normal + low && apart(&all), "{normal} {low}");
            }
        }
    }

    #[test]
    fn the_dock_is_not_covered() {
        let s = Screen { id: 0, work: Area::new(0.0, 0.0, 1920.0, 1080.0), scale: 1.0 };
        assert_eq!(s.room(None).h, 1000.0);
        assert_eq!(s.room(Some(Area::new(600.0, 960.0, 700.0, 120.0))).h, 996.0 - 80.0);
        // Док на другом мониторе.
        assert_eq!(s.room(Some(Area::new(2600.0, 960.0, 700.0, 120.0))).h, 1000.0);
    }

    #[test]
    fn the_mouse_finds_windows_and_their_crosses() {
        let tiles = [(7, Area::new(100.0, 100.0, 300.0, 200.0), 30.0), (8, Area::new(440.0, 100.0, 300.0, 200.0), 30.0)];
        let at = |x: f32, y: f32, over| hit(tiles.iter().copied(), (x, y), over);
        assert_eq!(at(50.0, 50.0, Over::Nothing), Over::Nothing);
        assert_eq!(at(150.0, 150.0, Over::Nothing), Over::Window(7));
        // Крестик есть только там, где уже видна подсветка.
        assert_eq!(at(395.0, 105.0, Over::Nothing), Over::Window(7));
        assert_eq!(at(395.0, 105.0, Over::Window(7)), Over::Cross(7));
        assert_eq!(at(405.0, 95.0, Over::Window(7)), Over::Cross(7));
        assert_eq!(at(405.0, 95.0, Over::Cross(7)), Over::Cross(7));
        assert_eq!(at(405.0, 95.0, Over::Nothing), Over::Nothing);
        assert_eq!(at(500.0, 150.0, Over::Cross(7)), Over::Window(8));
    }

    #[test]
    fn windows_in_the_overview_are_left_alone_by_the_flights() {
        unsafe {
            let ex = WS_EX_NOACTIVATE | WS_EX_APPWINDOW;
            let h = CreateWindowExW(ex, w!("Static"), None, WS_OVERLAPPEDWINDOW, -4600, 200, 400, 300, None, None, None, None).unwrap();
            assert!(!holds(h) && !outside(h) && holder(h) == Holder::Nobody);
            assert!(claim(h, false) && holds(h) && outside(h) && holder(h) == Holder::Overview);
            assert!(claim(h, true) && holds(h) && outside(h) && holder(h) == Holder::Returned && !flies(h));
            disclaim(h);
            assert!(!holds(h) && !outside(h));
            // Метку полёта обзор не снимает.
            SetPropW(h, MARK, HANDLE(1 as *mut _)).unwrap();
            disclaim(h);
            assert!(holds(h) && !outside(h) && holder(h) == Holder::Flight);
            let _ = RemovePropW(h, MARK);
            let _ = DestroyWindow(h);
        }
    }

    fn color(i: usize) -> [u8; 3] {
        [[200, 70, 60], [60, 160, 90], [70, 100, 210], [210, 160, 50], [150, 80, 190], [60, 170, 180], [120, 120, 130]][i % 7]
    }

    unsafe extern "system" fn target_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        DefWindowProcW(hwnd, msg, w, l)
    }

    /// Чужая программа для проверок ниже: сколько-то обычных окон и сколько-то свёрнутых, все за краем экрана.
    #[test]
    #[ignore]
    fn targets() {
        let Some(counts) = std::env::var("QUINTEX_TARGETS").ok() else { return };
        let counts: Vec<usize> = counts.split(',').map(|n| n.parse().unwrap()).collect();
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW { lpfnWndProc: Some(target_proc), hInstance: instance.into(), lpszClassName: w!("QuintexTargets"), ..Default::default() };
            RegisterClassW(&class);
            // Окну за краем экрана Windows не шлёт WM_PAINT, поэтому рисуем его через DirectComposition, как браузеры.
            let stage = Stage::new().unwrap();
            let white = Ink::plain(&stage, crate::palette::Rgb(255, 255, 255)).unwrap();
            let (mut all, mut drawn) = (Vec::new(), Vec::new());
            for i in 0..counts[0] + counts[1] {
                let (x, y) = (-4960 + (i * 137 % 1000) as i32, 20 + (i * 71 % 380) as i32);
                let (width, height) = (480 + (i * 97 % 420) as i32, 320 + (i * 53 % 330) as i32);
                let ex = WS_EX_APPWINDOW | WS_EX_NOACTIVATE;
                let h = CreateWindowExW(ex, class.lpszClassName, w!(""), WS_OVERLAPPEDWINDOW, x, y, width, height, None, None, instance, None).unwrap();
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                let [red, green, blue] = color(i);
                let back = Sticker::new(&stage, &Ink::plain(&stage, crate::palette::Rgb(red, green, blue)).unwrap()).unwrap();
                let stripe = Sticker::new(&stage, &white).unwrap();
                back.pose(Area::new(0.0, 0.0, width as f32, height as f32), 1.0).unwrap();
                back.visual.AddVisual(&stripe.visual, true, None).unwrap();
                let target = stage.device.CreateTargetForHwnd(h, true).unwrap();
                target.SetRoot(&back.visual).unwrap();
                drawn.push((target, back, stripe));
                all.push(h);
            }
            // Свёрнутое окно показывает то, что успело нарисовать до этого.
            stage.device.Commit().unwrap();
            let mut msg = MSG::default();
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(300) {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            for h in &all[counts[0]..] {
                let _ = ShowWindow(*h, SW_SHOWMINNOACTIVE);
            }
            println!("\nhwnds={}", all.iter().map(|h| (h.0 as isize).to_string()).collect::<Vec<_>>().join(","));
            std::thread::spawn(|| {
                // Проверка кончилась или упала.
                let _ = std::io::stdin().lock().lines().count();
                std::process::exit(0);
            });
            loop {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                // Полоса бежит вниз: по ней видно, что копия живая.
                for (_, _, stripe) in &drawn {
                    let part = started.elapsed().as_millis() as f32 / 900.0 % 1.0;
                    // Фон растянут из картинки 8×8, и всё внутри него растянуто вместе с ним.
                    stripe.pose(Area::new(0.0, 1.0 + part * 3.0, 8.0, 0.4), 1.0).unwrap();
                }
                stage.device.Commit().unwrap();
                std::thread::sleep(Duration::from_millis(30));
            }
        }
    }

    struct Targets(Child, Vec<isize>);

    impl Targets {
        fn new(normal: usize, low: usize) -> Self {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "overview::tests::targets", "--nocapture"])
                .env("QUINTEX_TARGETS", format!("{normal},{low}"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines().map_while(std::io::Result::ok);
            let all = lines.find_map(|l| l.strip_prefix("hwnds=").map(|l| l.split(',').map(|n| n.parse().unwrap()).collect())).unwrap();
            std::thread::sleep(Duration::from_millis(400));
            Self(child, all)
        }

        /// Все окна на экране, никто их не держит.
        fn free(&self) -> bool {
            self.1.iter().map(|h| window(*h)).filter(|h| unsafe { IsWindow(*h) }.as_bool()).all(|h| !cloaked(h) && !holds(h))
        }
    }

    impl Drop for Targets {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Что нарисовано на сцене. Она за краем экрана, но Windows умеет отдать её картинкой.
    unsafe fn shot(h: HWND, name: &str) -> image::RgbaImage {
        let (width, height) = (1920, 1080);
        let dc = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let old = SelectObject(dc, bitmap);
        assert!(PrintWindow(h, dc, PRINT_WINDOW_FLAGS(2)).as_bool());
        let mut data = std::slice::from_raw_parts(bits as *const u8, (width * height * 4) as usize).to_vec();
        SelectObject(dc, old);
        let _ = (DeleteObject(bitmap), DeleteDC(dc));
        data.chunks_exact_mut(4).for_each(|p| {
            p.swap(0, 2);
            p[3] = 255;
        });
        let image = image::RgbaImage::from_raw(width as u32, height as u32, data).unwrap();
        image.save(std::env::temp_dir().join(format!("quintex-overview-{name}.png"))).unwrap();
        image
    }

    /// Крутит обзор, пока он движется, и на каждом кадре проверяет, что окно не видно дважды. Возвращает длительности кадров.
    unsafe fn run(show: &mut Show, least: Duration) -> Vec<f32> {
        let (started, mut last, mut frames) = (Instant::now(), Instant::now(), Vec::new());
        while show.busy || started.elapsed() < least {
            assert!(started.elapsed() < Duration::from_secs(6), "обзор не останавливается");
            if show.quiet() {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let running = show.busy;
            show.turn().unwrap();
            if running {
                frames.push(last.elapsed().as_secs_f32() * 1e3);
            }
            last = Instant::now();
            for t in &show.tiles {
                let h = window(t.hwnd);
                let covered = t.low || IsIconic(h).as_bool() || cloaked(h) || near(t.seen(), t.home.frame, 0.51);
                assert!(covered, "окно видно дважды: {:?} и {:?}", t.seen(), t.home.frame);
                assert!(t.low || t.veil != Veil::Hidden || cloaked(h), "{:x}", t.hwnd);
            }
        }
        frames
    }

    fn told(what: &str, frames: &[f32]) {
        let (sum, worst) = (frames.iter().sum::<f32>(), frames.iter().fold(0.0f32, |a, b| a.max(*b)));
        let late = frames.iter().filter(|f| **f > 20.0).count();
        println!("{what}: {} кадров за {sum:.0} мс, {:.1} к/с, худший {worst:.1} мс, длиннее 20 мс: {late}", frames.len(), frames.len() as f32 * 1e3 / sum);
    }

    /// Мышь изображаем сообщениями своему же окну: настоящую не трогаем.
    unsafe fn mouse(show: &Show, message: u32, (x, y): Point) {
        let at = (x + 5000.0) as i32 & 0xffff | (y as i32) << 16;
        PostMessageW(show.catcher, message, WPARAM(0), LPARAM(at as isize)).unwrap();
    }

    unsafe fn click(show: &mut Show, at: Point) {
        for message in [WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP] {
            mouse(show, message, at);
            show.turn().unwrap();
        }
    }

    /// Весь путь на настоящих чужих окнах за краем экрана.
    /// cargo test --profile fast --offline spreads_off_screen -- --ignored --nocapture
    #[test]
    #[ignore]
    fn spreads_off_screen() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let targets = Targets::new(15, 3);
            let places: Vec<_> = targets.1.iter().map(|h| Home::of(window(*h)).unwrap()).collect();
            let started = Instant::now();
            let mut show = Show::new(Arc::new(Wire::new(targets.0.id()))).unwrap();
            println!("сцена готова за {:.1?}", started.elapsed());

            // Соседние программы тоже занимают процессор, поэтому судим по лучшему разу, а печатаем все.
            let mut best = Duration::MAX;
            for round in 0..6 {
                let mut bare = Vec::new();
                for _ in 0..40 {
                    let since = Instant::now();
                    let _ = DwmFlush();
                    bare.push(since.elapsed().as_secs_f32() * 1e3);
                }
                told("экран сам по себе", &bare);
                let started = Instant::now();
                show.toggle().unwrap();
                assert_eq!(show.tiles.len(), 18);
                let moved = |show: &Show| show.tiles.iter().filter(|t| !t.low && !near(t.seen(), t.home.frame, 0.51)).count();
                let (mut first, mut all) = (None, None);
                while all.is_none() {
                    show.turn().unwrap();
                    first = first.or((moved(&show) > 0).then(|| started.elapsed()));
                    all = (moved(&show) == 15).then(|| started.elapsed());
                    assert!(started.elapsed() < Duration::from_secs(3), "едут не все");
                }
                best = best.min(first.unwrap());
                println!("раз {round}: первое окно поехало через {:.1?}, все 15 через {:.1?}", first.unwrap(), all.unwrap());
                told("  открытие", &run(&mut show, Duration::from_millis(700)));
                if round < 5 {
                    show.toggle().unwrap();
                    told("  закрытие", &run(&mut show, Duration::ZERO));
                    assert!(!show.up && show.tiles.is_empty());
                    run(&mut show, Duration::from_millis(600));
                    assert!(targets.free());
                }
            }
            assert!(best < Duration::from_millis(50), "{best:?}");

            // Копии на своих местах, живые и нужного цвета.
            let slots: Vec<Area> = show.tiles.iter().map(|t| t.seen()).collect();
            assert!(apart(&slots) && slots.iter().all(|a| a.x >= -5000.0 && a.y >= 0.0 && a.x + a.w <= -3080.0 && a.y + a.h <= 1032.0));
            let one = shot(show.stage.hwnd, "open");
            std::thread::sleep(Duration::from_millis(150));
            let two = shot(show.stage.hwnd, "later");
            for t in &show.tiles {
                let (a, i) = (t.seen(), targets.1.iter().position(|h| *h == t.hwnd).unwrap());
                let spot = |image: &image::RgbaImage, v: f32| image.get_pixel((a.x + 5000.0 + a.w * 0.5) as u32, (a.y + a.h * v) as u32).0;
                let seen = spot(&one, 0.8);
                assert!(color(i).iter().zip(seen).all(|(a, b)| a.abs_diff(b) < 12), "окно {i}: {seen:?} вместо {:?}", color(i));
                let differs = (10..60).any(|v| spot(&one, v as f32 / 100.0) != spot(&two, v as f32 / 100.0));
                println!("окно {i}: свёрнуто {}, копия движется: {differs}", t.low);
                assert!(differs || t.low, "копия {i} застыла");
            }

            // На снимке сцена лежит на чёрном, и чёрного затемнения не видно. Белое показало бы, насколько оно плотное.
            let white = Ink::plain(&show.stage, crate::palette::Rgb(255, 255, 255)).unwrap();
            show.shade.visual.SetContent(&white.surface).unwrap();
            show.stage.device.Commit().unwrap();
            std::thread::sleep(Duration::from_millis(60));
            let dim = shot(show.stage.hwnd, "shade").get_pixel(5, 5).0[0] as f32 / 255.0;
            println!("затемнение {dim:.2}");
            assert!((dim - SHADE).abs() < 0.03, "{dim}");
            let black = Ink::plain(&show.stage, crate::palette::Rgb(0, 0, 0)).unwrap();
            show.shade.visual.SetContent(&black.surface).unwrap();

            // Мышь достаётся обзору, а не окнам под ним.
            let (hwnd, slot) = (show.tiles[4].hwnd, show.tiles[4].slot);
            let c = POINT { x: slot.center().0 as i32, y: slot.center().1 as i32 };
            assert_eq!(WindowFromPoint(c), show.catcher);
            assert_eq!(WindowFromPoint(POINT { x: -4990, y: 10 }), show.catcher);
            mouse(&show, WM_MOUSEMOVE, slot.center());
            told("подсветка", &run(&mut show, Duration::from_millis(500)));
            assert_eq!(show.over, Over::Window(hwnd));
            assert!(show.tiles[4].lit == 1.0 && show.tiles[4].tag.is_some() && show.tiles[4].crosses.is_some());
            shot(show.stage.hwnd, "hover");

            // Крестик: окно закрывается, остальные сдвигаются.
            let at = cross(slot, CROSS).center();
            mouse(&show, WM_MOUSEMOVE, at);
            run(&mut show, Duration::from_millis(300));
            assert_eq!(show.over, Over::Cross(hwnd));
            shot(show.stage.hwnd, "cross");
            click(&mut show, at);
            told("после закрытия окна", &run(&mut show, Duration::from_millis(800)));
            assert!(!IsWindow(window(hwnd)).as_bool() && show.tiles.len() == 17 && show.open);
            assert!(apart(&show.tiles.iter().map(|t| t.seen()).collect::<Vec<_>>()));

            // Выбираем свёрнутое: оно разворачивается на своё место.
            let low = show.tiles.iter().find(|t| t.low).map(|t| (t.hwnd, t.slot)).unwrap();
            click(&mut show, low.1.center());
            assert!(!show.open);
            told("выбор свёрнутого", &run(&mut show, Duration::ZERO));
            assert!(!show.up && !IsIconic(window(low.0)).as_bool());
            run(&mut show, Duration::from_millis(600));
            assert!(targets.free());
            for (h, home) in targets.1.iter().zip(&places).filter(|(h, _)| IsWindow(window(**h)).as_bool()) {
                let now = Home::of(window(*h)).unwrap();
                assert!(near(now.window, home.window, 0.5) && near(now.frame, home.frame, 1.5), "{home:?} -> {now:?}");
            }

            // Щелчок мимо окон и передумывание на полпути.
            show.toggle().unwrap();
            run(&mut show, Duration::from_millis(500));
            click(&mut show, (-4995.0, 5.0));
            assert!(!show.open && show.up);
            for _ in 0..12 {
                show.turn().unwrap();
            }
            show.toggle().unwrap();
            assert!(show.open);
            run(&mut show, Duration::from_millis(300));
            assert!(show.up && show.tiles.iter().all(|t| t.low || cloaked(window(t.hwnd))));

            // Выход из программы при открытом обзоре.
            drop(show);
            assert!(targets.free());
        }
    }

    /// Тот же обзор своим потоком, выход и сбой посреди него.
    /// cargo test --profile fast --offline survives_a_crash -- --ignored --nocapture
    #[test]
    #[ignore]
    fn survives_a_crash() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let targets = Targets::new(6, 1);
        let hidden = || targets.1[..6].iter().filter(|h| cloaked(window(**h))).count();
        let wait = |n: usize| {
            let started = Instant::now();
            while hidden() != n && started.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(hidden(), n);
            started.elapsed()
        };
        let mut o = Overview { wire: Arc::new(Wire::new(targets.0.id())), thread: None };
        o.open();
        println!("с холодным стартом окна спрятаны через {:.1?}", wait(6));
        std::thread::sleep(Duration::from_millis(500));
        o.open();
        println!("показаны через {:.1?}", wait(0));
        std::thread::sleep(Duration::from_millis(700));
        o.open();
        println!("снова спрятаны через {:.1?}", wait(6));
        let started = Instant::now();
        drop(o);
        println!("выход: окна вернулись за {:.1?}", started.elapsed());
        assert!(targets.free());

        // Сбой: поток пропал, ничего за собой не убрав. Окна возвращает сторож.
        let mut show = unsafe { Show::new(Arc::new(Wire::new(targets.0.id()))).unwrap() };
        unsafe {
            show.toggle().unwrap();
            run(&mut show, Duration::from_millis(200));
        }
        assert_eq!(hidden(), 6);
        std::mem::forget(show);
        recover();
        assert!(targets.free());
    }
}
