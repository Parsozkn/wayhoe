//! Weather widget data from Open-Meteo (no API key). Only the place name the
//! user set as `weather_location` is sent; nothing is fetched without it or
//! under WAYHOE_DRY_RUN. Refreshed every 30 minutes on a background thread.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Hash, Default)]
pub struct Now {
    pub place: String,
    pub temp: i32,
    pub high: i32,
    pub low: i32,
    pub code: u32,
}

/// WMO weather code -> (text, glyph kind: 0 sun, 1 partly, 2 cloud, 3 rain, 4 snow, 5 storm, 6 fog)
pub fn describe(code: u32) -> (&'static str, u8) {
    match code {
        0 => ("Clear", 0),
        1 | 2 => ("Partly Cloudy", 1),
        3 => ("Cloudy", 2),
        45 | 48 => ("Fog", 6),
        51..=67 | 80..=82 => ("Rain", 3),
        71..=77 | 85 | 86 => ("Snow", 4),
        95..=99 => ("Thunderstorms", 5),
        _ => ("—", 2),
    }
}

fn fetch(place: &str) -> Option<Now> {
    let agent = ureq::Agent::new_with_defaults();
    let geo: serde_json::Value = agent
        .get("https://geocoding-api.open-meteo.com/v1/search")
        .query("name", place)
        .query("count", "1")
        .call()
        .ok()?
        .body_mut()
        .read_json()
        .ok()?;
    let hit = geo.get("results")?.get(0)?;
    let (lat, lon) = (hit.get("latitude")?.as_f64()?, hit.get("longitude")?.as_f64()?);
    let name = hit.get("name")?.as_str()?.to_string();
    let f: serde_json::Value = agent
        .get("https://api.open-meteo.com/v1/forecast")
        .query("latitude", lat.to_string())
        .query("longitude", lon.to_string())
        .query("current", "temperature_2m,weather_code")
        .query("daily", "temperature_2m_max,temperature_2m_min")
        .query("timezone", "auto")
        .query("forecast_days", "1")
        .call()
        .ok()?
        .body_mut()
        .read_json()
        .ok()?;
    parse_forecast(&name, &f)
}

pub fn parse_forecast(place: &str, f: &serde_json::Value) -> Option<Now> {
    let cur = f.get("current")?;
    let daily = f.get("daily")?;
    Some(Now {
        place: place.to_string(),
        temp: cur.get("temperature_2m")?.as_f64()?.round() as i32,
        code: cur.get("weather_code")?.as_u64()? as u32,
        high: daily.get("temperature_2m_max")?.get(0)?.as_f64()?.round() as i32,
        low: daily.get("temperature_2m_min")?.get(0)?.as_f64()?.round() as i32,
    })
}

#[derive(Clone, Default)]
pub struct Weather {
    state: Arc<Mutex<(Option<Instant>, String, Option<Now>)>>,
}

impl Weather {
    /// Latest data for `place`; starts a refresh when stale.
    pub fn get(&self, place: &str) -> Option<Now> {
        let place = place.trim();
        if place.is_empty() {
            return None;
        }
        let mut g = self.state.lock().unwrap();
        let stale = g.1 != place || g.0.map(|t| t.elapsed() > Duration::from_secs(1800)).unwrap_or(true);
        if stale && std::env::var_os("WAYHOE_DRY_RUN").is_none() {
            g.0 = Some(Instant::now());
            if g.1 != place {
                g.2 = None;
            }
            g.1 = place.to_string();
            let (me, place) = (self.state.clone(), place.to_string());
            std::thread::spawn(move || {
                let now = fetch(&place);
                let mut g = me.lock().unwrap();
                if g.1 == place && now.is_some() {
                    g.2 = now;
                }
                drop(g);
                crate::appmenu::poke();
            });
        }
        g.2.clone()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn forecast_json() {
        let f: serde_json::Value = serde_json::from_str(r#"{"current":{"temperature_2m":12.6,"weather_code":61},"daily":{"temperature_2m_max":[14.2],"temperature_2m_min":[7.5]}}"#).unwrap();
        let n = super::parse_forecast("Istanbul", &f).unwrap();
        assert_eq!((n.temp, n.high, n.low, n.code), (13, 14, 8, 61));
        assert_eq!(super::describe(n.code).0, "Rain");
    }
}
