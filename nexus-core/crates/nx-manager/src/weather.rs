//! The `weather` tool: an exact Open-Meteo forecast for a place through the safe HTTP path.
//!
//! The addresses are fixed HTTPS endpoints; tests point [`Endpoints`] at a local fake server.

use std::collections::HashMap;
use std::time::Duration;

use nx_base::net::{self, Options};
use serde_json::Value;
use nx_types::ToolError;

pub const GEOCODING_URL: &str = "https://geocoding-api.open-meteo.com/v1/search";
pub const FORECAST_URL: &str = "https://api.open-meteo.com/v1/forecast";
pub const DEFAULT_DAYS: u64 = 2;
pub const MAX_DAYS: u64 = 7;
pub const MAX_PLACE_CHARS: usize = 200;
pub const MAX_NAME_CHARS: usize = 60;
pub const TIMEOUT_SECONDS: u64 = 5;
pub const MAX_RESPONSE_BYTES: usize = 128 * 1024;

#[derive(Clone, Debug)]
pub struct Endpoints {
    pub geocoding: String,
    pub forecast: String,
    pub options: Options,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            geocoding: GEOCODING_URL.to_owned(),
            forecast: FORECAST_URL.to_owned(),
            options: Options {
                timeout: Duration::from_secs(TIMEOUT_SECONDS),
                max_bytes: MAX_RESPONSE_BYTES,
                allow_non_public: false,
            },
        }
    }
}

fn invalid_response() -> ToolError {
    ToolError::new("weather: the weather service sent an invalid response")
}

fn url_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(*byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A name on one line, whitespace collapsed and at most `limit` characters (ellipsis included).
pub fn clean_name(text: &str, limit: usize) -> String {
    let joined: String = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if joined.chars().count() <= limit {
        return joined;
    }
    let mut shortened: String = joined.chars().take(limit.saturating_sub(1)).collect();
    shortened.truncate(shortened.trim_end().len());
    shortened.push('…');
    shortened
}

fn number(value: f64) -> String {
    let rounded = (value * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 { format!("{rounded:.0}") } else { format!("{rounded:.1}") }
}

fn percent(value: f64) -> String {
    format!("{:.0}%", value.round())
}

fn condition(code: i64) -> &'static str {
    match code {
        0 => "clear sky",
        1 => "mainly clear",
        2 => "partly cloudy",
        3 => "overcast",
        45 => "fog",
        48 => "rime fog",
        51 => "light drizzle",
        53 => "drizzle",
        55 => "heavy drizzle",
        56 => "light freezing drizzle",
        57 => "heavy freezing drizzle",
        61 => "light rain",
        63 => "rain",
        65 => "heavy rain",
        66 => "light freezing rain",
        67 => "heavy freezing rain",
        71 => "light snow",
        73 => "snow",
        75 => "heavy snow",
        77 => "snow grains",
        80 => "light rain showers",
        81 => "rain showers",
        82 => "heavy rain showers",
        85 => "light snow showers",
        86 => "heavy snow showers",
        95 => "thunderstorm",
        96 => "thunderstorm with light hail",
        99 => "thunderstorm with heavy hail",
        _ => "unknown weather",
    }
}

fn code_of(value: &Value) -> i64 {
    value
        .as_i64()
        .or_else(|| value.as_f64().filter(|number| number.fract() == 0.0).map(|number| number as i64))
        .unwrap_or(-1)
}

async fn fetch_json(url: &str, options: Options) -> Result<Value, ToolError> {
    let response = net::get(url, options).await.map_err(|error| {
        ToolError::new(format!("weather: the weather service is unavailable ({})", error.0))
    })?;
    if response.status != 200 {
        return Err(ToolError::new(format!(
            "weather: the weather service returned HTTP {}",
            response.status
        )));
    }
    if response.truncated {
        return Err(ToolError::new("weather: the weather response is too large"));
    }
    serde_json::from_slice(&response.body).map_err(|_| invalid_response())
}

fn place_label(name: &str, region: &str, country: &str) -> String {
    [name, region, country]
        .into_iter()
        .map(|part| clean_name(part, MAX_NAME_CHARS))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

async fn resolve(place: &str, endpoints: &Endpoints) -> Result<Result<Value, String>, ToolError> {
    let url = format!("{}?name={}&count=5&language=en&format=json", endpoints.geocoding, url_encode(place));
    let geo = fetch_json(&url, endpoints.options).await?;
    let results = geo.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
    if results.is_empty() {
        return Ok(Err(format!("weather: no place found for \"{}\"", clean_name(place, MAX_NAME_CHARS))));
    }
    let mut labels: Vec<String> = Vec::new();
    for item in &results {
        let label = place_label(
            text_of(item, "name"),
            text_of(item, "admin1"),
            text_of(item, "country"),
        );
        if !label.is_empty() && !labels.contains(&label) {
            labels.push(label);
        }
    }
    if labels.len() > 1 {
        let mut text = format!(
            "Several places match \"{}\". Ask the user which one:\n",
            clean_name(place, MAX_NAME_CHARS)
        );
        for label in labels.iter().take(5) {
            text.push_str(&format!("- {label}\n"));
        }
        return Ok(Ok(Value::String(text.trim_end().to_owned())));
    }
    Ok(Ok(results[0].clone()))
}

/// Run `weather {place, days?}` against `endpoints`.
pub async fn run(args: Value, endpoints: &Endpoints) -> Result<String, ToolError> {
    let place = match args.get("place") {
        Some(Value::String(text)) => text.trim().to_owned(),
        _ => String::new(),
    };
    if place.is_empty()
        || place.chars().count() > MAX_PLACE_CHARS
        || place.chars().any(|c| c.is_control())
    {
        return Err(ToolError::new(format!(
            "weather: place must be one line of non-empty text, at most {MAX_PLACE_CHARS} characters"
        )));
    }
    let days = match args.get("days") {
        None | Some(Value::Null) => DEFAULT_DAYS,
        Some(Value::Number(number)) => match number.as_u64() {
            Some(value) if (1..=MAX_DAYS).contains(&value) => value,
            _ => {
                return Err(ToolError::new(format!(
                    "weather: days must be a whole number from 1 to {MAX_DAYS}"
                )));
            }
        },
        Some(_) => {
            return Err(ToolError::new(format!("weather: days must be a whole number from 1 to {MAX_DAYS}")));
        }
    };

    let place_value = match resolve(&place, endpoints).await? {
        Ok(value) if value.is_string() => return Ok(value.as_str().unwrap_or_default().to_owned()),
        Ok(value) => value,
        Err(message) => return Err(ToolError::new(message)),
    };
    let name = text_of(&place_value, "name").to_owned();
    let region = text_of(&place_value, "admin1");
    let country = text_of(&place_value, "country");
    if name.trim().is_empty() {
        return Err(invalid_response());
    }
    let latitude = place_value.get("latitude").and_then(Value::as_f64).ok_or_else(invalid_response)?;
    let longitude = place_value.get("longitude").and_then(Value::as_f64).ok_or_else(invalid_response)?;
    let url = format!(
        "{}?latitude={}&longitude={}&timezone=auto&forecast_days={days}&daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_sum,precipitation_probability_max&hourly=precipitation_probability",
        endpoints.forecast, latitude, longitude
    );
    let forecast = fetch_json(&url, endpoints.options).await?;
    let daily = forecast.get("daily").and_then(Value::as_object).ok_or_else(invalid_response)?;
    let dates = daily.get("time").and_then(Value::as_array).ok_or_else(invalid_response)?;
    let codes = daily.get("weather_code").and_then(Value::as_array).ok_or_else(invalid_response)?;
    let highs = daily.get("temperature_2m_max").and_then(Value::as_array).ok_or_else(invalid_response)?;
    let lows = daily.get("temperature_2m_min").and_then(Value::as_array).ok_or_else(invalid_response)?;
    let rain = daily.get("precipitation_sum").and_then(Value::as_array).ok_or_else(invalid_response)?;
    let chances = daily
        .get("precipitation_probability_max")
        .or_else(|| daily.get("precipitation_probability"))
        .and_then(Value::as_array);

    let mut wet_hours: HashMap<String, u32> = HashMap::new();
    if let (Some(times), Some(probabilities)) = (
        forecast.pointer("/hourly/time").and_then(Value::as_array),
        forecast.pointer("/hourly/precipitation_probability").and_then(Value::as_array),
    ) {
        for (time, probability) in times.iter().zip(probabilities) {
            let Some(date) = time.as_str().and_then(|time| time.get(..10)) else { continue };
            if probability.as_f64().is_some_and(|value| value >= 40.0) {
                *wet_hours.entry(date.to_owned()).or_default() += 1;
            }
        }
    }

    let timezone = clean_name(
        forecast
            .get("timezone")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .or_else(|| place_value.get("timezone").and_then(Value::as_str))
            .unwrap_or("unknown"),
        MAX_NAME_CHARS,
    );
    let mut lines = vec![format!(
        "{}, timezone {timezone}",
        place_label(&name, region, country)
    )];
    for (index, date) in dates.iter().take(days as usize).enumerate() {
        let Some(date) = date.as_str() else { return Err(invalid_response()) };
        let code = codes.get(index).map(code_of).unwrap_or(-1);
        let high = highs.get(index).and_then(Value::as_f64).ok_or_else(invalid_response)?;
        let low = lows.get(index).and_then(Value::as_f64).ok_or_else(invalid_response)?;
        let mm = rain.get(index).and_then(Value::as_f64).unwrap_or(0.0);
        let chance = chances.and_then(|list| list.get(index)).and_then(Value::as_f64).unwrap_or(0.0);
        let hours = wet_hours.get(date).copied().unwrap_or(0);
        lines.push(format!(
            "{date}: {}; min {} °C, max {} °C; rain chance {}; rain {} mm; {hours} hours with rain >=40%",
            condition(code),
            number(low),
            number(high),
            percent(chance),
            number(mm)
        ));
    }
    if lines.len() == 1 {
        return Err(invalid_response());
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    type Handler = Arc<dyn Fn(&str) -> (u16, Vec<u8>) + Send + Sync>;

    async fn fake_server(handler: Handler) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else { return };
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                        let Ok(read) = socket.read(&mut chunk).await else { return };
                        if read == 0 {
                            break;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                    }
                    let line = String::from_utf8_lossy(&buffer);
                    let path = line.lines().next().and_then(|line| line.split(' ').nth(1)).unwrap_or("").to_owned();
                    let (status, body) = handler(&path);
                    let head = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                });
            }
        });
        (format!("http://{address}"), handle)
    }

    fn fake_endpoints(base: &str) -> Endpoints {
        Endpoints {
            geocoding: format!("{base}/search"),
            forecast: format!("{base}/forecast"),
            options: Options {
                timeout: Duration::from_secs(2),
                max_bytes: 16 * 1024,
                allow_non_public: true,
            },
        }
    }

    #[tokio::test]
    async fn forecasts_days_with_rain_hours_and_cleaned_place() {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        let long_name = "Bengaluru\nMetropolitan   District that has a very long name beyond sixty characters";
        let geo = json!({"results": [{
            "name": long_name,
            "admin1": "Karnataka",
            "country": "India",
            "latitude": 12.97,
            "longitude": 77.59,
            "timezone": "Asia/Kolkata"
        }]});
        let forecast = json!({
            "timezone": "Asia/Kolkata",
            "daily": {
                "time": ["2027-01-02", "2027-01-03"],
                "weather_code": [61, 0],
                "temperature_2m_max": [27.6, 28.2],
                "temperature_2m_min": [16.0, 17.4],
                "precipitation_sum": [4.2, 0.0],
                "precipitation_probability_max": [70, 10]
            },
            "hourly": {
                "time": [
                    "2027-01-02T00:00", "2027-01-02T01:00", "2027-01-02T02:00", "2027-01-02T03:00",
                    "2027-01-03T00:00"
                ],
                "precipitation_probability": [40, 39, 60, 80, 20]
            }
        });
        let handler = Arc::new(move |path: &str| {
            log.lock().unwrap().push(path.to_owned());
            match path {
                _ if path.starts_with("/search") => (200, geo.to_string().into_bytes()),
                _ if path.starts_with("/forecast") => (200, forecast.to_string().into_bytes()),
                _ => (404, b"{}".to_vec()),
            }
        });
        let (base, server) = fake_server(handler).await;
        let output = run(json!({"place": "Bengaluru", "days": 2}), &fake_endpoints(&base)).await.expect("forecast");
        let first_line = output.lines().next().unwrap();
        assert!(first_line.contains("Bengaluru Metropolitan District"), "{output}");
        assert!(first_line.ends_with(", timezone Asia/Kolkata"), "{output}");
        assert!(first_line.chars().count() <= MAX_NAME_CHARS + ", Karnataka, India, timezone Asia/Kolkata".len(), "{first_line}");
        assert!(!first_line.contains('\n'), "{first_line}");
        assert!(output.contains("2027-01-02: light rain; min 16 °C, max 27.6 °C; rain chance 70%; rain 4.2 mm; 3 hours with rain >=40%"), "{output}");
        assert!(output.contains("2027-01-03: clear sky; min 17.4 °C, max 28.2 °C; rain chance 10%; rain 0 mm; 0 hours with rain >=40%"), "{output}");
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(seen[0].contains("/search?name=Bengaluru&count=5&language=en&format=json") || seen[0].contains("name=Bengaluru"), "{seen:?}");
        assert!(seen[0].contains("count=5") && seen[0].contains("language=en") && seen[0].contains("format=json"), "{seen:?}");
        assert!(seen[1].contains("latitude=12.97") && seen[1].contains("longitude=77.59") && seen[1].contains("forecast_days=2"), "{seen:?}");
        assert!(seen[1].contains("hourly=precipitation_probability"), "{seen:?}");
        assert!(seen[1].contains("precipitation_probability_max"), "{seen:?}");
        server.abort();
    }

    #[tokio::test]
    async fn ambiguous_place_returns_candidates_without_forecasting() {
        let geo = json!({"results": [
            {"name": "Springfield", "admin1": "Missouri", "country": "United States", "latitude": 37.2, "longitude": -93.3},
            {"name": "Springfield", "admin1": "Illinois", "country": "United States", "latitude": 39.8, "longitude": -89.6}
        ]});
        let handler = Arc::new(move |path: &str| match path {
            _ if path.starts_with("/search") => (200, geo.to_string().into_bytes()),
            _ => (200, json!({"unexpected": true}).to_string().into_bytes()),
        });
        let (base, server) = fake_server(handler).await;
        let output = run(json!({"place": "Springfield"}), &fake_endpoints(&base)).await.expect("candidates");
        assert!(output.contains("Several places match \"Springfield\""), "{output}");
        assert!(output.contains("- Springfield, Missouri, United States"), "{output}");
        assert!(output.contains("- Springfield, Illinois, United States"), "{output}");
        assert!(!output.contains("2027-"), "{output}");
        server.abort();
    }

    #[tokio::test]
    async fn bad_arguments_and_plain_errors() {
        let default = Endpoints::default();
        for args in [json!({}), json!({"place": "   "}), json!({"place": "x".repeat(201)}), json!({"place": "a\nb"})] {
            let error = run(args, &default).await.unwrap_err();
            assert!(error.0.starts_with("weather: place must be"), "{}", error.0);
        }
        for days in [json!(0), json!(8), json!(2.5), json!("2")] {
            let error = run(json!({"place": "Paris", "days": days}), &default).await.unwrap_err();
            assert!(error.0.starts_with("weather: days must be"), "{}", error.0);
        }

        let handler = Arc::new(|path: &str| match path {
            _ if path.starts_with("/search") => (200, json!({"results": []}).to_string().into_bytes()),
            _ => (500, b"not json".to_vec()),
        });
        let (base, server) = fake_server(handler).await;
        let error = run(json!({"place": "Atlantis"}), &fake_endpoints(&base)).await.unwrap_err();
        assert_eq!(error.0, "weather: no place found for \"Atlantis\"");
        server.abort();

        let handler = Arc::new(|_path: &str| (503, b"{}".to_vec()));
        let (base, server) = fake_server(handler).await;
        let error = run(json!({"place": "Paris"}), &fake_endpoints(&base)).await.unwrap_err();
        assert_eq!(error.0, "weather: the weather service returned HTTP 503");
        server.abort();

        let handler = Arc::new(|_path: &str| (200, b"not json".to_vec()));
        let (base, server) = fake_server(handler).await;
        let error = run(json!({"place": "Paris"}), &fake_endpoints(&base)).await.unwrap_err();
        assert_eq!(error.0, "weather: the weather service sent an invalid response");
        server.abort();

        let handler = Arc::new(|_path: &str| (200, vec![b' '; MAX_RESPONSE_BYTES + 10]));
        let (base, server) = fake_server(handler).await;
        let error = run(json!({"place": "Paris"}), &fake_endpoints(&base)).await.unwrap_err();
        assert_eq!(error.0, "weather: the weather response is too large");
        server.abort();

        let handler = Arc::new(|_path: &str| (200, json!({"results": [{
            "name": "Paris", "country": "France", "latitude": 48.85, "longitude": 2.35
        }]})
        .to_string()
        .into_bytes()));
        let (base, server) = fake_server(handler).await;
        let error = run(json!({"place": "Paris"}), &fake_endpoints(&base)).await.unwrap_err();
        assert_eq!(error.0, "weather: the weather service sent an invalid response");
        server.abort();

    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_service_times_out_with_a_plain_error() {
        let handler = Arc::new(|_path: &str| {
            std::thread::sleep(Duration::from_millis(500));
            (200, b"{}".to_vec())
        });
        let (base, server) = fake_server(handler).await;
        let mut slow = fake_endpoints(&base);
        slow.options.timeout = Duration::from_millis(80);
        let error = run(json!({"place": "Paris"}), &slow).await.unwrap_err();
        assert!(error.0.starts_with("weather: the weather service is unavailable"), "{}", error.0);
        assert!(error.0.contains("timed out"), "{}", error.0);
        server.abort();
    }

    #[tokio::test]
    #[ignore]
    async fn live_weather_bengaluru() {
        let output = run(json!({"place": "Bengaluru"}), &Endpoints::default()).await.expect("live weather");
        println!("{output}");
    }
}
