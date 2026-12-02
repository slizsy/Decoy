//! Scheduled moves: "weekdays at 08:00, go to Work", "Dec 24 at 18:00,
//! restore real GPS". Same JSON format as the iPhone app (Schedule.swift).
//!
//! item = { id, name, time "HH:MM", date "YYYY-MM-DD" (once only),
//!          repeat once|daily|weekdays|weekends, action move|restore,
//!          lat, lon, enabled, last "YYYY-MM-DD HH:MM" }

use std::sync::Mutex;

use chrono::{Datelike, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, Weekday};
use serde_json::{Value, json};

use crate::store::{read_json, short_id, write_json};

/// Fire late (sleep, app just started) up to this long, never later.
const GRACE_MIN: i64 = 10;
const FILE: &str = "schedule.json";

fn parse_time(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s.get(..5)?, "%H:%M").ok()
}

fn occurs_on(it: &Value, day: NaiveDate) -> bool {
    let weekend = matches!(day.weekday(), Weekday::Sat | Weekday::Sun);
    match it["repeat"].as_str().unwrap_or("once") {
        "once" => it["date"].as_str() == Some(&day.format("%Y-%m-%d").to_string()),
        "weekdays" => !weekend,
        "weekends" => weekend,
        _ => true,
    }
}

fn key(t: NaiveDateTime) -> String {
    t.format("%Y-%m-%d %H:%M").to_string()
}

fn enabled(it: &Value) -> bool {
    it["enabled"].as_bool().unwrap_or(true)
}

pub fn next_run(it: &Value, now: NaiveDateTime) -> Option<NaiveDateTime> {
    if !enabled(it) {
        return None;
    }
    let time = parse_time(it["time"].as_str()?)?;
    let horizon = if it["repeat"].as_str() == Some("once") { 400 } else { 8 };
    (0..horizon).find_map(|i| {
        let day = now.date() + Duration::days(i);
        let t = day.and_time(time);
        (occurs_on(it, day)
            && t >= now - Duration::minutes(GRACE_MIN)
            && it["last"].as_str() != Some(&key(t)))
        .then_some(t)
    })
}

pub struct Schedule(Mutex<Vec<Value>>);

impl Schedule {
    pub fn load() -> Self {
        Schedule(Mutex::new(match read_json(FILE) {
            Some(Value::Array(a)) => a,
            _ => vec![],
        }))
    }

    fn save(v: &[Value]) {
        // unit tests run on in-memory schedules; never touch the user's file
        if cfg!(not(test)) {
            write_json(FILE, &Value::Array(v.to_vec()));
        }
    }

    pub fn all(&self) -> Value {
        let now = Local::now().naive_local();
        Value::Array(
            self.0
                .lock()
                .unwrap()
                .iter()
                .map(|it| {
                    let mut o = it.clone();
                    o["next"] = next_run(it, now)
                        .map(|t| json!(t.format("%Y-%m-%dT%H:%M").to_string()))
                        .unwrap_or(Value::Null);
                    o
                })
                .collect(),
        )
    }

    pub fn add(&self, raw: &Value) -> Result<Value, String> {
        let time = raw["time"].as_str().and_then(parse_time).ok_or("check the time")?;
        let restore = raw["action"].as_str() == Some("restore");
        let (lat, lon) = (raw["lat"].as_f64(), raw["lon"].as_f64());
        if !restore && (lat.is_none() || lon.is_none()) {
            return Err("pick where to move to".into());
        }
        let repeat = match raw["repeat"].as_str() {
            Some(r @ ("once" | "daily" | "weekdays" | "weekends")) => r,
            _ => "once",
        };
        let date = raw["date"]
            .as_str()
            .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
            .unwrap_or_else(|| Local::now().date_naive());
        let name = raw["name"].as_str().unwrap_or("").trim();
        let item = json!({
            "id": short_id(),
            "name": if !name.is_empty() { name } else if restore { "Restore real GPS" } else { "Scheduled move" },
            "time": time.format("%H:%M").to_string(),
            "date": date.format("%Y-%m-%d").to_string(),
            "repeat": repeat,
            "action": if restore { "restore" } else { "move" },
            "lat": lat, "lon": lon,
            "enabled": true, "last": null,
        });
        let mut v = self.0.lock().unwrap();
        v.push(item.clone());
        Self::save(&v);
        Ok(item)
    }

    pub fn set_enabled(&self, id: &str, on: bool) {
        let mut v = self.0.lock().unwrap();
        for it in v.iter_mut().filter(|it| it["id"] == id) {
            it["enabled"] = json!(on);
            if on {
                it["last"] = Value::Null;
            }
        }
        Self::save(&v);
    }

    pub fn remove(&self, id: &str) {
        let mut v = self.0.lock().unwrap();
        v.retain(|it| it["id"] != id);
        Self::save(&v);
    }

    /// Items to fire at `now`; marks them fired (and turns "once" items off).
    pub fn due(&self, now: NaiveDateTime) -> Vec<Value> {
        let mut v = self.0.lock().unwrap();
        let mut fire = vec![];
        for it in v.iter_mut() {
            let Some(time) = it["time"].as_str().and_then(parse_time) else { continue };
            if !enabled(it) || !occurs_on(it, now.date()) {
                continue;
            }
            let t = now.date().and_time(time);
            if t <= now && now <= t + Duration::minutes(GRACE_MIN) && it["last"].as_str() != Some(&key(t)) {
                it["last"] = json!(key(t));
                if it["repeat"].as_str() == Some("once") {
                    it["enabled"] = json!(false);
                }
                fire.push(it.clone());
            }
        }
        if !fire.is_empty() {
            Self::save(&v);
        }
        fire
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    fn sched(items: Vec<Value>) -> Schedule {
        Schedule(Mutex::new(items))
    }

    #[test]
    fn once_fires_once_within_grace() {
        let s = sched(vec![json!({"id":"a","time":"08:00","date":"2026-12-02","repeat":"once","enabled":true})]);
        assert!(s.due(at("2026-12-02 07:59")).is_empty());
        assert_eq!(s.due(at("2026-12-02 08:03")).len(), 1);
        assert!(s.due(at("2026-12-02 08:04")).is_empty(), "fired twice");
        assert!(next_run(&s.0.lock().unwrap()[0], at("2026-12-02 08:04")).is_none());
    }

    #[test]
    fn too_late_is_skipped() {
        let s = sched(vec![json!({"id":"a","time":"08:00","date":"2026-12-02","repeat":"once","enabled":true})]);
        assert!(s.due(at("2026-12-02 08:11")).is_empty());
    }

    #[test]
    fn weekdays_skip_weekend() {
        // 2026-12-05 is a Saturday, 2026-12-07 a Monday
        let it = json!({"time":"09:30","repeat":"weekdays","enabled":true});
        assert_eq!(next_run(&it, at("2026-12-05 10:00")), Some(at("2026-12-07 09:30")));
        let we = json!({"time":"09:30","repeat":"weekends","enabled":true});
        assert_eq!(next_run(&we, at("2026-12-02 10:00")), Some(at("2026-12-05 09:30")));
    }

    #[test]
    fn daily_fires_again_next_day() {
        let s = sched(vec![json!({"id":"a","time":"23:59","repeat":"daily","enabled":true})]);
        assert_eq!(s.due(at("2026-12-02 23:59")).len(), 1);
        assert!(s.due(at("2026-12-03 00:05")).is_empty());
        assert_eq!(s.due(at("2026-12-03 23:59")).len(), 1);
    }

    #[test]
    fn add_validates() {
        let s = sched(vec![]);
        assert!(s.add(&json!({"time":"25:00","action":"restore"})).is_err());
        assert!(s.add(&json!({"time":"08:00","action":"move"})).is_err());
    }
}
