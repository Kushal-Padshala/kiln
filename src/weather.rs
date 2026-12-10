use serde::Deserialize;

#[derive(Clone, Debug, PartialEq)]
pub struct LiveWeather {
    pub city: String,
    pub region: String,
    pub lat: f64,
    pub lon: f64,
    pub condition: String,
    pub weather_code: u16,
    pub temp_c: f32,
    pub apparent_c: f32,
    pub cloud_cover: f32,
    pub precip_mm: f32,
    pub rain_mm: f32,
    pub snow_cm: f32,
    pub wind_kmh: f32,
    pub wind_deg: f32,
    pub visibility_m: f32,
    pub is_day: bool,
    pub utc_offset_secs: i64,
    pub sunrise_secs: i64,
    pub sunset_secs: i64,
    pub fetched_at: u64,
}

impl LiveWeather {
    pub fn summary(&self) -> String {
        let temp = self.temp_c.round() as i32;
        if self.city.is_empty() {
            format!("{} · {}°C", self.condition, temp)
        } else {
            format!("{} · {}°C · {}", self.condition, temp, self.city)
        }
    }

    pub fn to_scene_weather(&self, unix_now: u64) -> crate::scene::Weather {
        let local_now = (unix_now as i64 + self.utc_offset_secs).rem_euclid(86_400);
        let (day_frac, is_evening, sun_x, moon_x, moon_elev) = if self.sunset_secs > self.sunrise_secs {
            let day_len = (self.sunset_secs - self.sunrise_secs) as f32;
            let night_len = (86_400 - (self.sunset_secs - self.sunrise_secs)).max(1) as f32;
            if local_now >= self.sunrise_secs && local_now <= self.sunset_secs {
                let u = ((local_now - self.sunrise_secs) as f32 / day_len).clamp(0.0, 1.0);
                let elev = (u * std::f32::consts::PI).sin();
                (elev, u >= 0.5, 0.14 + 0.72 * u, 0.78, 0.0)
            } else {
                let to_sunrise = (self.sunrise_secs - local_now).rem_euclid(86_400);
                let since_sunset = (local_now - self.sunset_secs).rem_euclid(86_400);
                let night_u = (since_sunset as f32 / night_len).clamp(0.0, 1.0);
                let moon_elev = (night_u * std::f32::consts::PI).sin();
                let moon_x = 0.18 + 0.64 * night_u;
                if to_sunrise <= since_sunset {
                    let frac = -(to_sunrise as f32 / 3600.0).clamp(0.0, 1.0);
                    (frac, false, 0.14, moon_x, moon_elev)
                } else {
                    let frac = -(since_sunset as f32 / 3600.0).clamp(0.0, 1.0);
                    (frac, true, 0.86, moon_x, moon_elev)
                }
            }
        } else if self.is_day {
            (0.65, false, 0.45, 0.78, 0.0)
        } else {
            (-0.85, true, 0.82, 0.65, 0.7)
        };

        let wind_rad = self.wind_deg.to_radians();
        let wind_vx = -wind_rad.sin() * (self.wind_kmh / 35.0).clamp(0.0, 1.8);
        // Total precipitation also includes snow; do not turn it into rain
        // when the provider reports a specific precipitation type.
        let rain_mm = if self.snow_cm > 0.0 || self.rain_mm > 0.0 { self.rain_mm } else { self.precip_mm };
        let rain_intensity = rain_intensity(self.weather_code, rain_mm);
        let snow_intensity = snow_intensity(self.weather_code, self.snow_cm, self.precip_mm);
        let fog = fog_amount(self.weather_code, self.visibility_m);
        let storm = matches!(self.weather_code, 95 | 96 | 99);

        crate::scene::Weather {
            cloud_cover: self.cloud_cover.clamp(0.0, 1.0),
            rain_intensity,
            snow_intensity,
            fog,
            storm,
            wind_vx,
            wind_kmh: self.wind_kmh.max(0.0),
            temp_c: self.temp_c,
            day_frac,
            is_evening,
            sun_x,
            moon_x,
            moon_elev,
        }
    }
}

fn rain_intensity(code: u16, mm: f32) -> f32 {
    let base = match code {
        51 | 56 => 0.18,
        53 => 0.30,
        55 | 57 => 0.45,
        61 | 66 | 80 => 0.38,
        63 | 81 => 0.65,
        65 | 67 | 82 => 0.92,
        95 | 96 | 99 => 0.88,
        _ if mm > 0.05 && !matches!(code, 71 | 73 | 75 | 77 | 85 | 86) => (mm / 5.0).clamp(0.15, 1.0),
        _ => 0.0,
    };
    if base > 0.0 && mm > 0.0 {
        base.max((mm / 6.0).clamp(0.15, 1.0))
    } else {
        base
    }
}

fn snow_intensity(code: u16, snow_cm: f32, precip_mm: f32) -> f32 {
    let base = match code {
        71 | 77 | 85 => 0.40,
        73 => 0.68,
        75 | 86 => 0.95,
        _ if snow_cm > 0.01 => (snow_cm / 1.5).clamp(0.2, 1.0),
        _ => 0.0,
    };
    if base > 0.0 {
        base.max((snow_cm / 1.5).clamp(0.0, 1.0)).max((precip_mm / 4.0).clamp(0.0, 0.8))
    } else {
        0.0
    }
}

fn fog_amount(code: u16, visibility_m: f32) -> f32 {
    let by_code: f32 = match code {
        45 => 0.72,
        48 => 0.85,
        _ => 0.0,
    };
    let by_vis = if visibility_m > 0.0 && visibility_m < 4000.0 {
        (1.0 - visibility_m / 4000.0).clamp(0.0, 0.85)
    } else {
        0.0
    };
    by_code.max(by_vis)
}

pub fn wmo_label(code: u16) -> &'static str {
    match code {
        0 => "Clear sky",
        1 => "Mainly clear",
        2 => "Partly cloudy",
        3 => "Overcast",
        45 | 48 => "Fog",
        51 => "Light drizzle",
        53 => "Drizzle",
        55 => "Dense drizzle",
        56 | 57 => "Freezing drizzle",
        61 => "Light rain",
        63 => "Rain",
        65 => "Heavy rain",
        66 | 67 => "Freezing rain",
        71 => "Light snow",
        73 => "Snow",
        75 => "Heavy snow",
        77 => "Snow grains",
        80 => "Light showers",
        81 => "Showers",
        82 => "Heavy showers",
        85 | 86 => "Snow showers",
        95 => "Thunderstorm",
        96 | 99 => "Thunderstorm with hail",
        _ => "Cloudy",
    }
}

fn parse_clock_secs(iso: &str) -> Option<i64> {
    let (_, time) = iso.split_once('T')?;
    let (h, m) = time.split_once(':')?;
    let h: i64 = h.parse().ok()?;
    let m: i64 = m.get(..2)?.parse().ok()?;
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some(h * 3600 + m * 60)
}

#[derive(Deserialize)]
struct GeocodeResp {
    results: Option<Vec<GeocodeHit>>,
}

#[derive(Deserialize)]
struct GeocodeHit {
    name: String,
    #[serde(default)]
    admin1: String,
    #[serde(default)]
    country: String,
    latitude: f64,
    longitude: f64,
}

#[derive(Deserialize)]
struct IpWhoResp {
    #[serde(default)]
    success: bool,
    latitude: Option<f64>,
    longitude: Option<f64>,
    #[serde(default)]
    city: String,
    #[serde(default)]
    region: String,
}

#[derive(Deserialize)]
struct IpApiResp {
    latitude: Option<f64>,
    longitude: Option<f64>,
    #[serde(default)]
    city: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    country_name: String,
}

#[derive(Deserialize)]
struct ForecastResp {
    #[serde(default)]
    utc_offset_seconds: i64,
    current: CurrentWeather,
    #[serde(default)]
    daily: Option<DailySun>,
}

#[derive(Deserialize)]
struct CurrentWeather {
    temperature_2m: f32,
    #[serde(default)]
    apparent_temperature: f32,
    #[serde(default = "default_day")]
    is_day: u8,
    #[serde(default)]
    precipitation: f32,
    #[serde(default)]
    rain: f32,
    #[serde(default)]
    showers: f32,
    #[serde(default)]
    snowfall: f32,
    #[serde(default)]
    weather_code: u16,
    #[serde(default)]
    cloud_cover: f32,
    #[serde(default)]
    wind_speed_10m: f32,
    #[serde(default)]
    wind_direction_10m: f32,
    visibility: Option<f32>,
}

fn default_day() -> u8 {
    1
}

#[derive(Deserialize)]
struct DailySun {
    #[serde(default)]
    sunrise: Vec<Option<String>>,
    #[serde(default)]
    sunset: Vec<Option<String>>,
}

pub fn parse_forecast(json: &str, lat: f64, lon: f64, city: &str, region: &str, fetched_at: u64) -> Result<LiveWeather, String> {
    let resp: ForecastResp = serde_json::from_str(json).map_err(|e| format!("weather parse failed: {e}"))?;
    let (sunrise_secs, sunset_secs) = resp.daily.and_then(|d| {
        let rise = parse_clock_secs(d.sunrise.first()?.as_deref()?)?;
        let set = parse_clock_secs(d.sunset.first()?.as_deref()?)?;
        Some((rise, set))
    }).unwrap_or_default();
    let c = resp.current;
    Ok(LiveWeather {
        city: city.to_string(),
        region: region.to_string(),
        lat,
        lon,
        condition: wmo_label(c.weather_code).to_string(),
        weather_code: c.weather_code,
        temp_c: c.temperature_2m,
        apparent_c: c.apparent_temperature,
        cloud_cover: (c.cloud_cover / 100.0).clamp(0.0, 1.0),
        precip_mm: c.precipitation.max(0.0),
        rain_mm: (c.rain + c.showers).max(0.0),
        snow_cm: c.snowfall.max(0.0),
        wind_kmh: c.wind_speed_10m.max(0.0),
        wind_deg: c.wind_direction_10m.rem_euclid(360.0),
        visibility_m: c.visibility.unwrap_or(24_000.0).max(0.0),
        is_day: c.is_day != 0,
        utc_offset_secs: resp.utc_offset_seconds,
        sunrise_secs,
        sunset_secs,
        fetched_at,
    })
}

pub fn parse_coords(s: &str) -> Option<(f64, f64)> {
    let (a, b) = s.split_once(',')?;
    let lat: f64 = a.trim().parse().ok()?;
    let lon: f64 = b.trim().parse().ok()?;
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)).then_some((lat, lon))
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn curl_text(url: &str) -> Result<String, String> {
    let out = tokio::process::Command::new("curl")
        .args(["-fsSL", "--max-time", "6", url])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("curl failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("request failed ({})", out.status));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("invalid utf-8: {e}"))
}

async fn auto_locate() -> Result<(f64, f64, String, String), String> {
    if let Ok(raw) = curl_text("https://ipwho.is/").await
        && let Ok(resp) = serde_json::from_str::<IpWhoResp>(&raw)
        && resp.success
        && let (Some(lat), Some(lon)) = (resp.latitude, resp.longitude)
    {
        return Ok((lat, lon, resp.city, resp.region));
    }
    if let Ok(raw) = curl_text("https://ipapi.co/json/").await
        && let Ok(resp) = serde_json::from_str::<IpApiResp>(&raw)
        && let (Some(lat), Some(lon)) = (resp.latitude, resp.longitude)
    {
        let region = if resp.region.is_empty() { resp.country_name } else { resp.region };
        return Ok((lat, lon, resp.city, region));
    }
    Err("could not detect location; try /scene weather <city>".into())
}

async fn locate(query: Option<&str>) -> Result<(f64, f64, String, String), String> {
    let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) else {
        return auto_locate().await;
    };
    if let Some((lat, lon)) = parse_coords(q) {
        return Ok((lat, lon, format!("{lat:.2}, {lon:.2}"), String::new()));
    }
    let url = format!("https://geocoding-api.open-meteo.com/v1/search?name={}&count=1&language=en&format=json", url_encode(q));
    let raw = curl_text(&url).await?;
    let resp: GeocodeResp = serde_json::from_str(&raw).map_err(|e| format!("location parse failed: {e}"))?;
    let hit = resp.results.and_then(|mut r| if r.is_empty() { None } else { Some(r.remove(0)) })
        .ok_or_else(|| format!("no location found for \"{q}\""))?;
    let region = if hit.admin1.is_empty() { hit.country } else { hit.admin1 };
    Ok((hit.latitude, hit.longitude, hit.name, region))
}

pub async fn fetch(query: Option<&str>, cached_loc: Option<(f64, f64, String, String)>) -> Result<LiveWeather, String> {
    let (lat, lon, city, region) = match cached_loc {
        Some(loc) => loc,
        None => locate(query).await?,
    };
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.4}&longitude={lon:.4}&current=temperature_2m,apparent_temperature,is_day,precipitation,rain,showers,snowfall,weather_code,cloud_cover,wind_speed_10m,wind_direction_10m,visibility&daily=sunrise,sunset&timezone=auto&forecast_days=1"
    );
    let raw = curl_text(&url).await?;
    parse_forecast(&raw, lat, lon, &city, &region, crate::app::unix_now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_open_meteo_and_computes_solar_phase() {
        let json = r#"{
            "latitude": 40.71,
            "longitude": -73.99,
            "utc_offset_seconds": -18000,
            "current": {
                "temperature_2m": 6.5,
                "apparent_temperature": 2.2,
                "is_day": 1,
                "precipitation": 0.0,
                "rain": 0.0,
                "showers": 0.0,
                "snowfall": 0.0,
                "weather_code": 2,
                "cloud_cover": 45,
                "wind_speed_10m": 18.0,
                "wind_direction_10m": 270,
                "visibility": 24000.0
            },
            "daily": {
                "sunrise": ["2026-12-08T07:00"],
                "sunset": ["2026-12-08T17:00"]
            }
        }"#;
        let w = parse_forecast(json, 40.71, -73.99, "New York", "New York", 0).unwrap();
        assert_eq!(w.condition, "Partly cloudy");
        assert!((w.cloud_cover - 0.45).abs() < 0.001);
        assert_eq!(w.sunrise_secs, 7 * 3600);
        assert_eq!(w.sunset_secs, 17 * 3600);

        let noon_utc = 17 * 3600;
        let sw = w.to_scene_weather(noon_utc);
        assert!(sw.day_frac > 0.95);
        assert!((sw.sun_x - 0.5).abs() < 0.02);
        assert!(sw.wind_vx > 0.4);

        let sunset_utc = 22 * 3600 + 20 * 60;
        let dusk = w.to_scene_weather(sunset_utc);
        assert!(dusk.is_evening);
        assert!(dusk.day_frac < 0.0 && dusk.day_frac > -0.5);

        let midnight_utc = 5 * 3600;
        let night = w.to_scene_weather(midnight_utc);
        assert!(night.day_frac <= -0.99);
        assert!(night.moon_elev > 0.8);
    }

    #[test]
    fn missing_sunrise_and_sunset_use_provider_daylight() {
        for is_day in [0, 1] {
            let json = format!(r#"{{
                "current": {{ "temperature_2m": -4, "is_day": {is_day}, "visibility": null }},
                "daily": {{ "sunrise": [null], "sunset": [null] }}
            }}"#);
            let w = parse_forecast(&json, 78.2, 15.6, "Longyearbyen", "", 0).unwrap();
            assert_eq!(w.to_scene_weather(0).day_frac > 0.0, is_day == 1);
            assert_eq!(w.to_scene_weather(12 * 3600).day_frac > 0.0, is_day == 1);
        }
    }

    #[test]
    fn maps_rain_snow_fog_and_storm_intensities() {
        let json = r#"{
            "utc_offset_seconds": 0,
            "current": {
                "temperature_2m": -2.0,
                "apparent_temperature": -6.0,
                "is_day": 0,
                "precipitation": 2.4,
                "rain": 0.0,
                "showers": 0.0,
                "snowfall": 1.2,
                "weather_code": 73,
                "cloud_cover": 95,
                "wind_speed_10m": 20.0,
                "wind_direction_10m": 90,
                "visibility": 1200.0
            }
        }"#;
        let w = parse_forecast(json, 0.0, 0.0, "Oslo", "", 0).unwrap();
        let sw = w.to_scene_weather(0);
        assert!(sw.snow_intensity > 0.6);
        assert_eq!(sw.rain_intensity, 0.0);
        assert!(sw.fog > 0.6);
        assert!(sw.wind_vx < -0.4);
        assert!(!sw.storm);

        let mut w = w;
        w.weather_code = 95;
        w.snow_cm = 0.0;
        w.rain_mm = 2.4;
        let storm = w.to_scene_weather(0);
        assert!(storm.storm);
        assert!(storm.rain_intensity > 0.8);
        assert_eq!(storm.snow_intensity, 0.0);
    }
}
