//! Как окна делят экран. Чистый расчёт: настоящих окон здесь нет.
//!
//! Раскладка — дерево рядов, каждый делит свою область между детьми по весам. Вес, который задал человек,
//! лежит в `Splits` под именем границы, поэтому переживает открытие и закрытие других окон.
//! Вертикальный экран считаем лежащим на боку: столбцы становятся строками, а большое окно встаёт сверху.


use std::collections::HashMap;
use std::ops::Range;

use crate::draw::Area;
use crate::preset::Tiles;

/// Доля экрана у большого окна.
const BIG: f64 = 0.55;
/// Окно мельче этой доли экрана спираль больше не режет, а берётся за самое крупное.
const SMALL: f64 = 1.0 / 16.0;
/// Столбец не уже такой доли высоты; что не поместилось, встаёт в столбцах друг под другом.
const SLIM: f64 = 0.32;
/// Окна рядом с большим не бывают шире своей высоты больше чем во столько раз.
const FLAT: f64 = 3.4;
/// Меньше такой доли пары соседей мышью не сделать.
const PINCH: f64 = 0.1;
/// Настолько далеко от окна точка ещё считается его: зазоры и отступ от края экрана.
const REACH: f32 = 96.0;

/// Имя веса. Номера окон, а не места в дереве: так чужие границы не сдвигаются, когда окон становится больше.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    /// Спираль: окно с этим номером отрезало место у другого. Доля прежнего и доля нового.
    Old(usize),
    New(usize),
    Big,
    Rest,
    Lane(usize),
    Tile(usize),
}

/// Пропорции, которые задал человек, у каждой раскладки свои.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Splits(HashMap<(usize, Key), f64>);

struct Node {
    key: Key,
    /// Вес, пока человек не задал свой.
    weight: f64,
    body: Body,
}

enum Body {
    Tile(usize),
    /// Ось, вдоль которой стоят дети, и сами дети.
    Row(usize, Vec<Node>),
}

impl Node {
    fn tile(key: Key, i: usize) -> Self {
        Self { key, weight: 1.0, body: Body::Tile(i) }
    }

    fn find(&mut self, i: usize) -> Option<&mut Node> {
        match self.body {
            Body::Tile(k) => (k == i).then_some(self),
            Body::Row(_, ref mut kids) => kids.iter_mut().find_map(|k| k.find(i)),
        }
    }

    /// Какими по счёту детьми идти от корня до окна.
    fn path(&self, i: usize) -> Option<Vec<usize>> {
        match &self.body {
            Body::Tile(k) => (*k == i).then(Vec::new),
            Body::Row(_, kids) => kids.iter().enumerate().find_map(|(j, kid)| {
                let mut path = kid.path(i)?;
                path.insert(0, j);
                Some(path)
            }),
        }
    }
}

/// Ряд; из одного ребёнка — он сам.
fn row(axis: usize, mut kids: Vec<Node>) -> Body {
    match (kids.len(), kids.pop()) {
        (1, Some(only)) => only.body,
        (_, last) => {
            kids.extend(last);
            Body::Row(axis, kids)
        }
    }
}

/// Полосы вдоль первой оси, в каждой окна друг под другом. Лишние достаются последним полосам.
fn lanes(tiles: Range<usize>, count: usize) -> Body {
    let (all, mut from) = (tiles.len(), tiles.start);
    let lane = |k| {
        let start = from;
        from += all / count + usize::from(k >= count - all % count);
        Node { key: Key::Lane(k), weight: 1.0, body: row(1, (start..from).map(|i| Node::tile(Key::Tile(i), i)).collect()) }
    };
    row(0, (0..count).map(lane).collect())
}

fn columns(count: usize, shape: [f64; 2]) -> Body {
    let most = (shape[0] / shape[1] / SLIM).clamp(1.0, 1e3) as usize;
    lanes(0..count, count.min(most))
}

fn master(count: usize, shape: [f64; 2]) -> Body {
    if count == 1 {
        return Body::Tile(0);
    }
    let rest = count - 1;
    let flat = |n: usize| shape[0] * (1.0 - BIG) / n as f64 / (shape[1] / rest.div_ceil(n) as f64) > FLAT;
    let side = (1..rest).find(|n| !flat(*n)).unwrap_or(rest);
    let big = Node { key: Key::Big, weight: BIG * 2.0, body: Body::Tile(0) };
    Body::Row(0, vec![big, Node { key: Key::Rest, weight: (1.0 - BIG) * 2.0, body: lanes(1..count, side) }])
}

/// Каждое новое окно отрезает половину у одного из прежних, остальные стоят, где стояли.
/// Направления считаются по половинам, а не по пропорциям человека: иначе раскладка прыгала бы, пока он тянет край.
fn spiral(count: usize, shape: [f64; 2]) -> Body {
    #[derive(Clone, Copy)]
    struct Spot {
        size: [f64; 2],
        /// Вдоль чего резали в прошлый раз, резали ли вдоль каждой оси и осталось ли прежнее окно после нового.
        last: usize,
        cut: [bool; 2],
        after: [bool; 2],
    }
    let mut root = Node::tile(Key::Big, 0);
    let mut spots = vec![Spot { size: shape, last: 1, cut: [false; 2], after: [false; 2] }];
    let square = |s: &Spot| s.size[0] * s.size[1];
    for new in 1..count {
        let small = shape[0] * shape[1] * SMALL * 1.001;
        let old = if square(&spots[new - 1]) > small {
            new - 1
        } else {
            (0..new).fold(0, |best, i| if square(&spots[i]) > square(&spots[best]) * 1.001 { i } else { best })
        };
        let s = &mut spots[old];
        // Направления чередуются, пока окно не вышло совсем вытянутым.
        let axis = if s.size[s.last] > s.size[1 - s.last] * 1.5 { s.last } else { 1 - s.last };
        // Закручиваемся: в следующий раз вдоль той же оси новое окно встаёт с другой стороны.
        if s.cut[axis] && s.last != axis {
            s.after[axis] = !s.after[axis];
        }
        (s.last, s.cut[axis]) = (axis, true);
        s.size[axis] /= 2.0;
        let s = *s;
        spots.push(s);
        if let Some(node) = root.find(old) {
            let mut kids = vec![Node::tile(Key::Old(new), old), Node::tile(Key::New(new), new)];
            if s.after[axis] {
                kids.reverse();
            }
            node.body = Body::Row(axis, kids);
        }
    }
    root.body
}

/// Прямоугольник в целых точках: по каждой оси начало и длина.
#[derive(Debug, Clone, Copy, Default)]
struct Slab {
    at: [i64; 2],
    size: [i64; 2],
}

impl Slab {
    /// `aside` — экран лежит на боку.
    fn of(a: Area, aside: bool) -> Self {
        // Дальше этого f32 не различает соседние точки.
        let whole = |v: f32| v.round().clamp(-16_777_216.0, 16_777_216.0) as i64;
        let line = |from: f32, len: f32| (whole(from), (whole(from + len) - whole(from)).max(0));
        let (mut x, mut y) = (line(a.x, a.w), line(a.y, a.h));
        if aside {
            std::mem::swap(&mut x, &mut y);
        }
        Self { at: [x.0, y.0], size: [x.1, y.1] }
    }

    fn area(self, aside: bool) -> Area {
        let (x, y) = if aside { (1, 0) } else { (0, 1) };
        Area::new(self.at[x] as f32, self.at[y] as f32, self.size[x] as f32, self.size[y] as f32)
    }
}

/// Делит `room` точек по весам, но не меньше `floors`; вместе они в `room` помещаются.
fn share(room: i64, weights: &[f64], floors: &[i64]) -> Vec<i64> {
    // Границы складываем в долях точки целыми числами: ошибка не копится, и место кончается точно в `room`.
    const ONE: i64 = 1 << 16;
    let mut held = vec![false; weights.len()];
    let (left, sum) = loop {
        let left = room - floors.iter().zip(&held).filter(|(_, h)| **h).map(|(f, _)| f).sum::<i64>();
        let sum: f64 = weights.iter().zip(&held).filter(|(_, h)| !**h).map(|(w, _)| w).sum();
        let tight = |i: usize| left as f64 * weights[i] < floors[i] as f64 * sum;
        let more: Vec<usize> = (0..held.len()).filter(|i| !held[*i] && tight(*i)).collect();
        if more.is_empty() {
            break (left, sum);
        }
        more.into_iter().for_each(|i| held[i] = true);
    };
    let (mut at, mut from) = (0, 0);
    let last = weights.len().saturating_sub(1);
    let line = |i: usize| {
        at += if held[i] { floors[i] * ONE } else { (left as f64 * weights[i] / sum * ONE as f64).round() as i64 };
        let to = if i == last { room } else { ((at + ONE / 2) / ONE).clamp(from, room) };
        std::mem::replace(&mut from, to).abs_diff(to) as i64
    };
    (0..weights.len()).map(line).collect()
}

struct Plan {
    root: Node,
    whole: Slab,
    aside: bool,
    gap: i64,
    kind: usize,
    /// Наименьшие размеры окон.
    least: Vec<[i64; 2]>,
}

impl Plan {
    /// `count` не ноль.
    fn new(area: Area, count: usize, kind: Tiles, gap: i32, least: &[(i32, i32)]) -> Self {
        let aside = area.h > area.w;
        let whole = Slab::of(area, aside);
        let shape = whole.size.map(|v| v.max(1) as f64);
        let body = match kind {
            Tiles::Spiral => spiral(count, shape),
            Tiles::Columns => columns(count, shape),
            Tiles::Master => master(count, shape),
        };
        let least = least.iter().map(|&(w, h)| if aside { [h, w] } else { [w, h] }.map(|v| v as i64)).collect();
        Self { root: Node { key: Key::Big, weight: 1.0, body }, whole, aside, gap: gap.max(0) as i64, kind: kind as usize, least }
    }

    /// Меньше чего узел вдоль оси не сжать; `bare` — забыть о желаниях окон, лишь бы было видно каждое.
    fn least(&self, node: &Node, axis: usize, bare: bool) -> i64 {
        match &node.body {
            Body::Tile(i) => self.least.get(*i).filter(|_| !bare).map_or(1, |l| l[axis].max(1)),
            Body::Row(along, kids) => {
                let each = kids.iter().map(|k| self.least(k, axis, bare));
                if *along == axis { each.sum::<i64>() + self.gap * (kids.len() as i64 - 1) } else { each.max().unwrap_or(1) }
            }
        }
    }

    fn weights(&self, splits: &Splits, kids: &[Node]) -> Vec<f64> {
        kids.iter().map(|k| splits.0.get(&(self.kind, k.key)).copied().unwrap_or(k.weight)).collect()
    }

    /// Зазор и длины детей ряда. Когда тесно, сначала поровну уступают окна, потом и зазоры.
    fn cut(&self, splits: &Splits, axis: usize, kids: &[Node], long: i64) -> (i64, Vec<i64>) {
        let gaps = kids.len() as i64 - 1;
        let floors = |bare| kids.iter().map(|k| self.least(k, axis, bare)).collect::<Vec<i64>>();
        let (wish, bare) = (floors(false), floors(true));
        let (wished, needed) = (wish.iter().sum::<i64>(), bare.iter().sum::<i64>());
        let (room, none) = (long - self.gap * gaps, vec![0; kids.len()]);
        let ratio = |v: Vec<i64>| v.into_iter().map(|v| v as f64).collect::<Vec<_>>();
        if room >= wished {
            (self.gap, share(room, &self.weights(splits, kids), &wish))
        } else if room >= needed {
            let extra = ratio(wish.iter().zip(&bare).map(|(w, b)| w - b).collect());
            (self.gap, share(room - needed, &extra, &none).iter().zip(&bare).map(|(e, b)| e + b).collect())
        } else {
            let gap = self.gap * long / (needed + self.gap * gaps).max(1);
            (gap, share(long - gap * gaps, &ratio(bare), &none))
        }
    }

    /// Места детей ряда.
    fn parts(&self, splits: &Splits, axis: usize, kids: &[Node], slab: Slab) -> Vec<Slab> {
        let (gap, long) = self.cut(splits, axis, kids, slab.size[axis]);
        let mut at = slab.at[axis];
        let part = |len: i64| {
            let mut part = slab;
            (part.at[axis], part.size[axis]) = (at, len);
            at += len + gap;
            part
        };
        long.into_iter().map(part).collect()
    }

    fn place(&self, splits: &Splits, node: &Node, slab: Slab, out: &mut Vec<Slab>) {
        match &node.body {
            Body::Tile(i) => out[*i] = slab,
            Body::Row(axis, kids) => {
                for (kid, part) in kids.iter().zip(self.parts(splits, *axis, kids, slab)) {
                    self.place(splits, kid, part, out);
                }
            }
        }
    }

    /// Ставит границу после ребёнка `left`: `edge` — конец этого ребёнка или, если `next`, начало следующего.
    fn pin(&self, splits: &mut Splits, axis: usize, kids: &[Node], slab: Slab, left: usize, edge: i64, next: bool) {
        let (gap, long) = self.cut(splits, axis, kids, slab.size[axis]);
        let to = edge - slab.at[axis] - gap * (left + usize::from(next)) as i64;
        let room = long.iter().sum::<i64>() as f64;
        if room <= 0.0 || to == long[..=left].iter().sum::<i64>() {
            return;
        }
        let weights = self.weights(splits, kids);
        let point = room / weights.iter().sum::<f64>();
        let (start, pair) = (weights[..left].iter().sum::<f64>() * point, (weights[left] + weights[left + 1]) * point);
        // Соседи делят между собой прежнее общее место, остальных это не касается.
        let bare = |i: usize| (self.least(&kids[i], axis, true) as f64).max(pair * PINCH).min(pair / 2.0);
        let mine = (to as f64 - start).clamp(bare(left), pair - bare(left + 1));
        for (i, len) in [(left, mine), (left + 1, pair - mine)] {
            splits.0.insert((self.kind, kids[i].key), len / point);
        }
    }
}

/// Места окон по порядку. `least` — наименьшие размеры, сколько известно; когда они не помещаются,
/// окна сжимаются одинаково.
pub fn arrange(area: Area, count: usize, kind: Tiles, splits: &Splits, gap: i32, least: &[(i32, i32)]) -> Vec<Area> {
    if count == 0 {
        return Vec::new();
    }
    let plan = Plan::new(area, count, kind, gap, least);
    let mut out = vec![Slab::default(); count];
    plan.place(splits, &plan.root, plan.whole, &mut out);
    out.into_iter().map(|s| s.area(plan.aside)).collect()
}

/// Окно под точкой; из зазора или с самого края экрана — ближайшее.
pub fn tile_at(tiles: &[Area], point: (i32, i32)) -> Option<usize> {
    let (x, y) = (point.0 as f32, point.1 as f32);
    // Точка стоит на своём правом нижнем соседе, поэтому край окна ему уже не принадлежит.
    let off = |v: f32, from: f32, len: f32| (from - v).max(v - (from + len - 1.0)).max(0.0);
    let far = |a: &Area| off(x, a.x, a.w).hypot(off(y, a.y, a.h));
    let near = tiles.iter().map(far).enumerate().filter(|(_, d)| *d <= REACH);
    near.min_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i)
}

/// Окно `index` растянули мышью до `to`: общие границы встают туда же, соседи подстраиваются.
/// Края у самого края экрана ни с кем не общие и остаются на месте.
pub fn resized(area: Area, count: usize, kind: Tiles, splits: &Splits, gap: i32, index: usize, to: Area) -> Splits {
    let mut splits = splits.clone();
    if index >= count {
        return splits;
    }
    let plan = Plan::new(area, count, kind, gap, &[]);
    let to = Slab::of(to, plan.aside);
    let path = plan.root.path(index).unwrap_or_default();
    let mut rows = Vec::new();
    let mut node = &plan.root;
    for &j in &path {
        let Body::Row(axis, kids) = &node.body else { break };
        rows.push((*axis, kids, j));
        node = &kids[j];
    }
    // Край окна — граница самого глубокого ряда, где с этой стороны есть сосед.
    let owner = |axis: usize, next: bool| rows.iter().rposition(|(a, kids, j)| *a == axis && if next { *j > 0 } else { *j + 1 < kids.len() });
    let mut slab = plan.whole;
    // Снаружи внутрь: граница внешнего ряда сдвигает всё, что внутри, а внутренние потом встают на места.
    for (depth, (axis, kids, j)) in rows.iter().enumerate() {
        for next in [true, false] {
            if owner(*axis, next) == Some(depth) {
                let edge = to.at[*axis] + if next { 0 } else { to.size[*axis] };
                plan.pin(&mut splits, *axis, kids, slab, j - usize::from(next), edge, next);
            }
        }
        slab = plan.parts(&splits, *axis, kids, slab)[*j];
    }
    splits
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [Tiles; 3] = [Tiles::Spiral, Tiles::Columns, Tiles::Master];
    const SCREENS: [(f32, f32); 12] = [
        (1920.0, 1080.0), (1896.0, 948.0), (1366.0, 728.0), (1280.0, 1024.0), (3440.0, 1440.0), (3840.0, 1080.0),
        (5120.0, 1440.0), (1080.0, 1920.0), (1200.0, 1897.0), (1440.0, 2560.0), (1001.0, 1001.0), (640.0, 480.0),
    ];

    /// Случайные числа, одинаковые при каждом запуске.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, from: i32, to: i32) -> i32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            from + ((self.0 >> 20) % (to - from + 1).max(1) as u64) as i32
        }

        fn area(&mut self, small: i32, large: i32) -> Area {
            Area::new(self.roll(-4000, 4000) as f32, self.roll(-2000, 2000) as f32, self.roll(small, large) as f32, self.roll(small, large) as f32)
        }

        fn kind(&mut self) -> Tiles {
            KINDS[self.roll(0, 2) as usize]
        }

        /// Пропорции после нескольких случайных растягиваний.
        fn splits(&mut self, area: Area, count: usize, kind: Tiles, gap: i32, times: i32) -> Splits {
            let mut splits = Splits::default();
            for _ in 0..times {
                let i = self.roll(0, count as i32 - 1) as usize;
                let to = self.area(0, 4000);
                splits = resized(area, count, kind, &splits, gap, i, to);
            }
            splits
        }
    }

    fn right(a: &Area) -> f32 {
        a.x + a.w
    }

    fn bottom(a: &Area) -> f32 {
        a.y + a.h
    }

    /// Каждое окно вместе с зазором справа и снизу — плитка. Плитки не налезают друг на друга, и площадь сходится,
    /// значит, область покрыта целиком, а все зазоры точные.
    fn tight(area: Area, tiles: &[Area], gap: i32, what: &str) {
        let g = gap as f32;
        let mut sum = 0.0f64;
        for (i, a) in tiles.iter().enumerate() {
            assert!([a.x, a.y, a.w, a.h].iter().all(|v| v.fract() == 0.0) && a.w >= 1.0 && a.h >= 1.0, "{what}: {i} {a:?}");
            assert!(a.x >= area.x && a.y >= area.y && right(a) <= right(&area) && bottom(a) <= bottom(&area), "{what}: {i} {a:?} вышло за {area:?}");
            for (k, b) in tiles.iter().enumerate().skip(i + 1) {
                let apart = a.x >= right(b) + g || b.x >= right(a) + g || a.y >= bottom(b) + g || b.y >= bottom(a) + g;
                assert!(apart, "{what}: {i} {a:?} и {k} {b:?}, зазор {gap}");
            }
            sum += (a.w + g) as f64 * (a.h + g) as f64;
        }
        assert_eq!(sum, (area.w + g) as f64 * (area.h + g) as f64, "{what}: остались дыры, {tiles:?}");
    }

    /// Окна пустяковые, но целые: без отрицательных размеров, внутри области и без нахлёстов.
    fn sound(area: Area, tiles: &[Area], what: &str) {
        for (i, a) in tiles.iter().enumerate() {
            assert!(a.w >= 0.0 && a.h >= 0.0 && a.x >= area.x && a.y >= area.y && right(a) <= right(&area) && bottom(a) <= bottom(&area), "{what}: {i} {a:?} {area:?}");
            for b in &tiles[i + 1..] {
                assert!(a.x >= right(b) || b.x >= right(a) || a.y >= bottom(b) || b.y >= bottom(a) || a.w * a.h * b.w * b.h == 0.0, "{what}: {a:?} {b:?}");
            }
        }
    }

    #[test]
    fn any_screen_is_covered_exactly_and_tiles_keep_a_usable_shape() {
        for kind in KINDS {
            for (w, h) in SCREENS {
                for gap in [0, 1, 7, 10, 24, 60] {
                    for count in 0..=20 {
                        let area = Area::new(-w, 37.0, w, h);
                        let tiles = arrange(area, count, kind, &Splits::default(), gap, &[]);
                        let what = format!("{kind:?} {w}x{h} окон {count} зазор {gap}");
                        assert_eq!(tiles.len(), count, "{what}");
                        if count == 0 {
                            continue;
                        }
                        if !fits(area, count, kind, gap, &[]) {
                            // Двадцать окон с зазором в 60 точек на крошечном экране.
                            assert!(gap == 60 && count > 12 && w * h < 400_000.0, "{what}");
                            sound(area, &tiles, &what);
                            continue;
                        }
                        tight(area, &tiles, gap, &what);
                        if gap > 24 || w * h < 900_000.0 {
                            continue;
                        }
                        for a in &tiles {
                            // Ни полосок, ни крошек: самое мелкое не меньше четверти равной доли.
                            let long = (a.w / a.h).max(a.h / a.w);
                            assert!(long < 4.4, "{what}: {a:?}");
                            assert!(a.w * a.h * count as f32 * 4.6 > w * h, "{what}: {a:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn layouts_look_as_their_names_say() {
        let area = Area::new(0.0, 0.0, 1610.0, 1010.0);
        let run = |kind, count| arrange(area, count, kind, &Splits::default(), 10, &[]);
        assert_eq!(run(Tiles::Spiral, 1), [area]);
        // Спираль: слева, справа сверху, справа снизу, а дальше внутрь.
        let spiral = [
            Area::new(0.0, 0.0, 800.0, 1010.0),
            Area::new(810.0, 0.0, 800.0, 500.0),
            Area::new(1215.0, 510.0, 395.0, 500.0),
            Area::new(810.0, 765.0, 395.0, 245.0),
            Area::new(810.0, 510.0, 395.0, 245.0),
        ];
        assert_eq!(run(Tiles::Spiral, 5), spiral);
        for i in 0..3 {
            let a = run(Tiles::Columns, 3)[i];
            assert!(a.h == 1010.0 && (a.w - 530.0).abs() <= 1.0 && (a.x - 540.0 * i as f32).abs() <= 1.0, "{a:?}");
        }
        let master = run(Tiles::Master, 3);
        assert_eq!(master, [Area::new(0.0, 0.0, 880.0, 1010.0), Area::new(890.0, 0.0, 720.0, 500.0), Area::new(890.0, 510.0, 720.0, 500.0)]);
        // На вертикальном экране всё то же самое на боку.
        for kind in KINDS {
            for count in 1..=20 {
                let aside = |a: &Area| Area::new(a.y, a.x, a.h, a.w);
                let tall = arrange(aside(&area), count, kind, &Splits::default(), 10, &[]);
                assert_eq!(tall.iter().map(aside).collect::<Vec<_>>(), run(kind, count), "{kind:?} {count}");
            }
        }
    }

    #[test]
    fn a_new_window_in_the_spiral_moves_only_one_neighbour() {
        for (w, h) in SCREENS {
            let area = Area::new(0.0, 0.0, w, h);
            for count in 1..20 {
                let (before, after) = [count, count + 1].map(|n| arrange(area, n, Tiles::Spiral, &Splits::default(), 8, &[])).into();
                let moved = before.iter().zip(&after).filter(|(a, b)| a != b).count();
                assert_eq!(moved, 1, "{w}x{h} {count}");
            }
        }
    }

    #[test]
    fn random_screens_proportions_and_gaps_stay_exact() {
        let mut dice = Dice(0x5eed_1234_9876_4321);
        for turn in 0..6000 {
            let (area, kind, gap) = (dice.area(700, 5200), dice.kind(), dice.roll(0, 30));
            let count = dice.roll(1, 20) as usize;
            let times = dice.roll(0, 12);
            let splits = dice.splits(area, count, kind, gap, times);
            let tiles = arrange(area, count, kind, &splits, gap, &[]);
            let what = format!("{turn}: {kind:?} {area:?} окон {count}, тянули {times}");
            if times < 4 && count < 9 {
                tight(area, &tiles, gap, &what);
            }
            assert_eq!(tiles.len(), count);
            sound(area, &tiles, &what);
        }
    }

    #[test]
    fn nonsense_never_panics_or_goes_negative() {
        let mut dice = Dice(77);
        for turn in 0..6000 {
            let (area, kind) = (dice.area(-3, [2, 40, 300][turn % 3]), dice.kind());
            let (count, gap) = (dice.roll(0, 20) as usize, dice.roll(-5, 200));
            let splits = dice.splits(area, count.max(1), kind, gap, 3);
            let least: Vec<(i32, i32)> = (0..dice.roll(0, 25)).map(|_| (dice.roll(-10, 3000), dice.roll(-10, 3000))).collect();
            let tiles = arrange(area, count, kind, &splits, gap, &least);
            assert_eq!(tiles.len(), count);
            let shown = Area { w: area.w.max(0.0), h: area.h.max(0.0), ..area };
            sound(shown, &tiles, &format!("{turn}: {kind:?} {area:?} {count} {gap}"));
            tile_at(&tiles, (dice.roll(-9000, 9000), 0));
        }
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, f32::MIN] {
            for kind in KINDS {
                let area = Area::new(bad, 0.0, bad, 500.0);
                let tiles = arrange(area, 7, kind, &Splits::default(), i32::MAX, &[(i32::MAX, i32::MAX); 7]);
                assert!(tiles.iter().all(|a| a.w >= 0.0 && a.h >= 0.0), "{tiles:?}");
                resized(area, 7, kind, &Splits::default(), i32::MAX, 3, Area::new(0.0, bad, 5.0, bad));
            }
        }
    }

    /// Помещаются ли желания окон в этой раскладке.
    fn fits(area: Area, count: usize, kind: Tiles, gap: i32, least: &[(i32, i32)]) -> bool {
        let plan = Plan::new(area, count, kind, gap, least);
        (0..2).all(|axis| plan.least(&plan.root, axis, false) <= plan.whole.size[axis])
    }

    #[test]
    fn smallest_sizes_hold_while_they_fit() {
        let mut dice = Dice(4242);
        let mut held = 0;
        for turn in 0..6000 {
            let (area, kind, gap) = (dice.area(900, 4000), dice.kind(), dice.roll(0, 20));
            let count = dice.roll(1, 9) as usize;
            let splits = dice.splits(area, count, kind, gap, turn % 5);
            let least: Vec<(i32, i32)> = (0..dice.roll(0, count as i32)).map(|_| (dice.roll(0, 700), dice.roll(0, 500))).collect();
            let tiles = arrange(area, count, kind, &splits, gap, &least);
            let what = format!("{turn}: {kind:?} {area:?} {least:?}");
            sound(area, &tiles, &what);
            if fits(area, count, kind, gap, &least) {
                held += 1;
                tight(area, &tiles, gap, &what);
                for (a, l) in tiles.iter().zip(&least) {
                    assert!(a.w >= l.0 as f32 && a.h >= l.1 as f32, "{what}: {a:?} меньше {l:?}");
                }
            }
        }
        assert!(held > 1500, "{held}");
        // Окно, которое не жмётся, теснит соседа, а не всех подряд.
        let area = Area::new(0.0, 0.0, 1200.0, 600.0);
        let tiles = arrange(area, 3, Tiles::Columns, &Splits::default(), 0, &[(600, 0)]);
        assert_eq!(tiles.iter().map(|a| a.w).collect::<Vec<_>>(), [600.0, 300.0, 300.0]);
        // Не помещаются вовсе — все уступают в одной доле.
        let tiles = arrange(area, 3, Tiles::Columns, &Splits::default(), 0, &[(2000, 0), (1000, 0), (1000, 0)]);
        assert!((tiles[0].w - 600.0).abs() < 3.0 && (tiles[1].w - tiles[2].w).abs() <= 1.0, "{tiles:?}");
    }

    #[test]
    fn an_untouched_window_changes_nothing() {
        let mut dice = Dice(99);
        for _ in 0..3000 {
            let (area, kind, gap) = (dice.area(900, 4000), dice.kind(), dice.roll(0, 20));
            let count = dice.roll(1, 12) as usize;
            let times = dice.roll(0, 5);
            let splits = dice.splits(area, count, kind, gap, times);
            for (i, a) in arrange(area, count, kind, &splits, gap, &[]).into_iter().enumerate() {
                assert_eq!(resized(area, count, kind, &splits, gap, i, a), splits, "{kind:?} {i}");
            }
        }
    }

    #[test]
    fn a_dragged_edge_lands_under_the_mouse_and_the_others_stay() {
        let mut dice = Dice(31337);
        let mut moved = 0;
        for turn in 0..8000 {
            let (area, kind, gap) = (dice.area(1000, 4000), dice.kind(), dice.roll(0, 20));
            let count = dice.roll(2, 8) as usize;
            let before = dice.splits(area, count, kind, gap, turn % 3);
            let tiles = arrange(area, count, kind, &before, gap, &[]);
            let i = dice.roll(0, count as i32 - 1) as usize;
            let (a, d) = (tiles[i], dice.roll(-40, 40) as f32);
            // Тянем за один край или за угол; края у границы экрана двигать некуда.
            let edges = [a.x > area.x, a.y > area.y, right(&a) < right(&area), bottom(&a) < bottom(&area)];
            let pull = [dice.roll(0, 1), dice.roll(0, 1)].map(|v| v == 1);
            let mut to = a;
            if pull[0] && edges[0] {
                (to.x, to.w) = (a.x + d, a.w - d);
            } else if edges[2] {
                to.w += d;
            }
            if pull[1] && edges[1] {
                (to.y, to.h) = (a.y + d, a.h - d);
            } else if pull[0] && edges[3] {
                to.h += d;
            }
            // Слишком сплющенных пар не трогаем: там сработает предел.
            if tiles.iter().any(|t| t.w < area.w * PINCH as f32 + 45.0 || t.h < area.h * PINCH as f32 + 45.0) {
                continue;
            }
            moved += 1;
            let after = resized(area, count, kind, &before, gap, i, to);
            let now = arrange(area, count, kind, &after, gap, &[]);
            assert_eq!(now[i], to, "{turn}: {kind:?} {area:?} окно {i} из {count}, было {a:?}");
            tight(area, &now, gap, "после растягивания");
            // И второй раз то же самое ничего не добавляет.
            assert_eq!(resized(area, count, kind, &after, gap, i, to), after);
        }
        assert!(moved > 1000, "{moved}");
    }

    #[test]
    fn neighbours_follow_and_distant_columns_do_not() {
        let area = Area::new(0.0, 0.0, 1630.0, 900.0);
        let four = |s: &Splits| arrange(area, 4, Tiles::Columns, s, 10, &[]);
        assert_eq!(four(&Splits::default()).iter().map(|a| a.w).collect::<Vec<_>>(), [400.0; 4]);
        let wider = resized(area, 4, Tiles::Columns, &Splits::default(), 10, 1, Area::new(410.0, 0.0, 500.0, 900.0));
        assert_eq!(four(&wider).iter().map(|a| a.w).collect::<Vec<_>>(), [400.0, 500.0, 300.0, 400.0]);
        // Соседа нельзя вытеснить совсем, даже если мышь ушла за край экрана.
        let mut splits = wider;
        for _ in 0..5 {
            splits = resized(area, 4, Tiles::Columns, &splits, 10, 1, Area::new(410.0, 0.0, 5000.0, 900.0));
        }
        let tiles = four(&splits);
        assert!(tiles[2].w >= 79.0 && tiles[0].w == 400.0 && tiles[3].w == 400.0, "{tiles:?}");
        // За край самого экрана ничего не утянуть.
        assert_eq!(resized(area, 4, Tiles::Columns, &splits, 10, 0, Area::new(-300.0, -50.0, 700.0, 1200.0)), splits);
        assert_eq!(resized(area, 4, Tiles::Columns, &splits, 10, 9, area), splits);
    }

    #[test]
    fn proportions_survive_windows_coming_and_going() {
        let area = Area::new(0.0, 0.0, 1910.0, 1010.0);
        for kind in KINDS {
            let before = arrange(area, 3, kind, &Splits::default(), 10, &[]);
            let to = Area { w: before[0].w + 120.0, ..before[0] };
            let splits = resized(area, 3, kind, &Splits::default(), 10, 0, to);
            let run = |count| arrange(area, count, kind, &splits, 10, &[]);
            assert_eq!(run(3)[0], to, "{kind:?}");
            // Открыли ещё окна и закрыли: всё на прежних местах.
            for count in 4..=20 {
                let (many, plain) = (run(count), arrange(area, count, kind, &Splits::default(), 10, &[]));
                tight(area, &many, 10, "с новыми окнами");
                // Первое окно остаётся шире обычного, сколько бы их ни стало.
                assert!(many[0].w > plain[0].w, "{kind:?} {count}: {:?} {:?}", many[0], plain[0]);
            }
            assert_eq!(run(3)[0], to);
            assert_eq!(run(1), [area]);
        }
        // Новый столбец получает обычную долю, а растянутый остаётся шире остальных.
        let wide = resized(area, 3, Tiles::Columns, &Splits::default(), 0, 0, Area::new(0.0, 0.0, 900.0, 1010.0));
        let w: Vec<f32> = arrange(area, 4, Tiles::Columns, &wide, 0, &[]).iter().map(|a| a.w).collect();
        assert!((w[3] - 477.5).abs() <= 1.0 && w[0] > w[3] && w[1] < w[3], "{w:?}");
        // У каждой раскладки свои пропорции.
        assert_eq!(arrange(area, 3, Tiles::Master, &wide, 0, &[]), arrange(area, 3, Tiles::Master, &Splits::default(), 0, &[]));
    }

    #[test]
    fn a_point_finds_its_tile() {
        let mut dice = Dice(5);
        for _ in 0..2000 {
            let (area, kind, gap) = (dice.area(800, 3000), dice.kind(), dice.roll(0, 40));
            let tiles = arrange(area, dice.roll(1, 12) as usize, kind, &Splits::default(), gap, &[]);
            for (i, a) in tiles.iter().enumerate() {
                let (x, y) = (a.x as i32, a.y as i32);
                let (r, b) = (right(a) as i32 - 1, bottom(a) as i32 - 1);
                for p in [(x, y), (r, y), (x, b), (r, b), ((x + r) / 2, (y + b) / 2)] {
                    assert_eq!(tile_at(&tiles, p), Some(i));
                }
            }
            // В зазоре и на отступе от края экрана тоже есть чьё-то место.
            let p = (dice.roll(area.x as i32 - 60, right(&area) as i32 + 60), dice.roll(area.y as i32 - 60, bottom(&area) as i32 + 60));
            assert!(tile_at(&tiles, p).is_some());
        }
        let one = [Area::new(0.0, 0.0, 100.0, 100.0)];
        assert_eq!(tile_at(&one, (400, 50)), None);
        assert_eq!(tile_at(&[], (0, 0)), None);
    }
}
