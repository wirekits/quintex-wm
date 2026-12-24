//! Док: закреплённые приложения, разделитель и открытые окна; значки растут под курсором.
//! Чужие окна только читаются, активация и сворачивание идут через `Action::FocusWindow`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::time::{Duration, Instant};

use tiny_skia::{IntSize, Pixmap};
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::apps::App;
use crate::block::{Action, Block, Ctx, Event};
use crate::draw::{Area, Canvas, Weight};
use crate::flight::Spot;
use crate::stage;
use crate::icon::Icon;
use crate::motion::{self, Spring, Tweens};
use crate::palette::Palette;
use crate::preset::{Align, Dock as Config, Indicator, Plates, Surface};

use super::status;

/// Отступ значков от краёв подложки.
const PAD: f32 = 8.0;
/// Просвет от боковых краёв экрана, когда док прижат к ним.
const EDGE: f32 = 8.0;
/// Полоса под значком для точки «открыто».
const DOT: f32 = 6.0;
/// Ширина ячейки разделителя.
const SEP: f32 = 13.0;
/// Радиус увеличения в ячейках.
const REACH: f32 = 2.5;
const LABEL_H: f32 = 26.0;
const LABEL_GAP: f32 = 8.0;
const LABEL_MAX: f32 = 280.0;
const REFRESH: Duration = Duration::from_millis(250);
/// Значок запускаемой программы подпрыгивает: сколько длится прыжок, сколько их и как высоко.
const HOP: f32 = 0.40;
const HOPS: f32 = 3.0;
const HOP_H: f32 = 20.0;

#[derive(Debug, Clone)]
struct Win {
    hwnd: isize,
    pid: u32,
    title: String,
    /// Полный путь exe; пустой, если процесс не открылся.
    exe: String,
}

/// Что делает клик по значку.
#[derive(Clone, PartialEq, Hash)]
enum Target {
    Launcher,
    /// Обзор всех окон.
    Overview,
    App(String),
    Window,
}

struct Item {
    label: String,
    icon: Option<Rc<Icon>>,
    target: Target,
    /// Окна в порядке сверху вниз.
    windows: Vec<isize>,
    /// По нему тот же значок находится в новом списке.
    key: u64,
    /// Закреплён, стоит до разделителя.
    left: bool,
    /// В списке его уже нет: сжимается и пропадёт.
    gone: bool,
    /// Какую часть своего места занимает.
    size: Spring,
    /// Сколько секунд прыгает.
    hop: Option<f32>,
}

impl Item {
    fn new(label: String, icon: Option<Rc<Icon>>, target: Target, windows: Vec<isize>) -> Self {
        let left = target != Target::Window;
        let mut hasher = DefaultHasher::new();
        (&target, windows.first().filter(|_| !left)).hash(&mut hasher);
        Self { label, icon, target, windows, key: hasher.finish(), left, gone: false, size: Spring::default(), hop: None }
    }
}

/// Высота прыжка через `t` секунд после запуска.
fn hop(t: f32) -> f32 {
    let k = (t / HOP).clamp(0.0, HOPS);
    (k * std::f32::consts::PI).sin().abs() * HOP_H * (1.0 - k / HOPS)
}

/// Новый список перенимает движение прежнего, а исчезнувшие значки остаются на местах, пока не сожмутся.
fn merge(old: Vec<Item>, mut next: Vec<Item>) -> Vec<Item> {
    let first = old.is_empty();
    for i in &mut next {
        match old.iter().find(|o| o.key == i.key) {
            Some(o) => (i.size, i.hop) = (o.size, o.hop),
            None if first => i.size = Spring::new(1.0),
            None => {}
        }
    }
    for (k, o) in old.into_iter().enumerate() {
        if !next.iter().any(|i| i.key == o.key) {
            next.insert(k.min(next.len()), Item { gone: true, windows: Vec::new(), ..o });
        }
    }
    next.sort_by_key(|i| !i.left);
    next
}

#[derive(Default)]
struct State {
    items: Vec<Item>,
    /// Свежий список: вступит в силу вместе с новым размером окна.
    next: Option<Vec<Item>>,
    /// Сколько первых элементов закреплено.
    pinned: usize,
    /// Окна без закрепления в порядке появления, чтобы значки не прыгали.
    order: Vec<isize>,
    icons: HashMap<(isize, u32), Option<Rc<Icon>>>,
    refreshed: Option<Instant>,
    apps_seen: usize,
    revision: u64,
    signature: Vec<(String, Vec<isize>)>,
    /// Настройки, по которым собран список: закреплённые, своя кнопка лаунчера и кнопка обзора.
    source: (Vec<String>, bool, bool),
    /// Окно, с которым сейчас работают.
    front: isize,
}

#[derive(Default)]
pub struct Dock {
    state: RefCell<State>,
    /// 0..1 — насколько раскрыто увеличение.
    hover: f32,
    /// Последняя позиция курсора над доком.
    focus: f32,
    over: Option<usize>,
    /// Значок, на котором держат кнопку мыши.
    down: Option<u64>,
    /// Подпись: текст, середина и верх.
    tag: (String, f32, f32),
    moves: Tweens,
    drawn: Option<(u64, Palette, f32, f32, Option<usize>, isize, Option<u64>)>,
}

fn config<'a>(ctx: &Ctx<'a>) -> &'a Config {
    ctx.preset.dock.as_ref().expect("блок создаётся только при наличии секции")
}

/// Размеры, зависящие только от пресета, экрана и числа элементов.
#[derive(Debug, Clone, Copy)]
struct Metrics {
    icon: f32,
    gap: f32,
    magnify: f32,
    margin: f32,
    width: f32,
    height: f32,
    align: Align,
    wide: bool,
    /// Место справа, занятое плашкой с часами.
    side: f32,
}

fn rest_width(icon: f32, gap: f32, left: usize, right: usize) -> f32 {
    let sep = if left > 0 && right > 0 { SEP } else { 0.0 };
    (left + right) as f32 * (icon + gap) + sep + 2.0 * PAD - gap
}

/// Запас по бокам под раздвинувшиеся значки.
fn spread(icon: f32, magnify: f32) -> f32 {
    (magnify - 1.0) * icon * 3.0
}

fn metrics(c: &Config, screen_w: f32, side: f32, left: usize, right: usize) -> Metrics {
    let count = (left + right) as f32;
    let (mut icon, gap) = (c.icon_size, c.gap);
    // По центру отступаем от плашки с обеих сторон, чтобы середина осталась серединой.
    let room = match c.align {
        Align::Center => screen_w - 2.0 * side,
        _ => screen_w - side - 2.0 * EDGE.max(c.margin),
    };
    // Если окон слишком много, значки уменьшаются, чтобы док влез в экран.
    if count > 0.0 && rest_width(icon, gap, left, right) + 2.0 * spread(icon, c.magnify) > room {
        let per_icon = count + 6.0 * (c.magnify - 1.0);
        icon = ((room - SEP - 2.0 * PAD - count * gap) / per_icon).clamp(8.0, c.icon_size);
    }
    let body = (icon + 2.0 * PAD + DOT).max(icon * c.magnify + PAD + DOT);
    Metrics {
        icon,
        magnify: c.magnify,
        margin: c.margin,
        gap,
        align: c.align,
        wide: c.wide,
        side,
        width: if c.wide {
            screen_w
        } else {
            (rest_width(icon, gap, left, right) + 2.0 * spread(icon, c.magnify)).max(LABEL_MAX + 40.0).min(room)
        },
        height: c.margin + body + LABEL_GAP + LABEL_H + 2.0,
    }
}

impl Metrics {
    /// Левый край значков с полями, пока их не увеличили.
    fn rest_x(&self, rest: f32) -> f32 {
        match self.align {
            Align::Left if self.wide => self.margin,
            Align::Right if self.wide => self.width - self.side.max(self.margin) - rest,
            _ => (self.width - rest) / 2.0,
        }
    }

    /// Левый край окна на экране.
    fn window_x(&self, screen_w: f32, rest: f32) -> f32 {
        let edge = EDGE.max(self.margin);
        match self.align {
            _ if self.wide => 0.0,
            Align::Left => edge - self.rest_x(rest),
            Align::Center => (screen_w - self.width) / 2.0,
            Align::Right => screen_w - self.side.max(edge) - rest - self.rest_x(rest),
        }
    }

    fn panel_bottom(&self) -> f32 {
        self.height - self.margin
    }

    fn panel_top(&self) -> f32 {
        self.panel_bottom() - (self.icon + 2.0 * PAD + DOT)
    }

    fn icon_bottom(&self) -> f32 {
        self.panel_bottom() - PAD - DOT
    }
}

struct Layout {
    /// (левый край значка, его размер).
    icons: Vec<(f32, f32)>,
    separator: Option<f32>,
    panel_x: f32,
    panel_w: f32,
}

/// Точка `focus` остаётся на месте, соседи раздвигаются от неё.
/// `sizes` — какую часть своего места занимает каждый значок, первые `left` из них закреплены.
fn layout(m: &Metrics, left: usize, sizes: &[f32], hover: f32, focus: f32) -> Layout {
    let count = sizes.len();
    let gap = m.gap;
    let most = |s: &[f32]| s.iter().fold(0.0f32, |a, b| a.max(*b));
    let sep = if left > 0 && left < count { SEP * most(&sizes[..left]).min(most(&sizes[left..])) } else { 0.0 };
    let full = rest_width(m.icon, gap, left, count - left);
    // Место, которое ещё не заняли или уже освободили.
    let slack = full + gap - 2.0 * PAD - sep - sizes.iter().sum::<f32>() * (m.icon + gap);
    let start = m.rest_x(full) + PAD - gap / 2.0
        + slack
            * match m.align {
                Align::Left => 0.0,
                Align::Center => 0.5,
                Align::Right => 1.0,
            };
    // Ячейки: (ширина в покое, увеличенная ширина, доля значка; у разделителя её нет).
    let mut cells = Vec::with_capacity(count + 1);
    let mut x = start;
    for (i, &part) in sizes.iter().enumerate() {
        if i == left && left > 0 {
            cells.push((sep, sep, None));
            x += sep;
        }
        let cell = (m.icon + gap) * part;
        let t = ((x + cell / 2.0 - focus).abs() / ((m.icon + gap) * REACH)).min(1.0);
        let wave = (t * std::f32::consts::FRAC_PI_2).cos().powi(2);
        let size = m.icon * (1.0 + (m.magnify - 1.0) * hover * wave);
        cells.push((cell, (size + gap) * part, Some(part)));
        x += cell;
    }
    let at = focus.clamp(start, x);
    let (mut rest, mut grown, mut mapped) = (start, 0.0, None);
    for &(r, g, _) in &cells {
        if mapped.is_none() && r > 0.0 && at <= rest + r {
            mapped = Some(grown + (at - rest) / r * g);
        }
        rest += r;
        grown += g;
    }
    // У края экрана растём только внутрь.
    let origin = match m.align {
        Align::Left => start,
        Align::Center => at - mapped.unwrap_or(grown),
        Align::Right => x - grown,
    };
    let mut icons = Vec::with_capacity(count);
    let mut separator = None;
    let mut x = origin;
    for (_, g, part) in cells {
        match part {
            Some(part) => icons.push((x + gap * part / 2.0, g - gap * part)),
            None => separator = Some(x + g / 2.0),
        }
        x += g;
    }
    let (panel_x, panel_w) =
        if m.wide { (m.margin, m.width - 2.0 * m.margin) } else { (origin + gap / 2.0 - PAD, grown - gap + 2.0 * PAD) };
    Layout { icons, separator, panel_x, panel_w }
}

fn normalized(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn file_name(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

/// Надёжное соответствие: тот же exe в пути ярлыка или тот же пакет Store.
fn same_program(id: &str, exe: &str) -> bool {
    if exe.is_empty() {
        return false;
    }
    let (id, exe) = (id.to_lowercase(), exe.to_lowercase());
    if let Some((family, _)) = id.split_once('!') {
        return family.rsplit_once('_').is_some_and(|(name, publisher)| {
            exe.contains(&format!("\\windowsapps\\{name}_")) && exe.contains(&format!("__{publisher}\\"))
        });
    }
    id.ends_with(".exe") && file_name(&id) == file_name(&exe)
}

/// Свободное соответствие для закреплённых: по имени exe, идентификатору или заголовку.
pub fn belongs(id: &str, name: &str, exe: &str, title: &str) -> bool {
    if same_program(id, exe) {
        return true;
    }
    let file = file_name(exe).to_lowercase();
    // UWP-окна держит общий процесс, различить их можно только по заголовку.
    if file == "applicationframehost.exe" {
        return title.eq_ignore_ascii_case(name);
    }
    let stem = normalized(file.strip_suffix(".exe").unwrap_or(&file));
    if stem.is_empty() {
        return false;
    }
    let tail = id.rsplit(['.', '!', '\\']).next().unwrap_or_default();
    stem == normalized(name)
        || (!tail.eq_ignore_ascii_case("exe") && !tail.eq_ignore_ascii_case("app") && stem == normalized(tail))
        // Окно Steam принадлежит steamwebhelper.exe.
        || stem.strip_suffix("webhelper").is_some_and(|s| s == normalized(name))
}

fn find_pinned<'a>(ctx: &Ctx<'a>, name: &str) -> Option<&'a App> {
    // Проводник в «Пуске» называется по языку системы.
    let other = match name {
        "File Explorer" => "Проводник",
        "Проводник" => "File Explorer",
        _ => name,
    };
    ctx.apps.by_name(name).or_else(|| ctx.apps.by_name(other))
}

pub fn process_path(pid: u32) -> String {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        if ok {
            String::from_utf16_lossy(&buffer[..len as usize])
        } else {
            String::new()
        }
    }
}

/// Окно приложения — то, что имеет смысл показывать в доке.
unsafe fn app_window(hwnd: HWND) -> Option<Win> {
    if !IsWindowVisible(hwnd).as_bool() {
        return None;
    }
    if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
        return None;
    }
    if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
        return None;
    }
    let mut cloaked = 0u32;
    let size = std::mem::size_of::<u32>() as u32;
    if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), size).is_ok() && cloaked != 0 && !stage::holds(hwnd) {
        return None;
    }
    let mut class = [0u16; 64];
    let n = GetClassNameW(hwnd, &mut class).max(0) as usize;
    let class = String::from_utf16_lossy(&class[..n]);
    if class == crate::window::CLASS || class == "Progman" {
        return None;
    }
    let mut title = [0u16; 256];
    let n = GetWindowTextW(hwnd, &mut title).max(0) as usize;
    if n == 0 {
        return None;
    }
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    Some(Win { hwnd: hwnd.0 as isize, pid, title: String::from_utf16_lossy(&title[..n]), exe: String::new() })
}

unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> BOOL {
    // `list` — указатель на Vec из `open_windows`, живёт весь вызов EnumWindows.
    let list = &mut *(list.0 as *mut Vec<Win>);
    list.extend(app_window(hwnd));
    TRUE
}

fn enumerate() -> Vec<Win> {
    let mut list: Vec<Win> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut list as *mut Vec<Win> as isize));
    }
    list
}

/// Заезжает ли окно какой-нибудь программы на это место на экране, в пикселях.
pub fn window_over(place: Area) -> bool {
    app_windows().into_iter().any(|h| unsafe {
        let h = HWND(h as *mut _);
        // Прозрачные накладки поверх всего экрана окнами не считаем.
        let ghost = GetWindowLongW(h, GWL_EXSTYLE) as u32 & (WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0) != 0;
        let mut r = RECT::default();
        let size = std::mem::size_of::<RECT>() as u32;
        !ghost && !IsIconic(h).as_bool()
            && DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, (&mut r as *mut RECT).cast(), size).is_ok()
            && (r.left as f32) < place.x + place.w && r.right as f32 > place.x
            && (r.top as f32) < place.y + place.h && r.bottom as f32 > place.y
    })
}

/// Окна чужих программ, видимые пользователю.
pub fn app_windows() -> Vec<isize> {
    enumerate().into_iter().filter(|w| w.pid != std::process::id()).map(|w| w.hwnd).collect()
}

fn open_windows() -> Vec<Win> {
    let mut list = enumerate();
    for w in &mut list {
        w.exe = process_path(w.pid);
    }
    list
}

/// Верхнее из окон приложения и активно ли оно сейчас.
pub fn window_of(id: &str, name: &str) -> Option<(isize, bool)> {
    let found = open_windows().into_iter().find(|w| belongs(id, name, &w.exe, &w.title))?;
    Some((found.hwnd, unsafe { GetForegroundWindow() }.0 as isize == found.hwnd))
}

/// BGRA из GDI -> premultiplied RGBA. `mask` нужна значкам без альфа-канала: белое прозрачно.
fn premultiply(data: &mut [u8], mask: Option<&[u8]>) {
    let no_alpha = data.chunks_exact(4).all(|p| p[3] == 0);
    for (i, p) in data.chunks_exact_mut(4).enumerate() {
        p.swap(0, 2);
        if no_alpha {
            let clear = mask.is_some_and(|m| m[i * 4] != 0);
            p[3] = if clear { 0 } else { 255 };
        }
        let a = p[3] as u16;
        for c in &mut p[..3] {
            *c = (*c as u16 * a / 255) as u8;
        }
    }
}

unsafe fn bitmap_bits(dc: HDC, bitmap: HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
    let mut data = vec![0u8; (w * h * 4) as usize];
    let mut header = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let lines = GetDIBits(dc, bitmap, 0, h as u32, Some(data.as_mut_ptr().cast()), &mut header, DIB_RGB_COLORS);
    (lines == h).then_some(data)
}

/// Значок не уничтожается: этим занимается тот, кто его создал.
fn icon_pixmap(icon: HICON) -> Option<Pixmap> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(icon, &mut info).ok()?;
        let result = (|| {
            if info.hbmColor.is_invalid() {
                return None;
            }
            let mut size = BITMAP::default();
            let n = std::mem::size_of::<BITMAP>() as i32;
            if GetObjectW(info.hbmColor, n, Some((&mut size as *mut BITMAP).cast())) == 0 {
                return None;
            }
            let (w, h) = (size.bmWidth, size.bmHeight.abs());
            if !(1..=512).contains(&w) || !(1..=512).contains(&h) {
                return None;
            }
            let dc = CreateCompatibleDC(None);
            let color = bitmap_bits(dc, info.hbmColor, w, h);
            let mask = bitmap_bits(dc, info.hbmMask, w, h);
            let _ = DeleteDC(dc);
            let mut data = color?;
            premultiply(&mut data, mask.as_deref());
            Pixmap::from_vec(data, IntSize::from_wh(w as u32, h as u32)?)
        })();
        // GetIconInfo отдаёт копии битмапов, их освобождаем мы.
        let _ = DeleteObject(info.hbmColor);
        let _ = DeleteObject(info.hbmMask);
        result
    }
}

/// Значок, который отдаёт само окно или его класс (чужие, не уничтожаем).
fn window_icon(hwnd: HWND) -> Option<Pixmap> {
    for kind in [ICON_BIG, ICON_SMALL2] {
        let mut icon = 0usize;
        unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(kind as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                50,
                Some(&mut icon),
            );
        }
        if icon != 0 {
            if let Some(p) = icon_pixmap(HICON(icon as *mut _)) {
                return Some(p);
            }
        }
    }
    [GCLP_HICON, GCLP_HICONSM].into_iter().find_map(|index| {
        let icon = unsafe { GetClassLongPtrW(hwnd, index) };
        if icon == 0 {
            None
        } else {
            icon_pixmap(HICON(icon as *mut _))
        }
    })
}

/// Крупный значок прямо из exe.
fn exe_icon(path: &str) -> Option<Pixmap> {
    let mut wide = [0u16; 260];
    let source: Vec<u16> = path.encode_utf16().collect();
    if source.is_empty() || source.len() >= wide.len() {
        return None;
    }
    wide[..source.len()].copy_from_slice(&source);
    let mut icons = [HICON::default()];
    unsafe {
        PrivateExtractIconsW(&wide, 0, 96, 96, Some(&mut icons), None, 0);
        if icons[0].is_invalid() {
            return None;
        }
        let pixmap = icon_pixmap(icons[0]);
        let _ = DestroyIcon(icons[0]);
        pixmap
    }
}

fn load_window_icon(ctx: &Ctx, w: &Win) -> Option<Rc<Icon>> {
    let hosted = file_name(&w.exe).eq_ignore_ascii_case("ApplicationFrameHost.exe");
    let app = ctx.apps.list.iter().find(|a| {
        if hosted {
            w.title.eq_ignore_ascii_case(&a.name)
        } else {
            same_program(&a.id, &w.exe)
        }
    });
    if let Some(icon) = app.and_then(|a| ctx.apps.icon(&a.id)) {
        return Some(icon);
    }
    let own = window_icon(HWND(w.hwnd as *mut _));
    // Мелкий значок окна при увеличении мылится, берём крупный из exe.
    match own {
        Some(p) if p.width() >= 48 => Some(p),
        own => exe_icon(&w.exe).or(own),
    }
    .map(|p| Rc::new(Icon::new(p)))
}

impl State {
    fn refresh(&mut self, ctx: &Ctx, windows: Vec<Win>) {
        let mut taken = vec![false; windows.len()];
        let mut items = Vec::new();
        // Замена кнопки «Пуск»; у верхней панели своя такая же.
        if self.source.1 {
            items.push(Item::new("Apps".into(), None, Target::Launcher, Vec::new()));
        }
        for app in config(ctx).pinned.iter().filter_map(|n| find_pinned(ctx, n)) {
            let mut mine = Vec::new();
            for (i, w) in windows.iter().enumerate() {
                if !taken[i] && belongs(&app.id, &app.name, &w.exe, &w.title) {
                    taken[i] = true;
                    mine.push(w.hwnd);
                }
            }
            items.push(Item::new(app.name.clone(), ctx.apps.icon(&app.id), Target::App(app.id.clone()), mine));
        }

        let free: Vec<&Win> = windows.iter().zip(&taken).filter(|(_, t)| !**t).map(|(w, _)| w).collect();
        self.order.retain(|h| free.iter().any(|w| w.hwnd == *h));
        for w in &free {
            if !self.order.contains(&w.hwnd) {
                self.order.push(w.hwnd);
            }
        }
        // Пока список приложений не готов, значки могли взяться худшего качества.
        if self.apps_seen != ctx.apps.list.len() {
            self.icons.clear();
        }
        self.icons.retain(|key, _| free.iter().any(|w| (w.hwnd, w.pid) == *key));
        for hwnd in &self.order {
            let Some(w) = free.iter().find(|w| w.hwnd == *hwnd) else { continue };
            let icon = self.icons.entry((w.hwnd, w.pid)).or_insert_with(|| load_window_icon(ctx, w)).clone();
            items.push(Item::new(w.title.clone(), icon, Target::Window, vec![w.hwnd]));
        }

        // Кнопка обзора рядом с кнопкой лаунчера. Одной ей в пустом доке делать нечего.
        if self.source.2 && !items.is_empty() {
            items.insert(self.source.1 as usize, Item::new("All windows".into(), None, Target::Overview, Vec::new()));
        }

        let signature: Vec<_> = items.iter().map(|i| (i.label.clone(), i.windows.clone())).collect();
        if signature != self.signature || self.apps_seen != ctx.apps.list.len() {
            self.signature = signature;
            self.revision += 1;
        }
        self.next = Some(items);
        self.apps_seen = ctx.apps.list.len();
    }

    /// Число значков меняется только здесь: следом окну сразу дадут новый размер.
    fn settle(&mut self) {
        if let Some(next) = self.next.take() {
            self.items = merge(std::mem::take(&mut self.items), next);
        }
        self.items.retain(|i| !i.gone || i.size.at > 0.01);
        self.pinned = self.items.iter().filter(|i| i.left).count();
    }

    /// Растит новые значки, сжимает лишние, ведёт прыжки. true — что-то сдвинулось.
    fn advance(&mut self, step: f32, bounce: f32) -> bool {
        let mut busy = false;
        for i in &mut self.items {
            busy |= if i.gone { i.size.follow(0.0, step, 0.24, 0.0, 0.01) } else { i.size.follow(1.0, step, 0.38, bounce, 0.004) };
            if let Some(t) = i.hop {
                i.hop = Some(t + step).filter(|t| step > 0.0 && *t < HOP * HOPS);
                busy = true;
            }
        }
        busy
    }

    fn refresh_if_due(&mut self, ctx: &Ctx) {
        let button = ctx.preset.launcher.is_some() && ctx.preset.bar.is_none();
        let overview = ctx.preset.overview.button;
        let same = self.source.0 == config(ctx).pinned && (self.source.1, self.source.2) == (button, overview);
        if !same {
            self.source = (config(ctx).pinned.clone(), button, overview);
        }
        let due = !same || self.refreshed.is_none_or(|t| t.elapsed() >= REFRESH);
        if due {
            self.refreshed = Some(Instant::now());
            self.refresh(ctx, open_windows());
        }
    }

    fn metrics(&self, ctx: &Ctx) -> Metrics {
        // Справа внизу стоит плашка с часами: док не должен до неё дотянуться.
        let side = if ctx.preset.replaces_taskbar() && ctx.preset.bar.is_none() { status::occupied(ctx.info) + 8.0 } else { 0.0 };
        metrics(config(ctx), ctx.screen.w, side, self.pinned, self.items.len() - self.pinned)
    }

    fn place(&self, ctx: &Ctx) -> Area {
        let m = self.metrics(ctx);
        let floor = if ctx.preset.replaces_taskbar() { ctx.screen.h } else { work_bottom(ctx.screen) };
        let rest = rest_width(m.icon, m.gap, self.pinned, self.items.len() - self.pinned);
        Area::new(m.window_x(ctx.screen.w, rest).round(), floor - m.height, m.width, m.height)
    }

    fn layout(&self, m: &Metrics, hover: f32, focus: f32) -> Layout {
        let sizes: Vec<f32> = self.items.iter().map(|i| i.size.at.clamp(0.0, 1.0)).collect();
        layout(m, self.pinned, &sizes, hover, focus)
    }

    /// Каждый значок в полный размер, даже если он ещё растёт, и середина будущего.
    fn spots(&self, ctx: &Ctx, hover: f32, focus: f32) -> Option<(Vec<Spot>, Area)> {
        if self.items.is_empty() {
            return None;
        }
        let m = self.metrics(ctx);
        let l = self.layout(&m, hover, focus);
        let icon = |center: f32| Area::new(center - m.icon / 2.0, m.icon_bottom() - m.icon, m.icon, m.icon);
        let middle = |&(x, size): &(f32, f32)| x + size / 2.0;
        let all = self.items.iter().zip(&l.icons).filter(|(i, _)| !i.gone);
        let spots = all.map(|(i, at)| {
            let app = if let Target::App(id) = &i.target { Some((id.clone(), i.label.clone())) } else { None };
            Spot { at: icon(middle(at)), windows: i.windows.clone(), app }
        });
        let last = l.icons.last().map_or(0.0, middle);
        // Новый встанет в конец, а остальные раздвинутся.
        let step = (m.icon + m.gap)
            * match m.align {
                Align::Left => 1.0,
                Align::Center => 0.5,
                Align::Right => 0.0,
            };
        Some((spots.collect(), icon(last + step)))
    }

    /// Значок под точкой; исчезающие не считаются.
    fn at(&self, l: &Layout, m: &Metrics, x: f32, y: f32) -> Option<usize> {
        hit(l, m, x, y).filter(|&i| !self.items[i].gone)
    }
}

/// Нижний край рабочей области основного монитора в логических пикселях.
fn work_bottom(screen: Area) -> f32 {
    let mut work = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    let physical = unsafe { GetSystemMetrics(SM_CXSCREEN) } as f32;
    if !ok || physical <= 0.0 {
        return screen.h;
    }
    (work.bottom as f32 * screen.w / physical).min(screen.h)
}

/// Элемент под точкой: по горизонтали с половинами промежутков, по вертикали до низа подложки.
fn hit(l: &Layout, m: &Metrics, x: f32, y: f32) -> Option<usize> {
    l.icons.iter().position(|&(left, size)| {
        let top = (m.icon_bottom() - size).min(m.panel_top());
        Area::new(left - m.gap / 2.0, top, size + m.gap, m.panel_bottom() - top).contains(x, y)
    })
}

/// Какое окно поднять по клику. Несколько окон одной программы перебираются по кругу.
fn pick(windows: &[isize], foreground: isize) -> Option<isize> {
    if windows.len() > 1 && windows.contains(&foreground) {
        windows.iter().rev().find(|&&h| h != foreground).copied()
    } else {
        windows.first().copied()
    }
}

impl Block for Dock {
    fn bounds(&self, ctx: &Ctx) -> Area {
        let mut s = self.state.borrow_mut();
        // Размер нужен ещё до первого тика.
        if s.refreshed.is_none() {
            s.refresh_if_due(ctx);
        }
        s.settle();
        if s.items.is_empty() {
            return Area::new(0.0, 0.0, 1.0, 1.0);
        }
        s.place(ctx)
    }

    fn update(&mut self, ctx: &Ctx, (x, y): (f32, f32)) -> bool {
        let s = self.state.get_mut();
        s.refresh_if_due(ctx);
        let step = ctx.info.step;
        let busy = s.advance(step, ctx.preset.motion.bounce) | self.moves.busy();
        let m = s.metrics(ctx);
        let now = s.layout(&m, self.hover, self.focus);
        // Пока увеличения нет, зона — сама подложка; потом она включает выросшие значки.
        let top = m.panel_top() - m.icon * (m.magnify - 1.0) * self.hover;
        let inside = !s.items.is_empty() && Area::new(now.panel_x, top, now.panel_w, m.height - top).contains(x, y);
        if inside {
            // Волна чуть отстаёт от мыши, поэтому не дрожит вместе с рукой.
            self.focus = if self.hover < 0.05 { x } else { motion::glide(self.focus, x, step, 0.028, 0.2) };
        }
        self.hover = motion::ease(self.hover, if inside { 1.0 } else { 0.0 }, step, if inside { 0.055 } else { 0.08 });
        self.over = if inside { s.at(&s.layout(&m, self.hover, self.focus), &m, x, y) } else { None };
        self.down = self.down.filter(|d| self.over.is_some_and(|i| s.items[i].key == *d));
        s.front = unsafe { GetForegroundWindow() }.0 as isize;
        let state = (s.revision, ctx.palette, self.hover, self.focus, self.over, s.front, self.down);
        let changed = self.drawn != Some(state);
        self.drawn = Some(state);
        changed || busy
    }

    fn draw(&mut self, ctx: &Ctx, cv: &mut Canvas) {
        let s = self.state.get_mut();
        if s.items.is_empty() {
            return;
        }
        self.moves.begin(ctx.info.step);
        let (c, pal) = (config(ctx), ctx.palette);
        let place = s.place(ctx);
        let m = s.metrics(ctx);
        let l = s.layout(&m, self.hover, self.focus);
        let panel = Area::new(l.panel_x, m.panel_top(), l.panel_w, m.panel_bottom() - m.panel_top());
        // Полосу вплотную к краям продлеваем за экран, чтобы не было видно боковых граней.
        let body = if m.wide && m.margin <= 0.0 { Area::new(-6.0, panel.y, panel.w + 12.0, panel.h + 6.0) } else { panel };
        if !matches!(cv.style().surface, Surface::Outline | Surface::Clear) {
            cv.shadow(body, c.radius, m.margin.min(10.0), 0.35);
        }
        cv.glass(body, c.radius, pal, c.opacity);
        let ink = cv.ink(panel, pal, c.opacity);
        if let Some(x) = l.separator {
            cv.rect(Area::new(x - 0.5, panel.y + PAD + 2.0, 1.0, m.icon - 4.0), 0.0, ink.text, 0.20);
        }
        for (item, &(x, size)) in s.items.iter().zip(&l.icons) {
            if size < 2.0 {
                continue;
            }
            // Перелёт пружины виден только в самом значке: соседей он не толкает.
            let rise = item.hop.map_or(0.0, hop);
            let press = self.moves.lit((item.key, "down"), self.down == Some(item.key));
            let area = Area::new(x, m.icon_bottom() - size - rise, size, size).inset(size * (0.07 * press - (item.size.at - 1.0).clamp(0.0, 0.16) / 2.0));
            let active = self.moves.flip((item.key, "active"), item.windows.contains(&s.front));
            let open = self.moves.flip((item.key, "open"), !item.windows.is_empty());
            let (cx, dot) = (x + size / 2.0, m.panel_bottom() - (PAD + DOT) / 2.0 + 1.0);
            if open > 0.0 {
                let (color, alpha) = (ink.text.mix(ink.accent, active), (0.8 + 0.2 * active) * open);
                match c.indicator {
                    Indicator::Dot => {
                        let w = (4.0 + 6.0 * active) * open;
                        cv.rect(Area::new(cx - w / 2.0, dot - 2.0 * open, w, 4.0 * open), 2.0 * open, color, alpha);
                    }
                    Indicator::Line => {
                        let w = size * (0.36 + 0.34 * active) * open;
                        cv.rect(Area::new(cx - w / 2.0, dot - 1.5, w, 3.0), 1.5, color, alpha);
                    }
                    Indicator::Glow => {
                        let back = area.inset(-m.gap.min(8.0) / 2.0);
                        let power = (0.24 + 0.31 * active) * open;
                        cv.gradient(back, back.w * 0.24, (ink.accent, power * 0.25), (ink.accent, power));
                    }
                    Indicator::Off => {}
                }
            }
            if item.target == Target::Overview {
                cv.plate(area, pal, 1.0);
                let (cx, cy) = area.center();
                // Без плитки значок стоит сам по себе и должен быть не мельче соседних.
                let part = if cv.style().plates == Plates::Off { 0.92 } else { 0.56 };
                cv.icon("copy", cx, cy, area.w * part, pal.accent, 1.0);
            } else if item.target == Target::Launcher {
                cv.plate(area, pal, 1.0);
                // Без плитки значок стоит сам по себе и должен быть не мельче соседних.
                let part = if cv.style().plates == Plates::Off { 0.72 } else { 0.5 };
                // В покое квадраты ложатся по целым точкам: иначе часть из них выходит мыльной и значок кажется кривым.
                let (scale, still) = (cv.scale(), size == m.icon && rise == 0.0 && press == 0.0);
                let snap = |v: f32| if still { (v * scale).round() / scale } else { v };
                let gap = snap((area.w * 0.1).max(2.0));
                let side = snap((area.w * part - gap) / 2.0);
                let (cx, cy) = area.center();
                let (left, top) = (snap(cx - side - gap / 2.0), snap(cy - side - gap / 2.0));
                for (col, row) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                    cv.rect(Area::new(left + col * (side + gap), top + row * (side + gap), side, side), side * 0.22, pal.accent, 1.0);
                }
            } else {
                cv.app(item.icon.as_deref(), &item.label, area, pal);
            }
        }
        // Подпись переезжает от значка к значку, а не гаснет и загорается заново.
        let over = self.over.filter(|_| c.labels).and_then(|i| Some((s.items.get(i)?, *l.icons.get(i)?)));
        let over = over.filter(|(item, _)| item.hop.is_none());
        if let Some((item, (x, size))) = over {
            let top = ((m.icon_bottom() - size).min(panel.y) - LABEL_GAP - LABEL_H).max(0.0);
            self.tag = (cv.fit(Weight::Regular, &item.label, 13.0, LABEL_MAX - 24.0), x + size / 2.0, top);
        }
        let shown = self.moves.lit("label", over.is_some());
        if shown <= 0.0 {
            return;
        }
        let glide = |name: &str, to: f32| self.moves.to(name, to, 0.045, 0.3);
        let (text, cx, top) = (&self.tag.0, glide("label x", self.tag.1), glide("label y", self.tag.2));
        let own = cv.width(Weight::Regular, text, 13.0) + 24.0;
        let w = glide("label w", own);
        // Не за край окна и не за край экрана.
        let from = (-place.x).max(0.0);
        let to = (ctx.screen.w - place.x).min(m.width) - w;
        let left = (cx - w / 2.0).clamp(from, to.max(from));
        let tag = Area::new(left, top, w, LABEL_H);
        cv.layer(tag.inset(-3.0), (0.0, 6.0 * (1.0 - shown)), shown, |cv| {
            cv.opaque();
            cv.glass(tag, LABEL_H / 2.0, pal, 0.7);
            let ink = cv.ink(tag, pal, 0.7);
            cv.text(text, left + 12.0 + (w - own) / 2.0, top + 17.5, 13.0, Weight::Regular, ink.text, 1.0);
        });
    }

    fn spots(&self, ctx: &Ctx) -> Option<(Vec<Spot>, Area)> {
        self.state.borrow().spots(ctx, self.hover, self.focus)
    }

    fn event(&mut self, ctx: &Ctx, event: Event) -> Action {
        let (Event::Click { x, y } | Event::Press { x, y }) = event else { return Action::None };
        let s = self.state.get_mut();
        self.down = None;
        if s.items.is_empty() {
            return Action::None;
        }
        let m = s.metrics(ctx);
        let Some(i) = s.at(&s.layout(&m, self.hover, self.focus), &m, x, y) else { return Action::None };
        let item = &mut s.items[i];
        if matches!(event, Event::Press { .. }) {
            self.down = Some(item.key);
            return Action::None;
        }
        let foreground = unsafe { GetForegroundWindow() }.0 as isize;
        match (pick(&item.windows, foreground), &item.target) {
            (Some(hwnd), _) => Action::FocusWindow(hwnd),
            (None, Target::App(id)) => {
                item.hop = Some(0.0);
                Action::Launch(id.clone())
            }
            (None, Target::Launcher) => Action::ToggleLauncher,
            (None, Target::Overview) => Action::Overview,
            (None, Target::Window) => Action::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::Apps;
    use crate::block::Info;
    use crate::draw::Fonts;
    use crate::preset::Preset;

    #[test]
    fn focused_point_stays_and_icons_fit_window() {
        for magnify in [1.0, 1.35, 2.0] {
            let c = Config { magnify, ..Config::default() };
            let m = metrics(&c, 1920.0, 0.0, 5, 6);
            let rest = layout(&m, 5, &[1.0; 11], 0.0, 0.0);
            assert!((rest.panel_w - rest_width(m.icon, m.gap, 5, 6)).abs() < 0.01);
            for step in 0..200 {
                let focus = rest.panel_x + rest.panel_w * step as f32 / 199.0;
                let l = layout(&m, 5, &[1.0; 11], 1.0, focus);
                assert!(l.panel_x >= -0.01 && l.panel_x + l.panel_w <= m.width + 0.01, "{magnify} {focus}");
                // Значок, на который указывали в покое, остаётся под курсором.
                if let Some(i) = rest.icons.iter().position(|&(x, s)| focus >= x && focus < x + s) {
                    let (x, s) = l.icons[i];
                    assert!(focus >= x - 0.01 && focus <= x + s + 0.01, "{magnify} {focus}");
                }
            }
        }
    }

    #[test]
    fn crowded_dock_shrinks_to_screen() {
        for magnify in [1.35, 2.0] {
            let c = Config { magnify, ..Config::default() };
            let m = metrics(&c, 1280.0, 0.0, 5, 40);
            assert!(m.icon < c.icon_size && m.width <= 1280.0);
            assert!(rest_width(m.icon, m.gap, 5, 40) + 2.0 * spread(m.icon, magnify) <= 1280.5);
        }
    }

    #[test]
    fn aligned_dock_stays_on_screen_and_clear_of_the_clock() {
        for align in [Align::Left, Align::Center, Align::Right] {
            for (wide, margin, gap) in [(false, 0.0, 8.0), (true, 0.0, 0.0), (false, 12.0, 24.0), (true, 12.0, 8.0)] {
                let c = Config { align, wide, margin, gap, magnify: 1.6, ..Config::default() };
                let (screen, side) = (1920.0, 220.0);
                let m = metrics(&c, screen, side, 5, 6);
                let x = m.window_x(screen, rest_width(m.icon, m.gap, 5, 6));
                for step in 0..=60 {
                    let l = layout(&m, 5, &[1.0; 11], 1.0, m.width * step as f32 / 60.0);
                    let (first, last) = (l.icons[0], l.icons[10]);
                    assert!(x + first.0 >= 0.0, "{align:?} {wide} {step}");
                    assert!(x + last.0 + last.1 <= screen - side, "{align:?} {wide} {step}");
                    assert!(first.0 >= 0.0 && last.0 + last.1 <= m.width, "{align:?} {wide} {step}");
                    assert!(l.icons.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0 + 0.01));
                }
            }
        }
    }

    #[test]
    fn a_growing_icon_moves_the_dock_without_jumps() {
        for align in [Align::Left, Align::Center, Align::Right] {
            for (left, count) in [(5, 11), (5, 6), (0, 4)] {
                let c = Config { align, ..Config::default() };
                let edge = |sizes: &[f32]| {
                    let m = metrics(&c, 1920.0, 0.0, left, sizes.len() - left);
                    let x = m.window_x(1920.0, rest_width(m.icon, m.gap, left, sizes.len() - left));
                    let l = layout(&m, left, sizes, 0.0, 0.0);
                    (x + l.panel_x, l.panel_w)
                };
                // Нулевой значок занимает столько же, сколько его отсутствие, а целый — своё место.
                let mut sizes = vec![1.0; count - 1];
                let before = edge(&sizes);
                sizes.push(0.0);
                let same = edge(&sizes);
                assert!((before.0 - same.0).abs() < 0.6 && (before.1 - same.1).abs() < 0.01, "{align:?} {before:?} {same:?}");
                let mut last = same.1;
                for k in 1..=10 {
                    sizes[count - 1] = k as f32 / 10.0;
                    let now = edge(&sizes).1;
                    assert!(now > last && now - last < 12.0, "{align:?} {k}");
                    last = now;
                }
            }
        }
    }

    #[test]
    fn a_vanished_icon_shrinks_in_its_place() {
        let list = |names: &[&str]| -> Vec<Item> { names.iter().map(|n| Item::new(n.to_string(), None, Target::App(n.to_string()), vec![])).collect() };
        let window = |h: isize| Item::new("w".into(), None, Target::Window, vec![h]);
        let mut s = State { next: Some(list(&["a", "b", "c"]).into_iter().chain([window(1), window(2)]).collect()), ..State::default() };
        s.settle();
        // Весь док появляется целиком, а не по значку.
        assert!(!s.advance(0.013, 0.3) && s.pinned == 3 && s.items.len() == 5);
        s.next = Some(list(&["a", "c", "d"]).into_iter().chain([window(2)]).collect());
        s.settle();
        let names: Vec<_> = s.items.iter().map(|i| (i.label.as_str(), i.gone)).collect();
        assert_eq!(names, [("a", false), ("b", true), ("c", false), ("d", false), ("w", true), ("w", false)]);
        assert_eq!(s.pinned, 4);
        assert!(s.advance(0.013, 0.3) && s.items[1].size.at < 1.0 && s.items[3].size.at > 0.0);
        let frames = (0..200).take_while(|_| s.advance(0.013, 0.3)).count();
        s.settle();
        assert!(frames < 100 && s.items.len() == 4 && s.items.iter().all(|i| i.size == Spring::new(1.0)));
        // Без анимаций всё сразу.
        s.next = Some(list(&["a"]));
        s.settle();
        s.advance(0.0, 0.3);
        s.settle();
        assert_eq!(s.items.len(), 1);
    }

    #[test]
    fn the_overview_button_comes_and_goes_without_touching_the_rest() {
        let fonts = Fonts::load().unwrap();
        let mut apps = Apps::default();
        apps.list = ["One", "Two"].map(|n| App { name: n.into(), id: format!("quintex.test.{n}") }).into();
        let mut preset = Preset { dock: Some(Config { pinned: vec!["One".into(), "Two".into()], ..Config::default() }), launcher: Some(Default::default()), ..Default::default() };
        preset.overview.button = true;
        let mut info = Info { step: 0.013, ..Info::default() };
        let mut s = State::default();
        // Чужие окна проверке не нужны: список собираем сами.
        let follow = |preset: &Preset, info: &Info, s: &mut State| {
            let ctx = Ctx { screen: Area::new(0.0, 0.0, 1920.0, 1080.0), info, palette: Palette::default(), preset, apps: &apps, fonts: &fonts };
            s.source = (config(&ctx).pinned.clone(), preset.bar.is_none(), preset.overview.button);
            s.refresh(&ctx, Vec::new());
            s.settle();
            let moves = s.advance(info.step, 0.3);
            let names: Vec<_> = s.items.iter().map(|i| i.label.clone()).collect();
            let spots = s.spots(&ctx, 0.0, 0.0).map_or(Vec::new(), |(all, _)| all);
            (moves, names, spots)
        };
        let named = |spots: &[Spot]| -> Vec<Option<String>> { spots.iter().map(|s| s.app.as_ref().map(|a| a.1.clone())).collect() };
        let (moves, names, spots) = follow(&preset, &info, &mut s);
        assert!(!moves && names == ["Apps", "All windows", "One", "Two"]);
        // Кнопка не выдаёт себя за программу: окна в неё не улетят.
        assert_eq!(named(&spots), [None, None, Some("One".into()), Some("Two".into())]);
        assert!(spots.iter().all(|s| s.windows.is_empty()) && s.pinned == 4);

        // Выключили: сжимается на своём месте, остальные в это время живут дальше.
        preset.overview.button = false;
        let (moves, names, spots) = follow(&preset, &info, &mut s);
        assert!(moves && names == ["Apps", "All windows", "One", "Two"] && s.items[1].gone && s.items[1].size.at < 1.0);
        assert_eq!(named(&spots), [None, Some("One".into()), Some("Two".into())]);
        while follow(&preset, &info, &mut s).0 {}
        assert_eq!(follow(&preset, &info, &mut s).1, ["Apps", "One", "Two"]);
        // Включили при верхней панели: лаунчер ушёл туда, кнопка выросла с нуля.
        (preset.overview.button, preset.bar) = (true, Some(Default::default()));
        assert!(follow(&preset, &info, &mut s).0 && s.items.iter().any(|i| i.target == Target::Overview && i.size.at < 0.5));
        while follow(&preset, &info, &mut s).0 {}
        assert_eq!(follow(&preset, &info, &mut s).1, ["All windows", "One", "Two"]);
        // Без анимаций всё сразу, а в пустом доке кнопки нет.
        info.step = 0.0;
        preset.dock.as_mut().unwrap().pinned.clear();
        follow(&preset, &info, &mut s);
        assert!(follow(&preset, &info, &mut s).1.is_empty());
    }

    #[test]
    fn a_click_on_the_overview_button_asks_for_the_overview() {
        let fonts = Fonts::load().unwrap();
        let (apps, info) = (Apps::default(), Info::default());
        let mut preset = Preset { dock: Some(Config::default()), launcher: Some(Default::default()), ..Default::default() };
        preset.overview.button = true;
        let ctx = Ctx { screen: Area::new(0.0, 0.0, 1920.0, 1080.0), info: &info, palette: Palette::default(), preset: &preset, apps: &apps, fonts: &fonts };
        let mut dock = Dock::default();
        let s = dock.state.get_mut();
        (s.source, s.refreshed) = ((Vec::new(), true, true), Some(Instant::now()));
        s.refresh(&ctx, Vec::new());
        s.settle();
        let m = s.metrics(&ctx);
        let (x, size) = s.layout(&m, 0.0, 0.0).icons[1];
        let (x, y) = (x + size / 2.0, m.icon_bottom() - size / 2.0);
        assert_eq!(dock.event(&ctx, Event::Press { x, y }), Action::None);
        assert!(dock.down.is_some());
        assert_eq!(dock.event(&ctx, Event::Click { x, y }), Action::Overview);
        assert_eq!(dock.event(&ctx, Event::Click { x: x - size, y }), Action::ToggleLauncher);
    }

    #[test]
    fn windows_match_pinned_apps() {
        let app = |name: &str, id: &str| App { name: name.into(), id: id.into() };
        let explorer = app("Проводник", "Microsoft.Windows.Explorer");
        assert!(belongs(&explorer.id, &explorer.name, "C:\\Windows\\explorer.exe", "Загрузки"));
        assert!(belongs("{X}\\Steam\\steam.exe", "Steam", "C:\\Steam\\bin\\steamwebhelper.exe", "Steam"));
        let spotify = app("Spotify", "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify");
        let store = "C:\\Program Files\\WindowsApps\\SpotifyAB.SpotifyMusic_1.0_x64__zpdnekdrzrea0\\Spotify.exe";
        assert!(same_program(&spotify.id, store));
        assert!(!belongs(&spotify.id, &spotify.name, "C:\\Windows\\explorer.exe", "Spotify"));
    }

    #[test]
    fn click_cycles_windows_of_one_app() {
        assert_eq!(pick(&[], 1), None);
        assert_eq!(pick(&[1], 1), Some(1));
        assert_eq!(pick(&[1, 2, 3], 9), Some(1));
        assert_eq!(pick(&[1, 2, 3], 1), Some(3));
    }

    #[test]
    fn icon_alpha_from_mask() {
        let mut data = vec![10, 20, 30, 0, 10, 20, 30, 0];
        premultiply(&mut data, Some(&[0, 0, 0, 0, 255, 255, 255, 0]));
        assert_eq!(data, [30, 20, 10, 255, 0, 0, 0, 0]);
    }
}
