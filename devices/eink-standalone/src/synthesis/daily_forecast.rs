use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Datelike, FixedOffset};

use crate::model::{DailyForecastPoint, NormalizedForecastSlot, WeatherCondition};
use crate::time_utils::round_1;

pub fn to_local_date_key_ms(epoch_ms: i64, offset_minutes: i32) -> Option<String> {
    let dt = DateTime::from_timestamp_millis(epoch_ms)?;
    let offset = FixedOffset::east_opt(offset_minutes * 60)
        .unwrap_or_else(|| FixedOffset::east_opt(8 * 3600).expect("valid +08:00"));
    let local = dt.with_timezone(&offset);
    Some(format!(
        "{:04}-{:02}-{:02}",
        local.year(),
        local.month(),
        local.day()
    ))
}

pub fn to_local_date_key_rfc3339(iso: &str, offset_minutes: i32) -> Option<String> {
    let dt = DateTime::parse_from_rfc3339(iso.trim()).ok()?;
    to_local_date_key_ms(dt.timestamp_millis(), offset_minutes)
}

/// Aggregate normalized slots (CWA 3h / CWA 12h / Open-Meteo 24h) into local-date DailyForecastPoint[].
/// Direct 1:1 port of `aggregateSlotsToDailyForecast` in TS `@weather/core`.
pub fn aggregate_slots_to_daily_forecast(
    slots: &[NormalizedForecastSlot],
    start_date: Option<&str>,
    max_days: usize,
    offset_minutes: i32,
) -> Vec<DailyForecastPoint> {
    if slots.is_empty() || max_days == 0 {
        return Vec::new();
    }

    let mut by_date: BTreeMap<String, Vec<&NormalizedForecastSlot>> = BTreeMap::new();
    for slot in slots {
        let Some(date_key) = to_local_date_key_rfc3339(&slot.start_time, offset_minutes) else {
            continue;
        };
        if let Some(min_date) = start_date {
            if date_key.as_str() < min_date {
                continue;
            }
        }
        by_date.entry(date_key).or_default().push(slot);
    }

    let mut points = Vec::new();
    for (date, day_slots) in by_date.into_iter().take(max_days) {
        let mut temp_min = f64::INFINITY;
        let mut temp_max = f64::NEG_INFINITY;
        let mut best_condition = WeatherCondition::Unknown;
        let mut best_severity = -2;
        let mut best_pop_for_cond = -1.0_f64;
        let mut weather_text: Option<String> = None;

        let mut available_pops: Vec<f64> = Vec::new();
        let mut fallback_pops: Vec<f64> = Vec::new();
        let mut seen_sources = HashSet::new();
        let mut sources = Vec::new();

        for slot in day_slots {
            if slot.temperature.min_c < temp_min {
                temp_min = slot.temperature.min_c;
            }
            if slot.temperature.max_c > temp_max {
                temp_max = slot.temperature.max_c;
            }

            if slot.precipitation.probability_available == Some(false) {
                fallback_pops.push(slot.precipitation.probability);
            } else {
                available_pops.push(slot.precipitation.probability);
            }

            let severity = slot.weather_code.severity();
            if severity > best_severity
                || (severity == best_severity && slot.precipitation.probability > best_pop_for_cond)
            {
                best_severity = severity;
                best_pop_for_cond = slot.precipitation.probability;
                best_condition = slot.weather_code;
                let trimmed = slot.weather_text.trim();
                weather_text = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                };
            }

            if seen_sources.insert(slot.provider.clone()) {
                sources.push(slot.provider.clone());
            }
        }

        if !temp_min.is_finite() || !temp_max.is_finite() {
            continue;
        }

        let pop_pool = if !available_pops.is_empty() {
            &available_pops
        } else {
            &fallback_pops
        };
        let precipitation_probability = if pop_pool.is_empty() {
            None
        } else {
            let max_pop = pop_pool
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max)
                .round()
                .clamp(0.0, 100.0) as i32;
            Some(max_pop)
        };

        points.push(DailyForecastPoint {
            date,
            temp_min_c: round_1(temp_min),
            temp_max_c: round_1(temp_max),
            condition: best_condition,
            weather_text,
            precipitation_probability,
            sources: if sources.is_empty() {
                None
            } else {
                Some(sources)
            },
        });
    }

    points
}
