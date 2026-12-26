//! Датчики для виджетов: видеокарта, сеть, погода, вывод команд, звук по частотам.
//! Каждый работает, только пока на экране есть виджет, которому он нужен.

use std::collections::HashMap;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, PCWSTR};

use crate::preset::{Idle, Metric, Preset, WidgetKind};
use crate::template;

const GPU: u32 = 1;
const NET: u32 = 2;
const HEAT: u32 = 4;
const SOUND: u32 = 8;

/// Сколько полос отдаёт разбор звука.
pub const BANDS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sky {
    Clear,
    Partly,
    Cloudy,
    Fog,
    Rain,
    Snow,
    Storm,
}

impl Sky {
    /// Код погоды ВМО.
    fn of(code: u32) -> Self {
        match code {
            0 => Sky::Clear,
            1 | 2 => Sky::Partly,
            45 | 48 => Sky::Fog,
            51..=67 | 80..=82 => Sky::Rain,
            71..=77 | 85 | 86 => Sky::Snow,
            95.. => Sky::Storm,
            _ => Sky::Cloudy,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Sky::Clear => "Clear",
            Sky::Partly => "Partly cloudy",
            Sky::Cloudy => "Cloudy",
            Sky::Fog => "Fog",
            Sky::Rain => "Rain",
            Sky::Snow => "Snow",
            Sky::Storm => "Thunderstorm",
        }
    }

    pub fn icon(self, day: bool) -> &'static str {
        match self {
            Sky::Clear if day => "sun",
            Sky::Clear => "moon",
            Sky::Partly | Sky::Cloudy => "cloud",
            Sky::Fog => "mist",
            Sky::Rain => "cloud-rain",
            Sky::Snow => "cloud-snow",
            Sky::Storm => "cloud-storm",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Day {
    /// 0 — воскресенье.
    pub weekday: u32,
    pub code: u32,
    pub low: f32,
    pub high: f32,
}

impl Day {
    pub fn sky(&self) -> Sky {
        Sky::of(self.code)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Weather {
    pub place: String,
    pub now: f32,
    pub feels: f32,
    pub code: u32,
    pub daylight: bool,
    pub days: Vec<Day>,
}

impl Weather {
    pub fn sky(&self) -> Sky {
        Sky::of(self.code)
    }
}

#[derive(Default, Clone, PartialEq)]
struct Wanted {
    cities: Vec<String>,
    commands: Vec<(String, f32)>,
}

#[derive(Default, Clone)]
pub struct Readings {
    pub gpu: Option<f32>,
    pub heat: Option<f32>,
    pub traffic: (f32, f32),
    pub weather: Vec<(String, Weather)>,
    pub outputs: Vec<(String, String)>,
}

#[derive(Clone, Default)]
pub struct Sense {
    needs: Arc<AtomicU32>,
    wanted: Arc<Mutex<Wanted>>,
    pub readings: Arc<Mutex<Readings>>,
    pub sound: Arc<Mutex<Vec<f32>>>,
}

/// Что нужно этому пресету. Команды — только разрешённые пользователем.
fn needs(p: &Preset, allowed: &[String]) -> (u32, Wanted) {
    let (mut bits, mut wanted) = (0, Wanted::default());
    let mut texts: Vec<&str> = p.bar.iter().map(|b| b.custom_text.as_str()).collect();
    for w in &p.widgets {
        match w.kind {
            WidgetKind::Meter => {
                bits |= match w.metric {
                    Metric::Gpu => GPU,
                    Metric::Heat => HEAT,
                    Metric::Download | Metric::Upload => NET,
                    _ => 0,
                };
                texts.push(&w.caption);
            }
            WidgetKind::Visualizer => bits |= SOUND,
            WidgetKind::Weather => wanted.cities.push(w.text.trim().to_string()),
            WidgetKind::Command if allowed.contains(&w.text) => wanted.commands.push((w.text.clone(), w.every)),
            WidgetKind::Text | WidgetKind::Button => texts.push(&w.text),
            _ => {}
        }
        if w.idle == Idle::Beat {
            bits |= SOUND;
        }
    }
    for t in texts {
        for (name, bit) in [("{gpu}", GPU), ("{gpu_temp}", HEAT), ("{down}", NET), ("{up}", NET)] {
            if t.contains(name) {
                bits |= bit;
            }
        }
        wanted.cities.extend(template::cities(t).map(String::from));
    }
    wanted.cities.retain(|c| !c.is_empty());
    wanted.cities.sort_by_key(|c| c.to_lowercase());
    wanted.cities.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    (bits, wanted)
}

impl Sense {
    pub fn spawn() -> Self {
        let s = Sense::default();
        for work in [Sense::meters as fn(Sense), Sense::skies, Sense::commands, Sense::listen] {
            let own = s.clone();
            std::thread::spawn(move || {
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
                }
                work(own);
            });
        }
        s
    }

    pub fn want(&self, preset: &Preset, allowed: &[String]) {
        let (bits, wanted) = needs(preset, allowed);
        self.needs.store(bits, Relaxed);
        if let Ok(mut w) = self.wanted.lock() {
            *w = wanted;
        }
    }

    fn needed(&self, bit: u32) -> bool {
        self.needs.load(Relaxed) & bit != 0
    }

    fn wanted(&self) -> Wanted {
        self.wanted.lock().map(|w| w.clone()).unwrap_or_default()
    }

    fn meters(self) {
        let mut counters: Option<Counters> = None;
        let mut thermometer = None;
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let (gpu, net) = (self.needed(GPU), self.needed(NET));
            if !gpu && !net {
                counters = None;
            } else if counters.as_ref().map(|c| (c.gpu.is_some(), c.net.is_some())) != Some((gpu, net)) {
                counters = Counters::open(gpu, net);
            }
            let heat = self.needed(HEAT).then(|| thermometer.get_or_insert_with(Thermometer::open).as_ref().and_then(Thermometer::heat)).flatten();
            let (load, traffic) = counters.as_ref().map_or((None, (0.0, 0.0)), Counters::read);
            if let Ok(mut r) = self.readings.lock() {
                (r.gpu, r.traffic, r.heat) = (load, traffic, heat);
            }
        }
    }

    fn skies(self) {
        const FRESH: Duration = Duration::from_secs(15 * 60);
        const RETRY: Duration = Duration::from_secs(60);
        let mut next: HashMap<String, Instant> = HashMap::new();
        // Город ещё набирают: спрашиваем, когда список перестал меняться.
        let mut last = Vec::new();
        loop {
            std::thread::sleep(Duration::from_millis(1200));
            let cities = self.wanted().cities;
            if cities != last {
                last = cities;
                continue;
            }
            for city in &cities {
                if next.get(city).is_some_and(|t| *t > Instant::now()) {
                    continue;
                }
                let fresh = forecast(city);
                next.insert(city.clone(), Instant::now() + if fresh.is_some() { FRESH } else { RETRY });
                if let (Some(w), Ok(mut r)) = (fresh, self.readings.lock()) {
                    r.weather.retain(|(c, _)| c != city);
                    r.weather.push((city.clone(), w));
                }
            }
            if let Ok(mut r) = self.readings.lock() {
                r.weather.retain(|(c, _)| cities.contains(c));
            }
        }
    }

    fn commands(self) {
        let mut started: HashMap<String, Instant> = HashMap::new();
        let busy: Arc<Mutex<Vec<String>>> = Arc::default();
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let wanted = self.wanted().commands;
            started.retain(|c, _| wanted.iter().any(|(w, _)| w == c));
            for (command, every) in wanted {
                let due = started.get(&command).is_none_or(|t| t.elapsed().as_secs_f32() >= every);
                let running = busy.lock().is_ok_and(|b| b.contains(&command));
                if !due || running {
                    continue;
                }
                started.insert(command.clone(), Instant::now());
                if let Ok(mut b) = busy.lock() {
                    b.push(command.clone());
                }
                let (busy, readings) = (busy.clone(), self.readings.clone());
                std::thread::spawn(move || {
                    let text = execute(&command, Duration::from_secs(15));
                    if let Ok(mut b) = busy.lock() {
                        b.retain(|c| *c != command);
                    }
                    if let Ok(mut r) = readings.lock() {
                        r.outputs.retain(|(c, _)| *c != command);
                        r.outputs.push((command, text));
                    }
                });
            }
        }
    }

    fn listen(self) {
        loop {
            if self.needed(SOUND) {
                // Ошибка — обычно сменилось устройство: слушаем новое.
                let _ = unsafe { self.capture() };
                if let Ok(mut s) = self.sound.lock() {
                    s.clear();
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Слушает то, что играет на устройстве по умолчанию, пока это кому-то нужно.
    unsafe fn capture(&self) -> windows::core::Result<()> {
        use windows::Win32::Media::Audio::*;
        use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let current = || -> windows::core::Result<(IMMDevice, Vec<u16>)> {
            let d = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let id = d.GetId()?;
            let name = id.as_wide().to_vec();
            CoTaskMemFree(Some(id.0 as *const _));
            Ok((d, name))
        };
        let (device, name) = current()?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = client.GetMixFormat()?;
        let (channels, rate, bits) = ((*format).nChannels as usize, (*format).nSamplesPerSec as f32, (*format).wBitsPerSample);
        let ready = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, format, None);
        CoTaskMemFree(Some(format as *const _));
        ready?;
        let packets: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        let mut window = vec![0.0f32; WINDOW];
        let mut heard = Instant::now();
        let mut checked = Instant::now();
        while self.needed(SOUND) {
            std::thread::sleep(Duration::from_millis(14));
            let mut fresh = Vec::new();
            while packets.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                packets.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let samples = frames as usize * channels;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
                let mono = |all: &mut dyn Iterator<Item = f32>| {
                    let all: Vec<f32> = all.collect();
                    all.chunks(channels.max(1)).map(|c| c.iter().sum::<f32>() / channels as f32).collect::<Vec<_>>()
                };
                fresh.extend(match bits {
                    _ if silent => vec![0.0; frames as usize],
                    32 => mono(&mut std::slice::from_raw_parts(data as *const f32, samples).iter().copied()),
                    16 => mono(&mut std::slice::from_raw_parts(data as *const i16, samples).iter().map(|v| *v as f32 / 32768.0)),
                    _ => Vec::new(),
                });
                packets.ReleaseBuffer(frames)?;
            }
            if fresh.is_empty() {
                // Когда ничего не играет, пакетов нет вовсе.
                if heard.elapsed() > Duration::from_millis(80) {
                    if let Ok(mut s) = self.sound.lock() {
                        s.clear();
                    }
                }
            } else {
                heard = Instant::now();
                let keep = WINDOW.saturating_sub(fresh.len());
                window.drain(..window.len() - keep);
                window.extend_from_slice(&fresh[fresh.len().saturating_sub(WINDOW)..]);
                let levels = spectrum(&window, rate);
                if let Ok(mut s) = self.sound.lock() {
                    *s = levels;
                }
            }
            if checked.elapsed() > Duration::from_secs(3) {
                checked = Instant::now();
                if current()?.1 != name {
                    break;
                }
            }
        }
        client.Stop()
    }
}

const WINDOW: usize = 2048;

/// Преобразование Фурье на месте; длина — степень двойки.
fn fourier(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let step = -std::f32::consts::TAU / len as f32;
        for k in 0..len / 2 {
            let (s, c) = (step * k as f32).sin_cos();
            for i in (k..n).step_by(len) {
                let o = i + len / 2;
                let (x, y) = (re[o] * c - im[o] * s, re[o] * s + im[o] * c);
                (re[o], im[o]) = (re[i] - x, im[i] - y);
                re[i] += x;
                im[i] += y;
            }
        }
        len *= 2;
    }
}

/// Громкость полос от басов к верхам, 0..1.
fn spectrum(samples: &[f32], rate: f32) -> Vec<f32> {
    let n = samples.len();
    let mut re: Vec<f32> = samples
        .iter()
        .enumerate()
        .map(|(i, v)| v * (0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / n as f32).cos()))
        .collect();
    let mut im = vec![0.0; n];
    fourier(&mut re, &mut im);
    let size = |i: usize| (re[i] * re[i] + im[i] * im[i]).sqrt() * 4.0 / n as f32;
    let (low, high) = (45.0f32, 14_000.0f32.min(rate * 0.45));
    let edge = |b: usize| low * (high / low).powf(b as f32 / BANDS as f32) * n as f32 / rate;
    (0..BANDS)
        .map(|b| {
            let (from, to) = (edge(b), edge(b + 1));
            let level = if to - from < 1.5 {
                // Полоса уже одного отсчёта: берём между соседними.
                let (i, t) = (from as usize, from.fract());
                size(i) * (1.0 - t) + size((i + 1).min(n / 2)) * t
            } else {
                (from as usize..=(to as usize).min(n / 2)).map(size).fold(0.0, f32::max)
            };
            // Верхи в музыке тише: выравниваем, чтобы двигались все полосы.
            let loud = 20.0 * level.max(1e-6).log10() + 14.0 * b as f32 / BANDS as f32;
            ((loud + 58.0) / 50.0).clamp(0.0, 1.0)
        })
        .collect()
}

/// Счётчики производительности Windows.
struct Counters {
    query: isize,
    gpu: Option<isize>,
    net: Option<(isize, isize)>,
}

impl Counters {
    fn open(gpu: bool, net: bool) -> Option<Self> {
        use windows::Win32::System::Performance::*;
        unsafe {
            let mut query = 0;
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                return None;
            }
            let add = |path: PCWSTR| {
                let mut c = 0;
                (PdhAddEnglishCounterW(query, path, 0, &mut c) == 0).then_some(c)
            };
            let gpu = if gpu { add(w!("\\GPU Engine(*engtype_3D)\\Utilization Percentage")) } else { None };
            let net = if net {
                add(w!("\\Network Interface(*)\\Bytes Received/sec")).zip(add(w!("\\Network Interface(*)\\Bytes Sent/sec")))
            } else {
                None
            };
            // Скорости считаются между двумя замерами.
            PdhCollectQueryData(query);
            Some(Self { query, gpu, net })
        }
    }

    fn values(counter: isize) -> Vec<f64> {
        use windows::Win32::System::Performance::*;
        unsafe {
            let (mut size, mut count) = (0, 0);
            PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            if size == 0 {
                return Vec::new();
            }
            // Память с выравниванием под саму структуру; строки с именами лежат следом.
            let item = std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            let mut buffer = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); (size as usize).div_ceil(item)];
            if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(buffer.as_mut_ptr())) != 0 {
                return Vec::new();
            }
            buffer.iter().take(count as usize).filter(|i| i.FmtValue.CStatus <= 1).map(|i| i.FmtValue.Anonymous.doubleValue).collect()
        }
    }

    fn read(&self) -> (Option<f32>, (f32, f32)) {
        unsafe {
            windows::Win32::System::Performance::PdhCollectQueryData(self.query);
        }
        let gpu = self.gpu.map(|c| (Self::values(c).iter().sum::<f64>() / 100.0).clamp(0.0, 1.0) as f32);
        // Виртуальные адаптеры повторяют настоящий, поэтому не сумма, а самый занятый.
        let busiest = |c| Self::values(c).into_iter().fold(0.0, f64::max) as f32;
        (gpu, self.net.map_or((0.0, 0.0), |(down, up)| (busiest(down), busiest(up))))
    }
}

impl Drop for Counters {
    fn drop(&mut self) {
        unsafe {
            windows::Win32::System::Performance::PdhCloseQuery(self.query);
        }
    }
}

/// Температура видеокарты, та же, что в диспетчере задач. Спрашиваем у самой Windows:
/// библиотека драйвера ради одного числа стоила 20 МБ памяти и знала только NVIDIA.
struct Thermometer {
    adapter: u32,
}

impl Thermometer {
    fn open() -> Option<Self> {
        use windows::Wdk::Graphics::Direct3D::{D3DKMTOpenAdapterFromLuid, D3DKMT_OPENADAPTERFROMLUID};
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            for i in 0.. {
                let desc = factory.EnumAdapters1(i).ok()?.GetDesc1().ok()?;
                let mut found = D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: desc.AdapterLuid, hAdapter: 0 };
                if D3DKMTOpenAdapterFromLuid(&mut found).is_ok() {
                    // Программные и виртуальные адаптеры температуры не знают: идём дальше.
                    let card = Self { adapter: found.hAdapter };
                    if card.heat().is_some() {
                        return Some(card);
                    }
                }
            }
            None
        }
    }

    fn heat(&self) -> Option<f32> {
        use windows::Wdk::Graphics::Direct3D::{
            D3DKMTQueryAdapterInfo, D3DKMT_ADAPTER_PERFDATA, D3DKMT_QUERYADAPTERINFO, KMTQAITYPE_ADAPTERPERFDATA,
        };
        let mut data = D3DKMT_ADAPTER_PERFDATA::default();
        let mut query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: self.adapter,
            Type: KMTQAITYPE_ADAPTERPERFDATA,
            pPrivateDriverData: std::ptr::from_mut(&mut data).cast(),
            PrivateDriverDataSize: std::mem::size_of_val(&data) as u32,
        };
        // Температура приходит в десятых долях градуса.
        let told = unsafe { D3DKMTQueryAdapterInfo(&mut query) }.is_ok();
        (told && data.Temperature > 0).then(|| data.Temperature as f32 / 10.0)
    }
}

impl Drop for Thermometer {
    fn drop(&mut self) {
        use windows::Wdk::Graphics::Direct3D::{D3DKMTCloseAdapter, D3DKMT_CLOSEADAPTER};
        unsafe {
            let _ = D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: self.adapter });
        }
    }
}

fn get(url: &str) -> Option<serde_json::Value> {
    use windows::Foundation::Uri;
    use windows::Web::Http::HttpClient;
    let url = Uri::CreateUri(&HSTRING::from(url)).ok()?;
    let text = HttpClient::new().ok()?.GetStringAsync(&url).ok()?.get().ok()?;
    serde_json::from_str(&text.to_string()).ok()
}

fn escaped(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Градусы Фаренгейта, если в Windows выбрана американская система мер.
fn american() -> bool {
    use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_IMEASURE};
    let mut v = [0u16; 4];
    unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_IMEASURE, Some(&mut v)) > 0 && v[0] == b'1' as u16 }
}

/// Погода с open-meteo.com: ключ не нужен, уходит туда только название города.
fn forecast(city: &str) -> Option<Weather> {
    let found = get(&format!("https://geocoding-api.open-meteo.com/v1/search?count=1&language=en&name={}", escaped(city)))?;
    let place = found["results"].get(0)?;
    let unit = if american() { "&temperature_unit=fahrenheit" } else { "" };
    let data = get(&format!(
        "https://api.open-meteo.com/v1/forecast?latitude={:.2}&longitude={:.2}&timezone=auto&forecast_days=6{unit}\
         &current=temperature_2m,apparent_temperature,weather_code,is_day\
         &daily=weather_code,temperature_2m_max,temperature_2m_min",
        place["latitude"].as_f64()?,
        place["longitude"].as_f64()?
    ))?;
    parse_forecast(place["name"].as_str().unwrap_or(city), &data)
}

fn parse_forecast(place: &str, data: &serde_json::Value) -> Option<Weather> {
    let (now, daily) = (&data["current"], &data["daily"]);
    let number = |v: &serde_json::Value| v.as_f64().map(|v| v as f32);
    let days = daily["time"].as_array()?.iter().enumerate().filter_map(|(i, date)| {
        let mut parts = date.as_str()?.split('-').map(|p| p.parse::<i32>().ok());
        let number_of = template::day_number(parts.next()??, parts.next()?? as u32, parts.next()?? as u32);
        Some(Day {
            // 1970-01-01 был четвергом.
            weekday: (number_of + 4).rem_euclid(7) as u32,
            code: daily["weather_code"][i].as_u64()? as u32,
            low: number(&daily["temperature_2m_min"][i])?,
            high: number(&daily["temperature_2m_max"][i])?,
        })
    });
    Some(Weather {
        place: place.to_string(),
        now: number(&now["temperature_2m"])?,
        feels: number(&now["apparent_temperature"])?,
        code: now["weather_code"].as_u64()? as u32,
        daylight: now["is_day"].as_u64() != Some(0),
        days: days.collect(),
    })
}

/// Консольные программы пишут кто в UTF-8, кто в старой кодировке.
fn decode(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    let mut wide = vec![0u16; bytes.len()];
    let n = unsafe { MultiByteToWideChar(CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut wide)) };
    String::from_utf16_lossy(&wide[..n.max(0) as usize])
}

/// Выполняет команду без окна и возвращает до 40 строк вывода.
fn execute(command: &str, limit: Duration) -> String {
    const NO_WINDOW: u32 = 0x0800_0000;
    let child = Command::new("cmd")
        .raw_arg(format!("/D /S /C \"{command}\""))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(NO_WINDOW)
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return e.to_string(),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = out.take(32 * 1024).read_to_end(&mut bytes);
            let _ = tx.send(bytes);
        });
    }
    let Ok(bytes) = rx.recv_timeout(limit) else {
        let _ = child.kill();
        let _ = child.wait();
        return format!("No answer in {} s", limit.as_secs());
    };
    // Вывод обрезан или закрыт раньше времени: ждать конца программы незачем.
    if !matches!(child.try_wait(), Ok(Some(_))) {
        std::thread::sleep(Duration::from_millis(50));
        let _ = child.kill();
        let _ = child.wait();
    }
    decode(&bytes).lines().take(40).map(|l| l.trim_end().chars().take(300).collect::<String>()).collect::<Vec<_>>().join("\n").trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::Widget;

    /// Нужна настоящая видеокарта: `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn reads_the_card_temperature() {
        let heat = Thermometer::open().and_then(|t| t.heat()).expect("no temperature");
        println!("GPU {heat} C");
        assert!((15.0..110.0).contains(&heat));
    }

    #[test]
    fn spectrum_finds_the_tone() {
        for hz in [80.0f32, 1000.0, 8000.0] {
            let tone: Vec<f32> = (0..WINDOW).map(|i| 0.5 * (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin()).collect();
            let s = spectrum(&tone, 48_000.0);
            let loudest = (0..BANDS).max_by(|a, b| s[*a].total_cmp(&s[*b])).unwrap();
            let wanted = (hz / 45.0).ln() / (14_000.0f32 / 45.0).ln() * BANDS as f32;
            assert!((loudest as f32 - wanted).abs() < 3.0, "{hz}: {loudest} вместо {wanted}");
        }
        assert!(spectrum(&vec![0.0; WINDOW], 48_000.0).iter().all(|v| *v == 0.0));
    }

    #[test]
    fn only_what_is_shown_is_measured() {
        let w = |kind, text: &str| Widget { kind, text: text.into(), ..Default::default() };
        let mut p = Preset::default();
        assert!(needs(&p, &[]) == (0, Wanted::default()));
        p.widgets = vec![
            w(WidgetKind::Text, "{gpu} {down} {temp:Oslo}"),
            w(WidgetKind::Weather, "oslo"),
            w(WidgetKind::Weather, ""),
            w(WidgetKind::Command, "ver"),
        ];
        let (bits, wanted) = needs(&p, &[]);
        assert_eq!(bits, GPU | NET);
        assert_eq!(wanted.cities.len(), 1);
        // Команда из чужого пресета молча не запускается.
        assert!(wanted.commands.is_empty());
        assert_eq!(needs(&p, &["ver".into()]).1.commands, [("ver".to_string(), 10.0)]);
    }

    /// Из присланного файла запускается только команда, которая слово в слово уже разрешена.
    #[test]
    fn commands_from_a_file_wait_for_permission() {
        let widgets = ["ver", "ver & hostname", "hostname"].map(|c| Widget { kind: WidgetKind::Command, text: c.into(), ..Default::default() });
        let p = crate::share::travelled(&Preset { widgets: widgets.into(), ..Default::default() });
        assert_eq!(p.widgets.len(), 3);
        assert!(needs(&p, &[]).1.commands.is_empty());
        assert_eq!(needs(&p, &["ver".into()]).1.commands, [("ver".to_string(), 10.0)]);
    }

    #[test]
    fn commands_answer_or_are_stopped() {
        assert_eq!(execute("echo one& echo two", Duration::from_secs(10)), "one\ntwo");
        let started = Instant::now();
        assert!(execute("ping -n 20 127.0.0.1 >nul", Duration::from_millis(400)).starts_with("No answer"));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(decode(&[0x8F, 0xE0]).chars().count(), 2);
    }

    #[test]
    fn forecast_is_read() {
        let data = serde_json::json!({
            "current": {"temperature_2m": -3.4, "apparent_temperature": -8.0, "weather_code": 73, "is_day": 0},
            "daily": {"time": ["2026-12-23", "2026-12-24"], "weather_code": [73, 0], "temperature_2m_max": [-1.0, 2.0], "temperature_2m_min": [-6.0, -4.0]}
        });
        let w = parse_forecast("Oslo", &data).unwrap();
        assert_eq!((w.sky(), w.daylight, w.days.len()), (Sky::Snow, false, 2));
        assert_eq!((w.days[0].weekday, w.days[1].sky()), (3, Sky::Clear));
        assert!(parse_forecast("Oslo", &serde_json::json!({})).is_none());
        assert_eq!(escaped("Нью Йорк").matches('%').count(), 15);
    }

    #[test]
    fn counters_open() {
        let c = Counters::open(true, true).expect("PDH");
        std::thread::sleep(Duration::from_millis(300));
        let (gpu, (down, up)) = c.read();
        assert!(gpu.is_none_or(|g| (0.0..=1.0).contains(&g)) && down >= 0.0 && up >= 0.0);
    }
}
