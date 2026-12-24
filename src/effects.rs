//! Градиентная рамка активного окна; отсюда же управляются затемнение и прозрачность остальных (`shade.rs`).
//! Всё живёт в своём потоке: его будят события Windows, а когда ничего не включено, потока нет.

mod ring;

use std::cell::RefCell;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{s, w};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmFlush, DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_VISIBLE_FRAME_BORDER_THICKNESS, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT,
    DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWCP_ROUNDSMALL, DWMWINDOWATTRIBUTE, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{GetCurrentThread, GetThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::draw::Area;
use crate::motion::{glide, Spring};
use crate::palette::Palette;
use crate::preset::{Motion, WindowBorder, Windows};
use crate::shade::{self, Shade};
use crate::stage::{class_of, cloaked, holds, note, window};
use ring::{Outline, Ring, FASTEST};

/// Как часто проверяем окна, если Windows ни о чём не сообщает.
const BEAT: u32 = 500;
/// То же, пока активное окно спрятано или ещё не определилось.
const SOON: u32 = 30;
/// При смене окна активного на миг нет вовсе: это ещё не рабочий стол.
const BLINK: Duration = Duration::from_millis(150);
/// За сколько секунд рамка переезжает к другому окну.
const MOVE: f32 = 0.24;

/// Что главный цикл сообщает потоку.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Plan {
    config: Windows,
    motion: Motion,
    palette: Palette,
    /// Во весь экран игра или видео: не вмешиваемся.
    asleep: bool,
    /// Поток работает.
    alive: bool,
    /// Активное окно в проверках: настоящее они не трогают.
    front: isize,
}

impl Plan {
    fn wanted(&self) -> bool {
        self.config.border == WindowBorder::Gradient || self.shades()
    }

    fn shades(&self) -> bool {
        self.config.dim > 0.0 || self.config.fade > 0.0
    }
}

pub struct Effects {
    plan: Arc<Mutex<Plan>>,
    running: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl Default for Effects {
    fn default() -> Self {
        let plan = Plan { config: Windows::default(), motion: Motion::default(), palette: Palette::default(), asleep: false, alive: false, front: 0 };
        Self { plan: Arc::new(Mutex::new(plan)), running: None }
    }
}

fn locked(plan: &Mutex<Plan>) -> MutexGuard<'_, Plan> {
    plan.lock().unwrap_or_else(|e| e.into_inner())
}

impl Effects {
    /// Раз в полсекунды из главного цикла.
    pub fn set(&mut self, config: Windows, motion: Motion, palette: Palette, asleep: bool) {
        self.change(0, |p| (p.config, p.motion, p.palette, p.asleep) = (config, motion, palette, asleep));
    }

    /// `only` — следить за одним процессом; 0 — за всеми.
    fn change(&mut self, only: u32, change: impl FnOnce(&mut Plan)) {
        let start = {
            let mut p = locked(&self.plan);
            let was = *p;
            change(&mut p);
            if *p == was && (p.alive || !p.wanted()) {
                return;
            }
            // Поток, которому больше нечего делать, уходит сам и отмечает это здесь же, под замком.
            let start = p.wanted() && !p.alive;
            p.alive |= start;
            start
        };
        if start {
            self.start(only);
        } else if let Some((_, thread)) = &self.running {
            unsafe {
                let _ = PostThreadMessageW(GetThreadId(HANDLE(thread.as_raw_handle())), WM_NULL, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn start(&mut self, only: u32) {
        let (plan, stop) = (self.plan.clone(), Arc::new(AtomicBool::new(false)));
        let flag = stop.clone();
        self.running = Some((stop, std::thread::spawn(move || unsafe { watch(plan, flag, only) })));
    }
}

impl Drop for Effects {
    fn drop(&mut self) {
        if let Some((stop, thread)) = self.running.take() {
            stop.store(true, Relaxed);
            unsafe {
                let _ = PostThreadMessageW(GetThreadId(HANDLE(thread.as_raw_handle())), WM_NULL, WPARAM(0), LPARAM(0));
            }
            let _ = thread.join();
        }
    }
}

/// Возвращает окнам обычный вид, если прошлый запуск не успел.
pub fn recover() {
    shade::recover();
}

/// Кем для нас приходится окно, у которого фокус.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Role {
    /// Рабочий стол, полноэкранная программа или вовсе ничего.
    Nobody,
    /// Меню «Пуск», лаунчер, панели: заберут фокус ненадолго, активным остаётся прежнее окно.
    Passing,
    /// Наши настройки: рамка им не нужна, а в остальном это обычное окно.
    Ours,
    App,
}

/// Что нужно знать об окне, чтобы решить, кто оно.
#[derive(Debug, Clone, Default)]
struct Traits {
    class: String,
    style: u32,
    ex: u32,
    own: bool,
    owned: bool,
    named: bool,
    /// Занимает весь экран, и это не развёрнутое окно с заголовком.
    full: bool,
}

fn framed(style: u32) -> bool {
    style & WS_CAPTION.0 == WS_CAPTION.0 || style & WS_THICKFRAME.0 != 0
}

fn role(t: &Traits) -> Role {
    const SHELL: [&str; 9] = [
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "NotifyIconOverflowWindow",
        "TopLevelWindowForOverflowXamlIsland",
        "XamlExplorerHostIslandWindow",
        "Windows.UI.Core.CoreWindow",
        "MultitaskingViewFrame",
        "ForegroundStaging",
        "#32768",
    ];
    match t.class.as_str() {
        "" | "Progman" | "WorkerW" => Role::Nobody,
        "QuintexSettings" if t.own => Role::Ours,
        _ if t.own => Role::Passing,
        c if SHELL.contains(&c) => Role::Passing,
        _ if t.full => Role::Nobody,
        _ if framed(t.style) || !t.owned && t.named && t.ex & WS_EX_TOOLWINDOW.0 == 0 => Role::App,
        _ => Role::Passing,
    }
}

/// Экран, на котором стоит окно: целиком, без панели задач, и его масштаб.
struct Room {
    whole: RECT,
    work: RECT,
    scale: f32,
}

unsafe fn room(hwnd: HWND) -> Room {
    let monitor: HMONITOR = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(monitor, &mut info);
    let (mut x, mut y) = (96, 96);
    let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    Room { whole: info.rcMonitor, work: info.rcWork, scale: x as f32 / 96.0 }
}

unsafe fn traits(hwnd: HWND, room: &Room) -> Traits {
    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
    let (mut pid, mut r, m) = (0, RECT::default(), room.whole);
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let covers = GetWindowRect(hwnd, &mut r).is_ok() && r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
    Traits {
        class: class_of(hwnd),
        style,
        ex: GetWindowLongW(hwnd, GWL_EXSTYLE) as u32,
        own: pid == std::process::id(),
        owned: GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()),
        named: GetWindowTextLengthW(hwnd) > 0,
        full: covers && !(IsZoomed(hwnd).as_bool() && style & WS_CAPTION.0 == WS_CAPTION.0),
    }
}

/// Окно прилеплено к краю или углу экрана.
fn snapped(hwnd: HWND) -> bool {
    type Arranged = unsafe extern "system" fn(HWND) -> BOOL;
    static ARRANGED: OnceLock<Option<Arranged>> = OnceLock::new();
    let arranged = ARRANGED.get_or_init(|| unsafe {
        // В заголовках Windows этой функции нет, документация велит искать её по имени.
        let found = GetProcAddress(GetModuleHandleW(w!("user32.dll")).ok()?, s!("IsWindowArranged"))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, Arranged>(found))
    });
    arranged.is_some_and(|f| unsafe { f(hwnd) }.as_bool())
}

unsafe fn ask<T: Default>(hwnd: HWND, what: DWMWINDOWATTRIBUTE) -> Option<T> {
    let mut value = T::default();
    DwmGetWindowAttribute(hwnd, what, (&mut value as *mut T).cast(), std::mem::size_of::<T>() as u32).ok().map(|_| value)
}

/// Радиус углов окна при обычном масштабе. `corners` — о чём попросила программа или настройка «Window corners».
/// `flat` — окно прижато к краям экрана, такие Windows не скругляет.
fn radius(corners: DWM_WINDOW_CORNER_PREFERENCE, flat: bool, framed: bool) -> f32 {
    match corners {
        DWMWCP_ROUND if !flat => 8.0,
        DWMWCP_ROUNDSMALL if !flat => 4.0,
        DWMWCP_DEFAULT if !flat && framed => 8.0,
        _ => 0.0,
    }
}

fn area(r: RECT) -> Area {
    Area::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32)
}

/// Рамка вокруг окна. На `lap` она заходит на само окно и закрывает его собственную линию,
/// а у края экрана, где снаружи нет места, уходит внутрь целиком.
fn around(frame: Area, room: Area, radius: f32, width: f32, lap: f32) -> Outline {
    let out = (width - lap).max(0.0);
    // `gap` — сколько от окна до края экрана.
    let side = |gap: f32| gap.abs().min(out);
    let (l, t) = (side(frame.x - room.x), side(frame.y - room.y));
    let (r, b) = (side(room.x + room.w - frame.x - frame.w), side(room.y + room.h - frame.y - frame.h));
    let at = Area::new(frame.x - l, frame.y - t, frame.w + l + r, frame.h + t + b);
    // Внутри рамка скруглена чуть круче самого окна: иначе в углах из-под неё выглядывала бы линия окна.
    Outline { at, radius: if radius > 0.0 { radius + width } else { 0.0 }, width }
}

unsafe fn outline(hwnd: HWND, room: &Room, style: u32, config: &Windows) -> Option<(bool, Outline)> {
    let at = area(ask::<RECT>(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS)?);
    if at.w < 20.0 || at.h < 20.0 {
        return None;
    }
    let (flat, s) = (IsZoomed(hwnd).as_bool() || snapped(hwnd), room.scale);
    // Windows 10 про углы не знает: там они прямые.
    let corners = ask(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE).unwrap_or(DWMWCP_DONOTROUND);
    let line = ask::<u32>(hwnd, DWMWA_VISIBLE_FRAME_BORDER_THICKNESS).unwrap_or(1).clamp(1, 4) as f32;
    Some((flat, around(at, area(room.work), radius(corners, flat, framed(style)) * s, (config.border_width * s).round().max(line), line)))
}

/// Окно, которое обводит рамка, и прижато ли оно: когда это меняется, рамка не прыгает, а переезжает.
type Key = (isize, bool);

/// Рамка в пути: стоит она у своего окна, а отставание от него плавно тает. Поэтому движение самого окна
/// она повторяет точно.
struct Travel {
    key: Key,
    to: Outline,
    /// Насколько ещё не доехали левый, верхний, правый, нижний края и радиус.
    lag: [Spring; 5],
    opacity: f32,
}

impl Default for Travel {
    fn default() -> Self {
        Self { key: (0, false), to: Outline { at: Area::new(0.0, 0.0, 0.0, 0.0), radius: 0.0, width: 1.0 }, lag: Default::default(), opacity: 0.0 }
    }
}

impl Travel {
    fn sides(o: &Outline) -> [f32; 5] {
        [o.at.x, o.at.y, o.at.x + o.at.w, o.at.y + o.at.h, o.radius]
    }

    fn now(&self) -> Outline {
        let to = Self::sides(&self.to);
        let [l, t, r, b, radius] = std::array::from_fn(|i| to[i] + self.lag[i].at);
        let width = self.to.width;
        Outline { at: Area::new(l, t, (r - l).max(width * 2.0), (b - t).max(width * 2.0)), radius: radius.max(0.0), width }
    }

    /// `to` — окно и рамка вокруг него; None — рамке быть негде. true — ещё движется.
    fn follow(&mut self, to: Option<(Key, Outline)>, step: f32, bounce: f32) -> bool {
        if let Some((key, line)) = to {
            if key != self.key {
                let (was, new) = (Self::sides(&self.now()), Self::sides(&line));
                let seen = self.opacity > 0.05;
                self.lag = std::array::from_fn(|i| Spring::new(if seen { was[i] - new[i] } else { 0.0 }));
                self.key = key;
            }
            self.to = line;
        }
        let mut busy = false;
        for s in &mut self.lag {
            busy |= s.follow(0.0, step, MOVE, bounce * 0.5, 0.3);
        }
        let goal = if to.is_some() { 1.0 } else { 0.0 };
        self.opacity = glide(self.opacity, goal, step, if to.is_some() { 0.07 } else { 0.05 }, 0.01);
        busy || self.opacity != goal
    }

    /// Окно пропало с глаз: рамка не должна висеть вокруг пустого места.
    fn vanish(&mut self) {
        self.opacity = 0.0;
    }
}

/// Что случилось с окнами, пока мы спали.
struct News {
    stirred: bool,
    changed: Vec<isize>,
    /// Окно, за движением которого следим.
    front: isize,
}

thread_local! {
    static NEWS: RefCell<News> = const { RefCell::new(News { stirred: true, changed: Vec::new(), front: 0 }) };
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    if child != 0 || hwnd.is_invalid() {
        return;
    }
    let itself = object == OBJID_WINDOW.0;
    NEWS.with(|n| {
        let mut n = n.borrow_mut();
        match event {
            EVENT_OBJECT_LOCATIONCHANGE => n.stirred |= itself && hwnd.0 as isize == n.front,
            // Порядок окон меняется у их общего родителя, какое именно сдвинулось, Windows не говорит.
            EVENT_OBJECT_REORDER => {
                if hwnd == GetDesktopWindow() {
                    let front = n.front;
                    n.stirred = true;
                    n.changed.push(front);
                }
            }
            EVENT_OBJECT_DESTROY | EVENT_OBJECT_SHOW | EVENT_OBJECT_HIDE => {
                // Об исчезнувшем уже не спросить, было ли оно кнопкой внутри другого окна.
                if itself && (event == EVENT_OBJECT_DESTROY || GetAncestor(hwnd, GA_PARENT) == GetDesktopWindow()) {
                    n.stirred |= event != EVENT_OBJECT_DESTROY || hwnd.0 as isize == n.front;
                    n.changed.push(hwnd.0 as isize);
                }
            }
            _ => n.stirred |= itself,
        }
    });
}

unsafe fn listen() {
    crate::system::awake();
    let mut msg = MSG::default();
    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
        DispatchMessageW(&msg);
    }
}

struct Watch {
    ring: Option<Ring>,
    /// Рамку создать не вышло: второй раз не пробуем.
    broken: bool,
    travel: Travel,
    shade: Shade,
    /// Какое активное окно известно `shade`.
    told: Option<isize>,
    /// С какого мига активного окна нет.
    lost: Option<Instant>,
    /// Поток активного окна и подписка на его движения.
    hook: Option<(u32, HWINEVENTHOOK)>,
    /// Окна, за которыми следим, лишь пока включены затемнение или прозрачность.
    crowd: Option<HWINEVENTHOOK>,
    only: u32,
    /// Ждать событий недолго: активное окно вот-вот покажется.
    soon: bool,
}

unsafe fn hook(from: u32, to: u32, process: u32, thread: u32) -> HWINEVENTHOOK {
    SetWinEventHook(from, to, None, Some(on_event), process, thread, WINEVENT_OUTOFCONTEXT)
}

impl Watch {
    /// Подписывается на движения одного только активного окна: общие события сыпались бы без остановки.
    unsafe fn attend(&mut self, front: HWND) {
        NEWS.with(|n| n.borrow_mut().front = front.0 as isize);
        let thread = GetWindowThreadProcessId(front, None);
        if self.hook.is_some_and(|h| h.0 == thread) {
            return;
        }
        self.leave();
        if thread != 0 {
            self.hook = Some((thread, hook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, 0, thread)));
        }
    }

    unsafe fn leave(&mut self) {
        if let Some((_, h)) = self.hook.take() {
            let _ = UnhookWinEvent(h);
        }
    }

    unsafe fn crowd(&mut self, on: bool) {
        if on && self.crowd.is_none() {
            self.crowd = Some(hook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, self.only, 0));
        } else if let Some(h) = self.crowd.take_if(|_| !on) {
            let _ = UnhookWinEvent(h);
        }
    }

    unsafe fn tell(&mut self, front: Option<isize>) {
        if self.told != front {
            self.told = front;
            self.shade.active(front.map(window));
        }
    }

    /// Смотрит, какое окно активно, и говорит, где быть рамке.
    unsafe fn look(&mut self, p: &Plan) -> Option<(Key, Outline)> {
        let front = if cfg!(test) { window(p.front) } else { GetForegroundWindow() };
        let id = front.0 as isize;
        self.soon = front.is_invalid();
        let since = *self.lost.get_or_insert_with(Instant::now);
        if front.is_invalid() && !p.asleep {
            if since.elapsed() > BLINK {
                self.soon = false;
                self.tell(None);
            }
            return None;
        }
        self.lost = None;
        let room = room(front);
        let t = traits(front, &room);
        let role = if p.asleep { Role::Nobody } else { role(&t) };
        match role {
            Role::Nobody => self.tell(None),
            Role::Passing => {}
            Role::Ours | Role::App => {
                self.attend(front);
                self.tell(Some(id));
            }
        }
        if role == Role::Nobody && t.full {
            self.travel.vanish();
        }
        if role != Role::App || p.config.border != WindowBorder::Gradient {
            return None;
        }
        // Окно, которое везут или запускают наши полёты, спрятано, а его копия далеко от него.
        if holds(front) || cloaked(front) || IsIconic(front).as_bool() || !IsWindowVisible(front).as_bool() {
            self.soon = true;
            if self.travel.key.0 == id {
                self.travel.vanish();
            }
            return None;
        }
        outline(front, &room, t.style, &p.config).map(|(flat, line)| ((id, flat), line))
    }

    unsafe fn draw(&mut self, p: &Plan) -> windows::core::Result<()> {
        if self.travel.opacity <= 0.0 || self.broken {
            self.ring.iter_mut().for_each(|r| r.hide());
            return Ok(());
        }
        if self.ring.is_none() {
            self.ring = Some(Ring::new()?);
        }
        let Some(ring) = &mut self.ring else { return Ok(()) };
        let speed = p.motion.speed;
        ring.paint([p.palette.accent, p.palette.accent2], if p.motion.on { 0.4 / speed.max(0.1) } else { 0.0 })?;
        ring.flow(if p.motion.on { p.config.border_flow * speed * FASTEST } else { 0.0 })?;
        ring.show(window(self.travel.key.0), self.travel.now(), self.travel.opacity)
    }

    /// `time` — сколько секунд прошло. true — нужен следующий кадр.
    unsafe fn frame(&mut self, p: &Plan, time: f32) -> bool {
        self.crowd(p.shades());
        self.shade.set(p.config.dim, p.config.fade, &p.motion);
        let to = self.look(p);
        for h in NEWS.with(|n| std::mem::take(&mut n.borrow_mut().changed)) {
            self.shade.changed(window(h));
        }
        let step = if p.motion.on { time * p.motion.speed } else { 0.0 };
        let mut busy = self.travel.follow(to, step, p.motion.bounce);
        if let Err(e) = self.draw(p) {
            note(|| format!("нет рамки: {e}"));
            self.broken = true;
        }
        busy &= !self.broken;
        self.shade.frame(time) | busy
    }
}

unsafe fn watch(plan: Arc<Mutex<Plan>>, stop: Arc<AtomicBool>, only: u32) {
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    let mut w = Watch {
        ring: None,
        broken: false,
        travel: Travel::default(),
        shade: Shade::new(),
        told: None,
        lost: None,
        hook: None,
        crowd: None,
        only,
        soon: false,
    };
    let hooks = [
        hook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, only, 0),
        hook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND, only, 0),
        hook(EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED, only, 0),
        hook(EVENT_OBJECT_REORDER, EVENT_OBJECT_REORDER, only, 0),
    ];
    // Первый кадр ничего не ждёт.
    let (mut last, mut seen, mut busy) = (Instant::now(), None, true);
    while !stop.load(Relaxed) {
        if busy {
            let _ = DwmFlush();
        } else {
            MsgWaitForMultipleObjectsEx(None, if w.soon { SOON } else { BEAT }, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
        listen();
        let now = Instant::now();
        if busy && now - last < Duration::from_millis(2) {
            // Без картинки на экране кадров не дождаться: не крутимся вхолостую.
            std::thread::sleep(Duration::from_millis(4));
        }
        let p = *locked(&plan);
        let due = now - last >= Duration::from_millis(if w.soon { SOON } else { BEAT } as u64 - 5);
        if !NEWS.with(|n| std::mem::take(&mut n.borrow_mut().stirred)) && !busy && !due && seen == Some(p) {
            continue;
        }
        seen = Some(p);
        // После простоя прошедшее время ни о чём не говорит: начинаем с обычного кадра.
        let time = if busy { last.elapsed().as_secs_f32().clamp(0.001, 0.05) } else { 0.012 };
        last = Instant::now();
        busy = w.frame(&p, time);
        // Изменения уходят на экран, когда поток разбирает свои сообщения.
        listen();
        if !busy && !p.wanted() {
            let mut p = locked(&plan);
            if !p.wanted() {
                p.alive = false;
                break;
            }
        }
    }
    w.shade.clear();
    w.crowd(false);
    w.leave();
    for h in hooks {
        let _ = UnhookWinEvent(h);
    }
}

#[cfg(test)]
mod tests;
