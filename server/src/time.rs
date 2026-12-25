//! Dates: seconds since 1970 in, written forms out, and the other way round.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
pub const MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

pub fn now() -> i64 {
    (micros() / 1_000_000) as i64
}

pub fn micros() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_micros() as u64)
}

/// A moment on the calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Date {
    pub year: i64,
    /// 1 to 12.
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 is Sunday.
    pub weekday: u32,
}

impl Date {
    /// The date in UTC; add a zone's offset first for a local one.
    pub fn of(at: i64) -> Date {
        let (days, rest) = (at.div_euclid(86_400), at.rem_euclid(86_400) as u32);
        // Howard Hinnant's algorithm: years start in March.
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        Date {
            year: yoe + era * 400 + (month <= 2) as i64,
            month,
            day: (doy - (153 * mp + 2) / 5 + 1) as u32,
            hour: rest / 3600,
            minute: rest / 60 % 60,
            second: rest % 60,
            weekday: (days + 4).rem_euclid(7) as u32,
        }
    }

    pub fn day_name(&self) -> &'static str {
        DAYS[self.weekday as usize]
    }

    pub fn month_name(&self) -> &'static str {
        MONTHS[self.month as usize - 1]
    }
}

/// Days since 1970.
pub fn day(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// "Sun, 06 Nov 1994 08:49:37 GMT"
pub fn http(at: i64) -> String {
    let d = Date::of(at);
    let (w, m) = (d.day_name(), d.month_name());
    let (y, h, min, s) = (d.year, d.hour, d.minute, d.second);
    format!("{w}, {:02} {m} {y} {h:02}:{min:02}:{s:02} GMT", d.day)
}

/// "Sun, 6 Nov 1994 03:49:37 -0500", for mail and feeds.
pub fn mail(at: i64, offset: i32) -> String {
    let d = Date::of(at + offset as i64);
    let (w, m) = (d.day_name(), d.month_name());
    let (y, h, min, s) = (d.year, d.hour, d.minute, d.second);
    let sign = if offset < 0 { '-' } else { '+' };
    let off = offset.unsigned_abs() / 60;
    let (oh, om) = (off / 60, off % 60);
    format!("{w}, {} {m} {y} {h:02}:{min:02}:{s:02} {sign}{oh:02}{om:02}", d.day)
}

/// "1994-11-06T08:49:37Z"
pub fn iso(at: i64) -> String {
    let d = Date::of(at);
    let (mo, da, h, mi, s) = (d.month, d.day, d.hour, d.minute, d.second);
    format!("{:04}-{mo:02}-{da:02}T{h:02}:{mi:02}:{s:02}Z", d.year)
}

/// Reads ISO 8601, RFC 2822 and the many things feeds make of them. Without a
/// zone it is UTC.
pub fn parse(text: &str) -> Option<i64> {
    let text = text.trim();
    let b = text.as_bytes();
    let digits = b.iter().take_while(|b| b.is_ascii_digit()).count();
    let (y, m, d, rest) = if digits == 4 && matches!(b.get(4), Some(b'-' | b'/' | b'.')) {
        let mut parts = text.splitn(3, ['-', '/', '.']);
        let y = parts.next()?.parse().ok()?;
        let m = parts.next()?;
        let Some(rest) = parts.next() else {
            return checked(y, m.trim().parse().ok()?, 1, 0);
        };
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        (y, m.parse().ok()?, rest[..n].parse().ok()?, &rest[n..])
    } else if digits == 8 && b.len() >= 8 {
        let n = |from: usize, to: usize| text[from..to].parse::<u32>().ok();
        (n(0, 4)? as i64, n(4, 6)?, n(6, 8)?, &text[8..])
    } else if digits == 4 && b.len() == 4 {
        return checked(text.parse().ok()?, 1, 1, 0);
    } else {
        // "Sun, 6 Nov 1994", but "Nov 6, 1994".
        let day = text.split_once(',').filter(|t| !t.0.contains(|c: char| c.is_ascii_digit()));
        let rest = day.map_or(text, |t| t.1).trim();
        let mut words = rest.splitn(4, [' ', '-']).filter(|w| !w.is_empty());
        let (a, b, y) = (words.next()?, words.next()?, words.next()?);
        // "6 Nov 1994", or "Nov 6 1994" as Americans write it.
        let (d, m) = match a.parse::<u32>() {
            Ok(d) => (d, month(b)?),
            Err(_) => (b.trim_end_matches(',').parse().ok()?, month(a)?),
        };
        let y: i64 = y.trim_end_matches(',').parse().ok()?;
        let y = match y {
            0..=49 => y + 2000,
            50..=99 => y + 1900,
            _ => y,
        };
        (y, m, d, words.next().unwrap_or(""))
    };
    let rest = rest.trim_start_matches(['T', 't', ' ', ',']);
    let clock = rest.find(|c: char| !c.is_ascii_digit() && c != ':').unwrap_or(rest.len());
    let (clock, zone) = rest.split_at(clock);
    let mut parts = clock.split(':');
    let mut next = || parts.next().filter(|p| !p.is_empty()).map_or(Some(0), |p| p.parse::<i64>().ok());
    let (h, mi, s) = match clock.len() {
        // "084937"
        6 if !clock.contains(':') => {
            let n = |from: usize| clock[from..from + 2].parse::<i64>().ok();
            (n(0)?, n(2)?, n(4)?)
        }
        _ => (next()?, next()?, next()?),
    };
    if h > 24 || mi > 59 || s > 60 {
        return None;
    }
    let mut zone = zone;
    if let Some(fraction) = zone.strip_prefix(['.', ',']) {
        zone = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let zone = zone.trim();
    let mut h = h;
    let mut words = zone.split(' ').filter(|w| !w.is_empty()).peekable();
    if let Some(half) = words.next_if(|w| ["AM", "PM", "am", "pm"].contains(w)) {
        h = h % 12 + if half.eq_ignore_ascii_case("pm") { 12 } else { 0 };
    }
    checked(y, m, d, h * 3600 + mi * 60 + s - offset(words.next().unwrap_or("")))
}

fn checked(y: i64, m: u32, d: u32, seconds: i64) -> Option<i64> {
    let fits = (1..=12).contains(&m) && (1..=31).contains(&d) && (0..10_000).contains(&y);
    fits.then(|| day(y, m, d) * 86_400 + seconds)
}

fn month(name: &str) -> Option<u32> {
    let name = name.get(..3)?;
    let at = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(name))?;
    Some(at as u32 + 1)
}

/// "+0200", "+02:00", "GMT+2", "EST"
fn offset(zone: &str) -> i64 {
    let zone = zone.trim_start_matches("GMT").trim_start_matches("UTC");
    let sign = match zone.as_bytes().first() {
        Some(b'+') => 1,
        Some(b'-') => -1,
        _ => {
            let hours = match zone {
                "EST" => -5,
                "EDT" => -4,
                "CST" => -6,
                "CDT" => -5,
                "MST" => -7,
                "MDT" => -6,
                "PST" => -8,
                "PDT" => -7,
                "CET" => 1,
                "CEST" | "EET" => 2,
                "EEST" | "MSK" => 3,
                "BST" => 1,
                "IST" => return 19_800,
                "JST" => 9,
                _ => 0,
            };
            return hours * 3600;
        }
    };
    let digits: String = zone.chars().filter(char::is_ascii_digit).take(5).collect();
    let n: i64 = digits.parse().ok().filter(|_| digits.len() < 5).unwrap_or(0);
    let (h, m) = if digits.len() > 2 { (n / 100, n % 100) } else { (n, 0) };
    sign * (h * 3600 + m * 60)
}

/// A time zone from the system's database.
#[derive(Clone, Default)]
pub struct Zone {
    /// When which offset starts.
    changes: Vec<(i64, i32, String)>,
    /// The rule for all later years.
    rule: Option<Rule>,
}

#[derive(Clone)]
struct Rule {
    usual: (i32, String),
    summer: Option<(i32, String, Turn, Turn)>,
}

/// Month, week, weekday and second of the day a season starts.
type Turn = (u32, u32, u32, i64);

impl Zone {
    /// A zone by its name, which may come from anybody.
    pub fn load(name: &str) -> Option<Zone> {
        let known = |c: char| c.is_ascii_alphanumeric() || "_+-/".contains(c);
        if name.starts_with('/') || !name.chars().all(known) {
            return None;
        }
        let file = File::open(Path::new("/usr/share/zoneinfo").join(name)).ok()?;
        let mut data = vec![];
        if file.metadata().ok()?.is_file() {
            file.take(64 << 10).read_to_end(&mut data).ok()?;
        }
        Zone::read(&data)
    }

    fn read(d: &[u8]) -> Option<Zone> {
        let int = |at: usize| Some(i32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?));
        let counts = |at: usize| -> Option<[usize; 6]> {
            let mut out = [0; 6];
            for (i, n) in out.iter_mut().enumerate() {
                *n = int(at + 20 + i * 4)? as usize;
            }
            Some(out)
        };
        if !d.starts_with(b"TZif") || d[4] < b'2' {
            return None;
        }
        // The first block has 32-bit times; the second one is complete.
        let [utc, std, leap, times, types, chars] = counts(0)?;
        let at = 44 + times * 5 + types * 6 + chars + leap * 8 + std + utc;
        let [utc, std, leap, times, types, chars] = counts(at)?;
        let (at, kinds) = (at + 44, at + 44 + times * 9);
        let names = kinds + types * 6;
        let kind = |i: usize| -> Option<(i32, String)> {
            let from = names + *d.get(kinds + i * 6 + 5)? as usize;
            let name = d.get(from..)?.split(|b| *b == 0).next()?;
            Some((int(kinds + i * 6)?, String::from_utf8_lossy(name).into()))
        };
        let (offset, name) = kind(0)?;
        let mut changes = vec![(i64::MIN, offset, name)];
        for i in 0..times {
            let when = i64::from_be_bytes(d.get(at + i * 8..at + i * 8 + 8)?.try_into().ok()?);
            let (offset, name) = kind(d[at + times * 8 + i] as usize)?;
            changes.push((when, offset, name));
        }
        let end = names + chars + leap * 12 + std + utc;
        let rule = std::str::from_utf8(d.get(end..)?).ok()?.trim();
        Some(Zone { changes, rule: Rule::read(rule) })
    }

    /// Seconds east of UTC at that moment, and the zone's name then.
    pub fn at(&self, when: i64) -> (i32, &str) {
        let last = self.changes.iter().rposition(|c| c.0 <= when);
        let last = last.map(|i| (i, &self.changes[i]));
        if let Some(rule) = &self.rule
            && last.is_none_or(|(i, _)| i + 1 == self.changes.len())
        {
            return rule.at(when);
        }
        last.map_or((0, "UTC"), |(_, c)| (c.1, &c.2))
    }

    /// The local date at that moment.
    pub fn date(&self, when: i64) -> Date {
        Date::of(when + self.at(when).0 as i64)
    }

    /// The moment a local date begins.
    pub fn start(&self, year: i64, month: u32, dayn: u32) -> i64 {
        let guess = day(year, month, dayn) * 86_400;
        guess - self.at(guess - self.at(guess).0 as i64).0 as i64
    }
}

impl Rule {
    /// "EST5EDT,M3.2.0,M11.1.0"
    fn read(text: &str) -> Option<Rule> {
        fn name<'a>(s: &mut &'a str) -> &'a str {
            let (name, rest) = match s.strip_prefix('<') {
                Some(s) => s.split_once('>').unwrap_or((s, "")),
                None => s.split_at(s.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(s.len())),
            };
            *s = rest;
            name
        }
        fn clock(s: &mut &str) -> i64 {
            let odd = |c: char| !c.is_ascii_digit() && !":+-".contains(c);
            let (text, rest) = s.split_at(s.find(odd).unwrap_or(s.len()));
            *s = rest;
            let sign = if text.starts_with('-') { -1 } else { 1 };
            let parts = text.trim_start_matches(['+', '-']).split(':');
            let units = parts.zip([3600, 60, 1]);
            sign * units.map(|(n, u)| n.parse::<i32>().unwrap_or(0) as i64 * u).sum::<i64>()
        }
        /// Seconds east of UTC; no place is more than a day ahead or behind.
        fn east(s: &mut &str) -> Option<i32> {
            i32::try_from(-clock(s)).ok().filter(|o| (-86_400..=86_400).contains(o))
        }
        fn turn(text: &str) -> Option<Turn> {
            let (date, mut time) = text.split_once('/').unwrap_or((text, "2"));
            let mut n = date.strip_prefix('M')?.split('.').map(str::parse::<u32>);
            let mut next = || n.next()?.ok();
            Some((next()?, next()?, next()?, clock(&mut time)))
        }
        let mut s = text;
        let usual = name(&mut s).to_string();
        let offset = east(&mut s)?;
        let summer = (!s.is_empty()).then(|| {
            let summer = name(&mut s).to_string();
            let ahead = match s.starts_with(',') {
                true => offset + 3600,
                false => east(&mut s)?,
            };
            let mut turns = s.trim_start_matches(',').split(',').map(turn);
            Some((ahead, summer, turns.next()??, turns.next()??))
        });
        (!usual.is_empty()).then(|| Rule { usual: (offset, usual), summer: summer.flatten() })
    }

    fn at(&self, when: i64) -> (i32, &str) {
        let (offset, name) = &self.usual;
        if let Some((ahead, summer, from, to)) = &self.summer {
            let year = Date::of(when + *offset as i64).year;
            let moment = |(month, week, weekday, second): &Turn, offset: i32| {
                let first = day(year, *month, 1);
                let shift = (*weekday as i64 - (first + 4)).rem_euclid(7);
                let mut d = first + shift + (*week as i64 - 1) * 7;
                let (y, m) = if *month == 12 { (year + 1, 1) } else { (year, month + 1) };
                while d >= day(y, m, 1) {
                    d -= 7;
                }
                d * 86_400 + second - offset as i64
            };
            let (from, to) = (moment(from, *offset), moment(to, *ahead));
            let on = match from < to {
                true => when >= from && when < to,
                false => when >= from || when < to,
            };
            if on {
                return (*ahead, summer);
            }
        }
        (*offset, name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(http(784_111_777), "Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(iso(-1), "1969-12-31T23:59:59Z");
        for at in (-10_000_000_000..10_000_000_000i64).step_by(86_399_987) {
            assert_eq!(parse(&iso(at)), Some(at));
            assert_eq!(parse(&http(at)), Some(at));
            assert_eq!(parse(&mail(at, -34_200)), Some(at));
        }
        let endless = "Sun, 06 Nov 1994 08:49:37 +999999999999999999";
        assert_eq!(parse(endless), Some(784_111_777));
        for text in [
            "1994-11-06T08:49:37Z",
            "1994-11-06 08:49:37",
            "1994-11-06T08:49:37.123+00:00",
            "19941106T084937Z",
            "6 Nov 94 08:49:37 GMT",
            "Sun, 6 Nov 1994 03:49:37 EST",
            "Nov 6, 1994 8:49:37 AM",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "1994-11-06T10:49:37+0200",
        ] {
            assert_eq!(parse(text), Some(784_111_777), "{text}");
        }
        assert_eq!(parse("1994-11"), Some(783_648_000));
        assert_eq!(parse("soon"), None);
    }

    #[test]
    fn zones() {
        let zone = Zone::load("America/New_York").unwrap();
        assert_eq!(zone.at(784_111_777), (-18_000, "EST"));
        assert_eq!(zone.at(1_782_000_000), (-14_400, "EDT"));
        let rule = Rule::read("EST5EDT,M3.2.0,M11.1.0").unwrap();
        for when in (1_500_000_000..2_100_000_000).step_by(1801) {
            assert_eq!(rule.at(when), zone.at(when), "{when}");
        }
        assert_eq!(zone.start(2026, 7, 1), 1_782_878_400);
        let kolkata = Rule::read("<+0530>-5:30").unwrap();
        assert_eq!(kolkata.at(0), (19_800, "+0530"));
        for odd in ["", "America", "../../../etc/passwd", "../../../../dev/zero", "/etc/localtime"] {
            assert!(Zone::load(odd).is_none(), "{odd}");
        }
        assert!(Rule::read("A596523:14:8").is_none());
        // A summer no place has is none.
        assert_eq!(Rule::read("A5B-596523:14:8,M3.1.0,M11.1.0").unwrap().at(1_782_000_000).0, -18_000);
    }
}
