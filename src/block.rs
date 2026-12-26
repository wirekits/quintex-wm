//! Контракт блока. Каждый блок — своё прозрачное окно; всё в логических пикселях.

use std::time::Duration;

use crate::apps::Apps;
use crate::draw::{Area, Canvas, Fonts};
use crate::flight::Spot;
use crate::notices::Notices;
use crate::palette::Palette;
use crate::preset::{Flip, Metric, Preset};
use crate::sense::Weather;
use crate::template::Moment;

/// Обложка трека; сравнивается по указателю, а не по пикселям.
#[derive(Clone)]
pub struct Art(pub std::sync::Arc<tiny_skia::Pixmap>);

impl PartialEq for Art {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for Art {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Art({}x{})", self.0.width(), self.0.height())
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Media {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub art: Option<Art>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Network {
    #[default]
    Offline,
    Wifi,
    Wired,
}

/// Короткое сообщение внизу настроек: вышло или нет.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Notice {
    pub text: String,
    pub bad: bool,
    /// То же самое, сказанное снова, — другое сообщение.
    pub number: u32,
}

impl Notice {
    /// Сколько его показывать: длинное дольше читать.
    pub fn life(&self) -> Duration {
        Duration::from_millis((3000 + 45 * self.text.chars().count() as u64).min(12_000))
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    pub time: String,
    pub date: String,
    /// 0..1
    pub cpu: f32,
    /// 0..1
    pub ram: f32,
    pub media: Option<Media>,
    /// Заголовок активного чужого окна.
    pub window_title: String,
    /// Раскладка активного окна: "RU", "EN".
    pub language: String,
    /// Проценты и выключен ли звук.
    pub volume: Option<(u32, bool)>,
    /// Сколько раз громкость меняли. Смена устройства не в счёт.
    pub turns: u64,
    pub network: Network,
    /// Проценты и идёт ли зарядка; None — батареи нет.
    pub battery: Option<(u32, bool)>,
    /// Программа запускается вместе с Windows.
    pub autostart: bool,

    /// Файл текущего пресета.
    pub file: Option<std::path::PathBuf>,
    /// Сколько правок можно отменить.
    pub undo: usize,
    /// Физических пикселей в логическом.
    pub scale: f32,
    /// Растёт с каждым обновлением остальных полей: виджеты смотрят на него, а не на всё сразу.
    pub beat: u64,
    pub now: Moment,
    pub user: String,
    pub computer: String,
    /// Занято и всего, байты.
    pub memory: (f64, f64),
    pub gpu: Option<f32>,
    pub gpu_heat: Option<f32>,
    /// Буква, занято, всего.
    pub disks: Vec<(char, f64, f64)>,
    /// Скачивание и отправка, байт в секунду.
    pub traffic: (f32, f32),
    /// Секунды с включения.
    pub uptime: u64,
    /// Последние две минуты каждого показателя, свежее в конце.
    pub history: [Vec<f32>; Metric::COUNT],
    pub weather: Vec<(String, Weather)>,
    /// Команда и её последний вывод.
    pub outputs: Vec<(String, String)>,
    /// Команды, которые пользователь сам разрешил запускать.
    pub allowed: Vec<String>,
    /// Громкость по частотам, 0..1.
    pub sound: Vec<f32>,
    /// Сколько секунд прошло с прошлого кадра.
    pub frame: f32,
    /// То же с учётом скорости из настроек; 0 — анимации выключены.
    pub step: f32,
    /// Настройки открыты: виджеты можно двигать мышью.
    pub editing: bool,
    /// Виджет, открытый в настройках.
    pub selected: Option<usize>,
    /// Что сейчас сказать пользователю.
    pub notice: Option<Notice>,
    /// Уведомления Windows, которым пора на экран.
    pub notices: Notices,
}

impl Info {
    /// Буква диска; пусто — системный.
    pub fn disk(&self, letter: &str) -> Option<(f64, f64)> {
        let wanted = letter.trim().chars().next().unwrap_or('C').to_ascii_uppercase();
        self.disks.iter().find(|d| d.0 == wanted).map(|d| (d.1, d.2))
    }

    /// Пустой город — первый, для которого погода есть.
    pub fn weather(&self, city: &str) -> Option<&Weather> {
        let city = city.trim();
        self.weather.iter().find(|(c, _)| city.is_empty() || c.eq_ignore_ascii_case(city)).map(|(_, w)| w)
    }

    /// Показатель и его доля от целого, 0..1. Для сети целое — самый быстрый миг за последние минуты.
    pub fn metric(&self, m: Metric, disk: &str) -> Option<(f32, f32)> {
        let peak = |v: f32| (v, v / self.history[m as usize].iter().fold(100_000.0f32, |a, b| a.max(*b)));
        let plain = |v: f32| (v, v);
        match m {
            Metric::Cpu => Some(plain(self.cpu)),
            Metric::Ram => Some(plain(self.ram)),
            Metric::Gpu => self.gpu.map(plain),
            Metric::Heat => self.gpu_heat.map(|t| (t, t / 100.0)),
            Metric::Disk => self.disk(disk).map(|(used, all)| plain((used / all.max(1.0)) as f32)),
            Metric::Battery => self.battery.map(|(v, _)| plain(v as f32 / 100.0)),
            Metric::Volume => self.volume.map(|(v, muted)| plain(if muted { 0.0 } else { v as f32 / 100.0 })),
            Metric::Download => Some(peak(self.traffic.0)),
            Metric::Upload => Some(peak(self.traffic.1)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Hash)]
pub enum MediaKey {
    Previous,
    PlayPause,
    Next,
}

pub struct Ctx<'a> {
    /// Основной монитор целиком, начало в (0, 0).
    pub screen: Area,
    pub info: &'a Info,
    pub palette: Palette,
    pub preset: &'a Preset,
    pub apps: &'a Apps,
    pub fonts: &'a Fonts,
}

impl Ctx<'_> {
    /// Шаг для прокрутки цифр: 0, если их попросили менять сразу.
    pub fn roll(&self) -> f32 {
        if self.preset.motion.digits == Flip::Off { 0.0 } else { self.info.step }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Key {
    Escape,
    Enter,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Tab,
    Delete,
    /// Ctrl+Z.
    Undo,
    /// Ctrl+V.
    Paste,
    /// Ctrl+A.
    All,
    /// Ctrl+C.
    Copy,
    /// Ctrl+X.
    Cut,
    Backspace { ctrl: bool },
}

/// Координаты мыши — относительно левого верхнего угла окна блока.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// Кнопка отпущена.
    Click { x: f32, y: f32 },
    /// Кнопка только что нажата.
    Press { x: f32, y: f32 },
    /// Мышь двигается с зажатой кнопкой; точка может быть вне окна.
    Drag { x: f32, y: f32 },
    /// Отпущена правая кнопка.
    Right { x: f32, y: f32 },
    /// Положительное значение — колесо от себя (вверх).
    Wheel { delta: f32 },
    Char(char),
    Key(Key),
    /// Оверлей только что показан.
    Opened,
    /// Виджет взяли мышью или вызвали его настройки.
    Select(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    None,
    /// Запустить приложение по `App::id`.
    Launch(String),
    /// Показать меню Windows для приложения.
    Menu(String),
    Media(MediaKey),
    /// Активировать (или свернуть, если уже активно) чужое окно по HWND.
    FocusWindow(isize),
    ToggleLauncher,
    /// Показать на время панель задач Windows: значки программ живут там.
    ShowTray,
    SwitchLanguage,
    /// Панель Windows со звуком и сетью (Win+A).
    QuickSettings,
    /// Уведомления и календарь Windows (Win+N).
    Notifications,
    /// true — громче. Нажатием клавиши: Windows покажет и свою плашку.
    Volume(bool),
    /// Громкость напрямую, 0..1; прибавить к ней; выключить звук или включить.
    SetVolume(f32),
    AddVolume(f32),
    Mute,
    ToggleEditor,
    /// Сохранить изменённый пресет в текущий файл и применить.
    SavePreset(Box<Preset>),
    NextPreset,
    /// Сохранить копию пресета под новым именем и перейти на неё.
    Fork,
    OpenPreset(std::path::PathBuf),
    /// Спрятать этот оверлей.
    Close,
    Minimize,
    /// Виджет взяли мышью: номер и тянут ли за уголок.
    Carry(usize, bool),
    /// Окно взяли за свободное место: дальше оно едет за мышью.
    Grab,
    ToggleAutostart,
    /// Приложение, файл, папка или адрес.
    Open(String),
    /// Выбрать картинку для виджета.
    Browse(usize),
    /// Разрешить команде запускаться или запретить.
    Allow(String),
    Undo,
    /// Показать заново, как появляются блоки.
    Replay,
    /// Обзор всех окон.
    Overview,
    /// Сохранить пресет с картинками одним файлом; открыть такой файл.
    Export,
    Import,
    Lock,
    OpenPresetsFolder,
    Sleep,
    Restart,
    Shutdown,
    /// Выйти из программы.
    Quit,
}

pub trait Block {
    /// Окно блока в координатах экрана. Размер может зависеть только от пресета и экрана
    /// или меняться редко (окно тогда пересоздаётся).
    fn bounds(&self, ctx: &Ctx) -> Area;

    /// Кадр. `cursor` — позиция мыши относительно окна (может быть вне его).
    /// Вернуть true, если нужно перерисоваться.
    fn update(&mut self, ctx: &Ctx, cursor: (f32, f32)) -> bool;

    /// Холст уже очищен в прозрачный. Прозрачные пиксели пропускают клики.
    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas);
    /// Окно закрыто, а снимок фона сменился: крупные кеши больше ни на что не годны, отдать их.
    fn rest(&mut self) {}

    fn event(&mut self, ctx: &Ctx, event: Event) -> Action;

    /// Что-то движется, хотя перерисовывать пока нечего: следующий кадр нужен без задержки.
    fn busy(&self) -> bool {
        false
    }

    /// Содержимое сменилось целиком: новая картинка должна проступить сквозь прежнюю.
    fn melts(&mut self) -> bool {
        false
    }

    /// Номер виджета в пресете изменился.
    fn renumber(&mut self, _index: usize) {}

    /// Значки программ в координатах окна блока и место, где появится следующий.
    fn spots(&self, _ctx: &Ctx) -> Option<(Vec<Spot>, Area)> {
        None
    }

    /// Виджет, открытый в настройках.
    fn selected(&self) -> Option<usize> {
        None
    }

    /// Высота полосы у верхнего края, которую не должны занимать развёрнутые окна.
    fn reserve_top(&self, _ctx: &Ctx) -> Option<f32> {
        None
    }

    /// Где в своём окне лежит блок, если сейчас он готов уехать за верхний край, уступая окну под ним.
    fn shy(&self, _ctx: &Ctx) -> Option<Area> {
        None
    }
}
