//! Картинки для обзора окон: табличка со значком и названием окна и круглая кнопка «закрыть».
//! Обе почти непрозрачные: под ними может оказаться что угодно.

use std::sync::Mutex;

use tiny_skia::Pixmap;

use crate::draw::{glyph, Area, Canvas, Fonts, Weight};
use crate::icon::Icon;
use crate::palette::{Palette, Rgb};
use crate::preset::{Plates, Style};

/// Поле под тень, одинаковое со всех сторон: середина картинки — середина таблички или кнопки.
const ROOM: f32 = 10.0;
const HEIGHT: f32 = 30.0;
const ICON: f32 = 18.0;
const TEXT: f32 = 13.0;
/// От края таблички до текста и от значка до него.
const PAD: f32 = 13.0;
const GAP: f32 = 7.0;
/// Если на текст осталось меньше, хватит одного значка.
const LEAST: f32 = 24.0;
const TINT: f32 = 0.92;
/// Сторона картинки с кнопкой «закрыть» и радиус самой кнопки в покое и под мышью.
const SIDE: f32 = 30.0;
const CROSS: (f32, f32) = (12.0, 13.0);
const RED: Rgb = Rgb(226, 58, 70);

static FAMILY: Mutex<Option<String>> = Mutex::new(None);

/// Шрифт пресета: им же подписаны и окна.
pub fn font(name: Option<&str>) {
    if let Ok(mut family) = FAMILY.lock() {
        *family = name.map(String::from);
    }
}

/// Пустая картинка с такими логическими размерами.
fn blank(w: f32, h: f32, scale: f32) -> Pixmap {
    let side = |v: f32| ((v * scale).round() as u32).clamp(1, 8000);
    Pixmap::new(side(w), side(h)).expect("размер не нулевой")
}

/// Рисуют не только в главном потоке, а делить шрифты между потоками нельзя. Свои у каждого потока: второй текст впятеро быстрее первого.
fn with_fonts(work: impl FnOnce(&Fonts) -> Pixmap) -> Pixmap {
    thread_local!(static FONTS: Option<Fonts> = Fonts::load().ok());
    FONTS.with(|fonts| match fonts {
        Some(fonts) => {
            fonts.set_family(FAMILY.lock().ok().and_then(|f| f.clone()).as_deref());
            work(fonts)
        }
        None => blank(1.0, 1.0, 1.0),
    })
}

fn canvas<'a>(pm: &'a mut Pixmap, scale: f32, fonts: &'a Fonts) -> Canvas<'a> {
    Canvas::new(pm, scale, fonts).styled(Style { plates: Plates::Off, ..Style::default() })
}

/// Табличка с названием окна, не шире `width` вместе с полями под тень; уже самого значка она не станет.
/// Размеры логические, картинка в `scale` раз больше. Подписывать нечем — картинка пустая.
pub fn draw(title: &str, icon: Option<&Pixmap>, palette: Palette, scale: f32, width: f32) -> Pixmap {
    let scale = scale.max(0.1);
    // В заголовках бывают переводы строк.
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() && icon.is_none() {
        return blank(1.0, 1.0, 1.0);
    }
    let before = if icon.is_some() { (HEIGHT - ICON) / 2.0 + ICON + GAP } else { PAD };
    let room = (width - 2.0 * ROOM - before - PAD).max(if icon.is_some() { 0.0 } else { LEAST });
    with_fonts(|fonts| {
        let text = if room >= LEAST { fonts.fit(Weight::Regular, &title, TEXT * scale, room * scale) } else { String::new() };
        let w = if text.is_empty() { HEIGHT } else { before + fonts.width(Weight::Regular, &text, TEXT * scale) / scale + PAD };
        let mut pm = blank(w + 2.0 * ROOM, HEIGHT + 2.0 * ROOM, scale);
        let mut cv = canvas(&mut pm, scale, fonts);
        cv.shift(ROOM);
        let pill = Area::new(0.0, 0.0, w, HEIGHT);
        cv.shadow(pill, HEIGHT / 2.0, 7.0, 0.32);
        cv.glass(pill, HEIGHT / 2.0, palette, TINT);
        if let Some(icon) = icon {
            let at = (HEIGHT - ICON) / 2.0;
            cv.app(Some(&Icon::new(icon.clone())), "", Area::new(at, at, ICON, ICON), palette);
        }
        let ink = cv.ink(pill, palette, TINT);
        cv.text(&text, before, HEIGHT / 2.0 + 4.6, TEXT, Weight::Regular, ink.text, 1.0);
        pm
    })
}

/// Круглая кнопка «закрыть»; `hot` — под мышью. Обе картинки одного размера: одна может проступать сквозь другую.
pub fn cross(palette: Palette, scale: f32, hot: bool) -> Pixmap {
    let scale = scale.max(0.1);
    with_fonts(|fonts| {
        let mut pm = blank(SIDE, SIDE, scale);
        let mut cv = canvas(&mut pm, scale, fonts);
        let (r, middle) = (if hot { CROSS.1 } else { CROSS.0 }, SIDE / 2.0);
        let disc = Area::new(middle - r, middle - r, 2.0 * r, 2.0 * r);
        // Тень уходит вниз на треть своей ширины и должна уместиться целиком.
        cv.shadow(disc, r, (middle - r) / 1.3, 0.35);
        // Капля фона в красном: кнопка остаётся своей на любой теме.
        let back = if hot { Palette { background: RED.mix(palette.background, 0.08), text: Rgb(255, 255, 255), ..palette } } else { palette };
        cv.glass(disc, r, back, TINT);
        let ink = if hot { back } else { cv.ink(disc, palette, TINT) };
        cv.glyph(glyph::CLOSE, middle, middle, 10.0, ink.text, 1.0);
        pm
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::contrast;
    use tiny_skia::Color;

    const LIGHT: Palette = Palette { background: Rgb(240, 241, 246), accent: Rgb(0, 122, 255), accent2: Rgb(255, 95, 109), text: Rgb(24, 24, 30), muted: Rgb(120, 120, 130) };
    const TITLE: &str = "Quarterly report — final (2).docx — Word";

    fn palettes() -> [Palette; 3] {
        // У последней текст с фоном сливаются: такое пользователь может выбрать сам.
        [Palette::default(), LIGHT, Palette { text: Rgb(70, 60, 80), background: Rgb(40, 40, 50), ..Palette::default() }]
    }

    fn icon() -> Pixmap {
        let mut pm = Pixmap::new(96, 96).unwrap();
        pm.fill(Color::from_rgba8(40, 130, 240, 255));
        pm
    }

    /// Цвет точки, если картинку положить на сплошной фон.
    fn over(pm: &Pixmap, x: u32, y: u32, back: Rgb) -> Rgb {
        let p = pm.pixel(x, y).unwrap();
        let on = |c: u8, b: u8| (c as u32 + b as u32 * (255 - p.alpha() as u32) / 255).min(255) as u8;
        Rgb(on(p.red(), back.0), on(p.green(), back.1), on(p.blue(), back.2))
    }

    /// Лучший контраст с фоном таблички среди точек `xs`: это и есть толщина буквы или крестика.
    fn seen(pm: &Pixmap, xs: std::ops::Range<u32>, back: Rgb) -> f32 {
        let middle = pm.height() / 2;
        let plate = over(pm, xs.end, middle, back);
        xs.flat_map(|x| (middle - 5..middle + 5).map(move |y| (x, y))).map(|(x, y)| contrast(over(pm, x, y, back), plate)).fold(1.0, f32::max)
    }

    #[test]
    fn a_label_is_as_wide_as_its_title_but_never_wider_than_asked() {
        for scale in [1.0, 1.25, 2.0] {
            let of = |title: &str, width: f32| draw(title, Some(&icon()), Palette::default(), scale, width);
            let (short, long) = (of("Mail", 400.0), of(TITLE, 4000.0));
            assert!(short.width() < long.width() && (long.width() as f32) < 420.0 * scale, "{} {}", short.width(), long.width());
            assert_eq!(short.height() as f32, ((HEIGHT + 2.0 * ROOM) * scale).round());
            for width in [110.0, 160.0, 240.0] {
                let cut = of(TITLE, width).width() as f32;
                assert!(cut <= width * scale + 0.5 && cut > width * scale * 0.75, "{scale} {width} {cut}");
            }
            // На текст места нет: остаётся значок в кружке.
            let tiny = of(TITLE, 20.0);
            assert_eq!((tiny.width(), tiny.height()), (short.height(), short.height()));
        }
        // Перевод строки не растягивает и не ломает табличку.
        assert!(draw(" a\r\n\tb ", None, LIGHT, 1.0, 300.0).width().abs_diff(draw("a b", None, LIGHT, 1.0, 300.0).width()) < 10);
        for title in ["", "  \n"] {
            assert!(draw(title, None, LIGHT, 1.0, 300.0).data().iter().all(|v| *v == 0));
        }
        for width in [f32::NAN, -5.0, 0.0, f32::INFINITY] {
            assert!((20..100).contains(&draw("a", None, LIGHT, 1.0, width).width()), "{width}");
        }
    }

    #[test]
    fn labels_use_the_font_of_the_preset() {
        // Общий для всех потоков, поэтому остальные проверки от шрифта зависеть не должны.
        let wide = || draw(TITLE, None, LIGHT, 1.0, 900.0).width();
        let plain = wide();
        font(Some("Consolas"));
        let mono = wide();
        font(Some("Нет такого шрифта"));
        let unknown = wide();
        font(None);
        assert!(mono > plain + 10 && unknown == plain, "{mono} {plain} {unknown}");
    }

    #[test]
    fn titles_and_the_cross_are_readable_on_any_picture() {
        for pal in palettes() {
            for back in [Rgb(0, 0, 0), Rgb(255, 255, 255), Rgb(128, 128, 128), Rgb(255, 40, 40), Rgb(20, 60, 220), pal.text] {
                let label = draw(TITLE, None, pal, 1.0, 900.0);
                let text = (ROOM + PAD) as u32..label.width() - (ROOM + PAD) as u32 + 4;
                assert!(seen(&label, text, back) > 4.5, "{pal:?} {back:?}");
                for hot in [false, true] {
                    let button = cross(pal, 1.0, hot);
                    let middle = button.width() / 2;
                    assert!(seen(&button, middle - 5..middle + 7, back) > 3.0, "{pal:?} {back:?} {hot}");
                }
            }
        }
    }

    #[test]
    fn both_crosses_are_one_size_and_differ() {
        for scale in [1.0, 1.5] {
            let (calm, hot) = (cross(LIGHT, scale, false), cross(LIGHT, scale, true));
            assert!([calm.width(), calm.height(), hot.width(), hot.height()].iter().all(|v| *v as f32 == SIDE * scale));
            assert!(calm.data() != hot.data());
            for pm in [&calm, &hot, &draw(TITLE, Some(&icon()), LIGHT, scale, 300.0)] {
                // Предумноженная прозрачность, а тень не обрывается на краю.
                assert!(pm.data().chunks_exact(4).all(|p| p[..3].iter().all(|c| *c <= p[3])));
                let last = pm.width() - 1;
                assert!((0..pm.height()).all(|y| pm.pixel(0, y).unwrap().alpha() < 12 && pm.pixel(last, y).unwrap().alpha() < 12));
            }
        }
    }

    #[test]
    fn labels_are_quick() {
        let started = std::time::Instant::now();
        draw(TITLE, None, LIGHT, 1.0, 900.0);
        let first = started.elapsed();
        let started = std::time::Instant::now();
        for i in 0..20 {
            draw(&format!("{i} {TITLE}"), Some(&icon()), LIGHT, 1.0, 300.0);
        }
        let each = started.elapsed() / 20;
        println!("первая {first:.1?}, остальные {each:.1?}");
        // Рядом работают другие проверки, поэтому с большим запасом.
        assert!(each.as_millis() < 200, "{each:?}");
    }

    /// Рисует таблички в папку: `QUINTEX_LOOK=<папка> cargo test --profile fast --offline label::tests::look -- --ignored`.
    #[test]
    #[ignore]
    fn look() {
        let Some(folder) = std::env::var_os("QUINTEX_LOOK") else { return };
        let mut out = Pixmap::new(1500, 780).unwrap();
        let backs = [Rgb(255, 255, 255), Rgb(12, 12, 16), Rgb(190, 90, 60), Rgb(70, 130, 200)];
        let fonts = Fonts::load().unwrap();
        for (column, back) in backs.into_iter().enumerate() {
            let left = 375.0 * column as f32;
            let mut cv = Canvas::new(&mut out, 1.0, &fonts);
            cv.rect(Area::new(left, 0.0, 375.0, 780.0), 0.0, back, 1.0);
            // Пёстрая картинка под табличками: строки, как в документе.
            for k in 0..60 {
                cv.rect(Area::new(left + 180.0, k as f32 * 13.0, 175.0 - (k * 37 % 90) as f32, 7.0), 0.0, back.mix(Rgb(255 - back.0, 255 - back.1, 255 - back.2), 0.8), 1.0);
            }
            for (row, pal) in palettes().into_iter().enumerate() {
                let mut y = 8 + row as i32 * 258;
                let mut put = |pm: &Pixmap, x: i32, y: i32| out.draw_pixmap(left as i32 + x, y, pm.as_ref(), &Default::default(), Default::default(), None);
                for (title, own, scale, width) in [("Mail", true, 1.0, 290.0), (TITLE, true, 1.0, 290.0), ("Без значка", false, 1.0, 290.0), (TITLE, true, 1.5, 200.0)] {
                    let pm = draw(title, own.then(icon).as_ref(), pal, scale, width);
                    put(&pm, 8, y);
                    y += pm.height() as i32 + 2;
                }
                for (k, (hot, scale)) in [(false, 1.0), (true, 1.0), (false, 1.5), (true, 1.5)].into_iter().enumerate() {
                    put(&cross(pal, scale, hot), 310, y - 210 + k as i32 * 48);
                }
            }
        }
        out.save_png(std::path::Path::new(&folder).join("label.png")).unwrap();
    }
}
