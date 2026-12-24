//! Тайлинг: окна программ сами делят экран без нахлёстов.
//! Следит за ними отдельный поток: он слушает Windows и решает, где кому стоять. Двигает окна
//! главный цикл, через `Flights::glide`: так они едут плавно и не спорят с остальными анимациями.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::{GetThreadId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::apps::Apps;
use crate::blocks::dock::{belongs, process_path};
use crate::blocks::widget::names;
use crate::draw::Area;
use crate::flight::Flights;
use crate::hint::Hint;
use crate::layout::{arrange, resized, tile_at, Splits};
use crate::palette::Rgb;
use crate::preset::{Motion, Tiling};
use crate::stage::{class_of, cloaked, holds, window};

/// Уже этого окном пользоваться нельзя, даже если программа согласна. В логических пикселях.
const LEAST: (f32, f32) = (220.0, 140.0);
/// Насколько окно может не попасть в плитку: программы, не знающие про масштаб экрана, округляют.
const NEAR: f32 = 2.0;
/// Терминалы подгоняют размер под целые буквы: такая прибавка ещё не отказ. В логических пикселях.
const LETTER: f32 = 24.0;
/// Край, не дотянутый до края экрана меньше чем на столько, встаёт на место. В логических пикселях.
const SNAP: f32 = 16.0;
/// Как часто сверяемся с экраном без повода: вдруг сменился размер монитора или дока.
const TICK: Duration = Duration::from_millis(500);
/// Столько окно должно простоять, чтобы считать его приехавшим.
const CALM: Duration = Duration::from_millis(400);
/// Не чаще соседи догоняют границу, которую тянут мышью.
const CHASE: Duration = Duration::from_millis(30);
/// Смена рабочего стола прячет и показывает окна по одному: ждём, пока закончит.
const SWITCH: Duration = Duration::from_millis(80);

type Move = (isize, Area);

/// Монитор. Всё в пикселях экрана.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Screen {
    id: isize,
    whole: Area,
    /// Без панелей.
    work: Area,
    scale: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Role {
    /// Раскладка его не касается: диалог, панель, исключение из настроек.
    Never,
    /// Места сейчас не занимает, но вернётся на своё: свёрнуто, развёрнуто, на другом рабочем столе.
    Away,
    /// Во весь экран: место за ним остаётся, а двигать нельзя.
    Full,
    Tile,
}

/// Что известно об окне прямо сейчас.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Facts {
    style: u32,
    ex: u32,
    owned: bool,
    /// Наше, программы с правами администратора или из списка исключений.
    alien: bool,
    /// Наименьший размер равен наибольшему.
    fixed: bool,
    /// Закрывает монитор целиком.
    covers: bool,
    minimized: bool,
    maximized: bool,
    /// Не видно, и спрятали его не мы.
    hidden: bool,
}

fn role(f: &Facts) -> Role {
    let has = |style: WINDOW_STYLE| f.style & style.0 == style.0;
    let marked = |ex: WINDOW_EX_STYLE| f.ex & ex.0 != 0;
    if f.alien || f.owned || f.fixed || has(WS_CHILD) || marked(WS_EX_TOOLWINDOW) {
        return Role::Never;
    }
    // Браузер на весь экран снимает с себя и рамку, и заголовок, поэтому это раньше проверки рамки.
    if f.covers && !has(WS_CAPTION) {
        return if f.hidden || f.minimized { Role::Away } else { Role::Full };
    }
    // Поверх всех держат то, что должно висеть над остальными: картинку в картинке, заметки.
    if !has(WS_THICKFRAME) || marked(WS_EX_TOPMOST) || !marked(WS_EX_APPWINDOW) && (!has(WS_CAPTION) || marked(WS_EX_NOACTIVATE)) {
        return Role::Never;
    }
    if f.hidden || f.minimized || f.maximized { Role::Away } else { Role::Tile }
}

/// Окно глазами раскладки.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Guest {
    hwnd: isize,
    role: Role,
    /// Видимые края, без невидимых рамок Windows.
    frame: Area,
    /// Меньше программа не соглашается.
    least: (i32, i32),
}

/// Один монитор: окна по порядку мест и доли, которые выбрал пользователь.
#[derive(Clone)]
struct Board {
    screen: Screen,
    order: Vec<isize>,
    splits: Splits,
    trims: Trims,
}

/// Окна, которые пользователь сделал меньше плитки со стороны края экрана, где соседа двигать некого.
#[derive(Clone, Default)]
struct Trims {
    /// Кто и в каком порядке стоял на мониторе: при другом составе окна снова занимают плитки целиком.
    among: Vec<isize>,
    /// Отступы внутрь плитки: слева, сверху, справа и снизу.
    by: HashMap<isize, [f32; 4]>,
}

/// Насколько окно `to` уже плитки `tile` с тех сторон, где за плиткой край места `room`.
fn cut(room: Area, tile: Area, to: Area, snap: f32) -> [f32; 4] {
    let side = |outer: bool, by: f32| if outer && by > snap { by.round() } else { 0.0 };
    [
        side(tile.x <= room.x + NEAR, to.x - tile.x),
        side(tile.y <= room.y + NEAR, to.y - tile.y),
        side(tile.x + tile.w >= room.x + room.w - NEAR, tile.x + tile.w - to.x - to.w),
        side(tile.y + tile.h >= room.y + room.h - NEAR, tile.y + tile.h - to.y - to.h),
    ]
}

/// Плитка с отступами внутрь; меньше `least` не делаем.
fn trimmed(t: Area, [left, top, right, bottom]: [f32; 4], least: (i32, i32)) -> Area {
    let side = |at: f32, len: f32, a: f32, b: f32, least: i32| {
        let spare = (len - least as f32).max(0.0);
        let a = a.min(spare);
        (at + a, len - a - b.min(spare - a))
    };
    let (x, w) = side(t.x, t.w, left, right, least.0);
    let (y, h) = side(t.y, t.h, top, bottom, least.1);
    Area::new(x, y, w, h)
}

/// Что значит бросить окно в этой точке.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Fate {
    Back,
    Swap(isize),
    /// На другой монитор, перед этим окном или последним.
    Join(isize, Option<isize>),
}

/// Кто где стоит. С Windows не разговаривает.
#[derive(Clone, Default)]
struct Desk {
    config: Tiling,
    boards: Vec<Board>,
    guests: Vec<Guest>,
}

/// Помещаются ли окна: внутри места, не меньше своего предела и не друг на друге.
fn fits(room: Area, tiles: &[Area], least: &[(i32, i32)]) -> bool {
    let inside = |t: &Area| t.x >= room.x - 0.5 && t.y >= room.y - 0.5 && t.x + t.w <= room.x + room.w + 0.5 && t.y + t.h <= room.y + room.h + 0.5;
    let apart = |a: &Area, b: &Area| a.x >= b.x + b.w || b.x >= a.x + a.w || a.y >= b.y + b.h || b.y >= a.y + a.h;
    let fair = tiles.iter().zip(least).all(|(t, l)| inside(t) && t.w >= l.0 as f32 && t.h >= l.1 as f32);
    fair && tiles.iter().enumerate().all(|(i, a)| tiles[..i].iter().all(|b| apart(a, b)))
}

fn near(a: Area, b: Area) -> bool {
    let close = |a: f32, b: f32| (a - b).abs() <= NEAR;
    close(a.x, b.x) && close(a.y, b.y) && close(a.w, b.w) && close(a.h, b.h)
}

impl Desk {
    fn guest(&self, hwnd: isize) -> Option<&Guest> {
        self.guests.iter().find(|g| g.hwnd == hwnd)
    }

    fn everyone(&self) -> Vec<isize> {
        self.boards.iter().flat_map(|b| b.order.iter().copied()).collect()
    }

    fn board(&self, hwnd: isize) -> Option<usize> {
        self.boards.iter().position(|b| b.order.contains(&hwnd))
    }

    /// Монитор, на котором эта точка, иначе ближайший.
    fn under(&self, (x, y): (f32, f32)) -> Option<usize> {
        let far = |a: &Area| (x - x.clamp(a.x, a.x + a.w - 1.0)).hypot(y - y.clamp(a.y, a.y + a.h - 1.0));
        (0..self.boards.len()).min_by(|a, b| far(&self.boards[*a].screen.whole).total_cmp(&far(&self.boards[*b].screen.whole)))
    }

    fn configure(&mut self, config: &Tiling) {
        if config.layout != self.config.layout {
            // Доли одной раскладки в другой ничего не значат.
            self.boards.iter_mut().for_each(|b| (b.splits, b.trims) = Default::default());
        }
        self.config = config.clone();
    }

    /// Сверяет списки с тем, что есть: ушедшие забыты, новые в конце, остальные на своих местах.
    fn refresh(&mut self, screens: &[Screen], guests: Vec<Guest>) {
        self.guests = guests;
        // С отключённого монитора Windows окна уже переставила: принимаем их там, где они теперь.
        let mut fresh = Vec::new();
        self.boards.retain_mut(|b| {
            // После сна тот же монитор возвращается под другим номером.
            let same = |s: &&Screen| s.id == b.screen.id;
            let now = screens.iter().find(same).or_else(|| screens.iter().find(|s| s.whole == b.screen.whole));
            match now {
                Some(s) => b.screen = *s,
                None => fresh.append(&mut b.order),
            }
            now.is_some()
        });
        for s in screens {
            if !self.boards.iter().any(|b| b.screen.id == s.id) {
                self.boards.push(Board { screen: *s, order: Vec::new(), splits: Splits::default(), trims: Trims::default() });
            }
        }
        let guests = &self.guests;
        self.boards.iter_mut().for_each(|b| b.order.retain(|h| guests.iter().any(|g| g.hwnd == *h && g.role != Role::Never)));
        fresh.extend(self.guests.iter().map(|g| g.hwnd));
        for hwnd in fresh {
            let Some(g) = self.guest(hwnd).filter(|g| g.role == Role::Tile) else { continue };
            if let Some(b) = self.under(g.frame.center()).filter(|_| self.board(hwnd).is_none()) {
                self.boards[b].order.push(hwnd);
            }
        }
    }

    fn room(&self, b: &Board) -> Area {
        let w = b.screen.work.inset((self.config.margin * b.screen.scale).round());
        Area::new(w.x, w.y, w.w.max(1.0), w.h.max(1.0))
    }

    fn gap(&self, b: &Board) -> i32 {
        (self.config.gap * b.screen.scale).round() as i32
    }

    /// Плитки одного монитора. Кому места не хватило, того в списке нет: он остаётся плавать сверху.
    fn laid(&self, b: &Board) -> Vec<Move> {
        let (inside, mut tiles, least) = self.whole(b);
        if b.trims.among == inside {
            for ((hwnd, tile), least) in inside.iter().zip(&mut tiles).zip(least) {
                if let Some(by) = b.trims.by.get(hwnd) {
                    *tile = trimmed(*tile, *by, least);
                }
            }
        }
        inside.into_iter().zip(tiles).collect()
    }

    /// Кто из окон монитора помещается, их плитки целиком и наименьшие размеры.
    fn whole(&self, b: &Board) -> (Vec<isize>, Vec<Area>, Vec<(i32, i32)>) {
        let (room, gap, k) = (self.room(b), self.gap(b), b.screen.scale);
        let present = b.order.iter().filter_map(|h| self.guest(*h)).filter(|g| matches!(g.role, Role::Tile | Role::Full));
        let (mut inside, mut least, mut tiles) = (Vec::new(), Vec::new(), Vec::new());
        for g in present {
            least.push((g.least.0.max((LEAST.0 * k) as i32), g.least.1.max((LEAST.1 * k) as i32)));
            let next = arrange(room, least.len(), self.config.layout, &b.splits, gap, &least);
            if fits(room, &next, &least) {
                inside.push(g.hwnd);
                tiles = next;
            } else {
                least.pop();
            }
        }
        (inside, tiles, least)
    }

    fn tiles(&self) -> Vec<Move> {
        self.boards.iter().flat_map(|b| self.laid(b)).collect()
    }

    fn tile(&self, hwnd: isize) -> Option<Area> {
        self.laid(&self.boards[self.board(hwnd)?]).into_iter().find(|t| t.0 == hwnd).map(|t| t.1)
    }

    fn fate(&self, hwnd: isize, point: (i32, i32)) -> Fate {
        let (own, over) = (self.board(hwnd), self.under((point.0 as f32, point.1 as f32)));
        let Some(b) = over.map(|b| &self.boards[b]) else { return Fate::Back };
        let tiles = self.laid(b);
        if own == over && self.adrift(hwnd) {
            return Fate::Back;
        }
        let areas: Vec<Area> = tiles.iter().map(|t| t.1).collect();
        let other = tile_at(&areas, point).map(|i| tiles[i].0).filter(|h| *h != hwnd);
        match other {
            _ if own != over => Fate::Join(b.screen.id, other),
            Some(other) => Fate::Swap(other),
            None => Fate::Back,
        }
    }

    /// Окну не хватило места, и оно плавает сверху: по своему монитору пользователь волен таскать его как угодно.
    fn adrift(&self, hwnd: isize) -> bool {
        self.guest(hwnd).is_some_and(|g| g.role == Role::Tile) && self.tile(hwnd).is_none()
    }

    /// Окно бросили в точке `point`.
    fn land(&mut self, hwnd: isize, point: (i32, i32)) {
        match self.fate(hwnd, point) {
            Fate::Back => {}
            Fate::Swap(other) => {
                let Some(b) = self.board(hwnd) else { return };
                for h in &mut self.boards[b].order {
                    *h = if *h == hwnd { other } else if *h == other { hwnd } else { *h };
                }
            }
            Fate::Join(screen, before) => {
                self.boards.iter_mut().for_each(|b| b.order.retain(|h| *h != hwnd));
                if let Some(b) = self.boards.iter_mut().find(|b| b.screen.id == screen) {
                    let i = before.and_then(|o| b.order.iter().position(|h| *h == o)).unwrap_or(b.order.len());
                    b.order.insert(i, hwnd);
                }
            }
        }
    }

    /// Куда окно встанет, если бросить его здесь.
    fn preview(&self, hwnd: isize, point: (i32, i32)) -> Option<Area> {
        let mut next = self.clone();
        // Развёрнутое, едва его потянули, стало обычным.
        next.guests.iter_mut().filter(|g| g.hwnd == hwnd).for_each(|g| g.role = Role::Tile);
        next.land(hwnd, point);
        next.tile(hwnd)
    }

    /// Окно растянули за край до `to`. `before` — доли до того, как за него взялись.
    fn stretch(&mut self, hwnd: isize, before: &Splits, to: Area) {
        let Some(b) = self.board(hwnd) else { return };
        let (inside, ..) = self.whole(&self.boards[b]);
        let Some(i) = inside.iter().position(|h| *h == hwnd) else { return };
        let (room, gap) = (self.room(&self.boards[b]), self.gap(&self.boards[b]));
        self.boards[b].splits = resized(room, inside.len(), self.config.layout, before, gap, i, to);
        // Границы с соседями уже встали, а у края экрана двигать некого: там окно становится меньше плитки.
        let (_, tiles, _) = self.whole(&self.boards[b]);
        let Some(tile) = tiles.get(i) else { return };
        let by = cut(room, *tile, to, SNAP * self.boards[b].screen.scale);
        let trims = &mut self.boards[b].trims;
        if trims.among != inside {
            *trims = Trims { among: inside, by: HashMap::new() };
        }
        trims.by.insert(hwnd, by);
    }
}

/// Как окно держат мышью.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Grip {
    Move,
    Size,
}

/// Растянутое окно хотя бы одним краем по каждой оси стоит на месте, а перенесённое сдвинулось целиком.
fn grip(from: Area, now: Area) -> Option<Grip> {
    let still = |a: f32, b: f32| (a - b).abs() <= NEAR;
    let (left, right) = (still(from.x, now.x), still(from.x + from.w, now.x + now.w));
    let (top, bottom) = (still(from.y, now.y), still(from.y + from.h, now.y + now.h));
    match (left && right, top && bottom) {
        (true, true) => None,
        _ if (left || right) && (top || bottom) => Some(Grip::Size),
        _ => Some(Grip::Move),
    }
}

/// Плитка, у которой сдвинулись только те края, что сдвинулись у окна.
fn pulled(tile: Area, from: Area, now: Area) -> Area {
    let edge = |tile: f32, from: f32, now: f32| if (from - now).abs() <= NEAR { tile } else { now };
    let (x, y) = (edge(tile.x, from.x, now.x), edge(tile.y, from.y, now.y));
    let (r, b) = (edge(tile.x + tile.w, from.x + from.w, now.x + now.w), edge(tile.y + tile.h, from.y + from.h, now.y + now.h));
    Area::new(x, y, r - x, b - y)
}

/// Просьба окну встать на плитку.
struct Order {
    tile: Area,
    sent: Instant,
    /// Сколько раз повторяли.
    tries: u32,
    /// Уже стояло на плитке.
    arrived: bool,
    /// Где окно стояло и с какого мига.
    seen: (Area, Instant),
}

#[derive(Debug, PartialEq)]
enum Reply {
    There,
    Wait,
    Again,
    /// Просить дальше бесполезно.
    Refused,
}

impl Order {
    fn new(tile: Area, frame: Area, now: Instant) -> Self {
        Self { tile, sent: now, tries: 0, arrived: false, seen: (frame, now) }
    }

    fn check(&mut self, frame: Area, now: Instant) -> Reply {
        if self.seen.0 != frame {
            self.seen = (frame, now);
        }
        if near(frame, self.tile) {
            // Программа, которая раз за разом уходит с места, не должна драться с нами вечно.
            if now - self.sent > CALM * 12 {
                self.tries = 0;
            }
            self.arrived = true;
            return Reply::There;
        }
        if now - self.seen.1 < CALM || now - self.sent < CALM * 2 {
            return Reply::Wait;
        }
        if self.tries >= 2 {
            return Reply::Refused;
        }
        (self.tries, self.sent) = (self.tries + 1, now);
        Reply::Again
    }
}

/// Что главный цикл сообщает потоку.
#[derive(Clone, PartialEq)]
struct Plan {
    config: Tiling,
    /// Исключения: идентификатор и имя.
    float: Vec<(String, String)>,
    /// Как движется и какого цвета подсветка места.
    motion: Motion,
    accent: Rgb,
    scale: f32,
    /// Во весь экран игра или видео: не вмешиваемся.
    asleep: bool,
}

struct Running {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    moves: Receiver<Vec<Move>>,
}

impl Running {
    fn wake(&self) {
        unsafe {
            let _ = PostThreadMessageW(GetThreadId(HANDLE(self.thread.as_raw_handle())), WM_NULL, WPARAM(0), LPARAM(0));
        }
    }

    fn stop(&self) {
        self.stop.store(true, Relaxed);
        self.wake();
    }
}

pub struct Tiler {
    plan: Arc<Mutex<Plan>>,
    running: Option<Running>,
}

impl Default for Tiler {
    fn default() -> Self {
        let plan = Plan { config: Tiling::default(), float: Vec::new(), motion: Motion::default(), accent: Rgb(0, 0, 0), scale: 1.0, asleep: false };
        Self { plan: Arc::new(Mutex::new(plan)), running: None }
    }
}

fn locked(plan: &Mutex<Plan>) -> MutexGuard<'_, Plan> {
    plan.lock().unwrap_or_else(|e| e.into_inner())
}

/// Программы из строки настроек. По идентификатору окно узнаётся надёжнее, чем по имени.
fn floating(float: &str, apps: &Apps) -> Vec<(String, String)> {
    names(float).into_iter().map(|n| (apps.by_name(n).map(|a| a.id.clone()).unwrap_or_default(), n.to_string())).collect()
}

impl Tiler {
    /// Раз в полсекунды из главного цикла. `asleep` — на экране полноэкранная программа.
    pub fn set(&mut self, config: &Tiling, apps: &Apps, motion: Motion, accent: Rgb, scale: f32, asleep: bool, flights: &Flights) {
        let plan = Plan { config: config.clone(), float: floating(&config.float, apps), motion, accent, scale, asleep };
        let changed = std::mem::replace(&mut *locked(&self.plan), plan.clone()) != plan;
        match &self.running {
            Some(r) if !config.on => r.stop(),
            Some(r) if changed => r.wake(),
            None if config.on => self.start(0, Vec::new()),
            _ => {}
        }
        self.turn(flights);
    }

    /// Каждый оборот главного цикла: двигает окна, о которых попросил поток.
    pub fn turn(&mut self, flights: &Flights) {
        let Some(r) = &self.running else { return };
        loop {
            match r.moves.try_recv() {
                Ok(moves) => flights.glide(&moves),
                Err(TryRecvError::Empty) => return,
                // Поток вернул окна на прежние места и ушёл.
                Err(TryRecvError::Disconnected) => break,
            }
        }
        self.running = None;
    }

    /// Перед выходом: окна возвращаются туда, где были до раскладки.
    pub fn leave(&mut self, flights: &Flights) {
        let Some(r) = self.running.take() else { return };
        r.stop();
        let started = Instant::now();
        while let Ok(moves) = r.moves.recv_timeout(Duration::from_millis(500).saturating_sub(started.elapsed())) {
            flights.glide(&moves);
        }
    }

    /// `only` — трогать окна одного процесса, 0 — всех. `screens` — выдуманные мониторы вместо настоящих. То и другое для проверок.
    fn start(&mut self, only: u32, screens: Vec<Screen>) {
        let (plan, stop, (send, moves)) = (self.plan.clone(), Arc::new(AtomicBool::new(false)), std::sync::mpsc::channel());
        let flag = stop.clone();
        let thread = std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            Watcher::new(plan, only, screens, send).run(&flag);
        });
        self.running = Some(Running { stop, thread, moves });
    }
}

thread_local! {
    static NEWS: RefCell<Vec<(u32, isize)>> = const { RefCell::new(Vec::new()) };
    /// Окна, которых касается раскладка: про остальные события сыплются тысячами и никому не нужны.
    static OURS: RefCell<HashSet<isize>> = RefCell::default();
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object != OBJID_WINDOW.0 || child != 0 || hwnd.is_invalid() {
        return;
    }
    let h = hwnd.0 as isize;
    // Вкладка, вытянутая из браузера, становится окном уже в руке: такое тоже нельзя вырывать.
    let newcomer = matches!(event, EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED | EVENT_SYSTEM_MOVESIZESTART) && candidate(hwnd);
    if newcomer || OURS.with(|o| o.borrow().contains(&h)) {
        NEWS.with(|n| {
            let mut n = n.borrow_mut();
            if n.last() != Some(&(event, h)) {
                n.push((event, h));
            }
        });
    }
}

unsafe fn listen() {
    crate::system::awake();
    let mut msg = MSG::default();
    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
        DispatchMessageW(&msg);
    }
}

/// Быстрая проверка до всех остальных: на экране сотни окон, а программ среди них десяток.
unsafe fn candidate(hwnd: HWND) -> bool {
    let (style, ex) = (GetWindowLongW(hwnd, GWL_STYLE) as u32, GetWindowLongW(hwnd, GWL_EXSTYLE) as u32);
    let need = WS_VISIBLE.0 | WS_THICKFRAME.0;
    style & need == need && style & WS_CHILD.0 == 0 && ex & WS_EX_TOOLWINDOW.0 == 0
}

fn area(r: RECT) -> Area {
    Area::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32)
}

/// Видимые края окна и сколько вокруг них невидимой рамки: слева, сверху, справа, снизу.
unsafe fn frame(hwnd: HWND) -> Option<(Area, [f32; 4])> {
    let (mut all, mut seen) = (RECT::default(), RECT::default());
    GetWindowRect(hwnd, &mut all).ok()?;
    if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, (&mut seen as *mut RECT).cast(), std::mem::size_of::<RECT>() as u32).is_err() {
        seen = all;
    }
    let edges = [seen.left - all.left, seen.top - all.top, all.right - seen.right, all.bottom - seen.bottom];
    Some((area(seen), edges.map(|e| if (0..64).contains(&e) { e as f32 } else { 0.0 })))
}

/// Спрашивает у окна наименьший и наибольший размер. None — ему сейчас не до нас.
unsafe fn limits(hwnd: HWND) -> Option<(POINT, POINT)> {
    let of = |x, y| POINT { x: GetSystemMetrics(x), y: GetSystemMetrics(y) };
    let mut m = MINMAXINFO { ptMaxSize: of(SM_CXMAXIMIZED, SM_CYMAXIMIZED), ptMinTrackSize: of(SM_CXMINTRACK, SM_CYMINTRACK), ptMaxTrackSize: of(SM_CXMAXTRACK, SM_CYMAXTRACK), ..Default::default() };
    let answer = SendMessageTimeoutW(hwnd, WM_GETMINMAXINFO, WPARAM(0), LPARAM(&mut m as *mut MINMAXINFO as isize), SMTO_ABORTIFHUNG, 60, None);
    (answer.0 != 0).then_some((m.ptMinTrackSize, m.ptMaxTrackSize))
}

/// Запущена ли программа с правами администратора. None — Windows не говорит, а значит, и двигать не даст.
unsafe fn elevated(pid: u32) -> Option<bool> {
    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut token = HANDLE::default();
    let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
    let _ = CloseHandle(process);
    opened.ok()?;
    let (mut answer, mut size) = (TOKEN_ELEVATION::default(), 0);
    let asked = GetTokenInformation(token, TokenElevation, Some((&mut answer as *mut TOKEN_ELEVATION).cast()), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut size);
    let _ = CloseHandle(token);
    asked.ok().map(|_| answer.TokenIsElevated != 0)
}

unsafe fn windows_now() -> Vec<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> BOOL {
        // `list` — указатель на Vec ниже, живёт весь вызов EnumWindows.
        (*(list.0 as *mut Vec<HWND>)).push(hwnd);
        TRUE
    }
    let mut all = Vec::new();
    let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut Vec<HWND> as isize));
    all
}

/// `usual` — масштаб на случай, если монитор свой не назовёт.
unsafe fn screens_now(usual: f32) -> Vec<Screen> {
    unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        // `list` — указатель на Vec ниже, живёт весь вызов EnumDisplayMonitors.
        (*(list.0 as *mut Vec<HMONITOR>)).push(monitor);
        TRUE
    }
    let mut all: Vec<HMONITOR> = Vec::new();
    let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut all as *mut Vec<HMONITOR> as isize));
    let screen = |m: HMONITOR| {
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (mut x, mut y) = (0, 0);
        let scale = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y).map_or(usual, |_| x as f32 / 96.0);
        GetMonitorInfoW(m, &mut info).as_bool().then(|| Screen { id: m.0 as isize, whole: area(info.rcMonitor), work: area(info.rcWork), scale })
    };
    all.into_iter().filter_map(screen).collect()
}

/// Где мышь. Проверки её не трогают: там за неё середина заголовка.
fn pointer(frame: Area) -> (i32, i32) {
    let mut c = POINT { x: (frame.x + frame.w / 2.0) as i32, y: frame.y as i32 + 12 };
    if !cfg!(test) {
        let _ = unsafe { GetCursorPos(&mut c) };
    }
    (c.x, c.y)
}

/// Держат ли кнопку мыши. В проверках это решают они сами.
#[cfg(not(test))]
fn pressed() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    [VK_LBUTTON, VK_RBUTTON].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0)
}

#[cfg(test)]
use tests::pressed;

/// Что мы узнали об окне один раз.
struct Known {
    /// Когда увидели впервые.
    met: Instant,
    pid: u32,
    exe: String,
    /// Наше или с правами администратора.
    alien: bool,
    fixed: bool,
    asked: u32,
    /// Меньше не бывает: со слов программы и по опыту.
    told: (i32, i32),
    learned: (i32, i32),
}

/// Где окно стояло до раскладки.
struct Home {
    at: Area,
    normal: RECT,
}

/// Окно в руке пользователя.
struct Held {
    hwnd: isize,
    from: Area,
    tile: Option<Area>,
    splits: Splits,
    grip: Option<Grip>,
    chased: Instant,
}

struct Watcher {
    plan: Arc<Mutex<Plan>>,
    now: Plan,
    only: u32,
    fake: Vec<Screen>,
    send: Sender<Vec<Move>>,
    desk: Desk,
    hint: Hint,
    desktops: Option<IVirtualDesktopManager>,
    known: HashMap<isize, Known>,
    homes: HashMap<isize, Home>,
    orders: HashMap<isize, Order>,
    held: Option<Held>,
    /// Окна, которые вот-вот свернутся.
    leaving: HashMap<isize, Instant>,
    /// Когда сверяться с экраном.
    due: Instant,
}

impl Watcher {
    fn new(plan: Arc<Mutex<Plan>>, only: u32, fake: Vec<Screen>, send: Sender<Vec<Move>>) -> Self {
        let now = locked(&plan).clone();
        let desk = Desk { config: now.config.clone(), ..Default::default() };
        let (known, homes, orders, leaving) = Default::default();
        Self { plan, now, only, fake, send, desk, hint: Hint::new(), desktops: None, known, homes, orders, held: None, leaving, due: Instant::now() }
    }

    fn hurry(&mut self, after: Duration) {
        self.due = self.due.min(Instant::now() + after);
    }

    unsafe fn run(mut self, stop: &AtomicBool) {
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hook = |from, to| SetWinEventHook(from, to, None, Some(on_event), self.only, 0, flags);
        let hooks = [
            hook(EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
            hook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            hook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
            hook(EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
            hook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        ];
        while !stop.load(Relaxed) {
            let wait = self.due.saturating_duration_since(Instant::now()).as_millis() as u32;
            if wait > 0 {
                MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
            listen();
            for (event, hwnd) in NEWS.with(|n| std::mem::take(&mut *n.borrow_mut())) {
                self.news(event, hwnd);
            }
            let plan = locked(&self.plan).clone();
            if plan != self.now {
                self.desk.configure(&plan.config);
                self.now = plan;
                self.hurry(Duration::ZERO);
            }
            if self.due <= Instant::now() {
                self.due = Instant::now() + TICK;
                self.step();
            }
        }
        for h in hooks {
            let _ = UnhookWinEvent(h);
        }
        self.hint.hide();
        let back = self.homes.keys().copied().collect::<Vec<_>>();
        let moves = back.into_iter().filter_map(|h| self.release(h)).collect();
        let _ = self.send.send(moves);
    }

    unsafe fn news(&mut self, event: u32, hwnd: isize) {
        let h = window(hwnd);
        let held = self.held.as_ref().is_some_and(|x| x.hwnd == hwnd);
        match event {
            EVENT_SYSTEM_MOVESIZESTART => self.take(hwnd),
            EVENT_SYSTEM_MOVESIZEEND if held => self.let_go(),
            EVENT_OBJECT_LOCATIONCHANGE if held => self.follow(),
            EVENT_OBJECT_LOCATIONCHANGE => {
                // Развернули или вернули к обычному размеру: другого знака об этом Windows не подаёт.
                let away = IsZoomed(h).as_bool() || IsIconic(h).as_bool();
                if self.desk.guest(hwnd).is_some_and(|g| (g.role == Role::Tile) == away) {
                    self.hurry(Duration::ZERO);
                }
            }
            EVENT_OBJECT_CLOAKED | EVENT_OBJECT_UNCLOAKED => self.hurry(SWITCH),
            EVENT_SYSTEM_MINIMIZESTART => {
                self.leaving.insert(hwnd, Instant::now());
                self.hurry(Duration::ZERO);
            }
            _ => {
                self.leaving.remove(&hwnd);
                self.hurry(Duration::ZERO);
            }
        }
    }

    unsafe fn take(&mut self, hwnd: isize) {
        let role = self.desk.guest(hwnd).map(|g| g.role);
        let Some((now, _)) = frame(window(hwnd)).filter(|_| role != Some(Role::Never)) else { return };
        // Развёрнутое и совсем новое за край не тянут, их только уносят.
        let grip = (role != Some(Role::Tile)).then_some(Grip::Move);
        let splits = self.desk.board(hwnd).map(|b| self.desk.boards[b].splits.clone()).unwrap_or_default();
        // О конце и о каждом шаге нового окна тоже нужно узнать.
        OURS.with(|o| o.borrow_mut().insert(hwnd));
        self.hint.below(hwnd);
        self.held = Some(Held { hwnd, from: now, tile: self.desk.tile(hwnd), splits, grip, chased: Instant::now() });
    }

    /// Окно в руке сдвинулось.
    unsafe fn follow(&mut self) {
        let Some(held) = &mut self.held else { return };
        let Some((now, _)) = frame(window(held.hwnd)) else { return };
        held.grip = held.grip.or_else(|| grip(held.from, now));
        let (hwnd, due) = (held.hwnd, held.chased.elapsed() >= CHASE);
        if !due {
            // Мышь может замереть прямо сейчас, а последний шаг терять нельзя.
            return self.hurry(CHASE);
        }
        held.chased = Instant::now();
        match (held.grip, held.tile) {
            (Some(Grip::Move), _) => {
                let scale = self.desk.under(now.center()).map_or(1.0, |b| self.desk.boards[b].screen.scale);
                match self.desk.preview(hwnd, pointer(now)) {
                    // Углы окон в Windows 11 скруглены на восемь точек.
                    Some(tile) => self.hint.show(tile, self.now.accent, 8.0 * scale, self.now.motion),
                    None => self.hint.hide(),
                }
            }
            (Some(Grip::Size), Some(tile)) => {
                self.desk.stretch(hwnd, &held.splits, pulled(tile, held.from, now));
                self.chase(hwnd);
            }
            _ => {}
        }
    }

    /// Окно отпустили: решаем, что это значило.
    unsafe fn let_go(&mut self) {
        let Some(held) = self.held.take() else { return };
        self.hint.hide();
        if let Some((now, _)) = frame(window(held.hwnd)).filter(|_| !IsZoomed(window(held.hwnd)).as_bool()) {
            match (held.grip.or_else(|| grip(held.from, now)), held.tile) {
                (Some(Grip::Move), _) => self.desk.land(held.hwnd, pointer(now)),
                (Some(Grip::Size), Some(tile)) => self.desk.stretch(held.hwnd, &held.splits, pulled(tile, held.from, now)),
                _ => {}
            }
        }
        // Где бы его ни бросили, на место зовём сразу.
        self.orders.remove(&held.hwnd);
        self.hurry(Duration::ZERO);
    }

    /// Конец перетаскивания могли и не сообщить: раскладка не должна замереть навсегда.
    unsafe fn abandoned(&self) -> bool {
        let Some(held) = &self.held else { return false };
        let h = window(held.hwnd);
        let mut info = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let busy = GetGUIThreadInfo(GetWindowThreadProcessId(h, None), &mut info).is_ok() && info.flags.0 & GUI_INMOVESIZE.0 != 0;
        !IsWindow(h).as_bool() || !busy && !pressed()
    }

    /// Сверяется с экраном и расставляет окна.
    unsafe fn step(&mut self) {
        if self.abandoned() {
            self.let_go();
        }
        if self.held.is_some() {
            return self.follow();
        }
        if self.now.asleep {
            return;
        }
        let screens = if self.fake.is_empty() { screens_now(self.now.scale) } else { self.fake.clone() };
        if screens.is_empty() {
            return;
        }
        let before = self.desk.everyone();
        let guests = self.survey(&screens);
        self.desk.refresh(&screens, guests);
        let now = self.desk.everyone();
        let gone = before.into_iter().filter(|h| !now.contains(h)).collect::<Vec<_>>();
        let mut moves: Vec<Move> = gone.into_iter().filter_map(|h| self.release(h)).collect();
        // Развёрнутое с самого начала места ещё не занимало, но узнать о его возвращении нужно сразу.
        let ours = self.desk.guests.iter().filter(|g| g.role != Role::Never).map(|g| g.hwnd).collect();
        OURS.with(|o| *o.borrow_mut() = ours);
        moves.extend(self.settle());
        self.push(moves);
    }

    fn push(&self, moves: Vec<Move>) {
        if !moves.is_empty() {
            let _ = self.send.send(moves);
        }
    }

    unsafe fn survey(&mut self, screens: &[Screen]) -> Vec<Guest> {
        self.known.retain(|h, k| {
            let mut pid = 0;
            GetWindowThreadProcessId(window(*h), Some(&mut pid));
            pid == k.pid
        });
        self.leaving.retain(|_, t| t.elapsed() < TICK);
        let mut guests = Vec::new();
        for h in windows_now() {
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            // Проверка без своего процесса не должна тронуть ни одного окна пользователя.
            if self.only != 0 && pid != self.only || cfg!(test) && self.only == 0 {
                continue;
            }
            if candidate(h) || self.desk.board(h.0 as isize).is_some() {
                guests.extend(self.meet(h, pid, screens));
            }
        }
        guests
    }

    unsafe fn meet(&mut self, h: HWND, pid: u32, screens: &[Screen]) -> Option<Guest> {
        let hwnd = h.0 as isize;
        let (frame, edges) = frame(h)?;
        let known = self.known.entry(hwnd).or_insert_with(|| {
            let ours = pid == std::process::id() || class_of(h) == crate::window::CLASS;
            let strong = || elevated(pid).is_none_or(|e| e && elevated(std::process::id()) != Some(true));
            Known { met: Instant::now(), pid, exe: process_path(pid), alien: ours || strong(), fixed: false, asked: 0, told: (0, 0), learned: (0, 0) }
        });
        let (style, ex) = (GetWindowLongW(h, GWL_STYLE) as u32, GetWindowLongW(h, GWL_EXSTYLE) as u32);
        let mut facts = Facts {
            style,
            ex,
            owned: GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()),
            alien: known.alien || floats(&self.now.float, &known.exe, h),
            fixed: known.fixed,
            covers: screens.iter().any(|s| frame.x <= s.whole.x && frame.y <= s.whole.y && frame.x + frame.w >= s.whole.x + s.whole.w && frame.y + frame.h >= s.whole.y + s.whole.h),
            minimized: IsIconic(h).as_bool() || self.leaving.contains_key(&hwnd),
            maximized: IsZoomed(h).as_bool(),
            hidden: style & WS_VISIBLE.0 == 0 || cloaked(h) && !holds(h),
        };
        if role(&facts) == Role::Tile {
            facts.hidden = elsewhere(&mut self.desktops, h);
        }
        if role(&facts) == Role::Tile && known.asked < 5 {
            // Окно, которое ещё открывается, может и не ответить: вскоре спросим снова.
            let answer = limits(h);
            known.asked = if answer.is_some() { 5 } else { known.asked + 1 };
            if answer.is_none() {
                self.due = self.due.min(Instant::now() + CALM / 4);
            }
            if let Some((min, max)) = answer {
                facts.fixed = max.x <= min.x && max.y <= min.y;
                known.told = (min.x - (edges[0] + edges[2]) as i32, min.y - (edges[1] + edges[3]) as i32);
            }
            known.fixed = facts.fixed;
        }
        let role = role(&facts);
        if role == Role::Away && known.met.elapsed() < TICK * 2 {
            // Только что открытое окно Windows иногда ещё числит спрятанным, а о переменах потом молчит.
            self.due = self.due.min(Instant::now() + CALM / 8);
        }
        if role == Role::Tile && pressed() && self.desk.board(hwnd).is_none() {
            // Окно появилось при нажатой кнопке: возможно, его вытянули вкладкой и вот-вот потащат. Ждём, пока отпустят.
            self.hurry(CALM / 4);
            return None;
        }
        if role == Role::Tile {
            // Стало меньше, чем мы думали возможным: значит, может.
            known.learned = (known.learned.0.min(frame.w as i32), known.learned.1.min(frame.h as i32));
        }
        Some(Guest { hwnd, role, frame, least: (known.told.0.max(known.learned.0), known.told.1.max(known.learned.1)) })
    }

    /// Кого пора позвать на место.
    unsafe fn settle(&mut self) -> Vec<Move> {
        let (tiles, now) = (self.desk.tiles(), Instant::now());
        // Свёрнутым и не поместившимся места пока нет.
        let idle: Vec<(isize, Role)> = self.desk.guests.iter().filter(|g| !tiles.iter().any(|t| t.0 == g.hwnd)).map(|g| (g.hwnd, g.role)).collect();
        let mut moves = Vec::new();
        for (hwnd, role) in idle {
            if role == Role::Tile && self.orders.contains_key(&hwnd) {
                moves.extend(self.release(hwnd));
            }
            self.orders.remove(&hwnd);
        }
        for (hwnd, tile) in tiles {
            let Some(g) = self.desk.guest(hwnd).copied().filter(|g| g.role == Role::Tile) else { continue };
            let reply = match self.orders.get_mut(&hwnd) {
                Some(o) if o.tile == tile => o.check(g.frame, now),
                None if near(g.frame, tile) => Reply::There,
                // Прежняя просьба могла увести окно в другую сторону, даже если сейчас оно на месте.
                _ => Reply::Again,
            };
            // Стояло на месте и ушло на другой монитор: пользователь перенёс его клавишами.
            let left = self.orders.get(&hwnd).is_some_and(|o| o.arrived) && self.desk.under(g.frame.center()) != self.desk.board(hwnd);
            match reply {
                Reply::Again if left => {
                    let (x, y) = g.frame.center();
                    self.desk.land(hwnd, (x as i32, y as i32));
                    self.orders.remove(&hwnd);
                    self.hurry(Duration::ZERO);
                }
                Reply::Again => moves.extend(self.call(hwnd, tile)),
                Reply::Refused => self.learn(&g, tile),
                Reply::There if !self.orders.contains_key(&hwnd) => drop(self.orders.insert(hwnd, Order::new(tile, g.frame, now))),
                _ => {}
            }
        }
        moves
    }

    /// Просит окно встать на плитку и запоминает, где оно было до раскладки.
    unsafe fn call(&mut self, hwnd: isize, tile: Area) -> Option<Move> {
        let h = window(hwnd);
        let (now, edges) = frame(h)?;
        if !self.homes.contains_key(&hwnd) {
            let mut p = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let mut r = RECT::default();
            GetWindowPlacement(h, &mut p).ok()?;
            GetWindowRect(h, &mut r).ok()?;
            self.homes.insert(hwnd, Home { at: area(r), normal: p.rcNormalPosition });
        }
        if self.orders.get(&hwnd).is_none_or(|o| o.tile != tile) {
            self.orders.insert(hwnd, Order::new(tile, now, Instant::now()));
        }
        Some((hwnd, Area::new(tile.x - edges[0], tile.y - edges[1], tile.w + edges[0] + edges[2], tile.h + edges[1] + edges[3])))
    }

    /// Окно осталось больше плитки: впредь отводим ему столько, сколько оно взяло.
    fn learn(&mut self, g: &Guest, tile: Area) {
        let slack = LETTER * self.desk.board(g.hwnd).map_or(1.0, |b| self.desk.boards[b].screen.scale);
        let Some(k) = self.known.get_mut(&g.hwnd) else { return };
        let over = (g.frame.w - tile.w > slack, g.frame.h - tile.h > slack);
        if over.0 {
            k.learned.0 = g.frame.w as i32;
        }
        if over.1 {
            k.learned.1 = g.frame.h as i32;
        }
        if over.0 || over.1 {
            self.hurry(Duration::ZERO);
        }
    }

    /// Границу тянут: соседи идут за ней, само окно в руке не трогаем.
    unsafe fn chase(&mut self, held: isize) {
        let mut moves = Vec::new();
        for (hwnd, tile) in self.desk.tiles() {
            let moved = self.orders.get(&hwnd).is_none_or(|o| o.tile != tile);
            if hwnd != held && moved && self.desk.guest(hwnd).is_some_and(|g| g.role == Role::Tile) {
                moves.extend(self.call(hwnd, tile));
            }
        }
        self.push(moves);
    }

    /// Отпускает окно на прежнее место. Невидимое переставляем сами: ехать на глазах ему незачем.
    unsafe fn release(&mut self, hwnd: isize) -> Option<Move> {
        self.orders.remove(&hwnd);
        let (home, h) = (self.homes.remove(&hwnd)?, window(hwnd));
        let screens = self.desk.boards.iter().map(|b| b.screen.whole);
        let (x, y) = home.at.center();
        // Монитора, где оно стояло, могло уже не стать.
        if !IsWindow(h).as_bool() || !screens.into_iter().any(|s| s.contains(x, y)) {
            return None;
        }
        if IsIconic(h).as_bool() || IsZoomed(h).as_bool() {
            tuck(h, home.normal);
            return None;
        }
        if !IsWindowVisible(h).as_bool() || cloaked(h) && !holds(h) {
            let a = home.at;
            let _ = SetWindowPos(h, None, a.x as i32, a.y as i32, a.w as i32, a.h as i32, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS);
            return None;
        }
        Some((hwnd, home.at))
    }
}

/// Свёрнутое или развёрнутое окно остаётся таким, но вернувшись к обычному размеру, встанет в `normal`.
unsafe fn tuck(h: HWND, normal: RECT) {
    let mut p = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    if GetWindowPlacement(h, &mut p).is_ok() {
        // Обычные команды показали бы спрятанное окно, а развёрнутому отдали бы фокус.
        let show = if !IsWindowVisible(h).as_bool() { SW_HIDE } else if IsIconic(h).as_bool() { SW_SHOWMINNOACTIVE } else { SW_SHOWNA };
        (p.rcNormalPosition, p.showCmd, p.flags) = (normal, show.0 as u32, p.flags | WPF_ASYNCWINDOWPLACEMENT);
        let _ = SetWindowPlacement(h, &p);
    }
}

/// Программа из списка исключений.
fn floats(float: &[(String, String)], exe: &str, hwnd: HWND) -> bool {
    if float.is_empty() {
        return false;
    }
    let mut title = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut title) }.max(0) as usize;
    let title = String::from_utf16_lossy(&title[..n]);
    float.iter().any(|(id, name)| belongs(id, name, exe, &title))
}

/// Окно на другом рабочем столе. Пока столы сменяются, видны окна обоих, поэтому одной невидимости мало.
unsafe fn elsewhere(desktops: &mut Option<IVirtualDesktopManager>, hwnd: HWND) -> bool {
    if desktops.is_none() {
        *desktops = CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL).ok();
    }
    let Some(d) = desktops else { return false };
    match d.IsWindowOnCurrentVirtualDesktop(hwnd) {
        Ok(here) => !here.as_bool(),
        // Совсем новое окно оболочке ещё не знакомо; всё остальное значит, что explorer перезапустился.
        Err(e) => {
            if e.code() != TYPE_E_ELEMENTNOTFOUND {
                *desktops = None;
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::Tiles;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, Command, Stdio};
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Accessibility::NotifyWinEvent;
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

    /// Мониторы для проверок стоят левее всех настоящих: обычный и вертикальный с масштабом 150%.
    /// Выше настоящего рабочего стола делать их нельзя: Windows не даёт окнам вырасти больше него.
    fn screens() -> Vec<Screen> {
        let wide = Screen { id: 1, whole: Area::new(-5000.0, 0.0, 1920.0, 1080.0), work: Area::new(-5000.0, 40.0, 1920.0, 990.0), scale: 1.0 };
        let tall = Screen { id: 2, whole: Area::new(-5900.0, 0.0, 780.0, 1080.0), work: Area::new(-5900.0, 0.0, 780.0, 1040.0), scale: 1.5 };
        vec![wide, tall]
    }

    fn guest(hwnd: isize, x: f32, role: Role) -> Guest {
        Guest { hwnd, role, frame: Area::new(x, 100.0, 600.0, 400.0), least: (0, 0) }
    }

    /// Окна с номерами 1..=n на первом мониторе.
    fn desk(n: isize, layout: Tiles) -> Desk {
        let mut d = Desk { config: Tiling { on: true, layout, ..Default::default() }, ..Default::default() };
        d.refresh(&screens(), (1..=n).map(|h| guest(h, -4600.0, Role::Tile)).collect());
        d
    }

    fn change(d: &mut Desk, change: impl Fn(&mut Guest)) {
        let mut guests = d.guests.clone();
        guests.iter_mut().for_each(change);
        d.refresh(&screens(), guests);
    }

    /// Окна делят место без нахлёстов, и зазоры между ними ровно такие.
    fn shared(screen: &Screen, config: &Tiling, tiles: &[Area]) -> bool {
        let half = (config.gap * screen.scale).round() / 2.0;
        let room = screen.work.inset((config.margin * screen.scale).round() - half);
        let wide: Vec<Area> = tiles.iter().map(|t| t.inset(-half)).collect();
        let sum: f32 = wide.iter().map(|t| t.w * t.h).sum();
        fits(room, &wide, &[(1, 1)].repeat(wide.len())) && (sum - room.w * room.h).abs() < 1.0
    }

    #[test]
    fn only_ordinary_windows_are_tiled() {
        let usual = Facts { style: (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0, ..Default::default() };
        assert_eq!(role(&usual), Role::Tile);
        let never = [
            Facts { owned: true, ..usual },
            Facts { alien: true, ..usual },
            Facts { fixed: true, ..usual },
            Facts { ex: WS_EX_TOOLWINDOW.0, ..usual },
            Facts { ex: WS_EX_TOPMOST.0, ..usual },
            Facts { ex: WS_EX_NOACTIVATE.0, ..usual },
            Facts { style: usual.style | WS_CHILD.0, ..usual },
            // Размер не меняется; меню и подсказки.
            Facts { style: usual.style & !WS_THICKFRAME.0, ..usual },
            Facts { style: (WS_POPUP | WS_VISIBLE).0, ..usual },
            Facts { style: (WS_POPUP | WS_VISIBLE | WS_THICKFRAME).0, ..usual },
        ];
        for f in never {
            assert_eq!(role(&f), Role::Never, "{f:?}");
            assert_eq!(role(&Facts { minimized: true, ..f }), Role::Never, "{f:?}");
        }
        for f in [Facts { minimized: true, ..usual }, Facts { maximized: true, ..usual }, Facts { hidden: true, ..usual }] {
            assert_eq!(role(&f), Role::Away, "{f:?}");
        }
        // Браузер с видео на весь экран своего места не теряет, а развёрнутое окно без панелей — не игра.
        let film = Facts { style: (WS_POPUP | WS_VISIBLE).0, covers: true, ..usual };
        assert_eq!((role(&film), role(&Facts { hidden: true, ..film })), (Role::Full, Role::Away));
        assert_eq!(role(&Facts { covers: true, maximized: true, ..usual }), Role::Away);
        assert_eq!(role(&Facts { covers: true, ..usual }), Role::Tile);
        assert_eq!(role(&Facts { style: (WS_POPUP | WS_VISIBLE | WS_THICKFRAME).0, ex: WS_EX_APPWINDOW.0, ..usual }), Role::Tile);
    }

    #[test]
    fn windows_come_and_go_but_keep_their_places() {
        for layout in [Tiles::Spiral, Tiles::Columns, Tiles::Master] {
            let mut d = desk(4, layout);
            let all = d.tiles();
            let areas = |d: &Desk| d.tiles().iter().map(|t| t.1).collect::<Vec<_>>();
            assert_eq!(all.iter().map(|t| t.0).collect::<Vec<_>>(), [1, 2, 3, 4]);
            assert!(shared(&screens()[0], &d.config, &areas(&d)), "{all:?}");
            for role in [Role::Away, Role::Never] {
                change(&mut d, |g| g.role = if g.hwnd == 2 { role } else { Role::Tile });
                assert_eq!(d.tiles().iter().map(|t| t.0).collect::<Vec<_>>(), [1, 3, 4]);
                assert!(shared(&screens()[0], &d.config, &areas(&d)));
                change(&mut d, |g| g.role = Role::Tile);
                // Свёрнутое возвращается на своё место, а ушедшее из раскладки — в конец.
                let back = if role == Role::Away { [1, 2, 3, 4] } else { [1, 3, 4, 2] };
                assert_eq!(d.tiles().iter().map(|t| t.0).collect::<Vec<_>>(), back);
                assert_eq!(areas(&d), all.iter().map(|t| t.1).collect::<Vec<_>>());
            }
            // Закрытое исчезает без следа, полноэкранное держит место.
            let left = d.guests.iter().filter(|g| g.hwnd != 1).copied().collect();
            d.refresh(&screens(), left);
            assert_eq!(d.everyone(), [3, 4, 2]);
            let three = areas(&d);
            change(&mut d, |g| g.role = if g.hwnd == 4 { Role::Full } else { Role::Tile });
            assert_eq!(areas(&d), three);
        }
    }

    #[test]
    fn every_monitor_has_its_own_tiles_and_scale() {
        let mut d = desk(3, Tiles::Spiral);
        let mut guests = d.guests.clone();
        guests.extend([guest(8, -5850.0, Role::Tile), guest(9, -5800.0, Role::Tile)]);
        d.refresh(&screens(), guests);
        let of = |d: &Desk, b: usize| d.laid(&d.boards[b]).iter().map(|t| t.1).collect::<Vec<_>>();
        assert_eq!((of(&d, 0).len(), of(&d, 1).len()), (3, 2));
        for b in 0..2 {
            assert!(shared(&screens()[b], &d.config, &of(&d, b)), "{:?}", of(&d, b));
        }
        // Зазор 10 и поле 12 на мониторе со 150% — это 15 и 18 точек; окна на высоком стоят друг над другом.
        let tall = of(&d, 1);
        assert_eq!((tall[0].x, tall[0].y, tall[0].w), (-5882.0, 18.0, 744.0));
        assert_eq!(tall[1].y - tall[0].y - tall[0].h, 15.0);
        // Док подвинулся, и место сразу стало другим.
        let mut moved = screens();
        moved[0].work.h = 800.0;
        d.refresh(&moved, d.guests.clone());
        assert!(shared(&moved[0], &d.config, &of(&d, 0)));
        // Монитор уснул и проснулся под другим номером: и окна, и доли на месте.
        let mut woken = screens();
        d.stretch(1, &Splits::default(), Area { w: of(&d, 0)[0].w + 100.0, ..of(&d, 0)[0] });
        let asleep = of(&d, 0);
        woken[0].id = 77;
        woken[0].work = moved[0].work;
        d.refresh(&woken, d.guests.clone());
        assert_eq!((d.boards.len(), of(&d, 0)), (2, asleep));
        // Второй монитор отключили: его окна принимает первый.
        let all = d.guests.iter().map(|g| guest(g.hwnd, -4600.0, g.role)).collect();
        d.refresh(&screens()[..1], all);
        assert_eq!(d.everyone(), [1, 2, 3, 8, 9]);
        assert!(shared(&screens()[0], &d.config, &of(&d, 0)));
    }

    #[test]
    fn whoever_does_not_fit_floats_and_nobody_overlaps() {
        for layout in [Tiles::Spiral, Tiles::Columns, Tiles::Master] {
            let mut d = desk(12, layout);
            let count = d.tiles().len();
            assert!((4..=12).contains(&count), "{layout:?} {count}");
            for wide in [500, 900, 1300, 2500] {
                change(&mut d, |g| g.least = if g.hwnd % 3 == 2 { (wide, 300) } else { (0, 0) });
                let tiles = d.tiles();
                let areas: Vec<Area> = tiles.iter().map(|t| t.1).collect();
                assert!(tiles[0].0 == 1 && shared(&screens()[0], &d.config, &areas), "{layout:?} {wide}: {tiles:?}");
                assert!(tiles.iter().all(|t| t.0 % 3 != 2 || t.1.w >= wide as f32 && t.1.h >= 300.0), "{layout:?} {wide}: {tiles:?}");
                // Плавающее никого не сгоняет с места, но на другой монитор его унести можно.
                if wide == 2500 {
                    let over = (tiles[0].1.center().0 as i32, tiles[0].1.center().1 as i32);
                    assert_eq!((d.fate(2, over), d.fate(2, (-5500, 500))), (Fate::Back, Fate::Join(2, None)));
                }
                // Не помещающееся не мешает следующим.
                assert_eq!(tiles.iter().any(|t| t.0 == 2), wide < 1600, "{layout:?} {wide}");
                assert!(tiles.iter().any(|t| t.0 == 3), "{layout:?} {wide}");
            }
        }
    }

    #[test]
    fn a_dropped_window_swaps_returns_or_changes_monitor() {
        let mut d = desk(3, Tiles::Columns);
        let point = |a: Area| ((a.x + 30.0) as i32, (a.y + 30.0) as i32);
        let places: Vec<Area> = d.tiles().iter().map(|t| t.1).collect();
        assert_eq!(d.fate(1, point(places[2])), Fate::Swap(3));
        assert_eq!(d.preview(1, point(places[2])), Some(places[2]));
        assert_eq!((d.fate(1, point(places[0])), d.preview(1, point(places[0]))), (Fate::Back, Some(places[0])));
        d.land(1, point(places[2]));
        assert_eq!(d.tiles(), [(3, places[0]), (2, places[1]), (1, places[2])]);
        // На пустой монитор, а потом ещё одно, перед первым.
        assert_eq!(d.fate(1, (-5500, 500)), Fate::Join(2, None));
        let lands = d.preview(1, (-5500, 500));
        d.land(1, (-5500, 500));
        assert_eq!((d.boards[0].order.clone(), d.boards[1].order.clone()), (vec![3, 2], vec![1]));
        assert_eq!(d.tile(1), lands);
        d.land(2, (-5500, 500));
        assert_eq!((d.boards[0].order.clone(), d.boards[1].order.clone()), (vec![3], vec![2, 1]));
        // Развёрнутое утащили за заголовок: оно снова обычное и встаёт туда, куда бросили.
        change(&mut d, |g| g.role = if g.hwnd == 1 { Role::Away } else { Role::Tile });
        let to = d.tile(3).unwrap();
        assert_eq!(d.fate(1, point(to)), Fate::Join(1, Some(3)));
        assert!(d.preview(1, point(to)).is_some_and(|a| a.x == to.x && a.w < to.w));
    }

    #[test]
    fn a_pulled_border_moves_the_neighbours() {
        let mut d = desk(3, Tiles::Columns);
        let was: Vec<Area> = d.tiles().iter().map(|t| t.1).collect();
        let before = d.boards[0].splits.clone();
        // Тянут всё дальше: считаем всегда от того, что было вначале.
        for by in [40.0, 90.0, 150.0] {
            d.stretch(1, &before, Area { w: was[0].w + by, ..was[0] });
            let now: Vec<Area> = d.tiles().iter().map(|t| t.1).collect();
            assert!(shared(&screens()[0], &d.config, &now));
            assert!((now[0].w - was[0].w - by).abs() <= 1.0 && (now[1].x - was[1].x - by).abs() <= 1.0, "{now:?}");
        }
        let custom = d.tiles();
        d.configure(&Tiling { gap: 20.0, ..d.config.clone() });
        assert!(d.tiles()[0].1.w > was[0].w + 100.0);
        d.configure(&Tiling { gap: 10.0, ..d.config.clone() });
        assert_eq!(d.tiles(), custom);
        // Другая раскладка начинает с обычных долей.
        d.configure(&Tiling { layout: Tiles::Spiral, ..d.config.clone() });
        assert_eq!(d.tiles(), desk(3, Tiles::Spiral).tiles());
    }

    fn areas(d: &Desk) -> Vec<Area> {
        d.tiles().iter().map(|t| t.1).collect()
    }

    #[test]
    fn an_edge_at_the_screen_border_makes_the_window_smaller() {
        let mut d = desk(1, Tiles::Spiral);
        let was = areas(&d)[0];
        let less = Area { w: was.w - 500.0, ..was };
        d.stretch(1, &Splits::default(), less);
        assert_eq!(areas(&d)[0], less);
        // Почти дотянули обратно — снова во всю ширину.
        d.stretch(1, &Splits::default(), Area { w: was.w - 5.0, ..was });
        assert_eq!(areas(&d)[0], was);
        // Меньше, чем окном можно пользоваться, не делаем.
        d.stretch(1, &Splits::default(), Area { w: 10.0, ..was });
        assert_eq!(areas(&d)[0].w, LEAST.0);
    }

    #[test]
    fn a_smaller_window_fills_its_place_again_when_the_company_changes() {
        let mut d = desk(2, Tiles::Columns);
        let was = areas(&d);
        // Верх у края экрана, правый край общий с соседом: окно ниже, а сосед шире.
        let to = Area { y: was[0].y + 200.0, h: was[0].h - 200.0, w: was[0].w - 100.0, ..was[0] };
        d.stretch(1, &Splits::default(), to);
        let now = areas(&d);
        assert_eq!(now[0], to);
        assert_eq!((now[1].x, now[1].y, now[1].h), (was[1].x - 100.0, was[1].y, was[1].h));
        d.refresh(&screens(), (1..=3).map(|h| guest(h, -4600.0, Role::Tile)).collect());
        assert_eq!(areas(&d)[0].y, was[0].y);
        d.refresh(&screens(), (1..=2).map(|h| guest(h, -4600.0, Role::Tile)).collect());
        assert_eq!(areas(&d), now);
    }

    #[test]
    fn moving_and_resizing_are_told_apart() {
        let from = Area::new(100.0, 100.0, 800.0, 600.0);
        let of = |x: f32, y: f32, w: f32, h: f32| grip(from, Area::new(x, y, w, h));
        assert_eq!(of(101.0, 100.0, 799.0, 600.0), None);
        assert_eq!(of(130.0, 104.0, 800.0, 600.0), Some(Grip::Move));
        assert_eq!(of(130.0, 100.0, 800.0, 600.0), Some(Grip::Move));
        for (x, y, w, h) in [(100.0, 100.0, 860.0, 600.0), (60.0, 100.0, 840.0, 600.0), (100.0, 80.0, 800.0, 620.0), (60.0, 100.0, 840.0, 650.0)] {
            assert_eq!(of(x, y, w, h), Some(Grip::Size));
        }
        // Прилипшее окно, оторвавшись от края, меняет и место, и размер.
        assert_eq!(of(300.0, 130.0, 500.0, 400.0), Some(Grip::Move));
        // Окно стояло не совсем на плитке: сдвигается только тот край, который тянули.
        let tile = Area::new(99.0, 100.0, 802.0, 600.0);
        assert_eq!(pulled(tile, from, Area::new(100.0, 100.0, 860.0, 600.0)), Area::new(99.0, 100.0, 861.0, 600.0));
    }

    #[test]
    fn a_stubborn_window_is_not_nagged_forever() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let (tile, old) = (Area::new(0.0, 0.0, 500.0, 500.0), Area::new(300.0, 0.0, 900.0, 500.0));
        let mut o = Order::new(tile, old, start);
        // Пока едет, ждём; приехало — всё.
        assert_eq!(o.check(Area { x: 100.0, ..old }, at(300)), Reply::Wait);
        assert_eq!(o.check(tile, at(500)), Reply::There);
        // Ушло само: зовём дважды и отстаём.
        let mut replies = Vec::new();
        for k in 2..40 {
            replies.push(o.check(old, at(k * 500)));
        }
        assert_eq!(replies.iter().filter(|r| **r == Reply::Again).count(), 2, "{replies:?}");
        assert_eq!(replies.last(), Some(&Reply::Refused));
        // Честно простояло несколько секунд: счёт начинается заново.
        assert_eq!(o.check(tile, at(30_000)), Reply::There);
        o.check(old, at(30_500));
        assert_eq!(o.check(old, at(31_000)), Reply::Again);
    }

    #[test]
    fn exceptions_are_found_by_name() {
        let mut apps = Apps::default();
        apps.list = vec![crate::apps::App { name: "Visual Studio Code".into(), id: "{X}\\Microsoft VS Code\\Code.exe".into() }];
        let float = floating(" visual studio code, Telegram ,", &apps);
        assert_eq!(float.len(), 2);
        let known = |exe: &str| floats(&float, exe, HWND::default());
        assert!(known("C:\\Programs\\Microsoft VS Code\\Code.exe") && known("D:\\Telegram\\Telegram.exe"));
        assert!(!known("C:\\Windows\\explorer.exe") && !known(""));
    }

    // Дальше — настоящие окна чужой программы. Программу запускает сама проверка, и трогать можно только её окна.

    /// Программа держится за свой размер, но заранее о нём не говорит.
    const SECRET: isize = 1 << 40;
    static PRESSED: AtomicBool = AtomicBool::new(false);

    pub fn pressed() -> bool {
        PRESSED.load(Relaxed)
    }

    /// Сейчас создаётся развёрнутое окно.
    static FAR: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn beast_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        let own = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        let least = POINT { x: (own & 0xffff) as i32, y: (own >> 16 & 0xffff) as i32 };
        match msg {
            WM_GETMINMAXINFO if FAR.load(Relaxed) => {
                // Развёрнутое окно Windows ставит на настоящий экран, а нашему место за его краем.
                let m = &mut *(l.0 as *mut MINMAXINFO);
                (m.ptMaxPosition, m.ptMaxSize) = (POINT { x: -4700, y: 200 }, POINT { x: 900, y: 600 });
                LRESULT(0)
            }
            WM_GETMINMAXINFO if own != 0 && own & SECRET == 0 => {
                // `l` указывает на MINMAXINFO, так устроено сообщение.
                (*(l.0 as *mut MINMAXINFO)).ptMinTrackSize = least;
                LRESULT(0)
            }
            WM_WINDOWPOSCHANGING if own & SECRET != 0 => {
                // `l` указывает на WINDOWPOS.
                let p = &mut *(l.0 as *mut WINDOWPOS);
                (p.cx, p.cy) = (p.cx.max(least.x), p.cy.max(least.y));
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }

    unsafe fn pump(time: u64) {
        let until = Instant::now() + Duration::from_millis(time);
        let mut msg = MSG::default();
        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            if Instant::now() >= until {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Делает то же, что Windows, когда окно тащат: сообщает о начале и конце и двигает его. Мышь и фокус не трогает.
    unsafe fn pull(h: HWND, to: RECT, ends: bool) {
        let mut from = RECT::default();
        GetWindowRect(h, &mut from).unwrap();
        NotifyWinEvent(EVENT_SYSTEM_MOVESIZESTART, h, OBJID_WINDOW.0, 0);
        pump(20);
        let mut fought = 0;
        for k in 1..=30 {
            let at = |a: i32, b: i32| a + (b - a) * k / 30;
            let (l, t, r, b) = (at(from.left, to.left), at(from.top, to.top), at(from.right, to.right), at(from.bottom, to.bottom));
            SetWindowPos(h, None, l, t, r - l, b - t, SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
            pump(10);
            let mut now = RECT::default();
            GetWindowRect(h, &mut now).unwrap();
            fought += (now != RECT { left: l, top: t, right: r, bottom: b }) as u32;
        }
        println!("\nfought={fought}");
        if ends {
            NotifyWinEvent(EVENT_SYSTEM_MOVESIZEEND, h, OBJID_WINDOW.0, 0);
        }
    }

    /// Подопытная программа: команды приходят строками, окна живут за краем экрана.
    #[test]
    #[ignore]
    fn beast() {
        if std::env::var_os("QUINTEX_BEAST").is_none() {
            return;
        }
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let instance = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW { lpfnWndProc: Some(beast_proc), hInstance: instance.into(), lpszClassName: w!("QuintexBeast"), ..Default::default() };
            RegisterClassW(&class);
            let (thread, (send, lines)) = (GetCurrentThreadId(), std::sync::mpsc::channel::<String>());
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines().map_while(std::io::Result::ok) {
                    let _ = send.send(line);
                    let _ = PostThreadMessageW(thread, WM_APP, WPARAM(0), LPARAM(0));
                }
                std::process::exit(0);
            });
            loop {
                pump(5);
                let Ok(line) = lines.try_recv() else { continue };
                let (what, rest) = line.split_once(' ').unwrap();
                let n: Vec<isize> = rest.split(' ').map(|n| n.parse().unwrap()).collect();
                let h = window(n[0]);
                match what {
                    // Место, размер, предел, вид: 0 обычное, 1 диалог при первом окне, 2 без изменения размера, 3 поверх всех, 4 развёрнутое, 5 сразу в руке.
                    "open" => {
                        let ex = WS_EX_APPWINDOW | WS_EX_NOACTIVATE | if n[5] == 3 { WS_EX_TOPMOST } else { WS_EX_APPWINDOW };
                        let style = if n[5] == 2 { WS_OVERLAPPEDWINDOW & !WS_THICKFRAME & !WS_MAXIMIZEBOX } else { WS_OVERLAPPEDWINDOW };
                        let style = if n[5] == 4 { style | WS_MAXIMIZE } else { style };
                        FAR.store(n[5] == 4, Relaxed);
                        let owner = window(if n[5] == 1 { n[6] } else { 0 });
                        let h = CreateWindowExW(ex, class.lpszClassName, w!(""), style, n[0] as i32, n[1] as i32, n[2] as i32, n[3] as i32, owner, None, instance, None).unwrap();
                        SetWindowLongPtrW(h, GWLP_USERDATA, n[4]);
                        println!("\nhwnd={}", h.0 as isize);
                        if n[5] == 4 {
                            // Показываем, только убедившись, что с экрана его не видно.
                            assert!(outer(h.0 as isize).x < -4000.0 && IsZoomed(h).as_bool());
                        }
                        let _ = ShowWindow(h, if n[5] == 4 { SW_SHOWNA } else { SW_SHOWNOACTIVATE });
                        FAR.store(false, Relaxed);
                        if n[5] == 5 {
                            pull(h, RECT { left: -4300, top: 500, right: -4300 + n[2] as i32, bottom: 500 + n[3] as i32 }, true);
                        }
                    }
                    "close" => drop(DestroyWindow(h)),
                    "min" => drop(ShowWindow(h, SW_SHOWMINNOACTIVE)),
                    "back" => {
                        assert!(normal(h).right < -500, "развернулось бы на настоящем экране");
                        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                    }
                    "shrink" => {
                        // Обычная команда вернула бы окно на настоящий экран.
                        SetWindowLongPtrW(h, GWL_STYLE, GetWindowLongPtrW(h, GWL_STYLE) & !(WS_MAXIMIZE.0 as isize));
                        SetWindowPos(h, None, -4600, 160, 700, 500, SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED).unwrap();
                    }
                    "pull" | "lose" => pull(h, RECT { left: n[1] as i32, top: n[2] as i32, right: n[3] as i32, bottom: n[4] as i32 }, what == "pull"),
                    _ => panic!("{what}"),
                }
            }
        }
    }

    struct Beast {
        child: Child,
        lines: std::io::Lines<BufReader<std::process::ChildStdout>>,
        flights: Flights,
        tiler: Tiler,
        /// Сколько раз окно оказалось не там, куда его везли, на каждое перетаскивание.
        fought: Vec<isize>,
    }

    impl Beast {
        fn new(config: Tiling) -> Self {
            // Выдуманные мониторы не должны задевать настоящих.
            let left = unsafe {
                let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                GetSystemMetrics(SM_XVIRTUALSCREEN) as f32
            };
            assert!(screens().iter().all(|s| s.whole.x + s.whole.w < left - 500.0), "настоящий экран начинается с {left}");
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "tiles::tests::beast", "--nocapture"])
                .env("QUINTEX_BEAST", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let tiler = Tiler::default();
            locked(&tiler.plan).config = config;
            // Сдвигает окна настоящий плавный полёт, а не голая перестановка.
            let mut flights = Flights::default();
            flights.only(child.id(), crate::preset::Motion::default());
            Self { child, lines, flights, tiler, fought: Vec::new() }
        }

        fn start(&mut self) {
            self.tiler.start(self.child.id(), screens());
        }

        fn say(&mut self, what: String) -> Instant {
            let torn = what.starts_with("open") && what.split(' ').nth(6) == Some("5");
            PRESSED.store(torn || what.starts_with("pull") || what.starts_with("lose"), Relaxed);
            writeln!(self.child.stdin.as_mut().unwrap(), "{what}").unwrap();
            Instant::now()
        }

        fn open(&mut self, at: [i32; 4], least: isize, kind: i32, owner: isize) -> isize {
            self.say(format!("open {} {} {} {} {least} {kind} {owner}", at[0], at[1], at[2], at[3]));
            self.hear("hwnd")
        }

        fn hear(&mut self, what: &str) -> isize {
            loop {
                let line = self.lines.next().unwrap().unwrap();
                let Some((name, Ok(n))) = line.split_once('=').map(|(name, n)| (name, n.parse())) else { continue };
                if name == "fought" {
                    self.fought.push(n);
                }
                if name == what {
                    return n;
                }
            }
        }

        /// Ждёт, пока сойдётся; сколько миллисекунд ушло.
        fn until(&mut self, since: Instant, what: &str, done: impl Fn() -> bool) -> u128 {
            loop {
                self.tiler.turn(&self.flights);
                if done() {
                    let spent = since.elapsed().as_millis();
                    println!("{what}: {spent} мс");
                    return spent;
                }
                assert!(since.elapsed() < Duration::from_secs(8), "{what}: не дождались");
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        fn rest(&mut self, time: u64) {
            let until = Instant::now() + Duration::from_millis(time);
            while Instant::now() < until {
                self.tiler.turn(&self.flights);
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    impl Drop for Beast {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn seen(h: isize) -> Area {
        unsafe { frame(window(h)) }.unwrap().0
    }

    /// Верх и размер, с которыми развернётся свёрнутое или развёрнутое окно. Разворачивать его после `tuck` здесь нельзя:
    /// место за краем всех экранов Windows заменяет на видимое, и окно выскочило бы перед пользователем.
    fn later(h: isize) -> (i32, i32, i32) {
        let r = normal(window(h));
        (r.top, r.right - r.left, r.bottom - r.top)
    }

    fn normal(h: HWND) -> RECT {
        let mut p = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        unsafe { GetWindowPlacement(h, &mut p) }.unwrap();
        p.rcNormalPosition
    }

    fn outer(h: isize) -> Area {
        let mut r = RECT::default();
        unsafe { GetWindowRect(window(h), &mut r) }.unwrap();
        area(r)
    }

    /// Весь путь на настоящих чужих окнах. Они стоят за краем экрана, и мониторы для них выдуманы.
    /// cargo test --profile fast --offline tiles_real_windows -- --ignored --nocapture
    #[test]
    #[ignore]
    fn tiles_real_windows_off_screen() {
        let config = Tiling { on: true, layout: Tiles::Columns, ..Default::default() };
        let (wide, tall) = (screens()[0], screens()[1]);
        let mut b = Beast::new(config.clone());
        let homes = [[-4600, 160, 700, 500], [-4500, 200, 800, 600], [-4300, 120, 640, 480]];
        let w: Vec<isize> = homes.iter().map(|at| b.open(*at, 0, 0, 0)).collect();
        let others = [b.open([-4400, 300, 400, 300], 0, 1, w[0]), b.open([-4200, 300, 400, 300], 0, 2, 0), b.open([-4000, 300, 400, 300], 0, 3, 0)];
        b.rest(300);
        let was: Vec<Area> = w.iter().chain(&others).map(|h| outer(*h)).collect();
        let on = |s: Screen, all: &[isize]| {
            let (all, config) = (all.to_vec(), config.clone());
            move || shared(&s, &config, &all.iter().map(|h| seen(*h)).collect::<Vec<_>>())
        };
        // Включили.
        b.start();
        b.until(Instant::now(), "включили", on(wide, &w));
        let places: HashMap<isize, Area> = w.iter().map(|h| (*h, seen(*h))).collect();
        println!("  рамки {:?}, места {places:?}", unsafe { frame(window(w[0])) }.unwrap().1);

        // Сверка идёт дважды в секунду и должна ничего не стоить.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let mut eye = Watcher::new(b.tiler.plan.clone(), b.child.id(), screens(), std::sync::mpsc::channel().0);
            eye.survey(&screens());
            let since = Instant::now();
            (0..50).for_each(|_| drop(eye.survey(&screens())));
            println!("сверка: {:.2?} на {} окон, наших {}", since.elapsed() / 50, windows_now().len(), eye.survey(&screens()).len());
            assert!(since.elapsed() / 50 < Duration::from_millis(10));
        }

        // Открыли четвёртое, закрыли его, свернули и вернули второе.
        let since = Instant::now();
        let fourth = b.open([-4700, 400, 500, 400], 0, 0, 0);
        let spent = b.until(since, "открыли", on(wide, &[w[0], w[1], w[2], fourth]));
        assert!(spent < 400, "{spent}");
        let since = b.say(format!("close {fourth}"));
        assert!(b.until(since, "закрыли", on(wide, &w)) < 400);
        let since = b.say(format!("min {}", w[1]));
        assert!(b.until(since, "свернули", on(wide, &[w[0], w[2]])) < 400);
        let since = b.say(format!("back {}", w[1]));
        assert!(b.until(since, "вернули", on(wide, &w)) < 400);
        assert!(w.iter().all(|h| seen(*h) == places[h]), "каждое на своём месте");

        // Бросили первое на третье: поменялись. Бросили на своём же месте: вернулось.
        let to = |h: isize, x: f32, y: f32| {
            // За середину заголовка, так же считает `pointer`.
            let (a, s) = (outer(h), seen(h));
            let (l, t) = (x - s.w / 2.0 - (s.x - a.x), y - 12.0 - (s.y - a.y));
            format!("pull {h} {} {} {} {}", l as i32, t as i32, (l + a.w) as i32, (t + a.h) as i32)
        };
        let (from, over) = (places[&w[0]], places[&w[2]]);
        let since = b.say(to(w[0], over.center().0, over.center().1));
        b.until(since, "поменяли", || seen(w[0]) == over && seen(w[2]) == from && seen(w[1]) == places[&w[1]]);
        let since = b.say(to(w[0], over.center().0 + 90.0, over.y + 200.0));
        b.rest(200);
        assert!(seen(w[2]) == from && seen(w[1]) == places[&w[1]], "пока тащат, остальные стоят");
        b.until(since, "вернулось", || since.elapsed().as_millis() > 450 && seen(w[0]) == over);

        // Унесли на другой монитор, у него другой масштаб.
        let since = b.say(to(w[0], tall.whole.center().0, tall.whole.center().1));
        b.until(since, "другой монитор", || on(tall, &[w[0]])() && on(wide, &w[1..])());
        let since = b.say(to(w[0], places[&w[2]].center().0, 500.0));
        b.until(since, "обратно", on(wide, &w));

        // Тянут границу: соседи идут за ней ещё до того, как её отпустят.
        let order: Vec<isize> = { let mut all = w.clone(); all.sort_by_key(|h| seen(*h).x as i32); all };
        let (left, middle, last) = (seen(order[0]), seen(order[1]), seen(order[2]));
        let a = outer(order[0]);
        let since = b.say(format!("pull {} {} {} {} {}", order[0], a.x, a.y, a.x + a.w + 180.0, a.y + a.h));
        b.rest(230);
        assert!(seen(order[1]).x > middle.x + 40.0, "сосед ждёт: {:?}", seen(order[1]));
        b.until(since, "граница", || since.elapsed().as_millis() > 450 && on(wide, &w)() && (seen(order[0]).w - left.w - 180.0).abs() <= 1.0);
        assert_eq!(seen(order[2]), last);

        // Окно, которое предупредило о своём пределе, и окно, которое о нём смолчало.
        let since = Instant::now();
        let told = b.open([-4700, 200, 900, 600], 850 | 300 << 16, 0, 0);
        let mut all = w.clone();
        all.push(told);
        b.until(since, "предел известен", on(wide, &all));
        assert!(seen(told).w >= 830.0, "{:?}", seen(told));
        b.say(format!("close {told}"));
        b.until(Instant::now(), "закрыли", on(wide, &w));
        let since = Instant::now();
        all[3] = b.open([-4700, 200, 900, 600], 850 | 300 << 16 | SECRET, 0, 0);
        b.until(since, "предел узнали", on(wide, &all));
        // А этому не хватит места, сколько ни теснись: оно остаётся там, где открылось.
        let huge = b.open([-4900, 200, 1700, 600], 1650 | 300 << 16, 0, 0);
        b.rest(900);
        assert!(on(wide, &all)() && outer(huge) == Area::new(-4900.0, 200.0, 1700.0, 600.0), "{:?}", outer(huge));
        b.say(format!("close {}", all[3]));
        b.say(format!("close {huge}"));
        b.until(Instant::now(), "закрыли", on(wide, &w));

        // Диалог, окно без изменения размера и окно поверх всех не сдвинулись ни на точку.
        assert_eq!(others.map(outer).to_vec(), was[3..]);

        // Вкладку вытянули из браузера: окно появилось уже в руке и встаёт туда, где его отпустили.
        let torn = b.open([-4700, 300, 600, 400], 0, 5, 0);
        let since = Instant::now();
        b.rest(250);
        assert!(on(wide, &w)(), "пока новое окно в руке, остальные стоят");
        b.until(since, "вкладка", on(wide, &[w[0], w[1], w[2], torn]));
        b.say(format!("close {torn}"));
        b.until(Instant::now(), "закрыли", on(wide, &w));
        // Ни одно окно не вырывали из руки.
        while b.fought.len() < 6 {
            b.hear("fought");
        }
        assert_eq!(b.fought, [0; 6]);
        // Конец перетаскивания потерялся: отпущенной кнопки достаточно, чтобы раскладка ожила.
        let stays = seen(w[1]);
        b.say(to(w[1], stays.center().0 + 40.0, stays.y + 100.0).replace("pull", "lose"));
        b.rest(700);
        assert!(seen(w[1]) != stays, "кнопку ещё держат");
        PRESSED.store(false, Relaxed);
        b.until(Instant::now(), "конец потерялся", || seen(w[1]) == stays && on(wide, &w)());

        // Развёрнутое остаётся развёрнутым, а возвращённое к обычному размеру встаёт к остальным.
        let zoomed = b.open([-4600, 160, 700, 500], 0, 4, 0);
        let spread = outer(zoomed);
        b.rest(900);
        assert!(unsafe { IsZoomed(window(zoomed)) }.as_bool() && outer(zoomed) == spread && on(wide, &w)());
        unsafe { tuck(window(zoomed), RECT { left: -4555, top: 222, right: -3855, bottom: 777 }) };
        b.rest(200);
        assert!(unsafe { IsZoomed(window(zoomed)) }.as_bool() && outer(zoomed) == spread, "{:?}", outer(zoomed));
        assert_eq!(later(zoomed), (222, 700, 555));
        let since = b.say(format!("shrink {zoomed}"));
        assert!(b.until(since, "из развёрнутого", on(wide, &[w[0], w[1], w[2], zoomed])) < 200);
        assert!(!unsafe { IsZoomed(window(zoomed)) }.as_bool());
        b.say(format!("close {zoomed}"));
        b.until(Instant::now(), "закрыли", on(wide, &w));

        // Выключили при свёрнутом окне: и оно развернётся там, где было.
        b.say(format!("min {}", w[2]));
        b.until(Instant::now(), "свернули", on(wide, &w[..2]));
        let since = Instant::now();
        b.tiler.leave(&b.flights);
        println!("выход занял {} мс", since.elapsed().as_millis());
        b.until(since, "прежние места", || outer(w[0]) == was[0] && outer(w[1]) == was[1]);
        b.until(since, "свёрнутое развернётся на прежнем месте", || later(w[2]) == (120, 640, 480));
        assert!(unsafe { IsIconic(window(w[2])) }.as_bool());
        let mut front = 0;
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut front)) };
        assert!(b.tiler.running.is_none() && front != b.child.id(), "фокус не забирали");
    }
}
