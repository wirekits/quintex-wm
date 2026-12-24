//! Шестнадцать цветов терминала из пяти цветов палитры: обычные оттенки, сдвинутые к акценту
//! и доведённые до читаемости на фоне палитры.

use crate::palette::{contrast, Palette, Rgb};

const BLACK: Rgb = Rgb(0, 0, 0);
const WHITE: Rgb = Rgb(255, 255, 255);

/// Красный, зелёный, жёлтый, синий, пурпурный, голубой — в порядке терминала.
const HUES: [f32; 6] = [0.0, 130.0, 45.0, 217.0, 295.0, 180.0];

/// Меньше этого обычный текст читается с трудом (WCAG AA); запас — на округление.
const READABLE: f32 = 4.6;
/// Основной текст и яркие цвета заметнее: иначе под выделение не остаётся места.
const CLEAR: f32 = 7.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scheme {
    pub background: Rgb,
    pub foreground: Rgb,
    pub cursor: Rgb,
    pub selection: Rgb,
    /// Чёрный, шесть оттенков, белый. На светлом фоне «чёрный» светлый, а «белый» тёмный:
    /// программы пишут белым обычный текст, и он обязан быть виден.
    pub normal: [Rgb; 8],
    pub bright: [Rgb; 8],
}

/// Кратчайший поворот от одного оттенка к другому, -180..180.
fn turn(from: f32, to: f32) -> f32 {
    (to - from + 180.0).rem_euclid(360.0) - 180.0
}

/// Уводит цвет к `far`, пока он не станет заметен на `back`.
fn lift(c: Rgb, far: Rgb, back: Rgb, need: f32) -> Rgb {
    (0..=20).map(|i| c.mix(far, i as f32 / 20.0)).find(|c| contrast(*c, back) >= need).unwrap_or(far)
}

/// Оттенок нужной заметности: светлота растёт (или падает) от `light`, пока не хватит.
fn legible(hue: f32, saturation: f32, light: f32, dark: bool, back: Rgb, need: f32) -> Rgb {
    let step = if dark { 0.01 } else { -0.01 };
    let mut l = light;
    loop {
        let c = Rgb::from_hsl(hue, saturation, l.clamp(0.0, 1.0));
        if contrast(c, back) >= need || !(0.0..=1.0).contains(&l) {
            return c;
        }
        l += step;
    }
}

impl Scheme {
    pub fn of(p: Palette) -> Self {
        let dark = contrast(p.background, WHITE) > contrast(p.background, BLACK);
        let (near, far) = if dark { (BLACK, WHITE) } else { (WHITE, BLACK) };
        // На среднем сером не хватит места шести разным оттенкам: такой фон уводим к краю.
        let background = lift(p.background, near, far, 12.0);

        let (hue, saturation, _) = p.accent.to_hsl();
        let grey = saturation < 0.08;
        let nearest = HUES.into_iter().min_by(|a, b| turn(*a, hue).abs().total_cmp(&turn(*b, hue).abs()));
        // Ближайший к акценту оттенок почти сливается с ним, остальные лишь тянутся следом.
        let hues = HUES.map(|h| match turn(h, hue) {
            _ if grey => h,
            t if Some(h) == nearest => h + t.clamp(-10.0, 10.0),
            t => h + (t * 0.1).clamp(-8.0, 8.0),
        });
        let saturation = 0.38 + 0.42 * saturation;
        let foreground = lift(p.text, far, background, CLEAR);
        let cursor = lift(p.accent, far, background, 3.0);
        let row = |light: f32, need: f32, ends: [Rgb; 2]| {
            let c = hues.map(|h| legible(h, saturation, light, dark, background, need));
            [ends[0], c[0], c[1], c[2], c[3], c[4], c[5], ends[1]]
        };
        let (soft, vivid) = if dark { (0.60, 0.74) } else { (0.42, 0.30) };
        Scheme {
            background,
            foreground,
            cursor,
            // Выделенный текст остаётся читаемым.
            selection: lift(background.mix(cursor, 0.35), background, foreground, READABLE),
            normal: row(soft, READABLE, [background.mix(foreground, 0.1), lift(foreground.mix(background, 0.15), far, background, READABLE)]),
            bright: row(vivid, CLEAR, [lift(p.muted, far, background, READABLE), foreground.mix(far, 0.5)]),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::preset::{Preset, SHIPPED};

    /// Палитры поставляемых пресетов, светлые, серые и нарочно неудобные.
    pub fn palettes() -> Vec<(String, Palette)> {
        let own = |[background, accent, text]: [&str; 3]| {
            let hex = |s| Rgb::from_hex(s).unwrap();
            let (b, a, t) = (hex(background), hex(accent), hex(text));
            Palette { background: b, accent: a, accent2: a.turned(45.0), text: t, muted: t.mix(b, 0.36) }
        };
        let extra = [
            ("Latte", ["#eff1f5", "#8839ef", "#4c4f69"]),
            ("Paper", ["#fdf6e3", "#268bd2", "#657b83"]),
            ("Snow", ["#ffffff", "#ffe14d", "#222222"]),
            ("Nord", ["#2e3440", "#88c0d0", "#eceff4"]),
            ("Mono", ["#111111", "#ffffff", "#f2f2f2"]),
            ("Mid grey", ["#777777", "#ff0000", "#808080"]),
            ("Mid blue", ["#3a6ea5", "#0000ff", "#3a6ea5"]),
            ("Black on black", ["#000000", "#000000", "#000000"]),
            ("White on white", ["#ffffff", "#ffffff", "#ffffff"]),
        ];
        let mut all: Vec<_> = extra.map(|(n, c)| (n.to_string(), own(c))).into();
        for (name, source) in SHIPPED {
            // Без своих цветов пресет берёт их из обоев: пробуем и их.
            for base in [Palette::default(), Palette::from_pixels([Rgb(230, 60, 140)].into_iter()), Palette::from_pixels([Rgb(128, 128, 128)].into_iter())] {
                all.push((name.to_string(), Preset::parse(source).unwrap().palette(base)));
            }
        }
        all.extend((0..72).map(|i| (format!("hue {}", i * 5), own([if i % 2 == 0 { "#14161a" } else { "#f4f2ee" }, &Rgb::from_hsl(i as f32 * 5.0, 0.9, 0.5).hex(), "#888888"]))));
        all
    }

    #[test]
    fn every_text_colour_is_readable() {
        for (name, p) in palettes() {
            let s = Scheme::of(p);
            let texts = s.normal[1..].iter().chain(&s.bright).chain([&s.foreground]);
            for c in texts {
                assert!(contrast(*c, s.background) >= 4.5, "{name}: {} on {}", c.hex(), s.background.hex());
            }
            assert!(contrast(s.foreground, s.selection) >= 4.5, "{name}: selection {}", s.selection.hex());
            let (a, b) = (s.selection, s.background);
            let seen = [(a.0, b.0), (a.1, b.1), (a.2, b.2)].into_iter().any(|(x, y)| x.abs_diff(y) >= 16);
            assert!(seen, "{name}: selection {} is lost on {}", a.hex(), b.hex());
            assert!(contrast(s.cursor, s.background) >= 3.0, "{name}: cursor {}", s.cursor.hex());
            // Пара «белым по чёрному» и наоборот — пункты меню в консольных программах.
            assert!(contrast(s.normal[0], s.normal[7]) >= 4.0 && contrast(s.normal[0], s.bright[7]) >= 4.5, "{name}: {s:?}");
        }
    }

    #[test]
    fn hues_stay_distinct_and_recognisable() {
        for (name, p) in palettes() {
            let s = Scheme::of(p);
            for row in [&s.normal, &s.bright] {
                let hues: Vec<f32> = row[1..7].iter().map(|c| c.to_hsl().0).collect();
                for i in 0..6 {
                    assert!(turn(HUES[i], hues[i]).abs() < 16.0, "{name}: {} is not colour {i}", row[i + 1].hex());
                    for j in 0..i {
                        assert!(turn(hues[i], hues[j]).abs() >= 22.0, "{name}: {} and {}", row[i + 1].hex(), row[j + 1].hex());
                    }
                }
            }
            for i in 1..7 {
                assert_ne!(s.normal[i], s.bright[i], "{name}");
            }
        }
    }

    #[test]
    fn colours_lean_towards_the_accent() {
        let with = |accent| Scheme::of(Palette { accent: Rgb::from_hex(accent).unwrap(), ..Palette::default() });
        let (warm, cold) = (with("#ff9a3c"), with("#3c9aff"));
        // Красный под рыжим акцентом рыжеет, под синим — розовеет.
        assert!(turn(0.0, warm.normal[1].to_hsl().0) > 1.0 && turn(0.0, cold.normal[1].to_hsl().0) < -1.0);
        assert!(with("#ffffff").normal[1].to_hsl().1 < warm.normal[1].to_hsl().1);
    }

    #[test]
    fn chosen_colours_are_kept_when_they_read_well() {
        let p = Preset::parse(SHIPPED[5].1).unwrap().palette(Palette::default());
        let s = Scheme::of(p);
        assert_eq!((s.background, s.foreground, s.cursor), (p.background, p.text, p.accent));
    }
}
