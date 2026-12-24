//! Цвета пресета в VS Code, VSCodium, Cursor и Windsurf: свойство `workbench.colorCustomizations` в их settings.json.
//!
//! Цвета кода берутся из темы пользователя, поэтому всё делится на две части:
//! - рамка (заголовок, полоса значков, строка состояния, терминал, кнопки, счётчики) красится под любой темой:
//!   там и фон, и весь текст на нём наши, светлая тема тёмному пресету не мешает;
//! - нутро (редактор, боковая панель, вкладки, списки, поля) только под темами того же тона, что и пресет, в блоке
//!   «[тема]». Там лежит код и надписи общим цветом темы: тёмный фон под светлой темой сделал бы их нечитаемыми.
//!   Сменил пользователь тему на противоположную, и VS Code сам перестаёт брать этот блок.
//!
//! Файл принадлежит пользователю: дописываем только своё, комментарии и отступы не трогаем, чужие ключи не меняем.
//! Перед записью кладём в свою папку, каким файл был без нас и что мы в него дописали: этого хватает, чтобы всё
//! вернуть после сбоя на любом шаге.

use std::io::{ErrorKind, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

use crate::palette::{contrast, luminance, Palette, Rgb};

const PROPERTY: &str = "workbench.colorCustomizations";
/// Контраст обычного текста по WCAG.
const READ: f32 = 4.5;
const BLACK: Rgb = Rgb(0, 0, 0);
const WHITE: Rgb = Rgb(255, 255, 255);

/// Что дописали: цвета рамки и блок «[тема]» с цветами нутра.
type Skin = Map<String, Value>;

struct Editor {
    /// Папка в %APPDATA% и она же имя exe.
    name: &'static str,
    /// Папка в Programs.
    program: &'static str,
    /// Ссылки, которые редактор открывает сам: по ним находим его, если он стоит не там, где обычно.
    scheme: &'static str,
    /// Папка расширений в профиле пользователя.
    dot: &'static str,
}

const EDITORS: [Editor; 6] = [
    Editor { name: "Code", program: "Microsoft VS Code", scheme: "vscode", dot: ".vscode" },
    Editor { name: "Code - Insiders", program: "Microsoft VS Code Insiders", scheme: "vscode-insiders", dot: ".vscode-insiders" },
    Editor { name: "VSCodium", program: "VSCodium", scheme: "vscodium", dot: ".vscode-oss" },
    Editor { name: "VSCodium - Insiders", program: "VSCodium Insiders", scheme: "vscodium-insiders", dot: ".vscode-oss-insiders" },
    Editor { name: "Cursor", program: "cursor", scheme: "cursor", dot: ".cursor" },
    Editor { name: "Windsurf", program: "Windsurf", scheme: "windsurf", dot: ".windsurf" },
];

/// Папки User редакторов, которые действительно стоят и хоть раз запускались.
pub fn homes() -> Vec<PathBuf> {
    let folder = |name| std::env::var_os(name).map(PathBuf::from);
    let Some(data) = folder("APPDATA") else { return Vec::new() };
    let programs: Vec<PathBuf> =
        folder("LOCALAPPDATA").map(|p| p.join("Programs")).into_iter().chain(folder("ProgramFiles")).collect();
    EDITORS
        .iter()
        .filter(|e| programs.iter().any(|p| e.exe(p).is_file()) || opener(e.scheme).is_some_and(|exe| exe.is_file()))
        .map(|e| data.join(e.name).join("User"))
        .filter(|home| home.is_dir())
        .collect()
}

impl Editor {
    fn exe(&self, programs: &Path) -> PathBuf {
        programs.join(self.program).join(format!("{}.exe", self.name))
    }
}

/// Программа, которая открывает ссылки `scheme:`.
fn opener(scheme: &str) -> Option<PathBuf> {
    let key = HSTRING::from(format!(r"Software\Classes\{scheme}\shell\open\command"));
    let mut text = [0u16; 1024];
    let mut size = std::mem::size_of_val(&text) as u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, PCWSTR::null(), RRF_RT_REG_SZ, None, Some(text.as_mut_ptr().cast()), Some(&mut size)) }
        .ok()
        .ok()?;
    // Вид значения: "C:\…\Code.exe" --open-url -- "%1"
    String::from_utf16_lossy(&text).split('"').nth(1).map(PathBuf::from)
}

/// Красит редакторы с папками User `homes`; копии прежнего кладёт в `store`. Уже покрашенные перекрашивает.
pub fn apply(palette: &Palette, homes: &[PathBuf], store: &Path) -> Result<(), String> {
    all(homes.iter().filter(|h| h.is_dir()).map(|home| dress(palette, home, &record_file(store, home))))
}

/// Возвращает всё, что записано в `store`: редактор могли удалить, и в `homes` его уже нет, а настройки остались.
pub fn restore(_homes: &[PathBuf], store: &Path) -> Result<(), String> {
    let files = std::fs::read_dir(store).into_iter().flatten().flatten().map(|e| e.path());
    all(files.filter(|p| is_record(p)).map(|p| undress(&p)))
}

/// Неудача с одним редактором не мешает остальным.
fn all(results: impl Iterator<Item = Result<(), String>>) -> Result<(), String> {
    let errors: Vec<String> = results.filter_map(Result::err).collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

fn dress(palette: &Palette, home: &Path, file: &Path) -> Result<(), String> {
    let settings = home.join("settings.json");
    let named = |e: String| format!("{}: {e}", settings.display());
    let now = read(&settings)?;
    let old = Record::load(file)?;
    // Всегда отталкиваемся от файла без нас: своё за чужое не примем и чужое не потеряем.
    let before = match &old {
        Some(record) => record.undo(now.as_deref()).map_err(named)?,
        None => now.clone(),
    };
    let skin = skin(palette, &customized(before.as_deref()).map_err(named)?, &kin(home, Shades::of(palette).dark));
    let next = paint(before.as_deref(), &skin).map_err(named)?;
    let mut record = Record { home: home.to_path_buf(), before, skins: vec![skin] };
    if now == next && old.as_ref() == Some(&record) {
        return Ok(());
    }
    // Пока файл не записан, в нём может быть и прежняя раскраска: помним обе.
    record.skins.extend(old.into_iter().flat_map(|r| r.skins));
    record.save(file)?;
    replace(&settings, now.as_deref(), next.as_deref())?;
    record.skins.truncate(1);
    record.save(file)
}

fn undress(file: &Path) -> Result<(), String> {
    let Some(record) = Record::load(file)? else { return Ok(()) };
    let settings = record.home.join("settings.json");
    let now = read(&settings)?;
    let before = record.undo(now.as_deref()).map_err(|e| format!("{}: {e}", settings.display()))?;
    replace(&settings, now.as_deref(), before.as_deref())?;
    std::fs::remove_file(file).map_err(|e| format!("{}: {e}", file.display()))
}

// ---------------------------------------------------------------- Копия прежнего

#[derive(PartialEq, Serialize, Deserialize)]
struct Record {
    home: PathBuf,
    /// Файл без наших цветов; None — файла не было.
    before: Option<String>,
    /// Наши раскраски, которые могут быть в файле: последняя, а после сбоя и прежняя.
    skins: Vec<Skin>,
}

fn record_file(store: &Path, home: &Path) -> PathBuf {
    let name: String = home.to_string_lossy().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    store.join(format!("vscode-{name}.json"))
}

fn is_record(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.starts_with("vscode-") && name.ends_with(".json")
}

impl Record {
    fn load(file: &Path) -> Result<Option<Self>, String> {
        let Some(text) = read(file)? else { return Ok(None) };
        serde_json::from_str(&text).map(Some).map_err(|e| format!("{}: {e}", file.display()))
    }

    fn save(&self, file: &Path) -> Result<(), String> {
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        }
        let text = serde_json::to_string(self).map_err(|e| e.to_string())?;
        replace(file, read(file)?.as_deref(), Some(&text))
    }

    /// Файл `now` без нашего.
    fn undo(&self, now: Option<&str>) -> Result<Option<String>, String> {
        let before = self.before.as_deref();
        let Some(now) = now else { return Ok(None) };
        if before == Some(now) {
            return Ok(self.before.clone());
        }
        // Файл с тех пор не меняли: возвращаем байт в байт.
        for skin in &self.skins {
            if paint(before, skin)?.as_deref() == Some(now) {
                return Ok(self.before.clone());
            }
        }
        self.comb(now)
    }

    /// Файл меняли: вынимаем только те свои значения, что остались нетронутыми.
    fn comb(&self, now: &str) -> Result<Option<String>, String> {
        let before = self.before.as_deref();
        let doc = Doc::read(now)?;
        let Some(open) = doc.open else { return Ok(Some(now.to_string())) };
        let old = Doc::read(before.unwrap_or_default())?;
        let had = old.value.get(PROPERTY).is_some();
        let mut cuts = Vec::new();
        Comb { doc: &doc, skins: &self.skins, had }.run(open, Level::Root, &mut cuts);
        cuts.sort_by_key(|c| c.start);
        let clean = without(now, 0..now.len(), &cuts);
        if doc.rest() != Doc::read(&clean)?.rest() {
            return Err("cannot take the colors out safely".into());
        }
        // От файла, который завели мы, осталась одна пустая скобка.
        let ink = |s: &str| s.split_whitespace().collect::<String>();
        if old.open.is_none() && ink(&clean) == ink(before.unwrap_or_default()) + "{}" {
            return Ok(self.before.clone());
        }
        Ok(Some(clean))
    }
}

// ---------------------------------------------------------------- Файлы

fn read(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| format!("{}: not UTF-8", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Меняет `old` на `new` целиком или никак. None — файла нет.
fn replace(path: &Path, old: Option<&str>, new: Option<&str>) -> Result<(), String> {
    let named = |e: std::io::Error| format!("{}: {e}", path.display());
    // Настройки часто лежат в папке с dotfiles, а здесь только ссылка: её саму подменять нельзя.
    let linked = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink());
    let path = if linked { std::fs::canonicalize(path).map_err(named)? } else { path.to_path_buf() };
    sweep(&path);
    if old == new {
        return Ok(());
    }
    let mut fresh = path.clone().into_os_string();
    fresh.push(format!(".quintex-{}", std::process::id()));
    let fresh = PathBuf::from(fresh);
    if let Some(text) = new {
        let written = std::fs::File::create(&fresh).and_then(|mut f| f.write_all(text.as_bytes()).and_then(|_| f.sync_all()));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&fresh);
            return Err(named(e));
        }
    }
    // Пока считали, файл мог сохранить сам редактор: его правку не затираем.
    let result = if read(&path)?.as_deref() != old {
        Err(format!("{}: changed by another program", path.display()))
    } else if new.is_some() {
        patiently(|| std::fs::rename(&fresh, &path)).map_err(named)
    } else {
        patiently(|| std::fs::remove_file(&path)).map_err(named)
    };
    if result.is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
    result
}

/// Убирает недописанные файлы, оставшиеся после сбоя.
fn sweep(path: &Path) {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else { return };
    let start = format!("{}.quintex-", name.to_string_lossy());
    for file in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        if file.file_name().to_string_lossy().starts_with(&start) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// Файл бывает занят на миг: его читает редактор или антивирус.
fn patiently(work: impl Fn() -> std::io::Result<()>) -> std::io::Result<()> {
    for _ in 0..4 {
        if work().is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    work()
}

// ---------------------------------------------------------------- JSON с комментариями

/// Разобранный settings.json. Места в `bare` те же, что и в исходном тексте.
struct Doc<'a> {
    text: &'a str,
    /// Текст, где комментарии забиты пробелами.
    bare: String,
    value: Value,
    /// Где открывается главная скобка; None — в файле ничего, кроме комментариев.
    open: Option<usize>,
}

struct Member {
    key: String,
    /// Где начинается имя.
    name: usize,
    value: Range<usize>,
    comma: Option<usize>,
}

impl<'a> Doc<'a> {
    fn read(text: &'a str) -> Result<Self, String> {
        let (bare, trailing) = uncomment(text)?;
        let open = bare.find(|c: char| !c.is_ascii_whitespace());
        let Some(at) = open else { return Ok(Self { text, bare, value: Value::Null, open }) };
        if !bare[at..].starts_with('{') {
            return Err("not a settings file".into());
        }
        // Запятые перед скобкой VS Code разрешает, а строгий разбор нет.
        let mut strict = bare.clone().into_bytes();
        trailing.into_iter().for_each(|i| strict[i] = b' ');
        let value = serde_json::from_slice(&strict).map_err(|e| format!("cannot be read: {e}"))?;
        Ok(Self { text, bare, value, open })
    }

    /// Всё, кроме нашего свойства.
    fn rest(&self) -> Value {
        let mut value = self.value.clone();
        if let Some(map) = value.as_object_mut() {
            map.remove(PROPERTY);
        }
        value
    }

    /// Свойства объекта, который открывается в `open`, и место его закрывающей скобки.
    fn members(&self, open: usize) -> (Vec<Member>, usize) {
        let b = self.bare.as_bytes();
        let mut list: Vec<Member> = Vec::new();
        let mut i = self.solid(open + 1);
        while let Some(&c) = b.get(i) {
            match c {
                b'"' => {
                    let name = i;
                    let end = past(b, i);
                    let start = self.solid(self.solid(end) + 1);
                    i = past(b, start);
                    let key = serde_json::from_str(&self.bare[name..end]).unwrap_or_default();
                    list.push(Member { key, name, value: start..i, comma: None });
                }
                b',' => {
                    if let Some(m) = list.last_mut() {
                        m.comma = Some(i);
                    }
                    i += 1;
                }
                _ => break,
            }
            i = self.solid(i);
        }
        (list, i)
    }

    /// Первый не пробел начиная с `i`.
    fn solid(&self, i: usize) -> usize {
        let b = self.bare.as_bytes();
        (i..b.len()).find(|&i| !b[i].is_ascii_whitespace()).unwrap_or(b.len())
    }

    /// Отступ строки, на которой стоит `at`; None — перед ним на строке есть что-то ещё.
    fn indent(&self, at: usize) -> Option<&'a str> {
        let line = self.text[..at].rfind('\n').map_or(0, |i| i + 1);
        Some(&self.text[line..at]).filter(|s| s.bytes().all(|b| matches!(b, b' ' | b'\t')))
    }
}

/// Забивает пробелами комментарии и BOM, а ещё находит лишние запятые перед закрывающими скобками.
fn uncomment(text: &str) -> Result<(String, Vec<usize>), String> {
    let mut b = text.as_bytes().to_vec();
    let mut trailing = Vec::new();
    let mut comma = None;
    let mut last = b'{';
    let mut i = 0;
    if text.starts_with('\u{feff}') {
        b[..3].fill(b' ');
    }
    while i < b.len() {
        let end = match (b[i], b.get(i + 1)) {
            (b'/', Some(b'/')) => b[i..].iter().position(|c| matches!(c, b'\n' | b'\r')).map_or(b.len(), |n| i + n),
            (b'/', Some(b'*')) => text[i + 2..].find("*/").map(|n| i + n + 4).ok_or("cannot be read: a comment has no end")?,
            (c, _) => {
                if !c.is_ascii_whitespace() {
                    match c {
                        b',' => comma = Some(i).filter(|_| !matches!(last, b'{' | b'[' | b',' | b':')),
                        b'}' | b']' => trailing.extend(comma.take()),
                        _ => comma = None,
                    }
                    last = c;
                }
                i = if c == b'"' { past(&b, i) } else { i + 1 };
                continue;
            }
        };
        b[i..end].fill(b' ');
        i = end;
    }
    // Комментарии заменены целиком, половинок букв не остаётся.
    Ok((String::from_utf8(b).map_err(|e| e.to_string())?, trailing))
}

/// Где кончается значение, которое начинается в `i`.
fn past(b: &[u8], mut i: usize) -> usize {
    let mut depth = 0;
    while let Some(&c) = b.get(i) {
        match c {
            b'"' => {
                i += 1;
                while b.get(i).is_some_and(|&c| c != b'"') {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' if depth > 0 => depth -= 1,
            // Число или слово кончается перед разделителем, сам он уже не наш.
            b',' | b'}' | b']' if depth == 0 => return i,
            _ if depth == 0 && c.is_ascii_whitespace() => return i,
            _ => {}
        }
        i += 1;
        if depth == 0 && matches!(c, b'"' | b'}' | b']') {
            break;
        }
    }
    i.min(b.len())
}

fn without(text: &str, span: Range<usize>, cuts: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(span.len());
    let mut at = span.start;
    for cut in cuts {
        out.push_str(&text[at..cut.start.max(at)]);
        at = at.max(cut.end);
    }
    out + &text[at..span.end]
}

/// Дописывает `skin` в начало `workbench.colorCustomizations`, а если его нет, заводит и его, и сам файл.
fn paint(before: Option<&str>, skin: &Skin) -> Result<Option<String>, String> {
    if skin.is_empty() {
        return Ok(before.map(str::to_string));
    }
    let text = before.unwrap_or_default();
    let doc = Doc::read(text)?;
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let quoted = Value::from(PROPERTY);
    let members = doc.open.map(|root| doc.members(root).0).unwrap_or_default();
    let unit = members.first().and_then(|m| doc.indent(m.name)).filter(|s| !s.is_empty()).unwrap_or("    ");
    // Повторённое свойство VS Code читает последним.
    let next = match (doc.open, members.iter().rev().find(|m| m.key == PROPERTY)) {
        (None, _) => {
            let gap = if text.trim_start_matches('\u{feff}').is_empty() || text.ends_with('\n') { "" } else { eol };
            format!("{text}{gap}{{{eol}{unit}{quoted}: {}{eol}}}{eol}", render(skin, eol, unit, unit))
        }
        (_, Some(m)) if doc.bare[m.value.clone()].starts_with('{') => {
            let outer = doc.indent(m.name).unwrap_or(unit);
            let inner = doc.members(m.value.start).0.first().and_then(|m| doc.indent(m.name)).map(str::to_string);
            let inner = inner.unwrap_or_else(|| format!("{outer}{unit}"));
            insert(&doc, m.value.start, &lines(skin, eol, &inner, unit), eol, &inner, outer)
        }
        (_, Some(_)) => return Err(format!("{PROPERTY} is not an object")),
        (Some(root), None) => insert(&doc, root, &format!("{eol}{unit}{quoted}: {}", render(skin, eol, unit, unit)), eol, unit, ""),
    };
    // Проверяем себя: чужое прежнее, а наше на месте.
    let mut wanted = if doc.open.is_some() { doc.value.clone() } else { Value::Object(Map::new()) };
    let mut colors = skin.clone();
    colors.extend(customized(before)?);
    wanted[PROPERTY] = Value::Object(colors);
    if Doc::read(&next)?.value != wanted {
        return Err("cannot add the colors safely".into());
    }
    Ok(Some(next))
}

/// Свойства наших цветов, каждое с новой строки.
fn lines(map: &Skin, eol: &str, indent: &str, unit: &str) -> String {
    let line = |(key, value): (&String, &Value)| {
        let value = value.as_object().map_or_else(|| value.to_string(), |inner| render(inner, eol, indent, unit));
        format!("{eol}{indent}{}: {value}", Value::from(key.as_str()))
    };
    map.iter().map(line).collect::<Vec<_>>().join(",")
}

fn render(map: &Skin, eol: &str, indent: &str, unit: &str) -> String {
    format!("{{{}{eol}{indent}}}", lines(map, eol, &format!("{indent}{unit}"), unit))
}

/// Вставляет `chunk` первым в объект, который открывается в `open`. Одним куском, чтобы его было легко вынуть.
fn insert(doc: &Doc, open: usize, chunk: &str, eol: &str, inner: &str, outer: &str) -> String {
    let after = &doc.bare[open + 1..];
    let line = after.find(['\n', '\r']).filter(|&n| after[..n].bytes().all(|b| b.is_ascii_whitespace()));
    // Комментарий на строке со скобкой остаётся при ней.
    let at = open + 1 + line.unwrap_or(0);
    let empty = doc.members(open).0.is_empty();
    let comma = if empty { "" } else { "," };
    let tail = if line.is_some() { String::new() } else { format!("{eol}{}", if empty { outer } else { inner }) };
    format!("{}{chunk}{comma}{tail}{}", &doc.text[..at], &doc.text[at..])
}

/// Вычёсывает из файла то, что писали мы.
struct Comb<'a> {
    doc: &'a Doc<'a>,
    skins: &'a [Skin],
    /// `workbench.colorCustomizations` было и до нас.
    had: bool,
}

#[derive(Clone, Copy)]
enum Level<'a> {
    Root,
    Colors,
    Theme(&'a str),
}

impl Comb<'_> {
    /// Собирает в `cuts`, что вырезать. True — в объекте больше ничего нет, даже комментария.
    fn run(&self, open: usize, level: Level, cuts: &mut Vec<Range<usize>>) -> bool {
        let (members, close) = self.doc.members(open);
        let mut ours = Vec::new();
        let mut last = None;
        for m in &members {
            let mut inner = Vec::new();
            let nested = self.doc.bare[m.value.clone()].starts_with('{');
            let gone = match level {
                Level::Root => nested && m.key == PROPERTY && self.run(m.value.start, Level::Colors, &mut inner) && !self.had,
                Level::Colors if nested => {
                    self.skins.iter().any(|s| s.contains_key(&m.key)) && self.run(m.value.start, Level::Theme(&m.key), &mut inner)
                }
                Level::Colors => self.wrote(m, |skin| skin.get(&m.key)),
                Level::Theme(theme) => self.wrote(m, |skin| skin.get(theme)?.get(&m.key)),
            };
            if gone {
                ours.push(self.lead(m)..m.value.end);
                ours.extend(m.comma.map(|c| c..c + 1));
            } else {
                cuts.append(&mut inner);
                last = Some(m);
            }
        }
        let empty = last.is_none() && without(self.doc.text, open + 1..close, &ours).trim().is_empty();
        // Мы стояли последними: запятая перед нами больше не нужна.
        if let (Some(kept), Some(end)) = (last, members.last()) {
            if kept.name != end.name && end.comma.is_none() {
                ours.extend(kept.comma.map(|c| c..c + 1));
            }
        }
        cuts.append(&mut ours);
        empty
    }

    /// Значение то самое, что мы записали, а не выбранное пользователем потом.
    fn wrote<'s>(&'s self, m: &Member, of: impl Fn(&'s Skin) -> Option<&'s Value>) -> bool {
        let value: Option<Value> = serde_json::from_str(&self.doc.bare[m.value.clone()]).ok();
        value.is_some() && self.skins.iter().any(|skin| of(skin) == value.as_ref())
    }

    /// Откуда вырезать: вместе со своей строкой, если на ней больше ничего нет.
    fn lead(&self, m: &Member) -> usize {
        let text = self.doc.text;
        let rest = &text[m.comma.map_or(m.value.end, |c| c + 1)..];
        let alone = rest[..rest.find(['\n', '\r']).unwrap_or(rest.len())].trim().is_empty();
        match self.doc.indent(m.name).filter(|_| alone) {
            Some(indent) => {
                let above = &text[..m.name - indent.len()];
                above.strip_suffix("\r\n").or(above.strip_suffix('\n')).unwrap_or(above).len()
            }
            None => m.name,
        }
    }
}

// ---------------------------------------------------------------- Цвета

/// Темы, под которыми можно красить нутро. Звёздочка ловит «Dark Modern», «GitHub Dark» и ещё не вышедшие.
/// «Quiet Light» и так подходит, но без второго имени ключ мог бы совпасть с собственным «[*Light*]» пользователя.
/// Встроенной «Abyss» нет нарочно: её тёмно-синие комментарии видны только на её почти чёрном фоне.
const DARK: [&str; 5] = ["*Dark*", "Monokai", "Monokai Dimmed", "Red", "Tomorrow Night Blue"];
const LIGHT: [&str; 2] = ["*Light*", "Quiet Light"];

/// Ключ блока для тем того же тона: встроенные и найденные среди расширений.
fn scope(dark: bool, kin: &[String]) -> String {
    let own: &[&str] = if dark { &DARK } else { &LIGHT };
    own.iter().copied().chain(kin.iter().map(String::as_str)).map(|name| format!("[{name}]")).collect()
}

/// Блок «[тема]» пользователя только для тем другого тона: вместе с нашим нутром он не встретится.
fn foreign(key: &str, dark: bool) -> bool {
    let (word, names): (_, &[&str]) = if dark { ("Light", &LIGHT) } else { ("Dark", &DARK) };
    let scope = key.strip_prefix('[').and_then(|k| k.strip_suffix(']'));
    scope.is_some_and(|s| s.split("][").all(|name| name.contains(word) || names.contains(&name)))
}

/// Темы нужного тона из расширений редактора, чья папка User — `home`. Без них «Dracula» не узнать: тон в имени не написан.
fn kin(home: &Path, dark: bool) -> Vec<String> {
    let name = home.parent().and_then(Path::file_name);
    // …\профиль\AppData\Roaming\Code\User
    let (Some(editor), Some(profile)) = (EDITORS.iter().find(|e| name.is_some_and(|n| n == e.name)), home.ancestors().nth(4)) else {
        return Vec::new();
    };
    let extensions = std::fs::read_dir(profile.join(editor.dot).join("extensions")).into_iter().flatten().flatten();
    let mut found: Vec<String> = extensions
        .filter_map(|e| std::fs::read(e.path().join("package.json")).ok())
        .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .flat_map(|package| themes(&package, dark))
        .collect();
    found.sort();
    found.dedup();
    found
}

/// Темы из package.json. Те, что ловит звёздочка, не повторяем.
fn themes(package: &Value, dark: bool) -> Vec<String> {
    let (tone, word) = if dark { ("vs-dark", "Dark") } else { ("vs", "Light") };
    let list = package["contributes"]["themes"].as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter(|t| t["uiTheme"].as_str().unwrap_or("vs-dark") == tone)
        .filter_map(|t| t["id"].as_str().or(t["label"].as_str()))
        // «%name%» — ссылка на перевод, а скобки сломали бы ключ.
        .filter(|n| !n.is_empty() && !n.contains(word) && !n.contains(['[', ']', '*']) && !n.starts_with('%'))
        .map(str::to_string)
        .collect()
}

/// Сдвигает цвет к чёрному или белому, пока он не станет читаться на всех фонах. None — фоны слишком разные.
fn legible(color: Rgb, backs: &[Rgb], ratio: f32) -> Option<Rgb> {
    let worst = |c: Rgb| backs.iter().map(|b| contrast(c, *b)).fold(f32::MAX, f32::min);
    let end = if worst(WHITE) >= worst(BLACK) { WHITE } else { BLACK };
    (0..=32).map(|t| color.mix(end, t as f32 / 32.0)).find(|c| worst(*c) >= ratio)
}

/// Оттенки пресета.
struct Shades {
    dark: bool,
    /// Фон под кодом.
    sheet: Rgb,
    /// Рамка и боковая панель: чуть темнее листа.
    frame: Rgb,
    raised: Rgb,
    hover: Rgb,
    picked: Rgb,
    active: Rgb,
    line: Rgb,
    text: Rgb,
    muted: Rgb,
    accent: Rgb,
    accent2: Rgb,
}

impl Shades {
    fn of(p: &Palette) -> Self {
        let dark = contrast(WHITE, p.background) >= contrast(BLACK, p.background);
        // Самое бледное в обычных темах — комментарии. При таких пределах у них остаётся 4.5 и на нашем фоне.
        let (end, fits): (Rgb, fn(f32) -> bool) = if dark { (BLACK, |l| l <= 0.02) } else { (WHITE, |l| l >= 0.88) };
        let sheet = (0..=64).map(|t| p.background.mix(end, t as f32 / 64.0)).find(|c| fits(luminance(*c))).unwrap_or(end);
        // Пресет может задать светлый фон и забыть про текст.
        let text = legible(p.text, &[sheet], 7.0).unwrap_or(if dark { WHITE } else { BLACK });
        let frame = sheet.mix(BLACK, if dark { 0.22 } else { 0.04 });
        // Линии и кнопки должны быть видны, даже если акцент почти совпал с фоном.
        let visible = |c| legible(c, &[sheet, frame], 3.0).unwrap_or(text);
        let accent = visible(p.accent);
        Self {
            dark,
            sheet,
            frame,
            raised: sheet.mix(text, 0.06),
            hover: frame.mix(text, 0.07),
            picked: frame.mix(text, 0.12),
            active: frame.mix(accent, 0.26),
            line: frame.mix(text, 0.14),
            text,
            muted: text.mix(sheet, 0.36),
            accent,
            accent2: visible(p.accent2),
        }
    }
}

/// Часть окна: любой её текст читается на любом её фоне.
struct Area {
    backs: Vec<(&'static str, Rgb)>,
    texts: Vec<(&'static str, Rgb)>,
    /// Линии и подсветка: цвет и непрозрачность.
    marks: Vec<(&'static str, Rgb, u8)>,
}

/// Одна краска на много ключей.
fn each<const N: usize>(color: Rgb, keys: [&'static str; N]) -> impl Iterator<Item = (&'static str, Rgb)> {
    keys.into_iter().map(move |k| (k, color))
}

/// Плашка цвета `back` со своей надписью; под курсором уходит от цвета надписи.
fn plate<const N: usize>(back: Rgb, still: &[&'static str], hover: &[&'static str], texts: [&'static str; N]) -> Area {
    let pale = contrast(WHITE, back) >= contrast(BLACK, back);
    let ink = if pale { WHITE } else { Rgb(16, 16, 20) };
    let lit = back.mix(if pale { BLACK } else { WHITE }, 0.16);
    let backs = still.iter().map(|k| (*k, back)).chain(hover.iter().map(|k| (*k, lit))).collect();
    Area { backs, texts: each(ink, texts).collect(), marks: Vec::new() }
}

/// Рамка: части, где все цвета наши, под любой темой.
fn frame(s: &Shades) -> Vec<Area> {
    let title = Area {
        backs: each(s.frame, ["titleBar.activeBackground", "titleBar.inactiveBackground"])
            .chain(each(s.raised, ["commandCenter.background"]))
            .chain(each(s.hover, ["commandCenter.activeBackground", "menubar.selectionBackground"]))
            .collect(),
        texts: each(s.text, ["titleBar.activeForeground", "commandCenter.activeForeground", "menubar.selectionForeground"])
            .chain(each(s.muted, ["titleBar.inactiveForeground", "commandCenter.foreground", "commandCenter.inactiveForeground"]))
            .collect(),
        marks: strokes(s, ["titleBar.border", "commandCenter.border", "commandCenter.activeBorder", "commandCenter.inactiveBorder"]),
    };
    let activity = Area {
        backs: each(s.frame, ["activityBar.background", "modernActivityBar.background", "modernActivityBar.inactiveBackground"])
            .chain(each(s.picked, ["activityBar.activeBackground", "modernActivityBarItem.activeBackground"]))
            .chain(each(s.hover, ["modernActivityBarItem.hoverBackground"]))
            .collect(),
        texts: each(s.text, ["activityBar.foreground", "modernActivityBarItem.hoverForeground"])
            .chain(each(s.accent, ["modernActivityBarItem.activeForeground"]))
            .chain(each(s.muted, ["activityBar.inactiveForeground"]))
            .collect(),
        marks: strokes(s, ["activityBar.border", "modernActivityBar.border"])
            .into_iter()
            .chain([("activityBar.activeBorder", s.accent, 255), ("activityBar.dropBorder", s.accent, 255)])
            .collect(),
    };
    let status = Area {
        backs: each(s.frame, ["statusBar.background", "statusBar.inactiveBackground", "statusBar.noFolderBackground"])
            .chain(each(s.raised, ["statusBarItem.prominentBackground"]))
            .chain(each(s.hover, ["statusBarItem.hoverBackground", "statusBarItem.prominentHoverBackground"]))
            .chain(each(s.picked, ["statusBarItem.activeBackground", "statusBarItem.compactHoverBackground"]))
            .collect(),
        texts: each(s.muted, ["statusBar.foreground", "statusBar.noFolderForeground"])
            .chain(each(
                s.text,
                ["statusBarItem.hoverForeground", "statusBarItem.prominentForeground", "statusBarItem.prominentHoverForeground"],
            ))
            .collect(),
        marks: strokes(s, ["statusBar.border", "statusBar.noFolderBorder"]),
    };
    vec![
        title,
        activity,
        status,
        terminal(s),
        plate(s.accent2, &["statusBar.debuggingBackground"], &[], ["statusBar.debuggingForeground"]),
        plate(
            s.accent,
            &["statusBarItem.remoteBackground"],
            &["statusBarItem.remoteHoverBackground"],
            ["statusBarItem.remoteForeground", "statusBarItem.remoteHoverForeground"],
        ),
        plate(s.accent, &["button.background"], &["button.hoverBackground"], ["button.foreground"]),
        plate(s.picked, &["button.secondaryBackground"], &["button.secondaryHoverBackground"], ["button.secondaryForeground"]),
        plate(s.accent, &["badge.background", "activityBarBadge.background"], &[], ["badge.foreground", "activityBarBadge.foreground"]),
    ]
}

fn strokes<const N: usize>(s: &Shades, keys: [&'static str; N]) -> Vec<(&'static str, Rgb, u8)> {
    keys.into_iter().map(|k| (k, s.line, 255)).collect()
}

/// Терминал: шесть цветов ANSI на своих местах круга, чуть подкрашенные акцентом.
fn terminal(s: &Shades) -> Area {
    const HUES: [(&str, &str, f32); 6] = [
        ("terminal.ansiRed", "terminal.ansiBrightRed", 0.0),
        ("terminal.ansiGreen", "terminal.ansiBrightGreen", 125.0),
        ("terminal.ansiYellow", "terminal.ansiBrightYellow", 45.0),
        ("terminal.ansiBlue", "terminal.ansiBrightBlue", 217.0),
        ("terminal.ansiMagenta", "terminal.ansiBrightMagenta", 295.0),
        ("terminal.ansiCyan", "terminal.ansiBrightCyan", 185.0),
    ];
    let (plain, bright) = if s.dark { (0.68, 0.78) } else { (0.34, 0.42) };
    let tint = |hue, light| Rgb::from_hsl(hue, 0.65, light).mix(s.accent, 0.1);
    let mut area = Area {
        backs: each(s.sheet, ["terminal.background"]).chain(each(s.hover, ["terminalStickyScrollHover.background"])).collect(),
        texts: each(s.text, ["terminal.foreground", "terminal.ansiBrightWhite"])
            .chain(each(s.text.mix(s.sheet, 0.15), ["terminal.ansiWhite"]))
            .chain(each(s.muted, ["terminal.ansiBrightBlack", "terminal.initialHintForeground"]))
            .collect(),
        marks: vec![
            // Чёрным пишут поверх цветных плашек, на фоне терминала его и не должно быть видно.
            ("terminal.ansiBlack", if s.dark { s.line } else { s.text }, 255),
            ("terminal.border", s.line, 255),
            ("terminal.selectionBackground", s.accent, 0x4d),
            ("terminalCursor.foreground", s.accent, 255),
        ],
    };
    for (key, light, hue) in HUES {
        area.texts.extend([(key, tint(hue, plain)), (light, tint(hue, bright))]);
    }
    area
}

/// Нутро: здесь на наших фонах лежат код и надписи цветами темы, поэтому тема должна быть того же тона.
fn inside(s: &Shades) -> Vec<Area> {
    let sheet = [
        "editor.background",
        "editorPane.background",
        "editorGutter.background",
        "editorStickyScroll.background",
        "minimap.background",
        "breadcrumb.background",
        "editorGroupHeader.noTabsBackground",
        "tab.activeBackground",
        "tab.unfocusedActiveBackground",
        "panel.background",
        // Во всплывающих подсказках тоже бывает код.
        "editorHoverWidget.background",
        "editorSuggestWidget.background",
    ];
    let around = [
        "sideBar.background",
        "sideBarTitle.background",
        "sideBarSectionHeader.background",
        "sideBarStickyScroll.background",
        "surface.background",
        "editorGroupHeader.tabsBackground",
        "editorGroupHeader.connectedTabsBackground",
        "tab.inactiveBackground",
        "tab.unfocusedInactiveBackground",
        "editorWidget.background",
        "quickInput.background",
        "breadcrumbPicker.background",
        "menu.background",
        "notifications.background",
        "notificationCenterHeader.background",
    ];
    let raised = ["input.background", "dropdown.background", "dropdown.listBackground", "checkbox.background"];
    let hover = [
        "list.hoverBackground",
        "tab.hoverBackground",
        "tab.unfocusedHoverBackground",
        "toolbar.hoverBackground",
        "editorStickyScrollHover.background",
    ];
    let text = [
        "foreground",
        "icon.foreground",
        "sideBar.foreground",
        "sideBarTitle.foreground",
        "sideBarSectionHeader.foreground",
        "surface.foreground",
        "tab.activeForeground",
        "tab.unfocusedActiveForeground",
        "tab.hoverForeground",
        "tab.selectedForeground",
        "panelTitle.activeForeground",
        "breadcrumb.focusForeground",
        "breadcrumb.activeSelectionForeground",
        "editorLineNumber.activeForeground",
        "editorWidget.foreground",
        "quickInput.foreground",
        "menu.foreground",
        "notifications.foreground",
        "notificationCenterHeader.foreground",
        "input.foreground",
        "dropdown.foreground",
        "checkbox.foreground",
        "list.hoverForeground",
        "list.inactiveSelectionForeground",
    ];
    let muted = [
        "descriptionForeground",
        "tab.inactiveForeground",
        "tab.unfocusedInactiveForeground",
        "panelTitle.inactiveForeground",
        "breadcrumb.foreground",
        "editorLineNumber.foreground",
        "input.placeholderForeground",
    ];
    let accent = [
        "textLink.foreground",
        "textLink.activeForeground",
        "notificationLink.foreground",
        "pickerGroup.foreground",
        "list.highlightForeground",
        "editorCursor.foreground",
    ];
    let borders = [
        "sideBar.border",
        "sideBarSectionHeader.border",
        "surface.border",
        "editorGroup.border",
        "editorGroupHeader.tabsBorder",
        "tab.border",
        "panel.border",
        "input.border",
        "dropdown.border",
        "checkbox.border",
        "widget.border",
        "editorWidget.border",
        "menu.border",
        "menu.separatorBackground",
        "notifications.border",
        "pickerGroup.border",
    ];
    let general = Area {
        backs: each(s.sheet, sheet)
            .chain(each(s.frame, around))
            .chain(each(s.raised, raised))
            .chain(each(s.hover, hover))
            .chain(each(s.picked, ["list.inactiveSelectionBackground", "tab.selectedBackground"]))
            .collect(),
        texts: each(s.text, text).chain(each(s.muted, muted)).chain(each(s.accent, accent)).collect(),
        marks: strokes(s, borders)
            .into_iter()
            .chain(["focusBorder", "progressBar.background", "sash.hoverBorder", "tab.activeBorderTop", "panelTitle.activeBorder"].map(|k| (k, s.accent, 255)))
            .chain([
                ("editor.selectionBackground", s.accent, 0x40),
                ("editor.lineHighlightBackground", s.text, 0x0a),
                ("scrollbarSlider.background", s.muted, 0x40),
                ("scrollbarSlider.hoverBackground", s.muted, 0x66),
                ("scrollbarSlider.activeBackground", s.muted, 0x80),
            ])
            .collect(),
    };
    let backs = [
        "list.activeSelectionBackground",
        "list.focusBackground",
        "quickInputList.focusBackground",
        "menu.selectionBackground",
        "editorSuggestWidget.selectedBackground",
    ];
    let texts = [
        "list.activeSelectionForeground",
        "list.activeSelectionIconForeground",
        "list.focusForeground",
        "quickInputList.focusForeground",
        "quickInputList.focusIconForeground",
        "menu.selectionForeground",
        "editorSuggestWidget.selectedForeground",
        "editorSuggestWidget.selectedIconForeground",
    ];
    let found = ["list.focusHighlightForeground", "quickInputList.focusHighlightForeground", "editorSuggestWidget.focusHighlightForeground"];
    let selected = Area {
        backs: each(s.active, backs).collect(),
        texts: each(s.text, texts).chain(each(s.accent, found)).collect(),
        marks: Vec::new(),
    };
    vec![general, selected]
}

/// Цвета, которые пользователь задал сам.
fn customized(before: Option<&str>) -> Result<Map<String, Value>, String> {
    match Doc::read(before.unwrap_or_default())?.value.get(PROPERTY) {
        None => Ok(Map::new()),
        Some(Value::Object(colors)) => Ok(colors.clone()),
        Some(_) => Err(format!("{PROPERTY} is not an object")),
    }
}

/// Цвет из настроек: #rgb, #rgba, #rrggbb, #rrggbbaa.
fn parse(value: &Value) -> Option<(Rgb, f32)> {
    let hex = value.as_str()?.strip_prefix('#')?;
    let full: String = if hex.len() < 5 { hex.chars().flat_map(|c| [c, c]).collect() } else { hex.to_string() };
    let color = Rgb::from_hex(&format!("#{}", full.get(..6)?))?;
    match full.get(6..)? {
        "" => Some((color, 1.0)),
        a if a.len() == 2 => u8::from_str_radix(a, 16).ok().map(|a| (color, a as f32 / 255.0)),
        _ => None,
    }
}

impl Area {
    /// Цвета части с учётом тех, что задал пользователь: их не меняем, а свой текст подбираем и к его фонам.
    /// Пусто — вместе с его цветами часть не прочесть, она остаётся как есть.
    /// `strict` — его надписи тоже проверяем: он выбирал их к фону темы, а не к нашему.
    fn paint(&self, users: &Map<String, Value>, strict: bool) -> Skin {
        self.try_paint(users, strict).unwrap_or_default()
    }

    fn try_paint(&self, users: &Map<String, Value>, strict: bool) -> Option<Skin> {
        // Свой цвет бывает и общим, и только для одной темы.
        let theirs = |key: &str| {
            let themed = users.values().filter_map(Value::as_object).filter_map(|theme| theme.get(key)).collect::<Vec<_>>();
            users.get(key).into_iter().chain(themed).map(parse).collect::<Option<Vec<_>>>()
        };
        let free = |key: &str| !users.contains_key(key);
        let base = self.backs.first()?.1;
        let mut backs = Vec::new();
        for (key, color) in &self.backs {
            backs.extend(theirs(key)?.into_iter().map(|(c, a)| base.mix(c, a)));
            backs.extend(free(key).then_some(*color));
        }
        let mut skin = Skin::new();
        for (key, color) in &self.texts {
            let clear = |(c, a): (Rgb, f32)| backs.iter().all(|b| contrast(b.mix(c, a), *b) >= READ);
            if strict && !theirs(key)?.into_iter().all(clear) {
                return None;
            }
            if free(key) {
                skin.insert(key.to_string(), legible(*color, &backs, READ)?.hex().into());
            }
        }
        for (key, color) in self.backs.iter().filter(|(k, _)| free(k)) {
            skin.insert(key.to_string(), color.hex().into());
        }
        for (key, color, alpha) in self.marks.iter().filter(|(k, ..)| free(k)) {
            let veil = if *alpha == 255 { String::new() } else { format!("{alpha:02x}") };
            skin.insert(key.to_string(), (color.hex() + &veil).into());
        }
        Some(skin)
    }
}

/// Всё, что допишем в настройки. `users` — цвета самого пользователя, `kin` — ещё темы того же тона.
fn skin(palette: &Palette, users: &Map<String, Value>, kin: &[String]) -> Skin {
    let shades = Shades::of(palette);
    let mut all: Skin = frame(&shades).iter().flat_map(|a| a.paint(users, true)).collect();
    let near = users.iter().filter(|(k, _)| !foreign(k, shades.dark)).map(|(k, v)| (k.clone(), v.clone())).collect();
    let inner: Skin = inside(&shades).iter().flat_map(|a| a.paint(&near, false)).collect();
    let scope = scope(shades.dark, kin);
    if !inner.is_empty() && !users.contains_key(&scope) {
        all.insert(scope, Value::Object(inner));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::{Preset, SHIPPED};

    /// Временный профиль Windows с одним редактором.
    struct Place {
        root: PathBuf,
        home: PathBuf,
        store: PathBuf,
    }

    impl Place {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("quintex-vscode-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let home = root.join(r"AppData\Roaming\Code\User");
            std::fs::create_dir_all(&home).unwrap();
            Self { store: root.join("store"), home, root }
        }

        fn with(name: &str, settings: Option<&str>) -> Self {
            let place = Self::new(name);
            place.put(settings);
            place
        }

        fn put(&self, settings: Option<&str>) {
            match settings {
                Some(text) => std::fs::write(self.settings(), text).unwrap(),
                None => drop(std::fs::remove_file(self.settings())),
            }
        }

        fn settings(&self) -> PathBuf {
            self.home.join("settings.json")
        }

        fn text(&self) -> Option<String> {
            read(&self.settings()).unwrap()
        }

        fn apply(&self, palette: &Palette) -> Result<(), String> {
            apply(palette, &[self.home.clone()], &self.store)
        }

        fn restore(&self) -> Result<(), String> {
            restore(&[self.home.clone()], &self.store)
        }

        fn record(&self) -> PathBuf {
            record_file(&self.store, &self.home)
        }

        /// Ни копий, ни недописанных файлов.
        fn clean(&self) -> bool {
            let names = |p: &Path| std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.file_name()).collect::<Vec<_>>();
            names(&self.store).is_empty() && names(&self.home).iter().all(|n| n == "settings.json")
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn preset(name: &str) -> Palette {
        let source = SHIPPED.iter().find(|(n, _)| n.contains(name)).unwrap().1;
        Preset::parse(source).unwrap().palette(Palette::default())
    }

    fn light() -> Palette {
        let hex = |s| Rgb::from_hex(s).unwrap();
        let (background, text) = (hex("#fdf6e3"), hex("#3b4252"));
        Palette { background, text, accent: hex("#268bd2"), accent2: hex("#d33682"), muted: text.mix(background, 0.36) }
    }

    /// Все поставляемые пресеты на разных обоях, светлые, средние и те, где про текст забыли.
    fn palettes() -> Vec<(String, Palette)> {
        let wallpapers = [Rgb(20, 90, 220), Rgb(230, 40, 40), Rgb(240, 210, 30), Rgb(20, 200, 120), Rgb(128, 128, 128)];
        let bases = wallpapers.map(|c| Palette::from_pixels(std::iter::repeat(c).take(50)));
        let mut all = Vec::new();
        for (name, source) in SHIPPED {
            let preset = Preset::parse(source).unwrap();
            all.extend(bases.iter().enumerate().map(|(i, base)| (format!("{name} {i}"), preset.palette(*base))));
        }
        for back in ["#ffffff", "#fdf6e3", "#eceff4", "#e8d8c0", "#ffd0e0", "#808080", "#777777", "#5a6a7a", "#000000", "#c01020"] {
            let background = Rgb::from_hex(back).unwrap();
            for base in bases {
                all.push((format!("{back} light text"), Palette { background, ..base }));
                all.push((format!("{back} dark text"), Palette { background, text: Rgb(40, 42, 54), ..base }));
                all.push((format!("{back} accent as background"), Palette { background, accent: background, ..base }));
            }
        }
        all
    }

    const REALISTIC: &str = r##"// Настройки: "кавычки", // и { скобки } в комментарии
{
    // шрифт
    "editor.fontFamily": "Cascadia Code, 'Fira Code', monospace", /* запасной */
    "editor.fontSize": 14,
    "files.exclude": {
        "**/.git": true, // лишняя запятая ниже
        "**/node_modules": false,
    },
    "terminal.integrated.profiles.windows": { "PowerShell": { "source": "PowerShell", "args": ["-NoLogo", "/*нет*/"] } },
    "workbench.colorTheme": "Default Dark Modern",
    "[rust]": { "editor.formatOnSave": true },
    "path": "C:\\dir\\", "url": "https://example.com//a",
}
// хвост
"##;

    const CUSTOMIZED: &str = r##"{
  "editor.fontSize": 13,
  "workbench.colorCustomizations": {
    // мой курсор
    "editorCursor.foreground": "#ff0000",
    "[Default Dark Modern]": {
      "sideBar.background": "#101820",
      "editor.background": "#0a0a0a"
    },
    "[Quiet Light]": { "editor.background": "#fffff0" }
  },
  "files.autoSave": "afterDelay"
}"##;

    fn samples() -> Vec<(&'static str, Option<String>)> {
        let own = |s: &str| Some(s.to_string());
        vec![
            ("missing", None),
            ("empty", own("")),
            ("spaces", own("  \r\n")),
            ("bom only", own("\u{feff}")),
            ("comments only", own("// пусто\n/* совсем */")),
            ("braces", own("{}")),
            ("spaced braces", own("{ }\n")),
            ("open braces", own("{\n}\n")),
            ("comment inside", own("{\n    // \"a\": 1\n}\n")),
            ("comment by the brace", own("{ // мои настройки\r\n\t\"a\": 1\r\n}")),
            ("long comment by the brace", own("{ /* раз\n два */ \"a\": 1 }")),
            ("one line", own(r#"{"a":1,"b":[1,2,{"c":null}]}"#)),
            ("trailing comma", own("{\n  \"a\": 1,\n}")),
            ("realistic", own(REALISTIC)),
            ("crlf and bom", Some(format!("\u{feff}{}", REALISTIC.replace('\n', "\r\n")))),
            ("customized", own(CUSTOMIZED)),
            ("customized crlf", Some(CUSTOMIZED.replace('\n', "\r\n"))),
            ("empty customizations", own("{\n    \"workbench.colorCustomizations\": {}\n}\n")),
            ("inline customizations", own(r##"{ "workbench.colorCustomizations": { "tab.border": "#123", }, }"##)),
            ("customizations with a comment", own("{\n\t\"workbench.colorCustomizations\": {\n\t\t// потом\n\t}\n}\n")),
            ("escaped key", own("{\n    \"workbench\\u002ecolorCustomizations\": {\n        \"tab.border\": \"#123\"\n    }\n}")),
            (
                "twice",
                own("{\n  \"workbench.colorCustomizations\": { \"tab.border\": \"#111\" },\n  \"workbench.colorCustomizations\": {\n    \"tab.border\": \"#222\"\n  }\n}"),
            ),
        ]
    }

    fn colors(text: &str) -> Map<String, Value> {
        customized(Some(text)).unwrap()
    }

    #[test]
    fn on_change_off_gives_the_same_bytes() {
        for (name, original) in samples() {
            let place = Place::with("round", original.as_deref());
            place.apply(&preset("geek")).unwrap_or_else(|e| panic!("{name}: {e}"));
            let geek = place.text().unwrap();
            assert!(colors(&geek).contains_key("statusBar.background"), "{name}");
            place.apply(&light()).unwrap();
            let pale = place.text().unwrap();
            assert_ne!(geek, pale, "{name}");
            assert!(!pale.contains(colors(&geek)["statusBar.background"].as_str().unwrap()), "{name}: old colors are left");
            // Чужое на месте до последнего байта: убрав вставку, получаем прежний текст.
            for line in original.iter().flat_map(|t| t.lines()).filter(|l| l.contains("//") || l.contains("/*")) {
                assert!(pale.contains(line.trim_start_matches(['\u{feff}', '{', ' '])), "{name}: {line}");
            }
            let mixed = pale.replace("\r\n", "").contains('\n') && pale.contains("\r\n");
            assert!(!mixed, "{name}: line endings are mixed");
            place.restore().unwrap();
            assert_eq!(place.text(), original, "{name}");
            assert!(place.clean(), "{name}: files are left");
            // Второй раз возвращать нечего.
            place.restore().unwrap();
            assert_eq!(place.text(), original, "{name}");
        }
    }

    #[test]
    fn inserted_lines_follow_the_style_of_the_file() {
        let place = Place::with("style", Some("{\r\n\t\"a\": 1\r\n}\r\n"));
        place.apply(&preset("gruvbox")).unwrap();
        let text = place.text().unwrap();
        assert!(text.starts_with("{\r\n\t\"workbench.colorCustomizations\": {\r\n\t\t\"[*Dark*]"), "{}", &text[..80]);
        assert!(text.ends_with("\r\n\t},\r\n\t\"a\": 1\r\n}\r\n"));
        // Своё в чужом объекте идёт первым: блок пользователя для той же темы остаётся главнее.
        let place = Place::with("style", Some(CUSTOMIZED));
        place.apply(&preset("gruvbox")).unwrap();
        let text = place.text().unwrap();
        assert!(text.find("[*Dark*]").unwrap() < text.find("[Default Dark Modern]").unwrap());
        assert!(text.contains("\n    \"titleBar.border\": \"#"), "indent of the object is kept");
    }

    #[test]
    fn same_palette_again_writes_nothing() {
        let place = Place::with("again", Some(REALISTIC));
        place.apply(&light()).unwrap();
        let stamps = || [place.settings(), place.record()].map(|p| std::fs::metadata(p).unwrap().modified().unwrap());
        let before = stamps();
        std::thread::sleep(Duration::from_millis(30));
        place.apply(&light()).unwrap();
        assert_eq!(stamps(), before);
    }

    #[test]
    fn a_crash_between_any_two_steps_loses_nothing() {
        for (name, original) in samples() {
            let before = original.as_deref();
            let users = customized(before).unwrap();
            let [first, second] = [preset("neon"), light()].map(|p| skin(&p, &users, &[]));
            let home = Place::new("crash").home.clone();
            let record = |skins: &[&Skin]| Some(Record { home: home.clone(), before: original.clone(), skins: skins.iter().map(|s| (*s).clone()).collect() });
            let [one, two] = [&first, &second].map(|s| paint(before, s).unwrap());
            // (что лежит в копии, что лежит в файле) после каждого шага включения, смены и возврата.
            let states = [
                (record(&[&first]), original.clone()),
                (record(&[&first]), one.clone()),
                (record(&[&second, &first]), one.clone()),
                (record(&[&second, &first]), two.clone()),
                (record(&[&second]), two.clone()),
                (record(&[&second]), original.clone()),
            ];
            for (step, (record, file)) in states.into_iter().enumerate() {
                for next in [None, Some(preset("aurora"))] {
                    let place = Place::with("crash", file.as_deref());
                    record.as_ref().unwrap().save(&place.record()).unwrap();
                    // Недописанный файл прошлого запуска.
                    std::fs::write(place.home.join("settings.json.quintex-1"), "{").unwrap();
                    if let Some(palette) = next {
                        place.apply(&palette).unwrap();
                        let kept = Record::load(&place.record()).unwrap().unwrap();
                        assert!(kept.before == original && kept.skins.len() == 1, "{name}, step {step}: first original is lost");
                    }
                    place.restore().unwrap();
                    assert_eq!(place.text(), original, "{name}, step {step}");
                    assert!(place.clean(), "{name}, step {step}: files are left");
                }
            }
        }
    }

    #[test]
    fn what_the_user_changed_meanwhile_stays() {
        for crlf in [false, true] {
            let eol = |s: &str| if crlf { s.replace('\n', "\r\n") } else { s.to_string() };
            let place = Place::with("meanwhile", Some(&eol(REALISTIC)));
            place.apply(&preset("geek")).unwrap();
            // Шрифт и свой цвет в нашем же свойстве, один наш цвет изменён, один удалён.
            let text = place.text().unwrap();
            let ours = |key: &str| format!("\"{key}\": {}", colors(&text)[key]);
            let changed = text
                .replace("\"editor.fontSize\": 14", "\"editor.fontSize\": 16")
                .replace(&ours("statusBar.background"), "\"statusBar.background\": \"#ff8800\"")
                .replace(&format!("{},", ours("badge.background")), "")
                .replace(&ours("titleBar.border"), &format!("{}, // линия\n        \"peekView.border\": \"#00ff00\"", ours("titleBar.border")));
            place.put(Some(&changed));
            let check = |text: &str| {
                let doc = Doc::read(text).unwrap();
                assert_eq!(doc.value["editor.fontSize"], 16);
                assert_eq!(colors(text)["statusBar.background"], "#ff8800");
                assert_eq!(colors(text)["peekView.border"], "#00ff00");
                assert!(text.contains("// линия"));
            };
            // Смена палитры его выбор не трогает и подстраивает под него свои надписи.
            place.apply(&light()).unwrap();
            let pale = place.text().unwrap();
            check(&pale);
            place.restore().unwrap();
            let text = place.text().unwrap();
            check(&text);
            assert_eq!(colors(&text).len(), 2, "ours are left: {text}");
            assert!(place.clean());
        }
    }

    #[test]
    fn edits_outside_our_colors_come_back_byte_for_byte() {
        for (name, original) in [("own", REALISTIC), ("customized", CUSTOMIZED)] {
            let place = Place::with("outside", Some(original));
            place.apply(&preset("aurora")).unwrap();
            let edit = |t: &str| t.replace("\"editor.fontSize\": 1", "\"window.zoomLevel\": 1,\n    \"editor.fontSize\": 1");
            place.put(Some(&edit(&place.text().unwrap())));
            place.apply(&preset("neon")).unwrap();
            place.restore().unwrap();
            assert_eq!(place.text().unwrap(), edit(original), "{name}");
        }
        // Файл завели мы, а пользователь успел в него что-то дописать.
        for tail in ["", ","] {
            let place = Place::with("outside", None);
            place.apply(&preset("aurora")).unwrap();
            let text = place.text().unwrap();
            place.put(Some(&text.replace("\n    }\n}", &format!("\n    }},\n    \"a\": 1{tail}\n}}"))));
            place.restore().unwrap();
            assert_eq!(place.text().unwrap(), format!("{{\n    \"a\": 1{tail}\n}}\n"));
        }
        // Удалил весь файл: возвращать нечего и незачем.
        let place = Place::with("outside", Some(REALISTIC));
        place.apply(&light()).unwrap();
        place.put(None);
        place.restore().unwrap();
        assert!(place.text().is_none() && place.clean());
    }

    #[test]
    fn own_colors_of_the_user_are_never_replaced() {
        let place = Place::with("own", Some(CUSTOMIZED));
        place.apply(&preset("neon")).unwrap();
        let (now, users) = (colors(&place.text().unwrap()), colors(CUSTOMIZED));
        for (key, value) in &users {
            assert_eq!(&now[key], value, "{key}");
        }
        let scope = scope(true, &[]);
        // Общий цвет пользователя наш блок темы не перекрывает.
        assert!(now[&scope].get("editorCursor.foreground").is_none());
        assert!(now[&scope].get("sideBar.foreground").is_some());
    }

    #[test]
    fn parts_that_would_not_be_readable_with_the_users_colors_are_left_alone() {
        let users = |key: &str, color: &str| Map::from_iter([(key.to_string(), Value::from(color))]);
        let dark = preset("neon");
        // Чёрные буквы пользователя на нашем тёмном заголовке не видны: заголовок остаётся целиком его.
        let skin = |users: &Map<String, Value>| skin(&dark, users, &[]);
        let own = skin(&users("titleBar.activeForeground", "#222222"));
        assert!(!own.keys().any(|k| k.starts_with("titleBar.")) && own.contains_key("statusBar.background"));
        // Светлые буквы читаются, и заголовок красится.
        assert!(skin(&users("titleBar.activeForeground", "#eee")).contains_key("titleBar.activeBackground"));
        // К фону пользователя подбирается надпись, даже полупрозрачному и заданному для одной темы.
        let own = skin(&users("statusBar.background", "#5a4a4a80"));
        assert!(!own.contains_key("statusBar.background") && own.contains_key("statusBar.foreground"));
        let themed = Map::from_iter([("[Nord]".to_string(), Value::Object(users("statusBar.background", "#ffffff")))]);
        assert!(!skin(&themed).contains_key("statusBar.foreground"));
        // Белый редактор светлой темы нашему нутру не мешает: под ней этот блок не действует.
        let other = Map::from_iter([("[Quiet Light][GitHub Light]".to_string(), Value::Object(users("editor.background", "#ffffff")))]);
        assert!(skin(&other).get(&scope(true, &[])).is_some_and(|s| s.get("editor.background").is_some()));
        // Непонятный цвет не угадываем.
        assert!(!skin(&users("statusBar.background", "default")).contains_key("statusBar.foreground"));
    }

    #[test]
    fn unreadable_files_are_refused_and_untouched() {
        let deep = "{\"a\":".repeat(5000) + "1" + &"}".repeat(5000);
        let broken = [
            "{", "}", "{ \"a\": 1 ", "{ \"a\" 1 }", "{ \"a\": 1 \"b\": 2 }", "{ \"a\": 1,, }", "{,}", "[]", "[1]", "null", "{} {}", "{ 'a': 1 }",
            "{ \"a\": /* конца нет }", "{ \"a\": \"нет кавычки }", "{ \"a\": tru }", "{ \"a\": \"\\x\" }", "<<<<<<< HEAD\n{}", "{ \"a\": 1 } x", "/", "\"",
            "{ \"workbench.colorCustomizations\": null }", "{ \"workbench.colorCustomizations\": \"#fff\" }", "{ \"workbench.colorCustomizations\": [] }",
            deep.as_str(),
        ];
        for text in broken {
            let place = Place::with("broken", Some(text));
            let error = place.apply(&light()).expect_err(text);
            assert!(error.contains("settings.json"), "{error}");
            assert_eq!(place.text().unwrap(), text);
            assert!(place.clean(), "{text}");
        }
        let place = Place::new("broken");
        std::fs::write(place.settings(), [0xff, 0xfe, b'{', 0, b'}', 0]).unwrap();
        assert!(place.apply(&light()).is_err());
        assert_eq!(std::fs::read(place.settings()).unwrap(), [0xff, 0xfe, b'{', 0, b'}', 0]);
    }

    #[test]
    fn a_file_broken_while_on_waits_until_it_is_mended() {
        let place = Place::with("mended", Some(REALISTIC));
        place.apply(&preset("neon")).unwrap();
        let good = place.text().unwrap();
        let bad = good.replace("\"editor.fontSize\": 14,", "\"editor.fontSize\": ,");
        place.put(Some(&bad));
        assert!(place.restore().is_err() && place.apply(&light()).is_err());
        assert_eq!(place.text().unwrap(), bad);
        assert!(place.record().exists());
        place.put(Some(&good));
        place.restore().unwrap();
        assert_eq!(place.text().unwrap(), REALISTIC);
    }

    #[test]
    fn a_save_made_by_the_editor_at_the_same_moment_wins() {
        let place = Place::with("race", Some("{ \"a\": 2 }"));
        assert!(replace(&place.settings(), Some("{ \"a\": 1 }"), Some("{}")).is_err());
        assert!(replace(&place.settings(), Some("{ \"a\": 1 }"), None).is_err());
        assert_eq!(place.text().unwrap(), "{ \"a\": 2 }");
        assert!(place.clean());
    }

    #[test]
    fn one_editor_does_not_stop_the_others() {
        let (bad, good) = (Place::with("bad", Some("{")), Place::with("good", Some(REALISTIC)));
        let homes = [bad.home.clone(), bad.root.join("no such editor"), good.home.clone()];
        assert!(apply(&light(), &homes, &good.store).is_err());
        assert_ne!(good.text().unwrap(), REALISTIC);
        // Редактора в списке уже нет, а его настройки всё равно возвращаются.
        restore(&[], &good.store).unwrap();
        assert_eq!(good.text().unwrap(), REALISTIC);
        assert!(good.clean() && !homes[1].exists());
    }

    #[test]
    fn a_linked_file_stays_a_link() {
        let place = Place::new("link");
        let real = place.root.join("dotfiles.json");
        std::fs::write(&real, REALISTIC).unwrap();
        // Ссылки разрешены не на каждом компьютере.
        if std::os::windows::fs::symlink_file(&real, place.settings()).is_err() {
            eprintln!("symlinks are not allowed here, skipped");
            return;
        }
        place.apply(&light()).unwrap();
        assert!(std::fs::symlink_metadata(place.settings()).unwrap().is_symlink());
        assert!(std::fs::read_to_string(&real).unwrap().contains("statusBar.background"));
        place.restore().unwrap();
        assert!(std::fs::symlink_metadata(place.settings()).unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), REALISTIC);
    }

    #[test]
    fn a_huge_file_is_fine() {
        let mut text = String::from("{\n");
        for i in 0..150_000 {
            text += &format!("    \"key.{i}\": {{ \"путь\": \"C:\\\\dir\\\\{i}\", \"n\": [{i}, 2.5e3, true] }}, // строка {i}\n");
        }
        text += "}\n";
        let place = Place::with("huge", Some(&text));
        let started = std::time::Instant::now();
        place.apply(&light()).unwrap();
        // Правка снаружи ведёт длинной дорогой: с разбором, а не сравнением.
        let edited = |t: &str| t.replacen("2.5e3", "2.5e4", 1);
        place.put(Some(&edited(&place.text().unwrap())));
        place.restore().unwrap();
        println!("{} MB: {:?}", text.len() >> 20, started.elapsed());
        assert!(place.text().unwrap() == edited(&text));
    }

    /// Случайные настройки с комментариями в любых местах.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, n: u64) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }

        fn gap(&mut self) -> &'static str {
            const GAPS: [&str; 10] = ["", "", " ", "\n    ", "\r\n\t", " // } , \"x\": {\n  ", "/* , \" */", " /* {\n */\n  ", "\n\n", "\n  // ё\r\n    "];
            GAPS[self.roll(10) as usize]
        }

        fn object(&mut self, keys: &[&str], depth: u32) -> String {
            let mut text = String::from("{");
            let count = self.roll(keys.len() as u64 + 1) as usize;
            for (i, key) in keys.iter().take(count).enumerate() {
                let value = match self.roll(6) {
                    _ if key.starts_with('[') || *key == PROPERTY => {
                        let inner: &[&str] = if *key == PROPERTY { &["tab.border", "[Nord]", "statusBar.border"] } else { &["peekView.border", "badge.foreground"] };
                        self.object(inner, depth)
                    }
                    0 if depth > 0 => self.object(&["a", "b", "c"], depth - 1),
                    1 => "[1, \"]\", {\"a\": \"}\"}]".into(),
                    2 => "-1.5e3".into(),
                    _ => "\"#ffeedd\"".into(),
                };
                text += &format!("{}\"{key}\"{}:{}{value}{}", self.gap(), self.gap(), self.gap(), self.gap());
                if i + 1 < count || self.roll(3) == 0 {
                    text.push(',');
                }
            }
            text + self.gap() + "}"
        }
    }

    #[test]
    fn any_layout_survives_both_ways_back() {
        let mut dice = Dice(7);
        let palettes = [preset("neon"), light()];
        for round in 0..3000 {
            let keys = ["a // {", "path\\\\", PROPERTY, "z", "[rust]x"];
            let original = format!("{}{}{}", dice.gap(), dice.object(&keys, 2), dice.gap());
            let users = customized(Some(&original)).unwrap_or_else(|e| panic!("{e}: {original}"));
            let ours = skin(&palettes[round % 2], &users, &[]);
            let painted = paint(Some(&original), &ours).unwrap_or_else(|e| panic!("{e}: {original}")).unwrap();
            let record = |before: &str| Record { home: PathBuf::new(), before: Some(before.into()), skins: vec![ours.clone()] };
            assert_eq!(record(&original).undo(Some(&painted)).unwrap().unwrap(), original);
            // Длинная дорога: прежнее по смыслу, и все комментарии целы.
            let combed = record(&original).comb(&painted).unwrap_or_else(|e| panic!("{e}: {original}")).unwrap();
            assert_eq!(Doc::read(&combed).unwrap().value, Doc::read(&original).unwrap().value, "{original}\n---\n{combed}");
            let ink = |s: &str| s.split_whitespace().collect::<String>();
            assert_eq!(ink(&combed), ink(&original));
        }
    }

    // ------------------------------------------------------------ Цвета

    /// Все цвета, какими их увидит VS Code под темой того же тона.
    fn seen(palette: &Palette) -> std::collections::HashMap<String, Rgb> {
        let skin = skin(palette, &Map::new(), &[]);
        let inner = skin.values().filter_map(Value::as_object).flatten();
        skin.iter().chain(inner).filter_map(|(k, v)| Some((k.clone(), parse(v)?.0))).collect()
    }

    #[test]
    fn text_is_readable_with_every_palette() {
        // Пары, которые встречаются на экране, выписаны отдельно от устройства частей.
        let pairs = [
            ("titleBar.activeForeground", "titleBar.activeBackground"),
            ("titleBar.inactiveForeground", "titleBar.inactiveBackground"),
            ("commandCenter.foreground", "commandCenter.background"),
            ("commandCenter.activeForeground", "commandCenter.activeBackground"),
            ("menubar.selectionForeground", "menubar.selectionBackground"),
            ("activityBar.foreground", "activityBar.background"),
            ("activityBar.inactiveForeground", "activityBar.background"),
            ("modernActivityBarItem.activeForeground", "modernActivityBarItem.activeBackground"),
            ("modernActivityBarItem.hoverForeground", "modernActivityBarItem.hoverBackground"),
            ("activityBarBadge.foreground", "activityBarBadge.background"),
            ("badge.foreground", "badge.background"),
            ("button.foreground", "button.background"),
            ("button.foreground", "button.hoverBackground"),
            ("button.secondaryForeground", "button.secondaryBackground"),
            ("statusBar.foreground", "statusBar.background"),
            ("statusBar.debuggingForeground", "statusBar.debuggingBackground"),
            ("statusBarItem.hoverForeground", "statusBarItem.hoverBackground"),
            ("statusBarItem.remoteForeground", "statusBarItem.remoteBackground"),
            ("statusBarItem.remoteHoverForeground", "statusBarItem.remoteHoverBackground"),
            ("terminal.foreground", "terminal.background"),
            ("terminal.ansiBrightBlack", "terminal.background"),
            ("sideBar.foreground", "sideBar.background"),
            ("descriptionForeground", "sideBar.background"),
            ("descriptionForeground", "list.inactiveSelectionBackground"),
            ("foreground", "editor.background"),
            ("foreground", "panel.background"),
            ("textLink.foreground", "editor.background"),
            ("textLink.foreground", "notifications.background"),
            ("editorLineNumber.foreground", "editor.background"),
            ("tab.activeForeground", "tab.activeBackground"),
            ("tab.inactiveForeground", "tab.inactiveBackground"),
            ("tab.hoverForeground", "tab.hoverBackground"),
            ("panelTitle.inactiveForeground", "panel.background"),
            ("breadcrumb.foreground", "breadcrumb.background"),
            ("input.foreground", "input.background"),
            ("input.placeholderForeground", "input.background"),
            ("dropdown.foreground", "dropdown.listBackground"),
            ("list.highlightForeground", "quickInput.background"),
            ("list.highlightForeground", "editorSuggestWidget.background"),
            ("list.activeSelectionForeground", "list.activeSelectionBackground"),
            ("quickInputList.focusHighlightForeground", "quickInputList.focusBackground"),
            ("menu.foreground", "menu.background"),
            ("menu.selectionForeground", "menu.selectionBackground"),
        ];
        let ansi = ["Red", "Green", "Yellow", "Blue", "Magenta", "Cyan", "White", "BrightRed", "BrightGreen", "BrightYellow", "BrightBlue", "BrightMagenta", "BrightCyan", "BrightWhite"]
            .map(|c| format!("terminal.ansi{c}"));
        let mut worst = (f32::MAX, String::new());
        for (name, palette) in palettes() {
            let colors = seen(&palette);
            let all = pairs.iter().copied().chain(ansi.iter().map(|k| (k.as_str(), "terminal.background")));
            for (text, back) in all {
                let ratio = contrast(colors[text], colors[back]);
                assert!(ratio >= READ, "{name}: {text} on {back} is {ratio}");
                if ratio < worst.0 {
                    worst = (ratio, format!("{name}: {text} on {back}"));
                }
            }
        }
        println!("{} palettes, worst {worst:?}", palettes().len());
        for (name, palette) in palettes() {
            let colors = seen(&palette);
            for (mark, back) in [("activityBar.activeBorder", "activityBar.background"), ("focusBorder", "editor.background"), ("button.background", "sideBar.background")] {
                assert!(contrast(colors[mark], colors[back]) >= 3.0, "{name}: {mark} is not visible");
            }
        }
    }

    #[test]
    fn code_keeps_the_contrast_of_its_own_theme() {
        // Бледные и основные цвета из Dark+ и Light+.
        let dark = ["#6a9955", "#ce9178", "#569cd6", "#c586c0", "#d4d4d4", "#808080"];
        let light = ["#008000", "#a31515", "#0000ff", "#af00db", "#000000", "#795e26"];
        for (name, palette) in palettes() {
            let shades = Shades::of(&palette);
            let (code, native) = if shades.dark { (dark, Rgb(30, 30, 30)) } else { (light, WHITE) };
            let colors = seen(&palette);
            for back in ["editor.background", "editorHoverWidget.background", "panel.background"] {
                for c in code.map(|c| Rgb::from_hex(c).unwrap()) {
                    let ratio = contrast(c, colors[back]);
                    assert!(ratio >= READ || ratio >= contrast(c, native) * 0.88, "{name}: {} on {back} is {ratio}", c.hex());
                }
            }
        }
    }

    #[test]
    fn a_theme_of_the_other_tone_gets_only_the_frame() {
        for (palette, own, other) in [(preset("neon"), "[*Dark*]", "[*Light*]"), (light(), "[*Light*]", "[*Dark*]")] {
            let skin = skin(&palette, &Map::new(), &[]);
            let scopes: Vec<&String> = skin.keys().filter(|k| k.starts_with('[')).collect();
            assert!(scopes.len() == 1 && scopes[0].starts_with(own) && !scopes[0].contains(other), "{scopes:?}");
            // Общие надписи и фоны под кодом, попав в рамку, испортили бы чужую тему.
            for key in ["editor.background", "foreground", "panel.background", "sideBar.background", "list.hoverBackground", "menu.background"] {
                assert!(!skin.contains_key(key) && skin[scopes[0]].get(key).is_some(), "{key}");
            }
        }
    }

    #[test]
    fn no_color_is_listed_twice() {
        let shades = Shades::of(&light());
        let mut seen = std::collections::HashSet::new();
        for area in frame(&shades).into_iter().chain(inside(&shades)) {
            let keys = area.backs.iter().map(|c| c.0).chain(area.texts.iter().map(|c| c.0)).chain(area.marks.iter().map(|c| c.0));
            keys.for_each(|k| assert!(seen.insert(k), "{k}"));
        }
        assert!(seen.len() > 150);
    }

    #[test]
    fn presets_look_like_themselves() {
        // Пределы для кода почти не меняют фон пресета, а акцент остаётся акцентом.
        let gruvbox = Shades::of(&preset("gruvbox"));
        assert!(gruvbox.sheet.0.abs_diff(0x28) <= 2, "{:?}", gruvbox.sheet);
        assert_eq!(seen(&preset("terminal"))["editor.background"], Rgb(0x1a, 0x1b, 0x26));
        assert_eq!(seen(&preset("neon"))["button.background"], Rgb(0xff, 0x2a, 0x6d));
        assert_eq!(seen(&light())["editor.background"], Rgb(0xfd, 0xf6, 0xe3));
    }

    #[test]
    fn themes_of_extensions_are_told_by_tone() {
        let place = Place::with("themes", Some(REALISTIC));
        let extension = |name: &str, package: &str| {
            let folder = place.root.join(r".vscode\extensions").join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("package.json"), package).unwrap();
        };
        extension("dracula", r#"{"contributes":{"themes":[{"label":"Dracula Theme","uiTheme":"vs-dark"},{"label":"Alucard","uiTheme":"vs"}]}}"#);
        extension("nord", r#"{"contributes":{"themes":[{"id":"Nord","label":"%nord%"},{"label":"%x%"},{"label":"Nord Dark","uiTheme":"vs-dark"},{"label":"a]b"}]}}"#);
        extension("contrast", r#"{"contributes":{"themes":[{"label":"Loud","uiTheme":"hc-black"}]}}"#);
        extension("other", r#"{"contributes":{"commands":[]}}"#);
        extension("broken", "{");
        assert_eq!(kin(&place.home, true), ["Dracula Theme", "Nord"]);
        assert_eq!(kin(&place.home, false), ["Alucard"]);
        place.apply(&light()).unwrap();
        assert!(colors(&place.text().unwrap()).contains_key("[*Light*][Quiet Light][Alucard]"));
        // Тему поставили, пока цвета включены: файл всё равно возвращается прежним.
        extension("more", r#"{"contributes":{"themes":[{"label":"Paper","uiTheme":"vs"}]}}"#);
        place.apply(&light()).unwrap();
        assert!(colors(&place.text().unwrap()).contains_key("[*Light*][Quiet Light][Alucard][Paper]"));
        place.restore().unwrap();
        assert_eq!(place.text().unwrap(), REALISTIC);
    }

    #[test]
    fn colors_of_settings_are_read_in_all_forms() {
        let of = |s: &str| parse(&Value::from(s));
        assert_eq!(of("#fff"), Some((WHITE, 1.0)));
        assert_eq!(of("#0F08").map(|(c, a)| (c, (a * 255.0).round())), Some((Rgb(0, 255, 0), 136.0)));
        assert_eq!(of("#11223300"), Some((Rgb(17, 34, 51), 0.0)));
        for bad in ["", "#", "#12", "#12345", "red", "#1234567", "#ёё", "#ggg", "#123456789"] {
            assert_eq!(of(bad), None, "{bad}");
        }
    }

    /// Настоящие темы установленного VS Code: цвета кода на наших фонах против их собственных. Только читает папку программы:
    /// `cargo test --profile fast --offline built_in -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn built_in_themes_stay_readable() {
        let program = opener("vscode").expect("VS Code is not installed");
        assert!(homes().iter().any(|h| h.ends_with(r"Code\User")));
        let version = std::fs::read_dir(program.parent().unwrap()).unwrap().flatten().map(|e| e.path().join(r"resources\app\extensions"));
        let extensions = version.into_iter().find(|p| p.is_dir()).unwrap();
        fn load(file: &Path) -> (Map<String, Value>, Vec<Value>) {
            let text = std::fs::read_to_string(file).unwrap();
            let theme = Doc::read(&text).unwrap_or_else(|e| panic!("{}: {e}", file.display())).value;
            let (mut colors, mut tokens) = theme["include"].as_str().map(|f| load(&file.with_file_name(f))).unwrap_or_default();
            colors.extend(theme["colors"].as_object().cloned().unwrap_or_default());
            tokens.extend(["tokenColors", "settings"].iter().filter_map(|k| theme[*k].as_array()).flatten().cloned());
            (colors, tokens)
        }
        let (mut count, mut bad) = (0, Vec::new());
        for folder in std::fs::read_dir(extensions).unwrap().flatten() {
            let Ok(package) = std::fs::read(folder.path().join("package.json")) else { continue };
            let package: Value = serde_json::from_slice(&package).unwrap();
            for theme in package["contributes"]["themes"].as_array().into_iter().flatten() {
                let (name, tone) = (theme["id"].as_str().unwrap(), theme["uiTheme"].as_str().unwrap());
                // Контрастные темы и «Abyss» получают только рамку.
                if tone.starts_with("hc") || name == "Abyss" {
                    continue;
                }
                let dark = tone == "vs-dark";
                let fits = |n: &str| n == name || n.trim_matches('*').len() < n.len() && name.contains(n.trim_matches('*'));
                assert!(if dark { DARK.iter().any(|n| fits(n)) } else { LIGHT.iter().any(|n| fits(n)) }, "{name} is not known");
                assert!(!if dark { LIGHT.iter().any(|n| fits(n)) } else { DARK.iter().any(|n| fits(n)) }, "{name} is taken for the other tone");
                let (colors, tokens) = load(&folder.path().join(theme["path"].as_str().unwrap()));
                let native = colors.get("editor.background").and_then(parse).map_or(if dark { Rgb(30, 30, 30) } else { WHITE }, |c| c.0);
                let code: Vec<Rgb> = tokens.iter().filter_map(|t| parse(&t["settings"]["foreground"])).map(|c| c.0).collect();
                let mut worst = (f32::MAX, String::new());
                for (preset, palette) in palettes().into_iter().filter(|(_, p)| Shades::of(p).dark == dark) {
                    let sheet = seen(&palette)["editor.background"];
                    for c in &code {
                        // Насколько хуже, чем было; то, что и так читается, не считаем.
                        let (was, now) = (contrast(*c, native), contrast(*c, sheet));
                        let loss = now / was.min(READ);
                        if loss < worst.0 {
                            worst = (loss, format!("{} {was:.2} -> {now:.2}, {preset}", c.hex()));
                        }
                    }
                }
                println!("{name}: {} colors, worst {:.2} ({})", code.len(), worst.0, worst.1);
                if worst.0 < 0.8 {
                    bad.push(format!("{name}: {worst:?}"));
                }
                count += 1;
            }
        }
        assert!(count > 10 && bad.is_empty(), "{count} themes, {bad:#?}");
    }
}
