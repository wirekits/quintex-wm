//! Неактивные окна просвечивают. Для этого чужому окну добавляется стиль WS_EX_LAYERED, а он не всякому
//! подходит, поэтому трогаем только те окна, про которые знаем, что им это не повредит. Активное окно всегда
//! остаётся таким, каким его сделала программа: стиль возвращаем, как только оно стало непрозрачным.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_SYSTEMBACKDROP_TYPE};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::{among, root, Row};
use crate::motion::glide;
use crate::stage::{outside, window};

/// Метка на окне, которому мы добавили стиль; в ней — каким он был. По ней окно находит сторож, если мы упадём.
pub const WORN: PCWSTR = w!("QuintexFade");
/// За сколько секунд окно проходит две трети пути к своей прозрачности.
const TIME: f32 = 0.09;
/// Столько ждём ответа программы, прежде чем менять стиль: зависшая задержала бы нас вместе с собой.
const PATIENCE: u32 = 200;
/// Зависшим окнам возвращаем стиль, когда они оживут; как часто проверяем.
const AGAIN: Duration = Duration::from_millis(500);

/// Как устроено окно: от этого зависит, переживёт ли оно чужой стиль.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Build {
    pub style: u32,
    pub ex: u32,
    pub class_style: u32,
    /// Наше собственное.
    pub own: bool,
    /// Стиль уже добавили мы.
    pub worn: bool,
    /// Фон рисует сама Windows: слюда, акрил.
    pub backdrop: bool,
    /// Внутри живёт современный интерфейс (XAML), который Windows кладёт поверх окна сама.
    pub island: bool,
}

unsafe fn build(hwnd: HWND) -> Build {
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let mut backdrop = 0u32;
    let _ = DwmGetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, (&mut backdrop as *mut u32).cast(), 4);
    let holds = |class: PCWSTR| FindWindowExW(hwnd, None, class, None).is_ok();
    Build {
        style: GetWindowLongW(hwnd, GWL_STYLE) as u32,
        ex: GetWindowLongW(hwnd, GWL_EXSTYLE) as u32,
        class_style: GetClassLongPtrW(hwnd, GCL_STYLE) as u32,
        own: pid == std::process::id(),
        worn: !GetPropW(hwnd, WORN).is_invalid(),
        // 0 — как решит Windows, 1 — никакого.
        backdrop: backdrop > 1,
        island: holds(w!("Windows.UI.Composition.DesktopWindowContentBridge")) || holds(w!("Microsoft.UI.Content.DesktopChildSiteBridge")),
    }
}

/// Окну можно добавить прозрачность, ничего в нём не сломав.
pub(super) fn fits(row: &Row, b: &Build) -> bool {
    let titled = b.style & WS_CAPTION.0 == WS_CAPTION.0;
    // Закреплённое поверх остальных держат на виду нарочно.
    if !row.seen || row.topmost || row.desktop || row.full || b.own || !titled || b.ex & WS_EX_TOOLWINDOW.0 != 0 {
        return false;
    }
    // Прозрачностью уже управляет сама программа.
    if b.ex & WS_EX_LAYERED.0 != 0 && !b.worn {
        return false;
    }
    // Картинку такого окна Windows не хранит (браузеры, Electron) или рисует по-своему: результат не предсказать.
    if b.ex & (WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_COMPOSITED.0) != 0 || b.backdrop || b.island {
        return false;
    }
    // С такими классами стиль не работает по документации; это игры и всё на OpenGL.
    b.class_style & (CS_OWNDC.0 | CS_CLASSDC.0) == 0
}

/// Что вышло из просьбы.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Fate {
    Worn,
    /// Обычный стиль вернулся или вернётся, как только программа оживёт.
    Bare,
    /// Сейчас не отвечает; попробовать можно позже.
    Hung,
    /// Права администратора, или программа сама снимает чужой стиль.
    Refused,
}

/// Программа разбирает свои сообщения.
unsafe fn answers(hwnd: HWND) -> bool {
    SendMessageTimeoutW(hwnd, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, PATIENCE, None).0 != 0
}

unsafe fn opacity(hwnd: HWND, alpha: u8) -> bool {
    SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA).is_ok()
}

/// Вид окна остаётся прежним, но прозрачность теперь можно менять.
pub(super) unsafe fn dress(hwnd: HWND) -> Fate {
    if !answers(hwnd) {
        return Fate::Hung;
    }
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    let worn = !GetPropW(hwnd, WORN).is_invalid();
    if ex & WS_EX_LAYERED.0 != 0 {
        return if worn && opacity(hwnd, 255) { Fate::Worn } else { Fate::Refused };
    }
    // Старший бит нужен, чтобы метка не была нулём.
    if SetPropW(hwnd, WORN, HANDLE((1usize << 32 | ex as usize) as *mut _)).is_err() {
        return Fate::Refused;
    }
    // Пока у окна есть стиль, но не задана прозрачность, на экране его нет. А смена стиля ждёт ответа программы,
    // и занятая тянула бы с ним кадр-другой. Поэтому стиль меняет помощник, а мы ловим миг, когда он появится.
    let (id, over, started) = (hwnd.0 as isize, AtomicBool::new(false), Instant::now());
    std::thread::scope(|s| {
        let change = || {
            SetWindowLongW(window(id), GWL_EXSTYLE, (ex | WS_EX_LAYERED.0) as i32);
            over.store(true, Relaxed);
        };
        let hired = std::thread::Builder::new().spawn_scoped(s, change).is_ok();
        while hired && !opacity(hwnd, 255) && !over.load(Relaxed) {
            if started.elapsed() < Duration::from_millis(50) {
                std::thread::yield_now();
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    });
    if opacity(hwnd, 255) {
        return Fate::Worn;
    }
    strip(hwnd);
    Fate::Refused
}

/// Возвращает окну его стиль. false — программа не отвечает; непрозрачным окно уже стало.
pub(super) unsafe fn strip(hwnd: HWND) -> bool {
    let was = GetPropW(hwnd, WORN);
    if was.is_invalid() {
        return true;
    }
    opacity(hwnd, 255);
    if !answers(hwnd) {
        return !IsWindow(hwnd).as_bool();
    }
    // Остальное в стиле программа могла поменять сама: возвращаем только своё.
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    let bare = ex & !WS_EX_LAYERED.0 | was.0 as usize as u32 & WS_EX_LAYERED.0;
    if bare != ex {
        SetWindowLongW(hwnd, GWL_EXSTYLE, bare as i32);
    }
    let _ = RemovePropW(hwnd, WORN);
    true
}

/// Возвращает стиль окнам, которые остались без присмотра после сбоя.
pub fn recover() {
    unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> BOOL {
        // `list` — указатель на Vec ниже, живёт весь вызов EnumWindows.
        if !GetPropW(hwnd, WORN).is_invalid() {
            (*(list.0 as *mut Vec<isize>)).push(hwnd.0 as isize);
        }
        TRUE
    }
    let mut lost: Vec<isize> = Vec::new();
    let started = Instant::now();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut lost as *mut Vec<isize> as isize));
        lost.retain(|h| !strip(window(*h)));
        // Зависшие уже непрозрачны; ждём их недолго, остальное сделает следующий запуск.
        while !lost.is_empty() && started.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(50));
            lost.retain(|h| !strip(window(*h)));
        }
    }
}

enum Job {
    Dress(isize),
    Strip(isize),
    /// Ответить, когда всё предыдущее сделано.
    Tell(Sender<()>),
}

/// Стиль меняет отдельный поток: чужая программа должна на это ответить, а кадры ждать её не могут.
struct Tailor {
    jobs: Sender<Job>,
    done: Receiver<(isize, Fate)>,
}

impl Tailor {
    fn hire() -> Self {
        let (jobs, orders) = channel();
        let (report, done) = channel();
        std::thread::spawn(move || unsafe { sew(orders, report) });
        Self { jobs, done }
    }
}

unsafe fn sew(orders: Receiver<Job>, report: Sender<(isize, Fate)>) {
    // Работы на доли миллисекунды, но прерывать её нельзя: на это время окно пропало бы с экрана.
    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    let mut hung: Vec<isize> = Vec::new();
    loop {
        let job = if hung.is_empty() { orders.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { orders.recv_timeout(AGAIN) };
        match job {
            Ok(Job::Dress(h)) => {
                hung.retain(|other| *other != h);
                let _ = report.send((h, dress(window(h))));
            }
            Ok(Job::Strip(h)) => {
                if !strip(window(h)) {
                    hung.push(h);
                }
                let _ = report.send((h, Fate::Bare));
            }
            Ok(Job::Tell(who)) => drop(who.send(())),
            Err(e) => {
                hung.retain(|h| !strip(window(*h)));
                if e == RecvTimeoutError::Disconnected {
                    if hung.is_empty() {
                        return;
                    }
                    std::thread::sleep(AGAIN);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    /// Ждём ответа портного с этого мига.
    Waiting(Instant),
    Worn,
}

struct Wear {
    stage: Stage,
    /// Должно просвечивать.
    sheer: bool,
    at: f32,
    alpha: u8,
}

#[derive(Default)]
pub struct Veil {
    worn: HashMap<isize, Wear>,
    /// Кто отказался: второй раз не просим.
    refused: HashSet<isize>,
    tailor: Option<Tailor>,
}

impl Veil {
    fn ask(&mut self, job: Job) -> Stage {
        let _ = self.tailor.get_or_insert_with(Tailor::hire).jobs.send(job);
        Stage::Waiting(Instant::now())
    }

    /// `lit` — окно из той же программы, что и активное: оно остаётся непрозрачным.
    fn consider(&mut self, r: &Row, lit: bool) {
        // Свёрнутое или с другого рабочего стола: никто его не видит, пусть остаётся как есть.
        if !r.seen || lit && !self.worn.contains_key(&r.hwnd) {
            return;
        }
        let h = window(r.hwnd);
        // Проверки трогают только собственные окна.
        if cfg!(test) && unsafe { GetPropW(h, w!("QuintexShadeTest")) }.is_invalid() {
            return;
        }
        let sheer = !lit && !outside(h) && fits(r, &unsafe { build(h) });
        if let Some(w) = self.worn.get_mut(&r.hwnd) {
            w.sheer = sheer;
        } else if sheer && !self.refused.contains(&r.hwnd) {
            let stage = self.ask(Job::Dress(r.hwnd));
            self.worn.insert(r.hwnd, Wear { stage, sheer, at: 1.0, alpha: 255 });
        }
    }

    pub fn judge(&mut self, rows: &[Row], front: isize) {
        let group = root(front, among(rows));
        for r in rows.iter().filter(|r| r.seen) {
            self.consider(r, root(r.hwnd, among(rows)) == group);
        }
        let open: HashSet<isize> = rows.iter().map(|r| r.hwnd).collect();
        self.worn.retain(|h, _| open.contains(h));
        self.refused.retain(|h| open.contains(h));
    }

    pub fn changed(&mut self, r: &Row, lit: bool) {
        if unsafe { IsWindow(window(r.hwnd)) }.as_bool() {
            return self.consider(r, lit);
        }
        self.worn.remove(&r.hwnd);
        self.refused.remove(&r.hwnd);
    }

    fn hear(&mut self, on: bool) {
        let news: Vec<_> = self.tailor.iter().flat_map(|t| t.done.try_iter()).collect();
        for (h, fate) in news {
            let Some(w) = self.worn.get_mut(&h) else { continue };
            match fate {
                Fate::Worn => w.stage = Stage::Worn,
                // Пока возвращали стиль, окно снова стало неактивным.
                Fate::Bare if w.sheer && on => {
                    let stage = self.ask(Job::Dress(h));
                    self.worn.insert(h, Wear { stage, sheer: true, at: 1.0, alpha: 255 });
                }
                Fate::Bare | Fate::Hung => drop(self.worn.remove(&h)),
                Fate::Refused => {
                    self.worn.remove(&h);
                    self.refused.insert(h);
                }
            }
        }
    }

    /// `fade` — насколько просвечивают неактивные окна. true — что-то ещё меняется.
    pub fn frame(&mut self, fade: f32, step: f32) -> bool {
        self.hear(fade > 0.0);
        let (mut busy, mut ready, mut lost) = (false, Vec::new(), Vec::new());
        for (h, w) in &mut self.worn {
            if let Stage::Waiting(since) = w.stage {
                // Если портной застрял надолго, кадры ради него не гоняем.
                busy |= since.elapsed() < Duration::from_secs(1);
                continue;
            }
            let sheer = w.sheer && fade > 0.0;
            let goal = if sheer { 1.0 - fade } else { 1.0 };
            w.at = glide(w.at, goal, step, TIME, 0.003);
            let alpha = (w.at * 255.0).round() as u8;
            if std::mem::replace(&mut w.alpha, alpha) != alpha && !unsafe { opacity(window(*h), alpha) } {
                lost.push(*h);
            } else if w.at != goal {
                busy = true;
            } else if !sheer {
                ready.push(*h);
            }
        }
        for h in ready {
            let stage = self.ask(Job::Strip(h));
            self.worn.entry(h).and_modify(|w| w.stage = stage);
            busy = true;
        }
        for h in lost {
            // Программа сняла стиль сама: спорить с ней не будем.
            self.ask(Job::Strip(h));
            self.worn.remove(&h);
            self.refused.insert(h);
        }
        if fade <= 0.0 && self.worn.is_empty() && self.tailor.take().is_some() {
            self.refused.clear();
        }
        busy
    }

    pub fn clear(&mut self) {
        self.refused.clear();
        let Some(t) = self.tailor.take() else { return };
        for (h, _) in self.worn.drain() {
            // Непрозрачным окно становится сразу, даже если программа зависла и стиль вернётся позже.
            unsafe { opacity(window(h), 255) };
            let _ = t.jobs.send(Job::Strip(h));
        }
        let (tell, told) = channel();
        let _ = t.jobs.send(Job::Tell(tell));
        let _ = told.recv_timeout(Duration::from_millis(800));
    }
}

impl Drop for Veil {
    fn drop(&mut self) {
        self.clear();
    }
}
