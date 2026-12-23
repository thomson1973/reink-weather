use std::fs;
use std::path::Path;

use std::sync::Mutex;

use chrono::DateTime;
use reink_standalone::config::{StandaloneConfig, StandaloneLocationConfig};
use reink_standalone::http::JsonFetcher;
use reink_standalone::model::{LocationRef, WeatherCondition};
use reink_standalone::providers::cwa::{
    merge_township_3day_and_1week_slots, parse_cwa_36h_forecast, parse_cwa_township_1week_forecast,
    parse_cwa_township_3day_forecast,
};
use reink_standalone::providers::fetch_daily_forecast_for_location;
use reink_standalone::providers::open_meteo::{
    parse_open_meteo_daily_forecast, parse_open_meteo_forecast,
};
use reink_standalone::synthesis::daily_forecast::aggregate_slots_to_daily_forecast;

fn load_fixture_json(filename: &str) -> serde_json::Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/core/tests/fixtures")
        .join(filename);
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("Failed to read {}: {err}", path.display()));
    serde_json::from_str(&raw).expect("valid JSON fixture")
}

#[test]
fn parses_shared_open_meteo_taipei_fixture() {
    let payload = load_fixture_json("open-meteo-taipei.json");
    let location = LocationRef {
        id: "tw-taipei-daan".to_string(),
        name: "臺北市大安區".to_string(),
        country_code: "TW".to_string(),
        county: "臺北市".to_string(),
        township: Some("大安區".to_string()),
        lat: Some(25.0264),
        lon: Some(121.5435),
    };

    let slots = parse_open_meteo_forecast(&payload, &location, "2026-12-13T08:00:00+08:00", 0.3)
        .expect("should parse open-meteo fixture");
    assert!(!slots.is_empty());
    assert_eq!(slots[0].provider, "open-meteo");
    assert_eq!(slots[0].location_id, "tw-taipei-daan");
    for slot in &slots {
        assert!(slot.temperature.min_c <= slot.temperature.max_c);
        assert!((0.0..=100.0).contains(&slot.precipitation.probability));
    }
}

#[test]
fn parses_shared_cwa_36h_fixture() {
    let payload = load_fixture_json("cwa-f-c0032-001.json");
    let location = LocationRef {
        id: "tw-taipei".to_string(),
        name: "臺北市".to_string(),
        country_code: "TW".to_string(),
        county: "臺北市".to_string(),
        township: None,
        lat: Some(25.033),
        lon: Some(121.5654),
    };

    let slots = parse_cwa_36h_forecast(&payload, &location, "2026-12-11T12:00:00+08:00")
        .expect("should parse CWA F-C0032-001 fixture");
    assert_eq!(slots.len(), 3);
    assert_eq!(slots[0].provider, "cwa");
    for slot in &slots {
        assert_ne!(slot.weather_code, WeatherCondition::Unknown);
        assert!(slot.temperature.min_c <= slot.temperature.max_c);
    }
}

#[test]
fn parses_shared_cwa_township_3day_fixture() {
    let payload = load_fixture_json("cwa-f-d0047-061-taipei.json");
    let location = LocationRef {
        id: "tw-taipei-daan".to_string(),
        name: "臺北市大安區".to_string(),
        country_code: "TW".to_string(),
        county: "臺北市".to_string(),
        township: Some("大安區".to_string()),
        lat: Some(25.0264),
        lon: Some(121.5435),
    };

    let slots = parse_cwa_township_3day_forecast(&payload, &location, "2026-12-11T12:00:00+08:00")
        .expect("should parse CWA F-D0047-061 fixture");
    assert!(!slots.is_empty());
    assert_eq!(slots[0].provider, "cwa");
    for slot in &slots {
        assert!(slot.temperature.min_c <= slot.temperature.max_c);
        assert!((0.0..=100.0).contains(&slot.precipitation.probability));
    }
}

#[test]
fn parses_shared_cwa_township_1week_fixture_and_aggregates_7_days() {
    let payload_3d = load_fixture_json("cwa-f-d0047-061-taipei.json");
    let payload_1w = load_fixture_json("cwa-f-d0047-063-taipei.json");
    let location = LocationRef {
        id: "tw-taipei-daan".to_string(),
        name: "臺北市大安區".to_string(),
        country_code: "TW".to_string(),
        county: "臺北市".to_string(),
        township: Some("大安區".to_string()),
        lat: Some(25.0264),
        lon: Some(121.5435),
    };

    let three_day =
        parse_cwa_township_3day_forecast(&payload_3d, &location, "2026-12-11T15:00:00+08:00")
            .expect("parse 3-day");
    let one_week =
        parse_cwa_township_1week_forecast(&payload_1w, &location, "2026-12-11T15:00:00+08:00")
            .expect("parse 1-week");
    assert!(!one_week.is_empty());
    for slot in &one_week {
        assert!(slot.temperature.min_c <= slot.temperature.max_c);
        assert!((0.0..=100.0).contains(&slot.precipitation.probability));
    }

    let merged = merge_township_3day_and_1week_slots(&three_day, &one_week);
    let daily = aggregate_slots_to_daily_forecast(&merged, None, 7, 480);
    // The trimmed repo fixture covers 3 distinct dates (2026-12-11, 2026-12-12, 2026-12-14)
    assert_eq!(daily.len(), 3);
    for day in &daily {
        assert!(day.temp_min_c <= day.temp_max_c);
    }

    // Verify automatic 1-week dataset derivation from 3-day dataset ID
    let loc_cfg = StandaloneLocationConfig {
        id: "tw-taipei-daan".to_string(),
        name: "臺北市大安區".to_string(),
        country_code: "TW".to_string(),
        county: "臺北市".to_string(),
        township: Some("大安區".to_string()),
        lat: 25.0264,
        lon: 121.5435,
        cwa_dataset_3_day: Some("F-D0047-061".to_string()),
        cwa_dataset_1_week: None,
    };
    assert_eq!(
        loc_cfg.effective_cwa_dataset_1_week().as_deref(),
        Some("F-D0047-063")
    );
}

fn make_7day_cwa_1week_payload() -> serde_json::Value {
    let mut wx_times = Vec::new();
    let mut min_times = Vec::new();
    let mut max_times = Vec::new();
    let mut pop_times = Vec::new();

    for i in 0..7 {
        let day = 11 + i;
        let next_day = 12 + i;
        let ranges = [
            (
                format!("2026-12-{day:02}T06:00:00+08:00"),
                format!("2026-12-{day:02}T18:00:00+08:00"),
                16 + i,
                23 + i,
                if i == 1 { "70" } else if i >= 4 { "-" } else { "20" },
                if i == 1 { "陰短暫雨" } else { "晴時多雲" },
                if i == 1 { "11" } else { "02" },
            ),
            (
                format!("2026-12-{day:02}T18:00:00+08:00"),
                format!("2026-12-{next_day:02}T06:00:00+08:00"),
                14 + i,
                18 + i,
                if i >= 4 { "-" } else { "20" },
                "多雲",
                "04",
            ),
        ];
        for (start, end, min_t, max_t, pop, wx_text, wx_code) in ranges {
            wx_times.push(serde_json::json!({
                "StartTime": start,
                "EndTime": end,
                "ElementValue": [{ "Weather": wx_text, "WeatherCode": wx_code }]
            }));
            min_times.push(serde_json::json!({
                "StartTime": start,
                "EndTime": end,
                "ElementValue": [{ "MinTemperature": min_t.to_string() }]
            }));
            max_times.push(serde_json::json!({
                "StartTime": start,
                "EndTime": end,
                "ElementValue": [{ "MaxTemperature": max_t.to_string() }]
            }));
            pop_times.push(serde_json::json!({
                "StartTime": start,
                "EndTime": end,
                "ElementValue": [{ "ProbabilityOfPrecipitation": pop }]
            }));
        }
    }

    serde_json::json!({
        "success": "true",
        "records": {
            "Locations": [{
                "LocationsName": "臺北市",
                "Location": [{
                    "LocationName": "大安區",
                    "WeatherElement": [
                        { "ElementName": "天氣現象", "Time": wx_times },
                        { "ElementName": "最低溫度", "Time": min_times },
                        { "ElementName": "最高溫度", "Time": max_times },
                        { "ElementName": "12小時降雨機率", "Time": pop_times }
                    ]
                }]
            }]
        }
    })
}

#[test]
fn parses_open_meteo_daily_and_uses_cwa_primary_with_open_meteo_fallback() {
    let cwa_1w = make_7day_cwa_1week_payload();
    let open_meteo_daily = serde_json::json!({
        "latitude": 25.03,
        "longitude": 121.54,
        "utc_offset_seconds": 28800,
        "daily": {
            "time": [
                "2026-12-11", "2026-12-12", "2026-12-13", "2026-12-14",
                "2026-12-15", "2026-12-16", "2026-12-17", "2026-12-18"
            ],
            "temperature_2m_max": [23.0, 20.0, 17.0, 18.0, 22.0, 25.0, 26.0, 24.0],
            "temperature_2m_min": [16.0, 13.0, 11.0, 12.0, 15.0, 18.0, 19.0, 17.0],
            "weather_code": [2, 61, 3, 1, 0, 2, 0, 3],
            "precipitation_probability_max": [20, 75, 30, 10, 5, 15, 10, 40]
        }
    });

    let loc = LocationRef {
        id: "tw-taipei-daan".to_string(),
        name: "臺北市大安區".to_string(),
        country_code: "TW".to_string(),
        county: "臺北市".to_string(),
        township: Some("大安區".to_string()),
        lat: Some(25.0264),
        lon: Some(121.5435),
    };
    let parsed_om =
        parse_open_meteo_daily_forecast(&open_meteo_daily, &loc, "2026-12-11T15:00:00+08:00")
            .expect("parse open-meteo daily");
    assert_eq!(parsed_om.len(), 8);

    struct MockDailyFetcher {
        calls: Mutex<Vec<String>>,
        cwa_1w: serde_json::Value,
        om_daily: serde_json::Value,
        fail_cwa: bool,
    }
    impl JsonFetcher for MockDailyFetcher {
        fn get_json(
            &self,
            url: &str,
            _headers: &[(&str, &str)],
        ) -> Result<serde_json::Value, String> {
            self.calls.lock().unwrap().push(url.to_string());
            if url.contains("F-D0047-063") {
                if self.fail_cwa {
                    return Err("simulated CWA 1-week failure".to_string());
                }
                return Ok(self.cwa_1w.clone());
            }
            if url.contains("daily=") {
                return Ok(self.om_daily.clone());
            }
            Err(format!("unexpected url: {url}"))
        }
    }

    let mut cfg = StandaloneConfig::parse_json(include_str!("../config.example.json"))
        .expect("example config");
    cfg.providers.cwa.enabled = true;
    cfg.providers.cwa.api_key = "test-cwa-key".to_string();
    let now = DateTime::parse_from_rfc3339("2026-12-11T15:00:00+08:00")
        .unwrap()
        .to_utc();

    // 1. CWA primary succeeds -> skips Open-Meteo daily
    let fetcher_ok = MockDailyFetcher {
        calls: Mutex::new(Vec::new()),
        cwa_1w: cwa_1w.clone(),
        om_daily: open_meteo_daily.clone(),
        fail_cwa: false,
    };
    let points_cwa = fetch_daily_forecast_for_location(
        &cfg,
        &cfg.location,
        &[],
        &fetcher_ok,
        now,
        None,
        None,
    );
    assert!(points_cwa.len() >= 5);
    assert_eq!(
        points_cwa[0].sources.as_deref(),
        Some(&["cwa".to_string()][..])
    );
    assert_eq!(fetcher_ok.calls.lock().unwrap().len(), 1);

    // 2. CWA fails -> falls back to Open-Meteo daily
    let fetcher_fallback = MockDailyFetcher {
        calls: Mutex::new(Vec::new()),
        cwa_1w,
        om_daily: open_meteo_daily,
        fail_cwa: true,
    };
    let points_om = fetch_daily_forecast_for_location(
        &cfg,
        &cfg.location,
        &[],
        &fetcher_fallback,
        now,
        None,
        None,
    );
    assert_eq!(points_om.len(), 7);
    assert_eq!(
        points_om[0].sources.as_deref(),
        Some(&["open-meteo".to_string()][..])
    );
    assert_eq!(fetcher_fallback.calls.lock().unwrap().len(), 2);
}
