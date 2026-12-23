use std::collections::HashMap;

use serde::Deserialize;

use crate::config::{CwaConfig, StandaloneLocationConfig, redact_secret};
use crate::http::JsonFetcher;
use crate::model::{
    ForecastExtras, LocationRef, NormalizedForecastSlot, PrecipitationInfo, TemperatureRange,
    WeatherCondition,
};
use crate::time_utils::{normalize_cwa_timestamp, normalize_taiwan_name, parse_rfc3339_ms, round_1};

pub const CWA_PROVIDER_ID: &str = "cwa";
const NEAREST_POINT_MAX_DIFF_MS: i64 = 3 * 3600 * 1000;

pub fn map_cwa_weather_code(code_raw: Option<&str>, weather_text: Option<&str>) -> WeatherCondition {
    let Some(raw) = code_raw else {
        return WeatherCondition::Unknown;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2 || !trimmed.chars().all(|c| c.is_ascii_digit()) {
        return WeatherCondition::Unknown;
    }
    let Ok(code) = trimmed.parse::<i32>() else {
        return WeatherCondition::Unknown;
    };
    match code {
        1 => WeatherCondition::Clear,
        2..=4 => WeatherCondition::PartlyCloudy,
        5..=7 => WeatherCondition::Cloudy,
        15..=18 | 22 | 33..=37 | 40 | 41 => WeatherCondition::Thunderstorm,
        8..=14 | 19..=21 | 23 | 29..=32 | 38 | 39 => {
            if let Some(txt) = weather_text {
                if txt.contains("豪雨") || txt.contains("大雨") || txt.contains("暴雨") {
                    return WeatherCondition::HeavyRain;
                }
            }
            WeatherCondition::Rain
        }
        24..=28 => WeatherCondition::Fog,
        _ => WeatherCondition::Unknown,
    }
}

fn parse_optional_number(raw: Option<&str>) -> Option<f64> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed == "-" {
        return None;
    }
    let num: f64 = trimmed.parse().ok()?;
    num.is_finite().then_some(num)
}

fn parse_strict_number(raw: Option<&str>, field_name: &str) -> Result<f64, String> {
    parse_optional_number(raw).ok_or_else(|| {
        format!(
            "Invalid numeric value for CWA {field_name}: \"{}\"",
            raw.unwrap_or("")
        )
    })
}

// ---------- CWA F-C0032-001 (36-hour county forecast) ----------

#[derive(Debug, Deserialize)]
struct Cwa36hResponse {
    records: Cwa36hRecords,
}

#[derive(Debug, Deserialize)]
struct Cwa36hRecords {
    location: Vec<Cwa36hLocation>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cwa36hLocation {
    location_name: String,
    weather_element: Vec<Cwa36hElement>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cwa36hElement {
    element_name: String,
    time: Vec<Cwa36hTimeSlot>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cwa36hTimeSlot {
    start_time: String,
    end_time: String,
    parameter: Cwa36hParameter,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cwa36hParameter {
    parameter_name: String,
    #[serde(default)]
    parameter_value: Option<String>,
}

pub fn parse_cwa_36h_forecast(
    raw_payload: &serde_json::Value,
    location: &LocationRef,
    fetched_at: &str,
) -> Result<Vec<NormalizedForecastSlot>, String> {
    let parsed: Cwa36hResponse = serde_json::from_value(raw_payload.clone())
        .map_err(|err| format!("CWA F-C0032-001 schema validation failed: {err}"))?;

    let canonical_county = normalize_taiwan_name(&location.county);
    let matched = parsed
        .records
        .location
        .iter()
        .find(|item| normalize_taiwan_name(&item.location_name) == canonical_county)
        .ok_or_else(|| {
            format!("CWA response does not contain forecast data for county \"{canonical_county}\"")
        })?;

    let mut elements: HashMap<&str, &Cwa36hElement> = HashMap::new();
    for el in &matched.weather_element {
        elements.insert(el.element_name.as_str(), el);
    }

    let wx = elements
        .get("Wx")
        .ok_or_else(|| "CWA F-C0032-001 missing Wx".to_string())?;
    let pop = elements
        .get("PoP")
        .ok_or_else(|| "CWA F-C0032-001 missing PoP".to_string())?;
    let min_t = elements
        .get("MinT")
        .ok_or_else(|| "CWA F-C0032-001 missing MinT".to_string())?;
    let max_t = elements
        .get("MaxT")
        .ok_or_else(|| "CWA F-C0032-001 missing MaxT".to_string())?;

    fn index_by_range(el: &Cwa36hElement) -> HashMap<String, &Cwa36hTimeSlot> {
        el.time
            .iter()
            .map(|slot| {
                (
                    format!("{}|{}", slot.start_time.trim(), slot.end_time.trim()),
                    slot,
                )
            })
            .collect()
    }

    let pop_map = index_by_range(pop);
    let min_t_map = index_by_range(min_t);
    let max_t_map = index_by_range(max_t);

    let mut slots = Vec::new();
    for wx_slot in &wx.time {
        let key = format!("{}|{}", wx_slot.start_time.trim(), wx_slot.end_time.trim());
        let pop_slot = pop_map
            .get(&key)
            .ok_or_else(|| format!("CWA F-C0032-001 mismatched PoP slot for \"{key}\""))?;
        let min_slot = min_t_map
            .get(&key)
            .ok_or_else(|| format!("CWA F-C0032-001 mismatched MinT slot for \"{key}\""))?;
        let max_slot = max_t_map
            .get(&key)
            .ok_or_else(|| format!("CWA F-C0032-001 mismatched MaxT slot for \"{key}\""))?;

        let start_time = normalize_cwa_timestamp(&wx_slot.start_time)?;
        let end_time = normalize_cwa_timestamp(&wx_slot.end_time)?;
        if parse_rfc3339_ms(&start_time)? >= parse_rfc3339_ms(&end_time)? {
            return Err(format!(
                "CWA slot startTime \"{start_time}\" must be earlier than endTime \"{end_time}\""
            ));
        }

        let min_c = parse_strict_number(Some(&min_slot.parameter.parameter_name), "MinT")?;
        let max_c = parse_strict_number(Some(&max_slot.parameter.parameter_name), "MaxT")?;
        let probability = parse_strict_number(Some(&pop_slot.parameter.parameter_name), "PoP")?;
        if !(0.0..=100.0).contains(&probability) {
            return Err(format!("CWA PoP value ({probability}) out of range 0..=100"));
        }

        let weather_text = wx_slot.parameter.parameter_name.trim().to_string();
        let weather_code = map_cwa_weather_code(
            wx_slot.parameter.parameter_value.as_deref(),
            Some(&weather_text),
        );

        slots.push(NormalizedForecastSlot {
            provider: CWA_PROVIDER_ID.to_string(),
            location_id: location.id.clone(),
            start_time,
            end_time,
            temperature: TemperatureRange {
                min_c,
                max_c,
                apparent_c: None,
            },
            precipitation: PrecipitationInfo {
                probability,
                amount_mm: None,
                probability_available: None,
            },
            weather_code,
            weather_text,
            extras: None,
            fetched_at: fetched_at.to_string(),
        });
    }

    slots.sort_by_key(|s| parse_rfc3339_ms(&s.start_time).unwrap_or(0));
    Ok(slots)
}

// ---------- CWA F-D0047 (3-day 3-hour township forecast) ----------

#[derive(Debug, Deserialize)]
struct CwaTownshipResponse {
    records: CwaTownshipRecords,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CwaTownshipRecords {
    locations: Vec<CwaTownshipGroup>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CwaTownshipGroup {
    locations_name: String,
    location: Vec<CwaTownshipLocation>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CwaTownshipLocation {
    location_name: String,
    weather_element: Vec<CwaTownshipWeatherElement>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CwaTownshipWeatherElement {
    element_name: String,
    time: Vec<CwaTownshipTimeSlot>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CwaTownshipTimeSlot {
    #[serde(default)]
    data_time: Option<String>,
    #[serde(default)]
    start_time: Option<String>,
    #[serde(default)]
    end_time: Option<String>,
    #[serde(default)]
    element_value: Vec<HashMap<String, serde_json::Value>>,
}

struct IndexedPoint {
    time_ms: i64,
    value: f64,
}

fn value_as_str(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn extract_slot_field(slot: &CwaTownshipTimeSlot, key: &str) -> Option<String> {
    slot.element_value
        .first()
        .and_then(|obj| obj.get(key))
        .and_then(value_as_str)
}

fn index_point_series(
    element: Option<&CwaTownshipWeatherElement>,
    value_key: &str,
) -> Result<Vec<IndexedPoint>, String> {
    let Some(el) = element else {
        return Ok(Vec::new());
    };
    let mut points = Vec::new();
    for slot in &el.time {
        let Some(raw_time) = slot.data_time.as_deref().or(slot.start_time.as_deref()) else {
            continue;
        };
        let iso = normalize_cwa_timestamp(raw_time)?;
        let time_ms = parse_rfc3339_ms(&iso)?;
        let raw_val = extract_slot_field(slot, value_key);
        if let Some(value) = parse_optional_number(raw_val.as_deref()) {
            points.push(IndexedPoint { time_ms, value });
        }
    }
    points.sort_by_key(|p| p.time_ms);
    Ok(points)
}

fn collect_values_in_window(points: &[IndexedPoint], start_ms: i64, end_ms: i64) -> Vec<f64> {
    let inside: Vec<f64> = points
        .iter()
        .filter(|pt| pt.time_ms >= start_ms && pt.time_ms < end_ms)
        .map(|pt| pt.value)
        .collect();
    if !inside.is_empty() {
        return inside;
    }

    let mut best: Option<&IndexedPoint> = None;
    let mut best_diff = i64::MAX;
    for pt in points {
        let diff = (pt.time_ms - start_ms).abs();
        if diff < best_diff {
            best_diff = diff;
            best = Some(pt);
        }
    }
    if let Some(pt) = best {
        if best_diff <= NEAREST_POINT_MAX_DIFF_MS {
            return vec![pt.value];
        }
    }
    Vec::new()
}

pub fn parse_cwa_township_3day_forecast(
    raw_payload: &serde_json::Value,
    location: &LocationRef,
    fetched_at: &str,
) -> Result<Vec<NormalizedForecastSlot>, String> {
    let parsed: CwaTownshipResponse = serde_json::from_value(raw_payload.clone())
        .map_err(|err| format!("CWA F-D0047 (3-day) schema validation failed: {err}"))?;

    let canonical_county = normalize_taiwan_name(&location.county);
    let canonical_township = normalize_taiwan_name(location.township.as_deref().unwrap_or(""));
    if canonical_township.is_empty() {
        return Err(format!(
            "Location \"{}\" is missing township name for CWA F-D0047",
            location.id
        ));
    }

    let matching_groups: Vec<&CwaTownshipGroup> = parsed
        .records
        .locations
        .iter()
        .filter(|g| normalize_taiwan_name(&g.locations_name) == canonical_county)
        .collect();
    let candidate_groups: Vec<&CwaTownshipGroup> = if matching_groups.is_empty() {
        parsed.records.locations.iter().collect()
    } else {
        matching_groups
    };

    let matched = candidate_groups
        .into_iter()
        .flat_map(|g| g.location.iter())
        .find(|item| normalize_taiwan_name(&item.location_name) == canonical_township)
        .ok_or_else(|| {
            format!("CWA F-D0047 response does not contain \"{canonical_county}{canonical_township}\"")
        })?;

    let mut elements: HashMap<&str, &CwaTownshipWeatherElement> = HashMap::new();
    for el in &matched.weather_element {
        elements.insert(el.element_name.trim(), el);
    }

    let wx_el = elements
        .get("天氣現象")
        .copied()
        .ok_or_else(|| "CWA F-D0047 missing 天氣現象".to_string())?;
    let pop_el = elements
        .get("3小時降雨機率")
        .copied()
        .ok_or_else(|| "CWA F-D0047 missing 3小時降雨機率".to_string())?;
    let temp_el = elements
        .get("溫度")
        .copied()
        .ok_or_else(|| "CWA F-D0047 missing 溫度".to_string())?;

    let mut pop_by_range: HashMap<String, &CwaTownshipTimeSlot> = HashMap::new();
    for slot in &pop_el.time {
        if let (Some(s), Some(e)) = (slot.start_time.as_deref(), slot.end_time.as_deref()) {
            let start_iso = normalize_cwa_timestamp(s)?;
            let end_iso = normalize_cwa_timestamp(e)?;
            pop_by_range.insert(format!("{start_iso}|{end_iso}"), slot);
        }
    }

    let temp_points = index_point_series(Some(temp_el), "Temperature")?;
    let apparent_points =
        index_point_series(elements.get("體感溫度").copied(), "ApparentTemperature")?;
    let humidity_points =
        index_point_series(elements.get("相對濕度").copied(), "RelativeHumidity")?;
    let wind_points = index_point_series(elements.get("風速").copied(), "WindSpeed")?;

    let mut slots = Vec::new();
    for wx_slot in &wx_el.time {
        let (Some(raw_start), Some(raw_end)) =
            (wx_slot.start_time.as_deref(), wx_slot.end_time.as_deref())
        else {
            continue;
        };
        let start_time = normalize_cwa_timestamp(raw_start)?;
        let end_time = normalize_cwa_timestamp(raw_end)?;
        let start_ms = parse_rfc3339_ms(&start_time)?;
        let end_ms = parse_rfc3339_ms(&end_time)?;
        if start_ms >= end_ms {
            return Err(format!(
                "CWA F-D0047 slot startTime \"{start_time}\" must be earlier than endTime \"{end_time}\""
            ));
        }

        let range_key = format!("{start_time}|{end_time}");
        let pop_slot = pop_by_range
            .get(&range_key)
            .ok_or_else(|| format!("CWA F-D0047 missing 3小時降雨機率 for \"{range_key}\""))?;
        let pop_raw = extract_slot_field(pop_slot, "ProbabilityOfPrecipitation");
        let probability = parse_strict_number(pop_raw.as_deref(), "ProbabilityOfPrecipitation")?;
        if !(0.0..=100.0).contains(&probability) {
            return Err(format!("CWA F-D0047 PoP ({probability}) out of range 0..=100"));
        }

        let temps = collect_values_in_window(&temp_points, start_ms, end_ms);
        if temps.is_empty() {
            return Err(format!(
                "CWA F-D0047 has no temperature data for \"{range_key}\""
            ));
        }
        let min_c = temps.iter().copied().fold(f64::INFINITY, f64::min);
        let max_c = temps.iter().copied().fold(f64::NEG_INFINITY, f64::max);

        let apparent_vals = collect_values_in_window(&apparent_points, start_ms, end_ms);
        let apparent_c = if apparent_vals.is_empty() {
            None
        } else {
            Some(round_1(
                apparent_vals.iter().sum::<f64>() / (apparent_vals.len() as f64),
            ))
        };

        let humidity_vals = collect_values_in_window(&humidity_points, start_ms, end_ms);
        let humidity = if humidity_vals.is_empty() {
            None
        } else {
            let avg = humidity_vals.iter().sum::<f64>() / (humidity_vals.len() as f64);
            Some(avg.round().clamp(0.0, 100.0) as u8)
        };

        let wind_vals = collect_values_in_window(&wind_points, start_ms, end_ms);
        let wind_speed_ms = if wind_vals.is_empty() {
            None
        } else {
            let avg = wind_vals.iter().sum::<f64>() / (wind_vals.len() as f64);
            Some(round_1(avg).max(0.0))
        };

        let weather_text = extract_slot_field(wx_slot, "Weather")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("CWA F-D0047 missing Weather text for \"{range_key}\""))?;
        let weather_code_str = extract_slot_field(wx_slot, "WeatherCode");
        let weather_code = map_cwa_weather_code(weather_code_str.as_deref(), Some(&weather_text));

        let extras = if humidity.is_some() || wind_speed_ms.is_some() {
            Some(ForecastExtras {
                humidity,
                wind_speed_ms,
                uv_index: None,
            })
        } else {
            None
        };

        slots.push(NormalizedForecastSlot {
            provider: CWA_PROVIDER_ID.to_string(),
            location_id: location.id.clone(),
            start_time,
            end_time,
            temperature: TemperatureRange {
                min_c,
                max_c,
                apparent_c,
            },
            precipitation: PrecipitationInfo {
                probability,
                amount_mm: None,
                probability_available: None,
            },
            weather_code,
            weather_text,
            extras,
            fetched_at: fetched_at.to_string(),
        });
    }

    slots.sort_by_key(|s| parse_rfc3339_ms(&s.start_time).unwrap_or(0));
    Ok(slots)
}

/// Per-cycle in-memory cache for raw CWA JSON datasets (`F-D0047-*` & `F-C0032-001`).
/// Avoids downloading the same county dataset multiple times when a single cycle
/// covers multiple townships in the same county (ADR-013 §4.2).
#[derive(Debug, Default)]
pub struct CwaDatasetCache {
    entries: HashMap<String, serde_json::Value>,
}

impl CwaDatasetCache {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&serde_json::Value> {
        self.entries.get(key)
    }

    pub fn insert(&mut self, key: String, value: serde_json::Value) {
        self.entries.insert(key, value);
    }
}

/// Determine the CWA dataset ID that will be queried for a Taiwan location.
pub fn resolve_cwa_dataset_id<'a>(
    location_cfg: &'a StandaloneLocationConfig,
    cwa_cfg: &'a CwaConfig,
) -> (&'a str, bool) {
    let has_township = location_cfg
        .township
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let dataset_3d = location_cfg
        .cwa_dataset_3_day
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let (true, Some(ds)) = (has_township, dataset_3d) {
        (ds, true)
    } else {
        let fallback = if cwa_cfg.fallback_dataset_36h.trim().is_empty() {
            "F-C0032-001"
        } else {
            cwa_cfg.fallback_dataset_36h.trim()
        };
        (fallback, false)
    }
}

pub fn fetch_cwa_forecast(
    http: &dyn JsonFetcher,
    location_cfg: &StandaloneLocationConfig,
    cwa_cfg: &CwaConfig,
    api_key: &str,
    fetched_at: &str,
) -> Result<Vec<NormalizedForecastSlot>, String> {
    let mut cache = CwaDatasetCache::new();
    fetch_cwa_forecast_cached(http, location_cfg, cwa_cfg, api_key, fetched_at, &mut cache, false)
}

/// Fetch CWA forecast for a Taiwan location using an optional per-cycle dataset cache.
/// When `shared_dataset` is true (multiple locations in this cycle share the same CWA dataset),
/// queries the full county/nation dataset without `LocationName` filtering once and caches it
/// under `dataset_id` so subsequent locations parse directly from memory with zero extra HTTP calls.
pub fn fetch_cwa_forecast_cached(
    http: &dyn JsonFetcher,
    location_cfg: &StandaloneLocationConfig,
    cwa_cfg: &CwaConfig,
    api_key: &str,
    fetched_at: &str,
    cache: &mut CwaDatasetCache,
    shared_dataset: bool,
) -> Result<Vec<NormalizedForecastSlot>, String> {
    let base = cwa_cfg.base_url.trim_end_matches('/');
    let location_ref = location_cfg.to_location_ref();
    let (dataset_id, is_township_3day) = resolve_cwa_dataset_id(location_cfg, cwa_cfg);

    if is_township_3day {
        let township = location_cfg
            .township
            .as_deref()
            .map(str::trim)
            .unwrap_or("");
        let canonical_township = normalize_taiwan_name(township);
        let cache_key = if shared_dataset {
            dataset_id.to_string()
        } else {
            format!("{dataset_id}:{canonical_township}")
        };

        if let Some(cached_json) = cache.get(&cache_key).or_else(|| cache.get(dataset_id)) {
            return parse_cwa_township_3day_forecast(cached_json, &location_ref, fetched_at);
        }

        let url = if shared_dataset {
            format!("{base}/{}?format=JSON", urlencoding::encode(dataset_id))
        } else {
            format!(
                "{base}/{}?format=JSON&LocationName={}",
                urlencoding::encode(dataset_id),
                urlencoding::encode(&canonical_township)
            )
        };
        let raw_json = http
            .get_json(&url, &[("Authorization", api_key)])
            .map_err(|err| redact_secret(&err, api_key))?;
        let parsed = parse_cwa_township_3day_forecast(&raw_json, &location_ref, fetched_at)?;
        cache.insert(cache_key, raw_json);
        return Ok(parsed);
    }

    let canonical_county = normalize_taiwan_name(&location_cfg.county);
    let cache_key = if shared_dataset {
        dataset_id.to_string()
    } else {
        format!("{dataset_id}:{canonical_county}")
    };

    if let Some(cached_json) = cache.get(&cache_key).or_else(|| cache.get(dataset_id)) {
        return parse_cwa_36h_forecast(cached_json, &location_ref, fetched_at);
    }

    let url = if shared_dataset {
        format!("{base}/{}?format=JSON", urlencoding::encode(dataset_id))
    } else {
        format!(
            "{base}/{}?format=JSON&locationName={}",
            urlencoding::encode(dataset_id),
            urlencoding::encode(&canonical_county)
        )
    };
    let raw_json = http
        .get_json(&url, &[("Authorization", api_key)])
        .map_err(|err| redact_secret(&err, api_key))?;
    let parsed = parse_cwa_36h_forecast(&raw_json, &location_ref, fetched_at)?;
    cache.insert(cache_key, raw_json);
    Ok(parsed)
}

fn infer_fallback_rain_probability_1week(condition: WeatherCondition) -> f64 {
    match condition {
        WeatherCondition::HeavyRain => 80.0,
        WeatherCondition::Thunderstorm => 70.0,
        WeatherCondition::Rain => 40.0,
        _ => 0.0,
    }
}

fn index_range_slots<'a>(
    element: Option<&'a CwaTownshipWeatherElement>,
) -> Result<HashMap<String, &'a CwaTownshipTimeSlot>, String> {
    let mut map = HashMap::new();
    let Some(el) = element else {
        return Ok(map);
    };
    for slot in &el.time {
        if let (Some(s), Some(e)) = (slot.start_time.as_deref(), slot.end_time.as_deref()) {
            let start_iso = normalize_cwa_timestamp(s)?;
            let end_iso = normalize_cwa_timestamp(e)?;
            map.insert(format!("{start_iso}|{end_iso}"), slot);
        }
    }
    Ok(map)
}

/// Parse CWA F-D0047 1-week (12-hour interval) township forecast JSON into NormalizedForecastSlot[].
/// Direct 1:1 port of `parseCwaTownship1WeekForecastWithHelpers` in TS `@weather/core`.
pub fn parse_cwa_township_1week_forecast(
    raw_payload: &serde_json::Value,
    location: &LocationRef,
    fetched_at: &str,
) -> Result<Vec<NormalizedForecastSlot>, String> {
    let parsed: CwaTownshipResponse = serde_json::from_value(raw_payload.clone())
        .map_err(|err| format!("CWA F-D0047 (1-week) schema validation failed: {err}"))?;

    let canonical_county = normalize_taiwan_name(&location.county);
    let canonical_township = normalize_taiwan_name(location.township.as_deref().unwrap_or(""));
    if canonical_township.is_empty() {
        return Err(format!(
            "Location \"{}\" is missing township name for CWA F-D0047 (1-week)",
            location.id
        ));
    }

    let matching_groups: Vec<&CwaTownshipGroup> = parsed
        .records
        .locations
        .iter()
        .filter(|g| normalize_taiwan_name(&g.locations_name) == canonical_county)
        .collect();
    let candidate_groups: Vec<&CwaTownshipGroup> = if matching_groups.is_empty() {
        parsed.records.locations.iter().collect()
    } else {
        matching_groups
    };

    let matched = candidate_groups
        .into_iter()
        .flat_map(|g| g.location.iter())
        .find(|item| normalize_taiwan_name(&item.location_name) == canonical_township)
        .ok_or_else(|| {
            format!("CWA F-D0047 (1-week) response does not contain \"{canonical_county}{canonical_township}\"")
        })?;

    let mut elements: HashMap<&str, &CwaTownshipWeatherElement> = HashMap::new();
    for el in &matched.weather_element {
        elements.insert(el.element_name.trim(), el);
    }

    let wx_el = elements
        .get("天氣現象")
        .copied()
        .ok_or_else(|| "CWA F-D0047 (1-week) missing 天氣現象".to_string())?;
    let min_t_el = elements
        .get("最低溫度")
        .copied()
        .ok_or_else(|| "CWA F-D0047 (1-week) missing 最低溫度".to_string())?;
    let max_t_el = elements
        .get("最高溫度")
        .copied()
        .ok_or_else(|| "CWA F-D0047 (1-week) missing 最高溫度".to_string())?;

    let min_t_by_range = index_range_slots(Some(min_t_el))?;
    let max_t_by_range = index_range_slots(Some(max_t_el))?;
    let pop_by_range = index_range_slots(elements.get("12小時降雨機率").copied())?;
    let max_app_by_range = index_range_slots(elements.get("最高體感溫度").copied())?;
    let min_app_by_range = index_range_slots(elements.get("最低體感溫度").copied())?;
    let humidity_by_range = index_range_slots(elements.get("平均相對濕度").copied())?;
    let wind_by_range = index_range_slots(elements.get("風速").copied())?;
    let uv_by_range = index_range_slots(elements.get("紫外線指數").copied())?;

    let mut slots = Vec::new();
    for wx_slot in &wx_el.time {
        let (Some(raw_start), Some(raw_end)) =
            (wx_slot.start_time.as_deref(), wx_slot.end_time.as_deref())
        else {
            continue;
        };
        let start_time = normalize_cwa_timestamp(raw_start)?;
        let end_time = normalize_cwa_timestamp(raw_end)?;
        if parse_rfc3339_ms(&start_time)? >= parse_rfc3339_ms(&end_time)? {
            return Err(format!(
                "CWA F-D0047 (1-week) slot startTime \"{start_time}\" must be earlier than endTime \"{end_time}\""
            ));
        }

        let range_key = format!("{start_time}|{end_time}");
        let min_slot = min_t_by_range
            .get(&range_key)
            .ok_or_else(|| format!("CWA F-D0047 (1-week) missing 最低溫度 for \"{range_key}\""))?;
        let max_slot = max_t_by_range
            .get(&range_key)
            .ok_or_else(|| format!("CWA F-D0047 (1-week) missing 最高溫度 for \"{range_key}\""))?;

        let min_c = parse_strict_number(
            extract_slot_field(min_slot, "MinTemperature").as_deref(),
            "MinTemperature",
        )?;
        let max_c = parse_strict_number(
            extract_slot_field(max_slot, "MaxTemperature").as_deref(),
            "MaxTemperature",
        )?;
        if min_c > max_c {
            return Err(format!(
                "CWA F-D0047 (1-week) MinTemperature ({min_c}) exceeds MaxTemperature ({max_c})"
            ));
        }

        let weather_text = extract_slot_field(wx_slot, "Weather")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("CWA F-D0047 (1-week) missing Weather text for \"{range_key}\""))?;
        let weather_code_str = extract_slot_field(wx_slot, "WeatherCode");
        let weather_code = map_cwa_weather_code(weather_code_str.as_deref(), Some(&weather_text));

        let raw_pop = pop_by_range
            .get(&range_key)
            .and_then(|slot| extract_slot_field(slot, "ProbabilityOfPrecipitation"));
        let trimmed_pop = raw_pop.as_deref().map(str::trim).unwrap_or("");
        let probability = if trimmed_pop.is_empty() || trimmed_pop == "-" {
            infer_fallback_rain_probability_1week(weather_code)
        } else {
            let p = parse_strict_number(Some(trimmed_pop), "ProbabilityOfPrecipitation")?;
            if !(0.0..=100.0).contains(&p) {
                return Err(format!("CWA F-D0047 (1-week) PoP ({p}) out of range 0..=100"));
            }
            p
        };

        let min_app = min_app_by_range
            .get(&range_key)
            .and_then(|s| extract_slot_field(s, "MinApparentTemperature"))
            .and_then(|v| parse_optional_number(Some(&v)));
        let max_app = max_app_by_range
            .get(&range_key)
            .and_then(|s| extract_slot_field(s, "MaxApparentTemperature"))
            .and_then(|v| parse_optional_number(Some(&v)));
        let apparent_c = match (min_app, max_app) {
            (Some(lo), Some(hi)) => Some(round_1((lo + hi) / 2.0)),
            (_, Some(hi)) => Some(hi),
            (Some(lo), None) => Some(lo),
            (None, None) => None,
        };

        let humidity = humidity_by_range
            .get(&range_key)
            .and_then(|s| extract_slot_field(s, "RelativeHumidity"))
            .and_then(|v| parse_optional_number(Some(&v)))
            .map(|h| h.round().clamp(0.0, 100.0) as u8);
        let wind_speed_ms = wind_by_range
            .get(&range_key)
            .and_then(|s| extract_slot_field(s, "WindSpeed"))
            .and_then(|v| parse_optional_number(Some(&v)))
            .map(|w| round_1(w).max(0.0));
        let uv_index = uv_by_range
            .get(&range_key)
            .and_then(|s| extract_slot_field(s, "UVIndex"))
            .and_then(|v| parse_optional_number(Some(&v)))
            .map(|u| round_1(u).max(0.0));

        let extras = if humidity.is_some() || wind_speed_ms.is_some() || uv_index.is_some() {
            Some(ForecastExtras {
                humidity,
                wind_speed_ms,
                uv_index,
            })
        } else {
            None
        };

        slots.push(NormalizedForecastSlot {
            provider: CWA_PROVIDER_ID.to_string(),
            location_id: location.id.clone(),
            start_time,
            end_time,
            temperature: TemperatureRange {
                min_c,
                max_c,
                apparent_c,
            },
            precipitation: PrecipitationInfo {
                probability,
                amount_mm: None,
                probability_available: None,
            },
            weather_code,
            weather_text,
            extras,
            fetched_at: fetched_at.to_string(),
        });
    }

    slots.sort_by_key(|s| parse_rfc3339_ms(&s.start_time).unwrap_or(0));
    Ok(slots)
}

/// Stitch 3-day 3-hour township slots with 1-week 12-hour township slots without gaps or overlaps.
pub fn merge_township_3day_and_1week_slots(
    three_day: &[NormalizedForecastSlot],
    one_week: &[NormalizedForecastSlot],
) -> Vec<NormalizedForecastSlot> {
    if three_day.is_empty() {
        let mut out = one_week.to_vec();
        out.sort_by_key(|s| parse_rfc3339_ms(&s.start_time).unwrap_or(0));
        return out;
    }
    if one_week.is_empty() {
        let mut out = three_day.to_vec();
        out.sort_by_key(|s| parse_rfc3339_ms(&s.start_time).unwrap_or(0));
        return out;
    }

    let mut last_slot = &three_day[0];
    let mut max_end_ms = parse_rfc3339_ms(&last_slot.end_time).unwrap_or(i64::MIN);
    for slot in three_day.iter().skip(1) {
        let end_ms = parse_rfc3339_ms(&slot.end_time).unwrap_or(i64::MIN);
        if end_ms > max_end_ms {
            max_end_ms = end_ms;
            last_slot = slot;
        }
    }

    let mut out = three_day.to_vec();
    for slot in one_week {
        let start_ms = parse_rfc3339_ms(&slot.start_time).unwrap_or(0);
        let end_ms = parse_rfc3339_ms(&slot.end_time).unwrap_or(0);
        if end_ms <= max_end_ms {
            continue;
        }
        if start_ms < max_end_ms {
            let mut trimmed = slot.clone();
            trimmed.start_time = last_slot.end_time.clone();
            out.push(trimmed);
        } else {
            out.push(slot.clone());
        }
    }

    out.sort_by_key(|s| parse_rfc3339_ms(&s.start_time).unwrap_or(0));
    out
}

/// Fetch CWA 1-week (12-hour) township forecast for a Taiwan township location.
pub fn fetch_cwa_township_1week_forecast(
    http: &dyn JsonFetcher,
    location_cfg: &StandaloneLocationConfig,
    cwa_cfg: &CwaConfig,
    api_key: &str,
    fetched_at: &str,
) -> Result<Vec<NormalizedForecastSlot>, String> {
    let township = location_cfg
        .township
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "CWA 1-week forecast requires a Taiwan township (got \"{}\")",
                location_cfg.name
            )
        })?;
    let dataset_1w = location_cfg.effective_cwa_dataset_1_week().ok_or_else(|| {
        format!(
            "No CWA 1-week dataset configured or derivable for \"{}\"",
            location_cfg.name
        )
    })?;

    let canonical_township = normalize_taiwan_name(township);
    let base = cwa_cfg.base_url.trim_end_matches('/');
    let url = format!(
        "{base}/{}?format=JSON&LocationName={}",
        urlencoding::encode(&dataset_1w),
        urlencoding::encode(&canonical_township)
    );
    let raw_json = http
        .get_json(&url, &[("Authorization", api_key)])
        .map_err(|err| redact_secret(&err, api_key))?;
    let location_ref = location_cfg.to_location_ref();
    parse_cwa_township_1week_forecast(&raw_json, &location_ref, fetched_at)
}
