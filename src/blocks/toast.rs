//! Сообщение внизу окна настроек: мягко выезжает и уходит. Что говорить и как долго, решает программа, здесь только вид.

use crate::block::Ctx;
use crate::draw::{Area, Canvas, Fonts, Weight};
use crate::motion::Spring;
use crate::palette::{readable, Palette, Rgb};

const TYPE: f32 = 13.5;
const LINE: f32 = 19.0;
/// Место под значок слева, поле справа и сверху с низом вместе.
const LEFT: f32 = 44.0;
const RIGHT: f32 = 18.0;
const EDGES: f32 = 21.0;
/// Больше строк не показываем, а слова без пробелов длиннее этого не разбираем.
const LINES: usize = 4;
const LONGEST: usize = 500;
/// Откуда выезжает и сколько вокруг места под тень.
const RISE: f32 = 18.0;
const SHADE: f32 = 16.0;
const RED: Rgb = Rgb(196, 44, 64);

#[derive(Default)]
pub struct Toast {
    number: Option<u32>,
    bad: bool,
    lines: Vec<String>,
    area: Area,
    /// 0 — спрятано, 1 — на месте.
    slide: Spring,
    /// Сообщение, которое убрали щелчком.
    hushed: Option<u32>,
    swapped: bool,
}

/// Делит текст на строки. Слово, которое не влезает целиком, рвётся; что не поместилось, заменяет многоточие.
fn wrap(fonts: &Fonts, text: &str, max: f32) -> Vec<String> {
    let wide = |s: &str| fonts.width(Weight::Regular, s, TYPE);
    let short: String = text.chars().take(LONGEST).collect();
    let mut all: Vec<String> = Vec::new();
    for word in short.split_whitespace() {
        if let Some(line) = all.last_mut() {
            let longer = format!("{line} {word}");
            if wide(&longer) <= max {
                *line = longer;
                continue;
            }
        }
        let (mut line, mut w) = (String::new(), 0.0);
        for c in word.chars() {
            let next = wide(c.encode_utf8(&mut [0; 4]));
            if w + next > max && !line.is_empty() {
                all.push(std::mem::take(&mut line));
                w = 0.0;
            }
            line.push(c);
            w += next;
        }
        all.push(line);
    }
    let cut = all.len() > LINES || short.len() < text.trim_end().len();
    if cut {
        let shown = all.len().min(LINES);
        let mut rest = all.split_off(shown.saturating_sub(1)).join(" ");
        rest.push('…');
        all.push(fonts.fit(Weight::Regular, &rest, TYPE, max));
    }
    all
}

impl Toast {
    /// Место, пока сообщение видно: щелчок по нему не должен попасть в то, что под ним.
    pub fn area(&self) -> Option<Area> {
        (self.slide.at > 0.05).then_some(self.area)
    }

    /// Убрать, не дожидаясь срока.
    pub fn hush(&mut self) {
        self.hushed = self.number;
    }

    /// Одно сообщение сменило другое на глазах: прежнее должно растаять. Спрашивают один раз.
    pub fn swapped(&mut self) -> bool {
        std::mem::take(&mut self.swapped)
    }

    /// Кадр. `room` — где можно показывать: сообщение встаёт посередине у нижнего края. true — нужно перерисовать.
    pub fn follow(&mut self, ctx: &Ctx, room: Area) -> bool {
        let wanted = ctx.info.notice.as_ref().filter(|n| self.hushed != Some(n.number));
        let fresh = wanted.filter(|n| self.number != Some(n.number));
        if let Some(n) = fresh {
            self.lines = wrap(ctx.fonts, &n.text, room.w - LEFT - RIGHT);
            let widest = self.lines.iter().map(|l| ctx.fonts.width(Weight::Regular, l, TYPE)).fold(0.0, f32::max);
            let (w, h) = ((widest + LEFT + RIGHT).ceil(), self.lines.len().max(1) as f32 * LINE + EDGES);
            self.area = Area::new((room.x + (room.w - w) / 2.0).round(), room.y + room.h - h, w, h);
            self.swapped = self.slide.at > 0.05;
            (self.number, self.bad, self.slide) = (Some(n.number), n.bad, Spring::default());
        }
        let target = if wanted.is_some() { 1.0 } else { 0.0 };
        // Уходит без перелёта: пружинить за краем незачем.
        let (time, bounce) = if wanted.is_some() { (0.42, ctx.preset.motion.bounce * 0.5) } else { (0.30, 0.0) };
        self.slide.follow(target, ctx.info.step, time, bounce, 0.004) | fresh.is_some()
    }

    pub fn draw(&self, cv: &mut Canvas, pal: Palette) {
        let (t, a) = (self.slide.at, self.area);
        cv.layer(a.inset(-SHADE), (0.0, RISE * (1.0 - t)), t.clamp(0.0, 1.0), |cv| {
            cv.shadow(a, 13.0, 11.0, 0.2);
            cv.rect(a.inset(-1.0), 14.0, pal.text.mix(pal.background, 0.72), 1.0);
            cv.rect(a, 13.0, pal.background.mix(pal.text, 0.07), 1.0);
            let (cx, cy) = (a.x + 23.0, a.y + (EDGES + LINE) / 2.0);
            let back = if self.bad { RED } else { pal.accent };
            cv.circle(cx, cy, 10.0, back, 1.0);
            if self.bad {
                cv.centered("!", cx, cy, 13.0, Weight::Bold, Rgb(255, 255, 255), 1.0);
            } else {
                cv.icon("check", cx, cy, 14.0, readable(back), 1.0);
            }
            for (i, line) in self.lines.iter().enumerate() {
                cv.text(line, a.x + LEFT, a.y + EDGES / 2.0 + i as f32 * LINE + 14.0, TYPE, Weight::Regular, pal.text, 1.0);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::Apps;
    use crate::block::{Info, Notice};
    use crate::preset::Preset;

    const ROOM: Area = Area { x: 212.0, y: 66.0, w: 646.0, h: 574.0 };

    fn told(text: &str, number: u32) -> Info {
        Info { notice: Some(Notice { text: text.into(), bad: false, number }), step: 1.0 / 75.0, ..Default::default() }
    }

    /// Сколько кадров подряд сообщение просит перерисовать; самое большее 300.
    fn frames(t: &mut Toast, fonts: &Fonts, info: &Info) -> usize {
        let (preset, apps) = (Preset::default(), Apps::default());
        let ctx = Ctx { screen: ROOM, info, palette: Palette::default(), preset: &preset, apps: &apps, fonts };
        (0..300).take_while(|_| t.follow(&ctx, ROOM)).count()
    }

    #[test]
    fn it_slides_in_stays_and_leaves() {
        let fonts = Fonts::load().unwrap();
        let mut t = Toast::default();
        assert_eq!((frames(&mut t, &fonts, &Info { step: 0.013, ..Default::default() }), t.area()), (0, None));
        let info = told("Saved", 1);
        let n = frames(&mut t, &fonts, &info);
        // От четверти секунды до секунды, и дальше ни одного лишнего кадра.
        assert!((18..75).contains(&n), "{n}");
        assert_eq!((t.slide, frames(&mut t, &fonts, &info)), (Spring::new(1.0), 0));
        let a = t.area().unwrap();
        assert!((a.center().0 - ROOM.center().0).abs() <= 1.0 && a.y + a.h == ROOM.y + ROOM.h && a.w < 140.0, "{a:?}");
        let gone = Info { notice: None, ..info };
        assert!((10..75).contains(&frames(&mut t, &fonts, &gone)));
        assert_eq!((t.area(), frames(&mut t, &fonts, &gone)), (None, 0));
    }

    #[test]
    fn without_motion_it_just_appears() {
        let fonts = Fonts::load().unwrap();
        let mut t = Toast::default();
        let info = Info { step: 0.0, ..told("Saved", 1) };
        assert_eq!((frames(&mut t, &fonts, &info), t.slide.at), (1, 1.0));
        assert_eq!((frames(&mut t, &fonts, &Info { notice: None, ..info }), t.slide.at), (1, 0.0));
    }

    #[test]
    fn a_new_one_replaces_the_old_and_a_click_removes_it() {
        let fonts = Fonts::load().unwrap();
        let mut t = Toast::default();
        frames(&mut t, &fonts, &told("Saved", 1));
        assert!(!t.swapped(), "первое ни на что не ложится");
        // Те же слова второй раз — новое сообщение.
        assert!(frames(&mut t, &fonts, &told("Saved", 2)) > 5);
        assert!(t.swapped() && !t.swapped());
        t.hush();
        assert!(frames(&mut t, &fonts, &told("Saved", 2)) > 5);
        assert_eq!(t.area(), None);
        assert!(frames(&mut t, &fonts, &told("Preset added", 3)) > 5);
        assert!(t.area().is_some());
    }

    #[test]
    fn any_text_fits() {
        let fonts = Fonts::load().unwrap();
        let max = ROOM.w - LEFT - RIGHT;
        let long = "This picture is too big to go with the preset: ".repeat(12);
        let path = format!(r"C:\{}\x.quintex: broken", "very_long_folder".repeat(9));
        for text in ["Saved", "", &long, &path, &"ж".repeat(9000), "one\n\ntwo\tthree", "🌙🌙 \u{202E}abc"] {
            let all = wrap(&fonts, text, max);
            assert!(all.len() <= LINES, "{text}");
            assert!(all.iter().all(|l| fonts.width(Weight::Regular, l, TYPE) <= max + 1.0), "{all:?}");
            assert_eq!(all.last().is_some_and(|l| l.ends_with('…')), text.chars().count() > 300, "{all:?}");
        }
        assert_eq!(wrap(&fonts, "one\n\ntwo\tthree", max), ["one two three"]);
        // Слова не теряются.
        assert_eq!(wrap(&fonts, &long[..300], max).join(" "), long[..300].trim());
        let mut t = Toast::default();
        frames(&mut t, &fonts, &told(&long, 1));
        let a = t.area().unwrap();
        assert!(a.x >= ROOM.x && a.x + a.w <= ROOM.x + ROOM.w && a.h < 110.0, "{a:?}");
    }
}
