//! Рисование в логических пикселях от левого верхнего угла окна блока.

use std::cell::RefCell;

use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder, Pattern, Pixmap,
    PixmapPaint, Point, Shader, SpreadMode, Stroke, Transform,
};

use crate::backdrop::Backdrop;
use crate::icon::{Dye, Icon};
use crate::motion::Reel;
use crate::{icons, logo};
use crate::palette::{contrast, luminance, readable, Palette, Rgb};
use crate::preset::{Blur, Edge, Flip, Plates, Style, Surface, Tint};
pub use crate::text::{Fonts, Weight};

const WHITE: Rgb = Rgb(255, 255, 255);
const BLACK: Rgb = Rgb(0, 0, 0);
/// Еле заметная заливка: полностью прозрачные пиксели не ловят клики.
const TOUCH: f32 = 0.012;

/// Значки Segoe Fluent Icons.
pub mod glyph {
    pub const SEARCH: &str = "\u{E721}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const BRUSH: &str = "\u{E771}";
    pub const CLOSE: &str = "\u{E8BB}";
    pub const MINIMIZE: &str = "\u{E921}";
    pub const PLAY: &str = "\u{F5B0}";
    pub const PAUSE: &str = "\u{F8AE}";
    pub const PREVIOUS: &str = "\u{F8AC}";
    pub const NEXT: &str = "\u{F8AD}";
    pub const NOTE: &str = "\u{E8D6}";
    pub const POWER: &str = "\u{E7E8}";
    pub const RESTART: &str = "\u{E72C}";
    pub const SLEEP: &str = "\u{E708}";
    pub const UP: &str = "\u{E70E}";
    pub const WIFI: &str = "\u{E701}";
    pub const WIRED: &str = "\u{E839}";
    pub const OFFLINE: &str = "\u{F384}";
    pub const MUTED: &str = "\u{E74F}";
    pub const VOLUME_LOW: &str = "\u{E993}";
    pub const VOLUME_MIDDLE: &str = "\u{E994}";
    pub const VOLUME_HIGH: &str = "\u{E995}";
    /// 0..9 — заряд по десяткам, 10..19 — то же на зарядке.
    pub const BATTERY: [&str; 20] = [
        "\u{E850}", "\u{E851}", "\u{E852}", "\u{E853}", "\u{E854}", "\u{E855}", "\u{E856}", "\u{E857}", "\u{E858}", "\u{E859}",
        "\u{E85A}", "\u{E85B}", "\u{E85C}", "\u{E85D}", "\u{E85E}", "\u{E85F}", "\u{E860}", "\u{E861}", "\u{E862}", "\u{E83E}",
    ];
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    /// Отрицательное значение расширяет.
    pub fn inset(&self, d: f32) -> Self {
        Self::new(self.x + d, self.y + d, self.w - 2.0 * d, self.h - 2.0 * d)
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

/// От чего зависит вид подложки.
#[derive(Debug, Clone, Copy, PartialEq)]
struct SheetKey {
    area: Area,
    radius: f32,
    palette: Palette,
    tint: f32,
    /// Это тень: насколько расходится.
    shadow: Option<f32>,
    style: Style,
    origin: (f32, f32),
    shift: (f32, f32),
    scale: f32,
    canvas: (u32, u32),
    backdrop: u64,
}

struct Sheet {
    key: SheetKey,
    /// Готовая картинка и её место. Появляется, когда ту же подложку просят второй раз подряд.
    ready: Option<(Pixmap, usize, usize)>,
    used: bool,
}

/// Подложки, нарисованные в прошлый раз: на них уходит почти всё время кадра, а меняются они редко.
#[derive(Default)]
pub struct Sheets(Vec<Sheet>);

impl Sheets {
    /// Начало кадра: чем в прошлом не пользовались, забываем.
    pub fn turn(&mut self) {
        self.0.retain_mut(|s| std::mem::take(&mut s.used));
    }
}

/// Кладёт готовую картинку поверх. Обе с предумноженной прозрачностью.
fn lay(on: &mut Pixmap, sheet: &Pixmap, (x, y): (usize, usize)) {
    let (width, w) = (on.width() as usize, sheet.width() as usize);
    let rows = on.data_mut().chunks_exact_mut(width * 4).skip(y);
    for (to, from) in rows.zip(sheet.data().chunks_exact(w * 4)) {
        for (d, s) in to[x * 4..(x + w) * 4].chunks_exact_mut(4).zip(from.chunks_exact(4)) {
            if d[3] == 0 || s[3] == 255 {
                d.copy_from_slice(s);
            } else if s[3] > 0 {
                let rest = 255 - s[3] as u32;
                for (d, s) in d.iter_mut().zip(s) {
                    *d = (*s as u32 + (*d as u32 * rest + 127) / 255).min(255) as u8;
                }
            }
        }
    }
}

/// То же, но место может выходить за края, а картинка — быть полупрозрачной.
fn lay_faded(on: &mut Pixmap, sheet: &Pixmap, (x, y): (i32, i32), alpha: f32) {
    let (w, h) = (sheet.width() as i32, sheet.height() as i32);
    let (from, to) = ((-x).max(0), w.min(on.width() as i32 - x));
    let k = (alpha.clamp(0.0, 1.0) * 256.0) as u32;
    if from >= to || k == 0 {
        return;
    }
    let width = on.width() as usize * 4;
    let bytes = |v: i32| v as usize * 4;
    for row in (-y).max(0)..h.min(on.height() as i32 - y) {
        let line = &sheet.data()[bytes(row * w + from)..bytes(row * w + to)];
        let start = (row + y) as usize * width + bytes(x + from);
        for (d, s) in on.data_mut()[start..start + line.len()].chunks_exact_mut(4).zip(line.chunks_exact(4)) {
            if s[3] > 0 {
                let rest = 255 - (s[3] as u32 * k >> 8);
                for (d, s) in d.iter_mut().zip(s) {
                    *d = ((*s as u32 * k >> 8) + (*d as u32 * rest + 127) / 255).min(255) as u8;
                }
            }
        }
    }
}

pub struct Canvas<'a> {
    pub pm: &'a mut Pixmap,
    sheets: Option<&'a RefCell<Sheets>>,
    scale: f32,
    fonts: &'a Fonts,
    backdrop: Option<&'a Backdrop>,
    /// Где окно на экране и какого размера экран.
    origin: (f32, f32),
    screen: (f32, f32),
    /// Сдвиг начала координат внутри окна.
    shift: (f32, f32),
    style: Style,
}

fn color(c: Rgb, alpha: f32) -> Color {
    Color::from_rgba8(c.0, c.1, c.2, (alpha.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn paint(c: Rgb, alpha: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(color(c, alpha));
    p.anti_alias = true;
    p
}

fn vertical(a: Area, top: Color, bottom: Color) -> Shader<'static> {
    let stops = vec![GradientStop::new(0.0, top), GradientStop::new(1.0, bottom)];
    let (from, to) = (Point::from_xy(0.0, a.y), Point::from_xy(0.0, a.y + a.h));
    LinearGradient::new(from, to, stops, SpreadMode::Pad, Transform::identity()).unwrap_or(Shader::SolidColor(top))
}

/// Скруглённый прямоугольник с плавным, как в macOS, переходом в углах.
fn rounded(a: Area, radius: f32) -> Option<Path> {
    if a.w <= 0.0 || a.h <= 0.0 {
        return None;
    }
    let r = radius.min(a.w / 2.0).min(a.h / 2.0).max(0.0);
    let (x, y, w, h) = (a.x, a.y, a.w, a.h);
    let mut p = PathBuilder::new();
    if r <= 0.0 {
        p.push_rect(tiny_skia::Rect::from_xywh(x, y, w, h)?);
        return p.finish();
    }
    let k = r * 0.4477;
    p.move_to(x + r, y);
    p.line_to(x + w - r, y);
    p.cubic_to(x + w - k, y, x + w, y + k, x + w, y + r);
    p.line_to(x + w, y + h - r);
    p.cubic_to(x + w, y + h - k, x + w - k, y + h, x + w - r, y + h);
    p.line_to(x + r, y + h);
    p.cubic_to(x + k, y + h, x, y + h - k, x, y + h - r);
    p.line_to(x, y + r);
    p.cubic_to(x, y + k, x + k, y, x + r, y);
    p.close();
    p.finish()
}

/// Градиент по диагонали области.
fn diagonal(a: Area, from: Color, to: Color) -> Shader<'static> {
    let stops = vec![GradientStop::new(0.0, from), GradientStop::new(1.0, to)];
    let (p, q) = (Point::from_xy(a.x, a.y), Point::from_xy(a.x + a.w, a.y + a.h));
    LinearGradient::new(p, q, stops, SpreadMode::Pad, Transform::identity()).unwrap_or(Shader::SolidColor(from))
}

/// Плитка шума: светлые и тёмные точки поровну.
fn noise() -> &'static Pixmap {
    static TILE: std::sync::OnceLock<Pixmap> = std::sync::OnceLock::new();
    TILE.get_or_init(|| {
        let mut pm = Pixmap::new(128, 128).expect("размер не нулевой");
        let mut seed = 0x2545_f491u32;
        for p in pm.pixels_mut() {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let v = (seed >> 24) as i32 - 128;
            let c = if v > 0 { 255 } else { 0 };
            *p = tiny_skia::ColorU8::from_rgba(c, c, c, (v.unsigned_abs() / 3) as u8).premultiply();
        }
        pm
    })
}

/// Края заливки «градиент»: акценты, притушенные фоном.
fn tones(pal: Palette) -> [Rgb; 2] {
    [pal.accent.mix(pal.background, 0.55), pal.accent2.mix(pal.background, 0.55)]
}

/// Чем затемняем (или осветляем, если тема светлая) фон во весь экран.
fn shade(pal: Palette) -> Rgb {
    if luminance(pal.background) > 0.4 {
        pal.background
    } else {
        pal.background.mix(BLACK, 0.55)
    }
}

/// Заменяет цвета текста, если на `under` их не разобрать.
fn legible(mut pal: Palette, under: Rgb) -> Palette {
    if contrast(pal.text, under) < 4.5 {
        pal.text = readable(under);
    }
    if contrast(pal.muted, under) < 3.5 {
        pal.muted = pal.text.mix(under, 0.25);
    }
    if contrast(pal.accent, under) < 2.0 {
        pal.accent = pal.accent.mix(pal.text, 0.5);
    }
    pal
}

impl<'a> Canvas<'a> {
    pub fn new(pm: &'a mut Pixmap, scale: f32, fonts: &'a Fonts) -> Self {
        Self { pm, sheets: None, scale, fonts, backdrop: None, origin: (0.0, 0.0), screen: (1.0, 1.0), shift: (0.0, 0.0), style: Style::default() }
    }

    pub fn styled(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Запоминать подложки между кадрами.
    pub fn keeping(mut self, sheets: &'a RefCell<Sheets>) -> Self {
        sheets.borrow_mut().turn();
        self.sheets = Some(sheets);
        self
    }

    /// Холст того же вида поверх другой картинки: на нём рисуют то, что потом повернут.
    pub fn sibling<'b>(&self, pm: &'b mut Pixmap) -> Canvas<'b>
    where
        'a: 'b,
    {
        Canvas { pm, sheets: self.sheets, scale: self.scale, fonts: self.fonts, backdrop: self.backdrop, origin: self.origin, screen: self.screen, shift: (0.0, 0.0), style: self.style }
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Кладёт готовую картинку, повернув её на `degrees` вокруг середины; середина попадёт в (cx, cy).
    /// `quick` — для той, что крутится: на ходу разницы не видно.
    pub fn turned(&mut self, image: &Pixmap, cx: f32, cy: f32, degrees: f32, quick: bool) {
        let (w, h) = (image.width() as f32 / 2.0, image.height() as f32 / 2.0);
        let (x, y) = ((cx + self.shift.0) * self.scale, (cy + self.shift.1) * self.scale);
        let t = Transform::from_translate(-w, -h).post_rotate(degrees).post_translate(x, y);
        let p = PixmapPaint { quality: if quick { FilterQuality::Bilinear } else { FilterQuality::Bicubic }, ..Default::default() };
        self.pm.draw_pixmap(0, 0, image.as_ref(), &p, t, None);
    }

    /// Делает всё нарисованное прозрачнее.
    pub fn fade(&mut self, alpha: f32) {
        if alpha < 0.999 {
            let k = (alpha.max(0.0) * 256.0) as u16;
            self.pm.data_mut().iter_mut().for_each(|v| *v = (*v as u16 * k >> 8) as u8);
        }
    }

    /// Меняет стиль на ходу и возвращает прежний.
    pub fn restyle(&mut self, style: Style) -> Style {
        std::mem::replace(&mut self.style, style)
    }

    pub fn style(&self) -> Style {
        self.style
    }

    /// Дальше рисуем только с фоном: окнам с мелким текстом прозрачность мешает.
    pub fn opaque(&mut self) {
        if matches!(self.style.surface, Surface::Outline | Surface::Clear) {
            self.style.surface = Surface::Glass;
        }
    }

    /// Палитра обоев без цветов пресета.
    pub fn wallpaper(&self) -> Palette {
        self.backdrop.map_or_else(Palette::default, |b| b.palette)
    }

    pub fn over(mut self, backdrop: Option<&'a Backdrop>, window: Area, screen: Area) -> Self {
        self.backdrop = backdrop;
        self.origin = (window.x, window.y);
        self.screen = (screen.w, screen.h);
        self
    }

    /// Номер снимка рабочего стола: по нему блок понимает, что его кеш устарел.
    pub fn backdrop_id(&self) -> u64 {
        self.backdrop.map_or(0, |b| b.id)
    }

    fn transform(&self) -> Transform {
        let s = self.scale;
        Transform::from_row(s, 0.0, 0.0, s, self.shift.0 * s, self.shift.1 * s)
    }

    /// Отступает от краёв окна на `d`: вокруг панели остаётся место под ореол.
    pub fn shift(&mut self, d: f32) {
        self.shift = (self.shift.0 + d, self.shift.1 + d);
        self.origin = (self.origin.0 + d, self.origin.1 + d);
    }

    /// Сдвигает всё, что нарисуют дальше; фон под стеклом остаётся на месте.
    pub fn nudge(&mut self, dx: f32, dy: f32) {
        self.shift = (self.shift.0 + dx, self.shift.1 + dy);
    }

    /// Рисует отдельной картинкой и кладёт её со сдвигом и общей прозрачностью. Вышедшее за область обрезается.
    pub fn layer(&mut self, a: Area, (dx, dy): (f32, f32), alpha: f32, draw: impl FnOnce(&mut Canvas)) {
        let s = self.scale;
        let (left, top) = (((a.x + self.shift.0) * s).floor(), ((a.y + self.shift.1) * s).floor());
        let (w, h) = (((a.x + a.w + self.shift.0) * s).ceil() - left, ((a.y + a.h + self.shift.1) * s).ceil() - top);
        if alpha <= 0.004 || w < 1.0 || h < 1.0 {
            return;
        }
        let Some(mut pm) = Pixmap::new(w as u32, h as u32) else { return };
        let mut cv = self.sibling(&mut pm);
        cv.shift = (self.shift.0 - left / s, self.shift.1 - top / s);
        draw(&mut cv);
        lay_faded(self.pm, &pm, ((left + dx * s).round() as i32, (top + dy * s).round() as i32), alpha);
    }

    fn fill(&mut self, path: Option<Path>, paint: &Paint) {
        if let Some(path) = path {
            self.pm.fill_path(&path, paint, FillRule::Winding, self.transform(), None);
        }
    }

    pub fn rect(&mut self, a: Area, radius: f32, c: Rgb, alpha: f32) {
        self.fill(rounded(a, radius), &paint(c, alpha));
    }

    pub fn gradient(&mut self, a: Area, radius: f32, top: (Rgb, f32), bottom: (Rgb, f32)) {
        let shader = vertical(a, color(top.0, top.1), color(bottom.0, bottom.1));
        self.fill(rounded(a, radius), &Paint { shader, anti_alias: true, ..Default::default() });
    }

    /// Тонкая грань внутри области, сверху ярче: как блик на стекле.
    pub fn border(&mut self, a: Area, radius: f32, c: Rgb, top: f32, bottom: f32) {
        let line = 1.0 / self.scale.max(1.0);
        let inner = a.inset(line / 2.0);
        let shader = vertical(a, color(c, top), color(c, bottom));
        let paint = Paint { shader, anti_alias: true, ..Default::default() };
        if let Some(path) = rounded(inner, radius - line / 2.0) {
            let stroke = Stroke { width: line, ..Default::default() };
            self.pm.stroke_path(&path, &paint, &stroke, self.transform(), None);
        }
    }

    /// Мягкая тень, чуть смещённая вниз.
    pub fn shadow(&mut self, a: Area, radius: f32, spread: f32, alpha: f32) {
        // Тени мелочи проще нарисовать, чем хранить.
        if a.w * a.h < 12_000.0 {
            return self.paint_shadow(a, radius, spread, alpha);
        }
        self.kept(a, radius, Palette::default(), alpha, Some(spread));
    }

    fn paint_shadow(&mut self, a: Area, radius: f32, spread: f32, alpha: f32) {
        // Как стопка из `steps` чёрных листов, каждый чуть меньше предыдущего, но за один проход.
        let steps = spread.ceil().clamp(1.0, 14.0);
        let sheet = 1.0 - alpha.clamp(0.0, 1.0) / steps;
        let s = self.scale;
        let (left, top) = ((a.x + self.shift.0) * s, (a.y + spread * 0.3 + self.shift.1) * s);
        let (w, h, spread) = (a.w * s, a.h * s, (spread * s).max(0.01));
        let radius = (radius * s).min(w / 2.0).min(h / 2.0).max(0.0);
        let full = sheet.powf(steps);
        let (cols, rows) = (self.pm.width() as i32, self.pm.height() as i32);
        let clip = |v: f32, max: i32| (v as i32).clamp(0, max);
        let (from, to) = (clip((left - spread).floor(), cols), clip((left + w + spread).ceil(), cols));
        // Чёрное поверх: цвета темнеют, непрозрачность растёт.
        let darken = |p: &mut [u8], keep: f32| {
            let k = (keep * 256.0 + 0.5) as u32;
            for v in &mut p[..3] {
                *v = (*v as u32 * k >> 8) as u8;
            }
            p[3] = 255 - ((255 - p[3] as u32) * k >> 8) as u8;
        };
        for y in clip((top - spread).floor(), rows)..clip((top + h + spread).ceil(), rows) {
            let line = (y * cols * 4) as usize;
            let row = &mut self.pm.data_mut()[line..line + (cols * 4) as usize];
            let v = ((y as f32 + 0.5 - top - h / 2.0).abs() - h / 2.0 + radius).max(0.0);
            // Середина строки целиком под тенью: край считаем только по бокам.
            let edge = if v < radius { radius - (radius * radius - v * v).sqrt() } else { w };
            let (a, b) = (clip((left + edge).ceil(), cols).clamp(from, to), clip((left + w - edge).floor(), cols).clamp(from, to));
            for x in (from..a.min(b.max(a))).chain(b.max(a)..to) {
                let u = ((x as f32 + 0.5 - left - w / 2.0).abs() - w / 2.0 + radius).max(0.0);
                let far = (u * u + v * v).sqrt() - radius;
                let covered = (1.0 - far / spread).clamp(0.0, 1.0);
                if covered > 0.0 {
                    darken(&mut row[x as usize * 4..][..4], sheet.powf(steps * covered));
                }
            }
            for p in row[a as usize * 4..b.max(a) as usize * 4].chunks_exact_mut(4) {
                darken(p, full);
            }
        }
    }

    /// Рабочий стол под окном, растянутый на экран.
    fn behind(&self, image: &'a Pixmap) -> Paint<'a> {
        let (sx, sy) = (self.screen.0 / image.width() as f32, self.screen.1 / image.height() as f32);
        let t = Transform::from_row(sx, 0.0, 0.0, sy, -self.origin.0, -self.origin.1);
        Paint {
            shader: Pattern::new(image.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1.0, t),
            anti_alias: true,
            ..Default::default()
        }
    }

    fn blurred(&self, b: &'a Backdrop) -> &'a Pixmap {
        match self.style.blur {
            Blur::Light => &b.soft,
            Blur::Medium => &b.mid,
            Blur::Strong => &b.deep,
        }
    }

    fn stroke(&mut self, a: Area, radius: f32, width: f32, shader: Shader) {
        if let Some(path) = rounded(a, radius) {
            let paint = Paint { shader, anti_alias: true, ..Default::default() };
            self.pm.stroke_path(&path, &paint, &Stroke { width, ..Default::default() }, self.transform(), None);
        }
    }

    /// Цветной ореол: `side` 1 — наружу, -1 — внутрь.
    fn glow(&mut self, a: Area, radius: f32, pal: Palette, side: f32) {
        const STEPS: usize = 9;
        let power = self.style.glow;
        if power <= 0.0 {
            return;
        }
        for i in 0..STEPS {
            let d = (0.8 + i as f32 * 1.6) * side;
            let ring = a.inset(-d);
            if ring.w < 2.0 || ring.h < 2.0 {
                break;
            }
            let alpha = power * 0.34 * (1.0 - i as f32 / STEPS as f32).powi(2);
            self.stroke(ring, (radius + d).max(0.0), 1.7, diagonal(a, color(pal.accent, alpha), color(pal.accent2, alpha)));
        }
    }

    /// Рамка панели по стилю.
    fn frame(&mut self, a: Area, radius: f32, pal: Palette) {
        let outline = self.style.surface == Surface::Outline;
        let width = self.style.edge_width.max(1.0 / self.scale.max(1.0));
        let shader = match self.style.edge {
            _ if self.style.surface == Surface::Clear => return,
            Edge::Off if !outline => return,
            Edge::Light if outline => vertical(a, color(pal.text, 0.75), color(pal.text, 0.45)),
            Edge::Light => vertical(a, color(WHITE, 0.26), color(WHITE, 0.08)),
            Edge::Accent | Edge::Off => Shader::SolidColor(color(pal.accent, 0.95)),
            Edge::Gradient => diagonal(a, color(pal.accent, 1.0), color(pal.accent2, 1.0)),
        };
        self.stroke(a.inset(width / 2.0), (radius - width / 2.0).max(0.0), width, shader);
    }

    /// Невидимая область, которая ловит клики.
    pub fn touch(&mut self, a: Area, radius: f32) {
        self.rect(a, radius, BLACK, TOUCH);
    }

    /// Подложка панели по стилю пресета. `tint` 0..1 — насколько плотно закрашена.
    pub fn glass(&mut self, a: Area, radius: f32, pal: Palette, tint: f32) {
        self.kept(a, radius, pal, tint, None);
    }

    fn paint(&mut self, a: Area, radius: f32, pal: Palette, tint: f32, shadow: Option<f32>) {
        match shadow {
            Some(spread) => self.paint_shadow(a, radius, spread, tint),
            None => self.paint_glass(a, radius, pal, tint),
        }
    }

    /// Рисует подложку или тень, а если в прошлый раз была такая же — берёт готовую.
    fn kept(&mut self, a: Area, radius: f32, pal: Palette, tint: f32, shadow: Option<f32>) {
        let Some(sheets) = self.sheets else { return self.paint(a, radius, pal, tint, shadow) };
        let key = SheetKey {
            area: a,
            radius,
            palette: pal,
            tint,
            shadow,
            style: self.style,
            origin: self.origin,
            shift: self.shift,
            scale: self.scale,
            canvas: (self.pm.width(), self.pm.height()),
            backdrop: self.backdrop_id(),
        };
        let mut sheets = sheets.borrow_mut();
        let Some(sheet) = sheets.0.iter_mut().find(|s| s.key == key) else {
            sheets.0.push(Sheet { key, ready: None, used: true });
            return self.paint(a, radius, pal, tint, shadow);
        };
        sheet.used = true;
        if sheet.ready.is_none() {
            sheet.ready = self.sheet(a, radius, pal, tint, shadow);
        }
        match &sheet.ready {
            Some((pm, x, y)) => lay(self.pm, pm, (*x, *y)),
            None => self.paint(a, radius, pal, tint, shadow),
        }
    }

    /// Подложка отдельной картинкой, обрезанной по краям холста.
    fn sheet(&self, a: Area, radius: f32, pal: Palette, tint: f32, shadow: Option<f32>) -> Option<(Pixmap, usize, usize)> {
        // Ореол и тень выходят за край панели.
        let room = shadow.map_or(18.0, |spread| spread * 1.3 + 2.0);
        let (s, r) = (self.scale, a.inset(-room));
        let clip = |v: f32, max: u32| v.clamp(0.0, max as f32);
        let (left, top) = (clip(((r.x + self.shift.0) * s).floor(), self.pm.width()), clip(((r.y + self.shift.1) * s).floor(), self.pm.height()));
        let right = clip(((r.x + r.w + self.shift.0) * s).ceil(), self.pm.width());
        let bottom = clip(((r.y + r.h + self.shift.1) * s).ceil(), self.pm.height());
        let mut pm = Pixmap::new((right - left) as u32, (bottom - top) as u32)?;
        let mut cv = self.sibling(&mut pm);
        cv.shift = (self.shift.0 - left / s, self.shift.1 - top / s);
        cv.paint(a, radius, pal, tint, shadow);
        Some((pm, left as usize, top as usize))
    }

    fn paint_glass(&mut self, a: Area, radius: f32, pal: Palette, tint: f32) {
        let surface = self.style.surface;
        if surface != Surface::Clear {
            self.glow(a, radius, pal, 1.0);
        }
        if let (Some(b), Surface::Glass | Surface::Gradient) = (self.backdrop, surface) {
            let paint = self.behind(self.blurred(b));
            self.fill(rounded(a, radius), &paint);
        }
        match surface {
            Surface::Glass => {
                self.rect(a, radius, pal.background, if self.backdrop.is_some() { tint } else { tint.max(0.9) });
                self.gradient(a, radius, (WHITE, 0.09), (WHITE, 0.015));
            }
            Surface::Gradient => {
                self.sweep(a, radius, &tones(pal), if self.backdrop.is_some() { tint.max(0.35) } else { 1.0 });
                self.gradient(a, radius, (WHITE, 0.07), (WHITE, 0.0));
            }
            Surface::Solid => self.rect(a, radius, pal.background, tint),
            Surface::Outline | Surface::Clear => {
                self.touch(a, radius);
                if surface == Surface::Clear {
                    return;
                }
            }
        }
        if self.style.grain > 0.0 && surface != Surface::Outline {
            let t = Transform::from_scale(1.0 / self.scale, 1.0 / self.scale);
            let shader = Pattern::new(noise().as_ref(), SpreadMode::Repeat, FilterQuality::Nearest, self.style.grain, t);
            self.fill(rounded(a, radius), &Paint { shader, anti_alias: true, ..Default::default() });
        }
        self.glow(a, radius, pal, -1.0);
        self.frame(a, radius, pal);
    }

    /// Заливка слева направо через все цвета по очереди.
    pub fn sweep(&mut self, a: Area, radius: f32, colors: &[Rgb], alpha: f32) {
        let last = colors.len().saturating_sub(1).max(1) as f32;
        let stops = colors.iter().enumerate().map(|(i, c)| GradientStop::new(i as f32 / last, color(*c, alpha))).collect();
        let (from, to) = (Point::from_xy(a.x, 0.0), Point::from_xy(a.x + a.w, 0.0));
        if let Some(shader) = LinearGradient::new(from, to, stops, SpreadMode::Pad, Transform::identity()) {
            self.fill(rounded(a, radius), &Paint { shader, anti_alias: true, ..Default::default() });
        }
    }

    /// Фон во весь экран: рабочий стол, затемнённый на `dim`.
    pub fn scene(&mut self, a: Area, pal: Palette, dim: f32) {
        if let Some(b) = self.backdrop {
            let paint = self.behind(&b.soft);
            self.fill(rounded(a, 0.0), &paint);
        } else {
            self.rect(a, 0.0, pal.background, 1.0);
        }
        let shade = shade(pal);
        self.gradient(a, 0.0, (shade, dim * 0.92), (shade, dim));
    }

    /// Средний цвет картинки под областью.
    fn average(&self, image: &Pixmap, a: Area) -> Rgb {
        let (mut sum, mut n) = ([0u32; 3], 0);
        for i in 0..12 {
            for k in 0..4 {
                let x = (self.origin.0 + a.x + a.w * (i as f32 + 0.5) / 12.0) / self.screen.0;
                let y = (self.origin.1 + a.y + a.h * (k as f32 + 0.5) / 4.0) / self.screen.1;
                let at = |v: f32, size: u32| ((v * size as f32).max(0.0) as u32).min(size - 1);
                if let Some(p) = image.pixel(at(x, image.width()), at(y, image.height())) {
                    sum = [sum[0] + p.red() as u32, sum[1] + p.green() as u32, sum[2] + p.blue() as u32];
                    n += 1;
                }
            }
        }
        let f = |v: u32| (v / n.max(1)) as u8;
        Rgb(f(sum[0]), f(sum[1]), f(sum[2]))
    }

    /// Палитра, в которой текст читается на стекле с подкраской `tint`, какие бы обои ни были под ним.
    pub fn ink(&self, a: Area, pal: Palette, tint: f32) -> Palette {
        let Some(b) = self.backdrop else { return legible(pal, pal.background) };
        let behind = self.average(self.blurred(b), a);
        let [left, right] = tones(pal);
        let under = match self.style.surface {
            Surface::Glass => behind.mix(pal.background, tint).mix(WHITE, 0.05),
            Surface::Solid => behind.mix(pal.background, tint),
            Surface::Gradient => behind.mix(left.mix(right, 0.5), tint.max(0.35)),
            Surface::Outline | Surface::Clear => behind,
        };
        legible(pal, under)
    }

    /// Палитра для текста прямо на обоях, без подложки.
    pub fn bare_ink(&self, a: Area, pal: Palette) -> Palette {
        self.backdrop.map_or(pal, |b| legible(pal, self.average(&b.deep, a)))
    }

    /// Для виджетов без подложки: текст меняем, только если он совсем пропадает на обоях (контраст ниже `need`).
    /// Второе значение — нужна ли тексту тень.
    pub fn open_ink(&self, a: Area, pal: Palette, need: f32) -> (Palette, bool) {
        let Some(b) = self.backdrop else { return (pal, false) };
        let under = self.average(&b.deep, a);
        let seen = |c: Rgb, need: f32| contrast(c, under) >= need;
        let text = if seen(pal.text, need) { pal.text } else { readable(under) };
        let muted = if seen(pal.muted, need * 0.8) { pal.muted } else { text.mix(under, 0.25) };
        let accent = [pal.accent, pal.accent2].into_iter().find(|c| seen(*c, 1.5)).unwrap_or(text);
        let accent2 = [pal.accent2, pal.accent].into_iter().find(|c| seen(*c, 1.5)).unwrap_or(text);
        (Palette { text, muted, accent, accent2, ..pal }, !seen(text, 5.5) && luminance(text) > luminance(under))
    }

    /// То же для фона во весь экран.
    pub fn scene_ink(&self, a: Area, pal: Palette, dim: f32) -> Palette {
        match self.backdrop {
            Some(b) => legible(pal, self.average(&b.soft, a).mix(shade(pal), dim)),
            None => legible(pal, pal.background),
        }
    }

    /// Знак программы.
    pub fn logo(&mut self, cx: f32, cy: f32, size: f32, c: Rgb, alpha: f32) {
        let k = size / logo::GRID;
        let at = Transform::from_row(k, 0.0, 0.0, k, cx - size / 2.0, cy - size / 2.0);
        let paint = Paint { shader: Shader::SolidColor(color(c, alpha)), anti_alias: true, ..Default::default() };
        self.fill(logo::path().and_then(|p| p.transform(at)), &paint);
    }

    /// Значок из assets/icons.
    pub fn icon(&mut self, name: &str, cx: f32, cy: f32, size: f32, c: Rgb, alpha: f32) {
        let k = size / 24.0;
        let at = Transform::from_row(k, 0.0, 0.0, k, cx - size / 2.0, cy - size / 2.0);
        self.fill(icons::path(name).and_then(|p| p.transform(at)), &paint(c, alpha));
    }

    fn polyline(points: &[(f32, f32)], close: bool) -> Option<Path> {
        let mut p = PathBuilder::new();
        for (i, (x, y)) in points.iter().enumerate() {
            if i == 0 {
                p.move_to(*x, *y);
            } else {
                p.line_to(*x, *y);
            }
        }
        if close {
            p.close();
        }
        p.finish()
    }

    /// Ломаная с круглыми концами и углами.
    pub fn line(&mut self, points: &[(f32, f32)], width: f32, c: Rgb, alpha: f32) {
        if let Some(path) = Self::polyline(points, false) {
            let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
            self.pm.stroke_path(&path, &paint(c, alpha), &stroke, self.transform(), None);
        }
    }

    /// Залитая фигура; цвет сходит на нет к низу области.
    pub fn slope(&mut self, points: &[(f32, f32)], a: Area, c: Rgb, alpha: f32) {
        let shader = vertical(a, color(c, alpha), color(c, 0.0));
        self.fill(Self::polyline(points, true), &Paint { shader, anti_alias: true, ..Default::default() });
    }

    /// Контур скруглённого прямоугольника внутри области, диагональю через два цвета.
    pub fn outline(&mut self, a: Area, radius: f32, width: f32, from: Rgb, to: Rgb, alpha: f32) {
        self.stroke(a.inset(width / 2.0), (radius - width / 2.0).max(0.0), width, diagonal(a, color(from, alpha), color(to, alpha)));
    }

    /// Заливка по диагонали двумя цветами.
    pub fn blend(&mut self, a: Area, radius: f32, from: Rgb, to: Rgb, alpha: f32) {
        let shader = diagonal(a, color(from, alpha), color(to, alpha));
        self.fill(rounded(a, radius), &Paint { shader, anti_alias: true, ..Default::default() });
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, c: Rgb, alpha: f32) {
        self.rect(Area::new(cx - r, cy - r, r * 2.0, r * 2.0), r, c, alpha);
    }

    /// Дуга по часовой стрелке от верха; `part` — доля круга.
    #[allow(clippy::too_many_arguments)]
    pub fn arc(&mut self, cx: f32, cy: f32, r: f32, width: f32, part: f32, c: Rgb, alpha: f32) {
        self.sector(cx, cy, r, width, 0.0, part, c, alpha);
    }

    /// То же, но начиная с доли круга `from`.
    #[allow(clippy::too_many_arguments)]
    pub fn sector(&mut self, cx: f32, cy: f32, r: f32, width: f32, from: f32, part: f32, c: Rgb, alpha: f32) {
        let part = part.clamp(0.0, 1.0);
        let steps = (96.0 * part).ceil().max(1.0) as i32;
        let mut p = PathBuilder::new();
        for i in 0..=steps {
            let t = std::f32::consts::TAU * (from + part * i as f32 / steps as f32);
            let (x, y) = (cx + r * t.sin(), cy - r * t.cos());
            if i == 0 {
                p.move_to(x, y);
            } else {
                p.line_to(x, y);
            }
        }
        if let Some(path) = p.finish() {
            let stroke = Stroke { width, line_cap: LineCap::Round, ..Default::default() };
            self.pm.stroke_path(&path, &paint(c, alpha), &stroke, self.transform(), None);
        }
    }

    /// Картинка с обрезкой по скруглению.
    pub fn image(&mut self, image: &Pixmap, a: Area, radius: f32, alpha: f32) {
        let t = Transform::from_row(a.w / image.width() as f32, 0.0, 0.0, a.h / image.height() as f32, a.x, a.y);
        let shader = Pattern::new(image.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, alpha.clamp(0.0, 1.0), t);
        if let Some(path) = rounded(a, radius) {
            let paint = Paint { shader, anti_alias: true, ..Default::default() };
            self.pm.fill_path(&path, &paint, FillRule::Winding, self.transform(), None);
        }
    }

    /// Скругление плитки шириной `w`.
    fn corner(&self, w: f32) -> f32 {
        w * match self.style.plates {
            Plates::Squircle | Plates::Off => 0.24,
            Plates::Circle => 0.5,
            Plates::Square => 0.06,
        }
    }

    /// Пустая плитка под иконку.
    pub fn plate(&mut self, a: Area, pal: Palette, alpha: f32) {
        if self.style.plates == Plates::Off {
            return self.touch(a, 0.0);
        }
        let r = self.corner(a.w);
        self.shadow(a, r, a.w * 0.07, 0.30 * alpha);
        let (top, bottom) = (pal.background.mix(pal.text, 0.24), pal.background.mix(pal.text, 0.07));
        self.gradient(a, r, (top, 0.92 * alpha), (bottom, 0.92 * alpha));
        self.border(a, r, WHITE, 0.34 * alpha, 0.08 * alpha);
    }

    /// Иконка на плитке: все приложения выглядят одного размера и формы.
    pub fn app(&mut self, icon: Option<&Icon>, name: &str, a: Area, pal: Palette) {
        let Some(i) = icon else {
            self.plate(a, pal, 1.0);
            let letter: String = name.chars().take(1).flat_map(char::to_uppercase).collect();
            let (cx, cy) = a.center();
            // Размер буквы ступенями: растущая плитка иначе рисовала бы каждый кадр новую.
            return self.centered(&letter, cx, cy, (a.w * 0.84).round() / 2.0, Weight::Bold, pal.muted, 1.0);
        };
        let bare = self.style.plates == Plates::Off;
        // Чуть больше плитки: собственные скруглённые углы иконки уходят за край.
        let place = match self.style.plates {
            _ if i.bleed => a.inset(-a.w * 0.03),
            Plates::Off => a.inset(a.w * 0.03),
            Plates::Circle => a.inset(a.w * 0.22),
            _ => a.inset(a.w * 0.17),
        };
        let pixels = place.w * self.scale;
        let dyed;
        let image = match self.style.tint {
            Tint::Original => i.at(pixels),
            Tint::Mono => {
                dyed = i.dyed(Dye::Grey, pixels);
                &*dyed
            }
            Tint::Accent => {
                dyed = i.dyed(Dye::Tones(pal.background.mix(pal.accent, 0.12), pal.accent, pal.text), pixels);
                &*dyed
            }
        };
        let (kx, ky) = (place.w / image.width() as f32, place.h / image.height() as f32);
        if i.bleed {
            let r = self.corner(a.w);
            if !bare {
                self.shadow(a, r, a.w * 0.07, 0.30);
            }
            let t = Transform::from_row(kx, 0.0, 0.0, ky, place.x, place.y);
            let shader = Pattern::new(image.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1.0, t);
            self.fill(rounded(a, r), &Paint { shader, anti_alias: true, ..Default::default() });
            if !bare {
                self.border(a, r, WHITE, 0.30, 0.06);
            }
        } else {
            self.plate(a, pal, 1.0);
            let s = self.scale;
            let (x, y) = (place.x + self.shift.0, place.y + self.shift.1);
            let t = Transform::from_row(kx * s, 0.0, 0.0, ky * s, x * s, y * s);
            let p = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
            self.pm.draw_pixmap(0, 0, image.as_ref(), &p, t, None);
        }
    }

    pub fn width(&self, weight: Weight, text: &str, size: f32) -> f32 {
        // Меряем в физических пикселях: так же и рисуем.
        self.fonts.width(weight, text, size * self.scale) / self.scale
    }

    pub fn fit(&self, weight: Weight, text: &str, size: f32, max: f32) -> String {
        self.fonts.fit(weight, text, size * self.scale, max * self.scale)
    }

    fn stamp(&mut self, run: &Pixmap, x: i32, y: i32, alpha: f32) {
        let p = PixmapPaint { opacity: alpha.clamp(0.0, 1.0), ..Default::default() };
        self.pm.draw_pixmap(x, y, run.as_ref(), &p, Transform::identity(), None);
    }

    /// `baseline` — линия, на которой стоят буквы.
    #[allow(clippy::too_many_arguments)]
    pub fn text(&mut self, text: &str, x: f32, baseline: f32, size: f32, weight: Weight, c: Rgb, alpha: f32) {
        if let Some(run) = self.fonts.run(weight, text, size * self.scale, c) {
            let left = ((x + self.shift.0) * self.scale).round() as i32 - 4;
            let top = ((baseline + self.shift.1) * self.scale).round() as i32 - run.baseline;
            self.stamp(&run.pixels, left, top, alpha);
        }
    }

    /// Надпись, в которой меняющиеся знаки прокатываются.
    #[allow(clippy::too_many_arguments)]
    pub fn reel(&mut self, reel: &Reel, flip: Flip, text: &str, x: f32, baseline: f32, size: f32, weight: Weight, c: Rgb, alpha: f32) {
        for (piece, dx, dy, part) in reel.pieces(text, flip, |t| self.width(weight, t, size)) {
            self.text(&piece, x + dx, baseline + dy * size, size, weight, c, alpha * part);
        }
    }

    /// Ставит видимую часть строки точно по центру. Для значков и одиночных букв.
    #[allow(clippy::too_many_arguments)]
    pub fn centered(&mut self, text: &str, cx: f32, cy: f32, size: f32, weight: Weight, c: Rgb, alpha: f32) {
        if let Some(run) = self.fonts.run(weight, text, size * self.scale, c) {
            let x = ((cx + self.shift.0) * self.scale - run.center.0).round() as i32;
            let y = ((cy + self.shift.1) * self.scale - run.center.1).round() as i32;
            self.stamp(&run.pixels, x, y, alpha);
        }
    }

    pub fn glyph(&mut self, g: &str, cx: f32, cy: f32, size: f32, c: Rgb, alpha: f32) {
        self.centered(g, cx, cy, size, Weight::Glyph, c, alpha);
    }

    /// Прыгающие полоски «играет музыка». `phase` в секундах.
    pub fn equalizer(&mut self, a: Area, phase: Option<f32>, c: Rgb, alpha: f32) {
        let w = a.w / 7.0;
        for i in 0..4 {
            let level = phase.map_or(0.22, |t| {
                let (speed, shift) = ([5.1, 7.3, 6.2, 8.4][i], [0.0, 1.9, 4.1, 2.7][i]);
                0.30 + 0.70 * (0.5 + 0.5 * (t * speed + shift).sin())
            });
            let h = (a.h * level).max(w);
            self.rect(Area::new(a.x + i as f32 * 2.0 * w, a.y + (a.h - h) / 2.0, w, h), w / 2.0, c, alpha);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_legible_on_any_background() {
        let light = Palette { background: Rgb(217, 219, 227), accent: Rgb(255, 95, 109), accent2: Rgb(255, 200, 90), text: Rgb(20, 20, 26), muted: Rgb(150, 150, 160) };
        for under in [Rgb(5, 5, 20), Rgb(240, 240, 250), Rgb(60, 90, 200), Rgb(120, 120, 120)] {
            let p = legible(light, under);
            assert!(contrast(p.text, under) >= 4.0, "{under:?} {p:?}");
            assert!(contrast(p.muted, under) >= 2.3, "{under:?} {p:?}");
        }
        // Что и так читается, не трогаем.
        assert_eq!(legible(light, Rgb(240, 240, 250)).text, light.text);
    }

    #[test]
    fn a_layer_looks_like_plain_drawing_and_is_cut_at_its_edges() {
        let fonts = Fonts::load().unwrap();
        let shot = |layered: bool, scale: f32| {
            let mut pm = Pixmap::new(200, 120).unwrap();
            let mut cv = Canvas::new(&mut pm, scale, &fonts);
            cv.shift(5.0);
            cv.rect(Area::new(0.0, 0.0, 90.0, 60.0), 0.0, Rgb(10, 200, 60), 0.7);
            let draw = |cv: &mut Canvas| {
                cv.rect(Area::new(12.0, 10.0, 50.0, 30.0), 8.0, Rgb(250, 20, 90), 0.6);
                cv.text("Ag", 20.0, 32.0, 20.0, Weight::Bold, Rgb(255, 255, 255), 1.0);
            };
            if layered {
                cv.layer(Area::new(8.0, 5.0, 70.0, 45.0), (0.0, 0.0), 1.0, draw);
            } else {
                draw(&mut cv);
            }
            pm
        };
        for scale in [1.0, 1.25, 1.5] {
            let (a, b) = (shot(false, scale), shot(true, scale));
            let worst = a.data().iter().zip(b.data()).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(worst <= Some(10), "{scale} {worst:?}");
        }
        // За краями области и холста ничего нет, и ничего не падает.
        let mut pm = Pixmap::new(40, 40).unwrap();
        for at in [(-30.0, -30.0), (35.0, 35.0), (-500.0, 3.0), (3.0, 500.0), (0.0, 0.0)] {
            Canvas::new(&mut pm, 1.0, &fonts).layer(Area::new(10.0, 10.0, 20.0, 20.0), at, 0.5, |cv| cv.rect(Area::new(-50.0, -50.0, 200.0, 200.0), 0.0, Rgb(255, 0, 0), 1.0));
        }
        assert_eq!(pm.pixel(2, 30).unwrap().alpha(), 0);
        assert!((120..136).contains(&pm.pixel(20, 20).unwrap().alpha()));
    }

    #[test]
    fn a_shadow_matches_a_stack_of_sheets() {
        let fonts = Fonts::load().unwrap();
        for (scale, radius, spread, alpha) in [(1.0, 24.0, 14.0, 0.35), (1.5, 10.0, 3.4, 0.30), (1.25, 0.0, 6.0, 0.5), (1.0, 500.0, 8.0, 0.4)] {
            let a = Area::new(20.3, 18.0, 120.0, 64.0);
            let blank = || {
                let mut pm = Pixmap::new(240, 160).unwrap();
                pm.fill(Color::from_rgba8(180, 90, 30, 120));
                pm
            };
            let (mut one, mut other) = (blank(), blank());
            Canvas::new(&mut one, scale, &fonts).paint_shadow(a, radius, spread, alpha);
            let mut cv = Canvas::new(&mut other, scale, &fonts);
            let steps = (spread.ceil() as i32).clamp(1, 14);
            for i in 0..steps {
                let d = spread * (1.0 - i as f32 / steps as f32);
                let mut b = a.inset(-d);
                b.y += spread * 0.3;
                cv.rect(b, radius.min(32.0) + d, BLACK, alpha / steps as f32);
            }
            let worst = one.data().iter().zip(other.data()).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(worst <= Some(16), "{scale} {radius} {worst:?}");
        }
        // Тень за краями холста не роняет.
        let mut pm = Pixmap::new(30, 20).unwrap();
        for (x, y, w, h) in [(-50.0, -50.0, 200.0, 200.0), (-90.0, 3.0, 40.0, 5.0), (29.0, 19.0, 300.0, 1.0), (400.0, 400.0, 10.0, 10.0), (5.0, 5.0, 0.0, 0.0)] {
            Canvas::new(&mut pm, 1.0, &fonts).shadow(Area::new(x, y, w, h), 12.0, 9.0, 0.5);
        }
    }

    #[test]
    fn a_kept_sheet_looks_like_a_painted_one() {
        let fonts = Fonts::load().unwrap();
        let sheets = RefCell::new(Sheets::default());
        let pal = Palette::default();
        for scale in [1.0, 1.25, 1.5] {
            let style = Style { glow: 0.5, grain: 0.2, ..Style::default() };
            let shot = |keep: bool| {
                let mut pm = Pixmap::new(300, 200).unwrap();
                let cv = Canvas::new(&mut pm, scale, &fonts).styled(style);
                let mut cv = if keep { cv.keeping(&sheets) } else { cv };
                cv.shift(12.0);
                cv.shadow(Area::new(10.0, 10.0, 120.0, 70.0), 14.0, 8.0, 0.4);
                cv.glass(Area::new(10.0, 10.0, 120.0, 70.0), 14.0, pal, 0.6);
                pm
            };
            let plain = shot(false);
            // Сначала рисует как обычно, потом запоминает, потом берёт готовое.
            for _ in 0..3 {
                let kept = shot(true);
                let worst = plain.data().iter().zip(kept.data()).map(|(a, b)| a.abs_diff(*b)).max();
                assert!(worst <= Some(10), "{scale} {worst:?}");
            }
            assert!(sheets.borrow().0.iter().any(|s| s.ready.is_some()));
        }
        // Два кадра без подложки — и её больше не держим.
        sheets.borrow_mut().turn();
        sheets.borrow_mut().turn();
        assert!(sheets.borrow().0.is_empty());
    }
}
