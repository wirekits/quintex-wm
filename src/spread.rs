//! Куда разложить окна в обзоре: рядами, покрупнее и в том же порядке, в каком они стоят на экране.
use crate::draw::Area;

/// Во сколько раз окно может быть шире высоты своего ряда. Более вытянутое становится ниже соседей, иначе заняло бы весь ряд.
const WIDE: f32 = 2.4;
/// Во сколько раз один ряд может быть выше другого: одинаковые окна не должны заметно различаться.
const UNEVEN: f32 = 1.2;
/// Во сколько обходится путь до нового места: через весь экран — столько его размеров.
const PATH: f32 = 0.12;

/// Окно и его номер во входном списке.
type Item = (usize, Area);

/// Новые места окон в порядке `windows`. Они не пересекаются, лежат внутри `area`, не крупнее настоящих окон и тех же пропорций.
/// Всё в пикселях экрана; `gap` — просвет между окнами, в тесноте он меньше.
pub fn arrange(area: Area, windows: &[Area], gap: i32) -> Vec<Area> {
    if area.w < 1.0 || area.h < 1.0 {
        return vec![Area::new(area.x, area.y, 0.0, 0.0); windows.len()];
    }
    let gap = (gap.max(0) as f32).min(area.w.min(area.h) * 0.25 / (windows.len() as f32).sqrt());
    if free(area, windows, gap) {
        return windows.to_vec();
    }
    let mut items: Vec<Item> = windows.iter().map(|w| Area { w: w.w.max(1.0), h: w.h.max(1.0), ..*w }).enumerate().collect();
    // Сортировка не трогает порядок равных: одинаковые окна идут так, как их перечислили.
    items.sort_by(|a, b| a.1.center().1.total_cmp(&b.1.center().1));
    let mut best: Option<(f32, Vec<Item>)> = None;
    for rows in 1..=items.len() {
        for near in [0.0, 3.0] {
            let Some(found) = stand(area, split(area, &items, rows, gap, near), gap) else { continue };
            let score = worth(area, windows, &found);
            if best.as_ref().is_none_or(|(s, _)| score > *s) {
                best = Some((score, found));
            }
        }
    }
    match best {
        Some((_, mut found)) => {
            found.sort_by_key(|i| i.0);
            found.into_iter().map(|i| i.1).collect()
        }
        // Одни просветы шире экрана. Без них хотя бы один ряд помещается всегда.
        None if gap > 0.0 => arrange(area, windows, 0),
        None => Vec::new(),
    }
}

/// Окна и так видны целиком: раскладывать нечего.
fn free(area: Area, windows: &[Area], gap: f32) -> bool {
    let inside = |w: &Area| w.w >= 1.0 && w.h >= 1.0 && w.x >= area.x && w.y >= area.y && w.x + w.w <= area.x + area.w && w.y + w.h <= area.y + area.h;
    let apart = |a: &Area, b: &Area| a.x + a.w + gap <= b.x || b.x + b.w + gap <= a.x || a.y + a.h + gap <= b.y || b.y + b.h + gap <= a.y;
    windows.iter().enumerate().all(|(i, w)| inside(w) && windows[..i].iter().all(|o| apart(w, o)))
}

/// Чем крупнее окна и чем ближе они к своим местам, тем лучше.
fn worth(area: Area, windows: &[Area], found: &[Item]) -> f32 {
    let one = |(i, a): &Item| {
        let (from, to) = (windows[*i].center(), a.center());
        // В долях экрана: иначе на широком окна всегда вставали бы друг под друга.
        let far = ((to.0 - from.0) / area.w).hypot((to.1 - from.1) / area.h);
        (a.w * a.h).sqrt() - PATH * far * (area.w * area.h).sqrt()
    };
    found.iter().map(one).sum()
}

/// Делит окна, идущие сверху вниз, на ряды примерно одной ширины. `near` — насколько важно, что ряд окажется на высоте своих окон.
fn split(area: Area, items: &[Item], rows: usize, gap: f32, near: f32) -> Vec<Vec<Item>> {
    let height = area.h / rows as f32;
    let widths: Vec<f32> = items.iter().map(|(_, w)| w.w * scale(w, height) + gap).collect();
    let mean = widths.iter().sum::<f32>() / rows as f32;
    let cost = |row: usize, from: usize, to: usize| {
        let wide = widths[from..to].iter().sum::<f32>() / mean - 1.0;
        let middle = area.y + (row as f32 + 0.5) * height;
        let away = items[from..to].iter().map(|(_, w)| ((w.center().1 - middle) / area.h).powi(2)).sum::<f32>();
        wide * wide + near * away
    };
    // best[k] — цена лучшего деления первых `k` окон на пройденные ряды, cuts — где начинается последний из них.
    let mut best: Vec<f32> = (0..=items.len()).map(|k| if k == 0 { 0.0 } else { f32::INFINITY }).collect();
    let mut cuts = Vec::with_capacity(rows);
    for row in 0..rows {
        let mut next = vec![(f32::INFINITY, 0); items.len() + 1];
        for to in row + 1..=items.len() - (rows - row - 1) {
            for from in row..to {
                let price = best[from] + cost(row, from, to);
                // При равной цене верхние ряды полнее нижних.
                if price <= next[to].0 + 1e-4 {
                    next[to] = (price, from);
                }
            }
        }
        best = next.iter().map(|n| n.0).collect();
        cuts.push(next.into_iter().map(|n| n.1).collect::<Vec<_>>());
    }
    let mut out = Vec::with_capacity(rows);
    let mut to = items.len();
    for cut in cuts.iter().rev() {
        let mut row = items[cut[to]..to].to_vec();
        row.sort_by(|a, b| a.1.center().0.total_cmp(&b.1.center().0));
        out.push(row);
        to = cut[to];
    }
    out.reverse();
    out
}

/// Во сколько раз уменьшить окно для ряда высотой `height`.
fn scale(w: &Area, height: f32) -> f32 {
    (height / w.h).min(height * WIDE / w.w).min(1.0)
}

/// Ширина ряда без просветов и его настоящая высота: мелкие окна могут до `height` не дотянуться.
fn extent(row: &[Item], height: f32) -> (f32, f32) {
    row.iter().map(|(_, w)| (w, scale(w, height))).fold((0.0, 0.0), |(x, y), (w, k)| (x + w.w * k, f32::max(y, w.h * k)))
}

/// Самое большое значение до `top`, которое ещё подходит.
fn largest(top: f32, fits: impl Fn(f32) -> bool) -> f32 {
    if fits(top) {
        return top;
    }
    let (mut low, mut high) = (0.0, top);
    for _ in 0..30 {
        let middle = (low + high) / 2.0;
        if fits(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    low
}

/// Просвет между `count` вещами: свободное место раздвигает их, но не больше чем вдвое.
fn step(gap: f32, free: f32, count: usize) -> f32 {
    gap + (free / (count + 1) as f32).min(gap)
}

/// Делает ряды как можно крупнее и ставит их посередине. None — просветам не хватило места.
fn stand(area: Area, rows: Vec<Vec<Item>>, gap: f32) -> Option<Vec<Item>> {
    let full = rows.iter().flatten().map(|(_, w)| w.h.max(w.w / WIDE)).fold(1.0, f32::max);
    let between = |count: usize| gap * (count - 1) as f32;
    let limits: Vec<f32> = rows.iter().map(|r| largest(full, |h| extent(r, h).0 + between(r.len()) <= area.w)).collect();
    // Ряд, которому хватило места на настоящие размеры, остальным не указ.
    let tight = limits.iter().copied().filter(|l| *l < full).fold(full, f32::min);
    let tall = |top: f32| rows.iter().zip(&limits).map(|(r, l)| extent(r, l.min(top)).1).sum::<f32>();
    let top = largest(full.min(tight * UNEVEN), |top| tall(top) + between(rows.len()) <= area.h);
    if top <= 0.0 || tight <= 0.0 {
        return None;
    }
    let down = step(gap, area.h - tall(top) - between(rows.len()), rows.len());
    let mut y = area.y + (area.h - tall(top) - down * (rows.len() - 1) as f32) / 2.0;
    // По целым точкам: копия в настоящую величину иначе размылась бы. Без просветов сдвиг наложил бы окна друг на друга.
    let whole = |v: f32| if gap >= 1.0 { v.floor() } else { v };
    let mut out = Vec::new();
    for (row, limit) in rows.iter().zip(&limits) {
        let height = limit.min(top);
        let (wide, high) = extent(row, height);
        let along = step(gap, area.w - wide - between(row.len()), row.len());
        let mut x = area.x + (area.w - wide - along * (row.len() - 1) as f32) / 2.0;
        for (i, window) in row {
            let k = scale(window, height);
            let (w, h) = (window.w * k, window.h * k);
            out.push((*i, Area::new(whole(x).max(area.x), whole(y + (high - h) / 2.0).max(area.y), w, h)));
            x += w + along;
        }
        y += high + down;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::{Canvas, Fonts, Weight};
    use crate::palette::Rgb;
    use std::time::Instant;
    use tiny_skia::Pixmap;

    const SCREEN: Area = Area { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };

    /// Случайные числа, одинаковые при каждом запуске.
    struct Dice(u32);

    impl Dice {
        fn roll(&mut self, from: f32, to: f32) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            from + (to - from) * (self.0 >> 8) as f32 / (1 << 24) as f32
        }

        /// Окна, какие бывают на экране: развёрнутые, прилепленные к половине, обычные и мелкие.
        fn desktop(&mut self, screen: Area, count: usize) -> Vec<Area> {
            (0..count)
                .map(|_| {
                    let (w, h) = match self.roll(0.0, 4.0) as i32 {
                        0 => return screen,
                        1 => return Area { x: screen.x + if self.roll(0.0, 1.0) < 0.5 { 0.0 } else { screen.w / 2.0 }, w: screen.w / 2.0, ..screen },
                        2 => (self.roll(0.3, 0.8), self.roll(0.3, 0.9)),
                        _ => (self.roll(0.15, 0.35), self.roll(0.15, 0.4)),
                    };
                    let (w, h) = (screen.w * w, screen.h * h);
                    Area::new(screen.x + self.roll(0.0, screen.w - w), screen.y + self.roll(0.0, screen.h - h), w, h)
                })
                .collect()
        }
    }

    fn apart(a: &Area, b: &Area) -> f32 {
        (b.x - a.x - a.w).max(a.x - b.x - b.w).max(b.y - a.y - a.h).max(a.y - b.y - b.h)
    }

    fn check(area: Area, windows: &[Area], gap: i32) -> Vec<Area> {
        let found = arrange(area, windows, gap);
        assert_eq!(found.len(), windows.len());
        for (i, (a, w)) in found.iter().zip(windows).enumerate() {
            let hint = format!("{i} of {} in {area:?}: {w:?} -> {a:?}", windows.len());
            assert!(a.w > 0.0 && a.h > 0.0 && a.w <= w.w.max(1.0) + 0.01 && a.h <= w.h.max(1.0) + 0.01, "{hint}");
            assert!((a.w / a.h * w.h.max(1.0) / w.w.max(1.0) - 1.0).abs() < 0.001, "{hint}");
            assert!(a.x >= area.x - 0.01 && a.y >= area.y - 0.01, "{hint}");
            assert!(a.x + a.w <= area.x + area.w + 0.05 && a.y + a.h <= area.y + area.h + 0.05, "{hint}");
            for b in &found[..i] {
                assert!(apart(a, b) > -0.05, "{hint} overlaps {b:?}");
            }
        }
        found
    }

    fn covered(area: Area, found: &[Area]) -> f32 {
        found.iter().map(|a| a.w * a.h).sum::<f32>() / (area.w * area.h)
    }

    fn travel(from: &[Area], to: &[Area]) -> f32 {
        let far = |(a, b): (&Area, &Area)| (a.center().0 - b.center().0).hypot(a.center().1 - b.center().1);
        from.iter().zip(to).map(far).sum::<f32>() / from.len().max(1) as f32
    }

    /// Сколько пар окон пересекаются путями по дороге на новые места.
    fn crossings(from: &[Area], to: &[Area]) -> usize {
        type P = (f32, f32);
        let side = |a: P, b: P, c: P| (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
        let cross = |a: P, b: P, c: P, d: P| side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0;
        let path = |i: usize| (from[i].center(), to[i].center());
        (0..from.len()).map(|i| (0..i).filter(|&k| cross(path(i).0, path(i).1, path(k).0, path(k).1)).count()).sum()
    }

    #[test]
    fn any_windows_fit_any_monitor_without_touching() {
        let monitors = [
            SCREEN,
            Area::new(-1080.0, -400.0, 1080.0, 1920.0),
            Area::new(1920.0, 200.0, 800.0, 600.0),
            Area::new(24.0, 60.0, 3392.0, 1300.0),
            Area::new(0.0, 0.0, 320.0, 240.0),
            Area::new(10.0, 10.0, 90.0, 1400.0),
            Area::new(0.0, 0.0, 7.0, 5.0),
        ];
        let mut dice = Dice(7);
        for monitor in monitors {
            for count in 0..=40 {
                let mut windows = dice.desktop(monitor, count);
                check(monitor, &windows, 24);
                // Полоски, столбики и окна куда больше самого монитора.
                for (i, w) in windows.iter_mut().enumerate().filter(|(i, _)| i % 3 != 0) {
                    let long = dice.roll(200.0, 6000.0);
                    (w.w, w.h) = if i % 3 == 1 { (long, dice.roll(1.0, 60.0)) } else { (dice.roll(1.0, 60.0), long) };
                }
                check(monitor, &windows, 24);
                check(monitor, &windows, 0);
            }
        }
    }

    #[test]
    fn broken_input_does_not_hang_or_panic() {
        assert!(arrange(SCREEN, &[], 24).is_empty());
        let odd = [Area::new(0.0, 0.0, 0.0, 0.0), Area::new(5.0, 5.0, -20.0, 300.0), Area::new(f32::NAN, 0.0, f32::NAN, 200.0), SCREEN];
        assert_eq!(arrange(SCREEN, &odd, -5).len(), 4);
        for area in [Area::default(), Area::new(4.0, 4.0, -10.0, 500.0)] {
            assert_eq!(arrange(area, &odd, 24), vec![Area::new(area.x, area.y, 0.0, 0.0); 4]);
        }
        // Просветы шире самого экрана.
        check(Area::new(0.0, 0.0, 100.0, 100.0), &[SCREEN; 40], 5000);
    }

    #[test]
    fn windows_are_big_and_fill_the_screen() {
        // Доля экрана под окнами: хуже нельзя.
        for (count, least) in [(1, 0.99), (2, 0.46), (3, 0.60), (4, 0.90), (6, 0.58), (9, 0.85), (12, 0.65), (20, 0.62), (40, 0.55)] {
            let found = check(SCREEN, &vec![SCREEN; count], 24);
            let share = covered(SCREEN, &found);
            println!("{count}: {share:.2}");
            assert!(share >= least, "{count}: {share}");
            // Одинаковые окна остаются почти одинаковыми.
            let sizes = found.iter().map(|a| a.w);
            assert!(sizes.clone().fold(0.0, f32::max) <= sizes.fold(f32::MAX, f32::min) * (UNEVEN + 0.001), "{count}");
        }
        let mut dice = Dice(99);
        let shares: Vec<f32> = (0..200)
            .map(|i| {
                let windows = dice.desktop(SCREEN, 5 + i % 20);
                covered(SCREEN, &check(SCREEN, &windows, 24))
            })
            .collect();
        let mean = shares.iter().sum::<f32>() / 200.0;
        println!("в среднем {mean:.2}, хуже всего {:.2}", shares.iter().copied().fold(1.0, f32::min));
        assert!(mean > 0.5, "{mean}");
    }

    #[test]
    fn what_is_already_visible_stays() {
        let windows = [Area::new(100.0, 100.0, 600.0, 400.0), Area::new(900.0, 500.0, 700.0, 500.0)];
        assert_eq!(arrange(SCREEN, &windows, 24), windows);
        // Перекрылись, вышли за край или стоят впритык — раскладываем.
        for second in [Area::new(650.0, 300.0, 700.0, 500.0), Area::new(1500.0, 500.0, 700.0, 500.0), Area::new(701.0, 100.0, 600.0, 400.0)] {
            assert_ne!(check(SCREEN, &[windows[0], second], 24), [windows[0], second]);
        }
        // Мелкие окна не растягиваются, даже если места полно.
        let small = Area::new(300.0, 300.0, 400.0, 250.0);
        assert!(check(SCREEN, &[small, small], 24).iter().all(|a| (a.w, a.h) == (400.0, 250.0)));
    }

    #[test]
    fn windows_keep_their_sides_of_the_screen() {
        let (w, h) = (960.0, 540.0);
        let quarters = [Area::new(w, h, w, h), Area::new(0.0, 0.0, w, h), Area::new(0.0, h, w, h), Area::new(w, 0.0, w, h)];
        for (from, to) in quarters.iter().zip(check(SCREEN, &quarters, 24)) {
            assert!((from.center().0 < 960.0) == (to.center().0 < 960.0) && (from.center().1 < 540.0) == (to.center().1 < 540.0), "{from:?} {to:?}");
        }
        let halves = [Area::new(960.0, 0.0, 960.0, 1080.0), Area::new(0.0, 0.0, 960.0, 1080.0)];
        let found = check(SCREEN, &halves, 24);
        assert!(found[1].x + found[1].w < found[0].x);
        // Два развёрнутых на широком экране встают рядом, на высоком широкие — друг под друга; третьему достаётся нижний ряд.
        let pair = check(SCREEN, &[SCREEN; 2], 24);
        assert!(pair[0].y == pair[1].y && pair[0].x < pair[1].x, "{pair:?}");
        let high = Area::new(0.0, 0.0, 1080.0, 1920.0);
        let pair = check(high, &[Area { h: 700.0, ..high }; 2], 24);
        assert!(pair[0].x == pair[1].x && pair[0].y < pair[1].y, "{pair:?}");
        let three = check(SCREEN, &[SCREEN; 3], 24);
        assert!(three[0].y == three[1].y && three[2].y > three[0].y, "{three:?}");

        // Пути короче и пересекаются реже, чем если раздать те же места как попало.
        let mut dice = Dice(5);
        let (mut ours, mut random) = ((0.0, 0), (0.0, 0));
        for i in 0..200 {
            let windows = dice.desktop(SCREEN, 4 + i % 12);
            let found = check(SCREEN, &windows, 24);
            let mut mixed = found.clone();
            mixed.rotate_left(1 + i % 3);
            ours = (ours.0 + travel(&windows, &found), ours.1 + crossings(&windows, &found));
            random = (random.0 + travel(&windows, &mixed), random.1 + crossings(&windows, &mixed));
        }
        println!("путь {:.0} против {:.0}, пересечений {} против {}", ours.0 / 200.0, random.0 / 200.0, ours.1, random.1);
        assert!(ours.0 < random.0 * 0.7 && ours.1 * 4 < random.1, "{ours:?} {random:?}");
    }

    #[test]
    fn closing_one_window_does_not_shuffle_the_rest() {
        // Одинаковые окна идут по порядку, и пропажа одного его не меняет.
        for count in 2..=20 {
            let found = check(SCREEN, &vec![SCREEN; count], 24);
            assert!(found.windows(2).all(|p| p[0].y < p[1].y - 1.0 || (p[0].y - p[1].y).abs() <= 1.0 && p[0].x < p[1].x), "{count}");
        }
        let mut dice = Dice(31);
        let (mut moved, mut turned, mut pairs) = (0.0, 0, 0);
        for i in 0..200 {
            let mut windows = dice.desktop(SCREEN, 5 + i % 12);
            let mut before = check(SCREEN, &windows, 24);
            let gone = dice.roll(0.0, windows.len() as f32 - 0.01) as usize;
            windows.remove(gone);
            before.remove(gone);
            let after = check(SCREEN, &windows, 24);
            assert_eq!(after, arrange(SCREEN, &windows, 24));
            moved += travel(&before, &after) / 200.0;
            for a in 0..before.len() {
                for b in 0..a {
                    let left = |f: &[Area]| f[a].center().0 - f[b].center().0;
                    // Пара поменялась сторонами по-настоящему, а не сдвинулась чуть-чуть.
                    turned += (left(&before) * left(&after) < 0.0 && left(&before).abs().min(left(&after).abs()) > 300.0) as usize;
                    pairs += 1;
                }
            }
        }
        println!("сдвиг {moved:.0}, поменялись сторонами {turned} из {pairs}");
        assert!(moved < 250.0 && turned * 20 < pairs, "{moved} {turned} {pairs}");
    }

    #[test]
    fn forty_windows_do_not_hold_a_frame() {
        let windows = Dice(3).desktop(SCREEN, 40);
        let started = Instant::now();
        for _ in 0..10 {
            arrange(SCREEN, &windows, 24);
        }
        let each = started.elapsed() / 10;
        println!("{each:.1?}");
        assert!(each.as_millis() < 40, "{each:?}");
    }

    /// Рисует раскладки в папку: `QUINTEX_LOOK=<папка> cargo test --profile fast --offline spread::tests::look -- --ignored`.
    #[test]
    #[ignore]
    fn look() {
        let Some(folder) = std::env::var_os("QUINTEX_LOOK") else { return };
        let fonts = Fonts::load().unwrap();
        let tall = Area::new(0.0, 0.0, 1080.0, 1920.0);
        let mut dice = Dice(12);
        let cascade: Vec<Area> = (0..6).map(|i| Area::new(80.0 + 40.0 * i as f32, 60.0 + 40.0 * i as f32, 1100.0, 700.0)).collect();
        let mut strips = dice.desktop(SCREEN, 7);
        strips.extend([Area::new(0.0, 0.0, 1920.0, 60.0), Area::new(1700.0, 0.0, 120.0, 1080.0), Area::new(300.0, 900.0, 1500.0, 110.0)]);
        let mut halves = vec![Area::new(0.0, 0.0, 960.0, 1040.0), Area::new(960.0, 0.0, 960.0, 520.0), Area::new(960.0, 520.0, 960.0, 520.0)];
        halves.push(Area::new(500.0, 300.0, 420.0, 300.0));
        let mut scenes: Vec<(Area, Vec<Area>)> = [1, 2, 3, 5, 7].iter().map(|n| (SCREEN, vec![Area { h: 1040.0, ..SCREEN }; *n])).collect();
        scenes.extend([(SCREEN, cascade), (SCREEN, strips), (SCREEN, halves)]);
        scenes.extend([4, 6, 9, 14, 22, 40].iter().map(|n| (SCREEN, dice.desktop(SCREEN, *n))));
        scenes.extend([5, 12].iter().map(|n| (tall, dice.desktop(tall, *n))));
        for (page, scenes) in scenes.chunks(4).enumerate() {
            let mut sheet = Pixmap::new(1600, 960).unwrap();
            sheet.fill(tiny_skia::Color::from_rgba8(24, 24, 30, 255));
            for (k, (screen, windows)) in scenes.iter().enumerate() {
                let zoom = (780.0 / screen.w).min(460.0 / screen.h);
                let mut cv = Canvas::new(&mut sheet, zoom, &fonts);
                cv.nudge((10.0 + 800.0 * (k % 2) as f32) / zoom, (10.0 + 480.0 * (k / 2) as f32) / zoom);
                cv.rect(*screen, 0.0, Rgb(48, 48, 60), 1.0);
                let place = screen.inset(48.0);
                for (i, (w, a)) in windows.iter().zip(arrange(place, windows, 32)).enumerate() {
                    let c = Rgb::from_hsl(i as f32 * 137.0, 0.6, 0.6);
                    cv.rect(a, 14.0, c, 0.75);
                    cv.line(&[w.center(), a.center()], 4.0, c, 1.0);
                    cv.centered(&i.to_string(), a.center().0, a.center().1, 60.0, Weight::Bold, Rgb(0, 0, 0), 1.0);
                }
            }
            sheet.save_png(std::path::Path::new(&folder).join(format!("spread-{page}.png"))).unwrap();
        }
    }
}
