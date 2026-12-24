//! Панель задач Windows: прячем, пока её заменяет док, и обязательно возвращаем.
//! Место под ней остаётся зарезервированным, туда и встаёт док.

use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{w, BSTR, VARIANT};
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_GETSTATE, ABS_AUTOHIDE, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::*;

fn find() -> Option<HWND> {
    unsafe { FindWindowW(w!("Shell_TrayWnd"), None).ok() }
}

fn show(visible: bool) {
    if let Some(h) = find() {
        unsafe {
            // Не ждём ответа: explorer может быть занят.
            let _ = ShowWindowAsync(h, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }
}

/// Сколько физических пикселей снизу Windows держит под панелью.
pub fn height() -> i32 {
    let mut d = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, ..Default::default() };
    if unsafe { SHAppBarMessage(ABM_GETSTATE, &mut d) } as u32 & ABS_AUTOHIDE != 0 {
        return 0;
    }
    let mut r = RECT::default();
    match find() {
        Some(h) if unsafe { GetWindowRect(h, &mut r) }.is_ok() => (r.bottom - r.top).clamp(0, 200),
        _ => 0,
    }
}

/// `quintex --guard <pid>`: ждёт конца основной программы, даже аварийного, и возвращает панель.
pub fn guard(pid: u32) {
    unsafe {
        if let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(process, INFINITE);
            let _ = CloseHandle(process);
        }
    }
    show(true);
    crate::frames::recover();
    crate::stage::recover();
    crate::effects::recover();
}

/// Запускает сторожа. Он не должен умирать вместе с нами, поэтому по возможности вне нашей группы процессов.
fn hire() -> Option<Child> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let exe = std::env::current_exe().ok()?;
    let start = |flags| Command::new(&exe).args(["--guard", &std::process::id().to_string()]).creation_flags(flags).spawn();
    start(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| start(CREATE_NO_WINDOW)).ok()
}

/// Всплывающий список скрытых значков трея.
fn overflow() -> Option<HWND> {
    unsafe { FindWindowW(w!("TopLevelWindowForOverflowXamlIsland"), None).ok() }
}

pub fn tray_open() -> bool {
    overflow().is_some_and(|h| unsafe { IsWindowVisible(h) }.as_bool())
}

/// Нажимает у спрятанной панели «Показать скрытые значки». Ошибка — кнопки нет, например нет и скрытых значков.
fn press_chevron() -> windows::core::Result<()> {
    let missing = || windows::core::Error::from(windows::Win32::Foundation::E_FAIL);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let island = FindWindowExW(find().ok_or_else(missing)?, None, w!("Windows.UI.Composition.DesktopWindowContentBridge"), None)?;
        let ui: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let class = ui.CreatePropertyCondition(UIA_ClassNamePropertyId, &VARIANT::from(BSTR::from("SystemTray.NormalButton")))?;
        let id = ui.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(BSTR::from("SystemTrayIcon")))?;
        let button = ui.ElementFromHandle(island)?.FindFirst(TreeScope_Descendants, &ui.CreateAndCondition(&class, &id)?)?;
        // Следом стоит кнопка языка; у неё описание в несколько строк.
        if button.CurrentName()?.to_string().contains('\n') {
            return Err(missing());
        }
        button.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?.Invoke()
    }
}

/// Куда поставить список размером `w`×`h`: у стрелки в точке `x`, над плашкой или под ней.
fn beside(x: i32, bar: RECT, screen: (i32, i32), (w, h): (i32, i32)) -> (i32, i32) {
    const GAP: i32 = 8;
    let y = if bar.top + bar.bottom > screen.1 { bar.top - GAP - h } else { bar.bottom + GAP };
    ((x - w / 2).clamp(GAP, (screen.0 - w - GAP).max(GAP)), y.clamp(0, (screen.1 - h).max(0)))
}

/// Открывает список скрытых значков у точки `x` плашки `bar`. False — на этой Windows так не выйдет.
fn open_tray(x: i32, bar: RECT) -> bool {
    if press_chevron().is_err() {
        return false;
    }
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(700) {
        if let Some(h) = overflow().filter(|_| tray_open()) {
            let mut r = RECT::default();
            unsafe {
                let screen = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
                if GetWindowRect(h, &mut r).is_ok() {
                    let (x, y) = beside(x, bar, screen, (r.right - r.left, r.bottom - r.top));
                    let _ = SetWindowPos(h, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            return true;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    false
}

/// Активно что-то из самой панели: всплывшие значки трея, их меню.
fn in_use() -> bool {
    let mut class = [0u16; 64];
    let n = unsafe { GetClassNameW(GetForegroundWindow(), &mut class) }.max(0) as usize;
    matches!(
        String::from_utf16_lossy(&class[..n]).as_str(),
        "Shell_TrayWnd" | "TopLevelWindowForOverflowXamlIsland" | "NotifyIconOverflowWindow" | "#32768" | crate::tray::CLASS
    )
}

#[derive(Default)]
pub struct Taskbar {
    replaced: bool,
    guard: Option<Child>,
    /// Сколько раз запускали сторожа: если он всё время умирает, не упорствуем.
    hired: u32,
    /// Панель показана на время ради трея; когда ей последний раз пользовались.
    peek: Option<Instant>,
    /// Список значков открыть не вышло: вместо него покажем панель целиком.
    failed: Arc<AtomicBool>,
    /// Список был открыт, когда нажали кнопку мыши: этот щелчок его закрывает.
    was_open: bool,
}

impl Taskbar {
    /// Сторож жив; если нет, нанимает нового.
    pub fn guarded(&mut self) -> bool {
        if self.guard.as_mut().is_some_and(|g| matches!(g.try_wait(), Ok(None))) {
            return true;
        }
        self.guard = if self.hired < 5 { hire() } else { None };
        self.hired += 1;
        self.guard.is_some()
    }

    pub fn replace(&mut self, on: bool) {
        // Без сторожа не прячем: после сбоя панель было бы нечем вернуть.
        let on = on && self.guarded();
        if self.replaced != on {
            self.replaced = on;
            self.peek = None;
            show(!on);
        }
    }

    /// Кнопку мыши нажали на одной из наших плашек.
    pub fn pressed(&mut self) {
        self.was_open = tray_open();
    }

    /// Значки трея: `x` — где стрелка, `bar` — плашка с ней, в пикселях экрана.
    pub fn tray(&mut self, x: i32, bar: RECT) {
        let was_open = std::mem::take(&mut self.was_open);
        if was_open && !tray_open() {
            return;
        }
        let failed = self.failed.clone();
        // Explorer отвечает не мгновенно, а кадры ждать не должны.
        std::thread::spawn(move || {
            if was_open {
                let _ = press_chevron();
            } else if !open_tray(x, bar) {
                failed.store(true, Relaxed);
            }
        });
    }

    /// Пора показать панель целиком.
    pub fn failed(&self) -> bool {
        self.failed.swap(false, Relaxed)
    }

    pub fn peek(&mut self) {
        if self.replaced {
            self.peek = Some(Instant::now());
            show(true);
        }
    }

    pub fn peeking(&self) -> bool {
        self.peek.is_some()
    }

    /// `near` — курсор у нижнего края. Возвращает true, когда панель пора снова сменить доком.
    pub fn tick(&mut self, near: bool) -> bool {
        let Some(used) = self.peek else { return false };
        if near || in_use() {
            self.peek = Some(Instant::now());
        } else if used.elapsed() > Duration::from_millis(1200) {
            self.peek = None;
            show(false);
            return true;
        }
        false
    }

    /// Explorer иногда показывает панель сам, например после перезапуска. Заодно проверяем сторожа.
    pub fn enforce(&mut self) {
        if self.replaced && !self.guarded() {
            return self.replace(false);
        }
        if self.replaced && self.peek.is_none() && find().is_some_and(|h| unsafe { IsWindowVisible(h) }.as_bool()) {
            show(false);
        }
    }
}

impl Drop for Taskbar {
    fn drop(&mut self) {
        if self.replaced {
            show(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_opens_next_to_its_arrow() {
        let screen = (1920, 1080);
        let bottom = RECT { left: 1664, top: 1029, right: 1912, bottom: 1080 };
        assert_eq!(beside(1686, bottom, screen, (234, 154)), (1569, 867));
        let top = RECT { left: 0, top: 0, right: 1920, bottom: 40 };
        assert_eq!(beside(1550, top, screen, (234, 154)), (1433, 48));
        // У края экрана список не вылезает наружу.
        assert_eq!(beside(1900, top, screen, (234, 154)), (1678, 48));
    }
}
