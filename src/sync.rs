//! Цвета пресета в других программах: Windows Terminal, VS Code, акцент Windows.
//! Что было до нас, лежит в `sync` рядом с пресетами и возвращается, когда переключатель выключают.
//! Выход из программы цвета не трогает.

mod accent;
mod json;
mod scheme;
mod terminal;

use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::HSTRING;
use windows::Win32::Storage::FileSystem::{ReplaceFileW, REPLACEFILE_IGNORE_MERGE_ERRORS};

use crate::palette::Palette;
use crate::preset::{self, Sync};
use crate::vscode;

/// Ползунок цвета сначала отпускают, потом мы пишем файлы.
const CALM: Duration = Duration::from_secs(1);
/// Живые обои чуть меняют палитру с каждым снимком, раз в 20 секунд: за такой мелочью не гонимся.
const DRIFT: Duration = Duration::from_secs(25);
/// Файл был занят или в нём опечатка: попробуем позже.
const RETRY: Duration = Duration::from_secs(30);

type Wish = (Sync, Palette);

#[derive(Default)]
pub struct Painter {
    /// Чего хочет пресет и с какого времени.
    wanted: Option<(Wish, Instant)>,
    done: Option<Wish>,
    failed: bool,
    work: Option<(Wish, JoinHandle<bool>)>,
}

/// Разница, которую на глаз не заметить.
fn close(a: Palette, b: Palette) -> bool {
    let all = |p: Palette| [p.background, p.accent, p.accent2, p.text, p.muted].map(|c| [c.0, c.1, c.2]).concat();
    all(a).iter().zip(all(b)).all(|(x, y)| x.abs_diff(y) <= 10)
}

impl Painter {
    /// Раз в полсекунды из главного цикла: работает, только когда что-то сменилось.
    pub fn set(&mut self, config: Sync, palette: Palette) {
        if self.work.as_ref().is_some_and(|w| w.1.is_finished()) {
            if let Some((wish, work)) = self.work.take() {
                self.finish(wish, work.join().unwrap_or(false), Instant::now());
            }
        }
        let due = self.due(config, palette, Instant::now());
        if let Some(wish) = due.filter(|_| self.work.is_none()) {
            // Недоделанная работа — это уже не прежние цвета.
            self.done = None;
            self.work = Some((wish, std::thread::spawn(move || {
                let errors = Places::real().map_or_else(Vec::new, |mut p| p.paint(wish));
                if !errors.is_empty() {
                    let _ = std::fs::write(preset::data_dir().join("error.txt"), errors.join("\n"));
                }
                errors.is_empty()
            })));
        }
    }

    /// Пора ли за работу и за какую.
    fn due(&mut self, config: Sync, palette: Palette, now: Instant) -> Option<Wish> {
        // Всё выключено — цвета ни на что не влияют.
        let wish = (config, if config == Sync::default() { Palette::default() } else { palette });
        if self.wanted.is_none_or(|(w, _)| w != wish) {
            (self.wanted, self.failed) = (Some((wish, now)), false);
        }
        let (_, since) = self.wanted.filter(|_| self.done != Some(wish))?;
        let wait = match self.done {
            _ if self.failed => RETRY,
            Some((c, p)) if c == config && close(p, palette) => DRIFT,
            _ => CALM,
        };
        (now.duration_since(since) >= wait).then_some(wish)
    }

    fn finish(&mut self, wish: Wish, well: bool, now: Instant) {
        if well {
            self.done = Some(wish);
        } else if let Some((_, since)) = self.wanted.as_mut().filter(|w| w.0 == wish) {
            (*since, self.failed) = (now, true);
        }
    }
}

/// Возвращает всё, что было до нас: перед удалением программы. В ответе — что вернуть не вышло.
pub fn restore() -> Vec<String> {
    Places::real().map_or_else(Vec::new, |mut p| p.paint((Sync::default(), Palette::default())))
}

/// Где лежат чужие настройки. В тестах — временные папки и ненастоящий реестр.
struct Places<R> {
    /// %LOCALAPPDATA%
    local: PathBuf,
    editors: Vec<PathBuf>,
    registry: R,
    store: PathBuf,
}

impl Places<accent::System> {
    fn real() -> Option<Self> {
        assert!(!cfg!(test), "tests must not touch real settings");
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        Some(Places { local, editors: vscode::homes(), registry: accent::System, store: preset::data_dir().join("sync") })
    }
}

impl<R: accent::Registry> Places<R> {
    /// Приводит чужие настройки к желаемому. Одна неудача другим не мешает.
    fn paint(&mut self, (config, palette): Wish) -> Vec<String> {
        let store = &self.store;
        let editors = store.join("vscode");
        let results = [
            if config.terminal { terminal::apply(&palette, &self.local, store) } else { terminal::restore(&self.local, store) },
            if config.vscode {
                folder(&editors).and_then(|()| vscode::apply(&palette, &self.editors, &editors))
            } else if editors.is_dir() {
                vscode::restore(&self.editors, &editors)
            } else {
                Ok(())
            },
            if config.accent { accent::apply(&palette, &mut self.registry, store) } else { accent::restore(&mut self.registry, store) },
        ];
        // Уходят только пустые папки.
        for dir in [&editors, store] {
            let _ = std::fs::remove_dir(dir);
        }
        results.into_iter().filter_map(Result::err).collect()
    }
}

fn folder(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Содержимое файла; None — файла нет.
fn look(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| format!("{}: not UTF-8", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Меняет файл разом: сбой посреди записи не оставит половину. `before` — что мы в нём прочли:
/// если за это время его сохранил кто-то ещё, не трогаем.
fn swap(path: &Path, before: Option<&str>, after: &str) -> Result<(), String> {
    let fail = |e: String| format!("{}: {e}", path.display());
    // Настройки бывают ссылкой на файл в другой папке: подменяем его, а не ссылку.
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let draft = real.with_extension("quintex-tmp");
    let write = || {
        use std::io::Write;
        let mut file = std::fs::File::create(&draft)?;
        file.write_all(after.as_bytes())?;
        file.sync_all()
    };
    let result = write().map_err(|e| fail(e.to_string())).and_then(|()| match look(path)? {
        now if now.as_deref() != before => Err(fail("changed by another program".into())),
        None => std::fs::rename(&draft, &real).map_err(|e| fail(e.to_string())),
        // В отличие от переименования сохраняет права и атрибуты прежнего файла.
        Some(_) => unsafe { ReplaceFileW(&HSTRING::from(&*real), &HSTRING::from(&*draft), None, REPLACEFILE_IGNORE_MERGE_ERRORS, None, None) }
            .map_err(|e| fail(e.message())),
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&draft);
    }
    result
}

/// Запись о том, что было до нас. Испорченную не заменяем: в ней чужие настройки.
fn recall<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    look(path)?.map(|s| serde_json::from_str(&s).map_err(|e| format!("{}: {e}", path.display()))).transpose()
}

fn remember<T: serde::Serialize>(path: &Path, what: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(what).map_err(|e| e.to_string())?;
    let before = look(path)?;
    if before.as_ref() == Some(&text) {
        return Ok(());
    }
    path.parent().map_or(Ok(()), folder)?;
    swap(path, before.as_deref(), &text)
}

fn forget(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
        _ => Ok(()),
    }
}

#[cfg(test)]
pub mod tests {
    use std::collections::BTreeMap;

    use super::accent::tests::Fake;
    use super::*;
    use crate::palette::Rgb;

    pub fn purple() -> Palette {
        Palette::default()
    }

    /// Своя пустая папка на каждый тест; уходит вместе с ним.
    pub struct Folder(PathBuf);

    pub fn folder(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("quintex-sync-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    impl std::ops::Deref for Folder {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Всё, что лежит в папке: и файлы до байта, и пустые папки.
    #[derive(Debug, PartialEq)]
    pub struct Files(BTreeMap<PathBuf, Option<Vec<u8>>>);

    impl Files {
        pub fn of(dir: &Path) -> Self {
            let mut all = BTreeMap::new();
            let mut queue = vec![dir.to_path_buf()];
            while let Some(d) = queue.pop() {
                for e in std::fs::read_dir(d).unwrap().flatten() {
                    let path = e.path();
                    all.insert(path.clone(), std::fs::read(&path).ok());
                    if path.is_dir() {
                        queue.push(path);
                    }
                }
            }
            Files(all)
        }

        pub fn is_empty(&self) -> bool {
            self.0.is_empty()
        }
    }

    const ALL: Sync = Sync { terminal: true, vscode: true, accent: true };

    fn accent(r: u8) -> Palette {
        Palette { accent: Rgb(r, 120, 200), ..purple() }
    }

    #[test]
    fn works_once_the_colour_has_settled() {
        let mut p = Painter::default();
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        // Ползунок едет: каждый раз отсчёт начинается заново.
        for i in 0..20 {
            assert_eq!(p.due(ALL, accent(100 + i as u8 * 5), at(i * 500)), None);
        }
        assert_eq!(p.due(ALL, accent(195), at(10_000)), None);
        assert_eq!(p.due(ALL, accent(195), at(10_500)), Some((ALL, accent(195))));
        p.finish((ALL, accent(195)), true, at(10_600));
        assert_eq!(p.due(ALL, accent(195), at(60_000)), None);
        // Живые обои дрожат: каждые 20 секунд чуть иначе.
        for i in 0..10 {
            for half in 0..40 {
                assert_eq!(p.due(ALL, accent(196 + i % 3), at(60_000 + i as u64 * 20_000 + half * 500)), None);
            }
        }
        // Но и мелкая правка доходит, если на ней остановились.
        assert_eq!(p.due(ALL, accent(199), at(300_000)), None);
        assert_eq!(p.due(ALL, accent(199), at(326_000)), Some((ALL, accent(199))));
    }

    #[test]
    fn failure_is_retried_later_and_all_off_needs_no_colours() {
        let mut p = Painter::default();
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        assert_eq!(p.due(ALL, accent(10), at(0)), None);
        assert!(p.due(ALL, accent(10), at(1)).is_some());
        p.finish((ALL, accent(10)), false, at(2));
        assert_eq!(p.due(ALL, accent(10), at(20)), None);
        assert!(p.due(ALL, accent(10), at(32)).is_some());
        // Другая просьба не ждёт.
        assert_eq!(p.due(ALL, accent(200), at(33)), None);
        assert!(p.due(ALL, accent(200), at(34)).is_some());

        let off = Sync::default();
        assert_eq!(p.due(off, accent(200), at(40)), None);
        let wish = p.due(off, accent(90), at(41)).unwrap();
        p.finish(wish, true, at(41));
        assert_eq!(p.due(off, accent(20), at(90)), None);
        assert_eq!(p.due(off, accent(20), at(99)), None);
    }

    #[test]
    fn switches_work_apart_and_leave_nothing_behind() {
        let root = folder("places");
        let local = root.join("Local");
        terminal::tests::plant(&local, terminal::tests::PLAIN, terminal::tests::TUNED);
        let mut places = Places { local: local.clone(), editors: Vec::new(), registry: Fake::usual(), store: root.join("sync") };
        let (before, theirs) = (Files::of(&root), Files::of(&local));
        assert!(places.paint((Sync::default(), purple())).is_empty());
        assert_eq!(Files::of(&root), before);

        let only = |terminal, accent| Sync { terminal, vscode: false, accent };
        assert!(places.paint((only(false, true), purple())).is_empty());
        assert_eq!(Files::of(&local), theirs);
        assert!(places.registry.values != Fake::usual().values);

        assert!(places.paint((only(true, false), purple())).is_empty());
        assert!(places.registry.values == Fake::usual().values && Files::of(&local) != theirs);

        assert!(places.paint((ALL, accent(20))).is_empty());
        assert!(places.paint((Sync::default(), accent(20))).is_empty());
        assert_eq!(Files::of(&root), before);
        assert!(places.registry.values == Fake::usual().values);
    }

    #[test]
    fn one_failure_does_not_stop_the_rest() {
        let root = folder("failure");
        let local = root.join("Local");
        terminal::tests::plant(&local, "{ broken", "{}");
        let mut places = Places { local, editors: Vec::new(), registry: Fake::usual(), store: root.join("sync") };
        assert_eq!(places.paint((ALL, purple())).len(), 1);
        assert!(places.registry.values != Fake::usual().values);
    }

    #[test]
    fn swap_respects_foreign_edits_links_and_read_only() {
        let dir = folder("swap");
        let file = dir.join("settings.json");
        swap(&file, None, "one").unwrap();
        // Пока мы думали, файл сохранил кто-то другой.
        std::fs::write(&file, "theirs").unwrap();
        assert!(swap(&file, Some("one"), "two").is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "theirs");
        // Появился там, где его не было.
        assert!(swap(&file, None, "two").is_err());
        // Только для чтения: значит, менять не велено.
        let mut rights = std::fs::metadata(&file).unwrap().permissions();
        rights.set_readonly(true);
        std::fs::set_permissions(&file, rights.clone()).unwrap();
        assert!(swap(&file, Some("theirs"), "two").is_err());
        #[allow(clippy::permissions_set_readonly_false)]
        rights.set_readonly(false);
        std::fs::set_permissions(&file, rights).unwrap();
        swap(&file, Some("theirs"), "two").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two");
        // Черновиков не остаётся.
        assert_eq!(std::fs::read_dir(&*dir).unwrap().count(), 1);
        // Ссылка остаётся ссылкой, меняется файл за ней. Создавать их Windows разрешает не всем.
        let other = folder("swap-link");
        let link = other.join("settings.json");
        if std::os::windows::fs::symlink_file(&file, &link).is_ok() {
            swap(&link, Some("two"), "three").unwrap();
            assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "three");
        } else {
            println!("no right to create links: not checked");
        }
    }
}
