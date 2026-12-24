//! Всё, что спрашиваем у Windows: часы, нагрузка, обои, плеер, полноэкранность.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::core::{w, Interface, GUID, HSTRING, PCWSTR};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager as Sessions,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Win32::Foundation::{FILETIME, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
use windows::Win32::System::SystemInformation::{GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    keybd_event, GetKeyboardLayout, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_A, VK_LWIN, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE,
    VK_MEDIA_PREV_TRACK, VK_N, VK_SPACE, VK_VOLUME_DOWN, VK_VOLUME_UP,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileDialog, IFileOpenDialog, IFileSaveDialog, SHQueryUserNotificationState, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsZoomed, MsgWaitForMultipleObjectsEx, SystemParametersInfoW, GWL_STYLE,
    MWMO_INPUTAVAILABLE, QS_ALLINPUT, SPI_GETDESKWALLPAPER, WS_CAPTION,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

use crate::backdrop::Backdrop;
use crate::block::{Art, Media, MediaKey, Network};
use crate::preset::Preset;
use crate::template::{self, Moment};

pub fn now() -> Moment {
    let t = unsafe { GetLocalTime() };
    Moment {
        year: t.wYear as i32,
        month: t.wMonth as u32,
        day: t.wDay as u32,
        weekday: t.wDayOfWeek as u32,
        hour: t.wHour as u32,
        minute: t.wMinute as u32,
        second: t.wSecond as u32,
    }
}

/// Время и дата в том виде, какой выбран в пресете.
pub fn clock(now: Moment, preset: &Preset) -> (String, String) {
    let format = |own: &Option<String>, usual: &str| template::moment(now, own.as_deref().filter(|f| !f.trim().is_empty()).unwrap_or(usual));
    (format(&preset.time_format, "%H:%M"), format(&preset.date_format, "%a, %e %b"))
}

pub fn uptime() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() / 1000 }
}

/// Постоянные диски: буква, занято, всего.
pub fn disks() -> Vec<(char, f64, f64)> {
    use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
    const FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(i, _)| mask >> i & 1 != 0)
        .filter_map(|(_, letter)| unsafe {
            let root = HSTRING::from(format!("{letter}:\\"));
            let (mut free, mut all) = (0u64, 0u64);
            if GetDriveTypeW(&root) != FIXED {
                return None;
            }
            GetDiskFreeSpaceExW(&root, None, Some(&mut all), Some(&mut free)).ok()?;
            Some((letter, all.saturating_sub(free) as f64, all as f64))
        })
        .collect()
}

/// Таймер дошёл до конца.
pub fn chime() {
    use windows::Win32::System::Diagnostics::Debug::MessageBeep;
    use windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK;
    unsafe {
        let _ = MessageBeep(MB_ICONASTERISK);
    }
}

pub fn lock() {
    drop(std::process::Command::new("rundll32").arg("user32.dll,LockWorkStation").spawn());
}

/// Файл, папка или адрес сайта — чем это обычно открывается.
pub fn open(target: &str) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let target = target.trim().trim_matches('"');
    if !target.is_empty() {
        unsafe {
            ShellExecuteW(None, windows::core::w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL);
        }
    }
}

/// Текст из буфера обмена.
pub fn clipboard() -> Option<String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const TEXT: u32 = 13;
    unsafe {
        OpenClipboard(None).ok()?;
        let text = GetClipboardData(TEXT).ok().and_then(|h| {
            let h = HGLOBAL(h.0);
            let p = GlobalLock(h) as *const u16;
            if p.is_null() {
                return None;
            }
            let all = std::slice::from_raw_parts(p, GlobalSize(h) / 2);
            let text = String::from_utf16_lossy(&all[..all.iter().position(|c| *c == 0).unwrap_or(all.len())]);
            let _ = GlobalUnlock(h);
            Some(text)
        });
        let _ = CloseClipboard();
        text.map(|t| t.replace("\r\n", "\n"))
    }
}

/// Кладёт текст в буфер обмена. false — не вышло, буфер прежний или пустой.
pub fn copy(text: &str) -> bool {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const TEXT: u32 = 13;
    let data: Vec<u16> = text.replace('\n', "\r\n").encode_utf16().chain([0]).collect();
    unsafe {
        let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2) else { return false };
        let place = GlobalLock(memory) as *mut u16;
        // Без окна-владельца Windows вправе не принять текст.
        if place.is_null() || OpenClipboard(GetActiveWindow()).is_err() {
            let _ = GlobalFree(memory);
            return false;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), place, data.len());
        let _ = GlobalUnlock(memory);
        // После удачи память принадлежит Windows.
        let done = EmptyClipboard().is_ok() && SetClipboardData(TEXT, HANDLE(memory.0)).is_ok();
        let _ = CloseClipboard();
        if !done {
            let _ = GlobalFree(memory);
        }
        done
    }
}

/// Обычный диалог Windows: ждёт ответа, поэтому не в главном потоке. None — передумали.
fn ask(dialog: &IFileDialog, title: PCWSTR, kind: PCWSTR, endings: PCWSTR) -> Option<PathBuf> {
    unsafe {
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: kind, pszSpec: endings }]).ok()?;
        dialog.SetTitle(title).ok()?;
        dialog.Show(None).ok()?;
        let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(name.0 as *const _));
        path
    }
}

fn dialog<T: Interface>(class: &GUID) -> windows::core::Result<T> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        CoCreateInstance(class, None, CLSCTX_ALL)
    }
}

pub fn pick_picture() -> Option<PathBuf> {
    let open: IFileOpenDialog = dialog(&FileOpenDialog).ok()?;
    ask(&open, w!("Choose a picture"), w!("Pictures"), w!("*.jpg;*.jpeg;*.png;*.gif;*.webp;*.bmp"))
}

pub fn pick_preset() -> Option<PathBuf> {
    let open: IFileOpenDialog = dialog(&FileOpenDialog).ok()?;
    ask(&open, w!("Open a preset"), w!("Quintex preset"), w!("*.quintex"))
}

/// Куда сохранить пресет; `name` — что предложить. Про замену прежнего файла Windows спросит сама.
pub fn place_preset(name: &str) -> Option<PathBuf> {
    let save = preset_dialog(name).ok()?;
    ask(&save, w!("Save this preset"), w!("Quintex preset"), w!("*.quintex"))
}

fn preset_dialog(name: &str) -> windows::core::Result<IFileSaveDialog> {
    let save: IFileSaveDialog = dialog(&FileSaveDialog)?;
    unsafe {
        save.SetDefaultExtension(w!("quintex"))?;
        save.SetFileName(&HSTRING::from(name))?;
    }
    Ok(save)
}

#[derive(Default)]
pub struct Load {
    idle: u64,
    total: u64,
}

impl Load {
    /// Загрузка CPU с прошлого вызова, 0..1.
    pub fn cpu(&mut self) -> f32 {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
            return 0.0;
        }
        let n = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
        // Время ядра уже включает простой.
        let (idle, total) = (n(idle), n(kernel) + n(user));
        let (di, dt) = (idle.saturating_sub(self.idle), total.saturating_sub(self.total));
        self.idle = idle;
        self.total = total;
        if dt == 0 {
            0.0
        } else {
            (1.0 - di as f32 / dt as f32).clamp(0.0, 1.0)
        }
    }
}

/// Занято и всего, байты.
pub fn memory() -> (f64, f64) {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    match unsafe { GlobalMemoryStatusEx(&mut m) } {
        Ok(()) => (m.ullTotalPhys.saturating_sub(m.ullAvailPhys) as f64, m.ullTotalPhys as f64),
        Err(_) => (0.0, 0.0),
    }
}

pub fn wallpaper_path() -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr().cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    let direct = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    if ok.is_ok() && direct.is_file() {
        return Some(direct);
    }
    // Копия, которую Windows держит у себя (слайд-шоу и т.п.).
    let cached = PathBuf::from(std::env::var_os("APPDATA")?).join("Microsoft/Windows/Themes/TranscodedWallpaper");
    cached.is_file().then_some(cached)
}

#[derive(Clone, Default)]
pub struct Shared {
    pub media: Arc<Mutex<Option<Media>>>,
    pub network: Arc<Mutex<Network>>,
    pub backdrop: Arc<Mutex<Option<Arc<Backdrop>>>>,
    /// Свежий список приложений, пока главный цикл его не забрал.
    pub apps: Arc<Mutex<Option<Vec<crate::apps::App>>>>,
}

/// Медленные вещи (WinRT, декодирование обоев) живут в фоне, чтобы анимация не дёргалась.
pub fn spawn_watchers(shared: Shared) {
    let media = shared.media.clone();
    std::thread::spawn(move || {
        let mut manager = None;
        let mut last: Option<Media> = None;
        loop {
            if manager.is_none() {
                manager = Sessions::RequestAsync().and_then(|op| op.get()).ok();
            }
            let now = manager.as_ref().and_then(|m| current_media(m, last.as_ref()));
            if let Ok(mut slot) = media.lock() {
                slot.clone_from(&now);
            }
            last = now;
            std::thread::sleep(Duration::from_millis(700));
        }
    });

    let network = shared.network.clone();
    std::thread::spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        loop {
            let now = read_network();
            if let Ok(mut slot) = network.lock() {
                *slot = now;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });

    let apps = shared.apps.clone();
    std::thread::spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        loop {
            if let (Ok(list), Ok(mut slot)) = (crate::apps::enumerate(), apps.lock()) {
                *slot = Some(list);
            }
            std::thread::sleep(Duration::from_secs(60));
        }
    });

    let backdrop = shared.backdrop;
    std::thread::spawn(move || loop {
        if let Some(fresh) = Backdrop::grab() {
            if let Ok(mut slot) = backdrop.lock() {
                *slot = Some(Arc::new(fresh));
            }
        }
        // Живые обои меняются, но под размытием это почти незаметно: часто снимать незачем.
        std::thread::sleep(Duration::from_secs(20));
    });
}

/// Обложка квадратом 192x192.
fn cover(props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties) -> Option<Art> {
    use windows::Storage::Streams::DataReader;
    let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.get().ok()?;
    let size = u32::try_from(stream.Size().ok()?).ok().filter(|s| (1..20_000_000).contains(s))?;
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    reader.LoadAsync(size).ok()?.get().ok()?;
    let mut bytes = vec![0; size as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    let img = image::load_from_memory(&bytes).ok()?.resize_to_fill(192, 192, image::imageops::FilterType::Triangle);
    // Прозрачность обложке ни к чему, а картинка нужна premultiplied.
    let rgba = image::DynamicImage::ImageRgb8(img.to_rgb8()).to_rgba8();
    tiny_skia::Pixmap::from_vec(rgba.into_raw(), tiny_skia::IntSize::from_wh(192, 192)?).map(|p| Art(Arc::new(p)))
}

/// Что играет прямо сейчас (для снимков). Отдельный поток: в главном ожидание WinRT зависает.
pub fn now_playing() -> Option<Media> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let manager = Sessions::RequestAsync().and_then(|op| op.get()).ok();
        let _ = tx.send(manager.and_then(|m| current_media(&m, None)));
    });
    rx.recv_timeout(Duration::from_secs(3)).ok().flatten()
}

fn current_media(manager: &Sessions, last: Option<&Media>) -> Option<Media> {
    let session = manager.GetCurrentSession().ok()?;
    let props = session.TryGetMediaPropertiesAsync().ok()?.get().ok()?;
    let title = props.Title().ok()?.to_string();
    if title.is_empty() {
        return None;
    }
    let playing = session
        .GetPlaybackInfo()
        .and_then(|i| i.PlaybackStatus())
        .is_ok_and(|s| s == Status::Playing);
    let artist = props.Artist().map(|a| a.to_string()).unwrap_or_default();
    // Обложку тянем только для нового трека; плееры иногда отдают её с опозданием.
    let same = last.filter(|m| m.title == title && m.artist == artist);
    let art = same.and_then(|m| m.art.clone()).or_else(|| cover(&props));
    Some(Media { title, artist, playing, art })
}

pub fn press(button: MediaKey) {
    let key = match button {
        MediaKey::Previous => VK_MEDIA_PREV_TRACK,
        MediaKey::PlayPause => VK_MEDIA_PLAY_PAUSE,
        MediaKey::Next => VK_MEDIA_NEXT_TRACK,
    };
    unsafe {
        keybd_event(key.0 as u8, 0, Default::default(), 0);
        keybd_event(key.0 as u8, 0, KEYEVENTF_KEYUP, 0);
    }
}

/// Показывает Windows, что поток жив. PeekMessage при пустой очереди до ядра не доходит, и цикл, занятый
/// анимацией, через секунду-другую считался бы зависшим: окна подменялись бы «призраками».
pub fn awake() {
    unsafe {
        MsgWaitForMultipleObjectsEx(None, 0, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
}

/// Номер сборки Windows: 22000 и дальше — Windows 11.
pub fn build() -> u32 {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let mut text = [0u16; 16];
    let mut size = std::mem::size_of_val(&text) as u32;
    let (key, name) = (windows::core::w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"), windows::core::w!("CurrentBuildNumber"));
    let done = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, name, RRF_RT_REG_SZ, None, Some(text.as_mut_ptr().cast()), Some(&mut size)) };
    if done.is_err() {
        return 0;
    }
    String::from_utf16_lossy(&text).trim_end_matches('\0').parse().unwrap_or(0)
}

/// Игра или видео на весь основной монитор: остров прячется.
pub fn fullscreen_active() -> bool {
    fullscreen(false)
}

/// То же, но с `anywhere` — на любом мониторе.
pub fn fullscreen(anywhere: bool) -> bool {
    unsafe {
        if let Ok(state) = SHQueryUserNotificationState() {
            if state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE {
                return true;
            }
        }
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return false;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class).max(0) as usize;
        // Рабочий стол тоже размером с экран.
        if matches!(String::from_utf16_lossy(&class[..n]).as_str(), "Progman" | "WorkerW" | crate::window::CLASS | crate::overview::CLASS) {
            return false;
        }
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut r = RECT::default();
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
        if !GetMonitorInfoW(monitor, &mut info).as_bool() || GetWindowRect(hwnd, &mut r).is_err() {
            return false;
        }
        // Развёрнутое окно с заголовком не в счёт, даже если панель задач скрыта.
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        if IsZoomed(hwnd).as_bool() && style & WS_CAPTION.0 == WS_CAPTION.0 {
            return false;
        }
        let m = info.rcMonitor;
        // Остров живёт на основном мониторе (начало координат 0,0).
        (anywhere || m.left == 0 && m.top == 0) && r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }
}

/// Заголовок активного окна; None — активно наше окно.
pub fn foreground_title() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class).max(0) as usize;
        match String::from_utf16_lossy(&class[..n]).as_str() {
            crate::window::CLASS | crate::menus::CLASS => None,
            "Progman" | "WorkerW" | "Shell_TrayWnd" => Some(String::new()),
            _ => {
                let mut title = [0u16; 256];
                let n = windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(hwnd, &mut title).max(0) as usize;
                Some(String::from_utf16_lossy(&title[..n]))
            }
        }
    }
}

fn combo(key: VIRTUAL_KEY) {
    unsafe {
        keybd_event(VK_LWIN.0 as u8, 0, Default::default(), 0);
        keybd_event(key.0 as u8, 0, Default::default(), 0);
        keybd_event(key.0 as u8, 0, KEYEVENTF_KEYUP, 0);
        keybd_event(VK_LWIN.0 as u8, 0, KEYEVENTF_KEYUP, 0);
    }
}

/// Окна самой Windows открываем её же сочетаниями.
pub fn switch_language() {
    combo(VK_SPACE);
}

pub fn quick_settings() {
    combo(VK_A);
}

pub fn notifications() {
    combo(VK_N);
}

pub fn volume(up: bool) {
    let key = if up { VK_VOLUME_UP } else { VK_VOLUME_DOWN };
    unsafe {
        keybd_event(key.0 as u8, 0, Default::default(), 0);
        keybd_event(key.0 as u8, 0, KEYEVENTF_KEYUP, 0);
    }
}

/// Раскладка активного окна двумя буквами; None — активно наше окно.
pub fn language() -> Option<String> {
    use windows::Win32::Globalization::{GetLocaleInfoW, LOCALE_SISO639LANGNAME};
    foreground_title()?;
    unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let id = GetKeyboardLayout(thread).0 as usize as u32 & 0xffff;
        let mut name = [0u16; 9];
        let n = GetLocaleInfoW(id, LOCALE_SISO639LANGNAME, Some(&mut name));
        (n > 1).then(|| String::from_utf16_lossy(&name[..n as usize - 1]).to_uppercase())
    }
}

pub fn battery() -> Option<(u32, bool)> {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.ok()?;
    // 128 — батареи нет, 255 — неизвестно.
    (s.BatteryFlag & 128 == 0 && s.BatteryLifePercent <= 100).then_some((s.BatteryLifePercent as u32, s.ACLineStatus == 1))
}

fn read_network() -> Network {
    use windows::Networking::Connectivity::NetworkInformation;
    match NetworkInformation::GetInternetConnectionProfile() {
        Ok(p) if p.IsWlanConnectionProfile().unwrap_or(false) => Network::Wifi,
        Ok(_) => Network::Wired,
        Err(_) => Network::Offline,
    }
}

pub fn power(action: &crate::block::Action) {
    use crate::block::Action;
    match action {
        Action::Sleep => unsafe {
            windows::Win32::System::Power::SetSuspendState(false, false, false);
        },
        // Штатный shutdown.exe: без /f, программы успеют спросить про несохранённое.
        Action::Restart => drop(std::process::Command::new("shutdown").args(["/r", "/t", "0"]).spawn()),
        Action::Shutdown => drop(std::process::Command::new("shutdown").args(["/s", "/t", "0"]).spawn()),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Поток с анимацией не ждёт сообщений, но зависшим считаться не должен. Окно за краем экрана и фокус не берёт.
    #[test]
    fn a_busy_loop_is_not_taken_for_a_hang() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::*;
        unsafe {
            let ex = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let h = CreateWindowExW(ex, w!("Static"), None, WS_POPUP | WS_VISIBLE, -4600, 200, 300, 200, None, None, None, None).unwrap();
            let started = std::time::Instant::now();
            let mut msg = MSG::default();
            while started.elapsed().as_secs_f32() < 6.5 {
                awake();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                assert!(!IsHungAppWindow(h).as_bool(), "зависло через {:.1?}", started.elapsed());
                std::thread::sleep(std::time::Duration::from_millis(13));
            }
            let _ = DestroyWindow(h);
        }
    }

    /// Окно не показываем: только собираем и спрашиваем, что в нём было бы.
    #[test]
    fn the_save_dialog_offers_a_name() {
        let save = preset_dialog("Night drive.quintex").unwrap();
        let name = unsafe { save.GetFileName() }.unwrap();
        assert_eq!(unsafe { name.to_string() }.unwrap(), "Night drive.quintex");
        unsafe { CoTaskMemFree(Some(name.0 as *const _)) };
    }

    /// Трогает буфер обмена, поэтому сам по себе не запускается.
    #[test]
    #[ignore]
    fn copied_text_comes_back() {
        for text in ["привет\nмир 🙂", "x"] {
            assert!(copy(text));
            assert_eq!(clipboard().as_deref(), Some(text));
        }
    }
}
