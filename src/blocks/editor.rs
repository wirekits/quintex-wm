//! Редактор: окно по центру экрана для настройки текущего пресета мышью.
//! Каждое изменение сразу уходит в `Action::SavePreset`, поэтому результат виден вживую.
//! Цифры переключают вкладки, Esc закрывает. Строки настроек описаны в `fields`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::fields::{fields, Do, More, Page, Part, Range, Unit, Value};
use super::widget;
use super::query::Query;
use super::toast::Toast;
use crate::block::{Action, Block, Ctx, Event, Key};
use crate::draw::{glyph, Area, Canvas, Fonts, Weight};
use crate::layout::{self, Splits};
use crate::motion::{self, Tweens};
use crate::palette::{contrast, readable, Palette, Rgb};
use crate::preset::{self, Align, BarStyle, Choice, Colors, Gauge, Preset, Style, Surface, Tone, Vertical, WidgetKind, MAX_WIDGETS};
use crate::template::OFFERED;
use crate::text;

const W: f32 = 880.0;
const H: f32 = 660.0;
const SIDE: f32 = 190.0;
/// Левый край и ширина содержимого справа от вкладок.
const LEFT: f32 = SIDE + 22.0;
const WIDE: f32 = W - LEFT - 22.0;
const TOP: f32 = 66.0;
const ROW: f32 = 41.0;
/// Строка текста в поле ввода и его шрифт.
const LINE: f32 = 19.0;
const TYPE: f32 = 13.5;
/// Ширина переключателя вариантов и дорожки ползунка в правой части строки.
const PICKS: f32 = 412.0;
const TRACK: f32 = 250.0;
/// Кнопки с переменными под полем: сколько в ряду и высота всех рядов.
const VARS: usize = 8;
const VARS_H: f32 = OFFERED.len().div_ceil(VARS) as f32 * 27.0 + 4.0;
/// Сколько рядов карточек пресетов и строк списка виджетов помещается.
const CARD_ROWS: usize = 4;
const LISTED: usize = 7;
/// Где показываются сообщения.
const ROOM: Area = Area { x: LEFT, y: TOP, w: WIDE, h: H - TOP - 18.0 };
/// Окошко выбора из длинного списка: два столбца.
const POPUP: Area = Area { x: LEFT, y: TOP, w: WIDE, h: H - TOP - 20.0 };
/// Значок программы в списке выбора.
const LIST_ICON: f32 = 24.0;
const OPTIONS: usize = 14;
/// Готовые цвета виджета вдобавок к цветам темы.
const PAINTS: [&str; 6] = ["#ffffff", "#000000", "#ff5f6d", "#ffd24f", "#5cff8f", "#4f9dff"];

#[derive(Default, Debug, Clone, Copy, PartialEq, Hash)]
enum Tab {
    #[default]
    Presets,
    Blocks,
    Colors,
    Widgets,
    Section(Part),
}

impl Tab {
    /// Порядок в столбце слева: с какой стороны приезжает вкладка.
    fn rank(self) -> usize {
        match self {
            Tab::Presets => 0,
            Tab::Colors => 1,
            Tab::Section(Part::Style) => 2,
            Tab::Section(Part::Motion) => 3,
            Tab::Section(Part::Windows) => 4,
            Tab::Section(Part::Tiling) => 5,
            Tab::Widgets | Tab::Section(Part::Widget(..)) => 6,
            Tab::Blocks => 7,
            Tab::Section(part) => 8 + BLOCKS.iter().position(|b| *b == part).unwrap_or(BLOCKS.len()),
        }
    }
}

const BLOCKS: [Part; 5] = [Part::Island, Part::Bar, Part::Dock, Part::Launcher, Part::Clock];

impl Part {
    fn title(self) -> &'static str {
        match self {
            Part::Style => "Style",
            Part::Motion => "Motion",
            Part::Windows => "Windows",
            Part::Tiling => "Tiling",
            Part::Island => "Island",
            Part::Bar => "Bar",
            Part::Dock => "Dock",
            Part::Launcher => "Launcher",
            Part::Clock => "Desktop clock",
            Part::General => "General",
            Part::Widget(..) => "Widget",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Part::Style | Part::Motion | Part::Windows | Part::Tiling | Part::General | Part::Widget(..) => "",
            Part::Island => "Pill at the top: clock, music or system load",
            Part::Bar => "Strip of modules along the top edge",
            Part::Dock => "App icons at the bottom",
            Part::Launcher => "Search and launch apps",
            Part::Clock => "Big digits on the wallpaper, behind your windows",
        }
    }

    fn enabled(self, p: &Preset) -> bool {
        match self {
            Part::Style | Part::Motion | Part::Windows | Part::Tiling | Part::General => true,
            Part::Widget(i, _) => i < p.widgets.len(),
            Part::Island => p.island.is_some(),
            Part::Bar => p.bar.is_some(),
            Part::Dock => p.dock.is_some(),
            Part::Launcher => p.launcher.is_some(),
            Part::Clock => p.clock.is_some(),
        }
    }

    /// Выключает блок, откладывая его настройки в `stash`, или включает обратно.
    fn toggle(self, p: &mut Preset, stash: &mut Preset) {
        fn flip<T: Default>(live: &mut Option<T>, saved: &mut Option<T>) {
            match live.take() {
                Some(v) => *saved = Some(v),
                None => *live = Some(saved.take().unwrap_or_default()),
            }
        }
        match self {
            Part::Style | Part::Motion | Part::Windows | Part::Tiling | Part::General | Part::Widget(..) => {}
            Part::Island => flip(&mut p.island, &mut stash.island),
            Part::Bar => flip(&mut p.bar, &mut stash.bar),
            Part::Dock => flip(&mut p.dock, &mut stash.dock),
            Part::Launcher => flip(&mut p.launcher, &mut stash.launcher),
            Part::Clock => flip(&mut p.clock, &mut stash.clock),
        }
    }
}

/// Пресет, в котором строка `row` изменена. None — ничего не поменялось.
fn edited(preset: &Preset, part: Part, row: usize, change: impl FnOnce(&mut Value)) -> Option<Preset> {
    let mut p = preset.clone();
    change(&mut fields(&mut p, part).into_iter().nth(row)?.1);
    p.clamp();
    (p != *preset).then_some(p)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Hash)]
enum Channel {
    #[default]
    Accent,
    Accent2,
    Background,
    Text,
}

const CHANNELS: [(Channel, &str, [&str; 8]); 4] = [
    (Channel::Accent, "Accent", ["#8b7cff", "#4f9dff", "#22d3c5", "#5cff8f", "#ffd24f", "#ff8a4f", "#ff5f6d", "#ff4fa3"]),
    (Channel::Accent2, "Second accent", ["#c86bff", "#36c5ff", "#7dffcf", "#d2ff5c", "#ff9f43", "#ff5c8a", "#ff6bd6", "#ffffff"]),
    (Channel::Background, "Background", ["#0e0e12", "#101828", "#0b0f0c", "#1a1020", "#1f1410", "#2b2d33", "#d9dbe3", "#f4f4f7"]),
    (Channel::Text, "Text", ["#ffffff", "#e8e8f0", "#d8ffe4", "#d6e6ff", "#ffe9d2", "#ffd9ec", "#b9b9c4", "#14141a"]),
];

impl Channel {
    fn slot(self, c: &mut Colors) -> &mut Option<String> {
        match self {
            Channel::Accent => &mut c.accent,
            Channel::Accent2 => &mut c.accent2,
            Channel::Background => &mut c.background,
            Channel::Text => &mut c.text,
        }
    }

    fn get(self, c: &Colors) -> Option<&str> {
        match self {
            Channel::Accent => c.accent.as_deref(),
            Channel::Accent2 => c.accent2.as_deref(),
            Channel::Background => c.background.as_deref(),
            Channel::Text => c.text.as_deref(),
        }
    }

    /// Цвет, который сейчас на экране.
    fn shown(self, p: Palette) -> Rgb {
        match self {
            Channel::Accent => p.accent,
            Channel::Accent2 => p.accent2,
            Channel::Background => p.background,
            Channel::Text => p.text,
        }
    }
}

/// Готовые темы: фон, акцент, второй акцент, текст. Первая — цвета из обоев.
const THEMES: [(&str, [&str; 4]); 16] = [
    ("Wallpaper", [""; 4]),
    ("Catppuccin", ["#1e1e2e", "#cba6f7", "#89b4fa", "#cdd6f4"]),
    ("Latte", ["#eff1f5", "#8839ef", "#1e66f5", "#4c4f69"]),
    ("Tokyo Night", ["#1a1b26", "#7aa2f7", "#bb9af7", "#c0caf5"]),
    ("Gruvbox", ["#282828", "#fe8019", "#fabd2f", "#ebdbb2"]),
    ("Nord", ["#2e3440", "#88c0d0", "#81a1c1", "#eceff4"]),
    ("Dracula", ["#282a36", "#bd93f9", "#ff79c6", "#f8f8f2"]),
    ("Rosé Pine", ["#191724", "#ebbcba", "#c4a7e7", "#e0def4"]),
    ("Everforest", ["#2d353b", "#a7c080", "#83c092", "#d3c6aa"]),
    ("Kanagawa", ["#1f1f28", "#7e9cd8", "#957fb8", "#dcd7ba"]),
    ("Solarized", ["#002b36", "#268bd2", "#2aa198", "#eee8d5"]),
    ("One Dark", ["#282c34", "#61afef", "#c678dd", "#dcdfe4"]),
    ("Monokai", ["#272822", "#f92672", "#a6e22e", "#f8f8f2"]),
    ("Cyberpunk", ["#0b0a16", "#ff2a6d", "#05d9e8", "#d1f7ff"]),
    ("Matrix", ["#0b0f0c", "#5cff8f", "#22d3c5", "#d8ffe4"]),
    ("Monochrome", ["#111111", "#ffffff", "#8a8a8a", "#f2f2f2"]),
];

fn theme(i: usize) -> Colors {
    let [background, accent, accent2, text] = THEMES[i].1.map(|c| (!c.is_empty()).then(|| c.to_string()));
    Colors { background, accent, accent2, text }
}

#[derive(Debug, Clone, Copy, PartialEq, Hash)]
enum Hit {
    Tab(Tab),
    Close,
    Minimize,
    Undo,
    Scratch,
    /// Выйти из программы.
    Quit,
    /// Копия текущего пресета под новым именем.
    Fork,
    Card(usize),
    Block(Part),
    Theme(usize),
    /// Название цвета: дальше его крутят ползунки.
    Channel(Channel),
    /// None — «из обоев».
    Color(Channel, Option<&'static str>),
    /// Код цвета: его можно вписать.
    Hex(Channel),
    /// Оттенок, насыщенность, яркость.
    Tone(usize),
    /// Дорожка ползунка.
    Slider(usize),
    Switch(usize),
    Pick(usize, usize),
    /// Предыдущий или следующий вариант длинного списка.
    Arrow(usize, bool),
    /// Весь список сразу.
    Choose(usize),
    Field(usize),
    /// Вставить переменную в поле.
    Var(usize, usize),
    Swatch(usize, usize),
    Do(Do),
    /// Остальная часть строки: цель для колеса и подсветки.
    Row(usize),

    /// Заготовка нового виджета.
    Add(usize),
    Open(usize),
    Copy(usize),
    Remove(usize),
    Raise(usize),
    Lower(usize),
    Page(Page),
    Back,

    /// Строка в окошке выбора, само окошко и всё вокруг него.
    Option(usize),
    Popup,
    Dismiss,

    /// Сообщение внизу: щелчок его убирает.
    Toast,
}

fn tabs(p: &Preset) -> Vec<Tab> {
    let mut v = vec![Tab::Presets, Tab::Colors, Tab::Section(Part::Style), Tab::Section(Part::Motion), Tab::Section(Part::Windows), Tab::Section(Part::Tiling), Tab::Widgets, Tab::Blocks];
    v.extend(BLOCKS.into_iter().filter(|part| part.enabled(p)).map(Tab::Section));
    v.push(Tab::Section(Part::General));
    v
}

fn height(v: &Value) -> f32 {
    match v {
        Value::Text(_, _, lines, more) => (if *lines > 1 { *lines as f32 * LINE + 22.0 } else { ROW }) + if *more == More::Vars { VARS_H } else { 0.0 },
        _ => ROW,
    }
}

/// Строки вкладки сверху вниз вместе с местом каждой.
fn rows(p: &mut Preset, part: Part) -> Vec<(Area, &'static str, Value<'_>)> {
    let mut y = TOP;
    let place = |(label, value)| {
        let h = height(&value);
        y += h;
        (Area::new(LEFT, y - h, WIDE, h - 4.0), label, value)
    };
    fields(p, part).into_iter().map(place).collect()
}

fn track(r: Area) -> Area {
    Area::new(r.x + r.w - 78.0 - TRACK, r.y, TRACK, r.h)
}

fn segments(r: Area, count: usize) -> Vec<Area> {
    let w = (PICKS / count as f32).min(124.0);
    let left = r.x + r.w - 6.0 - w * count as f32;
    (0..count).map(|i| Area::new(left + i as f32 * w, r.y + 5.0, w, r.h - 10.0)).collect()
}

/// Стрелки по краям и название между ними.
fn arrows(r: Area) -> [Area; 3] {
    let y = r.y + 4.0;
    [Area::new(r.x + r.w - 266.0, y, 30.0, 29.0), Area::new(r.x + r.w - 232.0, y, 192.0, 29.0), Area::new(r.x + r.w - 36.0, y, 30.0, 29.0)]
}

fn field(r: Area, lines: usize) -> Area {
    Area::new(r.x + r.w - 6.0 - PICKS, r.y + 5.0, PICKS, if lines > 1 { lines as f32 * LINE + 8.0 } else { ROW - 14.0 })
}

/// Кнопка «выбрать приложение» в конце поля; само поле тогда короче.
fn picker(r: Area) -> [Area; 2] {
    let a = field(r, 1);
    [Area { w: a.w - 84.0, ..a }, Area { x: a.x + a.w - 78.0, w: 78.0, ..a }]
}

fn var(r: Area, i: usize) -> Area {
    let w = (r.w - 20.0 - (VARS - 1) as f32 * 5.0) / VARS as f32;
    Area::new(r.x + 10.0 + (i % VARS) as f32 * (w + 5.0), r.y + r.h - VARS_H + 4.0 + (i / VARS) as f32 * 27.0, w, 22.0)
}

/// Образцы: пять цветов темы, готовые и поле с кодом последним.
fn swatches(r: Area) -> Vec<Area> {
    let all = Tone::THEME.len() + PAINTS.len();
    let box_ = Area::new(r.x + r.w - 90.0, r.y + 5.0, 84.0, r.h - 10.0);
    let left = box_.x - 18.0 - all as f32 * 28.0;
    let spot = |i: usize| Area::new(left + i as f32 * 28.0 + if i < Tone::THEME.len() { 0.0 } else { 8.0 }, r.y + (r.h - 24.0) / 2.0, 24.0, 24.0);
    (0..all).map(spot).chain([box_]).collect()
}

fn button(r: Area) -> Area {
    Area::new(r.x + r.w - 122.0, r.y + 5.0, 116.0, r.h - 10.0)
}

fn block_area(i: usize) -> Area {
    Area::new(LEFT, TOP + i as f32 * 72.0, WIDE, 64.0)
}

fn card_area(i: usize) -> Area {
    let w = (WIDE - 24.0) / 3.0;
    Area::new(LEFT + (i % 3) as f32 * (w + 12.0), TOP + (i / 3) as f32 * 144.0, w, 134.0)
}

fn theme_area(i: usize) -> Area {
    let w = (WIDE - 24.0) / 4.0;
    Area::new(LEFT + (i % 4) as f32 * (w + 8.0), TOP + (i / 4) as f32 * 56.0, w, 48.0)
}

fn channel_y(i: usize) -> f32 {
    TOP + 236.0 + i as f32 * 42.0
}

fn hex_area(i: usize) -> Area {
    Area::new(LEFT + WIDE - 84.0, channel_y(i) + 3.0, 84.0, 27.0)
}

fn tone_area(k: usize) -> Area {
    Area::new(LEFT + 122.0, TOP + 420.0 + k as f32 * 36.0, WIDE - 122.0 - 60.0, 28.0)
}

/// Заготовка в галерее виджетов.
fn sample_area(i: usize) -> Area {
    let w = (WIDE - 32.0) / 5.0;
    Area::new(LEFT + (i % 5) as f32 * (w + 8.0), TOP + (i / 5) as f32 * 62.0, w, 54.0)
}

fn listed_area(i: usize) -> Area {
    Area::new(LEFT, 348.0 + i as f32 * 38.0, WIDE, 34.0)
}

fn option_area(i: usize) -> Area {
    let w = (POPUP.w - 30.0) / 2.0;
    Area::new(POPUP.x + 10.0 + (i % 2) as f32 * (w + 10.0), POPUP.y + 54.0 + (i / 2) as f32 * 36.0, w, 33.0)
}

/// Кнопки под настройками виджета.
fn tools(i: usize) -> [(Area, Hit, &'static str); 4] {
    let at = |k: usize| Area::new(LEFT + k as f32 * 118.0, H - 50.0, 110.0, 32.0);
    [
        (at(0), Hit::Copy(i), "Duplicate"),
        (at(1), Hit::Raise(i), "Forward"),
        (at(2), Hit::Lower(i), "Backward"),
        (at(3), Hit::Remove(i), "Delete"),
    ]
}

/// Цвета самого редактора: он остаётся читаемым при любых выбранных.
fn ui(mut p: Palette) -> Palette {
    if contrast(p.text, p.background) < 4.0 {
        p.text = readable(p.background);
    }
    p.muted = p.text.mix(p.background, 0.35);
    p
}

fn centered(cv: &mut Canvas, text: &str, a: Area, size: f32, weight: Weight, c: Rgb, alpha: f32) {
    let w = cv.width(weight, text, size);
    cv.text(text, a.x + (a.w - w) / 2.0, a.y + a.h / 2.0 + size * 0.36, size, weight, c, alpha);
}

/// Надпись, которая на `on` из 1 стала выбранной: цвет и жирность перетекают наложением.
#[allow(clippy::too_many_arguments)]
fn blended(cv: &mut Canvas, pal: Palette, text: &str, a: Area, left: Option<f32>, size: f32, off: Weight, on: f32) {
    for (weight, ink, alpha) in [(off, pal.text, 1.0 - on), (Weight::Bold, readable(pal.accent), on)] {
        if alpha > 0.01 {
            let text = cv.fit(weight, text, size, a.w - if left.is_some() { 20.0 } else { 6.0 });
            match left {
                Some(x) => cv.text(&text, x, a.y + a.h / 2.0 + size * 0.36, size, weight, ink, alpha),
                None => centered(cv, &text, a, size, weight, ink, alpha),
            }
        }
    }
}

/// Подсветка под мышью и нажатие, 0..1.
type Feel = (f32, f32);

/// Кнопка-чип: выбранная залита акцентом. Под нажатием чуть сжимается.
fn chip(cv: &mut Canvas, pal: Palette, a: Area, text: &str, on: f32, (hot, down): Feel) {
    let back = a.inset(1.5 * down);
    cv.rect(back, 9.0, pal.text, (0.09 + 0.09 * hot + 0.05 * down) * (1.0 - on));
    cv.rect(back, 9.0, pal.accent, on);
    blended(cv, pal, text, a, None, 13.0, Weight::Bold, on);
}

fn switch(cv: &mut Canvas, pal: Palette, right: f32, cy: f32, on: f32) {
    let track = Area::new(right - 46.0, cy - 12.0, 46.0, 24.0);
    let k = on.clamp(0.0, 1.0);
    cv.rect(track, 12.0, pal.text, 0.18 * (1.0 - k));
    cv.rect(track, 12.0, pal.accent, k);
    // На ходу ручка вытягивается.
    let (x, wide) = (track.x + 12.0 + 22.0 * on.clamp(-0.05, 1.05), 5.0 * (k * (1.0 - k) * 4.0));
    cv.rect(Area::new(x - 9.0 - wide / 2.0, cy - 9.0, 18.0 + wide, 18.0), 9.0, pal.text.mix(readable(pal.accent), k), 0.75 + 0.25 * k);
}

/// Ручка ползунка; `held` 0..1 — насколько за неё взялись.
fn knob(cv: &mut Canvas, x: f32, cy: f32, color: Rgb, held: f32) {
    cv.circle(x, cy + 0.5, 9.0 + 1.5 * held, Rgb(0, 0, 0), 0.28);
    cv.circle(x, cy, 8.0 + 1.5 * held, Rgb(255, 255, 255), 1.0);
    cv.circle(x, cy, 5.0 + 0.5 * held, color, 1.0);
}

/// Что видно в поле ввода: начало каждой строки в тексте и видимый кусок. Каретка всегда на виду.
fn view(fonts: &Fonts, text: &str, caret: Option<usize>, lines: usize, max: f32) -> Vec<(usize, String)> {
    let wide = |c: char| fonts.width(Weight::Regular, c.encode_utf8(&mut [0; 4]), TYPE);
    let mut at = 0;
    let all: Vec<(usize, &str)> = text
        .split('\n')
        .map(|l| {
            at += l.len() + 1;
            (at - l.len() - 1, l)
        })
        .collect();
    let line = caret.map_or(0, |c| all.iter().rposition(|l| l.0 <= c).unwrap_or(0));
    let first = (line + 1).saturating_sub(lines);
    let cut = |(i, (start, l)): (usize, (usize, &str))| {
        let mut from = 0;
        if let Some(c) = caret.filter(|_| i == line) {
            let mut w = 0.0;
            for (k, ch) in l[..c - start].char_indices().rev() {
                w += wide(ch);
                if w > max - 4.0 {
                    break;
                }
                from = k;
            }
        }
        let mut w = 0.0;
        let end = l[from..].char_indices().find_map(|(k, ch)| {
            w += wide(ch);
            (w > max).then_some(from + k)
        });
        (start + from, l[from..end.unwrap_or(l.len())].to_string())
    };
    all.into_iter().enumerate().skip(first).take(lines).map(cut).collect()
}

/// Место в тексте под курсором мыши.
fn caret_at(fonts: &Fonts, text: &str, caret: Option<usize>, lines: usize, a: Area, (x, y): (f32, f32)) -> usize {
    let shown = view(fonts, text, caret, lines, a.w - 20.0);
    let row = (((y - a.y - 4.0) / LINE).max(0.0) as usize).min(shown.len() - 1);
    let (start, line) = &shown[row];
    let mut at = a.x + 10.0;
    for (k, c) in line.char_indices() {
        let w = fonts.width(Weight::Regular, c.encode_utf8(&mut [0; 4]), TYPE);
        if x < at + w / 2.0 {
            return start + k;
        }
        at += w;
    }
    start + line.len()
}

fn draw_field(cv: &mut Canvas, (fonts, moves): (&Fonts, &Tweens), pal: Palette, a: Area, lines: usize, text: &str, hint: &str, typing: Option<(usize, bool)>, hot: bool) {
    let (caret, all) = (typing.map(|t| t.0), typing.is_some_and(|t| t.1));
    let key = (a.x as i32, a.y as i32);
    let (lit, focus) = (moves.lit((key, "field"), hot || caret.is_some()), moves.lit((key, "focus"), caret.is_some()));
    let chosen = moves.lit((key, "all"), all);
    cv.rect(a, 8.0, pal.text, 0.08 + 0.05 * lit);
    if focus > 0.0 {
        cv.outline(a, 8.0, 1.5, pal.accent, pal.accent2, focus);
    }
    let top = if lines > 1 { a.y + 4.0 } else { a.y + (a.h - LINE) / 2.0 };
    if text.is_empty() {
        cv.text(&cv.fit(Weight::Regular, hint, TYPE, a.w - 20.0), a.x + 10.0, top + 14.5, TYPE, Weight::Regular, pal.text, 0.45);
    }
    for (i, (start, line)) in view(fonts, text, caret, lines, a.w - 20.0).into_iter().enumerate() {
        let y = top + i as f32 * LINE;
        if chosen > 0.0 {
            let w = cv.width(Weight::Regular, &line, TYPE);
            cv.rect(Area::new(a.x + 8.0, y, w + 4.0, LINE), 3.0, pal.accent, 0.38 * chosen);
        }
        cv.text(&line, a.x + 10.0, y + 14.5, TYPE, Weight::Regular, pal.text, 1.0);
        if let Some(c) = caret.filter(|c| !all && (start..=start + line.len()).contains(c)) {
            let x = a.x + 10.0 + cv.width(Weight::Regular, &line[..c - start], TYPE);
            let (x, y) = (moves.to("caret x", x, 0.03, 0.3), moves.to("caret y", y, 0.03, 0.3));
            cv.rect(Area::new(x, y + 1.0, 1.5, LINE - 2.0), 0.7, pal.accent.mix(pal.text, 0.4), 1.0);
        }
    }
}

/// Список, прокрученный на `at` рядов: пока едет, показываем на ряд больше и обрезаем по краям области.
fn scrolled(cv: &mut Canvas, a: Area, at: f32, draw: impl FnOnce(&mut Canvas, std::ops::Range<usize>), rows: usize) {
    let first = at.max(0.0).floor() as usize;
    if at.fract() == 0.0 {
        draw(cv, first..first + rows);
    } else {
        cv.layer(a, (0.0, 0.0), 1.0, |cv| draw(cv, first..first + rows + 1));
    }
}

/// Значок вида для списков.
fn mark(w: &preset::Widget) -> &'static str {
    match w.kind {
        WidgetKind::Text => "typography",
        WidgetKind::Analog => "clock-hour-4",
        WidgetKind::Calendar => "calendar",
        WidgetKind::Meter if matches!(w.gauge, Gauge::Ring | Gauge::Arc) => "chart-donut",
        WidgetKind::Meter if w.gauge == Gauge::Graph => "activity",
        WidgetKind::Meter => "chart-bar",
        WidgetKind::Player => "music",
        WidgetKind::Visualizer => "wave-sine",
        WidgetKind::Weather => "cloud",
        WidgetKind::Todo => "list-check",
        WidgetKind::Picture => "photo",
        WidgetKind::Button => "click",
        WidgetKind::Apps => "apps",
        WidgetKind::Shape => "square",
        WidgetKind::Timer => "hourglass",
        WidgetKind::Command => "terminal-2",
    }
}

fn title_of(ctx: &Ctx, w: &preset::Widget) -> String {
    match w.kind {
        WidgetKind::Text | WidgetKind::Button => {
            let text = crate::template::render(&w.text, ctx.info).replace('*', "");
            text.split('\n').find(|l| !l.trim().is_empty()).unwrap_or(w.kind.titles()[w.kind.index()]).trim().into()
        }
        WidgetKind::Meter => format!("{} · {}", w.metric.titles()[w.metric.index()], w.gauge.titles()[w.gauge.index()]),
        WidgetKind::Weather | WidgetKind::Command if !w.text.is_empty() => format!("{} · {}", w.kind.titles()[w.kind.index()], w.text),
        _ => w.kind.titles()[w.kind.index()].into(),
    }
}

/// Пояснение под настройками виджета.
fn advice(kind: WidgetKind) -> &'static str {
    match kind {
        WidgetKind::Text => "Words between *stars* take the second color. Anything in {braces} updates by itself.",
        WidgetKind::Button => "Words in {braces} update by themselves. Leave the text empty to show the name of the app.",
        WidgetKind::Weather => "The forecast comes from open-meteo.com. Only the name of the city is sent there.",
        WidgetKind::Picture => "GIFs play by themselves. Point it at a folder to get a slideshow.",
        WidgetKind::Todo => "Click a task on the desktop to mark it done.",
        WidgetKind::Timer => "Click the timer to start or pause it, scroll over it to change the minutes.",
        WidgetKind::Command => "Shows what the command prints. Presets from other people run nothing until you allow it here.",
        _ => "",
    }
}

/// Уменьшенный рабочий стол с блоками пресета.
fn miniature(cv: &mut Canvas, a: Area, p: &Preset) {
    let pal = p.palette(cv.wallpaper());
    let before = cv.restyle(p.style);
    cv.gradient(a, 10.0, (pal.accent.mix(pal.background, 0.62), 1.0), (pal.accent2.mix(pal.background, 0.86), 1.0));
    let mut top = a.y + 5.0;
    if let Some(b) = &p.bar {
        let edge = if b.margin > 0.0 { 5.0 } else { 1.0 };
        let y = a.y + edge;
        let pieces: &[(f32, f32)] = if b.style == BarStyle::Islands { &[(0.0, 0.2), (0.36, 0.28), (0.76, 0.24)] } else { &[(0.0, 1.0)] };
        let span = a.w - 2.0 * edge;
        for &(from, part) in pieces {
            let r = Area::new(a.x + edge + span * from, y, span * part, 9.0);
            if b.style != BarStyle::Clear {
                cv.glass(r, (b.radius * 0.35).min(4.5), pal, b.opacity.max(0.4));
            }
            cv.rect(Area::new(r.x + 5.0, y + 3.5, r.w * 0.22, 2.0), 1.0, pal.text, 0.8);
        }
        top = y + 13.0;
    }
    let along = |align: Align, w: f32| match align {
        Align::Left => a.x + 6.0,
        Align::Center => a.x + (a.w - w) / 2.0,
        Align::Right => a.x + a.w - 6.0 - w,
    };
    if let Some(i) = &p.island {
        let r = Area::new(along(i.align, 48.0), top, 48.0, 10.0);
        cv.glass(r, 5.0, pal, i.opacity.max(0.4));
        cv.rect(Area::new(r.x + 14.0, r.y + 4.0, 20.0, 2.0), 1.0, pal.text, 0.9);
    }
    if let Some(c) = &p.clock {
        let y = match c.vertical {
            Vertical::Top => a.y + a.h * 0.36,
            Vertical::Middle => a.y + a.h * 0.58,
            Vertical::Bottom => a.y + a.h * 0.74,
        };
        let w = cv.width(Weight::Bold, "12:45", 20.0);
        cv.text("12:45", along(c.horizontal, w), y, 20.0, Weight::Bold, pal.text, 0.95);
    }
    if let Some(d) = &p.dock {
        let size = (d.icon_size * 0.2).clamp(6.0, 11.0);
        let (step, count) = (size + 3.0, 6.0);
        let w = if d.wide { a.w - 4.0 } else { count * step + 7.0 };
        let r = Area::new(if d.wide { a.x + 2.0 } else { along(d.align, w) }, a.y + a.h - size - 11.0, w, size + 8.0);
        cv.glass(r, (d.radius * 0.35).min(r.h / 2.0), pal, d.opacity.max(0.3));
        let from = if d.wide { along(d.align, count * step) } else { r.x + 5.0 };
        for i in 0..count as usize {
            let color = [pal.accent, pal.accent2, pal.text][i % 3];
            cv.rect(Area::new(from + i as f32 * step, r.y + 4.0, size, size), size * 0.28, color, 0.9);
        }
    }
    for w in &p.widgets {
        let k = a.w / 1920.0;
        let (width, tall) = if widget::scalable(w.kind) { (w.size * k * 5.0, w.size * k * 1.6) } else { (w.w * k, w.h * k) };
        let (width, tall) = (width.clamp(6.0, a.w), tall.clamp(4.0, a.h));
        let r = Area::new(a.x + (a.w - width) * w.x, a.y + (a.h - tall) * w.y, width, tall);
        let (main, second) = (w.color.of(pal), w.color2.of(pal));
        match w.kind {
            WidgetKind::Text if w.text.contains("{time") => cv.centered("12:45", r.center().0, r.center().1, (w.size * k * 1.3).clamp(6.0, 34.0), Weight::Bold, main, w.alpha),
            WidgetKind::Shape => cv.blend(r, w.radius * k, main, second, w.alpha),
            WidgetKind::Visualizer => {
                let step = r.w / 14.0;
                for i in 0..14 {
                    let h = r.h * [0.4, 0.9, 0.6, 1.0, 0.5, 0.7, 0.3][i % 7];
                    cv.rect(Area::new(r.x + i as f32 * step, r.y + r.h - h, (step - 1.0).max(0.8), h), 0.5, main.mix(second, i as f32 / 13.0), w.alpha);
                }
            }
            WidgetKind::Meter if matches!(w.gauge, Gauge::Ring | Gauge::Arc) => {
                let side = r.w.min(r.h) / 2.0;
                cv.arc(r.center().0, r.center().1, side, (side * 0.3).max(1.0), 0.65, second, w.alpha);
            }
            WidgetKind::Analog => cv.arc(r.center().0, r.center().1, r.w.min(r.h) / 2.0, 1.2, 1.0, main, w.alpha),
            _ => {
                if w.sheet != preset::Sheet::Off {
                    cv.rect(r, (w.radius * k * 1.5).min(r.h / 2.0), w.sheet_color.of(pal), w.opacity.max(0.5));
                }
                let line = Area::new(r.x + r.w * 0.15, r.y + r.h * 0.35, r.w * 0.7, (r.h * 0.16).clamp(1.0, 3.0));
                cv.rect(line, 1.0, main, 0.85 * w.alpha);
                cv.rect(Area { y: r.y + r.h * 0.6, w: line.w * 0.6, ..line }, 1.0, second, 0.85 * w.alpha);
            }
        }
    }
    cv.restyle(before);
    cv.border(a, 10.0, Rgb(255, 255, 255), 0.18, 0.06);
}

/// Окна на картинке вкладки Tiling, пока раскладка выключена: как попало, в долях экрана.
const SCATTERED: [[f32; 4]; 5] = [[0.05, 0.09, 0.47, 0.56], [0.45, 0.06, 0.44, 0.46], [0.53, 0.42, 0.42, 0.50], [0.10, 0.45, 0.38, 0.46], [0.29, 0.25, 0.42, 0.47]];

/// Маленькое окно программы; у активного цветная рамка. `lift` 0..1 — насколько оно лежит поверх других.
fn tiny_window(cv: &mut Canvas, pal: Palette, a: Area, icon: Rgb, active: bool, lift: f32) {
    let r = 6.0;
    if lift > 0.0 {
        cv.shadow(a, r, 6.0, 0.30 * lift);
    }
    cv.rect(a, r, pal.background.mix(pal.text, 0.09), 1.0);
    cv.rect(Area::new(a.x + 7.0, a.y + 7.0, 7.0, 7.0), 2.2, icon, 1.0);
    let line = |cv: &mut Canvas, y: f32, part: f32, alpha: f32| cv.rect(Area::new(a.x + 7.0, a.y + y, (a.w - 14.0) * part, 3.0), 1.5, pal.text, alpha);
    cv.rect(Area::new(a.x + 18.0, a.y + 9.0, (a.w * 0.34).min(a.w - 26.0).max(0.0), 3.0), 1.5, pal.text, 0.6);
    for (i, part) in [0.86, 0.62, 0.74, 0.4].into_iter().enumerate() {
        let y = 23.0 + i as f32 * 9.0;
        if y + 10.0 < a.h {
            line(cv, y, part, 0.13);
        }
    }
    if active {
        cv.outline(a, r, 1.6, pal.accent, pal.accent2, 1.0);
    } else {
        cv.border(a, r, pal.text, 0.24, 0.10);
    }
}

/// Куда сейчас печатают.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Spot {
    Row(usize),
    Hex(Channel),
}

#[derive(Debug, Clone)]
struct Typing {
    spot: Spot,
    text: String,
    /// Байт, перед которым стоит каретка.
    caret: usize,
    lines: usize,
    /// Выделено всё.
    all: bool,
}

impl Typing {
    fn insert(&mut self, text: &str) {
        if std::mem::take(&mut self.all) {
            self.clear();
        }
        let text = if self.lines > 1 { text.to_string() } else { text.replace('\n', " ") };
        let text: String = text.chars().filter(|c| !c.is_control() || *c == '\n').take(4000usize.saturating_sub(self.text.len())).collect();
        self.text.insert_str(self.caret, &text);
        self.caret += text.len();
    }

    fn clear(&mut self) {
        self.text.clear();
        self.caret = 0;
    }

    fn before(&self) -> usize {
        self.text[..self.caret].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn after(&self) -> usize {
        self.caret + self.text[self.caret..].chars().next().map_or(0, char::len_utf8)
    }

    /// Соседняя строка, та же колонка.
    fn vertical(&mut self, down: bool) {
        let start = self.text[..self.caret].rfind('\n').map_or(0, |i| i + 1);
        let column = self.text[start..self.caret].chars().count();
        let to = if down {
            self.text[self.caret..].find('\n').map(|i| self.caret + i + 1)
        } else {
            start.checked_sub(1).map(|end| self.text[..end].rfind('\n').map_or(0, |i| i + 1))
        };
        let Some(to) = to else { return };
        let line = self.text[to..].split('\n').next().unwrap_or_default();
        self.caret = to + line.char_indices().nth(column).map_or(line.len(), |(i, _)| i);
    }

    fn key(&mut self, key: Key) {
        if self.all && !matches!(key, Key::All | Key::Paste | Key::Enter) {
            self.all = false;
            match key {
                Key::Left | Key::Up | Key::PageUp => self.caret = 0,
                Key::Right | Key::Down | Key::PageDown => self.caret = self.text.len(),
                Key::Delete | Key::Backspace { .. } => self.clear(),
                Key::Copy => self.all = crate::system::copy(&self.text),
                Key::Cut if crate::system::copy(&self.text) => self.clear(),
                _ => {}
            }
            return;
        }
        match key {
            Key::All => self.all = !self.text.is_empty(),
            Key::Left => self.caret = self.before(),
            Key::Right => self.caret = self.after(),
            Key::Up | Key::Down => self.vertical(key == Key::Down),
            Key::PageUp => self.caret = 0,
            Key::PageDown => self.caret = self.text.len(),
            Key::Delete => drop(self.text.drain(self.caret..self.after())),
            Key::Backspace { ctrl } => {
                let mut from = self.before();
                if ctrl {
                    let head = self.text[..self.caret].trim_end_matches(' ');
                    from = head.rfind([' ', '\n']).map_or(0, |i| i + 1).min(from);
                }
                self.text.drain(from..self.caret);
                self.caret = from;
            }
            Key::Paste => {
                if let Some(t) = crate::system::clipboard() {
                    self.insert(&t);
                }
            }
            Key::Enter => self.insert("\n"),
            _ => {}
        }
    }
}

/// Открытое окошко выбора.
#[derive(Default)]
struct Chooser {
    row: usize,
    label: &'static str,
    query: Query,
    list: Vec<String>,
    /// Сколько рядов прокручено.
    scroll: usize,
    /// Шрифты, которыми уже можно писать.
    ready: std::collections::HashSet<String>,
    /// Это приложения: рядом с названием нужен значок.
    apps: bool,
    fonts: bool,
}

const SYSTEM: &str = "Default";

impl Chooser {
    fn visible(&self) -> impl Iterator<Item = (usize, &String)> {
        self.list.iter().enumerate().skip(self.scroll * 2).take(OPTIONS * 2)
    }
}

#[derive(PartialEq)]
struct Seen {
    preset: Preset,
    palette: Palette,
    hover: Option<usize>,
    /// Всё остальное меняется только событиями.
    events: u64,
    cards: usize,
    info: (bool, bool, usize, usize),
}

#[derive(Default)]
pub struct Editor {
    tab: Tab,
    /// Файлы пресетов для вкладки с карточками.
    gallery: Vec<(PathBuf, Preset)>,
    /// Прокрученные ряды карточек и строки списка виджетов.
    shift: usize,
    /// Настройки выключенных блоков, пока редактор открыт.
    stash: Preset,
    /// Имя пресета, которому принадлежит `stash`.
    owner: String,
    /// «С нуля» ждёт второго клика.
    confirm: bool,
    /// Цвет под ползунками и его оттенок, насыщенность, яркость: у серого оттенок иначе потерялся бы.
    channel: Channel,
    tone: Option<(Rgb, [f32; 3])>,
    /// Ползунок, который сейчас тянут.
    grab: Option<Hit>,
    typing: Option<Typing>,
    chooser: Option<Chooser>,
    cursor: (f32, f32),
    events: u64,
    drawn: Option<Seen>,
    /// На чём держат кнопку мыши.
    down: Option<Hit>,
    moves: Tweens,
    melt: bool,
    /// Въезд новой вкладки: сколько пройдено, 0..1, и откуда.
    enter: (f32, f32, f32),
    toast: Toast,
}

impl Editor {
    /// Насколько подсвечена и нажата кнопка.
    fn feel(&self, hover: Option<Hit>, hit: Hit) -> Feel {
        let on = hover == Some(hit);
        (self.moves.lit(hit, on), self.moves.lit((hit, "down"), on && self.down == Some(hit)))
    }

    /// Положение ползунка: само доезжает до нового значения, а за мышью идёт вплотную.
    fn slid(&self, hit: Hit, t: f32) -> f32 {
        self.moves.to((self.tab, hit, "at"), t, if self.grab == Some(hit) { 0.012 } else { 0.06 }, 0.001)
    }

    fn held(&self, hover: Option<Hit>, hit: Hit) -> f32 {
        0.5 * self.moves.lit((hit, "near"), hover == Some(hit)) + 0.5 * self.moves.lit((hit, "held"), self.grab == Some(hit))
    }

    /// Пресет могли сменить снаружи: чужие отложенные настройки и пропавшие вкладки забываем.
    fn sync(&mut self, preset: &Preset) {
        if self.owner != preset.name {
            // Имя, которое сейчас печатают, — тот же пресет.
            let renaming = self.typing.as_ref().is_some_and(|t| t.text == preset.name);
            self.owner = preset.name.clone();
            if !renaming {
                self.stash = Preset::default();
                self.confirm = false;
                (self.typing, self.chooser) = (None, None);
            }
        }
        match self.tab {
            Tab::Section(part @ Part::Widget(..)) if !part.enabled(preset) => self.go(Tab::Widgets),
            Tab::Section(Part::Widget(..)) => {}
            tab if !tabs(preset).contains(&tab) => self.go(Tab::Blocks),
            _ => {}
        }
        // Значение поменяли без клавиатуры (отмена, другой пресет) — поле закрываем.
        if let (Some(Typing { spot: Spot::Row(row), text, .. }), Tab::Section(part)) = (&self.typing, self.tab) {
            let mut p = preset.clone();
            let now = fields(&mut p, part).get(*row).and_then(|(_, v)| v.words());
            if now.is_some_and(|now| now != *text) {
                self.typing = None;
            }
        }
    }

    fn go(&mut self, tab: Tab) {
        if tab != self.tab {
            // Вкладки сменяются по вертикали, а внутрь виджета и обратно — вбок.
            let page = |t: Tab| match t {
                Tab::Section(Part::Widget(_, page)) => 1 + page as i32,
                _ => 0,
            };
            let (side, down) = ((page(tab) - page(self.tab)).signum() as f32, (tab.rank() as i32 - self.tab.rank() as i32).signum() as f32);
            self.enter = (0.0, if down == 0.0 { side * 26.0 } else { 0.0 }, down * 18.0);
            self.melt = true;
        }
        self.tab = tab;
        (self.typing, self.chooser, self.shift) = (None, None, 0);
    }

    fn load_gallery(&mut self) {
        self.gallery = preset::list()
            .into_iter()
            .filter_map(|path| {
                let p = Preset::parse(&std::fs::read_to_string(&path).ok()?).ok()?;
                Some((path, p))
            })
            .collect();
        // Свои пресеты первыми.
        self.gallery.sort_by_key(|(path, _)| !path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("my-")));
    }

    /// Все кликабельные области. Первая подходящая под курсор выигрывает.
    fn layout(&self, preset: &Preset) -> Vec<(Area, Hit)> {
        let mut v: Vec<_> = self.toast.area().map(|a| (a, Hit::Toast)).into_iter().collect();
        v.extend([
            (Area::new(W - 46.0, 14.0, 30.0, 30.0), Hit::Close),
            (Area::new(W - 82.0, 14.0, 30.0, 30.0), Hit::Minimize),
        ]);
        if let Some(c) = &self.chooser {
            v.extend(c.visible().enumerate().map(|(k, (i, _))| (option_area(k), Hit::Option(i))));
            v.extend([(POPUP, Hit::Popup), (Area::new(0.0, 0.0, W, H), Hit::Dismiss)]);
            return v;
        }
        v.extend([
            (Area::new(W - 118.0, 14.0, 30.0, 30.0), Hit::Undo),
            (Area::new(18.0, H - 104.0, SIDE - 36.0, 38.0), Hit::Scratch),
            (Area::new(18.0, H - 58.0, SIDE - 36.0, 38.0), Hit::Quit),
        ]);
        let all = tabs(preset);
        // Со всеми блоками вкладок много: сдвигаем их плотнее, чтобы не задеть кнопки внизу.
        let pitch = (470.0 / all.len() as f32).min(39.0);
        for (i, t) in all.into_iter().enumerate() {
            v.push((Area::new(18.0, 76.0 + i as f32 * pitch, SIDE - 36.0, pitch - 3.0), Hit::Tab(t)));
        }
        match self.tab {
            Tab::Presets => {
                v.push((Area::new(W - 256.0, 14.0, 126.0, 30.0), Hit::Fork));
                let shown = (self.shift * 3..self.gallery.len()).take(CARD_ROWS * 3).enumerate();
                v.extend(shown.map(|(k, i)| (card_area(k), Hit::Card(i))));
            }
            Tab::Blocks => v.extend(BLOCKS.into_iter().enumerate().map(|(i, p)| (block_area(i), Hit::Block(p)))),
            Tab::Colors => {
                v.extend((0..THEMES.len()).map(|i| (theme_area(i), Hit::Theme(i))));
                for (i, (channel, _, swatches)) in CHANNELS.iter().enumerate() {
                    let y = channel_y(i);
                    v.push((Area::new(LEFT, y, 130.0, 34.0), Hit::Channel(*channel)));
                    v.push((Area::new(LEFT + 140.0, y + 2.0, 92.0, 30.0), Hit::Color(*channel, None)));
                    for (k, &hex) in swatches.iter().enumerate() {
                        v.push((Area::new(LEFT + 246.0 + k as f32 * 38.0, y + 2.0, 30.0, 30.0), Hit::Color(*channel, Some(hex))));
                    }
                    v.push((hex_area(i), Hit::Hex(*channel)));
                }
                v.extend((0..3).map(|k| (tone_area(k), Hit::Tone(k))));
            }
            Tab::Widgets => {
                v.extend((0..widget::templates().len()).map(|i| (sample_area(i), Hit::Add(i))));
                // Сверху списка тот, что на столе выше всех.
                for (k, i) in (0..preset.widgets.len()).rev().skip(self.shift).take(LISTED).enumerate() {
                    let r = listed_area(k);
                    for (n, hit) in [Hit::Remove(i), Hit::Copy(i), Hit::Lower(i), Hit::Raise(i)].into_iter().enumerate() {
                        v.push((Area::new(r.x + r.w - 34.0 - n as f32 * 32.0, r.y + 3.0, 28.0, 28.0), hit));
                    }
                    v.push((r, Hit::Open(i)));
                }
            }
            Tab::Section(part) => {
                if let Part::Widget(i, _) = part {
                    v.push((Area::new(LEFT, 14.0, 30.0, 30.0), Hit::Back));
                    for (k, page) in [Page::Content, Page::Look, Page::Place].into_iter().enumerate() {
                        v.push((Area::new(W - 394.0 + k as f32 * 88.0, 14.0, 82.0, 30.0), Hit::Page(page)));
                    }
                    v.extend(tools(i).map(|(a, hit, _)| (a, hit)));
                }
                for (row, (r, _, value)) in rows(&mut preset.clone(), part).into_iter().enumerate() {
                    match &value {
                        Value::Flag(_) => v.push((r, Hit::Switch(row))),
                        Value::Font(_) | Value::Pick(_) if value.many() => {
                            let [back, name, next] = arrows(r);
                            v.extend([(back, Hit::Arrow(row, false)), (name, Hit::Choose(row)), (next, Hit::Arrow(row, true))]);
                        }
                        Value::Pick(c) => {
                            let all = segments(r, c.titles().len());
                            v.extend(all.into_iter().enumerate().map(|(i, a)| (a, Hit::Pick(row, i))));
                        }
                        Value::Float(..) | Value::Int(..) => v.push((track(r), Hit::Slider(row))),
                        Value::Text(.., More::Apps) => {
                            let [text, pick] = picker(r);
                            v.extend([(text, Hit::Field(row)), (pick, Hit::Choose(row))]);
                        }
                        Value::Text(_, _, lines, more) => {
                            v.push((field(r, *lines), Hit::Field(row)));
                            if *more == More::Vars {
                                v.extend((0..OFFERED.len()).map(|i| (var(r, i), Hit::Var(row, i))));
                            }
                        }
                        Value::Tone(_) => {
                            let mut all = swatches(r);
                            let code = all.pop().map(|a| (a, Hit::Field(row)));
                            v.extend(all.into_iter().enumerate().map(|(i, a)| (a, Hit::Swatch(row, i))).chain(code));
                        }
                        Value::Apps(_) => v.push((field(r, 1), Hit::Choose(row))),
                        Value::Toggle(what) => v.push((r, Hit::Do(*what))),
                        Value::Button(_, what) => v.push((button(r), Hit::Do(*what))),
                        Value::Font(_) => {}
                    }
                    v.push((r, Hit::Row(row)));
                }
            }
        }
        v
    }

    /// Рядом с полем ввода: его область и текст.
    fn begin(&mut self, ctx: &Ctx, hit: Hit, at: (f32, f32)) {
        let old = self.typing.take();
        let found = match (hit, self.tab) {
            (Hit::Field(row), Tab::Section(part)) => {
                let mut p = ctx.preset.clone();
                rows(&mut p, part).into_iter().nth(row).map(|(r, _, v)| match v {
                    Value::Tone(t) => (Spot::Row(row), t.of(ctx.palette).hex(), 1, swatches(r).pop().unwrap_or(r)),
                    Value::Text(_, _, lines, more) => (Spot::Row(row), v.words().unwrap_or_default(), lines, if more == More::Apps { picker(r)[0] } else { field(r, lines) }),
                    _ => (Spot::Row(row), String::new(), 1, r),
                })
            }
            (Hit::Hex(channel), _) => {
                let i = CHANNELS.iter().position(|c| c.0 == channel).unwrap_or(0);
                Some((Spot::Hex(channel), channel.shown(ctx.palette).hex(), 1, hex_area(i)))
            }
            _ => None,
        };
        let Some((spot, text, lines, a)) = found else { return };
        let caret = old.filter(|t| t.spot == spot).map(|t| t.caret.min(text.len())).filter(|c| text.is_char_boundary(*c));
        // Код цвета вписывают целиком, поэтому каретка сразу в конце.
        let whole = text.starts_with('#') && caret.is_none();
        let caret = if whole { text.len() } else { caret_at(ctx.fonts, &text, caret, lines, a, at) };
        self.typing = Some(Typing { spot, text, caret, lines, all: false });
    }

    /// Правит набранное и сразу применяет, если вышло годное значение.
    fn typed(&mut self, preset: &Preset, change: impl FnOnce(&mut Typing)) -> Action {
        let Some(mut t) = self.typing.take() else { return Action::None };
        change(&mut t);
        let hex = || format!("#{}", t.text.trim().trim_start_matches('#'));
        let action = match (t.spot, self.tab) {
            (Spot::Row(row), Tab::Section(part)) => {
                let color = matches!(fields(&mut preset.clone(), part).get(row), Some((_, Value::Tone(_))));
                self.edit(preset, row, |v| v.write(&if color { hex() } else { t.text.clone() }))
            }
            (Spot::Hex(channel), _) => match Rgb::from_hex(&hex()) {
                Some(c) => {
                    self.channel = channel;
                    let mut p = preset.clone();
                    *channel.slot(&mut p.colors) = Some(c.hex());
                    Self::save(preset, p)
                }
                None => Action::None,
            },
            _ => Action::None,
        };
        self.typing = Some(t);
        action
    }

    fn open_chooser(&mut self, ctx: &Ctx, row: usize) {
        let Tab::Section(part) = self.tab else { return };
        let mut p = ctx.preset.clone();
        let Some((label, value)) = fields(&mut p, part).into_iter().nth(row) else { return };
        self.chooser = Some(Chooser { row, label, apps: matches!(value, Value::Apps(_) | Value::Text(..)), fonts: matches!(value, Value::Font(_)), ..Default::default() });
        self.melt = true;
        self.fill(ctx);
    }

    /// Варианты под запрос.
    fn fill(&mut self, ctx: &Ctx) {
        let (Some(c), Tab::Section(part)) = (&mut self.chooser, self.tab) else { return };
        let mut p = ctx.preset.clone();
        let Some((_, value)) = fields(&mut p, part).into_iter().nth(c.row) else { return };
        let query = c.query.text.trim().to_lowercase();
        let known = ctx.apps.list.iter().map(|a| a.name.clone());
        let fits = |n: &str| n.to_lowercase().contains(&query);
        c.list = match value {
            Value::Font(_) => std::iter::once(SYSTEM).chain(text::available().iter().map(String::as_str)).filter(|n| fits(n)).map(String::from).collect(),
            Value::Pick(v) => v.titles().iter().filter(|n| fits(n)).map(|n| n.to_string()).collect(),
            Value::Apps(names) => {
                // Выбранные сверху и в своём порядке.
                let mut all = names.get();
                let rest: Vec<String> = known.filter(|a| !all.iter().any(|n| n.eq_ignore_ascii_case(a))).collect();
                all.extend(rest);
                all.retain(|n| fits(n));
                all
            }
            _ => known.filter(|n| fits(n)).collect(),
        };
        c.scroll = 0;
    }

    fn option(&mut self, preset: &Preset, i: usize) -> Action {
        let Some(c) = &self.chooser else { return Action::None };
        let (row, Some(name)) = (c.row, c.list.get(i).cloned()) else { return Action::None };
        let mut close = true;
        let action = self.edit(preset, row, |v| match v {
            Value::Font(f) => **f = (name != SYSTEM).then_some(name),
            Value::Pick(p) => {
                if let Some(i) = p.titles().iter().position(|t| *t == name) {
                    p.set(i);
                }
            }
            Value::Apps(names) => {
                close = false;
                names.toggle(&name);
            }
            other => other.write(&name),
        });
        if close {
            (self.chooser, self.melt) = (None, true);
        }
        action
    }

    /// Подгружает значки и шрифты понемногу, чтобы окно не замирало.
    fn warm(&mut self, ctx: &Ctx) -> bool {
        let Some(c) = &mut self.chooser else { return false };
        let names = c.visible().map(|(_, n)| n);
        if c.apps {
            let missing: Vec<String> = names.filter_map(|n| ctx.apps.by_name(n)).filter(|a| !ctx.apps.has(&a.id, LIST_ICON * ctx.info.scale)).map(|a| a.id.clone()).collect();
            return !missing.is_empty() && ctx.apps.want(missing, LIST_ICON * ctx.info.scale);
        }
        if !c.fonts {
            return false;
        }
        let missing: Vec<String> = names.filter(|n| !c.ready.contains(*n)).cloned().collect();
        let started = Instant::now();
        for name in &missing {
            if started.elapsed() > Duration::from_millis(4) {
                break;
            }
            let before = ctx.fonts.choose(Some(name));
            ctx.fonts.width(Weight::Regular, "Ag 12:45", 14.0);
            ctx.fonts.restore(before);
            c.ready.insert(name.clone());
        }
        !missing.is_empty()
    }

    /// Новый виджет встаёт туда, где ещё пусто, и не под окно настроек.
    fn add(&mut self, ctx: &Ctx, sample: usize) -> Action {
        const SPOTS: [(f32, f32); 10] =
            [(0.05, 0.16), (0.95, 0.16), (0.05, 0.5), (0.95, 0.5), (0.05, 0.82), (0.95, 0.82), (0.3, 0.12), (0.7, 0.12), (0.3, 0.88), (0.7, 0.88)];
        let mut p = ctx.preset.clone();
        let Some((_, _, mut w)) = widget::templates().into_iter().nth(sample).filter(|_| p.widgets.len() < MAX_WIDGETS) else { return Action::None };
        let free = |s: &&(f32, f32)| !p.widgets.iter().any(|o| (o.x - s.0).abs() < 0.14 && (o.y - s.1).abs() < 0.14);
        let n = p.widgets.len() as f32;
        (w.x, w.y) = SPOTS.iter().find(free).copied().unwrap_or(((0.04 + n * 0.031) % 0.3, (0.1 + n * 0.047) % 0.9));
        if w.kind == WidgetKind::Apps {
            let mut often: Vec<_> = ctx.apps.list.iter().collect();
            often.sort_by_key(|a| std::cmp::Reverse(ctx.apps.launches.get(&a.id).copied().unwrap_or(0)));
            let pinned = p.dock.as_ref().map(|d| d.pinned.clone()).filter(|v| !v.is_empty());
            let names = pinned.unwrap_or_else(|| often.into_iter().map(|a| a.name.clone()).collect());
            w.text = names.into_iter().take(4).collect::<Vec<_>>().join(", ");
        }
        if w.kind == WidgetKind::Weather {
            w.text = p.widgets.iter().find(|o| o.kind == w.kind).map_or(String::new(), |o| o.text.clone());
        }
        p.widgets.push(w);
        self.go(Tab::Section(Part::Widget(p.widgets.len() - 1, Page::Content)));
        Action::SavePreset(Box::new(p))
    }

    /// Меняет местами соседей по слоям; открытая страница едет вместе с виджетом.
    fn swap(&mut self, p: &mut Preset, i: usize, other: usize) {
        if i < p.widgets.len() && other < p.widgets.len() {
            p.widgets.swap(i, other);
            if let Tab::Section(Part::Widget(at, page)) = self.tab {
                self.tab = Tab::Section(Part::Widget(if at == i { other } else if at == other { i } else { at }, page));
            }
        }
    }

    fn remove(&mut self, preset: &Preset, i: usize) -> Action {
        let mut p = preset.clone();
        if i < p.widgets.len() {
            p.widgets.remove(i);
            self.go(Tab::Widgets);
        }
        Self::save(preset, p)
    }

    fn under(&self, preset: &Preset, (x, y): (f32, f32)) -> Option<(usize, Hit)> {
        self.layout(preset).into_iter().enumerate().find(|(_, (a, _))| a.contains(x, y)).map(|(i, (_, h))| (i, h))
    }

    fn edit(&self, preset: &Preset, row: usize, change: impl FnOnce(&mut Value)) -> Action {
        let Tab::Section(part) = self.tab else { return Action::None };
        edited(preset, part, row, change).map_or(Action::None, |p| Action::SavePreset(Box::new(p)))
    }

    fn step(&self, preset: &Preset, row: usize, dir: f32) -> Action {
        self.edit(preset, row, |v| {
            if let Some((now, range)) = v.number() {
                // Мелкий шаг хорош для мыши, колесо крутит не меньше чем по 2% диапазона.
                let step = range.2.max(((range.1 - range.0) * 0.02 / range.2).round() * range.2);
                v.assign(now + step * dir);
            }
        })
    }

    fn tones(&self, color: Rgb) -> [f32; 3] {
        match self.tone {
            Some((c, t)) if c == color => t,
            _ => {
                let (h, s, l) = color.to_hsl();
                [h / 360.0, s, l]
            }
        }
    }

    /// Ставит ползунок `hit` под курсор.
    fn slide(&mut self, ctx: &Ctx, hit: Hit, x: f32) -> Action {
        match hit {
            Hit::Slider(row) => {
                let Tab::Section(part) = self.tab else { return Action::None };
                let Some(a) = rows(&mut ctx.preset.clone(), part).get(row).map(|r| track(r.0)) else { return Action::None };
                let t = ((x - a.x) / a.w).clamp(0.0, 1.0);
                self.edit(ctx.preset, row, |v| {
                    if let Some((_, Range(min, max, _))) = v.number() {
                        v.assign(min + (max - min) * t);
                    }
                })
            }
            Hit::Tone(k) => {
                let a = tone_area(k);
                let mut tone = self.tones(self.channel.shown(ctx.palette));
                tone[k] = ((x - a.x) / a.w).clamp(0.0, 1.0);
                let color = Rgb::from_hsl(tone[0] * 360.0, tone[1], tone[2]);
                self.tone = Some((color, tone));
                let mut p = ctx.preset.clone();
                *self.channel.slot(&mut p.colors) = Some(color.hex());
                Self::save(ctx.preset, p)
            }
            _ => Action::None,
        }
    }

    fn save(before: &Preset, after: Preset) -> Action {
        if after == *before {
            Action::None
        } else {
            Action::SavePreset(Box::new(after))
        }
    }

    fn click(&mut self, ctx: &Ctx, hit: Hit, at: (f32, f32)) -> Action {
        let preset = ctx.preset;
        let confirmed = std::mem::take(&mut self.confirm);
        if !matches!(hit, Hit::Field(_) | Hit::Hex(_) | Hit::Var(..)) {
            self.typing = None;
        }
        let mut p = preset.clone();
        match hit {
            Hit::Tab(t) => {
                if t == Tab::Presets && self.tab != t {
                    self.load_gallery();
                }
                self.go(t);
            }
            Hit::Close => return Action::Close,
            Hit::Minimize => return Action::Minimize,
            Hit::Undo => return Action::Undo,
            Hit::Quit => return Action::Quit,
            Hit::Fork => return Action::Fork,
            Hit::Do(what) => {
                let widget = match self.tab {
                    Tab::Section(Part::Widget(i, _)) => i,
                    _ => usize::MAX,
                };
                return match what {
                    Do::Autostart => Action::ToggleAutostart,
                    Do::Folder => Action::OpenPresetsFolder,
                    Do::Replay => Action::Replay,
                    Do::Overview => Action::Overview,
                    Do::Export => Action::Export,
                    Do::Import => Action::Import,
                    Do::Browse => Action::Browse(widget),
                    Do::Allow => match preset.widgets.get(widget).filter(|w| !w.text.trim().is_empty()) {
                        Some(w) => Action::Allow(w.text.clone()),
                        None => Action::None,
                    },
                };
            }
            Hit::Field(_) | Hit::Hex(_) => self.begin(ctx, hit, at),
            Hit::Var(row, i) => {
                let Tab::Section(part) = self.tab else { return Action::None };
                if self.typing.as_ref().is_none_or(|t| t.spot != Spot::Row(row)) {
                    // Поле ещё не открывали: дописываем в конец.
                    let (_, value) = fields(&mut p, part).swap_remove(row);
                    let Value::Text(_, _, lines, _) = value else { return Action::None };
                    let text = value.words().unwrap_or_default();
                    self.typing = Some(Typing { spot: Spot::Row(row), caret: text.len(), text, lines, all: false });
                }
                return self.typed(preset, |t| t.insert(OFFERED[i].1));
            }
            Hit::Swatch(row, i) => {
                let tone = Tone::THEME.get(i).copied().or_else(|| Rgb::from_hex(PAINTS.get(i - Tone::THEME.len())?).map(Tone::Custom));
                return self.edit(preset, row, |v| {
                    if let (Value::Tone(v), Some(tone)) = (v, tone) {
                        **v = tone;
                    }
                });
            }
            Hit::Choose(row) => self.open_chooser(ctx, row),
            Hit::Option(i) => return self.option(preset, i),
            Hit::Dismiss => (self.chooser, self.melt) = (None, true),
            Hit::Add(i) => return self.add(ctx, i),
            Hit::Open(i) => self.go(Tab::Section(Part::Widget(i, Page::Content))),
            Hit::Back => self.go(Tab::Widgets),
            Hit::Page(page) => {
                if let Tab::Section(Part::Widget(i, _)) = self.tab {
                    self.go(Tab::Section(Part::Widget(i, page)));
                }
            }
            Hit::Copy(i) => {
                if let Some(mut w) = p.widgets.get(i).cloned().filter(|_| p.widgets.len() < MAX_WIDGETS) {
                    (w.x, w.y) = ((w.x + 0.03).min(1.0), (w.y + 0.03).min(1.0));
                    p.widgets.push(w);
                    if let Tab::Section(Part::Widget(_, page)) = self.tab {
                        self.go(Tab::Section(Part::Widget(p.widgets.len() - 1, page)));
                    }
                }
            }
            Hit::Remove(i) => return self.remove(preset, i),
            Hit::Raise(i) => self.swap(&mut p, i, i + 1),
            Hit::Lower(i) => self.swap(&mut p, i, i.wrapping_sub(1)),
            Hit::Card(i) => {
                if let Some((path, _)) = self.gallery.get(i).filter(|(path, _)| ctx.info.file.as_ref() != Some(path)) {
                    return Action::OpenPreset(path.clone());
                }
            }
            Hit::Scratch => {
                let on: Vec<Part> = BLOCKS.into_iter().filter(|part| part.enabled(preset)).collect();
                if confirmed {
                    on.iter().for_each(|part| part.toggle(&mut p, &mut self.stash));
                    p.widgets.clear();
                    self.go(Tab::Blocks);
                } else {
                    self.confirm = !on.is_empty() || !p.widgets.is_empty();
                }
            }
            Hit::Block(part) => part.toggle(&mut p, &mut self.stash),
            Hit::Theme(i) => p.colors = theme(i),
            Hit::Channel(c) => self.channel = c,
            Hit::Color(channel, value) => {
                self.channel = channel;
                *channel.slot(&mut p.colors) = value.map(String::from);
            }
            Hit::Switch(row) => {
                return self.edit(preset, row, |v| {
                    if let Value::Flag(v) = v {
                        **v = !**v;
                    }
                })
            }
            Hit::Pick(row, i) => {
                return self.edit(preset, row, |v| {
                    if let Value::Pick(v) = v {
                        v.set(i);
                    }
                })
            }
            Hit::Arrow(row, forward) => {
                let next = |at: usize, count: usize| if forward { at + 1 } else { at + count - 1 } % count;
                return self.edit(preset, row, |v| match v {
                    Value::Font(v) => {
                        // Ноль — системный шрифт.
                        let all = text::available();
                        let at = v.as_deref().and_then(|n| all.iter().position(|f| *f == n)).map_or(0, |i| i + 1);
                        **v = next(at, all.len() + 1).checked_sub(1).map(|i| all[i].to_string());
                    }
                    Value::Pick(v) => v.set(next(v.index(), v.titles().len())),
                    _ => {}
                });
            }
            Hit::Toast => self.toast.hush(),
            Hit::Tone(_) | Hit::Slider(_) | Hit::Row(_) | Hit::Popup => {}
        }
        Self::save(preset, p)
    }

    fn draw_side(&self, ctx: &Ctx, cv: &mut Canvas, pal: Palette, hover: Option<Hit>) {
        cv.rect(Area::new(8.0, 8.0, SIDE - 16.0, H - 16.0), 17.0, pal.text, 0.05);
        cv.border(Area::new(8.0, 8.0, SIDE - 16.0, H - 16.0), 17.0, pal.text, 0.10, 0.03);
        cv.text("Settings", 30.0, 40.0, 19.0, Weight::Bold, pal.text, 1.0);
        cv.logo(SIDE - 36.0, 33.0, 24.0, pal.text, 1.0);
        let name = cv.fit(Weight::Regular, &ctx.preset.name, 12.0, SIDE - 56.0);
        cv.text(&name, 30.0, 60.0, 12.0, Weight::Regular, pal.muted, 1.0);

        let m = &self.moves;
        let opened = |t: Tab| t == self.tab || t == Tab::Widgets && matches!(self.tab, Tab::Section(Part::Widget(..)));
        // Пока открыт список выбора, вкладок нет среди целей, но место у них прежнее.
        let all = Editor { tab: self.tab, ..Editor::default() }.layout(ctx.preset);
        let place = |a: Area, t: Tab| Area { y: m.to((t, "y"), a.y, 0.07, 0.3), ..a };
        // Выделение переезжает от вкладки к вкладке.
        let pill = all.iter().find_map(|(a, h)| matches!(h, Hit::Tab(t) if opened(*t)).then_some(*a));
        let pill = pill.map(|a| Area { y: m.spring("tab", a.y, 0.28, ctx.preset.motion.bounce * 0.7, 0.3), ..a });
        if let Some(a) = pill {
            cv.rect(a, 9.0, pal.accent, 1.0);
        }
        for (a, hit) in all {
            let (hot, down) = self.feel(hover, hit);
            match hit {
                Hit::Tab(t) => {
                    let label = match t {
                        Tab::Presets => "Presets",
                        Tab::Blocks => "Blocks",
                        Tab::Colors => "Colors",
                        Tab::Widgets => "Widgets",
                        Tab::Section(part) => part.title(),
                    };
                    let fresh = m.from((t, "new"), if m.first() { 1.0 } else { 0.0 }, 1.0, 0.10, 0.01);
                    let a = place(a, t);
                    // Надпись темнеет ровно настолько, насколько её накрыло выделение.
                    let under = pill.map_or(0.0, |p| (1.0 - (p.y - a.y).abs() / 39.0).clamp(0.0, 1.0));
                    cv.rect(a.inset(1.5 * down), 9.0, pal.text, (0.08 * hot + 0.05 * down) * (1.0 - under));
                    cv.layer(a, (-10.0 * (1.0 - fresh), 0.0), fresh, |cv| blended(cv, pal, label, a, Some(a.x + 12.0), 14.0, Weight::Regular, under));
                }
                Hit::Quit => chip(cv, pal, a, "Quit Quintex", 0.0, (hot, down)),
                Hit::Scratch => {
                    let empty = !BLOCKS.iter().any(|p| p.enabled(ctx.preset)) && ctx.preset.widgets.is_empty();
                    let (sure, able) = (m.flip("sure", self.confirm), 1.0 - m.flip("empty", empty));
                    let back = a.inset(1.5 * down * able);
                    cv.rect(back, 9.0, pal.text, (0.05 + 0.11 * hot * able) * (1.0 - sure));
                    cv.rect(back, 9.0, Rgb(196, 44, 64), sure);
                    centered(cv, "Start from scratch", a, 13.0, Weight::Regular, pal.text, (0.35 + 0.65 * able) * (1.0 - sure));
                    centered(cv, "Sure? Click again", a, 13.0, Weight::Bold, Rgb(255, 255, 255), sure);
                }
                Hit::Close | Hit::Minimize => {
                    let mark = if hit == Hit::Close { glyph::CLOSE } else { glyph::MINIMIZE };
                    cv.circle(a.center().0, a.center().1, 15.0 + hot - 2.0 * down, pal.text, 0.07 + 0.11 * hot);
                    cv.glyph(mark, a.center().0, a.center().1, 10.0, pal.text, 1.0);
                }
                Hit::Undo => {
                    let any = m.flip("undo", ctx.info.undo > 0);
                    cv.circle(a.center().0, a.center().1, 15.0 + (hot - 2.0 * down) * any, pal.text, 0.07 + 0.11 * hot * any);
                    cv.icon("arrow-back-up", a.center().0, a.center().1, 17.0, pal.text, 0.3 + 0.7 * any);
                }
                _ => {}
            }
        }
    }

    fn draw_presets(&self, ctx: &Ctx, cv: &mut Canvas, pal: Palette, hover: Option<Hit>) {
        let m = &self.moves;
        chip(cv, pal, Area::new(W - 256.0, 14.0, 126.0, 30.0), "Save as a copy", 0.0, self.feel(hover, Hit::Fork));
        let at = m.to("cards", self.shift as f32, 0.07, 0.004);
        let list = Area::new(LEFT - 4.0, TOP - 4.0, WIDE + 8.0, CARD_ROWS as f32 * 144.0);
        scrolled(cv, list, at, |cv, rows| for i in rows.start * 3..(rows.end * 3).min(self.gallery.len()) {
            let a = card_area(i);
            let a = Area { y: a.y - at * 144.0, ..a };
            let Some((path, p)) = self.gallery.get(i) else { continue };
            let current = ctx.info.file.as_ref() == Some(path);
            // Правки текущего ещё могли не дойти до файла.
            let p = if current { ctx.preset } else { p };
            let ((hot, down), chosen) = (self.feel(hover, Hit::Card(i)), m.lit((i, "card"), current));
            // Карточка приподнимается под мышью и прижимается, когда нажали.
            let a = Area { y: a.y - 2.0 * hot, ..a }.inset(2.0 * down);
            if chosen > 0.0 {
                cv.rect(a.inset(-2.0 * chosen), 15.0, pal.accent, chosen);
                cv.rect(a, 13.0, pal.background, chosen);
            }
            cv.rect(a, 13.0, pal.text, 0.05 + 0.08 * hot);
            miniature(cv, Area::new(a.x + 5.0, a.y + 5.0, a.w - 10.0, a.h - 36.0), p);
            let name = cv.fit(Weight::Bold, &p.name, 13.0, a.w - 24.0);
            cv.text(&name, a.x + 12.0, a.y + a.h - 11.0, 13.0, Weight::Bold, pal.text, 1.0);
        }, CARD_ROWS);
        self.scrollbar(cv, pal, Area::new(LEFT + WIDE + 7.0, TOP, 4.0, CARD_ROWS as f32 * 144.0 - 10.0), self.gallery.len().div_ceil(3), CARD_ROWS, at);
    }

    fn scrollbar(&self, cv: &mut Canvas, pal: Palette, a: Area, all: usize, shown: usize, at: f32) {
        if all > shown {
            cv.rect(a, 2.0, pal.text, 0.08);
            let h = a.h * shown as f32 / all as f32;
            let at = (at / (all - shown) as f32).clamp(0.0, 1.0);
            cv.rect(Area { y: a.y + (a.h - h) * at, h, ..a }, 2.0, pal.text, 0.4);
        }
    }

    fn draw_widgets(&self, ctx: &Ctx, cv: &mut Canvas, pal: Palette, hover: Option<Hit>) {
        let samples = widget::templates();
        let count = ctx.preset.widgets.len();
        for (i, (name, icon, _)) in samples.iter().enumerate() {
            let (a, (hot, down)) = (sample_area(i), self.feel(hover, Hit::Add(i)));
            cv.rect(a.inset(2.0 * down), 11.0, pal.text, 0.06 + 0.08 * hot);
            // Цвет значка перетекает наложением.
            let (cx, cy) = (a.x + 23.0, a.y + a.h / 2.0);
            cv.icon(icon, cx, cy, 20.0, pal.text, 1.0 - hot);
            cv.icon(icon, cx, cy, 20.0, pal.accent.mix(pal.text, 0.3), hot);
            cv.text(&cv.fit(Weight::Regular, name, 13.0, a.w - 46.0), a.x + 41.0, cy + 4.5, 13.0, Weight::Regular, pal.text, 1.0);
        }
        let at = self.moves.to("list", self.shift as f32, 0.06, 0.004);
        let first = listed_area(0);
        // Сверху списка тот, что на столе выше всех.
        scrolled(cv, Area { h: LISTED as f32 * 38.0, ..first }, at, |cv, rows| for k in rows.start..rows.end.min(count) {
            let i = count - 1 - k;
            let a = Area { y: first.y + (k as f32 - at) * 38.0, ..first };
            let w = &ctx.preset.widgets[i];
            let over = matches!(hover, Some(Hit::Open(k) | Hit::Raise(k) | Hit::Lower(k) | Hit::Copy(k) | Hit::Remove(k)) if k == i);
            cv.rect(a, 9.0, pal.text, 0.045 + 0.055 * self.moves.lit((i, "row"), over));
            let cy = a.y + a.h / 2.0;
            cv.icon(mark(w), a.x + 19.0, cy, 18.0, pal.accent.mix(pal.text, 0.35), 1.0);
            cv.text(&cv.fit(Weight::Regular, &title_of(ctx, w), 13.5, a.w - 190.0), a.x + 38.0, cy + 4.5, 13.5, Weight::Regular, pal.text, 1.0);
            for (n, (hit, icon)) in [(Hit::Remove(i), "trash"), (Hit::Copy(i), "copy"), (Hit::Lower(i), "arrow-down"), (Hit::Raise(i), "arrow-up")].into_iter().enumerate() {
                let spot = Area::new(a.x + a.w - 34.0 - n as f32 * 32.0, a.y + 3.0, 28.0, 28.0);
                let useless = hit == Hit::Raise(count - 1) || hit == Hit::Lower(0);
                let (hot, down) = self.feel(hover.filter(|_| !useless), hit);
                cv.rect(spot.inset(4.0 * (1.0 - hot) + 1.5 * down), 8.0, pal.text, 0.16 * hot);
                cv.icon(icon, spot.center().0, spot.center().1, 16.0, pal.text, if useless { 0.2 } else { 0.8 + 0.2 * hot });
            }
        }, LISTED);
        let title = if count == 0 { "Nothing on the desktop yet: click anything above to add it.".into() } else { format!("On your desktop: {count}") };
        cv.text(&title, LEFT, 336.0, 13.0, Weight::Bold, pal.text, 1.0);
        self.scrollbar(cv, pal, Area::new(LEFT + WIDE + 7.0, 348.0, 4.0, LISTED as f32 * 38.0 - 4.0), count, LISTED, at);
        let hint = "While this window is open, drag widgets right on the desktop and pull the corner to resize. Alt turns off snapping.";
        cv.text(&cv.fit(Weight::Regular, hint, 11.5, WIDE), LEFT, H - 22.0, 11.5, Weight::Regular, pal.muted, 1.0);
    }

    fn draw_chooser(&self, ctx: &Ctx, cv: &mut Canvas, pal: Palette, hover: Option<Hit>) {
        let (Some(c), Tab::Section(part)) = (&self.chooser, self.tab) else { return };
        let mut p = ctx.preset.clone();
        let chosen = match fields(&mut p, part).into_iter().nth(c.row) {
            Some((_, Value::Font(f))) => vec![f.clone().unwrap_or(SYSTEM.into())],
            Some((_, Value::Pick(v))) => vec![v.titles()[v.index()].to_string()],
            Some((_, Value::Apps(names))) => names.get(),
            Some((_, v)) => v.words().into_iter().collect(),
            _ => Vec::new(),
        };
        let m = &self.moves;
        let rise = 18.0 * (1.0 - m.from("popup", if m.first() { 1.0 } else { 0.0 }, 1.0, 0.07, 0.01));
        cv.nudge(0.0, rise);
        cv.rect(POPUP.inset(-1.0), 15.0, pal.text, 0.25);
        cv.rect(POPUP, 14.0, pal.background.mix(pal.text, 0.05), 1.0);
        let search = Area::new(POPUP.x + 10.0, POPUP.y + 10.0, POPUP.w - 20.0, 34.0);
        draw_field(cv, (ctx.fonts, m), pal, search, 1, &c.query.text, &format!("{}: type to search", c.label), Some((c.query.text.len(), c.query.all)), false);
        if c.list.is_empty() {
            centered(cv, "Nothing found", Area { h: 60.0, y: search.y + 50.0, ..search }, 14.0, Weight::Regular, pal.muted, 1.0);
        }
        let at = m.to("options", c.scroll as f32, 0.06, 0.004);
        let list = Area::new(POPUP.x + 6.0, POPUP.y + 52.0, POPUP.w - 14.0, OPTIONS as f32 * 36.0);
        scrolled(cv, list, at, |cv, rows| for (i, name) in c.list.iter().enumerate().take(rows.end * 2).skip(rows.start * 2) {
            let a = option_area(i);
            let a = Area { y: a.y - at * 36.0, ..a };
            let on = m.lit((name, "chosen"), chosen.iter().any(|n| n.eq_ignore_ascii_case(name)));
            let (hot, down) = self.feel(hover, Hit::Option(i));
            let back = a.inset(1.5 * down);
            cv.rect(back, 9.0, pal.accent, (0.32 + 0.13 * hot) * on);
            cv.rect(back, 9.0, pal.text, 0.12 * hot * (1.0 - on));
            let cy = a.y + a.h / 2.0;
            let mut x = a.x + 12.0;
            if c.apps {
                let icon = ctx.apps.by_name(name).and_then(|app| ctx.apps.ready(&app.id)).flatten();
                cv.app(icon.as_deref(), name, Area::new(x - 4.0, cy - LIST_ICON / 2.0, LIST_ICON, LIST_ICON), pal);
                x += 30.0;
            }
            let room = a.x + a.w - x - if c.fonts { 100.0 } else { 34.0 };
            cv.text(&cv.fit(Weight::Regular, name, 13.5, room), x, cy + 4.5, 13.5, Weight::Regular, pal.text, 1.0);
            if c.fonts && c.ready.contains(name) {
                let before = ctx.fonts.choose(Some(name));
                let w = cv.width(Weight::Regular, "Ag 12:45", 14.0);
                cv.text("Ag 12:45", a.x + a.w - 12.0 - w, cy + 5.0, 14.0, Weight::Regular, pal.text, 0.85);
                ctx.fonts.restore(before);
            } else if on > 0.0 && c.apps {
                cv.icon("check", a.x + a.w - 18.0, cy, 16.0, pal.text, on);
            }
        }, OPTIONS);
        let (all, shown) = (c.list.len().div_ceil(2), OPTIONS);
        if all > shown {
            let bar = Area::new(POPUP.x + POPUP.w - 7.0, POPUP.y + 54.0, 3.0, OPTIONS as f32 * 36.0 - 3.0);
            let h = (bar.h * shown as f32 / all as f32).max(20.0);
            cv.rect(Area { y: bar.y + (bar.h - h) * at / (all - shown) as f32, h, ..bar }, 1.5, pal.text, 0.4);
        }
        cv.nudge(0.0, -rise);
    }

    fn draw_blocks(&self, ctx: &Ctx, cv: &mut Canvas, pal: Palette, hover: Option<Hit>) {
        for (i, part) in BLOCKS.into_iter().enumerate() {
            let a = block_area(i);
            let (hot, down) = self.feel(hover, Hit::Block(part));
            cv.rect(a.inset(1.5 * down), 12.0, pal.text, 0.05 + 0.05 * hot);
            cv.text(part.title(), a.x + 16.0, a.y + 28.0, 16.0, Weight::Bold, pal.text, 1.0);
            cv.text(part.hint(), a.x + 16.0, a.y + 48.0, 12.0, Weight::Regular, pal.muted, 1.0);
            switch(cv, pal, a.x + a.w - 16.0, a.y + a.h / 2.0, self.flipped(ctx, part, part.enabled(ctx.preset)));
        }
        let y = block_area(BLOCKS.len()).y + 24.0;
        cv.text("Every enabled block has its own tab on the left.", LEFT, y, 12.0, Weight::Regular, pal.muted, 1.0);
        cv.text("Click the tray icon or start Quintex again to open this window.", LEFT, y + 18.0, 12.0, Weight::Regular, pal.muted, 1.0);
    }

    fn draw_colors(&self, ctx: &Ctx, cv: &mut Canvas, pal: Palette, hover: Option<Hit>) {
        let colors = &ctx.preset.colors;
        let m = &self.moves;
        for (a, hit) in self.layout(ctx.preset) {
            let (hot, down) = self.feel(hover, hit);
            match hit {
                Hit::Theme(i) => {
                    let look = Preset { colors: theme(i), ..Preset::default() }.palette(cv.wallpaper());
                    let current = theme(i) == *colors;
                    let on = m.lit((hit, "on"), current);
                    cv.rect(a.inset(-2.0), 12.0, pal.text, (0.10 + 0.25 * hot) * (1.0 - on));
                    cv.rect(a.inset(-2.0), 12.0, pal.accent, on);
                    cv.rect(a.inset(1.5 * down), 10.0, look.background, 1.0);
                    cv.text(THEMES[i].0, a.x + 12.0, a.y + 20.0, 13.0, Weight::Bold, look.text, 1.0);
                    for (k, c) in [look.accent, look.accent2, look.text].into_iter().enumerate() {
                        cv.rect(Area::new(a.x + 12.0 + k as f32 * 26.0, a.y + 31.0, 22.0, 6.0), 3.0, c, 1.0);
                    }
                }
                Hit::Channel(channel) => {
                    let on = channel == self.channel;
                    cv.rect(a, 9.0, pal.text, motion::mix(0.08 * hot, 0.14, m.lit((hit, "on"), on)));
                    let title = CHANNELS.iter().find(|c| c.0 == channel).map_or("", |c| c.1);
                    let weight = if on { Weight::Bold } else { Weight::Regular };
                    cv.text(title, a.x + 10.0, a.y + 22.0, 13.0, weight, pal.text, 1.0);
                }
                Hit::Color(channel, None) => chip(cv, pal, a, "Wallpaper", m.flip((hit, "on"), channel.get(colors).is_none()), (hot, down)),
                Hit::Color(channel, Some(hex)) => {
                    let Some(color) = Rgb::from_hex(hex) else { continue };
                    let ((cx, cy), r) = (a.center(), a.w / 2.0);
                    let on = m.lit((hit, "on"), channel.get(colors).is_some_and(|c| c.eq_ignore_ascii_case(hex)));
                    let r = r + hot - 1.5 * down;
                    // Кайма, чтобы образец не сливался с фоном окна; у выбранного — кольцо с просветом.
                    cv.circle(cx, cy, r, pal.text, (0.22 + 0.48 * hot) * (1.0 - on));
                    if on > 0.0 {
                        cv.circle(cx, cy, r + 3.0 * on, pal.text, on);
                        cv.circle(cx, cy, r + on, pal.background, on);
                    }
                    cv.circle(cx, cy, r - 1.5, color, 1.0);
                }
                _ => {}
            }
        }
        for (i, (channel, ..)) in CHANNELS.iter().enumerate() {
            let typing = self.typing.as_ref().filter(|t| t.spot == Spot::Hex(*channel));
            let hex = typing.map_or_else(|| channel.shown(ctx.palette).hex(), |t| t.text.clone());
            draw_field(cv, (ctx.fonts, m), pal, hex_area(i), 1, &hex, "#rrggbb", typing.map(|t| (t.caret, t.all)), hover == Some(Hit::Hex(*channel)));
        }

        let color = self.channel.shown(ctx.palette);
        let tone = self.tones(color);
        let [h, s, l] = [tone[0] * 360.0, tone[1], tone[2]];
        let scales = [
            ("Hue", (0..=6).map(|i| Rgb::from_hsl(i as f32 * 59.99, 0.85, 0.58)).collect::<Vec<_>>()),
            ("Saturation", vec![Rgb::from_hsl(h, 0.0, l), Rgb::from_hsl(h, 0.5, l), Rgb::from_hsl(h, 1.0, l)]),
            ("Lightness", vec![Rgb(0, 0, 0), Rgb::from_hsl(h, s, 0.5), Rgb(255, 255, 255)]),
        ];
        for (k, (label, stops)) in scales.into_iter().enumerate() {
            let a = tone_area(k);
            let cy = a.y + a.h / 2.0;
            cv.text(label, LEFT + 10.0, cy + 4.5, 13.0, Weight::Regular, pal.text, 1.0);
            let bar = Area::new(a.x, cy - 5.0, a.w, 10.0);
            cv.rect(bar.inset(-1.0), 6.0, pal.text, 0.22);
            cv.sweep(bar, 5.0, &stops, 1.0);
            knob(cv, a.x + a.w * self.slid(Hit::Tone(k), tone[k]), cy, color, self.held(hover, Hit::Tone(k)));
        }
        let sample = Area::new(LEFT + WIDE - 40.0, tone_area(0).y, 40.0, 100.0);
        cv.rect(sample, 12.0, color, 1.0);
        cv.border(sample, 12.0, pal.text, 0.35, 0.2);
    }

    /// Переключатель на полпути, с лёгким перелётом.
    fn flipped(&self, ctx: &Ctx, key: impl std::hash::Hash, on: bool) -> f32 {
        self.moves.spring((self.tab, key, "switch"), if on { 1.0 } else { 0.0 }, 0.24, ctx.preset.motion.bounce, 0.004)
    }

    fn draw_section(&self, ctx: &Ctx, cv: &mut Canvas, pal: Palette, hover: Option<Hit>, part: Part) {
        let m = &self.moves;
        let mut below = TOP;
        let mut p = ctx.preset.clone();
        for (row, (r, label, value)) in rows(&mut p, part).into_iter().enumerate() {
            let hot = match hover {
                Some(Hit::Slider(i) | Hit::Row(i) | Hit::Switch(i) | Hit::Pick(i, _) | Hit::Arrow(i, _) | Hit::Choose(i)) => i == row,
                Some(Hit::Field(i) | Hit::Var(i, _) | Hit::Swatch(i, _)) => i == row,
                Some(Hit::Do(what)) => matches!(&value, Value::Toggle(w) | Value::Button(_, w) if *w == what),
                _ => false,
            };
            below = r.y + r.h;
            cv.rect(r, 10.0, pal.text, 0.045 + 0.045 * m.lit((row, "line"), hot));
            let cy = r.y + (ROW - 4.0) / 2.0;
            cv.text(label, r.x + 14.0, cy + 5.0, 14.0, Weight::Regular, pal.text, 1.0);
            let number = value.number();
            let shown = match value {
                Value::Flag(v) => {
                    switch(cv, pal, r.x + r.w - 10.0, cy, self.flipped(ctx, row, *v));
                    continue;
                }
                Value::Toggle(what) => {
                    let on = match (what, part) {
                        (Do::Autostart, _) => ctx.info.autostart,
                        (_, Part::Widget(i, _)) => ctx.preset.widgets.get(i).is_some_and(|w| ctx.info.allowed.contains(&w.text)),
                        _ => false,
                    };
                    switch(cv, pal, r.x + r.w - 10.0, cy, self.flipped(ctx, row, on));
                    continue;
                }
                Value::Button(title, what) => {
                    chip(cv, pal, button(r), title, 0.0, self.feel(hover, Hit::Do(what)));
                    continue;
                }
                Value::Text(_, hint, lines, more) => {
                    let typing = self.typing.as_ref().filter(|t| t.spot == Spot::Row(row));
                    let now = typing.map_or_else(|| value.words().unwrap_or_default(), |t| t.text.clone());
                    let a = if more == More::Apps { picker(r)[0] } else { field(r, lines) };
                    draw_field(cv, (ctx.fonts, m), pal, a, lines, &now, hint, typing.map(|t| (t.caret, t.all)), hover == Some(Hit::Field(row)));
                    if more == More::Apps {
                        chip(cv, pal, picker(r)[1], "Choose", 0.0, self.feel(hover, Hit::Choose(row)));
                    }
                    for (i, (title, _)) in OFFERED.iter().enumerate().filter(|_| more == More::Vars) {
                        let a = var(r, i);
                        let (hot, down) = self.feel(hover, Hit::Var(row, i));
                        cv.rect(a.inset(down), 7.0, pal.accent.mix(pal.text, 0.3), 0.15 + 0.21 * hot);
                        centered(cv, title, a, 11.0, Weight::Regular, pal.text, 0.95);
                    }
                    continue;
                }
                Value::Tone(tone) => {
                    let mut all = swatches(r);
                    let code = all.pop().unwrap_or(r);
                    let own = PAINTS.iter().filter_map(|c| Rgb::from_hex(c)).map(Tone::Custom);
                    for (i, (a, t)) in all.into_iter().zip(Tone::THEME.into_iter().chain(own)).enumerate() {
                        let ((cx, cy), size) = (a.center(), a.w / 2.0);
                        let ((hot, down), on) = (self.feel(hover, Hit::Swatch(row, i)), m.lit((row, i, "tone"), t == *tone));
                        let size = size + 0.8 * hot - down;
                        cv.circle(cx, cy, size - 1.0, pal.text, (0.3 + 0.5 * hot) * (1.0 - on));
                        if on > 0.0 {
                            cv.circle(cx, cy, size - 1.0 + 2.0 * on, pal.text, on);
                            cv.circle(cx, cy, size - 1.0, pal.background, on);
                        }
                        cv.circle(cx, cy, size - 2.5, t.of(ctx.palette), 1.0);
                    }
                    let typing = self.typing.as_ref().filter(|t| t.spot == Spot::Row(row));
                    let hex = typing.map_or_else(|| tone.of(ctx.palette).hex(), |t| t.text.clone());
                    draw_field(cv, (ctx.fonts, m), pal, code, 1, &hex, "#rrggbb", typing.map(|t| (t.caret, t.all)), hover == Some(Hit::Field(row)));
                    continue;
                }
                Value::Apps(names) => {
                    let [a, pick] = picker(r);
                    let names = names.get();
                    let hint = if matches!(part, Part::Dock) { "Only running apps" } else if matches!(part, Part::Launcher) { "Most used apps" } else { "Choose apps" };
                    draw_field(cv, (ctx.fonts, m), pal, a, 1, &cv.fit(Weight::Regular, &names.join(", "), TYPE, a.w - 22.0), hint, None, false);
                    chip(cv, pal, pick, "Choose", 0.0, self.feel(hover, Hit::Choose(row)));
                    continue;
                }
                Value::Font(_) | Value::Pick(_) if value.many() => {
                    let name = match &value {
                        Value::Font(f) => f.as_deref().unwrap_or(SYSTEM).to_string(),
                        Value::Pick(c) => c.titles()[c.index()].to_string(),
                        _ => String::new(),
                    };
                    let [back, mid, next] = arrows(r);
                    for (a, mark, hit) in [(back, "chevron-left", Hit::Arrow(row, false)), (next, "chevron-right", Hit::Arrow(row, true))] {
                        let (hot, down) = self.feel(hover, hit);
                        cv.rect(a.inset(1.5 * down), 9.0, pal.text, 0.09 + 0.11 * hot);
                        // Стрелка подаётся в свою сторону.
                        let toward = if matches!(hit, Hit::Arrow(_, true)) { 2.0 } else { -2.0 };
                        cv.icon(mark, a.center().0 + toward * down, cy, 17.0, pal.text, 1.0);
                    }
                    let (hot, down) = self.feel(hover, Hit::Choose(row));
                    cv.rect(mid.inset(1.5 * down), 9.0, pal.text, 0.05 + 0.11 * hot);
                    let name = cv.fit(Weight::Bold, &name, 14.0, mid.w - 12.0);
                    centered(cv, &name, mid, 14.0, Weight::Bold, pal.text, 1.0);
                    continue;
                }
                Value::Font(_) => continue,
                Value::Pick(c) => {
                    let all = segments(r, c.titles().len());
                    let (first, w) = (all[0], all[0].w * all.len() as f32);
                    cv.rect(Area { w, ..first }, 9.0, pal.text, 0.08);
                    // Выделение переезжает к выбранному, а надписи меняют цвет под ним.
                    let to = first.x + c.index() as f32 * first.w;
                    let x = m.spring((self.tab, row, all.len(), "pick"), to, 0.26, ctx.preset.motion.bounce * 0.6, 0.3).clamp(first.x - 3.0, first.x + w - first.w + 3.0);
                    let pill = Area { x, ..first };
                    // Широкому шрифту тесно: подписи ряда вместе мельчают, и только потом режутся.
                    let widest = c.titles().iter().map(|t| cv.width(Weight::Bold, t, 12.0)).fold(1.0, f32::max);
                    let size = 12.0 * ((first.w - 7.0) / widest).clamp(0.8, 1.0);
                    for (i, (&a, title)) in all.iter().zip(c.titles()).enumerate() {
                        let under = (1.0 - (x - a.x).abs() / a.w).clamp(0.0, 1.0);
                        let (hot, down) = self.feel(hover, Hit::Pick(row, i));
                        cv.rect(a.inset(1.5 * down), 9.0, pal.text, 0.12 * hot * (1.0 - under));
                        if i == 0 {
                            cv.rect(pill, 9.0, pal.accent, 1.0);
                        }
                        blended(cv, pal, title, a, None, size, Weight::Regular, under);
                    }
                    continue;
                }
                Value::Float(v, _, unit) => match unit {
                    Unit::Px => format!("{v:.0} px"),
                    Unit::Percent => format!("{:.0}%", *v * 100.0),
                    Unit::Times => format!("×{v:.2}"),
                    Unit::Degrees => format!("{v:.0}°"),
                    Unit::Seconds => format!("{v:.0} s"),
                    Unit::Plain if *v >= 1.0 => format!("{v:.1}"),
                    Unit::Plain => format!("{v:.2}"),
                },
                Value::Int(v, _) => v.to_string(),
            };
            let Some((now, Range(min, max, _))) = number else { continue };
            let a = track(r);
            let hit = Hit::Slider(row);
            let t = self.slid(hit, ((now - min) / (max - min)).clamp(0.0, 1.0));
            cv.rect(Area::new(a.x, cy - 3.0, a.w, 6.0), 3.0, pal.text, 0.16);
            cv.sweep(Area::new(a.x, cy - 3.0, a.w * t, 6.0), 3.0, &[pal.accent, pal.accent2.mix(pal.accent, 0.4)], 1.0);
            knob(cv, a.x + a.w * t, cy, pal.accent, self.held(hover, hit));
            let w = cv.width(Weight::Bold, &shown, 13.0);
            cv.text(&shown, r.x + r.w - 12.0 - w, cy + 5.0, 13.0, Weight::Bold, pal.text, 1.0);
        }
        let mut notes: Vec<&str> = Vec::new();
        match part {
            Part::General => notes.extend([
                "%H hours · %I 12-hour · %M minutes · %S seconds · %p AM/PM",
                "%A weekday · %a short · %e day · %B month · %b short · %m number · %Y year",
                "",
                "Theme colors: turn a switch off and that program gets its own colors back.",
                "A preset file carries its pictures, but not your to-do texts, city or file paths.",
                "Closing this window does not quit Quintex: it stays in the tray, next to the clock.",
                concat!("Quintex WM ", env!("CARGO_PKG_VERSION"), " · icons by Tabler"),
            ]),
            Part::Motion => notes.extend([
                "On Windows 11, windows fly out of their dock icon and back into it when minimized.",
                "Any widget can also float, breathe, spin or follow the music.",
                "Open it in Widgets, then choose “Own motion” on its Place page.",
            ]),
            Part::Windows => notes.extend([
                "Nothing here changes the programs themselves: turn it off and they look as before.",
                "See-through works only in simple windows. Browsers, Explorer and Terminal stay solid.",
            ]),
            Part::Tiling => notes.extend([
                "Windows share the screen without overlapping. Drag one onto another to swap them, pull an edge to resize.",
            ]),
            Part::Island if ctx.info.notices.refused() => notes.extend([
                "Windows does not let Quintex read notifications.",
                "Allow it in Windows Settings: Privacy & security, Notifications.",
            ]),
            Part::Island => {
                if ctx.preset.island.as_ref().is_some_and(|i| i.hide) {
                    notes.push("Smart hide: push the mouse to the top edge to call the island back.");
                }
                notes.push("Windows keeps showing its own volume and notification pop-ups as well.");
            }
            Part::Widget(i, page) => {
                notes.extend(ctx.preset.widgets.get(i).filter(|_| page == Page::Content).map(|w| advice(w.kind)));
                if page == Page::Place {
                    notes.push("Drag it on the desktop, pull its corner, or nudge it with the arrow keys.");
                }
                for (a, hit, title) in tools(i) {
                    chip(cv, pal, a, title, 0.0, self.feel(hover, hit));
                }
            }
            _ => {}
        }
        // Пустая строка — просвет между подсказками.
        let notes: Vec<String> = notes.iter().flat_map(|n| if n.is_empty() { vec![String::new()] } else { super::notice::wrap(ctx.fonts, n, 12.0, WIDE - 4.0, 3) }).collect();
        for (i, line) in notes.iter().enumerate() {
            cv.text(line, LEFT + 2.0, below + 24.0 + i as f32 * 19.0, 12.0, Weight::Regular, pal.muted, 1.0);
        }
        if part == Part::Tiling {
            // Без строк с настройками места больше: картинка подрастает.
            let top = m.to("screen", if ctx.preset.tiling.on { H - 332.0 } else { below + 27.0 + 19.0 * notes.len() as f32 }, 0.07, 0.3);
            self.draw_tiles(ctx, cv, Area::new(LEFT, top, WIDE, (H - 22.0 - top).min(WIDE * ctx.screen.h / ctx.screen.w + 4.0)));
        }
    }

    /// Экран с окнами, которые стоят так, как их разложила бы настоящая раскладка.
    fn draw_tiles(&self, ctx: &Ctx, cv: &mut Canvas, a: Area) {
        const BEZEL: f32 = 5.0;
        let (config, pal, screen) = (&ctx.preset.tiling, ctx.palette, ctx.screen);
        let k = ((a.w - 2.0 * BEZEL) / screen.w).min((a.h - 2.0 * BEZEL) / screen.h);
        let (w, h) = (screen.w * k, screen.h * k);
        let shown = Area::new(a.x + (a.w - w) / 2.0, a.y + (a.h - h) / 2.0, w, h);
        cv.gradient(shown, 0.0, (pal.accent.mix(pal.background, 0.30), 1.0), (pal.accent2.mix(pal.background, 0.48), 1.0));
        let places = if config.on {
            let room = Area::new(0.0, 0.0, screen.w, screen.h).inset(config.margin);
            layout::arrange(room, SCATTERED.len(), config.layout, &Splits::default(), config.gap.round() as i32, &[])
        } else {
            SCATTERED.map(|[x, y, w, h]| Area::new(screen.w * x, screen.h * y, screen.w * w, screen.h * h)).into()
        };
        let (bounce, lift) = (ctx.preset.motion.bounce * 0.7, 1.0 - self.moves.flip("tiled", config.on));
        for (i, p) in places.into_iter().enumerate() {
            // Каждый край едет сам: окно по пути растягивается.
            let edge = |name: &str, at: f32, most: f32| self.moves.spring(("tile", i, name), at, 0.42, bounce, 0.2).clamp(0.0, most) * k;
            let (l, t) = (edge("left", p.x, screen.w), edge("top", p.y, screen.h));
            let (r, b) = (edge("right", p.x + p.w, screen.w), edge("bottom", p.y + p.h, screen.h));
            let icon = [pal.accent, pal.accent2, pal.text][i % 3];
            tiny_window(cv, pal, Area::new(shown.x + l, shown.y + t, (r - l).max(0.0), (b - t).max(0.0)), icon, i == SCATTERED.len() - 1, lift);
        }
        // Рамка экрана поверх: окно без отступа от края не торчит из её скруглений.
        let frame = shown.inset(-BEZEL);
        cv.outline(frame, 12.0, BEZEL + 1.5, pal.background.mix(pal.text, 0.16), pal.background.mix(pal.text, 0.16), 1.0);
        cv.border(frame, 12.0, pal.text, 0.22, 0.08);
    }

    /// Вкладка целиком, без списка выбора поверх неё.
    fn draw_page(&self, ctx: &Ctx, cv: &mut Canvas, pal: Palette, hover: Option<Hit>) {
        let mut left = LEFT;
        let title = match self.tab {
            Tab::Presets => "Presets".into(),
            Tab::Blocks => "Blocks".into(),
            Tab::Colors => "Colors".into(),
            Tab::Widgets => "Add a widget".into(),
            Tab::Section(Part::Widget(i, _)) => {
                left += 40.0;
                ctx.preset.widgets.get(i).map_or(String::new(), |w| title_of(ctx, w))
            }
            Tab::Section(part) => part.title().into(),
        };
        let room = if left > LEFT { W - 404.0 - left } else { 300.0 };
        cv.text(&cv.fit(Weight::Bold, &title, 19.0, room), left, 36.0, 19.0, Weight::Bold, pal.text, 1.0);
        match self.tab {
            Tab::Presets => self.draw_presets(ctx, cv, pal, hover),
            Tab::Blocks => self.draw_blocks(ctx, cv, pal, hover),
            Tab::Colors => self.draw_colors(ctx, cv, pal, hover),
            Tab::Widgets => self.draw_widgets(ctx, cv, pal, hover),
            Tab::Section(part) => {
                self.draw_section(ctx, cv, pal, hover, part);
                let Part::Widget(_, now) = part else { return };
                for (k, (page, title)) in [(Page::Content, "Content"), (Page::Look, "Look"), (Page::Place, "Place")].into_iter().enumerate() {
                    let a = Area::new(W - 394.0 + k as f32 * 88.0, 14.0, 82.0, 30.0);
                    chip(cv, pal, a, title, self.moves.flip((page, "page"), page == now), self.feel(hover, Hit::Page(page)));
                }
                let back = Area::new(LEFT, 14.0, 30.0, 30.0);
                let ((hot, down), (cx, cy)) = (self.feel(hover, Hit::Back), back.center());
                cv.circle(cx, cy, 15.0 + hot - 2.0 * down, pal.text, 0.07 + 0.11 * hot);
                cv.icon("arrow-left", cx - 1.5 * hot, cy, 17.0, pal.text, 1.0);
            }
        }
    }
}

impl Block for Editor {
    fn bounds(&self, ctx: &Ctx) -> Area {
        let s = ctx.screen;
        Area::new(s.x + ((s.w - W) / 2.0).round(), s.y + ((s.h - H) / 2.0).round(), W, H)
    }

    fn update(&mut self, ctx: &Ctx, cursor: (f32, f32)) -> bool {
        self.cursor = cursor;
        self.sync(ctx.preset);
        let warmed = self.warm(ctx);
        let told = self.toast.follow(ctx, ROOM);
        self.melt |= self.toast.swapped();
        if self.tab == Tab::Presets && ctx.info.beat % 2 == 0 {
            // Пресет только что завели: его файл появляется не сразу.
            let known = ctx.info.file.as_ref().is_none_or(|f| self.gallery.iter().any(|(p, _)| p == f));
            if !known && ctx.info.file.as_ref().is_some_and(|f| f.exists()) {
                self.load_gallery();
            }
        }
        // Пока тянут ползунок, подсвечиваем только его.
        let hover = match self.grab {
            Some(hit) => self.layout(ctx.preset).iter().position(|(_, h)| *h == hit),
            None => self.under(ctx.preset, cursor).map(|(i, _)| i),
        };
        let state = Seen {
            preset: ctx.preset.clone(),
            palette: ctx.palette,
            hover,
            events: self.events,
            cards: self.gallery.len(),
            info: (ctx.info.autostart, self.confirm, ctx.info.undo.min(1), ctx.info.allowed.len()),
        };
        let changed = self.drawn.as_ref() != Some(&state);
        self.drawn = Some(state);
        let entering = self.enter.0 < 1.0;
        self.enter.0 = if ctx.info.step > 0.0 { (self.enter.0 + ctx.info.step / 0.30).min(1.0) } else { 1.0 };
        changed || warmed || told || entering || self.moves.busy()
    }

    fn melts(&mut self) -> bool {
        std::mem::take(&mut self.melt)
    }

    fn draw(&mut self, ctx: &Ctx, cv: &mut Canvas) {
        self.sync(ctx.preset);
        self.moves.begin(ctx.info.step);
        let pal = ui(ctx.palette);
        let hover = self.grab.or_else(|| self.under(ctx.preset, self.cursor).map(|(_, h)| h));
        // Мелкому тексту нужен спокойный фон, поэтому из стиля берём только рамку и свечение.
        cv.restyle(Style { surface: Surface::Glass, grain: 0.0, ..ctx.preset.style });
        cv.glass(Area::new(0.0, 0.0, W, H), 24.0, pal, 0.88);
        self.draw_side(ctx, cv, pal, hover);

        // Новая вкладка въезжает с той стороны, где она в списке.
        let rest = 1.0 - motion::out(self.enter.0);
        let (dx, dy) = (self.enter.1 * rest, self.enter.2 * rest);
        cv.nudge(dx, dy);
        self.draw_page(ctx, cv, pal, hover);
        cv.nudge(-dx, -dy);
        self.draw_chooser(ctx, cv, pal, hover);
        self.toast.draw(cv, pal);
    }

    fn selected(&self) -> Option<usize> {
        match self.tab {
            Tab::Section(Part::Widget(i, _)) => Some(i),
            _ => None,
        }
    }

    fn event(&mut self, ctx: &Ctx, event: Event) -> Action {
        if event == Event::Opened {
            // Вкладка остаётся той же: часто закрывают, чтобы посмотреть, и открывают снова.
            let toast = if ctx.info.notice.is_some() { std::mem::take(&mut self.toast) } else { Toast::default() };
            *self = Editor { tab: self.tab, events: self.events, enter: (1.0, 0.0, 0.0), toast, ..Editor::default() };
            self.load_gallery();
        }
        self.events += 1;
        self.sync(ctx.preset);
        match event {
            Event::Press { x, y } => {
                self.down = self.under(ctx.preset, (x, y)).map(|(_, h)| h);
                self.grab = self.down.filter(|h| matches!(h, Hit::Slider(_) | Hit::Tone(_)));
                match self.grab {
                    Some(hit) => self.slide(ctx, hit, x),
                    // За свободное место окно тащат.
                    None if self.under(ctx.preset, (x, y)).is_none() => Action::Grab,
                    None => Action::None,
                }
            }
            Event::Drag { x, .. } => self.grab.map_or(Action::None, |hit| self.slide(ctx, hit, x)),
            Event::Click { x, y } => {
                self.down = None;
                if let Some(c) = &mut self.chooser {
                    c.query.all = false;
                }
                if self.grab.take().is_some() {
                    return Action::None;
                }
                match self.under(ctx.preset, (x, y)) {
                    Some((_, hit)) => self.click(ctx, hit, (x, y)),
                    None => {
                        (self.confirm, self.typing) = (false, None);
                        Action::None
                    }
                }
            }
            // У колеса нет координат: берём последнюю позицию курсора из `update`.
            Event::Wheel { delta } if delta != 0.0 => {
                let by = |at: usize, last: usize| (at as i64 - delta.signum() as i64).clamp(0, last as i64) as usize;
                if let Some(c) = &mut self.chooser {
                    let to = by(c.scroll, c.list.len().div_ceil(2).saturating_sub(OPTIONS));
                    if to != c.scroll {
                        c.scroll = to;
                    }
                    return Action::None;
                }
                match self.tab {
                    Tab::Presets => self.shift = by(self.shift, self.gallery.len().div_ceil(3).saturating_sub(CARD_ROWS)),
                    Tab::Widgets => self.shift = by(self.shift, ctx.preset.widgets.len().saturating_sub(LISTED)),
                    _ => {
                        if let Some((_, Hit::Slider(row) | Hit::Row(row))) = self.under(ctx.preset, self.cursor) {
                            return self.step(ctx.preset, row, delta.signum());
                        }
                    }
                }
                Action::None
            }
            Event::Select(i) => {
                let page = match self.tab {
                    Tab::Section(Part::Widget(_, page)) => page,
                    _ => Page::Content,
                };
                if self.selected() != Some(i) {
                    self.go(Tab::Section(Part::Widget(i, page)));
                }
                Action::None
            }
            Event::Char(c) => {
                if let Some(chooser) = &mut self.chooser {
                    chooser.query.insert(c.encode_utf8(&mut [0; 4]));
                    self.fill(ctx);
                    return Action::None;
                }
                if self.typing.is_some() {
                    return self.typed(ctx.preset, |t| t.insert(c.encode_utf8(&mut [0; 4])));
                }
                // «0» — десятая вкладка, как на клавиатуре.
                let at = c.to_digit(10).map(|d| (d as usize + 9) % 10);
                match at.and_then(|i| tabs(ctx.preset).get(i).copied()) {
                    Some(tab) => self.click(ctx, Hit::Tab(tab), (0.0, 0.0)),
                    None => Action::None,
                }
            }
            Event::Key(Key::Undo) => {
                self.typing = None;
                Action::Undo
            }
            Event::Key(key) if self.chooser.is_some() => {
                let Some(c) = &mut self.chooser else { return Action::None };
                if let Some(changed) = c.query.key(key) {
                    if changed {
                        self.fill(ctx);
                    }
                    return Action::None;
                }
                match key {
                    Key::Escape => (self.chooser, self.melt) = (None, true),
                    Key::Enter if !c.list.is_empty() => return self.option(ctx.preset, 0),
                    _ => {}
                }
                Action::None
            }
            Event::Key(key) if self.typing.is_some() => {
                let single = self.typing.as_ref().is_some_and(|t| t.lines <= 1);
                if key == Key::Escape || key == Key::Enter && single {
                    self.typing = None;
                    return Action::None;
                }
                self.typed(ctx.preset, |t| t.key(key))
            }
            Event::Key(key) => match (key, self.selected()) {
                (Key::Escape, _) => Action::Close,
                (Key::Delete, Some(i)) => self.remove(ctx.preset, i),
                (Key::Left | Key::Right | Key::Up | Key::Down, Some(i)) => {
                    let mut p = ctx.preset.clone();
                    let Some(w) = p.widgets.get_mut(i).filter(|w| !w.locked) else { return Action::None };
                    let size = widget::extent(ctx, w);
                    let at = widget::frame(ctx.screen, w, size);
                    match key {
                        Key::Left => w.x = widget::share(at.x - 1.0, size.0, ctx.screen.w),
                        Key::Right => w.x = widget::share(at.x + 1.0, size.0, ctx.screen.w),
                        Key::Up => w.y = widget::share(at.y - 1.0, size.1, ctx.screen.h),
                        _ => w.y = widget::share(at.y + 1.0, size.1, ctx.screen.h),
                    }
                    Self::save(ctx.preset, p)
                }
                _ => Action::None,
            },
            _ => Action::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::Apps;
    use crate::block::Info;
    use crate::draw::Fonts;

    fn full() -> Preset {
        Preset {
            name: "Тест".into(),
            island: Some(Default::default()),
            bar: Some(Default::default()),
            dock: Some(Default::default()),
            launcher: Some(Default::default()),
            clock: Some(Default::default()),
            ..Default::default()
        }
    }

    const SCREEN: Area = Area { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };

    fn with<T>(preset: &Preset, info: &Info, f: impl FnOnce(&Ctx) -> T) -> T {
        thread_local!(static FONTS: Fonts = Fonts::load().unwrap());
        let app = |name: &str| crate::apps::App { id: format!("test-{name}"), name: name.into() };
        let mut apps = Apps::default();
        apps.list = ["Alpha", "Beta", "Gamma"].map(app).into();
        let palette = preset.palette(Palette::default());
        FONTS.with(|fonts| f(&Ctx { screen: SCREEN, info, palette, preset, apps: &apps, fonts }))
    }

    fn send(e: &mut Editor, preset: &Preset, event: Event) -> Action {
        with(preset, &Info::default(), |ctx| e.event(ctx, event))
    }

    fn find(e: &Editor, preset: &Preset, hit: Hit) -> Area {
        e.layout(preset).into_iter().find(|(_, h)| *h == hit).unwrap_or_else(|| panic!("нет области {hit:?}")).0
    }

    fn click(e: &mut Editor, preset: &Preset, hit: Hit) -> Action {
        let (x, y) = find(e, preset, hit).center();
        assert_eq!(send(e, preset, Event::Press { x, y }), Action::None);
        send(e, preset, Event::Click { x, y })
    }

    /// Печатает по букве, каждый раз применяя правку, как это делает программа.
    fn write(e: &mut Editor, p: &mut Preset, text: &str) {
        for c in text.chars() {
            let event = if c == '\n' { Event::Key(Key::Enter) } else { Event::Char(c) };
            if let Action::SavePreset(new) = send(e, p, event) {
                *p = *new;
            }
        }
    }

    fn press(e: &mut Editor, p: &mut Preset, key: Key) {
        if let Action::SavePreset(new) = send(e, p, Event::Key(key)) {
            *p = *new;
        }
    }

    fn saved(a: Action) -> Preset {
        match a {
            Action::SavePreset(p) => *p,
            other => panic!("ждали SavePreset, а не {other:?}"),
        }
    }

    fn open(preset: &Preset, tab: Tab) -> Editor {
        let mut e = Editor::default();
        assert_eq!(click(&mut e, preset, Hit::Tab(tab)), Action::None);
        e
    }

    /// Номер строки по названию.
    fn row(part: Part, label: &str) -> usize {
        fields(&mut full(), part).iter().position(|(l, _)| *l == label).unwrap_or_else(|| panic!("нет строки {label}"))
    }

    #[test]
    fn free_space_drags_the_window_and_controls_do_not() {
        let p = full();
        for tab in tabs(&p) {
            let mut e = open(&p, tab);
            // Заголовок и пустое место под вкладками свободны на любой вкладке.
            for (x, y) in [(60.0, 36.0), (LEFT + 200.0, 36.0), (SIDE / 2.0, 72.0)] {
                assert_eq!(send(&mut e, &p, Event::Press { x, y }), Action::Grab, "{tab:?}");
                assert_eq!(send(&mut e, &p, Event::Click { x, y }), Action::None);
            }
            assert_eq!(click(&mut e, &p, Hit::Minimize), Action::Minimize);
            assert_eq!(click(&mut e, &p, Hit::Close), Action::Close);
        }
    }

    #[test]
    fn a_message_covers_what_is_under_it_and_goes_on_a_click() {
        let mut p = full();
        p.widgets = vec![Default::default()];
        let mut e = open(&p, Tab::Widgets);
        click(&mut e, &p, Hit::Open(0));
        let copy = find(&e, &p, Hit::Copy(0));
        let notice = |text: &str, number| crate::block::Notice { text: text.into(), bad: true, number };
        let mut info = Info { notice: Some(notice(&"Not a preset ".repeat(12), 1)), ..Default::default() };
        assert!(with(&p, &info, |ctx| e.update(ctx, (0.0, 0.0))));
        let a = find(&e, &p, Hit::Toast);
        assert!(a.x >= LEFT && a.y > TOP && a.y + a.h <= H - 16.0, "{a:?}");
        // Под сообщением кнопка «Duplicate»: щелчок достаётся ему, а не ей.
        let (x, y) = copy.center();
        assert!(a.contains(x, y), "{a:?} {copy:?}");
        assert_eq!(with(&p, &info, |ctx| e.event(ctx, Event::Press { x, y })), Action::None);
        assert_eq!(with(&p, &info, |ctx| e.event(ctx, Event::Click { x, y })), Action::None);
        with(&p, &info, |ctx| e.update(ctx, (0.0, 0.0)));
        assert!(e.toast.area().is_none());
        assert_eq!(saved(click(&mut e, &p, Hit::Copy(0))).widgets.len(), 2);

        // Окно закрыли и открыли: сообщение, срок которого вышел, не мелькает, а живое остаётся.
        info.notice = Some(notice("Saved", 2));
        with(&p, &info, |ctx| e.update(ctx, (0.0, 0.0)));
        with(&p, &info, |ctx| e.event(ctx, Event::Opened));
        assert!(e.toast.area().is_some());
        info.notice = None;
        with(&p, &info, |ctx| e.event(ctx, Event::Opened));
        assert!(e.toast.area().is_none());
    }

    #[test]
    fn general_tab_asks_for_app_actions() {
        let p = full();
        let mut e = open(&p, Tab::Section(Part::General));
        assert_eq!(click(&mut e, &p, Hit::Do(Do::Autostart)), Action::ToggleAutostart);
        assert_eq!(click(&mut e, &p, Hit::Do(Do::Folder)), Action::OpenPresetsFolder);
        assert_eq!(*tabs(&p).last().unwrap(), Tab::Section(Part::General));
        // Вкладки не наезжают на кнопки внизу.
        let last = find(&e, &p, Hit::Tab(Tab::Section(Part::General)));
        assert!(last.y + last.h < find(&e, &p, Hit::Scratch).y);
    }

    #[test]
    fn slider_follows_the_mouse_even_outside() {
        let p = full();
        let mut e = open(&p, Tab::Section(Part::Dock));
        let size = row(Part::Dock, "Icon size");
        let a = find(&e, &p, Hit::Slider(size));
        let y = a.center().1;
        assert_eq!(saved(send(&mut e, &p, Event::Press { x: a.x + a.w / 2.0, y })).dock.unwrap().icon_size, 48.0);
        assert_eq!(saved(send(&mut e, &p, Event::Drag { x: a.x + 900.0, y: -50.0 })).dock.unwrap().icon_size, 72.0);
        assert_eq!(saved(send(&mut e, &p, Event::Drag { x: -400.0, y })).dock.unwrap().icon_size, 24.0);
        // Отпустили — дальше мышь ничего не тянет.
        assert_eq!(send(&mut e, &p, Event::Click { x: a.x, y }), Action::None);
        assert_eq!(send(&mut e, &p, Event::Drag { x: a.x, y }), Action::None);
    }

    #[test]
    fn sliders_and_clamp_agree_on_limits() {
        let blocks = [Part::Style, Part::Windows, Part::Tiling, Part::Island, Part::Bar, Part::Dock, Part::Launcher, Part::Clock];
        let pages = (0..furnished().widgets.len()).flat_map(|i| [Page::Content, Page::Look, Page::Place].map(|page| Part::Widget(i, page)));
        for part in blocks.into_iter().chain(pages) {
            for i in 0..fields(&mut furnished(), part).len() {
                for end in [-1e6, 1e6] {
                    let mut p = furnished();
                    let mut wanted = None;
                    if let Some((_, v)) = fields(&mut p, part).get_mut(i) {
                        v.assign(end);
                        wanted = v.number().map(|n| n.0);
                    }
                    p.clamp();
                    assert_eq!(fields(&mut p, part)[i].1.number().map(|n| n.0), wanted, "{part:?} {i}");
                }
            }
        }
    }

    #[test]
    fn choices_switches_and_fonts() {
        let p = full();
        let mut e = open(&p, Tab::Section(Part::Style));
        let changed = saved(click(&mut e, &p, Hit::Pick(row(Part::Style, "Border"), 2)));
        assert_eq!(changed.style.edge, preset::Edge::Gradient);
        assert_eq!(click(&mut e, &p, Hit::Pick(row(Part::Style, "Border"), 0)), Action::None);
        let font = row(Part::Style, "Font");
        let next = saved(click(&mut e, &p, Hit::Arrow(font, true)));
        assert_eq!(next.font.as_deref(), Some(text::available()[0].as_str()));
        assert_eq!(saved(click(&mut e, &next, Hit::Arrow(font, false))), p);

        let mut e = open(&p, Tab::Section(Part::Bar));
        assert!(!saved(click(&mut e, &p, Hit::Switch(row(Part::Bar, "Keep windows below the bar")))).bar.unwrap().reserve);
        assert_eq!(saved(click(&mut e, &p, Hit::Pick(row(Part::Bar, "Clock"), 1))).bar.unwrap().clock, preset::Place::Center);
    }

    #[test]
    fn wheel_changes_number_under_cursor() {
        let p = full();
        let mut e = open(&p, Tab::Section(Part::Dock));
        assert_eq!(send(&mut e, &p, Event::Wheel { delta: 1.0 }), Action::None);
        let size = row(Part::Dock, "Icon size");
        e.cursor = find(&e, &p, Hit::Row(size)).center();
        assert_eq!(saved(send(&mut e, &p, Event::Wheel { delta: 1.0 })).dock.unwrap().icon_size, 47.0);
        assert_eq!(saved(send(&mut e, &p, Event::Wheel { delta: -0.5 })).dock.unwrap().icon_size, 45.0);
    }

    #[test]
    fn disabled_block_keeps_settings() {
        let mut p = full();
        p.dock.as_mut().unwrap().pinned = vec!["Steam".into()];
        let mut e = open(&p, Tab::Blocks);
        let off = saved(click(&mut e, &p, Hit::Block(Part::Dock)));
        assert!(off.dock.is_none());
        assert_eq!(saved(click(&mut e, &off, Hit::Block(Part::Dock))), p);
    }

    #[test]
    fn scratch_needs_second_click_and_is_reversible() {
        let p = full();
        let mut e = Editor::default();
        assert_eq!(click(&mut e, &p, Hit::Scratch), Action::None);
        // Любой другой клик отменяет подтверждение.
        click(&mut e, &p, Hit::Tab(Tab::Colors));
        assert_eq!(click(&mut e, &p, Hit::Scratch), Action::None);
        let empty = saved(click(&mut e, &p, Hit::Scratch));
        assert_eq!(empty, Preset { name: p.name.clone(), ..Default::default() });
        assert_eq!(click(&mut e, &empty, Hit::Scratch), Action::None);
        assert!(!e.confirm);
        assert!(saved(click(&mut e, &empty, Hit::Block(Part::Bar))).bar.is_some());
    }

    #[test]
    fn themes_swatches_and_return_to_wallpaper() {
        let p = full();
        let mut e = open(&p, Tab::Colors);
        let nord = saved(click(&mut e, &p, Hit::Theme(5)));
        assert_eq!(nord.colors.accent.as_deref(), Some("#88c0d0"));
        assert_eq!(saved(click(&mut e, &nord, Hit::Theme(0))), p);
        let painted = saved(click(&mut e, &p, Hit::Color(Channel::Accent2, Some("#ffffff"))));
        assert_eq!(painted.colors.accent2.as_deref(), Some("#ffffff"));
        assert_eq!(saved(click(&mut e, &painted, Hit::Color(Channel::Accent2, None))), p);
        for (name, colors) in &THEMES[1..] {
            let [back, accent, second, ink] = colors.map(|c| Rgb::from_hex(c).unwrap_or_else(|| panic!("{name}: {c}")));
            assert!(contrast(ink, back) >= 4.5, "{name}");
            assert!(contrast(accent, back) >= 2.0 && contrast(second, back) >= 2.0, "{name}");
        }
    }

    #[test]
    fn grey_colour_remembers_its_hue() {
        let mut p = full();
        p.colors.accent = Some("#ff0000".into());
        let mut e = open(&p, Tab::Colors);
        let a = tone_area(1);
        let y = a.center().1;
        let grey = saved(send(&mut e, &p, Event::Press { x: a.x, y }));
        assert_eq!(grey.colors.accent.as_deref(), Some("#808080"));
        let back = saved(send(&mut e, &grey, Event::Drag { x: a.x + a.w, y }));
        assert_eq!(back.colors.accent.as_deref(), Some("#ff0000"));
    }

    #[test]
    fn cards_open_other_presets() {
        let p = full();
        let mut e = Editor::default();
        send(&mut e, &p, Event::Opened);
        assert!(e.gallery.len() >= 4);
        assert_eq!(click(&mut e, &p, Hit::Card(0)), Action::OpenPreset(e.gallery[0].0.clone()));
        // Открытый файл заново не открываем.
        let info = Info { file: Some(e.gallery[0].0.clone()), ..Default::default() };
        let (x, y) = find(&e, &p, Hit::Card(0)).center();
        assert_eq!(with(&p, &info, |ctx| e.event(ctx, Event::Click { x, y })), Action::None);
        assert_eq!(click(&mut e, &p, Hit::Fork), Action::Fork);
    }

    #[test]
    fn buttons_and_keys() {
        let p = full();
        let mut e = Editor::default();
        assert_eq!(click(&mut e, &p, Hit::Close), Action::Close);
        assert_eq!(send(&mut e, &p, Event::Key(Key::Escape)), Action::Close);
        send(&mut e, &p, Event::Char('0'));
        assert_eq!(e.tab, Tab::Section(Part::Bar));
        // Вкладка выключенного блока пропадает.
        send(&mut e, &Preset::default(), Event::Key(Key::Tab));
        assert_eq!(e.tab, Tab::Blocks);
    }

    /// По виджету каждого вида, с подложкой и без.
    fn furnished() -> Preset {
        let mut p = full();
        p.widgets = widget::templates().into_iter().map(|t| t.2).collect();
        p.widgets.push(preset::Widget { metric: preset::Metric::Disk, gauge: Gauge::Segments, click: preset::OnClick::Open, kind: WidgetKind::Meter, ..Default::default() });
        p.widgets.push(preset::Widget { kind: WidgetKind::Shape, figure: preset::Figure::Line, ..Default::default() });
        p
    }

    #[test]
    fn everything_fits_in_window() {
        let p = furnished();
        let fonts = Fonts::load().unwrap();
        let mut pm = tiny_skia::Pixmap::new(8, 8).unwrap();
        let cv = Canvas::new(&mut pm, 1.0, &fonts);
        let mut all_tabs = tabs(&p);
        for i in 0..p.widgets.len() {
            all_tabs.extend([Page::Content, Page::Look, Page::Place].map(|page| Tab::Section(Part::Widget(i, page))));
        }
        for tab in all_tabs {
            let e = Editor { tab, gallery: vec![(PathBuf::new(), Preset::default()); 30], ..Default::default() };
            let all = e.layout(&p);
            for (a, hit) in &all {
                assert!(a.x >= 0.0 && a.y >= 0.0 && a.x + a.w <= W && a.y + a.h <= H, "{tab:?} {hit:?}");
            }
            let Tab::Section(part) = tab else { continue };
            if let Part::Widget(i, _) = part {
                let bottom = all.iter().filter(|(_, h)| matches!(h, Hit::Row(_))).map(|(a, _)| a.y + a.h).fold(0.0, f32::max);
                assert!(bottom < find(&e, &p, Hit::Remove(i)).y, "{tab:?}: {bottom}");
            }
            for (i, (r, label, value)) in rows(&mut p.clone(), part).into_iter().enumerate() {
                let end = r.x + 14.0 + cv.width(Weight::Regular, label, 14.0);
                let mine = |h: &Hit| matches!(h, Hit::Pick(r, _) | Hit::Slider(r) | Hit::Arrow(r, _) | Hit::Field(r) | Hit::Swatch(r, _) | Hit::Choose(r) if *r == i);
                let from = all.iter().filter(|(_, h)| mine(h)).map(|(a, _)| a.x).fold(W - 80.0, f32::min);
                assert!(end + 6.0 <= from, "{label}: {end} и {from}");
                let Value::Pick(c) = value else { continue };
                if c.titles().len() <= 6 {
                    let w = segments(r, c.titles().len())[0].w;
                    for title in c.titles() {
                        assert!(cv.width(Weight::Bold, title, 12.0) <= w - 6.0, "{label}: {title}");
                    }
                }
            }
        }
        for (title, _) in OFFERED {
            assert!(cv.width(Weight::Regular, title, 11.0) <= var(Area::new(LEFT, 0.0, WIDE, 200.0), 0).w - 4.0, "{title}");
        }
        for kind in 0..14 {
            let mut k = WidgetKind::Text;
            k.set(kind);
            assert!(cv.width(Weight::Regular, advice(k), 12.0) <= WIDE, "{k:?}");
        }
    }

    #[test]
    fn widgets_are_added_copied_reordered_and_removed() {
        let mut p = full();
        let mut e = open(&p, Tab::Widgets);
        p = saved(click(&mut e, &p, Hit::Add(0)));
        assert_eq!((p.widgets.len(), e.selected()), (1, Some(0)));
        click(&mut e, &p, Hit::Back);
        p = saved(click(&mut e, &p, Hit::Add(5)));
        let first = p.widgets[0].clone();
        assert_ne!((first.x, first.y), (p.widgets[1].x, p.widgets[1].y));
        click(&mut e, &p, Hit::Back);
        // Открытая страница едет за своим виджетом.
        click(&mut e, &p, Hit::Open(0));
        p = saved(click(&mut e, &p, Hit::Raise(0)));
        assert_eq!((e.selected(), &p.widgets[1]), (Some(1), &first));
        assert_eq!(click(&mut e, &p, Hit::Raise(1)), Action::None);
        p = saved(click(&mut e, &p, Hit::Copy(1)));
        assert_eq!((e.selected(), p.widgets.len()), (Some(2), 3));
        p = saved(click(&mut e, &p, Hit::Remove(2)));
        assert_eq!((e.tab, p.widgets.len()), (Tab::Widgets, 2));
        click(&mut e, &p, Hit::Open(0));
        press(&mut e, &mut p, Key::Delete);
        assert_eq!(p.widgets, [first]);
        // Открытый виджет исчез вместе с пресетом — остаёмся в списке.
        click(&mut e, &p, Hit::Open(0));
        send(&mut e, &full(), Event::Wheel { delta: 0.0 });
        assert_eq!(e.tab, Tab::Widgets);
        // Больше предела не добавить.
        let crowd = Preset { widgets: vec![Default::default(); MAX_WIDGETS], ..full() };
        assert_eq!(click(&mut e, &crowd, Hit::Add(0)), Action::None);
    }

    #[test]
    fn desktop_selects_and_arrows_nudge() {
        let mut p = furnished();
        let mut e = open(&p, Tab::Colors);
        assert_eq!(send(&mut e, &p, Event::Select(3)), Action::None);
        assert_eq!(e.selected(), Some(3));
        let before = p.widgets[3].x;
        for _ in 0..10 {
            press(&mut e, &mut p, Key::Right);
        }
        let moved = (p.widgets[3].x - before) * 1920.0;
        assert!((6.0..14.0).contains(&moved), "{moved}");
        p.widgets[3].locked = true;
        assert_eq!(send(&mut e, &p, Event::Key(Key::Left)), Action::None);
        assert_eq!(send(&mut e, &p, Event::Key(Key::Undo)), Action::Undo);
    }

    #[test]
    fn typing_into_fields() {
        let mut p = full();
        p.widgets = vec![preset::Widget { text: "ab".into(), ..Default::default() }];
        let mut e = open(&p, Tab::Widgets);
        click(&mut e, &p, Hit::Open(0));
        // Клик мимо букв ставит каретку в конец.
        click(&mut e, &p, Hit::Field(0));
        write(&mut e, &mut p, "в\nг9");
        assert_eq!(p.widgets[0].text, "abв\nг9");
        press(&mut e, &mut p, Key::Up);
        press(&mut e, &mut p, Key::Backspace { ctrl: false });
        assert_eq!(p.widgets[0].text, "aв\nг9");
        press(&mut e, &mut p, Key::Delete);
        assert_eq!(p.widgets[0].text, "a\nг9");
        press(&mut e, &mut p, Key::PageDown);
        press(&mut e, &mut p, Key::Backspace { ctrl: true });
        assert_eq!(p.widgets[0].text, "a\n");
        p = saved(click(&mut e, &p, Hit::Var(0, 0)));
        assert_eq!(p.widgets[0].text, "a\n{time}");
        // Escape закрывает сначала поле, потом окно.
        assert_eq!(send(&mut e, &p, Event::Key(Key::Escape)), Action::None);
        assert!(e.typing.is_none());
        assert_eq!(send(&mut e, &p, Event::Key(Key::Escape)), Action::Close);
        // Переменная без открытого поля дописывается в конец.
        p = saved(click(&mut e, &p, Hit::Var(0, 10)));
        assert_eq!(p.widgets[0].text, "a\n{time}{cpu}");
        // Отмена снаружи закрывает поле, и старый текст не возвращается.
        p.widgets[0].text = "z".into();
        send(&mut e, &p, Event::Wheel { delta: 0.0 });
        assert!(e.typing.is_none());
    }

    #[test]
    fn colours_can_be_typed_and_picked() {
        let mut p = full();
        p.widgets = vec![Default::default()];
        let mut e = open(&p, Tab::Widgets);
        click(&mut e, &p, Hit::Open(0));
        click(&mut e, &p, Hit::Page(Page::Look));
        let row = fields(&mut p.clone(), Part::Widget(0, Page::Look)).iter().position(|(l, _)| *l == "Main color").unwrap();
        p = saved(click(&mut e, &p, Hit::Swatch(row, 2)));
        assert_eq!(p.widgets[0].color, Tone::Accent2);
        p = saved(click(&mut e, &p, Hit::Swatch(row, 7)));
        assert_eq!(p.widgets[0].color, Tone::Custom(Rgb(255, 95, 109)));
        click(&mut e, &p, Hit::Field(row));
        press(&mut e, &mut p, Key::Backspace { ctrl: true });
        // Пока код не дописан, цвет прежний.
        write(&mut e, &mut p, "01020");
        assert_eq!(p.widgets[0].color, Tone::Custom(Rgb(255, 95, 109)));
        write(&mut e, &mut p, "3");
        assert_eq!(p.widgets[0].color, Tone::Custom(Rgb(1, 2, 3)));

        click(&mut e, &p, Hit::Tab(Tab::Colors));
        click(&mut e, &p, Hit::Hex(Channel::Accent));
        press(&mut e, &mut p, Key::Backspace { ctrl: true });
        write(&mut e, &mut p, "#0a0b0c");
        assert_eq!(p.colors.accent.as_deref(), Some("#0a0b0c"));
    }

    #[test]
    fn chooser_finds_fonts_apps_and_long_lists() {
        let mut p = full();
        let mut e = open(&p, Tab::Section(Part::Dock));
        let apps = row(Part::Dock, "Apps");
        click(&mut e, &p, Hit::Choose(apps));
        for name in ["Gamma", "Alpha"] {
            let i = e.chooser.as_ref().unwrap().list.iter().position(|n| n == name).unwrap();
            p = saved(click(&mut e, &p, Hit::Option(i)));
        }
        assert_eq!(p.dock.as_ref().unwrap().pinned, ["Gamma", "Alpha"]);
        write(&mut e, &mut p, "gam");
        assert_eq!(e.chooser.as_ref().unwrap().list, ["Gamma"]);
        p = saved(click(&mut e, &p, Hit::Option(0)));
        assert_eq!(p.dock.as_ref().unwrap().pinned, ["Alpha"]);
        assert_eq!(send(&mut e, &p, Event::Key(Key::Escape)), Action::None);
        assert!(e.chooser.is_none());

        let mut e = open(&p, Tab::Section(Part::Style));
        click(&mut e, &p, Hit::Choose(row(Part::Style, "Font")));
        write(&mut e, &mut p, "consol");
        p = saved(send(&mut e, &p, Event::Key(Key::Enter)));
        assert_eq!(p.font.as_deref(), Some("Consolas"));
        assert!(e.chooser.is_none());
        // Клик мимо окошка только закрывает его.
        click(&mut e, &p, Hit::Choose(row(Part::Style, "Font")));
        assert_eq!(send(&mut e, &p, Event::Click { x: 60.0, y: 100.0 }), Action::None);
        assert!(e.chooser.is_none() && e.tab == Tab::Section(Part::Style));

        p.widgets = vec![preset::Widget { kind: WidgetKind::Meter, ..Default::default() }];
        send(&mut e, &p, Event::Select(0));
        click(&mut e, &p, Hit::Choose(0));
        assert_eq!(e.chooser.as_ref().unwrap().list.len(), preset::Metric::COUNT);
        assert_eq!(saved(click(&mut e, &p, Hit::Option(2))).widgets[0].metric, preset::Metric::Gpu);
    }

    #[test]
    fn command_needs_permission() {
        let mut p = full();
        p.widgets = vec![preset::Widget { kind: WidgetKind::Command, ..Default::default() }];
        let mut e = Editor::default();
        send(&mut e, &p, Event::Select(0));
        assert_eq!(click(&mut e, &p, Hit::Do(Do::Allow)), Action::None);
        p.widgets[0].text = "ver".into();
        assert_eq!(click(&mut e, &p, Hit::Do(Do::Allow)), Action::Allow("ver".into()));
    }

    #[test]
    fn select_all_replaces_erases_and_moves() {
        let mut p = full();
        let mut e = open(&p, Tab::Section(Part::General));
        let name = row(Part::General, "Name of this preset");
        click(&mut e, &p, Hit::Field(name));
        press(&mut e, &mut p, Key::All);
        assert_eq!(p.name, "Тест", "само выделение ничего не меняет");
        write(&mut e, &mut p, "Моё");
        assert_eq!(p.name, "Моё");
        // Стрелка ставит каретку к своему краю.
        press(&mut e, &mut p, Key::All);
        press(&mut e, &mut p, Key::Left);
        write(&mut e, &mut p, "1");
        assert_eq!(p.name, "1Моё");
        press(&mut e, &mut p, Key::All);
        press(&mut e, &mut p, Key::Backspace { ctrl: false });
        write(&mut e, &mut p, "да");
        assert_eq!(p.name, "да");
    }

    #[test]
    fn renaming_keeps_the_field_open() {
        let mut p = full();
        p.name = "Old".into();
        let mut e = open(&p, Tab::Section(Part::General));
        let name = row(Part::General, "Name of this preset");
        click(&mut e, &p, Hit::Field(name));
        write(&mut e, &mut p, " one");
        assert_eq!(p.name, "Old one");
        assert!(e.typing.is_some());
        // А с другим пресетом поле закрывается.
        send(&mut e, &full(), Event::Wheel { delta: 0.0 });
        assert!(e.typing.is_none());
    }

    #[test]
    fn tiling_picture_moves_to_the_new_layout_and_settles() {
        const MOST: usize = 400;
        let picture = |e: &mut Editor, p: &Preset, step: f32| {
            let info = Info { step, frame: step, ..Default::default() };
            let mut pm = tiny_skia::Pixmap::new(W as u32, H as u32).unwrap();
            let busy = with(p, &info, |ctx| {
                let busy = e.update(ctx, (-1e4, -1e4));
                e.draw(ctx, &mut Canvas::new(&mut pm, 1.0, ctx.fonts));
                busy
            });
            // Только сама картинка: строки сверху меняются по-своему.
            let from = (H - 340.0) as usize * W as usize * 4;
            (pm.data()[from..].to_vec(), busy)
        };
        let with_tiles = |change: &dyn Fn(&mut preset::Tiling)| {
            let mut p = full();
            p.tiling.on = true;
            change(&mut p.tiling);
            p
        };
        let looks = [
            full(),
            with_tiles(&|_| {}),
            with_tiles(&|t| t.layout = preset::Tiles::Columns),
            with_tiles(&|t| t.layout = preset::Tiles::Master),
            with_tiles(&|t| t.gap = 40.0),
            with_tiles(&|t| t.margin = 70.0),
        ];
        let still = looks.each_ref().map(|p| picture(&mut open(p, Tab::Section(Part::Tiling)), p, 0.0).0);
        for i in 0..looks.len() {
            assert!((0..i).all(|k| still[k] != still[i]), "настройка {i} на картинке не видна");
        }
        // Настройку меняют на ходу: окна едут, а не прыгают, и останавливаются там же, где встали бы сразу.
        let step = 1.0 / 75.0;
        let mut e = open(&looks[0], Tab::Section(Part::Tiling));
        for (p, end) in looks.iter().zip(&still) {
            assert!(picture(&mut e, p, step).0 != *end || p == &looks[0]);
            let frames = (0..MOST).take_while(|_| picture(&mut e, p, step).1).count();
            assert!(frames < MOST);
            assert!(picture(&mut e, p, step).0 == *end);
        }
    }

    #[test]
    fn long_text_keeps_the_caret_in_sight() {
        let fonts = Fonts::load().unwrap();
        let text = "очень длинная строка ".repeat(20);
        let shown = view(&fonts, &text, Some(text.len()), 1, 200.0);
        assert!(shown[0].0 > 0 && shown[0].0 + shown[0].1.len() == text.len());
        assert!(fonts.width(Weight::Regular, &shown[0].1, TYPE) <= 202.0);
        assert_eq!(view(&fonts, &text, None, 1, 200.0)[0].0, 0);
        let lines = (0..30).map(|i| i.to_string()).collect::<Vec<_>>().join("\n");
        assert_eq!(view(&fonts, &lines, Some(lines.len()), 5, 200.0).last().unwrap().1, "29");
        assert_eq!(view(&fonts, "", Some(0), 5, 200.0), [(0, String::new())]);
    }

    #[test]
    fn a_refusal_from_windows_is_explained() {
        let p = full();
        let shot = |part, refused: bool| {
            let mut e = open(&p, Tab::Section(part));
            let info = Info { scale: 1.0, ..Default::default() };
            if refused {
                info.notices.refuse();
            }
            with(&p, &info, |ctx| {
                let area = e.bounds(ctx);
                let mut pm = tiny_skia::Pixmap::new(area.w as u32, area.h as u32).unwrap();
                e.update(ctx, (-1e4, -1e4));
                e.draw(ctx, &mut Canvas::new(&mut pm, 1.0, ctx.fonts));
                pm
            })
        };
        assert!(shot(Part::Island, true).data() != shot(Part::Island, false).data());
        assert!(shot(Part::General, true).data() == shot(Part::General, false).data());
    }
}
