//! Иконка приложения, приведённая к общему виду: без пустых полей, с уменьшенными копиями.

use std::cell::RefCell;
use std::sync::Arc;

use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

use crate::palette::Rgb;

/// Как перекрасить иконку.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dye {
    Grey,
    /// Тени, середина и свет по яркости исходной картинки.
    Tones(Rgb, Rgb, Rgb),
}

impl Dye {
    fn apply(self, c: Rgb) -> Rgb {
        let l = (0.299 * c.0 as f32 + 0.587 * c.1 as f32 + 0.114 * c.2 as f32) / 255.0;
        match self {
            Dye::Grey => Rgb(0, 0, 0).mix(Rgb(255, 255, 255), l),
            Dye::Tones(dark, mid, _) if l < 0.5 => dark.mix(mid, l * 2.0),
            Dye::Tones(_, mid, light) => mid.mix(light, l * 2.0 - 1.0),
        }
    }
}

pub struct Icon {
    /// От большой к маленькой, каждая вдвое меньше.
    mips: Vec<Pixmap>,
    /// Последние перекрашенные копии: (цвет, ширина исходной, картинка).
    dyed: RefCell<Vec<(Dye, u32, Arc<Pixmap>)>>,
    /// Картинка сама сплошной квадрат: её кладём во всю плитку.
    pub bleed: bool,
    /// Взят мелким: для крупного места его надо брать заново.
    pub small: bool,
}

/// Границы видимой части: (x, y, ширина, высота).
fn ink(pm: &Pixmap) -> Option<(u32, u32, u32, u32)> {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for (i, p) in pm.pixels().iter().enumerate() {
        if p.alpha() > 20 {
            let (x, y) = (i as u32 % pm.width(), i as u32 / pm.width());
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    (x1 > 0).then(|| (x0, y0, x1 - x0, y1 - y0))
}

/// Windows рисует мелкую иконку посреди большой пустой рамки.
pub fn framed(pm: &Pixmap) -> bool {
    let (w, h) = (pm.width(), pm.height());
    if w < 24 || h < 24 {
        return false;
    }
    let ring = |d: u32| {
        let along = (d..w - d).flat_map(move |x| [(x, d), (x, h - 1 - d)]);
        along.chain((d..h - d).flat_map(move |y| [(d, y), (w - 1 - d, y)]))
    };
    let alpha = |(x, y): (u32, u32)| pm.pixel(x, y).map_or(0, |p| p.alpha());
    let border = (0..3).any(|d| ring(d).filter(|&p| alpha(p) > 0).count() * 10 > ring(d).count() * 9);
    border && ring(5).all(|p| alpha(p) == 0)
}

impl Icon {
    pub fn new(source: Pixmap) -> Self {
        Self::made(source, 56)
    }

    /// Значок, взятый мелким: сплошной квадрат узнаём и в этом размере.
    pub fn small(source: Pixmap) -> Self {
        Self { small: true, ..Self::made(source, 48) }
    }

    fn made(source: Pixmap, solid_from: u32) -> Self {
        let square = Self::crop(&source).unwrap_or(source);
        let solid = square.pixels().iter().filter(|p| p.alpha() > 200).count();
        let bleed = square.width() >= solid_from && solid as f32 > 0.88 * (square.width() * square.height()) as f32;
        let mut mips = vec![square];
        while let Some(last) = mips.last().filter(|m| m.width() >= 48) {
            let Some(half) = Self::half(last) else { break };
            mips.push(half);
        }
        Self { mips, dyed: RefCell::default(), bleed, small: false }
    }

    /// Квадрат вокруг видимой части.
    fn crop(pm: &Pixmap) -> Option<Pixmap> {
        let (x, y, w, h) = ink(pm)?;
        let side = w.max(h);
        let mut out = Pixmap::new(side, side)?;
        let (dx, dy) = ((side - w) as i32 / 2 - x as i32, (side - h) as i32 / 2 - y as i32);
        out.draw_pixmap(dx, dy, pm.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        Some(out)
    }

    fn half(pm: &Pixmap) -> Option<Pixmap> {
        let side = pm.width() / 2;
        let mut out = Pixmap::new(side, side)?;
        let t = Transform::from_scale(side as f32 / pm.width() as f32, side as f32 / pm.height() as f32);
        let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
        out.draw_pixmap(0, 0, pm.as_ref(), &paint, t, None);
        Some(out)
    }

    /// Самая маленькая копия, которую не придётся растягивать.
    pub fn at(&self, pixels: f32) -> &Pixmap {
        self.mips.iter().rev().find(|m| m.width() as f32 >= pixels).unwrap_or(&self.mips[0])
    }

    pub fn dyed(&self, dye: Dye, pixels: f32) -> Arc<Pixmap> {
        let source = self.at(pixels);
        let mut cache = self.dyed.borrow_mut();
        if let Some((.., ready)) = cache.iter().find(|(d, w, _)| *d == dye && *w == source.width()) {
            return ready.clone();
        }
        let mut out = source.clone();
        for p in out.pixels_mut() {
            let plain = p.demultiply();
            let c = dye.apply(Rgb(plain.red(), plain.green(), plain.blue()));
            *p = tiny_skia::ColorU8::from_rgba(c.0, c.1, c.2, p.alpha()).premultiply();
        }
        let out = Arc::new(out);
        if cache.len() >= 6 {
            cache.remove(0);
        }
        cache.push((dye, source.width(), out.clone()));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::{Color, Paint, Rect};

    fn fill(pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32) {
        let mut p = Paint::default();
        p.set_color(Color::WHITE);
        pm.fill_rect(Rect::from_xywh(x, y, w, h).unwrap(), &p, Transform::identity(), None);
    }

    #[test]
    fn margins_are_trimmed_to_square() {
        let mut pm = Pixmap::new(96, 96).unwrap();
        fill(&mut pm, 20.0, 30.0, 60.0, 30.0);
        let icon = Icon::new(pm);
        assert_eq!((icon.at(500.0).width(), icon.at(500.0).height()), (60, 60));
        assert!(!icon.bleed);
        assert_eq!(icon.at(28.0).width(), 30);
    }

    #[test]
    fn dye_keeps_shape_and_is_cached() {
        let mut pm = Pixmap::new(96, 96).unwrap();
        fill(&mut pm, 20.0, 20.0, 40.0, 40.0);
        let icon = Icon::new(pm);
        let dye = Dye::Tones(Rgb(0, 0, 0), Rgb(200, 0, 0), Rgb(255, 200, 200));
        let a = icon.dyed(dye, 40.0);
        let p = a.pixel(20, 20).unwrap();
        assert_eq!((p.red(), p.green(), p.blue(), p.alpha()), (255, 200, 200, 255));
        assert!(Arc::ptr_eq(&a, &icon.dyed(dye, 40.0)));
    }

    #[test]
    fn solid_square_bleeds() {
        let mut pm = Pixmap::new(96, 96).unwrap();
        fill(&mut pm, 4.0, 4.0, 88.0, 88.0);
        assert!(Icon::new(pm).bleed);
    }

    #[test]
    fn detects_shell_frame() {
        let mut pm = Pixmap::new(96, 96).unwrap();
        for (x, y, w, h) in [(0.0, 0.0, 96.0, 1.0), (0.0, 95.0, 96.0, 1.0), (0.0, 0.0, 1.0, 96.0), (95.0, 0.0, 1.0, 96.0)] {
            fill(&mut pm, x, y, w, h);
        }
        fill(&mut pm, 32.0, 32.0, 32.0, 32.0);
        assert!(framed(&pm));
        let mut plain = Pixmap::new(96, 96).unwrap();
        fill(&mut plain, 0.0, 0.0, 96.0, 96.0);
        assert!(!framed(&plain));
    }
}
