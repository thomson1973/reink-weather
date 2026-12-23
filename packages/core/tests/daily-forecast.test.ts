import { findTaiwanTownshipById, type LocationRef, type NormalizedForecastSlot } from '@weather/shared';
import { describe, expect, it } from 'vitest';
import {
  CwaProvider,
  OpenMeteoProvider,
  aggregateSlotsToDailyForecast,
  parseOpenMeteoDailyForecast,
} from '../src/index.js';

const DAAN = findTaiwanTownshipById('tw-taipei-daan')!;
const TAIPEI_COUNTY: LocationRef = {
  id: 'tw-taipei',
  name: '臺北市',
  countryCode: 'TW',
  county: '臺北市',
  lat: 25.033,
  lon: 121.5654,
};

describe('aggregateSlotsToDailyForecast', () => {
  it('groups CWA 12-hour day/night slots by startTime local date and computes min/max, worst condition, and max PoP', () => {
    const slots: NormalizedForecastSlot[] = [
      {
        provider: 'cwa',
        locationId: DAAN.id,
        startTime: '2026-12-23T06:00:00+08:00',
        endTime: '2026-12-23T18:00:00+08:00',
        temperature: { minC: 18, maxC: 24 },
        precipitation: { probability: 20 },
        weatherCode: 'partly_cloudy',
        weatherText: '晴時多雲',
        fetchedAt: '2026-12-23T08:00:00+08:00',
      },
      {
        provider: 'cwa',
        locationId: DAAN.id,
        startTime: '2026-12-23T18:00:00+08:00',
        endTime: '2026-12-24T06:00:00+08:00',
        temperature: { minC: 15, maxC: 19 },
        precipitation: { probability: 60 },
        weatherCode: 'rain',
        weatherText: '陰短暫雨',
        fetchedAt: '2026-12-23T08:00:00+08:00',
      },
      {
        provider: 'cwa',
        locationId: DAAN.id,
        startTime: '2026-12-24T06:00:00+08:00',
        endTime: '2026-12-24T18:00:00+08:00',
        temperature: { minC: 12, maxC: 18 },
        precipitation: { probability: 10 },
        weatherCode: 'clear',
        weatherText: '晴朗',
        fetchedAt: '2026-12-23T08:00:00+08:00',
      },
    ];

    const days = aggregateSlotsToDailyForecast(slots, {
      startDate: '2026-12-23',
      maxDays: 7,
    });

    expect(days).toHaveLength(2);
    expect(days[0]).toEqual({
      date: '2026-12-23',
      tempMinC: 15,
      tempMaxC: 24,
      condition: 'rain',
      weatherText: '陰短暫雨',
      precipitationProbability: 60,
      sources: ['cwa'],
    });
    expect(days[1]).toEqual({
      date: '2026-12-24',
      tempMinC: 12,
      tempMaxC: 18,
      condition: 'clear',
      weatherText: '晴朗',
      precipitationProbability: 10,
      sources: ['cwa'],
    });
  });

  it('filters out dates before startDate and caps output at maxDays', () => {
    const slots: NormalizedForecastSlot[] = Array.from({ length: 9 }, (_, i) => {
      const day = String(22 + i).padStart(2, '0');
      const nextDay = String(23 + i).padStart(2, '0');
      return {
        provider: 'open-meteo',
        locationId: DAAN.id,
        startTime: `2026-12-${day}T00:00:00+08:00`,
        endTime: `2026-12-${nextDay}T00:00:00+08:00`,
        temperature: { minC: 14 + i, maxC: 22 + i },
        precipitation: { probability: 15 },
        weatherCode: 'partly_cloudy',
        weatherText: '晴時多雲',
        fetchedAt: '2026-12-23T08:00:00+08:00',
      };
    });

    const days = aggregateSlotsToDailyForecast(slots, {
      startDate: '2026-12-23',
      maxDays: 7,
    });
    expect(days).toHaveLength(7);
    expect(days[0]?.date).toBe('2026-12-23');
    expect(days[6]?.date).toBe('2026-12-29');
  });
});

describe('CwaProvider & OpenMeteoProvider 7-day daily forecast support', () => {
  it('supports CWA 1-week daily forecast only for Taiwan townships (not county-only)', () => {
    const cwa = new CwaProvider({ apiKey: 'test-key' });
    expect(cwa.supportsDailyForecast(DAAN)).toBe(true);
    expect(cwa.getDailyDatasetKey(DAAN)).toBe('F-D0047-063');
    expect(cwa.supportsDailyForecast(TAIPEI_COUNTY)).toBe(false);
  });

  it('parses Open-Meteo daily 7/8-day payload into NormalizedForecastSlot[]', async () => {
    const mockDailyPayload = {
      latitude: 25.03,
      longitude: 121.53,
      utc_offset_seconds: 28800,
      timezone: 'Asia/Taipei',
      daily: {
        time: [
          '2026-12-23',
          '2026-12-24',
          '2026-12-25',
          '2026-12-26',
          '2026-12-27',
          '2026-12-28',
          '2026-12-29',
        ],
        temperature_2m_max: [23.4, 19.2, 16.8, 17.5, 22.1, 25.3, 35.6],
        temperature_2m_min: [16.2, 13.5, 11.4, 11.9, 14.8, 17.0, 25.1],
        weather_code: [2, 61, 3, 1, 0, 2, 0],
        precipitation_probability_max: [20, 75, 30, 10, 5, 15, 10],
      },
    };

    const parsed = parseOpenMeteoDailyForecast(
      mockDailyPayload,
      DAAN,
      '2026-12-23T08:00:00+08:00',
    );
    expect(parsed).toHaveLength(7);
    expect(parsed[1]?.weatherCode).toBe('rain');
    expect(parsed[1]?.precipitation.probability).toBe(75);
    expect(parsed[2]?.temperature).toEqual({ minC: 11.4, maxC: 16.8 });

    let capturedUrl = '';
    const provider = new OpenMeteoProvider({
      fetchFn: async (input) => {
        capturedUrl = String(input);
        return new Response(JSON.stringify(mockDailyPayload), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      },
      now: () => new Date('2026-12-23T08:00:00+08:00'),
    });

    expect(provider.supportsDailyForecast(DAAN)).toBe(true);
    const fetched = await provider.fetchDailyForecast(DAAN);
    expect(capturedUrl).toContain('daily=temperature_2m_max');
    expect(capturedUrl).toContain('forecast_days=8');
    expect(fetched).toHaveLength(7);
  });
});
