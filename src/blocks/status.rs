//! То, что раньше жило в правом углу панели задач: трей, язык, сеть и звук, часы.
//! Отдельная плашка справа внизу; если есть верхняя панель, те же кнопки рисует она.

use crate::block::{Action, Block, Ctx, Event, Info, Network};
use crate::draw::{glyph, Area, Canvas, Weight};
use crate::motion::{Reel, Tweens};
use crate::palette::Palette;
use crate::preset::Flip;

#[derive(Debug, Clone, Copy, PartialEq, Hash)]
pub enum Item {
    Tray,
    /// Сама программа: открывает её настройки.
    App,
    Language,
    System,
    Clock,
}

/// Динамик с волнами по громкости.
pub fn speaker(volume: Option<(u32, bool)>) -> &'static str {
    match volume {
        None | Some((_, true)) | Some((0, _)) => glyph::MUTED,
        Some((1..=33, _)) => glyph::VOLUME_LOW,
        Some((34..=66, _)) => glyph::VOLUME_MIDDLE,
        Some(_) => glyph::VOLUME_HIGH,
    }
}

const PAD: f32 = 8.0;
/// Просвет между плашкой и краем экрана.
const EDGE: f32 = 8.0;

impl Item {
    pub fn action(self) -> Action {
        match self {
            Item::Tray => Action::ShowTray,
            Item::App => Action::ToggleEditor,
            Item::Language => Action::SwitchLanguage,
            Item::System => Action::QuickSettings,
            Item::Clock => Action::Notifications,
        }
    }

    pub fn width(self, info: &Info) -> f32 {
        match self {
            Item::Tray => 28.0,
            Item::App => 30.0,
            Item::Language => 32.0,
            Item::System => 54.0 + if info.battery.is_some() { 24.0 } else { 0.0 },
            // С запасом на широкую дату моноширинным шрифтом.
            Item::Clock => 88.0,
        }
    }

    pub fn draw(self, cv: &mut Canvas, a: Area, info: &Info, pal: Palette, time: (&Reel, Flip)) {
        let (cx, cy) = a.center();
        match self {
            Item::Tray => cv.glyph(glyph::UP, cx, cy, 11.0, pal.text, 0.9),
            Item::App => cv.logo(cx, cy, 19.0, pal.text, 1.0),
            Item::Language => cv.centered(&info.language, cx, cy, 12.0, Weight::Bold, pal.text, 1.0),
            Item::System => {
                let net = match info.network {
                    Network::Wifi => glyph::WIFI,
                    Network::Wired => glyph::WIRED,
                    Network::Offline => glyph::OFFLINE,
                };
                let mut icons = vec![net, speaker(info.volume)];
                if let Some((level, charging)) = info.battery {
                    // Десять значков заряда идут подряд, отдельный ряд — на зарядке.
                    let base = if charging { 0xE85A } else { 0xE850 };
                    let code = base + (level.min(100) / 10).min(9);
                    icons.push(glyph::BATTERY[(code - 0xE850) as usize]);
                }
                let step = 24.0;
                let first = cx - step * (icons.len() - 1) as f32 / 2.0;
                for (i, g) in icons.into_iter().enumerate() {
                    cv.glyph(g, first + i as f32 * step, cy, 14.0, pal.text, 0.95);
                }
            }
            Item::Clock => {
                let right = a.x + a.w - 8.0;
                let w = cv.width(Weight::Bold, &info.time, 13.0);
                cv.reel(time.0, time.1, &info.time, right - w, cy - 1.5, 13.0, Weight::Bold, pal.text, 1.0);
                let w = cv.width(Weight::Regular, &info.date, 11.0);
                cv.text(&info.date, right - w, cy + 13.0, 11.0, Weight::Regular, pal.muted, 1.0);
            }
        }
    }
}

const ITEMS: [Item; 5] = [Item::Tray, Item::App, Item::Language, Item::System, Item::Clock];

/// Ширина плашки вместе с отступом от края экрана.
pub fn occupied(info: &Info) -> f32 {
    ITEMS.iter().map(|i| i.width(info)).sum::<f32>() + 2.0 * PAD + EDGE
}

type Seen = (String, String, Network, Option<(u32, bool)>, Option<(u32, bool)>);

#[derive(Default)]
pub struct Status {
    hover: Option<Item>,
    /// На чём держат кнопку мыши.
    down: Option<Item>,
    drawn: Option<Seen>,
    /// С чем нарисовано всё остальное.
    look: Option<(Palette, Option<Item>, Option<Item>)>,
    time: Reel,
    moves: Tweens,
    melt: bool,
}

fn hits(info: &Info, h: f32) -> Vec<(Item, Area)> {
    let mut x = PAD;
    ITEMS
        .into_iter()
        .map(|i| {
            let a = Area::new(x, 5.0, i.width(info), h - 10.0);
            x += a.w;
            (i, a)
        })
        .collect()
}

pub(super) fn height(ctx: &Ctx) -> f32 {
    ctx.preset.dock.as_ref().map_or(48.0, |d| (d.height() - d.margin).min(56.0))
}

/// Поля окна под ореол: не дальше края экрана.
fn halo(ctx: &Ctx) -> f32 {
    ctx.preset.style.halo(EDGE.min(lift(ctx)))
}

/// Просвет под плашкой: она стоит по середине высоты дока.
pub(super) fn lift(ctx: &Ctx) -> f32 {
    ctx.preset.dock.as_ref().map_or(8.0, |d| d.margin + ((d.height() - d.margin - height(ctx)) / 2.0).max(0.0))
}

impl Status {
    fn at(&self, ctx: &Ctx, x: f32, y: f32) -> Option<Item> {
        let d = halo(ctx);
        hits(ctx.info, height(ctx)).into_iter().find(|(_, a)| a.contains(x - d, y - d)).map(|(i, _)| i)
    }
}

impl Block for Status {
    fn bounds(&self, ctx: &Ctx) -> Area {
        let (w, h) = (occupied(ctx.info) - EDGE, height(ctx));
        Area::new(ctx.screen.w - w - EDGE, ctx.screen.h - lift(ctx) - h, w, h).inset(-halo(ctx))
    }

    fn update(&mut self, ctx: &Ctx, (x, y): (f32, f32)) -> bool {
        self.hover = self.at(ctx, x, y);
        self.down = self.down.filter(|d| self.hover == Some(*d));
        let i = ctx.info;
        let now = (i.date.clone(), i.language.clone(), i.network, i.volume, i.battery);
        let fresh = self.drawn.as_ref() != Some(&now);
        self.melt |= fresh;
        self.drawn = Some(now);
        let look = Some((ctx.palette, self.hover, self.down));
        let changed = std::mem::replace(&mut self.look, look) != look;
        self.time.follow(&i.time, ctx.roll()) || fresh || changed || self.moves.busy()
    }

    fn melts(&mut self) -> bool {
        std::mem::take(&mut self.melt)
    }

    fn draw(&mut self, ctx: &Ctx, cv: &mut Canvas) {
        cv.shift(halo(ctx));
        self.moves.begin(ctx.info.step);
        let (w, h) = (occupied(ctx.info) - EDGE, height(ctx));
        let (radius, tint) = ctx.preset.dock.as_ref().map_or((16.0, 0.45), |d| (d.radius, d.opacity));
        let body = Area::new(0.0, 0.0, w, h);
        if ctx.preset.dock.as_ref().is_some_and(|d| d.wide) {
            // Под нами уже лежит полоса дока.
            cv.touch(body, 0.0);
        } else {
            cv.glass(body, radius, ctx.palette, tint);
        }
        let pal = cv.ink(body, ctx.palette, tint);
        for (item, a) in hits(ctx.info, h) {
            let (hot, down) = (self.moves.lit(item, self.hover == Some(item)), self.moves.lit((item, 1), self.down == Some(item)));
            // Подсветка вырастает из середины и сжимается под нажатием.
            cv.rect(a.inset(3.0 * (1.0 - hot) + 1.5 * down), 10.0, pal.text, 0.13 * hot + 0.10 * down);
            item.draw(cv, a, ctx.info, pal, (&self.time, ctx.preset.motion.digits));
        }
    }

    fn event(&mut self, ctx: &Ctx, event: Event) -> Action {
        match event {
            Event::Press { x, y } => {
                self.down = self.at(ctx, x, y);
                Action::None
            }
            Event::Click { x, y } => {
                self.down = None;
                self.at(ctx, x, y).map_or(Action::None, Item::action)
            }
            // Колесо над плашкой крутит громкость, как над значком в Windows.
            Event::Wheel { delta } if self.hover == Some(Item::System) => Action::Volume(delta > 0.0),
            _ => Action::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_fill_the_pill_without_overlap() {
        for battery in [None, Some((70, true))] {
            let info = Info { battery, ..Info::default() };
            let all = hits(&info, 48.0);
            assert!(all.windows(2).all(|w| w[0].1.x + w[0].1.w <= w[1].1.x + 0.01));
            let last = all.last().unwrap().1;
            assert!(last.x + last.w <= occupied(&info) - EDGE - PAD + 0.01);
        }
    }
}
