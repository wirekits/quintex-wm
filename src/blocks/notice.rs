//! Уведомление внутри острова: значок приложения, его имя, заголовок, до двух строк текста и крестик.
//! Сколько ему быть на экране, решает остров; здесь размер, вид, места для нажатий и смена одного другим.

use std::sync::Arc;

use crate::block::{Action, Ctx};
use crate::draw::{glyph, Area, Canvas, Fonts, Weight};
use crate::icon::Icon;
use crate::motion::{self, Tweens};
use crate::notices::Notice;
use crate::palette::Palette;
use crate::preset::Island as Config;

const PAD: f32 = 14.0;
const ICON: f32 = 40.0;
/// Где начинаются надписи.
const TEXT: f32 = PAD + ICON + 13.0;
/// От угла острова до середины крестика.
const CROSS: f32 = 24.0;
/// Высота строк: имя приложения, заголовок, текст.
const APP: f32 = 15.0;
const TITLE: f32 = 19.0;
const LINE: f32 = 17.0;
const LINES: usize = 2;
/// Кегль текста.
const TYPE: f32 = 13.0;
/// За сколько секунд одно сменяется другим.
const TURN: f32 = 0.5;

/// Уведомление, готовое к рисованию.
struct Face {
    notice: Arc<Notice>,
    icon: Option<Icon>,
    lines: Vec<String>,
}

#[derive(Default)]
pub struct Card {
    now: Option<Face>,
    /// Прежнее, пока оно уезжает.
    was: Option<Face>,
    /// Очередь не пуста. Иначе `now` — то, что исчезает вместе с островом.
    on: bool,
    /// Сколько пути от прежнего к новому пройдено, 0..1.
    turn: f32,
    /// Где оно лежит; здесь же ждём нажатий.
    area: Area,
    /// Мышь на крестике.
    hover: bool,
    drawn: (usize, bool, bool),
    moves: Tweens,
}

/// Делит текст на строки не шире `max`; в последнюю попадает всё, что не вошло, с многоточием.
pub fn wrap(fonts: &Fonts, text: &str, size: f32, max: f32, most: usize) -> Vec<String> {
    let fit = |t: &str| fonts.fit(Weight::Regular, t.trim_end(), size, max);
    let fits = |t: &str| fonts.width(Weight::Regular, t.trim_end(), size) <= max;
    let mut out = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let own = rest.split('\n').next().unwrap_or(rest);
        if out.len() + 1 >= most {
            // За этой строкой есть ещё: многоточие нужно, даже если сама она вошла.
            let more = own.len() < rest.len();
            out.push(fit(&if more { format!("{}…", own.trim_end()) } else { own.to_string() }));
            break;
        }
        let mut end = 0;
        for word in own.split_inclusive(' ') {
            if fits(&own[..end + word.len()]) {
                end += word.len();
                continue;
            }
            if end == 0 {
                // Адрес или иероглифы без пробелов: рвём там, где кончилось место.
                let starts: Vec<usize> = word.char_indices().map(|(i, _)| i).chain([word.len()]).collect();
                end = starts[starts.partition_point(|i| fits(&word[..*i])).saturating_sub(1).max(1)];
            }
            break;
        }
        out.push(fit(&own[..end]));
        rest = rest[end..].trim_start();
    }
    out
}

fn width(c: &Config) -> f32 {
    c.open_width.min(400.0).max(c.width)
}

/// Высота одних надписей. У последней строки просвета снизу нет.
fn block(lines: usize) -> f32 {
    APP + TITLE + lines as f32 * LINE - 3.0
}

fn height(lines: usize) -> f32 {
    block(lines).max(ICON) + 2.0 * PAD
}

/// Место крестика: заметно больше его самого, чтобы не целиться.
fn cross(a: Area) -> Area {
    Area::new(a.x + a.w - CROSS - 16.0, a.y + CROSS - 16.0, 32.0, 32.0)
}

impl Face {
    fn new(ctx: &Ctx, c: &Config, notice: Arc<Notice>) -> Self {
        // Меряем в тех же пикселях, в каких рисуем.
        let s = ctx.info.scale.max(0.1);
        let lines = wrap(ctx.fonts, &notice.text, TYPE * s, (width(c) - TEXT - PAD - 4.0) * s, LINES);
        Self { icon: notice.icon.clone().map(Icon::new), lines, notice }
    }

    /// `t` — какая часть пути до своего места пройдена, `from` — с какой высоты едет, `waiting` — сколько ещё в очереди.
    fn draw(&self, cv: &mut Canvas, a: Area, pal: Palette, waiting: usize, (t, from, bounce): (f32, f32, f32)) {
        let a = Area { h: height(self.lines.len()), ..a };
        // Каждая строка трогается чуть позже предыдущей.
        let shift = |i: usize| from * (1.0 - motion::out(t * 1.45 - 0.15 * i as f32));
        let size = ICON * (0.72 + 0.28 * motion::back(t * 1.2, bounce));
        let (cx, cy) = (a.x + PAD + ICON / 2.0, a.y + a.h / 2.0 + shift(0) * 0.5);
        cv.app(self.icon.as_ref(), &self.notice.app, Area::new(cx - size / 2.0, cy - size / 2.0, size, size), pal);

        let (x, end) = (a.x + TEXT, cross(a).x - 2.0);
        let top = a.y + (a.h - block(self.lines.len())) / 2.0;
        let more = if waiting > 0 { format!("  ·  {waiting} more") } else { String::new() };
        let app = cv.fit(Weight::Regular, &self.notice.app, 11.5, end - x - cv.width(Weight::Regular, &more, 11.5));
        cv.text(&(app + &more), x, top + 10.5 + shift(0), 11.5, Weight::Regular, pal.muted, 1.0);
        let title = cv.fit(Weight::Bold, &self.notice.title, 14.0, end - x);
        cv.text(&title, x, top + APP + 13.5 + shift(1), 14.0, Weight::Bold, pal.text, 1.0);
        for (i, line) in self.lines.iter().enumerate() {
            cv.text(line, x, top + APP + TITLE + 12.0 + i as f32 * LINE + shift(2 + i), TYPE, Weight::Regular, pal.text, 0.8);
        }
    }
}

impl Card {
    /// Размер острова под первое в очереди уведомление; None — показывать нечего.
    pub fn size(&self, c: &Config) -> Option<(f32, f32)> {
        self.now.as_ref().filter(|_| self.on).map(|f| (width(c), height(f.lines.len())))
    }

    /// Есть что показать или ещё не убрано то, что показывали.
    pub fn waits(&self, ctx: &Ctx) -> bool {
        self.on || ctx.info.notices.first().is_some()
    }

    /// Нынешнего в очереди уже нет.
    pub fn gone(&self, ctx: &Ctx) -> bool {
        self.on && !matches!((&self.now, ctx.info.notices.first()), (Some(f), Some(n)) if Arc::ptr_eq(&f.notice, &n))
    }

    /// Нынешнее показали достаточно: его место займёт следующее.
    pub fn done(&self, ctx: &Ctx) {
        if let Some(f) = &self.now {
            ctx.info.notices.done(f.notice.id);
        }
    }

    /// Кадр. `area` — место уведомления, когда остров под него раскрыт; `cursor` — мышь в тех же координатах;
    /// `seen` — уведомление хоть немного видно. true — нужно перерисовать.
    pub fn update(&mut self, ctx: &Ctx, c: &Config, area: Area, (x, y): (f32, f32), seen: bool) -> bool {
        let step = ctx.info.step;
        let first = ctx.info.notices.first();
        let was_on = std::mem::replace(&mut self.on, first.is_some());
        // Пока остров занят другим, новое ждёт своего выхода.
        let mut moving = seen && self.turn < 1.0 && self.now.is_some();
        if step <= 0.0 {
            self.turn = 1.0;
        } else if seen {
            self.turn = (self.turn + step / TURN).min(1.0);
        }
        match first {
            Some(n) if !self.now.as_ref().is_some_and(|f| Arc::ptr_eq(&f.notice, &n)) => {
                self.was = self.now.take().filter(|_| was_on && seen && step > 0.0);
                self.now = Some(Face::new(ctx, c, n));
                (self.turn, moving) = (if step > 0.0 { 0.0 } else { 1.0 }, true);
            }
            // Последнее остаётся, пока остров не свернётся.
            None if !seen => self.now = None,
            _ => {}
        }
        if self.turn >= 1.0 {
            self.was = None;
        }
        self.area = area;
        self.hover = self.on && seen && cross(area).contains(x, y);
        let state = (ctx.info.notices.waiting(), self.on, self.hover);
        // Подсветка крестика движется только при рисовании: у невидимого она не закончилась бы никогда.
        moving | (seen && self.moves.busy()) | (std::mem::replace(&mut self.drawn, state) != state)
    }

    pub fn draw(&self, ctx: &Ctx, cv: &mut Canvas, a: Area, pal: Palette) {
        self.moves.begin(ctx.info.step);
        let Some(now) = &self.now else { return };
        let (t, waiting) = (self.turn, ctx.info.notices.waiting());
        if t >= 1.0 {
            now.draw(cv, a, pal, waiting, (1.0, 0.0, 0.0));
        } else {
            // Первое опускается вместе с краем острова. При смене прежнее уходит вверх, а новое приезжает снизу,
            // но чуть погодя: иначе надписи на миг легли бы друг на друга.
            let (mut t, mut from) = (t, -10.0);
            if let Some(was) = &self.was {
                let gone = motion::out(t * 2.6);
                let old = Area { h: height(was.lines.len()), ..a };
                cv.layer(old, (0.0, -14.0 * gone), 1.0 - gone, |cv| was.draw(cv, a, pal, waiting + 1, (1.0, 0.0, 0.0)));
                (t, from) = (((t - 0.2) / 0.8).max(0.0), 18.0);
            }
            cv.layer(a, (0.0, 0.0), motion::out(t * 1.6), |cv| now.draw(cv, a, pal, waiting, (t, from, ctx.preset.motion.bounce)));
        }
        let (cx, cy) = cross(a).center();
        let hot = self.moves.lit("cross", self.hover);
        cv.circle(cx, cy, 10.0 + 1.5 * hot, pal.text, 0.10 + 0.14 * hot);
        cv.glyph(glyph::CLOSE, cx, cy, 8.0, pal.text, 0.65 + 0.35 * hot);
    }

    /// Нажатие: крестик закрывает уведомление, остальное открывает приславшее его приложение.
    pub fn click(&self, ctx: &Ctx, x: f32, y: f32) -> Action {
        let Some(f) = self.now.as_ref().filter(|_| self.on && self.area.contains(x, y)) else { return Action::None };
        if cross(self.area).contains(x, y) {
            ctx.info.notices.dismiss(f.notice.id);
            return Action::None;
        }
        ctx.info.notices.open(f.notice.id, ctx.apps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::{App, Apps};
    use crate::block::Info;
    use crate::preset::Preset;

    const FRAME: f32 = 1.0 / 75.0;
    const AWAY: (f32, f32) = (-1e4, -1e4);

    fn notice(id: u32, text: &str) -> Notice {
        Notice { id, app: "Sample".into(), title: format!("Title {id}"), text: text.into(), icon: None }
    }

    struct Desk {
        preset: Preset,
        info: Info,
        apps: Apps,
        fonts: Fonts,
    }

    impl Desk {
        fn new() -> Self {
            let mut apps = Apps::default();
            apps.list = vec![App { name: "Quintex sample".into(), id: "quintex.sample".into() }];
            let info = Info { scale: 1.0, step: FRAME, frame: FRAME, ..Default::default() };
            Self { preset: Preset { island: Some(Config::default()), ..Default::default() }, info, apps, fonts: Fonts::load().unwrap() }
        }

        fn push(&self, id: u32, text: &str, source: &str) {
            self.info.notices.push(notice(id, text), source.into());
        }

        fn ctx(&self) -> Ctx<'_> {
            Ctx { screen: Area::new(0.0, 0.0, 1920.0, 1080.0), info: &self.info, palette: Palette::default(), preset: &self.preset, apps: &self.apps, fonts: &self.fonts }
        }

        fn config(&self) -> &Config {
            self.preset.island.as_ref().unwrap()
        }

        fn area(&self, card: &Card) -> Area {
            let (w, h) = card.size(self.config()).unwrap_or((400.0, 70.0));
            Area::new(18.0, 0.0, w, h)
        }

        fn step(&self, card: &mut Card, cursor: (f32, f32)) -> bool {
            let changed = card.update(&self.ctx(), self.config(), self.area(card), cursor, true);
            self.paint(card);
            changed
        }

        fn shown(&self) -> Option<u32> {
            self.info.notices.first().map(|n| n.id)
        }

        fn paint(&self, card: &Card) -> tiny_skia::Pixmap {
            let mut pm = tiny_skia::Pixmap::new(460, 200).unwrap();
            card.draw(&self.ctx(), &mut Canvas::new(&mut pm, 1.0, &self.fonts), self.area(card), Palette::default());
            pm
        }
    }

    #[test]
    fn long_text_is_cut_into_lines_that_fit() {
        let fonts = Fonts::load().unwrap();
        let of = |t: &str, most| wrap(&fonts, t, 13.0, 200.0, most);
        let long = "Several words that surely do not fit into one narrow line, and not even into two of them, because there are too many";
        let two = of(long, 2);
        assert!(two.len() == 2 && two[1].ends_with('…') && !two[0].ends_with('…'), "{two:?}");
        assert!(long.starts_with(&format!("{} {}", two[0], two[1].trim_end_matches('…'))), "{two:?}");
        for t in [long, "Неразрывноесловокотороенепоместитсяниводнойстрокепотомучтооноужаснодлинное и ещё", "日本語のとても長い文章です。日本語のとても長い文章です。日本語のとても長い文章です。"] {
            assert!(of(t, 2).iter().all(|l| fonts.width(Weight::Regular, l, 13.0) <= 200.0), "{:?}", of(t, 2));
        }
        assert_eq!(of("https://example.com/a/very/long/address/without/any/spaces", 2).len(), 2);
        assert_eq!(of("one\ntwo", 2), ["one", "two"]);
        // За второй строкой есть третья: это видно по многоточию.
        assert_eq!(of("one\ntwo\nthree", 2), ["one", "two…"]);
        assert!(of("", 2).is_empty() && of(" \n ", 2).is_empty());
    }

    #[test]
    fn it_fits_into_the_window_of_any_island() {
        for c in [Config::default(), Config { open_width: 360.0, width: 120.0, ..Config::default() }, Config { open_width: 360.0, width: 600.0, ..Config::default() }, Config { open_width: 900.0, ..Config::default() }] {
            assert!(width(&c) <= c.open_width.max(c.width) && height(LINES) <= c.open_height);
            let a = Area::new(0.0, 0.0, width(&c), height(0));
            let x = cross(a);
            assert!(a.contains(x.x, x.y) && a.contains(x.x + x.w - 0.1, x.y + x.h - 0.1));
        }
    }

    #[test]
    fn it_follows_the_queue_and_forgets_what_is_gone() {
        let d = Desk::new();
        let mut card = Card::default();
        assert!(!d.step(&mut card, AWAY));
        assert_eq!(card.size(d.config()), None);
        d.push(1, "Text", "");
        assert!(d.step(&mut card, AWAY));
        assert_eq!(card.size(d.config()), Some((400.0, height(1))));
        // Приехало и стоит: рисовать больше нечего, пока мышь не тронет крестик.
        for _ in 0..80 {
            d.step(&mut card, AWAY);
        }
        assert!(!d.step(&mut card, AWAY));
        let on_cross = cross(d.area(&card)).center();
        assert!(d.step(&mut card, on_cross));
        d.step(&mut card, AWAY);
        card.done(&d.ctx());
        assert!(d.step(&mut card, AWAY));
        // Остров ещё сворачивается вместе с ним, а потом чужого письма здесь не остаётся.
        assert!(d.shown().is_none() && card.size(d.config()).is_none() && card.now.is_some());
        card.update(&d.ctx(), d.config(), d.area(&card), AWAY, false);
        assert!(card.now.is_none());
        // Пришло, пока остров занят другим: появление начнётся, когда его станет видно.
        d.push(2, "Text", "");
        for _ in 0..80 {
            card.update(&d.ctx(), d.config(), d.area(&card), AWAY, false);
        }
        assert!(card.turn == 0.0 && !card.update(&d.ctx(), d.config(), d.area(&card), AWAY, false));
        assert!(d.step(&mut card, AWAY) && card.turn > 0.0);
    }

    #[test]
    fn the_next_one_replaces_the_first_smoothly() {
        let mut d = Desk::new();
        let mut card = Card::default();
        d.push(1, "Text", "");
        d.push(2, "Several words that surely do not fit into one narrow line, so the island has to grow a little", "");
        for _ in 0..60 {
            d.step(&mut card, AWAY);
        }
        assert!(card.turn == 1.0 && card.was.is_none());
        let (mut last, low) = (d.paint(&card), card.size(d.config()).unwrap().1);
        card.done(&d.ctx());
        d.step(&mut card, AWAY);
        assert!(card.was.is_some() && d.shown() == Some(2) && card.size(d.config()).unwrap().1 > low);
        let mut changes = 0;
        while card.was.is_some() {
            assert!(d.step(&mut card, AWAY) && changes < 60);
            let next = d.paint(&card);
            changes += (next.data() != last.data()) as u32;
            last = next;
        }
        assert!(changes > 15, "{changes}");
        // Без анимаций — сразу.
        d.info.step = 0.0;
        d.push(3, "Text", "");
        card.done(&d.ctx());
        d.step(&mut card, AWAY);
        assert!(card.turn == 1.0 && card.was.is_none() && card.now.as_ref().is_some_and(|f| f.notice.id == 3));
        card.done(&d.ctx());
        card.update(&d.ctx(), d.config(), d.area(&card), AWAY, false);
        assert!(card.now.is_none());
    }

    #[test]
    fn the_cross_dismisses_and_the_rest_opens() {
        let d = Desk::new();
        let mut card = Card::default();
        assert_eq!(card.click(&d.ctx(), 50.0, 50.0), Action::None);
        d.push(1, "Text", "quintex.sample");
        d.push(2, "Text", "quintex.sample");
        d.push(3, "Text", "nobody.knows.it");
        d.step(&mut card, AWAY);
        d.step(&mut card, AWAY);
        let click = |card: &Card, (x, y): (f32, f32)| card.click(&d.ctx(), x, y);
        assert_eq!((click(&card, (5.0, 5.0)), d.shown()), (Action::None, Some(1)));
        assert_eq!((click(&card, cross(d.area(&card)).center()), d.shown()), (Action::None, Some(2)));
        d.step(&mut card, AWAY);
        assert_eq!((click(&card, (100.0, 40.0)), d.shown()), (Action::Launch("quintex.sample".into()), Some(3)));
        // Приславшее открыть нечем: остаётся центр уведомлений.
        d.step(&mut card, AWAY);
        assert_eq!((click(&card, (100.0, 40.0)), d.shown()), (Action::Notifications, None));
        d.step(&mut card, AWAY);
        assert_eq!(click(&card, (100.0, 40.0)), Action::None);
    }
}
