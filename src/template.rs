//! Текст с переменными: "CPU {cpu}, сейчас {time:%H:%M}". Незнакомое в скобках остаётся как есть.

use crate::block::Info;

/// Что предлагает редактор одним нажатием: подпись и сама переменная.
pub const OFFERED: [(&str, &str); 24] = [
    ("Time", "{time}"),
    ("+ seconds", "{time:%H:%M:%S}"),
    ("12-hour", "{time:%l:%M %p}"),
    ("Date", "{date}"),
    ("Weekday", "{date:%A}"),
    ("31.12.2026", "{date:%d.%m.%Y}"),
    ("Countdown", "{countdown:2027-06-01}"),
    ("Greeting", "{greeting}"),
    ("User name", "{user}"),
    ("Uptime", "{uptime}"),
    ("CPU", "{cpu}"),
    ("Memory", "{ram}"),
    ("RAM used", "{ram_used}"),
    ("GPU", "{gpu}"),
    ("GPU temp", "{gpu_temp}"),
    ("Disk", "{disk}"),
    ("Disk free", "{disk_free}"),
    ("Download", "{down}"),
    ("Upload", "{up}"),
    ("Song", "{title}"),
    ("Artist", "{artist}"),
    ("Volume", "{volume}"),
    ("Window", "{window}"),
    ("Weather", "{temp:London}"),
];

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// Местное время по частям; `weekday` 0 — воскресенье.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Moment {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub weekday: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl Default for Moment {
    fn default() -> Self {
        Self { year: 2026, month: 1, day: 1, weekday: 4, hour: 0, minute: 0, second: 0 }
    }
}

/// Номер дня от 1970-01-01.
pub fn day_number(year: i32, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year } as i64;
    let era = y.div_euclid(400);
    let of_era = y.rem_euclid(400);
    let shifted = (month as i64 + 9) % 12;
    let of_year = (153 * shifted + 2) / 5 + day as i64 - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

pub fn days_in(year: i32, month: u32) -> u32 {
    let next = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    (day_number(next.0, next.1, 1) - day_number(year, month, 1)) as u32
}

pub fn month_name(month: u32) -> &'static str {
    MONTHS[(month.max(1) as usize - 1) % 12]
}

/// Подмножество strftime.
pub fn moment(m: Moment, format: &str) -> String {
    let mut out = String::new();
    let mut chars = format.chars();
    let twelve = if m.hour % 12 == 0 { 12 } else { m.hour % 12 };
    let day = DAYS[m.weekday as usize % 7];
    let month = month_name(m.month);
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('H') => out += &format!("{:02}", m.hour),
            Some('k') => out += &m.hour.to_string(),
            Some('I') => out += &format!("{twelve:02}"),
            Some('l') => out += &twelve.to_string(),
            Some('M') => out += &format!("{:02}", m.minute),
            Some('S') => out += &format!("{:02}", m.second),
            Some('p') => out += if m.hour < 12 { "AM" } else { "PM" },
            Some('d') => out += &format!("{:02}", m.day),
            Some('e') => out += &m.day.to_string(),
            Some('m') => out += &format!("{:02}", m.month),
            Some('b') => out += &month[..3],
            Some('B') => out += month,
            Some('a') => out += &day[..3],
            Some('A') => out += day,
            Some('y') => out += &format!("{:02}", m.year.rem_euclid(100)),
            Some('Y') => out += &m.year.to_string(),
            Some('j') => out += &(day_number(m.year, m.month, m.day) - day_number(m.year, 1, 1) + 1).to_string(),
            Some('%') => out.push('%'),
            Some(other) => out.extend(['%', other]),
            None => out.push('%'),
        }
    }
    out
}

/// 1536 -> "1.5 KB".
pub fn bytes(v: f64) -> String {
    let mut v = v.max(0.0);
    let mut unit = 0;
    while v >= 1000.0 && unit < 4 {
        v /= 1024.0;
        unit += 1;
    }
    let name = ["B", "KB", "MB", "GB", "TB"][unit];
    if v < 10.0 && unit > 0 {
        format!("{v:.1} {name}")
    } else {
        format!("{v:.0} {name}")
    }
}

fn percent(v: f32) -> String {
    format!("{:.0}%", v * 100.0)
}

fn value(name: &str, arg: &str, i: &Info) -> Option<String> {
    let or = |arg: &'static str, given: &str| if given.is_empty() { arg.to_string() } else { given.to_string() };
    let media = i.media.as_ref();
    Some(match name {
        "time" if arg.is_empty() => i.time.clone(),
        "date" if arg.is_empty() => i.date.clone(),
        "time" | "date" => moment(i.now, arg),
        "greeting" => match i.now.hour {
            5..=11 => "Good morning",
            12..=17 => "Good afternoon",
            18..=22 => "Good evening",
            _ => "Good night",
        }
        .into(),
        "user" => i.user.clone(),
        "pc" => i.computer.clone(),
        "cpu" => percent(i.cpu),
        "ram" => percent(i.ram),
        "ram_used" => bytes(i.memory.0),
        "ram_total" => bytes(i.memory.1),
        "gpu" => i.gpu.map_or("–".into(), percent),
        "gpu_temp" => i.gpu_heat.map_or("–".into(), |t| format!("{t:.0}°")),
        "disk" => i.disk(arg).map_or("–".into(), |(used, all)| percent((used / all) as f32)),
        "disk_free" => i.disk(arg).map_or("–".into(), |(used, all)| bytes(all - used)),
        "down" => bytes(i.traffic.0 as f64) + "/s",
        "up" => bytes(i.traffic.1 as f64) + "/s",
        "volume" => i.volume.map_or("–".into(), |(v, muted)| if muted { "muted".into() } else { format!("{v}%") }),
        "battery" => i.battery.map_or("–".into(), |(v, _)| format!("{v}%")),
        "lang" => i.language.clone(),
        "window" => i.window_title.clone(),
        "title" => media.map_or(String::new(), |m| m.title.clone()),
        "artist" => media.map_or(String::new(), |m| m.artist.clone()),
        "uptime" => {
            let m = i.uptime / 60;
            match (m / 1440, m / 60 % 24, m % 60) {
                (0, 0, m) => format!("{m}m"),
                (0, h, m) => format!("{h}h {m}m"),
                (d, h, _) => format!("{d}d {h}h"),
            }
        }
        "temp" => i.weather(arg).map_or("–".into(), |w| format!("{:.0}°", w.now)),
        "sky" => i.weather(arg).map_or("–".into(), |w| w.sky().title().into()),
        "countdown" => {
            let mut parts = arg.split('-').map(|p| p.trim().parse::<i32>().ok());
            let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
            if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
                return None;
            }
            (day_number(y, m as u32, d as u32) - day_number(i.now.year, i.now.month, i.now.day)).to_string()
        }
        "upper" => value_or_text(arg, i).to_uppercase(),
        "lower" => value_or_text(arg, i).to_lowercase(),
        "short" => {
            // {short:20:title} — не длиннее 20 знаков.
            let (limit, rest) = arg.split_once(':')?;
            let (limit, text) = (limit.parse::<usize>().ok()?, value_or_text(rest, i));
            if text.chars().count() > limit {
                text.chars().take(limit.saturating_sub(1)).collect::<String>().trim_end().to_string() + "…"
            } else {
                text
            }
        }
        "env" => std::env::var(or("USERNAME", arg)).ok()?,
        _ => return None,
    })
}

fn value_or_text(source: &str, i: &Info) -> String {
    let (name, arg) = source.split_once(':').unwrap_or((source, ""));
    value(name, arg, i).unwrap_or_else(|| source.to_string())
}

pub fn render(source: &str, info: &Info) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(open) = rest.find('{') {
        out += &rest[..open];
        rest = &rest[open..];
        let Some(close) = rest.find('}') else { break };
        let (name, arg) = rest[1..close].split_once(':').unwrap_or((&rest[1..close], ""));
        match value(name.trim(), arg, info) {
            Some(v) => out += &v,
            None => out += &rest[..=close],
        }
        rest = &rest[close + 1..];
    }
    out + rest
}

/// Города, погода в которых нужна этому тексту.
pub fn cities(source: &str) -> impl Iterator<Item = &str> {
    source.split('{').skip(1).filter_map(|s| {
        let (name, arg) = s.split_once('}')?.0.split_once(':')?;
        matches!(name.trim(), "temp" | "sky").then_some(arg.trim()).filter(|c| !c.is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> Info {
        Info {
            time: "09:05".into(),
            now: Moment { year: 2026, month: 12, day: 23, weekday: 3, hour: 21, minute: 5, second: 9 },
            cpu: 0.374,
            memory: (12.4 * 1073741824.0, 32.0 * 1073741824.0),
            traffic: (1_500_000.0, 900.0),
            uptime: 90_000,
            disks: vec![('C', 75.0, 100.0), ('D', 10.0, 100.0)],
            ..Info::default()
        }
    }

    #[test]
    fn variables_are_filled_and_unknown_ones_stay() {
        let i = info();
        assert_eq!(render("CPU {cpu} at {time}", &i), "CPU 37% at 09:05");
        assert_eq!(render("{time:%l:%M %p} {date:%a, %e %b %y} {date:%j}", &i), "9:05 PM Wed, 23 Dec 26 357");
        assert_eq!(render("{disk} {disk:d} {disk_free:D} {disk:Z}", &i), "75% 10% 90 B –");
        assert_eq!(render("{ram_used} {down} {up} {uptime} {greeting}", &i), "12 GB 1.4 MB/s 900 B/s 1d 1h Good evening");
        assert_eq!(render("{nope} {cpu", &i), "{nope} {cpu");
        assert_eq!(render("{countdown:2027-01-01} {countdown:soon}", &i), "9 {countdown:soon}");
        assert_eq!(render("{upper:greeting} {short:5:greeting}", &i), "GOOD EVENING Good…");
        assert_eq!(render("{disk:я} без {скобок}", &i), "– без {скобок}");
        for (_, source) in OFFERED {
            assert_ne!(render(source, &i), source);
        }
    }

    #[test]
    fn calendar_arithmetic() {
        assert_eq!(day_number(1970, 1, 1), 0);
        assert_eq!(day_number(2000, 3, 1), 11_017);
        assert_eq!([days_in(2024, 2), days_in(2026, 2), days_in(2026, 12), days_in(1900, 2)], [29, 28, 31, 28]);
    }

    #[test]
    fn finds_cities() {
        assert_eq!(cities("{temp:Paris} {cpu} {sky:New York} {temp}").collect::<Vec<_>>(), ["Paris", "New York"]);
    }
}
