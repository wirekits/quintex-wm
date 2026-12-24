//! Горячий угол: мышь, задержавшаяся в выбранном углу экрана, открывает обзор окон.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::preset::Corner;
use crate::system;

/// Сколько мышь должна простоять в углу: пролетевшая мимо ничего не откроет.
const STAY: Duration = Duration::from_millis(200);
/// Угол — это столько точек от самого края.
const NEAR: i32 = 3;
/// А настолько нужно отойти, чтобы он сработал снова: рука дрожит.
const AWAY: i32 = 40;

type Point = (i32, i32);

#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Rest {
    #[default]
    Away,
    /// Стоит в этом углу с этой минуты.
    Since(Point, Instant),
    /// Этот угол уже сработал или в нём нажимали: пока мышь не уйдёт, он молчит.
    Spent(Point),
}

/// Последняя точка экрана в выбранном углу.
fn tip(corner: Corner, m: RECT) -> Option<Point> {
    let (right, bottom) = (m.right - 1, m.bottom - 1);
    Some(match corner {
        Corner::Off => return None,
        Corner::TopLeft => (m.left, m.top),
        Corner::TopRight => (right, m.top),
        Corner::BottomLeft => (m.left, bottom),
        Corner::BottomRight => (right, bottom),
    })
}

/// Что дальше и пора ли открывать. `busy` — сейчас не до обзора; спрашиваем об этом, только когда мышь уже в углу.
fn decide(rest: Rest, tip: Option<Point>, cursor: Point, now: Instant, busy: impl FnOnce() -> bool) -> (Rest, bool) {
    let Some(tip) = tip else { return (Rest::Away, false) };
    let far = (cursor.0 - tip.0).abs().max((cursor.1 - tip.1).abs());
    match rest {
        Rest::Spent(at) if at == tip && far <= AWAY => (rest, false),
        _ if far > NEAR => (Rest::Away, false),
        _ if busy() => (Rest::Spent(tip), false),
        Rest::Since(at, since) if at == tip && now - since >= STAY => (Rest::Spent(tip), true),
        Rest::Since(at, _) if at == tip => (rest, false),
        _ => (Rest::Since(tip, now), false),
    }
}

/// Нажата ли кнопка мыши. `waits` — считать и короткие нажатия, которые успели кончиться с прошлого раза.
fn held(waits: bool) -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].into_iter().any(|k| {
        let state = unsafe { GetAsyncKeyState(k.0 as i32) };
        state < 0 || waits && state & 1 != 0
    })
}

/// На экране блокировки и в запросе прав Windows не говорит, где мышь, и вместо неё приходит точка (0, 0).
fn lost() -> bool {
    unsafe { GetCursorPos(&mut POINT::default()) }.is_err()
}

/// Экран, на котором стоит мышь: углы есть у каждого.
fn monitor(cursor: POINT) -> Option<RECT> {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST), &mut info) }.as_bool().then_some(info.rcMonitor)
}

#[derive(Default)]
pub struct Watch(Rest);

impl Watch {
    /// На каждом шаге главного цикла. true — пора открыть обзор.
    pub fn rested(&mut self, corner: Corner, cursor: POINT) -> bool {
        let tip = if corner == Corner::Off { None } else { monitor(cursor).and_then(|m| tip(corner, m)) };
        let waits = matches!(self.0, Rest::Since(..));
        let busy = || held(waits) || lost() || system::fullscreen(true);
        let (rest, open) = decide(self.0, tip, (cursor.x, cursor.y), Instant::now(), busy);
        self.0 = rest;
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: RECT = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
    /// Слева от основного и выше него.
    const SIDE: RECT = RECT { left: -1080, top: -500, right: 0, bottom: 1420 };
    const QUICK: Duration = Duration::from_millis(50);

    /// Мышь стоит по очереди в каждой точке; возвращает, на каких шагах открылся обзор.
    fn walk(corner: Corner, monitor: RECT, steps: &[(Point, bool)]) -> Vec<usize> {
        let (start, mut rest, mut opened) = (Instant::now(), Rest::Away, Vec::new());
        for (i, (cursor, busy)) in steps.iter().enumerate() {
            let (next, open) = decide(rest, tip(corner, monitor), *cursor, start + QUICK * i as u32, || *busy);
            rest = next;
            if open {
                opened.push(i);
            }
        }
        opened
    }

    fn stay(at: Point, count: usize) -> Vec<(Point, bool)> {
        vec![(at, false); count]
    }

    #[test]
    fn a_rested_mouse_opens_once_until_it_leaves() {
        let there = stay((0, 0), 40);
        assert_eq!(walk(Corner::TopLeft, MAIN, &there), [4]);
        // Дрогнувшая рука не открывает второй раз, а ушедшая и вернувшаяся — открывает.
        assert_eq!(walk(Corner::TopLeft, MAIN, &[stay((0, 0), 10), stay((20, 5), 5), stay((0, 0), 20)].concat()), [4]);
        assert_eq!(walk(Corner::TopLeft, MAIN, &[stay((0, 0), 10), stay((90, 5), 1), stay((2, 1), 20)].concat()), [4, 15]);
        // Проскочила или остановилась рядом.
        assert!(walk(Corner::TopLeft, MAIN, &[stay((0, 0), 3), stay((9, 0), 1), stay((0, 0), 3)].concat()).is_empty());
        assert!(walk(Corner::TopLeft, MAIN, &stay((NEAR + 1, 0), 40)).is_empty());
        assert!(walk(Corner::Off, MAIN, &there).is_empty());
    }

    #[test]
    fn pressed_buttons_and_full_screen_keep_it_quiet() {
        // Окно притащили в угол и отпустили: мышь всё ещё там, но обзор не нужен.
        let mut drag = vec![((0, 0), true); 3];
        drag.extend(stay((0, 0), 30));
        assert!(walk(Corner::TopLeft, MAIN, &drag).is_empty());
        // Нажали, пока ждали.
        let mut click = stay((1919, 0), 2);
        click.push(((1919, 0), true));
        click.extend(stay((1919, 0), 30));
        assert!(walk(Corner::TopRight, MAIN, &click).is_empty());
        // Ушли и пришли с пустыми руками.
        click.extend(stay((900, 500), 1));
        click.extend(stay((1919, 0), 6));
        assert_eq!(walk(Corner::TopRight, MAIN, &click), [38]);
        // Вдали от угла о кнопках и чужих окнах не спрашиваем вовсе.
        decide(Rest::Away, Some((0, 0)), (500, 500), Instant::now(), || panic!("незачем"));
    }

    #[test]
    fn every_monitor_has_its_own_corners() {
        let corners = [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight];
        assert_eq!(corners.map(|c| tip(c, MAIN)), [Some((0, 0)), Some((1919, 0)), Some((0, 1079)), Some((1919, 1079))]);
        assert_eq!(corners.map(|c| tip(c, SIDE)), [Some((-1080, -500)), Some((-1, -500)), Some((-1080, 1419)), Some((-1, 1419))]);
        // Угол одного экрана не засчитывается другому, и сработавший не мешает соседнему.
        let now = Instant::now();
        let (here, there) = (tip(Corner::TopLeft, MAIN), tip(Corner::TopLeft, SIDE));
        let (rest, _) = decide(Rest::Spent((0, 0)), there, (-1080, -500), now, || false);
        assert_eq!(rest, Rest::Since((-1080, -500), now));
        assert_eq!(decide(rest, here, (0, 0), now + STAY, || false), (Rest::Since((0, 0), now + STAY), false));
        assert_eq!(decide(rest, there, (-1079, -500), now + STAY, || false), (Rest::Spent((-1080, -500)), true));
    }

    #[test]
    fn switched_off_it_forgets_the_corner() {
        // Точка (0, 0) есть всегда: это угол основного монитора.
        let mut w = Watch(Rest::Spent((0, 0)));
        assert!(!w.rested(Corner::TopLeft, POINT::default()) && w.0 == Rest::Spent((0, 0)));
        assert!(!w.rested(Corner::Off, POINT::default()) && w.0 == Rest::Away);
        // Посреди экрана ждать нечего.
        assert!(!w.rested(Corner::TopLeft, POINT { x: 300, y: 300 }) && w.0 == Rest::Away);
    }
}
