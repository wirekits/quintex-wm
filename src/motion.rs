//! Движение. Всё считается от прошедшего времени, а не от числа кадров, поэтому одинаково на 60 и на 240 Гц.
//! Шаг 0 значит «анимации выключены»: значения сразу становятся такими, какими должны.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::preset::Flip;

pub fn mix(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

/// Быстро трогается и мягко останавливается. 0..1 -> 0..1.
pub fn out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// То же, но с перелётом: чем больше `bounce`, тем он заметнее.
pub fn back(t: f32, bounce: f32) -> f32 {
    let (k, t) = (1.7 * bounce, t.clamp(0.0, 1.0) - 1.0);
    1.0 + (k + 1.0) * t.powi(3) + k * t.powi(2)
}

/// Плавно приближает `now` к `target`; за `time` секунд проходит две трети пути.
pub fn ease(now: f32, target: f32, step: f32, time: f32) -> f32 {
    glide(now, target, step, time, 0.003)
}

/// То же, но с другой точностью: ближе `rest` считаем, что приехали.
pub fn glide(now: f32, target: f32, step: f32, time: f32, rest: f32) -> f32 {
    if step <= 0.0 {
        return target;
    }
    let next = target + (now - target) * (-step / time).exp();
    if (next - target).abs() < rest { target } else { next }
}

/// Пружина: помнит скорость, поэтому не дёргается, когда цель меняется на полпути.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Spring {
    pub at: f32,
    pub speed: f32,
}

impl Spring {
    pub fn new(at: f32) -> Self {
        Self { at, speed: 0.0 }
    }

    /// `time` — примерно за сколько доходит, `bounce` 0..1 — насколько пружинит, `rest` — точность.
    /// Возвращает true, пока движется.
    pub fn follow(&mut self, target: f32, step: f32, time: f32, bounce: f32, rest: f32) -> bool {
        let far = (self.at - target).abs();
        if step <= 0.0 || far < rest && self.speed.abs() < rest * 12.0 {
            *self = Self::new(target);
            return far > 0.0;
        }
        let pull = std::f32::consts::TAU / time.max(0.02);
        let brake = 2.0 * pull * (1.0 - 0.62 * bounce.clamp(0.0, 1.0));
        // Мелкими шагами: на редких кадрах пружина иначе разлетелась бы.
        let n = (step * pull / 0.2).ceil().clamp(1.0, 60.0);
        let h = step / n;
        for _ in 0..n as usize {
            self.speed += (pull * pull * (target - self.at) - brake * self.speed) * h;
            self.at += self.speed * h;
        }
        true
    }
}

struct Tween {
    key: u64,
    at: Spring,
    used: bool,
}

/// Анимация по обращению: рисующий код спрашивает значение по ключу, а оно само едет к цели.
/// Впервые спрошенное сразу стоит на месте, а чего в прошлом кадре не спросили, забывается.
#[derive(Default)]
pub struct Tweens {
    step: Cell<f32>,
    busy: Cell<bool>,
    first: Cell<bool>,
    all: RefCell<Vec<Tween>>,
}

impl Tweens {
    /// Начало кадра.
    pub fn begin(&self, step: f32) {
        self.step.set(step);
        self.busy.set(false);
        let mut all = self.all.borrow_mut();
        self.first.set(all.is_empty());
        all.retain_mut(|t| std::mem::take(&mut t.used));
    }

    /// Прошлого кадра не было: всё должно стоять на местах.
    pub fn first(&self) -> bool {
        self.first.get()
    }

    /// Что-то ещё в пути: нужен следующий кадр.
    pub fn busy(&self) -> bool {
        self.busy.get()
    }

    fn change(&self, key: impl Hash, start: f32, change: impl FnOnce(&mut Spring, f32) -> bool) -> f32 {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        let key = hasher.finish();
        let mut all = self.all.borrow_mut();
        let i = all.iter().position(|t| t.key == key).unwrap_or_else(|| {
            all.push(Tween { key, at: Spring::new(start), used: false });
            all.len() - 1
        });
        let tween = &mut all[i];
        // Второй раз за кадр не двигаем.
        if !std::mem::replace(&mut tween.used, true) && change(&mut tween.at, self.step.get()) {
            self.busy.set(true);
        }
        tween.at.at
    }

    pub fn to(&self, key: impl Hash, target: f32, time: f32, rest: f32) -> f32 {
        self.from(key, target, target, time, rest)
    }

    /// Впервые спрошенное начинает путь со `start`.
    pub fn from(&self, key: impl Hash, start: f32, target: f32, time: f32, rest: f32) -> f32 {
        self.change(key, start, |s, step| {
            s.at = glide(s.at, target, step, time, rest);
            s.at != target
        })
    }

    pub fn spring(&self, key: impl Hash, target: f32, time: f32, bounce: f32, rest: f32) -> f32 {
        self.change(key, target, |s, step| s.follow(target, step, time, bounce, rest))
    }

    /// Подсветка: загорается быстро, гаснет медленнее.
    pub fn lit(&self, key: impl Hash, on: bool) -> f32 {
        self.to(key, if on { 1.0 } else { 0.0 }, if on { 0.045 } else { 0.12 }, 0.01)
    }

    /// Переключатель: 0..1.
    pub fn flip(&self, key: impl Hash, on: bool) -> f32 {
        self.to(key, if on { 1.0 } else { 0.0 }, 0.07, 0.004)
    }
}

/// Кусок надписи: текст, отступ слева, сдвиг вниз в долях кегля и прозрачность.
pub type Piece = (String, f32, f32, f32);

/// Надпись, в которой сменившиеся знаки прокатываются, как на табло.
#[derive(Debug, Default, Clone)]
pub struct Reel {
    was: String,
    now: String,
    /// Сколько смены уже прошло; 1 — всё на месте.
    t: f32,
}

impl Reel {
    /// Сколько длится смена.
    const TIME: f32 = 0.38;

    /// true — нужно перерисовать.
    pub fn follow(&mut self, text: &str, step: f32) -> bool {
        if self.now != text {
            let was = std::mem::replace(&mut self.now, text.to_string());
            let first = was.is_empty() || step <= 0.0;
            (self.was, self.t) = (was, if first { 1.0 } else { 0.0 });
            return true;
        }
        if self.t < 1.0 {
            self.t = if step > 0.0 { (self.t + step / Self::TIME).min(1.0) } else { 1.0 };
            return true;
        }
        false
    }

    /// Из чего сейчас состоит надпись `text`; `wide` меряет ширину.
    pub fn pieces(&self, text: &str, flip: Flip, wide: impl Fn(&str) -> f32) -> Vec<Piece> {
        if self.t >= 1.0 || flip == Flip::Off || self.now != text {
            return vec![(text.to_string(), 0.0, 0.0, 1.0)];
        }
        let shift = if flip == Flip::Roll { 0.62 } else { 0.0 };
        let (come, gone) = (out(self.t), out(self.t * 1.35));
        let change = |out: &mut Vec<Piece>, was: &str, now: &str, x: f32| {
            out.push((was.to_string(), x, -shift * gone, 1.0 - gone));
            out.push((now.to_string(), x, shift * (1.0 - come), come));
        };
        let mut all = Vec::new();
        if self.was.chars().count() != self.now.chars().count() {
            change(&mut all, &self.was, &self.now, 0.0);
            return all;
        }
        let mut still = (0, 0);
        let mut old = self.was.chars();
        for (i, c) in self.now.char_indices() {
            let end = i + c.len_utf8();
            let was = old.next().unwrap_or(c);
            if was == c {
                still.1 = end;
                continue;
            }
            if still.1 > still.0 {
                all.push((self.now[still.0..still.1].to_string(), wide(&self.now[..still.0]), 0.0, 1.0));
            }
            still = (end, end);
            change(&mut all, was.encode_utf8(&mut [0; 4]), &self.now[i..end], wide(&self.now[..i]));
        }
        if still.1 > still.0 {
            all.push((self.now[still.0..still.1].to_string(), wide(&self.now[..still.0]), 0.0, 1.0));
        }
        all.retain(|p| p.3 > 0.01);
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_does_not_depend_on_the_frame_rate() {
        let run = |frames: usize| (0..frames).fold(0.0, |v, _| ease(v, 1.0, 0.2 / frames as f32, 0.1));
        assert!((run(12) - run(48)).abs() < 0.001);
        let run = |frames: usize| {
            let mut s = Spring::default();
            for _ in 0..frames {
                s.follow(1.0, 0.2 / frames as f32, 0.4, 0.4, 0.001);
            }
            s.at
        };
        assert!((run(12) - run(48)).abs() < 0.03, "{} {}", run(12), run(48));
    }

    #[test]
    fn springs_settle_and_bounce_only_when_asked() {
        for (bounce, over) in [(0.0, false), (0.8, true)] {
            for step in [0.004, 0.0133, 0.1] {
                let mut s = Spring::default();
                let mut most: f32 = 0.0;
                let mut frames = 0;
                while frames < 400 && s.follow(100.0, step, 0.3, bounce, 0.2) {
                    most = most.max(s.at);
                    frames += 1;
                }
                assert!(frames < 400 && s == Spring::new(100.0), "{bounce} {step} {s:?}");
                assert!(!over || step > 0.05 || most > 103.0, "{bounce} {step} {most}");
                assert!(over || most < 101.5, "{bounce} {step} {most}");
            }
        }
    }

    #[test]
    fn without_animations_everything_is_instant() {
        assert_eq!(ease(0.0, 5.0, 0.0, 1.0), 5.0);
        let mut s = Spring { at: 3.0, speed: 50.0 };
        assert!(s.follow(1.0, 0.0, 0.3, 1.0, 0.1) && s == Spring::new(1.0));
        let t = Tweens::default();
        for target in [0.0, 1.0, 0.4] {
            t.begin(0.0);
            assert_eq!(t.to("a", target, 0.1, 0.01), target);
            assert!(!t.busy());
        }
    }

    #[test]
    fn tweens_start_in_place_move_and_forget() {
        let t = Tweens::default();
        t.begin(0.016);
        assert_eq!(t.lit(1, false), 0.0);
        assert!(!t.busy());
        t.begin(0.016);
        let first = t.lit(1, true);
        assert!(first > 0.0 && first < 1.0 && t.busy());
        // Второе обращение в том же кадре ничего не ускоряет.
        assert_eq!(t.lit(1, true), first);
        for _ in 0..60 {
            t.begin(0.016);
            t.lit(1, true);
        }
        assert!(!t.busy());
        t.begin(0.016);
        t.begin(0.016);
        assert_eq!(t.lit(1, false), 0.0);
    }

    #[test]
    fn only_changed_characters_roll() {
        let mut r = Reel::default();
        assert!(r.follow("12:59", 0.016));
        assert!(!r.follow("12:59", 0.016));
        assert!(r.follow("12:58", 0.016) && r.follow("12:58", 0.1));
        let wide = |s: &str| s.len() as f32;
        let all = r.pieces("12:58", Flip::Roll, wide);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0], ("12:5".into(), 0.0, 0.0, 1.0));
        assert!(all[1].0 == "9" && all[1].1 == 4.0 && all[1].2 < 0.0 && all[2].0 == "8" && all[2].2 > 0.0);
        assert_eq!(r.pieces("12:58", Flip::Off, wide).len(), 1);
        while r.follow("12:58", 0.1) {}
        assert_eq!(r.pieces("12:58", Flip::Roll, wide), [("12:58".to_string(), 0.0, 0.0, 1.0)]);
        // Другая длина: меняется вся надпись.
        r.follow("1:00", 0.016);
        assert!(r.pieces("1:00", Flip::Roll, wide).iter().any(|p| p.0 == "12:58"));
        assert!(r.follow("Привет", 0.0) && !r.follow("Привет", 0.0));
    }
}
