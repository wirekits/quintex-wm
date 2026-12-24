//! Что остров показывает и когда одно сменяет другое. Только решения: ни размеров, ни рисования здесь нет.
//! Главное правило: под мышью ничего само не меняется.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scene {
    /// Свёрнутая пилюля.
    Rest,
    /// Раскрыт мышью: музыка, часы, нагрузка.
    Full,
    Volume,
    Notice,
}

/// Сколько видна громкость после последней перемены.
const VOLUME: Duration = Duration::from_millis(1500);
/// Сколько видно уведомление, если его не трогать, и сколько ему остаётся самое меньшее, если его прервали.
const NOTICE: Duration = Duration::from_secs(5);
const AGAIN: Duration = Duration::from_secs(2);
/// Сколько ещё видно то, с чего только что ушла мышь.
const LEAVE: Duration = Duration::from_millis(600);
/// Остров вырос под мышью, а нажать собирались на то, что под ним: такие нажатия не в счёт.
const RIPE: Duration = Duration::from_millis(300);
/// Столько не бывает между кадрами: остров был спрятан, и громкость меняли без него.
const AWAY: Duration = Duration::from_secs(1);

/// Что известно в этом кадре.
#[derive(Debug, Clone, Copy)]
pub struct Sight {
    pub now: Instant,
    /// Мышь над островом, каким он сейчас нарисован.
    pub over: bool,
    /// Она сдвинулась с прошлого кадра.
    pub moved: bool,
    /// Громкость только что сменили.
    pub turned: bool,
    /// В очереди есть уведомление.
    pub notice: bool,
}

pub struct Show {
    scene: Scene,
    /// Когда этот вид появился.
    since: Instant,
    last: Instant,
    /// До какого времени видна громкость.
    loud: Instant,
    /// Сколько ещё показывать первое в очереди уведомление.
    left: Duration,
    /// Мышью здесь уже пошевелили. Та, что просто лежала, где вырос остров, его не держит.
    hand: bool,
    /// Мышь осталась над островом, когда он свернулся: пока не уйдёт, раскрываться незачем.
    tired: bool,
    /// Уведомление смахнули или открыли.
    dismissed: bool,
}

impl Show {
    pub fn new(now: Instant) -> Self {
        Self { scene: Scene::Rest, since: now, last: now, loud: now, left: NOTICE, hand: false, tired: false, dismissed: false }
    }

    pub fn scene(&self) -> Scene {
        self.scene
    }

    /// Громкость меняли только что.
    pub fn loud(&self) -> bool {
        self.last < self.loud
    }

    /// Вид на месте достаточно давно, чтобы нажатие предназначалось ему.
    pub fn ripe(&self, now: Instant) -> bool {
        now - self.since >= RIPE
    }

    /// Ползунок двигают мышью: отсчёт начинается заново.
    pub fn touch(&mut self, now: Instant) {
        (self.hand, self.loud) = (true, now + VOLUME);
    }

    /// Первое уведомление больше не нужно; следующий `step` попросит убрать его из очереди.
    pub fn dismiss(&mut self) {
        self.dismissed = true;
    }

    /// Кадр. true — с первым уведомлением покончено: его нужно убрать из очереди до следующего кадра.
    pub fn step(&mut self, s: Sight) -> bool {
        let passed = s.now - std::mem::replace(&mut self.last, s.now);
        let turned = s.turned && passed < AWAY;
        self.tired &= s.over;
        self.hand |= s.over && s.moved;
        let held = s.over && self.hand;
        if turned {
            self.loud = s.now + VOLUME;
        }
        let gone = std::mem::take(&mut self.dismissed);
        let calm = if s.notice { Scene::Notice } else { Scene::Rest };
        let mut done = false;
        let next = match self.scene {
            Scene::Rest | Scene::Full if s.over && !self.tired => Scene::Full,
            Scene::Rest | Scene::Full if turned => Scene::Volume,
            Scene::Rest | Scene::Full => calm,
            Scene::Volume => {
                if held {
                    self.loud = self.loud.max(s.now + LEAVE);
                }
                if self.loud() { Scene::Volume } else { calm }
            }
            Scene::Notice if !s.notice => calm,
            Scene::Notice => {
                self.left = if held { self.left.max(LEAVE) } else { self.left.saturating_sub(passed) };
                done = gone || self.left.is_zero();
                if done {
                    // Место следующего, если он есть; мышь, которая смахивала это, держит и его.
                    (self.left, self.since) = (NOTICE, s.now);
                }
                if turned && !held && !done { Scene::Volume } else { Scene::Notice }
            }
        };
        if next != self.scene {
            match (self.scene, next) {
                (_, Scene::Rest) => self.tired = s.over,
                // Прерванное громкостью должно успеть показаться ещё раз.
                (Scene::Notice, _) => self.left = self.left.max(AGAIN),
                _ => {}
            }
            (self.scene, self.since, self.hand) = (next, s.now, false);
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Остров, время и очередь, в которой уведомления различаются только числом.
    struct Stage {
        show: Show,
        now: Instant,
        over: bool,
        moved: bool,
        turned: bool,
        queue: usize,
    }

    impl Stage {
        fn new() -> Self {
            let now = Instant::now();
            Self { show: Show::new(now), now, over: false, moved: false, turned: false, queue: 0 }
        }

        /// Один кадр через `ms` после прошлого.
        fn frame(&mut self, ms: u64) -> Scene {
            self.now += Duration::from_millis(ms);
            let s = Sight { now: self.now, over: self.over, moved: std::mem::take(&mut self.moved), turned: std::mem::take(&mut self.turned), notice: self.queue > 0 };
            if self.show.step(s) {
                self.queue -= 1;
            }
            self.show.scene()
        }

        fn run(&mut self, ms: u64) -> Scene {
            for _ in 0..ms / 10 {
                self.frame(10);
            }
            self.show.scene()
        }

        fn turn(&mut self) -> Scene {
            self.turned = true;
            self.frame(10)
        }

        fn hover(&mut self) -> Scene {
            (self.over, self.moved) = (true, true);
            self.frame(10)
        }

        fn leave(&mut self) -> Scene {
            self.over = false;
            self.frame(10)
        }
    }

    #[test]
    fn the_mouse_opens_and_closes_it_as_before() {
        let mut s = Stage::new();
        assert_eq!(s.run(5000), Scene::Rest);
        // Раскрывается сразу, даже если мышь уже стояла там.
        s.over = true;
        assert_eq!(s.frame(10), Scene::Full);
        assert_eq!(s.run(60_000), Scene::Full);
        assert_eq!(s.leave(), Scene::Rest);
    }

    #[test]
    fn volume_shows_at_once_and_folds_after_the_last_change() {
        let mut s = Stage::new();
        assert_eq!(s.turn(), Scene::Volume);
        for _ in 0..5 {
            assert_eq!(s.run(1300), Scene::Volume);
            s.turn();
        }
        assert_eq!(s.run(1400), Scene::Volume);
        assert_eq!(s.run(200), Scene::Rest);
    }

    #[test]
    fn a_mouse_on_the_slider_holds_it_but_a_forgotten_one_does_not() {
        let mut s = Stage::new();
        s.turn();
        assert_eq!(s.hover(), Scene::Volume);
        assert_eq!(s.run(20_000), Scene::Volume);
        assert_eq!(s.leave(), Scene::Volume);
        assert_eq!(s.run(500), Scene::Volume);
        assert_eq!(s.run(200), Scene::Rest);
        // Лежащая мышь: остров вырос под ней и сворачивается вовремя, а сворачиваясь, не раскрывается во весь размер.
        s.turn();
        s.over = true;
        assert_eq!(s.run(1400), Scene::Volume);
        assert_eq!(s.run(300), Scene::Rest);
        assert_eq!(s.run(300), Scene::Rest);
        s.leave();
        assert_eq!(s.hover(), Scene::Full);
        // Тянут за край острова: мышь уже не над ним.
        let mut s = Stage::new();
        s.turn();
        for _ in 0..10 {
            s.show.touch(s.now);
            assert_eq!(s.run(1000), Scene::Volume);
        }
        assert_eq!(s.run(600), Scene::Rest);
    }

    #[test]
    fn volume_does_not_move_what_the_user_opened() {
        let mut s = Stage::new();
        s.hover();
        assert_eq!(s.turn(), Scene::Full);
        // Но о перемене раскрытый вид знает.
        assert!(s.show.loud());
        assert_eq!(s.run(1600), Scene::Full);
        assert!(!s.show.loud());
        s.turn();
        assert_eq!(s.leave(), Scene::Rest);
        // Уведомление под мышью громкость тоже не сдвинет.
        s.queue = 1;
        s.frame(10);
        s.hover();
        assert_eq!(s.turn(), Scene::Notice);
        assert_eq!(s.leave(), Scene::Notice);
    }

    #[test]
    fn changes_made_while_hidden_are_old_news() {
        let mut s = Stage::new();
        s.frame(10);
        s.turned = true;
        assert_eq!(s.frame(90_000), Scene::Rest);
        assert_eq!(s.turn(), Scene::Volume);
    }

    #[test]
    fn notices_come_one_by_one() {
        let mut s = Stage::new();
        s.queue = 3;
        assert_eq!(s.frame(10), Scene::Notice);
        assert_eq!((s.run(4900), s.queue), (Scene::Notice, 3));
        assert_eq!((s.run(200), s.queue), (Scene::Notice, 2));
        assert_eq!((s.run(5000), s.queue), (Scene::Notice, 1));
        assert_eq!((s.run(5000), s.queue), (Scene::Rest, 0));
    }

    #[test]
    fn the_mouse_holds_a_notice_and_dismisses_it() {
        let mut s = Stage::new();
        s.queue = 2;
        s.frame(10);
        assert!(!s.show.ripe(s.now));
        s.hover();
        assert_eq!((s.run(30_000), s.queue), (Scene::Notice, 2));
        assert!(s.show.ripe(s.now));
        s.show.dismiss();
        assert_eq!((s.frame(10), s.queue), (Scene::Notice, 1));
        // Второе нажатие подряд следующему не достанется, а мышь держит и его.
        assert!(!s.show.ripe(s.now));
        assert_eq!((s.run(30_000), s.queue), (Scene::Notice, 1));
        s.show.dismiss();
        s.frame(10);
        assert_eq!((s.frame(10), s.queue), (Scene::Rest, 0));
        // Мышь ещё над островом: он сворачивается, а не раскрывается.
        assert_eq!(s.run(1000), Scene::Rest);
        s.leave();
        assert_eq!(s.hover(), Scene::Full);
        // Отпущенное видно ещё немного.
        s.leave();
        s.queue = 1;
        s.hover();
        assert_eq!(s.run(1000), Scene::Full);
        assert_eq!(s.leave(), Scene::Notice);
        s.run(4800);
        s.hover();
        s.run(9000);
        s.leave();
        assert_eq!(s.run(500), Scene::Notice);
        assert_eq!(s.run(200), Scene::Rest);
    }

    #[test]
    fn volume_interrupts_a_notice_and_gives_it_back() {
        let mut s = Stage::new();
        s.queue = 1;
        s.run(4500);
        assert_eq!(s.turn(), Scene::Volume);
        s.run(1400);
        assert_eq!((s.run(200), s.queue), (Scene::Notice, 1));
        assert_eq!((s.run(1700), s.queue), (Scene::Notice, 1));
        assert_eq!((s.run(500), s.queue), (Scene::Rest, 0));
        // Пришедшее во время громкости ждёт её конца; отозванное исчезает само.
        s.turn();
        s.queue = 1;
        assert_eq!(s.run(1300), Scene::Volume);
        assert_eq!(s.run(300), Scene::Notice);
        s.queue = 0;
        assert_eq!(s.frame(10), Scene::Rest);
    }
}
