//! Quintex WM: конструктор рабочего стола поверх explorer.
//! Win — лаунчер, правый клик — настройки. Свои клавиши: %APPDATA%\quintex\binds.toml.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appbar;
mod apps;
mod backdrop;
mod binds;
mod block;
mod blocks;
mod closing;
mod corner;
mod draw;
mod effects;
mod filetype;
mod flight;
mod frames;
mod hint;
mod icon;
mod icons;
mod inbox;
mod label;
mod layout;
mod logo;
mod menus;
mod morph;
mod motion;
mod notices;
mod overview;
mod palette;
mod preset;
mod runtime;
mod sense;
mod setup;
mod shade;
mod share;
mod sound;
mod spread;
mod stage;
mod sync;
mod system;
mod taskbar;
mod template;
mod text;
mod tiles;
mod tray;
mod vscode;
mod window;
mod winkey;

use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

fn main() {
    // Имя файла бывает и не из Юникода, а `args` на таком падает.
    let words: Vec<_> = std::env::args_os().collect();
    let args: Vec<String> = words.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    if let (Some("--guard"), Some(Ok(pid))) = (args.get(1).map(String::as_str), args.get(2).map(|p| p.parse())) {
        taskbar::guard(pid);
        return;
    }
    match args.get(1).map(String::as_str) {
        Some("--install") => return setup::run(setup::install),
        Some("--uninstall") => return setup::run(setup::uninstall),
        _ => {}
    }
    // quintex --snapshot <пресет.toml> <блок> <файл.png> [набранный текст]
    if args.get(1).is_some_and(|a| a == "--snapshot") && args.len() >= 5 {
        if let Err(e) = runtime::snapshot(&args[2], &args[3], &args[4], args.get(5).map_or("", String::as_str)) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    if args.len() == 1 && preset::beside().is_none() {
        return setup::offer();
    }
    // Окна консоли у нас нет, поэтому причину падения пишем в файл рядом с настройками.
    std::panic::set_hook(Box::new(|why| {
        let _ = std::fs::write(preset::data_dir().join("crash.txt"), why.to_string());
    }));
    // Файлы кладём раньше, чем узнаём, кто работает: кто бы ни оказался первым, он их найдёт.
    let _ = inbox::post(&inbox::dir(), &inbox::named(&words));
    // Второй экземпляр поверх первого не нужен.
    let _single = unsafe { CreateMutexW(None, false, w!("Local\\quintex-running")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // Повторный запуск открывает у уже работающего настройки и присланные файлы.
        runtime::signal_settings();
        return;
    }
    // При входе в Windows запускаемся молча, а запущенные рукой показываем своё окно.
    runtime::run(args.iter().all(|a| a != "--background"));
}
