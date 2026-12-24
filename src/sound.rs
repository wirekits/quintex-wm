//! Громкость Windows: о каждой перемене узнаём сразу, от неё самой, и меняем её в обход клавиш.
//! Со звуковым устройством работает только свой поток: ответа от него иногда приходится ждать.

use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::core::{implement, Result, GUID, PCWSTR};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};

/// Этой меткой Windows сопровождает перемены, которые внесли мы сами.
const OURS: GUID = GUID::from_u128(0x6f1c5a0e_93b4_4d0b_a4c7_51d2e8b7709a);
/// Как часто ищем устройство, пока его нет, и проверяем, живо ли найденное.
const SEARCH: Duration = Duration::from_secs(2);
const CHECK: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Level {
    /// Проценты и выключен ли звук; None — играть не на чём.
    pub now: Option<(u32, bool)>,
    /// Сколько раз громкость меняли не мы. Смена устройства не в счёт: её никто не крутил.
    pub turns: u64,
}

enum Order {
    /// Другое устройство по умолчанию.
    Rebind,
    /// 0..1
    Set(f32),
    Mute(bool),
}

fn percent(level: f32) -> u32 {
    (level.clamp(0.0, 1.0) * 100.0).round() as u32
}

/// То, что знают и главный поток, и оповещения Windows.
#[derive(Clone)]
struct Known {
    level: Arc<Mutex<Level>>,
    /// Кого будить, когда громкость изменилась.
    thread: u32,
}

impl Known {
    fn change(&self, change: impl FnOnce(&mut Level)) {
        if let Ok(mut level) = self.level.lock() {
            let before = *level;
            change(&mut level);
            if *level == before {
                return;
            }
        }
        // Иначе главный цикл заметил бы перемену только при следующей проверке.
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_NULL, WPARAM(0), LPARAM(0));
        }
    }

    /// Громкость сменил кто-то другой: клавиши, колесо, программа.
    fn turned(&self, now: (u32, bool)) {
        self.change(|l| {
            if l.now.replace(now) != Some(now) {
                l.turns += 1;
            }
        });
    }
}

#[implement(IAudioEndpointVolumeCallback)]
struct Ear(Known);

impl IAudioEndpointVolumeCallback_Impl for Ear_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        // О своих переменах уже знаем, а оповещение о них опаздывает и вернуло бы ползунок назад.
        if let Some(d) = unsafe { data.as_ref() }.filter(|d| d.guidEventContext != OURS) {
            self.0.turned((percent(d.fMasterVolume), d.bMuted.as_bool()));
        }
        Ok(())
    }
}

/// Замечает, что звук пошёл на другое устройство.
#[implement(IMMNotificationClient)]
struct Porter(Sender<Order>);

impl IMMNotificationClient_Impl for Porter_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eConsole {
            let _ = self.0.send(Order::Rebind);
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

/// Устройство по умолчанию вместе с подпиской на его громкость.
struct Bound {
    knob: IAudioEndpointVolume,
    ear: IAudioEndpointVolumeCallback,
}

impl Bound {
    unsafe fn new(devices: &IMMDeviceEnumerator, known: &Known) -> Result<Self> {
        let knob: IAudioEndpointVolume = devices.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
        let ear: IAudioEndpointVolumeCallback = Ear(known.clone()).into();
        knob.RegisterControlChangeNotify(&ear)?;
        let bound = Self { knob, ear };
        let now = bound.read()?;
        known.change(|l| l.now = Some(now));
        Ok(bound)
    }

    unsafe fn read(&self) -> Result<(u32, bool)> {
        Ok((percent(self.knob.GetMasterVolumeLevelScalar()?), self.knob.GetMute()?.as_bool()))
    }

    unsafe fn obey(&self, order: Order) -> Result<()> {
        match order {
            // Сдвинутый ползунок включает звук, как и в самой Windows.
            Order::Set(level) => {
                self.knob.SetMute(false, &OURS)?;
                self.knob.SetMasterVolumeLevelScalar(level, &OURS)
            }
            Order::Mute(on) => self.knob.SetMute(on, &OURS),
            Order::Rebind => Ok(()),
        }
    }
}

impl Drop for Bound {
    fn drop(&mut self) {
        unsafe {
            let _ = self.knob.UnregisterControlChangeNotify(&self.ear);
        }
    }
}

/// Ждёт следующее поручение. Ползунок шлёт их быстрее, чем устройство отвечает: из подряд идущих нужно последнее.
fn next(orders: &Receiver<Order>, wait: Duration, later: &mut Option<Order>) -> Option<Order> {
    let mut order = later.take().or_else(|| orders.recv_timeout(wait).ok())?;
    while let Ok(o) = orders.try_recv() {
        if !matches!((&order, &o), (Order::Set(_), Order::Set(_)) | (Order::Rebind, Order::Rebind)) {
            *later = Some(o);
            break;
        }
        order = o;
    }
    Some(order)
}

/// Следит за громкостью, пока служба звука отвечает.
unsafe fn watch(devices: &IMMDeviceEnumerator, orders: &Receiver<Order>, known: &Known) -> Result<()> {
    let mut later = None;
    loop {
        let bound = Bound::new(devices, known).ok();
        if bound.is_none() {
            known.change(|l| l.now = None);
        }
        loop {
            match (next(orders, if bound.is_some() { CHECK } else { SEARCH }, &mut later), &bound) {
                (Some(Order::Rebind), _) | (None, None) => break,
                (Some(order), Some(b)) => b.obey(order)?,
                (Some(_), None) => {}
                // Служба звука могла перезапуститься: старая подписка тогда молчит, и узнать об этом можно, только спросив.
                (None, Some(b)) => {
                    b.read()?;
                }
            }
        }
    }
}

/// Ползунок поставили на `to`: что видно сразу и что поручить устройству.
fn moved(to: f32) -> ((u32, bool), Order) {
    let to = to.clamp(0.0, 1.0);
    ((percent(to), false), Order::Set(to))
}

pub struct Sound {
    known: Known,
    orders: Sender<Order>,
}

impl Sound {
    /// Будит о переменах тот поток, в котором создан.
    pub fn spawn() -> Self {
        Self::over(|| unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) })
    }

    /// `devices` — откуда брать устройства.
    fn over(devices: impl Fn() -> Result<IMMDeviceEnumerator> + Send + 'static) -> Self {
        let known = Known { level: Arc::default(), thread: unsafe { GetCurrentThreadId() } };
        let (orders, inbox) = std::sync::mpsc::channel();
        let (own, porter) = (known.clone(), orders.clone());
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let porter: IMMNotificationClient = Porter(porter).into();
            loop {
                let _ = devices().and_then(|d| {
                    d.RegisterEndpointNotificationCallback(&porter)?;
                    let end = watch(&d, &inbox, &own);
                    let _ = d.UnregisterEndpointNotificationCallback(&porter);
                    end
                });
                own.change(|l| l.now = None);
                std::thread::sleep(SEARCH / 4);
            }
        });
        Self { known, orders }
    }

    pub fn level(&self) -> Level {
        self.known.level.lock().map(|l| *l).unwrap_or_default()
    }

    /// Новое значение видно сразу, не дожидаясь устройства.
    fn order(&self, change: impl FnOnce((u32, bool)) -> ((u32, bool), Order)) {
        let Ok(mut level) = self.known.level.lock() else { return };
        let Some(now) = level.now else { return };
        let (seen, order) = change(now);
        level.now = Some(seen);
        let _ = self.orders.send(order);
    }

    /// 0..1
    pub fn set(&self, to: f32) {
        self.order(|_| moved(to));
    }

    pub fn add(&self, by: f32) {
        self.order(|(now, _)| moved(now as f32 / 100.0 + by));
    }

    pub fn mute(&self) {
        self.order(|(now, muted)| ((now, !muted), Order::Mute(!muted)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::time::Instant;

    use windows::core::{Interface, IUnknown, PROPVARIANT, PWSTR};
    use windows::Win32::Foundation::{BOOL, E_FAIL, E_NOTIMPL};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume_Impl;
    use windows::Win32::System::Com::{CLSCTX, STGM};
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;

    /// Подставное устройство: настоящую громкость проверки не трогают.
    #[derive(Default)]
    struct Speaker {
        level: f32,
        muted: bool,
        ears: Vec<IAudioEndpointVolumeCallback>,
        dead: bool,
        sets: u32,
    }

    #[derive(Default)]
    struct Room {
        speakers: Vec<Speaker>,
        /// Какое из них по умолчанию.
        main: Option<usize>,
        porters: Vec<IMMNotificationClient>,
    }

    // Подставные объекты живут в нескольких потоках, как и настоящие.
    unsafe impl Send for Room {}

    type Shared = Arc<Mutex<Room>>;

    /// Меняет громкость и оповещает подписанных, как это делает Windows: уже без замка.
    fn twist(room: &Shared, i: usize, who: GUID, change: impl FnOnce(&mut Speaker)) {
        let (mut data, ears) = {
            let mut room = room.lock().unwrap();
            let s = &mut room.speakers[i];
            change(s);
            let data = AUDIO_VOLUME_NOTIFICATION_DATA { guidEventContext: who, bMuted: s.muted.into(), fMasterVolume: s.level, nChannels: 1, ..Default::default() };
            (data, s.ears.clone())
        };
        ears.iter().for_each(|e| unsafe { e.OnNotify(&mut data) }.unwrap());
    }

    fn switch(room: &Shared, to: Option<usize>) {
        let porters = {
            let mut room = room.lock().unwrap();
            room.main = to;
            room.porters.clone()
        };
        // Windows сообщает о каждой роли отдельно.
        for p in porters {
            for role in [eConsole, eMultimedia, eCommunications] {
                unsafe { p.OnDefaultDeviceChanged(eRender, role, PCWSTR::null()) }.unwrap();
            }
        }
    }

    #[implement(IAudioEndpointVolume)]
    struct Knob(Shared, usize);

    impl Knob {
        fn ask<T>(&self, f: impl FnOnce(&mut Speaker) -> T) -> Result<T> {
            let mut room = self.0.lock().unwrap();
            let s = &mut room.speakers[self.1];
            if s.dead { Err(E_FAIL.into()) } else { Ok(f(s)) }
        }
    }

    #[allow(unused_variables)]
    impl IAudioEndpointVolume_Impl for Knob_Impl {
        fn RegisterControlChangeNotify(&self, ear: Option<&IAudioEndpointVolumeCallback>) -> Result<()> {
            self.ask(|s| s.ears.extend(ear.cloned()))
        }
        fn UnregisterControlChangeNotify(&self, ear: Option<&IAudioEndpointVolumeCallback>) -> Result<()> {
            self.0.lock().unwrap().speakers[self.1].ears.retain(|e| Some(e) != ear);
            Ok(())
        }
        fn GetChannelCount(&self) -> Result<u32> {
            Err(E_NOTIMPL.into())
        }
        fn SetMasterVolumeLevel(&self, db: f32, who: *const GUID) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn SetMasterVolumeLevelScalar(&self, level: f32, who: *const GUID) -> Result<()> {
            self.ask(|_| ())?;
            // Настоящее отвечает не мгновенно.
            std::thread::sleep(Duration::from_millis(5));
            twist(&self.0, self.1, unsafe { *who }, |s| (s.level, s.sets) = (level, s.sets + 1));
            Ok(())
        }
        fn GetMasterVolumeLevel(&self) -> Result<f32> {
            Err(E_NOTIMPL.into())
        }
        fn GetMasterVolumeLevelScalar(&self) -> Result<f32> {
            self.ask(|s| s.level)
        }
        fn SetChannelVolumeLevel(&self, n: u32, db: f32, who: *const GUID) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn SetChannelVolumeLevelScalar(&self, n: u32, level: f32, who: *const GUID) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetChannelVolumeLevel(&self, n: u32) -> Result<f32> {
            Err(E_NOTIMPL.into())
        }
        fn GetChannelVolumeLevelScalar(&self, n: u32) -> Result<f32> {
            Err(E_NOTIMPL.into())
        }
        fn SetMute(&self, on: BOOL, who: *const GUID) -> Result<()> {
            if self.ask(|s| s.muted)? != on.as_bool() {
                twist(&self.0, self.1, unsafe { *who }, |s| s.muted = on.as_bool());
            }
            Ok(())
        }
        fn GetMute(&self) -> Result<BOOL> {
            self.ask(|s| s.muted.into())
        }
        fn GetVolumeStepInfo(&self, step: *mut u32, count: *mut u32) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn VolumeStepUp(&self, who: *const GUID) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn VolumeStepDown(&self, who: *const GUID) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn QueryHardwareSupport(&self) -> Result<u32> {
            Err(E_NOTIMPL.into())
        }
        fn GetVolumeRange(&self, min: *mut f32, max: *mut f32, step: *mut f32) -> Result<()> {
            Err(E_NOTIMPL.into())
        }
    }

    #[implement(IMMDevice)]
    struct Device(Shared, usize);

    #[allow(unused_variables)]
    impl IMMDevice_Impl for Device_Impl {
        fn Activate(&self, iid: *const GUID, context: CLSCTX, params: *const PROPVARIANT, out: *mut *mut c_void) -> Result<()> {
            let knob: IAudioEndpointVolume = Knob(self.0.clone(), self.1).into();
            unsafe { knob.cast::<IUnknown>()?.query(iid, out).ok() }
        }
        fn OpenPropertyStore(&self, mode: STGM) -> Result<IPropertyStore> {
            Err(E_NOTIMPL.into())
        }
        fn GetId(&self) -> Result<PWSTR> {
            Err(E_NOTIMPL.into())
        }
        fn GetState(&self) -> Result<DEVICE_STATE> {
            Err(E_NOTIMPL.into())
        }
    }

    #[implement(IMMDeviceEnumerator)]
    struct Devices(Shared);

    #[allow(unused_variables)]
    impl IMMDeviceEnumerator_Impl for Devices_Impl {
        fn EnumAudioEndpoints(&self, flow: EDataFlow, mask: DEVICE_STATE) -> Result<IMMDeviceCollection> {
            Err(E_NOTIMPL.into())
        }
        fn GetDefaultAudioEndpoint(&self, flow: EDataFlow, role: ERole) -> Result<IMMDevice> {
            assert!(flow == eRender && role == eConsole);
            let main = self.0.lock().unwrap().main;
            main.map(|i| Device(self.0.clone(), i).into()).ok_or(E_FAIL.into())
        }
        fn GetDevice(&self, id: &PCWSTR) -> Result<IMMDevice> {
            Err(E_NOTIMPL.into())
        }
        fn RegisterEndpointNotificationCallback(&self, client: Option<&IMMNotificationClient>) -> Result<()> {
            self.0.lock().unwrap().porters.extend(client.cloned());
            Ok(())
        }
        fn UnregisterEndpointNotificationCallback(&self, client: Option<&IMMNotificationClient>) -> Result<()> {
            self.0.lock().unwrap().porters.retain(|p| Some(p) != client);
            Ok(())
        }
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(8), "не дождались: {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn studio(levels: &[f32], main: Option<usize>) -> (Shared, Sound) {
        let speakers = levels.iter().map(|l| Speaker { level: *l, ..Default::default() }).collect();
        let room: Shared = Arc::new(Mutex::new(Room { speakers, main, ..Default::default() }));
        let own = room.clone();
        (room, Sound::over(move || Ok(Devices(own.clone()).into())))
    }

    #[test]
    fn a_change_made_by_others_is_known_at_once() {
        use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_REMOVE};
        let mut msg = MSG::default();
        let mut woken = || unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool();
        woken();
        let (room, sound) = studio(&[0.3], Some(0));
        until("устройство", || sound.level().now == Some((30, false)));
        std::thread::sleep(Duration::from_millis(50));
        while woken() {}
        // То, что было до нас, никто не крутил.
        assert_eq!(sound.level().turns, 0);
        twist(&room, 0, GUID::zeroed(), |s| s.level = 0.32);
        // Без всякого ожидания: сообщает само устройство.
        assert_eq!(sound.level(), Level { now: Some((32, false)), turns: 1 });
        twist(&room, 0, GUID::zeroed(), |s| s.muted = true);
        assert_eq!(sound.level(), Level { now: Some((32, true)), turns: 2 });
        // Повтор того же самого — не перемена.
        twist(&room, 0, GUID::zeroed(), |_| {});
        assert_eq!(sound.level().turns, 2);
        // Главный цикл разбудили по разу на каждую перемену.
        assert!(woken() && woken() && !woken());
    }

    #[test]
    fn our_own_changes_show_at_once_and_do_not_come_back() {
        let (room, sound) = studio(&[0.3], Some(0));
        until("устройство", || sound.level().now.is_some());
        twist(&room, 0, GUID::zeroed(), |s| s.muted = true);
        let turns = sound.level().turns;
        for i in 0..=60 {
            sound.set(0.3 + i as f32 / 100.0);
            assert_eq!(sound.level().now, Some((30 + i, false)));
        }
        until("ползунок", || (room.lock().unwrap().speakers[0].level - 0.9).abs() < 0.001);
        let sets = room.lock().unwrap().speakers[0].sets;
        assert!(!room.lock().unwrap().speakers[0].muted && sets < 30, "{sets} обращений к устройству на 61 шаг");
        sound.mute();
        until("тишина", || room.lock().unwrap().speakers[0].muted);
        sound.add(0.5);
        until("предел", || room.lock().unwrap().speakers[0].level == 1.0);
        assert_eq!(sound.level(), Level { now: Some((100, false)), turns });
    }

    #[test]
    fn another_device_is_picked_up_without_a_fuss() {
        let (room, sound) = studio(&[0.3, 0.8], Some(0));
        until("устройство", || sound.level().now.is_some());
        switch(&room, Some(1));
        until("второе устройство", || sound.level().now == Some((80, false)));
        assert_eq!(sound.level().turns, 0);
        // Прежнее отпустили, новое слышим и крутим.
        assert!(room.lock().unwrap().speakers[0].ears.is_empty());
        twist(&room, 1, GUID::zeroed(), |s| s.level = 0.7);
        assert_eq!(sound.level(), Level { now: Some((70, false)), turns: 1 });
        sound.set(0.5);
        until("ползунок", || room.lock().unwrap().speakers[1].level == 0.5);
        // Не осталось ни одного, а потом появилось снова.
        switch(&room, None);
        until("тишина", || sound.level().now.is_none());
        sound.set(0.9);
        switch(&room, Some(0));
        until("возвращение", || sound.level().now == Some((30, false)));
    }

    #[test]
    fn a_dead_audio_service_is_survived() {
        let (room, sound) = studio(&[0.3], Some(0));
        until("устройство", || sound.level().now.is_some());
        room.lock().unwrap().speakers[0].dead = true;
        sound.set(0.6);
        until("отказ", || sound.level().now.is_none());
        room.lock().unwrap().speakers[0].dead = false;
        until("возвращение", || sound.level().now == Some((30, false)));
        twist(&room, 0, GUID::zeroed(), |s| s.level = 0.4);
        assert_eq!(sound.level().now, Some((40, false)));
        let room = room.lock().unwrap();
        assert!(room.porters.len() == 1 && room.speakers[0].ears.len() == 1);
    }

    /// Только читает: `cargo test the_real_volume -- --ignored --nocapture`, после чего покрутите громкость сами.
    /// Без этого за две минуты проверит лишь то, что настоящее устройство приняло подписку.
    #[test]
    #[ignore]
    fn the_real_volume_is_heard() {
        let sound = Sound::spawn();
        until("устройство", || sound.level().now.is_some());
        let (started, mut last) = (Instant::now(), sound.level());
        while started.elapsed() < Duration::from_secs(120) {
            let now = sound.level();
            if now != last {
                println!("{:.2?}: перемен {}", started.elapsed(), now.turns);
                last = now;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("всего перемен: {}", last.turns);
    }
}
