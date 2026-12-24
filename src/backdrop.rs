//! Что лежит под стеклом: настоящий рабочий стол (вместе с живыми обоями), размытый заранее.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use image::imageops::{self, FilterType};
use image::RgbaImage;
use tiny_skia::{IntSize, Pixmap};
use windows::core::w;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetSystemMetrics, GetWindowRect, SM_CXSCREEN, SM_CYSCREEN};

use crate::palette::{Palette, Rgb};

pub struct Backdrop {
    /// Меняется с каждым новым снимком.
    pub id: u64,
    /// Слегка размытый — фон лаунчера.
    pub soft: Pixmap,
    /// Среднее размытие.
    pub mid: Pixmap,
    /// Сильно размытый — под панелями.
    pub deep: Pixmap,
    pub palette: Palette,
}

/// Рабочий стол целиком. Окна программ сюда не попадают.
fn desktop() -> Option<RgbaImage> {
    const RENDER_FULL_CONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);
    unsafe {
        let progman = FindWindowW(w!("Progman"), None).ok()?;
        let mut r = RECT::default();
        GetWindowRect(progman, &mut r).ok()?;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 {
            return None;
        }
        let dc = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bitmap) = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        let old = SelectObject(dc, bitmap);
        let ok = PrintWindow(progman, dc, RENDER_FULL_CONTENT).as_bool();
        let _ = GdiFlush();
        let mut data = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(dc);
        for p in data.chunks_exact_mut(4) {
            p.swap(0, 2);
            p[3] = 255;
        }
        // Окно рабочего стола накрывает все мониторы; основной начинается в (0, 0).
        let all = RgbaImage::from_raw(w as u32, h as u32, data)?;
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN) as u32, GetSystemMetrics(SM_CYSCREEN) as u32);
        let (x, y) = ((-r.left).max(0) as u32, (-r.top).max(0) as u32);
        let main = imageops::crop_imm(&all, x, y, sw, sh).to_image();
        let light: u64 = main.pixels().step_by(97).map(|p| p.0[..3].iter().map(|&c| c as u64).sum::<u64>()).sum();
        (ok && light / (main.len() as u64 / 4 / 97 + 1) >= 3).then_some(main)
    }
}

/// Картинка из настроек Windows, растянутая с обрезкой краёв.
fn wallpaper() -> Option<RgbaImage> {
    let path = crate::system::wallpaper_path()?;
    let img = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN) as u32, GetSystemMetrics(SM_CYSCREEN) as u32) };
    Some(img.resize_to_fill(w, h, FilterType::Triangle).to_rgba8())
}

fn pixmap(img: RgbaImage) -> Option<Pixmap> {
    let (w, h) = img.dimensions();
    Pixmap::from_vec(img.into_raw(), IntSize::from_wh(w, h)?)
}

/// Размытие гасит цвет, возвращаем насыщенность.
fn vivid(img: &mut RgbaImage, amount: f32) {
    for p in img.pixels_mut() {
        let [r, g, b, _] = p.0.map(|c| c as f32);
        let grey = 0.299 * r + 0.587 * g + 0.114 * b;
        for (c, v) in p.0.iter_mut().zip([r, g, b]) {
            *c = (grey + (v - grey) * amount).clamp(0.0, 255.0) as u8;
        }
    }
}

impl Backdrop {
    /// Сотни миллисекунд: звать из фонового потока.
    pub fn grab() -> Option<Self> {
        Self::from_image(desktop().or_else(wallpaper)?)
    }

    fn from_image(full: RgbaImage) -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (w, h) = full.dimensions();
        let part = |n: u32| (w.div_ceil(n), h.div_ceil(n));
        let small = imageops::thumbnail(&full, 128, 72);
        let palette = Palette::from_pixels(small.pixels().map(|p| Rgb(p[0], p[1], p[2])));

        let (hw, hh) = part(2);
        let soft = imageops::blur(&imageops::thumbnail(&full, hw, hh), 3.5);
        let (mw, mh) = part(4);
        let mut mid = imageops::blur(&imageops::thumbnail(&full, mw, mh), 4.5);
        vivid(&mut mid, 1.15);
        let (tw, th) = part(10);
        let mut tiny = imageops::blur(&imageops::thumbnail(&full, tw, th), 3.6);
        vivid(&mut tiny, 1.35);
        // Плавное увеличение здесь, чтобы при рисовании не было видно крупных пикселей.
        let (dw, dh) = part(4);
        let deep = imageops::resize(&tiny, dw, dh, FilterType::CatmullRom);
        Some(Self { id: NEXT.fetch_add(1, Relaxed), soft: pixmap(soft)?, mid: pixmap(mid)?, deep: pixmap(deep)?, palette })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_come_from_the_picture() {
        let img = RgbaImage::from_fn(640, 360, |x, _| image::Rgba(if x < 200 { [230, 60, 140, 255] } else { [5, 5, 8, 255] }));
        let b = Backdrop::from_image(img).unwrap();
        let (hue, ..) = b.palette.accent.to_hsl();
        assert!((300.0..350.0).contains(&hue), "{hue}");
        assert_eq!((b.soft.width(), b.deep.width()), (320, 160));
    }
}
