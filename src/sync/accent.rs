//! Цвет акцента Windows: значения реестра, которые пишет сама страница «Персонализация → Цвета».
//! На настоящей системе не проверено: весь доступ к реестру идёт через `Registry`, и тесты его подменяют.

use std::path::Path;

use serde::{Deserialize, Serialize};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, LPARAM, WPARAM};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, SendNotifyMessageW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_DWMCOLORIZATIONCOLORCHANGED, WM_SETTINGCHANGE,
};

use super::{forget, recall, remember};
use crate::palette::{contrast, Palette, Rgb};

const ACCENT: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent";
const DWM: &str = r"Software\Microsoft\Windows\DWM";

const NAMES: [(&str, &str); 6] = [
    (ACCENT, "AccentPalette"),
    (ACCENT, "StartColorMenu"),
    (ACCENT, "AccentColorMenu"),
    (DWM, "AccentColor"),
    (DWM, "ColorizationColor"),
    (DWM, "ColorizationAfterglow"),
];
/// Последние два Windows может пересчитать сама вслед за этим: судим о них по нему.
const LEADER: usize = 3;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Data {
    kind: u32,
    bytes: Vec<u8>,
}

/// Всё, что нам нужно от реестра. None — такого значения нет.
pub trait Registry {
    fn read(&self, key: &str, name: &str) -> Result<Option<Data>, String>;
    fn write(&mut self, key: &str, name: &str, data: Option<&Data>) -> Result<(), String>;
    /// Сказать Windows и программам, что цвет сменился.
    fn announce(&mut self);
}

/// Настоящий реестр текущего пользователя.
pub struct System;

impl Registry for System {
    fn read(&self, key: &str, name: &str) -> Result<Option<Data>, String> {
        let mut bytes = vec![0u8; 256];
        let (mut size, mut kind) = (bytes.len() as u32, REG_VALUE_TYPE::default());
        let (key, name) = (HSTRING::from(key), HSTRING::from(name));
        let code = unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, &name, RRF_RT_ANY, Some(&mut kind), Some(bytes.as_mut_ptr().cast()), Some(&mut size)) };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        code.ok().map_err(|e| format!("{name}: {}", e.message()))?;
        bytes.truncate(size as usize);
        Ok(Some(Data { kind: kind.0, bytes }))
    }

    fn write(&mut self, key: &str, name: &str, data: Option<&Data>) -> Result<(), String> {
        let (key, wide) = (HSTRING::from(key), HSTRING::from(name));
        let code = match data {
            Some(d) => unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &key, &wide, d.kind, Some(d.bytes.as_ptr().cast()), d.bytes.len() as u32) },
            None => unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, &wide) },
        };
        if data.is_none() && code == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        code.ok().map_err(|e| format!("{name}: {}", e.message()))
    }

    fn announce(&mut self) {
        let glass = self.read(DWM, "ColorizationColor").ok().flatten().and_then(|d| d.bytes.try_into().ok());
        let color = u32::from_le_bytes(glass.unwrap_or_default());
        unsafe {
            // Строку можно передать только с ожиданием ответа; зависшие окна пропускаем.
            SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(w!("ImmersiveColorSet").as_ptr() as isize), SMTO_ABORTIFHUNG, 100, None);
            let _ = SendNotifyMessageW(HWND_BROADCAST, WM_DWMCOLORIZATIONCOLORCHANGED, WPARAM(color as usize), LPARAM(0));
        }
    }
}

/// Одно значение: что было до нас и что могли записать мы. Наших бывает два: прошлое и то,
/// на котором запись оборвалась.
#[derive(Default, Serialize, Deserialize)]
struct Held {
    before: Option<Data>,
    ours: Vec<Data>,
}

type Values = [Option<Data>; NAMES.len()];

/// Оттенки, которыми Windows рисует светлую и тёмную темы: три светлее, сам цвет, три темнее, запасной.
fn shades(p: &Palette) -> [Rgb; 8] {
    const WHITE: Rgb = Rgb(255, 255, 255);
    const BLACK: Rgb = Rgb(0, 0, 0);
    // На светлом оттенке Windows пишет чёрным, на тёмном — белым: оба обязаны читаться.
    let reach = |to: Rgb, first: f32| {
        let steps = (0..).map(|i| first + i as f32 * 0.04).take_while(|t| *t < 1.0);
        steps.map(|t| p.accent.mix(to, t)).find(|c| contrast(*c, if to == WHITE { BLACK } else { WHITE }) >= 4.5).unwrap_or(to)
    };
    let (light, dark) = (reach(WHITE, 0.48), reach(BLACK, 0.26));
    [light.mix(WHITE, 0.45), light, p.accent.mix(light, 0.5), p.accent, dark, dark.mix(BLACK, 0.28), dark.mix(BLACK, 0.6), p.accent2]
}

fn number(v: u32) -> Data {
    Data { kind: REG_DWORD.0, bytes: v.to_le_bytes().to_vec() }
}

fn wanted(p: &Palette) -> [Data; NAMES.len()] {
    let shades = shades(p);
    // В одних значениях порядок байтов ABGR, в других ARGB.
    let abgr = |c: Rgb| number(u32::from_le_bytes([c.0, c.1, c.2, 255]));
    let glass = number(u32::from_be_bytes([0xc4, p.accent.0, p.accent.1, p.accent.2]));
    let palette = Data { kind: REG_BINARY.0, bytes: shades.iter().flat_map(|c| [c.0, c.1, c.2, 0]).collect() };
    [palette, abgr(shades[4]), abgr(p.accent), abgr(p.accent), glass.clone(), glass]
}

fn read(registry: &impl Registry) -> Result<Values, String> {
    let mut all = Values::default();
    for (slot, (key, name)) in all.iter_mut().zip(NAMES) {
        *slot = registry.read(key, name)?;
    }
    Ok(all)
}

/// Значение `i` записали мы, и с тех пор его не меняли.
fn ours(held: &[Held], now: &Values, i: usize) -> bool {
    let same = |i: usize| held.get(i).is_some_and(|h| now[i].as_ref().is_some_and(|d| h.ours.contains(d)));
    same(i) || i > LEADER && same(LEADER)
}

pub fn apply(palette: &Palette, registry: &mut impl Registry, store: &Path) -> Result<(), String> {
    let record = store.join("accent.json");
    let (wanted, now) = (wanted(palette), read(registry)?);
    let mut held: Vec<Held> = recall(&record)?.unwrap_or_default();
    if wanted.iter().zip(&now).all(|(w, n)| Some(w) == n.as_ref()) {
        return Ok(());
    }
    // Чужим считаем только то, чего сами не писали: так свои цвета не попадут в прежние.
    let theirs: Vec<usize> = (0..NAMES.len()).filter(|&i| !ours(&held, &now, i)).collect();
    held.resize_with(NAMES.len(), Held::default);
    for i in theirs {
        held[i].before.clone_from(&now[i]);
    }
    held.iter_mut().zip(&wanted).for_each(|(h, w)| h.ours.insert(0, w.clone()));
    // Сначала запись, потом реестр: после сбоя будет видно, что из этого наше.
    remember(&record, &held)?;
    for ((key, name), data) in NAMES.into_iter().zip(&wanted) {
        registry.write(key, name, Some(data))?;
    }
    held.iter_mut().for_each(|h| h.ours.truncate(1));
    remember(&record, &held)?;
    registry.announce();
    Ok(())
}

pub fn restore(registry: &mut impl Registry, store: &Path) -> Result<(), String> {
    let record = store.join("accent.json");
    let Some(held) = recall::<Vec<Held>>(&record)? else { return Ok(()) };
    let now = read(registry)?;
    let mine: Vec<usize> = (0..NAMES.len()).filter(|&i| ours(&held, &now, i)).collect();
    // С конца: главное значение возвращается последним, и после сбоя судить есть по чему.
    for &i in mine.iter().rev() {
        registry.write(NAMES[i].0, NAMES[i].1, held[i].before.as_ref())?;
    }
    if !mine.is_empty() {
        registry.announce();
    }
    forget(&record)
}

#[cfg(test)]
pub mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::sync::scheme::tests::palettes;
    use crate::sync::tests::{folder, purple, Files};

    /// Реестр понарошку. `limit` — после скольких записей «выключили питание».
    #[derive(Default, Clone)]
    pub struct Fake {
        pub values: BTreeMap<String, Data>,
        pub told: usize,
        pub writes: usize,
        pub limit: Option<usize>,
    }

    impl Registry for Fake {
        fn read(&self, key: &str, name: &str) -> Result<Option<Data>, String> {
            Ok(self.values.get(&format!("{key}\\{name}")).cloned())
        }

        fn write(&mut self, key: &str, name: &str, data: Option<&Data>) -> Result<(), String> {
            if self.limit.is_some_and(|l| self.writes >= l) {
                return Err("power is off".into());
            }
            self.writes += 1;
            let at = format!("{key}\\{name}");
            match data {
                Some(d) => self.values.insert(at, d.clone()),
                None => self.values.remove(&at),
            };
            Ok(())
        }

        fn announce(&mut self) {
            self.told += 1;
        }
    }

    impl Fake {
        pub fn usual() -> Self {
            let mut r = Fake::default();
            let blue: Vec<u8> = (0..32).collect();
            r.write(ACCENT, "AccentPalette", Some(&Data { kind: REG_BINARY.0, bytes: blue })).unwrap();
            for (i, (key, name)) in NAMES.into_iter().enumerate().skip(1) {
                r.write(key, name, Some(&number(0xff00_0000 + i as u32))).unwrap();
            }
            r.write(DWM, "ColorPrevalence", Some(&number(1))).unwrap();
            r.writes = 0;
            r
        }

        fn set(&mut self, i: usize, v: u32) {
            self.values.insert(format!("{}\\{}", NAMES[i].0, NAMES[i].1), number(v));
        }

        fn get(&self, i: usize) -> Option<Data> {
            self.read(NAMES[i].0, NAMES[i].1).unwrap()
        }
    }

    fn green() -> Palette {
        Palette { accent: Rgb(92, 255, 143), ..purple() }
    }

    #[test]
    fn values_are_laid_out_as_windows_does_it() {
        let p = Palette { accent: Rgb(0x11, 0x22, 0x33), ..purple() };
        let w = wanted(&p);
        assert_eq!((w[0].kind, w[0].bytes.len(), &w[0].bytes[12..16]), (3, 32, &[0x11, 0x22, 0x33, 0][..]));
        assert_eq!((w[2].kind, &w[2].bytes[..]), (4, &0xff33_2211u32.to_le_bytes()[..]));
        assert_eq!(w[3], w[2]);
        assert_eq!((&w[4].bytes[..], &w[4]), (&0xc411_2233u32.to_le_bytes()[..], &w[5]));
    }

    #[test]
    fn shades_run_from_light_to_dark_and_carry_text() {
        for (name, p) in palettes() {
            let s = shades(&p);
            let light: Vec<f32> = s[..7].iter().map(|c| crate::palette::luminance(*c)).collect();
            assert!(light.windows(2).all(|w| w[0] >= w[1]), "{name}: {s:?}");
            assert!(contrast(s[1], Rgb(0, 0, 0)) >= 4.5 && contrast(s[4], Rgb(255, 255, 255)) >= 4.5, "{name}: {s:?}");
        }
    }

    #[test]
    fn there_and_back() {
        let dir = folder("accent-round");
        // Одного значения могло и не быть вовсе: тогда оно должно исчезнуть снова.
        let mut r = Fake::usual();
        r.values.remove(&format!("{DWM}\\AccentColor"));
        let before = r.values.clone();
        apply(&purple(), &mut r, &dir).unwrap();
        apply(&green(), &mut r, &dir).unwrap();
        let (writes, told) = (r.writes, r.told);
        assert_eq!((r.get(3), told), (Some(wanted(&green())[3].clone()), 2));
        // То же самое ещё раз — ни записи, ни оповещения.
        apply(&green(), &mut r, &dir).unwrap();
        assert_eq!((r.writes, r.told), (writes, told));
        restore(&mut r, &dir).unwrap();
        assert_eq!(r.values, before);
        assert!(Files::of(&dir).is_empty());
        restore(&mut r, &dir).unwrap();
        assert_eq!(r.told, told + 1);
    }

    #[test]
    fn colour_picked_meanwhile_is_left_alone() {
        let dir = folder("accent-picked");
        let mut r = Fake::usual();
        apply(&purple(), &mut r, &dir).unwrap();
        (0..6).for_each(|i| r.set(i, 0xff12_3456));
        let picked = r.clone();
        restore(&mut r, &dir).unwrap();
        assert_eq!((r.values, r.told), (picked.values, picked.told));

        // Выбран новый, а потом сменился пресет: возвращаем последний выбор человека.
        let mut r = Fake::usual();
        apply(&purple(), &mut r, &dir).unwrap();
        (0..6).for_each(|i| r.set(i, 0xff12_3456));
        apply(&green(), &mut r, &dir).unwrap();
        restore(&mut r, &dir).unwrap();
        assert!((0..6).all(|i| r.get(i) == Some(number(0xff12_3456))));
    }

    #[test]
    fn values_windows_recounts_still_come_back() {
        let dir = folder("accent-derived");
        let mut r = Fake::usual();
        let before = r.values.clone();
        apply(&purple(), &mut r, &dir).unwrap();
        r.set(4, 0xc400_0001);
        r.set(5, 0xc400_0002);
        apply(&green(), &mut r, &dir).unwrap();
        r.set(4, 0xc400_0003);
        restore(&mut r, &dir).unwrap();
        assert_eq!(r.values, before);
    }

    #[test]
    fn any_interruption_ends_in_the_original() {
        for (first, second) in (0..=6).flat_map(|a| (0..=6).map(move |b| (a, b))) {
            let dir = folder("accent-crash");
            let mut r = Fake::usual();
            let before = r.values.clone();
            apply(&purple(), &mut r, &dir).unwrap();
            // Обрыв при смене цвета, потом обрыв при возврате.
            (r.writes, r.limit) = (0, Some(first));
            assert_eq!(apply(&green(), &mut r, &dir).is_err(), first < 6);
            (r.writes, r.limit) = (0, Some(second));
            assert_eq!(restore(&mut r, &dir).is_err(), second < 6);
            r.limit = None;
            restore(&mut r, &dir).unwrap();
            assert_eq!(r.values, before, "{first} {second}");

            // Обрыв при возврате, а потом снова включили и выключили.
            apply(&purple(), &mut r, &dir).unwrap();
            (r.writes, r.limit) = (0, Some(second));
            let _ = restore(&mut r, &dir);
            r.limit = None;
            apply(&green(), &mut r, &dir).unwrap();
            restore(&mut r, &dir).unwrap();
            assert_eq!(r.values, before, "{first} {second}");
        }
    }

    #[test]
    fn damaged_record_stops_everything() {
        let dir = folder("accent-record");
        std::fs::write(dir.join("accent.json"), "{ half").unwrap();
        let mut r = Fake::usual();
        assert!(apply(&purple(), &mut r, &dir).is_err() && restore(&mut r, &dir).is_err());
        assert_eq!((r.writes, r.values), (0, Fake::usual().values));
    }

    /// Только читает: значения на этой Windows устроены так, как мы думаем. Запуск: `-- --ignored real_accent`.
    #[test]
    #[ignore]
    fn real_accent_has_the_layout_we_write() {
        let p = wanted(&purple());
        for (i, (key, name)) in NAMES.into_iter().enumerate() {
            let d = System.read(key, name).unwrap().unwrap_or_else(|| panic!("{name} is missing"));
            assert_eq!((d.kind, d.bytes.len()), (p[i].kind, p[i].bytes.len()), "{name}");
        }
        assert_eq!(System.read(DWM, "No such value of Quintex"), Ok(None));
    }
}
