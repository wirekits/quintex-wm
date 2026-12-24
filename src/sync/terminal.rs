//! Windows Terminal. Схема приходит дополнением (fragment): отдельный файл, который Terminal сам
//! подмешивает к настройкам. Оно слабее того, что человек выбрал в settings.json, поэтому там, где
//! схема уже выбрана, меняем одно это значение и помним прежнее.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::json;
use windows::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES;

use super::json::{self, Kind};
use super::scheme::Scheme;
use super::{folder, forget, look, recall, remember, swap};
use crate::palette::Palette;

/// Имя схемы, как оно стоит в настройках.
const OURS: &str = "\"Quintex\"";
/// Обычная схема Terminal.
const USUAL: &str = "\"Campbell\"";
/// Windows PowerShell, командная строка, PowerShell 7, Azure: есть и там, где settings.json ещё не создан.
const BUILT_IN: [&str; 4] = [
    "{61c54bbd-c2c6-5271-96e7-009a87ff44bf}",
    "{0caa0dad-35be-5f56-a8ff-afceeeaa6101}",
    "{574e775e-4f2a-5b96-ac1e-a2962a402336}",
    "{b453ae62-4e3d-5e58-b989-0a998ec441b8}",
];

/// Файл настроек → место в нём → значение `colorScheme` до нас, слово в слово.
type Kept = BTreeMap<PathBuf, BTreeMap<String, String>>;

/// Обычный, Preview, Canary и установленный без магазина.
fn settings(local: &Path) -> Vec<PathBuf> {
    ["WindowsTerminal", "WindowsTerminalPreview", "WindowsTerminalCanary"]
        .map(|n| local.join(format!(r"Packages\Microsoft.{n}_8wekyb3d8bbwe\LocalState\settings.json")))
        .into_iter()
        .chain([local.join(r"Microsoft\Windows Terminal\settings.json")])
        .filter(|p| p.is_file())
        .collect()
}

fn fragment(local: &Path) -> PathBuf {
    local.join(r"Microsoft\Windows Terminal\Fragments\Quintex\quintex.json")
}

fn record(store: &Path) -> PathBuf {
    store.join("terminal.json")
}

#[derive(Default)]
struct Found {
    guids: Vec<String>,
    /// Где схема выбрана явно: место и само значение в тексте.
    chosen: Vec<(String, Range<usize>)>,
}

/// None — в файле ошибка.
fn find(text: &str) -> Option<Found> {
    let mut found = Found::default();
    if text.trim_start_matches('\u{feff}').trim().is_empty() {
        return Some(found);
    }
    let root = json::parse(text)?;
    let Some(profiles) = root.get("profiles") else { return Some(found) };
    let mut choice = |place: String, node: &json::Node| found.chosen.extend(node.get("colorScheme").map(|v| (place, v.span.clone())));
    // В старых настройках `profiles` — сразу список.
    let list = match profiles.kind {
        Kind::Array(_) => Some(profiles),
        _ => profiles.get("list"),
    };
    if let Some(defaults) = profiles.get("defaults") {
        choice("defaults".into(), defaults);
    }
    for profile in list.map_or(&[][..], json::Node::items) {
        let guid = profile.get("guid").and_then(json::Node::text).map(str::to_lowercase);
        let name = || profile.get("name").and_then(json::Node::text).map(|n| format!("name:{n}"));
        if let Some(place) = guid.clone().or_else(name) {
            choice(place, profile);
        }
        found.guids.extend(guid);
    }
    Some(found)
}

/// Тот же текст с другими значениями на указанных местах.
fn replace(text: &str, mut edits: Vec<(Range<usize>, &str)>) -> String {
    edits.sort_by_key(|e| std::cmp::Reverse(e.0.start));
    let mut text = text.to_string();
    for (span, value) in edits {
        text.replace_range(span, value);
    }
    text
}

fn addition(s: &Scheme, guids: &BTreeSet<String>) -> String {
    const NAMES: [&str; 8] = ["black", "red", "green", "yellow", "blue", "purple", "cyan", "white"];
    let mut scheme = json!({
        "name": OURS.trim_matches('"'),
        "background": s.background.hex(),
        "foreground": s.foreground.hex(),
        "cursorColor": s.cursor.hex(),
        "selectionBackground": s.selection.hex(),
    });
    for (i, name) in NAMES.into_iter().enumerate() {
        let (first, rest) = name.split_at(1);
        scheme[name] = s.normal[i].hex().into();
        scheme[format!("bright{}{rest}", first.to_uppercase())] = s.bright[i].hex().into();
    }
    let profiles: Vec<_> = guids.iter().map(|g| json!({ "updates": g, "colorScheme": scheme["name"] })).collect();
    format!("{:#}\n", json!({ "profiles": profiles, "schemes": [scheme] }))
}

/// Terminal следит только за временем правки settings.json; дополнения он перечитывает заодно с ним.
/// Содержимое файла не меняется.
fn nudge(settings: &[PathBuf]) {
    for path in settings {
        if let Ok(file) = std::fs::OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES.0).open(path) {
            let _ = file.set_modified(SystemTime::now());
        }
    }
}

fn broken(path: &Path) -> String {
    format!("{}: cannot be read as JSON, left alone", path.display())
}

pub fn apply(palette: &Palette, local: &Path, store: &Path) -> Result<(), String> {
    let settings = settings(local);
    let mut kept: Kept = recall(&record(store))?.unwrap_or_default();
    let mut guids: BTreeSet<String> = BUILT_IN.map(String::from).into();
    let (mut edits, mut errors) = (Vec::new(), Vec::new());
    for path in &settings {
        let text = match look(path) {
            Ok(text) => text.unwrap_or_default(),
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let Some(found) = find(&text) else {
            errors.push(broken(path));
            continue;
        };
        guids.extend(found.guids);
        // Своё значение за чужое не принимаем.
        let theirs: Vec<_> = found.chosen.into_iter().filter(|(_, span)| text[span.clone()] != *OURS).collect();
        for (place, span) in &theirs {
            kept.entry(path.clone()).or_default().insert(place.clone(), text[span.clone()].to_string());
        }
        if !theirs.is_empty() {
            let after = replace(&text, theirs.into_iter().map(|(_, span)| (span, OURS)).collect());
            edits.push((path, text, after));
        }
    }
    // Порядок важен для сбоя на полпути: сначала прежние значения, потом схема, потом ссылки на неё.
    remember(&record(store), &kept)?;
    let (target, fresh) = (fragment(local), addition(&Scheme::of(*palette), &guids));
    let before = look(&target).unwrap_or_default();
    let changed = before.as_ref() != Some(&fresh);
    if changed {
        target.parent().map_or(Ok(()), folder)?;
        swap(&target, before.as_deref(), &fresh)?;
    }
    let edited = !edits.is_empty();
    errors.extend(edits.into_iter().filter_map(|(path, before, after)| swap(path, Some(&before), &after).err()));
    if changed || edited {
        nudge(&settings);
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}

pub fn restore(local: &Path, store: &Path) -> Result<(), String> {
    let (record, target) = (record(store), fragment(local));
    if !record.exists() && !target.exists() {
        return Ok(());
    }
    let kept: Kept = recall(&record)?.unwrap_or_default();
    let settings = settings(local);
    let mut errors = Vec::new();
    for path in &settings {
        let undo = || {
            let text = look(path)?.unwrap_or_default();
            let Some(found) = find(&text) else {
                // Ссылки на нашу схему нет — и возвращать нечего.
                return if text.contains(OURS) { Err(broken(path)) } else { Ok(()) };
            };
            let before = |place: &str| kept.get(path).and_then(|k| k.get(place)).map_or(USUAL, String::as_str);
            let edits: Vec<_> = found.chosen.iter().filter(|(_, s)| text[s.clone()] == *OURS).map(|(p, s)| (s.clone(), before(p))).collect();
            if edits.is_empty() { Ok(()) } else { swap(path, Some(&text), &replace(&text, edits)) }
        };
        errors.extend(undo().err());
    }
    if !errors.is_empty() {
        // Схему пока оставляем: на неё ещё ссылаются.
        return Err(errors.join("\n"));
    }
    forget(&target)?;
    // Папки уходят, только если пусты.
    for dir in target.ancestors().skip(1).take(3) {
        let _ = std::fs::remove_dir(dir);
    }
    nudge(&settings);
    forget(&record)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::palette::Rgb;
    use crate::sync::tests::{folder, purple, Files};

    /// Как пишет сам Terminal: никто ничего не выбирал.
    pub const PLAIN: &str = r##"{
    "$help": "https://aka.ms/terminal-documentation",
    "$schema": "https://aka.ms/terminal-profiles-schema",
    "actions": [],
    "defaultProfile": "{61c54bbd-c2c6-5271-96e7-009a87ff44bf}",
    "profiles": 
    {
        "defaults": {},
        "list": 
        [
            { "commandline": "powershell.exe", "guid": "{61C54BBD-c2c6-5271-96e7-009a87ff44bf}", "hidden": false, "name": "Windows PowerShell" },
            { "guid": "{11111111-c2c6-5271-96e7-009a87ff44bf}", "name": "Ubuntu", "source": "Windows.Terminal.Wsl" }
        ]
    },
    "schemes": [],
    "themes": []
}
"##;

    /// Правленный рукой: BOM, CRLF, комментарии, лишние запятые, свои схемы.
    pub const TUNED: &str = "\u{feff}// мои настройки \"colorScheme\": \"Quintex\"\r\n{\r\n  \"profiles\": {\r\n    \"defaults\": { \"font\": { \"face\": \"Cascadia\" }, \"colorScheme\" : /* любимая */ \"One Half Dark\", }, // всем\r\n    \"list\": [\r\n      { \"guid\": \"{61c54bbd-c2c6-5271-96e7-009a87ff44bf}\", \"colorScheme\": { \"dark\": \"Моя\",\r\n          \"light\": \"One Half Light\" } },\r\n      { \"name\": \"Без guid\", \"colorScheme\": \"Моя\" },\r\n      { \"guid\": \"{0caa0dad-35be-5f56-a8ff-afceeeaa6101}\", \"unfocusedAppearance\": { \"colorScheme\": \"Моя\" } },\r\n    ],\r\n  },\r\n  \"schemes\": [ { \"name\": \"Моя\", \"background\": \"#000000\", }, ],\r\n}";

    /// Кладёт настройки туда, где их ищут обычный и установленный без магазина Terminal.
    pub fn plant(local: &Path, packaged: &str, plain: &str) -> [PathBuf; 2] {
        let all = [
            local.join(r"Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json"),
            local.join(r"Microsoft\Windows Terminal\settings.json"),
        ];
        for (path, text) in all.iter().zip([packaged, plain]) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        all
    }

    fn other() -> Palette {
        Palette { background: Rgb(239, 241, 245), accent: Rgb(30, 102, 245), ..purple() }
    }

    fn schemes(text: &str) -> Vec<String> {
        find(text).unwrap().chosen.into_iter().map(|(p, s)| format!("{p}={}", &text[s])).collect()
    }

    #[test]
    fn round_trip_gives_back_every_byte() {
        let (local, store) = (folder("terminal-round"), folder("terminal-round-store"));
        let [packaged, plain] = plant(&local, PLAIN, TUNED);
        let before = Files::of(&local);
        for p in [purple(), other(), purple()] {
            apply(&p, &local, &store).unwrap();
        }
        // Где схему не выбирали, файл не тронут, хватает дополнения.
        assert_eq!(std::fs::read_to_string(&packaged).unwrap(), PLAIN);
        let edited = std::fs::read_to_string(&plain).unwrap();
        let expected = TUNED
            .replace("/* любимая */ \"One Half Dark\"", "/* любимая */ \"Quintex\"")
            .replace("{ \"dark\": \"Моя\",\r\n          \"light\": \"One Half Light\" }", "\"Quintex\"")
            .replace("guid\", \"colorScheme\": \"Моя\"", "guid\", \"colorScheme\": \"Quintex\"");
        assert_eq!(edited, expected);
        restore(&local, &store).unwrap();
        assert_eq!(Files::of(&local), before);
        assert!(Files::of(&store).is_empty());
    }

    #[test]
    fn addition_covers_every_profile() {
        let (local, store) = (folder("terminal-addition"), folder("terminal-addition-store"));
        plant(&local, PLAIN, "");
        apply(&purple(), &local, &store).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(fragment(&local)).unwrap()).unwrap();
        let ids: Vec<&str> = v["profiles"].as_array().unwrap().iter().map(|p| p["updates"].as_str().unwrap()).collect();
        assert_eq!(ids.len(), 5, "{ids:?}");
        assert!(ids.contains(&"{11111111-c2c6-5271-96e7-009a87ff44bf}") && ids.contains(&BUILT_IN[0]));
        assert!(v["profiles"].as_array().unwrap().iter().all(|p| p["colorScheme"] == "Quintex" && p.get("guid").is_none()));
        let scheme = v["schemes"][0].as_object().unwrap();
        for key in ["background", "foreground", "cursorColor", "selectionBackground", "black", "purple", "white", "brightBlack", "brightPurple", "brightWhite"] {
            assert!(scheme[key].as_str().is_some_and(|c| Rgb::from_hex(c).is_some()), "{key}");
        }
        assert_eq!((scheme.len(), scheme["name"].as_str()), (21, Some("Quintex")));
        restore(&local, &store).unwrap();
        assert!(!local.join(r"Microsoft\Windows Terminal\Fragments").exists());
    }

    #[test]
    fn choice_made_meanwhile_stays() {
        let (local, store) = (folder("terminal-choice"), folder("terminal-choice-store"));
        let [_, plain] = plant(&local, PLAIN, TUNED);
        apply(&purple(), &local, &store).unwrap();
        // Человек выбрал другую схему всем, дописал своё и убрал один профиль.
        let mine = std::fs::read_to_string(&plain).unwrap().replacen("любимая */ \"Quintex\"", "любимая */ \"Vintage\"", 1);
        let mine = mine.replace("{ \"name\": \"Без guid\", \"colorScheme\": \"Quintex\" },", "/* было */").replace("\"schemes\"", "\"copyOnSelect\": true, \"schemes\"");
        std::fs::write(&plain, &mine).unwrap();
        restore(&local, &store).unwrap();
        let after = std::fs::read_to_string(&plain).unwrap();
        assert_eq!(schemes(&after)[0], "defaults=\"Vintage\"");
        assert_eq!(after, mine.replacen("\"colorScheme\": \"Quintex\" }", "\"colorScheme\": { \"dark\": \"Моя\",\r\n          \"light\": \"One Half Light\" } }", 1));

        // Выбрал другую, а потом сменился пресет: возвращаем уже её.
        std::fs::write(&plain, TUNED).unwrap();
        apply(&purple(), &local, &store).unwrap();
        std::fs::write(&plain, TUNED.replace("One Half Dark", "Vintage")).unwrap();
        apply(&other(), &local, &store).unwrap();
        restore(&local, &store).unwrap();
        assert_eq!(std::fs::read_to_string(&plain).unwrap(), TUNED.replace("One Half Dark", "Vintage"));
    }

    #[test]
    fn our_name_never_becomes_the_original() {
        let (local, store) = (folder("terminal-own"), folder("terminal-own-store"));
        let [_, plain] = plant(&local, PLAIN, TUNED);
        apply(&purple(), &local, &store).unwrap();
        // Сбой: записи нет, а в настройках осталось наше имя. Ссылка на исчезнувшую схему недопустима.
        std::fs::remove_file(record(&store)).unwrap();
        apply(&other(), &local, &store).unwrap();
        assert!(!std::fs::read_to_string(record(&store)).unwrap().contains("Quintex"));
        restore(&local, &store).unwrap();
        let after = std::fs::read_to_string(&plain).unwrap();
        assert!(schemes(&after).iter().all(|s| s.ends_with(USUAL)), "{after}");
    }

    #[test]
    fn broken_settings_are_left_alone_and_finished_later() {
        let (local, store) = (folder("terminal-broken"), folder("terminal-broken-store"));
        let half = &TUNED[..TUNED.len() - 1];
        let [_, plain] = plant(&local, PLAIN, half);
        assert!(apply(&purple(), &local, &store).unwrap_err().contains("left alone"));
        assert_eq!(std::fs::read_to_string(&plain).unwrap(), half);
        // Остальные при этом раскрашены.
        assert!(fragment(&local).exists());
        // Опечатку исправили, потом сделали новую уже при наших цветах.
        std::fs::write(&plain, TUNED).unwrap();
        apply(&purple(), &local, &store).unwrap();
        let ours = std::fs::read_to_string(&plain).unwrap();
        std::fs::write(&plain, &ours[..ours.len() - 1]).unwrap();
        assert!(restore(&local, &store).is_err());
        assert!(fragment(&local).exists() && record(&store).exists());
        std::fs::write(&plain, &ours).unwrap();
        restore(&local, &store).unwrap();
        assert_eq!(std::fs::read_to_string(&plain).unwrap(), TUNED);
        // Файл в чужой кодировке — тоже не наш.
        std::fs::write(&plain, [0xff, 0xfe, b'{', 0]).unwrap();
        assert!(apply(&purple(), &local, &store).is_err());
        assert_eq!(std::fs::read(&plain).unwrap(), [0xff, 0xfe, b'{', 0]);
    }

    #[test]
    fn interrupted_steps_end_in_the_original() {
        let (local, store) = (folder("terminal-crash"), folder("terminal-crash-store"));
        let [_, plain] = plant(&local, PLAIN, TUNED);
        let before = Files::of(&local);
        // Есть только запись; есть запись и схема; всё есть, но настройки уже вернулись.
        for step in 0..3 {
            apply(&purple(), &local, &store).unwrap();
            if step != 1 {
                std::fs::remove_file(fragment(&local)).unwrap();
            }
            std::fs::write(&plain, TUNED).unwrap();
            if step == 2 {
                apply(&other(), &local, &store).unwrap();
            }
            restore(&local, &store).unwrap();
            assert_eq!(Files::of(&local), before, "{step}");
            assert!(Files::of(&store).is_empty());
        }
    }

    #[test]
    fn no_terminal_and_old_settings() {
        let (local, store) = (folder("terminal-none"), folder("terminal-none-store"));
        restore(&local, &store).unwrap();
        assert!(Files::of(&local).is_empty());
        std::fs::create_dir(local.join("Microsoft")).unwrap();
        let before = Files::of(&local);
        apply(&purple(), &local, &store).unwrap();
        assert!(fragment(&local).exists());
        restore(&local, &store).unwrap();
        assert_eq!(Files::of(&local), before);
        assert!(Files::of(&store).is_empty());
        // Раньше `profiles` был просто списком.
        assert_eq!(schemes(r#"{"profiles": [{"guid": "{AB}", "colorScheme": "X"}, {"colorScheme": "Y"}, 5]}"#), ["{ab}=\"X\""]);
        for odd in ["{}", "[]", "{\"profiles\": 5}", "\u{feff} \r\n", "{\"profiles\": {\"list\": null, \"defaults\": []}}"] {
            assert!(schemes(odd).is_empty(), "{odd}");
        }
    }

    #[test]
    fn unchanged_colours_write_nothing_and_changed_ones_wake_the_terminal() {
        use windows::core::HSTRING;
        use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows::Win32::Storage::FileSystem::{FindCloseChangeNotification, FindFirstChangeNotificationW, FILE_NOTIFY_CHANGE_LAST_WRITE};
        use windows::Win32::System::Threading::WaitForSingleObject;
        let (local, store) = (folder("terminal-nudge"), folder("terminal-nudge-store"));
        let [packaged, _] = plant(&local, PLAIN, "{}");
        apply(&purple(), &local, &store).unwrap();
        // За этим событием следит и сам Terminal.
        let watched = HSTRING::from(packaged.parent().unwrap());
        let rings = |act: &dyn Fn()| unsafe {
            let watch = FindFirstChangeNotificationW(&watched, false, FILE_NOTIFY_CHANGE_LAST_WRITE).unwrap();
            act();
            let result = WaitForSingleObject(watch, 300);
            FindCloseChangeNotification(watch).unwrap();
            result
        };
        assert_eq!(rings(&|| apply(&purple(), &local, &store).unwrap()), WAIT_TIMEOUT);
        assert_eq!(rings(&|| apply(&other(), &local, &store).unwrap()), WAIT_OBJECT_0);
        assert_eq!(rings(&|| restore(&local, &store).unwrap()), WAIT_OBJECT_0);
        assert_eq!(std::fs::read_to_string(&packaged).unwrap(), PLAIN);
    }

    /// Только читает настройки здешнего Terminal: понимаем ли мы их. Запуск: `-- --ignored real_terminal`.
    #[test]
    #[ignore]
    fn real_terminal_settings_are_understood() {
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap());
        let all = settings(&local);
        assert!(!all.is_empty());
        for path in all {
            let text = look(&path).unwrap().unwrap();
            let found = find(&text).unwrap();
            println!("{} profiles, {} chosen schemes", found.guids.len(), found.chosen.len());
            assert!(!found.guids.is_empty());
        }
    }
}
