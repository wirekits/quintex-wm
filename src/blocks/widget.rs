//! Виджет, который пользователь добавил сам: текст, часы, приборы, плеер, картинка и прочее.
//! Все поля берутся из `preset::Widget`; сколько виджетов в пресете, столько таких блоков.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use tiny_skia::{IntSize, Pixmap};

use crate::block::{Action, Block, Ctx, Event, MediaKey};
use crate::draw::{glyph, Area, Canvas, Weight};
use crate::motion::{self, Reel, Spring, Tweens};
use crate::palette::{readable, Palette, Rgb};
use crate::preset::{
    Style,
    Align, Boldness, Dial, Figure, Flip, Gauge, Idle, Metric, OnClick, Sheet, Surface, Tone, Wave, When, Widget as Config, WidgetKind as Kind,
};
use crate::sense::BANDS;
use crate::template::{self, days_in, month_name};

/// Уголок, за который виджет растягивают.
const GRIP: f32 = 20.0;
const LEADING: f32 = 1.28;

#[derive(Debug, Clone, Copy, PartialEq, Hash)]
enum Hit {
    Media(MediaKey),
    /// Строка списка дел.
    Line(usize),
    App(usize),
    Reset,
}

#[derive(Default)]
struct Timer {
    started: Option<Instant>,
    banked: Duration,
    rang: bool,
}

impl Timer {
    fn passed(&self) -> Duration {
        self.banked + self.started.map_or(Duration::ZERO, |t| t.elapsed())
    }

    /// Секунды на табло и доля пути; ноль минут — секундомер.
    fn face(&self, minutes: u32) -> (u64, Option<f32>) {
        let (passed, all) = (self.passed().as_secs_f32(), minutes as f32 * 60.0);
        if minutes == 0 {
            (passed as u64, None)
        } else {
            ((all - passed).max(0.0).ceil() as u64, Some((passed / all).min(1.0)))
        }
    }

    fn toggle(&mut self, minutes: u32) {
        if self.face(minutes).1 == Some(1.0) {
            *self = Timer::default();
        } else if self.started.is_some() {
            self.banked = self.passed();
            self.started = None;
        } else {
            self.started = Some(Instant::now());
        }
    }
}

/// Кадры картинки и сколько каждый держится. У обычной картинки кадр один.
type Frames = Vec<(Pixmap, Duration)>;

#[derive(Default)]
struct Picture {
    /// Что загружено или загружается: файл и размер в пикселях.
    key: Option<(PathBuf, u32, u32)>,
    loading: Option<Receiver<Frames>>,
    frames: Frames,
    since: Option<Instant>,
    /// Список файлов папки и когда его прочли.
    folder: Option<(PathBuf, Vec<PathBuf>, Instant)>,
}

/// Картинки папки по порядку имён; у файла их нет.
pub fn pictures(folder: &Path) -> Vec<PathBuf> {
    const ENDINGS: [&str; 6] = ["jpg", "jpeg", "png", "gif", "webp", "bmp"];
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).collect();
    files.retain(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| ENDINGS.contains(&e.to_lowercase().as_str())));
    files.sort();
    files
}

fn load(path: &Path, w: u32, h: u32) -> Option<Frames> {
    use image::{imageops::FilterType, AnimationDecoder, DynamicImage};
    /// Больше в памяти не держим: длинная гифка просто обрежется.
    const LIMIT: usize = 96 << 20;
    let ready = |img: DynamicImage| {
        let mut data = img.resize_to_fill(w, h, FilterType::Triangle).to_rgba8().into_raw();
        for p in data.chunks_exact_mut(4) {
            let a = p[3] as u16;
            p[..3].iter_mut().for_each(|c| *c = (*c as u16 * a / 255) as u8);
        }
        Pixmap::from_vec(data, IntSize::from_wh(w, h)?)
    };
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif")) {
        let file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
        let frames = image::codecs::gif::GifDecoder::new(file).ok()?.into_frames();
        let most = (LIMIT / (w as usize * h as usize * 4).max(1)).max(1);
        let all: Frames = frames
            .take(most)
            .map_while(Result::ok)
            .filter_map(|f| {
                let delay = Duration::from(f.delay()).max(Duration::from_millis(20));
                ready(DynamicImage::ImageRgba8(f.into_buffer())).map(|p| (p, delay))
            })
            .collect();
        return Some(all);
    }
    ready(image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?).map(|p| vec![(p, Duration::MAX)])
}

impl Picture {
    /// Какой файл показывать: сам файл или очередной из папки.
    fn choose(&mut self, source: &str, every: f32) -> Option<PathBuf> {
        let path = PathBuf::from(source.trim().trim_matches('"'));
        if !path.is_absolute() {
            return None;
        }
        if self.folder.as_ref().is_none_or(|(p, _, at)| *p != path || at.elapsed() > Duration::from_secs(30)) {
            self.folder = Some((path.clone(), pictures(&path), Instant::now()));
        }
        let files = &self.folder.as_ref()?.1;
        if files.is_empty() {
            return Some(path);
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64();
        Some(files[(now / every.max(1.0) as f64) as usize % files.len()].clone())
    }

    /// true — появилась новая картинка.
    fn update(&mut self, c: &Config, w: u32, h: u32) -> bool {
        if let Some(frames) = self.loading.as_ref().and_then(|r| r.try_recv().ok()) {
            self.loading = None;
            self.frames = frames;
            self.since = Some(Instant::now());
            return true;
        }
        let Some(path) = self.choose(&c.text, c.every) else {
            self.key = None;
            return !std::mem::take(&mut self.frames).is_empty();
        };
        let key = Some((path.clone(), w, h));
        // Пока тянут за уголок, не запускаем загрузку на каждый пиксель.
        if self.loading.is_none() && self.key != key {
            self.key = key;
            let (tx, rx) = std::sync::mpsc::channel();
            self.loading = Some(rx);
            std::thread::spawn(move || {
                let _ = tx.send(load(&path, w, h).unwrap_or_default());
            });
        }
        false
    }

    /// Номер кадра на сейчас.
    fn frame(&self) -> usize {
        let Some(since) = self.since.filter(|_| self.frames.len() > 1) else { return 0 };
        let all: Duration = self.frames.iter().map(|f| f.1).sum();
        let mut at = Duration::from_secs_f64(since.elapsed().as_secs_f64() % all.as_secs_f64().max(0.02));
        for (i, (_, delay)) in self.frames.iter().enumerate() {
            if at < *delay {
                return i;
            }
            at -= *delay;
        }
        0
    }
}

pub struct Widget {
    index: usize,
    kind: Kind,
    /// Секунда, за которую на графике последнее значение.
    beat: u64,
    /// Что нарисовано: пока не меняется, не перерисовываем.
    digest: String,
    flags: (u64, bool, bool, bool),
    hover: Option<Hit>,
    hits: Vec<(Hit, Area)>,
    size: (f32, f32),
    /// Настройки, для которых посчитан размер.
    seen: Option<Config>,
    levels: Vec<f32>,
    picture: Picture,
    timer: Timer,
    moves: Tweens,
    /// Надписи с прокручивающимися цифрами, по порядку рисования.
    reels: Vec<Reel>,
    rolling: bool,
    melt: bool,
    /// На чём держат кнопку мыши; внешний Some — на самом виджете.
    down: Option<Option<Hit>>,
    /// Секундная стрелка.
    tick: Option<Spring>,
    /// Сколько прибор показывает, к чему идёт и в каком положении нарисован.
    level: Option<(f32, f32, i32)>,
    /// Когда на графике появилось последнее значение и на сколько шагов он с тех пор уехал.
    scroll: (Option<Instant>, f32),
    /// Угол вращения.
    spin: f32,
    /// Виджет ещё не повёрнутый: пока крутится, содержимое не рисуем заново.
    flat: Option<(FlatKey, Pixmap)>,
    fresh: bool,
}

/// Описание виджета, которого сейчас не видно.
const HIDDEN: &str = "\0";

type FlatKey = (Palette, Style, u64, f32, (f32, f32), Option<String>);

/// Градусов в секунду.
const SPIN: f32 = 20.0;

/// Крупные цифры и часы прокручиваются, остальное меняется сразу.
fn rolls(c: &Config) -> bool {
    match c.kind {
        Kind::Text | Kind::Command => c.size >= 28.0 || c.text.contains("{time"),
        Kind::Meter => c.size >= 28.0,
        Kind::Timer => true,
        _ => false,
    }
}

/// Текст без цифр: пока он тот же, проступать новой надписи незачем.
fn words(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|c| !c.is_ascii_digit() && !".,:%–".contains(*c))
}

/// Длина хода прибора в пикселях: чаще, чем на пиксель, его не перерисовываем.
fn travel(c: &Config, (w, h): (f32, f32)) -> f32 {
    let (w, h) = (w - 2.0 * c.padding, h - 2.0 * c.padding);
    match c.gauge {
        Gauge::Ring => w.min(h) * std::f32::consts::PI,
        Gauge::Arc => w.min(h) * std::f32::consts::PI * 0.75,
        Gauge::Bar => w,
        Gauge::Column => h,
        Gauge::Segments => c.count as f32,
        Gauge::Graph | Gauge::Number => 1.0,
    }
}

fn weight(b: Boldness) -> Weight {
    match b {
        Boldness::Thin => Weight::Thin,
        Boldness::Regular => Weight::Regular,
        Boldness::Bold => Weight::Bold,
        Boldness::Heavy => Weight::Heavy,
    }
}

fn wide(ctx: &Ctx, w: Weight, text: &str, size: f32) -> f32 {
    ctx.fonts.width(w, text, size)
}

/// Кусок строки и второй ли у него цвет.
type Piece = (String, bool);

/// Делит текст на строки не шире `max`. `*между звёздочек*` — второй цвет.
fn lines(ctx: &Ctx, c: &Config, text: &str, max: f32) -> Vec<(Vec<Piece>, f32)> {
    let w = weight(c.weight);
    let mut out = Vec::new();
    for source in text.split('\n') {
        // Одинокая звёздочка — просто звёздочка.
        let pairs = source.matches('*').count() / 2 * 2;
        let mut words: Vec<Piece> = Vec::new();
        for (i, part) in source.splitn(pairs + 1, '*').enumerate() {
            words.extend(part.split_inclusive(' ').map(|s| (s.to_string(), i % 2 == 1)));
        }
        let (mut line, mut width): (Vec<Piece>, f32) = (Vec::new(), 0.0);
        for (word, second) in words {
            let mut more = wide(ctx, w, &word, c.size);
            let mut word = word;
            if width > 0.0 && width + wide(ctx, w, word.trim_end(), c.size) > max {
                out.push((std::mem::take(&mut line), width));
                width = 0.0;
            }
            if more > max && wide(ctx, w, word.trim_end(), c.size) > max {
                word = ctx.fonts.fit(w, &word, c.size, max);
                more = wide(ctx, w, &word, c.size);
            }
            width += more;
            match line.last_mut() {
                Some((text, same)) if *same == second => *text += &word,
                _ => line.push((word, second)),
            }
        }
        out.push((line, width));
    }
    out
}

/// Содержимое текстового виджета прямо сейчас.
fn content(ctx: &Ctx, c: &Config) -> String {
    match c.kind {
        Kind::Command if c.text.trim().is_empty() => "Type a command in settings".into(),
        Kind::Command if !ctx.info.allowed.contains(&c.text) => "Turn on “Run it” in settings".into(),
        Kind::Command => ctx.info.outputs.iter().find(|(k, _)| *k == c.text).map_or("…".into(), |(_, v)| v.clone()),
        _ => template::render(&c.text, ctx.info),
    }
}

/// Дело: номер строки, сделано ли, текст.
fn tasks(text: &str) -> impl Iterator<Item = (usize, bool, &str)> {
    text.split('\n').enumerate().filter(|(_, l)| !l.trim().is_empty()).map(|(i, l)| match l.strip_prefix("x ") {
        Some(rest) => (i, true, rest),
        None => (i, false, l),
    })
}

fn toggled(text: &str, line: usize) -> String {
    let flip = |l: &str| l.strip_prefix("x ").map_or(format!("x {l}"), String::from);
    text.split('\n').enumerate().map(|(i, l)| if i == line { flip(l) } else { l.to_string() }).collect::<Vec<_>>().join("\n")
}

pub fn names(text: &str) -> Vec<&str> {
    text.split([',', '\n']).map(str::trim).filter(|n| !n.is_empty()).collect()
}

fn per_row(c: &Config, all: usize) -> usize {
    if c.count == 0 { all } else { (c.count as usize).min(all) }.max(1)
}

/// Размер задаёт содержимое: за уголок тогда меняют кегль, а не ширину.
pub fn scalable(kind: Kind) -> bool {
    matches!(kind, Kind::Text | Kind::Command | Kind::Calendar | Kind::Timer | Kind::Weather | Kind::Apps)
}

/// Размер виджета вместе с полями, без поворота и свечения.
pub fn extent(ctx: &Ctx, c: &Config) -> (f32, f32) {
    let before = ctx.fonts.choose(c.font.as_deref());
    let s = c.size;
    let (w, h) = match c.kind {
        Kind::Text | Kind::Command => {
            let text = content(ctx, c);
            let all = lines(ctx, c, if text.is_empty() { "Text" } else { &text }, c.w);
            (all.iter().map(|l| l.1).fold(s * 0.5, f32::max) + 2.0, all.len() as f32 * s * LEADING)
        }
        Kind::Calendar => {
            let now = ctx.info.now;
            let rows = (offset(ctx, c) + days_in(now.year, now.month)).div_ceil(7);
            (7.0 * s * 2.1, (rows as f32 + 2.0) * s * 1.95)
        }
        Kind::Timer => {
            let hours = c.count >= 60 || c.count == 0;
            (wide(ctx, weight(c.weight), if hours { "0:00:00" } else { "00:00" }, s) + s * 0.9, s * if c.extra { 1.5 } else { 1.2 })
        }
        Kind::Weather => (s * 6.6, s * if c.extra { 3.9 } else { 1.9 }),
        Kind::Apps => {
            let all = names(&c.text).len().max(1);
            let row = per_row(c, all);
            let step = s * 1.28;
            (row as f32 * step - s * 0.28, all.div_ceil(row) as f32 * step - s * 0.28)
        }
        Kind::Todo => {
            let rows = tasks(&c.text).count().max(1) as f32 + if c.caption.is_empty() { 0.0 } else { 1.2 };
            (c.w - 2.0 * c.padding, rows * s * 1.75)
        }
        _ => (c.w - 2.0 * c.padding, c.h - 2.0 * c.padding),
    };
    ctx.fonts.restore(before);
    ((w.max(8.0) + 2.0 * c.padding).ceil(), (h.max(2.0) + 2.0 * c.padding).ceil())
}

/// Пустых клеток перед первым числом месяца.
fn offset(ctx: &Ctx, c: &Config) -> u32 {
    let now = ctx.info.now;
    let first = (now.weekday + 35 - (now.day - 1) % 7) % 7;
    if c.extra { (first + 6) % 7 } else { first }
}

/// Место виджета на экране, без поворота.
pub fn frame(screen: Area, c: &Config, (w, h): (f32, f32)) -> Area {
    Area::new(((screen.w - w) * c.x).round(), ((screen.h - h) * c.y).round(), w, h)
}

/// Доля свободного места, при которой край окажется в точке `at`.
pub fn share(at: f32, size: f32, span: f32) -> f32 {
    let free = span - size;
    if free.abs() < 1.0 { 0.5 } else { ((at / free).clamp(0.0, 1.0) * 1e4).round() / 1e4 }
}

/// Притягивает край или середину к краям экрана, его середине и соседям.
pub fn snap(at: f32, size: f32, span: f32, others: &[(f32, f32)]) -> f32 {
    const PULL: f32 = 7.0;
    let mut targets = vec![0.0, span / 2.0, span];
    targets.extend(others.iter().flat_map(|(a, s)| [*a, a + s / 2.0, a + s]));
    let moves = targets.iter().flat_map(|t| [t - at, t - at - size / 2.0, t - at - size]);
    let best = moves.filter(|d| d.abs() <= PULL).min_by(|a, b| a.abs().total_cmp(&b.abs()));
    at + best.unwrap_or(0.0)
}

fn shown(ctx: &Ctx, c: &Config) -> bool {
    ctx.info.editing
        || match c.when {
            When::Always => true,
            When::Music => ctx.info.media.as_ref().is_some_and(|m| m.playing),
            When::Desktop => ctx.info.window_title.is_empty(),
        }
}

/// Поля окна под ореол.
fn halo(ctx: &Ctx, c: &Config) -> f32 {
    if c.sheet == Sheet::Off { 0.0 } else { ctx.preset.style.halo(14.0) }
}

/// Размер повёрнутого прямоугольника.
fn turned((w, h): (f32, f32), degrees: f32) -> (f32, f32) {
    let (s, c) = degrees.to_radians().sin_cos();
    // Синус прямого угла не ровно ноль: лишние доли пикселя раздули бы окно.
    let tidy = |v: f32| (v * 100.0).round() / 100.0;
    (tidy((w * c).abs() + (h * s).abs()), tidy((w * s).abs() + (h * c).abs()))
}

/// Сколько места нужно виджету под его углом, а вращающемуся — под любым.
fn room(c: &Config, (w, h): (f32, f32)) -> (f32, f32) {
    if c.idle == Idle::Spin {
        let d = w.hypot(h).ceil();
        return (d, d);
    }
    turned((w, h), c.tilt)
}

fn short(m: Metric) -> &'static str {
    match m {
        Metric::Cpu => "CPU",
        Metric::Ram => "RAM",
        Metric::Gpu | Metric::Heat => "GPU",
        Metric::Disk => "Disk",
        Metric::Battery => "Battery",
        Metric::Volume => "Volume",
        Metric::Download => "Down",
        Metric::Upload => "Up",
    }
}

fn reading(m: Metric, value: Option<f32>) -> String {
    match (m, value) {
        (_, None) => "–".into(),
        (Metric::Heat, Some(v)) => format!("{v:.0}°"),
        (Metric::Download | Metric::Upload, Some(v)) => template::bytes(v as f64) + "/s",
        (_, Some(v)) => format!("{:.0}%", v * 100.0),
    }
}

/// Кисть виджета: цвета, шрифт и тень уже выбраны.
struct Pen<'a> {
    c: &'a Config,
    pal: Palette,
    /// Рисовать тень под текстом.
    shade: bool,
    main: Rgb,
    second: Rgb,
    flip: Flip,
}

impl Pen<'_> {
    /// То же, что `text`, но меняющиеся знаки прокатываются.
    #[allow(clippy::too_many_arguments)]
    fn reel(&self, cv: &mut Canvas, reel: &Reel, text: &str, x: f32, base: f32, size: f32, w: Weight, color: Rgb, alpha: f32) {
        for (piece, dx, dy, part) in reel.pieces(text, self.flip, |t| cv.width(w, t, size)) {
            self.text(cv, &piece, x + dx, base + dy * size, size, w, color, alpha * part);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn text(&self, cv: &mut Canvas, text: &str, x: f32, base: f32, size: f32, w: Weight, color: Rgb, alpha: f32) {
        if self.shade {
            let d = (size * 0.03).max(1.0);
            cv.text(text, x + d, base + d, size, w, Rgb(0, 0, 0), 0.45 * alpha);
        }
        cv.text(text, x, base, size, w, color, alpha);
    }

    /// Строка в области: по горизонтали как выбрано, по вертикали посередине.
    #[allow(clippy::too_many_arguments)]
    fn label(&self, cv: &mut Canvas, text: &str, a: Area, align: Align, size: f32, w: Weight, color: Rgb, alpha: f32) {
        self.figures(cv, None, text, a, align, size, w, color, alpha);
    }

    #[allow(clippy::too_many_arguments)]
    fn figures(&self, cv: &mut Canvas, reel: Option<&Reel>, text: &str, a: Area, align: Align, size: f32, w: Weight, color: Rgb, alpha: f32) {
        let text = cv.fit(w, text, size, a.w + 1.0);
        let tw = cv.width(w, &text, size);
        let x = match align {
            Align::Left => a.x,
            Align::Center => a.x + (a.w - tw) / 2.0,
            Align::Right => a.x + a.w - tw,
        };
        let base = a.y + a.h / 2.0 + size * 0.36;
        match reel {
            Some(r) => self.reel(cv, r, &text, x, base, size, w, color, alpha),
            None => self.text(cv, &text, x, base, size, w, color, alpha),
        }
    }

    fn weight(&self) -> Weight {
        weight(self.c.weight)
    }
}

impl Widget {
    pub fn new(index: usize) -> Self {
        Self {
            index,
            kind: Kind::Text,
            beat: u64::MAX,
            digest: String::new(),
            flags: (u64::MAX, false, false, false),
            hover: None,
            hits: Vec::new(),
            size: (0.0, 0.0),
            seen: None,
            levels: Vec::new(),
            picture: Picture::default(),
            timer: Timer::default(),
            moves: Tweens::default(),
            reels: Vec::new(),
            rolling: false,
            melt: false,
            down: None,
            tick: None,
            level: None,
            scroll: (None, 1.0),
            spin: 0.0,
            flat: None,
            fresh: true,
        }
    }

    fn config<'a>(&self, ctx: &Ctx<'a>) -> Option<&'a Config> {
        ctx.preset.widgets.get(self.index)
    }

    /// Точка окна -> точка неповёрнутого виджета.
    fn local(&self, ctx: &Ctx, c: &Config, (x, y): (f32, f32)) -> (f32, f32) {
        let ((bw, bh), m) = (room(c, self.size), halo(ctx, c));
        let (dx, dy) = (x - m - bw / 2.0, y - m - bh / 2.0);
        let (s, k) = (-c.tilt - self.spin).to_radians().sin_cos();
        (dx * k - dy * s + self.size.0 / 2.0, dx * s + dy * k + self.size.1 / 2.0)
    }

    fn at(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().find(|(_, a)| a.contains(x, y)).map(|(h, _)| *h)
    }

    fn describe(&self, ctx: &Ctx, c: &Config) -> String {
        let i = ctx.info;
        if !shown(ctx, c) {
            return HIDDEN.into();
        }
        match c.kind {
            Kind::Text | Kind::Command | Kind::Button => content(ctx, c),
            Kind::Analog => format!("{}:{}:{}", i.now.hour, i.now.minute, if c.extra { i.now.second } else { 0 }),
            Kind::Calendar => format!("{:?}", (i.now.year, i.now.month, i.now.day)),
            Kind::Meter => {
                let now = i.metric(c.metric, &c.text).map(|(v, part)| (reading(c.metric, Some(v)), (part * 200.0) as i32));
                let line = if c.gauge == Gauge::Graph { i.beat / 2 } else { 0 };
                format!("{now:?} {line} {}", template::render(&c.caption, i))
            }
            Kind::Player => i.media.as_ref().map_or(String::new(), |m| format!("{}\n{}\n{}\n{}", m.title, m.artist, m.playing, m.art.is_some())),
            Kind::Weather => format!("{:?}", i.weather(&c.text)),
            Kind::Timer => format!("{:?} {}", self.timer.face(c.count), self.timer.started.is_some()),
            Kind::Apps => ctx.apps.list.len().to_string(),
            _ => String::new(),
        }
    }

    /// Полоски тянутся к звуку: вверх быстро, вниз плавно.
    fn dance(&mut self, ctx: &Ctx, c: &Config) -> bool {
        let n = c.count.max(2) as usize;
        self.levels.resize(n, 0.0);
        let sound = &ctx.info.sound;
        let mut moved = false;
        for (i, level) in self.levels.iter_mut().enumerate() {
            let at = i as f32 / (n - 1) as f32 * (BANDS - 1) as f32;
            let get = |k: usize| sound.get(k).copied().unwrap_or(0.0);
            let target = get(at as usize) * (1.0 - at.fract()) + get((at as usize + 1).min(BANDS - 1)) * at.fract();
            let next = motion::glide(*level, target, ctx.info.frame, if target > *level { 0.0195 } else { 0.103 }, 0.0);
            let next = if next < 0.004 { 0.0 } else { next };
            moved |= (next - *level).abs() > 0.002;
            *level = next;
        }
        moved
    }

    /// Двигает прибор к новому значению. true — сдвинулся на видимое расстояние.
    fn gauge(&mut self, ctx: &Ctx, c: &Config) -> bool {
        let part = ctx.info.metric(c.metric, &c.text).map_or(0.0, |(_, p)| p.clamp(0.0, 1.0));
        let far = travel(c, self.size).max(1.0);
        let (mut now, mut goal, drawn) = self.level.unwrap_or((part, part, -1));
        // Дрожание меньше пикселя не догоняем.
        if (part - goal).abs() * far >= 0.5 || part == 0.0 || part == 1.0 {
            goal = part;
        }
        now = motion::glide(now, goal, ctx.info.step, 0.26, 0.3 / far);
        let mark = (now * far).round() as i32;
        self.level = Some((now, goal, mark));
        mark != drawn
    }

    /// Следующая надпись с прокруткой.
    fn next_reel(&mut self, n: usize, text: &str, step: f32) -> &Reel {
        if self.reels.len() <= n {
            self.reels.resize(n + 1, Reel::default());
        }
        self.rolling |= self.reels[n].follow(text, step);
        &self.reels[n]
    }

    /// Подложка; возвращает палитру, в которой текст на ней читается, и нужна ли ему тень.
    fn sheet(cv: &mut Canvas, ctx: &Ctx, c: &Config, a: Area) -> (Palette, bool) {
        let mut pal = ctx.palette;
        // Крупные буквы видны и при слабом контрасте.
        let need = if c.size >= 24.0 { 2.2 } else { 3.2 };
        if matches!(c.kind, Kind::Shape | Kind::Picture | Kind::Visualizer) && c.sheet == Sheet::Off {
            return (pal, false);
        }
        if c.sheet == Sheet::Off {
            return cv.open_ink(a, pal, need);
        }
        pal.background = c.sheet_color.of(pal);
        let mut style = cv.style();
        style.surface = match c.sheet {
            Sheet::Glass => Surface::Glass,
            Sheet::Solid => Surface::Solid,
            Sheet::Gradient => Surface::Gradient,
            Sheet::Outline => Surface::Outline,
            Sheet::Off | Sheet::Theme => style.surface,
        };
        let before = cv.restyle(style);
        cv.glass(a, c.radius, pal, c.opacity);
        let ink = if style.surface == Surface::Outline { cv.open_ink(a, pal, need) } else { (cv.ink(a, pal, c.opacity), false) };
        cv.restyle(before);
        ink
    }

    fn paint(&mut self, ctx: &Ctx, cv: &mut Canvas, c: &Config, (w, h): (f32, f32)) {
        let whole = Area::new(0.0, 0.0, w, h);
        self.hits.clear();
        self.moves.begin(ctx.info.step);
        self.rolling = false;
        if !shown(ctx, c) {
            return;
        }
        let editing = ctx.info.editing;
        if editing || c.click != OnClick::Nothing || matches!(c.kind, Kind::Timer | Kind::Todo | Kind::Button | Kind::Apps | Kind::Player) {
            cv.touch(whole, 0.0);
        }
        let (pal, shade) = Self::sheet(cv, ctx, c, whole);
        let pen = Pen { c, pal, shade: shade || c.shadow, main: c.color.of(pal), second: c.color2.of(pal), flip: ctx.preset.motion.digits };
        let a = whole.inset(c.padding.min(w / 2.0 - 1.0).min(h / 2.0 - 1.0).max(0.0));
        match c.kind {
            Kind::Text | Kind::Command => self.paint_text(ctx, cv, &pen, a),
            Kind::Analog => paint_analog(ctx, cv, &pen, a, self.tick.map_or(ctx.info.now.second as f32, |t| t.at)),
            Kind::Calendar => paint_calendar(ctx, cv, &pen, a),
            Kind::Meter => self.paint_meter(ctx, cv, &pen, a),
            Kind::Player => self.paint_player(ctx, cv, &pen, a),
            Kind::Visualizer => paint_visualizer(cv, &pen, a, &self.levels),
            Kind::Weather => paint_weather(ctx, cv, &pen, a),
            Kind::Todo => self.paint_todo(cv, &pen, a),
            Kind::Picture => self.paint_picture(cv, &pen, a),
            Kind::Button => {
                let on = self.flags.3 && !editing;
                let (hot, down) = (self.moves.lit("hot", on), self.moves.lit("down", on && self.down.is_some()));
                paint_button(ctx, cv, &pen, a, hot, down);
            }
            Kind::Apps => self.paint_apps(ctx, cv, &pen, a),
            Kind::Shape => paint_shape(cv, &pen, a),
            Kind::Timer => self.paint_timer(ctx, cv, &pen, a),
        }
        if editing {
            let chosen = ctx.info.selected == Some(self.index);
            let (frame, strong) = (self.moves.lit("frame", chosen || self.flags.3), self.moves.lit("chosen", chosen));
            if frame > 0.0 {
                let (from, to) = (ctx.palette.accent, ctx.palette.accent2);
                cv.outline(whole, 6.0, 1.0 + strong, from, to, frame * (0.7 + 0.3 * strong));
                if !c.locked {
                    cv.circle(w - 8.0, h - 8.0, 6.0 * frame, Rgb(255, 255, 255), frame);
                    cv.circle(w - 8.0, h - 8.0, 4.0 * frame, from, frame);
                }
            }
        }
    }

    fn paint_text(&mut self, ctx: &Ctx, cv: &mut Canvas, pen: &Pen, a: Area) {
        let c = pen.c;
        let mut text = content(ctx, c);
        let empty = text.trim().is_empty() && ctx.info.editing;
        if empty {
            text = "Text".into();
        }
        let w = pen.weight();
        let mut n = 0;
        for (i, (line, width)) in lines(ctx, c, &text, c.w).into_iter().enumerate() {
            let mut x = match c.align {
                Align::Left => a.x,
                Align::Center => a.x + (a.w - width) / 2.0,
                Align::Right => a.x + a.w - width,
            };
            let base = a.y + i as f32 * c.size * LEADING + c.size;
            for (piece, second) in line {
                let (color, alpha) = (if second { pen.second } else { pen.main }, if empty { 0.4 } else { 1.0 });
                if rolls(c) {
                    let reel = self.next_reel(n, &piece, ctx.roll());
                    pen.reel(cv, reel, &piece, x, base, c.size, w, color, alpha);
                } else {
                    pen.text(cv, &piece, x, base, c.size, w, color, alpha);
                }
                n += 1;
                x += wide(ctx, w, &piece, c.size);
            }
        }
    }

    fn paint_player(&mut self, ctx: &Ctx, cv: &mut Canvas, pen: &Pen, a: Area) {
        let c = pen.c;
        let Some(m) = &ctx.info.media else {
            cv.icon("music", a.center().0, a.center().1 - c.size, c.size * 1.8, pen.main, 0.5);
            return pen.label(cv, "Nothing is playing", Area { y: a.y + a.h / 2.0, h: c.size * 1.6, ..a }, Align::Center, c.size * 0.85, Weight::Regular, pen.main, 0.6);
        };
        let tall = a.h > a.w * 0.8;
        let keys = if c.extra { c.size * 2.2 } else { 0.0 };
        let words = c.size * 2.7;
        let art = if tall { (a.h - words - keys - 8.0).min(a.w) } else { a.h.min(a.w * 0.45) }.max(0.0);
        let spot = Area::new(if tall { a.x + (a.w - art) / 2.0 } else { a.x }, a.y, art, art);
        let round = (c.radius * 0.7).min(art / 2.0);
        match &m.art {
            Some(p) => cv.image(&p.0, spot, round, 1.0),
            None => {
                cv.rect(spot, round, pen.main, 0.10);
                cv.icon("music", spot.center().0, spot.center().1, art * 0.4, pen.main, 0.7);
            }
        }
        let side = if tall { Area::new(a.x, a.y + art + 8.0, a.w, words) } else { Area::new(a.x + art + 14.0, a.y + (a.h - words - keys) / 2.0, a.w - art - 14.0, words) };
        let align = if tall { Align::Center } else { c.align };
        pen.label(cv, &m.title, Area { h: c.size * 1.4, ..side }, align, c.size, if c.weight == Boldness::Regular { Weight::Bold } else { pen.weight() }, pen.main, 1.0);
        pen.label(cv, &m.artist, Area { y: side.y + c.size * 1.35, h: c.size * 1.2, ..side }, align, c.size * 0.82, Weight::Regular, pen.main, 0.7);
        if !c.extra {
            return;
        }
        let b = keys * 0.92;
        let left = match align {
            Align::Left => side.x - b * 0.2,
            Align::Center => side.x + (side.w - 3.0 * b) / 2.0,
            Align::Right => side.x + side.w - 3.0 * b,
        };
        let play = if m.playing { glyph::PAUSE } else { glyph::PLAY };
        for (i, (key, mark)) in [(MediaKey::Previous, glyph::PREVIOUS), (MediaKey::PlayPause, play), (MediaKey::Next, glyph::NEXT)].into_iter().enumerate() {
            let spot = Area::new(left + i as f32 * b, side.y + words, b, b);
            let (hot, down) = self.glow(Hit::Media(key));
            let back = spot.inset(b * (0.14 * (1.0 - hot) + 0.05 * down));
            cv.rect(back, back.w / 2.0, pen.main, 0.14 * hot + 0.10 * down);
            cv.glyph(mark, spot.center().0, spot.center().1, c.size * if key == MediaKey::PlayPause { 1.15 } else { 0.9 }, if key == MediaKey::PlayPause { pen.second } else { pen.main }, 1.0);
            self.hits.push((Hit::Media(key), spot));
        }
    }

    fn paint_todo(&mut self, cv: &mut Canvas, pen: &Pen, a: Area) {
        let (c, s) = (pen.c, pen.c.size);
        let mut y = a.y;
        if !c.caption.is_empty() {
            pen.label(cv, &c.caption, Area { y, h: s * 1.6, ..a }, c.align, s * 1.15, Weight::Bold, pen.second, 1.0);
            y += s * 2.1;
        }
        if tasks(&c.text).next().is_none() {
            pen.label(cv, "Nothing to do", Area { y, h: s * 1.75, ..a }, c.align, s, Weight::Regular, pen.main, 0.5);
        }
        for (i, done, text) in tasks(&c.text) {
            let row = Area { y, h: s * 1.75, ..a };
            let cy = row.y + row.h / 2.0;
            let (hot, _) = self.glow(Hit::Line(i));
            cv.rect(row.inset(-3.0 * hot), 7.0, pen.main, 0.08 * hot);
            let (cx, r) = (a.x + s * 0.55, s * 0.48);
            // Галочка вырастает из середины кружка, а черта пробегает по строке.
            let part = self.moves.to(("done", i), if done { 1.0 } else { 0.0 }, 0.09, 0.01);
            if part < 1.0 {
                cv.arc(cx, cy, r - 0.7, 1.5, 1.0, pen.main, 0.6 * (1.0 - part));
            }
            if part > 0.0 {
                let k = r * part;
                cv.circle(cx, cy, k, pen.second, 1.0);
                cv.line(&[(cx - k * 0.42, cy + k * 0.02), (cx - k * 0.1, cy + k * 0.36), (cx + k * 0.46, cy - k * 0.32)], (s * 0.12).max(1.4) * part, readable(pen.second), part);
            }
            let words = Area { x: a.x + s * 1.5, w: a.w - s * 1.5, ..row };
            pen.label(cv, text, words, Align::Left, s, pen.weight(), pen.main, 1.0 - 0.55 * part);
            if part > 0.0 {
                let tw = cv.width(pen.weight(), &cv.fit(pen.weight(), text, s, words.w), s);
                cv.rect(Area::new(words.x, cy, tw * part, 1.2), 0.6, pen.main, 0.45);
            }
            self.hits.push((Hit::Line(i), row));
            y += s * 1.75;
        }
    }

    fn paint_picture(&self, cv: &mut Canvas, pen: &Pen, a: Area) {
        let round = pen.c.radius.min(a.w / 2.0).min(a.h / 2.0);
        if let Some((image, _)) = self.picture.frames.get(self.picture.frame()) {
            return cv.image(image, a, round, 1.0);
        }
        cv.rect(a, round, pen.main, 0.10);
        cv.icon("photo", a.center().0, a.center().1 - 8.0, (a.h * 0.3).min(48.0), pen.main, 0.7);
        let text = if pen.c.text.is_empty() { "Choose a picture" } else if self.picture.loading.is_some() { "Loading…" } else { "Can't open this file" };
        pen.label(cv, text, Area { y: a.y + a.h / 2.0 + (a.h * 0.12).min(18.0), h: 20.0, ..a }, Align::Center, 13.0, Weight::Regular, pen.main, 0.7);
    }

    fn paint_apps(&mut self, ctx: &Ctx, cv: &mut Canvas, pen: &Pen, a: Area) {
        let (c, all) = (pen.c, names(&pen.c.text));
        let row = per_row(c, all.len());
        for (i, name) in all.iter().enumerate() {
            let step = c.size * 1.28;
            let spot = Area::new(a.x + (i % row) as f32 * step, a.y + (i / row) as f32 * step, c.size, c.size);
            let app = ctx.apps.by_name(name);
            let icon = app.and_then(|x| ctx.apps.icon(&x.id));
            let (hot, down) = self.glow(Hit::App(i));
            cv.app(icon.as_deref(), name, spot.inset(c.size * (0.10 * down - 0.06 * hot)), pen.pal);
            self.hits.push((Hit::App(i), spot));
        }
        if all.is_empty() {
            cv.icon("apps", a.center().0, a.center().1, c.size * 0.8, pen.main, 0.5);
        }
    }

    fn paint_meter(&mut self, ctx: &Ctx, cv: &mut Canvas, pen: &Pen, a: Area) {
        let (c, i) = (pen.c, ctx.info);
        let now = i.metric(c.metric, &c.text);
        let part = self.level.map_or(now.map_or(0.0, |(_, p)| p.clamp(0.0, 1.0)), |l| l.0);
        let text = reading(c.metric, now.map(|(v, _)| v));
        let label = if c.caption.is_empty() { short(c.metric).to_string() } else { template::render(&c.caption, i) };
        let (s, thick) = (c.size, c.thick.max(1.0));
        let small = (s * 0.62).max(10.0);
        let bold = if c.weight == Boldness::Regular { Weight::Bold } else { pen.weight() };
        if rolls(c) {
            self.next_reel(0, &text, ctx.roll());
        }
        let reel = self.reels.first();
        // Подпись слева и число справа над полосой.
        let head = |cv: &mut Canvas, room: f32| {
            if c.extra && room >= s * 0.9 {
                let row = Area { h: room, ..a };
                pen.label(cv, &label, row, Align::Left, s, pen.weight(), pen.main, 0.85);
                pen.figures(cv, reel, &text, row, Align::Right, s, bold, pen.main, 1.0);
            }
        };
        match c.gauge {
            Gauge::Ring | Gauge::Arc => {
                let ((cx, cy), r) = (a.center(), (a.w.min(a.h) - thick) / 2.0);
                if r <= 1.0 {
                    return;
                }
                let (from, all) = if c.gauge == Gauge::Ring { (0.0, 1.0) } else { (-0.375, 0.75) };
                cv.sector(cx, cy, r, thick, from, all, pen.main, 0.16);
                if part > 0.004 {
                    cv.sector(cx, cy, r, thick, from, all * part, pen.second, 1.0);
                }
                if c.extra {
                    let inner = Area::new(cx - r * 0.8, cy, r * 1.6, 0.0);
                    pen.figures(cv, reel, &text, Area { y: cy - small * 0.55, ..inner }, Align::Center, s, bold, pen.main, 1.0);
                    pen.label(cv, &label, Area { y: cy + s * 0.62, ..inner }, Align::Center, small, Weight::Regular, pen.main, 0.7);
                }
            }
            Gauge::Bar | Gauge::Segments => {
                let bar = Area::new(a.x, a.y + a.h - thick, a.w, thick);
                head(cv, a.h - thick - 4.0);
                if c.gauge == Gauge::Bar {
                    cv.rect(bar, thick / 2.0, pen.main, 0.16);
                    if part > 0.0 {
                        cv.rect(Area { w: (bar.w * part).max(thick.min(bar.w)), ..bar }, thick / 2.0, pen.second, 1.0);
                    }
                } else {
                    let n = c.count.clamp(2, 80);
                    let step = bar.w / n as f32;
                    for k in 0..n {
                        let on = (k as f32 + 0.5) / n as f32 <= part;
                        let cell = Area::new(bar.x + k as f32 * step, bar.y, step * 0.68, thick);
                        cv.rect(cell, (step * 0.2).min(3.0), if on { pen.second } else { pen.main }, if on { 1.0 } else { 0.16 });
                    }
                }
            }
            Gauge::Column => {
                let foot = if c.extra { small * 1.7 } else { 0.0 };
                let top = if c.extra { s * 1.4 } else { 0.0 };
                let w = thick.min(a.w);
                let bar = Area::new(a.x + (a.w - w) / 2.0, a.y + top, w, (a.h - foot - top).max(2.0));
                let round = (w / 2.0).min(c.radius);
                cv.rect(bar, round, pen.main, 0.16);
                let fill = bar.h * part;
                if fill > 0.5 {
                    cv.rect(Area::new(bar.x, bar.y + bar.h - fill, bar.w, fill), round.min(fill / 2.0), pen.second, 1.0);
                }
                if c.extra {
                    pen.figures(cv, reel, &text, Area { h: s * 1.2, ..a }, Align::Center, s, bold, pen.main, 1.0);
                    pen.label(cv, &label, Area { y: a.y + a.h - small * 1.4, h: small * 1.4, ..a }, Align::Center, small, Weight::Regular, pen.main, 0.7);
                }
            }
            Gauge::Graph => {
                let top = if c.extra { s * 1.5 } else { 2.0 };
                head(cv, s * 1.3);
                let field = Area::new(a.x, a.y + top, a.w, (a.h - top - 1.0).max(4.0));
                let history = &i.history[c.metric as usize];
                let peak = match c.metric {
                    Metric::Download | Metric::Upload => history.iter().fold(100_000.0f32, |a, b| a.max(*b)),
                    Metric::Heat => 100.0,
                    _ => 1.0,
                };
                // Когда приходит большой скачок, прежний график сжимается, а не перескакивает.
                let peak = self.moves.to("peak", peak, 0.25, peak * 0.01);
                let all = crate::runtime::HISTORY as f32 - 1.0;
                let high = |v: f32| field.y + field.h * (1.0 - (v / peak).clamp(0.0, 1.0));
                // Новое значение въезжает справа: пока оно за краем, на краю — середина между ним и прошлым.
                let part = self.scroll.1;
                let edge = history.iter().rev().take(2).copied().reduce(|new, old| motion::mix(old, new, part));
                let mut points: Vec<(f32, f32)> = history
                    .iter()
                    .rev()
                    .enumerate()
                    .map(|(k, v)| match k {
                        0 => (field.x + field.w, high(edge.unwrap_or(*v))),
                        _ => (field.x + field.w * (1.0 - (k as f32 - 1.0 + part) / all), high(*v)),
                    })
                    .collect();
                cv.rect(Area::new(field.x, field.y + field.h, field.w, 1.0), 0.0, pen.main, 0.2);
                if points.len() > 1 {
                    cv.line(&points, (thick * 0.25).clamp(1.2, 8.0), pen.second, 1.0);
                    let (first, last) = (points[0].0, points[points.len() - 1].0);
                    points.extend([(last, field.y + field.h), (first, field.y + field.h)]);
                    cv.slope(&points, field, pen.second, 0.42);
                }
            }
            Gauge::Number => {
                let below = if c.extra { small * 1.5 } else { 0.0 };
                pen.figures(cv, reel, &text, Area { h: a.h - below, ..a }, c.align, s, bold, pen.second, 1.0);
                if c.extra {
                    pen.label(cv, &label, Area { y: a.y + a.h - below, h: below, ..a }, c.align, small, Weight::Regular, pen.main, 0.7);
                }
            }
        }
    }

    /// Подсветка части виджета под мышью и нажатие на неё, 0..1.
    fn glow(&self, hit: Hit) -> (f32, f32) {
        let on = self.hover == Some(hit);
        (self.moves.lit(hit, on), self.moves.lit((hit, "down"), on && self.down == Some(Some(hit))))
    }

    fn paint_timer(&mut self, ctx: &Ctx, cv: &mut Canvas, pen: &Pen, a: Area) {
        let c = pen.c;
        let (left, part) = self.timer.face(c.count);
        let hours = c.count >= 60 || c.count == 0;
        let text = if hours { format!("{}:{:02}:{:02}", left / 3600, left / 60 % 60, left % 60) } else { format!("{:02}:{:02}", left / 60, left % 60) };
        let done = part == Some(1.0);
        let color = if done { pen.second } else { pen.main };
        let running = self.timer.started.is_some() && !done;
        let bright = self.moves.to("bright", if running || done { 1.0 } else { 0.75 }, 0.08, 0.01);
        let reel = self.next_reel(0, &text, ctx.roll());
        pen.reel(cv, reel, &text, a.x, a.y + c.size, c.size, pen.weight(), color, bright);
        let mark = Area::new(a.x + a.w - c.size * 0.7, a.y + c.size * 0.3, c.size * 0.7, c.size * 0.7);
        if !running && self.timer.passed() > Duration::ZERO {
            cv.glyph(glyph::RESTART, mark.center().0, mark.center().1, c.size * 0.36, pen.main, 0.6 + 0.4 * self.glow(Hit::Reset).0);
            self.hits.push((Hit::Reset, mark));
        } else {
            cv.glyph(if running { glyph::PAUSE } else { glyph::PLAY }, mark.center().0, mark.center().1, c.size * 0.36, pen.second, 0.9);
        }
        if c.extra {
            let bar = Area::new(a.x, a.y + a.h - c.size * 0.14, a.w, (c.size * 0.09).max(2.0));
            cv.rect(bar, bar.h / 2.0, pen.main, 0.18);
            let p = self.moves.to("bar", part.unwrap_or(0.0), 0.25, 0.3 / bar.w.max(1.0));
            if p > 0.0 {
                cv.rect(Area { w: (bar.w * p).max(bar.h), ..bar }, bar.h / 2.0, pen.second, 1.0);
            }
        }
    }

    fn click(&self, ctx: &Ctx, c: &Config) -> Action {
        match c.click {
            OnClick::Nothing => Action::None,
            OnClick::Open => Action::Open(template::render(&c.target, ctx.info)),
            OnClick::Launcher => Action::ToggleLauncher,
            OnClick::Settings => Action::ToggleEditor,
            OnClick::PlayPause => Action::Media(MediaKey::PlayPause),
            OnClick::NextTrack => Action::Media(MediaKey::Next),
            OnClick::NextPreset => Action::NextPreset,
            OnClick::QuickSettings => Action::QuickSettings,
            OnClick::Notifications => Action::Notifications,
            OnClick::Lock => Action::Lock,
            OnClick::Sleep => Action::Sleep,
        }
    }

    fn changed(&self, ctx: &Ctx, change: impl FnOnce(&mut Config)) -> Action {
        let mut p = ctx.preset.clone();
        change(&mut p.widgets[self.index]);
        Action::SavePreset(Box::new(p))
    }
}

fn paint_analog(ctx: &Ctx, cv: &mut Canvas, pen: &Pen, a: Area, second: f32) {
    let c = pen.c;
    let ((cx, cy), r) = (a.center(), a.w.min(a.h) / 2.0);
    let now = ctx.info.now;
    let spot = |turn: f32, far: f32| {
        let t = turn * std::f32::consts::TAU;
        (cx + r * far * t.sin(), cy - r * far * t.cos())
    };
    for i in 0..60 {
        let (turn, big) = (i as f32 / 60.0, i % 5 == 0);
        match c.dial {
            Dial::Ticks if big => cv.line(&[spot(turn, 0.86), spot(turn, 0.96)], (r * 0.03).max(1.5), if i % 15 == 0 { pen.second } else { pen.main }, 0.95),
            Dial::Ticks => cv.line(&[spot(turn, 0.93), spot(turn, 0.96)], (r * 0.012).max(1.0), pen.main, 0.45),
            Dial::Dots if big => {
                let (x, y) = spot(turn, 0.92);
                cv.circle(x, y, (r * if i % 15 == 0 { 0.035 } else { 0.02 }).max(1.2), if i % 15 == 0 { pen.second } else { pen.main }, 0.95);
            }
            Dial::Numbers if big => {
                let (x, y) = spot(turn, 0.84);
                cv.centered(&if i == 0 { 12 } else { i / 5 }.to_string(), x, y, r * 0.19, pen.weight(), pen.main, 0.95);
            }
            _ => {}
        }
    }
    let minutes = now.minute as f32 + now.second as f32 / 60.0;
    let hours = (now.hour % 12) as f32 + minutes / 60.0;
    let thick = (r * 0.02 * (c.thick / 4.0).clamp(0.3, 4.0)).max(1.5);
    cv.line(&[spot(hours / 12.0, -0.10), spot(hours / 12.0, 0.50)], thick * 1.5, pen.main, 1.0);
    cv.line(&[spot(minutes / 60.0, -0.12), spot(minutes / 60.0, 0.76)], thick, pen.main, 1.0);
    if c.extra {
        let turn = second / 60.0;
        cv.line(&[spot(turn, -0.18), spot(turn, 0.82)], (thick * 0.45).max(1.2), pen.second, 1.0);
    }
    cv.circle(cx, cy, thick * 1.5, pen.second, 1.0);
}

fn paint_calendar(ctx: &Ctx, cv: &mut Canvas, pen: &Pen, a: Area) {
    let (c, now, s) = (pen.c, ctx.info.now, pen.c.size);
    let (cw, ch) = (a.w / 7.0, s * 1.95);
    let title = format!("{} {}", month_name(now.month), now.year);
    pen.label(cv, &title, Area { x: a.x + s * 0.5, w: a.w - s, h: ch, ..a }, c.align, s * 1.15, Weight::Bold, pen.second, 1.0);
    let names = ["S", "M", "T", "W", "T", "F", "S"];
    for i in 0..7 {
        let name = names[if c.extra { (i + 1) % 7 } else { i }];
        pen.label(cv, name, Area::new(a.x + i as f32 * cw, a.y + ch, cw, ch), Align::Center, s * 0.85, Weight::Bold, pen.main, 0.5);
    }
    let from = offset(ctx, c);
    for day in 1..=days_in(now.year, now.month) {
        let at = from + day - 1;
        let cell = Area::new(a.x + (at % 7) as f32 * cw, a.y + (at / 7 + 2) as f32 * ch, cw, ch);
        let today = day == now.day;
        if today {
            cv.circle(cell.center().0, cell.center().1, s * 0.93, pen.second, 1.0);
        }
        let (w, ink) = if today { (Weight::Bold, readable(pen.second)) } else { (pen.weight(), pen.main) };
        pen.label(cv, &day.to_string(), cell, Align::Center, s, w, ink, if day < now.day { 0.5 } else { 1.0 });
    }
}

fn paint_visualizer(cv: &mut Canvas, pen: &Pen, a: Area, levels: &[f32]) {
    let n = levels.len().max(1);
    let step = a.w / n as f32;
    let tone = |i: usize| pen.main.mix(pen.second, i as f32 / (n - 1).max(1) as f32);
    let w = (step * 0.62).max(1.0);
    match pen.c.wave {
        Wave::Bars | Wave::Mirror => {
            for (i, v) in levels.iter().enumerate() {
                let h = (a.h * v).max(w.min(3.0)).min(a.h);
                let y = if pen.c.wave == Wave::Bars { a.y + a.h - h } else { a.y + (a.h - h) / 2.0 };
                cv.rect(Area::new(a.x + i as f32 * step + (step - w) / 2.0, y, w, h), (w / 2.0).min(pen.c.radius), tone(i), 1.0);
            }
        }
        Wave::Dots => {
            let rows = (a.h / step).floor().max(1.0);
            for (i, v) in levels.iter().enumerate() {
                for k in 0..((rows * v).round() as i32).max(1) {
                    cv.circle(a.x + (i as f32 + 0.5) * step, a.y + a.h - (k as f32 + 0.5) * step, w / 2.0, tone(i), 1.0);
                }
            }
        }
        Wave::Line => {
            let thick = (pen.c.thick * 0.4).clamp(1.5, 10.0);
            let field = Area::new(a.x, a.y + thick, a.w, a.h - 2.0 * thick);
            let mut points: Vec<(f32, f32)> =
                levels.iter().enumerate().map(|(i, v)| (a.x + a.w * i as f32 / (n - 1).max(1) as f32, field.y + field.h * (1.0 - v))).collect();
            cv.line(&points, thick, pen.main, 1.0);
            points.extend([(a.x + a.w, a.y + a.h), (a.x, a.y + a.h)]);
            cv.slope(&points, a, pen.second, 0.5);
        }
        Wave::Ring => {
            let ((cx, cy), r) = (a.center(), a.w.min(a.h) / 2.0);
            let from = r * 0.55;
            // Половина круга повторяет другую, чтобы басы не упирались в верха.
            for i in 0..2 * n {
                let k = if i < n { i } else { 2 * n - 1 - i };
                let t = (i as f32 + 0.5) / (2 * n) as f32 * std::f32::consts::TAU;
                let to = from + (r - from - 2.0) * levels[k].max(0.02);
                let width = (from * std::f32::consts::TAU / (2 * n) as f32 * 0.6).clamp(1.0, 14.0);
                cv.line(&[(cx + from * t.sin(), cy + from * t.cos()), (cx + to * t.sin(), cy + to * t.cos())], width, tone(k), 1.0);
            }
        }
    }
}

fn paint_weather(ctx: &Ctx, cv: &mut Canvas, pen: &Pen, a: Area) {
    let (c, s) = (pen.c, pen.c.size);
    let small = s * 0.34;
    let Some(w) = ctx.info.weather(&c.text).filter(|_| !c.text.trim().is_empty()) else {
        let text = if c.text.trim().is_empty() { "Set your city in settings".into() } else { format!("Loading {}…", c.text.trim()) };
        cv.icon("cloud", a.center().0, a.y + a.h * 0.38, s, pen.second, 0.8);
        return pen.label(cv, &text, Area { y: a.y + a.h * 0.6, h: small * 2.0, ..a }, Align::Center, small, Weight::Regular, pen.main, 0.8);
    };
    cv.icon(w.sky().icon(w.daylight), a.x + s * 0.75, a.y + s * 0.85, s * 1.5, pen.second, 1.0);
    let text = format!("{:.0}°", w.now);
    pen.text(cv, &text, a.x + s * 1.75, a.y + s * 1.2, s, pen.weight(), pen.main, 1.0);
    let x = a.x + s * 1.95 + cv.width(pen.weight(), &text, s);
    let words = Area::new(x, a.y + s * 0.32, a.x + a.w - x, small * 1.5);
    pen.label(cv, &w.place, words, Align::Left, small * 1.1, Weight::Bold, pen.main, 1.0);
    pen.label(cv, w.sky().title(), Area { y: words.y + small * 1.45, ..words }, Align::Left, small, Weight::Regular, pen.main, 0.75);
    if !c.extra {
        return;
    }
    let days: Vec<_> = w.days.iter().skip(1).take(5).collect();
    let cw = a.w / days.len().max(1) as f32;
    for (i, d) in days.into_iter().enumerate() {
        let col = Area::new(a.x + i as f32 * cw, a.y + s * 2.0, cw, small * 1.4);
        let name = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][d.weekday as usize % 7];
        pen.label(cv, name, col, Align::Center, small * 0.9, Weight::Regular, pen.main, 0.7);
        cv.icon(d.sky().icon(true), col.center().0, col.y + s * 0.78, s * 0.52, pen.second, 1.0);
        pen.label(cv, &format!("{:.0}°", d.high), Area { y: col.y + s * 1.08, ..col }, Align::Center, small, Weight::Bold, pen.main, 1.0);
        pen.label(cv, &format!("{:.0}°", d.low), Area { y: col.y + s * 1.44, ..col }, Align::Center, small * 0.9, Weight::Regular, pen.main, 0.6);
    }
}

fn paint_button(ctx: &Ctx, cv: &mut Canvas, pen: &Pen, a: Area, hot: f32, down: f32) {
    let c = pen.c;
    let whole = a.inset(-c.padding);
    // Подсветка разрастается от середины, а под нажатием отступает от краёв.
    cv.rect(whole.inset(whole.w.min(whole.h) * (0.12 * (1.0 - hot) + 0.05 * down)), c.radius, pen.main, 0.12 * hot + 0.10 * down);
    let app = ctx.apps.by_name(c.target.trim());
    let mut text = template::render(&c.text, ctx.info);
    if text.is_empty() && !c.extra {
        text = app.map_or(c.target.clone(), |x| x.name.clone());
    }
    let icon = app.filter(|_| c.extra).and_then(|x| ctx.apps.icon(&x.id));
    let side = if icon.is_some() { (c.size * 1.7).min(a.h) } else { 0.0 };
    let gap = if side > 0.0 && !text.is_empty() { c.size * 0.5 } else { 0.0 };
    let text = cv.fit(pen.weight(), &text, c.size, (a.w - side - gap).max(0.0) + 1.0);
    let all = side + gap + cv.width(pen.weight(), &text, c.size);
    let x = match c.align {
        Align::Left => a.x,
        Align::Center => a.x + (a.w - all) / 2.0,
        Align::Right => a.x + a.w - all,
    };
    if let Some(i) = &icon {
        cv.app(Some(i), &text, Area::new(x, a.y + (a.h - side) / 2.0, side, side), pen.pal);
    }
    pen.text(cv, &text, x + side + gap, a.y + a.h / 2.0 + c.size * 0.36, c.size, pen.weight(), pen.main, 1.0);
}

fn paint_shape(cv: &mut Canvas, pen: &Pen, a: Area) {
    let c = pen.c;
    let side = a.w.min(a.h);
    let (spot, round) = match c.figure {
        Figure::Box => (a, c.radius),
        Figure::Circle => (Area::new(a.x + (a.w - side) / 2.0, a.y + (a.h - side) / 2.0, side, side), side / 2.0),
        Figure::Line => {
            let t = c.thick.max(1.0).min(a.h);
            return cv.sweep(Area::new(a.x, a.y + (a.h - t) / 2.0, a.w, t), t / 2.0, &[pen.main, pen.second], 1.0);
        }
    };
    if c.extra {
        // Круг из «плавных» углов вышел бы квадратнее, чем надо.
        if c.figure == Figure::Circle && pen.main == pen.second {
            cv.sector(spot.center().0, spot.center().1, side / 4.0, side / 2.0, 0.0, 1.0, pen.main, 1.0);
        } else {
            cv.blend(spot, round, pen.main, pen.second, 1.0);
        }
    } else if c.figure == Figure::Circle {
        let t = c.thick.max(1.0).min(side / 2.0);
        cv.sector(spot.center().0, spot.center().1, (side - t) / 2.0, t, 0.0, 1.0, pen.main, 1.0);
    } else {
        cv.outline(spot, round, c.thick.max(1.0).min(side / 2.0), pen.main, pen.second, 1.0);
    }
}

impl Block for Widget {
    fn bounds(&self, ctx: &Ctx) -> Area {
        let Some(c) = self.config(ctx) else { return Area::new(0.0, 0.0, 1.0, 1.0) };
        // Размер пересчитывает `update`: мерить текст на каждом кадре накладно.
        let size = if self.size.0 > 0.0 { self.size } else { extent(ctx, c) };
        let at = frame(ctx.screen, c, size);
        let ((w, h), m) = (room(c, size), halo(ctx, c));
        let (cx, cy) = at.center();
        Area::new((cx - w / 2.0 - m).round(), (cy - h / 2.0 - m).round(), (w + 2.0 * m).ceil(), (h + 2.0 * m).ceil())
    }

    fn update(&mut self, ctx: &Ctx, cursor: (f32, f32)) -> bool {
        let Some(c) = self.config(ctx) else { return false };
        if self.kind != c.kind {
            *self = Widget { kind: c.kind, ..Widget::new(self.index) };
        }
        let mut changed = self.seen.as_ref() != Some(c);
        if changed {
            self.seen = Some(c.clone());
            self.size = extent(ctx, c);
            // Правку в настройках прокручивать незачем: она уже проступает целиком.
            self.reels.clear();
            self.level = None;
        }
        let (x, y) = self.local(ctx, c, cursor);
        let inside = x >= 0.0 && y >= 0.0 && x < self.size.0 && y < self.size.1;
        let hover = if ctx.info.editing { None } else { self.at(x, y) };
        changed |= std::mem::replace(&mut self.hover, hover) != hover;
        let down = self.down.filter(|d| inside && !ctx.info.editing && *d == hover);
        changed |= std::mem::replace(&mut self.down, down) != down;
        changed |= self.moves.busy() | self.rolling;
        let (step, bounce) = (ctx.info.step, ctx.preset.motion.bounce);
        match c.kind {
            Kind::Visualizer => changed |= self.dance(ctx, c),
            Kind::Analog if c.extra => {
                let now = ctx.info.now.second as f32;
                let hand = self.tick.get_or_insert(Spring::new(now));
                if now < hand.at - 30.0 {
                    hand.at -= 60.0;
                }
                changed |= hand.follow(now, step, 0.20, bounce * 1.5, 0.02);
            }
            Kind::Meter if c.gauge == Gauge::Graph => {
                // Значение приходит раз в секунду; за неё график проезжает ровно один шаг.
                let part = if step > 0.0 { self.scroll.0.map_or(1.0, |t| t.elapsed().as_secs_f32().min(1.0)) } else { 1.0 };
                let px = (self.size.0 / crate::runtime::HISTORY as f32 * 3.0).max(1.0);
                changed |= (part * px).floor() != (self.scroll.1 * px).floor();
                self.scroll.1 = part;
            }
            Kind::Meter if c.gauge != Gauge::Number => changed |= self.gauge(ctx, c),
            Kind::Picture => {
                let k = ctx.info.scale.max(1.0);
                let (w, h) = (((self.size.0 - 2.0 * c.padding) * k) as u32, ((self.size.1 - 2.0 * c.padding) * k) as u32);
                if self.picture.update(c, w.max(1), h.max(1)) {
                    (self.melt, changed) = (true, true);
                }
                let frame = self.picture.frame().to_string();
                if frame != self.digest {
                    self.digest = frame;
                    changed = true;
                }
            }
            Kind::Timer if self.timer.face(c.count).1 == Some(1.0) && !self.timer.rang => {
                self.timer.rang = true;
                crate::system::chime();
            }
            _ => {}
        }
        let flags = (ctx.info.beat, ctx.info.editing, ctx.info.selected == Some(self.index), inside);
        if flags != self.flags {
            changed |= (flags.1, flags.2, flags.3) != (self.flags.1, self.flags.2, self.flags.3);
            self.flags = flags;
            if matches!(c.kind, Kind::Text | Kind::Command | Kind::Calendar) {
                self.size = extent(ctx, c);
            }
            if c.kind != Kind::Picture {
                let now = self.describe(ctx, c);
                if now != self.digest {
                    self.melt |= (now == HIDDEN) != (self.digest == HIDDEN)
                        || match c.kind {
                            Kind::Text | Kind::Command | Kind::Button => !rolls(c) && !words(&now).eq(words(&self.digest)),
                            Kind::Calendar | Kind::Player | Kind::Weather | Kind::Apps => true,
                            _ => false,
                        };
                    self.digest = now;
                    changed = true;
                }
            }
            if c.kind == Kind::Meter && c.gauge == Gauge::Graph && self.beat != flags.0 / 2 {
                (self.beat, self.scroll) = (flags.0 / 2, (Some(Instant::now()), 0.0));
            }
        }
        self.fresh |= changed;
        let mut turning = false;
        if self.digest != HIDDEN {
            let before = self.spin;
            if c.idle == Idle::Spin && step > 0.0 && !ctx.info.editing {
                self.spin = (self.spin + step * c.pace * SPIN) % 360.0;
            } else if self.spin != 0.0 {
                // Чтобы двигать и растягивать, виджет возвращается в обычное положение кратчайшим путём.
                let home = if self.spin > 180.0 { 360.0 } else { 0.0 };
                self.spin = motion::glide(self.spin, home, step, 0.14, 0.05) % 360.0;
            }
            turning = self.spin != before;
        }
        changed || turning
    }

    fn busy(&self) -> bool {
        self.level.is_some_and(|(now, goal, _)| now != goal)
    }

    fn melts(&mut self) -> bool {
        std::mem::take(&mut self.melt)
    }

    fn renumber(&mut self, index: usize) {
        self.index = index;
    }

    fn draw(&mut self, ctx: &Ctx, cv: &mut Canvas) {
        let Some(c) = self.config(ctx) else { return };
        let before = ctx.fonts.choose(c.font.as_deref());
        self.size = extent(ctx, c);
        let (size, m) = (self.size, halo(ctx, c));
        let spins = c.idle == Idle::Spin;
        let fresh = std::mem::take(&mut self.fresh);
        if c.tilt.abs() < 0.05 && !spins {
            cv.shift(m);
            self.paint(ctx, cv, c, size);
        } else {
            let key: FlatKey = (ctx.palette, cv.style(), cv.backdrop_id(), cv.scale(), size, ctx.preset.font.clone());
            let ready = self.flat.take().filter(|(k, _)| spins && !fresh && *k == key);
            let flat = ready.or_else(|| {
                let side = |v: f32| (((v + 2.0 * m) * cv.scale()).ceil() as u32).max(1);
                let mut pm = Pixmap::new(side(size.0), side(size.1))?;
                let mut inner = cv.sibling(&mut pm);
                inner.shift(m);
                self.paint(ctx, &mut inner, c, size);
                Some((key, pm))
            });
            if let Some((_, pm)) = &flat {
                let (w, h) = room(c, size);
                cv.turned(pm, w / 2.0 + m, h / 2.0 + m, c.tilt + self.spin, self.spin != 0.0);
            }
            self.flat = flat.filter(|_| spins);
        }
        cv.fade(if ctx.info.editing { c.alpha.max(0.35) } else { c.alpha });
        ctx.fonts.restore(before);
    }

    fn event(&mut self, ctx: &Ctx, event: Event) -> Action {
        let Some(c) = self.config(ctx) else { return Action::None };
        let minutes = c.count;
        match event {
            Event::Press { x, y } if ctx.info.editing => {
                let (x, y) = self.local(ctx, c, (x, y));
                let grip = !c.locked && x > self.size.0 - GRIP && y > self.size.1 - GRIP;
                Action::Carry(self.index, grip)
            }
            Event::Press { x, y } => {
                let (x, y) = self.local(ctx, c, (x, y));
                self.down = Some(self.at(x, y));
                Action::None
            }
            Event::Click { x, y } if !ctx.info.editing => {
                self.down = None;
                let (x, y) = self.local(ctx, c, (x, y));
                match self.at(x, y) {
                    Some(Hit::Media(k)) => Action::Media(k),
                    Some(Hit::Line(i)) => self.changed(ctx, |c| c.text = toggled(&c.text, i)),
                    Some(Hit::App(i)) => names(&c.text).get(i).map_or(Action::None, |n| Action::Open(n.to_string())),
                    Some(Hit::Reset) => {
                        self.timer = Timer::default();
                        Action::None
                    }
                    None if c.kind == Kind::Timer => {
                        self.timer.toggle(minutes);
                        Action::None
                    }
                    None => self.click(ctx, c),
                }
            }
            Event::Wheel { delta } if c.kind == Kind::Meter && c.metric == Metric::Volume => Action::Volume(delta > 0.0),
            Event::Wheel { delta } if c.kind == Kind::Timer && self.timer.started.is_none() && delta != 0.0 => {
                self.changed(ctx, |c| c.count = (c.count as i32 + delta.signum() as i32).clamp(0, 120) as u32)
            }
            _ => Action::None,
        }
    }
}

/// Готовые заготовки для кнопки «добавить»: название, значок, виджет.
pub fn templates() -> Vec<(&'static str, &'static str, Config)> {
    let base = Config::default();
    let text = |text: &str, size: f32, weight: Boldness| Config { text: text.into(), size, weight, w: 900.0, ..base.clone() };
    let of = |kind: Kind, w: f32, h: f32| Config { kind, w, h, ..base.clone() };
    let panel = |c: Config| Config { sheet: Sheet::Theme, padding: 16.0, ..c };
    let meter = |gauge: Gauge, w: f32, h: f32, size: f32, thick: f32| Config { gauge, size, thick, ..of(Kind::Meter, w, h) };
    vec![
        ("Clock", "clock", text("{time}", 110.0, Boldness::Bold)),
        ("Date", "calendar", text("{date:%A}, *{date:%e %B}*", 30.0, Boldness::Regular)),
        ("Text", "typography", text("{greeting}, *{user}*", 34.0, Boldness::Bold)),
        (
            "System info",
            "device-desktop-analytics",
            Config { w: 420.0, ..panel(text("CPU  *{cpu}*\nRAM  *{ram_used}*\nGPU  *{gpu}*  {gpu_temp}\nDisk  *{disk_free}* free\nNet  *{down}*\nUp  {uptime}", 16.0, Boldness::Regular)) },
        ),
        ("Analog clock", "clock-hour-4", Config { thick: 4.0, ..of(Kind::Analog, 220.0, 220.0) }),
        ("Calendar", "calendar", panel(Config { size: 14.0, ..of(Kind::Calendar, 260.0, 220.0) })),
        ("Ring", "chart-donut", meter(Gauge::Ring, 120.0, 120.0, 24.0, 10.0)),
        ("Bar", "chart-bar", meter(Gauge::Bar, 260.0, 34.0, 15.0, 8.0)),
        ("Graph", "activity", panel(meter(Gauge::Graph, 300.0, 130.0, 15.0, 8.0))),
        ("Visualizer", "wave-sine", Config { color: Tone::Accent, color2: Tone::Accent2, count: 48, ..of(Kind::Visualizer, 560.0, 120.0) }),
        ("Player", "music", panel(Config { size: 16.0, ..of(Kind::Player, 340.0, 132.0) })),
        ("Weather", "cloud", panel(Config { size: 44.0, ..of(Kind::Weather, 300.0, 170.0) })),
        ("To-do list", "list-check", panel(Config { text: "Right-click me to edit\nx Add a widget".into(), caption: "To do".into(), size: 15.0, ..of(Kind::Todo, 280.0, 100.0) })),
        ("Note", "note", panel(Config { w: 260.0, ..text("Write anything here", 16.0, Boldness::Regular) })),
        ("Picture", "photo", of(Kind::Picture, 280.0, 280.0)),
        ("Button", "click", panel(Config { text: "Button".into(), size: 15.0, align: Align::Center, click: OnClick::Open, padding: 12.0, ..of(Kind::Button, 180.0, 52.0) })),
        ("App icons", "apps", Config { size: 52.0, count: 4, text: "File Explorer, Settings".into(), ..of(Kind::Apps, 200.0, 60.0) }),
        ("Shape", "square", Config { color: Tone::Accent, color2: Tone::Accent2, alpha: 0.6, ..of(Kind::Shape, 240.0, 160.0) }),
        ("Timer", "hourglass", panel(Config { size: 44.0, count: 25, weight: Boldness::Bold, ..of(Kind::Timer, 200.0, 60.0) })),
        ("Command", "terminal-2", panel(Config { text: "ver".into(), size: 14.0, font: Some("Consolas".into()), ..of(Kind::Command, 500.0, 60.0) })),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::Apps;
    use crate::block::{Info, Media};
    use crate::draw::Fonts;
    use crate::preset::Preset;

    const SCREEN: Area = Area { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };

    struct Desk {
        info: Info,
        preset: Preset,
        fonts: Fonts,
        apps: Apps,
    }

    impl Desk {
        fn new(widgets: Vec<Config>) -> Self {
            Self { info: Info::default(), preset: Preset { widgets, ..Default::default() }, fonts: Fonts::load().unwrap(), apps: Apps::default() }
        }

        fn ctx(&self) -> Ctx<'_> {
            Ctx { screen: SCREEN, info: &self.info, palette: Palette::default(), preset: &self.preset, apps: &self.apps, fonts: &self.fonts }
        }

        fn draw(&self, b: &mut Widget) -> Pixmap {
            let ctx = self.ctx();
            b.update(&ctx, (-1e4, -1e4));
            let a = b.bounds(&ctx);
            let mut pm = Pixmap::new(a.w as u32, a.h as u32).unwrap();
            b.draw(&ctx, &mut Canvas::new(&mut pm, 1.0, &self.fonts));
            pm
        }
    }

    fn media() -> Option<Media> {
        Some(Media { title: "Song".into(), artist: "Someone".into(), playing: true, art: None })
    }

    #[test]
    fn every_template_draws_something_and_survives_extremes() {
        for (name, icon, w) in templates() {
            assert!(crate::icons::path(icon).is_some(), "{name}: {icon}");
            for (tilt, k) in [(0.0, 1.0), (33.0, 1.0), (0.0, 0.05), (-90.0, 6.0)] {
                let mut w = Config { tilt, size: w.size * k, w: w.w * k, h: w.h * k, ..w.clone() };
                if k != 1.0 {
                    w.padding = 80.0;
                    w.thick = 60.0;
                }
                let mut p = Preset { widgets: vec![w], ..Default::default() };
                p.clamp();
                let mut d = Desk::new(p.widgets);
                d.info.media = media();
                d.info.editing = true;
                let pm = d.draw(&mut Widget::new(0));
                if k == 1.0 {
                    assert!(pm.pixels().iter().filter(|p| p.alpha() > 60).count() > 40, "{name} пустой");
                }
            }
        }
    }

    #[test]
    fn squashed_figures_do_not_crash() {
        for figure in [Figure::Box, Figure::Circle, Figure::Line] {
            for (extra, padding, w, h) in [(false, 0.0, 20.0, 2.0), (true, 0.0, 20.0, 2.0), (false, 80.0, 20.0, 2.0), (false, 9.6, 20.0, 40.0), (true, 80.0, 90.0, 90.0)] {
                let c = Config { kind: Kind::Shape, figure, extra, padding, w, h, thick: 60.0, ..Default::default() };
                let mut p = Preset { widgets: vec![c], ..Default::default() };
                p.clamp();
                Desk::new(p.widgets).draw(&mut Widget::new(0));
            }
        }
    }

    #[test]
    fn every_gauge_wave_dial_and_figure_draws() {
        use crate::preset::Choice;
        let mut d = Desk::new(vec![Config::default()]);
        d.info.sound = vec![0.5; BANDS];
        d.info.cpu = 0.6;
        d.info.history[0] = vec![0.2, 0.9, 0.4];
        for (kind, options) in [(Kind::Meter, 7), (Kind::Visualizer, 5), (Kind::Analog, 4), (Kind::Shape, 3)] {
            let mut seen = std::collections::HashSet::new();
            for i in 0..options {
                for extra in [true, false] {
                    let mut c = Config { kind, extra, w: 200.0, h: 160.0, thick: 6.0, ..Default::default() };
                    c.gauge.set(i);
                    c.wave.set(i);
                    c.dial.set(i);
                    c.figure.set(i);
                    d.preset.widgets = vec![c];
                    let mut b = Widget::new(0);
                    d.draw(&mut b);
                    seen.insert(d.draw(&mut b).data().to_vec());
                }
            }
            assert!(seen.len() >= options, "{kind:?}: {} разных из {options}", seen.len());
        }
    }

    #[test]
    fn position_is_a_share_of_free_space() {
        let c = Config { x: 1.0, y: 0.0, ..Default::default() };
        assert_eq!(frame(SCREEN, &c, (200.0, 50.0)), Area::new(1720.0, 0.0, 200.0, 50.0));
        for at in [0.0, 333.0, 860.0, 1720.0] {
            let c = Config { x: share(at, 200.0, 1920.0), ..Default::default() };
            assert!((frame(SCREEN, &c, (200.0, 50.0)).x - at).abs() <= 1.0);
        }
        assert_eq!(share(50.0, 1920.0, 1920.0), 0.5);
    }

    #[test]
    fn snapping_pulls_only_when_close() {
        assert_eq!(snap(5.0, 100.0, 1920.0, &[]), 0.0);
        assert_eq!(snap(906.0, 100.0, 1920.0, &[]), 910.0);
        assert_eq!(snap(1823.0, 100.0, 1920.0, &[]), 1820.0);
        assert_eq!(snap(300.0, 100.0, 1920.0, &[]), 300.0);
        assert_eq!(snap(303.0, 100.0, 1920.0, &[(200.0, 100.0)]), 300.0);
    }

    #[test]
    fn text_wraps_and_marks_the_second_color() {
        let d = Desk::new(vec![]);
        let c = Config { size: 20.0, ..Default::default() };
        let all = lines(&d.ctx(), &c, "one *two* three\nfour", 1000.0);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].0.iter().map(|p| (p.0.as_str(), p.1)).collect::<Vec<_>>(), [("one ", false), ("two", true), (" three", false)]);
        let narrow = lines(&d.ctx(), &c, "several words in a narrow column", 90.0);
        assert!(narrow.len() >= 3 && narrow.iter().all(|l| l.1 <= 98.0), "{narrow:?}");
        assert_eq!(lines(&d.ctx(), &c, "5 * 5", 1000.0)[0].0, [("5 * 5".to_string(), false)]);
    }

    #[test]
    fn todo_lines_toggle_by_click() {
        let mut d = Desk::new(vec![Config { kind: Kind::Todo, text: "milk\n\nx bread".into(), w: 200.0, ..Default::default() }]);
        let mut b = Widget::new(0);
        d.draw(&mut b);
        let (x, y) = b.hits.iter().find(|h| h.0 == Hit::Line(2)).unwrap().1.center();
        match b.event(&d.ctx(), Event::Click { x, y }) {
            Action::SavePreset(p) => assert_eq!(p.widgets[0].text, "milk\n\nbread"),
            other => panic!("{other:?}"),
        }
        // Пока настройки открыты, виджет таскают, а не нажимают.
        d.info.editing = true;
        assert_eq!(b.event(&d.ctx(), Event::Click { x, y }), Action::None);
        assert_eq!(b.event(&d.ctx(), Event::Press { x, y }), Action::Carry(0, false));
        let (w, h) = b.size;
        assert_eq!(b.event(&d.ctx(), Event::Press { x: w - 3.0, y: h - 3.0 }), Action::Carry(0, true));
    }

    #[test]
    fn clicks_find_buttons_of_a_turned_widget() {
        let mut d = Desk::new(vec![Config { kind: Kind::Player, w: 340.0, h: 120.0, size: 16.0, tilt: 90.0, ..Default::default() }]);
        d.info.media = media();
        let mut b = Widget::new(0);
        let pm = d.draw(&mut b);
        assert_eq!((pm.width(), pm.height()), (120, 340));
        let (x, y) = b.hits.iter().find(|h| h.0 == Hit::Media(MediaKey::Next)).unwrap().1.center();
        // Поворот на 90° по часовой: (x, y) -> (высота - y, x).
        assert_eq!(b.event(&d.ctx(), Event::Click { x: 120.0 - y, y: x }), Action::Media(MediaKey::Next));
    }

    #[test]
    fn hidden_until_music_plays() {
        let mut d = Desk::new(vec![Config { text: "Now".into(), when: When::Music, ..Default::default() }]);
        let mut b = Widget::new(0);
        assert!(d.draw(&mut b).pixels().iter().all(|p| p.alpha() == 0));
        d.info.media = media();
        assert!(d.draw(&mut b).pixels().iter().any(|p| p.alpha() > 200));
    }

    #[test]
    fn timer_counts_down_and_restarts() {
        let mut t = Timer::default();
        assert_eq!(t.face(25), (1500, Some(0.0)));
        t.toggle(25);
        assert!(t.started.is_some());
        t.toggle(25);
        assert!(t.started.is_none() && t.passed() > Duration::ZERO);
        t.banked = Duration::from_secs(3600);
        assert_eq!(t.face(25), (0, Some(1.0)));
        t.toggle(25);
        assert_eq!(t.face(25).0, 1500);
        assert_eq!(Timer { banked: Duration::from_secs(61), ..Default::default() }.face(0), (61, None));
    }

    #[test]
    fn pictures_and_gif_frames_load() {
        let dir = std::env::temp_dir().join(format!("quintex-pictures-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shot = |c: [u8; 4]| image::RgbaImage::from_pixel(40, 20, image::Rgba(c));
        shot([255, 0, 0, 255]).save(dir.join("a.png")).unwrap();
        {
            let mut gif = image::codecs::gif::GifEncoder::new(std::fs::File::create(dir.join("b.gif")).unwrap());
            for c in [[0, 255, 0, 255], [0, 0, 255, 255]] {
                gif.encode_frame(image::Frame::from_parts(shot(c), 0, 0, image::Delay::from_numer_denom_ms(50, 1))).unwrap();
            }
        }
        assert_eq!(load(&dir.join("a.png"), 10, 10).unwrap().len(), 1);
        let gif = load(&dir.join("b.gif"), 10, 10).unwrap();
        assert_eq!(gif.len(), 2);
        assert_eq!(gif[1].1, Duration::from_millis(50));
        let mut p = Picture::default();
        let chosen = p.choose(dir.to_str().unwrap(), 1.0).unwrap();
        assert!(chosen.starts_with(&dir) && chosen != dir);
        assert_eq!(p.choose("cat.png", 1.0), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn calendar_starts_on_the_right_day() {
        let mut d = Desk::new(vec![]);
        // 23 декабря 2026 — среда, первое число — вторник.
        d.info.now = template::Moment { year: 2026, month: 12, day: 23, weekday: 3, ..Default::default() };
        assert_eq!(offset(&d.ctx(), &Config { extra: true, ..Default::default() }), 1);
        assert_eq!(offset(&d.ctx(), &Config { extra: false, ..Default::default() }), 2);
    }
}
