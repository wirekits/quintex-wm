//! Резервирует полосу у края экрана, чтобы развёрнутые окна не заезжали под наши панели.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_BOTTOM, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA,
};

pub struct AppBar(HWND);

impl AppBar {
    /// Всё в физических пикселях.
    pub fn top(hwnd: HWND, width: i32, height: i32) -> Self {
        Self::reserve(hwnd, ABE_TOP, RECT { left: 0, top: 0, right: width, bottom: height })
    }

    /// Полоса высотой `height`, нижний край которой на `bottom`.
    pub fn bottom(hwnd: HWND, width: i32, bottom: i32, height: i32) -> Self {
        Self::reserve(hwnd, ABE_BOTTOM, RECT { left: 0, top: bottom - height, right: width, bottom })
    }

    fn reserve(hwnd: HWND, edge: u32, rc: RECT) -> Self {
        let height = rc.bottom - rc.top;
        let mut d = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, uEdge: edge, rc, ..Default::default() };
        unsafe {
            SHAppBarMessage(ABM_NEW, &mut d);
            SHAppBarMessage(ABM_QUERYPOS, &mut d);
            if edge == ABE_TOP {
                d.rc.bottom = d.rc.top + height;
            } else {
                d.rc.top = d.rc.bottom - height;
            }
            SHAppBarMessage(ABM_SETPOS, &mut d);
        }
        Self(hwnd)
    }
}

impl Drop for AppBar {
    fn drop(&mut self) {
        let mut d = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: self.0, ..Default::default() };
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut d);
        }
    }
}
