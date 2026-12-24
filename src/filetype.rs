//! Двойной щелчок по файлу `.quintex`: рассказываем Windows, что его открываем мы. Только для текущего пользователя.

use std::path::Path;

use crate::inbox::EXTENSION;

const CLASSES: &str = r"Software\Classes";
const TYPE: &str = "Quintex.Preset";

/// Реестр пользователя, каким он нужен здесь. Пустое имя — значение самого раздела.
/// Настоящий живёт в `setup`, тесты подставляют таблицу в памяти.
pub trait Registry {
    fn get(&self, key: &str, name: &str) -> Option<String>;
    fn set(&mut self, key: &str, name: &str, value: &str) -> Result<(), String>;
    fn forget(&mut self, key: &str, name: &str);
    /// Раздел вместе со всем, что внутри.
    fn remove(&mut self, key: &str);
    /// Раздел, только если внутри ничего не осталось.
    fn prune(&mut self, key: &str);
    /// Проводник перечитывает типы файлов.
    fn announce(&mut self);
}

/// Наш тип, расширение и список программ, которые умеют его открывать.
fn keys() -> [String; 3] {
    [format!(r"{CLASSES}\{TYPE}"), format!(r"{CLASSES}\.{EXTENSION}"), format!(r"{CLASSES}\.{EXTENSION}\OpenWithProgids")]
}

pub fn claim(r: &mut impl Registry, exe: &Path) -> Result<(), String> {
    let ([ours, extension, openers], exe) = (keys(), exe.display());
    r.set(&ours, "", "Quintex preset")?;
    r.set(&format!(r"{ours}\DefaultIcon"), "", &format!("\"{exe}\",0"))?;
    r.set(&format!(r"{ours}\shell\open\command"), "", &format!("\"{exe}\" \"%1\""))?;
    // В «Открыть с помощью» попадаем всегда, а открываем сами, только если расширение никто не занял.
    r.set(&openers, TYPE, "")?;
    if r.get(&extension, "").is_none_or(|t| t.is_empty()) {
        r.set(&extension, "", TYPE)?;
    }
    r.announce();
    Ok(())
}

/// Убирает ровно то, что добавил `claim`.
pub fn release(r: &mut impl Registry) {
    let [ours, extension, openers] = keys();
    if r.get(&extension, "").as_deref() == Some(TYPE) {
        r.forget(&extension, "");
    }
    r.forget(&openers, TYPE);
    r.prune(&openers);
    r.prune(&extension);
    r.remove(&ours);
    r.announce();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Разделы и их значения. Как и в Windows, раздел есть, пока его не удалили, даже пустой.
    #[derive(Debug, Default, Clone, PartialEq)]
    struct Fake {
        keys: BTreeMap<String, BTreeMap<String, String>>,
        announced: usize,
    }

    impl Registry for Fake {
        fn get(&self, key: &str, name: &str) -> Option<String> {
            self.keys.get(key)?.get(name).cloned()
        }

        fn set(&mut self, key: &str, name: &str, value: &str) -> Result<(), String> {
            // Вместе с разделом появляются все, в которых он лежит.
            for (i, _) in key.match_indices('\\') {
                self.keys.entry(key[..i].into()).or_default();
            }
            self.keys.entry(key.into()).or_default().insert(name.into(), value.into());
            Ok(())
        }

        fn forget(&mut self, key: &str, name: &str) {
            self.keys.get_mut(key).map(|k| k.remove(name));
        }

        fn remove(&mut self, key: &str) {
            let inside = format!("{key}\\");
            self.keys.retain(|k, _| k != key && !k.starts_with(&inside));
        }

        fn prune(&mut self, key: &str) {
            let inside = format!("{key}\\");
            if self.keys.get(key).is_some_and(|k| k.is_empty()) && !self.keys.keys().any(|k| k.starts_with(&inside)) {
                self.keys.remove(key);
            }
        }

        fn announce(&mut self) {
            self.announced += 1;
        }
    }

    /// Реестр, в котором уже живут чужие программы.
    fn lived_in() -> Fake {
        let mut r = Fake::default();
        r.set(r"Software\Classes\.txt", "", "txtfile").unwrap();
        r.set(r"Software\Classes\Quintex.PresetViewer", "", "Not ours").unwrap();
        r
    }

    #[test]
    fn a_double_click_runs_us_with_a_quoted_path() {
        let mut r = lived_in();
        claim(&mut r, Path::new(r"C:\Users\Имя Фамилия\Programs\Quintex WM\quintex.exe")).unwrap();
        let get = |key: &str, name: &str| r.get(&format!(r"Software\Classes\{key}"), name).unwrap_or_else(|| panic!("нет {key} {name}"));
        assert_eq!(get(".quintex", ""), "Quintex.Preset");
        assert_eq!(get(r".quintex\OpenWithProgids", "Quintex.Preset"), "");
        assert_eq!(get("Quintex.Preset", ""), "Quintex preset");
        assert_eq!(get(r"Quintex.Preset\DefaultIcon", ""), r#""C:\Users\Имя Фамилия\Programs\Quintex WM\quintex.exe",0"#);
        assert_eq!(get(r"Quintex.Preset\shell\open\command", ""), r#""C:\Users\Имя Фамилия\Programs\Quintex WM\quintex.exe" "%1""#);
        assert_eq!(r.announced, 1);
        // Обновление поверх ничего не портит, а новый адрес программы записывает.
        let mut again = r.clone();
        claim(&mut again, Path::new(r"D:\quintex.exe")).unwrap();
        assert_eq!(again.keys.len(), r.keys.len());
        assert_eq!(again.get(r"Software\Classes\Quintex.Preset\shell\open\command", "").unwrap(), r#""D:\quintex.exe" "%1""#);
    }

    #[test]
    fn nothing_is_left_behind() {
        let before = lived_in();
        let mut r = before.clone();
        claim(&mut r, Path::new(r"C:\q.exe")).unwrap();
        release(&mut r);
        assert_eq!((r.keys, r.announced), (before.keys.clone(), 2));
        // Удаление после версии, которая типа ещё не добавляла.
        let mut r = before.clone();
        release(&mut r);
        assert_eq!(r.keys, before.keys);
    }

    #[test]
    fn another_program_keeps_its_claim() {
        // Расширение занято до нас.
        let mut before = lived_in();
        before.set(r"Software\Classes\.quintex", "", "Other.Type").unwrap();
        before.set(r"Software\Classes\.quintex", "Content Type", "text/plain").unwrap();
        before.set(r"Software\Classes\.quintex\OpenWithProgids", "Other.Type", "").unwrap();
        let mut r = before.clone();
        claim(&mut r, Path::new(r"C:\q.exe")).unwrap();
        assert_eq!(r.get(r"Software\Classes\.quintex", "").unwrap(), "Other.Type");
        assert!(r.get(r"Software\Classes\.quintex\OpenWithProgids", "Quintex.Preset").is_some());
        release(&mut r);
        assert_eq!(r.keys, before.keys);

        // Занято после нас: чужое остаётся, наше уходит.
        let mut r = lived_in();
        claim(&mut r, Path::new(r"C:\q.exe")).unwrap();
        r.set(r"Software\Classes\.quintex", "", "Other.Type").unwrap();
        r.set(r"Software\Classes\.quintex\ShellNew", "NullFile", "").unwrap();
        release(&mut r);
        assert_eq!(r.get(r"Software\Classes\.quintex", "").unwrap(), "Other.Type");
        assert!(r.keys.contains_key(r"Software\Classes\.quintex\ShellNew"));
        assert!(!r.keys.keys().any(|k| k.contains("OpenWithProgids") || k.ends_with(r"\Quintex.Preset")));
    }

    #[test]
    fn a_refused_write_is_reported() {
        struct Closed;
        impl Registry for Closed {
            fn get(&self, _: &str, _: &str) -> Option<String> {
                None
            }
            fn set(&mut self, _: &str, _: &str, _: &str) -> Result<(), String> {
                Err("Access is denied".into())
            }
            fn forget(&mut self, _: &str, _: &str) {}
            fn remove(&mut self, _: &str) {}
            fn prune(&mut self, _: &str) {}
            fn announce(&mut self) {
                panic!("объявлять нечего");
            }
        }
        assert_eq!(claim(&mut Closed, Path::new(r"C:\q.exe")), Err("Access is denied".into()));
    }
}
