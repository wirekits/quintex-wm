//! Верхняя панель в духе macOS menu bar / Waybar. Модули стоят слева, по центру или справа, как задано в пресете.

use crate::block::{Action, Block, Ctx, Event, Media, MediaKey, Network};
use crate::draw::{glyph, Area, Canvas, Weight};
use crate::motion::{Reel, Tweens};
use crate::palette::Palette;
use crate::preset::{Bar as Config, BarStyle, Place};

use super::status::Item;

#[derive(Default)]
pub struct Bar {
    drawn: Option<State>,
    /// Кликабельные области последней отрисовки: места зависят от ширины текста.
    hits: Vec<(Hit, Area)>,
    hover: Option<Hit>,
    /// На чём держат кнопку мыши.
    down: Option<Hit>,
    time: Reel,
    moves: Tweens,
    melt: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Hash)]
enum Hit {
    Launcher,
    Media(MediaKey),
    Editor,
    Preset,
    Status(Item),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Module {
    Launcher,
    Title,
    Media,
    Load,
    /// Свой текст пользователя.
    Custom,
    Status,
    Clock,
    Buttons,
}

/// Только то, что видно на панели: от остального перерисовка не нужна.
#[derive(Debug, PartialEq)]
struct State {
    time: String,
    date: String,
    load: Option<(u32, u32)>,
    media: Option<Media>,
    title: String,
    custom: String,
    /// Кнопки бывшей панели задач, если док её заменяет.
    status: Option<(String, Network, Option<(u32, bool)>, Option<(u32, bool)>)>,
    palette: Palette,
    hover: (Option<Hit>, Option<Hit>),
}

const PAD: f32 = 8.0;
/// Минимальный просвет между левой, средней и правой частями.
const GAP: f32 = 20.0;
const TEXT: f32 = 13.0;
const MEDIA_TEXT_MAX: f32 = 320.0;
const TITLE_MAX: f32 = 420.0;
/// Короче этого текст не показываем.
const TEXT_MIN: f32 = 40.0;
const TRAY: [Item; 3] = [Item::Tray, Item::Language, Item::System];

fn config<'a>(ctx: &Ctx<'a>) -> &'a Config {
    ctx.preset.bar.as_ref().expect("блок создаётся только при наличии секции")
}

/// Поля окна под ореол.
fn halo(ctx: &Ctx) -> f32 {
    ctx.preset.style.halo(config(ctx).margin)
}

fn percent(v: f32) -> u32 {
    (v.clamp(0.0, 1.0) * 100.0).round() as u32
}

fn state(ctx: &Ctx, hover: (Option<Hit>, Option<Hit>)) -> State {
    let c = config(ctx);
    let i = ctx.info;
    let on = |p: Place| p != Place::Off;
    State {
        time: i.time.clone(),
        date: i.date.clone(),
        load: on(c.load).then(|| (percent(i.cpu), percent(i.ram))),
        // Остров сам показывает плеер, дублировать незачем.
        media: i.media.clone().filter(|_| on(c.media) && ctx.preset.island.is_none()),
        title: if on(c.title) { i.window_title.clone() } else { String::new() },
        custom: if on(c.custom) { crate::template::render(&c.custom_text, i).replace('\n', " ") } else { String::new() },
        status: (on(c.status) && ctx.preset.replaces_taskbar()).then(|| (i.language.clone(), i.network, i.volume, i.battery)),
        palette: ctx.palette,
        hover,
    }
}

/// Куски своего текста: между звёздочками — цвет темы.
fn pieces(text: &str) -> impl Iterator<Item = (&str, bool)> {
    let pairs = text.matches('*').count() / 2 * 2;
    text.splitn(pairs + 1, '*').enumerate().map(|(i, part)| (part, i % 2 == 1)).filter(|p| !p.0.is_empty())
}

/// Квадрат кнопки по высоте панели.
fn button(x: f32, height: f32) -> Area {
    let s = (height - 4.0).min(24.0);
    Area::new(x, (height - s) / 2.0, s, s)
}

fn cover(height: f32) -> f32 {
    (height - 12.0).min(22.0)
}

fn media_glyph(key: MediaKey, playing: bool) -> &'static str {
    match key {
        MediaKey::PlayPause if playing => glyph::PAUSE,
        MediaKey::PlayPause => glyph::PLAY,
        MediaKey::Previous => glyph::PREVIOUS,
        MediaKey::Next => glyph::NEXT,
    }
}

/// Ширина модуля: (наименьшая, желаемая). Тянутся только заголовок и плеер.
fn extent(m: Module, s: &State, ctx: &Ctx, cv: &Canvas, h: f32) -> (f32, f32) {
    let side = button(0.0, h).w;
    let same = |w: f32| (w, w);
    match m {
        Module::Launcher => same(side),
        Module::Buttons => same(2.0 * side + 4.0),
        Module::Clock => same(cv.width(Weight::Bold, &s.time, TEXT) + 10.0 + cv.width(Weight::Regular, &s.date, TEXT)),
        Module::Status => same(TRAY.iter().map(|i| i.width(ctx.info)).sum()),
        Module::Load => {
            // Место под "100%" постоянно, чтобы цифры не дёргали соседей.
            let labels = cv.width(Weight::Regular, "CPU", 12.0) + cv.width(Weight::Regular, "RAM", 12.0);
            same(2.0 * (cv.width(Weight::Bold, "100%", 12.0) + 5.0) + labels + 10.0)
        }
        Module::Title => (0.0, cv.width(Weight::Bold, &s.title, TEXT).min(TITLE_MAX)),
        Module::Custom => (0.0, pieces(&s.custom).map(|(t, _)| cv.width(Weight::Regular, t, TEXT)).sum::<f32>().ceil()),
        Module::Media => {
            let Some(m) = &s.media else { return (0.0, 0.0) };
            let lead = if m.art.is_some() { cover(h) + 8.0 } else { 0.0 };
            let artist = if m.artist.is_empty() { 0.0 } else { 8.0 + cv.width(Weight::Regular, &m.artist, TEXT) };
            let text = (cv.width(Weight::Bold, &m.title, TEXT) + artist).min(MEDIA_TEXT_MAX);
            let least = lead + 3.0 * side + 4.0;
            (least, least + text + 8.0)
        }
    }
}

/// Часть панели: модули и их ширина.
struct Zone {
    modules: Vec<(Module, f32, f32)>,
    /// Поля модуля и просвет между соседями.
    inset: f32,
    space: f32,
}

impl Zone {
    fn width(&self) -> f32 {
        let n = self.modules.len() as f32;
        self.modules.iter().map(|m| m.1).sum::<f32>() + n * 2.0 * self.inset + (n - 1.0).max(0.0) * self.space
    }

    /// Раздаёт свободное место тем, кто хочет больше.
    fn grow(&mut self, mut extra: f32) {
        let mut hungry = self.modules.iter().filter(|m| m.2 > m.1).count();
        for (_, now, want) in &mut self.modules {
            if *want > *now {
                let add = (*want - *now).min((extra / hungry as f32).max(0.0));
                *now += add;
                extra -= add;
                hungry -= 1;
            }
        }
        self.modules.retain(|m| m.0 != Module::Title && m.0 != Module::Custom || m.1 >= TEXT_MIN.min(m.2));
    }
}

impl Bar {
    /// Добавляет кликабельную область и рисует подсветку под курсором.
    fn hit(&mut self, cv: &mut Canvas, hit: Hit, a: Area, pal: Palette) {
        let (hot, down) = (self.moves.lit(hit, self.hover == Some(hit)), self.moves.lit((hit, 1), self.down == Some(hit)));
        cv.rect(a.inset(3.0 * (1.0 - hot) + down), 6.0, pal.text, 0.14 * hot + 0.10 * down);
        self.hits.push((hit, a));
    }

    fn at(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().find(|(_, a)| a.contains(x, y)).map(|(h, _)| *h)
    }

    #[allow(clippy::too_many_arguments)]
    fn module(&mut self, m: Module, s: &State, ctx: &Ctx, cv: &mut Canvas, x: f32, w: f32, h: f32, pal: Palette) {
        let b = button(x, h);
        let (side, cy) = (b.w, h / 2.0);
        let base = cy + TEXT * 0.36;
        match m {
            Module::Launcher => {
                self.hit(cv, Hit::Launcher, b, pal);
                cv.arc(b.center().0, cy, 5.5, 2.5, 1.0, pal.accent, 1.0);
            }
            Module::Buttons => {
                let second = button(x + side + 4.0, h);
                self.hit(cv, Hit::Editor, b, pal);
                cv.glyph(glyph::SETTINGS, b.center().0, cy, 14.0, pal.text, 0.9);
                self.hit(cv, Hit::Preset, second, pal);
                cv.glyph(glyph::BRUSH, second.center().0, cy, 14.0, pal.text, 0.9);
            }
            Module::Clock => {
                if ctx.preset.replaces_taskbar() {
                    // Клик по дате и времени открывает уведомления и календарь.
                    self.hit(cv, Hit::Status(Item::Clock), Area::new(x - 4.0, b.y, w + 8.0, side), pal);
                }
                cv.text(&s.date, x, base, TEXT, Weight::Regular, pal.muted, 1.0);
                let tw = cv.width(Weight::Bold, &s.time, TEXT);
                cv.reel(&self.time, ctx.preset.motion.digits, &s.time, x + w - tw, base, TEXT, Weight::Bold, pal.text, 1.0);
            }
            Module::Status => {
                let mut x = x;
                for item in TRAY {
                    let a = Area::new(x, b.y, item.width(ctx.info), side);
                    self.hit(cv, Hit::Status(item), a, pal);
                    item.draw(cv, a, ctx.info, pal, (&self.time, ctx.preset.motion.digits));
                    x += a.w;
                }
            }
            Module::Load => {
                let (cpu, ram) = s.load.unwrap_or_default();
                let slot = cv.width(Weight::Bold, "100%", 12.0);
                let mut x = x;
                for (value, label) in [(cpu, "CPU"), (ram, "RAM")] {
                    cv.text(label, x, base, 12.0, Weight::Regular, pal.muted, 1.0);
                    x += cv.width(Weight::Regular, label, 12.0) + 5.0;
                    cv.text(&format!("{value}%"), x, base, 12.0, Weight::Bold, pal.text, 1.0);
                    x += slot + 10.0;
                }
            }
            Module::Title => {
                let title = cv.fit(Weight::Bold, &s.title, TEXT, w);
                cv.text(&title, x, base, TEXT, Weight::Bold, pal.text, 1.0);
            }
            Module::Custom => {
                let (mut x, end) = (x, x + w + 0.5);
                for (text, second) in pieces(&s.custom) {
                    let text = cv.fit(Weight::Regular, text, TEXT, end - x);
                    cv.text(&text, x, base, TEXT, Weight::Regular, if second { pal.accent } else { pal.text }, 1.0);
                    x += cv.width(Weight::Regular, &text, TEXT);
                }
            }
            Module::Media => {
                let Some(m) = &s.media else { return };
                let (mut x, end) = (x, x + w);
                if let Some(art) = &m.art {
                    let c = cover(h);
                    cv.image(&art.0, Area::new(x, cy - c / 2.0, c, c), 5.0, 1.0);
                    x += c + 8.0;
                }
                let keys = end - 3.0 * side - 4.0;
                let room = keys - 8.0 - x;
                if room >= TEXT_MIN {
                    let title = cv.fit(Weight::Bold, &m.title, TEXT, room);
                    cv.text(&title, x, base, TEXT, Weight::Bold, pal.text, 1.0);
                    x += cv.width(Weight::Bold, &title, TEXT) + 8.0;
                    // Исполнитель — только если помещается хоть сколько-то осмысленно.
                    let whole = cv.width(Weight::Regular, &m.artist, TEXT);
                    if !m.artist.is_empty() && keys - 8.0 - x >= whole.min(TEXT_MIN) {
                        // Полпикселя запаса на округление ширины.
                        let artist = cv.fit(Weight::Regular, &m.artist, TEXT, keys - 7.5 - x);
                        cv.text(&artist, x, base, TEXT, Weight::Regular, pal.muted, 1.0);
                    }
                }
                for (i, key) in [MediaKey::Previous, MediaKey::PlayPause, MediaKey::Next].into_iter().enumerate() {
                    let b = button(keys + i as f32 * (side + 2.0), h);
                    self.hit(cv, Hit::Media(key), b, pal);
                    cv.glyph(media_glyph(key, m.playing), b.center().0, cy, 12.0, pal.text, 0.95);
                }
            }
        }
    }
}

impl Block for Bar {
    fn bounds(&self, ctx: &Ctx) -> Area {
        let c = config(ctx);
        let edge = c.margin - halo(ctx);
        Area::new(edge, edge, ctx.screen.w - 2.0 * edge, c.height + 2.0 * halo(ctx))
    }

    fn update(&mut self, ctx: &Ctx, (x, y): (f32, f32)) -> bool {
        self.hover = self.at(x - halo(ctx), y - halo(ctx));
        self.down = self.down.filter(|d| self.hover == Some(*d));
        let now = state(ctx, (self.hover, self.down));
        // Цифры времени и загрузки меняются сами по себе, а вот новые слова проступают.
        self.melt |= self.drawn.as_ref().is_some_and(|d| d.media != now.media || d.title != now.title || d.status != now.status || d.date != now.date);
        let changed = self.drawn.as_ref() != Some(&now);
        self.drawn = Some(now);
        self.time.follow(&ctx.info.time, ctx.roll()) || changed || self.moves.busy()
    }

    fn melts(&mut self) -> bool {
        std::mem::take(&mut self.melt)
    }

    fn draw(&mut self, ctx: &Ctx, cv: &mut Canvas) {
        let c = config(ctx);
        cv.shift(halo(ctx));
        let (w, h) = (ctx.screen.w - 2.0 * c.margin, c.height);
        let s = state(ctx, (self.hover, self.down));
        self.moves.begin(ctx.info.step);
        self.hits.clear();

        let body = Area::new(0.0, 0.0, w, h);
        let mut pal = s.palette;
        match c.style {
            BarStyle::Islands => {}
            BarStyle::Clear => {
                cv.touch(body, 0.0);
                pal = cv.bare_ink(body, pal);
            }
            BarStyle::Solid => {
                if c.margin > 0.0 || c.radius > 0.0 {
                    cv.glass(body, c.radius, pal, c.opacity);
                } else {
                    // Во всю ширину грань нужна только снизу: остальные прячем за край.
                    cv.glass(Area::new(-6.0, -6.0, w + 12.0, h + 6.0), 0.0, pal, c.opacity);
                }
                pal = cv.ink(body, pal, c.opacity);
            }
        }

        let islands = c.style == BarStyle::Islands;
        let (inset, space) = if islands { (10.0, 6.0) } else { (0.0, 16.0) };
        // Отступ от краёв растёт со скруглением, чтобы кнопки не вылезали за угол.
        let pad = if islands { 0.0 } else { PAD.max(c.radius * 0.5) };
        let places = [
            (Module::Launcher, Place::Left, true),
            (Module::Title, c.title, !s.title.is_empty()),
            (Module::Custom, c.custom, !s.custom.trim().is_empty()),
            (Module::Media, c.media, s.media.is_some()),
            (Module::Load, c.load, s.load.is_some()),
            (Module::Status, c.status, s.status.is_some()),
            (Module::Clock, c.clock, true),
            (Module::Buttons, c.buttons, true),
        ];
        let [mut left, mut center, mut right] = [Place::Left, Place::Center, Place::Right].map(|zone| {
            let here = places.iter().filter(|(_, p, shown)| *p == zone && *shown);
            let modules = here.map(|(m, ..)| {
                let (least, want) = extent(*m, &s, ctx, cv, h);
                (*m, least, want.max(least))
            });
            Zone { modules: modules.collect(), inset, space }
        });
        // На узком экране лишнее пропадает с внутренних концов.
        while left.width() + right.width() + GAP > w - 2.0 * pad {
            if right.width() > left.width() {
                right.modules.remove(0);
            } else {
                left.modules.pop();
            }
        }
        let room = 2.0 * ((w / 2.0 - pad - left.width()).min(w / 2.0 - pad - right.width()) - GAP);
        while !center.modules.is_empty() && center.width() > room {
            center.modules.pop();
        }
        center.grow(room - center.width());
        let middle = center.width();
        if center.modules.is_empty() {
            left.grow(w - 2.0 * pad - GAP - left.width() - right.width());
            right.grow(w - 2.0 * pad - GAP - left.width() - right.width());
        } else {
            let half = (w - middle) / 2.0 - GAP - pad;
            left.grow(half - left.width());
            right.grow(half - right.width());
        }

        let starts = [pad, (w - middle) / 2.0, w - pad - right.width()];
        for (zone, start) in [left, center, right].iter().zip(starts) {
            let mut x = start;
            for &(m, width, _) in &zone.modules {
                let mut ink = pal;
                if islands {
                    let pill = Area::new(x, 0.0, width + 2.0 * inset, h);
                    cv.glass(pill, c.radius, s.palette, c.opacity);
                    ink = cv.ink(pill, s.palette, c.opacity);
                }
                self.module(m, &s, ctx, cv, x + inset, width, h, ink);
                x += width + 2.0 * inset + space;
            }
        }
    }

    fn event(&mut self, ctx: &Ctx, event: Event) -> Action {
        let (x, y) = match event {
            Event::Press { x, y } => {
                self.down = self.at(x - halo(ctx), y - halo(ctx));
                return Action::None;
            }
            Event::Click { x, y } => {
                self.down = None;
                (x - halo(ctx), y - halo(ctx))
            }
            Event::Wheel { delta } if self.hover == Some(Hit::Status(Item::System)) => return Action::Volume(delta > 0.0),
            _ => return Action::None,
        };
        match self.at(x, y) {
            Some(Hit::Launcher) => Action::ToggleLauncher,
            Some(Hit::Media(k)) => Action::Media(k),
            Some(Hit::Editor) => Action::ToggleEditor,
            Some(Hit::Preset) => Action::NextPreset,
            Some(Hit::Status(item)) => item.action(),
            None => Action::None,
        }
    }

    fn reserve_top(&self, ctx: &Ctx) -> Option<f32> {
        let c = config(ctx);
        c.reserve.then_some(c.height + c.margin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::Apps;
    use crate::block::Info;
    use crate::draw::Fonts;
    use crate::preset::Preset;
    use tiny_skia::Pixmap;

    fn overlap(a: Area, b: Area) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    #[test]
    fn hits_stay_inside_and_never_overlap() {
        let fonts = Fonts::load().unwrap();
        let apps = Apps::default();
        let long = "Очень длинное название ".repeat(12);
        let info = Info {
            time: "23:59".into(),
            date: "Wed, 30 May".into(),
            cpu: 1.0,
            ram: 1.0,
            media: Some(Media { title: long.clone(), artist: long.clone(), playing: true, art: None }),
            window_title: long,
            language: "RU".into(),
            battery: Some((55, true)),
            ..Info::default()
        };
        let everywhere = |p: Place| Config { title: p, media: p, load: p, status: p, clock: p, buttons: p, ..Config::default() };
        let configs = [
            Config::default(),
            Config { height: 22.0, margin: 40.0, radius: 30.0, ..Config::default() },
            Config { height: 60.0, margin: 40.0, radius: 30.0, style: BarStyle::Islands, ..Config::default() },
            Config { style: BarStyle::Clear, title: Place::Center, clock: Place::Left, ..Config::default() },
            Config { style: BarStyle::Islands, ..everywhere(Place::Left) },
            everywhere(Place::Center),
            everywhere(Place::Right),
        ];
        for config in configs {
            for screen in [1280.0, 1920.0, 3840.0] {
                let preset = Preset { bar: Some(config.clone()), dock: Some(Default::default()), ..Preset::default() };
                let ctx = Ctx { screen: Area::new(0.0, 0.0, screen, 720.0), info: &info, palette: Palette::default(), preset: &preset, apps: &apps, fonts: &fonts };
                let mut bar = Bar::default();
                let area = bar.bounds(&ctx);
                let mut pm = Pixmap::new(area.w as u32, area.h as u32).unwrap();
                bar.draw(&ctx, &mut Canvas::new(&mut pm, 1.0, &fonts));
                // Лаунчер, плеер, трей, часы и две кнопки.
                assert_eq!(bar.hits.len(), 10, "{config:?} {screen}");
                for (i, &(hit, a)) in bar.hits.iter().enumerate() {
                    assert!(a.x >= 0.0 && a.y >= 0.0 && a.x + a.w <= area.w && a.y + a.h <= area.h, "{hit:?} {a:?}");
                    for &(other, b) in &bar.hits[i + 1..] {
                        assert!(!overlap(a, b), "{hit:?} и {other:?}, экран {screen}");
                    }
                }
            }
        }
    }

    #[test]
    fn redraws_only_on_visible_change() {
        let fonts = Fonts::load().unwrap();
        let apps = Apps::default();
        let preset = Preset { bar: Some(Config::default()), ..Preset::default() };
        let mut info = Info { cpu: 0.5, ..Info::default() };
        let mut bar = Bar::default();
        let mut tick = |info: &Info| {
            let ctx = Ctx { screen: Area::new(0.0, 0.0, 1920.0, 1080.0), info, palette: Palette::default(), preset: &preset, apps: &apps, fonts: &fonts };
            bar.update(&ctx, (-1.0, -1.0))
        };
        assert!(tick(&info));
        info.cpu = 0.501;
        assert!(!tick(&info));
        info.cpu = 0.6;
        assert!(tick(&info));
    }
}
