import {
  DailyForecastPointSchema,
  type DailyForecastPoint,
  type NormalizedForecastSlot,
  type WeatherCondition,
} from '@weather/shared';
import { WEATHER_CONDITION_SEVERITY } from './fusion.js';

const TAIPEI_OFFSET_MS = 8 * 60 * 60 * 1000;

export interface AggregateDailyForecastOptions {
  /** 僅保留 >= startDate 的日期（YYYY-MM-DD，台灣時間 +08:00） */
  startDate?: string;
  /** 最多回傳天數，預設 7 */
  maxDays?: number;
  /** 時區偏移毫秒數，預設 +08:00 */
  timezoneOffsetMs?: number;
}

function pad2(value: number): string {
  return String(value).padStart(2, '0');
}

export function toLocalDateKey(isoOrMs: string | number, timezoneOffsetMs = TAIPEI_OFFSET_MS): string | null {
  const ms = typeof isoOrMs === 'number' ? isoOrMs : Date.parse(isoOrMs);
  if (Number.isNaN(ms)) {
    return null;
  }
  const shifted = new Date(ms + timezoneOffsetMs);
  return `${shifted.getUTCFullYear()}-${pad2(shifted.getUTCMonth() + 1)}-${pad2(shifted.getUTCDate())}`;
}

function roundTo1Decimal(value: number): number {
  return Math.round(value * 10) / 10;
}

/**
 * 將標準化預報時段（支援 CWA 3 小時、CWA 1 週 12 小時、Open-Meteo 逐日 24 小時）
 * 依當地日曆日聚合成逐日高低溫預報點（DailyForecastPoint[]）。
 *
 * 歸日規則：
 * - 以各時段 `startTime` 所在之當地日期為準（符合 CWA 06:00–18:00 白天 + 18:00–06:00 夜間同屬該日之慣例）。
 * - 每日取所有時段之最低 `minC` 與最高 `maxC`。
 * - 降雨機率取最高值（若同時存在原生與推估機率，優先採原生可用值）。
 * - 天氣現象取當日最嚴重之條件（雷雨 > 大雨 > 降雨 > 霧 > 陰 > 多雲 > 晴）。
 */
export function aggregateSlotsToDailyForecast(
  slots: readonly NormalizedForecastSlot[],
  options: AggregateDailyForecastOptions = {},
): DailyForecastPoint[] {
  const maxDays = options.maxDays ?? 7;
  const tzOffsetMs = options.timezoneOffsetMs ?? TAIPEI_OFFSET_MS;
  const startDate = options.startDate;

  if (slots.length === 0 || maxDays <= 0) {
    return [];
  }

  const byDate = new Map<string, NormalizedForecastSlot[]>();
  for (const slot of slots) {
    const dateKey = toLocalDateKey(slot.startTime, tzOffsetMs);
    if (!dateKey) {
      continue;
    }
    if (startDate && dateKey < startDate) {
      continue;
    }
    const list = byDate.get(dateKey);
    if (list) {
      list.push(slot);
    } else {
      byDate.set(dateKey, [slot]);
    }
  }

  const sortedDates = Array.from(byDate.keys()).sort().slice(0, maxDays);
  const points: DailyForecastPoint[] = [];

  for (const date of sortedDates) {
    const daySlots = byDate.get(date)!;
    let tempMinC = Number.POSITIVE_INFINITY;
    let tempMaxC = Number.NEGATIVE_INFINITY;
    let bestCondition: WeatherCondition = 'unknown';
    let bestSeverity = -2;
    let bestPopForCondition = -1;
    let weatherText: string | undefined;

    const availablePops: number[] = [];
    const fallbackPops: number[] = [];
    const sources = new Set<string>();

    for (const slot of daySlots) {
      if (slot.temperature.minC < tempMinC) {
        tempMinC = slot.temperature.minC;
      }
      if (slot.temperature.maxC > tempMaxC) {
        tempMaxC = slot.temperature.maxC;
      }

      if (slot.precipitation.probabilityAvailable === false) {
        fallbackPops.push(slot.precipitation.probability);
      } else {
        availablePops.push(slot.precipitation.probability);
      }

      const severity = WEATHER_CONDITION_SEVERITY[slot.weatherCode];
      if (
        severity > bestSeverity ||
        (severity === bestSeverity && slot.precipitation.probability > bestPopForCondition)
      ) {
        bestSeverity = severity;
        bestPopForCondition = slot.precipitation.probability;
        bestCondition = slot.weatherCode;
        weatherText = slot.weatherText.trim() || undefined;
      }

      sources.add(slot.provider);
    }

    if (!Number.isFinite(tempMinC) || !Number.isFinite(tempMaxC)) {
      continue;
    }

    const popPool = availablePops.length > 0 ? availablePops : fallbackPops;
    const precipitationProbability =
      popPool.length > 0 ? Math.max(0, Math.min(100, Math.round(Math.max(...popPool)))) : undefined;

    points.push(
      DailyForecastPointSchema.parse({
        date,
        tempMinC: roundTo1Decimal(tempMinC),
        tempMaxC: roundTo1Decimal(tempMaxC),
        condition: bestCondition,
        ...(weatherText !== undefined ? { weatherText } : {}),
        ...(precipitationProbability !== undefined ? { precipitationProbability } : {}),
        ...(sources.size > 0 ? { sources: Array.from(sources) } : {}),
      }),
    );
  }

  return points;
}
