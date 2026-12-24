//! Окно плавно переезжает в новый прямоугольник: его развернули, вернули, прилепили к краю или переставил тайлинг.
//! Настоящее окно на это время спрятано, а от старого места к новому едет его живая копия. Содержимое не тянется,
//! как резина: растущее окно открывается, словно из-под шторки, и текст в нём стоит на месте.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::core::Result;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::DirectComposition::IDCompositionRectangleClip;
use windows::Win32::Graphics::Dwm::{DwmFlush, DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{CreateWaitableTimerExW, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::draw::Area;
use crate::flight::{Pace, Pilot, Seen, IDLE};
use crate::motion::{self, Spring};
use crate::stage::*;

/// За сколько секунд окно доезжает.
const TIME: f32 = 0.27;
/// Сдвиг поменьше анимации не стоит: окно просто встаёт на место.
const LEAP: f32 = 24.0;
/// Столько растущее окно ждёт на старом месте, пока программа нарисует себя в новом размере.
const LATE: Duration = Duration::from_millis(40);
/// Столько ждём, пока программа встанет, куда просили, и дорисует себя.
const PATIENCE: Duration = Duration::from_millis(300);
/// Дольше этого за один кадр окна не прячем и не показываем, пока остальные ещё едут.
const BUDGET: Duration = Duration::from_millis(5);

thread_local! {
    /// Номера вопросов, на которые программы ответили.
    static ANSWERS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "system" fn answered(_: HWND, _: u32, question: usize, _: LRESULT) {
    ANSWERS.with(|a| a.borrow_mut().push(question));
}

/// Видимая часть окна: без прозрачных полей, за которые его растягивают мышью.
pub fn visible(hwnd: HWND, place: Area) -> Area {
    let mut r = RECT::default();
    let known = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, (&mut r as *mut RECT).cast(), std::mem::size_of::<RECT>() as u32) };
    if known.is_err() || r.right <= r.left || r.bottom <= r.top {
        return place;
    }
    let seen = Area::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    // Пока окно на полпути, Windows может ответить ещё про старое место.
    if apart(seen, place) > 40.0 { place } else { seen }
}

/// Ставит чужое окно на место. Ответа не ждём: программа может висеть.
pub fn put(hwnd: isize, to: Area) {
    let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS;
    let _ = unsafe { SetWindowPos(window(hwnd), None, to.x as i32, to.y as i32, to.w as i32, to.h as i32, flags) };
}

/// Самое большое расстояние между одинаковыми краями.
fn apart(a: Area, b: Area) -> f32 {
    let far = |p: f32, q: f32| (p - q).abs();
    far(a.x, b.x).max(far(a.y, b.y)).max(far(a.x + a.w, b.x + b.w)).max(far(a.y + a.h, b.y + b.h))
}

/// Во сколько раз растянуть содержимое, чтобы оно закрыло `shown`. `source` — сколько его в окне всего,
/// `drawn` — сколько из этого программа успела нарисовать. Лишнее просто не видно.
fn stretch(shown: f32, source: f32, drawn: f32) -> f32 {
    shown / shown.min(source).min(drawn).max(1.0)
}

/// Как поставить окно в самом начале пути. Растущему окну нужен новый размер сразу, а сжимается оно в конце:
/// пока копия больше, ей есть что показать. None — трогать ещё рано.
fn first(now: Area, want: Area) -> Option<Area> {
    let both = Area::new(want.x, want.y, want.w.max(now.w), want.h.max(now.h));
    (both == want || (both.w, both.h) != (now.w, now.h)).then_some(both)
}

/// Края копии на пружинах: левый, верхний, правый, нижний.
#[derive(Debug, Clone, Copy)]
struct Edges([Spring; 4]);

impl Edges {
    fn new(at: Area) -> Self {
        Self([at.x, at.y, at.x + at.w, at.y + at.h].map(Spring::new))
    }

    fn area(&self) -> Area {
        let [l, t, r, b] = self.0.map(|s| s.at);
        Area::new(l, t, (r - l).max(1.0), (b - t).max(1.0))
    }

    /// Почти приехало. Упругое окно сначала пролетает место насквозь, поэтому важна и скорость.
    fn near(&self, to: Area) -> bool {
        apart(self.area(), to) < 1.5 && self.0.iter().all(|s| s.speed.abs() < 45.0)
    }

    /// true — ещё едет.
    fn follow(&mut self, to: Area, step: f32, bounce: f32) -> bool {
        let to = [to.x, to.y, to.x + to.w, to.y + to.h];
        self.0.iter_mut().zip(to).fold(false, |busy, (s, to)| s.follow(to, step, TIME, bounce, 0.4) | busy)
    }
}

/// Куда окно ещё предстоит поставить.
struct Want {
    place: Area,
    /// Когда программу попросили встать туда окончательно.
    sent: Option<Instant>,
}

/// Окно, которое едет к новому месту.
pub struct Slide {
    pub hwnd: isize,
    double: Double,
    clip: IDCompositionRectangleClip,
    /// Где сейчас видимая часть копии.
    edges: Edges,
    /// Где настоящее окно, его видимая часть и когда оно двигалось в последний раз.
    place: Area,
    seen: Area,
    moved: Instant,
    zoomed: bool,
    want: Option<Want>,
    /// Куда просили, а оно не встало: у программы свой наименьший размер.
    refused: Option<Area>,
    /// Ещё не тронулось.
    waits: bool,
    /// Во сколько раз содержимое растянуто сверх того, без чего копию не закрыть.
    extra: Point,
    /// Размер до последней перемены: столько в окне точно нарисовано.
    drawn: Point,
    /// Вопрос, на который программа ответит, когда разберётся с новым размером.
    asked: Option<(usize, Instant)>,
    /// Сколько кадров настоящее окно уже показано под копией.
    landed: u32,
    /// Сколько кадров копия уже на месте, а другие ещё едут.
    idle: u32,
    pace: Option<Pace>,
}

impl Slide {
    unsafe fn new(stage: &Stage, hwnd: isize, place: Area, from: Area) -> Result<Self> {
        let h = window(hwnd);
        let double = Double::new(stage, h, (place.w, place.h), (1, 1))?;
        let clip = stage.device.CreateRectangleClip()?;
        double.group.SetClip(&clip)?;
        let (seen, now) = (visible(h, place), Instant::now());
        let mut s = Self {
            hwnd,
            double,
            clip,
            edges: Edges::new(from),
            place,
            seen,
            moved: now,
            zoomed: IsZoomed(h).as_bool(),
            want: None,
            refused: None,
            waits: seen.w > from.w || seen.h > from.h,
            extra: (1.0, 1.0),
            drawn: (from.w, from.h),
            asked: None,
            landed: 0,
            idle: 0,
            pace: None,
        };
        s.round()?;
        if (from.w, from.h) != (seen.w, seen.h) {
            s.question();
        }
        s.pose()?;
        Ok(s)
    }

    /// У развёрнутого окна углы прямые.
    unsafe fn round(&self) -> Result<()> {
        let r = if self.zoomed { 0.0 } else { 8.0 * GetDpiForWindow(window(self.hwnd)) as f32 / 96.0 };
        let c = &self.clip;
        c.SetTopLeftRadiusX2(r)?;
        c.SetTopLeftRadiusY2(r)?;
        c.SetTopRightRadiusX2(r)?;
        c.SetTopRightRadiusY2(r)?;
        c.SetBottomLeftRadiusX2(r)?;
        c.SetBottomLeftRadiusY2(r)?;
        c.SetBottomRightRadiusX2(r)?;
        c.SetBottomRightRadiusY2(r)
    }

    /// Отвечает программа между делами, то есть когда новый размер уже переварила. Мы её не ждём.
    unsafe fn question(&mut self) {
        let number = self.asked.map_or(self.hwnd as usize, |a| a.0).wrapping_add(1);
        let sent = SendMessageCallbackW(window(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0), Some(answered), number);
        self.asked = sent.is_ok().then(|| (number, Instant::now()));
    }

    /// Какое место займёт видимая часть, когда окно встанет в `place`.
    fn inside(&self, place: Area) -> Area {
        let (p, s) = (self.place, self.seen);
        Area::new(place.x + s.x - p.x, place.y + s.y - p.y, (place.w + s.w - p.w).max(1.0), (place.h + s.h - p.h).max(1.0))
    }

    /// Где сейчас было бы всё окно вместе с полями.
    pub fn outline(&self) -> Area {
        let (at, p, s) = (self.edges.area(), self.place, self.seen);
        Area::new(at.x + p.x - s.x, at.y + p.y - s.y, at.w + p.w - s.w, at.h + p.h - s.h)
    }

    fn goal(&self) -> Area {
        self.want.as_ref().map_or(self.seen, |w| self.inside(w.place))
    }

    /// Во сколько раз растянуть содержимое, если в окне уже нарисовано `drawn`.
    fn scale(&self, drawn: Point) -> Point {
        let at = self.edges.area();
        (stretch(at.w, self.seen.w, drawn.0), stretch(at.h, self.seen.h, drawn.1))
    }

    unsafe fn pose(&self) -> Result<()> {
        let (at, size, least) = (self.edges.area(), self.double.size, self.scale((f32::MAX, f32::MAX)));
        let scale = (least.0 * self.extra.0, least.1 * self.extra.1);
        // Поле слева и сверху уходит за край.
        let (left, top) = (self.seen.x - self.place.x, self.seen.y - self.place.y);
        self.clip.SetLeft2(at.x)?;
        self.clip.SetTop2(at.y)?;
        self.clip.SetRight2(at.x + at.w)?;
        self.clip.SetBottom2(at.y + at.h)?;
        self.double.pose(1.0, |u, v| (at.x + (u * size.0 - left) * scale.0, at.y + (v * size.1 - top) * scale.1))
    }

    /// Просит программу переставить окно.
    unsafe fn ask(&mut self, to: Area) {
        let start = first(self.place, to);
        if let Some(at) = start {
            put(self.hwnd, at);
        }
        self.want = Some(Want { place: to, sent: (start == Some(to)).then(Instant::now) });
        self.refused = None;
    }

    /// Программа передвинула настоящее окно.
    unsafe fn update(&mut self, now: Area) -> Result<()> {
        let h = window(self.hwnd);
        if (now.w, now.h) != self.double.size {
            self.double.resize((now.w, now.h))?;
            self.drawn = (self.seen.w, self.seen.h);
            self.question();
        }
        (self.place, self.seen, self.moved) = (now, visible(h, now), Instant::now());
        let zoomed = IsZoomed(h).as_bool();
        if zoomed != self.zoomed {
            // Окно развернули или вернули, пока мы его везли: слушаемся.
            (self.zoomed, self.want) = (zoomed, None);
            self.round()?;
        }
        Ok(())
    }

    /// Ставит окно окончательно, когда копия почти сжалась, и забывает о просьбе, когда она исполнена или отвергнута.
    unsafe fn settle(&mut self, moving: bool) {
        let (at, to, place, moved) = (self.edges.area(), self.goal(), self.place, self.moved);
        let Some(w) = &mut self.want else { return };
        match w.sent {
            None if !moving || at.w <= to.w * 1.06 && at.h <= to.h * 1.06 => {
                put(self.hwnd, w.place);
                w.sent = Some(Instant::now());
            }
            Some(sent) if place == w.place || sent.elapsed() > PATIENCE || moved > sent && moved.elapsed() > PATIENCE / 6 => {
                self.refused = Some(w.place).filter(|to| *to != place);
                self.want = None;
            }
            _ => {}
        }
    }

    /// Один кадр. true — копия стоит там же, где настоящее окно.
    unsafe fn frame(&mut self, step: f32, bounce: f32) -> Result<bool> {
        let bounce = if self.zoomed { 0.0 } else { bounce };
        let waited = self.asked.map(|(_, since)| since.elapsed()).filter(|t| *t < PATIENCE);
        self.waits &= waited.is_some_and(|t| t < LATE);
        let moving = self.waits || self.edges.follow(self.goal(), step, bounce);
        self.settle(moving);
        // Программа опаздывает: вместо пустого места растягиваем то, что она нарисовала раньше.
        let whole = (f32::MAX, f32::MAX);
        let (to, least) = (self.scale(if waited.is_some() { self.drawn } else { whole }), self.scale(whole));
        let near = |now: f32, to: f32| if to > now { to } else { motion::glide(now, to, step, 0.05, 0.002) };
        self.extra = (near(self.extra.0, to.0 / least.0), near(self.extra.1, to.1 / least.1));
        self.pose()?;
        let drawn = waited.is_none() && self.extra == (1.0, 1.0);
        Ok(self.want.is_none() && drawn && self.edges.near(self.seen))
    }
}

/// Мышь держит окно за заголовок или за край.
pub struct Hold {
    pub hwnd: isize,
    pub edge: bool,
}

/// Прыгнуло окно само или его везёт мышь. `pressed` — кнопка мыши нажата, `turned` — окно развернули или вернули,
/// `sized` — сменился размер.
fn leapt(shift: f32, hold: Option<bool>, pressed: bool, turned: bool, sized: bool) -> bool {
    let free = match hold {
        // Под конец перетаскивания окно может прилипнуть к краю экрана. Но пока кнопка нажата, оно едет за мышью.
        Some(edge) => !edge && !pressed && sized,
        // Двойной щелчок по заголовку разворачивает окно ещё до того, как кнопку отпустят.
        None => !pressed || turned,
    };
    free && shift >= LEAP
}

impl Pilot {
    fn sliding(&self, hwnd: isize) -> Option<usize> {
        self.slides.iter().position(|s| s.hwnd == hwnd)
    }

    /// Смотрит, не прыгнуло ли окно на новое место.
    pub unsafe fn look(&mut self, hwnd: isize) {
        let h = window(hwnd);
        if self.taken(hwnd) || self.sliding(hwnd).is_some() {
            return;
        }
        let Some(was) = self.seen.get_mut(&hwnd) else { return };
        if IsIconic(h).as_bool() || !IsWindowVisible(h).as_bool() {
            was.away = true;
            return;
        }
        let Some(now) = place(h).filter(|now| *now != was.place || was.away) else { return };
        let fresh = Seen { since: was.since, flown: was.flown, refused: was.refused, ..Seen::of(h, now) };
        let (from, turned, sized) = (was.visible, was.zoomed != fresh.zoomed, (was.place.w, was.place.h) != (now.w, now.h));
        // Только что открытое окно ещё само ищет себе место.
        let ripe = !was.away && was.since.elapsed() > Duration::from_millis(500);
        let shift = apart(from, fresh.visible);
        self.seen.insert(hwnd, fresh);
        let hold = self.hold.as_ref().filter(|p| p.hwnd == hwnd).map(|p| p.edge);
        let pressed = GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 && !cfg!(test);
        // Своими окнами мы двигаем сами.
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if ripe && pid != std::process::id() && self.morphs() && leapt(shift, hold, pressed, turned, sized) && screens() == self.screens && flies(h) && !cloaked(h) && self.stage.over(h).is_ok() {
            self.slide(hwnd, now, from, None);
        }
    }

    /// Подменяет окно копией, которая поедет от `from` к настоящему окну, а если оно ещё не на месте — к `want`.
    unsafe fn slide(&mut self, hwnd: isize, now: Area, from: Area, want: Option<Area>) -> bool {
        let (h, started) = (window(hwnd), Instant::now());
        let ready = Slide::new(&self.stage, hwnd, now, from).and_then(|s| self.stage.device.Commit().map(|_| s));
        let copied = started.elapsed();
        let mut s = match ready {
            Ok(s) => s,
            Err(e) => {
                note(|| format!("{hwnd:x}: копии нет, {e}"));
                return false;
            }
        };
        if !self.cloak(hwnd, true) {
            s.double.remove(&self.stage);
            let _ = self.stage.device.Commit();
            note(|| format!("{hwnd:x}: на время переезда спрятать не вышло"));
            return false;
        }
        note(|| format!("{hwnd:x} переезжает: копия {copied:.1?}, готово за {:.1?}, активно {}", started.elapsed(), GetForegroundWindow() == h));
        if let Some(to) = want {
            s.ask(to);
        }
        self.seen.entry(hwnd).or_insert_with(|| Seen::of(h, now));
        self.slides.push(s);
        true
    }

    /// Новые просьбы переставить окна. Копии должны лежать друг на друге так же, как сами окна.
    pub unsafe fn order(&mut self, moves: Vec<(isize, Area)>) {
        unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> BOOL {
            // `list` — указатель на Vec ниже, живёт весь вызов EnumWindows.
            (*(list.0 as *mut Vec<isize>)).push(hwnd.0 as isize);
            TRUE
        }
        if moves.is_empty() {
            return;
        }
        let mut stack: Vec<isize> = Vec::new();
        let _ = EnumWindows(Some(collect), LPARAM(&mut stack as *mut Vec<isize> as isize));
        self.queue.retain(|(h, _)| !moves.iter().any(|m| m.0 == *h));
        self.queue.extend(moves);
        // Берём с конца, а новая копия ложится под прежние, поэтому последним должно быть верхнее окно.
        self.queue.sort_by_key(|(h, _)| std::cmp::Reverse(stack.iter().position(|s| s == h)));
    }

    /// Берётся за окна из очереди. Пока что-то едет, помногу за раз нельзя: пропадут кадры.
    pub unsafe fn serve(&mut self) {
        // Сцена встаёт над самым верхним из них.
        let Some(top) = self.queue.last().map(|(h, _)| window(*h)) else { return };
        let (started, busy) = (Instant::now(), self.flights.len() + self.slides.len() > 0);
        if self.stage.over(top).is_err() {
            return self.queue.drain(..).for_each(|(hwnd, to)| put(hwnd, to));
        }
        while let Some((hwnd, to)) = self.queue.pop() {
            if !self.guide(hwnd, to) {
                put(hwnd, to);
            }
            if busy && started.elapsed() > BUDGET {
                break;
            }
        }
        if !busy && self.slides.len() > 3 {
            // Спрятав много окон разом, Windows пропускает пару кадров. Пусть это случится, пока всё стоит.
            (0..2).for_each(|_| _ = DwmFlush());
        }
    }

    /// Везёт окно в `to`. false — плавно не выйдет.
    unsafe fn guide(&mut self, hwnd: isize, to: Area) -> bool {
        let h = window(hwnd);
        if let Some(i) = self.sliding(hwnd) {
            let s = &self.slides[i];
            if s.want.as_ref().map_or(s.place, |w| w.place) != to && s.refused != Some(to) {
                if std::mem::take(&mut self.slides[i].landed) > 0 {
                    self.cloak(hwnd, true);
                }
                self.slides[i].ask(to);
            }
            return true;
        }
        if !self.morphs() || self.taken(hwnd) || !flies(h) || cloaked(h) || IsHungAppWindow(h).as_bool() {
            return false;
        }
        let Some(now) = place(h) else { return false };
        // Второй раз упрямое окно не дёргаем.
        let refused = self.seen.get(&hwnd).is_some_and(|s| s.refused == Some((to, now)));
        now == to || refused || self.slide(hwnd, now, visible(h, now), Some(to))
    }

    /// Снимает окно с дороги, но не показывает: дальше его повезёт кто-то другой. Потом нужен `finish`.
    pub fn halt(&mut self, hwnd: isize) -> Option<Slide> {
        self.sliding(hwnd).map(|i| self.slides.remove(i))
    }

    /// Показывает настоящее окно, если за него никто не взялся, и убирает копию.
    pub unsafe fn finish(&mut self, s: Slide) {
        #[cfg(test)]
        tests::PACES.lock().unwrap().extend(s.pace.as_ref().map(|p| (p.rate(), p.worst)));
        let h = window(s.hwnd);
        if let Some(w) = s.want.as_ref().filter(|w| w.sent.is_none() && !IsIconic(h).as_bool()) {
            put(s.hwnd, w.place);
        }
        if s.landed == 0 && !self.taken(s.hwnd) {
            self.cloak(s.hwnd, false);
        }
        if let (Some(now), Some(seen)) = (place(h), self.seen.get_mut(&s.hwnd)) {
            *seen = Seen { since: seen.since, flown: seen.flown, refused: s.refused.map(|to| (to, now)), ..Seen::of(h, now) };
        }
        s.double.remove(&self.stage);
    }

    /// Один кадр всех переездов.
    pub unsafe fn morph(&mut self, step: f32) {
        let (speed, bounce) = self.tempo();
        let started = Instant::now();
        let answers = ANSWERS.with(|a| std::mem::take(&mut *a.borrow_mut()));
        let (mut over, mut moving) = (Vec::new(), false);
        for i in 0..self.slides.len() {
            let s = &mut self.slides[i];
            let (hwnd, h) = (s.hwnd, window(s.hwnd));
            let Some(now) = place(h).filter(|_| IsWindowVisible(h).as_bool()) else {
                over.push(hwnd);
                continue;
            };
            s.asked = s.asked.filter(|(n, _)| !answers.contains(n));
            let moved = now != s.place && started.elapsed() < BUDGET;
            if now == s.place {
                s.seen = visible(h, now);
            }
            let updated = if moved { s.update(now) } else { Ok(()) };
            let near = updated.and_then(|_| s.frame(step * speed, bounce));
            let landed = s.landed;
            if let Ok(false) = near {
                match &mut s.pace {
                    Some(p) => p.frame(moved),
                    None => s.pace = Some(Pace::new()),
                }
                moving = true;
            }
            match near {
                Err(_) => over.push(hwnd),
                // Окно снова прыгнуло, едва его показали.
                Ok(false) if landed > 0 => {
                    (s.landed, s.idle) = (0, 0);
                    self.cloak(hwnd, true);
                }
                Ok(false) => {}
                // Когда окно показывают, Windows пропускает кадр-другой: ждём, пока доедут остальные, но недолго.
                Ok(true) if landed == 0 && self.moving && (s.idle < 15 || started.elapsed() > BUDGET) => s.idle += 1,
                Ok(true) => {
                    s.landed += 1;
                    if landed == 0 {
                        self.cloak(hwnd, false);
                    } else if landed > 3 {
                        over.push(hwnd);
                    }
                }
            }
        }
        self.moving = moving;
        for (i, hwnd) in over.into_iter().enumerate() {
            if i > 0 && moving && started.elapsed() > BUDGET {
                break;
            }
            if let Some(s) = self.halt(hwnd) {
                note(|| {
                    let pace = s.pace.as_ref().map(|p| p.told("само окно двигалось")).unwrap_or_default();
                    format!("{hwnd:x} на месте: {pace}, активно {}", GetForegroundWindow() == window(hwnd))
                });
                self.finish(s);
            }
        }
    }
}

/// Как часто смотреть, не прыгнуло ли окно. Событие о новом месте приходит, лишь когда программа перерисовалась, а это
/// бывает и десятки миллисекунд: окно успело бы мелькнуть на новом месте. Окно разворачивает и прилепляет человек,
/// поэтому сразу после щелчка или Win со стрелкой смотрим за активным окном без отдыха.
pub struct Watch {
    only: u32,
    timer: Option<HANDLE>,
    keys: u32,
    alert: Option<Instant>,
}

impl Watch {
    /// Сколько смотрим после нажатия.
    const ALERT: Duration = Duration::from_millis(700);

    pub fn new(only: u32) -> Self {
        let timer = unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }.ok();
        Self { only, timer, keys: 0, alert: None }
    }

    /// Какие из нужных кнопок нажаты.
    fn keys() -> u32 {
        let down = |k: VIRTUAL_KEY| (unsafe { GetAsyncKeyState(k.0 as i32) } < 0) as u32;
        let win = down(VK_LWIN) | down(VK_RWIN);
        down(VK_LBUTTON) | win << 1 | [VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN].into_iter().enumerate().fold(0, |all, (i, k)| all | (down(k) & win) << (2 + i))
    }

    /// Ждёт сообщений, но не дольше, чем можно не смотреть на окна.
    pub unsafe fn wait(&mut self, morphs: bool) {
        let sleep = |timer: Option<&[HANDLE]>, time: u32| {
            MsgWaitForMultipleObjectsEx(timer, time, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        };
        if !morphs {
            return sleep(None, IDLE);
        }
        let keys = Self::keys();
        if std::mem::replace(&mut self.keys, keys) != keys || self.only != 0 {
            self.alert = Some(Instant::now());
        }
        if let Some(timer) = self.timer.filter(|_| self.alert.is_some_and(|t| t.elapsed() < Self::ALERT)) {
            // В сотнях наносекунд; минус — от этого мига.
            if SetWaitableTimer(timer, &-10_000, 0, None, None, false).is_ok() {
                return sleep(Some(&[timer]), IDLE);
            }
        }
        let mut input = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, ..Default::default() };
        let active = GetLastInputInfo(&mut input).as_bool() && GetTickCount().wrapping_sub(input.dwTime) < 1000;
        sleep(None, if active { 15 } else { IDLE });
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(timer) = self.timer {
            let _ = unsafe { CloseHandle(timer) };
        }
    }
}

/// Положение и размер всех экранов вместе. Когда они меняются, окна переставляет сама Windows, и всем сразу.
pub fn screens() -> [i32; 4] {
    [SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN].map(|i| unsafe { GetSystemMetrics(i) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flight::Flights;
    use crate::preset::{Drag, Fly, Motion};
    use std::cell::Cell;
    use std::io::{BufRead, BufReader, Lines, Write};
    use std::process::{Child, ChildStdout, Command, Stdio};
    use std::sync::Mutex;
    use windows::core::{w, Interface};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Accessibility::NotifyWinEvent;

    /// Кадров в секунду и худший кадр каждого законченного переезда.
    pub static PACES: Mutex<Vec<(f32, Duration)>> = Mutex::new(Vec::new());

    const SMALL: Area = Area { x: -4600.0, y: 160.0, w: 1000.0, h: 640.0 };
    const LARGE: Area = Area { x: -4700.0, y: 60.0, w: 1500.0, h: 900.0 };
    const STEP: f32 = 1.0 / 75.0;

    #[test]
    fn a_copy_leaves_from_where_it_is_and_arrives_exactly() {
        for bounce in [0.0, 0.35, 1.0] {
            let mut e = Edges::new(SMALL);
            assert_eq!(e.area(), SMALL);
            (0..5).for_each(|_| assert!(e.follow(LARGE, STEP, bounce)));
            let (half, speed) = (e.area(), e.0[2].speed);
            assert!(half.w > 1100.0 && half.w < 1450.0, "{half:?}");
            // Передумали на полпути: ни скачка, ни остановки, окно разворачивается плавно.
            assert!(e.follow(SMALL, STEP, bounce));
            let next = e.area();
            assert!((next.w - half.w).abs() < 60.0 && e.0[2].speed < speed, "{half:?} {next:?}");
            // Приехавшим окно считается, только когда больше никуда не денется.
            while !e.near(SMALL) {
                assert!(e.follow(SMALL, STEP, bounce));
            }
            let mut rest = e;
            (0..20).for_each(|_| {
                rest.follow(SMALL, STEP, bounce);
                assert!(apart(rest.area(), SMALL) < 2.5, "{bounce} {:?}", rest.area());
            });
            let frames = (0..200).take_while(|_| e.follow(SMALL, STEP, bounce)).count();
            assert!(frames < 40 && e.area() == SMALL, "{bounce} {frames} {:?}", e.area());
        }
    }

    #[test]
    fn a_target_that_keeps_moving_is_followed_evenly() {
        // Границу плиток тянут мышью: новая цель приходит раз в два-три кадра.
        let (mut e, mut to) = (Edges::new(SMALL), SMALL);
        let mut widths = vec![SMALL.w];
        for k in 0..90 {
            if k % 5 == 0 || k % 5 == 2 {
                to.w += 15.0;
            }
            e.follow(to, STEP, 0.35);
            widths.push(e.area().w);
        }
        let steps: Vec<f32> = widths.windows(2).map(|w| w[1] - w[0]).collect();
        // Разогналось и едет ровно, по 6 точек за кадр, без остановок и рывков.
        assert!(steps[20..].iter().all(|s| (4.0..8.0).contains(s)), "{steps:.1?}");
        assert!(to.w - widths[90] < 60.0);
    }

    #[test]
    fn a_growing_window_opens_without_stretching() {
        // Окно растёт с 1000 до 1500: содержимое всё время в своём размере.
        for shown in [1000.0, 1200.0, 1499.0, 1500.0] {
            assert_eq!(stretch(shown, 1500.0, 1500.0), 1.0);
        }
        // Программа ещё не нарисовала новое: показывается только старое.
        assert_eq!(stretch(1200.0, 1500.0, 1000.0), 1.2);
        // Уже сжавшееся окно закрывает всю копию, пока она больше него, а на перелёте чуть тянется.
        assert_eq!(stretch(1500.0, 1000.0, 1500.0), 1.5);
        assert_eq!(stretch(1530.0, 1500.0, 1500.0), 1.02);
    }

    #[test]
    fn the_real_window_grows_at_once_and_shrinks_at_the_end() {
        let at = |x: f32, w: f32, h: f32| Area::new(x, 0.0, w, h);
        let now = at(0.0, 800.0, 600.0);
        assert_eq!(first(now, at(50.0, 800.0, 600.0)), Some(at(50.0, 800.0, 600.0)));
        assert_eq!(first(now, at(0.0, 900.0, 700.0)), Some(at(0.0, 900.0, 700.0)));
        assert_eq!(first(now, at(400.0, 400.0, 600.0)), None);
        assert_eq!(first(now, at(400.0, 400.0, 900.0)), Some(at(400.0, 800.0, 900.0)));
    }

    #[test]
    fn a_window_in_the_hand_does_not_leap() {
        // Сдвиг, держат ли окно (за край?), нажата ли кнопка, развернули ли, сменился ли размер.
        for (case, want) in [
            ((500.0, None, false, false, false), true),
            ((10.0, None, false, false, true), false),
            // Программа сама возит своё окно за мышью.
            ((500.0, None, true, false, false), false),
            // Двойной щелчок по заголовку.
            ((500.0, None, true, true, true), true),
            ((500.0, Some(false), true, true, true), false),
            ((500.0, Some(false), false, false, false), false),
            // Отпустили у края экрана: окно прилипло.
            ((500.0, Some(false), false, false, true), true),
            ((500.0, Some(true), false, false, true), false),
        ] {
            let (shift, hold, pressed, turned, sized) = case;
            assert_eq!(leapt(shift, hold, pressed, turned, sized), want, "{case:?}");
        }
    }

    thread_local! {
        /// Сколько миллисекунд программа переваривает новый размер и меньше какого не становится.
        static SLOW: Cell<u64> = const { Cell::new(0) };
        static LEAST: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
        static BRUSHES: RefCell<Vec<Brush>> = const { RefCell::new(Vec::new()) };
    }

    /// Рисует окно видеокартой, как браузеры: то, что за краем экрана, Windows иначе не перерисовывает.
    struct Brush {
        hwnd: HWND,
        blue: f32,
        device: ID3D11Device,
        context: ID3D11DeviceContext1,
        chain: IDXGISwapChain1,
    }

    impl Brush {
        unsafe fn new(hwnd: HWND, blue: f32) -> Self {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, None, D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context)).unwrap();
            let device: ID3D11Device = device.unwrap();
            let factory: IDXGIFactory2 = CreateDXGIFactory1().unwrap();
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_NONE,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                ..Default::default()
            };
            let chain = factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None).unwrap();
            Self { hwnd, blue, device, context: context.unwrap().cast().unwrap(), chain }
        }

        /// Красная рамка по краю, внутри клетки по 40 точек.
        unsafe fn draw(&self) {
            let mut r = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut r);
            if r.right == 0 || self.chain.ResizeBuffers(0, r.right as u32, r.bottom as u32, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0)).is_err() {
                return;
            }
            let back: ID3D11Texture2D = self.chain.GetBuffer(0).unwrap();
            let mut view = None;
            self.device.CreateRenderTargetView(&back, None, Some(&mut view)).unwrap();
            let view = view.unwrap();
            let inner = RECT { left: 6, top: 6, right: r.right - 6, bottom: r.bottom - 6 };
            let cells: Vec<RECT> = (0..40 * 24)
                .map(|i| (i % 40, i / 40))
                .filter(|(x, y)| (x + y) % 2 == 0)
                .map(|(x, y)| RECT { left: 6 + x * 40, top: 6 + y * 40, right: (46 + x * 40).min(inner.right), bottom: (46 + y * 40).min(inner.bottom) })
                .filter(|c| c.left < c.right && c.top < c.bottom)
                .collect();
            self.context.ClearView(&view, &[0.9, 0.2, 0.2, 1.0], None);
            self.context.ClearView(&view, &[0.0, 0.25, self.blue, 1.0], Some(&[inner]));
            self.context.ClearView(&view, &[0.8, 0.8, self.blue, 1.0], Some(&cells));
            let _ = self.chain.Present(0, DXGI_PRESENT(0));
        }
    }

    unsafe extern "system" fn target_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match msg {
            WM_GETMINMAXINFO => {
                // Развёрнутое окно не должно оказаться на экране.
                let m = &mut *(l.0 as *mut MINMAXINFO);
                m.ptMaxPosition = POINT { x: LARGE.x as i32, y: LARGE.y as i32 };
                m.ptMaxSize = POINT { x: LARGE.w as i32, y: LARGE.h as i32 };
                let least = LEAST.get();
                m.ptMinTrackSize = POINT { x: least.0.max(m.ptMinTrackSize.x), y: least.1.max(m.ptMinTrackSize.y) };
            }
            // Развёрнутое окно Windows делает активным, а нам это нельзя.
            WM_WINDOWPOSCHANGING => {
                let p = &mut *(l.0 as *mut WINDOWPOS);
                p.flags |= SWP_NOACTIVATE | SWP_NOZORDER;
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_SIZE => {
                std::thread::sleep(Duration::from_millis(SLOW.get()));
                BRUSHES.with(|b| b.borrow().iter().filter(|b| b.hwnd == hwnd).for_each(|b| b.draw()));
            }
            _ => return DefWindowProcW(hwnd, msg, w, l),
        }
        LRESULT(0)
    }

    /// Чужая программа для проверок ниже: окна за краем экрана, команды приходят строками.
    #[test]
    #[ignore]
    fn morph_target() {
        let Some(count) = std::env::var("QUINTEX_TARGET").ok().and_then(|n| n.parse::<i32>().ok()) else { return };
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW { lpfnWndProc: Some(target_proc), hInstance: instance.into(), lpszClassName: w!("QuintexMorphTarget"), ..Default::default() };
            RegisterClassW(&class);
            println!();
            let mut all = Vec::new();
            for i in 0..count {
                let (x, y) = (SMALL.x as i32 + i * 20, SMALL.y as i32 + i * 10);
                let h = CreateWindowExW(WS_EX_APPWINDOW | WS_EX_NOACTIVATE, class.lpszClassName, w!(""), WS_OVERLAPPEDWINDOW, x, y, SMALL.w as i32, SMALL.h as i32, None, None, instance, None).unwrap();
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                let brush = Brush::new(h, 0.4 + 0.5 * i as f32 / count as f32);
                brush.draw();
                BRUSHES.with(|b| b.borrow_mut().push(brush));
                println!("hwnd={}", h.0 as isize);
                all.push(h);
            }
            let main = all[0].0 as isize;
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines().map_while(std::io::Result::ok) {
                    let line = Box::into_raw(Box::new(line));
                    let _ = PostMessageW(window(main), WM_APP, WPARAM(line as usize), LPARAM(0));
                }
                std::process::exit(0);
            });
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message != WM_APP {
                    DispatchMessageW(&msg);
                    continue;
                }
                // Строку сюда положил поток выше.
                let line = Box::from_raw(msg.wParam.0 as *mut String);
                let words: Vec<&str> = line.split(' ').collect();
                let n = |i: usize| words[i].parse::<i32>().unwrap();
                match words[0] {
                    "max" => _ = ShowWindow(all[0], SW_MAXIMIZE),
                    "restore" => _ = ShowWindow(all[0], SW_SHOWNOACTIVATE),
                    "min" => _ = ShowWindow(all[0], SW_SHOWMINNOACTIVE),
                    "at" => _ = SetWindowPos(all[0], None, n(1), n(2), n(3), n(4), SWP_NOACTIVATE | SWP_NOZORDER),
                    "slow" => SLOW.set(n(1) as u64),
                    "least" => LEAST.set((n(1), n(2))),
                    "hang" => std::thread::sleep(Duration::from_millis(n(1) as u64)),
                    "close" => _ = DestroyWindow(all[0]),
                    "drag" => {
                        // То же, что сообщает и делает Windows, когда окно тащат. Самой мыши не трогаем.
                        NotifyWinEvent(EVENT_SYSTEM_MOVESIZESTART, all[0], OBJID_WINDOW.0, 0);
                        for k in 1..=40 {
                            let _ = SetWindowPos(all[0], None, -4000 - k * 10, 100 + k * 4, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER);
                            std::thread::sleep(Duration::from_millis(9));
                        }
                        NotifyWinEvent(EVENT_SYSTEM_MOVESIZEEND, all[0], OBJID_WINDOW.0, 0);
                    }
                    _ => {}
                }
            }
        }
    }

    struct Target(Child, Vec<HWND>);

    impl Target {
        fn new(windows: usize) -> Self {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "morph::tests::morph_target", "--nocapture"])
                .env("QUINTEX_TARGET", windows.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let lines: Lines<BufReader<ChildStdout>> = BufReader::new(child.stdout.take().unwrap()).lines();
            let all = lines.map_while(std::io::Result::ok).filter_map(|l| l.strip_prefix("hwnd=").map(|h| window(h.parse().unwrap()))).take(windows).collect();
            std::thread::sleep(Duration::from_millis(400));
            Self(child, all)
        }

        fn say(&mut self, what: &str) {
            writeln!(self.0.stdin.as_mut().unwrap(), "{what}").unwrap();
        }

        /// Отдаёт команду. Возвращает, через сколько миллисекунд после прыжка окно спряталось и через сколько показалось.
        fn leap(&mut self, what: &str) -> (f32, f32) {
            let (h, was) = (self.1[0], place(self.1[0]));
            self.say(what);
            until(|| place(h) != was);
            (until(|| hidden(h)), until(|| !hidden(h)))
        }
    }

    impl Drop for Target {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn hidden(h: HWND) -> bool {
        cloaked(h) && holds(h)
    }

    /// Сколько миллисекунд пришлось ждать.
    fn until(done: impl Fn() -> bool) -> f32 {
        let since = Instant::now();
        while !done() {
            assert!(since.elapsed() < Duration::from_secs(3), "не дождались");
            std::thread::sleep(Duration::from_micros(200));
        }
        since.elapsed().as_secs_f32() * 1e3
    }

    fn pause(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    /// Только переезды, остальное не вмешивается.
    fn motion() -> Motion {
        Motion { windows: Fly::Off, drag: Drag::Off, bounce: 0.0, ..Motion::default() }
    }

    fn begin(windows: usize, m: Motion) -> (Target, Flights) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let t = Target::new(windows);
        let mut flights = Flights::default();
        flights.only(t.0.id(), m);
        // Только что открытые окна не едут.
        pause(1700);
        PACES.lock().unwrap().clear();
        (t, flights)
    }

    /// Сцена нашей программы: у работающего Quintex есть и своя.
    fn stage() -> HWND {
        unsafe extern "system" fn find(hwnd: HWND, found: LPARAM) -> BOOL {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == std::process::id() && class_of(hwnd) == "QuintexStage" {
                *(found.0 as *mut HWND) = hwnd;
            }
            TRUE
        }
        let mut h = HWND::default();
        let _ = unsafe { EnumWindows(Some(find), LPARAM(&mut h as *mut HWND as isize)) };
        h
    }

    /// Что сейчас на сцене: 1920×1080 точек, левый верхний угол в (-5000, 0).
    struct Eye {
        dc: HDC,
        bits: *mut u32,
    }

    impl Eye {
        fn new() -> Self {
            unsafe {
                let dc = CreateCompatibleDC(None);
                let header = BITMAPINFOHEADER { biSize: 40, biWidth: 1920, biHeight: -1080, biPlanes: 1, biBitCount: 32, ..Default::default() };
                let mut bits = std::ptr::null_mut();
                let bitmap = CreateDIBSection(dc, &BITMAPINFO { bmiHeader: header, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
                SelectObject(dc, bitmap);
                Self { dc, bits: bits.cast() }
            }
        }

        fn look(&self) -> Vec<u32> {
            unsafe {
                std::ptr::write_bytes(self.bits, 0, 1920 * 1080);
                assert!(PrintWindow(stage(), self.dc, PRINT_WINDOW_FLAGS(2)).as_bool());
                let _ = GdiFlush();
                std::slice::from_raw_parts(self.bits, 1920 * 1080).to_vec()
            }
        }
    }

    /// Все переезды одного чужого окна, быстрой программы и медленной.
    /// cargo test --profile fast --offline leaps_off_screen -- --ignored --nocapture
    #[test]
    #[ignore]
    fn leaps_off_screen() {
        let (mut t, flights) = begin(1, motion());
        let h = t.1[0];
        for slow in [0, 60] {
            t.say(&format!("slow {slow}"));
            for (what, end) in [("max", LARGE), ("restore", SMALL), ("at -4000 100 700 500", Area::new(-4000.0, 100.0, 700.0, 500.0)), ("at -4600 160 1000 640", SMALL)] {
                let (hid, back) = t.leap(what);
                println!("медлит {slow}, {what}: спрятано за {hid:.1} мс после прыжка, показано через {back:.0} мс");
                assert!(hid < 12.0 && (150.0..700.0).contains(&back), "{what} {hid} {back}");
                assert_eq!(place(h), Some(end));
                assert!(unsafe { IsZoomed(h) }.as_bool() == (what == "max") && unsafe { GetForegroundWindow() } != h);
                pause(300);
            }
        }
        t.say("slow 0");
        // Сдвиг на пару точек и собственные движения программы под мышью не анимируются.
        t.say("at -4595 165 1000 640");
        pause(100);
        assert!(!hidden(h));
        t.say("at -4600 160 1000 640");
        pause(200);
        // Передумали на полпути.
        t.say("max");
        until(|| hidden(h));
        pause(90);
        t.say("restore");
        until(|| place(h) == Some(SMALL));
        assert!(hidden(h));
        let back = until(|| !hidden(h));
        println!("вернули на полпути: показано через {back:.0} мс");
        assert!(back < 700.0 && place(h) == Some(SMALL));
        pause(300);
        // Выход посреди переезда.
        t.say("max");
        until(|| hidden(h));
        drop(flights);
        assert!(!cloaked(h) && !holds(h) && place(h) == Some(LARGE));
        // Сбой посреди переезда: окно находит сторож.
        unsafe {
            SetPropW(h, MARK, HANDLE(1 as *mut std::ffi::c_void)).unwrap();
            Shell::connect().unwrap().cloak(h, true).unwrap();
        }
        assert!(hidden(h));
        recover();
        assert!(!cloaked(h) && !holds(h));
    }

    /// Свернули на полпути, когда у сворачивания своя анимация и когда её нет. Обратно не разворачиваем: такое окно
    /// Windows сделала бы активным, а проверкам это нельзя.
    /// cargo test --profile fast --offline minimizes_on_the_way -- --ignored --nocapture
    #[test]
    #[ignore]
    fn minimizes_on_the_way() {
        for windows in [Fly::Off, Fly::Zoom] {
            let (mut t, _flights) = begin(1, Motion { windows, ..motion() });
            let h = t.1[0];
            t.say("max");
            until(|| hidden(h));
            pause(90);
            t.say("min");
            until(|| unsafe { IsIconic(h) }.as_bool());
            let back = until(|| !hidden(h));
            println!("{windows:?}: показано через {back:.0} мс после того, как свернулось");
            assert!(back < if windows == Fly::Off { 60.0 } else { 600.0 }, "{back}");
            until(|| !unsafe { IsWindowVisible(stage()) }.as_bool());
        }
    }

    /// Окно потащили посреди переезда: с плавным перетаскиванием копия переходит в руку, без него окно сразу показывают.
    /// cargo test --profile fast --offline is_taken_by_the_hand_on_the_way -- --ignored --nocapture
    #[test]
    #[ignore]
    fn is_taken_by_the_hand_on_the_way() {
        let (mut t, mut flights) = begin(1, motion());
        let h = t.1[0];
        for drag in [Drag::Smooth, Drag::Off] {
            flights.only(t.0.id(), Motion { drag, ..motion() });
            t.say("at -4000 100 700 500");
            until(|| hidden(h));
            pause(90);
            t.say("drag");
            until(|| place(h).is_some_and(|p| p.x < -4030.0));
            // При плавном перетаскивании окно спрятано до самого конца.
            let since = Instant::now();
            while since.elapsed() < Duration::from_millis(250) {
                assert!(drag == Drag::Off || hidden(h), "{drag:?}: показали через {:.0?}", since.elapsed());
                assert!(drag != Drag::Off || since.elapsed() < Duration::from_millis(40) || !hidden(h), "{drag:?}: всё ещё спрятано");
                pause(1);
            }
            until(|| place(h).is_some_and(|p| p.x == -4400.0));
            let back = until(|| !hidden(h));
            println!("{drag:?}: показано через {back:.0} мс после остановки");
            assert!(back < 900.0);
            pause(300);
            t.say("at -4600 160 1000 640");
            pause(700);
            assert!(!hidden(h) && place(h) == Some(SMALL));
        }
    }

    /// Закрыли посреди переезда: копии не остаётся.
    /// cargo test --profile fast --offline closes_on_the_way -- --ignored --nocapture
    #[test]
    #[ignore]
    fn closes_on_the_way() {
        let (mut t, _flights) = begin(1, motion());
        t.say("max");
        until(|| hidden(t.1[0]));
        pause(60);
        assert!(unsafe { IsWindowVisible(stage()) }.as_bool());
        t.say("close");
        until(|| !unsafe { IsWindow(t.1[0]) }.as_bool());
        let gone = until(|| !unsafe { IsWindowVisible(stage()) }.as_bool());
        println!("копия исчезла через {gone:.0} мс");
        assert!(gone < 60.0);
    }

    /// Просьбы тайлинга: переезд, новая цель на полпути, упрямая и зависшая программа, выключенная анимация.
    /// cargo test --profile fast --offline glides_off_screen -- --ignored --nocapture
    #[test]
    #[ignore]
    fn glides_off_screen() {
        let (mut t, mut flights) = begin(1, motion());
        let (h, raw) = (t.1[0], t.1[0].0 as isize);
        let there = |a: Area| until(|| !hidden(h) && place(h) == Some(a));
        let (thin, wide, tall) = (Area::new(-4900.0, 20.0, 480.0, 640.0), Area::new(-4900.0, 20.0, 1500.0, 900.0), Area::new(-4000.0, 20.0, 480.0, 1000.0));
        for to in [thin, wide, tall, SMALL] {
            let asked = Instant::now();
            flights.glide(&[(raw, to)]);
            let answered = asked.elapsed();
            let hid = until(|| hidden(h));
            // Настоящее окно показывают только на новом месте.
            until(|| !hidden(h));
            println!("{to:?}: вызов занял {answered:.0?}, спрятано через {hid:.1} мс, на месте через {:.0?}", asked.elapsed());
            assert!(answered < Duration::from_millis(2) && place(h) == Some(to), "{:?}", place(h));
            pause(200);
        }
        // Новая цель на полпути. Окно всё это время спрятано.
        flights.glide(&[(raw, wide)]);
        until(|| hidden(h));
        pause(80);
        flights.glide(&[(raw, tall)]);
        let since = Instant::now();
        while since.elapsed() < Duration::from_millis(200) {
            assert!(hidden(h), "через {:.0?} {:?}", since.elapsed(), place(h));
            pause(1);
        }
        there(tall);
        pause(200);
        // Меньше своего предела программа не станет: копия приезжает туда, где окно встало на самом деле.
        t.say("least 700 500");
        pause(50);
        flights.glide(&[(raw, thin)]);
        there(Area { w: 700.0, ..thin });
        pause(200);
        // Просят ещё раз о том же: окно не дёргается.
        flights.glide(&[(raw, thin)]);
        for _ in 0..60 {
            assert!(!hidden(h));
            pause(1);
        }
        t.say("least 0 0");
        pause(200);
        // Программа зависла: главный цикл не ждёт, окно не прячется.
        t.say("hang 1500");
        pause(1200);
        let asked = Instant::now();
        flights.glide(&[(raw, SMALL)]);
        println!("зависшая: вызов занял {:.0?}", asked.elapsed());
        assert!(asked.elapsed() < Duration::from_millis(2));
        there(SMALL);
        pause(600);
        // Анимация выключена, а потом и потока нет.
        flights.only(t.0.id(), Motion { resize: crate::preset::Morph::Off, ..motion() });
        for to in [wide, SMALL] {
            flights.glide(&[(raw, to)]);
            until(|| {
                assert!(!hidden(h));
                place(h) == Some(to)
            });
            flights = Flights::default();
        }
    }

    /// Границу плиток тянут мышью: два соседних окна получают новую цель каждые 30 мс, иногда ту же самую.
    /// cargo test --profile fast --offline follows_a_dragged_border -- --ignored --nocapture
    #[test]
    #[ignore]
    fn follows_a_dragged_border() {
        let (t, flights) = begin(2, motion());
        let (a, b) = (t.1[0], t.1[1]);
        let split = |x: f32| [(a.0 as isize, Area::new(-4900.0, 60.0, x, 800.0)), (b.0 as isize, Area::new(-4900.0 + x, 60.0, 1600.0 - x, 800.0))];
        flights.glide(&split(800.0));
        until(|| hidden(a) && hidden(b));
        until(|| !hidden(a) && !hidden(b));
        pause(200);
        PACES.lock().unwrap().clear();
        let at = |k: i32| split((800.0 + 300.0 * (k as f32 / 12.0).sin()).round());
        for k in 0..50 {
            // Каждая третья просьба повторяет прошлую.
            flights.glide(&at(k - (k % 3 == 2) as i32));
            pause(30);
            assert!(k < 2 || hidden(a) && hidden(b), "{k}: окно показали посреди пути");
        }
        let last = at(49);
        flights.glide(&last);
        until(|| !hidden(a) && !hidden(b));
        assert_eq!((place(a), place(b)), (Some(last[0].1), Some(last[1].1)));
        pause(200);
        let paces = std::mem::take(&mut *PACES.lock().unwrap());
        println!("{paces:.1?}");
        // Ни одного переезда заново: по одному на окно.
        assert_eq!(paces.len(), 2);
        assert!(paces.iter().all(|(rate, worst)| *rate > 70.0 && *worst < Duration::from_millis(28)));
    }

    /// Quintex закрыли посреди раскладки: окна всё равно встают ровно туда, куда просили.
    /// cargo test --profile fast --offline ends_in_place_on_quit -- --ignored --nocapture
    #[test]
    #[ignore]
    fn ends_in_place_on_quit() {
        for wait in [0, 20, 90, 180] {
            let (t, flights) = begin(3, motion());
            // Одно окно растёт, другое сжимается, третье и то и другое.
            let to = [Area::new(-4900.0, 20.0, 1300.0, 900.0), Area::new(-4000.0, 300.0, 500.0, 400.0), Area::new(-3700.0, 20.0, 480.0, 950.0)];
            let moves: Vec<_> = t.1.iter().zip(to).map(|(h, to)| (h.0 as isize, to)).collect();
            flights.glide(&moves);
            pause(wait);
            drop(flights);
            assert!(t.1.iter().all(|h| !cloaked(*h) && !holds(*h)), "{wait}: осталось спрятанным");
            let took = until(|| t.1.iter().zip(to).all(|(h, to)| place(*h) == Some(to)));
            println!("закрыли через {wait} мс: на местах ещё через {took:.0} мс");
            pause(100);
            assert!(t.1.iter().zip(to).all(|(h, to)| place(*h) == Some(to)));
        }
    }

    /// Окно спрятано не нами, как на другом рабочем столе: его переставляют, но не показывают.
    /// cargo test --profile fast --offline leaves_other_desktops_alone -- --ignored --nocapture
    #[test]
    #[ignore]
    fn leaves_other_desktops_alone() {
        let (t, flights) = begin(1, motion());
        let h = t.1[0];
        unsafe { Shell::connect().unwrap().cloak(h, true).unwrap() };
        assert!(cloaked(h) && !holds(h));
        flights.glide(&[(h.0 as isize, LARGE)]);
        let since = Instant::now();
        while since.elapsed() < Duration::from_millis(900) {
            assert!(cloaked(h) && !holds(h));
            pause(1);
        }
        assert_eq!(place(h), Some(LARGE));
        drop(flights);
        assert!(cloaked(h));
        unsafe { Shell::connect().unwrap().cloak(h, false).unwrap() };
    }

    /// Копии лежат друг на друге так же, как сами окна.
    /// cargo test --profile fast --offline copies_keep_their_order -- --ignored --nocapture
    #[test]
    #[ignore]
    fn copies_keep_their_order() {
        let (t, flights) = begin(3, motion());
        // Какое из окон сверху и каким цветом оно закрашено.
        let rank = |h: HWND| unsafe { std::iter::successors(Some(h), |h| GetWindow(*h, GW_HWNDPREV).ok()).count() };
        let i = (0..3).min_by_key(|i| rank(t.1[*i])).unwrap();
        // Просим в разном порядке, чтобы он ни на что не влиял.
        for (turn, order) in [[0, 1, 2], [2, 1, 0], [1, 2, 0]].into_iter().enumerate() {
            let x = if turn % 2 == 0 { -4500.0 } else { -4600.0 };
            let moves: Vec<_> = order.iter().map(|i| (t.1[*i].0 as isize, Area::new(x + 20.0 * *i as f32, 160.0 + 10.0 * *i as f32, 1000.0, 640.0))).collect();
            flights.glide(&moves);
            until(|| t.1.iter().all(|h| hidden(*h)));
            pause(40);
            let picture = Eye::new().look();
            assert!(t.1.iter().all(|h| hidden(*h)));
            let blue = picture[500 * 1920 + 900] & 0xff;
            let want = (0.4 + 0.5 * i as f32 / 3.0) * 255.0;
            println!("сверху окно {i}, синего {blue}, ждали {want:.0}");
            assert!((blue as f32 - want).abs() < 3.0);
            until(|| t.1.iter().all(|h| !hidden(*h)));
            pause(300);
        }
    }

    /// Пятнадцать окон сразу.
    /// cargo test --profile fast --offline a_crowd_keeps_the_pace -- --ignored --nocapture
    #[test]
    #[ignore]
    fn a_crowd_keeps_the_pace() {
        let (t, flights) = begin(15, Motion { bounce: 0.35, ..motion() });
        let tile = |i: usize, columns: usize| {
            if columns == 0 {
                // Только сдвиг, размер прежний.
                return Area::new(-4900.0 + 30.0 * i as f32, 260.0 - 10.0 * i as f32, 1000.0, 640.0);
            }
            let (w, h) = (1500.0 / columns as f32, 1000.0 / (15.0 / columns as f32).ceil());
            Area::new(-4900.0 + w.floor() * (i % columns) as f32, 20.0 + h.floor() * (i / columns) as f32, w.floor(), h.floor())
        };
        for columns in [0, 5, 3] {
            let moves: Vec<_> = t.1.iter().enumerate().map(|(i, h)| (h.0 as isize, tile(i, columns))).collect();
            let asked = Instant::now();
            flights.glide(&moves);
            until(|| t.1.iter().all(|h| hidden(*h)));
            let all = asked.elapsed();
            until(|| t.1.iter().all(|h| !hidden(*h)));
            println!("спрятаны все через {all:.0?}, на месте все через {:.0?}", asked.elapsed());
            for (h, to) in &moves {
                assert_eq!(place(window(*h)), Some(*to));
            }
            pause(400);
            let paces = std::mem::take(&mut *PACES.lock().unwrap());
            let (rate, worst) = paces.iter().fold((f32::MAX, Duration::ZERO), |a, p| (a.0.min(p.0), a.1.max(p.1)));
            println!("столбцов {columns}: кадров не меньше {rate:.0}/с, худший {worst:.0?}");
            assert_eq!(paces.len(), 15);
            assert!(rate > 70.0 && worst < Duration::from_millis(28));
        }
    }

    /// Спрятанное окно всегда заменяет копия. Кадры складываются во временную папку, чтобы посмотреть на них.
    /// cargo test --profile fast --offline a_copy_is_always_there -- --ignored --nocapture
    #[test]
    #[ignore]
    fn a_copy_is_always_there() {
        let (mut t, _flights) = begin(1, motion());
        let (h, eye) = (t.1[0], Eye::new());
        // Точка, которая принадлежит окну и до, и после.
        let there = |p: &[u32]| p[300 * 1920 + 900] >> 24 != 0;
        for (slow, what) in [(0, "max"), (0, "restore"), (60, "max"), (60, "restore")] {
            t.say(&format!("slow {slow}"));
            t.say(what);
            until(|| hidden(h));
            let (since, mut frames) = (Instant::now(), Vec::new());
            loop {
                let before = hidden(h);
                let picture = eye.look();
                if !before || !hidden(h) {
                    break;
                }
                assert!(there(&picture), "{what}: через {:?} нет ни окна, ни копии", since.elapsed());
                frames.push((since.elapsed(), picture));
            }
            println!("{what}, медлит {slow}: проверено кадров {}", frames.len());
            assert!(frames.len() > 5);
            let mut sheet = image::RgbaImage::new(1920, 360 * frames.len().div_ceil(3) as u32);
            for (i, (_, p)) in frames.iter().enumerate() {
                let bytes: Vec<u8> = p.iter().flat_map(|c| [(c >> 16) as u8, (c >> 8) as u8, *c as u8, 255]).collect();
                let small = image::imageops::thumbnail(&image::RgbaImage::from_raw(1920, 1080, bytes).unwrap(), 636, 356);
                image::imageops::replace(&mut sheet, &small, i as i64 % 3 * 640, i as i64 / 3 * 360);
            }
            sheet.save(std::env::temp_dir().join(format!("quintex-morph-{what}-{slow}.png"))).unwrap();
            pause(400);
        }
    }
}
