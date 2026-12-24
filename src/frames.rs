//! Рамка активного окна и форма углов у окон чужих программ. Средствами самой Windows 11,
//! только если это включено в пресете; при выходе и после сбоя всё возвращается.

use std::collections::HashSet;
use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWINDOWATTRIBUTE,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::blocks::dock::app_windows;
use crate::palette::Rgb;
use crate::preset::{self, Corners, WindowBorder, Windows};

const DEFAULT_COLOR: u32 = 0xffff_ffff;

/// Файл лежит, пока чужие окна изменены: по нему сторож понимает, что нужно вернуть.
fn marker() -> PathBuf {
    preset::data_dir().join("frames")
}

fn set(hwnd: isize, attribute: DWMWINDOWATTRIBUTE, value: u32) {
    unsafe {
        // Окна с правами администратора откажут, это нормально.
        let _ = DwmSetWindowAttribute(HWND(hwnd as *mut _), attribute, (&value as *const u32).cast(), 4);
    }
}

fn restore(hwnd: isize) {
    set(hwnd, DWMWA_BORDER_COLOR, DEFAULT_COLOR);
    set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, 0);
}

/// Возвращает окнам обычный вид, если прошлый запуск не успел.
pub fn recover() {
    if marker().exists() {
        app_windows().into_iter().for_each(restore);
        let _ = std::fs::remove_file(marker());
    }
}

#[derive(Default)]
pub struct Frames {
    current: (Windows, Option<Rgb>),
    seen: HashSet<isize>,
    front: isize,
}

impl Frames {
    fn active(&self) -> bool {
        // Градиентную рамку рисуют `effects`, самих окон она не меняет.
        self.current.0.border == WindowBorder::Accent || self.current.0.corners != Corners::System
    }

    /// Раз в полсекунды: новые настройки и новые окна.
    pub fn refresh(&mut self, config: Windows, accent: Rgb) {
        let wanted = (config, (config.border == WindowBorder::Accent).then_some(accent));
        if wanted != self.current {
            self.reset();
            self.current = wanted;
        }
        if !self.active() {
            return;
        }
        if self.seen.is_empty() {
            let _ = std::fs::write(marker(), "");
        }
        let open = app_windows();
        self.seen.retain(|h| open.contains(h));
        let corners = match config.corners {
            Corners::System => 0,
            Corners::Square => 1,
            Corners::Round => 2,
            Corners::Small => 3,
        };
        for h in open {
            if self.seen.insert(h) && corners != 0 {
                set(h, DWMWA_WINDOW_CORNER_PREFERENCE, corners);
            }
        }
        self.follow();
    }

    /// Каждый тик: рамка переходит к окну, которое стало активным.
    pub fn follow(&mut self) {
        let Some(c) = self.current.1 else { return };
        let front = unsafe { GetForegroundWindow() }.0 as isize;
        if front != self.front && self.seen.contains(&front) {
            set(self.front, DWMWA_BORDER_COLOR, DEFAULT_COLOR);
            set(front, DWMWA_BORDER_COLOR, u32::from_le_bytes([c.0, c.1, c.2, 0]));
            self.front = front;
        }
    }

    fn reset(&mut self) {
        if self.active() {
            self.seen.drain().for_each(restore);
            self.front = 0;
            let _ = std::fs::remove_file(marker());
        }
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.reset();
    }
}
