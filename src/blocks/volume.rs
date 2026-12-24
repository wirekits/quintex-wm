//! Громкость внутри острова: значок динамика, ползунок и проценты.

use crate::block::{Action, Event};
use crate::blocks::status::speaker;
use crate::draw::{glyph, Area, Canvas, Weight};
use crate::motion::{Spring, Tweens};
use crate::palette::Palette;
use crate::preset::Island as Config;

/// Уже этого ползунок становится слишком коротким, чтобы попасть в нужный процент.
const WIDTH: f32 = 264.0;
const LINE: f32 = 6.0;
/// Сколько процентов в одном щелчке колеса: столько же у клавиш.
const NOTCH: f32 = 2.0;
const SIGNS: [&str; 4] = [glyph::MUTED, glyph::VOLUME_LOW, glyph::VOLUME_MIDDLE, glyph::VOLUME_HIGH];

pub fn size(c: &Config) -> (f32, f32) {
    (c.width.max(WIDTH), (c.height + 8.0).max(42.0))
}

fn icon(p: Area) -> Area {
    Area::new(p.x + 7.0, p.y + (p.h - 32.0) / 2.0, 32.0, 32.0)
}

fn track(p: Area) -> Area {
    let left = icon(p).x + 32.0 + 8.0;
    Area::new(left, p.y + (p.h - LINE) / 2.0, p.x + p.w - 60.0 - left, LINE)
}

/// Концы ползунка круглые: громкость отсчитывается между их серединами.
fn share(p: Area, x: f32) -> f32 {
    let t = track(p);
    ((x - t.x - LINE / 2.0) / (t.w - LINE)).clamp(0.0, 1.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Hash)]
pub enum Hit {
    Icon,
    Track,
}

fn hit(p: Area, x: f32, y: f32) -> Option<Hit> {
    if icon(p).contains(x, y) {
        return Some(Hit::Icon);
    }
    // Тонкую полоску ловим по всей высоте острова.
    let t = track(p);
    Area::new(t.x - 8.0, p.y, t.w + 16.0, p.h).contains(x, y).then_some(Hit::Track)
}

/// Всё, что видно, кроме движения.
pub type Look = ((u32, bool), Option<Hit>, Option<Hit>);

#[derive(Default)]
pub struct Slider {
    /// Последняя известная громкость: устройство могли выдернуть, пока она на виду.
    now: (u32, bool),
    /// Видимый уровень, 0..1.
    level: Spring,
    hover: Option<Hit>,
    /// Что держат и, если это ползунок, на сколько он поставлен.
    down: Option<Hit>,
    drag: f32,
    /// Докрученное колесом, но ещё не набравшее целого процента: тачпад шлёт щелчок по частям.
    wheel: f32,
}

impl Slider {
    pub fn look(&self) -> Look {
        (self.now, self.hover, self.down)
    }

    /// `p` — место ползунка, `shown` — виден ли он. Невидимый помнит прежнюю громкость и потом едет от неё.
    pub fn follow(&mut self, volume: Option<(u32, bool)>, p: Area, (x, y): (f32, f32), shown: bool, step: f32) -> bool {
        self.now = volume.unwrap_or(self.now);
        if !shown {
            (self.hover, self.down) = (None, None);
        } else {
            self.hover = hit(p, x, y);
        }
        let held = self.down == Some(Hit::Track);
        let target = if held { self.drag } else { self.now.0 as f32 / 100.0 };
        // За мышью — вплотную.
        let step = if held || !shown { 0.0 } else { step };
        self.level.follow(target, step, 0.2, 0.0, 0.002)
    }

    pub fn draw(&self, cv: &mut Canvas, p: Area, pal: Palette, moves: &Tweens) {
        let (now, muted) = self.now;
        let cy = p.y + p.h / 2.0;
        let on = moves.flip("sound", !muted);
        let hot = |h: Hit| moves.lit(("slider", h), self.hover == Some(h) || self.down == Some(h));

        let (i, lit, press) = (icon(p), hot(Hit::Icon), moves.lit("press", self.down == Some(Hit::Icon)));
        cv.circle(i.center().0, cy, 11.0 + 4.0 * lit - 1.5 * press, pal.text, 0.14 * lit + 0.08 * press);
        let shown = speaker(Some((now, muted)));
        for sign in SIGNS {
            let alpha = moves.flip(sign, sign == shown);
            if alpha > 0.0 {
                // По линии письма, а не по середине рисунка: динамик стоит на месте, меняются только волны.
                cv.text(sign, i.center().0 - 8.5, cy + 8.5, 17.0, Weight::Glyph, pal.text, alpha);
            }
        }

        let (t, grip) = (track(p), hot(Hit::Track));
        let h = LINE + 2.0 * grip;
        let level = self.level.at.clamp(0.0, 1.0);
        let end = t.x + LINE / 2.0 + (t.w - LINE) * level;
        let fill = Area::new(t.x, cy - h / 2.0, end + h / 2.0 - t.x, h);
        // На нуле точка гаснет, а не обрывается.
        let some = (level * 40.0).min(1.0);
        cv.rect(Area::new(t.x, cy - h / 2.0, t.w, h), h / 2.0, pal.text, 0.16);
        cv.rect(fill, h / 2.0, pal.muted, 0.55 * some * (1.0 - on));
        cv.sweep(fill, h / 2.0, &[pal.accent, pal.accent2.mix(pal.accent, 0.4)], some * on);
        if grip > 0.0 {
            cv.circle(end, cy + 0.5, 8.0 * grip, crate::palette::Rgb(0, 0, 0), 0.28 * grip);
            cv.circle(end, cy, 7.0 * grip, crate::palette::Rgb(255, 255, 255), grip);
        }

        // Число считает вместе с полоской.
        let text = format!("{:.0}%", level * 100.0);
        let right = p.x + p.w - 18.0;
        let x = right - cv.width(Weight::Bold, &text, 13.0);
        cv.text(&text, x, cy + 4.5, 13.0, Weight::Bold, pal.text.mix(pal.muted, 1.0 - on), 1.0);
    }

    pub fn event(&mut self, p: Area, event: Event) -> Action {
        match event {
            Event::Press { x, y } => {
                self.down = hit(p, x, y);
                self.pull(p, x)
            }
            Event::Drag { x, .. } => self.pull(p, x),
            Event::Click { x, y } => match self.down.take() {
                Some(Hit::Icon) if hit(p, x, y) == Some(Hit::Icon) => Action::Mute,
                _ => Action::None,
            },
            Event::Wheel { delta } => {
                self.wheel += delta * NOTCH;
                let whole = self.wheel.trunc();
                self.wheel -= whole;
                // Прибавить ноль — тоже перемена: она включила бы выключенный звук.
                if whole == 0.0 { Action::None } else { Action::AddVolume(whole / 100.0) }
            }
            _ => Action::None,
        }
    }

    fn pull(&mut self, p: Area, x: f32) -> Action {
        if self.down != Some(Hit::Track) {
            return Action::None;
        }
        self.drag = share(p, x);
        Action::SetVolume(self.drag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(c: &Config) -> Area {
        let (w, h) = size(c);
        Area::new(30.0, 0.0, w, h)
    }

    #[test]
    fn everything_fits_at_any_size() {
        for (width, height) in [(120.0, 28.0), (190.0, 34.0), (600.0, 60.0)] {
            let c = Config { width, height, ..Config::default() };
            let p = place(&c);
            let (i, t) = (icon(p), track(p));
            assert!(i.x >= p.x && i.y >= p.y && i.y + i.h <= p.y + p.h, "{width}x{height}");
            assert!(t.x >= i.x + i.w && t.w > 140.0 && t.x + t.w + 40.0 <= p.x + p.w, "{width}x{height}");
            // Раскрытый остров не бывает уже 360 и ниже 184: окну хватает места.
            assert!(p.w <= width.max(360.0) && p.h <= 184.0);
        }
    }

    #[test]
    fn the_slider_goes_where_the_mouse_is() {
        let p = place(&Config::default());
        let (t, cy) = (track(p), p.h / 2.0);
        let mut s = Slider::default();
        s.follow(Some((30, false)), p, (0.0, 0.0), true, 0.0);
        assert_eq!(s.event(p, Event::Press { x: t.x + t.w / 2.0, y: 2.0 }), Action::SetVolume(0.5));
        // Пока держат, запоздавшая громкость его не дёргает.
        s.follow(Some((30, false)), p, (0.0, 0.0), true, 0.013);
        assert_eq!(s.level.at, 0.5);
        assert_eq!(s.event(p, Event::Drag { x: 9000.0, y: -300.0 }), Action::SetVolume(1.0));
        assert_eq!(s.event(p, Event::Drag { x: -9000.0, y: 300.0 }), Action::SetVolume(0.0));
        let i = icon(p).center();
        // Отпустили над значком, но держали-то ползунок.
        assert_eq!(s.event(p, Event::Click { x: i.0, y: i.1 }), Action::None);
        assert_eq!(s.event(p, Event::Drag { x: t.x, y: cy }), Action::None);
        s.event(p, Event::Press { x: i.0, y: i.1 });
        assert_eq!(s.event(p, Event::Click { x: i.0, y: i.1 }), Action::Mute);
        // Нажали мимо или до того, как остров вырос.
        assert_eq!(s.event(p, Event::Click { x: i.0, y: i.1 }), Action::None);
        assert_eq!(s.event(p, Event::Wheel { delta: -1.0 }), Action::AddVolume(-0.02));
        assert_eq!(s.event(p, Event::Wheel { delta: 0.125 }), Action::None);
        s.wheel = 0.0;
        let slow: f32 = (0..40).map(|_| if let Action::AddVolume(v) = s.event(p, Event::Wheel { delta: 0.125 }) { v } else { 0.0 }).sum();
        assert!((slow - 0.1).abs() < 0.001, "{slow}");
    }

    #[test]
    fn the_level_travels_from_the_old_one() {
        let p = place(&Config::default());
        let mut s = Slider::default();
        let away = (-1e4, -1e4);
        s.follow(Some((30, false)), p, away, false, 0.013);
        assert_eq!(s.level.at, 0.3);
        assert!(s.follow(Some((50, false)), p, away, true, 0.013) && s.level.at > 0.3 && s.level.at < 0.4);
        let mut most: f32 = 0.0;
        for _ in 0..80 {
            s.follow(Some((50, false)), p, away, true, 0.013);
            most = most.max(s.level.at);
        }
        // Проценты не проскакивают дальше настоящих.
        assert!(s.level.at == 0.5 && most <= 0.501, "{most}");
        // Без анимаций — сразу, без устройства — на прежнем месте.
        s.follow(Some((90, true)), p, away, true, 0.0);
        s.follow(None, p, away, true, 0.0);
        assert_eq!((s.level.at, s.now), (0.9, (90, true)));
    }
}
