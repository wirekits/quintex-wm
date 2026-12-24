//! Пресет: какие блоки включены и как выглядят. Один TOML-файл в presets/.
//! Есть секция блока в файле — блок включён.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::palette::{Palette, Rgb};

/// Вариант из списка: редактор показывает `titles` и выбирает по номеру.
pub trait Choice {
    fn titles(&self) -> &'static [&'static str];
    fn index(&self) -> usize;
    fn set(&mut self, i: usize);
}

macro_rules! choices {
    ($($(#[$m:meta])* $name:ident { $($(#[$v:meta])* $variant:ident = $title:literal,)* })*) => {$(
        $(#[$m])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum $name { $($(#[$v])* $variant,)* }

        impl Choice for $name {
            fn titles(&self) -> &'static [&'static str] {
                &[$($title),*]
            }
            fn index(&self) -> usize {
                *self as usize
            }
            fn set(&mut self, i: usize) {
                if let Some(v) = [$(Self::$variant),*].get(i) {
                    *self = *v;
                }
            }
        }
    )*};
}

choices! {
    /// Из чего сделаны панели.
    Surface { #[default] Glass = "Glass", Solid = "Solid", Gradient = "Gradient", Outline = "Outline", Clear = "Clear", }
    Blur { Light = "Light", Medium = "Medium", #[default] Strong = "Strong", }
    Edge { #[default] Light = "Highlight", Accent = "Accent", Gradient = "Gradient", Off = "Off", }
    /// Плитка под значком приложения.
    Plates { #[default] Squircle = "Rounded", Circle = "Round", Square = "Square", Off = "No plate", }
    /// Перекраска значков.
    Tint { #[default] Original = "Original", Mono = "Mono", Accent = "Theme", }
    Align { Left = "Left", #[default] Center = "Center", Right = "Right", }
    Vertical { Top = "Top", #[default] Middle = "Middle", Bottom = "Bottom", }
    /// Часть панели, где стоит модуль.
    Place { Left = "Left", Center = "Center", Right = "Right", #[default] Off = "Off", }
    /// Отметка открытой программы в доке.
    Indicator { #[default] Dot = "Dot", Line = "Line", Glow = "Glow", Off = "Off", }
    BarStyle { #[default] Solid = "Solid", Islands = "Islands", Clear = "Clear", }
    /// Что видно в свёрнутом острове.
    Shown { #[default] Auto = "Music + clock", Clock = "Clock", Load = "Load", }
    View { #[default] Full = "Full screen", Window = "Window", }
    LauncherKey { #[default] Win = "Win", #[serde(rename = "alt+space")] AltSpace = "Alt+Space", Off = "Off", }
    Digits { #[default] Line = "In a row", Stack = "Stacked", }
    Ink { #[default] Text = "Text", Accent = "Accent", Duo = "Two-tone", }
    WindowBorder { #[default] System = "Default", Accent = "Accent", Gradient = "Gradient", }
    Corners { #[default] System = "Default", Square = "Square", Small = "Slight", Round = "Round", }
    WidgetKind {
        #[default] Text = "Text", Analog = "Analog clock", Calendar = "Calendar", Meter = "Meter", Player = "Player",
        Visualizer = "Visualizer", Weather = "Weather", Todo = "To-do list", Picture = "Picture", Button = "Button",
        Apps = "App icons", Shape = "Shape", Timer = "Timer", Command = "Command output",
    }
    /// Подложка виджета.
    Sheet { #[default] Off = "None", Theme = "Theme", Glass = "Glass", Solid = "Solid", Gradient = "Gradient", Outline = "Outline", }
    /// Как появляются панели и виджеты.
    Enter { #[default] Edge = "Edge", Rise = "Rise", Drop = "Drop", Grow = "Grow", Fade = "Fade", }
    /// Как открываются и сворачиваются окна программ.
    Fly { #[default] Lamp = "Magic lamp", Zoom = "Zoom", Pop = "Pop", Off = "Default", }
    /// Как окна программ едут за мышью.
    Drag { #[default] Smooth = "Smooth", Wobbly = "Wobbly", Off = "Default", }
    /// Как окна программ исчезают при закрытии.
    Shut { #[default] Fade = "Fade", Shrink = "Shrink", Fall = "Fall", Off = "Default", }
    /// Как окна программ меняют размер и место: развернуть, прилепить к краю, разложить по сетке.
    Morph { #[default] Smooth = "Smooth", Off = "Default", }
    /// Как окна делят экран.
    Tiles { #[default] Spiral = "Spiral", Columns = "Columns", Master = "One big", }
    /// Угол экрана, который открывает обзор окон.
    Corner { #[default] Off = "Off", TopLeft = "Top left", TopRight = "Top right", BottomLeft = "Bottom left", BottomRight = "Bottom right", }
    /// Как сменяются цифры часов.
    Flip { #[default] Roll = "Roll", Fade = "Fade", Off = "Instantly", }
    /// Что виджет делает сам по себе.
    Idle { #[default] Still = "None", Float = "Float", Breathe = "Breathe", Spin = "Spin", Beat = "Beat", }
    Layering { #[default] Desktop = "Behind windows", Top = "Always on top", }
    When { #[default] Always = "Always", Music = "Music plays", Desktop = "On desktop", }
    Boldness { Thin = "Thin", #[default] Regular = "Regular", Bold = "Bold", Heavy = "Heavy", }
    Metric {
        #[default] Cpu = "CPU", Ram = "Memory", Gpu = "GPU", Heat = "GPU temperature", Disk = "Disk space", Battery = "Battery",
        Volume = "Volume", Download = "Download", Upload = "Upload",
    }
    Gauge {
        #[default] Ring = "Ring", Arc = "Arc", Bar = "Bar", Segments = "Blocks", Column = "Column", Graph = "Graph", Number = "Number",
    }
    Wave { #[default] Bars = "Bars", Mirror = "Mirror", Line = "Line", Dots = "Dots", Ring = "Ring", }
    Figure { #[default] Box = "Rectangle", Circle = "Circle", Line = "Line", }
    Dial { #[default] Ticks = "Ticks", Numbers = "Numbers", Dots = "Dots", Bare = "Hands only", }
    /// Что делает клик по виджету.
    OnClick {
        #[default] Nothing = "Nothing", Open = "Open…", Launcher = "Launcher", Settings = "Settings", PlayPause = "Play / pause",
        NextTrack = "Next track", NextPreset = "Next preset", QuickSettings = "Quick settings", Notifications = "Notifications",
        Lock = "Lock screen", Sleep = "Sleep",
    }
}

/// Цвет виджета: из темы, тогда он меняется вместе с ней, или свой.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Tone {
    Text,
    Accent,
    Accent2,
    Muted,
    Background,
    Custom(Rgb),
}

impl Tone {
    pub const THEME: [Tone; 5] = [Tone::Text, Tone::Accent, Tone::Accent2, Tone::Muted, Tone::Background];

    pub fn of(self, p: Palette) -> Rgb {
        match self {
            Tone::Text => p.text,
            Tone::Accent => p.accent,
            Tone::Accent2 => p.accent2,
            Tone::Muted => p.muted,
            Tone::Background => p.background,
            Tone::Custom(c) => c,
        }
    }
}

impl From<Tone> for String {
    fn from(t: Tone) -> String {
        match t {
            Tone::Text => "text".into(),
            Tone::Accent => "accent".into(),
            Tone::Accent2 => "accent2".into(),
            Tone::Muted => "muted".into(),
            Tone::Background => "background".into(),
            Tone::Custom(c) => c.hex(),
        }
    }
}

impl TryFrom<String> for Tone {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        let named = Tone::THEME.into_iter().find(|t| String::from(*t) == s);
        named.or_else(|| Rgb::from_hex(&s).map(Tone::Custom)).ok_or(format!("unknown color {s}"))
    }
}

/// Один виджет: их может быть сколько угодно, порядок в файле — порядок слоёв.
/// Поля общие для всех видов; какие из них что значат, решает `blocks::widget`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Widget {
    pub kind: WidgetKind,
    /// Доля свободного места: 0 — у левого (верхнего) края, 0.5 — по центру, 1 — у правого.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub layer: Layering,
    pub when: When,
    /// Не двигать мышью.
    pub locked: bool,
    pub tilt: f32,
    /// Прозрачность всего виджета.
    pub alpha: f32,
    pub idle: Idle,
    /// Во сколько раз быстрее обычного он это делает.
    pub pace: f32,

    /// Шаблон, список дел, город, путь к картинке, команда — смотря какой вид.
    pub text: String,
    /// Подпись; пусто — обычная для вида.
    pub caption: String,
    pub click: OnClick,
    /// Приложение, файл, папка или адрес для `OnClick::Open`.
    pub target: String,
    pub metric: Metric,
    pub gauge: Gauge,
    pub wave: Wave,
    pub figure: Figure,
    pub dial: Dial,
    /// Полосы, деления, значки в ряду, минуты таймера.
    pub count: u32,
    /// Раз в сколько секунд обновлять.
    pub every: f32,
    /// Толщина линий.
    pub thick: f32,
    /// Дополнительная часть: подпись, прогноз, кнопки, секундная стрелка.
    pub extra: bool,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    pub size: f32,
    pub weight: Boldness,
    pub align: Align,
    pub color: Tone,
    pub color2: Tone,
    pub shadow: bool,
    pub sheet: Sheet,
    pub sheet_color: Tone,
    pub opacity: f32,
    pub radius: f32,
    pub padding: f32,
}

impl Default for Widget {
    fn default() -> Self {
        Self {
            kind: WidgetKind::Text,
            x: 0.5,
            y: 0.5,
            w: 260.0,
            h: 120.0,
            layer: Layering::Desktop,
            when: When::Always,
            locked: false,
            tilt: 0.0,
            alpha: 1.0,
            idle: Idle::Still,
            pace: 1.0,
            text: String::new(),
            caption: String::new(),
            click: OnClick::Nothing,
            target: String::new(),
            metric: Metric::Cpu,
            gauge: Gauge::Ring,
            wave: Wave::Bars,
            figure: Figure::Box,
            dial: Dial::Ticks,
            count: 32,
            every: 10.0,
            thick: 8.0,
            extra: true,
            font: None,
            size: 24.0,
            weight: Boldness::Regular,
            align: Align::Left,
            color: Tone::Text,
            color2: Tone::Accent,
            shadow: false,
            sheet: Sheet::Off,
            sheet_color: Tone::Background,
            opacity: 0.55,
            radius: 20.0,
            padding: 0.0,
        }
    }
}

impl Metric {
    pub const COUNT: usize = 9;
    pub const ALL: [Metric; Self::COUNT] = [
        Metric::Cpu, Metric::Ram, Metric::Gpu, Metric::Heat, Metric::Disk, Metric::Battery, Metric::Volume, Metric::Download, Metric::Upload,
    ];
}

pub const MAX_WIDGETS: usize = 60;

impl Widget {
    pub fn clamp(&mut self) {
        let unit = |v: &mut f32| *v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.5 };
        unit(&mut self.x);
        unit(&mut self.y);
        unit(&mut self.opacity);
        self.alpha = self.alpha.clamp(0.1, 1.0);
        self.pace = self.pace.clamp(0.1, 5.0);
        self.w = self.w.clamp(20.0, 2000.0);
        self.h = self.h.clamp(2.0, 1200.0);
        self.tilt = self.tilt.clamp(-180.0, 180.0);
        self.count = self.count.clamp(0, 120);
        self.every = self.every.clamp(1.0, 3600.0);
        self.thick = self.thick.clamp(0.0, 60.0);
        self.size = self.size.clamp(8.0, 400.0);
        self.radius = self.radius.clamp(0.0, 300.0);
        self.padding = self.padding.clamp(0.0, 80.0);
    }
}

/// В файле только то, что отличается от обычного, и без хвостов вида 0.12999999523162842.
fn brief<S: serde::Serializer>(widgets: &[Widget], to: S) -> Result<S::Ok, S::Error> {
    let table = |w: &Widget| toml::Table::try_from(w).map_err(serde::ser::Error::custom);
    let base = table(&Widget::default())?;
    let mut all = Vec::new();
    for w in widgets {
        let mut t = table(w)?;
        t.retain(|k, v| k == "kind" || base.get(k) != Some(v));
        for (_, v) in t.iter_mut() {
            if let toml::Value::Float(f) = v {
                *f = (*f as f32).to_string().parse().unwrap_or(*f);
            }
        }
        all.push(t);
    }
    all.serialize(to)
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    /// Второй цвет градиентов.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent2: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Общий вид всех панелей и значков.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Style {
    pub surface: Surface,
    pub blur: Blur,
    pub edge: Edge,
    pub edge_width: f32,
    pub glow: f32,
    pub grain: f32,
    pub plates: Plates,
    pub tint: Tint,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            surface: Surface::Glass,
            blur: Blur::Strong,
            edge: Edge::Light,
            edge_width: 1.0,
            glow: 0.0,
            grain: 0.0,
            plates: Plates::Squircle,
            tint: Tint::Original,
        }
    }
}

/// Как двигается всё, что рисует программа.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Motion {
    pub on: bool,
    /// Во сколько раз быстрее обычного.
    pub speed: f32,
    /// Насколько всё пружинит, 0..1.
    pub bounce: f32,
    pub enter: Enter,
    pub digits: Flip,
    pub windows: Fly,
    pub drag: Drag,
    pub close: Shut,
    pub resize: Morph,
}

impl Default for Motion {
    fn default() -> Self {
        Self { on: true, speed: 1.0, bounce: 0.35, enter: Enter::Edge, digits: Flip::Roll, windows: Fly::Lamp, drag: Drag::Smooth, close: Shut::Fade, resize: Morph::Smooth }
    }
}

/// Окна чужих программ. По умолчанию не трогаем.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Windows {
    pub border: WindowBorder,
    /// Толщина градиентной рамки.
    pub border_width: f32,
    /// Как быстро переливается градиентная рамка; 0 — стоит.
    pub border_flow: f32,
    pub corners: Corners,
    /// Насколько темнеет всё, кроме активного окна.
    pub dim: f32,
    /// Насколько прозрачны неактивные окна.
    pub fade: f32,
}

impl Default for Windows {
    fn default() -> Self {
        Self { border: WindowBorder::System, border_width: 3.0, border_flow: 0.4, corners: Corners::System, dim: 0.0, fade: 0.0 }
    }
}

/// Окна сами раскладываются по экрану без нахлёстов.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tiling {
    pub on: bool,
    pub layout: Tiles,
    /// Между окнами.
    pub gap: f32,
    /// До краёв экрана.
    pub margin: f32,
    /// Программы через запятую, которые раскладка не трогает.
    pub float: String,
}

impl Default for Tiling {
    fn default() -> Self {
        Self { on: false, layout: Tiles::Spiral, gap: 10.0, margin: 12.0, float: String::new() }
    }
}

/// Обзор: все окна сразу, живыми копиями.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Overview {
    pub corner: Corner,
    /// Кнопка в доке.
    pub button: bool,
}

impl Default for Overview {
    fn default() -> Self {
        Self { corner: Corner::Off, button: false }
    }
}

/// Куда ещё переносить цвета пресета. Пока выключено, чужие настройки не трогаем.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sync {
    pub terminal: bool,
    pub vscode: bool,
    pub accent: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Island {
    pub align: Align,
    pub shows: Shown,
    pub top: f32,
    pub width: f32,
    pub height: f32,
    pub open_width: f32,
    pub open_height: f32,
    pub radius: f32,
    pub opacity: f32,
    pub speed: f32,
    /// Остров показывает громкость, когда её меняют.
    pub volume: bool,
    /// Уведомления показывает остров.
    pub notices: bool,
    /// Уезжать за край, пока на его месте стоит окно.
    pub hide: bool,
}

impl Default for Island {
    fn default() -> Self {
        Self {
            align: Align::Center,
            shows: Shown::Auto,
            top: 8.0,
            width: 190.0,
            height: 34.0,
            open_width: 400.0,
            open_height: 184.0,
            radius: 28.0,
            opacity: 0.62,
            speed: 0.22,
            volume: true,
            notices: true,
            hide: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Bar {
    pub style: BarStyle,
    pub height: f32,
    /// Отступ от краёв экрана; 0 — панель во всю ширину.
    pub margin: f32,
    pub radius: f32,
    pub opacity: f32,
    /// Резервировать место, чтобы развёрнутые окна не залезали под панель.
    pub reserve: bool,
    /// Заголовок активного окна.
    pub title: Place,
    pub media: Place,
    pub load: Place,
    /// Свой текст: тот же шаблон, что у виджетов.
    pub custom: Place,
    pub custom_text: String,
    /// Трей, язык, сеть и звук; видны, когда док заменяет панель задач.
    pub status: Place,
    pub clock: Place,
    /// Настройки и смена пресета.
    pub buttons: Place,
}

impl Default for Bar {
    fn default() -> Self {
        Self {
            style: BarStyle::Solid,
            height: 32.0,
            margin: 0.0,
            radius: 0.0,
            opacity: 0.55,
            reserve: true,
            title: Place::Left,
            media: Place::Center,
            load: Place::Right,
            custom: Place::Off,
            custom_text: "GPU *{gpu}*".into(),
            status: Place::Right,
            clock: Place::Right,
            buttons: Place::Right,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Dock {
    pub align: Align,
    /// Полоса во всю ширину экрана, как панель задач.
    pub wide: bool,
    pub icon_size: f32,
    /// Просвет между значками.
    pub gap: f32,
    pub margin: f32,
    pub radius: f32,
    pub opacity: f32,
    pub magnify: f32,
    pub indicator: Indicator,
    /// Название под курсором.
    pub labels: bool,
    /// Прятать панель задач Windows и занять её место.
    pub replace_taskbar: bool,
    /// Названия приложений, как в меню «Пуск».
    pub pinned: Vec<String>,
}

impl Default for Dock {
    fn default() -> Self {
        Self {
            align: Align::Center,
            wide: false,
            icon_size: 46.0,
            gap: 8.0,
            margin: 8.0,
            radius: 22.0,
            opacity: 0.45,
            magnify: 1.3,
            indicator: Indicator::Dot,
            labels: true,
            replace_taskbar: true,
            pinned: Vec::new(),
        }
    }
}

impl Dock {
    /// Высота вместе с отступом от края: значок, поля и полоса с точками.
    pub fn height(&self) -> f32 {
        self.icon_size + 22.0 + self.margin
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Launcher {
    pub view: View,
    pub key: LauncherKey,
    pub columns: u32,
    pub rows: u32,
    pub icon_size: f32,
    pub opacity: f32,
    /// Подписи под значками.
    pub labels: bool,
    pub pinned: Vec<String>,
}

impl Default for Launcher {
    fn default() -> Self {
        Self {
            view: View::Full,
            key: LauncherKey::Win,
            columns: 8,
            rows: 5,
            icon_size: 64.0,
            opacity: 0.6,
            labels: true,
            pinned: Vec::new(),
        }
    }
}

/// Большие часы прямо на обоях, под окнами.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Clock {
    pub horizontal: Align,
    pub vertical: Vertical,
    pub digits: Digits,
    pub ink: Ink,
    pub size: f32,
    pub margin: f32,
    pub date: bool,
    pub music: bool,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            horizontal: Align::Center,
            vertical: Vertical::Middle,
            digits: Digits::Line,
            ink: Ink::Text,
            size: 130.0,
            margin: 60.0,
            date: true,
            music: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preset {
    pub name: String,
    /// Семейство шрифта, например "Cascadia Mono". Пусто — системный.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    /// Как писать время и дату, например "%H:%M:%S". Пусто — обычный вид.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date_format: Option<String>,
    pub colors: Colors,
    #[serde(skip_serializing_if = "is_default")]
    pub style: Style,
    #[serde(skip_serializing_if = "is_default")]
    pub motion: Motion,
    #[serde(skip_serializing_if = "is_default")]
    pub windows: Windows,
    #[serde(skip_serializing_if = "is_default")]
    pub tiling: Tiling,
    #[serde(skip_serializing_if = "is_default")]
    pub overview: Overview,
    #[serde(skip_serializing_if = "is_default")]
    pub sync: Sync,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub island: Option<Island>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar: Option<Bar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dock: Option<Dock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launcher: Option<Launcher>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock: Option<Clock>,
    /// Свои виджеты: `[[widgets]]` на каждый.
    #[serde(skip_serializing_if = "Vec::is_empty", serialize_with = "brief")]
    pub widgets: Vec<Widget>,
}

impl Style {
    /// Сколько места вокруг панели нужно ореолу; `room` — сколько есть до края экрана.
    pub fn halo(&self, room: f32) -> f32 {
        if self.glow > 0.0 && !matches!(self.surface, Surface::Clear) {
            room.clamp(0.0, 14.0).floor()
        } else {
            0.0
        }
    }
}

impl Preset {
    /// Разбор с приведением чисел к безопасным пределам.
    pub fn parse(source: &str) -> Result<Self, toml::de::Error> {
        let mut p: Preset = toml::from_str(source.trim_start_matches('\u{feff}'))?;
        p.clamp();
        Ok(p)
    }

    pub fn clamp(&mut self) {
        let s = &mut self.style;
        s.edge_width = s.edge_width.clamp(0.5, 4.0);
        s.glow = s.glow.clamp(0.0, 1.0);
        s.grain = s.grain.clamp(0.0, 1.0);
        self.motion.speed = self.motion.speed.clamp(0.25, 3.0);
        self.motion.bounce = self.motion.bounce.clamp(0.0, 1.0);
        let w = &mut self.windows;
        w.border_width = w.border_width.clamp(1.0, 8.0);
        w.border_flow = w.border_flow.clamp(0.0, 1.0);
        w.dim = w.dim.clamp(0.0, 0.8);
        w.fade = w.fade.clamp(0.0, 0.6);
        self.tiling.gap = self.tiling.gap.clamp(0.0, 60.0);
        self.tiling.margin = self.tiling.margin.clamp(0.0, 80.0);
        self.widgets.truncate(MAX_WIDGETS);
        self.widgets.iter_mut().for_each(Widget::clamp);
        if let Some(c) = &mut self.clock {
            c.size = c.size.clamp(40.0, 300.0);
            c.margin = c.margin.clamp(0.0, 300.0);
        }
        if let Some(i) = &mut self.island {
            i.top = i.top.clamp(0.0, 200.0);
            i.width = i.width.clamp(120.0, 600.0);
            i.height = i.height.clamp(28.0, 60.0);
            i.open_width = i.open_width.clamp(360.0, 900.0);
            i.open_height = i.open_height.clamp(184.0, 320.0);
            i.radius = i.radius.clamp(0.0, 60.0);
            i.opacity = i.opacity.clamp(0.0, 1.0);
            i.speed = i.speed.clamp(0.05, 1.0);
        }
        if let Some(b) = &mut self.bar {
            b.height = b.height.clamp(22.0, 60.0);
            b.margin = b.margin.clamp(0.0, 40.0);
            b.radius = b.radius.clamp(0.0, 30.0);
            b.opacity = b.opacity.clamp(0.0, 1.0);
        }
        if let Some(d) = &mut self.dock {
            d.icon_size = d.icon_size.clamp(24.0, 72.0);
            d.gap = d.gap.clamp(0.0, 24.0);
            d.margin = d.margin.clamp(0.0, 40.0);
            d.radius = d.radius.clamp(0.0, 40.0);
            d.opacity = d.opacity.clamp(0.0, 1.0);
            d.magnify = d.magnify.clamp(1.0, 2.0);
        }
        if let Some(l) = &mut self.launcher {
            l.columns = l.columns.clamp(3, 12);
            l.rows = l.rows.clamp(2, 8);
            l.icon_size = l.icon_size.clamp(24.0, 96.0);
            l.opacity = l.opacity.clamp(0.0, 1.0);
        }
    }

    pub fn replaces_taskbar(&self) -> bool {
        self.dock.as_ref().is_some_and(|d| d.replace_taskbar)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).unwrap_or_default()
    }

    /// Цвета пресета перекрывают цвета из обоев.
    pub fn palette(&self, mut base: Palette) -> Palette {
        let pick = |v: &Option<String>| v.as_deref().and_then(Rgb::from_hex);
        if let Some(c) = pick(&self.colors.background) {
            base.background = c;
        }
        if let Some(c) = pick(&self.colors.accent) {
            base.accent = c;
            base.accent2 = c.turned(45.0);
        }
        if let Some(c) = pick(&self.colors.accent2) {
            base.accent2 = c;
        }
        if let Some(c) = pick(&self.colors.text) {
            base.text = c;
        }
        if self.colors.text.is_some() || self.colors.background.is_some() {
            base.muted = base.text.mix(base.background, 0.36);
        }
        base
    }
}

/// Поставляемые пресеты едут внутри exe: установщику хватает одного файла.
pub const SHIPPED: [(&str, &str); 12] = [
    ("1-island.toml", include_str!("../presets/1-island.toml")),
    ("2-macos.toml", include_str!("../presets/2-macos.toml")),
    ("3-geek.toml", include_str!("../presets/3-geek.toml")),
    ("4-clean.toml", include_str!("../presets/4-clean.toml")),
    ("5-neon.toml", include_str!("../presets/5-neon.toml")),
    ("6-gruvbox.toml", include_str!("../presets/6-gruvbox.toml")),
    ("7-air.toml", include_str!("../presets/7-air.toml")),
    ("8-aurora.toml", include_str!("../presets/8-aurora.toml")),
    ("9-dashboard.toml", include_str!("../presets/9-dashboard.toml")),
    ("10-night-drive.toml", include_str!("../presets/10-night-drive.toml")),
    ("11-terminal.toml", include_str!("../presets/11-terminal.toml")),
    ("12-poster.toml", include_str!("../presets/12-poster.toml")),
];

/// Папка поставляемых пресетов рядом с exe. Её нет — программу ещё не установили.
pub fn beside() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("presets")).filter(|p| p.is_dir())
}

/// Поставляемые пресеты: рядом с exe, иначе у установленной программы.
fn directory() -> PathBuf {
    beside().or_else(|| crate::setup::home().ok().map(|h| h.join("presets"))).unwrap_or_default()
}

/// Пресеты пользователя: переживают обновление и удаление программы.
pub fn user_dir() -> PathBuf {
    let dir = data_dir().join("presets");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Поставляемые, за ними свои. Свой из папки пользователя важнее одноимённого рядом с программой.
pub fn list() -> Vec<PathBuf> {
    let user = files(&user_dir());
    let mut all = files(&directory());
    all.retain(|p| !user.iter().any(|u| u.file_name() == p.file_name()));
    all.extend(user);
    all
}

pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .collect();
    // «10-…» идёт после «9-…», файлы без номера в конце.
    all.sort_by_cached_key(|p| {
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let number = name.split('-').next().and_then(|n| n.parse::<u32>().ok());
        (number.unwrap_or(u32::MAX), name)
    });
    all
}

pub fn data_dir() -> PathBuf {
    let dir = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("quintex");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_presets_parse_and_roundtrip() {
        // Ни один поставляемый не забыли вложить, и ни одного своего там нет.
        let inside = files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("presets"));
        assert_eq!(inside.iter().filter(|p| !p.file_name().unwrap().to_string_lossy().starts_with("my-")).count(), SHIPPED.len());
        for (path, source) in SHIPPED {
            let p = Preset::parse(source).unwrap_or_else(|e| panic!("{path:?}: {e}"));
            assert!(!p.name.is_empty());
            assert_eq!(Preset::parse(&p.to_toml()).unwrap(), p, "{path:?}");
        }
    }

    #[test]
    fn widgets_are_stored_briefly_and_come_back_the_same() {
        let w = Widget { kind: WidgetKind::Meter, x: 0.13, color: Tone::Custom(Rgb(255, 0, 16)), color2: Tone::Muted, ..Default::default() };
        let p = Preset { widgets: vec![w, Widget::default()], ..Default::default() };
        let text = p.to_toml();
        assert!(text.contains("x = 0.13\n") && text.contains("\"#ff0010\"") && !text.contains("padding"), "{text}");
        assert_eq!(Preset::parse(&text).unwrap(), p);
        assert!(Preset::parse("[[widgets]]\ncolor = \"red\"").is_err());
        let wild = Preset::parse("[[widgets]]\nx = nan\nsize = 9000").unwrap();
        assert_eq!((wild.widgets[0].x, wild.widgets[0].size), (0.5, 400.0));
    }

    #[test]
    fn typos_rejected_and_values_clamped() {
        assert!(Preset::parse("[dock]\nicon_sise = 1").is_err());
        assert_eq!(Preset::parse("[dock]\nicon_size = 1").unwrap().dock.unwrap().icon_size, 24.0);
    }
}
