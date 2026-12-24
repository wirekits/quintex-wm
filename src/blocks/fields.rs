//! Что можно настроить: строки редактора для каждого блока и каждого вида виджетов.

use crate::palette::Rgb;
use crate::preset::{Choice, Figure, Gauge, Idle, Metric, OnClick, Preset, Sheet, Tone, Wave, Widget, WidgetKind as Kind, WindowBorder};

/// Страницы настроек одного виджета.
#[derive(Debug, Clone, Copy, PartialEq, Hash)]
pub enum Page {
    Content,
    Look,
    Place,
}

#[derive(Debug, Clone, Copy, PartialEq, Hash)]
pub enum Part {
    /// Общий вид, выключить нельзя.
    Style,
    /// Анимации.
    Motion,
    /// Окна чужих программ.
    Windows,
    Tiling,
    Island,
    Bar,
    Dock,
    Launcher,
    Clock,
    /// Сама программа и имя пресета.
    General,
    Widget(usize, Page),
}

/// Действие самой программы, а не правка пресета.
#[derive(Debug, Clone, Copy, PartialEq, Hash)]
pub enum Do {
    Autostart,
    Folder,
    /// Разрешить команде виджета запускаться.
    Allow,
    Browse,
    /// Показать, как всё появляется.
    Replay,
    /// Обзор окон.
    Overview,
    /// Весь пресет с картинками одним файлом.
    Export,
    Import,
}

#[derive(Debug, Clone, Copy)]
pub enum Unit {
    Px,
    Percent,
    Times,
    Degrees,
    Seconds,
    Plain,
}

/// Пределы и шаг ползунка.
#[derive(Debug, Clone, Copy)]
pub struct Range(pub f32, pub f32, pub f32);

/// Список приложений по именам.
pub enum Names<'a> {
    List(&'a mut Vec<String>),
    /// Через запятую.
    Joined(&'a mut String),
}

impl Names<'_> {
    pub fn get(&self) -> Vec<String> {
        match self {
            Names::List(v) => v.to_vec(),
            Names::Joined(s) => super::widget::names(s).into_iter().map(String::from).collect(),
        }
    }

    /// Добавляет приложение в конец или убирает.
    pub fn toggle(&mut self, name: &str) {
        let mut all = self.get();
        let before = all.len();
        all.retain(|n| !n.eq_ignore_ascii_case(name));
        if all.len() == before {
            all.push(name.to_string());
        }
        match self {
            Names::List(v) => **v = all,
            Names::Joined(s) => **s = all.join(", "),
        }
    }
}

pub enum Words<'a> {
    Plain(&'a mut String),
    /// Пустая строка — значения нет.
    Maybe(&'a mut Option<String>),
}

/// Помощь у поля ввода.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum More {
    Nothing,
    /// Кнопки с переменными.
    Vars,
    /// Выбор приложения из списка.
    Apps,
}

pub enum Value<'a> {
    Float(&'a mut f32, Range, Unit),
    Int(&'a mut u32, Range),
    Flag(&'a mut bool),
    Pick(&'a mut dyn Choice),
    Font(&'a mut Option<String>),
    /// Поле ввода: что показать в пустом, сколько строк, что ещё есть рядом.
    Text(Words<'a>, &'static str, usize, More),
    Tone(&'a mut Tone),
    Apps(Names<'a>),
    Toggle(Do),
    Button(&'static str, Do),
}

impl Value<'_> {
    pub fn number(&self) -> Option<(f32, Range)> {
        match self {
            Value::Float(v, r, _) => Some((**v, *r)),
            Value::Int(v, r) => Some((**v as f32, *r)),
            _ => None,
        }
    }

    pub fn assign(&mut self, to: f32) {
        match self {
            Value::Float(v, r, _) => **v = (((to / r.2).round() * r.2).clamp(r.0, r.1) * 1000.0).round() / 1000.0,
            Value::Int(v, r) => **v = to.round().clamp(r.0, r.1) as u32,
            _ => {}
        }
    }

    /// Текст поля ввода.
    pub fn words(&self) -> Option<String> {
        match self {
            Value::Text(Words::Plain(s), ..) => Some(s.to_string()),
            Value::Text(Words::Maybe(s), ..) => Some(s.as_deref().unwrap_or_default().to_string()),
            _ => None,
        }
    }

    pub fn write(&mut self, text: &str) {
        match self {
            Value::Text(Words::Plain(s), ..) => **s = text.to_string(),
            Value::Text(Words::Maybe(s), ..) => **s = (!text.is_empty()).then(|| text.to_string()),
            Value::Tone(t) => {
                if let Some(c) = Rgb::from_hex(text) {
                    **t = Tone::Custom(c);
                }
            }
            _ => {}
        }
    }

    /// Варианты, которые листают стрелками: их слишком много для ряда кнопок.
    pub fn many(&self) -> bool {
        match self {
            Value::Font(_) => true,
            Value::Pick(c) => c.titles().len() > 6,
            _ => false,
        }
    }
}

type Row<'a> = (&'static str, Value<'a>);

/// Настройки по порядку строк. Пределы те же, что в `Preset::clamp`.
pub fn fields(p: &mut Preset, part: Part) -> Vec<Row<'_>> {
    use Value::{Flag, Font, Int, Pick, Text};
    let px = |v, min, max, step| Value::Float(v, Range(min, max, step), Unit::Px);
    fn percent(v: &mut f32, min: f32) -> Value<'_> {
        Value::Float(v, Range(min, 1.0, 0.01), Unit::Percent)
    }
    match part {
        Part::General => vec![
            ("Start with Windows", Value::Toggle(Do::Autostart)),
            ("Your presets", Value::Button("Open folder", Do::Folder)),
            ("Name of this preset", Text(Words::Plain(&mut p.name), "My desktop", 1, More::Nothing)),
            ("Time looks like", Text(Words::Maybe(&mut p.time_format), "%H:%M", 1, More::Nothing)),
            ("Date looks like", Text(Words::Maybe(&mut p.date_format), "%a, %e %b", 1, More::Nothing)),
            ("Share this preset", Value::Button("Save as file", Do::Export)),
            ("Got a preset file?", Value::Button("Open it", Do::Import)),
            ("Theme colors in Windows Terminal", Flag(&mut p.sync.terminal)),
            ("Theme colors in VS Code", Flag(&mut p.sync.vscode)),
            ("Theme color as Windows accent", Flag(&mut p.sync.accent)),
        ],
        Part::Style => {
            let s = &mut p.style;
            vec![
                ("Surface", Pick(&mut s.surface)),
                ("Blur", Pick(&mut s.blur)),
                ("Border", Pick(&mut s.edge)),
                ("Border width", Value::Float(&mut s.edge_width, Range(0.5, 4.0, 0.5), Unit::Plain)),
                ("Glow", percent(&mut s.glow, 0.0)),
                ("Grain", percent(&mut s.grain, 0.0)),
                ("Icon shape", Pick(&mut s.plates)),
                ("Icon color", Pick(&mut s.tint)),
                ("Font", Font(&mut p.font)),
            ]
        }
        Part::Windows => {
            let gradient = p.windows.border == WindowBorder::Gradient;
            let mut v = vec![("Active window border", Pick(&mut p.windows.border) as Value)];
            if gradient {
                v.push(("Border width", px(&mut p.windows.border_width, 1.0, 8.0, 0.5)));
                v.push(("Border motion", percent(&mut p.windows.border_flow, 0.0)));
            }
            v.extend([
                ("Window corners", Pick(&mut p.windows.corners)),
                ("Darken the rest", Value::Float(&mut p.windows.dim, Range(0.0, 0.8, 0.01), Unit::Percent)),
                ("See through the rest", Value::Float(&mut p.windows.fade, Range(0.0, 0.6, 0.01), Unit::Percent)),
                ("All windows at once", Value::Button("Show", Do::Overview)),
                ("Its button in the dock", Flag(&mut p.overview.button)),
                ("Its screen corner", Pick(&mut p.overview.corner)),
            ]);
            v
        }
        Part::Tiling => {
            let t = &mut p.tiling;
            let on = t.on;
            let mut v = vec![("Tile windows", Flag(&mut t.on))];
            if on {
                v.extend([
                    ("Layout", Pick(&mut t.layout)),
                    ("Gap between windows", px(&mut t.gap, 0.0, 60.0, 1.0)),
                    ("Gap at the edges", px(&mut t.margin, 0.0, 80.0, 1.0)),
                    ("Leave these apps alone", Value::Apps(Names::Joined(&mut t.float))),
                ]);
            }
            v
        }
        Part::Motion => {
            let m = &mut p.motion;
            let on = m.on;
            let mut v = vec![("Animations", Flag(&mut m.on))];
            if on {
                v.extend([
                    ("Speed", Value::Float(&mut m.speed, Range(0.25, 3.0, 0.05), Unit::Times)),
                    ("Bounce", percent(&mut m.bounce, 0.0)),
                    ("Windows open", Pick(&mut m.windows)),
                    ("Windows close", Pick(&mut m.close)),
                    ("Maximize and snap", Pick(&mut m.resize)),
                    ("Dragging windows", Pick(&mut m.drag)),
                    ("Blocks appear", Pick(&mut m.enter)),
                    ("Clock digits", Pick(&mut m.digits)),
                    ("See how it looks", Value::Button("Play", Do::Replay)),
                ]);
            }
            v
        }
        Part::Island => p.island.as_mut().map_or_else(Vec::new, |i| {
            vec![
                ("Position", Pick(&mut i.align)),
                ("When collapsed", Pick(&mut i.shows)),
                ("Smart hide", Flag(&mut i.hide)),
                ("Top margin", px(&mut i.top, 0.0, 200.0, 1.0)),
                ("Width", px(&mut i.width, 120.0, 600.0, 5.0)),
                ("Height", px(&mut i.height, 28.0, 60.0, 1.0)),
                ("Expanded width", px(&mut i.open_width, 360.0, 900.0, 10.0)),
                ("Expanded height", px(&mut i.open_height, 184.0, 320.0, 4.0)),
                ("Corner radius", px(&mut i.radius, 0.0, 60.0, 1.0)),
                ("Opacity", percent(&mut i.opacity, 0.0)),
                ("Animation speed", Value::Float(&mut i.speed, Range(0.05, 1.0, 0.01), Unit::Plain)),
                ("Show volume changes", Flag(&mut i.volume)),
                ("Show notifications", Flag(&mut i.notices)),
            ]
        }),
        Part::Bar => p.bar.as_mut().map_or_else(Vec::new, |b| {
            vec![
                ("Layout", Pick(&mut b.style)),
                ("Height", px(&mut b.height, 22.0, 60.0, 1.0)),
                ("Edge margin", px(&mut b.margin, 0.0, 40.0, 1.0)),
                ("Corner radius", px(&mut b.radius, 0.0, 30.0, 1.0)),
                ("Opacity", percent(&mut b.opacity, 0.0)),
                ("Keep windows below the bar", Flag(&mut b.reserve)),
                ("Window title", Pick(&mut b.title)),
                ("Player", Pick(&mut b.media)),
                ("CPU and memory", Pick(&mut b.load)),
                ("Tray, language, sound", Pick(&mut b.status)),
                ("Clock", Pick(&mut b.clock)),
                ("Settings buttons", Pick(&mut b.buttons)),
                ("Your own text", Pick(&mut b.custom)),
                ("What it says", Text(Words::Plain(&mut b.custom_text), "GPU *{gpu}*  {temp:London}", 1, More::Nothing)),
            ]
        }),
        Part::Dock => p.dock.as_mut().map_or_else(Vec::new, |d| {
            vec![
                ("Apps", Value::Apps(Names::List(&mut d.pinned))),
                ("Position", Pick(&mut d.align)),
                ("Full screen width", Flag(&mut d.wide)),
                ("Icon size", px(&mut d.icon_size, 24.0, 72.0, 1.0)),
                ("Icon spacing", px(&mut d.gap, 0.0, 24.0, 1.0)),
                ("Edge margin", px(&mut d.margin, 0.0, 40.0, 1.0)),
                ("Corner radius", px(&mut d.radius, 0.0, 40.0, 1.0)),
                ("Opacity", percent(&mut d.opacity, 0.0)),
                ("Zoom on hover", Value::Float(&mut d.magnify, Range(1.0, 2.0, 0.05), Unit::Times)),
                ("Running indicator", Pick(&mut d.indicator)),
                ("Name on hover", Flag(&mut d.labels)),
                ("Replace the Windows taskbar", Flag(&mut d.replace_taskbar)),
            ]
        }),
        Part::Launcher => p.launcher.as_mut().map_or_else(Vec::new, |l| {
            vec![
                ("Favorite apps", Value::Apps(Names::List(&mut l.pinned))),
                ("Layout", Pick(&mut l.view)),
                ("Open with", Pick(&mut l.key)),
                ("Columns", Int(&mut l.columns, Range(3.0, 12.0, 1.0))),
                ("Rows", Int(&mut l.rows, Range(2.0, 8.0, 1.0))),
                ("Icon size", px(&mut l.icon_size, 24.0, 96.0, 2.0)),
                ("Opacity", percent(&mut l.opacity, 0.0)),
                ("Labels", Flag(&mut l.labels)),
            ]
        }),
        Part::Clock => p.clock.as_mut().map_or_else(Vec::new, |c| {
            vec![
                ("Horizontal", Pick(&mut c.horizontal)),
                ("Vertical", Pick(&mut c.vertical)),
                ("Digits", Pick(&mut c.digits)),
                ("Color", Pick(&mut c.ink)),
                ("Size", px(&mut c.size, 40.0, 300.0, 5.0)),
                ("Edge margin", px(&mut c.margin, 0.0, 300.0, 5.0)),
                ("Date", Flag(&mut c.date)),
                ("Now playing", Flag(&mut c.music)),
            ]
        }),
        Part::Widget(i, page) => p.widgets.get_mut(i).map_or_else(Vec::new, |w| match page {
            Page::Content => content(w),
            Page::Look => look(w),
            Page::Place => place(w),
        }),
    }
}

fn content(w: &mut Widget) -> Vec<Row<'_>> {
    use Value::{Flag, Int, Pick, Text};
    let px = |v, min, max, step| Value::Float(v, Range(min, max, step), Unit::Px);
    let seconds = |v, max, step| Value::Float(v, Range(1.0, max, step), Unit::Seconds);
    let mut v: Vec<Row> = match w.kind {
        Kind::Text => vec![
            ("Text", Text(Words::Plain(&mut w.text), "{time}", 5, More::Vars)),
            ("Wrap lines at", px(&mut w.w, 40.0, 2000.0, 10.0)),
        ],
        Kind::Analog => vec![
            ("Dial", Pick(&mut w.dial)),
            ("Second hand", Flag(&mut w.extra)),
            ("Hand thickness", px(&mut w.thick, 1.0, 16.0, 0.5)),
        ],
        Kind::Calendar => vec![("Week starts on Monday", Flag(&mut w.extra))],
        Kind::Meter => {
            let disk = w.metric == Metric::Disk;
            let mut v = vec![("Shows", Pick(&mut w.metric) as Value)];
            if disk {
                v.push(("Disk letter", Text(Words::Plain(&mut w.text), "C", 1, More::Nothing)));
            }
            let gauge = w.gauge;
            v.push(("Looks like", Pick(&mut w.gauge)));
            v.push(("Label", Text(Words::Plain(&mut w.caption), "Usual name", 1, More::Nothing)));
            v.push(("Value and label", Flag(&mut w.extra)));
            if gauge != Gauge::Number {
                v.push(("Thickness", px(&mut w.thick, 1.0, 60.0, 1.0)));
            }
            if gauge == Gauge::Segments {
                v.push(("Blocks", Int(&mut w.count, Range(2.0, 80.0, 1.0))));
            }
            v
        }
        Kind::Player => vec![("Buttons", Flag(&mut w.extra))],
        Kind::Visualizer => {
            let line = w.wave == Wave::Line;
            let mut v = vec![("Looks like", Pick(&mut w.wave) as Value), ("Bars", Int(&mut w.count, Range(4.0, 120.0, 1.0)))];
            if line {
                v.push(("Line thickness", px(&mut w.thick, 1.0, 30.0, 1.0)));
            }
            v
        }
        Kind::Weather => vec![
            ("City", Text(Words::Plain(&mut w.text), "London", 1, More::Nothing)),
            ("Forecast for 5 days", Flag(&mut w.extra)),
        ],
        Kind::Todo => vec![
            ("Title", Text(Words::Plain(&mut w.caption), "No title", 1, More::Nothing)),
            ("Tasks", Text(Words::Plain(&mut w.text), "One task per line", 12, More::Nothing)),
        ],
        Kind::Picture => vec![
            ("File or folder", Text(Words::Plain(&mut w.text), r"C:\Pictures\cat.gif", 1, More::Nothing)),
            ("Pick a file", Value::Button("Browse…", Do::Browse)),
            ("Folder: next picture every", seconds(&mut w.every, 600.0, 1.0)),
        ],
        Kind::Button => vec![
            ("Text", Text(Words::Plain(&mut w.text), "Name of the app", 1, More::Vars)),
            ("Show the app icon", Flag(&mut w.extra)),
        ],
        Kind::Apps => vec![("Apps", Value::Apps(Names::Joined(&mut w.text))), ("In a row", Int(&mut w.count, Range(1.0, 20.0, 1.0)))],
        Kind::Shape => {
            let (line, filled) = (w.figure == Figure::Line, w.extra);
            let mut v = vec![("Shape", Pick(&mut w.figure) as Value)];
            if !line {
                v.push(("Filled", Flag(&mut w.extra)));
            }
            if line || !filled {
                v.push(("Line thickness", px(&mut w.thick, 1.0, 60.0, 1.0)));
            }
            v
        }
        Kind::Timer => vec![("Minutes, 0 is a stopwatch", Int(&mut w.count, Range(0.0, 120.0, 1.0))), ("Progress bar", Flag(&mut w.extra))],
        Kind::Command => vec![
            ("Command", Text(Words::Plain(&mut w.text), "ping -n 1 1.1.1.1", 1, More::Nothing)),
            ("Run it", Value::Toggle(Do::Allow)),
            ("Repeat every", seconds(&mut w.every, 3600.0, 1.0)),
            ("Wrap lines at", px(&mut w.w, 40.0, 2000.0, 10.0)),
        ],
    };
    // У этих видов клик занят своим делом.
    if !matches!(w.kind, Kind::Timer | Kind::Apps) {
        let open = w.click == OnClick::Open;
        v.push(("On click", Pick(&mut w.click)));
        if open {
            v.push(("Opens", Text(Words::Plain(&mut w.target), "App, file, folder or link", 1, More::Apps)));
        }
    }
    v
}

fn look(w: &mut Widget) -> Vec<Row<'_>> {
    let px = |v, min, max, step| Value::Float(v, Range(min, max, step), Unit::Px);
    fn percent(v: &mut f32, min: f32) -> Value<'_> {
        Value::Float(v, Range(min, 1.0, 0.01), Unit::Percent)
    }
    let mut v: Vec<Row> = Vec::new();
    let written = !matches!(w.kind, Kind::Analog | Kind::Visualizer | Kind::Picture | Kind::Shape | Kind::Apps);
    let sheet = w.sheet != Sheet::Off;
    if written || w.kind == Kind::Analog {
        v.push(("Font", Value::Font(&mut w.font)));
    }
    if written || w.kind == Kind::Apps {
        v.push((if w.kind == Kind::Apps { "Icon size" } else { "Text size" }, px(&mut w.size, 8.0, 400.0, 1.0)));
    }
    if written || w.kind == Kind::Analog {
        v.push(("Boldness", Value::Pick(&mut w.weight)));
    }
    if matches!(w.kind, Kind::Text | Kind::Command | Kind::Button | Kind::Player | Kind::Todo | Kind::Calendar) || w.kind == Kind::Meter && w.gauge == Gauge::Number {
        v.push(("Align", Value::Pick(&mut w.align)));
    }
    if !matches!(w.kind, Kind::Picture | Kind::Apps) {
        v.push(("Main color", Value::Tone(&mut w.color)));
        v.push(("Second color", Value::Tone(&mut w.color2)));
    }
    if written && !sheet {
        v.push(("Text shadow", Value::Flag(&mut w.shadow)));
    }
    v.push(("Visibility", percent(&mut w.alpha, 0.1)));
    v.push(("Background", Value::Pick(&mut w.sheet)));
    if sheet {
        v.push(("Background color", Value::Tone(&mut w.sheet_color)));
        v.push(("Background opacity", percent(&mut w.opacity, 0.0)));
    }
    if sheet || matches!(w.kind, Kind::Picture | Kind::Shape | Kind::Visualizer | Kind::Meter | Kind::Player | Kind::Button) {
        v.push(("Corner radius", px(&mut w.radius, 0.0, 300.0, 1.0)));
    }
    v.push(("Padding", px(&mut w.padding, 0.0, 80.0, 1.0)));
    v
}

fn place(w: &mut Widget) -> Vec<Row<'_>> {
    let px = |v, min, max, step| Value::Float(v, Range(min, max, step), Unit::Px);
    fn percent(v: &mut f32) -> Value<'_> {
        Value::Float(v, Range(0.0, 1.0, 0.005), Unit::Percent)
    }
    let mut v: Vec<Row> = vec![("Left to right", percent(&mut w.x)), ("Top to bottom", percent(&mut w.y))];
    if !super::widget::scalable(w.kind) {
        v.push(("Width", px(&mut w.w, 20.0, 2000.0, 5.0)));
        if w.kind != Kind::Todo {
            v.push(("Height", px(&mut w.h, 2.0, 1200.0, 2.0)));
        }
    }
    v.extend([
        ("Turn", Value::Float(&mut w.tilt, Range(-180.0, 180.0, 1.0), Unit::Degrees)),
        ("Layer", Value::Pick(&mut w.layer)),
        ("Show", Value::Pick(&mut w.when)),
        ("Lock in place", Value::Flag(&mut w.locked)),
    ]);
    let moves = !matches!(w.idle, Idle::Still | Idle::Beat);
    v.push(("Own motion", Value::Pick(&mut w.idle)));
    if moves {
        v.push(("Motion speed", Value::Float(&mut w.pace, Range(0.1, 5.0, 0.1), Unit::Times)));
    }
    v
}
