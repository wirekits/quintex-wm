//! Меню Windows для приложения: то же, что в «Пуске» по правой кнопке, со всеми пунктами и на языке системы.

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, Interface, Result, HSTRING, PCSTR, PSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Окно, от имени которого показано меню. По нему видно, что активны мы, а не чужая программа.
pub const CLASS: &str = "QuintexMenu";

/// Номера пунктов: 0 значит «ничего не выбрали».
const FIRST: u32 = 1;
const LAST: u32 = 0x7fff;

struct Menu {
    shell: IContextMenu,
    list: HMENU,
}

impl Drop for Menu {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.list);
        }
    }
}

impl Menu {
    fn of(item: &str) -> Result<Self> {
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(item), None::<&IBindCtx>)?;
            let menu = Self { shell: item.BindToHandler(None::<&IBindCtx>, &BHID_SFUIObject)?, list: CreatePopupMenu()? };
            menu.shell.QueryContextMenu(menu.list, 0, FIRST, LAST, CMF_NORMAL)?;
            Ok(menu)
        }
    }

    /// Внутреннее имя пункта, одинаковое на всех языках. Есть не у каждого.
    fn name(&self, id: u32) -> String {
        let mut name = [0u8; 128];
        let asked = unsafe { self.shell.GetCommandString((id - FIRST) as usize, GCS_VERBA, None, PSTR(name.as_mut_ptr()), name.len() as u32 - 1) };
        let end = name.iter().position(|&b| b == 0).filter(|_| asked.is_ok()).unwrap_or(0);
        String::from_utf8_lossy(&name[..end]).to_lowercase()
    }

    /// Возвращается, когда всё сделано: и после вопроса администратора тоже. Отказ — ошибка.
    fn run(&self, id: u32, owner: HWND) -> Result<()> {
        const WAIT: u32 = 0x100;
        let info = CMINVOKECOMMANDINFO {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
            fMask: WAIT,
            hwnd: owner,
            lpVerb: PCSTR((id - FIRST) as usize as *const u8),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        unsafe { self.shell.InvokeCommand(&info) }
    }
}

thread_local! {
    /// Подменю и пункты со значками меню Windows рисует само, но сообщения о них приходят нам.
    static DRAWS: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        let mut out = LRESULT(0);
        let draws = DRAWS.with_borrow(Clone::clone);
        if draws.is_some_and(|m| m.HandleMenuMsg2(msg, w, l, Some(&mut out)).is_ok()) {
            return out;
        }
    }
    DefWindowProcW(hwnd, msg, w, l)
}

unsafe fn host() -> Result<HWND> {
    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: w!("QuintexMenu"), ..Default::default() };
    // Повторная регистрация не ошибка.
    RegisterClassW(&class);
    CreateWindowExW(WS_EX_TOOLWINDOW, class.lpszClassName, None, WS_POPUP, 0, 0, 0, 0, None, None, instance, None)
}

#[derive(Default)]
struct State {
    /// Окно открытого меню.
    host: AtomicIsize,
    closed: Mutex<Option<Instant>>,
    /// Приложение и пункт, которые выбрали и которые сработали.
    chosen: Mutex<Vec<(String, String)>>,
}

impl State {
    /// `back` — окно, которому вернуть клавиатуру.
    unsafe fn show(&self, id: &str, at: POINT, back: HWND) -> Result<()> {
        let menu = Menu::of(&format!("shell:AppsFolder\\{id}"))?;
        let host = host()?;
        DRAWS.set(menu.shell.cast().ok());
        self.host.store(host.0 as isize, Ordering::Release);
        // Без этого меню не закрывается щелчком мимо.
        let _ = SetForegroundWindow(host);
        let picked = TrackPopupMenuEx(menu.list, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, at.x, at.y, host, None).0 as u32;
        self.host.store(0, Ordering::Release);
        if let Ok(mut closed) = self.closed.lock() {
            *closed = Some(Instant::now());
        }
        if picked >= FIRST {
            let name = menu.name(picked);
            // Пока Windows спрашивает разрешение, активны мы: иначе её вопрос мигал бы на панели задач.
            if menu.run(picked, host).is_ok() {
                if let Ok(mut chosen) = self.chosen.lock() {
                    chosen.push((id.to_string(), name));
                }
            }
        }
        if GetForegroundWindow() == host {
            let _ = SetForegroundWindow(back);
        }
        DRAWS.set(None);
        let _ = DestroyWindow(host);
        Ok(())
    }
}

#[derive(Default, Clone)]
pub struct Menus(Arc<State>);

impl Menus {
    /// Показывает меню у мыши. В своём потоке: меню Windows собирается не сразу и держит поток, пока открыто.
    pub fn show(&self, id: &str, back: HWND) {
        let (state, id, back) = (self.0.clone(), id.to_string(), back.0 as isize);
        let mut at = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut at);
        }
        std::thread::spawn(move || unsafe {
            let ready = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let _ = state.show(&id, at, HWND(back as *mut _));
            if ready {
                CoUninitialize();
            }
        });
    }

    pub fn open(&self) -> bool {
        self.0.host.load(Ordering::Acquire) != 0
    }

    /// Открыто или закрылось только что, тем же щелчком.
    pub fn just_open(&self) -> bool {
        self.open() || self.0.closed.lock().is_ok_and(|c| c.is_some_and(|c| c.elapsed() < Duration::from_millis(150)))
    }

    pub fn cancel(&self) {
        let host = self.0.host.load(Ordering::Acquire);
        if host != 0 {
            unsafe {
                let _ = PostMessageW(HWND(host as *mut _), WM_CANCELMODE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Что выбрали с прошлого раза: приложение и имя пункта.
    pub fn chosen(&self) -> Vec<(String, String)> {
        self.0.chosen.lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default()
    }

    #[cfg(test)]
    pub fn pretend(&self, open: bool) {
        self.0.host.store(open as isize, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn ids(menu: &Menu) -> Vec<u32> {
        let count = unsafe { GetMenuItemCount(menu.list) };
        // У разделителей и вложенных меню номера нет.
        (0..count).map(|i| unsafe { GetMenuItemID(menu.list, i) }).filter(|id| (FIRST..=LAST).contains(id)).collect()
    }

    /// Только читает настоящие меню, ничего не показывая: `cargo test every_app -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn every_app_has_a_menu() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let all = crate::apps::enumerate().unwrap();
        let (mut counts, mut slowest) = (HashMap::<String, usize>::new(), Duration::ZERO);
        for app in &all {
            let started = Instant::now();
            let menu = Menu::of(&format!("shell:AppsFolder\\{}", app.id)).unwrap();
            let names: Vec<_> = ids(&menu).into_iter().map(|id| menu.name(id)).collect();
            slowest = slowest.max(started.elapsed());
            assert!(names.iter().any(|n| n == "open"));
            names.into_iter().for_each(|n| *counts.entry(n).or_default() += 1);
        }
        println!("{} apps, slowest {slowest:.0?}, {counts:?}", all.len());
        assert!(counts["runas"] > all.len() / 3);
    }

    /// Настоящий пункт «Открыть» у ярлыка на программу без окон, которая создаёт файл.
    /// `QUINTEX_LINK=<ярлык> QUINTEX_MADE=<файл> cargo test runs_a_shortcut -- --ignored`.
    #[test]
    #[ignore]
    fn runs_a_shortcut() {
        let (link, made) = (std::env::var("QUINTEX_LINK").unwrap(), std::env::var("QUINTEX_MADE").unwrap());
        let _ = std::fs::remove_file(&made);
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let menu = Menu::of(&link).unwrap();
        let open = ids(&menu).into_iter().find(|&id| menu.name(id) == "open").unwrap();
        let host = unsafe { host() }.unwrap();
        menu.run(open, host).unwrap();
        let started = Instant::now();
        while !std::path::Path::new(&made).exists() {
            assert!(started.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
