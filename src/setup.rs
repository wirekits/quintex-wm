//! Quintex WM как обычная программа Windows: место в Programs, ярлык в «Пуске», автозапуск, удаление.
//! Всё в пределах текущего пользователя, прав администратора не нужно.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::core::{w, Interface, HSTRING, PWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::Shell::{IShellLinkW, SHChangeNotify, ShellLink, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDOK, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_OKCANCEL};

use crate::{filetype, preset};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Здесь диспетчер задач помнит, что автозапуск выключили через него.
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Quintex WM";
const NAME: &str = "Quintex WM";

fn base(variable: &str) -> Result<PathBuf, String> {
    std::env::var_os(variable).map(PathBuf::from).ok_or_else(|| format!("{variable} is not set"))
}

pub fn home() -> Result<PathBuf, String> {
    Ok(base("LOCALAPPDATA")?.join("Programs").join(NAME))
}

fn shortcut() -> Result<PathBuf, String> {
    Ok(base("APPDATA")?.join(r"Microsoft\Windows\Start Menu\Programs\Quintex WM.lnk"))
}

fn exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| e.to_string())
}

fn store(key: &str, name: &str, kind: REG_VALUE_TYPE, data: &[u8]) -> Result<(), String> {
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &key, &name, kind.0, Some(data.as_ptr().cast()), data.len() as u32) }
        .ok()
        .map_err(|e| e.to_string())
}

fn store_text(key: &str, name: &str, value: &str) -> Result<(), String> {
    let data: Vec<u8> = value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    store(key, name, REG_SZ, &data)
}

/// Есть ли значение и его первый байт.
fn peek(key: &str, name: &str) -> Option<u8> {
    let mut data = [0u8; 2048];
    let mut size = data.len() as u32;
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, &name, RRF_RT_ANY, None, Some(data.as_mut_ptr().cast()), Some(&mut size)) }
        .is_ok()
        .then_some(data[0])
}

fn forget(key: &str, name: &str) {
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name));
    }
}

/// Настоящий реестр для `filetype`.
struct CurrentUser;

impl filetype::Registry for CurrentUser {
    fn get(&self, key: &str, name: &str) -> Option<String> {
        let mut data = [0u16; 1024];
        let mut size = std::mem::size_of_val(&data) as u32;
        let (key, name) = (HSTRING::from(key), HSTRING::from(name));
        unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, &name, RRF_RT_REG_SZ, None, Some(data.as_mut_ptr().cast()), Some(&mut size)) }.ok().ok()?;
        Some(String::from_utf16_lossy(&data[..data.iter().position(|c| *c == 0).unwrap_or(data.len())]))
    }

    fn set(&mut self, key: &str, name: &str, value: &str) -> Result<(), String> {
        store_text(key, name, value)
    }

    fn forget(&mut self, key: &str, name: &str) {
        forget(key, name);
    }

    fn remove(&mut self, key: &str) {
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key));
        }
    }

    fn prune(&mut self, key: &str) {
        let (mut opened, mut inside, mut values) = (HKEY::default(), 0, 0);
        let key = HSTRING::from(key);
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, &key, 0, KEY_READ, &mut opened).is_err() {
                return;
            }
            let known = RegQueryInfoKeyW(opened, PWSTR::null(), None, None, Some(&mut inside), None, None, Some(&mut values), None, None, None, None);
            let _ = RegCloseKey(opened);
            if known.is_ok() && inside == 0 && values == 0 {
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &key);
            }
        }
    }

    fn announce(&mut self) {
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
}

pub fn autostart() -> bool {
    // Нечётный первый байт — выключено в диспетчере задач.
    peek(RUN, NAME).is_some() && peek(APPROVED, NAME).is_none_or(|b| b & 1 == 0)
}

fn start_with_windows(exe: &Path) -> Result<(), String> {
    store_text(RUN, NAME, &format!("\"{}\" --background", exe.display()))
}

pub fn set_autostart(on: bool) {
    forget(APPROVED, NAME);
    if on {
        if let Err(e) = exe().and_then(|e| start_with_windows(&e)) {
            complain(&e);
        }
    } else {
        forget(RUN, NAME);
    }
}

pub fn open_presets() {
    let _ = Command::new("explorer.exe").arg(preset::user_dir()).spawn();
}

fn complain(text: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), w!("Quintex WM"), MB_OK | MB_ICONERROR);
    }
}

fn running() -> bool {
    match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Local\\quintex-running")) } {
        Ok(h) => {
            unsafe {
                let _ = CloseHandle(h);
            }
            true
        }
        Err(_) => false,
    }
}

/// Просит работающую программу выйти самой: она вернёт панель задач и допишет правки.
fn stop_running() -> Result<(), String> {
    let started = Instant::now();
    while running() {
        if started.elapsed() > Duration::from_secs(8) {
            return Err("Quintex WM is still running. Quit it from the tray and try again.".into());
        }
        crate::runtime::signal_quit();
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    // Сторож прошлой копии держит файл ещё мгновение после её выхода.
    let started = Instant::now();
    loop {
        match std::fs::copy(from, to) {
            Ok(_) => return Ok(()),
            Err(e) if started.elapsed() > Duration::from_secs(3) => return Err(format!("{}: {e}", to.display())),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn link(exe: &Path, at: &Path) -> windows::core::Result<()> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetIconLocation(&HSTRING::from(exe), 0)?;
        link.SetDescription(w!("Desktop constructor"))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(at), true)
    }
}

/// Ставит или обновляет программу и запускает её.
pub fn install() -> Result<(), String> {
    let text = |e: std::io::Error| e.to_string();
    let (me, home) = (exe()?, home()?);
    let target = home.join("quintex.exe");
    let shipped = home.join("presets");
    stop_running()?;

    std::fs::create_dir_all(&shipped).map_err(text)?;
    if me != target {
        copy(&me, &target)?;
    }
    // Свои пресеты лежат в папке пользователя, их установка не трогает.
    for (name, source) in preset::SHIPPED {
        std::fs::write(shipped.join(name), source).map_err(text)?;
    }

    link(&target, &shortcut()?).map_err(|e| e.to_string())?;
    let size = std::fs::metadata(&target).map_err(text)?.len() / 1024;
    store_text(UNINSTALL, "DisplayName", NAME)?;
    store_text(UNINSTALL, "DisplayVersion", env!("CARGO_PKG_VERSION"))?;
    store_text(UNINSTALL, "DisplayIcon", &target.display().to_string())?;
    store_text(UNINSTALL, "InstallLocation", &home.display().to_string())?;
    store_text(UNINSTALL, "UninstallString", &format!("\"{}\" --uninstall", target.display()))?;
    for (name, value) in [("EstimatedSize", size as u32), ("NoModify", 1), ("NoRepair", 1)] {
        store(UNINSTALL, name, REG_DWORD, &value.to_le_bytes())?;
    }
    if peek(RUN, NAME).is_some() {
        start_with_windows(&target)?;
    }
    // Через проводник: программа не должна зависеть от того, кто запустил установку.
    Command::new("explorer.exe").arg(&target).spawn().map_err(text)?;
    // Последним: без двойного щелчка по файлам программа всё равно должна работать.
    filetype::claim(&mut CurrentUser, &target)
}

/// Убирает программу. Пресеты пользователя в %APPDATA%\quintex остаются.
pub fn uninstall() -> Result<(), String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let home = home()?;
    stop_running()?;
    // Цвета в других программах: без нас их уже никто не вернёт.
    let stuck = crate::sync::restore();
    set_autostart(false);
    filetype::release(&mut CurrentUser);
    let _ = std::fs::remove_file(shortcut()?);
    for file in preset::files(&home.join("presets")) {
        let _ = std::fs::remove_file(file);
    }
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL));
        let mut text = format!("Quintex WM is removed.\nYour own presets are still in {}", preset::user_dir().display());
        if !stuck.is_empty() {
            text += &format!("\n\nSome colors could not be put back:\n{}", stuck.join("\n"));
        }
        MessageBoxW(None, &HSTRING::from(text), w!("Quintex WM"), MB_OK | MB_ICONINFORMATION);
    }
    // Себя удалить нельзя, пока работаем. Папки убираются, только если пусты.
    let (exe, presets, home) = (home.join("quintex.exe"), home.join("presets"), home.display());
    Command::new("cmd.exe")
        .raw_arg(format!(
            "/c ping -n 3 127.0.0.1 >nul & del /q \"{}\" & rmdir \"{}\" & rmdir \"{home}\"",
            exe.display(),
            presets.display()
        ))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Файл запустили двойным щелчком не с места установки: значит, хотят поставить.
pub fn offer() {
    let text = w!("Install Quintex WM?\n\nIt adds an island, a dock, a launcher and widgets on top of Windows, for your account only. The Win key opens its launcher; you can change that in Settings.\n\nTo remove it, open Windows Settings > Apps.");
    if unsafe { MessageBoxW(None, text, w!("Quintex WM"), MB_OKCANCEL | MB_ICONQUESTION) } == IDOK {
        run(install);
    }
}

/// Для запуска из командной строки: ошибку показываем окном, консоли у нас нет.
pub fn run(step: fn() -> Result<(), String>) {
    if let Err(e) = step() {
        complain(&e);
        std::process::exit(1);
    }
}
