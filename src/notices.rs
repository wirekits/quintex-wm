//! Уведомления Windows: поток замечает новые и ставит их в очередь, остров показывает их по одному.
//! Чужая переписка живёт только в памяти: ни в файлы, ни в вывод её содержимое не попадает.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use tiny_skia::Pixmap;
use windows::core::{w, HSTRING};
use windows::UI::Notifications::Management::{UserNotificationListener as Listener, UserNotificationListenerAccessStatus as Access};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, ToastNotificationManager, ToastNotificationMode, UserNotification};

use crate::apps::{self, Apps};
use crate::block::Action;
use crate::blocks::dock;

/// Как часто спрашиваем о новых. Сообщать о них сама Windows соглашается только программам из пакета,
/// остальным на просьбу отвечает «Element not found». Ответ на вопрос приходит за 3–11 мс.
const EVERY: Duration = Duration::from_millis(700);
/// Сколько ждут своей очереди: целую пачку никто не досмотрит, а в центре уведомлений они остаются все.
const MOST: usize = 5;

pub struct Notice {
    pub id: u32,
    pub app: String,
    pub title: String,
    /// Строки разделены переводом строки.
    pub text: String,
    pub icon: Option<Pixmap>,
}

/// Без содержимого: случайная отладочная печать не должна показать чужое письмо.
impl std::fmt::Debug for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Notice({})", self.id)
    }
}

struct Waiting {
    notice: Arc<Notice>,
    /// AppUserModelId приложения, которое его прислало.
    source: String,
}

#[derive(Default)]
struct State {
    /// Первое сейчас на экране.
    queue: VecDeque<Waiting>,
    /// Закрытые крестиком: их нужно убрать и из центра уведомлений.
    closed: Vec<u32>,
    on: bool,
    quiet: bool,
    refused: bool,
    running: bool,
}

/// Общая очередь: копии смотрят в одно и то же.
#[derive(Clone, Default)]
pub struct Notices(Arc<(Mutex<State>, Condvar)>);

impl PartialEq for Notices {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for Notices {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Notices({})", self.with(|s| s.queue.len()))
    }
}

/// Что потоку делать на этом круге.
struct Round {
    /// Уведомления только что включили: всё, что уже лежит в центре, старое.
    again: bool,
    quiet: bool,
    closed: Vec<u32>,
}

impl Notices {
    fn with<T: Default>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        self.0 .0.lock().map(|mut s| f(&mut s)).unwrap_or_default()
    }

    /// Раз в полсекунды из главного цикла. `quiet` — экран занят целиком: новое пропускаем, а не копим.
    pub fn set(&self, on: bool, quiet: bool) {
        let start = self.with(|s| {
            if !on || quiet {
                s.queue.clear();
            }
            (s.on, s.quiet) = (on, quiet);
            s.refused &= on;
            let start = on && !s.running;
            s.running |= on;
            start
        });
        self.0 .1.notify_one();
        if start {
            let own = self.clone();
            std::thread::spawn(move || own.watch());
        }
    }

    /// То, что пора показывать. Остаётся первым, пока не скажут `done` или `dismiss` или пока его не закроют в самой Windows.
    pub fn first(&self) -> Option<Arc<Notice>> {
        self.with(|s| s.queue.front().map(|w| w.notice.clone()))
    }

    /// Сколько стоит за первым.
    pub fn waiting(&self) -> usize {
        self.with(|s| s.queue.len().saturating_sub(1))
    }

    /// Windows не пускает нас к уведомлениям.
    pub fn refused(&self) -> bool {
        self.with(|s| s.refused)
    }

    /// Показали достаточно. В центре уведомлений оно остаётся.
    pub fn done(&self, id: u32) {
        self.with(|s| s.queue.retain(|w| w.notice.id != id));
    }

    /// Закрыли крестиком: убираем и отсюда, и из центра уведомлений.
    pub fn dismiss(&self, id: u32) {
        self.with(|s| {
            s.queue.retain(|w| w.notice.id != id);
            s.closed.push(id);
        });
        self.0 .1.notify_one();
    }

    /// Чем открыть приложение, приславшее уведомление. Само оно со сцены уходит.
    pub fn open(&self, id: u32, apps: &Apps) -> Action {
        let found = self.with(|s| s.queue.iter().find(|w| w.notice.id == id).map(|w| (w.source.clone(), w.notice.app.clone())));
        self.done(id);
        let Some((source, name)) = found else { return Action::None };
        match dock::window_of(&source, &name) {
            // Оно и так перед глазами, а `FocusWindow` свернул бы его.
            Some((_, true)) => Action::None,
            Some((window, false)) => Action::FocusWindow(window),
            None if apps.list.iter().any(|a| a.id == source) => Action::Launch(source),
            // Своего окна у приславшего нет (например, это сама Windows): остаётся показать оригинал.
            None => Action::Notifications,
        }
    }

    pub fn push(&self, notice: Notice, source: String) {
        self.with(|s| {
            s.queue.push_back(Waiting { notice: Arc::new(notice), source });
            // Первое на экране, поэтому лишним становится самое старое из ждущих.
            if s.queue.len() > MOST + 1 {
                s.queue.remove(1);
            }
        });
    }

    /// Как будто Windows нам отказала.
    #[cfg(test)]
    pub fn refuse(&self) {
        self.with(|s| s.refused = true);
    }

    /// Ждёт следующего круга; пока уведомления выключены — сколько угодно.
    fn round(&self) -> Option<Round> {
        let (state, bell) = &*self.0;
        let s = state.lock().ok()?;
        let (mut s, _) = bell.wait_timeout_while(s, EVERY, |s| s.on && s.closed.is_empty()).ok()?;
        let again = !s.on;
        while !s.on {
            s = bell.wait(s).ok()?;
        }
        Some(Round { again, quiet: s.quiet, closed: std::mem::take(&mut s.closed) })
    }

    /// Сверяет очередь с тем, что сейчас лежит в центре уведомлений, и говорит, какие из них показать.
    fn compare(&self, known: &mut Option<Vec<u32>>, now: Vec<u32>, quiet: bool) -> Vec<u32> {
        // Закрытое или открытое в самой Windows показывать уже незачем.
        self.with(|s| s.queue.retain(|w| now.contains(&w.notice.id)));
        let fresh = match known {
            Some(known) if !quiet => now.iter().copied().filter(|id| !known.contains(id)).collect(),
            _ => Vec::new(),
        };
        *known = Some(now);
        fresh
    }

    fn watch(self) {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let mut known = None;
        let mut asked = false;
        let mut pictures = HashMap::new();
        while let Some(round) = self.round() {
            if round.again {
                known = None;
            }
            let listener = listener(&mut asked);
            self.with(|s| s.refused = listener.is_none());
            let Some(listener) = listener else {
                known = None;
                continue;
            };
            for id in round.closed {
                let _ = listener.RemoveNotification(id);
            }
            let Ok(all) = toasts(&listener) else { continue };
            let fresh = self.compare(&mut known, all.iter().map(|(id, _)| *id).collect(), round.quiet);
            if fresh.is_empty() || hushed() {
                continue;
            }
            for (_, toast) in all.iter().filter(|(id, _)| fresh.contains(id)) {
                if let Some((notice, source)) = read(toast, &mut pictures).filter(|(_, source)| !muted(source)) {
                    self.push(notice, source);
                }
            }
        }
    }
}

/// Доступ к уведомлениям. Если пользователя о нём ещё не спрашивали, спрашивает сама Windows, один раз за запуск.
fn listener(asked: &mut bool) -> Option<Listener> {
    let listener = Listener::Current().ok()?;
    let mut status = listener.GetAccessStatus().ok()?;
    if status == Access::Unspecified && !std::mem::replace(asked, true) && !cfg!(test) {
        status = listener.RequestAccessAsync().ok()?.get().ok()?;
    }
    (status == Access::Allowed).then_some(listener)
}

/// Всё, что лежит в центре уведомлений, от старых к новым.
fn toasts(listener: &Listener) -> windows::core::Result<Vec<(u32, UserNotification)>> {
    let list = listener.GetNotificationsAsync(NotificationKinds::Toast)?.get()?;
    let mut all: Vec<_> = list.into_iter().filter_map(|n| Some((n.Id().ok()?, n))).collect();
    all.sort_by_key(|(id, n)| (n.CreationTime().map_or(0, |t| t.UniversalTime), *id));
    Ok(all)
}

/// Включено «Не беспокоить».
fn hushed() -> bool {
    let mode = ToastNotificationManager::GetDefault().and_then(|m| m.NotificationMode());
    mode.is_ok_and(|m| m != ToastNotificationMode::Unrestricted)
}

/// Пользователь выключил этому приложению всплывающие уведомления: в центре они есть, а на экране не нужны.
fn muted(source: &str) -> bool {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let key = HSTRING::from(format!("Software\\Microsoft\\Windows\\CurrentVersion\\Notifications\\Settings\\{source}"));
    let (mut shows, mut size) = (1u32, 4u32);
    let found = unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, w!("ShowBanner"), RRF_RT_REG_DWORD, None, Some((&mut shows as *mut u32).cast()), Some(&mut size)) };
    found.is_ok() && shows == 0
}

/// Пробелы и переводы строк внутри одной надписи на виде сказываться не должны, а длинное всё равно обрежется.
fn tidy(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(400).collect()
}

/// Первая надпись — заголовок, остальные — текст. None — показывать нечего.
fn sort(texts: Vec<String>) -> Option<(String, String)> {
    let mut lines = texts.iter().map(|t| tidy(t)).filter(|t| !t.is_empty());
    Some((lines.next()?, lines.take(4).collect::<Vec<_>>().join("\n")))
}

fn read(toast: &UserNotification, pictures: &mut HashMap<String, Option<Pixmap>>) -> Option<(Notice, String)> {
    let visual = toast.Notification().ok()?.Visual().ok()?;
    let binding = visual.GetBinding(&KnownNotificationBindings::ToastGeneric().ok()?).or_else(|_| visual.Bindings()?.GetAt(0)).ok()?;
    let texts = binding.GetTextElements().ok()?.into_iter().filter_map(|t| t.Text().ok()).map(|t| t.to_string()).collect();
    let (title, text) = sort(texts)?;
    // У сообщений самой Windows сведений о приложении может не быть.
    let info = toast.AppInfo().ok();
    let source = info.as_ref().and_then(|i| i.AppUserModelId().ok()).map(|s| s.to_string()).unwrap_or_default();
    let app = info.and_then(|i| i.DisplayInfo().ok()?.DisplayName().ok()).map(|s| tidy(&s.to_string())).filter(|s| !s.is_empty());
    let icon = pictures.entry(source.clone()).or_insert_with(|| picture(&source)).clone();
    Some((Notice { id: toast.Id().ok()?, app: app.unwrap_or("Notification".into()), title, text, icon }, source))
}

/// Тот же значок, что в доке и лаунчере. Оболочка Windows рассчитана на однопоточный COM, а здесь он другой.
fn picture(source: &str) -> Option<Pixmap> {
    let id = source.to_string();
    let load = move || unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        apps::picture(&format!("shell:AppsFolder\\{id}"))
    };
    if source.is_empty() { None } else { std::thread::spawn(load).join().ok().flatten() }
}

/// Выдуманные уведомления для снимков (`--snapshot`): номер — цифра.
pub fn sample(number: char) -> Option<(Notice, String)> {
    const ALL: [(&str, &str, &str, &str); 4] = [
        ("Clock", "Stand-up in 10 minutes", "Second floor, room 4", "Microsoft.WindowsAlarms_8wekyb3d8bbwe!App"),
        ("Sample Chat", "Anna", "Are you coming tonight? We booked a table for seven, and there is still a free seat if you want to bring someone along with you.", ""),
        ("Snipping Tool", "Screenshot saved", "", "Microsoft.ScreenSketch_8wekyb3d8bbwe!App"),
        ("Microsoft Store", "Очень длинный заголовок, который в одну строку никак не помещается", "Обновлено приложений: 3\nПерезапускать ничего не нужно", "Microsoft.WindowsStore_8wekyb3d8bbwe!App"),
    ];
    let at = number.to_digit(10)? as usize;
    let (app, title, text, source) = *ALL.get(at)?;
    Some((Notice { id: at as u32 + 1, app: app.into(), title: title.into(), text: text.into(), icon: picture(source) }, source.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(id: u32) -> Notice {
        Notice { id, app: "Sample".into(), title: format!("Title {id}"), text: "Text".into(), icon: None }
    }

    fn ids(n: &Notices) -> Vec<u32> {
        n.with(|s| s.queue.iter().map(|w| w.notice.id).collect())
    }

    #[test]
    fn only_what_came_after_the_start_is_shown() {
        let n = Notices::default();
        let mut known = None;
        assert!(n.compare(&mut known, vec![1, 2], false).is_empty());
        assert_eq!(n.compare(&mut known, vec![1, 2, 3, 4], false), [3, 4]);
        assert!(n.compare(&mut known, vec![1, 2, 3, 4], false).is_empty());
        // Пришедшее за время игры не показывается и после неё.
        assert!(n.compare(&mut known, vec![1, 2, 3, 4, 5], true).is_empty());
        assert_eq!(n.compare(&mut known, vec![4, 5, 6], false), [6]);
    }

    #[test]
    fn the_queue_keeps_the_first_and_the_newest() {
        let n = Notices::default();
        (1..=9).for_each(|id| n.push(notice(id), "App".into()));
        assert_eq!(ids(&n), [1, 5, 6, 7, 8, 9]);
        assert_eq!((n.first().map(|f| f.id), n.waiting()), (Some(1), MOST));
        n.done(1);
        n.dismiss(6);
        assert_eq!(ids(&n), [5, 7, 8, 9]);
        // Из Windows уходит только закрытое крестиком.
        assert_eq!(n.with(|s| s.closed.clone()), [6]);
        // Закрыли в самой Windows — пропало и у нас.
        n.compare(&mut Some(vec![]), vec![8], false);
        assert_eq!(ids(&n), [8]);
        n.with(|s| (s.on, s.running) = (true, true));
        n.set(true, true);
        assert!(n.first().is_none());
    }

    #[test]
    fn a_round_waits_until_it_is_needed() {
        let n = Notices::default();
        let own = n.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Some(r) = own.round() {
                if tx.send((r.again, r.quiet, r.closed)).is_err() {
                    return;
                }
            }
        });
        let next = |limit: u64| rx.recv_timeout(Duration::from_millis(limit)).ok();
        assert_eq!(next(900), None);
        // `running` уже стоит: настоящий поток в тесте не нужен.
        n.with(|s| s.running = true);
        n.set(true, false);
        assert_eq!(next(2000), Some((true, false, vec![])));
        assert_eq!(next(2000), Some((false, false, vec![])));
        n.dismiss(7);
        assert_eq!(next(300), Some((false, false, vec![7])));
    }

    #[test]
    fn texts_become_a_title_and_lines() {
        let of = |all: &[&str]| sort(all.iter().map(|s| s.to_string()).collect());
        assert_eq!(of(&["  ", "Anna\r\n", "Are you\n coming? ", "", "At seven"]), Some(("Anna".into(), "Are you coming?\nAt seven".into())));
        assert_eq!(of(&["Only a title"]), Some(("Only a title".into(), String::new())));
        assert_eq!(of(&["", " \n"]), None);
        assert_eq!(tidy(&"я".repeat(900)).chars().count(), 400);
    }

    #[test]
    fn contents_never_reach_the_debug_output() {
        let n = Notices::default();
        n.push(notice(3), "App".into());
        let info = crate::block::Info { notices: n.clone(), ..Default::default() };
        let all = format!("{:?} {:?} {:?}", n.first(), n, info);
        assert!(!all.contains("Title") && !all.contains("Text") && all.contains("Notice(3)"), "{all}");
    }

    /// Чем отвечает настоящая Windows программе без пакета. Печатает только состояния и количества, доступ не просит.
    /// `cargo test -- --ignored --nocapture windows_answers`; QUINTEX_WATCH=600 — столько секунд ждать новых уведомлений.
    #[test]
    #[ignore]
    fn windows_answers_without_a_package() {
        let seconds = std::env::var("QUINTEX_WATCH").ok().and_then(|s| s.parse().ok()).unwrap_or(2);
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            let listener = Listener::Current().expect("слушатель есть и без пакета");
            println!("доступ {:?}, не беспокоить {}", listener.GetAccessStatus(), hushed());
            let event = listener.NotificationChanged(&windows::Foundation::TypedEventHandler::new(|_, _| Ok(())));
            println!("событие {:?}", event.map_err(|e| e.code()));
            let (n, mut known, mut pictures) = (Notices::default(), None, HashMap::new());
            let started = std::time::Instant::now();
            let mut spent = Vec::new();
            while started.elapsed().as_secs() < seconds {
                let asked = std::time::Instant::now();
                let all = toasts(&listener).expect("список открыт");
                spent.push(asked.elapsed());
                let fresh = n.compare(&mut known, all.iter().map(|(id, _)| *id).collect(), false);
                for (_, toast) in all.iter().filter(|(id, _)| fresh.contains(id)) {
                    match read(toast, &mut pictures) {
                        Some((n, source)) => println!(
                            "{} с: новое, приложение {}, заголовок {}, строк {}, значок {}, без баннера {}",
                            started.elapsed().as_secs(), !n.app.is_empty(), !n.title.is_empty(), n.text.lines().count(), n.icon.is_some(), muted(&source)
                        ),
                        None => println!("{} с: новое, но пустое", started.elapsed().as_secs()),
                    }
                }
                std::thread::sleep(EVERY);
            }
            spent.sort();
            println!("в центре {}, вопросов {}, обычный {:.1?}, самый долгий {:.1?}", known.map_or(0, |k| k.len()), spent.len(), spent[spent.len() / 2], spent[spent.len() - 1]);
        })
        .join()
        .unwrap();
    }
}
