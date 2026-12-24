//! Картинка без лишних сведений: телефон записывает в снимок место съёмки, а редактор — свои папки и имя автора.
//! Сами точки не трогаем: лишние куски пропускаются, остальное копируется байт в байт.

use image::ImageFormat;

use super::Bytes;

/// Картинка без лишнего и сколько в ней кадров. None — внутри не то, что обещает начало файла.
pub fn bare(format: ImageFormat, data: &[u8]) -> Option<(Vec<u8>, u64)> {
    match format {
        ImageFormat::Jpeg => jpeg(data).map(|d| (d, 1)),
        ImageFormat::Png => png(data).map(|d| (d, 1)),
        ImageFormat::WebP => webp(data).map(|d| (d, 1)),
        ImageFormat::Gif => gif(data),
        // Из личного в BMP бывает только путь к файлу с профилем цвета, и то почти никогда.
        ImageFormat::Bmp if data.get(14) == Some(&124) && data.get(70..74) == Some(b"KNIL") => None,
        _ => Some((data.to_vec(), 1)),
    }
}

/// Заголовок, профиль цвета и сами точки. Всё после конца картинки (вторые снимки, видео) отбрасывается.
fn jpeg(data: &[u8]) -> Option<Vec<u8>> {
    let next = |at: usize| data.get(at + 1).copied();
    let mut out = data.get(..2)?.to_vec();
    let mut at = 2;
    while at < data.len() {
        let (0xFF, Some(kind)) = (data[at], next(at)) else { return None };
        let mut end = match kind {
            0xFF => at + 1,
            0x01 | 0xD0..=0xD9 => at + 2,
            _ => at + 2 + u16::from_be_bytes(data.get(at + 2..at + 4)?.try_into().ok()?).max(2) as usize,
        };
        if kind == 0xDA {
            // Сжатые точки тянутся до следующей метки; FF 00 и FF D0…D7 — часть самих точек.
            while end < data.len() && !(data[end] == 0xFF && next(end).is_some_and(|k| !matches!(k, 0 | 0xD0..=0xD7))) {
                end += 1;
            }
        }
        let piece = data.get(at..end)?;
        let extra = match kind {
            0xE2 => !piece[4..].starts_with(b"ICC_PROFILE"),
            0xE0 | 0xEE => false,
            _ => matches!(kind, 0xE1..=0xEF | 0xFE),
        };
        if !extra {
            out.extend(piece);
        }
        if kind == 0xD9 {
            break;
        }
        at = end;
    }
    Some(out)
}

fn png(data: &[u8]) -> Option<Vec<u8>> {
    const KEPT: [&[u8]; 15] = [
        b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"cICP", b"sBIT", b"pHYs", b"acTL", b"fcTL", b"fdAT",
    ];
    let mut rest = Bytes(data);
    let mut out = rest.take(8)?.to_vec();
    loop {
        let from = rest.0;
        let size = u32::from_be_bytes(rest.take(4)?.try_into().ok()?) as usize;
        let kind = rest.take(4)?;
        // За содержимым идёт контрольная сумма.
        rest.take(size.checked_add(4)?)?;
        if KEPT.contains(&kind) {
            out.extend(&from[..from.len() - rest.0.len()]);
        }
        if kind == b"IEND" {
            return Some(out);
        }
    }
}

fn webp(data: &[u8]) -> Option<Vec<u8>> {
    const KEPT: [&[u8]; 7] = [b"VP8 ", b"VP8L", b"VP8X", b"ALPH", b"ANIM", b"ANMF", b"ICCP"];
    /// Отметки «есть EXIF» и «есть XMP».
    const EXTRA: u8 = 0b1100;
    let mut rest = Bytes(data);
    let mut out = rest.take(12)?.to_vec();
    rest.0 = &rest.0[..rest.0.len().min((u32::from_le_bytes(data[4..8].try_into().ok()?) as usize).saturating_sub(4))];
    while !rest.0.is_empty() {
        let kind = rest.take(4)?;
        let size = rest.take(4)?;
        let body = rest.take(u32::from_le_bytes(size.try_into().ok()?) as usize)?;
        // Нечётный кусок дополнен нулём; в конце файла его порой забывают.
        rest.take(body.len() % 2);
        if !KEPT.contains(&kind) {
            continue;
        }
        out.extend([kind, size, body].concat());
        if kind == b"VP8X" {
            let flags = out.len() - body.len();
            *out.get_mut(flags)? &= !EXTRA;
        }
        out.resize(out.len() + body.len() % 2, 0);
    }
    let size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Some(out)
}

fn gif(data: &[u8]) -> Option<(Vec<u8>, u64)> {
    /// Размер таблицы цветов по байту с отметками.
    fn colors(flags: u8) -> usize {
        if flags & 0x80 == 0 { 0 } else { 3 << ((flags & 7) + 1) }
    }
    fn blocks(rest: &mut Bytes) -> Option<()> {
        while let size @ 1.. = rest.take(1)?[0] {
            rest.take(size as usize)?;
        }
        Some(())
    }
    let mut rest = Bytes(data);
    let mut frames = 0;
    let head = rest.take(13)?;
    let table = rest.take(colors(head[10]))?;
    let mut out = [head, table].concat();
    loop {
        let from = rest.0;
        let mut kept = true;
        match rest.take(1).map(|b| b[0]) {
            Some(0x21) => {
                let kind = rest.take(1)?[0];
                // Нужны задержка кадра и «сколько раз повторять». Надписи и заметки никто не показывает.
                kept = kind == 0xF9 || kind == 0xFF && [&b"\x0bNETSCAPE2.0"[..], b"\x0bANIMEXTS1.0"].iter().any(|n| rest.0.starts_with(n));
                blocks(&mut rest)?;
            }
            Some(0x2C) => {
                let flags = rest.take(9)?[8];
                rest.take(colors(flags) + 1)?;
                blocks(&mut rest)?;
                frames += 1;
            }
            // Конец; что бы ни шло дальше, это уже не картинка.
            _ => {
                out.push(0x3B);
                return Some((out, frames));
            }
        }
        if kept {
            out.extend(&from[..from.len() - rest.0.len()]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::share::tests::{drawn, SECRET};

    fn put(data: &[u8], at: usize, piece: &[u8]) -> Vec<u8> {
        [&data[..at], piece, &data[at..]].concat()
    }

    /// Картинка каждого вида, в которую вписали, где и кем она снята.
    fn told() -> Vec<(ImageFormat, Vec<u8>, Vec<u8>)> {
        let secret = SECRET.as_bytes();
        let sized = |n: usize| ((n + 2) as u16).to_be_bytes();
        let marker = |kind: u8| [&[0xFF, kind][..], &sized(secret.len()), secret].concat();
        let (jpeg, png, gif, webp) = (drawn(ImageFormat::Jpeg, 1), drawn(ImageFormat::Png, 1), drawn(ImageFormat::Gif, 1), drawn(ImageFormat::WebP, 1));
        // Снимок, за которым телефон спрятал ещё один.
        let photo = [put(&jpeg, 2, &[marker(0xE1), marker(0xE2), marker(0xED), marker(0xFE)].concat()), jpeg.clone(), secret.to_vec()].concat();
        let chunk = [&(secret.len() as u32).to_be_bytes()[..], b"tEXt", secret, &[0; 4]].concat();
        let block = |kind: u8| [&[0x21, kind, secret.len() as u8][..], secret, &[0]].concat();
        let note = [block(0xFE), block(0x01), block(0xFF)].concat();
        let after = 13 + if gif[10] & 0x80 == 0 { 0 } else { 3 << ((gif[10] & 7) + 1) };
        let mut exif = [&webp[..], b"EXIF", &(secret.len() as u32).to_le_bytes(), secret, &[0][..secret.len() % 2]].concat();
        let size = (exif.len() - 8) as u32;
        exif[4..8].copy_from_slice(&size.to_le_bytes());
        vec![
            (ImageFormat::Jpeg, jpeg, photo),
            (ImageFormat::Png, png.clone(), [put(&png, 33, &chunk), secret.to_vec()].concat()),
            (ImageFormat::Gif, gif.clone(), [put(&gif, after, &note), secret.to_vec()].concat()),
            (ImageFormat::WebP, webp, exif),
        ]
    }

    #[test]
    fn everything_but_the_picture_is_left_out() {
        for (format, clean, told) in told() {
            assert!(told.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()), "{format:?}");
            assert_eq!(bare(format, &told).unwrap(), (clean.clone(), 1), "{format:?}");
            // У чистой менять нечего.
            assert_eq!(bare(format, &clean).unwrap().0, clean, "{format:?}");
            let dots = |d: &[u8]| image::load_from_memory_with_format(d, format).unwrap().to_rgba8();
            assert_eq!(dots(&told), dots(&clean), "{format:?}");
        }
    }

    #[test]
    fn webp_no_longer_promises_what_is_gone() {
        let webp = drawn(ImageFormat::WebP, 1);
        // Расширенный заголовок: отметки EXIF, XMP и прозрачности, затем размер.
        let head = [&b"VP8X\x0a\0\0\0"[..], &[0b1_1100, 0, 0, 0, 47, 0, 0, 31, 0, 0]].concat();
        let mut long = put(&webp, 12, &head);
        let size = (long.len() - 8) as u32;
        long[4..8].copy_from_slice(&size.to_le_bytes());
        let out = bare(ImageFormat::WebP, &long).unwrap().0;
        assert_eq!((out[20], out.len()), (0b1_0000, long.len()));
        assert!(image::load_from_memory_with_format(&out, ImageFormat::WebP).is_ok());
    }

    #[test]
    fn broken_pictures_do_not_break_us() {
        for (format, _, told) in told() {
            for end in 0..told.len() {
                let _ = bare(format, &told[..end]);
            }
            for i in 0..told.len() {
                for wrong in [0, 0xFF, 0x7F] {
                    let mut data = told.clone();
                    data[i] = wrong;
                    let _ = bare(format, &data);
                }
            }
        }
    }

    /// Настоящие снимки, а не нарисованные нами: обои самой Windows. Долго: `cargo test real_pictures -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_pictures_look_the_same() {
        let mut folders = vec![std::path::PathBuf::from(r"C:\Windows\Web")];
        let (mut all, mut lighter) = (0, 0);
        while let Some(dir) = folders.pop() {
            folders.extend(std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()));
            for path in crate::blocks::widget::pictures(&dir) {
                let data = std::fs::read(&path).unwrap();
                let format = image::guess_format(&data).unwrap();
                let (out, _) = bare(format, &data).unwrap_or_else(|| panic!("{path:?}"));
                let dots = |d: &[u8]| image::load_from_memory_with_format(d, format).unwrap().into_rgb8();
                assert!(dots(&data) == dots(&out), "{path:?}");
                (all, lighter) = (all + 1, lighter + (out.len() < data.len()) as u32);
            }
        }
        println!("картинок {all}, из них с лишними сведениями {lighter}");
        assert!(all > 0);
    }

    #[test]
    fn a_bitmap_with_a_path_inside_is_not_taken() {
        let mut bmp = drawn(ImageFormat::Bmp, 1);
        assert_eq!(bare(ImageFormat::Bmp, &bmp).unwrap(), (bmp.clone(), 1));
        bmp[14] = 124;
        bmp[70..74].copy_from_slice(b"KNIL");
        assert!(bare(ImageFormat::Bmp, &bmp).is_none());
    }

    #[test]
    fn frames_are_counted() {
        assert_eq!(bare(ImageFormat::Gif, &drawn(ImageFormat::Gif, 5)).unwrap().1, 5);
    }
}
