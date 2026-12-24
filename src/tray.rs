//! Значок в трее и его меню. Живёт в своём потоке: пока меню открыто, блоки продолжают двигаться.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

use windows::core::{w, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{preset, setup};

pub const CLASS: &str = "QuintexTray";
const CALLBACK: u32 = WM_APP + 7;
/// Значок выбран с клавиатуры.
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
/// Номер значка в ресурсах exe.
const ICON: PCWSTR = PCWSTR(1 as *const u16);

const SETTINGS: usize = 1;
const LAUNCHER: usize = 2;
const AUTOSTART: usize = 3;
const FOLDER: usize = 4;
const QUIT: usize = 5;
const PRESETS: usize = 100;

#[derive(Debug, PartialEq)]
pub enum Command {
    Settings,
    Launcher,
    Preset(PathBuf),
    Quit,
}

thread_local! {
    static COMMANDS: RefCell<Option<Sender<Command>>> = const { RefCell::new(None) };
}

fn send(c: Command) {
    COMMANDS.with_borrow(|s| {
        if let Some(s) = s {
            let _ = s.send(c);
        }
    });
}

/// Значок программы нужного размера из ресурсов exe.
pub fn icon(width: SYSTEM_METRICS_INDEX, height: SYSTEM_METRICS_INDEX) -> HICON {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return HICON::default() };
        LoadImageW(module, ICON, IMAGE_ICON, GetSystemMetrics(width), GetSystemMetrics(height), LR_SHARED)
            .map_or(HICON::default(), |h| HICON(h.0))
    }
}

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut d = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: CALLBACK,
        hIcon: icon(SM_CXSMICON, SM_CYSMICON),
        ..Default::default()
    };
    for (to, c) in d.szTip.iter_mut().zip("Quintex WM".encode_utf16()) {
        *to = c;
    }
    d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    d
}

fn add(hwnd: HWND) {
    let d = data(hwnd);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &d);
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
    }
}

/// Меню под тему Windows: у системы это доступно только по номерам функций.
fn follow_theme() {
    unsafe {
        let Ok(lib) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let Some(allow) = GetProcAddress(lib, PCSTR(135 as *const u8)) {
            let allow: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(allow);
            allow(1);
        }
        if let Some(flush) = GetProcAddress(lib, PCSTR(136 as *const u8)) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
            flush();
        }
    }
}

/// Файлы и названия пресетов, которые удалось прочитать.
fn presets() -> Vec<(PathBuf, String)> {
    preset::list()
        .into_iter()
        .filter_map(|p| {
            let name = preset::Preset::parse(&std::fs::read_to_string(&p).ok()?).ok()?.name;
            Some((p, name))
        })
        .collect()
}

unsafe fn menu(hwnd: HWND, x: i32, y: i32) -> windows::core::Result<()> {
    let all = presets();
    let active = std::fs::read_to_string(preset::data_dir().join("active.txt")).unwrap_or_default();
    let (menu, sub) = (CreatePopupMenu()?, CreatePopupMenu()?);
    for (i, (path, name)) in all.iter().enumerate() {
        // Амперсанд в меню подчёркивает букву.
        AppendMenuW(sub, MF_STRING, PRESETS + i, &HSTRING::from(name.replace('&', "&&")))?;
        if path.to_string_lossy() == active {
            let id = (PRESETS + i) as u32;
            CheckMenuRadioItem(sub, id, id, id, MF_BYCOMMAND.0)?;
        }
    }
    AppendMenuW(menu, MF_STRING, SETTINGS, w!("Settings"))?;
    AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("Presets"))?;
    AppendMenuW(menu, MF_STRING, LAUNCHER, w!("Launcher"))?;
    AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
    AppendMenuW(menu, if setup::autostart() { MF_CHECKED } else { MF_STRING }, AUTOSTART, w!("Start with Windows"))?;
    AppendMenuW(menu, MF_STRING, FOLDER, w!("Open presets folder"))?;
    AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
    AppendMenuW(menu, MF_STRING, QUIT, w!("Quit Quintex"))?;
    SetMenuDefaultItem(menu, SETTINGS as u32, 0)?;

    // Без этого меню не закрывается щелчком мимо.
    let _ = SetForegroundWindow(hwnd);
    let chosen = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON).0, x, y, hwnd, None).0 as usize;
    let _ = DestroyMenu(menu);
    match chosen {
        SETTINGS => send(Command::Settings),
        LAUNCHER => send(Command::Launcher),
        AUTOSTART => setup::set_autostart(!setup::autostart()),
        FOLDER => setup::open_presets(),
        QUIT => send(Command::Quit),
        n if n >= PRESETS => {
            if let Some((path, _)) = all.into_iter().nth(n - PRESETS) {
                send(Command::Preset(path));
            }
        }
        _ => {}
    }
    Ok(())
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    thread_local! {
        /// Проводник перезапустился: значок надо поставить заново.
        static REBORN: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    }
    match msg {
        CALLBACK => {
            match (l.0 & 0xffff) as u32 {
                NIN_SELECT | NIN_KEYSELECT => send(Command::Settings),
                WM_CONTEXTMENU => {
                    let _ = menu(hwnd, (w.0 & 0xffff) as i16 as i32, ((w.0 >> 16) & 0xffff) as i16 as i32);
                }
                _ => {}
            }
            LRESULT(0)
        }
        m if m == REBORN.with(|m| *m) => {
            add(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

pub struct Tray {
    pub commands: Receiver<Command>,
    hwnd: isize,
}

impl Tray {
    pub fn new() -> Self {
        let (send, commands) = channel();
        let (ready, window) = channel();
        std::thread::spawn(move || unsafe {
            COMMANDS.set(Some(send));
            follow_theme();
            let Ok(instance) = GetModuleHandleW(None) else { return };
            let class = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                lpszClassName: w!("QuintexTray"),
                ..Default::default()
            };
            RegisterClassW(&class);
            // Обычное скрытое окно: до окон «только для сообщений» не доходит весть о перезапуске проводника.
            let made = CreateWindowExW(WS_EX_TOOLWINDOW, class.lpszClassName, None, WS_POPUP, 0, 0, 0, 0, None, None, instance, None);
            let Ok(hwnd) = made else { return };
            add(hwnd);
            let _ = ready.send(hwnd.0 as isize);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                DispatchMessageW(&msg);
            }
        });
        Self { commands, hwnd: window.recv().unwrap_or(0) }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if self.hwnd != 0 {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data(HWND(self.hwnd as *mut _)));
            }
        }
    }
}
