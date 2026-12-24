//! Все приложения из shell:AppsFolder (и классические, и из Store), их иконки и счётчик запусков.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};

use tiny_skia::{IntSize, Pixmap};
use windows::core::{w, HSTRING, PWSTR};
use windows::Win32::Foundation::{HANDLE, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, IBindCtx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::icon::{framed, Icon};
use crate::menus::Menus;

#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub name: String,
    pub id: String,
}

/// Если крупной нет, Windows рисует мелкую в рамке: тогда просим размер поменьше.
const ICON_SIZES: [i32; 4] = [128, 64, 48, 32];

#[derive(Default)]
pub struct Apps {
    /// Отсортированы по имени.
    pub list: Vec<App>,
    pub launches: HashMap<String, u32>,
    pub menus: Menus,
    icons: RefCell<HashMap<String, Option<Rc<Icon>>>>,
    loader: RefCell<Option<Arc<Loader>>>,
}

/// Очередь к потоку, который достаёт иконки: на каждую уходит несколько миллисекунд, для кадра это много.
#[derive(Default)]
struct Loader {
    wanted: Mutex<Vec<String>>,
    wake: Condvar,
    done: Mutex<Vec<(String, Option<Icon>)>>,
}

impl Loader {
    fn run(&self) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let mut known = std::collections::HashSet::new();
        loop {
            let id = {
                let Ok(list) = self.wanted.lock() else { return };
                let Ok(mut list) = self.wake.wait_while(list, |l| l.is_empty()) else { return };
                list.remove(0)
            };
            // Пока иконка в пути, её просят снова.
            if known.insert(id.clone()) {
                let icon = load_icon(&id);
                let Ok(mut done) = self.done.lock() else { return };
                done.push((id, icon));
            }
        }
    }
}

fn take(p: PWSTR) -> String {
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// Долго (сотни мс): вызывать из фонового потока с инициализированным COM.
pub fn enumerate() -> windows::core::Result<Vec<App>> {
    let mut out = Vec::new();
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, HANDLE::default())?;
        let items: IEnumShellItems = folder.BindToHandler(None::<&IBindCtx>, &BHID_EnumItems)?;
        loop {
            let mut one = [None];
            if items.Next(&mut one, None).is_err() {
                break;
            }
            let Some(item) = one[0].take() else { break };
            let name = take(item.GetDisplayName(SIGDN_NORMALDISPLAY)?);
            let id = take(item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING)?);
            let low = name.to_lowercase();
            if name.is_empty() || name.starts_with("ms-resource:") || low.contains("uninstall") || low.contains("удалить") {
                continue;
            }
            out.push(App { name, id });
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out.dedup_by(|a, b| a.name == b.name);
    Ok(out)
}

fn load_icon(id: &str) -> Option<Icon> {
    picture(&format!("shell:AppsFolder\\{id}")).map(Icon::new)
}

/// Значок приложения или файла по его имени в оболочке Windows.
pub fn picture(name: &str) -> Option<Pixmap> {
    let factory: IShellItemImageFactory = unsafe { SHCreateItemFromParsingName(&HSTRING::from(name), None::<&IBindCtx>).ok()? };
    let mut best = None;
    for size in ICON_SIZES {
        let Some(pm) = icon_bitmap(&factory, size) else { continue };
        let done = !framed(&pm);
        best = Some(pm);
        if done {
            break;
        }
    }
    best
}

fn icon_bitmap(factory: &IShellItemImageFactory, px: i32) -> Option<Pixmap> {
    unsafe {
        let bitmap = factory.GetImage(SIZE { cx: px, cy: px }, SIIGBF_ICONONLY).ok()?;
        let mut info = BITMAP::default();
        GetObjectW(bitmap, std::mem::size_of::<BITMAP>() as i32, Some((&mut info as *mut BITMAP).cast()));
        let (w, h) = (info.bmWidth, info.bmHeight.abs());
        let mut data = vec![0u8; (w.max(0) * h * 4) as usize];
        let mut header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = CreateCompatibleDC(None);
        let lines = GetDIBits(dc, bitmap, 0, h as u32, Some(data.as_mut_ptr().cast()), &mut header, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bitmap);
        if lines == 0 || data.is_empty() {
            return None;
        }
        to_premultiplied_rgba(&mut data);
        Pixmap::from_vec(data, IntSize::from_wh(w as u32, h as u32)?)
    }
}

/// BGRA из GDI -> premultiplied RGBA. Бывает и прямая альфа, и вовсе без альфы.
fn to_premultiplied_rgba(data: &mut [u8]) {
    let no_alpha = data.chunks_exact(4).all(|p| p[3] == 0);
    let straight = data.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
    for p in data.chunks_exact_mut(4) {
        p.swap(0, 2);
        if no_alpha {
            p[3] = 255;
        } else if straight {
            let a = p[3] as u16;
            for c in &mut p[..3] {
                *c = (*c as u16 * a / 255) as u8;
            }
        }
    }
}

impl Apps {
    pub fn icon(&self, id: &str) -> Option<Rc<Icon>> {
        self.icons.borrow_mut().entry(id.to_string()).or_insert_with(|| load_icon(id).map(Rc::new)).clone()
    }

    /// Иконка, если она уже загружена; None — ещё нет, внутренний None — у приложения её нет.
    pub fn ready(&self, id: &str) -> Option<Option<Rc<Icon>>> {
        self.icons.borrow().get(id).cloned()
    }

    /// Загружает иконки в фоне. Прежний список забывается: важнее то, что нужно сейчас. true — что-то загрузилось.
    pub fn want(&self, ids: Vec<String>) -> bool {
        let mut loader = self.loader.borrow_mut();
        let loader = loader.get_or_insert_with(|| {
            let fresh = Arc::new(Loader::default());
            let own = fresh.clone();
            std::thread::spawn(move || own.run());
            fresh
        });
        if let Ok(mut wanted) = loader.wanted.lock() {
            *wanted = ids;
        }
        loader.wake.notify_one();
        let done = loader.done.lock().map(|mut d| std::mem::take(&mut *d)).unwrap_or_default();
        let any = !done.is_empty();
        self.icons.borrow_mut().extend(done.into_iter().map(|(id, icon)| (id, icon.map(Rc::new))));
        any
    }

    pub fn by_name(&self, name: &str) -> Option<&App> {
        self.list.iter().find(|a| a.name.eq_ignore_ascii_case(name))
    }

    pub fn load_usage(&mut self) {
        let text = std::fs::read_to_string(crate::preset::data_dir().join("usage.tsv")).unwrap_or_default();
        self.launches = text
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .filter_map(|(n, id)| Some((id.to_string(), n.parse().ok()?)))
            .collect();
    }

    pub fn count(&mut self, id: &str) {
        *self.launches.entry(id.to_string()).or_default() += 1;
        let text: String = self.launches.iter().map(|(id, n)| format!("{n}\t{id}\n")).collect();
        let _ = std::fs::write(crate::preset::data_dir().join("usage.tsv"), text);
    }

    /// Учитывает выбранное в меню Windows. true — что-то открылось, лаунчер больше не нужен.
    pub fn chosen(&mut self) -> bool {
        let chosen = self.menus.chosen();
        for (id, name) in &chosen {
            if matches!(name.as_str(), "open" | "opennewwindow" | "runas") {
                self.count(id);
            }
        }
        // Закрепить и открепить можно сразу несколько.
        chosen.iter().any(|(_, name)| !name.contains("pin"))
    }

    pub fn launch(&mut self, id: &str) {
        self.count(id);
        unsafe {
            ShellExecuteW(None, w!("open"), &HSTRING::from(format!("shell:AppsFolder\\{id}")), None, None, SW_SHOWNORMAL);
        }
    }
}
