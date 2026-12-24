//! Чужой JSON с комментариями и лишними запятыми. Только разбор: где в тексте что стоит,
//! чтобы заменить одно значение и не тронуть ни байта вокруг.

use std::ops::Range;

/// Глубже настройки не бывают, а стек потока не бесконечный.
const DEPTH: usize = 100;

#[derive(Debug)]
pub struct Node {
    pub span: Range<usize>,
    pub kind: Kind,
}

#[derive(Debug)]
pub enum Kind {
    Object(Vec<(String, Node)>),
    Array(Vec<Node>),
    Text(String),
    Other,
}

impl Node {
    /// Из одноимённых действует последнее, как у самих программ.
    pub fn get(&self, key: &str) -> Option<&Node> {
        match &self.kind {
            Kind::Object(all) => all.iter().rfind(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn items(&self) -> &[Node] {
        match &self.kind {
            Kind::Array(all) => all,
            _ => &[],
        }
    }

    pub fn text(&self) -> Option<&str> {
        match &self.kind {
            Kind::Text(s) => Some(s),
            _ => None,
        }
    }
}

struct Reader<'a> {
    source: &'a str,
    at: usize,
}

/// None — это не JSON, даже с поблажками.
pub fn parse(source: &str) -> Option<Node> {
    let mut r = Reader { source, at: if source.starts_with('\u{feff}') { 3 } else { 0 } };
    let root = r.value(0)?;
    r.blank()?;
    (r.at == source.len()).then_some(root)
}

impl Reader<'_> {
    fn rest(&self) -> &str {
        &self.source[self.at..]
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.rest().starts_with(c);
        self.at += if found { c.len_utf8() } else { 0 };
        found
    }

    /// Пробелы и комментарии. None — комментарий не закрыт.
    fn blank(&mut self) -> Option<()> {
        loop {
            let rest = self.rest();
            let text = rest.trim_start_matches([' ', '\t', '\r', '\n']);
            let skip = if text.starts_with("//") {
                text.find('\n').unwrap_or(text.len())
            } else if let Some(body) = text.strip_prefix("/*") {
                body.find("*/")? + 4
            } else {
                self.at += rest.len() - text.len();
                return Some(());
            };
            self.at += rest.len() - text.len() + skip;
        }
    }

    fn string(&mut self) -> Option<String> {
        let mut escaped = false;
        let body = self.rest().strip_prefix('"')?;
        let end = body.bytes().position(|b| {
            let last = b == b'"' && !escaped;
            escaped = b == b'\\' && !escaped;
            last
        })?;
        let token = &self.rest()[..end + 2];
        let text = serde_json::from_str(token).ok()?;
        self.at += end + 2;
        Some(text)
    }

    fn value(&mut self, depth: usize) -> Option<Node> {
        self.blank()?;
        let start = self.at;
        let kind = if depth > DEPTH {
            return None;
        } else if self.eat('{') {
            let mut all = Vec::new();
            while !self.closed('}')? {
                let key = self.string()?;
                self.blank()?;
                if !self.eat(':') {
                    return None;
                }
                all.push((key, self.value(depth + 1)?));
                self.between('}')?;
            }
            Kind::Object(all)
        } else if self.eat('[') {
            let mut all = Vec::new();
            while !self.closed(']')? {
                all.push(self.value(depth + 1)?);
                self.between(']')?;
            }
            Kind::Array(all)
        } else if self.rest().starts_with('"') {
            Kind::Text(self.string()?)
        } else {
            let rest = self.rest();
            let end = rest.find(|c: char| !c.is_ascii_alphanumeric() && !"+-.".contains(c)).unwrap_or(rest.len());
            serde_json::from_str::<serde_json::Value>(&rest[..end]).ok()?;
            self.at += end;
            Kind::Other
        };
        Some(Node { span: start..self.at, kind })
    }

    fn closed(&mut self, end: char) -> Option<bool> {
        self.blank()?;
        Some(self.eat(end))
    }

    /// После значения идёт запятая или конец; конец остаётся на месте.
    fn between(&mut self, end: char) -> Option<()> {
        self.blank()?;
        (self.eat(',') || self.rest().starts_with(end)).then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_commas_and_spans() {
        let s = "\u{feff}// начало\r\n{ \"a\" /* : */ : [1, -2.5e3, true, ], \"b\\u0063\": \"x \\\" } // нет\", \"o\": { \"a\": null, \"a\": \"второе\" }, }\r\n/* конец */";
        let root = parse(s).unwrap();
        assert_eq!(root.get("a").unwrap().items().len(), 3);
        assert_eq!(root.get("bc").unwrap().text(), Some("x \" } // нет"));
        let last = root.get("o").unwrap().get("a").unwrap();
        assert_eq!((last.text(), &s[last.span.clone()]), (Some("второе"), "\"второе\""));
        assert!(root.get("нет").is_none() && last.get("a").is_none() && last.items().is_empty());
    }

    #[test]
    fn broken_is_refused() {
        let deep = "[".repeat(100_000);
        let broken = [
            "", "  // только комментарий", "{", "{\"a\": }", "{\"a\": 1 \"b\": 2}", "{\"a\" 1}", "{,}", "[1,,2]", "{} {}", "{\"a\": 1} хвост",
            "{\"a\": \"не закрыта}", "{ /* не закрыт }", "{a: 1}", "{\"a\": 01}", "{\"a\": tru}", "\"\\\"", deep.as_str(),
        ];
        for s in broken {
            assert!(parse(s).is_none(), "{}", &s[..s.len().min(40)]);
        }
    }
}
