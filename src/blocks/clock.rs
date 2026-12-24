//! Большие часы на обоях, под окнами программ. Клики проходят сквозь них.

use crate::block::{Action, Block, Ctx, Event};
use crate::draw::{Area, Canvas, Weight};
use crate::motion::Reel;
use crate::palette::{Palette, Rgb};
use crate::preset::{Align, Clock as Config, Digits, Ink, Vertical};

type Seen = (String, Option<(String, String)>, Palette, Config);

#[derive(Default)]
pub struct Clock {
    drawn: Option<Seen>,
    /// Время целиком или часы и минуты в разных рядах.
    time: [Reel; 2],
    melt: bool,
}

fn config<'a>(ctx: &Ctx<'a>) -> &'a Config {
    ctx.preset.clock.as_ref().expect("блок создаётся только при наличии секции")
}

/// Размер строки с датой и музыкой относительно цифр.
fn small(c: &Config) -> f32 {
    (c.size * 0.16).clamp(14.0, 34.0)
}

/// Верхний и нижний ряд цифр; в одну строку нижнего нет.
fn split<'a>(c: &Config, time: &'a str) -> (&'a str, &'a str) {
    time.split_once(':').filter(|_| c.digits == Digits::Stack).unwrap_or((time, ""))
}

fn size(c: &Config) -> (f32, f32) {
    let digits = match c.digits {
        Digits::Line => c.size * 1.05,
        Digits::Stack => c.size * 1.9,
    };
    let lines = u32::from(c.date) + u32::from(c.music);
    ((c.size * 3.2).max(420.0), digits + lines as f32 * small(c) * 1.7 + 12.0)
}

impl Block for Clock {
    fn bounds(&self, ctx: &Ctx) -> Area {
        let c = config(ctx);
        let (w, h) = size(c);
        let s = ctx.screen;
        // Поля считаем от панелей, чтобы часы под них не попадали.
        let top = ctx.preset.bar.as_ref().map_or(0.0, |b| b.height + b.margin);
        let bottom = ctx.preset.dock.as_ref().map_or(48.0, |d| d.height());
        let x = match c.horizontal {
            Align::Left => c.margin,
            Align::Center => (s.w - w) / 2.0,
            Align::Right => s.w - w - c.margin,
        };
        let y = match c.vertical {
            Vertical::Top => top + c.margin,
            Vertical::Middle => (s.h - h) / 2.0,
            Vertical::Bottom => s.h - bottom - h - c.margin,
        };
        Area::new(x.round(), y.round(), w, h)
    }

    fn update(&mut self, ctx: &Ctx, _: (f32, f32)) -> bool {
        let (i, c) = (ctx.info, config(ctx));
        let song = i.media.as_ref().filter(|m| c.music && m.playing).map(|m| (m.title.clone(), m.artist.clone()));
        let now = (i.date.clone(), song, ctx.palette, c.clone());
        let fresh = self.drawn.as_ref() != Some(&now);
        self.melt |= fresh;
        self.drawn = Some(now);
        let (first, second) = split(c, &i.time);
        let rolls = [self.time[0].follow(first, ctx.roll()), self.time[1].follow(second, ctx.roll())];
        fresh || rolls != [false; 2]
    }

    fn melts(&mut self) -> bool {
        std::mem::take(&mut self.melt)
    }

    fn draw(&mut self, ctx: &Ctx, cv: &mut Canvas) {
        let c = config(ctx);
        let (w, h) = size(c);
        let pal = cv.bare_ink(Area::new(0.0, 0.0, w, h), ctx.palette);
        let flip = ctx.preset.motion.digits;
        let mut line = |text: &str, baseline: f32, size: f32, weight: Weight, color: Rgb, reel: Option<&Reel>| {
            let text = cv.fit(weight, text, size, w);
            let tw = cv.width(weight, &text, size);
            let x = match c.horizontal {
                Align::Left => 0.0,
                Align::Center => (w - tw) / 2.0,
                Align::Right => w - tw,
            };
            let d = (size * 0.02).max(1.0);
            for (dx, color, alpha) in [(d, Rgb(0, 0, 0), 0.35), (0.0, color, 1.0)] {
                match reel {
                    Some(r) => cv.reel(r, flip, &text, x + dx, baseline + dx, size, weight, color, alpha),
                    None => cv.text(&text, x + dx, baseline + dx, size, weight, color, alpha),
                }
            }
        };
        let (first, second) = match c.ink {
            Ink::Text => (pal.text, pal.text),
            Ink::Accent => (pal.accent, pal.accent),
            Ink::Duo => (pal.text, pal.accent),
        };
        let mut y = c.size * 0.82;
        let (top, bottom) = split(c, &ctx.info.time);
        line(top, y, c.size, Weight::Bold, first, Some(&self.time[0]));
        if !bottom.is_empty() {
            y += c.size * 0.86;
            line(bottom, y, c.size, Weight::Bold, second, Some(&self.time[1]));
        }
        let small = small(c);
        y += c.size * 0.12 + small * 1.1;
        if c.date {
            line(&ctx.info.date, y, small, Weight::Regular, second, None);
            y += small * 1.6;
        }
        if let Some(m) = ctx.info.media.as_ref().filter(|m| c.music && m.playing) {
            let text = if m.artist.is_empty() { m.title.clone() } else { format!("{} · {}", m.title, m.artist) };
            line(&text, y, small * 0.8, Weight::Regular, pal.text, None);
        }
    }

    fn event(&mut self, _: &Ctx, _: Event) -> Action {
        Action::None
    }
}
