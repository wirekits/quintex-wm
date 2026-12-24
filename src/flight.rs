//! Окна чужих программ вылетают из своего значка в доке, а сворачиваясь, улетают в него.
//! Настоящее окно на это время прячет сама оболочка Windows, а видна его живая копия: её ведёт видеокарта.
//! Всё живёт в своём потоке: спрятать окно нужно раньше, чем экран покажет его на обычном месте.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::Result;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::{GetCurrentThread, GetThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::blocks::dock::{belongs, process_path};
use crate::closing::{Closing, Leave};
use crate::draw::Area;
use crate::morph::{put, screens, visible, Hold, Slide, Watch};
use crate::motion::{self, mix, Spring};
use crate::preset::{Drag, Fly, Morph, Motion, Shut};
use crate::stage::*;

/// На сколько полос режется окно, чтобы изогнуться.
const STRIPS: usize = 28;
/// Из скольких клеток состоит окно-желе.
const CELLS: (usize, usize) = (10, 7);
/// За сколько секунд окно догоняет мышь.
pub const DRAG: f32 = 0.11;
/// Мышь с окном в руке стоит столько — копия встаёт ровно туда, где настоящее окно.
const STILL: Duration = Duration::from_millis(120);
/// Как часто смотрим, где стоят окна, пока ничего не летит.
pub const IDLE: u32 = 100;
/// Окно, которое программа прячет и тут же показывает снова, второй раз не летит.
const AGAIN: Duration = Duration::from_millis(900);

/// Значок в доке, всё в пикселях экрана.
#[derive(Debug, Clone, PartialEq)]
pub struct Spot {
    pub at: Area,
    pub windows: Vec<isize>,
    /// Закреплённое приложение: идентификатор и имя.
    pub app: Option<(String, String)>,
}

/// Что главный цикл сообщает потоку.
#[derive(Debug, Clone, PartialEq)]
struct Plan {
    style: Fly,
    drag: Drag,
    close: Shut,
    morph: bool,
    speed: f32,
    bounce: f32,
    /// Во весь экран игра или видео: не вмешиваемся.
    asleep: bool,
    spots: Vec<Spot>,
    /// Где появится значок программы, которой в доке ещё нет.
    fresh: Area,
    /// Окно дока: копия летит под ним.
    dock: isize,
    /// Окна, которые просили переставить.
    moves: Vec<(isize, Area)>,
}

impl Plan {
    fn icon(&self, hwnd: isize, program: &(String, String)) -> Area {
        let (exe, title) = program;
        let own = self.spots.iter().find(|s| s.windows.contains(&hwnd));
        let pinned = || self.spots.iter().find(|s| s.app.as_ref().is_some_and(|(id, name)| belongs(id, name, exe, title)));
        own.or_else(pinned).map_or(self.fresh, |s| s.at)
    }

    /// Как провожать закрытые окна; None — никак.
    fn leave(&self) -> Option<Leave> {
        let on = self.close != Shut::Off && !self.asleep;
        on.then_some(Leave { style: self.close, speed: self.speed, bounce: self.bounce, dock: self.dock })
    }
}

/// Значка нет вовсе: середина нижнего края, где у Windows стоят свои.
fn nowhere() -> Area {
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN) as f32, GetSystemMetrics(SM_CYSCREEN) as f32) };
    Area::new(w / 2.0 - 20.0, h - 42.0, 40.0, 40.0)
}

pub struct Flights {
    plan: Arc<Mutex<Plan>>,
    running: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl Default for Flights {
    fn default() -> Self {
        let plan = Plan { style: Fly::Off, drag: Drag::Off, close: Shut::Off, morph: false, speed: 1.0, bounce: 0.0, asleep: false, spots: Vec::new(), fresh: nowhere(), dock: 0, moves: Vec::new() };
        Self { plan: Arc::new(Mutex::new(plan)), running: None }
    }
}

fn locked(plan: &Mutex<Plan>) -> MutexGuard<'_, Plan> {
    plan.lock().unwrap_or_else(|e| e.into_inner())
}

/// Хоть одно из движений чужих окон включено.
fn wanted(m: Motion) -> bool {
    m.on && (m.windows, m.drag, m.close, m.resize) != (Fly::Off, Drag::Off, Shut::Off, Morph::Off)
}

impl Flights {
    pub fn running(&self) -> bool {
        self.running.is_some()
    }

    pub fn set(&mut self, m: Motion, asleep: bool) {
        let (style, drag, morph) = if m.on { (m.windows, m.drag, m.resize == Morph::Smooth) } else { (Fly::Off, Drag::Off, false) };
        {
            let mut p = locked(&self.plan);
            (p.style, p.drag, p.morph, p.speed, p.bounce, p.asleep) = (style, drag, morph, m.speed, m.bounce, asleep);
            p.close = if m.on { m.close } else { Shut::Off };
        }
        match (wanted(m), &self.running) {
            (false, Some(_)) => {
                // Поток сам вернёт окна и уйдёт, ждать его незачем.
                self.running.take().into_iter().for_each(|(stop, _)| stop.store(true, Relaxed));
            }
            (true, None) if crate::system::build() >= 22000 => self.start(0),
            _ => {}
        }
    }

    /// Док передвинулся или в нём сменились значки; None — дока нет.
    pub fn aim(&self, spots: Vec<Spot>, fresh: Option<Area>, dock: isize) {
        let mut p = locked(&self.plan);
        (p.spots, p.fresh, p.dock) = (spots, fresh.unwrap_or_else(nowhere), dock);
    }

    /// Переставляет чужие окна, не меняя их порядка и не забирая фокус. Едут они плавно, если это включено в Motion.
    pub fn glide(&self, moves: &[(isize, Area)]) {
        if moves.is_empty() {
            return;
        }
        if let Some((_, thread)) = self.running.as_ref().filter(|(_, t)| !t.is_finished()) {
            let mut p = locked(&self.plan);
            if p.morph && !p.asleep {
                p.moves.extend_from_slice(moves);
                drop(p);
                // Поток спит: будим.
                let _ = unsafe { PostThreadMessageW(GetThreadId(HANDLE(thread.as_raw_handle())), WM_NULL, WPARAM(0), LPARAM(0)) };
                return;
            }
        }
        moves.iter().for_each(|(hwnd, to)| put(*hwnd, *to));
    }

    /// Для проверок: следит за окнами одной только программы `pid`.
    #[cfg(test)]
    pub fn only(&mut self, pid: u32, m: Motion) {
        {
            let mut p = locked(&self.plan);
            (p.style, p.drag, p.morph, p.speed, p.bounce) = (m.windows, m.drag, m.resize == Morph::Smooth, m.speed, m.bounce);
            p.close = m.close;
        }
        if self.running.is_none() {
            self.start(pid);
        }
    }

    /// `only` — следить за одним процессом; 0 — за всеми.
    fn start(&mut self, only: u32) {
        let (plan, stop) = (self.plan.clone(), Arc::new(AtomicBool::new(false)));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            if let Err(e) = unsafe { pilot(plan.clone(), flag, only) } {
                note(|| format!("нет анимаций окон: {e}"));
            }
            // О чём попросили, пока поток заканчивал.
            std::mem::take(&mut locked(&plan).moves).into_iter().for_each(|(hwnd, to)| put(hwnd, to));
        });
        self.running = Some((stop, thread));
    }
}

impl Drop for Flights {
    fn drop(&mut self) {
        if let Some((stop, thread)) = self.running.take() {
            stop.store(true, Relaxed);
            let _ = thread.join();
        }
    }
}

/// Как летит окно.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Look {
    Lamp,
    Zoom,
    Pop,
}

impl Look {
    fn of(style: Fly) -> Option<Self> {
        match style {
            Fly::Lamp => Some(Look::Lamp),
            Fly::Zoom => Some(Look::Zoom),
            Fly::Pop => Some(Look::Pop),
            Fly::Off => None,
        }
    }

    /// Сколько секунд длится полёт.
    fn time(self) -> f32 {
        match self {
            Look::Lamp => 0.50,
            Look::Zoom => 0.36,
            Look::Pop => 0.24,
        }
    }

    fn cells(self) -> (usize, usize) {
        (1, if self == Look::Lamp { STRIPS } else { 1 })
    }
}

pub fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn alpha(look: Look, t: f32) -> f32 {
    match look {
        Look::Lamp => smooth(t / 0.16),
        Look::Zoom => smooth(t / 0.45),
        Look::Pop => motion::out(t),
    }
}

/// Горизонтальная линия окна на доле высоты `part` в миг `t` (0 — значок, 1 — своё место): левый край, правый, высота.
fn line(look: Look, window: Area, icon: Area, bounce: f32, t: f32, part: f32) -> (f32, f32, f32) {
    if look == Look::Lamp {
        return lamp(window, icon, 1.0 - mix(smooth(t), motion::out(t), 0.4), part);
    }
    // Перелёт на обратном пути становится замахом.
    let p = motion::back(t, bounce * 0.45);
    let ((wx, wy), (ix, iy)) = (window.center(), icon.center());
    let (size, x, y) = match look {
        Look::Pop => (mix(0.8, 1.0, p), wx, wy),
        _ => (mix(icon.w / window.w.max(1.0), 1.0, p).max(0.01), mix(ix, wx, p), mix(iy, wy, p)),
    };
    (x - window.w * size / 2.0, x + window.w * size / 2.0, y + (part - 0.5) * window.h * size)
}

/// Точка окна в полёте.
fn flown(look: Look, window: Area, icon: Area, bounce: f32, t: f32) -> impl Fn(f32, f32) -> Point {
    move |u, v| {
        let (l, r, y) = line(look, window, icon, bounce, t, v);
        (mix(l, r, u), y)
    }
}

/// «Волшебная лампа»: низ вытягивается к значку, бока сходятся в горлышко, и окно стекает по нему. `q` 0 — окно, 1 — значок.
fn lamp(window: Area, icon: Area, q: f32, part: f32) -> (f32, f32, f32) {
    if icon.center().1 < window.center().1 {
        // Значок сверху: то же самое вверх ногами.
        let flip = |a: Area| Area::new(a.x, -a.y - a.h, a.w, a.h);
        let (l, r, y) = lamp(flip(window), flip(icon), q, 1.0 - part);
        return (l, r, -y);
    }
    let neck = smooth(q / 0.45);
    let deep = icon.center().1;
    let top = mix(window.y, icon.y, smooth((q - 0.2) / 0.8).powf(1.2));
    let bottom = mix(window.y + window.h, icon.y + icon.h, smooth(q / 0.55));
    let y = mix(top, bottom, part);
    let s = smooth((y - window.y) / (deep - window.y).max(1.0)) * neck;
    (mix(window.x, icon.x, s), mix(window.x + window.w, icon.x + icon.w, s), y)
}

/// Точки на пружинах, между которыми натянуто окно: 2×2 держат прямоугольник, 4×4 гнутся, как желе.
struct Jelly {
    side: usize,
    points: Vec<[Spring; 2]>,
}

impl Jelly {
    fn new(drag: Drag, at: Area) -> Self {
        let side = if drag == Drag::Wobbly { 4 } else { 2 };
        let point = |i| {
            let p = Self::rest(side, at, i);
            [Spring::new(p.0), Spring::new(p.1)]
        };
        Self { side, points: (0..side * side).map(point).collect() }
    }

    fn cells(&self) -> (usize, usize) {
        if self.side > 2 { CELLS } else { (1, 1) }
    }

    /// Место точки в долях окна.
    fn share(side: usize, i: usize) -> Point {
        let last = (side - 1) as f32;
        ((i % side) as f32 / last, (i / side) as f32 / last)
    }

    fn rest(side: usize, at: Area, i: usize) -> Point {
        let (u, v) = Self::share(side, i);
        (at.x + at.w * u, at.y + at.h * v)
    }

    /// Тянет точки к окну, стоящему в `to`. `grab` — за какое место его держат, в долях. true — ещё движется.
    fn follow(&mut self, to: Area, grab: Point, step: f32, bounce: f32) -> bool {
        let mut busy = false;
        for i in 0..self.points.len() {
            let (time, bounce) = if self.side == 2 {
                (DRAG, 0.0)
            } else {
                // Под рукой окно идёт плотно, а дальние углы отстают и раскачиваются.
                let (u, v) = Self::share(self.side, i);
                let far = smooth((u - grab.0).hypot(v - grab.1) / 1.15);
                (mix(0.09, 0.44, far), mix(0.2, 0.55 + 0.4 * bounce, far))
            };
            let target = Self::rest(self.side, to, i);
            busy |= self.points[i][0].follow(target.0, step, time, bounce, 0.25);
            busy |= self.points[i][1].follow(target.1, step, time, bounce, 0.25);
        }
        busy
    }

    /// Поверхность Безье, натянутая на точки.
    fn at(&self, u: f32, v: f32) -> Point {
        let weights = |t: f32| {
            let s = 1.0 - t;
            if self.side == 2 { [s, t, 0.0, 0.0] } else { [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t] }
        };
        let (across, down) = (weights(u), weights(v));
        self.points.iter().enumerate().fold((0.0, 0.0), |sum, (i, p)| {
            let k = across[i % self.side] * down[i / self.side];
            (sum.0 + p[0].at * k, sum.1 + p[1].at * k)
        })
    }
}

/// Окно, которое тащат мышью.
struct Pull {
    hwnd: isize,
    double: Double,
    jelly: Jelly,
    /// Где настоящее окно.
    window: Area,
    /// За какое место держат, в долях окна.
    grab: Point,
    held: bool,
    /// Где была мышь, как далеко она от левого верхнего угла окна и когда что-то двигалось в последний раз.
    mouse: Point,
    reach: Point,
    moved: Instant,
    pace: Pace,
    /// С какого мига кнопка мыши отпущена.
    released: Option<Instant>,
    /// Сколько кадров настоящее окно уже показано под копией.
    landed: u32,
}

/// Куда копии стремиться. Программа двигает своё окно, как успевает, часто рывками, поэтому пока мышь
/// едет (`led`), копию ведёт сама мышь.
fn goal(window: Area, mouse: Point, reach: Point, led: bool) -> Area {
    if !led {
        return window;
    }
    Area::new(mouse.0 - reach.0, mouse.1 - reach.1, window.w, window.h)
}

/// Насколько ровно шли кадры и как часто двигалось настоящее окно: для дневника.
pub struct Pace {
    since: Instant,
    last: Instant,
    frames: u32,
    pub worst: Duration,
    moves: u32,
}

impl Pace {
    pub fn new() -> Self {
        let now = Instant::now();
        Self { since: now, last: now, frames: 0, worst: Duration::ZERO, moves: 0 }
    }

    #[cfg(test)]
    pub fn rate(&self) -> f32 {
        self.frames as f32 / (self.last - self.since).as_secs_f32().max(0.001)
    }

    pub fn frame(&mut self, moved: bool) {
        let now = Instant::now();
        self.worst = self.worst.max(now - self.last);
        self.last = now;
        self.frames += 1;
        self.moves += moved as u32;
    }

    /// `what` — что считалось вторым.
    pub fn told(&self, what: &str) -> String {
        let time = (self.last - self.since).as_secs_f32().max(0.001);
        let (ours, own) = (self.frames as f32 / time, self.moves as f32 / time);
        format!("{time:.2} с, кадров {ours:.0}/с, худший {:.0?}, {what} {own:.0}/с", self.worst)
    }
}

fn mouse() -> Point {
    let mut c = POINT::default();
    let _ = unsafe { GetCursorPos(&mut c) };
    (c.x as f32, c.y as f32)
}

/// За какую точку окна держится мышь, в долях.
fn grabbed(at: Area) -> Point {
    let (x, y) = mouse();
    (((x - at.x) / at.w.max(1.0)).clamp(0.0, 1.0), ((y - at.y) / at.h.max(1.0)).clamp(0.0, 1.0))
}

/// Как далеко мышь от левого верхнего угла окна.
fn reach(at: Area) -> Point {
    let (x, y) = mouse();
    (x - at.x, y - at.y)
}

/// Мышь взялась за край: окно не везут, а растягивают.
unsafe fn resizing(hwnd: HWND, at: Area) -> bool {
    let mut c = POINT::default();
    if IsZoomed(hwnd).as_bool() || GetCursorPos(&mut c).is_err() {
        return false;
    }
    let edge = 8.0 * GetDpiForWindow(hwnd) as f32 / 96.0;
    let (x, y) = (c.x as f32 - at.x, c.y as f32 - at.y);
    at.contains(c.x as f32, c.y as f32) && (x < edge || x > at.w - edge || y > at.h - edge || y < edge * 0.6)
}

/// Прямоугольник чуть ближе к новому месту.
fn near(now: Area, to: Area, step: f32) -> Area {
    let near = |a: f32, b: f32| motion::glide(a, b, step, 0.05, 0.3);
    Area::new(near(now.x, to.x), near(now.y, to.y), near(now.w, to.w), near(now.h, to.h))
}

pub struct Flight {
    hwnd: isize,
    double: Double,
    look: Look,
    /// Программа и заголовок: по ним находится закреплённый значок.
    program: (String, String),
    window: Area,
    icon: Area,
    /// 0 — в значке, 1 — на своём месте.
    t: f32,
    /// Летит к своему месту, а не в значок.
    out: bool,
    /// Сколько кадров настоящее окно уже показано под копией.
    landed: u32,
}

thread_local! {
    static NEWS: RefCell<Vec<(u32, isize)>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object == OBJID_WINDOW.0 && child == 0 && !hwnd.is_invalid() {
        NEWS.with(|n| n.borrow_mut().push((event, hwnd.0 as isize)));
    }
}

unsafe fn listen() {
    crate::system::awake();
    let mut msg = MSG::default();
    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
        DispatchMessageW(&msg);
    }
}

/// Где окно стояло, с каких пор мы его знаем и когда оно в последний раз взлетало.
pub struct Seen {
    pub place: Area,
    pub visible: Area,
    pub zoomed: bool,
    pub since: Instant,
    pub flown: Option<Instant>,
    /// Свёрнуто или спрятано: появиться может где угодно.
    pub away: bool,
    /// Куда окно просили встать и где оно вместо этого осталось.
    pub refused: Option<(Area, Area)>,
}

impl Seen {
    pub fn of(h: HWND, place: Area) -> Self {
        Self { place, visible: visible(h, place), zoomed: unsafe { IsZoomed(h) }.as_bool(), since: Instant::now(), flown: None, away: false, refused: None }
    }
}

pub struct Pilot {
    plan: Arc<Mutex<Plan>>,
    /// Следим за одним процессом; 0 — за всеми.
    only: u32,
    shell: Shell,
    pub stage: Stage,
    pub flights: Vec<Flight>,
    /// Окно взяли за заголовок, но ещё не сдвинули: где оно стояло.
    grip: Option<(isize, Area, Point)>,
    pull: Option<Pull>,
    closing: Closing,
    /// Окна, которые едут к новому месту, и те, до которых очередь ещё не дошла.
    pub slides: Vec<Slide>,
    /// Хотя бы одно из них ещё в пути.
    pub moving: bool,
    pub queue: Vec<(isize, Area)>,
    pub hold: Option<Hold>,
    pub screens: [i32; 4],
    pub seen: HashMap<isize, Seen>,
    /// Окна, которым пора вернуть собственные анимации Windows.
    calm: Vec<(Instant, isize)>,
}

impl Pilot {
    pub fn morphs(&self) -> bool {
        let p = locked(&self.plan);
        p.morph && !p.asleep
    }

    /// Скорость и упругость.
    pub fn tempo(&self) -> (f32, f32) {
        let p = locked(&self.plan);
        (p.speed, p.bounce)
    }

    /// Окно уже летит или едет за мышью.
    pub fn taken(&self, hwnd: isize) -> bool {
        self.flights.iter().any(|f| f.hwnd == hwnd) || self.pull.as_ref().is_some_and(|p| p.hwnd == hwnd) || self.grip.is_some_and(|g| g.0 == hwnd)
    }

    pub unsafe fn cloak(&mut self, hwnd: isize, on: bool) -> bool {
        let h = window(hwnd);
        if on {
            // Окно с правами администратора метку не примет, и мы его не трогаем.
            if SetPropW(h, MARK, HANDLE(1 as *mut c_void)).is_err() {
                return false;
            }
        } else {
            // Без этого Windows показала бы появление ещё раз, уже по-своему.
            still(h, true);
            self.calm.push((Instant::now() + Duration::from_millis(400), hwnd));
        }
        let mut done = self.shell.cloak(h, on);
        // Оболочка узнаёт о новом окне на несколько миллисекунд позже нас. Давно знакомого она либо знает, либо нет.
        let new = self.seen.get(&hwnd).is_none_or(|s| s.since.elapsed() < Duration::from_secs(1));
        for _ in 0..if new { 15 } else { 0 } {
            if done.is_ok() || !IsWindow(h).as_bool() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
            done = self.shell.cloak(h, on);
        }
        if done.is_err() && !on && IsWindow(h).as_bool() {
            // Explorer перезапустился.
            if let Ok(shell) = Shell::connect() {
                self.shell = shell;
                done = self.shell.cloak(h, on);
            }
        }
        if done.is_ok() != on {
            let _ = RemovePropW(h, MARK);
        }
        done.is_ok()
    }

    unsafe fn news(&mut self, event: u32, hwnd: isize) {
        let h = window(hwnd);
        let (style, drag) = {
            let p = locked(&self.plan);
            if p.asleep { (None, Drag::Off) } else { (Look::of(p.style), p.drag) }
        };
        let leave = locked(&self.plan).leave();
        self.closing.news(event, hwnd, &mut self.stage, leave);
        match event {
            EVENT_OBJECT_DESTROY => {
                if self.seen.remove(&hwnd).is_some() {
                    self.drop_flight(hwnd);
                }
            }
            EVENT_OBJECT_HIDE => {
                self.drop_flight(hwnd);
                self.look(hwnd);
            }
            EVENT_OBJECT_LOCATIONCHANGE => self.look(hwnd),
            EVENT_SYSTEM_MOVESIZESTART => {
                self.hold = Some(Hold { hwnd, edge: place(h).is_some_and(|at| resizing(h, at)) });
                let slide = self.halt(hwnd);
                if let Some(p) = self.pull.as_mut().filter(|p| p.hwnd == hwnd) {
                    // Перехватили на лету.
                    (p.held, p.released, p.grab, p.reach, p.moved) = (true, None, grabbed(p.window), reach(p.window), Instant::now());
                    if std::mem::take(&mut p.landed) > 0 {
                        self.cloak(hwnd, true);
                    }
                } else if drag != Drag::Off && flies(h) && !self.flights.iter().any(|f| f.hwnd == hwnd) {
                    self.grip = place(h).filter(|at| !resizing(h, *at)).map(|at| (hwnd, at, reach(at)));
                }
                if let Some(s) = slide {
                    // Взяли на ходу: за мышью окно поедет оттуда, где его видно.
                    if let Some((_, now, held_at)) = self.grip.take_if(|g| g.0 == hwnd) {
                        self.take(hwnd, s.outline(), now, held_at);
                    }
                    self.finish(s);
                }
                note(|| format!("{hwnd:x} взяли: {drag:?}, обычное окно {}, место {:?}, повезём {}", flies(h), place(h), self.grip.is_some() || self.pull.is_some()));
            }
            EVENT_SYSTEM_MOVESIZEEND => {
                (self.grip, self.hold) = (None, None);
                self.pull.iter_mut().filter(|p| p.hwnd == hwnd).for_each(|p| p.held = false);
            }
            EVENT_SYSTEM_MINIMIZESTART | EVENT_SYSTEM_MINIMIZEEND if self.flights.iter().any(|f| f.hwnd == hwnd) => {
                let out = event == EVENT_SYSTEM_MINIMIZEEND;
                if let Some(f) = self.flights.iter_mut().find(|f| f.hwnd == hwnd) {
                    if f.landed > 0 && !out {
                        // Уже показали: прячем снова и летим обратно.
                        f.landed = 0;
                        self.cloak(hwnd, true);
                    }
                }
                self.flights.iter_mut().filter(|f| f.hwnd == hwnd).for_each(|f| f.out = out);
            }
            EVENT_SYSTEM_MINIMIZESTART => {
                // Едущее окно сворачивается оттуда, где его видно.
                let slide = self.halt(hwnd);
                let place = slide.as_ref().map(|s| s.outline()).or(self.seen.get(&hwnd).map(|s| s.place));
                if let Some((look, place)) = style.zip(place).filter(|_| flies(h)) {
                    self.launch(hwnd, look, place, false);
                }
                if let Some(s) = slide {
                    self.finish(s);
                }
            }
            EVENT_SYSTEM_MINIMIZEEND | EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED => {
                let restored = event == EVENT_SYSTEM_MINIMIZEEND;
                let Some(look) = style.filter(|_| flies(h) && !cloaked(h)) else { return };
                let own = {
                    let mut pid = 0;
                    GetWindowThreadProcessId(h, Some(&mut pid));
                    pid == std::process::id()
                };
                let known = self.seen.get(&hwnd);
                let recent = known.and_then(|s| s.flown).is_some_and(|t| t.elapsed() < AGAIN);
                let skip = match event {
                    // Приложения из Store сначала готовятся спрятанными. Остальных так показывает смена рабочего стола.
                    EVENT_OBJECT_UNCLOAKED => known.is_some() || class_of(h) != "ApplicationFrameWindow",
                    // Настройки появляются сами, как и остальные наши окна.
                    EVENT_OBJECT_SHOW => recent || own,
                    _ => false,
                };
                if skip {
                    return;
                }
                let started = Instant::now();
                let mut at = place(h);
                while restored && at.is_none() && started.elapsed() < Duration::from_millis(20) {
                    std::thread::sleep(Duration::from_millis(1));
                    at = place(h);
                }
                if let Some(at) = at {
                    self.launch(hwnd, look, at, true);
                }
            }
            _ => {}
        }
    }

    /// `out` — к своему месту, иначе в значок.
    unsafe fn launch(&mut self, hwnd: isize, look: Look, place: Area, out: bool) {
        if self.flights.iter().any(|f| f.hwnd == hwnd) {
            return;
        }
        if self.pull.as_ref().is_some_and(|p| p.hwnd == hwnd) {
            self.let_go();
        }
        if let Some(s) = self.halt(hwnd) {
            self.finish(s);
        }
        let (h, started) = (window(hwnd), Instant::now());
        // Появляющееся окно прячем первым делом, а исчезающее — только когда копия уже на его месте.
        if out && !self.cloak(hwnd, true) {
            return note(|| {
                let mut pid = 0;
                GetWindowThreadProcessId(h, Some(&mut pid));
                format!("{hwnd:x}: спрятать не вышло за {:.1?}, {} {}", started.elapsed(), process_path(pid), class_of(h))
            });
        }
        let hidden = started.elapsed();
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let mut title = [0u16; 256];
        let n = GetWindowTextW(h, &mut title).max(0) as usize;
        let program = (process_path(pid), String::from_utf16_lossy(&title[..n]));
        let (icon, bounce, dock) = {
            let p = locked(&self.plan);
            (p.icon(hwnd, &program), p.bounce, p.dock)
        };
        let t = if out { 0.0 } else { 1.0 };
        let double = self.stage.raise(dock).and_then(|_| Double::new(&self.stage, h, (place.w, place.h), look.cells()));
        let ready = double.and_then(|d| match d.pose(alpha(look, t), flown(look, place, icon, bounce, t)) {
            Ok(()) => self.stage.device.Commit().map(|_| d),
            Err(e) => Err(e),
        });
        let double = match ready {
            Ok(d) => d,
            Err(e) => {
                note(|| format!("{hwnd:x}: копии нет, {e}"));
                if out {
                    self.cloak(hwnd, false);
                }
                return;
            }
        };
        if !out && !self.cloak(hwnd, true) {
            double.remove(&self.stage);
            let _ = self.stage.device.Commit();
            return;
        }
        note(|| {
            let kind = if out { "из значка" } else { "в значок" };
            format!("{hwnd:x} {kind}: спрятано за {hidden:.1?}, готово за {:.1?}, активно {}", started.elapsed(), GetForegroundWindow() == h)
        });
        let since = self.seen.get(&hwnd).map_or(started, |s| s.since);
        self.seen.insert(hwnd, Seen { since, flown: Some(Instant::now()), ..Seen::of(h, place) });
        self.flights.push(Flight { hwnd, double, look, program, window: place, icon, t, out, landed: 0 });
    }

    unsafe fn drop_flight(&mut self, hwnd: isize) {
        if let Some(i) = self.flights.iter().position(|f| f.hwnd == hwnd) {
            let f = self.flights.remove(i);
            if f.landed == 0 {
                self.cloak(hwnd, false);
            }
            f.double.remove(&self.stage);
        }
        if self.pull.as_ref().is_some_and(|p| p.hwnd == hwnd) {
            self.let_go();
        }
        if let Some(s) = self.halt(hwnd) {
            self.finish(s);
        }
    }

    /// Подменяет окно, которое потащили, копией. `from` — где оно было, когда его взяли.
    unsafe fn take(&mut self, hwnd: isize, from: Area, now: Area, held_at: Point) {
        self.let_go();
        let (h, started) = (window(hwnd), Instant::now());
        let (drag, dock) = {
            let p = locked(&self.plan);
            (p.drag, p.dock)
        };
        let jelly = Jelly::new(drag, from);
        let double = self.stage.raise(dock).and_then(|_| Double::new(&self.stage, h, (now.w, now.h), jelly.cells()));
        let ready = double.and_then(|d| match d.pose(1.0, |u, v| jelly.at(u, v)) {
            Ok(()) => self.stage.device.Commit().map(|_| d),
            Err(e) => Err(e),
        });
        let double = match ready {
            Ok(d) => d,
            Err(e) => return note(|| format!("{hwnd:x}: копии нет, {e}")),
        };
        // Копия уже на месте окна, теперь его можно спрятать.
        if !self.cloak(hwnd, true) {
            double.remove(&self.stage);
            let _ = self.stage.device.Commit();
            return note(|| format!("{hwnd:x}: на время перетаскивания спрятать не вышло"));
        }
        note(|| format!("{hwnd:x} потащили: готово за {:.1?}, активно {}", started.elapsed(), GetForegroundWindow() == h));
        // Развёрнутое окно, едва его потянут, становится меньше: прежнее расстояние до мыши уже не годится.
        let reach = if (from.w, from.h) == (now.w, now.h) { held_at } else { reach(now) };
        let (grab, mouse, moved) = (grabbed(now), mouse(), Instant::now());
        self.pull = Some(Pull { hwnd, double, jelly, window: now, grab, held: true, mouse, reach, moved, pace: Pace::new(), released: None, landed: 0 });
    }

    /// Настоящее окно возвращается на экран, копия исчезает.
    unsafe fn let_go(&mut self) {
        let Some(p) = self.pull.take() else { return };
        if p.landed == 0 {
            self.cloak(p.hwnd, false);
        }
        p.double.remove(&self.stage);
        if let Some(s) = self.seen.get_mut(&p.hwnd) {
            s.place = p.window;
        }
    }

    /// Один кадр окна, которое тащат.
    unsafe fn drag(&mut self, step: f32) {
        if let Some((hwnd, from, held_at)) = self.grip {
            if let Some(now) = place(window(hwnd)).filter(|now| *now != from) {
                self.grip = None;
                self.take(hwnd, from, now, held_at);
            }
        }
        let (speed, bounce) = {
            let p = locked(&self.plan);
            (p.speed, p.bounce)
        };
        let Some(p) = &mut self.pull else { return };
        let (hwnd, h) = (p.hwnd, window(p.hwnd));
        if !IsWindow(h).as_bool() || !IsWindowVisible(h).as_bool() {
            return self.let_go();
        }
        // Конец перетаскивания могли и не сообщить: окно не должно остаться спрятанным.
        let down = GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 || GetAsyncKeyState(VK_RBUTTON.0 as i32) < 0 || cfg!(test);
        if down {
            p.released = None;
        } else if p.released.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(300) {
            p.held = false;
        }
        let own = place(h).filter(|now| *now != p.window);
        p.pace.frame(own.is_some());
        let at = mouse();
        if own.is_some() || at != p.mouse {
            (p.mouse, p.moved) = (at, Instant::now());
        }
        if let Some(now) = own {
            if (now.w, now.h) != p.double.size {
                // Окно прилипло к краю экрана или отлипло: копия плавно дорастёт до нового размера.
                if let Ok(d) = Double::new(&self.stage, h, (now.w, now.h), p.jelly.cells()) {
                    std::mem::replace(&mut p.double, d).remove(&self.stage);
                }
                if p.held {
                    (p.grab, p.reach) = (grabbed(now), reach(now));
                }
            }
            p.window = now;
        }
        let resting = p.moved.elapsed() > STILL;
        if resting {
            p.reach = reach(p.window);
        }
        let moving = p.jelly.follow(goal(p.window, p.mouse, p.reach, p.held && !resting && !cfg!(test)), p.grab, step * speed, bounce);
        let posed = p.double.pose(1.0, |u, v| p.jelly.at(u, v));
        if !p.held && !moving {
            p.landed += 1;
        }
        let landed = p.landed;
        if posed.is_err() || landed > 3 {
            note(|| format!("{hwnd:x} приехало: {}, активно {}", p.pace.told("само окно двигалось"), GetForegroundWindow() == h));
            self.let_go();
        } else if landed == 1 {
            self.cloak(hwnd, false);
        }
    }

    pub fn flying(&self) -> bool {
        !self.flights.is_empty() || self.grip.is_some() || self.pull.is_some() || self.closing.busy() || !self.slides.is_empty() || !self.queue.is_empty()
    }

    /// Один кадр всех полётов.
    unsafe fn fly(&mut self, step: f32) {
        let (speed, bounce) = {
            let p = locked(&self.plan);
            for f in &mut self.flights {
                // Док подвигается, освобождая место новому значку: летим к нему туда, где он сейчас.
                let to = p.icon(f.hwnd, &f.program);
                f.icon = near(f.icon, to, step);
            }
            (p.speed, p.bounce)
        };
        let mut over = Vec::new();
        for i in 0..self.flights.len() {
            let f = &mut self.flights[i];
            let h = window(f.hwnd);
            if !IsWindow(h).as_bool() {
                over.push(f.hwnd);
                continue;
            }
            let way = step * speed / f.look.time();
            f.t = if f.out { f.t + way } else { f.t - way }.clamp(0.0, 1.0);
            // Программа могла передвинуть окно или сменить размер, едва открыв его.
            let mut settled = true;
            if let Some(now) = place(h).filter(|now| f.out && *now != f.window) {
                if (now.w, now.h) != f.double.size {
                    if let Ok(d) = Double::new(&self.stage, h, (now.w, now.h), f.look.cells()) {
                        std::mem::replace(&mut f.double, d).remove(&self.stage);
                    }
                }
                f.window = near(f.window, now, step * speed);
                settled = f.window == now;
            }
            let posed = f.double.pose(alpha(f.look, f.t), flown(f.look, f.window, f.icon, bounce, f.t));
            let (hwnd, arrived) = (f.hwnd, f.out && f.t >= 1.0 && settled);
            if arrived {
                f.landed += 1;
            }
            let (out, landed) = (f.out, f.landed);
            if posed.is_err() || !arrived && f.t <= 0.0 && !f.out {
                over.push(hwnd);
            } else if landed == 1 {
                self.cloak(hwnd, false);
            } else if landed > 3 {
                over.push(hwnd);
            } else if out && landed == 0 && !cloaked(h) {
                // Windows показала окно сама, пока его копия ещё летит: так бывает, когда его следом делают активным.
                note(|| format!("{hwnd:x}: показали раньше времени, прячу снова"));
                self.cloak(hwnd, true);
            }
        }
        for hwnd in over {
            note(|| format!("{hwnd:x} готово, активно {}", GetForegroundWindow() == window(hwnd)));
            if let Some((s, f)) = self.seen.get_mut(&hwnd).zip(self.flights.iter().find(|f| f.hwnd == hwnd)) {
                s.place = f.window;
            }
            self.drop_flight(hwnd);
        }
    }

    unsafe fn frame(&mut self, step: f32) {
        self.fly(step);
        self.drag(step);
        self.closing.fly(&self.stage);
        self.morph(step);
        let _ = self.stage.device.Commit();
        if self.flights.is_empty() && self.pull.is_none() && !self.closing.busy() && self.slides.is_empty() {
            self.stage.lower();
        }
    }

    unsafe fn rest(&mut self, all: bool) {
        let now = Instant::now();
        let (flights, slides, pulled) = (&self.flights, &self.slides, self.pull.as_ref().map(|p| p.hwnd));
        self.calm.retain(|(at, hwnd)| {
            let due = all || *at <= now && pulled != Some(*hwnd) && !flights.iter().any(|f| f.hwnd == *hwnd) && !slides.iter().any(|s| s.hwnd == *hwnd);
            if due {
                still(window(*hwnd), false);
            }
            !due
        });
    }

    /// Запоминает, где стоят окна: у свёрнутого спрашивать уже поздно.
    unsafe fn survey(&mut self, everyone: bool) {
        unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> BOOL {
            // `list` — указатель на Vec ниже, живёт весь вызов EnumWindows.
            if IsWindowVisible(hwnd).as_bool() {
                (*(list.0 as *mut Vec<HWND>)).push(hwnd);
            }
            TRUE
        }
        let mut all = vec![GetForegroundWindow()];
        if everyone {
            self.screens = screens();
            let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut Vec<HWND> as isize));
            self.seen.retain(|h, _| IsWindow(window(*h)).as_bool());
        }
        let mut pid = 0;
        all.retain(|h| self.only == 0 || GetWindowThreadProcessId(*h, Some(&mut pid)) != 0 && pid == self.only);
        if cfg!(test) {
            // Активным окно в проверках не бывает никогда, смотрим за всеми её окнами.
            all.extend(self.seen.keys().map(|h| window(*h)));
        }
        for h in all {
            // Страховка: сейчас ничего не летит, значит, и прятать нечего.
            if everyone && !cfg!(test) && holds(h) && !outside(h) {
                note(|| format!("{:x}: осталось спрятанным, возвращаю", h.0 as isize));
                self.cloak(h.0 as isize, false);
            }
            if self.seen.contains_key(&(h.0 as isize)) {
                self.look(h.0 as isize);
            } else if let Some(place) = place(h).filter(|_| flies(h) && !cloaked(h)) {
                self.seen.insert(h.0 as isize, Seen::of(h, place));
            }
        }
    }
}

unsafe fn pilot(plan: Arc<Mutex<Plan>>, stop: Arc<AtomicBool>, only: u32) -> Result<()> {
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    let (shell, stage) = (Shell::connect()?, Stage::new()?);
    let mut p = Pilot {
        plan,
        only,
        shell,
        stage,
        flights: Vec::new(),
        grip: None,
        pull: None,
        closing: Closing::new(only),
        slides: Vec::new(),
        moving: false,
        queue: Vec::new(),
        hold: None,
        screens: screens(),
        seen: HashMap::new(),
        calm: Vec::new(),
    };
    let hook = |from, to| SetWinEventHook(from, to, None, Some(on_event), only, 0, WINEVENT_OUTOFCONTEXT);
    let hooks = [
        hook(EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
        hook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        hook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
        hook(EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
        hook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
    ];
    let (mut watch, mut moves) = (Watch::new(only), None);
    let (mut last, mut surveyed) = (Instant::now(), None::<Instant>);
    while !stop.load(Relaxed) {
        if p.morphs() != moves.is_some() {
            // Таких событий очень много, без нужды их не слушаем.
            moves = match moves.take() {
                Some(h) => {
                    let _ = UnhookWinEvent(h);
                    None
                }
                None => Some(SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_event), only, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)),
            };
        }
        if !p.flying() {
            watch.wait(p.morphs());
        } else {
            let _ = DwmFlush();
        }
        let flying = p.flying();
        listen();
        for (event, hwnd) in NEWS.with(|n| std::mem::take(&mut *n.borrow_mut())) {
            p.news(event, hwnd);
        }
        let asked = std::mem::take(&mut locked(&p.plan).moves);
        p.order(asked);
        p.serve();
        let now = Instant::now();
        if flying {
            // Без картинки на экране кадров не дождаться: не крутимся вхолостую.
            if now - last < Duration::from_millis(2) {
                std::thread::sleep(Duration::from_millis(4));
            }
            p.frame((Instant::now() - last).as_secs_f32().clamp(0.001, 0.04));
        } else if !p.flying() {
            let everyone = surveyed.is_none_or(|t| t.elapsed() > Duration::from_secs(1));
            if everyone {
                surveyed = Some(now);
            }
            p.survey(everyone);
            let leave = locked(&p.plan).leave();
            p.closing.tend(&p.stage, leave, everyone);
        }
        last = now;
        p.rest(false);
    }
    for h in hooks.into_iter().chain(moves) {
        let _ = UnhookWinEvent(h);
    }
    for hwnd in p.flights.iter().map(|f| f.hwnd).chain(p.slides.iter().map(|s| s.hwnd)).collect::<Vec<_>>() {
        p.drop_flight(hwnd);
    }
    p.queue.drain(..).for_each(|(hwnd, to)| put(hwnd, to));
    p.let_go();
    p.closing.clear(&p.stage);
    p.rest(true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use windows::core::w;
    use windows::Foundation::Numerics::Matrix4x4;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    const LOOKS: [Look; 3] = [Look::Lamp, Look::Zoom, Look::Pop];

    #[test]
    fn a_window_starts_in_its_icon_and_lands_exactly_in_place() {
        let window = Area::new(300.0, 120.0, 1000.0, 640.0);
        for icon in [Area::new(900.0, 1020.0, 40.0, 40.0), Area::new(200.0, 10.0, 30.0, 30.0)] {
            for look in LOOKS {
                for bounce in [0.0, 1.0] {
                    let at = |t: f32, part: f32| line(look, window, icon, bounce, t, part);
                    let close = |a: f32, b: f32| (a - b).abs() < 0.1;
                    let (up, down) = (at(1.0, 0.0), at(1.0, 1.0));
                    assert!(close(up.0, 300.0) && close(up.1, 1300.0) && close(up.2, 120.0), "{look:?} {up:?}");
                    assert!(close(down.0, 300.0) && close(down.1, 1300.0) && close(down.2, 760.0), "{look:?} {down:?}");
                    if look != Look::Pop {
                        for part in [0.0, 0.5, 1.0] {
                            let (l, r, y) = at(0.0, part);
                            assert!(l >= icon.x - 3.0 && r <= icon.x + icon.w + 3.0 && (y - icon.center().1).abs() <= icon.h, "{look:?} {l} {r} {y}");
                        }
                    }
                    // Ни рывков, ни вывернутых полос.
                    for k in 0..100 {
                        let (t, next) = (k as f32 / 100.0, (k + 1) as f32 / 100.0);
                        for part in [0.0, 0.3, 1.0] {
                            let (a, b) = (at(t, part), at(next, part));
                            assert!(a.1 > a.0 && (a.2 - b.2).abs() < 60.0 && (a.0 - b.0).abs() < 60.0, "{look:?} {t} {a:?} {b:?}");
                        }
                        assert!(at(t, 0.0).2 < at(t, 1.0).2, "{look:?} {t}");
                    }
                }
                assert!(alpha(look, 0.0) == 0.0 && alpha(look, 1.0) == 1.0);
            }
        }
    }

    #[test]
    fn strips_meet_without_gaps() {
        let run = |m: Matrix4x4, x: f32, y: f32| {
            let w = x * m.M14 + y * m.M24 + m.M44;
            ((x * m.M11 + y * m.M21 + m.M41) / w, (x * m.M12 + y * m.M22 + m.M42) / w)
        };
        let (a, b, c) = ([(10.0, 100.0), (500.0, 100.0)], [(80.0, 130.0), (410.0, 130.0)], [(200.0, 190.0), (260.0, 190.0)]);
        let (first, second) = (quad(Area::new(0.0, 0.0, 600.0, 20.0), [a[0], a[1], b[1], b[0]]), quad(Area::new(0.0, 20.0, 600.0, 20.0), [b[0], b[1], c[1], c[0]]));
        for k in 0..=10 {
            let x = k as f32 * 60.0;
            let (p, q) = (run(first, x, 20.0), run(second, x, 20.0));
            assert!((p.0 - q.0).abs() < 0.01 && (p.1 - 130.0).abs() < 0.01 && (q.1 - 130.0).abs() < 0.01, "{p:?} {q:?}");
            let top = run(first, x, 0.0);
            assert!((top.0 - (10.0 + 490.0 * x / 600.0)).abs() < 0.01 && (top.1 - 100.0).abs() < 0.01, "{top:?}");
        }
        // Клетка желе перекошена как угодно, но углы стоят точно.
        let corners = [(5.0, 7.0), (111.0, 0.0), (120.0, 93.0), (-4.0, 80.0)];
        let m = quad(Area::new(300.0, 200.0, 100.0, 90.0), corners);
        for (at, to) in [(300.0, 200.0), (400.0, 200.0), (400.0, 290.0), (300.0, 290.0)].into_iter().zip(corners) {
            let p = run(m, at.0, at.1);
            assert!((p.0 - to.0).abs() < 0.02 && (p.1 - to.1).abs() < 0.02, "{p:?} {to:?}");
        }
    }

    #[test]
    fn a_dragged_window_lags_softly_and_comes_to_rest_in_place() {
        let from = Area::new(100.0, 100.0, 800.0, 500.0);
        for drag in [Drag::Smooth, Drag::Wobbly] {
            let mut j = Jelly::new(drag, from);
            for (u, v) in [(0.0, 0.0), (0.3, 0.8), (1.0, 1.0)] {
                let p = j.at(u, v);
                assert!((p.0 - (100.0 + 800.0 * u)).abs() < 0.01 && (p.1 - (100.0 + 500.0 * v)).abs() < 0.01, "{drag:?} {p:?}");
            }
            // Рывок вправо со скоростью 2000 точек в секунду, держат за заголовок слева.
            let (step, mut to) = (1.0 / 75.0, from);
            for _ in 0..20 {
                to.x += 2000.0 * step;
                assert!(j.follow(to, (0.1, 0.03), step, 0.35));
                for k in 0..10 {
                    let (a, b) = (j.at(k as f32 / 10.0, 0.5), j.at((k + 1) as f32 / 10.0, 0.5));
                    assert!(b.0 - a.0 > 20.0, "{drag:?}: окно вывернулось");
                }
            }
            let lag = |u: f32, v: f32| to.x + to.w * u - j.at(u, v).0;
            assert!((5.0..130.0).contains(&lag(0.0, 0.0)), "{drag:?} {}", lag(0.0, 0.0));
            assert_eq!(lag(1.0, 1.0) > lag(0.0, 0.0) + 20.0, drag == Drag::Wobbly, "{drag:?} {}", lag(1.0, 1.0));
            let frames = (0..400).take_while(|_| j.follow(to, (0.1, 0.03), step, 0.35)).count();
            assert!((5..150).contains(&frames), "{drag:?} {frames}");
            assert!((j.at(1.0, 1.0).0 - (to.x + to.w)).abs() < 0.01);
        }
    }

    #[test]
    fn the_mouse_leads_the_copy_and_the_window_ends_the_ride() {
        // Копию здесь никто не рисует, проверяется только цель.
        let at = |held: bool, resting: bool| {
            let (window, mouse, reach) = (Area::new(100.0, 80.0, 500.0, 300.0), (400.0, 95.0), (250.0, 10.0));
            goal(window, mouse, reach, held && !resting)
        };
        assert_eq!(at(true, false), Area::new(150.0, 85.0, 500.0, 300.0));
        for end in [at(false, false), at(true, true)] {
            assert_eq!(end, Area::new(100.0, 80.0, 500.0, 300.0));
        }
    }

    #[test]
    fn frames_are_counted_while_dragging() {
        let mut p = Pace::new();
        p.since -= Duration::from_secs(1);
        p.last -= Duration::from_millis(50);
        (0..75).for_each(|i| p.frame(i % 3 == 0));
        assert_eq!((p.frames, p.moves), (75, 25));
        assert!(p.worst >= Duration::from_millis(50) && p.told("").contains("кадров 75/с"), "{}", p.told(""));
    }

    #[test]
    fn any_single_motion_keeps_the_thread_running() {
        let off = Motion { windows: Fly::Off, drag: Drag::Off, close: Shut::Off, resize: Morph::Off, ..Motion::default() };
        assert!(!wanted(off));
        for one in [Motion { windows: Fly::Pop, ..off }, Motion { drag: Drag::Wobbly, ..off }, Motion { close: Shut::Fall, ..off }, Motion { resize: Morph::Smooth, ..off }] {
            assert!(wanted(one) && !wanted(Motion { on: false, ..one }), "{one:?}");
        }
    }

    #[test]
    fn a_window_finds_its_icon() {
        let spot = |x: f32, windows: &[isize], app: Option<(&str, &str)>| Spot {
            at: Area::new(x, 0.0, 10.0, 10.0),
            windows: windows.to_vec(),
            app: app.map(|(a, b)| (a.into(), b.into())),
        };
        let spots = vec![spot(1.0, &[], Some(("{X}\\Steam\\steam.exe", "Steam"))), spot(2.0, &[7], None)];
        let plan = Plan { style: Fly::Lamp, drag: Drag::Off, close: Shut::Off, morph: false, speed: 1.0, bounce: 0.0, asleep: false, spots, fresh: Area::new(3.0, 0.0, 10.0, 10.0), dock: 0, moves: Vec::new() };
        let steam = ("C:\\Steam\\steam.exe".to_string(), "Steam".to_string());
        assert_eq!(plan.icon(7, &steam).x, 2.0);
        assert_eq!(plan.icon(8, &steam).x, 1.0);
        assert_eq!(plan.icon(8, &("C:\\other.exe".into(), "Other".into())).x, 3.0);
    }

    unsafe extern "system" fn target_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        use windows::Win32::Graphics::Gdi::*;
        if msg != WM_PAINT {
            return DefWindowProcW(hwnd, msg, w, l);
        }
        let mut p = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut p);
        let brushes = [CreateSolidBrush(COLORREF(0x0070_4020)), CreateSolidBrush(COLORREF(0x00e0_d0c0))];
        for i in 0..25 * 16 {
            let (x, y) = (i % 25, i / 25);
            FillRect(dc, &RECT { left: x * 40, top: y * 40, right: x * 40 + 40, bottom: y * 40 + 40 }, brushes[((x + y) % 2) as usize]);
        }
        for b in brushes {
            let _ = DeleteObject(b);
        }
        let _ = EndPaint(hwnd, &p);
        LRESULT(0)
    }

    /// Делает то же, что Windows при перетаскивании: сообщает о нём и двигает окно, пока мышь захвачена.
    /// Настоящий цикл начинается только с движения мыши, а её мы не трогаем.
    unsafe fn drag_itself(h: HWND) {
        use windows::Win32::UI::Accessibility::NotifyWinEvent;
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
        SetCapture(h);
        NotifyWinEvent(EVENT_SYSTEM_MOVESIZESTART, h, OBJID_WINDOW.0, 0);
        for k in 0..=100 {
            let t = k as f32 / 100.0;
            let (x, y) = (-4600.0 + 620.0 * smooth(t * 2.0) - 300.0 * smooth(t * 2.0 - 1.0), 160.0 + 120.0 * (t * 6.0).sin());
            let _ = SetWindowPos(h, None, x as i32, y as i32, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            std::thread::sleep(Duration::from_millis(9));
        }
        println!("captured={}", GetCapture() == h);
        NotifyWinEvent(EVENT_SYSTEM_MOVESIZEEND, h, OBJID_WINDOW.0, 0);
        let _ = ReleaseCapture();
    }

    /// Чужая программа для проверки ниже: окно за краем экрана, команды приходят строками.
    #[test]
    #[ignore]
    fn target_window() {
        if std::env::var_os("QUINTEX_TARGET").is_none() {
            return;
        }
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW { lpfnWndProc: Some(target_proc), hInstance: instance.into(), lpszClassName: w!("QuintexTarget"), ..Default::default() };
            RegisterClassW(&class);
            let style = WS_EX_APPWINDOW | WS_EX_NOACTIVATE;
            let h = CreateWindowExW(style, class.lpszClassName, w!(""), WS_OVERLAPPEDWINDOW, -4600, 160, 1000, 640, None, None, instance, None).unwrap();
            println!("\nhwnd={}", h.0 as isize);
            let raw = h.0 as isize;
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines().map_while(std::io::Result::ok) {
                    let what = match line.as_str() {
                        "min" => SW_SHOWMINNOACTIVE.0,
                        "drag" => 100,
                        _ => SW_SHOWNOACTIVATE.0,
                    };
                    let _ = PostMessageW(window(raw), WM_APP, WPARAM(what as usize), LPARAM(0));
                }
                std::process::exit(0);
            });
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_APP && msg.wParam.0 == 100 {
                    drag_itself(h);
                } else if msg.message == WM_APP {
                    let _ = ShowWindow(h, SHOW_WINDOW_CMD(msg.wParam.0 as i32));
                }
                DispatchMessageW(&msg);
            }
        }
    }

    struct Target(Child, isize, std::io::Lines<BufReader<std::process::ChildStdout>>);

    impl Target {
        fn new() -> Self {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "flight::tests::target_window", "--nocapture"])
                .env("QUINTEX_TARGET", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut t = Self(child, 0, lines);
            t.1 = t.hear("hwnd=").parse().unwrap();
            t
        }

        fn hear(&mut self, what: &str) -> String {
            self.2.by_ref().map_while(std::io::Result::ok).find_map(|l| l.strip_prefix(what).map(String::from)).unwrap()
        }

        fn say(&mut self, what: &str) -> Instant {
            writeln!(self.0.stdin.as_mut().unwrap(), "{what}").unwrap();
            Instant::now()
        }

        /// Через сколько миллисекунд окно станет спрятанным или показанным.
        fn when(&self, since: Instant, hidden: bool) -> f32 {
            while (cloaked(window(self.1)) != hidden || holds(window(self.1)) != hidden) && since.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(1));
            }
            since.elapsed().as_secs_f32() * 1e3
        }
    }

    impl Drop for Target {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Весь путь на настоящем чужом окне. Оно стоит за краем экрана, и сцена вместе с ним.
    /// cargo test --profile fast --offline flies_off_screen -- --ignored --nocapture
    #[test]
    #[ignore]
    fn flies_off_screen() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let mut t = Target::new();
        let mut flights = Flights::default();
        flights.aim(Vec::new(), Some(Area::new(-3900.0, 1000.0, 46.0, 46.0)), 0);
        locked(&flights.plan).style = Fly::Lamp;
        flights.start(t.0.id());
        std::thread::sleep(Duration::from_millis(500));
        for what in ["show", "min", "restore"] {
            let since = t.say(what);
            let (hidden, back) = (t.when(since, true), t.when(since, false));
            println!("{what}: спрятано на {hidden:.0} мс, показано на {back:.0} мс");
            assert!(hidden < 60.0 && (400.0..900.0).contains(&back), "{what} {hidden} {back}");
            assert_eq!(unsafe { IsIconic(window(t.1)) }.as_bool(), what == "min");
            std::thread::sleep(Duration::from_millis(500));
        }
        // Передумали на полпути: окно возвращается тем же полётом.
        t.say("min");
        std::thread::sleep(Duration::from_millis(200));
        let since = t.say("restore");
        let back = t.when(since, false);
        println!("разворот: показано через {back:.0} мс");
        assert!((60.0..450.0).contains(&back) && !unsafe { IsIconic(window(t.1)) }.as_bool(), "{back}");
        std::thread::sleep(Duration::from_millis(500));
        // Выход из программы посреди полёта.
        let since = t.say("min");
        t.when(since, true);
        drop(flights);
        assert!(!cloaked(window(t.1)) && !holds(window(t.1)));
        // Сбой посреди полёта: окно находит сторож.
        t.say("restore");
        std::thread::sleep(Duration::from_millis(400));
        unsafe {
            SetPropW(window(t.1), MARK, HANDLE(1 as *mut c_void)).unwrap();
            Shell::connect().unwrap().cloak(window(t.1), true).unwrap();
        }
        assert!(cloaked(window(t.1)));
        recover();
        assert!(!cloaked(window(t.1)) && !holds(window(t.1)));
    }

    /// Перетаскивание настоящего чужого окна за краем экрана.
    /// cargo test --profile fast --offline is_dragged_off_screen -- --ignored --nocapture
    #[test]
    #[ignore]
    fn is_dragged_off_screen() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let mut t = Target::new();
        t.say("show");
        std::thread::sleep(Duration::from_millis(400));
        let mut flights = Flights::default();
        flights.start(t.0.id());
        std::thread::sleep(Duration::from_millis(400));
        for drag in [Drag::Wobbly, Drag::Smooth] {
            locked(&flights.plan).drag = drag;
            let since = t.say("drag");
            let hidden = t.when(since, true);
            let captured = t.hear("captured=");
            assert!(cloaked(window(t.1)), "{drag:?}: показали раньше времени");
            let released = Instant::now();
            let back = t.when(released, false);
            println!("{drag:?}: спрятано на {hidden:.0} мс, мышь осталась у окна: {captured}, показано через {back:.0} мс после отпускания");
            assert!(hidden < 80.0 && captured == "true" && back < 1200.0, "{hidden} {captured} {back}");
            let at = place(window(t.1)).unwrap();
            assert_eq!((at.x, at.w, at.h), (-4280.0, 1000.0, 640.0));
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    /// Сцена встаёт под все наши панели, в каком бы порядке те ни лежали.
    /// cargo test --profile fast --offline stands_under_our_panels -- --ignored --nocapture
    #[test]
    #[ignore]
    fn stands_under_our_panels() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let panel = |y| crate::window::Window::new(-4900, y, 100, 30, crate::window::Layer::Panel).unwrap();
            // Как в настоящей программе: док поверх острова.
            let (island, dock) = (panel(0), panel(200));
            let mut stage = Stage::new().unwrap();
            stage.raise(dock.hwnd.0 as isize).unwrap();
            let order: Vec<HWND> = std::iter::successors(Some(dock.hwnd), |h| GetWindow(*h, GW_HWNDNEXT).ok()).take(4000).collect();
            let at = |h: HWND| order.iter().position(|w| *w == h);
            assert!(at(island.hwnd).is_some() && at(island.hwnd) < at(stage.hwnd), "{:?} {:?}", at(island.hwnd), at(stage.hwnd));
            stage.lower();
        }
    }

    /// Своё окно настроек тоже должно прятаться: иначе оно видно всё время, пока летит его копия.
    /// cargo test --profile fast --offline hides_our_own_window -- --ignored --nocapture
    #[test]
    #[ignore]
    fn hides_our_own_window() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let settings = crate::window::Window::new(-4900, 100, 600, 400, crate::window::Layer::App).unwrap();
            let h = settings.hwnd;
            let pump = |ms: u64| {
                let since = Instant::now();
                while since.elapsed() < Duration::from_millis(ms) {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            };
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            pump(300);
            // Когда окно было спрятано, в миллисекундах от команды.
            let watch = |command: SHOW_WINDOW_CMD| {
                let since = Instant::now();
                let _ = ShowWindow(h, command);
                let (mut from, mut to) = (None, None);
                while since.elapsed() < Duration::from_millis(900) {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                    let ms = since.elapsed().as_secs_f32() * 1000.0;
                    match cloaked(h) {
                        true => (from, to) = (from.or(Some(ms)), None),
                        false if from.is_some() => to = to.or(Some(ms)),
                        false => {}
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                (from, to)
            };
            let mut flights = Flights::default();
            flights.aim(Vec::new(), Some(Area::new(-3900.0, 1000.0, 46.0, 46.0)), 0);
            locked(&flights.plan).style = Fly::Lamp;
            flights.start(std::process::id());
            pump(500);
            for round in 0..3 {
                let (min, restore) = (watch(SW_SHOWMINNOACTIVE), watch(SW_SHOWNOACTIVATE));
                println!("круг {round}: сворачивание {min:?}, разворачивание {restore:?}");
                assert!(restore.0.is_some_and(|ms| ms < 60.0) && restore.1.is_some_and(|ms| ms > 300.0), "{restore:?}");
            }
            // Спрятанное окно показали посреди полёта: его прячут снова.
            let _ = watch(SW_SHOWMINNOACTIVE);
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            pump(150);
            assert!(cloaked(h));
            Shell::connect().unwrap().cloak(h, false).unwrap();
            pump(60);
            assert!(cloaked(h), "окно осталось на виду под своей копией");
            pump(700);
            assert!(!cloaked(h));
        }
    }
}
