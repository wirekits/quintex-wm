//! Палитра из обоев: самый заметный насыщенный оттенок становится акцентом,
//! фон и текст подкрашиваются им же.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub fn from_hex(s: &str) -> Option<Self> {
        let s = s.strip_prefix('#')?;
        if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let v = u32::from_str_radix(s, 16).ok()?;
        Some(Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
    }

    /// Смесь: 0 — этот цвет, 1 — другой.
    pub fn mix(self, other: Rgb, t: f32) -> Rgb {
        let f = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Rgb(f(self.0, other.0), f(self.1, other.1), f(self.2, other.2))
    }

    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }

    /// Тот же цвет с повёрнутым оттенком.
    pub fn turned(self, degrees: f32) -> Rgb {
        let (h, s, l) = self.to_hsl();
        Rgb::from_hsl(h + degrees, s, l)
    }

    /// (оттенок 0..360, насыщенность 0..1, светлота 0..1)
    pub fn to_hsl(self) -> (f32, f32, f32) {
        let (r, g, b) = (self.0 as f32 / 255.0, self.1 as f32 / 255.0, self.2 as f32 / 255.0);
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let l = (max + min) / 2.0;
        let d = max - min;
        if d < f32::EPSILON {
            return (0.0, 0.0, l);
        }
        let s = d / (1.0 - (2.0 * l - 1.0).abs());
        let h = if max == r {
            ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        (h * 60.0, s.min(1.0), l)
    }

    pub fn from_hsl(h: f32, s: f32, l: f32) -> Self {
        let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
        let h = h.rem_euclid(360.0) / 60.0;
        let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
        let (r, g, b) = match h as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        let m = l - c / 2.0;
        let f = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
        Rgb(f(r), f(g), f(b))
    }
}

pub fn luminance(c: Rgb) -> f32 {
    let f = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * f(c.0) + 0.7152 * f(c.1) + 0.0722 * f(c.2)
}

pub fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Тёмный или белый — что лучше читается на `back`.
pub fn readable(back: Rgb) -> Rgb {
    let (dark, light) = (Rgb(16, 16, 20), Rgb(255, 255, 255));
    if contrast(dark, back) > contrast(light, back) {
        dark
    } else {
        light
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub background: Rgb,
    pub accent: Rgb,
    /// Второй цвет градиентов.
    pub accent2: Rgb,
    pub text: Rgb,
    pub muted: Rgb,
}

impl Palette {
    fn from_hue(hue: f32, saturation: f32) -> Self {
        Palette {
            background: Rgb::from_hsl(hue, saturation * 0.35, 0.08),
            accent: Rgb::from_hsl(hue, saturation.clamp(0.0, 0.9), 0.66),
            accent2: Rgb::from_hsl(hue + 45.0, saturation.clamp(0.0, 0.9), 0.66),
            text: Rgb::from_hsl(hue, saturation * 0.25, 0.95),
            muted: Rgb::from_hsl(hue, saturation * 0.2, 0.62),
        }
    }

    pub fn from_pixels(pixels: impl Iterator<Item = Rgb>) -> Self {
        const BINS: usize = 24;
        let mut weight = [0.0f32; BINS];
        let mut hue = [0.0f32; BINS];
        let mut sat = [0.0f32; BINS];
        let mut total = 0usize;
        for p in pixels {
            total += 1;
            let (h, s, l) = p.to_hsl();
            // Почти чёрные, белые и серые пиксели оттенка не несут.
            if s < 0.2 || !(0.12..=0.9).contains(&l) {
                continue;
            }
            let w = s * (1.0 - (l - 0.55).abs());
            let i = ((h / 360.0 * BINS as f32) as usize).min(BINS - 1);
            weight[i] += w;
            hue[i] += h * w;
            sat[i] += s * w;
        }
        let best = (0..BINS).max_by(|&a, &b| weight[a].total_cmp(&weight[b])).unwrap_or(0);
        // Серые обои (цвета меньше 0.3% картинки): нейтральная тема.
        if weight[best] <= total as f32 * 0.003 {
            return Palette::from_hue(0.0, 0.0);
        }
        Palette::from_hue(hue[best] / weight[best], (sat[best] / weight[best]).max(0.55))
    }
}

impl Default for Palette {
    fn default() -> Self {
        Palette::from_hue(265.0, 0.7)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsl_roundtrip() {
        for c in [Rgb(255, 0, 0), Rgb(12, 200, 99), Rgb(40, 40, 40), Rgb(250, 250, 250)] {
            let (h, s, l) = c.to_hsl();
            let back = Rgb::from_hsl(h, s, l);
            assert!((back.0 as i32 - c.0 as i32).abs() <= 1, "{c:?} {back:?}");
            assert!((back.1 as i32 - c.1 as i32).abs() <= 1, "{c:?} {back:?}");
            assert!((back.2 as i32 - c.2 as i32).abs() <= 1, "{c:?} {back:?}");
        }
    }

    #[test]
    fn colourful_minority_beats_grey_majority() {
        let pixels = std::iter::repeat(Rgb(60, 60, 60)).take(900).chain(std::iter::repeat(Rgb(20, 90, 220)).take(100));
        let (h, s, _) = Palette::from_pixels(pixels).accent.to_hsl();
        assert!((200.0..240.0).contains(&h) && s > 0.5, "{h} {s}");
    }

    #[test]
    fn grey_wallpaper_gives_neutral_theme() {
        let p = Palette::from_pixels(std::iter::repeat(Rgb(128, 128, 128)).take(100));
        assert_eq!(p.accent.to_hsl().1, 0.0);
    }

    #[test]
    fn hex() {
        assert_eq!(Rgb::from_hex("#ff4fa3"), Some(Rgb(255, 79, 163)));
        assert_eq!(Rgb::from_hex("ff4fa3"), None);
        assert_eq!(Rgb::from_hex("#+f4fa3"), None);
    }
}
