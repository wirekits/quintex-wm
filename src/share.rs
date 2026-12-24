//! Весь пресет одним файлом: настройки и картинки, без которых он не соберётся на чужом компьютере.
//!
//! Файл `.quintex`: метка `MAGIC`, номер формата, число частей и сами части подряд. У части длина имени (2 байта), имя,
//! длина содержимого (4 байта) и содержимое; все числа little-endian. Первая часть — `preset.toml`, остальные — картинки
//! `pictures/3.jpg` и `pictures/3/012.jpg` (папка для слайд-шоу). Других имён не бывает, поэтому чужой файл не может
//! записать что-то мимо своей папки.

use std::fs::{self, File};
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use image::{ImageFormat, ImageReader};

use crate::block::Info;
use crate::blocks::widget;
use crate::preset::{self, Metric, OnClick, Preset, WidgetKind as Kind};
use crate::{runtime, system, template};

mod bare;

const MAGIC: &[u8] = b"QUINTEX\x1a";
const VERSION: u32 = 1;
const SETTINGS: &str = "preset.toml";
const PICTURES: &str = "pictures/";
const ENDINGS: [&str; 5] = ["jpg", "png", "gif", "webp", "bmp"];

/// Сколько мегабайт занимает одна картинка, одна папка и все вместе. Файл целиком чуть больше: в нём ещё настройки.
const PICTURE: usize = 32 << 20;
const FOLDER: usize = 48 << 20;
const ALL: usize = 160 << 20;
const FILE: usize = ALL + (1 << 20);
const TOML: usize = 512 << 10;
/// Сколько картинок берём из папки и сколько частей бывает в файле.
const SLIDES: usize = 60;
const PARTS: usize = 400;
/// Точек в картинке и во всех кадрах гифки: маленький файл может развернуться в гигабайты.
const DOTS: u64 = 64_000_000;
const FILM: u64 = 2_000_000_000;
/// Длина любой надписи и число приложений в списке.
const WORDS: usize = 4000;
const NAMES: usize = 200;

const FOREIGN: &str = "This is not a Quintex preset file";
const NEWER: &str = "This file was made by a newer Quintex. Update Quintex to open it";
const BROKEN: &str = "This file is damaged";
const UNKNOWN: &str = "The settings in this file cannot be read. It may come from a newer Quintex";
const HEAVY: &str = "This file is too big: 160 MB is the most";

/// Окно «Сохранить как» и сам файл; None — передумали. Вызывается не из главного потока.
pub fn export(preset: Preset) -> Result<Option<PathBuf>, String> {
    let owner = runtime::owner();
    let title = public_name(&preset.name, &owner);
    let Some(path) = system::place_preset(&file_name(&title)) else { return Ok(None) };
    save(&path, &pack(&preset, &owner)?)?;
    Ok(Some(path))
}

/// Окно «Открыть» (если файл ещё не выбран) и разбор файла. Возвращает новый пресет в папке пользователя;
/// None — передумали. Вызывается не из главного потока.
pub fn import(file: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let Some(path) = file.map(Path::to_path_buf).or_else(system::pick_preset) else { return Ok(None) };
    let data = load(&path, FILE).map_err(|e| if e.kind() == io::ErrorKind::FileTooLarge { HEAVY.into() } else { sorry("open", &e) })?;
    unpack(&data, &preset::data_dir()).map(Some)
}

/// Windows объясняет ошибки на языке системы, а у нас всё по-английски.
fn sorry(what: &str, e: &io::Error) -> String {
    let why = match e.kind() {
        io::ErrorKind::NotFound => "it is not there any more",
        io::ErrorKind::PermissionDenied => "Windows does not allow it",
        io::ErrorKind::StorageFull => "the disk is full",
        _ => "Windows reported an error",
    };
    format!("Could not {what} the file: {why}")
}

/// Файл целиком, но не больше `most` байт.
fn load(path: &Path, most: usize) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let heavy = || Err(io::ErrorKind::FileTooLarge.into());
    if file.metadata()?.len() > most as u64 {
        return heavy();
    }
    let mut data = Vec::new();
    // За время чтения файл мог и вырасти.
    file.take(most as u64 + 1).read_to_end(&mut data)?;
    if data.len() > most { heavy() } else { Ok(data) }
}

/// Прежний файл с тем же именем остаётся целым, пока новый не записан до конца.
fn save(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    fs::write(&part, data).and_then(|_| fs::rename(&part, path)).map_err(|e| {
        let _ = fs::remove_file(&part);
        sorry("save", &e)
    })
}

/// Имя, под которым файл предложат сохранить.
fn file_name(title: &str) -> String {
    let name: String = title.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { ' ' } else { c }).take(80).collect();
    format!("{}.quintex", line(name.trim_end_matches(['.', ' '])))
}

// Сам файл.

/// Ещё не прочитанный остаток.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn number(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn part(&mut self) -> Option<(&'a str, &'a [u8])> {
        let name = u16::from_le_bytes(self.take(2)?.try_into().ok()?);
        let name = std::str::from_utf8(self.take(name as usize)?).ok()?;
        let size = self.number()? as usize;
        Some((name, self.take(size)?))
    }
}

type Part = (String, Vec<u8>);

fn bind(parts: &[Part]) -> Vec<u8> {
    let mut out = [MAGIC, &VERSION.to_le_bytes(), &(parts.len() as u32).to_le_bytes()].concat();
    for (name, data) in parts {
        out.extend((name.len() as u16).to_le_bytes());
        out.extend(name.as_bytes());
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
    }
    out
}

/// Настройки и картинки с именами. Всё, чего не могла написать `bind`, — ошибка.
fn unbind(data: &[u8]) -> Result<(&[u8], Vec<(&str, &[u8])>), String> {
    let mut rest = Bytes(data);
    if rest.take(MAGIC.len()) != Some(MAGIC) {
        return Err(FOREIGN.into());
    }
    match rest.number() {
        Some(VERSION) => {}
        Some(v) if v > VERSION => return Err(NEWER.into()),
        _ => return Err(BROKEN.into()),
    }
    let count = rest.number().filter(|n| (1..=PARTS as u32).contains(n)).ok_or(BROKEN)?;
    let (first, settings) = rest.part().ok_or(BROKEN)?;
    let mut pictures: Vec<(&str, &[u8])> = Vec::new();
    for _ in 1..count {
        let (name, data) = rest.part().ok_or(BROKEN)?;
        if !proper(name) || data.len() > PICTURE || pictures.iter().any(|p| p.0 == name) {
            return Err(BROKEN.into());
        }
        pictures.push((name, data));
    }
    if first != SETTINGS || settings.len() > TOML || !rest.0.is_empty() {
        return Err(BROKEN.into());
    }
    Ok((settings, pictures))
}

/// `pictures/7.jpg` или `pictures/7/012.jpg`, и ничего больше.
fn proper(name: &str) -> bool {
    let number = |s: &str| (1..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let Some((path, ending)) = name.strip_prefix(PICTURES).and_then(|n| n.split_once('.')) else { return false };
    ENDINGS.contains(&ending) && path.split_once('/').map_or_else(|| number(path), |(folder, file)| number(folder) && number(file))
}

// Картинки.

/// Окончание имени по содержимому и байты без лишних сведений. None — это не картинка, ошибка — слишком большая.
fn inspect(data: &[u8]) -> Result<Option<(&'static str, Vec<u8>)>, String> {
    let Ok(format) = image::guess_format(data) else { return Ok(None) };
    let ending = match format {
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Png => "png",
        ImageFormat::Gif => "gif",
        ImageFormat::WebP => "webp",
        ImageFormat::Bmp => "bmp",
        _ => return Ok(None),
    };
    let Ok((w, h)) = ImageReader::with_format(Cursor::new(data), format).into_dimensions() else { return Ok(None) };
    let Some((data, frames)) = bare::bare(format, data) else { return Ok(None) };
    let dots = w as u64 * h as u64;
    if dots > DOTS || dots * frames > FILM {
        return Err("A picture in this preset is too big: 64 megapixels is the most".into());
    }
    Ok(Some((ending, data)))
}

/// Картинки, которые едут вместе с пресетом.
#[derive(Default)]
struct Album {
    parts: Vec<Part>,
    /// Файл или папка и имя, которое они получили: одну и ту же картинку кладём один раз.
    known: Vec<(PathBuf, String)>,
    size: usize,
}

impl Album {
    /// Имя картинки или папки внутри файла. Пусто — показывать нечего: дома виджет тоже пуст.
    fn add(&mut self, source: &str) -> Result<String, String> {
        let path = PathBuf::from(source.trim().trim_matches('"'));
        if !path.is_absolute() {
            return Ok(String::new());
        }
        if let Some((_, name)) = self.known.iter().find(|(p, _)| *p == path) {
            return Ok(name.clone());
        }
        // Настоящие имена остаются дома: в них бывает личное.
        let place = format!("{PICTURES}{}", self.known.len() + 1);
        let slides = widget::pictures(&path);
        let name = if slides.is_empty() { self.single(&path, &place)? } else { self.folder(&slides, place)? };
        self.known.push((path, name.clone()));
        Ok(name)
    }

    fn single(&mut self, path: &Path, place: &str) -> Result<String, String> {
        match load(path, PICTURE) {
            Ok(data) => inspect(&data)?.map_or(Ok(String::new()), |(ending, data)| self.put(format!("{place}.{ending}"), data)),
            Err(e) if e.kind() == io::ErrorKind::FileTooLarge => Err("A picture in this preset is too big: 32 MB is the most".into()),
            Err(_) => Ok(String::new()),
        }
    }

    /// Слайд-шоу обойдётся и без части картинок, поэтому лишние и негодные просто не берём.
    fn folder(&mut self, slides: &[PathBuf], place: String) -> Result<String, String> {
        let (before, mut size) = (self.parts.len(), 0);
        for (i, path) in slides.iter().take(SLIDES).enumerate() {
            let Some((ending, data)) = load(path, PICTURE).ok().and_then(|d| inspect(&d).ok().flatten()) else { continue };
            if size + data.len() <= FOLDER {
                size += data.len();
                self.put(format!("{place}/{:03}.{ending}", i + 1), data)?;
            }
        }
        Ok(if self.parts.len() > before { place } else { String::new() })
    }

    fn put(&mut self, name: String, data: Vec<u8>) -> Result<String, String> {
        self.size += data.len();
        // Ещё одна часть — сами настройки.
        if self.size > ALL || self.parts.len() + 1 >= PARTS {
            return Err("Too many pictures for one file: 160 MB is the most".into());
        }
        self.parts.push((name.clone(), data));
        Ok(name)
    }
}

// Что можно отдать.

/// Имена хозяина и его компьютера: в файл они попасть не должны.
type Owner = (String, String);

fn pack(preset: &Preset, owner: &Owner) -> Result<Vec<u8>, String> {
    let mut p = preset.clone();
    let mut album = Album::default();
    guard(&mut p);
    forget_owner(&mut p, owner);
    for (w, own) in p.widgets.iter_mut().zip(&preset.widgets).filter(|(w, _)| w.kind == Kind::Picture) {
        w.text = album.add(&own.text)?;
    }
    let settings = p.to_toml().into_bytes();
    if settings.len() > TOML {
        return Err("This preset has too much text for one file".into());
    }
    album.parts.insert(0, (SETTINGS.into(), settings));
    Ok(bind(&album.parts))
}

/// Все поля, куда можно вписать что угодно.
fn words(p: &mut Preset) -> Vec<&mut String> {
    let c = &mut p.colors;
    let mut all = vec![&mut p.name, &mut p.tiling.float];
    all.extend([&mut p.font, &mut p.time_format, &mut p.date_format, &mut c.background, &mut c.accent, &mut c.accent2, &mut c.text].into_iter().flatten());
    all.extend(p.bar.iter_mut().map(|b| &mut b.custom_text));
    all.extend(p.dock.iter_mut().flat_map(|d| &mut d.pinned));
    all.extend(p.launcher.iter_mut().flat_map(|l| &mut l.pinned));
    for w in &mut p.widgets {
        all.extend([&mut w.text, &mut w.caption, &mut w.target]);
        all.extend(&mut w.font);
    }
    all
}

/// Убирает всё личное: дела, город, пути, имена. Виджеты остаются и просят вписать своё.
fn forget_owner(p: &mut Preset, owner: &Owner) {
    p.name = public_name(&p.name, owner);
    for format in [&mut p.time_format, &mut p.date_format].into_iter().flatten() {
        *format = renamed(format, owner, ["", ""]);
    }
    if let Some(b) = &mut p.bar {
        b.custom_text = anonymous(&b.custom_text, owner);
    }
    for w in &mut p.widgets {
        // У остальных видов в этих полях только забытое от прежнего вида.
        w.text = match w.kind {
            Kind::Text | Kind::Button => anonymous(&w.text, owner),
            Kind::Apps => w.text.clone(),
            Kind::Meter if w.metric == Metric::Disk => w.text.trim().chars().take(1).collect(),
            Kind::Command if shareable(&w.text, owner) => w.text.clone(),
            _ => String::new(),
        };
        w.caption = match w.kind {
            Kind::Meter => anonymous(&w.caption, owner),
            Kind::Todo => renamed(&w.caption, owner, ["", ""]),
            _ => String::new(),
        };
        let used = w.click == OnClick::Open || w.kind == Kind::Button;
        if !used || mentions(&w.target, owner) {
            w.target.clear();
        }
    }
    words(p).into_iter().for_each(|s| *s = pathless(s));
}

fn public_name(name: &str, owner: &Owner) -> String {
    let name: String = line(name).chars().take(60).collect();
    if name.is_empty() || mentions(&name, owner) || pathless(&name) != name { "My desktop".into() } else { name }
}

/// Команду отдаём, только если в ней нет ни путей, ни имён, ни чего-то похожего на пароль.
fn shareable(command: &str, owner: &Owner) -> bool {
    let low = command.to_lowercase();
    let secret = ["password", "passwd", "pwd=", "token", "secret", "api_key", "apikey", "api-key", "bearer", "authorization"];
    !command.contains('\\') && pathless(command) == command && !low.contains("~/") && !mentions(command, owner) && !secret.iter().any(|s| low.contains(s))
}

/// Где в строке начинается путь: `C:\…`, `\\компьютер\…` или `%APPDATA%\…`.
fn path_at(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let at = |i: usize| bytes.get(i).copied().unwrap_or(0);
    (0..bytes.len()).find(|&i| {
        // Буква диска стоит отдельно: иначе за путь сошли бы https:/ и %H:/.
        let alone = i == 0 || !(at(i - 1).is_ascii_alphanumeric() || at(i - 1) == b'%');
        match at(i) {
            b'\\' => at(i + 1) == b'\\' && (at(i + 2).is_ascii_alphanumeric() || at(i + 2) > 127 || matches!(at(i + 2), b'?' | b'.')),
            b'%' => at(i + 1) == b'\\',
            c => alone && c.is_ascii_alphabetic() && at(i + 1) == b':' && matches!(at(i + 2), b'\\' | b'/'),
        }
    })
}

/// Путь обрывает строку: где он кончается, не понять, в именах папок бывают и пробелы.
fn pathless(text: &str) -> String {
    let cut = |l: &str| path_at(l).map_or(l.to_string(), |i| format!("{}…", &l[..i]));
    text.split('\n').map(cut).collect::<Vec<_>>().join("\n")
}

/// Остаток строки после слова `name`, если она с него начинается. Регистр не важен.
fn after<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = text.chars();
    for c in name.chars() {
        if !rest.next()?.to_lowercase().eq(c.to_lowercase()) {
            return None;
        }
    }
    let rest = rest.as_str();
    (!rest.starts_with(char::is_alphanumeric)).then_some(rest)
}

/// Имена хозяина и компьютера, стоящие отдельным словом, заменены на `instead`.
fn renamed(text: &str, (user, computer): &Owner, instead: [&str; 2]) -> String {
    let mut names = [(user, instead[0]), (computer, instead[1])];
    // Компьютер часто зовут по хозяину: длинное имя ищем первым.
    names.sort_by_key(|(n, _)| std::cmp::Reverse(n.len()));
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut inside = false;
    while let Some(c) = rest.chars().next() {
        // Имя из одной буквы встретилось бы где угодно.
        let found = names.iter().filter(|(n, _)| !inside && n.chars().nth(1).is_some()).find_map(|(n, to)| Some((after(rest, n)?, to)));
        if let Some((tail, to)) = found {
            out += to;
            (rest, inside) = (tail, true);
        } else {
            out.push(c);
            (rest, inside) = (&rest[c.len_utf8()..], c.is_alphanumeric());
        }
    }
    out
}

fn mentions(text: &str, owner: &Owner) -> bool {
    renamed(text, owner, ["", ""]) != text
}

/// Текст с переменными без имён и города: вместо имён встают `{user}` и `{pc}`, и каждый увидит свои.
fn anonymous(text: &str, owner: &Owner) -> String {
    let plain = |s: &str| renamed(s, owner, ["{user}", "{pc}"]);
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, (inner, tail))) = rest.split_once('{').and_then(|(b, r)| Some((b, r.split_once('}')?))) {
        out += &plain(before);
        rest = tail;
        let whole = format!("{{{inner}}}");
        let (name, arg) = inner.split_once(':').unwrap_or((inner, ""));
        out += &if matches!(name.trim(), "temp" | "sky") {
            format!("{{{name}}}")
        } else if template::render(&whole, &Info::default()) == whole {
            // Незнакомое в скобках видно как есть, значит, это обычный текст.
            format!("{{{}}}", renamed(inner, owner, ["user", "pc"]))
        } else if arg.is_empty() {
            whole
        } else {
            format!("{{{name}:{}}}", renamed(arg, owner, ["user", "pc"]))
        };
    }
    out + &plain(rest)
}

// Что можно принять.

/// Одна строка без невидимых знаков: команду показывают в одну строку, и спрятать в ней вторую нельзя.
fn line(text: &str) -> String {
    let seen = |c: &char| !matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    let text: String = text.chars().filter(seen).map(|c| if c.is_control() { ' ' } else { c }).collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Что имеет смысл открывать на чужом компьютере: приложение по названию или страница в интернете.
/// Не путь, не команда Windows вроде `ms-settings:` и не адрес с переменными: он унёс бы чужие данные на сайт.
fn portable(target: &str) -> bool {
    let target = target.trim();
    let web = ["https://", "http://"].iter().any(|s| target.get(..s.len()).is_some_and(|t| t.eq_ignore_ascii_case(s)));
    let wrong = |c: char| "\\{}\"<>|*".contains(c) || if web { c == ' ' } else { "/:?".contains(c) };
    line(target) == target && !target.contains(wrong)
}

/// Названия через запятую без тех, что не годятся.
fn portables(text: &str) -> String {
    let all = widget::names(text);
    if all.len() <= NAMES && all.iter().all(|n| portable(n)) {
        return text.to_string();
    }
    all.into_iter().filter(|n| portable(n)).take(NAMES).collect::<Vec<_>>().join(", ")
}

/// Одинаково при сохранении и при открытии: чужой файл мог собрать кто угодно.
fn guard(p: &mut Preset) {
    // Менять настройки других программ и двигать все открытые окна можно, только если хозяин компьютера включил это сам.
    p.sync = Default::default();
    p.tiling.on = false;
    for list in [p.dock.as_mut().map(|d| &mut d.pinned), p.launcher.as_mut().map(|l| &mut l.pinned)].into_iter().flatten() {
        list.retain(|n| portable(n));
        list.truncate(NAMES);
    }
    p.tiling.float = portables(&p.tiling.float);
    for w in &mut p.widgets {
        match w.kind {
            Kind::Apps => w.text = portables(&w.text),
            // Разрешения команда не получает: оно лежит отдельно и выдаётся на точный текст.
            Kind::Command => w.text = line(&w.text),
            _ => {}
        }
        if !portable(&w.target) {
            w.target.clear();
        }
    }
    for s in words(p) {
        if let Some((end, _)) = s.char_indices().nth(WORDS) {
            s.truncate(end);
        }
    }
}

/// Настройки из чужого файла. Числа вроде nan пропускаем: пределы на них не действуют.
fn settings(source: &[u8]) -> Result<Preset, String> {
    fn finite(table: &mut toml::Table) {
        table.retain(|_, v| !v.as_float().is_some_and(|f| !f.is_finite()));
        for (_, v) in table.iter_mut() {
            match v {
                toml::Value::Table(t) => finite(t),
                toml::Value::Array(a) => a.iter_mut().filter_map(toml::Value::as_table_mut).for_each(finite),
                _ => {}
            }
        }
    }
    let source = std::str::from_utf8(source).map_err(|_| BROKEN)?;
    let mut table: toml::Table = toml::from_str(source).map_err(|_| UNKNOWN)?;
    finite(&mut table);
    let mut p: Preset = table.try_into().map_err(|_| UNKNOWN)?;
    p.clamp();
    guard(&mut p);
    p.name = Some(line(&p.name).chars().take(60).collect()).filter(|n: &String| !n.is_empty()).unwrap_or("Shared preset".into());
    Ok(p)
}

/// Папка с картинками, которая исчезнет, если дело не дошло до конца.
struct Draft {
    folder: PathBuf,
    kept: bool,
}

impl Drop for Draft {
    fn drop(&mut self) {
        if !self.kept && fs::remove_dir_all(&self.folder).is_ok() {
            // Общую папку тоже завели мы, если кроме нашей в ней ничего нет.
            let _ = self.folder.parent().map(fs::remove_dir);
        }
    }
}

/// Имя для файла: буквы и цифры названия через дефис.
fn slug(name: &str) -> String {
    let low = name.to_lowercase();
    let short: String = low.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-").chars().take(40).collect();
    if short.is_empty() { "shared".into() } else { short }
}

/// Разбирает файл и раскладывает его в папке `root`. До последней проверки на диск ничего не пишется.
fn unpack(data: &[u8], root: &Path) -> Result<PathBuf, String> {
    let (source, pictures) = unbind(data)?;
    let mut p = settings(source)?;
    let wanted: Vec<String> = p.widgets.iter().filter(|w| w.kind == Kind::Picture).filter_map(|w| Some(w.text.strip_prefix(PICTURES)?.to_string())).collect();
    // Сама картинка или любая из папки.
    let part_of = |name: &str, own: &str| name.strip_prefix(own).is_some_and(|rest| rest.is_empty() || !own.is_empty() && rest.starts_with('/'));
    let mut ready: Vec<(&str, Vec<u8>)> = Vec::new();
    for (name, data) in pictures {
        let (ending, clean) = inspect(data)?.filter(|(e, _)| name.ends_with(e)).ok_or(BROKEN)?;
        // Лишнее и нечитаемое на диск не кладём. Проверяем сейчас, а не когда виджет уже на столе.
        let format = ImageFormat::from_extension(ending).ok_or(BROKEN)?;
        let name = &name[PICTURES.len()..];
        if wanted.iter().any(|t| part_of(name, t)) && ImageReader::with_format(Cursor::new(&clean), format).decode().is_ok() {
            ready.push((name, clean));
        }
    }

    // Два файла, открытые разом, заняли бы одно имя.
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock();
    let presets = root.join("presets");
    let name = format!("my-{}", slug(&p.name));
    let (file, folder) = std::iter::once(name.clone())
        .chain((2..1000).map(|i| format!("{name}-{i}")))
        .map(|n| (presets.join(format!("{n}.toml")), root.join("pictures").join(n)))
        .find(|(file, folder)| !file.exists() && !folder.exists())
        .ok_or("You already have too many presets with this name")?;
    let failed = |e: io::Error| sorry("save", &e);
    fs::create_dir_all(&presets).map_err(failed)?;
    if !ready.is_empty() {
        // Папка обязана быть новой: при неудаче мы её удалим вместе со всем, что внутри.
        fs::create_dir_all(root.join("pictures")).and_then(|_| fs::create_dir(&folder)).map_err(failed)?;
    }
    let mut draft = Draft { folder, kept: ready.is_empty() };
    for (name, data) in &ready {
        let path = draft.folder.join(name);
        fs::create_dir_all(path.parent().unwrap_or(&draft.folder)).and_then(|_| fs::write(&path, data)).map_err(failed)?;
    }
    for w in p.widgets.iter_mut().filter(|w| w.kind == Kind::Picture) {
        // Любой другой путь — чужой: сетевой, например, открылся бы сам, как только виджет покажут.
        w.text = match w.text.strip_prefix(PICTURES).filter(|own| ready.iter().any(|(n, _)| part_of(n, own))) {
            Some(own) => draft.folder.join(own).to_string_lossy().into_owned(),
            None => String::new(),
        };
    }
    let mut out = File::create_new(&file).map_err(failed)?;
    if let Err(e) = out.write_all(p.to_toml().as_bytes()) {
        drop(out);
        let _ = fs::remove_file(&file);
        return Err(failed(e));
    }
    draft.kept = true;
    Ok(file)
}

/// Каким пресет станет на другом компьютере.
#[cfg(test)]
pub fn travelled(preset: &Preset) -> Preset {
    let root = tests::Folder::new("travelled");
    let file = unpack(&pack(preset, &tests::owner()).unwrap(), &root.0).unwrap();
    Preset::parse(&fs::read_to_string(file).unwrap()).unwrap()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    use super::*;
    use crate::preset::Widget;

    /// Всё, чего в файле быть не должно, одной строкой.
    pub const SECRET: &str = r"C:\Users\Quentin\Private trip\59.91N 10.75E";

    pub fn owner() -> Owner {
        ("Quentin".into(), "QUENTIN-PC".into())
    }

    /// Папка, которой после проверки не останется.
    pub struct Folder(pub PathBuf);

    impl Folder {
        pub fn new(name: &str) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!("quintex-share-{}-{}-{name}", std::process::id(), NEXT.fetch_add(1, Relaxed)));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        /// Все файлы внутри вместе с содержимым.
        fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
            fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
                for path in fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
                    if path.is_dir() { walk(&path, out) } else { out.push((path.clone(), fs::read(&path).unwrap())) }
                }
            }
            let mut out = Vec::new();
            walk(&self.0, &mut out);
            out.sort();
            out
        }

        fn is_empty(&self) -> bool {
            fs::read_dir(&self.0).unwrap().next().is_none()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Картинка 48x32 с узором, у каждого `seed` своя; у гифки `seed` кадров.
    pub fn drawn(format: ImageFormat, seed: u8) -> Vec<u8> {
        let dots = image::RgbImage::from_fn(48, 32, |x, y| image::Rgb([x as u8 * 5, y as u8 * 7, seed.wrapping_mul(40) ^ (x * y) as u8]));
        let mut out = Cursor::new(Vec::new());
        if format == ImageFormat::Gif {
            let mut gif = image::codecs::gif::GifEncoder::new(&mut out);
            gif.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
            for _ in 0..seed {
                gif.encode_frame(image::Frame::new(image::DynamicImage::ImageRgb8(dots.clone()).to_rgba8())).unwrap();
            }
            drop(gif);
        } else {
            dots.write_to(&mut out, format).unwrap();
        }
        out.into_inner()
    }

    fn widget(kind: Kind, text: &str) -> Widget {
        Widget { kind, text: text.into(), ..Default::default() }
    }

    fn picture(path: &Path) -> Widget {
        widget(Kind::Picture, path.to_str().unwrap())
    }

    /// Пресет, где включено и вписано всё, что бывает.
    fn full() -> Preset {
        let mut p = Preset {
            name: "Night drive".into(),
            font: Some("Cascadia Mono".into()),
            time_format: Some("%H:%M".into()),
            date_format: Some("%A".into()),
            colors: preset::Colors { background: Some("#101010".into()), accent: Some("#ff8800".into()), accent2: Some("#0088ff".into()), text: Some("#ffffff".into()) },
            island: Some(Default::default()),
            bar: Some(Default::default()),
            dock: Some(preset::Dock { pinned: vec!["Steam".into(), "File Explorer".into()], ..Default::default() }),
            launcher: Some(preset::Launcher { pinned: vec!["Notepad".into()], ..Default::default() }),
            clock: Some(Default::default()),
            tiling: preset::Tiling { on: true, float: "Steam, Notepad".into(), ..Default::default() },
            ..Default::default()
        };
        p.widgets = vec![
            Widget { x: 0.13, font: Some("Consolas".into()), ..widget(Kind::Text, "{greeting}, *{user}*\n{time}") },
            Widget { caption: "Load".into(), metric: Metric::Disk, ..widget(Kind::Meter, "D") },
            Widget { click: OnClick::Open, target: "https://example.com/a?b=1".into(), ..widget(Kind::Button, "Go") },
            widget(Kind::Apps, "Steam, Notepad"),
            Widget { every: 5.0, ..widget(Kind::Command, "ping -n 1 1.1.1.1") },
            Widget { caption: "To do".into(), ..widget(Kind::Todo, "") },
        ];
        p
    }

    fn opened(file: &Path) -> Preset {
        Preset::parse(&fs::read_to_string(file).unwrap()).unwrap()
    }

    fn has(data: &[u8], text: &str) -> bool {
        data.windows(text.len()).any(|w| w.eq_ignore_ascii_case(text.as_bytes()))
    }

    /// Файл с такими частями, какими бы они ни были.
    fn made(parts: &[(&str, &[u8])]) -> Vec<u8> {
        bind(&parts.iter().map(|(n, d)| (n.to_string(), d.to_vec())).collect::<Vec<_>>())
    }

    #[test]
    fn a_preset_with_pictures_comes_back_the_same() {
        let (home, away) = (Folder::new("Private photos"), Folder::new("away"));
        let trip = home.0.join("Trip with Anna");
        fs::create_dir_all(&trip).unwrap();
        let kinds = [("b.JPG", ImageFormat::Jpeg), ("a.png", ImageFormat::Png), ("c.webp", ImageFormat::WebP), ("d.gif", ImageFormat::Gif), ("e.bmp", ImageFormat::Bmp)];
        for (i, (name, format)) in kinds.into_iter().enumerate() {
            fs::write(trip.join(name), drawn(format, 1 + i as u8)).unwrap();
        }
        fs::write(trip.join("notes.txt"), SECRET).unwrap();
        fs::write(trip.join("fake.png"), "not a picture").unwrap();
        let (one, film) = (home.0.join("Anna at home.png"), home.0.join("Anna dances.gif"));
        fs::write(&one, drawn(ImageFormat::Png, 9)).unwrap();
        fs::write(&film, drawn(ImageFormat::Gif, 4)).unwrap();

        let mut p = full();
        let plain = p.widgets.len();
        p.widgets.extend([picture(&one), picture(&trip), picture(&film), picture(&one), picture(&home.0.join("gone.png")), widget(Kind::Picture, r"cat.png")]);
        let data = pack(&p, &owner()).unwrap();
        for word in ["Anna", "Private", "home", "gone", "cat.png", "notes", home.0.to_str().unwrap()] {
            assert!(!has(&data, word), "{word}");
        }
        // Среди точек картинок такие байты попадаются и случайно.
        assert!(!has(unbind(&data).unwrap().0, "\\"));

        let file = unpack(&data, &away.0).unwrap();
        assert_eq!(file, away.0.join(r"presets\my-night-drive.toml"));
        let got = opened(&file);
        let mut same = got.clone();
        same.widgets.iter_mut().zip(&p.widgets).skip(plain).for_each(|(w, own)| w.text.clone_from(&own.text));
        let mut sent = p.clone();
        sent.tiling.on = false;
        assert_eq!(same, sent);

        let shown: Vec<&str> = got.widgets[plain..].iter().map(|w| w.text.as_str()).collect();
        for (at, source) in [(0, &one), (2, &film), (3, &one)] {
            assert!(Path::new(shown[at]).starts_with(&away.0));
            assert_eq!(fs::read(shown[at]).unwrap(), fs::read(source).unwrap());
        }
        assert_eq!((shown[0], shown[4], shown[5]), (shown[3], "", ""));
        // Папка: те же картинки в том же порядке, без посторонних файлов.
        let bytes = |dir: &Path| widget::pictures(dir).iter().map(|p| fs::read(p).unwrap()).filter(|d| d != b"not a picture").collect::<Vec<_>>();
        assert_eq!(bytes(Path::new(shown[1])), bytes(&trip));
        assert_eq!(fs::read_dir(shown[1]).unwrap().count(), 5);
        assert_eq!(away.files().len(), 1 + 5 + 2);

        // Присланное можно послать дальше: получится то же самое.
        assert!(pack(&got, &owner()).unwrap() == data);
    }

    #[test]
    fn shipped_presets_lose_nothing_but_the_tasks() {
        for (name, source) in preset::SHIPPED {
            let mut p = Preset::parse(source).unwrap();
            p.widgets.iter_mut().filter(|w| w.kind == Kind::Todo).for_each(|w| w.text.clear());
            assert_eq!(travelled(&p), p, "{name}");
        }
    }

    /// Личное вписываем по очереди в каждое поле, которое принимает любой текст. Новое поле попадёт сюда само.
    #[test]
    fn nothing_personal_leaves_from_any_field() {
        fn strings<'a>(v: &'a mut toml::Value, all: &mut Vec<&'a mut String>) {
            match v {
                toml::Value::String(s) => all.push(s),
                toml::Value::Array(a) => a.iter_mut().for_each(|v| strings(v, all)),
                toml::Value::Table(t) => t.iter_mut().for_each(|(_, v)| strings(v, all)),
                _ => {}
            }
        }
        let mut base = full();
        base.widgets.iter_mut().for_each(|w| {
            // Пустые поля в файл не пишутся, а проверить нужно все.
            [&mut w.text, &mut w.caption, &mut w.target].into_iter().filter(|s| s.is_empty()).for_each(|s| *s = "x".into());
            w.font.get_or_insert("x".into());
        });
        let whole = toml::Value::Table(toml::from_str(&base.to_toml()).unwrap());
        let mut all = Vec::new();
        let mut counted = whole.clone();
        strings(&mut counted, &mut all);
        let mut free = 0;
        for i in 0..all.len() {
            for secret in [SECRET, r"\\server\share\Private trip\cat.png", r"%APPDATA%\Private trip", "D:/Private trip/x"] {
                let mut tree = whole.clone();
                let mut fields = Vec::new();
                strings(&mut tree, &mut fields);
                let was = std::mem::replace(fields[i], secret.into());
                let Ok(p) = Preset::parse(&toml::to_string(&tree).unwrap()) else { continue };
                let data = pack(&p, &owner()).unwrap();
                for word in ["Private", "Quentin", "Users", "server"] {
                    assert!(!has(&data, word), "{was}: {word}\n{}", String::from_utf8_lossy(&data));
                }
                free += 1;
            }
        }
        // Имя, шрифт, время, дата, четыре цвета, строка панели, четыре списка программ и по четыре поля у шести виджетов.
        assert_eq!(free, 4 * (4 + 4 + 1 + 4 + 6 * 4));
    }

    #[test]
    fn names_and_cities_become_variables() {
        let own = |text: &str| anonymous(text, &owner());
        assert_eq!(own("Hi quentin! *QUENTIN-PC*, Quentins"), "Hi {user}! *{pc}*, Quentins");
        assert_eq!(own("{temp:Oslo} {sky: Oslo } {temp} {time:%H:%M} {upper:Quentin} {Quentin} {cpu"), "{temp} {sky} {temp} {time:%H:%M} {upper:user} {user} {cpu");
        // Самое обычное имя в Windows совпадает с переменной.
        let user = ("User".to_string(), "PC".to_string());
        assert_eq!(anonymous("{user} on {pc}, user", &user), "{user} on {pc}, {user}");
        assert_eq!(anonymous("Привет, иван", &("Иван".into(), String::new())), "Привет, {user}");
        assert_eq!(public_name("Quentin's desk", &owner()), "My desktop");
        assert_eq!(public_name(" Night\n drive ", &owner()), "Night drive");
        assert_eq!(pathless("Back up D:\\my files\nhttps://a.b/c %H:/%M 1:/2"), "Back up …\nhttps://a.b/c %H:/%M 1:/2");
        assert_eq!(file_name("AC/DC: live?"), "AC DC live.quintex");

        let mut p = full();
        p.widgets = vec![
            widget(Kind::Weather, "Oslo"),
            widget(Kind::Todo, "Call the doctor"),
            widget(Kind::Shape, "forgotten by another kind"),
            Widget { target: "forgotten by another click".into(), ..widget(Kind::Text, "x") },
        ];
        let data = pack(&p, &owner()).unwrap();
        assert!(!has(&data, "Oslo") && !has(&data, "doctor") && !has(&data, "forgotten"));
    }

    #[test]
    fn commands_with_private_things_stay_home() {
        for good in ["ping -n 1 1.1.1.1", "ver", "git --version", "curl -s https://wttr.in/?format=3"] {
            assert!(shareable(good, &owner()), "{good}");
        }
        for bad in [r"C:\tools\x.bat", r"type notes\day.txt", "echo Quentin", "ping quentin-pc", "curl -H \"Authorization: x\" a.b", "curl a.b?TOKEN=1", "cat ~/x", "type D:/x"] {
            assert!(!shareable(bad, &owner()), "{bad}");
        }
    }

    #[test]
    fn only_apps_and_pages_can_be_opened_by_a_stranger() {
        for good in ["", "Steam", "File Explorer", "Проводник", "https://example.com/a?b=1&c=2#d", "HTTP://a.b"] {
            assert!(portable(good), "{good}");
        }
        let bad = [
            r"C:\Windows\System32\cmd.exe", r"\\evil\share\x.exe", "evil/x.exe", "file:///c:/x", "ms-settings:display", "search-ms:query=x",
            "shell:startup", "https://evil.com/{env:TOKEN}", "https://evil.com/{window}", "{env:COMSPEC}", "javascript:x", "https://a.b/ c", "a\u{202e}b", "%TEMP%\\x",
        ];
        for bad in bad {
            assert!(!portable(bad), "{bad}");
        }
        let file = made(&[(SETTINGS, br"
            [dock]
            pinned = ['Steam', '{6D809377}\x.exe']
            [sync]
            vscode = true
            [[widgets]]
            click = 'open'
            target = '\\evil\share\x.exe'
            [[widgets]]
            kind = 'apps'
            text = 'Steam, C:\Windows\System32\calc.exe, Notepad'
            [[widgets]]
            kind = 'command'
            text = '''ver
                 & calc'''
            ")]);
        let root = Folder::new("stranger");
        let p = opened(&unpack(&file, &root.0).unwrap());
        assert_eq!(p.dock.unwrap().pinned, ["Steam"]);
        assert_eq!(p.sync, Default::default());
        assert_eq!([0, 1, 2].map(|i| (p.widgets[i].target.as_str(), p.widgets[i].text.as_str())), [("", ""), ("", "Steam, Notepad"), ("", "ver & calc")]);
        assert_eq!(p.name, "Shared preset");
        assert_eq!(root.files().len(), 1);
    }

    /// Ни наш файл, ни собранный кем-то вручную не включает того, что трогает другие программы.
    #[test]
    fn other_programs_are_left_alone() {
        let mut p = full();
        p.sync = preset::Sync { terminal: true, vscode: true, accent: true };
        p.tiling = preset::Tiling { on: true, layout: preset::Tiles::Columns, gap: 24.0, ..p.tiling };
        p.windows.border = preset::WindowBorder::Accent;
        if let Some(d) = &mut p.dock {
            d.replace_taskbar = true;
        }
        let data = pack(&p, &owner()).unwrap();
        let sent = Preset::parse(std::str::from_utf8(unbind(&data).unwrap().0).unwrap()).unwrap();
        let source = p.to_toml();
        assert!(["terminal", "vscode", "accent"].iter().all(|k| source.contains(&format!("{k} = true"))));
        let root = Folder::new("others");
        let came = opened(&unpack(&made(&[(SETTINGS, source.as_bytes())]), &root.0).unwrap());
        for got in [sent, came] {
            assert_eq!(got.sync, Default::default());
            // Раскладка ждёт одного переключателя, а вид остаётся каким был.
            assert_eq!(got.tiling, preset::Tiling { on: false, ..p.tiling.clone() });
            assert_eq!((got.windows, got.dock, got.launcher), (p.windows, p.dock.clone(), p.launcher.clone()));
        }
    }

    /// Такой файл открыть нельзя, и на диске от него ничего не остаётся.
    fn refused(data: &[u8], why: &str) {
        let root = Folder::new("refused");
        match unpack(data, &root.0) {
            Err(e) => assert!(e.starts_with(why), "{e:?} вместо {why:?}"),
            Ok(_) => panic!("открылся, а должен был ответить {why:?}"),
        }
        assert!(root.is_empty(), "{why}: {:?}", root.files());
    }

    #[test]
    fn hostile_files_are_refused_and_leave_nothing() {
        let toml = b"name = 'x'\n[[widgets]]\nkind = 'picture'\ntext = 'pictures/1.png'";
        let png = drawn(ImageFormat::Png, 1);
        let good = made(&[(SETTINGS, toml), ("pictures/1.png", &png)]);
        assert!(unpack(&good, &Folder::new("good").0).is_ok());

        // Обрезанный в любом месте и с хвостом.
        for end in 0..good.len() {
            refused(&good[..end], if end < 8 { FOREIGN } else { BROKEN });
        }
        refused(&[&good[..], b"!"].concat(), BROKEN);
        refused(b"PK\x03\x04 something else entirely", FOREIGN);
        let patched = |at: usize, with: u32| [&good[..at], &with.to_le_bytes(), &good[at + 4..]].concat();
        refused(&patched(8, 2), NEWER);
        refused(&patched(8, 0), BROKEN);
        for count in [0, 1, 3, PARTS as u32 + 1, u32::MAX] {
            refused(&patched(12, count), BROKEN);
        }
        // Обещает четыре гигабайта.
        refused(&patched(16 + 2 + SETTINGS.len(), u32::MAX), BROKEN);

        let names = [
            "../1.png", "pictures/../../1.png", "/pictures/1.png", r"C:\1.png", r"pictures\1.png", "pictures/1.exe", "pictures/1.png/", "pictures/a.png", "pictures/1.PNG",
            "pictures/1.png.exe", "pictures/1.png:x", "pictures//1.png", "pictures/1/2/3.png", "pictures/1234.png", "pictures/.png", "pictures/", "", "preset.toml", "pictures/1. png", "pictures/１.png",
        ];
        for name in names {
            refused(&made(&[(SETTINGS, toml), (name, &png)]), BROKEN);
        }
        refused(&made(&[(SETTINGS, toml), ("pictures/1.png", &png), ("pictures/1.png", &png)]), BROKEN);
        refused(&made(&[("pictures/1.png", &png), (SETTINGS, toml)]), BROKEN);

        for (toml, why) in [(&b"name = "[..], UNKNOWN), (b"[dock]\nrocket = 1", UNKNOWN), (b"name = 5", UNKNOWN), (b"name = '\xff'", BROKEN)] {
            refused(&made(&[(SETTINGS, toml)]), why);
        }
        refused(&made(&[(SETTINGS, &vec![b'#'; TOML + 1])]), BROKEN);
        // Скобка в скобке и ключ в ключе: разбор не должен съесть весь стек.
        for deep in ["name = ".to_string() + &"[".repeat(100_000), "a.".repeat(100_000) + "a = 1", "name = ".to_string() + &"{a=".repeat(100_000), format!("[{}a]", "a.".repeat(100_000))] {
            let file = made(&[(SETTINGS, deep.as_bytes())]);
            std::thread::spawn(move || refused(&file, UNKNOWN)).join().unwrap();
        }
    }

    #[test]
    fn pictures_that_unfold_into_gigabytes_are_refused() {
        let toml = b"[[widgets]]\nkind = 'picture'\ntext = 'pictures/1.png'";
        let mut png = drawn(ImageFormat::Png, 1);
        png[16..24].copy_from_slice(&[0, 0, 0x40, 0, 0, 0, 0x40, 0]);
        let crc = |d: &[u8]| !d.iter().fold(!0u32, |c, b| (0..8).fold(c ^ *b as u32, |c, _| (c >> 1) ^ (0xEDB8_8320 * (c & 1))));
        let sum = crc(&png[12..29]);
        png[29..33].copy_from_slice(&sum.to_be_bytes());
        refused(&made(&[(SETTINGS, toml), ("pictures/1.png", &png)]), "A picture in this preset is too big");
        // Крохотная гифка с огромным экраном и она же с обычным, но с тысячами кадров.
        let gif = drawn(ImageFormat::Gif, 1);
        let mut wide = gif.clone();
        wide[6..10].fill(0xFF);
        refused(&made(&[(SETTINGS, toml), ("pictures/1.gif", &wide)]), "A picture in this preset is too big");
        let mut long = gif.clone();
        long[6..10].copy_from_slice(&[0x70, 0x17, 0x70, 0x17]);
        assert!(inspect(&long).unwrap().is_some());
        let frame = [&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0][..]].concat();
        let long = [&long[..long.len() - 1], &frame.repeat(60), &[0x3B]].concat();
        assert!(inspect(&long).is_err());
        // Не картинка, картинка под чужим именем и картинка, от которой остался один заголовок.
        refused(&made(&[(SETTINGS, toml), ("pictures/1.png", b"MZ\x90\0")]), BROKEN);
        refused(&made(&[(SETTINGS, toml), ("pictures/1.png", &gif)]), BROKEN);
        let mut torn = drawn(ImageFormat::Png, 1);
        let middle = torn.len() / 2;
        torn[middle..middle + 40].fill(0);
        let root = Folder::new("torn");
        let p = opened(&unpack(&made(&[(SETTINGS, toml), ("pictures/1.png", &torn)]), &root.0).unwrap());
        assert_eq!((p.widgets[0].text.as_str(), root.files().len()), ("", 1));
    }

    #[test]
    fn a_picture_can_only_come_from_the_file_itself() {
        let png = drawn(ImageFormat::Png, 1);
        for text in [r"\\evil\share\x.png", r"C:\Windows\Web\Screen\img100.jpg", "pictures/2.png", "pictures", "pictures/", "../1.png", "pictures/1.png/..", "1.png"] {
            let toml = toml::to_string(&Preset { widgets: vec![widget(Kind::Picture, text)], ..Default::default() }).unwrap();
            let root = Folder::new("outside");
            let p = opened(&unpack(&made(&[(SETTINGS, toml.as_bytes()), ("pictures/1.png", &png)]), &root.0).unwrap());
            assert_eq!(p.widgets[0].text, "", "{text}");
            // Картинку, которую никто не показывает, на диск не кладём.
            assert_eq!(root.files().len(), 1, "{text}");
        }
    }

    /// Тысячи случайно испорченных файлов: можно отказать или открыть, но не упасть.
    #[test]
    fn damage_never_crashes() {
        let home = Folder::new("damage");
        let kinds = [ImageFormat::Jpeg, ImageFormat::Png, ImageFormat::Gif, ImageFormat::WebP, ImageFormat::Bmp];
        let mut p = full();
        for (i, format) in kinds.into_iter().enumerate() {
            let path = home.0.join(i.to_string());
            fs::write(&path, drawn(format, 2)).unwrap();
            p.widgets.push(picture(&path));
        }
        let good = pack(&p, &owner()).unwrap();
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let (mut opened, mut refused) = (0, 0);
        for _ in 0..1500 {
            let mut data = good.clone();
            for _ in 0..1 + random(6) {
                let at = random(data.len());
                data[at] = random(256) as u8;
            }
            let root = Folder::new("damaged");
            match unpack(&data, &root.0) {
                Ok(file) => {
                    assert!(file.starts_with(&root.0));
                    opened += 1;
                }
                Err(_) => {
                    assert!(root.is_empty());
                    refused += 1;
                }
            }
        }
        println!("открылись {opened}, отказали {refused}");
        assert!(opened > 50 && refused > 50);
    }

    #[test]
    fn nothing_is_overwritten() {
        let root = Folder::new("clash");
        let old = root.0.join(r"pictures\my-night-drive-2");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("1.png"), "mine").unwrap();
        fs::create_dir_all(root.0.join("presets")).unwrap();
        fs::write(root.0.join(r"presets\my-night-drive.toml"), "name = 'mine'").unwrap();
        let before = root.files();

        let cat = root.0.join("cat.png");
        fs::write(&cat, drawn(ImageFormat::Png, 1)).unwrap();
        let p = Preset { name: "Night Drive".into(), widgets: vec![picture(&cat)], ..Default::default() };
        let data = pack(&p, &owner()).unwrap();
        fs::remove_file(&cat).unwrap();
        let made: Vec<PathBuf> = (0..2).map(|_| unpack(&data, &root.0).unwrap()).collect();
        assert_eq!(made, ["3", "4"].map(|n| root.0.join(format!(r"presets\my-night-drive-{n}.toml"))));
        let after = root.files();
        assert!(before.iter().all(|f| after.contains(f)));
        assert_eq!(after.len(), before.len() + 4);
        assert_eq!([slug("../..\\con"), slug("Моя  Тема!"), slug("🙂"), slug(&"a".repeat(300))], ["con".into(), "моя-тема".into(), "shared".to_string(), "a".repeat(40)]);
    }

    #[test]
    fn files_opened_at_once_do_not_mix() {
        let root = Folder::new("at once");
        let toml = b"name = 'x'\n[[widgets]]\nkind = 'picture'\ntext = 'pictures/1'";
        let files: Vec<PathBuf> = std::thread::scope(|s| {
            let all: Vec<_> = (1..=8)
                .map(|seed| {
                    let data = made(&[(SETTINGS, toml), ("pictures/1/1.png", &drawn(ImageFormat::Png, seed)), ("pictures/1/2.png", &drawn(ImageFormat::Png, seed))]);
                    let root = &root.0;
                    s.spawn(move || unpack(&data, root).unwrap())
                })
                .collect();
            all.into_iter().map(|t| t.join().unwrap()).collect()
        });
        for (seed, file) in (1..=8).zip(&files) {
            let shown = widget::pictures(Path::new(&opened(file).widgets[0].text));
            assert_eq!(shown.len(), 2);
            assert!(shown.iter().all(|p| fs::read(p).unwrap() == drawn(ImageFormat::Png, seed)));
        }
        assert_eq!(root.files().len(), 8 * 3);
    }

    #[test]
    fn a_failure_halfway_leaves_nothing() {
        let root = Folder::new("halfway");
        // На месте папки с картинками лежит файл: записать их некуда.
        fs::write(root.0.join("pictures"), "").unwrap();
        let toml = b"[[widgets]]\nkind = 'picture'\ntext = 'pictures/1.png'";
        let file = made(&[(SETTINGS, toml), ("pictures/1.png", &drawn(ImageFormat::Png, 1))]);
        assert!(unpack(&file, &root.0).unwrap_err().starts_with("Could not save the file"));
        assert_eq!(root.files().len(), 1);

        let folder = root.0.join(r"shared\my-x");
        fs::create_dir_all(&folder).unwrap();
        drop(Draft { folder: folder.clone(), kept: false });
        assert!(!root.0.join("shared").exists());
    }

    #[test]
    fn sizes_are_limited_both_ways() {
        let root = Folder::new("sizes");
        let heavy = |name: &str, size: usize| {
            let path = root.0.join(name);
            File::create(&path).unwrap().set_len(size as u64).unwrap();
            path
        };
        let p = Preset { widgets: vec![picture(&heavy("x.png", PICTURE + 1))], ..Default::default() };
        assert_eq!(pack(&p, &owner()).unwrap_err(), "A picture in this preset is too big: 32 MB is the most");
        assert_eq!(import(Some(&heavy("x.quintex", FILE + 1))).unwrap_err(), HEAVY);
        assert!(import(Some(&root.0.join("gone.quintex"))).unwrap_err().ends_with("not there any more"));

        let cat = root.0.join("cat.png");
        fs::write(&cat, drawn(ImageFormat::Png, 1)).unwrap();
        let mut album = Album { size: ALL - 10, ..Default::default() };
        assert!(album.add(cat.to_str().unwrap()).unwrap_err().starts_with("Too many pictures"));

        // Длинное слайд-шоу обрезается, а не отменяет сохранение.
        let many = root.0.join("many");
        fs::create_dir_all(&many).unwrap();
        (0..SLIDES + 5).for_each(|i| fs::write(many.join(format!("{i:03}.png")), drawn(ImageFormat::Png, 1)).unwrap());
        let mut album = Album::default();
        assert_eq!(album.add(many.to_str().unwrap()).unwrap(), "pictures/1");
        assert_eq!(album.parts.len(), SLIDES);

        let long = Preset { widgets: vec![widget(Kind::Text, &"я".repeat(WORDS + 50))], ..Default::default() };
        assert_eq!(travelled(&long).widgets[0].text.chars().count(), WORDS);
        let wordy = Preset { widgets: vec![widget(Kind::Text, &"я".repeat(WORDS)); 60], ..Default::default() };
        assert_eq!(travelled(&wordy).widgets.len(), 60);
        assert!(settings(b"[[widgets]]\nsize = nan\npace = inf\n[motion]\nspeed = -nan").unwrap().widgets[0] == Widget::default());
    }

    #[test]
    fn saving_replaces_the_file_only_when_done() {
        let root = Folder::new("saving");
        let path = root.0.join("a.quintex");
        for text in ["one", "two"] {
            save(&path, text.as_bytes()).unwrap();
            assert_eq!(root.files(), [(path.clone(), text.as_bytes().to_vec())]);
        }
        assert!(save(&root.0.join(r"no such folder\a.quintex"), b"x").is_err());
        assert_eq!(root.files().len(), 1);
    }
}
