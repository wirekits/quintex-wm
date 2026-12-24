//! Файлы пресетов, которые попросили открыть из проводника. Каждый двойной щелчок запускает новую копию программы:
//! она оставляет письмо с именами файлов в папке, а забирает его та, что работает.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::Storage::FileSystem::{DELETE, FILE_FLAG_DELETE_ON_CLOSE, FILE_GENERIC_READ};

use crate::preset;

pub const EXTENSION: &str = "quintex";
/// Длиннее не бывает и целая командная строка.
const LONGEST: u64 = 1 << 17;
/// Сколько ждём следующего письма и сколько раз.
const PAUSE: Duration = Duration::from_millis(150);
const ROUNDS: usize = 20;

pub fn dir() -> PathBuf {
    preset::data_dir().join("inbox")
}

/// Полное имя файла пресета. На месте ли он, смотрим перед самым открытием.
fn ours(path: &Path) -> bool {
    let Some(Component::Prefix(root)) = path.components().next() else { return false };
    // Устройства и потоки внутри чужих файлов тоже умеют называться «…quintex».
    let device = matches!(root.kind(), Prefix::DeviceNS(_) | Prefix::Verbatim(_));
    let stream = path.file_name().is_some_and(|n| n.encode_wide().any(|c| c == u16::from(b':')));
    !device && !stream && path.is_absolute() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION))
}

/// Файлы пресетов среди слов командной строки.
pub fn named(words: &[OsString]) -> Vec<PathBuf> {
    words.iter().map(PathBuf::from).filter(|p| ours(p)).collect()
}

/// Оставляет письмо. Пока оно пишется, открыть его нельзя, поэтому недописанное никто не заберёт.
pub fn post(dir: &Path, files: &[PathBuf]) -> std::io::Result<()> {
    static SENT: AtomicU32 = AtomicU32::new(0);
    if files.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    // Имена бывают и не из Юникода, поэтому пишем их так, как их хранит Windows.
    let text: Vec<u8> = files.iter().flat_map(|f| f.as_os_str().encode_wide().chain([0])).flat_map(u16::to_le_bytes).collect();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    // По имени письма видно, какое отправлено раньше.
    let letter = dir.join(format!("{now:024}-{}-{}", std::process::id(), SENT.fetch_add(1, Relaxed)));
    std::fs::OpenOptions::new().write(true).create_new(true).share_mode(0).open(letter)?.write_all(&text)
}

/// Имена из письма. Последнее без нуля в конце — оборванное.
fn files(text: &[u8]) -> Vec<PathBuf> {
    let text: Vec<u16> = text.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let Some(end) = text.iter().rposition(|c| *c == 0) else { return Vec::new() };
    named(&text[..end].split(|c| *c == 0).map(OsString::from_wide).collect::<Vec<_>>())
}

/// Забирает письма по порядку. Второе — остались ли такие, до которых пока не добраться.
fn take(dir: &Path) -> (Vec<PathBuf>, bool) {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut letters: Vec<PathBuf> = entries.filter(|e| e.file_type().is_ok_and(|t| t.is_file())).map(|e| e.path()).collect();
    letters.sort();
    let (mut all, mut stuck) = (Vec::new(), false);
    for letter in letters {
        let mut text = Vec::new();
        // Открыть может только один, а прочитанное исчезает само: дважды письмо не достанется никому.
        let alone = std::fs::OpenOptions::new().access_mode(FILE_GENERIC_READ.0 | DELETE.0).share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0).open(&letter);
        match alone.and_then(|f| f.take(LONGEST).read_to_end(&mut text)) {
            Ok(_) => all.extend(files(&text)),
            Err(_) => stuck |= letter.exists(),
        }
    }
    (all, stuck)
}

/// Забирает всё присланное. На несколько выделенных файлов проводник запускает столько же копий, поэтому ждём, пока письма не иссякнут.
pub fn gather(dir: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = Vec::new();
    for _ in 0..ROUNDS {
        let (files, stuck) = take(dir);
        if files.is_empty() && !stuck {
            break;
        }
        for file in files {
            // Нетерпеливые щёлкают несколько раз.
            if !all.contains(&file) {
                all.push(file);
            }
        }
        std::thread::sleep(PAUSE);
    }
    all
}

/// Открывает файлы по одному. Отдаёт последний удавшийся пресет и что сказать пользователю.
pub fn open(files: &[PathBuf], import: impl Fn(&Path) -> Result<Option<PathBuf>, String>) -> (Option<PathBuf>, Option<Result<String, String>>) {
    let (mut added, mut failed) = (Vec::new(), Vec::new());
    for file in files {
        // После щелчка файл могли убрать.
        match if file.is_file() { import(file) } else { Err("The file is not there any more".into()) } {
            Ok(preset) => added.extend(preset),
            Err(why) => failed.push((file.file_name().unwrap_or(OsStr::new("")).to_string_lossy(), why)),
        }
    }
    let good = match added.len() {
        0 => None,
        1 => Some("Preset added".to_string()),
        n => Some(format!("{n} presets added")),
    };
    let bad = match failed.as_slice() {
        [] => None,
        [(_, why)] if files.len() == 1 => Some(why.clone()),
        [(name, why)] => Some(format!("{name}: {why}")),
        [(name, why), ..] => Some(format!("{} files did not open. {name}: {why}", failed.len())),
    };
    let news = match (good, bad) {
        (Some(good), Some(bad)) => Some(Err(format!("{good}. {bad}"))),
        (None, Some(bad)) => Some(Err(bad)),
        (good, None) => good.map(Ok),
    };
    (added.pop(), news)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Папка, которая исчезает вместе с тестом.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("quintex-inbox-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }

        fn file(&self, name: impl AsRef<Path>) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, "x").unwrap();
            path
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn count(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |d| d.count())
    }

    #[test]
    fn only_full_names_of_our_files_are_taken() {
        let good = [r"C:\a\b.quintex", r"C:\a b\Мой (1) & %TEMP%.QUINTEX", r"\\server\share\x.quintex", r"\\?\C:\deep\x.quintex", r"D:\a.b.quintex"];
        let bad = [
            "x.quintex", r"a\x.quintex", r"C:x.quintex", r"\x.quintex", r"C:\x.toml", r"C:\x.quintex.exe", r"C:\quintex", r"C:\x.exe:y.quintex",
            r"\\.\pipe\x.quintex", r"\\?\pipe\x.quintex", "", "--install", "--background", "https://a.b/x.quintex", r"C:\",
        ];
        let words: Vec<OsString> = good.iter().chain(&bad).map(OsString::from).collect();
        assert_eq!(named(&words), good.map(PathBuf::from));
    }

    #[test]
    fn odd_names_arrive_unchanged_and_in_order() {
        let t = Temp::new("odd");
        // Одинокая половина суррогатной пары: такое имя Windows допускает, а строкой оно не станет.
        let broken = OsString::from_wide(&[0x43, 0x3A, 0x5C, 0xD800, 0x21, 0x2E, 0x71, 0x75, 0x69, 0x6E, 0x74, 0x65, 0x78]);
        let first = [PathBuf::from(r"C:\ночь 🌙\it's %1 ^&;,=.quintex"), broken.into(), PathBuf::from("C:\\\u{202E}xet.quintex")];
        let second = [PathBuf::from(r"C:\2.quintex")];
        post(&t.0, &first).unwrap();
        post(&t.0, &second).unwrap();
        assert_eq!(take(&t.0), ([first.as_slice(), &second].concat(), false));
        assert_eq!((take(&t.0), count(&t.0)), ((Vec::new(), false), 0));
        // Настоящий файл с таким именем открывается.
        let real = t.file(OsString::from_wide(&[0xD800, 0x2E, 0x71, 0x75, 0x69, 0x6E, 0x74, 0x65, 0x78]));
        post(&t.0.join("box"), &[real.clone()]).unwrap();
        assert_eq!(gather(&t.0.join("box")), [real.clone()]);
        assert!(real.is_file());
    }

    #[test]
    fn junk_in_the_folder_is_thrown_away() {
        let t = Temp::new("junk");
        let wide = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        std::fs::write(t.0.join("1"), b"C:\\x.quintex\0").unwrap();
        std::fs::write(t.0.join("2"), wide("C:\\cut off.quintex")).unwrap();
        std::fs::write(t.0.join("3"), wide("C:\\calc.exe\0--install\0\0C:\\fine.quintex\0C:\\cu")).unwrap();
        std::fs::write(t.0.join("4"), vec![7u8; 1 << 20]).unwrap();
        std::fs::write(t.0.join("5"), b"").unwrap();
        std::fs::create_dir(t.0.join("6")).unwrap();
        assert_eq!(take(&t.0), (vec![PathBuf::from(r"C:\fine.quintex")], false));
        assert_eq!(count(&t.0), 1);
        assert_eq!(gather(&t.0.join("нет такой")), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_letter_being_written_waits() {
        let t = Temp::new("busy");
        let path = PathBuf::from(r"C:\late.quintex");
        let text: Vec<u8> = path.as_os_str().encode_wide().chain([0]).flat_map(u16::to_le_bytes).collect();
        let mut half = std::fs::OpenOptions::new().write(true).create_new(true).share_mode(0).open(t.0.join("1")).unwrap();
        half.write_all(&text[..10]).unwrap();
        assert_eq!(take(&t.0), (Vec::new(), true));
        let rest = std::thread::spawn(move || {
            std::thread::sleep(PAUSE * 2);
            half.write_all(&text[10..]).unwrap();
        });
        assert_eq!(gather(&t.0), [path]);
        rest.join().unwrap();
    }

    /// Не тест, а вторая копия программы для `copies_race_and_nothing_is_lost`.
    #[test]
    #[ignore]
    fn sender() {
        let Some(dir) = std::env::var_os("QUINTEX_TEST_INBOX").map(PathBuf::from) else { return };
        for i in 0..20 {
            post(&dir, &[PathBuf::from(format!(r"C:\{}\{i}.quintex", std::process::id()))]).unwrap();
        }
    }

    #[test]
    fn copies_race_and_nothing_is_lost() {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x0800_0000;
        let t = Temp::new("race");
        let start = || {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--ignored", "inbox::tests::sender"])
                .env("QUINTEX_TEST_INBOX", &t.0)
                .stdout(std::process::Stdio::null())
                .creation_flags(NO_WINDOW)
                .spawn()
                .unwrap()
        };
        let mut copies: Vec<_> = (0..6).map(|_| start()).collect();
        let wanted: HashSet<PathBuf> = copies.iter().flat_map(|c| (0..20).map(|i| PathBuf::from(format!(r"C:\{}\{i}.quintex", c.id())))).collect();
        // Забирают тоже двое сразу: каждое письмо должно достаться одному.
        let started = std::time::Instant::now();
        let taker = |dir: PathBuf| {
            std::thread::spawn(move || {
                let mut all = Vec::new();
                while started.elapsed() < Duration::from_secs(60) && all.len() < 120 && !dir.join("6").exists() {
                    all.extend(take(&dir).0);
                }
                all.extend(take(&dir).0);
                all
            })
        };
        let takers = [taker(t.0.clone()), taker(t.0.clone())];
        assert!(copies.iter_mut().all(|c| c.wait().unwrap().success()));
        std::fs::create_dir(t.0.join("6")).unwrap();
        let mut all: Vec<PathBuf> = takers.into_iter().flat_map(|t| t.join().unwrap()).collect();
        all.extend(take(&t.0).0);
        assert_eq!(all.len(), wanted.len());
        assert_eq!(all.into_iter().collect::<HashSet<_>>(), wanted);
    }

    #[test]
    fn several_files_open_one_by_one_and_failures_are_named() {
        let t = Temp::new("open");
        let import = |p: &Path| match p.file_stem().unwrap().to_str().unwrap() {
            "bad" => Err("This is not a preset".to_string()),
            "no" => Ok(None),
            name => Ok(Some(PathBuf::from(format!("{name}.toml")))),
        };
        let [a, b, bad, no] = ["a", "b", "bad", "no"].map(|n| t.file(format!("{n}.quintex")));
        let gone = t.0.join("gone.quintex");
        let said = |files: &[&PathBuf]| open(&files.iter().map(|f| f.to_path_buf()).collect::<Vec<_>>(), import);
        let toml = |n: &str| Some(PathBuf::from(format!("{n}.toml")));
        assert_eq!(said(&[&a]), (toml("a"), Some(Ok("Preset added".into()))));
        assert_eq!(said(&[&a, &b]), (toml("b"), Some(Ok("2 presets added".into()))));
        assert_eq!(said(&[&bad]), (None, Some(Err("This is not a preset".into()))));
        assert_eq!(said(&[&gone]), (None, Some(Err("The file is not there any more".into()))));
        assert_eq!(said(&[&a, &bad]), (toml("a"), Some(Err("Preset added. bad.quintex: This is not a preset".into()))));
        assert_eq!(said(&[&bad, &gone]).1, Some(Err("2 files did not open. bad.quintex: This is not a preset".into())));
        assert_eq!((said(&[&no]), said(&[])), ((None, None), (None, None)));
    }
}
