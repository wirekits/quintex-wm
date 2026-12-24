//! Текст средствами Windows (DirectWrite): кернинг, подбор шрифта для иероглифов и эмодзи.
//! Готовые строки кешируются картинками.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use tiny_skia::{IntSize, Pixmap};
use windows::core::{w, Result, HSTRING};
use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};

use crate::palette::Rgb;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Weight {
    Thin,
    Regular,
    Bold,
    Heavy,
    /// Значки Segoe Fluent Icons.
    Glyph,
}

/// Поля вокруг строки, чтобы не срезать выносные части букв.
const PAD: u32 = 4;
const CACHE: usize = 1500;

pub struct Run {
    /// Premultiplied RGBA.
    pub pixels: Pixmap,
    /// От верха картинки до линии письма.
    pub baseline: i32,
    /// Центр закрашенной части.
    pub center: (f32, f32),
}

/// Номер семейства в `Fonts::faces`.
type Face = u16;
type RunKey = (Face, Weight, u32, Rgb, String);

pub struct Fonts {
    write: IDWriteFactory,
    d2d: ID2D1Factory,
    wic: IWICImagingFactory,
    /// Первое — из пресета, остальные — свои у виджетов; пустая строка — системный шрифт.
    faces: RefCell<Vec<String>>,
    face: Cell<Face>,
    glyphs: &'static str,
    variable: bool,
    formats: RefCell<HashMap<(Face, Weight, u32), IDWriteTextFormat>>,
    widths: RefCell<HashMap<(Face, Weight, u32, String), f32>>,
    runs: RefCell<HashMap<RunKey, Option<Rc<Run>>>>,
    revision: Cell<u32>,
}

/// Самые ходовые: стрелки в редакторе листают сначала их.
const FAVOURITES: [&str; 16] = [
    "Segoe UI", "Bahnschrift", "Inter", "Calibri", "Trebuchet MS", "Verdana", "Georgia", "Sitka Text", "Cascadia Mono",
    "Cascadia Code", "JetBrains Mono", "FiraCode Nerd Font", "Consolas", "Segoe Print", "Comic Sans MS", "Impact",
];

unsafe fn families(write: &IDWriteFactory) -> Result<Vec<String>> {
    let mut all = None;
    write.GetSystemFontCollection(&mut all, false)?;
    let mut out = Vec::new();
    let Some(all) = all else { return Ok(out) };
    for i in 0..all.GetFontFamilyCount() {
        let names = all.GetFontFamily(i)?.GetFamilyNames()?;
        let (mut at, mut found) = (0, BOOL(0));
        names.FindLocaleName(w!("en-us"), &mut at, &mut found)?;
        let at = if found.as_bool() { at } else { 0 };
        let mut name = vec![0u16; names.GetStringLength(at)? as usize + 1];
        names.GetString(at, &mut name)?;
        out.push(String::from_utf16_lossy(&name[..name.len() - 1]));
    }
    Ok(out)
}

/// Все установленные шрифты с буквами: сначала ходовые, дальше по алфавиту.
pub fn available() -> &'static [String] {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        let all = unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).and_then(|w| families(&w)) };
        let mut all = all.unwrap_or_default();
        const SIGNS: [&str; 7] = ["Icons", "Symbol", "Emoji", "Assets", "dings", "Marlett", "Outlook"];
        all.retain(|n| !SIGNS.iter().any(|s| n.contains(s)));
        all.sort_by_key(|n| (FAVOURITES.iter().position(|f| f == n).unwrap_or(FAVOURITES.len()), n.to_lowercase()));
        all.dedup();
        all
    })
}

impl Fonts {
    pub fn load() -> std::result::Result<Self, String> {
        Self::create().map_err(|e| format!("fonts: {e}"))
    }

    fn create() -> Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let has = |name: &str| installed(&write, name);
            let glyphs = if has("Segoe Fluent Icons") { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" };
            let variable = has("Segoe UI Variable Text");
            Ok(Self {
                d2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
                wic: CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?,
                write,
                faces: RefCell::new(vec![String::new()]),
                face: Cell::new(0),
                glyphs,
                variable,
                formats: RefCell::default(),
                widths: RefCell::default(),
                runs: RefCell::default(),
                revision: Cell::new(0),
            })
        }
    }

    /// Шрифт из пресета. Неизвестное имя игнорируем.
    pub fn set_family(&self, name: Option<&str>) {
        let name = name.filter(|n| installed(&self.write, n)).unwrap_or("");
        if self.faces.borrow()[0] != name {
            self.faces.borrow_mut()[0] = name.to_string();
            self.formats.borrow_mut().clear();
            self.widths.borrow_mut().clear();
            self.runs.borrow_mut().clear();
            self.revision.set(self.revision.get() + 1);
        }
    }

    /// Дальше пишем этим шрифтом; None — шрифтом пресета. Возвращает прежний для `restore`.
    pub fn choose(&self, name: Option<&str>) -> Face {
        let to = match name.filter(|n| !n.is_empty()) {
            None => 0,
            Some(name) => {
                let known = self.faces.borrow().iter().skip(1).position(|f| f == name);
                match known {
                    Some(i) => i as Face + 1,
                    None if installed(&self.write, name) => {
                        self.faces.borrow_mut().push(name.to_string());
                        self.faces.borrow().len() as Face - 1
                    }
                    None => 0,
                }
            }
        };
        self.face.replace(to)
    }

    pub fn restore(&self, face: Face) {
        self.face.set(face);
    }

    fn format(&self, weight: Weight, size: f32) -> Result<IDWriteTextFormat> {
        if let Some(f) = self.formats.borrow().get(&(self.face.get(), weight, size.to_bits())) {
            return Ok(f.clone());
        }
        let faces = self.faces.borrow();
        let chosen = &faces[self.face.get() as usize];
        let family = match weight {
            Weight::Glyph => self.glyphs,
            _ if !chosen.is_empty() => chosen.as_str(),
            _ if self.variable && size >= 20.0 => "Segoe UI Variable Display",
            _ if self.variable => "Segoe UI Variable Text",
            _ => "Segoe UI",
        };
        let boldness = match weight {
            Weight::Thin => DWRITE_FONT_WEIGHT_LIGHT,
            Weight::Regular | Weight::Glyph => DWRITE_FONT_WEIGHT_NORMAL,
            Weight::Bold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
            Weight::Heavy => DWRITE_FONT_WEIGHT_BLACK,
        };
        let format = unsafe {
            let f = self.write.CreateTextFormat(
                &HSTRING::from(family),
                None,
                boldness,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("ru-ru"),
            )?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f
        };
        self.formats.borrow_mut().insert((self.face.get(), weight, size.to_bits()), format.clone());
        Ok(format)
    }

    fn layout(&self, weight: Weight, text: &str, size: f32) -> Result<IDWriteTextLayout> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe { self.write.CreateTextLayout(&wide, &self.format(weight, size)?, 100_000.0, 1000.0) }
    }

    pub fn width(&self, weight: Weight, text: &str, size: f32) -> f32 {
        let key = (self.face.get(), weight, size.to_bits(), text.to_string());
        if let Some(w) = self.widths.borrow().get(&key) {
            return *w;
        }
        let mut m = DWRITE_TEXT_METRICS::default();
        let ok = self.layout(weight, text, size).and_then(|l| unsafe { l.GetMetrics(&mut m) });
        let w = if ok.is_ok() { m.widthIncludingTrailingWhitespace } else { 0.0 };
        let mut all = self.widths.borrow_mut();
        if all.len() >= CACHE * 2 {
            all.clear();
        }
        all.insert(key, w);
        w
    }

    /// Обрезает с многоточием под ширину `max`.
    pub fn fit(&self, weight: Weight, text: &str, size: f32, max: f32) -> String {
        if self.width(weight, text, size) <= max {
            return text.to_string();
        }
        let chars: Vec<char> = text.chars().collect();
        let cut = |n: usize| chars[..n].iter().collect::<String>().trim_end().to_string() + "…";
        let (mut low, mut high) = (0, chars.len());
        while low < high {
            let mid = (low + high).div_ceil(2);
            if self.width(weight, &cut(mid), size) <= max {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        cut(low)
    }

    /// Строка картинкой; `size` в физических пикселях.
    pub fn run(&self, weight: Weight, text: &str, size: f32, color: Rgb) -> Option<Rc<Run>> {
        let key = (self.face.get(), weight, size.to_bits(), color, text.to_string());
        if let Some(r) = self.runs.borrow().get(&key) {
            return r.clone();
        }
        let run = self.draw(weight, text, size, color).ok().flatten().map(Rc::new);
        let mut all = self.runs.borrow_mut();
        if all.len() >= CACHE {
            all.clear();
        }
        all.insert(key, run.clone());
        run
    }

    fn draw(&self, weight: Weight, text: &str, size: f32, color: Rgb) -> Result<Option<Run>> {
        let layout = self.layout(weight, text, size)?;
        unsafe {
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            let mut line = [DWRITE_LINE_METRICS::default()];
            let mut lines = 0;
            layout.GetLineMetrics(Some(&mut line), &mut lines)?;
            let w = (m.widthIncludingTrailingWhitespace.ceil() as u32).min(8000) + 2 * PAD;
            let h = (m.height.ceil() as u32).min(1000) + 2 * PAD;

            let bitmap = self.wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let target = self.d2d.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let f = |v: u8| v as f32 / 255.0;
            let ink = D2D1_COLOR_F { r: f(color.0), g: f(color.1), b: f(color.2), a: 1.0 };
            let brush = target.CreateSolidColorBrush(&ink, None)?;
            target.BeginDraw();
            target.Clear(None);
            let at = D2D_POINT_2F { x: PAD as f32, y: PAD as f32 };
            target.DrawTextLayout(at, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            target.EndDraw(None, None)?;

            let mut data = vec![0u8; (w * h * 4) as usize];
            bitmap.CopyPixels(std::ptr::null(), w * 4, &mut data)?;
            let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
            for (i, p) in data.chunks_exact_mut(4).enumerate() {
                p.swap(0, 2);
                if p[3] > 40 {
                    let (x, y) = (i as u32 % w, i as u32 / w);
                    (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
                }
            }
            if x1 == 0 {
                return Ok(None);
            }
            let Some(pixels) = IntSize::from_wh(w, h).and_then(|s| Pixmap::from_vec(data, s)) else { return Ok(None) };
            let baseline = (PAD as f32 + line[0].baseline).round() as i32;
            Ok(Some(Run { pixels, baseline, center: ((x0 + x1) as f32 / 2.0, (y0 + y1) as f32 / 2.0) }))
        }
    }
}

fn installed(write: &IDWriteFactory, name: &str) -> bool {
    unsafe {
        let mut all = None;
        if write.GetSystemFontCollection(&mut all, false).is_err() {
            return false;
        }
        let (mut index, mut exists) = (0, BOOL(0));
        all.is_some_and(|c| c.FindFamilyName(&HSTRING::from(name), &mut index, &mut exists).is_ok() && exists.as_bool())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_respects_width_and_keeps_short_text() {
        let f = Fonts::load().unwrap();
        assert_eq!(f.fit(Weight::Regular, "Steam", 13.0, 200.0), "Steam");
        let cut = f.fit(Weight::Regular, "Очень длинное название трека", 13.0, 90.0);
        assert!(cut.ends_with('…') && cut.chars().count() > 4 && f.width(Weight::Regular, &cut, 13.0) <= 90.0, "{cut}");
    }

    #[test]
    fn widgets_may_use_their_own_font() {
        let f = Fonts::load().unwrap();
        assert!(available().len() > 10 && available().contains(&"Segoe UI".to_string()));
        let wide = |f: &Fonts| f.width(Weight::Regular, "iiiiii", 40.0);
        let usual = wide(&f);
        let before = f.choose(Some("Consolas"));
        assert!(wide(&f) > usual * 1.3);
        f.restore(before);
        assert_eq!(wide(&f), usual);
        let before = f.choose(Some("Нет такого шрифта"));
        assert_eq!(wide(&f), usual);
        f.restore(before);
    }

    #[test]
    fn runs_have_ink_and_spaces_do_not() {
        let f = Fonts::load().unwrap();
        for text in ["Привет", "日本語", "\u{1F600}"] {
            assert!(f.run(Weight::Regular, text, 16.0, Rgb(255, 255, 255)).is_some(), "{text}");
        }
        assert!(f.run(Weight::Regular, "   ", 16.0, Rgb(255, 255, 255)).is_none());
    }
}
