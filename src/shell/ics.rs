//! Minimal iCalendar reader for the Up Next widget: VEVENTs with DTSTART
//! (UTC, floating/TZID as local time, or all-day), SUMMARY, EXDATE and the
//! common RRULEs (DAILY/WEEKLY/MONTHLY/YEARLY with INTERVAL, COUNT, UNTIL and
//! weekly BYDAY). Calendars can be files or http(s)/webcal links (the secret
//! iCal address Google/iCloud/Outlook give you), fetched every 30 minutes.
//! shortcut: TZID is read as local time and BYMONTHDAY/BYSETPOS are ignored;
//! fine for personal calendars in one time zone.
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, TimeZone, Utc, Weekday};

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Event {
    pub start: DateTime<Local>,
    pub all_day: bool,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Rule {
    freq: String,
    interval: i64,
    count: Option<usize>,
    until: Option<DateTime<Local>>,
    byday: Vec<Weekday>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub first: Event,
    pub rule: Option<Rule>,
    pub except: Vec<DateTime<Local>>,
}

fn parse_rule(v: &str) -> Option<Rule> {
    let mut r = Rule { interval: 1, ..Default::default() };
    for part in v.split(';') {
        let (k, val) = part.split_once('=')?;
        match k {
            "FREQ" => r.freq = val.to_string(),
            "INTERVAL" => r.interval = val.parse().ok()?,
            "COUNT" => r.count = val.parse().ok(),
            "UNTIL" => r.until = parse_start(val).map(|x| x.0),
            "BYDAY" => {
                r.byday = val
                    .split(',')
                    .filter_map(|d| match &d[d.len().saturating_sub(2)..] {
                        "MO" => Some(Weekday::Mon),
                        "TU" => Some(Weekday::Tue),
                        "WE" => Some(Weekday::Wed),
                        "TH" => Some(Weekday::Thu),
                        "FR" => Some(Weekday::Fri),
                        "SA" => Some(Weekday::Sat),
                        "SU" => Some(Weekday::Sun),
                        _ => None,
                    })
                    .collect()
            }
            _ => {}
        }
    }
    matches!(r.freq.as_str(), "DAILY" | "WEEKLY" | "MONTHLY" | "YEARLY").then_some(r)
}

fn add_months(t: DateTime<Local>, n: i64) -> Option<DateTime<Local>> {
    let total = t.year() as i64 * 12 + t.month0() as i64 + n;
    let (y, m) = ((total / 12) as i32, (total % 12) as u32 + 1);
    // the 31st doesn't happen every month: those months are skipped
    let d = NaiveDate::from_ymd_opt(y, m, t.day())?;
    Local.from_local_datetime(&d.and_time(t.time())).earliest()
}

impl Series {
    /// Occurrences starting before `end` (stops early, so huge series are cheap).
    pub fn occurrences(&self, end: DateTime<Local>) -> Vec<Event> {
        let Some(rule) = &self.rule else {
            return vec![self.first.clone()];
        };
        let mut out = vec![];
        let start = self.first.start;
        let mut emitted = 0usize;
        let mut push = |t: DateTime<Local>, out: &mut Vec<Event>| -> bool {
            if rule.until.map(|u| t > u).unwrap_or(false) || t >= end {
                return false;
            }
            if rule.count.map(|c| emitted >= c).unwrap_or(false) {
                return false;
            }
            emitted += 1;
            if !self.except.contains(&t) {
                out.push(Event { start: t, ..self.first.clone() });
            }
            true
        };
        let step = rule.interval.max(1);
        for k in 0..100_000i64 {
            let more = match rule.freq.as_str() {
                "DAILY" => push(start + Duration::days(k * step), &mut out),
                "WEEKLY" if !rule.byday.is_empty() => {
                    // every BYDAY in each `step`-th week, starting from DTSTART's week
                    let week0 = start - Duration::days(start.weekday().num_days_from_monday() as i64);
                    let mut days: Vec<i64> = rule.byday.iter().map(|d| d.num_days_from_monday() as i64).collect();
                    days.sort();
                    let mut ok = true;
                    for d in days {
                        let t = week0 + Duration::days(k * 7 * step + d);
                        if t < start {
                            continue;
                        }
                        if !push(t, &mut out) {
                            ok = false;
                            break;
                        }
                    }
                    ok
                }
                "WEEKLY" => push(start + Duration::days(k * 7 * step), &mut out),
                "MONTHLY" => match add_months(start, k * step) {
                    Some(t) => push(t, &mut out),
                    None => true,
                },
                _ => match add_months(start, k * 12 * step) {
                    Some(t) => push(t, &mut out),
                    None => true,
                },
            };
            if !more {
                break;
            }
        }
        out
    }
}

/// RFC 5545 line unfolding: a line starting with space/tab continues the previous one.
fn unfold(text: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in text.lines() {
        let l = l.trim_end_matches('\r');
        match (l.strip_prefix(' ').or_else(|| l.strip_prefix('\t')), out.last_mut()) {
            (Some(rest), Some(prev)) => prev.push_str(rest),
            _ => out.push(l.to_string()),
        }
    }
    out
}

fn parse_start(value: &str) -> Option<(DateTime<Local>, bool)> {
    let v = value.trim();
    if v.len() == 8 {
        let d = NaiveDate::parse_from_str(v, "%Y%m%d").ok()?;
        return Some((Local.from_local_datetime(&d.and_hms_opt(0, 0, 0)?).earliest()?, true));
    }
    if let Some(utc) = v.strip_suffix('Z') {
        let t = NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S").ok()?;
        return Some((Utc.from_utc_datetime(&t).with_timezone(&Local), false));
    }
    let t = NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S").ok()?;
    Some((Local.from_local_datetime(&t).earliest()?, false))
}

fn unescape(s: &str) -> String {
    s.replace(r"\n", " ").replace(r"\N", " ").replace(r"\,", ",").replace(r"\;", ";").replace(r"\\", r"\")
}

pub fn parse(text: &str) -> Vec<Series> {
    let mut out = vec![];
    let (mut in_event, mut start, mut title) = (false, None, String::new());
    let (mut rule, mut except): (Option<Rule>, Vec<DateTime<Local>>) = (None, vec![]);
    for line in unfold(text) {
        let (key, value) = match line.split_once(':') {
            Some(kv) => kv,
            None => continue,
        };
        let name = key.split(';').next().unwrap_or("").to_ascii_uppercase();
        match (name.as_str(), value) {
            ("BEGIN", "VEVENT") => {
                in_event = true;
                start = None;
                title.clear();
                rule = None;
                except.clear();
            }
            ("END", "VEVENT") => {
                if let Some((s, all_day)) = start.take() {
                    let first = Event { start: s, all_day, title: if title.is_empty() { "Event".into() } else { title.clone() } };
                    out.push(Series { first, rule: rule.take(), except: std::mem::take(&mut except) });
                }
                in_event = false;
            }
            ("DTSTART", v) if in_event => start = parse_start(v),
            ("SUMMARY", v) if in_event => title = unescape(v),
            ("RRULE", v) if in_event => rule = parse_rule(v),
            ("EXDATE", v) if in_event => except.extend(v.split(',').filter_map(|x| parse_start(x).map(|p| p.0))),
            _ => {}
        }
    }
    out
}

/// Upcoming events (from `now`, within `days`), soonest first.
pub fn upcoming(series: &[Series], now: DateTime<Local>, days: i64, n: usize) -> Vec<Event> {
    let today = now.date_naive();
    let end = now + Duration::days(days + 1);
    let events: Vec<Event> = series.iter().flat_map(|s| s.occurrences(end)).collect();
    let mut v: Vec<Event> = events
        .iter()
        .filter(|e| {
            let d = e.start.date_naive();
            let in_range = d >= today && (d - today).num_days() <= days;
            in_range && (e.all_day || e.start >= now)
        })
        .cloned()
        .collect();
    v.sort_by_key(|e| e.start);
    v.truncate(n);
    v
}

type Fetched = std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, Option<String>)>>;

fn fetched() -> &'static Fetched {
    static F: std::sync::OnceLock<Fetched> = std::sync::OnceLock::new();
    F.get_or_init(Default::default)
}

/// Last download of a calendar link; starts a refresh when it's 30 min old.
fn remote(url: &str) -> Option<String> {
    let url = url.replacen("webcal://", "https://", 1);
    let mut g = fetched().lock().unwrap();
    let stale = g.get(&url).map(|(t, _)| t.elapsed().as_secs() > 1800).unwrap_or(true);
    if stale && std::env::var_os("WAYHOE_DRY_RUN").is_none() {
        let old = g.get(&url).and_then(|x| x.1.clone());
        g.insert(url.clone(), (std::time::Instant::now(), old));
        let u = url.clone();
        std::thread::spawn(move || {
            let text = ureq::get(&u).call().ok().and_then(|mut r| r.body_mut().with_config().limit(8 << 20).read_to_string().ok());
            if let Some(t) = text {
                fetched().lock().unwrap().insert(u, (std::time::Instant::now(), Some(t)));
                crate::appmenu::poke();
            }
        });
    }
    g.get(&url).and_then(|x| x.1.clone())
}

/// Calendars: configured files or links, plus ~/.local/share/wayhoe/calendar.ics.
pub fn load(paths: &[String]) -> Vec<Series> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut texts: Vec<String> = paths
        .iter()
        .filter_map(|p| {
            if p.starts_with("http://") || p.starts_with("https://") || p.starts_with("webcal://") {
                remote(p)
            } else {
                std::fs::read_to_string(p.replacen('~', &home, 1)).ok()
            }
        })
        .collect();
    texts.extend(std::fs::read_to_string(format!("{home}/.local/share/wayhoe/calendar.ics")).ok());
    texts.iter().flat_map(|t| parse(t)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_and_upcoming() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nDTSTART:20261126T090000Z\r\nSUMMARY:Stand\r\n -up\\, team\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20261127\r\nSUMMARY:Holiday\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nDTSTART;TZID=Europe/Istanbul:20261124T100000\r\nSUMMARY:Past\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let ev = parse(ics);
        assert_eq!(ev.len(), 3);
        assert_eq!(ev[0].first.title, "Stand-up, team");
        assert!(ev[1].first.all_day);
        let now = Local.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap();
        let up = upcoming(&ev, now, 7, 3);
        let titles: Vec<&str> = up.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["Stand-up, team", "Holiday"]);
    }

    #[test]
    fn recurring() {
        let ics = "BEGIN:VEVENT\nDTSTART:20261102T100000\nRRULE:FREQ=WEEKLY;BYDAY=MO,WE\nEXDATE:20261125T100000\nSUMMARY:Gym\nEND:VEVENT\nBEGIN:VEVENT\nDTSTART:20261101T090000\nRRULE:FREQ=DAILY;COUNT=3\nSUMMARY:Short\nEND:VEVENT\nBEGIN:VEVENT\nDTSTART;VALUE=DATE:20200126\nRRULE:FREQ=YEARLY\nSUMMARY:Birthday\nEND:VEVENT\nBEGIN:VEVENT\nDTSTART:20260131T080000\nRRULE:FREQ=MONTHLY;UNTIL=20261231T000000Z\nSUMMARY:Rent\nEND:VEVENT\n";
        let s = parse(ics);
        let now = Local.with_ymd_and_hms(2026, 11, 24, 12, 0, 0).unwrap();
        let up = upcoming(&s, now, 7, 10);
        let got: Vec<(String, u32)> = up.iter().map(|e| (e.title.clone(), e.start.day())).collect();
        // Wed 25th is excepted, next Mon 30th; daily COUNT=3 ended on the 3rd;
        // 31 Nov doesn't exist so Rent is skipped this month
        assert_eq!(got, [("Gym".to_string(), 30)]);
        let up = upcoming(&s, Local.with_ymd_and_hms(2027, 1, 20, 12, 0, 0).unwrap(), 7, 10);
        assert_eq!(up.iter().map(|e| e.title.as_str()).collect::<Vec<_>>(), ["Gym", "Birthday", "Gym"]); // Wed 20th 10:00 is already past
    }
}
