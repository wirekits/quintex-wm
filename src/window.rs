//! Прозрачное окно поверх всех: картинка с альфой уходит в UpdateLayeredWindow.
//! Полностью прозрачные пиксели пропускают клики насквозь.

use std::cell::Cell;

use tiny_skia::Pixmap;
use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: &str = "QuintexWindow";

/// Окно попросили закрыть: Alt+F4, крестик в панели задач. Решает главный цикл.
pub const CLOSED: u32 = WM_APP + 2;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Layer {
    /// Под окнами программ, над обоями; клики проходят насквозь.
    Desktop,
    /// Там же, но клики по нарисованному ловит.
    Widget,
    /// Поверх всего, клавиатуру не забирает.
    Panel,
    /// Поверх всего и с клавиатурой.
    Overlay,
    /// Обычное окно программы: есть в панели задач и Alt+Tab, другие окна могут его закрыть.
    App,
}

/// Это сам рабочий стол со значками или обоями.
pub fn is_desktop(hwnd: HWND) -> bool {
    let mut class = [0u16; 16];
    let n = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
    matches!(String::from_utf16_lossy(&class[..n]).as_str(), "Progman" | "WorkerW")
}

/// Картинка, из которой система рисует окно.
unsafe fn surface(width: u32, height: u32) -> Result<(HDC, HBITMAP, *mut u8)> {
    let dc = CreateCompatibleDC(None);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32), // сверху вниз
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    match CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
        Ok(bitmap) => {
            SelectObject(dc, bitmap);
            Ok((dc, bitmap, bits.cast()))
        }
        Err(e) => {
            let _ = DeleteDC(dc);
            Err(e)
        }
    }
}

/// Физические пиксели экрана.
pub struct Window {
    pub hwnd: HWND,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u8,
    /// Место и прозрачность, с которыми окно сейчас на экране; None — ещё не показывали.
    posed: Cell<Option<(i32, i32, u8)>>,
}

/// Наша картинка в RGBA, система ждёт BGRA; обе с предумноженной прозрачностью.
fn swapped(v: u32) -> u32 {
    v & 0xff00_ff00 | (v & 0xff) << 16 | v >> 16 & 0xff
}

fn dots(pm: &Pixmap) -> impl Iterator<Item = u32> + '_ {
    pm.data().chunks_exact(4).map(|p| u32::from_le_bytes([p[0], p[1], p[2], p[3]]))
}

/// Середина между двумя точками; `k` 0..256 — доля второй. Все четыре канала сразу.
fn between(a: u32, b: u32, k: u32) -> u32 {
    let (even, odd) = (0x00ff_00ff, 0xff00_ff00u32);
    let low = ((a & even) * (256 - k) + (b & even) * k) >> 8 & even;
    let high = ((a >> 8 & even) * (256 - k) + (b >> 8 & even) * k) & odd;
    low | high
}

/// Картинка между `from` и `to` того же размера.
pub fn blend(from: &Pixmap, to: &Pixmap, t: f32) -> Pixmap {
    let mut out = to.clone();
    let k = (t.clamp(0.0, 1.0) * 256.0) as u32;
    for (d, (a, b)) in out.data_mut().chunks_exact_mut(4).zip(dots(from).zip(dots(to))) {
        d.copy_from_slice(&between(a, b, k).to_le_bytes());
    }
    out
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        // Alt не должен открывать системное меню.
        WM_SYSCOMMAND if (w.0 & 0xfff0) == SC_KEYMENU as usize => LRESULT(0),
        WM_CLOSE => {
            let _ = PostMessageW(hwnd, CLOSED, WPARAM(0), LPARAM(0));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

impl Window {
    /// Создаётся скрытым.
    pub fn new(x: i32, y: i32, width: u32, height: u32, layer: Layer) -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let app = layer == Layer::App;
            let class = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                // Свой класс: по `CLASS` остальной код узнаёт панели, а это окно для него обычное.
                lpszClassName: if app { w!("QuintexSettings") } else { w!("QuintexWindow") },
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            // Повторная регистрация не ошибка.
            RegisterClassW(&class);
            let style = WS_EX_LAYERED
                | match layer {
                    Layer::Desktop => WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                    Layer::Widget => WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    Layer::Panel => WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                    Layer::Overlay => WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                    Layer::App => WS_EX_APPWINDOW,
                };
            let hwnd = CreateWindowExW(
                style,
                class.lpszClassName,
                w!("Quintex WM"),
                if app { WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX } else { WS_POPUP },
                x,
                y,
                width as i32,
                height as i32,
                None,
                None,
                instance,
                None,
            )?;
            if app {
                for (kind, w, h) in [(ICON_BIG, SM_CXICON, SM_CYICON), (ICON_SMALL, SM_CXSMICON, SM_CYSMICON)] {
                    SendMessageW(hwnd, WM_SETICON, WPARAM(kind as usize), LPARAM(crate::tray::icon(w, h).0 as isize));
                }
            }
            let (dc, bitmap, bits) = surface(width, height)?;
            let window = Self { hwnd, x, y, width, height, dc, bitmap, bits, posed: Cell::new(None) };
            if matches!(layer, Layer::Desktop | Layer::Widget) {
                window.stack(HWND_BOTTOM);
            }
            Ok(window)
        }
    }

    /// Левый верхний угол на экране с учётом сдвига.
    pub fn corner(&self) -> (i32, i32) {
        self.posed.get().map_or((self.x, self.y), |(x, y, _)| (x, y))
    }

    /// Ставит окно выше всех (`HWND_TOPMOST`) или ниже всех (`HWND_BOTTOM`).
    pub fn stack(&self, place: HWND) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, place, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    /// Рабочий стол Windows оказался выше окна: так бывает после «Свернуть всё» (Win+D).
    pub fn buried(&self) -> bool {
        let mut above = self.hwnd;
        unsafe {
            while let Ok(next) = GetWindow(above, GW_HWNDPREV) {
                above = next;
                if is_desktop(above) && IsWindowVisible(above).as_bool() {
                    return true;
                }
            }
        }
        false
    }

    /// Новое место и размер вступят в силу со следующим `commit`.
    pub fn resize(&mut self, x: i32, y: i32, width: u32, height: u32) -> Result<()> {
        if (width, height) != (self.width, self.height) {
            let (dc, bitmap, bits) = unsafe { surface(width, height)? };
            self.release();
            (self.dc, self.bitmap, self.bits) = (dc, bitmap, bits);
            self.posed.set(None);
        }
        (self.x, self.y, self.width, self.height) = (x, y, width, height);
        Ok(())
    }

    fn release(&mut self) {
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap);
        }
    }

    pub fn show(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }

    fn screen(&self, pm: &Pixmap) -> &mut [u32] {
        assert_eq!((pm.width(), pm.height()), (self.width, self.height));
        // Строки по 32 бита на точку идут без зазоров, начало выровнено системой.
        unsafe { std::slice::from_raw_parts_mut(self.bits.cast(), (self.width * self.height) as usize) }
    }

    /// Кладёт картинку в окно; на экране она появится с `commit`.
    pub fn fill(&self, pm: &Pixmap) {
        self.screen(pm).iter_mut().zip(dots(pm)).for_each(|(d, s)| *d = swapped(s));
    }

    /// Картинка на полпути между двумя.
    pub fn fill_between(&self, from: &Pixmap, to: &Pixmap, t: f32) {
        let k = (t.clamp(0.0, 1.0) * 256.0) as u32;
        self.screen(to).iter_mut().zip(dots(from).zip(dots(to))).for_each(|(d, (a, b))| *d = swapped(between(a, b, k)));
    }

    /// Картинка, сдвинутая вниз на долю точки: медленное движение иначе шло бы рывками.
    pub fn fill_lowered(&self, pm: &Pixmap, part: f32) {
        let k = (part.clamp(0.0, 1.0) * 256.0) as u32;
        let above = std::iter::repeat(0).take(self.width as usize).chain(dots(pm));
        self.screen(pm).iter_mut().zip(dots(pm).zip(above)).for_each(|(d, (now, up))| *d = swapped(between(now, up, k)));
    }

    /// Показывает то, что положили в окно: со сдвигом от своего места и общей прозрачностью.
    pub fn commit(&self, opacity: f32, shift: (i32, i32)) -> Result<()> {
        self.update(opacity, shift, true)
    }

    /// Только место и прозрачность: картинка на экране прежняя.
    pub fn pose(&self, opacity: f32, shift: (i32, i32)) -> Result<()> {
        self.update(opacity, shift, self.posed.get().is_none())
    }

    fn update(&self, opacity: f32, (dx, dy): (i32, i32), fresh: bool) -> Result<()> {
        let position = POINT { x: self.x + dx, y: self.y + dy };
        let alpha = (opacity.clamp(0.0, 1.0) * 255.0) as u8;
        let posed = Some((position.x, position.y, alpha));
        if !fresh && self.posed.get() == posed {
            return Ok(());
        }
        let size = SIZE { cx: self.width as i32, cy: self.height as i32 };
        let origin = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let done = unsafe {
            if fresh {
                UpdateLayeredWindow(self.hwnd, None, Some(&position), Some(&size), self.dc, Some(&origin), COLORREF(0), Some(&blend), ULW_ALPHA)
            } else {
                // Без картинки система её и не пересылает: так двигать дёшево даже окно во весь экран.
                UpdateLayeredWindow(self.hwnd, None, Some(&position), None, None, None, COLORREF(0), Some(&blend), ULW_ALPHA)
            }
        };
        self.posed.set(if done.is_ok() { posed } else { None });
        done
    }

    /// Окно, которое только исчезает: клики проходят сквозь него, а клавиатура сразу достаётся следующему.
    pub fn detach(mut self, layer: Layer) -> Option<Self> {
        if !matches!(layer, Layer::Overlay | Layer::App) {
            unsafe {
                let style = GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32 | WS_EX_TRANSPARENT.0;
                SetWindowLongW(self.hwnd, GWL_EXSTYLE, style as i32);
            }
            return Some(self);
        }
        let (dx, dy, alpha) = self.posed.get()?;
        let mut ghost = Self::new(self.x, self.y, 1, 1, Layer::Panel).ok()?.detach(Layer::Panel)?;
        std::mem::swap(&mut self.dc, &mut ghost.dc);
        std::mem::swap(&mut self.bitmap, &mut ghost.bitmap);
        std::mem::swap(&mut self.bits, &mut ghost.bits);
        (ghost.width, ghost.height) = (self.width, self.height);
        ghost.commit(alpha as f32 / 255.0, (dx - self.x, dy - self.y)).ok()?;
        ghost.show(true);
        Some(ghost)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_app_window_is_listed_by_windows() {
        for (layer, listed) in [(Layer::App, true), (Layer::Panel, false), (Layer::Overlay, false), (Layer::Desktop, false), (Layer::Widget, false)] {
            let w = Window::new(0, 0, 2, 2, layer).unwrap();
            let style = unsafe { GetWindowLongW(w.hwnd, GWL_EXSTYLE) } as u32;
            assert_eq!(style & WS_EX_APPWINDOW.0 != 0, listed, "{layer:?}");
            assert_eq!(style & WS_EX_TOOLWINDOW.0 == 0, listed, "{layer:?}");
            let topmost = matches!(layer, Layer::Panel | Layer::Overlay);
            assert_eq!(style & WS_EX_TOPMOST.0 != 0, topmost, "{layer:?}");
        }
    }

    #[test]
    fn a_leaving_window_ignores_the_mouse_and_keeps_its_picture() {
        for layer in [Layer::App, Layer::Overlay, Layer::Panel, Layer::Widget] {
            let w = Window::new(0, 0, 3, 2, layer).unwrap();
            let mut pm = Pixmap::new(3, 2).unwrap();
            pm.data_mut().fill(200);
            w.fill(&pm);
            w.commit(0.0, (0, 0)).unwrap();
            let old = w.hwnd;
            let g = w.detach(layer).unwrap();
            let focusable = matches!(layer, Layer::App | Layer::Overlay);
            assert_eq!(unsafe { IsWindow(old) }.as_bool(), !focusable, "{layer:?}");
            let style = unsafe { GetWindowLongW(g.hwnd, GWL_EXSTYLE) } as u32;
            assert!(style & WS_EX_TRANSPARENT.0 != 0 && style & WS_EX_NOACTIVATE.0 != 0, "{layer:?}");
            assert_eq!((g.width, g.height), (3, 2));
            assert_eq!(unsafe { *g.bits }, 200);
        }
    }

    #[test]
    fn pictures_mix_evenly() {
        assert_eq!(swapped(0x44332211), 0x44112233);
        for (a, b) in [(0u32, 0xffff_ffff), (0x1020_3040, 0xf0e0_d0c0), (0xff00_ff00, 0x00ff_00ff)] {
            assert_eq!((between(a, b, 0), between(a, b, 256)), (a, b));
            for (m, (x, y)) in between(a, b, 128).to_le_bytes().into_iter().zip(a.to_le_bytes().into_iter().zip(b.to_le_bytes())) {
                assert!((m as i32 - (x as i32 + y as i32) / 2).abs() <= 1, "{a:x} {b:x}");
            }
        }
    }

    #[test]
    fn closing_is_left_to_the_main_loop() {
        let w = Window::new(0, 0, 2, 2, Layer::App).unwrap();
        let mut msg = MSG::default();
        unsafe {
            SendMessageW(w.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            assert!(IsWindow(w.hwnd).as_bool());
            assert!(PeekMessageW(&mut msg, w.hwnd, CLOSED, CLOSED, PM_REMOVE).as_bool());
        }
    }

    #[test]
    fn desktop_layer_sits_right_above_the_wallpaper() {
        let mut w = Window::new(0, 0, 2, 2, Layer::Desktop).unwrap();
        w.show(true);
        let mut below = 0;
        let mut at = w.hwnd;
        while let Ok(next) = unsafe { GetWindow(at, GW_HWNDNEXT) } {
            at = next;
            let mut class = [0u16; 32];
            let n = unsafe { GetClassNameW(at, &mut class) }.max(0) as usize;
            let class = String::from_utf16_lossy(&class[..n]);
            let wallpaper = matches!(class.as_str(), "Progman" | "WorkerW");
            below += u32::from(wallpaper);
            // Ниже только рабочий стол и невидимые служебные окна.
            let mut title = [0u16; 8];
            let named = unsafe { GetWindowTextW(at, &mut title) } > 0;
            assert!(wallpaper || !named || !unsafe { IsWindowVisible(at) }.as_bool(), "{class}");
        }
        assert!(below > 0, "часы оказались под обоями");
        w.resize(5, 5, 8, 4).unwrap();
        w.fill(&Pixmap::new(8, 4).unwrap());
        assert!(w.commit(0.0, (0, 0)).is_ok());
        // Следующий сдвиг обходится без картинки.
        assert!(w.pose(0.0, (3, -2)).is_ok() && w.pose(0.0, (3, -2)).is_ok());
    }
}
