//! Строка поиска: каретка всегда в конце, выделить можно только всё сразу.

use crate::block::Key;
use crate::system;

const LONGEST: usize = 64;

#[derive(Debug, Default)]
pub struct Query {
    pub text: String,
    /// Выделено всё: следующая буква заменит набранное.
    pub all: bool,
}

impl Query {
    pub fn insert(&mut self, text: &str) {
        if std::mem::take(&mut self.all) {
            self.text.clear();
        }
        let room = LONGEST.saturating_sub(self.text.chars().count());
        self.text.extend(text.chars().filter(|c| !c.is_control()).take(room));
    }

    /// None — клавиша не про текст. Иначе — изменился ли он.
    pub fn key(&mut self, key: Key) -> Option<bool> {
        let before = self.text.clone();
        match key {
            Key::All => self.all = !self.text.is_empty(),
            Key::Copy if self.all => drop(system::copy(&self.text)),
            Key::Cut if self.all && system::copy(&self.text) => self.clear(),
            Key::Copy | Key::Cut => {}
            Key::Backspace { ctrl: false } if !self.all => drop(self.text.pop()),
            Key::Backspace { .. } => self.clear(),
            Key::Delete if self.all => self.clear(),
            Key::Delete => {}
            Key::Paste => self.insert(system::clipboard().unwrap_or_default().trim()),
            _ => {
                self.all = false;
                return None;
            }
        }
        Some(self.text != before)
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.all = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_selected_is_replaced_or_erased_at_once() {
        let mut q = Query::default();
        assert_eq!(q.key(Key::All), Some(false));
        assert!(!q.all, "пустое не выделяется");
        q.insert("steam");
        q.key(Key::All);
        q.insert("d");
        assert_eq!((q.text.as_str(), q.all), ("d", false));
        q.insert("isc");
        q.key(Key::All);
        assert_eq!(q.key(Key::Backspace { ctrl: false }), Some(true));
        assert_eq!(q.text, "");
        // Стрелка снимает выделение и достаётся списку.
        q.insert("abc");
        q.key(Key::All);
        assert_eq!((q.key(Key::Down), q.all), (None, false));
        q.key(Key::Backspace { ctrl: false });
        assert_eq!(q.text, "ab");
    }
}
