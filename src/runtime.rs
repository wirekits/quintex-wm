//! Главный цикл: окна блоков, ввод, фоновые данные, смена пресетов.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use tiny_skia::{Color, FilterQuality, Pixmap, PixmapPaint, Transform};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, POINT, RECT, WAIT_OBJECT_0};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::appbar::AppBar;
use crate::binds;
use crate::apps::{self, Apps};
use crate::block::{Action, Block, Ctx, Event, Info, Key, Notice};
use crate::blocks::widget::{self, Widget};
use crate::blocks::{bar::Bar, clock::Clock, dock::{self, Dock}, editor::Editor, island::Island, launcher::Launcher, status::Status};
use crate::backdrop::Backdrop;
use crate::draw::{Area, Canvas, Fonts, Sheets};
use crate::effects::{self, Effects};
use crate::flight::{self, Flights, Pace};
use crate::frames::{self, Frames};
use crate::motion::{self, Spring};
use crate::notices;
use crate::preset::{self, Drag, Enter, Idle, Layering, LauncherKey, Metric, Preset, WidgetKind};
use crate::sense::Sense;
use crate::sound::Sound;
use crate::setup;
use crate::taskbar::{self, Taskbar};
use crate::tray::{Command, Tray};
use crate::window::{self, Layer, Window};
use crate::winkey;

/// Сколько секунд помнят графики.
pub const HISTORY: usize = 120;
/// Сколько правок можно отменить.
const UNDO: usize = 60;

/// Сколько секунд блок появляется, оверлей появляется, что угодно исчезает и старая картинка перетекает в новую.
const ENTER: f32 = 0.42;
const OPEN: f32 = 0.24;
const VANISH: f32 = 0.16;
const MELT: f32 = 0.20;
/// Сколько после последнего движения ждём следующего кадра, а не события.
const TAIL: Duration = Duration::from_millis(40);
/// Как часто смотрим на всё, когда ничего не происходит.
const QUIET: Duration = Duration::from_millis(50);

const HOT_QUIT: i32 = 1;
const HOT_NEXT: i32 = 2;
const HOT_EDITOR: i32 = 3;
const HOT_LAUNCHER: i32 = 4;
/// Alt+Пробел из пресета, если пользователь выбрал его вместо Win.
const HOT_PRESET: i32 = 5;

fn event(name: PCWSTR) -> Option<HANDLE> {
    unsafe { CreateEventW(None, false, false, name).ok() }
}

const OPEN_SETTINGS: PCWSTR = w!("Local\\quintex-open-settings");
const LEAVE: PCWSTR = w!("Local\\quintex-quit");

fn signal(name: PCWSTR) {
    if let Some(e) = event(name) {
        unsafe {
            // Иначе Windows не даст работающей копии вывести окно вперёд.
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = SetEvent(e);
        }
    }
}

pub fn signal_settings() {
    signal(OPEN_SETTINGS);
}

pub fn signal_quit() {
    signal(LEAVE);
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Clock,
    /// Номер в `Preset::widgets`.
    Widget(usize),
    Island,
    Bar,
    Dock,
    Status,
    Launcher,
    Editor,
}

impl Kind {
    /// Скрыты, пока их не позвали, и забирают клавиатуру.
    fn overlay(self) -> bool {
        matches!(self, Kind::Launcher | Kind::Editor)
    }

    fn layer(self, preset: &Preset) -> Layer {
        match self {
            Kind::Clock => Layer::Desktop,
            Kind::Widget(i) if preset.widgets.get(i).is_some_and(|w| w.layer == Layering::Desktop) => Layer::Widget,
            Kind::Launcher => Layer::Overlay,
            Kind::Editor => Layer::App,
            _ => Layer::Panel,
        }
    }

    /// Стоит на месте панели задач Windows.
    fn at_bottom(self) -> bool {
        matches!(self, Kind::Dock | Kind::Status)
    }

    fn make(self) -> Box<dyn Block> {
        match self {
            Kind::Clock => Box::<Clock>::default(),
            Kind::Widget(i) => Box::new(Widget::new(i)),
            Kind::Island => Box::<Island>::default(),
            Kind::Bar => Box::<Bar>::default(),
            Kind::Dock => Box::<Dock>::default(),
            Kind::Status => Box::<Status>::default(),
            Kind::Launcher => Box::<Launcher>::default(),
            Kind::Editor => Box::<Editor>::default(),
        }
    }

    fn of(preset: &Preset) -> Vec<Kind> {
        let mut v = Vec::new();
        if preset.clock.is_some() {
            v.push(Kind::Clock);
        }
        v.extend((0..preset.widgets.len()).map(Kind::Widget));
        if preset.bar.is_some() {
            v.push(Kind::Bar);
        }
        if preset.dock.is_some() {
            v.push(Kind::Dock);
        }
        if preset.replaces_taskbar() && preset.bar.is_none() {
            v.push(Kind::Status);
        }
        if preset.island.is_some() {
            v.push(Kind::Island);
        }
        if preset.launcher.is_some() {
            v.push(Kind::Launcher);
        }
        v.push(Kind::Editor);
        v
    }
}

struct Slot {
    kind: Kind,
    layer: Layer,
    block: Box<dyn Block>,
    // Порядок важен: AppBar снимается раньше, чем уничтожается окно.
    /// Высота в пикселях и сама резервация.
    reserve: Option<(i32, AppBar)>,
    window: Option<(Window, Pixmap)>,
    sheets: RefCell<Sheets>,
    visible: bool,
    dirty: bool,
    /// Проявление, 0..1; ниже нуля — ещё ждёт своей очереди.
    shown: f32,
    /// Следующая картинка должна проступить сквозь нынешнюю.
    flow: bool,
    /// Прежняя картинка и сколько пути до новой пройдено.
    melt: Option<(Pixmap, f32)>,
    /// Сколько пикселей осталось до своего места.
    slip: [Spring; 2],
    /// Над каким местом экрана нарисовано стекло.
    under: Option<(i32, i32)>,
    /// Нарисованное ещё не на экране.
    fresh: bool,
    /// Доля точки, на которую картинка опущена, и её размер.
    shape: (f32, f32),
    sway: Sway,
    /// Насколько блок уехал за верхний край, 0..1, и сколько пикселей это значит.
    tuck: f32,
    reach: f32,
    /// Спрятанный остров позвали касанием края.
    called: bool,
}

/// Движение, которым виджет занят сам по себе.
#[derive(Default)]
struct Sway {
    phase: f32,
    /// 0..1: виджет замирает и трогается плавно.
    power: f32,
    beat: f32,
}

impl Slot {
    fn new(kind: Kind, layer: Layer, shown: f32) -> Self {
        Self {
            kind,
            layer,
            block: kind.make(),
            reserve: None,
            window: None,
            sheets: RefCell::default(),
            visible: !kind.overlay(),
            dirty: true,
            shown,
            flow: false,
            melt: None,
            slip: Default::default(),
            under: None,
            fresh: false,
            shape: (0.0, 1.0),
            sway: Sway::default(),
            tuck: 0.0,
            reach: 0.0,
            called: false,
        }
    }

    /// То, что сейчас видно в окне.
    fn seen(&mut self) -> Option<Pixmap> {
        let (_, pm) = self.window.as_ref()?;
        Some(match self.melt.take() {
            Some((from, t)) => window::blend(&from, pm, motion::out(t)),
            None => pm.clone(),
        })
    }
}

/// Окно, которое уже никому не принадлежит и исчезает.
struct Ghost {
    kind: Kind,
    window: Window,
    picture: Pixmap,
    shown: f32,
}

/// Как стоит окно, проявившееся на `t`: сдвиг вниз в логических пикселях, прозрачность, размер.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pose {
    dy: f32,
    alpha: f32,
    size: f32,
}

fn pose(enter: Enter, kind: Kind, t: f32, bounce: f32, picture: &Pixmap) -> Pose {
    let left = 1.0 - motion::back(t, bounce);
    let dots = picture.width() * picture.height();
    let (mut dy, mut size) = (0.0, 1.0);
    match enter {
        // Фон во весь экран сдвинуть нельзя: откроются края.
        _ if kind == Kind::Launcher && dots > 1_600_000 => {}
        Enter::Fade => {}
        // Большую картинку сжимать на каждом кадре слишком долго.
        Enter::Grow if dots < 400_000 => size = 1.0 - 0.14 * (1.0 - motion::out(t)),
        Enter::Drop => dy = -30.0 * left,
        Enter::Edge if matches!(kind, Kind::Bar | Kind::Island) => dy = -56.0 * left,
        Enter::Edge if kind.at_bottom() => dy = 56.0 * left,
        Enter::Edge | Enter::Rise | Enter::Grow => dy = 30.0 * left,
    }
    Pose { dy, alpha: motion::out(t * 1.3), size }
}

/// Картинка, сжатая к середине.
fn shrunk(pm: &Pixmap, size: f32) -> Pixmap {
    let mut out = pm.clone();
    let (x, y) = (pm.width() as f32 / 2.0, pm.height() as f32 / 2.0);
    let t = Transform::from_translate(-x, -y).post_scale(size, size).post_translate(x, y);
    out.fill(Color::TRANSPARENT);
    out.draw_pixmap(0, 0, pm.as_ref(), &PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() }, t, None);
    out
}

/// Кусок картинки размером `w`x`h`: её левый верхний угол стоит в точке `at`.
fn recut(pm: &Pixmap, at: (i32, i32), w: u32, h: u32) -> Option<Pixmap> {
    let mut out = Pixmap::new(w, h)?;
    out.draw_pixmap(at.0, at.1, pm.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    Some(out)
}

/// Какому прежнему виджету соответствует каждый новый. `edit` — правка того же пресета: виджет мог измениться.
fn pairs(old: &[preset::Widget], new: &[preset::Widget], edit: bool) -> Vec<Option<usize>> {
    let mut free = vec![true; old.len()];
    let mut out = vec![None; new.len()];
    // Сначала те, кто остался на месте, потом те, кто сменил номер, и только потом изменённые.
    for pass in 0..3 {
        for (i, w) in new.iter().enumerate().filter(|_| pass < 2 || edit) {
            if out[i].is_none() {
                let found = match pass {
                    0 => (old.get(i) == Some(w)).then_some(i),
                    1 => (0..old.len()).find(|&k| free[k] && old[k] == *w),
                    _ => (i < old.len()).then_some(i),
                };
                out[i] = found.filter(|&k| std::mem::take(&mut free[k]));
            }
        }
    }
    out
}

/// Ждёт, пока экран покажет нарисованное: кадры идут ровно с его частотой.
fn next_frame(started: Instant) {
    unsafe {
        let _ = DwmFlush();
    }
    // Без картинки на экране (удалённый вход, погасший монитор) вызов возвращается сразу.
    let spent = started.elapsed();
    if spent < Duration::from_millis(3) {
        std::thread::sleep(Duration::from_millis(4) - spent);
    }
}

/// Виджет, который держат мышью.
struct Carry {
    index: usize,
    resize: bool,
    /// Где взяли, в пикселях.
    from: POINT,
    /// Место и размер виджета в тот миг.
    at: Area,
    before: Preset,
    moved: bool,
}

/// Пресет сохранили одним файлом или открыли такой файл.
struct Parcel {
    /// Что сказать; None — передумали, и говорить не о чем.
    news: Option<Result<String, String>>,
    /// Новый пресет: на него нужно перейти.
    open: Option<PathBuf>,
    /// Файл пришёл из проводника: настройки могут быть закрыты.
    called: bool,
}

struct App {
    path: Option<PathBuf>,
    stamp: Option<SystemTime>,
    preset: Preset,
    /// Правки редактора ещё не записаны в файл.
    unsaved: bool,
    slots: Vec<Slot>,
    ghosts: Vec<Ghost>,
    info: Info,
    apps: Apps,
    shared: system::Shared,
    fonts: Fonts,
    backdrop: Option<Arc<Backdrop>>,
    scale: f32,
    screen: Area,
    hidden: bool,
    /// Чем сейчас вызывается лаунчер.
    key: LauncherKey,
    hook: Option<winkey::Hook>,
    taskbar: Taskbar,
    frames: Frames,
    flights: Flights,
    tiler: Tiler,
    overview: Overview,
    corner: corner::Watch,
    effects: Effects,
    painter: Painter,
    /// Добавка к месту панели задач, если док выше неё: (пиксели, резерв, невидимое окно-владелец).
    floor: Option<(i32, AppBar, Window)>,
    /// Куда перетащили настройки, в пикселях; None — по центру.
    editor_at: Option<(i32, i32)>,
    /// Настройки сейчас тащат: сдвиг курсора от угла окна.
    drag: Option<((i32, i32), Pace)>,
    carry: Option<Carry>,
    /// Прошлые состояния пресета для отмены.
    past: Vec<Preset>,
    /// Номер нажатия мыши и то же вместе со временем при последней правке: движение ползунка — одна правка.
    press: u32,
    edited: (u32, Instant),
    /// Появились новые окна виджетов: их нужно разложить по порядку.
    restack: bool,
    /// Виджеты подняты над рабочим столом, пока его показывает Win+D.
    raised: bool,
    /// Стоит ли окно на месте острова и когда это смотрели.
    covered: (bool, Instant),
    sense: Sense,
    sound: Sound,
    /// Картинки, выбранные в диалоге: номер виджета и файл.
    picks: (Sender<(usize, PathBuf)>, Receiver<(usize, PathBuf)>),
    /// Чем кончились сохранение и открытие пресетов файлом.
    parcels: (Sender<Parcel>, Receiver<Parcel>),
    /// Номер последнего сообщения в настройках и до какого мига оно видно.
    told: (u32, Instant),
    tray: Tray,
    quit: bool,
    /// Когда последний раз открывали оверлей.
    opened: Instant,
}

use crate::overview::Overview;
use crate::sync::Painter;
use crate::tiles::Tiler;
use crate::{corner, inbox, label, share, stage, system};

fn modified(path: &Option<PathBuf>) -> Option<SystemTime> {
    std::fs::metadata(path.as_ref()?).and_then(|m| m.modified()).ok()
}

/// Свой файл пресета правим на месте, поставляемый — в копию `my-*` в папке пользователя.
fn own_copy(path: &std::path::Path) -> PathBuf {
    match path.file_stem().and_then(|n| n.to_str()) {
        // Прошлые копии не затираем.
        Some(n) if !n.starts_with("my-") => std::iter::once(format!("my-{n}.toml"))
            .chain((2..).map(|i| format!("my-{n}-{i}.toml")))
            .map(|name| preset::user_dir().join(name))
            .find(|p| !p.exists())
            .unwrap_or_else(|| path.to_path_buf()),
        _ => path.to_path_buf(),
    }
}

/// Ошибка в файле не роняет программу: остаётся прошлый рабочий пресет.
fn read(path: &PathBuf) -> Option<Preset> {
    let source = std::fs::read_to_string(path).ok()?;
    Preset::parse(&source)
        .map_err(|e| {
            let _ = std::fs::write(preset::data_dir().join("error.txt"), format!("{}: {e}", path.display()));
        })
        .ok()
}

fn fallback() -> Preset {
    Preset { name: "Default".into(), island: Some(Default::default()), launcher: Some(Default::default()), ..Default::default() }
}

macro_rules! ctx {
    ($app:ident) => {
        Ctx {
            screen: $app.screen,
            info: &$app.info,
            palette: $app.preset.palette($app.backdrop.as_ref().map(|b| b.palette).unwrap_or_default()),
            preset: &$app.preset,
            apps: &$app.apps,
            fonts: &$app.fonts,
        }
    };
}

impl App {
    /// `edit` — правка того же пресета, а не переход на другой.
    fn apply(&mut self, preset: Preset, edit: bool) {
        self.fonts.set_family(preset.font.as_deref());
        label::font(preset.font.as_deref());
        let old_palette = ctx!(self).palette;
        let before = std::mem::replace(&mut self.preset, preset);
        let recolored = ctx!(self).palette != old_palette;
        let flows = self.flows();
        let widgets = pairs(&before.widgets, &self.preset.widgets, edit);
        // Окна остаются на месте и только меняют вид: иначе всё мигало бы на каждом движении ползунка.
        let mut old = std::mem::take(&mut self.slots);
        let mut queue = 0.0;
        for kind in Kind::of(&self.preset) {
            let layer = kind.layer(&self.preset);
            let was = if let Kind::Widget(i) = kind { widgets[i].map(Kind::Widget) } else { Some(kind) };
            let kept = old.iter().position(|s| Some(s.kind) == was).map(|i| old.remove(i));
            let mut slot = kept.unwrap_or_else(|| {
                // Новые появляются один за другим.
                queue -= if kind.overlay() { 0.0 } else { 0.12 };
                Slot::new(kind, layer, if kind.overlay() { 0.0 } else { f32::max(queue + 0.12, -1.5) })
            });
            if let (Kind::Widget(i), true) = (kind, slot.kind != kind) {
                slot.kind = kind;
                slot.block.renumber(i);
                self.restack = true;
            }
            slot.dirty = true;
            // В настройках двигаются сами переключатели.
            slot.flow = flows && (kind != Kind::Editor || recolored);
            if slot.layer != layer {
                (slot.layer, slot.window, slot.melt) = (layer, None, None);
            }
            self.slots.push(slot);
        }
        old.into_iter().for_each(|s| self.leave(s));
        self.info.file.clone_from(&self.path);
        self.sense.want(&self.preset, &self.info.allowed);
        (self.info.time, self.info.date) = system::clock(self.info.now, &self.preset);
        let key = self.preset.launcher.as_ref().map_or(LauncherKey::Off, |l| l.key);
        if key != self.key {
            self.key = key;
            self.hook = None;
            unsafe {
                let _ = UnregisterHotKey(None, HOT_PRESET);
            }
            match key {
                LauncherKey::Win => self.hook = winkey::Hook::install(),
                LauncherKey::AltSpace => unsafe {
                    let _ = RegisterHotKey(None, HOT_PRESET, MOD_ALT, VK_SPACE.0 as u32);
                },
                LauncherKey::Off => {}
            }
        }
    }

    /// Можно ли плавно менять картинку. Пока тянут ползунок, она должна успевать за мышью.
    fn flows(&self) -> bool {
        self.preset.motion.on && unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } >= 0
    }

    /// Блок больше не нужен: место освобождается сразу, а окно плавно исчезает.
    fn leave(&mut self, mut slot: Slot) {
        slot.reserve = None;
        let picture = slot.seen();
        let Some(((window, _), picture)) = slot.window.take().zip(picture).filter(|_| slot.visible) else { return };
        let kind = slot.kind;
        let covered = kind == Kind::Editor && unsafe { GetForegroundWindow() } != window.hwnd;
        let away = !kind.overlay() && self.hidden || self.taskbar.peeking() && kind.at_bottom() || unsafe { IsIconic(window.hwnd) }.as_bool();
        if !self.preset.motion.on || covered || away || slot.shown <= 0.05 {
            return;
        }
        if let Some(window) = window.detach(slot.layer) {
            self.ghosts.push(Ghost { kind, window, picture, shown: slot.shown });
        }
    }

    /// Место для окон других программ. Не на каждое движение ползунка: развёрнутые окна при этом прыгают.
    fn settle(&mut self) {
        if unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0 {
            return;
        }
        let width = (self.screen.w * self.scale) as i32;
        for i in 0..self.slots.len() {
            let ctx = ctx!(self);
            let wanted = self.slots[i].block.reserve_top(&ctx).map(|h| (h * self.scale).round() as i32);
            let slot = &mut self.slots[i];
            let Some((window, _)) = &slot.window else { continue };
            if slot.reserve.as_ref().map(|r| r.0) != wanted {
                slot.reserve = None;
                slot.reserve = wanted.map(|h| (h, AppBar::top(window.hwnd, width, h)));
            }
        }
        self.take_floor();
    }

    fn save(&mut self) {
        let Some(path) = self.path.as_ref().filter(|_| self.unsaved) else { return };
        self.unsaved = false;
        match std::fs::write(path, self.preset.to_toml()) {
            Ok(()) => self.stamp = modified(&self.path),
            Err(e) => {
                let _ = std::fs::write(preset::data_dir().join("error.txt"), format!("{}: {e}", path.display()));
            }
        }
    }

    /// Меняет панель задач Windows на наш док или возвращает её.
    fn take_floor(&mut self) {
        let on = self.preset.replaces_taskbar();
        let total = self.preset.dock.as_ref().map_or(0.0, |d| d.height() * self.scale).round() as i32;
        let extra = if on { (total - taskbar::height()).max(0) } else { 0 };
        // Без нужды не трогаем: каждая смена двигает развёрнутые окна.
        if self.floor.as_ref().map_or(0, |f| f.0) != extra {
            self.floor = None;
            if extra > 0 {
                if let Ok(owner) = Window::new(0, 0, 1, 1, Layer::Panel) {
                    let (w, h) = (self.screen.w * self.scale, self.screen.h * self.scale);
                    let bar = AppBar::bottom(owner.hwnd, w.round() as i32, h.round() as i32 - (total - extra), extra);
                    self.floor = Some((extra, bar, owner));
                }
            }
        }
        self.taskbar.replace(on);
    }

    fn switch_to(&mut self, path: PathBuf) {
        self.save();
        if let Some(p) = read(&path) {
            let _ = std::fs::write(preset::data_dir().join("active.txt"), path.to_string_lossy().as_bytes());
            self.path = Some(path);
            self.stamp = modified(&self.path);
            self.past.clear();
            self.carry = None;
            self.apply(p, false);
        }
    }

    /// Короткое сообщение внизу настроек: что вышло или почему не вышло.
    fn tell(&mut self, news: Result<String, String>) {
        let bad = news.is_err();
        let notice = Notice { text: news.unwrap_or_else(|why| why), bad, number: self.told.0.wrapping_add(1) };
        self.told = (notice.number, Instant::now() + notice.life());
        self.info.notice = Some(notice);
    }

    /// Открывает файлы, которые прислали другие копии программы.
    fn receive(&self) {
        // Два потока сразу могли бы занять одно имя для нового пресета.
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let send = self.parcels.0.clone();
        std::thread::spawn(move || {
            let _turn = TURN.lock();
            let (open, news) = inbox::open(&inbox::gather(&inbox::dir()), |file| share::import(Some(file)));
            if news.is_some() {
                let _ = send.send(Parcel { news, open, called: true });
            }
        });
    }

    fn unpack(&mut self) {
        while let Ok(parcel) = self.parcels.1.try_recv() {
            let mut news = parcel.news;
            if let Some(path) = parcel.open {
                self.switch_to(path.clone());
                if self.path.as_ref() != Some(&path) {
                    news = Some(Err("The preset was added, but it could not be opened".into()));
                }
            }
            if parcel.called {
                self.open_settings();
            }
            if let Some(news) = news {
                self.tell(news);
            }
        }
    }

    fn next_preset(&mut self) {
        let all = preset::list();
        let at = self.path.as_ref().and_then(|p| all.iter().position(|x| x == p));
        // Битые файлы пропускаем.
        let start = at.map_or(0, |i| i + 1);
        if let Some(path) = (0..all.len()).map(|k| &all[(start + k) % all.len()]).find(|p| read(p).is_some()) {
            self.switch_to(path.clone());
        }
    }

    fn toggle(&mut self, kind: Kind) {
        let Some(i) = self.slots.iter().position(|s| s.kind == kind) else { return };
        if self.slots[i].visible {
            self.hide(i);
            return;
        }
        for k in 0..self.slots.len() {
            // Настройки — обычное окно, лаунчер открывается поверх них.
            if self.slots[k].kind == Kind::Launcher {
                self.hide(k);
            }
        }
        self.measure();
        // Блок остаётся прежним: его кеш фона делает повторное открытие мгновенным.
        let slot = &mut self.slots[i];
        (slot.window, slot.melt, slot.visible, slot.dirty, slot.shown) = (None, None, true, true, 0.0);
        let ctx = ctx!(self);
        self.slots[i].block.event(&ctx, Event::Opened);
        self.place(i);
        self.render(i);
        self.show(i);
        let Some((w, _)) = &self.slots[i].window else { return };
        w.show(true);
        let hwnd = w.hwnd;
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(hwnd);
        }
        self.opened = Instant::now();
        if kind == Kind::Launcher {
            // Как у «Пуска»: панель с программами и треем появляется вместе с ним и лежит поверх, и в игре тоже.
            self.veil();
            let bottom = self.slots.iter().filter(|s| s.kind.at_bottom()).filter_map(|s| s.window.as_ref());
            bottom.for_each(|(w, _)| w.stack(HWND_TOPMOST));
        }
    }

    fn settings_window(&self) -> Option<HWND> {
        let slot = self.slots.iter().find(|s| s.kind == Kind::Editor && s.visible)?;
        slot.window.as_ref().map(|(w, _)| w.hwnd)
    }

    fn open_settings(&mut self) {
        let Some(hwnd) = self.settings_window() else { return self.toggle(Kind::Editor) };
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }

    /// Закрывает настройки, если они перед глазами, иначе открывает или выводит вперёд.
    fn toggle_settings(&mut self) {
        match self.settings_window() {
            Some(h) if unsafe { GetForegroundWindow() } == h => self.toggle(Kind::Editor),
            _ => self.open_settings(),
        }
    }

    fn obey(&mut self, command: Command) {
        match command {
            Command::Settings => self.open_settings(),
            Command::Launcher => self.toggle(Kind::Launcher),
            Command::Preset(path) => self.switch_to(path),
            Command::Quit => self.quit = true,
        }
    }

    /// Ведёт настройки за курсором. Заголовок остаётся на экране, чтобы окно можно было вернуть.
    fn drag_to(&mut self, cursor: POINT) {
        let Some(((dx, dy), _)) = self.drag else { return };
        let of = |i| unsafe { GetSystemMetrics(i) };
        let (left, top) = (of(SM_XVIRTUALSCREEN), of(SM_YVIRTUALSCREEN));
        let (right, bottom) = (left + of(SM_CXVIRTUALSCREEN), top + of(SM_CYVIRTUALSCREEN));
        let keep = (120.0 * self.scale) as i32;
        let width = self.slots.iter().find(|s| s.kind == Kind::Editor).and_then(|s| s.window.as_ref()).map_or(0, |(w, _)| w.width as i32);
        self.editor_at = Some((
            (cursor.x - dx).clamp(left + keep - width, right - keep),
            (cursor.y - dy).clamp(top, bottom - keep),
        ));
    }

    /// Правка пресета: поставляемый файл не трогаем, а заводим свою копию.
    fn store(&mut self, mut p: Preset, mut before: Option<Preset>) {
        p.clamp();
        let Some(path) = &self.path else { return };
        let target = own_copy(path);
        if target != *path {
            // Имя, которое пользователь уже вписал сам, оставляем.
            if p.name == self.preset.name {
                p.name += " (custom)";
                before.iter_mut().for_each(|b| b.name.clone_from(&p.name));
            }
            let _ = std::fs::write(preset::data_dir().join("active.txt"), target.to_string_lossy().as_bytes());
            self.path = Some(target);
        }
        if let Some(before) = before {
            let (press, at) = self.edited;
            if press != self.press || at.elapsed() > Duration::from_millis(700) {
                self.past.push(before);
                if self.past.len() > UNDO {
                    self.past.remove(0);
                }
            }
            self.edited = (self.press, Instant::now());
        }
        self.unsaved = true;
        self.apply(p, true);
    }

    fn undo(&mut self) {
        if let Some(p) = self.past.pop() {
            self.store(p, None);
        }
    }

    /// Открывает виджет в настройках.
    fn select(&mut self, widget: usize) {
        let Some(i) = self.slots.iter().position(|s| s.kind == Kind::Editor) else { return };
        let ctx = ctx!(self);
        self.slots[i].block.event(&ctx, Event::Select(widget));
        self.slots[i].dirty = true;
    }

    fn pick_up(&mut self, index: usize, resize: bool) {
        self.select(index);
        let mut from = POINT::default();
        let Some(w) = self.preset.widgets.get(index) else { return };
        if unsafe { GetCursorPos(&mut from) }.is_err() || w.locked {
            return;
        }
        let ctx = ctx!(self);
        let at = widget::frame(self.screen, w, widget::extent(&ctx, w));
        self.carry = Some(Carry { index, resize, from, at, before: self.preset.clone(), moved: false });
    }

    /// Ведёт виджет за курсором или растягивает его. С Alt — без прилипания.
    fn carry_to(&mut self, cursor: POINT) {
        let Some(c) = &mut self.carry else { return };
        let (dx, dy) = ((cursor.x - c.from.x) as f32 / self.scale, (cursor.y - c.from.y) as f32 / self.scale);
        let Some(original) = c.before.widgets.get(c.index).filter(|_| c.moved || dx.abs().max(dy.abs()) >= 3.0) else { return };
        c.moved = true;
        let (index, at, resize, mut w) = (c.index, c.at, c.resize, original.clone());
        let ctx = ctx!(self);
        if resize {
            if widget::scalable(w.kind) {
                let k = ((at.w + dx) / at.w).clamp(0.05, 20.0);
                (w.size, w.w) = ((w.size * k).round(), w.w * k);
            } else {
                (w.w, w.h) = ((w.w + dx).round(), (w.h + dy).round());
            }
            w.clamp();
            let size = widget::extent(&ctx, &w);
            (w.x, w.y) = (widget::share(at.x, size.0, self.screen.w), widget::share(at.y, size.1, self.screen.h));
        } else {
            let mut place = (at.x + dx, at.y + dy);
            if unsafe { GetKeyState(VK_MENU.0 as i32) } >= 0 {
                let others = self.preset.widgets.iter().enumerate().filter(|(i, _)| *i != index);
                let (xs, ys): (Vec<_>, Vec<_>) = others
                    .map(|(_, o)| widget::frame(self.screen, o, widget::extent(&ctx, o)))
                    .map(|a| ((a.x, a.w), (a.y, a.h)))
                    .unzip();
                place = (widget::snap(place.0, at.w, self.screen.w, &xs), widget::snap(place.1, at.h, self.screen.h, &ys));
            }
            (w.x, w.y) = (widget::share(place.0, at.w, self.screen.w), widget::share(place.1, at.h, self.screen.h));
        }
        if self.preset.widgets.get(index).is_some_and(|now| *now != w) {
            self.preset.widgets[index] = w;
            self.slots.iter_mut().filter(|s| matches!(s.kind, Kind::Editor) || s.kind == Kind::Widget(index)).for_each(|s| s.dirty = true);
        }
    }

    fn put_down(&mut self) {
        if let Some(c) = self.carry.take().filter(|c| c.moved) {
            self.store(self.preset.clone(), Some(c.before));
        }
    }

    /// Win+D прячет вместе со всеми окнами и виджеты: на это время держим их выше стола.
    fn follow_desktop(&mut self) {
        let front = unsafe { GetForegroundWindow() };
        let shown = crate::window::is_desktop(front);
        let low = || self.slots.iter().filter(|s| matches!(s.layer, Layer::Desktop | Layer::Widget)).filter_map(|s| s.window.as_ref());
        if !self.raised && shown && low().next().is_some_and(|(w, _)| w.buried()) {
            low().for_each(|(w, _)| w.stack(HWND_TOPMOST));
            self.raised = true;
        } else if self.raised && !shown && system::foreground_title().is_some_and(|t| !t.is_empty()) {
            low().for_each(|(w, _)| w.stack(HWND_NOTOPMOST));
            (self.raised, self.restack) = (false, true);
        }
    }

    /// Порядок в пресете — порядок слоёв: последний выше всех.
    fn stack(&mut self) {
        if self.raised || !std::mem::take(&mut self.restack) {
            return;
        }
        let of = |layers: [Layer; 2]| self.slots.iter().filter(move |s| layers.contains(&s.layer)).filter_map(|s| s.window.as_ref());
        for (w, _) in of([Layer::Desktop, Layer::Widget]).collect::<Vec<_>>().into_iter().rev() {
            w.stack(HWND_BOTTOM);
        }
        for s in self.slots.iter().filter(|s| matches!(s.kind, Kind::Widget(_)) && s.layer == Layer::Panel) {
            if let Some((w, _)) = &s.window {
                w.stack(HWND_TOPMOST);
            }
        }
    }

    fn drop_drag(&mut self) {
        self.put_down();
        if let Some((_, pace)) = self.drag.take() {
            stage::note(|| format!("настройки: {}", pace.told("перерисовано")));
        }
    }

    fn hide(&mut self, i: usize) {
        if self.slots[i].kind == Kind::Launcher {
            self.apps.menus.cancel();
        }
        let slot = &mut self.slots[i];
        if slot.window.is_some() {
            // Блок остаётся здесь, а окно с картинкой уходит само.
            let mut gone = Slot { window: slot.window.take(), melt: slot.melt.take(), ..Slot::new(slot.kind, slot.layer, slot.shown) };
            gone.visible = slot.visible;
            slot.sheets.take();
            self.leave(gone);
        }
        self.slots[i].visible = false;
        if self.slots[i].kind == Kind::Launcher {
            self.veil();
        }
    }

    fn vanish(&mut self) {
        let (step, m, scale) = (self.info.step, self.preset.motion, self.scale);
        self.ghosts.retain_mut(|g| {
            g.shown = if step > 0.0 { g.shown - step / VANISH } else { 0.0 };
            let p = pose(m.enter, g.kind, g.shown.max(0.0), 0.0, &g.picture);
            let shift = (0, (p.dy * scale).round() as i32);
            let done = if p.size < 0.999 {
                g.window.fill(&shrunk(&g.picture, p.size));
                g.window.commit(p.alpha, shift)
            } else {
                g.window.pose(p.alpha, shift)
            };
            g.shown > 0.0 && done.is_ok()
        });
    }

    /// Создаёт или пересоздаёт окно блока, если изменились размеры.
    fn place(&mut self, i: usize) {
        let ctx = ctx!(self);
        let b = self.slots[i].block.bounds(&ctx);
        let s = self.scale;
        let glides = self.preset.motion.on && self.preset.motion.drag != Drag::Off;
        let (x, y) = match self.editor_at {
            Some(at) if self.slots[i].kind == Kind::Editor => at,
            _ => ((b.x * s).round() as i32, (b.y * s).round() as i32),
        };
        let (w, h) = (((b.w * s).ceil() as u32).max(1), ((b.h * s).ceil() as u32).max(1));
        let slot = &mut self.slots[i];
        if slot.window.as_ref().is_some_and(|(win, _)| (win.x, win.y, win.width, win.height) == (x, y, w, h)) {
            return;
        }
        if let Some((window, _)) = slot.window.as_mut().filter(|(win, _)| (win.width, win.height) == (w, h)) {
            let from = [window.x - x, window.y - y];
            (window.x, window.y) = (x, y);
            // Настройки едут за мышью так же, как окна программ; рисовать их заново для этого не нужно.
            // А док сдвигается вслед за своими значками: они и так уже едут.
            if (slot.kind != Kind::Editor || glides) && (slot.kind != Kind::Dock || slot.flow) {
                slot.slip.iter_mut().zip(from).for_each(|(s, d)| s.at += d as f32);
            }
            slot.dirty |= slot.kind != Kind::Editor;
            return;
        }
        let Some(pm) = Pixmap::new(w, h) else { return };
        if slot.window.is_some() {
            let old = std::mem::take(&mut slot.flow).then(|| slot.seen()).flatten();
            slot.melt = None;
            let Some((window, picture)) = &mut slot.window else { return };
            let at = (window.x - x, window.y - y);
            if window.resize(x, y, w, h).is_ok() {
                *picture = pm;
                slot.melt = old.and_then(|o| recut(&o, at, w, h)).map(|o| (o, 0.0));
                slot.dirty = true;
            }
            return;
        }
        let Ok(window) = Window::new(x, y, w, h, slot.layer) else { return };
        slot.dirty = true;
        self.restack |= matches!(slot.kind, Kind::Widget(_) | Kind::Clock);
        if !slot.kind.overlay() && !self.hidden && !(self.taskbar.peeking() && slot.kind.at_bottom()) {
            window.show(true);
        }
        slot.window = Some((window, pm));
    }

    /// Блок едет за мышью. Стекло под ним в это время не меняется: рисовать его заново на каждом шаге слишком долго.
    fn rides(&self, i: usize) -> bool {
        let slot = &self.slots[i];
        match slot.kind {
            Kind::Editor => self.drag.is_some() || slot.slip.iter().any(|s| s.at != 0.0),
            Kind::Widget(n) => self.carry.as_ref().is_some_and(|c| c.index == n && !c.resize),
            _ => false,
        }
    }

    fn render(&mut self, i: usize) {
        let ctx = ctx!(self);
        let rides = self.rides(i);
        let slot = &mut self.slots[i];
        if std::mem::take(&mut slot.flow) && slot.shown > 0.0 {
            slot.melt = slot.seen().map(|old| (old, 0.0));
        }
        let Some((window, pm)) = &mut slot.window else { return };
        pm.fill(Color::TRANSPARENT);
        let (x, y) = slot.under.filter(|_| rides).unwrap_or((window.x, window.y));
        slot.under = Some((x, y));
        let place = Area::new(x as f32 / self.scale, y as f32 / self.scale, 0.0, 0.0);
        let mut canvas = Canvas::new(pm, self.scale, &self.fonts).over(self.backdrop.as_deref(), place, self.screen).styled(self.preset.style).keeping(&slot.sheets);
        slot.block.draw(&ctx, &mut canvas);
        // Перерисовали то же самое: проступать нечему.
        slot.melt.take_if(|(old, t)| *t == 0.0 && old.data() == pm.data());
        (slot.dirty, slot.fresh) = (false, true);
    }

    /// Двигает окно к его месту и показывает нарисованное. true — движение ещё не закончено.
    fn show(&mut self, i: usize) -> bool {
        let (step, m, scale) = (self.info.step, self.preset.motion, self.scale);
        let slot = &mut self.slots[i];
        let Some((window, pm)) = &mut slot.window else { return false };
        let toward = |t: f32, time: f32| if step > 0.0 { (t + step / time).min(1.0) } else { 1.0 };
        let mut busy = slot.shown < 1.0;
        slot.shown = toward(slot.shown, if slot.kind.overlay() { OPEN } else { ENTER });
        if let Some((_, t)) = &mut slot.melt {
            *t = toward(*t, MELT);
            busy = true;
            if *t >= 1.0 {
                (slot.melt, slot.fresh) = (None, true);
            }
        }
        // За мышью виджет идёт почти вплотную, а сам по себе едет мягче.
        let (time, bounce) = match slot.kind {
            Kind::Editor => (flight::DRAG, 0.0),
            _ if self.carry.is_some() => (0.11, 0.0),
            _ => (0.34, m.bounce),
        };
        for s in &mut slot.slip {
            busy |= s.follow(0.0, step, time, bounce, 0.4);
        }

        let mut p = pose(m.enter, slot.kind, slot.shown, m.bounce, pm);
        p.dy *= scale;
        let own = if let Kind::Widget(n) = slot.kind { self.preset.widgets.get(n).map(|w| (w.idle, w.pace)) } else { None };
        let (idle, pace) = own.unwrap_or((Idle::Still, 1.0));
        let sway = &mut slot.sway;
        let still = matches!(idle, Idle::Still | Idle::Spin) || self.info.editing || step <= 0.0;
        sway.power = motion::ease(sway.power, if still { 0.0 } else { 1.0 }, step, 0.25);
        let mut part = 0.0;
        if sway.power > 0.0 {
            busy |= idle != Idle::Beat;
            sway.phase += step * pace;
            match idle {
                Idle::Float => p.dy += (sway.phase * 1.4).sin() * 6.0 * scale * sway.power,
                Idle::Breathe => p.alpha *= 1.0 - 0.55 * sway.power * (0.5 - 0.5 * (sway.phase * 1.7).cos()),
                Idle::Beat => {
                    let low = self.info.sound.iter().take(6).fold(0.0f32, |a, b| a.max(*b));
                    let next = motion::ease(sway.beat, low, step, if low > sway.beat { 0.02 } else { 0.14 });
                    // В тишине ждать следующего кадра незачем.
                    busy |= std::mem::replace(&mut sway.beat, next) != next || sway.power < 1.0;
                    p.size = p.size.min(1.0 - 0.13 * sway.power * (1.0 - sway.beat));
                }
                Idle::Still | Idle::Spin => {}
            }
            if idle == Idle::Float {
                part = p.dy - p.dy.floor();
                p.dy = p.dy.floor();
            }
        }

        // Уехавший за край и не виден, и мышь не ловит.
        p.dy -= slot.tuck * slot.reach;
        p.alpha *= 1.0 - slot.tuck;
        let shift = (slot.slip[0].at.round() as i32, (p.dy + slot.slip[1].at).round() as i32);
        if slot.fresh || slot.melt.is_some() || slot.shape != (part, p.size) {
            match &slot.melt {
                _ if p.size < 0.999 => window.fill(&shrunk(pm, p.size)),
                Some((from, t)) => window.fill_between(from, pm, motion::out(*t)),
                None if part > 0.0 => window.fill_lowered(pm, part),
                None => window.fill(pm),
            }
            slot.shape = (part, p.size);
            slot.fresh = window.commit(p.alpha, shift).is_err();
        } else {
            let _ = window.pose(p.alpha, shift);
        }
        busy
    }

    /// Говорит окнам программ, откуда вылетать и куда сворачиваться.
    fn aim(&self) {
        let dock = self.slots.iter().find(|s| s.kind == Kind::Dock);
        let found = dock.and_then(|s| Some((s.block.spots(&ctx!(self))?, &s.window.as_ref()?.0)));
        let Some(((mut spots, mut fresh), w)) = found else { return self.flights.aim(Vec::new(), None, 0) };
        let on_screen = |a: &mut Area| {
            let s = self.scale;
            *a = Area::new(w.x as f32 + a.x * s, w.y as f32 + a.y * s, a.w * s, a.h * s);
        };
        spots.iter_mut().for_each(|s| on_screen(&mut s.at));
        on_screen(&mut fresh);
        self.flights.aim(spots, Some(fresh), w.hwnd.0 as isize);
    }

    /// Показывает спрятанные окна так, чтобы они появились плавно.
    fn wake(&mut self, which: impl Fn(Kind) -> bool) {
        for s in self.slots.iter_mut().filter(|s| which(s.kind)) {
            if let Some((w, _)) = &s.window {
                if self.preset.motion.on {
                    s.shown = 0.0;
                    let _ = w.pose(0.0, (0, 0));
                }
                w.show(true);
                s.dirty = true;
            }
        }
    }

    fn show_bottom(&mut self, visible: bool) {
        if visible && !self.hidden {
            return self.wake(Kind::at_bottom);
        }
        for s in self.slots.iter().filter(|s| s.kind.at_bottom()) {
            if let Some((w, _)) = &s.window {
                w.show(false);
            }
        }
    }

    /// Один кадр; `frame` — сколько секунд прошло с прошлого. true — нужен следующий.
    fn tick(&mut self, cursor: POINT, frame: f32) -> bool {
        self.info.frame = frame;
        self.info.step = if self.preset.motion.on { frame * self.preset.motion.speed } else { 0.0 };
        let level = self.sound.level();
        (self.info.volume, self.info.turns) = (level.now, level.turns);
        let mut busy = self.drag.is_some() || self.carry.is_some() || !self.ghosts.is_empty();
        if self.taskbar.failed() {
            self.peek();
        }
        // Пока видна виндовая панель, ждём, когда ей перестанут пользоваться.
        if self.taskbar.tick(cursor.y as f32 > (self.screen.h - 90.0) * self.scale) {
            self.show_bottom(true);
        }
        self.frames.follow();
        self.drag_to(cursor);
        self.carry_to(cursor);
        if self.corner.rested(self.preset.overview.corner, cursor) {
            self.overview.open();
        }
        let editor = self.slots.iter().find(|s| s.kind == Kind::Editor && s.visible);
        let awake = editor.and_then(|s| s.window.as_ref()).is_some_and(|(w, _)| !unsafe { IsIconic(w.hwnd) }.as_bool());
        self.info.editing = awake;
        self.info.undo = self.past.len();
        self.info.notice.take_if(|_| Instant::now() >= self.told.1);
        self.info.selected = editor.filter(|_| awake).and_then(|s| s.block.selected());
        if self.preset.widgets.iter().any(|w| w.kind == WidgetKind::Visualizer || w.idle == Idle::Beat) {
            if let Ok(s) = self.sense.sound.lock() {
                self.info.sound.clone_from(&s);
            }
        }
        let mut aim = false;
        let chosen = self.apps.chosen();
        for i in 0..self.slots.len() {
            if !self.slots[i].visible || (self.hidden && !self.slots[i].kind.overlay()) {
                continue;
            }
            if self.taskbar.peeking() && self.slots[i].kind.at_bottom() {
                continue;
            }
            // Свёрнутое окно живёт за краем экрана: рисовать нечего, а место ему вернёт Windows.
            if self.slots[i].window.as_ref().is_some_and(|(w, _)| unsafe { IsIconic(w.hwnd) }.as_bool()) {
                continue;
            }
            self.place(i);
            let flows = self.flows();
            let rides = self.rides(i);
            let ctx = ctx!(self);
            let slot = &mut self.slots[i];
            let Some((w, _)) = &slot.window else { continue };
            // Приехали: теперь стекло покажет обои под новым местом.
            let settled = !rides && !slot.dirty && matches!(slot.kind, Kind::Editor | Kind::Widget(_)) && slot.under.is_some_and(|u| u != (w.x, w.y));
            // Настройки могут быть закрыты чужим окном: мышь тогда не над ними.
            let corner = w.corner();
            let near = (cursor.x - corner.0) as u32 <= w.width && (cursor.y - corner.1) as u32 <= w.height;
            let covered = (slot.kind == Kind::Editor || slot.layer == Layer::Widget && near)
                && unsafe { WindowFromPoint(cursor) != w.hwnd && GetCapture() != w.hwnd };
            // Пока окно тащат, оно отстаёт от мыши, и та задевала бы строки.
            let at = if covered || slot.kind == Kind::Editor && rides { (-1e4, -1e4) } else { ((cursor.x - corner.0) as f32 / self.scale, (cursor.y - corner.1) as f32 / self.scale) };
            let changed = slot.block.update(&ctx, at);
            slot.flow |= (slot.block.melts() || settled) && flows;
            let redraws = changed || slot.dirty || settled;
            if let Some((_, pace)) = self.drag.as_mut().filter(|_| slot.kind == Kind::Editor) {
                pace.frame(redraws);
            }
            if redraws {
                aim |= slot.kind == Kind::Dock;
                if matches!(self.slots[i].kind, Kind::Widget(_)) {
                    // Содержимое могло стать шире или выше.
                    self.place(i);
                }
                self.render(i);
                busy = true;
            }
            if self.slots[i].kind == Kind::Island {
                busy |= self.tuck(i, cursor);
            }
            busy |= self.show(i) | self.slots[i].block.busy();
            // Лаунчер закрывается, когда фокус ушёл.
            if self.slots[i].kind == Kind::Launcher {
                // Windows переключает фокус не мгновенно.
                if chosen || self.opened.elapsed() > Duration::from_millis(400) && system::foreground_title().is_some() {
                    self.hide(i);
                }
            }
        }
        if aim {
            self.aim();
        }
        self.vanish();
        self.stack();
        busy
    }

    /// Уводит остров за край, пока на его месте стоит окно, и возвращает по касанию края мышью. true — ещё едет.
    fn tuck(&mut self, i: usize, cursor: POINT) -> bool {
        let ctx = ctx!(self);
        let slot = &mut self.slots[i];
        let Some((w, _)) = &slot.window else { return false };
        let (s, x, y) = (self.scale, w.x as f32, w.y as f32);
        let spot = slot.block.shy(&ctx).map(|p| Area::new(x + p.x * s, y + p.y * s, p.w * s, p.h * s));
        let mut away = false;
        if let Some(a) = spot {
            slot.reach = a.y + a.h + 8.0 * s;
            // Окна пересчитываем несколько раз в секунду: чаще незачем.
            if self.covered.1.elapsed() >= Duration::from_millis(150) {
                self.covered = (dock::window_over(a), Instant::now());
            }
            let beside = (cursor.x as f32) > a.x - 40.0 * s && (cursor.x as f32) < a.x + a.w + 40.0 * s;
            // Позванный остров остаётся, пока мышь на его месте: спускаясь к нему, она уходит от самого края.
            slot.called = beside && (cursor.y <= 1 || slot.called && (cursor.y as f32) <= slot.reach);
            away = self.covered.0 && !slot.called;
        }
        let to = if away { 1.0 } else { 0.0 };
        if slot.tuck == to {
            return false;
        }
        let next = if self.info.step > 0.0 { motion::ease(slot.tuck, to, self.info.step, 0.12) } else { to };
        slot.tuck = if (next - to).abs() < 0.004 { to } else { next };
        true
    }

    /// Раз в полсекунды: часы, нагрузка, файл пресета, полноэкранные приложения.
    fn slow_tick(&mut self, load: &mut system::Load) {
        self.info.beat += 1;
        self.info.now = system::now();
        (self.info.time, self.info.date) = system::clock(self.info.now, &self.preset);
        self.info.cpu = self.info.cpu * 0.5 + load.cpu() * 0.5;
        self.info.memory = system::memory();
        self.info.ram = (self.info.memory.0 / self.info.memory.1.max(1.0)) as f32;
        self.info.uptime = system::uptime();
        self.follow_desktop();
        if self.info.beat % 20 == 1 {
            self.info.disks = system::disks();
        }
        if let Ok(r) = self.sense.readings.lock() {
            let i = &mut self.info;
            (i.gpu, i.gpu_heat, i.traffic) = (r.gpu, r.heat, r.traffic);
            i.weather.clone_from(&r.weather);
            i.outputs.clone_from(&r.outputs);
        }
        while let Ok((i, path)) = self.picks.1.try_recv() {
            let mut p = self.preset.clone();
            if let Some(w) = p.widgets.get_mut(i).filter(|w| w.kind == WidgetKind::Picture) {
                w.text = path.to_string_lossy().into_owned();
                self.press += 1;
                self.store(p, Some(self.preset.clone()));
            }
        }
        let fresh = self.shared.backdrop.lock().ok().and_then(|b| b.clone());
        if fresh.as_ref().map(|b| b.id) != self.backdrop.as_ref().map(|b| b.id) {
            self.backdrop = fresh;
            // У закрытого лаунчера картинка на весь экран осталась от старого снимка: держать её незачем.
            self.slots.iter_mut().filter(|s| !s.visible).for_each(|s| s.block.rest());
            let flows = self.flows();
            self.slots.iter_mut().for_each(|s| (s.dirty, s.flow) = (true, flows));
        }
        if let Ok(m) = self.shared.media.lock() {
            self.info.media = m.clone();
        }
        if let Some(t) = system::foreground_title() {
            self.info.window_title = t;
        }
        if let Some(l) = system::language() {
            self.info.language = l;
        }
        self.info.battery = system::battery();
        self.info.autostart = setup::autostart();
        if let Ok(n) = self.shared.network.lock() {
            self.info.network = *n;
        }
        if self.info.beat % 2 == 0 {
            for m in Metric::ALL {
                let now = self.info.metric(m, "").map_or(0.0, |(v, _)| v);
                let line = &mut self.info.history[m as usize];
                if line.len() >= HISTORY {
                    line.remove(0);
                }
                line.push(now);
            }
        }
        self.settle();
        self.taskbar.enforce();
        self.flights.set(self.preset.motion, self.hidden);
        if self.flights.running() || self.preset.windows.fade > 0.0 {
            // После сбоя кто-то должен показать окна, застигнутые на полпути, и вернуть непрозрачность остальным.
            self.taskbar.guarded();
        }
        self.aim();
        let palette = ctx!(self).palette;
        self.frames.refresh(self.preset.windows, palette.accent);
        self.effects.set(self.preset.windows, self.preset.motion, palette, self.hidden);
        self.tiler.set(&self.preset.tiling, &self.apps, self.preset.motion, palette.accent, self.scale, self.hidden, &self.flights);
        let dock = self.slots.iter().find(|s| s.kind == Kind::Dock).and_then(|s| s.window.as_ref()).map_or(0, |(w, _)| w.hwnd.0 as isize);
        self.overview.set(self.preset.overview, self.preset.motion, palette, dock, self.hidden);
        if self.overview.running() {
            self.taskbar.guarded();
        }
        self.info.notices.set(self.preset.island.as_ref().is_some_and(|i| i.notices), self.hidden);
        // Обои снимаются не сразу после запуска: запасной палитрой чужие программы не красим.
        if self.backdrop.is_some() || self.info.beat > 20 {
            self.painter.set(self.preset.sync, palette);
        }
        self.save();
        if let Ok(mut list) = self.shared.apps.lock() {
            if let Some(list) = list.take() {
                self.apps.list = list;
                self.slots.iter_mut().for_each(|s| s.dirty = true);
            }
        }
        let now = modified(&self.path);
        if now != self.stamp {
            self.stamp = now;
            if let Some(p) = self.path.as_ref().and_then(read).filter(|p| *p != self.preset) {
                self.apply(p, true);
            }
        }
        self.measure();
        self.veil();
    }

    /// Разрешение сменилось: всё расставляется заново под новый экран.
    fn measure(&mut self) {
        let now = screen_size(self.scale);
        if now == self.screen {
            return;
        }
        (self.screen, self.editor_at, self.restack) = (now, None, true);
        self.slots.iter_mut().for_each(|s| (s.dirty, s.reserve) = (true, None));
    }

    /// Полноэкранной программе уступаем всё. Пока открыт лаунчер, панели при нём, как у Windows.
    fn veil(&mut self) {
        let called = self.slots.iter().any(|s| s.kind == Kind::Launcher && s.visible);
        let full = !called && system::fullscreen_active();
        if full == self.hidden {
            return;
        }
        self.hidden = full;
        let peeking = self.taskbar.peeking();
        let ours = move |k: Kind| !k.overlay() && !(peeking && k.at_bottom());
        if full {
            // Полноэкранной программе уступаем сразу.
            self.ghosts.retain(|g| g.kind.overlay());
            self.slots.iter().filter(|s| ours(s.kind)).filter_map(|s| s.window.as_ref()).for_each(|(w, _)| w.show(false));
        } else {
            self.wake(ours);
        }
    }

    fn act(&mut self, i: usize, action: Action) {
        match action {
            Action::None => {}
            Action::Launch(id) => {
                if self.slots[i].kind.overlay() {
                    self.hide(i);
                }
                self.apps.launch(&id);
            }
            Action::Menu(id) => {
                if let Some((w, _)) = &self.slots[i].window {
                    self.apps.menus.show(&id, w.hwnd);
                }
            }
            Action::Media(k) => system::press(k),
            Action::FocusWindow(h) => unsafe {
                let hwnd = HWND(h as *mut _);
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                    let _ = SetForegroundWindow(hwnd);
                } else if GetForegroundWindow() == hwnd {
                    let _ = ShowWindow(hwnd, SW_MINIMIZE);
                } else {
                    let _ = SetForegroundWindow(hwnd);
                }
            },
            Action::ToggleLauncher => self.toggle(Kind::Launcher),
            Action::ShowTray => {
                let Some((w, _)) = &self.slots[i].window else { return };
                let mut cursor = POINT::default();
                let _ = unsafe { GetCursorPos(&mut cursor) };
                let bar = RECT { left: w.x, top: w.y, right: w.x + w.width as i32, bottom: w.y + w.height as i32 };
                let inside = (bar.left..bar.right).contains(&cursor.x) && (bar.top..bar.bottom).contains(&cursor.y);
                self.taskbar.tray(if inside { cursor.x } else { bar.left }, bar);
            }
            Action::SwitchLanguage => system::switch_language(),
            Action::QuickSettings => system::quick_settings(),
            Action::Notifications => system::notifications(),
            Action::Volume(up) => system::volume(up),
            Action::SetVolume(to) => self.sound.set(to),
            Action::AddVolume(by) => self.sound.add(by),
            Action::Mute => self.sound.mute(),
            Action::ToggleEditor => self.toggle_settings(),
            Action::SavePreset(p) => {
                let before = self.preset.clone();
                self.store(*p, Some(before));
            }
            Action::Undo => self.undo(),
            Action::Fork => {
                let mut p = self.preset.clone();
                p.name += " copy";
                let path = (1..).map(|i| preset::user_dir().join(format!("my-copy-{i}.toml"))).find(|p| !p.exists());
                if let Some(path) = path.filter(|f| std::fs::write(f, p.to_toml()).is_ok()) {
                    self.save();
                    self.switch_to(path);
                }
            }
            Action::Carry(index, resize) => self.pick_up(index, resize),
            Action::Open(target) => match self.apps.by_name(target.trim()).map(|a| a.id.clone()) {
                Some(id) => self.apps.launch(&id),
                None => system::open(&target),
            },
            Action::Replay => {
                for s in self.slots.iter_mut().filter(|s| s.visible && !s.kind.overlay()) {
                    s.shown = 0.0;
                }
            }
            Action::Lock => system::lock(),
            Action::Browse(widget) => {
                let send = self.picks.0.clone();
                std::thread::spawn(move || {
                    if let Some(path) = system::pick_picture() {
                        let _ = send.send((widget, path));
                    }
                });
            }
            Action::Overview => self.overview.open(),
            Action::Export => {
                let (preset, send) = (self.preset.clone(), self.parcels.0.clone());
                std::thread::spawn(move || {
                    let news = share::export(preset).map(|file| file.map(|_| "Saved".to_string())).transpose();
                    let _ = send.send(Parcel { news, open: None, called: false });
                });
            }
            Action::Import => {
                let send = self.parcels.0.clone();
                std::thread::spawn(move || {
                    let added = share::import(None);
                    let open = added.as_ref().ok().cloned().flatten();
                    let news = added.map(|preset| preset.map(|_| "Preset added".to_string())).transpose();
                    let _ = send.send(Parcel { news, open, called: false });
                });
            }
            Action::Allow(command) => {
                if !permit(&mut self.info.allowed, command) {
                    return self.tell(Err("Only a command on a single line can run".into()));
                }
                let _ = std::fs::write(allowed_file(), self.info.allowed.join("\n"));
                self.sense.want(&self.preset, &self.info.allowed);
            }
            Action::OpenPreset(path) => self.switch_to(path),
            Action::NextPreset => self.next_preset(),
            Action::Close => self.hide(i),
            Action::Minimize => {
                if let Some((w, _)) = &self.slots[i].window {
                    unsafe {
                        let _ = ShowWindow(w.hwnd, SW_MINIMIZE);
                    }
                }
            }
            Action::Grab => {
                let mut cursor = POINT::default();
                if let Some((w, _)) = self.slots[i].window.as_ref().filter(|_| unsafe { GetCursorPos(&mut cursor) }.is_ok()) {
                    self.drag = Some(((cursor.x - w.x, cursor.y - w.y), Pace::new()));
                }
            }
            Action::ToggleAutostart => {
                setup::set_autostart(!self.info.autostart);
                self.info.autostart = setup::autostart();
            }
            Action::OpenPresetsFolder => setup::open_presets(),
            a @ (Action::Sleep | Action::Restart | Action::Shutdown) => {
                self.hide(i);
                system::power(&a);
            }
            Action::Quit => self.quit = true,
        }
    }

    fn close(&mut self, hwnd: HWND) {
        if let Some(i) = self.slots.iter().position(|s| s.kind.overlay() && s.window.as_ref().is_some_and(|(w, _)| w.hwnd == hwnd)) {
            self.hide(i);
        }
    }

    /// Панель Windows целиком, на время.
    fn peek(&mut self) {
        self.taskbar.peek();
        self.show_bottom(false);
    }

    fn right_click(&mut self, hwnd: HWND, x: f32, y: f32) {
        // Правая кнопка на стрелке трея: вся панель Windows, вместе с закреплёнными значками.
        if let Some(slot) = self.slots.iter_mut().find(|s| s.window.as_ref().is_some_and(|(w, _)| w.hwnd == hwnd)) {
            let ctx = ctx!(self);
            if matches!(slot.kind, Kind::Status | Kind::Bar) && matches!(slot.block.event(&ctx, Event::Click { x, y }), Action::ShowTray) {
                return self.peek();
            }
        }
        let on = self.slots.iter().find(|s| s.window.as_ref().is_some_and(|(w, _)| w.hwnd == hwnd)).map(|s| s.kind);
        match on {
            // Меню Windows, как в «Пуске».
            Some(Kind::Launcher) => self.send(hwnd, Event::Right { x, y }),
            Some(Kind::Widget(i)) => {
                self.open_settings();
                self.select(i);
            }
            _ => {}
        }
    }

    fn send(&mut self, hwnd: HWND, event: Event) {
        let Some(i) = self.slots.iter().position(|s| s.window.as_ref().is_some_and(|(w, _)| w.hwnd == hwnd)) else { return };
        let ctx = ctx!(self);
        let action = self.slots[i].block.event(&ctx, event);
        self.slots[i].dirty = true;
        self.act(i, action);
    }
}

/// Команды, которые пользователь разрешил запускать, по одной на строку.
fn allowed_file() -> PathBuf {
    preset::data_dir().join("allowed.txt")
}

/// Разрешает команду или забирает разрешение. false — такую разрешить нельзя: в `allowed.txt` каждая строка — отдельная
/// команда, а в поле настроек видна только первая. Чужой пресет мог бы спрятать за ней вторую.
fn permit(allowed: &mut Vec<String>, command: String) -> bool {
    if command.chars().any(char::is_control) {
        return false;
    }
    let before = allowed.len();
    allowed.retain(|c| *c != command);
    if allowed.len() == before {
        allowed.push(command);
    }
    true
}

fn key_of(vk: u16) -> Option<Key> {
    let held = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    // AltGr приходит как Ctrl+Alt, а набирают им обычные буквы.
    let ctrl = held(VK_CONTROL) && !held(VK_MENU);
    Some(match VIRTUAL_KEY(vk) {
        VK_Z if ctrl => Key::Undo,
        VK_V if ctrl => Key::Paste,
        VK_A if ctrl => Key::All,
        VK_C if ctrl => Key::Copy,
        VK_X if ctrl => Key::Cut,
        VK_DELETE => Key::Delete,
        VK_ESCAPE => Key::Escape,
        VK_RETURN => Key::Enter,
        VK_UP => Key::Up,
        VK_DOWN => Key::Down,
        VK_LEFT => Key::Left,
        VK_RIGHT => Key::Right,
        VK_PRIOR => Key::PageUp,
        VK_NEXT => Key::PageDown,
        VK_TAB => Key::Tab,
        VK_BACK => Key::Backspace { ctrl },
        _ => return None,
    })
}

/// Имена пользователя и компьютера.
pub fn owner() -> (String, String) {
    let of = |name| std::env::var(name).unwrap_or_default();
    (of("USERNAME"), of("COMPUTERNAME"))
}

/// Главный экран в точках интерфейса. Игры меняют разрешение на ходу.
fn screen_size(scale: f32) -> Area {
    unsafe { Area::new(0.0, 0.0, GetSystemMetrics(SM_CXSCREEN) as f32 / scale, GetSystemMetrics(SM_CYSCREEN) as f32 / scale) }
}

/// `greet` — показать настройки сразу после запуска.
pub fn run(greet: bool) {
    let scale = unsafe { GetDpiForSystem() } as f32 / 96.0;
    let screen = screen_size(scale);
    frames::recover();
    stage::recover();
    effects::recover();
    let shared = system::Shared::default();
    system::spawn_watchers(shared.clone());
    let mut app = App {
        path: None,
        stamp: None,
        preset: Preset::default(),
        unsaved: false,
        slots: Vec::new(),
        ghosts: Vec::new(),
        info: Info::default(),
        apps: Apps::default(),
        shared,
        fonts: Fonts::load().expect("Windows fonts not found"),
        backdrop: None,
        scale,
        screen,
        hidden: false,
        key: LauncherKey::Off,
        hook: None,
        taskbar: Taskbar::default(),
        frames: Frames::default(),
        flights: Flights::default(),
        tiler: Tiler::default(),
        overview: Overview::default(),
        corner: corner::Watch::default(),
        effects: Effects::default(),
        painter: Painter::default(),
        parcels: std::sync::mpsc::channel(),
        told: (0, Instant::now()),
        floor: None,
        editor_at: None,
        drag: None,
        carry: None,
        past: Vec::new(),
        press: 0,
        edited: (0, Instant::now()),
        restack: false,
        raised: false,
        covered: (false, Instant::now()),
        sense: Sense::spawn(),
        sound: Sound::spawn(),
        picks: std::sync::mpsc::channel(),
        tray: Tray::new(),
        quit: false,
        opened: Instant::now(),
    };
    app.apps.load_usage();
    app.info.scale = scale;
    app.info.now = system::now();
    (app.info.user, app.info.computer) = owner();
    let allowed = std::fs::read_to_string(allowed_file()).unwrap_or_default();
    app.info.allowed = allowed.lines().filter(|l| !l.is_empty()).map(String::from).collect();

    let saved = std::fs::read_to_string(preset::data_dir().join("active.txt")).ok().map(PathBuf::from);
    match saved.into_iter().chain(preset::list()).find(|p| read(p).is_some()) {
        Some(path) => app.switch_to(path),
        None => app.apply(fallback(), false),
    }

    let user = binds::load();
    let (settings, leave) = (event(OPEN_SETTINGS), event(LEAVE));
    let signalled = |e: Option<HANDLE>| e.is_some_and(|e| unsafe { WaitForSingleObject(e, 0) } == WAIT_OBJECT_0);
    // Просьба, на которую некому было ответить, не должна закрыть нас сразу после запуска.
    signalled(leave);
    unsafe {
        let all = [(HOT_QUIT, user.quit), (HOT_NEXT, user.next_preset), (HOT_EDITOR, user.settings), (HOT_LAUNCHER, user.launcher)];
        for (id, combo) in all {
            if let Some((mods, vk)) = combo.as_deref().and_then(binds::parse) {
                let _ = RegisterHotKey(None, id, mods, vk);
            }
        }
    }

    let mut load = system::Load::default();
    load.cpu();
    let mut slow: Option<Instant> = None;
    if greet {
        app.open_settings();
    }
    // Событие уже есть, поэтому письмо не потеряется: оставленное раньше заберём сейчас, а о следующем нам скажут.
    app.receive();
    // Последний кадр, последнее движение и где тогда была мышь.
    let (mut last, mut moved, mut seen) = (Instant::now(), Instant::now(), POINT::default());
    while !app.quit {
        let touched = app.listen();
        app.tiler.turn(&app.flights);
        if slow.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
            slow = Some(Instant::now());
            app.slow_tick(&mut load);
        }
        let mut cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }
        let now = Instant::now();
        let running = now - moved < TAIL;
        if touched || running || cursor != seen || now - last >= QUIET {
            // После простоя прошедшее время ни о чём не говорит: начинаем с обычного кадра.
            let frame = if running { (now - last).as_secs_f32().clamp(0.001, 0.05) } else { 0.012 };
            (last, seen) = (now, cursor);
            if app.tick(cursor, frame) {
                moved = Instant::now();
            }
            while let Ok(command) = app.tray.commands.try_recv() {
                app.obey(command);
            }
            app.unpack();
            if signalled(settings) {
                app.open_settings();
                app.receive();
            }
            app.quit |= signalled(leave);
        }
        if moved.elapsed() < TAIL {
            next_frame(last);
        } else {
            unsafe {
                MsgWaitForMultipleObjectsEx(None, 15, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }
    app.save();
    app.farewell();
}

impl App {
    /// Разбирает накопившиеся сообщения. true — они были.
    fn listen(&mut self) -> bool {
        let mut msg = MSG::default();
        let mut drag: Option<MSG> = None;
        let mut any = false;
        system::awake();
        // Сообщения могут прибывать быстрее, чем мы их разбираем, а кадр ждать не должен.
        for _ in 0..200 {
            if !unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                break;
            }
            any = true;
            // Из движений с нажатой кнопкой за кадр нужно только последнее.
            if msg.message == WM_MOUSEMOVE && msg.wParam.0 & 1 != 0 {
                drag = Some(msg);
                continue;
            }
            drag.take().into_iter().for_each(|m| self.handle(&m));
            self.handle(&msg);
        }
        drag.into_iter().for_each(|m| self.handle(&m));
        any
    }

    fn handle(&mut self, msg: &MSG) {
        let x = (msg.lParam.0 & 0xffff) as i16 as f32 / self.scale;
        let y = ((msg.lParam.0 >> 16) & 0xffff) as i16 as f32 / self.scale;
        match msg.message {
            WM_QUIT => self.quit = true,
            WM_HOTKEY => match msg.wParam.0 as i32 {
                HOT_QUIT => self.quit = true,
                HOT_NEXT => self.next_preset(),
                HOT_EDITOR => self.toggle_settings(),
                _ => self.toggle(Kind::Launcher),
            },
            winkey::MESSAGE => self.toggle(Kind::Launcher),
            window::CLOSED => self.close(msg.hwnd),
            WM_LBUTTONDOWN => {
                self.press += 1;
                self.taskbar.pressed();
                // Ползунок тянется и за пределами окна.
                unsafe {
                    SetCapture(msg.hwnd);
                }
                self.send(msg.hwnd, Event::Press { x, y });
            }
            // Само окно ведёт `drag_to`: содержимому об этом знать незачем.
            WM_MOUSEMOVE if msg.wParam.0 & 1 != 0 && self.drag.is_some() => {}
            WM_MOUSEMOVE if msg.wParam.0 & 1 != 0 => self.send(msg.hwnd, Event::Drag { x, y }),
            WM_MOUSEMOVE if self.drag.is_some() || self.carry.is_some() => self.drop_drag(),
            WM_LBUTTONUP => {
                self.drop_drag();
                unsafe {
                    let _ = ReleaseCapture();
                }
                self.send(msg.hwnd, Event::Click { x, y });
            }
            WM_RBUTTONUP => self.right_click(msg.hwnd, x, y),
            WM_MOUSEWHEEL => {
                let delta = ((msg.wParam.0 >> 16) & 0xffff) as i16 as f32 / 120.0;
                self.send(msg.hwnd, Event::Wheel { delta });
            }
            WM_KEYDOWN => {
                // TranslateMessage даст WM_CHAR для печатных символов.
                unsafe {
                    let _ = TranslateMessage(msg);
                }
                if let Some(k) = key_of(msg.wParam.0 as u16) {
                    self.send(msg.hwnd, Event::Key(k));
                }
            }
            WM_CHAR => {
                if let Some(c) = char::from_u32(msg.wParam.0 as u32).filter(|c| !c.is_control()) {
                    self.send(msg.hwnd, Event::Char(c));
                }
            }
            _ => unsafe {
                DispatchMessageW(msg);
            },
        }
    }

    /// Всё плавно исчезает перед выходом.
    fn farewell(&mut self) {
        self.tiler.leave(&self.flights);
        std::mem::take(&mut self.slots).into_iter().for_each(|s| self.leave(s));
        let started = Instant::now();
        let mut last = started;
        while !self.ghosts.is_empty() && started.elapsed() < Duration::from_millis(400) {
            next_frame(last);
            self.info.step = last.elapsed().as_secs_f32() * self.preset.motion.speed;
            last = Instant::now();
            self.vanish();
        }
    }
}

/// Нарисовать блок (или все: "all") на настоящем фоне в PNG, без окон — для проверки вида.
pub fn snapshot(preset_file: &str, block: &str, out: &str, typed: &str) -> Result<(), String> {
    let source = std::fs::read_to_string(preset_file).map_err(|e| e.to_string())?;
    let preset = Preset::parse(&source).map_err(|e| e.to_string())?;
    let all = Kind::of(&preset);
    // "editor=Saved" и "editor!Not a preset" — с сообщением внизу: вышло и не вышло.
    let (block, notice) = block.find(['=', '!']).map_or((block, None), |i| {
        (&block[..i], Some(Notice { text: block[i + 1..].into(), bad: block[i..].starts_with('!'), number: 1 }))
    });
    // "notice" — остров с выдуманными уведомлениями; цифры в последнем аргументе — какие из них и в каком порядке.
    let noted = block.split('+').next() == Some("notice");
    let typed = if noted && typed.is_empty() { "0" } else { typed };
    // "editor@3.1" — настройки третьего виджета, вторая страница.
    let (block, page) = block.split_once('@').map_or((block, None), |(b, at)| {
        let (widget, page) = at.split_once('.').unwrap_or((at, "0"));
        (b, widget.parse::<usize>().ok().zip(page.parse::<usize>().ok()))
    });
    // "volume" — остров, когда меняют громкость; вместо набранного текста — over (мышь на ползунке), muted, open (остров раскрыт).
    // "dock+5" — пятый кадр после того, как на блок навели мышь (для оверлеев — после открытия).
    let (block, film) = block.split_once('+').map_or((block, None), |(b, n)| (b, n.parse::<usize>().ok()));
    let kinds: Vec<Kind> = match block {
        "all" => all.iter().copied().filter(|k| !k.overlay()).collect(),
        // То же с рамками, как при открытых настройках.
        "editing" | "widgets" => (0..preset.widgets.len()).map(Kind::Widget).collect(),
        "clock" => vec![Kind::Clock],
        "island" | "volume" | "notice" => vec![Kind::Island],
        "bar" => vec![Kind::Bar],
        "dock" => vec![Kind::Dock],
        "status" => vec![Kind::Status],
        "launcher" => vec![Kind::Launcher],
        "editor" => vec![Kind::Editor],
        _ => return Err("block: all|widgets|editing|clock|island|volume|notice|bar|dock|status|launcher|editor".into()),
    };
    if kinds.iter().any(|k| !all.contains(k)) {
        return Err("this preset has no such block".into());
    }
    let mut apps = Apps::default();
    apps.list = apps::enumerate().map_err(|e| e.to_string())?;
    apps.load_usage();
    let now = system::now();
    let (time, date) = system::clock(now, &preset);
    let (user, computer) = owner();
    let wave = |k: usize, low: f32, high: f32| -> Vec<f32> {
        (0..HISTORY).map(|i| low + (high - low) * (0.5 + 0.3 * (i as f32 * 0.21 + k as f32).sin() + 0.2 * (i as f32 * 0.57).cos())).collect()
    };
    let day = |i: u32| crate::sense::Day { weekday: (now.weekday + i) % 7, code: [0, 2, 61, 73, 3, 95][i as usize % 6], low: -4.0 + i as f32, high: 1.0 + i as f32 };
    let sample = crate::sense::Weather { place: "Sample City".into(), now: -2.0, feels: -6.0, code: 73, daylight: true, days: (0..6).map(day).collect() };
    let cities = preset.widgets.iter().filter(|w| w.kind == WidgetKind::Weather).map(|w| (w.text.clone(), sample.clone()));
    let (frame, step) = if film.is_some() { (1.0 / 75.0, 1.0 / 75.0) } else { (0.0, 0.0) };
    let info = Info {
        time,
        date,
        now,
        frame,
        step,
        scale: 1.0,
        beat: 1,
        user,
        computer,
        memory: system::memory(),
        uptime: system::uptime(),
        disks: system::disks(),
        gpu: Some(0.44),
        gpu_heat: Some(51.0),
        traffic: (2_400_000.0, 310_000.0),
        history: std::array::from_fn(|k| if k >= Metric::Download as usize { wave(k, 1e5, 4e6) } else { wave(k, 0.1, 0.8) }),
        weather: cities.collect(),
        sound: (0..crate::sense::BANDS).map(|i| (0.75 - i as f32 * 0.007) * (0.55 + 0.45 * (i as f32 * 0.9).sin().abs())).collect(),
        editing: block == "editing",
        selected: (block == "editing").then_some(0),
        cpu: 0.37,
        ram: 0.62,
        media: Some(system::now_playing().filter(|_| !noted).unwrap_or(crate::block::Media {
            title: "Wish You Were Mine".into(),
            artist: "Artist".into(),
            playing: true,
            art: None,
        })),
        window_title: "File Explorer".into(),
        language: "RU".into(),
        volume: Some((60, false)),
        network: crate::block::Network::Wired,
        battery: None,
        autostart: true,
        notice,
        ..Info::default()
    };
    // Та же картина мгновением позже: громкость сменили.
    let turned = Info { volume: Some((84, typed.contains("muted"))), turns: 1, ..info.clone() };
    let backdrop = Backdrop::grab().ok_or("no backdrop")?;
    let screen = Area::new(0.0, 0.0, 1920.0, 1080.0);
    let fonts = Fonts::load()?;
    fonts.set_family(preset.font.as_deref());
    let ctx = Ctx { screen, info: &info, palette: preset.palette(backdrop.palette), preset: &preset, apps: &apps, fonts: &fonts };
    let after = Ctx { info: if block == "volume" { &turned } else { &info }, ..ctx };

    let mut sheet = Pixmap::new(1920, 1080).ok_or("empty canvas")?;
    let grow = tiny_skia::Transform::from_scale(1920.0 / backdrop.soft.width() as f32, 1080.0 / backdrop.soft.height() as f32);
    let smooth = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
    sheet.draw_pixmap(0, 0, backdrop.soft.as_ref(), &smooth, grow, None);
    for kind in kinds {
        let mut b = kind.make();
        if kind.overlay() {
            b.event(&ctx, Event::Opened);
        }
        if let Some((widget, page)) = page {
            b.event(&ctx, Event::Select(widget));
            b.event(&ctx, Event::Click { x: 500.0 + page as f32 * 88.0, y: 28.0 });
        }
        // В режиме кадров печатаем по уже устоявшейся картинке: видно, как она меняется.
        let later = film.is_some() && !typed.is_empty();
        let write = |b: &mut Box<dyn Block>| {
            typed.chars().filter(|_| noted).filter_map(notices::sample).for_each(|(n, source)| info.notices.push(n, source));
            for c in typed.chars().filter(|_| kind.overlay()) {
                // Символ 1 — то, что присылает Ctrl+A.
                b.event(&ctx, if c == '\u{1}' { Event::Key(Key::All) } else { Event::Char(c) });
            }
        };
        if !later {
            write(&mut b);
        }
        let area = b.bounds(&ctx);
        // Поодиночке остров снимаем раскрытым, вместе — как в покое.
        let (away, inside) = ((-1e4, -1e4), (area.w / 2.0, if kind == Kind::Island { 10.0 } else { area.h * 0.6 }));
        let volume = block == "volume";
        let (start, cursor) = match block {
            "volume" if typed.contains("open") => (inside, inside),
            "volume" if typed.contains("over") => (away, inside),
            "volume" | "notice" | "all" | "widgets" | "editing" => (away, away),
            _ => (away, inside),
        };
        // Что блок видит в кадре `k`, если первые `calm` ничего не происходит. На ползунок мышь приходит, когда он уже появился.
        let look = |k: usize, calm: usize| match k {
            _ if k < calm => (&ctx, start),
            _ if k == calm && volume => (&after, start),
            _ => (&after, cursor),
        };
        let mut spent = Duration::ZERO;
        let mut redraws = 0;
        if let Some(film) = film {
            let mut pm = Pixmap::new((area.w.ceil() as u32).max(1), (area.h.ceil() as u32).max(1)).ok_or("empty block")?;
            let sheets = RefCell::default();
            let calm = if kind.overlay() && !later { 0 } else { 60 };
            for k in 0..calm + film {
                if later && k == calm {
                    write(&mut b);
                }
                let started = Instant::now();
                let (ctx, cursor) = look(k, calm);
                let changed = b.update(ctx, cursor);
                pm.fill(Color::TRANSPARENT);
                b.draw(ctx, &mut Canvas::new(&mut pm, 1.0, &fonts).over(Some(&backdrop), area, screen).styled(preset.style).keeping(&sheets));
                let spent = started.elapsed();
                std::thread::sleep(Duration::from_millis(13).saturating_sub(spent));
                if k >= calm {
                    println!("{kind:?} {}: {:.1?}{}", k - calm + 1, spent, if changed { "" } else { ", still" });
                }
            }
            sheet.draw_pixmap(area.x as i32, area.y as i32, pm.as_ref(), &Default::default(), Default::default(), None);
            continue;
        }
        for k in 0..90 {
            let started = Instant::now();
            let (ctx, cursor) = look(k, volume as usize);
            redraws += b.update(ctx, cursor) as u32;
            spent += started.elapsed();
            // Картинки загружаются в фоне.
            if matches!(kind, Kind::Widget(_)) && k % 10 == 0 || kind == Kind::Launcher {
                std::thread::sleep(Duration::from_millis(12));
            }
        }
        let ctx = &after;
        let mut pm = Pixmap::new((area.w.ceil() as u32).max(1), (area.h.ceil() as u32).max(1)).ok_or("empty block")?;
        let started = Instant::now();
        b.draw(ctx, &mut Canvas::new(&mut pm, 1.0, &fonts).over(Some(&backdrop), area, screen).styled(preset.style));
        let first = started.elapsed();
        let sheets = RefCell::default();
        let mut started = Instant::now();
        // Со второго раза подложки берутся готовыми: замеряем последний кадр.
        for _ in 0..3 {
            started = Instant::now();
            pm.fill(Color::TRANSPARENT);
            b.draw(ctx, &mut Canvas::new(&mut pm, 1.0, &fonts).over(Some(&backdrop), area, screen).styled(preset.style).keeping(&sheets));
        }
        let repeat = started.elapsed();
        // Так стоил бы кадр, если бы стекло рисовалось заново на каждом шаге перетаскивания.
        let mut ride = Instant::now();
        for k in 0..6 {
            // Первый кадр на новом месте только запоминается.
            if k == 1 {
                ride = Instant::now();
            }
            let at = Area { x: area.x + k as f32 * 7.0, ..area };
            pm.fill(Color::TRANSPARENT);
            b.draw(ctx, &mut Canvas::new(&mut pm, 1.0, &fonts).over(Some(&backdrop), at, screen).styled(preset.style).keeping(&sheets));
        }
        let ride = ride.elapsed() / 5;
        pm.fill(Color::TRANSPARENT);
        b.draw(ctx, &mut Canvas::new(&mut pm, 1.0, &fonts).over(Some(&backdrop), area, screen).styled(preset.style).keeping(&sheets));
        println!("{kind:?}: update {:.1?} ({redraws}/90 redraws), draw first {first:.1?}, repeat {:.1?}, glass at a new place {ride:.1?}", spent / 90, repeat);
        sheet.draw_pixmap(area.x as i32, area.y as i32, pm.as_ref(), &Default::default(), Default::default(), None);
    }
    sheet.save_png(out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn widgets(all: &[&str]) -> Vec<preset::Widget> {
        all.iter().map(|t| preset::Widget { text: t.to_string(), ..Default::default() }).collect()
    }

    #[test]
    fn widgets_keep_their_windows_when_numbers_shift() {
        let of = |a: &[&str], b: &[&str], edit| pairs(&widgets(a), &widgets(b), edit);
        // Удалили средний, поменяли местами, изменили один, добавили новый.
        assert_eq!(of(&["a", "b", "c"], &["a", "c"], true), [Some(0), Some(2)]);
        assert_eq!(of(&["a", "b", "c"], &["b", "a", "c"], true), [Some(1), Some(0), Some(2)]);
        assert_eq!(of(&["a", "b"], &["a", "x"], true), [Some(0), Some(1)]);
        assert_eq!(of(&["a", "a"], &["a", "a", "a"], true), [Some(0), Some(1), None]);
        // Другой пресет: сохраняются только точно такие же.
        assert_eq!(of(&["a", "b"], &["x", "b"], false), [None, Some(1)]);
    }

    #[test]
    fn a_command_with_a_hidden_line_is_never_allowed() {
        let mut allowed = vec!["ver".to_string()];
        for hidden in ["echo hi\nstart evil", "echo hi\r\nstart evil", "echo hi\rstart evil", "a\0b"] {
            assert!(!permit(&mut allowed, hidden.into()));
        }
        assert!(permit(&mut allowed, "echo hi & echo there".into()));
        // Что записали, то и прочитали.
        assert_eq!(allowed.join("\n").lines().collect::<Vec<_>>(), ["ver", "echo hi & echo there"]);
        assert!(permit(&mut allowed, "ver".into()));
        assert_eq!(allowed, ["echo hi & echo there"]);
    }

    #[test]
    fn blocks_come_from_somewhere_and_stand_still_in_the_end() {
        let small = Pixmap::new(200, 60).unwrap();
        let screen = Pixmap::new(1920, 1080).unwrap();
        for enter in [Enter::Edge, Enter::Rise, Enter::Drop, Enter::Grow, Enter::Fade] {
            for kind in [Kind::Dock, Kind::Bar, Kind::Widget(0), Kind::Launcher, Kind::Editor] {
                let (first, last) = (pose(enter, kind, 0.0, 0.4, &small), pose(enter, kind, 1.0, 0.4, &small));
                assert_eq!(last, Pose { dy: 0.0, alpha: 1.0, size: 1.0 }, "{enter:?} {kind:?}");
                assert!(first.alpha == 0.0 && (enter == Enter::Fade || first != Pose { alpha: 0.0, ..last }), "{enter:?} {kind:?}");
                // Ждущий своей очереди не виден.
                assert_eq!(pose(enter, kind, -0.7, 0.4, &small).alpha, 0.0);
            }
            // Фон во весь экран не сдвигается: открылись бы края.
            assert_eq!(pose(enter, Kind::Launcher, 0.3, 0.4, &screen).dy, 0.0);
        }
    }

    #[test]
    fn frames_follow_the_screen() {
        let started = Instant::now();
        for _ in 0..20 {
            next_frame(Instant::now());
        }
        let each = started.elapsed() / 20;
        println!("кадр {each:.2?}");
        assert!(each > Duration::from_millis(2) && each < Duration::from_millis(60), "{each:?}");
    }
}
