//! Остров: стеклянная пилюля вверху, раскрывается при наведении.
//! Играет музыка — в пилюле обложка и полоски, иначе часы. Меняют громкость — ползунок, пришло уведомление — оно.
//! Что показывать, решает `show`; здесь размеры, движение и рисование.

use std::time::Instant;

use crate::block::{Action, Block, Ctx, Event, Info, Media, MediaKey};
use crate::blocks::notice::Card;
use crate::blocks::show::{Scene, Show, Sight};
use crate::blocks::status::speaker;
use crate::blocks::volume::{self, Slider};
use crate::draw::{glyph, Area, Canvas, Weight};
use crate::motion::{mix, Reel, Spring, Tweens};
use crate::palette::{readable, Palette};
use crate::preset::{Align, Island as Config, Shown};

/// Всё, что видно в острове, кроме движения.
#[derive(PartialEq)]
struct Seen {
    date: String,
    media: Option<Media>,
    /// Загрузка процессора и памяти, если её сейчас показываем.
    load: Option<(u32, u32)>,
    palette: Palette,
    hover: Option<MediaKey>,
    slider: volume::Look,
    /// Громкость только что сменили, а остров раскрыт: она видна в нижней строке.
    loud: bool,
    beat: u32,
}

pub struct Island {
    show: Show,
    /// Насколько проявились раскрытый вид, громкость и уведомление. Пилюля растёт вместе с ними.
    seen: [Spring; 3],
    slider: Slider,
    /// Сколько раз громкость меняли к прошлому кадру; None — кадров ещё не было.
    turns: Option<u64>,
    cursor: (f32, f32),
    card: Card,
    /// Нынешний размер уведомления: от одного к другому он меняется плавно.
    spread: [Spring; 2],
    /// Насколько остров раздулся: так он встречает новый трек.
    bump: Spring,
    time: Reel,
    hover: Option<MediaKey>,
    started: Instant,
    drawn: Option<Seen>,
    moves: Tweens,
    melt: bool,
}

impl Default for Island {
    fn default() -> Self {
        Self {
            show: Show::new(Instant::now()),
            seen: Default::default(),
            slider: Slider::default(),
            turns: None,
            cursor: (0.0, 0.0),
            card: Card::default(),
            spread: Default::default(),
            bump: Spring::default(),
            time: Reel::default(),
            hover: None,
            started: Instant::now(),
            drawn: None,
            moves: Tweens::default(),
            melt: false,
        }
    }
}

/// Поля окна под тень.
const SHADE: f32 = 18.0;
const PAD: f32 = 20.0;
const ART: f32 = 84.0;
/// Кадров анимации полосок в секунду.
const BEATS: f32 = 240.0;

/// Номера в `Island::seen`.
const FULL: usize = 0;
const VOLUME: usize = 1;
const NOTICE: usize = 2;

fn full(c: &Config) -> (f32, f32) {
    (c.open_width, c.open_height)
}

/// Самое большее, что помещается в окно блока. Пружина может вылезти на его поля, но не дальше.
fn room(c: &Config) -> (f32, f32) {
    (c.open_width.max(c.width), c.open_height)
}

/// Пилюля такого размера внутри окна блока.
fn pill(c: &Config, (w, h): (f32, f32)) -> Area {
    let free = room(c).0 - w;
    let shift = match c.align {
        Align::Left => 0.0,
        Align::Center => free / 2.0,
        Align::Right => free,
    };
    Area::new(SHADE + shift, 0.0, w, h)
}

/// Насколько видно содержимое вида, проявившегося на `at`: оно появляется с доли пути `from`.
fn shown(at: f32, from: f32) -> f32 {
    ((at - from) / (1.0 - from)).clamp(0.0, 1.0)
}

fn buttons(c: &Config) -> [(MediaKey, Area); 3] {
    let p = pill(c, full(c));
    let x = p.x + PAD + ART + 14.0;
    let y = PAD + ART - 32.0;
    [
        (MediaKey::Previous, Area::new(x, y, 32.0, 32.0)),
        (MediaKey::PlayPause, Area::new(x + 38.0, y, 32.0, 32.0)),
        (MediaKey::Next, Area::new(x + 76.0, y, 32.0, 32.0)),
    ]
}

fn config<'a>(ctx: &Ctx<'a>) -> &'a Config {
    ctx.preset.island.as_ref().expect("блок создаётся только при наличии секции")
}

fn playing(info: &Info) -> bool {
    info.media.as_ref().is_some_and(|m| m.playing)
}

impl Island {
    /// Размер пилюли: свёрнутый и доля пути до каждого из видов.
    fn size(&self, c: &Config) -> (f32, f32) {
        let targets = [full(c), volume::size(c), self.spread()];
        let (mut w, mut h) = (c.width, c.height);
        for ((wide, tall), seen) in targets.into_iter().zip(self.seen) {
            // Сжавшись слишком сильно, пилюля срезала бы часы.
            let part = seen.at.max(-0.05);
            (w, h) = (w + (wide - c.width) * part, h + (tall - c.height) * part);
        }
        let most = room(c);
        (w.clamp(60.0, most.0 + 20.0), h.clamp(20.0, most.1 + 10.0))
    }

    fn spread(&self) -> (f32, f32) {
        (self.spread[0].at, self.spread[1].at)
    }

    fn slot(c: &Config) -> Area {
        pill(c, volume::size(c))
    }

    fn phase(&self, info: &Info) -> Option<f32> {
        playing(info).then(|| (self.started.elapsed().as_secs_f32() * BEATS).floor() / BEATS)
    }

    fn draw_closed(&self, ctx: &Ctx, cv: &mut Canvas, p: Area, pal: Palette, a: f32) {
        let info = ctx.info;
        let cy = p.y + p.h / 2.0;
        let base = cy + 5.0;
        let shows = config(ctx).shows;
        if shows == Shown::Load {
            let half = p.w / 2.0;
            for (i, (label, value)) in [("CPU", info.cpu), ("RAM", info.ram)].into_iter().enumerate() {
                let text = format!("{:.0}%", value * 100.0);
                let w = 22.0 + cv.width(Weight::Bold, &text, 13.0);
                let x = p.x + i as f32 * half + (half - w) / 2.0 + if i == 0 { 4.0 } else { -4.0 };
                let color = if label == "CPU" { pal.accent } else { pal.accent2 };
                cv.arc(x + 7.0, cy, 6.5, 2.5, 1.0, pal.text, 0.15 * a);
                cv.arc(x + 7.0, cy, 6.5, 2.5, self.moves.to(label, value, 0.22, 0.004).max(0.02), color, a);
                cv.text(&text, x + 22.0, base, 13.0, Weight::Bold, pal.text, a);
            }
            return;
        }
        let Some(m) = info.media.as_ref().filter(|m| m.playing && shows == Shown::Auto) else {
            let gap = 8.0;
            let (tw, dw) = (cv.width(Weight::Bold, &info.time, 14.0), cv.width(Weight::Regular, &info.date, 13.0));
            let x = p.x + (p.w - tw - gap - dw) / 2.0;
            cv.reel(&self.time, ctx.preset.motion.digits, &info.time, x, base, 14.0, Weight::Bold, pal.text, a);
            cv.text(&info.date, x + tw + gap, base, 13.0, Weight::Regular, pal.muted, a);
            return;
        };
        let side = p.h - 12.0;
        let art = Area::new(p.x + 7.0, p.y + 6.0, side, side);
        match &m.art {
            Some(i) => cv.image(&i.0, art, side / 2.0, a),
            None => cv.glyph(glyph::NOTE, art.center().0, cy, 13.0, pal.accent, a),
        }
        let bars = Area::new(p.x + p.w - 30.0, cy - 6.0, 15.0, 12.0);
        cv.equalizer(bars, self.phase(info), pal.accent, a);
        let x = art.x + side + 8.0;
        let title = cv.fit(Weight::Bold, &m.title, 13.0, bars.x - x - 8.0);
        cv.text(&title, x, base, 13.0, Weight::Bold, pal.text, a);
    }

    fn draw_open(&self, ctx: &Ctx, cv: &mut Canvas, pal: Palette, a: f32) {
        let (c, info) = (config(ctx), ctx.info);
        let full = pill(c, full(c));
        let (left, right) = (full.x + PAD, full.x + full.w - PAD);

        let art = Area::new(left, PAD, ART, ART);
        match info.media.as_ref().and_then(|m| m.art.as_ref()) {
            Some(i) => {
                cv.image(&i.0, art, 16.0, a);
                cv.border(art, 16.0, pal.text, 0.22 * a, 0.06 * a);
            }
            None => {
                cv.gradient(art, 16.0, (pal.accent, 0.42 * a), (pal.accent, 0.14 * a));
                cv.border(art, 16.0, pal.text, 0.22 * a, 0.06 * a);
                cv.glyph(glyph::NOTE, art.center().0, art.center().1, 28.0, pal.text, 0.9 * a);
            }
        }

        let x = left + ART + 16.0;
        let (title, artist) = match &info.media {
            Some(m) => (m.title.as_str(), m.artist.as_str()),
            None => ("Silence", "Nothing is playing"),
        };
        let bars = Area::new(right - 20.0, PAD + 5.0, 20.0, 14.0);
        let title = cv.fit(Weight::Bold, title, 16.0, bars.x - 10.0 - x);
        cv.text(&title, x, PAD + 17.0, 16.0, Weight::Bold, pal.text, a);
        let artist = cv.fit(Weight::Regular, artist, 13.0, right - x);
        cv.text(&artist, x, PAD + 36.0, 13.0, Weight::Regular, pal.muted, a);
        if info.media.is_some() {
            cv.equalizer(bars, self.phase(info), pal.accent, a);
        }

        for (i, (kind, b)) in buttons(c).into_iter().enumerate() {
            let (cx, cy) = b.center();
            let hot = self.moves.lit(i, self.hover == Some(kind));
            let icon = match kind {
                MediaKey::Previous => glyph::PREVIOUS,
                MediaKey::Next => glyph::NEXT,
                MediaKey::PlayPause if playing(info) => glyph::PAUSE,
                MediaKey::PlayPause => glyph::PLAY,
            };
            if kind == MediaKey::PlayPause {
                cv.circle(cx, cy, 16.0 + 1.5 * hot, pal.text, a);
                cv.glyph(icon, cx, cy, 14.0, readable(pal.text), a);
            } else {
                cv.circle(cx, cy, 13.0 + 3.0 * hot, pal.text, 0.16 * a * hot);
                cv.glyph(icon, cx, cy, 15.0, pal.text, a);
            }
        }

        // Нижняя строка: часы слева, нагрузка справа.
        let line = PAD + ART + 16.0;
        cv.rect(Area::new(left, line, right - left, 1.0), 0.0, pal.text, 0.10 * a);
        let cy = line + (full.h - line) / 2.0;
        let tw = cv.width(Weight::Bold, &info.time, 24.0);
        cv.reel(&self.time, ctx.preset.motion.digits, &info.time, left, cy + 8.5, 24.0, Weight::Bold, pal.text, a);
        // Громкость меняют, а остров и так раскрыт: она ненадолго занимает место даты.
        let (loud, x) = (self.moves.flip("loud", self.show.loud()), left + tw + 10.0);
        cv.text(&info.date, x, cy + 8.5, 13.0, Weight::Regular, pal.muted, a * (1.0 - loud));
        if let Some((level, _)) = info.volume.filter(|_| loud > 0.0) {
            cv.text(speaker(info.volume), x, cy + 10.5, 14.0, Weight::Glyph, pal.accent, a * loud);
            cv.text(&format!("{level}%"), x + 20.0, cy + 8.5, 13.0, Weight::Bold, pal.text, a * loud);
        }
        let mut end = right;
        for (label, value) in [("RAM", info.ram), ("CPU", info.cpu)] {
            let text = format!("{:.0}%", value * 100.0);
            // Место под «100%» постоянно, чтобы кольца не ёрзали.
            let slot = cv.width(Weight::Bold, "100%", 12.0).max(cv.width(Weight::Regular, label, 11.0));
            let x = end - slot;
            cv.text(label, x, cy - 2.0, 11.0, Weight::Regular, pal.muted, a);
            cv.text(&text, x, cy + 12.0, 12.0, Weight::Bold, pal.text, a);
            let ring = x - 20.0;
            cv.arc(ring, cy, 11.0, 3.5, 1.0, pal.text, 0.12 * a);
            cv.arc(ring, cy, 11.0, 3.5, self.moves.to(label, value, 0.22, 0.004).max(0.02), pal.accent, a);
            end = ring - 28.0;
        }
    }
}

impl Block for Island {
    fn bounds(&self, ctx: &Ctx) -> Area {
        let c = config(ctx);
        let w = c.open_width.max(c.width) + 2.0 * SHADE;
        // Под панелью, если она есть.
        let below = ctx.preset.bar.as_ref().map_or(0.0, |b| b.height + b.margin);
        let x = match c.align {
            Align::Left => 8.0 - SHADE,
            Align::Center => ((ctx.screen.w - w) / 2.0).round(),
            Align::Right => ctx.screen.w - w + SHADE - 8.0,
        };
        Area::new(x, c.top + below, w, c.open_height + SHADE)
    }

    fn update(&mut self, ctx: &Ctx, (x, y): (f32, f32)) -> bool {
        let (c, info) = (config(ctx), ctx.info);
        let (step, bounce) = (info.step, ctx.preset.motion.bounce);
        let mut area = pill(c, self.size(c));
        // Зона наведения тянется до края экрана.
        area.y -= c.top;
        area.h += c.top;
        let turned = self.turns.replace(info.turns).is_some_and(|t| t != info.turns) && c.volume;
        let moved = std::mem::replace(&mut self.cursor, (x, y)) != (x, y);
        // Его закрыли в самой Windows: следующему положен полный срок.
        if self.card.gone(ctx) {
            self.show.dismiss();
        }
        // Карточка переходит к следующему уже после этого: иначе вместо показанного убрали бы его.
        if self.show.step(Sight { now: Instant::now(), over: area.contains(x, y), moved, turned, notice: self.card.waits(ctx) }) {
            self.card.done(ctx);
        }
        // `speed` — доля пути за 1/64 секунды.
        let time = 0.078 / -(1.0 - c.speed.min(0.98)).ln();
        let scene = self.show.scene();
        let noted = self.seen[NOTICE].at != 0.0;
        let mut changed = self.card.update(ctx, c, pill(c, self.spread()), (x, y), noted);
        if let Some((w, h)) = self.card.size(c) {
            // Пока уведомлений не видно, расти от прошлого не нужно.
            let step = if noted { step } else { 0.0 };
            changed |= self.spread[0].follow(w, step, time, bounce, 0.4) | self.spread[1].follow(h, step, time, bounce, 0.4);
        }
        for (seen, own) in self.seen.iter_mut().zip([Scene::Full, Scene::Volume, Scene::Notice]) {
            changed |= seen.follow(if scene == own { 1.0 } else { 0.0 }, step, time, bounce, 0.002);
        }
        // Ползунок трогается с прежней громкости уже в тот кадр, когда остров только начал расти.
        let slides = scene == Scene::Volume || self.seen[VOLUME].at != 0.0;
        changed |= self.slider.follow(info.volume, Self::slot(c), (x, y), slides, step) && slides;
        let open = self.seen[FULL].at;
        self.hover = buttons(c).iter().find(|(_, a)| open > 0.9 && a.contains(x, y)).map(|(k, _)| *k);
        let whole = |v: f32| (v * 100.0).round() as u32;
        let state = Seen {
            date: info.date.clone(),
            media: info.media.clone(),
            load: (open > 0.0 || c.shows == Shown::Load).then(|| (whole(info.cpu), whole(info.ram))),
            palette: ctx.palette,
            hover: self.hover,
            slider: if slides { self.slider.look() } else { Default::default() },
            loud: open > 0.0 && self.show.loud(),
            beat: self.phase(info).map_or(0, |t| (t * BEATS).round() as u32),
        };
        if let Some(old) = self.drawn.as_ref().filter(|d| d.media != state.media) {
            self.melt = true;
            let song = |m: &Option<Media>| m.as_ref().filter(|m| m.playing).map(|m| m.title.clone());
            if step > 0.0 && song(&state.media).is_some() && song(&old.media) != song(&state.media) {
                self.bump.speed += 380.0;
            }
        }
        changed |= self.bump.follow(0.0, step, 0.4, bounce * 0.6, 0.2);
        changed |= self.time.follow(&info.time, ctx.roll());
        changed |= self.moves.busy() || self.drawn.as_ref() != Some(&state);
        self.drawn = Some(state);
        changed
    }

    fn melts(&mut self) -> bool {
        std::mem::take(&mut self.melt)
    }

    fn draw(&mut self, ctx: &Ctx, cv: &mut Canvas) {
        let c = config(ctx);
        self.moves.begin(ctx.info.step);
        let [open, volume, notice] = self.seen.map(|s| s.at.clamp(0.0, 1.0));
        let big = open.max(notice);
        let mut p = pill(c, self.size(c));
        let bump = self.bump.at.clamp(-10.0, 16.0);
        p.w += bump;
        p.x -= match c.align {
            Align::Left => 0.0,
            Align::Center => bump / 2.0,
            Align::Right => bump,
        };
        // Громкость — такая же пилюля, только выше: её края остаются круглыми.
        let round = c.height / 2.0 + (volume::size(c).1 - c.height) / 2.0 * volume;
        let radius = mix(round, c.radius, big);
        cv.shadow(p, radius, 5.0 + 3.0 * volume + 9.0 * big, 0.35);
        cv.glass(p, radius, ctx.palette, c.opacity);
        let pal = cv.ink(p, ctx.palette, c.opacity);
        // Свёрнутый вид гаснет в начале раскрытия, раскрытый проявляется во второй половине.
        let closed = (1.0 - big.max(volume) * 4.0).clamp(0.0, 1.0);
        if closed > 0.0 {
            self.draw_closed(ctx, cv, p, pal, closed);
        }
        let mut reveal = |part: f32, drop: f32, draw: &dyn Fn(&mut Canvas)| {
            if part >= 1.0 {
                draw(cv);
            } else if part > 0.0 {
                // За сам остров содержимое не вылезает.
                cv.layer(p.inset(1.0), (0.0, 0.0), part, |cv| {
                    cv.nudge(0.0, -drop * (1.0 - part));
                    draw(cv);
                });
            }
        };
        // Ползунок растягивается вместе с пилюлей, поэтому виден почти сразу, а раскрытый вид опускается на место за её краем.
        let slot = Area { h: p.h.min(volume::size(c).1), ..p };
        reveal(shown(volume, 0.2), 0.0, &|cv| self.slider.draw(cv, slot, pal, &self.moves));
        reveal(shown(open, 0.45), 10.0, &|cv| self.draw_open(ctx, cv, pal, 1.0));
        reveal(shown(notice, 0.3), 10.0, &|cv| self.card.draw(ctx, cv, pill(c, self.spread()), pal));
    }

    fn event(&mut self, ctx: &Ctx, event: Event) -> Action {
        let (c, now) = (config(ctx), Instant::now());
        match (self.show.scene(), event) {
            (Scene::Full, Event::Click { x, y }) if self.seen[FULL].at >= 0.9 => {
                buttons(c).iter().find(|(_, a)| a.contains(x, y)).map_or(Action::None, |(k, _)| Action::Media(*k))
            }
            (Scene::Volume, event) if self.show.ripe(now) => {
                let action = self.slider.event(Self::slot(c), event);
                if action != Action::None {
                    self.show.touch(now);
                }
                action
            }
            (Scene::Notice, Event::Click { x, y }) if self.show.ripe(now) && pill(c, self.spread()).contains(x, y) => {
                self.show.dismiss();
                self.card.click(ctx, x, y)
            }
            _ => Action::None,
        }
    }

    fn shy(&self, ctx: &Ctx) -> Option<Area> {
        let c = config(ctx);
        // Раскрытый, с громкостью или уведомлением, он нужен на виду.
        (c.hide && self.show.scene() == Scene::Rest).then(|| pill(c, self.size(c)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::Apps;
    use crate::draw::Fonts;
    use crate::notices::Notice;
    use crate::preset::Preset;
    use std::time::Duration;
    use tiny_skia::{Color, Pixmap};

    const AWAY: (f32, f32) = (-1e4, -1e4);

    struct Stage {
        island: Island,
        preset: Preset,
        info: Info,
        apps: Apps,
        fonts: Fonts,
    }

    impl Stage {
        /// `step` — сколько анимации проходит за кадр; 0 — анимации выключены.
        fn new(config: Config, step: f32) -> Self {
            let preset = Preset { island: Some(config), ..Default::default() };
            let info = Info { step, time: "12:34".into(), date: "Mon, 1 Jan".into(), volume: Some((30, false)), turns: 7, ..Default::default() };
            let mut s = Self { island: Island::default(), preset, info, apps: Apps::default(), fonts: Fonts::load().unwrap() };
            s.frame(AWAY);
            s
        }

        fn with<T>(&mut self, f: impl FnOnce(&mut Island, &Ctx) -> T) -> T {
            let screen = Area::new(0.0, 0.0, 1920.0, 1080.0);
            f(&mut self.island, &Ctx { screen, info: &self.info, palette: Palette::default(), preset: &self.preset, apps: &self.apps, fonts: &self.fonts })
        }

        /// Кадр; возвращает размер пилюли.
        fn frame(&mut self, cursor: (f32, f32)) -> (f32, f32) {
            self.with(|i, ctx| {
                i.update(ctx, cursor);
                i.size(config(ctx))
            })
        }

        fn frames(&mut self, cursor: (f32, f32), time: Duration) -> (f32, f32) {
            let started = Instant::now();
            while started.elapsed() < time {
                self.frame(cursor);
                std::thread::sleep(Duration::from_millis(4));
            }
            self.frame(cursor)
        }

        fn turn(&mut self, level: u32) {
            (self.info.volume, self.info.turns) = (Some((level, false)), self.info.turns + 1);
        }

        fn shot(&mut self) -> Pixmap {
            let area = self.with(|i, ctx| i.bounds(ctx));
            let mut pm = Pixmap::new(area.w as u32, area.h as u32).unwrap();
            pm.fill(Color::TRANSPARENT);
            self.with(|i, ctx| i.draw(ctx, &mut Canvas::new(&mut pm, 1.0, ctx.fonts)));
            pm
        }
    }

    #[test]
    fn buttons_stay_inside_open_pill() {
        for c in [
            Config::default(),
            Config { open_width: 900.0, width: 120.0, align: Align::Left, ..Config::default() },
            Config { open_width: 360.0, width: 600.0, align: Align::Right, ..Config::default() },
        ] {
            let p = pill(&c, full(&c));
            for (_, b) in buttons(&c) {
                assert!(p.contains(b.x, b.y) && p.contains(b.x + b.w - 1.0, b.y + b.h - 1.0));
            }
        }
    }

    #[test]
    fn a_volume_change_grows_a_slider_and_leaves_no_trace() {
        for shows in [Shown::Auto, Shown::Clock, Shown::Load] {
            let c = Config { shows, ..Config::default() };
            let (rest, slider) = ((c.width, c.height), volume::size(&c));
            let mut s = Stage::new(c, 0.02);
            // Перемена, случившаяся до острова, его не касается.
            assert_eq!(s.frames(AWAY, Duration::from_millis(60)), rest);
            let before = s.shot();
            s.turn(50);
            let first = s.frame(AWAY);
            assert!(first.0 > rest.0 && first.0 < slider.0, "{first:?}");
            assert_eq!(s.frames(AWAY, Duration::from_millis(900)), slider);
            assert_ne!(s.shot().data(), before.data());
            s.frames(AWAY, Duration::from_millis(1300));
            assert_eq!(s.frame(AWAY), rest);
            // Рисуем дважды: последний кадр движения ещё помнит прошлый.
            s.shot();
            assert_eq!(s.shot().data(), before.data(), "{shows:?}");
        }
    }

    #[test]
    fn the_slider_answers_the_mouse_but_not_a_stray_click() {
        let c = Config::default();
        let slot = Island::slot(&c);
        let middle = (slot.x + slot.w / 2.0, slot.h / 2.0);
        let mut s = Stage::new(c, 0.0);
        let press = |s: &mut Stage| s.with(|i, ctx| i.event(ctx, Event::Press { x: middle.0, y: middle.1 }));
        assert_eq!(press(&mut s), Action::None);
        s.turn(50);
        s.frame(AWAY);
        // Целились в окно под островом, а он только что вырос.
        assert_eq!(press(&mut s), Action::None);
        s.frames(AWAY, Duration::from_millis(320));
        assert!(matches!(press(&mut s), Action::SetVolume(v) if (0.3..0.7).contains(&v)));
        assert_eq!(s.with(|i, ctx| i.event(ctx, Event::Drag { x: 9e3, y: 500.0 })), Action::SetVolume(1.0));
        assert_eq!(s.with(|i, ctx| i.event(ctx, Event::Click { x: 9e3, y: 500.0 })), Action::None);
    }

    #[test]
    fn an_open_island_does_not_jump() {
        let c = Config::default();
        let (open, inside) = (full(&c), (SHADE + c.open_width / 2.0, 10.0));
        let mut s = Stage::new(c, 0.02);
        assert_eq!(s.frames(inside, Duration::from_millis(900)), open);
        s.turn(80);
        for _ in 0..20 {
            assert_eq!(s.frame(inside), open);
        }
        // Выключенная громкость острова не касается вовсе.
        let mut s = Stage::new(Config { volume: false, ..Config::default() }, 0.02);
        s.turn(80);
        assert_eq!(s.frames(AWAY, Duration::from_millis(60)), (190.0, 34.0));
    }

    /// Уведомление на одну строку или на две.
    fn notice(id: u32, long: bool) -> Notice {
        Notice { id, app: "Sample".into(), title: "Title".into(), text: "Words ".repeat(if long { 60 } else { 1 }), icon: None }
    }

    #[test]
    fn a_notice_gets_the_room_it_asked_for() {
        let mut s = Stage::new(Config::default(), 0.0);
        s.info.notices.push(notice(1, false), String::new());
        s.frame(AWAY);
        let (wide, low) = s.frame(AWAY);
        assert!(wide > 190.0 && low > 34.0);
        // Следующее выше: пилюля едет к нему, а не прыгает.
        s.info.notices.push(notice(2, true), String::new());
        s.info.notices.push(notice(3, true), String::new());
        s.info.step = 0.01;
        s.info.notices.done(1);
        s.frame(AWAY);
        let next = s.frame(AWAY).1;
        let high = s.frames(AWAY, Duration::from_millis(900)).1;
        assert!(low < next && next < high, "{low} {next} {high}");
        // Нажатие убирает ровно одно, а мимо острова — ничего.
        s.with(|i, ctx| i.event(ctx, Event::Click { x: 200.0, y: 150.0 }));
        s.frame(AWAY);
        assert_eq!(s.info.notices.first().unwrap().id, 2);
        for left in [Some(3), None] {
            s.with(|i, ctx| i.event(ctx, Event::Click { x: 200.0, y: 20.0 }));
            s.frames(AWAY, Duration::from_millis(400));
            assert_eq!(s.info.notices.first().map(|n| n.id), left);
        }
        s.info.step = 0.0;
        s.frame(AWAY);
        assert_eq!(s.frame(AWAY), (190.0, 34.0));
    }

    #[test]
    fn every_notice_has_its_five_seconds() {
        let mut s = Stage::new(Config::default(), 0.02);
        s.info.notices.push(notice(1, false), String::new());
        s.info.notices.push(notice(2, false), String::new());
        let id = |s: &Stage| s.info.notices.first().map(|n| n.id);
        s.frames(AWAY, Duration::from_millis(4700));
        assert_eq!(id(&s), Some(1));
        // Первое закрыли в самой Windows под конец его срока: второе не должно мелькнуть.
        s.info.notices.done(1);
        s.frames(AWAY, Duration::from_millis(4700));
        assert_eq!(id(&s), Some(2));
        s.frames(AWAY, Duration::from_millis(600));
        assert_eq!(id(&s), None);
        assert_eq!(s.frames(AWAY, Duration::from_millis(400)), (190.0, 34.0));
    }

    #[test]
    fn springs_never_leave_the_window() {
        for (width, height, open_width, open_height) in [(120.0, 28.0, 360.0, 184.0), (600.0, 60.0, 360.0, 184.0), (190.0, 34.0, 900.0, 320.0)] {
            for align in [Align::Left, Align::Center, Align::Right] {
                let mut s = Stage::new(Config { width, height, open_width, open_height, align, ..Config::default() }, 0.013);
                let area = s.with(|i, ctx| i.bounds(ctx));
                let c = s.preset.island.clone().unwrap();
                // Сильнее пружин не бывает.
                s.island.seen = [Spring::new(1.4), Spring::new(1.4), Spring::new(1.4)];
                s.island.spread = [Spring::new(400.0), Spring::new(96.0)];
                for _ in 0..2 {
                    let p = pill(&c, s.island.size(&c));
                    assert!(p.w > 0.0 && p.h <= area.h && p.x >= -3.0 && p.x + p.w <= area.w + 3.0, "{p:?} в {area:?}");
                    s.shot();
                    s.island.seen = [Spring::new(-0.4), Spring::new(-0.4), Spring::new(0.0)];
                }
            }
        }
    }
}
