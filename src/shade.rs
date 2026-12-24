//! Всё, кроме активного окна, мягко темнеет, а неактивные окна просвечивают (`veil.rs`).
//! Затемняет чёрное окно во весь монитор, стоящее в стопке сразу под активным. Цвет у него один и рисуется
//! однажды, меняется только общая прозрачность, а её накладывает видеокарта.
mod veil;

use windows::core::{w, Result};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::motion::glide;
use crate::preset::Motion;
use crate::stage::{cloaked, holds, still, window};
use crate::window::is_desktop;
use veil::Veil;

/// За сколько секунд проходит две трети затемнения.
const DIM: f32 = 0.1;
/// За сколько прежнее активное окно темнеет вслед за остальными.
const SWAP: f32 = 0.08;
/// Развёрнутое окно невидимыми краями заходит на соседний монитор: столько точек не в счёт.
const EDGE: i32 = 16;
/// Больше окон в стопке не бывает: предел на случай, если она меняется, пока мы по ней идём.
const DEEP: usize = 5000;

/// Окно в стопке. У тех, что не видны, заполнен только номер.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Row {
    hwnd: isize,
    owner: isize,
    /// На виду: не свёрнуто, не на другом рабочем столе и не наша накладка вроде рамки.
    seen: bool,
    topmost: bool,
    desktop: bool,
    /// Занимает весь монитор, и это не развёрнутое окно с заголовком.
    full: bool,
    at: RECT,
}

unsafe fn row(hwnd: HWND) -> Row {
    let (style, ex) = (GetWindowLongW(hwnd, GWL_STYLE) as u32, GetWindowLongW(hwnd, GWL_EXSTYLE) as u32);
    let mut row = Row { hwnd: hwnd.0 as isize, ..Default::default() };
    if style & WS_VISIBLE.0 == 0 || style & (WS_CHILD.0 | WS_MINIMIZE.0) != 0 {
        return row;
    }
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let overlay = pid == std::process::id() && ex & WS_EX_TRANSPARENT.0 != 0;
    // Окно в полёте прячем мы сами, для остальных оно на месте.
    if overlay || cloaked(hwnd) && !holds(hwnd) {
        return row;
    }
    let _ = GetWindowRect(hwnd, &mut row.at);
    row.seen = true;
    row.owner = GetWindow(hwnd, GW_OWNER).map_or(0, |o| o.0 as isize);
    row.topmost = ex & WS_EX_TOPMOST.0 != 0;
    row.desktop = is_desktop(hwnd);
    let titled = style & WS_CAPTION.0 == WS_CAPTION.0;
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !(titled && style & WS_MAXIMIZE.0 != 0) && GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() {
        let (r, m) = (row.at, info.rcMonitor);
        row.full = r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
    }
    row
}

/// Все окна, верхние первыми.
fn rows() -> Vec<Row> {
    unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> BOOL {
        // `list` — указатель на Vec ниже, живёт весь вызов EnumWindows.
        (*(list.0 as *mut Vec<Row>)).push(row(hwnd));
        TRUE
    }
    let mut list: Vec<Row> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut list as *mut Vec<Row> as isize));
    }
    list
}

/// Главное окно программы: от диалогов и палитр идём к видимому владельцу. Он в стопке всегда ниже них.
fn root(hwnd: isize, look: impl Fn(isize) -> Option<Row>) -> isize {
    let mut at = hwnd;
    for _ in 0..16 {
        match look(at).filter(|r| r.owner != 0).and_then(|r| look(r.owner)) {
            Some(owner) if owner.seen && !owner.desktop => at = owner.hwnd,
            _ => break,
        }
    }
    at
}

fn among(rows: &[Row]) -> impl Fn(isize) -> Option<Row> + '_ {
    |hwnd| rows.iter().find(|r| r.hwnd == hwnd).copied()
}

fn alive(hwnd: isize) -> Option<Row> {
    Some(unsafe { row(window(hwnd)) })
}

/// Место затемнения в стопке.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Berth {
    Under(isize),
    /// Активное закреплено поверх остальных. Среди закреплённых и панель задач, и док, поэтому к ним
    /// не лезем и встаём над всеми обычными окнами.
    Top,
}

/// None — активного окна не видно, двигаться некуда.
fn berth(rows: &[Row], front: isize) -> Option<Berth> {
    let root = root(front, among(rows));
    let r = rows.iter().find(|r| r.hwnd == root && r.seen)?;
    Some(if r.topmost { Berth::Top } else { Berth::Under(root) })
}

/// `below` — что лежит под активным окном. Все слои `ours` должны идти раньше первого обычного окна.
fn settled(below: impl Iterator<Item = Row>, ours: &[isize]) -> bool {
    let mut left = ours.len();
    for r in below {
        if ours.contains(&r.hwnd) {
            left -= 1;
            if left == 0 {
                return true;
            }
        } else if r.seen && !r.topmost {
            return false;
        }
    }
    false
}

/// На этом мониторе фильм или игра, а работают на другом: не мешаем.
fn film(rows: &[Row], front: isize, monitor: RECT) -> bool {
    let group = root(front, among(rows));
    let here = |r: RECT| r.right.min(monitor.right) - r.left.max(monitor.left) > EDGE && r.bottom.min(monitor.bottom) - r.top.max(monitor.top) > EDGE;
    let active = |r: &Row| root(r.hwnd, among(rows)) == group;
    let first = rows.iter().find(|r| r.seen && !r.desktop && here(r.at) && (!r.topmost || active(r)));
    first.is_some_and(|r| r.full && !active(r))
}

/// Прозрачности нового и прежнего слоя: вместе они всегда затемняют ровно на `level`. `swap` 0..1 — сколько смены прошло.
fn split(level: f32, swap: f32) -> (f32, f32) {
    let new = level * swap;
    (new, 1.0 - (1.0 - level) / (1.0 - new))
}

fn monitors() -> Vec<RECT> {
    unsafe extern "system" fn collect(_: HMONITOR, _: HDC, at: *mut RECT, list: LPARAM) -> BOOL {
        // `list` — указатель на Vec ниже, живёт весь вызов EnumDisplayMonitors.
        (*(list.0 as *mut Vec<RECT>)).push(*at);
        TRUE
    }
    let mut list: Vec<RECT> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut list as *mut Vec<RECT> as isize));
    }
    if cfg!(test) {
        // Проверки не должны быть видны на экране: два монитора стоят за его краем.
        return [-5000, -4040].map(|left| RECT { left, top: 0, right: left + 960, bottom: 1080 }).into();
    }
    list
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(HTTRANSPARENT as isize);
    }
    DefWindowProcW(hwnd, msg, w, l)
}

/// Чёрное окно, сквозь которое проходят клики.
struct Layer {
    hwnd: HWND,
    alpha: u8,
}

impl Layer {
    unsafe fn new(at: RECT) -> Result<Self> {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: w!("QuintexShade"),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        // Повторная регистрация не ошибка.
        RegisterClassW(&class);
        let style = WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let (w, h) = (at.right - at.left, at.bottom - at.top);
        let hwnd = CreateWindowExW(style, class.lpszClassName, w!(""), WS_POPUP, at.left, at.top, w, h, None, None, instance, None)?;
        still(hwnd, true);
        // Иначе панель задач приняла бы слой во весь экран за полноэкранную программу и ушла вниз.
        let _ = SetPropW(hwnd, w!("NonRudeHWND"), HANDLE(1 as *mut _));
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA)?;
        Ok(Self { hwnd, alpha: 0 })
    }

    /// Невидимый слой прячем совсем: картинку спрятанного окна Windows не хранит.
    fn tint(&mut self, alpha: f32) {
        let alpha = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
        let was = std::mem::replace(&mut self.alpha, alpha);
        if alpha == was {
            return;
        }
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
            if (alpha == 0) != (was == 0) {
                let turn = if alpha == 0 { SWP_HIDEWINDOW } else { SWP_SHOWWINDOW };
                let _ = SetWindowPos(self.hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | turn);
            }
        }
    }

    /// false — встать туда не вышло.
    fn put(&self, berth: Berth) -> bool {
        let go = |after| unsafe { SetWindowPos(self.hwnd, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }.is_ok();
        let free = || unsafe { GetWindowLongW(self.hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 == 0;
        match berth {
            // Соседство с закреплённым окном закрепляет и слой, а он не должен закрывать панель задач.
            Berth::Under(h) => go(window(h)) && (free() || go(HWND_NOTOPMOST) && go(window(h)) && free()),
            // HWND_TOP чужим для фокуса программам Windows не исполняет, а открепление ставит точно куда нужно.
            Berth::Top => go(HWND_TOPMOST) && go(HWND_NOTOPMOST),
        }
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            let _ = RemovePropW(self.hwnd, w!("NonRudeHWND"));
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Затемнение одного монитора. Слоёв два: новый проступает под новым активным окном, а прежний тает,
/// и покинутое окно темнеет плавно.
struct Pane {
    at: RECT,
    new: Layer,
    old: Layer,
    level: f32,
    swap: f32,
    film: bool,
    /// Слой стоит там, где должен.
    placed: bool,
}

impl Pane {
    unsafe fn over(at: RECT) -> Result<Self> {
        Ok(Self { at, new: Layer::new(at)?, old: Layer::new(at)?, level: 0.0, swap: 1.0, film: false, placed: false })
    }

    /// `fresh` — активным стало другое окно: слои меняются местами. На место `Top` слой проходит поверх всех окон,
    /// поэтому туда ставим только спрятанный.
    fn put(&mut self, berth: Berth, fresh: bool) {
        if (fresh || berth == Berth::Top) && self.level > 0.0 {
            // Прошлая смена могла не закончиться: тающим остаётся тот слой, который заметнее.
            if self.new.alpha >= self.old.alpha {
                std::mem::swap(&mut self.new, &mut self.old);
            }
            self.swap = 0.0;
            self.new.tint(0.0);
        }
        self.placed = self.new.put(berth);
        if !self.placed {
            // Например, окно закрылось у нас на глазах. Лучше ничего, чем слой неизвестно над чем.
            self.level = 0.0;
            self.show();
        }
    }

    fn show(&mut self) {
        let (new, old) = split(self.level, self.swap);
        self.new.tint(new);
        self.old.tint(old);
    }

    fn frame(&mut self, goal: f32, step: f32) -> bool {
        self.level = glide(self.level, goal, step, DIM, 0.003);
        self.swap = glide(self.swap, 1.0, step, SWAP, 0.01);
        self.show();
        self.level != goal || self.swap < 1.0
    }
}

pub struct Shade {
    dim: f32,
    fade: f32,
    motion: Motion,
    /// Последнее активное окно; 0 — ещё не было.
    front: isize,
    /// Активен рабочий стол или полноэкранная программа: затемнять нечего.
    away: bool,
    panes: Vec<Pane>,
    veil: Veil,
}

/// Возвращает окнам обычный вид, если прошлый запуск не успел. Затемнение исчезает вместе с программой само.
pub fn recover() {
    veil::recover();
}

impl Shade {
    pub fn new() -> Self {
        Self { dim: 0.0, fade: 0.0, motion: Motion::default(), front: 0, away: true, panes: Vec::new(), veil: Veil::default() }
    }

    /// Можно звать хоть каждый кадр: без перемен это почти ничего не стоит.
    pub fn set(&mut self, dim: f32, fade: f32, motion: &Motion) {
        let turned = (dim > 0.0, fade > 0.0) != (self.dim > 0.0, self.fade > 0.0);
        (self.dim, self.fade, self.motion) = (dim, fade, *motion);
        if self.screens() || turned {
            self.arrange(false);
        }
    }

    /// Активным стало другое окно; None — рабочий стол, полноэкранная программа или ничего. Затемнение тогда тает,
    /// а просвечивающие окна остаются как были: ради клика по столу их не трогаем.
    pub fn active(&mut self, window: Option<HWND>) {
        self.away = window.is_none();
        if let Some(h) = window {
            let id = h.0 as isize;
            let fresh = std::mem::replace(&mut self.front, id) != id;
            self.arrange(fresh);
        }
    }

    /// Окно появилось, исчезло или сменило место в стопке. Место затемнения проверяет следующий `frame`.
    pub fn changed(&mut self, window: HWND) {
        if self.fade > 0.0 {
            let r = unsafe { row(window) };
            let lit = root(r.hwnd, alive) == root(self.front, alive);
            self.veil.changed(&r, lit);
        }
    }

    /// `dt` — сколько настоящих секунд прошло. true — что-то ещё меняется.
    pub fn frame(&mut self, dt: f32) -> bool {
        let step = if self.motion.on { dt * self.motion.speed } else { 0.0 };
        if !self.away && !self.sits() {
            self.arrange(false);
        }
        let mut busy = false;
        for p in &mut self.panes {
            let goal = if self.away || p.film || !p.placed { 0.0 } else { self.dim };
            busy |= p.frame(goal, step);
        }
        if !busy && self.dim <= 0.0 {
            self.panes.clear();
        }
        busy | self.veil.frame(self.fade, step)
    }

    /// Сразу убирает всё. Дальше всё начинается со следующего `set`.
    pub fn clear(&mut self) {
        (self.dim, self.fade) = (0.0, 0.0);
        self.panes.clear();
        self.veil.clear();
    }

    /// Слой нужен на каждом мониторе. true — мониторы сменились или слоёв ещё не было.
    fn screens(&mut self) -> bool {
        if self.dim <= 0.0 {
            return false;
        }
        let now = monitors();
        if self.panes.iter().map(|p| p.at).eq(now.iter().copied()) {
            return false;
        }
        self.panes = now.into_iter().filter_map(|at| unsafe { Pane::over(at) }.ok()).collect();
        true
    }

    fn sits(&self) -> bool {
        if self.panes.is_empty() {
            return true;
        }
        let ours: Vec<isize> = self.panes.iter().map(|p| p.new.hwnd.0 as isize).collect();
        let next = |h: &HWND| unsafe { GetWindow(*h, GW_HWNDNEXT) }.ok();
        let below = std::iter::successors(next(&window(root(self.front, alive))), next);
        settled(below.take(DEEP).map(|h| unsafe { row(h) }), &ours)
    }

    fn arrange(&mut self, fresh: bool) {
        let rows = rows();
        let (place, sits) = (berth(&rows, self.front), self.sits());
        for p in &mut self.panes {
            p.film = film(&rows, self.front, p.at);
            match place {
                Some(b) if !sits => p.put(b, fresh),
                // Новый слой мог сразу родиться на своём месте.
                _ => p.placed = sits,
            }
        }
        if self.fade > 0.0 {
            self.veil.judge(&rows, self.front);
        }
    }
}

#[cfg(test)]
mod tests;
