pub mod cwa;
pub mod open_meteo;

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};

use crate::config::{StandaloneConfig, StandaloneLocationConfig};
use crate::http::JsonFetcher;
use crate::model::{DailyForecastPoint, ProviderFetchOutcome, SummaryFocusDay};
use crate::synthesis::daily_forecast::{
    aggregate_slots_to_daily_forecast, to_local_date_key_ms, to_local_date_key_rfc3339,
};
use crate::time_utils::format_taipei_iso;

use self::cwa::{CwaDatasetCache, resolve_cwa_dataset_id};

fn is_cwa_eligible_location(loc: &StandaloneLocationConfig) -> bool {
    loc.country_code.trim().eq_ignore_ascii_case("TW") && !loc.county.trim().is_empty()
}

/// Fetch weather forecasts for multiple deduplicated locations in a single cycle (ADR-013 §4.2):
/// - Deduplicates by `location.id`
/// - Shares an in-memory `CwaDatasetCache` so multiple townships in the same Taiwan county
///   (or multiple counties under `F-C0032-001`) reuse one CWA HTTP request
/// - Automatically skips CWA for overseas locations (`countryCode != "TW"` or empty `county`)
pub fn fetch_providers_for_locations(
    config: &StandaloneConfig,
    locations: &[StandaloneLocationConfig],
    http: &dyn JsonFetcher,
    now: DateTime<Utc>,
) -> HashMap<String, Vec<ProviderFetchOutcome>> {
    let fetched_at = format_taipei_iso(now);
    let api_key = if config.providers.cwa.enabled {
        config.effective_cwa_api_key()
    } else {
        None
    };

    // Deduplicate locations while preserving order
    let mut seen_ids = HashSet::new();
    let mut deduped: Vec<&StandaloneLocationConfig> = Vec::new();
    for loc in locations {
        if seen_ids.insert(loc.id.as_str()) {
            deduped.push(loc);
        }
    }

    // Count how many distinct Taiwan locations share each CWA dataset ID in this cycle
    let mut dataset_usage_counts: HashMap<String, usize> = HashMap::new();
    if api_key.is_some() {
        for loc in &deduped {
            if is_cwa_eligible_location(loc) {
                let (dataset_id, _) = resolve_cwa_dataset_id(loc, &config.providers.cwa);
                *dataset_usage_counts
                    .entry(dataset_id.to_string())
                    .or_insert(0) += 1;
            }
        }
    }

    let mut cwa_cache = CwaDatasetCache::new();
    let mut results: HashMap<String, Vec<ProviderFetchOutcome>> = HashMap::new();

    for loc in deduped {
        let location_ref = loc.to_location_ref();
        let mut outcomes = Vec::new();

        // 1. Optional CWA (when enabled + apiKey present + Taiwan location)
        if let Some(ref key) = api_key {
            if is_cwa_eligible_location(loc) {
                let (dataset_id, _) = resolve_cwa_dataset_id(loc, &config.providers.cwa);
                let shared_dataset = dataset_usage_counts.get(dataset_id).copied().unwrap_or(0) > 1;
                match cwa::fetch_cwa_forecast_cached(
                    http,
                    loc,
                    &config.providers.cwa,
                    key,
                    &fetched_at,
                    &mut cwa_cache,
                    shared_dataset,
                ) {
                    Ok(slots) => outcomes.push(ProviderFetchOutcome {
                        provider_id: cwa::CWA_PROVIDER_ID.to_string(),
                        ok: true,
                        slots,
                        error: None,
                    }),
                    Err(err) => outcomes.push(ProviderFetchOutcome {
                        provider_id: cwa::CWA_PROVIDER_ID.to_string(),
                        ok: false,
                        slots: Vec::new(),
                        error: Some(err),
                    }),
                }
            }
        }

        // 2. Open-Meteo (zero-key, global lat/lon)
        if config.providers.open_meteo.enabled {
            match open_meteo::fetch_open_meteo_forecast(
                http,
                &location_ref,
                &config.providers.open_meteo,
                &fetched_at,
            ) {
                Ok(slots) => outcomes.push(ProviderFetchOutcome {
                    provider_id: open_meteo::OPEN_METEO_PROVIDER_ID.to_string(),
                    ok: true,
                    slots,
                    error: None,
                }),
                Err(err) => outcomes.push(ProviderFetchOutcome {
                    provider_id: open_meteo::OPEN_METEO_PROVIDER_ID.to_string(),
                    ok: false,
                    slots: Vec::new(),
                    error: Some(err),
                }),
            }
        }

        results.insert(loc.id.clone(), outcomes);
    }

    results
}

/// Thin single-location wrapper retained for backwards compatibility.
pub fn fetch_all_providers(
    config: &StandaloneConfig,
    http: &dyn JsonFetcher,
    now: DateTime<Utc>,
) -> Vec<ProviderFetchOutcome> {
    let mut map =
        fetch_providers_for_locations(config, std::slice::from_ref(&config.location), http, now);
    map.remove(&config.location.id).unwrap_or_default()
}

/// Fetch 7-day daily forecast for the default location (Option A: CWA 1-week primary for
/// Taiwan townships merged with existing 3-day CWA slots; automatic Open-Meteo daily fallback).
pub fn fetch_daily_forecast_for_location(
    config: &StandaloneConfig,
    default_location: &StandaloneLocationConfig,
    existing_default_outcomes: &[ProviderFetchOutcome],
    http: &dyn JsonFetcher,
    now: DateTime<Utc>,
    focus_target_day: Option<SummaryFocusDay>,
    focus_start_time: Option<&str>,
) -> Vec<DailyForecastPoint> {
    let fetched_at = format_taipei_iso(now);
    let offset_minutes = config.schedule.timezone_offset_minutes;
    let today_date = to_local_date_key_ms(now.timestamp_millis(), offset_minutes);
    let preferred_start_date = if focus_target_day == Some(SummaryFocusDay::Tomorrow) {
        focus_start_time
            .and_then(|iso| to_local_date_key_rfc3339(iso, offset_minutes))
            .or_else(|| today_date.clone())
    } else {
        today_date.clone()
    };

    let aggregate_with_fallback = |slots: &[crate::model::NormalizedForecastSlot]| {
        let mut points =
            aggregate_slots_to_daily_forecast(slots, preferred_start_date.as_deref(), 7, offset_minutes);
        if points.len() < 5 && preferred_start_date != today_date {
            let from_today =
                aggregate_slots_to_daily_forecast(slots, today_date.as_deref(), 7, offset_minutes);
            if from_today.len() > points.len() {
                points = from_today;
            }
        }
        points
    };

    let mut best_partial: Vec<DailyForecastPoint> = Vec::new();
    let cwa_is_primary = config
        .providers
        .primary_provider_id
        .as_deref()
        .map(|s| s.trim().eq_ignore_ascii_case(cwa::CWA_PROVIDER_ID))
        .unwrap_or(true);

    // 1. CWA 1-week township forecast (primary for Taiwan townships when enabled + key present)
    if cwa_is_primary && config.providers.cwa.enabled {
        if let Some(api_key) = config.effective_cwa_api_key() {
            let has_township = default_location
                .township
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            if is_cwa_eligible_location(default_location)
                && has_township
                && default_location.effective_cwa_dataset_1_week().is_some()
            {
                if let Ok(one_week_slots) = cwa::fetch_cwa_township_1week_forecast(
                    http,
                    default_location,
                    &config.providers.cwa,
                    &api_key,
                    &fetched_at,
                ) {
                    let combined = existing_default_outcomes
                        .iter()
                        .find(|o| o.ok && o.provider_id == cwa::CWA_PROVIDER_ID && !o.slots.is_empty())
                        .map(|existing| {
                            cwa::merge_township_3day_and_1week_slots(&existing.slots, &one_week_slots)
                        })
                        .unwrap_or(one_week_slots);

                    let points = aggregate_with_fallback(&combined);
                    if points.len() >= 5 {
                        return points;
                    }
                    if points.len() > best_partial.len() {
                        best_partial = points;
                    }
                }
            }
        }
    }

    // 2. Fallback: Open-Meteo daily (zero-key, global lat/lon, county-only or overseas)
    if config.providers.open_meteo.enabled {
        let loc_ref = default_location.to_location_ref();
        if let Ok(daily_slots) = open_meteo::fetch_open_meteo_daily_forecast(
            http,
            &loc_ref,
            &config.providers.open_meteo,
            &fetched_at,
        ) {
            let points = aggregate_with_fallback(&daily_slots);
            if points.len() >= 5 {
                return points;
            }
            if points.len() > best_partial.len() {
                best_partial = points;
            }
        }
    }

    best_partial
}
