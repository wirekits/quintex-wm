//! Одиночное нажатие Win открывает наш лаунчер вместо «Пуска». Win+что-угодно не трогаем.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP, VK_LWIN, VK_RWIN};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const MESSAGE: u32 = WM_APP + 1;

static THREAD: AtomicU32 = AtomicU32::new(0);
static DOWN: AtomicBool = AtomicBool::new(false);
static COMBO: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 {
        let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
        if !k.flags.contains(LLKHF_INJECTED) {
            let is_win = k.vkCode == VK_LWIN.0 as u32 || k.vkCode == VK_RWIN.0 as u32;
            let down = w.0 as u32 == WM_KEYDOWN || w.0 as u32 == WM_SYSKEYDOWN;
            if is_win && down {
                if !DOWN.swap(true, Relaxed) {
                    COMBO.store(false, Relaxed);
                }
            } else if is_win {
                if DOWN.swap(false, Relaxed) && !COMBO.load(Relaxed) {
                    // Пустая клавиша между нажатием и отпусканием отменяет «Пуск».
                    keybd_event(0xE8, 0, Default::default(), 0);
                    keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                    let _ = PostThreadMessageW(THREAD.load(Relaxed), MESSAGE, WPARAM(0), LPARAM(0));
                }
            } else if down {
                COMBO.store(true, Relaxed);
            }
        }
    }
    CallNextHookEx(None, code, w, l)
}

/// Поток, в котором живёт перехват.
pub struct Hook(u32);

impl Hook {
    /// Сообщения приходят в очередь вызывающего потока. Сам перехват живёт в отдельном:
    /// каждое нажатие в системе ждёт его ответа, а главный поток бывает занят кадром.
    pub fn install() -> Option<Self> {
        let (tell, told) = std::sync::mpsc::channel();
        THREAD.store(unsafe { GetCurrentThreadId() }, Relaxed);
        std::thread::spawn(move || unsafe {
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), None, 0);
            // Первое обращение к очереди её создаёт: иначе просьбу закончить было бы некуда послать.
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
            let _ = tell.send(hook.is_ok().then(|| GetCurrentThreadId()));
            let Ok(hook) = hook else { return };
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
            let _ = UnhookWindowsHookEx(hook);
        });
        told.recv().ok().flatten().map(Self)
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.0, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}
