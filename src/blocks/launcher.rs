//! Лаунчер: полноэкранный оверлей со строкой поиска, сеткой приложений и кнопками питания.

use std::time::{Duration, Instant};

use tiny_skia::Pixmap;

use crate::apps::Apps;
use super::query::Query;
use super::status;
use crate::block::{Action, Block, Ctx, Event, Key};
use crate::draw::{glyph, Area, Canvas, Weight};
use crate::motion::{self, Spring, Tweens};
use crate::palette::{luminance, readable, Palette, Rgb};
use crate::preset::{Launcher as Config, Style, View};

mod search {
    //! Чистый поиск по названиям: без окон и системных вызовов.

    const EN: &str = "`qwertyuiop[]asdfghjkl;'zxcvbnm,.";
    const RU: &str = "ёйцукенгшщзхъфывапролджэячсмитьбю";

    const PREFIX: u32 = 4000;
    const WORD: u32 = 3000;
    const SUBSTRING: u32 = 2000;
    const SUBSEQUENCE: u32 = 1000;

    fn swap(text: &str, from: &str, to: &str) -> String {
        text.chars().map(|c| from.chars().position(|f| f == c).and_then(|i| to.chars().nth(i)).unwrap_or(c)).collect()
    }

    fn fold(c: char) -> char {
        match c.to_lowercase().next().unwrap_or(c) {
            'ё' => 'е',
            l => l,
        }
    }

    /// Запрос как набран и в другой раскладке. Первый вариант — исходный.
    fn variants(query: &str) -> Vec<Vec<char>> {
        let low = query.trim().to_lowercase();
        let mut out: Vec<Vec<char>> = Vec::new();
        for v in [low.clone(), swap(&low, EN, RU), swap(&low, RU, EN)] {
            let v: Vec<char> = v.chars().map(fold).collect();
            if !v.is_empty() && !out.contains(&v) {
                out.push(v);
            }
        }
        out
    }

    /// Начала слов: после разделителя или на переходе "aB".
    fn word_starts(name: &[char]) -> Vec<bool> {
        (0..name.len())
            .map(|i| i == 0 || !name[i - 1].is_alphanumeric() || (name[i - 1].is_lowercase() && name[i].is_uppercase()))
            .collect()
    }

    fn matched(name: &[char], starts: &[bool], query: &[char], fuzzy: bool) -> Option<u32> {
        if name.starts_with(query) {
            return Some(PREFIX);
        }
        let found: Vec<usize> = (0..name.len()).filter(|&i| name[i..].starts_with(query)).collect();
        if let Some(&i) = found.iter().find(|&&i| starts[i]) {
            return Some(WORD - i.min(100) as u32);
        }
        if let Some(&i) = found.first() {
            return Some(SUBSTRING - i.min(100) as u32);
        }
        if !fuzzy || query.len() < 2 {
            return None;
        }
        let (mut at, mut first, mut hits) = (0, None, 0u32);
        for &q in query.iter().filter(|c| **c != ' ') {
            let i = at + name[at..].iter().position(|&c| c == q)?;
            first.get_or_insert(i);
            hits += u32::from(starts[i]);
            at = i + 1;
        }
        let spread = (at - first.unwrap_or(0)).min(100) as u32;
        Some(SUBSEQUENCE + hits.min(10) * 20 - spread)
    }

    /// Чем больше, тем выше в выдаче; None — не подходит.
    pub fn score(name: &str, query: &str, launches: u32) -> Option<u32> {
        let original: Vec<char> = name.chars().collect();
        let starts = word_starts(&original);
        let folded: Vec<char> = original.iter().map(|&c| fold(c)).collect();
        let best = variants(query)
            .iter()
            .enumerate()
            // Подпоследовательность только для набранного как есть: иначе много мусора.
            .filter_map(|(k, q)| matched(&folded, &starts, q, k == 0).map(|s| if k == 0 { s } else { s - 50 }))
            .max()?;
        // Частота и краткость упорядочивают внутри класса совпадения, но не перепрыгивают его.
        Some(best + launches.min(50) * 8 - (folded.len().min(100) as u32))
    }

    /// Индексы подходящих названий, лучшие первыми; при равенстве сохраняется исходный порядок.
    pub fn rank<'a>(items: impl Iterator<Item = (&'a str, u32)>, query: &str) -> Vec<usize> {
        let mut found: Vec<(u32, usize)> =
            items.enumerate().filter_map(|(i, (name, n))| score(name, query, n).map(|s| (s, i))).collect();
        found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        found.into_iter().map(|(_, i)| i).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn names<'a>(list: &[&'a str], query: &str) -> Vec<&'a str> {
            rank(list.iter().map(|n| (*n, 0)), query).into_iter().map(|i| list[i]).collect()
        }

        #[test]
        fn prefix_word_substring_subsequence() {
            let all = ["c-o-d-e", "xcode", "my code", "code"];
            assert_eq!(names(&all, "code"), ["code", "my code", "xcode", "c-o-d-e"]);
            assert_eq!(names(&["Paint", "Scroll Down Editor"], "sde"), ["Scroll Down Editor"]);
        }

        #[test]
        fn camel_case_counts_as_word() {
            assert!(score("PowerShell", "shell", 0) > score("Seashells", "shell", 0));
        }

        #[test]
        fn launches_break_ties_but_not_classes() {
            let list = [("Notepad", 0), ("Notion", 9), ("OneNote", 1000)];
            assert_eq!(rank(list.into_iter(), "not"), [1, 0, 2]);
        }

        #[test]
        fn wrong_keyboard_layout() {
            let list = ["Steam", "Проводник", "Paint"];
            assert_eq!(names(&list, "ыеуфь"), ["Steam"]);
            assert_eq!(names(&list, "ghjdjlybr"), ["Проводник"]);
            assert_eq!(names(&list, "ЫЕУ"), ["Steam"]);
        }

        #[test]
        fn yo_case_and_misses() {
            assert_eq!(names(&["Ёлка"], "елк"), ["Ёлка"]);
            assert!(names(&["Steam"], "zzz").is_empty());
            assert!(names(&["Steam"], "   ").is_empty());
        }
    }
}

const SEARCH_H: f32 = 44.0;
const HEADER_H: f32 = 36.0;
const DOTS_H: f32 = 34.0;
/// Круглая кнопка питания; ждущая подтверждения вытягивается в пилюлю.
const BUTTON_H: f32 = 44.0;
const BUTTON_ARMED: f32 = 176.0;
const EDGE: f32 = 32.0;
const DOT_STEP: f32 = 20.0;
/// Больше точек не рисуем, вместо них «3 / 40».
const MAX_DOTS: usize = 24;
/// Сколько секунд плитка поднимается на место и на сколько позже предыдущего ряда начинает.
const RISE: f32 = 0.34;
const ROW_LAG: f32 = 0.035;
const COLUMN_LAG: f32 = 0.010;
/// Сколько секунд исчезает плитка, не подошедшая под запрос.
const FALL: f32 = 0.14;
const CONFIRM_TIME: Duration = Duration::from_secs(4);
/// Двойной щелчок не должен сразу подтверждать выключение.
const CONFIRM_DELAY: Duration = Duration::from_millis(350);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Power {
    Sleep,
    Restart,
    Shutdown,
}

impl Power {
    const ALL: [Power; 3] = [Power::Sleep, Power::Restart, Power::Shutdown];

    fn question(self) -> &'static str {
        match self {
            Power::Sleep => "Sleep now?",
            Power::Restart => "Restart now?",
            Power::Shutdown => "Shut down now?",
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            Power::Sleep => glyph::SLEEP,
            Power::Restart => glyph::RESTART,
            Power::Shutdown => glyph::POWER,
        }
    }

    fn action(self) -> Action {
        match self {
            Power::Sleep => Action::Sleep,
            Power::Restart => Action::Restart,
            Power::Shutdown => Action::Shutdown,
        }
    }
}

fn power_area(screen: Area, i: usize, armed: Option<Power>) -> Area {
    power_place(screen, i, |k| power_width(k, armed))
}

fn power_width(k: usize, armed: Option<Power>) -> f32 {
    if armed == Some(Power::ALL[k]) { BUTTON_ARMED } else { BUTTON_H }
}

/// Кнопки стоят справа налево, поэтому широкая сдвигает только те, что левее неё.
fn power_place(screen: Area, i: usize, width: impl Fn(usize) -> f32) -> Area {
    let right = screen.w - EDGE - (i + 1..Power::ALL.len()).map(|k| width(k) + 10.0).sum::<f32>();
    Area::new(right - width(i), screen.h - EDGE - BUTTON_H, width(i), BUTTON_H)
}

/// То же, но без полосы внизу под значками часов и трея: поверх полноэкранного лаунчера они видны всегда.
fn footing(ctx: &Ctx) -> Area {
    let a = area(ctx);
    if config(ctx).view != View::Full || !ctx.preset.replaces_taskbar() || ctx.preset.bar.is_some() {
        return a;
    }
    let raise = (status::lift(ctx) + status::height(ctx) + 8.0 - EDGE).max(0.0);
    Area::new(a.x, a.y, a.w, a.h - raise)
}

/// Размеры сетки под конкретный экран.
#[derive(Debug, Clone, Copy)]
struct Grid {
    columns: usize,
    rows: usize,
    icon: f32,
    cell_w: f32,
    cell_h: f32,
    left: f32,
    top: f32,
    search: Area,
}

fn cell_width(c: &Config) -> f32 {
    (c.icon_size + 82.0).max(128.0)
}

fn cell_height(c: &Config) -> f32 {
    c.icon_size + if c.labels { 62.0 } else { 34.0 }
}

const HEAD: f32 = SEARCH_H + 24.0 + 2.0 * HEADER_H;
const FOOT: f32 = DOTS_H + BUTTON_H + EDGE + 8.0;

/// Лаунчер с началом в (0, 0): весь экран или окно по размеру сетки.
fn area(ctx: &Ctx) -> Area {
    let (c, s) = (config(ctx), ctx.screen);
    if c.view == View::Full {
        return s;
    }
    let body = HEAD + FOOT + c.rows as f32 * cell_height(c);
    // Сетка оставляет сверху 28 px или 5.5% высоты.
    let h = (body + 28.0).max(body / 0.945).ceil() + 1.0;
    let w = c.columns as f32 * cell_width(c) + 120.0;
    Area::new(0.0, 0.0, w.min(s.w - 80.0).max(560.0).floor(), h.min(s.h - 80.0).floor())
}

impl Grid {
    fn new(screen: Area, c: &Config) -> Self {
        let icon = c.icon_size;
        let room_w = screen.w - 120.0;
        let columns = (c.columns as usize).min((room_w / (icon + 40.0)) as usize).max(1);
        let cell_w = (room_w / columns as f32).min(cell_width(c));
        let cell_h = cell_height(c);

        let margin = (screen.h * 0.055).max(28.0);
        let room_h = screen.h - margin - HEAD - FOOT;
        let rows = (c.rows as usize).min((room_h / cell_h) as usize).max(1);
        // На высоком экране сдвигаем всё ближе к середине.
        let search_y = margin + ((room_h - rows as f32 * cell_h) / 3.0).max(0.0);

        let search_w = 440.0_f32.min(screen.w - 40.0);
        Self {
            columns,
            rows,
            icon,
            cell_w,
            cell_h,
            left: (screen.w - columns as f32 * cell_w) / 2.0,
            top: search_y + SEARCH_H + 24.0,
            search: Area::new((screen.w - search_w) / 2.0, search_y, search_w, SEARCH_H),
        }
    }

    fn bottom(&self) -> f32 {
        self.top + 2.0 * HEADER_H + self.rows as f32 * self.cell_h
    }
}

/// Ряд плиток: отрезок списка `items` и место на странице.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Row {
    page: usize,
    start: usize,
    len: usize,
    header: Option<&'static str>,
    /// Смещение плиток от верха сетки.
    y: f32,
}

/// Раскладка списка по страницам. Первые `pinned` элементов — отдельный ряд на первой странице.
fn paginate(total: usize, pinned: usize, title: &'static str, g: &Grid) -> Vec<Row> {
    let mut out = Vec::new();
    let (mut page, mut line, mut y, mut start) = (0, 0, 0.0, 0);
    if pinned > 0 {
        out.push(Row { page, start: 0, len: pinned, header: Some("Pinned"), y: HEADER_H });
        (line, y, start) = (1, HEADER_H + g.cell_h, pinned);
    }
    let mut first = true;
    while start < total {
        if line >= g.rows {
            (page, line, y, first) = (page + 1, 0, 0.0, true);
        }
        let header = first.then_some(title);
        if first {
            y += HEADER_H;
            first = false;
        }
        let len = g.columns.min(total - start);
        out.push(Row { page, start, len, header, y });
        (line, y, start) = (line + 1, y + g.cell_h, start + len);
    }
    out
}

fn tile(g: &Grid, row: &Row, column: usize) -> Area {
    Area::new(g.left + column as f32 * g.cell_w, g.top + row.y, g.cell_w, g.cell_h)
}

fn page_count(rows: &[Row]) -> usize {
    rows.last().map_or(1, |r| r.page + 1)
}

fn dot_area(screen: Area, g: &Grid, pages: usize, i: usize) -> Area {
    let left = (screen.w - pages as f32 * DOT_STEP) / 2.0;
    Area::new(left + i as f32 * DOT_STEP, g.bottom() + 6.0, DOT_STEP, DOT_STEP)
}

/// Индексы приложений для верхнего ряда: из пресета, а если там пусто — самые запускаемые.
fn favourites(apps: &Apps, names: &[String], limit: usize) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    if names.is_empty() {
        let launches = |i: usize| apps.launches.get(&apps.list[i].id).copied().unwrap_or(0);
        out.extend((0..apps.list.len()).filter(|&i| launches(i) > 0));
        out.sort_by_key(|&i| std::cmp::Reverse(launches(i)));
    } else {
        for name in names {
            let low = name.to_lowercase();
            if let Some(i) = apps.list.iter().position(|a| a.name.to_lowercase() == low) {
                if !out.contains(&i) {
                    out.push(i);
                }
            }
        }
    }
    out.truncate(limit);
    out
}

fn config<'a>(ctx: &Ctx<'a>) -> &'a Config {
    ctx.preset.launcher.as_ref().expect("блок создаётся только при наличии секции")
}

/// От чего зависит готовый фон.
type SceneKey = (u64, Palette, f32, Style, View);

#[derive(Default)]
pub struct Launcher {
    query: Query,
    /// Индексы в `apps.list` в порядке показа.
    items: Vec<usize>,
    pinned: usize,
    selected: usize,
    /// Выделение видно, только когда им пользуются.
    touched: bool,
    /// Для какого числа приложений построен `items`.
    known: usize,
    /// Готовый фон: дорого рисовать его на каждое движение.
    scene: Option<(SceneKey, Pixmap)>,
    wheel: f32,
    cursor: Option<(f32, f32)>,
    hover_power: Option<usize>,
    armed: Option<(Power, Instant)>,
    seen: Option<(Palette, Area)>,
    /// Сколько секунд открыт.
    age: f32,
    /// Видимая страница; пока листается — дробная.
    at: Spring,
    /// Плитка, на которой держат кнопку мыши.
    down: Option<usize>,
    /// Щелчок, который закрыл меню Windows, больше ничего не делает.
    eat: bool,
    /// Плитки последнего кадра: приложение и место.
    shown: Vec<(usize, Area)>,
    /// Не подошедшие под новый запрос: ещё исчезают.
    gone: Vec<(usize, Area, f32)>,
    /// Запрос только что сменился: новые плитки проявляются.
    fresh: bool,
    moves: Tweens,
}

impl Launcher {
    fn refresh(&mut self, ctx: &Ctx) {
        let apps = ctx.apps;
        self.known = apps.list.len();
        if self.query.text.trim().is_empty() {
            let columns = Grid::new(footing(ctx), config(ctx)).columns;
            self.items = favourites(apps, &config(ctx).pinned, columns);
            self.pinned = self.items.len();
            self.items.extend(0..apps.list.len());
        } else {
            let entries = apps.list.iter().map(|a| (a.name.as_str(), apps.launches.get(&a.id).copied().unwrap_or(0)));
            self.items = search::rank(entries, &self.query.text);
            self.pinned = 0;
        }
        self.selected = 0;
        self.touched = !self.query.text.trim().is_empty();
        (self.at, self.down) = (Spring::default(), None);
    }

    /// Запрос изменился: подходящие плитки переедут на новые места.
    fn search(&mut self, ctx: &Ctx) {
        self.refresh(ctx);
        self.fresh = true;
        self.gone = self.shown.iter().map(|&(app, a)| (app, a, 1.0)).collect();
    }

    /// Листает страницы, поднимает плитки, гасит лишние. true — нужен следующий кадр.
    fn advance(&mut self, ctx: &Ctx) -> bool {
        let step = ctx.info.step;
        let g = Grid::new(footing(ctx), config(ctx));
        let page = self.page(&self.rows(&g)) as f32;
        let mut busy = self.moves.busy() || !self.gone.is_empty() || self.age < self.settled(&g);
        self.age = if step > 0.0 { self.age + step } else { self.settled(&g) };
        self.gone.retain_mut(|(.., left)| {
            *left -= if step > 0.0 { step / FALL } else { 1.0 };
            *left > 0.0
        });
        // Издалека пролетать все страницы незачем: начинаем с соседней.
        if (self.at.at - page).abs() > 1.0 {
            self.at.at = page + (self.at.at - page).signum();
        }
        busy |= self.at.follow(page, step, 0.30, ctx.preset.motion.bounce * 0.4, 0.002);
        busy
    }

    /// Когда последняя плитка встанет на место.
    fn settled(&self, g: &Grid) -> f32 {
        RISE + g.rows as f32 * ROW_LAG + g.columns as f32 * COLUMN_LAG
    }

    fn rows(&self, g: &Grid) -> Vec<Row> {
        let title = if self.query.text.trim().is_empty() { "All apps" } else { "Search results" };
        paginate(self.items.len(), self.pinned, title, g)
    }

    fn row_of(&self, rows: &[Row]) -> usize {
        rows.iter().position(|r| self.selected < r.start + r.len).unwrap_or(0)
    }

    fn page(&self, rows: &[Row]) -> usize {
        rows.get(self.row_of(rows)).map_or(0, |r| r.page)
    }

    fn go_to_page(&mut self, rows: &[Row], page: usize) {
        if let Some(r) = rows.iter().find(|r| r.page == page.min(page_count(rows) - 1)) {
            if r.page != self.page(rows) {
                self.selected = r.start;
            }
        }
    }

    fn vertical(&mut self, rows: &[Row], down: bool) {
        let at = self.row_of(rows);
        let target = if down { rows.get(at + 1) } else { at.checked_sub(1).and_then(|i| rows.get(i)) };
        if let (Some(from), Some(to)) = (rows.get(at), target) {
            self.selected = to.start + (self.selected - from.start).min(to.len - 1);
        }
    }

    fn tile_at(&self, g: &Grid, rows: &[Row], x: f32, y: f32) -> Option<usize> {
        let page = self.page(rows);
        rows.iter()
            .filter(|r| r.page == page)
            .find_map(|r| (0..r.len).find(|&k| tile(g, r, k).contains(x, y)).map(|k| r.start + k))
    }

    /// Просит недостающие иконки. true — какие-то загрузились.
    fn load_icons(&self, ctx: &Ctx) -> bool {
        let g = Grid::new(footing(ctx), config(ctx));
        let (rows, pixels) = (self.rows(&g), g.icon * ctx.info.scale);
        let page = self.page(&rows);
        // Соседние страницы готовим заранее: иначе листались бы пустые плитки.
        let near = [Some(page), Some(page + 1), page.checked_sub(1)];
        let tiles = near.into_iter().flatten().flat_map(|p| rows.iter().filter(move |r| r.page == p)).flat_map(|r| &self.items[r.start..r.start + r.len]);
        let missing: Vec<String> =
            tiles.filter_map(|&i| ctx.apps.list.get(i)).filter(|a| !ctx.apps.has(&a.id, pixels)).map(|a| a.id.clone()).collect();
        !missing.is_empty() && ctx.apps.want(missing, pixels)
    }

    fn launch(&self, ctx: &Ctx, index: usize) -> Action {
        self.items
            .get(index)
            .and_then(|&i| ctx.apps.list.get(i))
            .map_or(Action::None, |a| Action::Launch(a.id.clone()))
    }

    fn click(&mut self, ctx: &Ctx, x: f32, y: f32) -> Action {
        let g = Grid::new(footing(ctx), config(ctx));
        let rows = self.rows(&g);
        let armed = self.armed.take();
        if let Some(i) = (0..Power::ALL.len()).find(|&i| power_area(footing(ctx), i, armed.map(|(p, _)| p)).contains(x, y)) {
            let power = Power::ALL[i];
            match armed {
                Some((p, since)) if p == power && since.elapsed() < CONFIRM_TIME => {
                    if since.elapsed() >= CONFIRM_DELAY {
                        return power.action();
                    }
                    self.armed = armed;
                }
                _ => self.armed = Some((power, Instant::now())),
            }
            return Action::None;
        }
        if let Some(index) = self.tile_at(&g, &rows, x, y) {
            return self.launch(ctx, index);
        }
        let pages = page_count(&rows);
        if pages > 1 && pages <= MAX_DOTS {
            if let Some(p) = (0..pages).find(|&p| dot_area(area(ctx), &g, pages, p).contains(x, y)) {
                self.go_to_page(&rows, p);
                return Action::None;
            }
        }
        if g.search.contains(x, y) {
            return Action::None;
        }
        if config(ctx).view == View::Window {
            return Action::None;
        }
        Action::Close
    }

    fn draw_search(&self, pal: Palette, cv: &mut Canvas, g: &Grid) {
        let a = g.search;
        if luminance(pal.text) < 0.4 {
            // Светлая тема: белая строка вместо затемнённой.
            cv.gradient(a, a.h / 2.0, (Rgb(255, 255, 255), 0.62), (Rgb(255, 255, 255), 0.42));
        } else {
            cv.gradient(a, a.h / 2.0, (pal.text, 0.15), (pal.text, 0.08));
        }
        cv.border(a, a.h / 2.0, pal.text, 0.30, 0.10);
        let cy = a.y + a.h / 2.0;
        cv.glyph(glyph::SEARCH, a.x + 24.0, cy, 16.0, pal.text, 0.75);

        let (x, baseline) = (a.x + 46.0, cy + 5.5);
        let caret = |cv: &mut Canvas, at: f32| cv.rect(Area::new(at, cy - 9.0, 1.5, 18.0), 0.75, pal.accent, 1.0);
        if self.query.text.is_empty() {
            caret(cv, x);
            cv.text("Search apps", x + 5.0, baseline, 15.0, Weight::Regular, pal.text, 0.55);
        } else {
            // Длинный запрос показываем с конца: там курсор.
            let mut shown = self.query.text.as_str();
            while cv.width(Weight::Regular, shown, 15.0) > a.w - 72.0 {
                let mut chars = shown.chars();
                chars.next();
                shown = chars.as_str();
            }
            let end = x + cv.width(Weight::Regular, shown, 15.0);
            let all = self.moves.lit("all", self.query.all);
            cv.rect(Area::new(x - 3.0, cy - 11.0, end - x + 6.0, 22.0), 5.0, pal.accent, 0.38 * all);
            cv.text(shown, x, baseline, 15.0, Weight::Regular, pal.text, 1.0);
            let at = self.moves.from("caret", x, end + 1.5, 0.035, 0.3);
            if !self.query.all {
                caret(cv, at);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_tile(&self, ctx: &Ctx, pal: Palette, cv: &mut Canvas, g: &Grid, area: Area, app: usize, grow: f32) {
        let Some(app) = ctx.apps.list.get(app) else { return };
        let icon = Area::new((area.x + (area.w - g.icon) / 2.0).round(), (area.y + 11.0).round(), g.icon, g.icon);
        // Иконка проявляется, когда загрузится.
        let ready = ctx.apps.ready(&app.id);
        let shown = self.moves.to((&app.id, "icon"), if ready.is_some() { 1.0 } else { 0.0 }, 0.07, 0.01);
        if let Some(image) = ready.as_ref().map(Option::as_deref) {
            let place = icon.inset(-grow);
            if shown >= 1.0 {
                cv.app(image, &app.name, place, ctx.palette);
            } else {
                cv.layer(place.inset(-8.0), (0.0, 0.0), shown, |cv| cv.app(image, &app.name, place, ctx.palette));
            }
        }
        if !config(ctx).labels {
            return;
        }
        let name = cv.fit(Weight::Regular, &app.name, 13.0, area.w - 18.0);
        let w = cv.width(Weight::Regular, &name, 13.0);
        cv.text(&name, area.x + (area.w - w) / 2.0, icon.y + g.icon + 26.0, 13.0, Weight::Regular, pal.text, 0.95);
    }

    /// Страница `page`, сдвинутая на `dx` и проступившая на `alpha`. Возвращает плитки, если страница текущая.
    #[allow(clippy::too_many_arguments)]
    fn draw_page(&self, ctx: &Ctx, pal: Palette, cv: &mut Canvas, g: &Grid, rows: &[Row], page: usize, (dx, alpha): (f32, f32)) -> Vec<(usize, Area)> {
        let (m, c) = (&self.moves, config(ctx));
        let bounce = ctx.preset.motion.bounce;
        let here = page == self.page(rows);
        let mut tiles = Vec::new();
        if here {
            let row = rows.get(self.row_of(rows)).filter(|_| self.touched);
            let power = m.lit("selection", row.is_some()) * alpha;
            if let Some(a) = row.map(|r| tile(g, r, self.selected - r.start)).filter(|_| power > 0.0) {
                // Подсветка переезжает к выбранной плитке.
                let (x, y) = (m.spring("selection x", a.x, 0.22, bounce * 0.6, 0.3), m.spring("selection y", a.y, 0.22, bounce * 0.6, 0.3));
                let back = Area::new(x + 6.0 + dx, y + 1.0, a.w - 12.0, a.h - 6.0);
                cv.gradient(back, 20.0, (pal.text, 0.15 * power), (pal.text, 0.07 * power));
                cv.border(back, 20.0, pal.text, 0.22 * power, 0.06 * power);
            }
        }
        for (line, r) in rows.iter().filter(|r| r.page == page).enumerate() {
            let reveal = |column: usize| motion::out((self.age - line as f32 * ROW_LAG - column as f32 * COLUMN_LAG) / RISE);
            if let Some(header) = r.header {
                // Без списка в пресете верхний ряд собран по числу запусков.
                let often = r.start == 0 && self.pinned > 0 && c.pinned.is_empty();
                let header = if often { "Most used" } else { header };
                let t = reveal(0);
                cv.text(header, g.left + (g.cell_w - g.icon) / 2.0 + dx, g.top + r.y - 12.0 + 26.0 * (1.0 - t), 14.0, Weight::Bold, pal.text, 0.9 * t * alpha);
            }
            for k in 0..r.len {
                let Some(&app) = self.items.get(r.start + k) else { continue };
                let (mut a, mut part, mut grow) = (tile(g, r, k), alpha * reveal(k), 0.0);
                if here {
                    let key = (app, r.start < self.pinned);
                    let index = r.start + k;
                    a.x = m.spring((key, "x"), a.x, 0.30, bounce * 0.5, 0.3);
                    a.y = m.spring((key, "y"), a.y, 0.30, bounce * 0.5, 0.3);
                    part *= m.from((key, "new"), if self.fresh { 0.0 } else { 1.0 }, 1.0, 0.07, 0.01);
                    grow = 3.0 * m.lit((key, "hot"), self.touched && index == self.selected) - 5.0 * m.lit((key, "down"), self.down == Some(index));
                    tiles.push((app, a));
                }
                let dy = 26.0 * (1.0 - reveal(k));
                if part >= 0.995 && dx.abs() < 0.5 {
                    self.draw_tile(ctx, pal, cv, g, a, app, grow);
                } else {
                    cv.layer(a, (dx, dy), part, |cv| self.draw_tile(ctx, pal, cv, g, a, app, grow));
                }
            }
        }
        tiles
    }

    fn draw_footer(&self, ctx: &Ctx, pal: Palette, cv: &mut Canvas, g: &Grid, rows: &[Row]) {
        let pages = page_count(rows);
        let current = self.page(rows);
        if pages > MAX_DOTS {
            let text = format!("{} / {pages}", current + 1);
            let w = cv.width(Weight::Regular, &text, 13.0);
            cv.text(&text, (area(ctx).w - w) / 2.0, g.bottom() + 21.0, 13.0, Weight::Regular, pal.muted, 1.0);
        } else if pages > 1 {
            for p in 0..pages {
                let (cx, cy) = dot_area(area(ctx), g, pages, p).center();
                // Точка перетекает к соседней вместе со страницей.
                let near = (1.0 - (p as f32 - self.at.at).abs()).max(0.0);
                let w = 8.0 + 8.0 * near;
                cv.rect(Area::new(cx - w / 2.0, cy - 4.0, w, 8.0), 4.0, pal.text, 0.35 + 0.65 * near);
            }
        }

        // Кто вошёл.
        let user = std::env::var("USERNAME").unwrap_or_default();
        let cy = footing(ctx).h - EDGE - BUTTON_H / 2.0;
        let face = Area::new(EDGE, cy - 20.0, 40.0, 40.0);
        cv.gradient(face, 20.0, (pal.accent, 0.75), (pal.accent, 0.35));
        cv.border(face, 20.0, pal.text, 0.35, 0.08);
        let letter: String = user.chars().take(1).flat_map(char::to_uppercase).collect();
        cv.centered(&letter, face.center().0, cy, 16.0, Weight::Bold, pal.text, 1.0);
        cv.text(&user, face.x + 52.0, cy + 5.0, 14.0, Weight::Regular, pal.text, 1.0);

        let armed = self.armed.map(|(p, _)| p);
        let width = |k: usize| self.moves.to(("power", k), power_width(k, armed), 0.07, 0.3);
        for (i, power) in Power::ALL.into_iter().enumerate() {
            let a = power_place(footing(ctx), i, width);
            let (cx, cy) = a.center();
            let grown = ((a.w - BUTTON_H) / (BUTTON_ARMED - BUTTON_H)).clamp(0.0, 1.0);
            let lit = 0.11 + 0.13 * self.moves.lit(("hot", i), self.hover_power == Some(i));
            cv.gradient(a, a.h / 2.0, (pal.text, motion::mix(lit, 0.95, grown)), (pal.text, motion::mix(lit * 0.6, 0.95, grown)));
            cv.border(a, a.h / 2.0, pal.text, 0.26 * (1.0 - grown), 0.07 * (1.0 - grown));
            cv.glyph(power.glyph(), cx, cy, 17.0, pal.text, 0.95 * (1.0 - 2.0 * grown).max(0.0));
            cv.layer(a, (0.0, 0.0), 2.0 * grown - 1.0, |cv| {
                let w = cv.width(Weight::Bold, power.question(), 14.0);
                cv.text(power.question(), cx - w / 2.0, cy + 5.0, 14.0, Weight::Bold, readable(pal.text), 1.0);
            });
        }
    }
}

impl Block for Launcher {
    fn bounds(&self, ctx: &Ctx) -> Area {
        let (a, s) = (area(ctx), ctx.screen);
        Area::new(((s.w - a.w) / 2.0).round(), ((s.h - a.h) / 2.0).round(), a.w, a.h)
    }

    fn update(&mut self, ctx: &Ctx, (x, y): (f32, f32)) -> bool {
        let mut changed = false;
        let seen = Some((ctx.palette, area(ctx)));
        if self.seen != seen {
            self.seen = seen;
            changed = true;
        }
        if self.known != ctx.apps.list.len() {
            self.refresh(ctx);
            changed = true;
        }
        if self.armed.is_some_and(|(_, since)| since.elapsed() >= CONFIRM_TIME) {
            self.armed = None;
            changed = true;
        }
        // Выделение следует за мышью только когда она двигается, чтобы не мешать клавиатуре.
        if self.cursor != Some((x, y)) {
            let moved = self.cursor.replace((x, y)).is_some();
            let hover = (0..Power::ALL.len()).find(|&i| power_area(footing(ctx), i, self.armed.map(|(p, _)| p)).contains(x, y));
            changed |= std::mem::replace(&mut self.hover_power, hover) != hover;
            // Под открытым меню выделение не бегает.
            if moved && !ctx.apps.menus.open() {
                let g = Grid::new(footing(ctx), config(ctx));
                if let Some(i) = self.tile_at(&g, &self.rows(&g), x, y) {
                    changed |= std::mem::replace(&mut self.selected, i) != i || !self.touched;
                    self.touched = true;
                }
            }
        }
        changed | self.load_icons(ctx) | self.advance(ctx)
    }

    fn rest(&mut self) {
        self.scene = None;
    }

    fn draw(&mut self, ctx: &Ctx, cv: &mut Canvas) {
        let (pal, c) = (ctx.palette, config(ctx));
        let window = c.view == View::Window;
        if window {
            cv.opaque();
        }
        let key = (cv.backdrop_id(), pal, c.opacity, cv.style(), c.view);
        match &self.scene {
            Some((ready, pm)) if *ready == key && pm.data().len() == cv.pm.data().len() => {
                cv.pm.data_mut().copy_from_slice(pm.data());
            }
            _ => {
                if window {
                    cv.glass(area(ctx), 26.0, pal, c.opacity);
                } else {
                    cv.scene(area(ctx), pal, c.opacity);
                }
                self.scene = Some((key, cv.pm.clone()));
            }
        }

        self.moves.begin(ctx.info.step);
        let g = Grid::new(footing(ctx), c);
        let rows = self.rows(&g);
        let pal = if window { cv.ink(area(ctx), pal, c.opacity) } else { cv.scene_ink(area(ctx), pal, c.opacity) };
        self.draw_search(pal, cv, &g);

        let mut tiles = Vec::new();
        let (from, to) = (self.at.at.floor(), self.at.at.ceil());
        for p in [from, to].into_iter().take(if from == to { 1 } else { 2 }).filter(|p| *p >= 0.0) {
            let off = p - self.at.at;
            tiles.extend(self.draw_page(ctx, pal, cv, &g, &rows, p as usize, (off * area(ctx).w * 0.45, 1.0 - off.abs())));
        }
        self.gone.retain(|(app, ..)| !tiles.iter().any(|(t, _)| t == app));
        for &(app, a, left) in &self.gone {
            cv.layer(a, (0.0, 0.0), left, |cv| self.draw_tile(ctx, pal, cv, &g, a, app, -10.0 * (1.0 - left)));
        }
        (self.shown, self.fresh) = (tiles, false);
        if rows.is_empty() {
            let text = if ctx.apps.list.is_empty() { "Loading apps…" } else { "Nothing found" };
            let w = cv.width(Weight::Regular, text, 18.0);
            cv.text(text, (area(ctx).w - w) / 2.0, g.top + 80.0, 18.0, Weight::Regular, pal.muted, 1.0);
        }
        self.draw_footer(ctx, pal, cv, &g, &rows);
    }

    fn event(&mut self, ctx: &Ctx, event: Event) -> Action {
        if self.known != ctx.apps.list.len() {
            self.refresh(ctx);
        }
        if matches!(event, Event::Press { .. }) {
            self.eat &= ctx.apps.menus.just_open();
        }
        if self.eat && matches!(event, Event::Press { .. } | Event::Click { .. }) {
            self.eat = matches!(event, Event::Press { .. });
            return Action::None;
        }
        if let Event::Press { x, y } = event {
            let g = Grid::new(footing(ctx), config(ctx));
            self.down = self.tile_at(&g, &self.rows(&g), x, y);
        }
        if matches!(event, Event::Press { .. } | Event::Drag { .. }) {
            return Action::None;
        }
        self.down = None;
        if !matches!(event, Event::Click { .. }) {
            self.armed = None;
        }
        let g = Grid::new(footing(ctx), config(ctx));
        match event {
            Event::Opened => {
                self.query.clear();
                (self.armed, self.cursor, self.hover_power, self.wheel, self.seen) = (None, None, None, 0.0, None);
                (self.age, self.moves, self.fresh) = (0.0, Tweens::default(), false);
                self.shown.clear();
                self.gone.clear();
                self.eat = false;
                self.refresh(ctx);
                // Уже кешированные иконки попадут в первый же кадр.
                self.load_icons(ctx);
            }
            Event::Click { x, y } => {
                self.query.all = false;
                return self.click(ctx, x, y);
            }
            Event::Right { x, y } => {
                if let Some(index) = self.tile_at(&g, &self.rows(&g), x, y) {
                    (self.selected, self.touched, self.eat) = (index, true, true);
                    if let Some(app) = self.items.get(index).and_then(|&i| ctx.apps.list.get(i)) {
                        return Action::Menu(app.id.clone());
                    }
                }
            }
            Event::Press { .. } | Event::Drag { .. } | Event::Select(_) => {}
            Event::Wheel { delta } => {
                self.wheel += delta;
                let steps = self.wheel.trunc();
                self.wheel -= steps;
                if steps != 0.0 {
                    let rows = self.rows(&g);
                    let target = (self.page(&rows) as i64 - steps as i64).max(0) as usize;
                    self.go_to_page(&rows, target);
                }
            }
            Event::Char(c) => {
                if !(c.is_whitespace() && (self.query.text.is_empty() || self.query.all)) {
                    self.query.insert(c.encode_utf8(&mut [0; 4]));
                    self.search(ctx);
                }
            }
            Event::Key(key) => {
                if let Some(changed) = self.query.key(key) {
                    if changed {
                        self.search(ctx);
                    }
                    return Action::None;
                }
                let rows = self.rows(&g);
                let last = self.items.len().saturating_sub(1);
                match key {
                    Key::Escape => return Action::Close,
                    Key::Enter if self.touched => return self.launch(ctx, self.selected),
                    Key::Enter => {}
                    // Первое нажатие только показывает выделение.
                    Key::Left | Key::Right | Key::Tab | Key::Up | Key::Down if !self.touched => self.touched = true,
                    Key::Left => self.selected = self.selected.saturating_sub(1),
                    Key::Right | Key::Tab => self.selected = (self.selected + 1).min(last),
                    Key::Up => self.vertical(&rows, false),
                    Key::Down => self.vertical(&rows, true),
                    Key::PageUp => self.go_to_page(&rows, self.page(&rows).saturating_sub(1)),
                    Key::PageDown => self.go_to_page(&rows, self.page(&rows) + 1),
                    _ => {}
                }
            }
        }
        Action::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::App;
    use crate::block::Info;
    use crate::preset::Preset;

    const SMALL: Area = Area { x: 0.0, y: 0.0, w: 1366.0, h: 768.0 };
    const FULL: Area = Area { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };

    fn apps(n: usize) -> Apps {
        let mut a = Apps::default();
        a.list = (0..n).map(|i| App { name: format!("App {i:03}"), id: format!("test-{i}") }).collect();
        a
    }

    fn with_ctx(apps: &Apps, f: impl FnOnce(&Ctx)) {
        let preset = Preset { launcher: Some(Config::default()), ..Default::default() };
        let info = Info::default();
        f(&Ctx { screen: FULL, info: &info, palette: Palette::default(), preset: &preset, apps, fonts: &crate::draw::Fonts::load().unwrap() });
    }

    /// Открытый лаунчер без загрузки настоящих иконок.
    fn opened(ctx: &Ctx) -> Launcher {
        let mut l = Launcher::default();
        l.refresh(ctx);
        l
    }

    #[test]
    fn the_bottom_row_stays_above_the_tray_panel() {
        let fonts = crate::draw::Fonts::load().unwrap();
        let (apps, info) = (Apps::default(), Info::default());
        let dock = crate::preset::Dock { replace_taskbar: true, ..Default::default() };
        let preset = Preset { launcher: Some(Config::default()), dock: Some(dock), ..Default::default() };
        for screen in [SMALL, FULL] {
            let ctx = Ctx { screen, info: &info, palette: Palette::default(), preset: &preset, apps: &apps, fonts: &fonts };
            let panel = screen.h - status::lift(&ctx) - status::height(&ctx);
            let button = power_area(footing(&ctx), 0, None);
            assert!(button.y + button.h <= panel - 8.0 + 0.01, "{button:?} {panel}");
            let g = Grid::new(footing(&ctx), &Config::default());
            assert!(g.bottom() + DOTS_H <= button.y, "{screen:?}");
        }
    }

    #[test]
    fn everything_fits_on_screen() {
        for screen in [SMALL, FULL] {
            for (columns, rows, icon_size) in [(8, 4, 48.0), (12, 8, 96.0), (3, 2, 24.0), (12, 8, 24.0)] {
                let g = Grid::new(screen, &Config { columns, rows, icon_size, ..Config::default() });
                assert!(g.left >= 0.0 && g.search.y >= 0.0);
                assert!(g.left + g.columns as f32 * g.cell_w <= screen.w);
                assert!(g.bottom() + DOTS_H <= power_area(screen, 0, None).y, "{screen:?} {columns}x{rows} {icon_size}");
                for r in paginate(500, g.columns, "x", &g) {
                    assert!(tile(&g, &r, r.len - 1).y + g.cell_h <= g.bottom() + 0.5);
                }
            }
        }
        assert_eq!(Grid::new(SMALL, &Config::default()).rows, 3);
        assert_eq!(Grid::new(FULL, &Config::default()).rows, 5);
    }

    #[test]
    fn window_view_fits_its_grid() {
        let a = apps(100);
        let (info, fonts) = (Info::default(), crate::draw::Fonts::load().unwrap());
        for screen in [SMALL, FULL] {
            for (columns, rows, icon_size, labels) in [(6, 3, 48.0, true), (3, 2, 24.0, false), (12, 8, 96.0, true)] {
                let config = Config { view: View::Window, columns, rows, icon_size, labels, ..Config::default() };
                let preset = Preset { launcher: Some(config.clone()), ..Default::default() };
                let ctx = Ctx { screen, info: &info, palette: Palette::default(), preset: &preset, apps: &a, fonts: &fonts };
                let own = area(&ctx);
                let g = Grid::new(own, &config);
                let b = Launcher::default().bounds(&ctx);
                assert!(b.x >= 0.0 && b.y >= 0.0 && b.x + b.w <= screen.w && b.y + b.h <= screen.h);
                assert!(g.search.y >= 0.0 && g.left >= 0.0 && g.bottom() + DOTS_H <= power_area(own, 0, None).y);
                if columns < 12 {
                    assert_eq!((g.columns, g.rows), (columns as usize, rows as usize), "{screen:?}");
                }
            }
        }
    }

    #[test]
    fn pages_cover_every_item_once() {
        let g = Grid::new(FULL, &Config::default());
        for (total, pinned) in [(0, 0), (5, 0), (200, 8), (3, 3)] {
            let rows = paginate(total, pinned, "x", &g);
            assert_eq!(rows.iter().map(|r| r.len).sum::<usize>(), total);
            assert!(rows.windows(2).all(|w| w[0].start + w[0].len == w[1].start));
            for p in 0..page_count(&rows) {
                assert!(rows.iter().filter(|r| r.page == p).count() <= g.rows);
            }
        }
    }

    #[test]
    fn pinned_from_preset_or_from_launches() {
        let mut a = apps(10);
        assert!(favourites(&a, &[], 8).is_empty());
        a.launches.insert("test-7".into(), 3);
        a.launches.insert("test-2".into(), 9);
        assert_eq!(favourites(&a, &[], 8), [2, 7]);
        assert_eq!(favourites(&a, &["app 004".into(), "нет такого".into()], 8), [4]);
    }

    #[test]
    fn keyboard_navigation_and_launch() {
        let a = apps(100);
        with_ctx(&a, |ctx| {
            let mut l = opened(ctx);
            // Пока выделения не видно, Enter ничего не запускает, а стрелка его показывает.
            assert_eq!(l.event(ctx, Event::Key(Key::Enter)), Action::None);
            l.event(ctx, Event::Key(Key::Down));
            assert_eq!(l.selected, 0);
            l.event(ctx, Event::Key(Key::Down));
            assert_eq!(l.selected, 8);
            l.event(ctx, Event::Key(Key::Right));
            assert_eq!(l.event(ctx, Event::Key(Key::Enter)), Action::Launch("test-9".into()));
            l.event(ctx, Event::Key(Key::PageDown));
            assert_eq!(l.selected, 40);
            l.event(ctx, Event::Wheel { delta: 1.0 });
            assert_eq!(l.selected, 0);
            assert_eq!(l.event(ctx, Event::Key(Key::Escape)), Action::Close);
        });
    }

    #[test]
    fn typing_and_backspace() {
        let a = apps(20);
        with_ctx(&a, |ctx| {
            let mut l = opened(ctx);
            for c in "019".chars() {
                l.event(ctx, Event::Char(c));
            }
            assert_eq!(l.event(ctx, Event::Key(Key::Enter)), Action::Launch("test-19".into()));
            l.event(ctx, Event::Key(Key::Backspace { ctrl: false }));
            assert_eq!(l.query.text, "01");
            l.event(ctx, Event::Key(Key::Backspace { ctrl: true }));
            assert_eq!((l.query.text.as_str(), l.items.len()), ("", 20));
            // Ctrl+A и буква: запрос начинается заново.
            l.event(ctx, Event::Char('1'));
            l.event(ctx, Event::Key(Key::All));
            l.event(ctx, Event::Char('7'));
            assert_eq!((l.query.text.as_str(), l.items.len()), ("7", 2));
        });
    }

    #[test]
    fn right_click_asks_for_the_windows_menu() {
        let a = apps(100);
        with_ctx(&a, |ctx| {
            let mut l = opened(ctx);
            let g = Grid::new(footing(ctx), config(ctx));
            let center = |l: &Launcher, k: usize| tile(&g, &l.rows(&g)[1], k).center();
            let ((x, y), (x2, y2)) = (center(&l, 1), center(&l, 3));
            let menu = Action::Menu("test-9".into());
            let away = [Event::Press { x: 5.0, y: 5.0 }, Event::Click { x: 5.0, y: 5.0 }];

            // Мимо плиток ничего не происходит, лаунчер остаётся.
            assert_eq!(l.event(ctx, Event::Right { x: 5.0, y: 5.0 }), Action::None);

            // Пока меню открыто, выделение на месте, а щелчок мимо закрывает только меню.
            l.update(ctx, (x, y));
            assert_eq!(l.event(ctx, Event::Right { x, y }), menu);
            a.menus.pretend(true);
            l.update(ctx, (x2, y2));
            assert_eq!(l.selected, 9);
            assert_eq!(away.map(|e| l.event(ctx, e)), [Action::None, Action::None]);
            a.menus.pretend(false);
            assert_eq!(away.map(|e| l.event(ctx, e)), [Action::None, Action::Close]);

            // До нас могло дойти только отпускание кнопки.
            l.event(ctx, Event::Right { x, y });
            assert_eq!(l.event(ctx, away[1]), Action::None);
            assert_eq!(l.event(ctx, away[1]), Action::Close);

            // Меню закрыли клавишей: следующий щелчок обычный.
            l.event(ctx, Event::Right { x, y });
            assert_eq!([Event::Press { x, y }, Event::Click { x, y }].map(|e| l.event(ctx, e)), [Action::None, Action::Launch("test-9".into())]);
        });
    }

    #[test]
    fn power_needs_second_click_and_empty_space_closes() {
        let a = apps(3);
        with_ctx(&a, |ctx| {
            let mut l = opened(ctx);
            let b = power_area(ctx.screen, 2, None);
            let click = Event::Click { x: b.x + 5.0, y: b.y + 5.0 };
            assert_eq!(l.event(ctx, click), Action::None);
            // Двойной щелчок не подтверждает.
            assert_eq!(l.event(ctx, click), Action::None);
            l.armed = l.armed.map(|(p, t)| (p, t - CONFIRM_DELAY));
            assert_eq!(l.event(ctx, click), Action::Shutdown);
            assert_eq!(l.event(ctx, Event::Click { x: 5.0, y: 5.0 }), Action::Close);
        });
    }
}
