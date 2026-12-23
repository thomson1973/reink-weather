import {
  CWA_36H_DATASET_ID,
  CWA_PROVIDER_ID,
  DEFAULT_PRIMARY_PROVIDER_ID,
  ScheduleLocationResolver,
  ScheduleResolutionError,
  SynthesisEngine,
  aggregateSlotsToDailyForecast,
  computeSmartDayFocusWindow,
  fetchForecastFromProviders,
  formatTaipeiIsoTimestamp,
  getEligibleProviders,
  mergeTownship3DayAnd1WeekSlots,
  normalizePrimaryProviderId,
  toLocalDateKey,
  toSynthesisTargets,
  type EligibleProviderEntry,
  type ProviderFetchOutcome,
  type SmartDayFocusConfig,
  type WeatherProvider,
} from '@weather/core';
import {
  TAIWAN_LOCATIONS,
  findTaiwanLocationById,
  type DailyForecastPoint,
  type LocationRef,
  type NormalizedForecastSlot,
  type ProviderConfig,
  type SummaryFocusDay,
  type SummaryMode,
  type SynthesizedForecastResponse,
} from '@weather/shared';
import type { WeatherDatabase } from '../db/index.js';
import { ApiError } from '../errors.js';

const DEFAULT_FORECAST_HORIZON_MS = 36 * 60 * 60 * 1000;

export interface ForecastServiceOptions {
  db: WeatherDatabase;
  providers: readonly WeatherProvider[];
  synthesisEngine?: SynthesisEngine;
  resolver?: ScheduleLocationResolver;
  smartDayFocus?: SmartDayFocusConfig;
  /** 7 日逐日預報優先採用的主來源 ID（預設 cwa，失敗或無支援時回退其他來源如 open-meteo） */
  primaryProviderId?: string | null;
  now?: () => Date;
}

export interface ForecastQueryOptions {
  startTime?: string;
  endTime?: string;
  locationId?: string;
  refresh?: boolean;
  /** 主摘要聚焦模式：省略時，無自訂時間窗預設為 smart_day，自訂時間窗預設為 full_range */
  summaryMode?: SummaryMode;
  /** 是否額外查詢 7 日逐日高低溫預報（供電子紙 7 日曲線面板使用；預設 false 不增加額外上游請求） */
  includeDailyForecast?: boolean;
  signal?: AbortSignal;
}

function getProviderDatasetKey(provider: WeatherProvider, location: LocationRef): string {
  if (typeof provider.getDatasetKey === 'function') {
    return provider.getDatasetKey(location);
  }
  if (provider.id === CWA_PROVIDER_ID) {
    return CWA_36H_DATASET_ID;
  }
  return 'default';
}

function resolveTimeWindow(
  input: { startTime?: string; endTime?: string },
  nowDate: Date,
): { startTime: string; endTime: string } {
  let startTime: string;
  let startMs: number;

  if (input.startTime !== undefined) {
    const parsedStart = Date.parse(input.startTime);
    if (Number.isNaN(parsedStart)) {
      throw new ScheduleResolutionError(
        'INVALID_TIME_RANGE',
        `Invalid startTime timestamp: "${input.startTime}"`,
      );
    }
    startTime = input.startTime;
    startMs = parsedStart;
  } else {
    startMs = nowDate.getTime();
    startTime = formatTaipeiIsoTimestamp(nowDate);
  }

  let endTime: string;
  let endMs: number;
  if (input.endTime !== undefined) {
    const parsedEnd = Date.parse(input.endTime);
    if (Number.isNaN(parsedEnd)) {
      throw new ScheduleResolutionError(
        'INVALID_TIME_RANGE',
        `Invalid endTime timestamp: "${input.endTime}"`,
      );
    }
    endTime = input.endTime;
    endMs = parsedEnd;
  } else {
    endMs = startMs + DEFAULT_FORECAST_HORIZON_MS;
    endTime = formatTaipeiIsoTimestamp(new Date(endMs));
  }

  if (startMs >= endMs) {
    throw new ScheduleResolutionError(
      'INVALID_TIME_RANGE',
      `Query startTime "${startTime}" must be earlier than endTime "${endTime}"`,
    );
  }

  return { startTime, endTime };
}

interface ProviderFetchStatusTracker {
  succeededCount: number;
  lastError?: string;
}

export class ForecastService {
  private readonly db: WeatherDatabase;
  private readonly providers: readonly WeatherProvider[];
  private readonly synthesisEngine: SynthesisEngine;
  private readonly resolver: ScheduleLocationResolver;
  private readonly smartDayFocus?: SmartDayFocusConfig;
  private readonly primaryProviderId: string | null;
  private readonly now: () => Date;

  constructor(options: ForecastServiceOptions) {
    this.db = options.db;
    this.providers = options.providers;
    this.now = options.now ?? (() => new Date());
    this.synthesisEngine = options.synthesisEngine ?? new SynthesisEngine({ now: this.now });
    this.resolver = options.resolver ?? new ScheduleLocationResolver();
    this.smartDayFocus = options.smartDayFocus;
    this.primaryProviderId =
      options.primaryProviderId === undefined
        ? DEFAULT_PRIMARY_PROVIDER_ID
        : normalizePrimaryProviderId(options.primaryProviderId);
  }

  async queryForecast(options: ForecastQueryOptions = {}): Promise<SynthesizedForecastResponse> {
    const nowDate = this.now();
    const effectiveSummaryMode: SummaryMode =
      options.summaryMode ??
      (options.startTime === undefined && options.endTime === undefined
        ? 'smart_day'
        : 'full_range');

    const resolvedWindow = resolveTimeWindow(
      { startTime: options.startTime, endTime: options.endTime },
      nowDate,
    );
    const startTime = resolvedWindow.startTime;
    let endTime = resolvedWindow.endTime;

    // 在 smart_day 模式下（未自訂 startTime），確保抓取時窗至少涵蓋目標日結束（例如 21:00 後完整覆蓋明日 06:00–24:00）
    if (effectiveSummaryMode === 'smart_day' && options.startTime === undefined) {
      const smartWindow = computeSmartDayFocusWindow(nowDate, this.smartDayFocus);
      if (Date.parse(endTime) < smartWindow.dayEndMs) {
        endTime = smartWindow.dayEndTime;
      }
    }

    const defaultLocation = this.resolveDefaultLocation(options.locationId);
    const catalog = this.buildLocationCatalog(defaultLocation);

    const scheduleEvents = this.db.scheduleEvents.list({ startTime, endTime });
    const resolution = this.resolver.resolve({
      startTime,
      endTime,
      defaultLocation,
      scheduleEvents,
      locations: catalog,
    });

    const uniqueLocations = new Map<string, LocationRef>();
    for (const segment of resolution.segments) {
      if (!uniqueLocations.has(segment.location.id)) {
        uniqueLocations.set(segment.location.id, segment.location);
      }
    }

    const providerConfigs = this.db.providerConfigs.list();
    const outcomesByLocationId = new Map<string, ProviderFetchOutcome[]>();
    const statusByProvider = new Map<string, ProviderFetchStatusTracker>();
    let hadAnyEligibleProvider = false;

    const locationResults = await Promise.all(
      Array.from(uniqueLocations.values()).map(async (location) => {
        const eligible = getEligibleProviders(this.providers, location, providerConfigs);
        if (eligible.length > 0) {
          hadAnyEligibleProvider = true;
        }

        const outcomes: ProviderFetchOutcome[] = [];
        const entriesToFetch: EligibleProviderEntry[] = [];

        for (const entry of eligible) {
          const cacheKey = {
            provider: entry.provider.id,
            dataset: getProviderDatasetKey(entry.provider, location),
            locationKey: location.id,
          };

          if (!options.refresh) {
            const cached = this.db.forecastCache.getValid(cacheKey, nowDate);
            if (cached) {
              outcomes.push({
                providerId: entry.provider.id,
                ok: true,
                slots: cached.slots,
              });
              continue;
            }
          }

          entriesToFetch.push(entry);
        }

        if (entriesToFetch.length > 0) {
          const entryByProviderId = new Map(
            entriesToFetch.map((entry) => [entry.provider.id, entry]),
          );
          const fetchedOutcomes = await fetchForecastFromProviders(
            entriesToFetch.map((entry) => entry.provider),
            location,
            {
              configs: providerConfigs,
              signal: options.signal,
            },
          );

          for (const outcome of fetchedOutcomes) {
            const entry = entryByProviderId.get(outcome.providerId)!;
            const cacheKey = {
              provider: entry.provider.id,
              dataset: getProviderDatasetKey(entry.provider, location),
              locationKey: location.id,
            };

            const tracker = statusByProvider.get(outcome.providerId) ?? { succeededCount: 0 };
            statusByProvider.set(outcome.providerId, tracker);

            if (outcome.ok) {
              this.db.forecastCache.set({
                ...cacheKey,
                slots: outcome.slots,
                ttlMinutes: entry.config.fetchIntervalMinutes,
              });
              tracker.succeededCount += 1;
              outcomes.push(outcome);
            } else {
              tracker.lastError = outcome.error;

              // 上游失敗時嘗試回退至既有過期快取（stale-while-error）
              const stale = this.db.forecastCache.get(cacheKey, nowDate);
              if (stale && stale.slots.length > 0) {
                outcomes.push({
                  providerId: outcome.providerId,
                  ok: true,
                  slots: stale.slots,
                });
              } else {
                outcomes.push(outcome);
              }
            }
          }
        }

        return { locationId: location.id, outcomes };
      }),
    );

    const statusTimestamp = formatTaipeiIsoTimestamp(this.now());
    for (const [providerId, tracker] of statusByProvider.entries()) {
      if (tracker.lastError !== undefined) {
        if (tracker.succeededCount > 0) {
          this.db.providerConfigs.update(providerId, {
            lastFetchedAt: statusTimestamp,
            lastError: tracker.lastError,
          });
        } else {
          this.db.providerConfigs.recordFetchError(providerId, tracker.lastError);
        }
      } else if (tracker.succeededCount > 0) {
        this.db.providerConfigs.recordFetchSuccess(providerId, statusTimestamp);
      }
    }

    if (!hadAnyEligibleProvider) {
      throw new ApiError(
        503,
        'NO_AVAILABLE_PROVIDERS',
        'No enabled weather providers support the requested location(s)',
      );
    }

    for (const result of locationResults) {
      outcomesByLocationId.set(result.locationId, result.outcomes);
    }

    const targets = toSynthesisTargets(resolution.segments, outcomesByLocationId);
    const synthesized = this.synthesisEngine.synthesizeTargets({
      targets,
      providerConfigs,
      generatedAt: formatTaipeiIsoTimestamp(this.now()),
      summaryFocus: {
        mode: effectiveSummaryMode,
        referenceTime: nowDate,
        ...this.smartDayFocus,
      },
    });

    if (!options.includeDailyForecast) {
      return synthesized;
    }

    const dailyForecast = await this.resolveDailyForecast({
      location: defaultLocation,
      providerConfigs,
      existingOutcomes: outcomesByLocationId.get(defaultLocation.id) ?? [],
      nowDate,
      focusTargetDay: synthesized.summary.focus?.targetDay,
      focusStartTime: synthesized.summary.focus?.startTime,
      refresh: options.refresh === true,
      signal: options.signal,
    });

    if (dailyForecast.length === 0) {
      return synthesized;
    }

    return {
      ...synthesized,
      dailyForecast,
      dailyForecastLocationLabel: defaultLocation.name,
    };
  }

  /**
   * 查詢主要／預設地點之 7 日逐日高低溫預報（ADR-010 主錨點優先策略）：
   * - 優先嘗試主來源（預設 CWA F-D0047 1 週鄉鎮預報，並與 3 天逐 3 小時時段銜接以對齊今日高低溫）
   * - 主來源不支援（如縣市級、海外）、停用、缺少金鑰或請求失敗時，自動降級回退至次優先來源（如 Open-Meteo daily）
   * - 所有上游回應均透過既有 `forecast_cache` 快取並支援過期快取降級（stale-while-error）
   */
  private async resolveDailyForecast(input: {
    location: LocationRef;
    providerConfigs: readonly ProviderConfig[];
    existingOutcomes: readonly ProviderFetchOutcome[];
    nowDate: Date;
    focusTargetDay?: SummaryFocusDay;
    focusStartTime?: string;
    refresh: boolean;
    signal?: AbortSignal;
  }): Promise<DailyForecastPoint[]> {
    const configById = new Map(input.providerConfigs.map((cfg) => [cfg.providerId, cfg]));

    const eligibleDaily = this.providers
      .filter(
        (provider) =>
          typeof provider.fetchDailyForecast === 'function' &&
          (provider.supportsDailyForecast
            ? provider.supportsDailyForecast(input.location)
            : provider.supportsLocation(input.location)),
      )
      .map((provider) => ({
        provider,
        config: configById.get(provider.id) ?? {
          providerId: provider.id,
          enabled: true,
          fetchIntervalMinutes: provider.defaultFetchIntervalMinutes,
          weight: 1,
        },
      }))
      .filter((entry) => entry.config.enabled)
      .sort((a, b) => {
        if (this.primaryProviderId) {
          const aPrimary = a.provider.id === this.primaryProviderId;
          const bPrimary = b.provider.id === this.primaryProviderId;
          if (aPrimary && !bPrimary) return -1;
          if (!aPrimary && bPrimary) return 1;
        }
        return b.config.weight - a.config.weight;
      });

    if (eligibleDaily.length === 0) {
      return [];
    }

    const todayDate = toLocalDateKey(input.nowDate.getTime()) ?? undefined;
    const preferredStartDate =
      input.focusTargetDay === 'tomorrow' && input.focusStartTime
        ? (toLocalDateKey(input.focusStartTime) ?? todayDate)
        : todayDate;

    let bestPartial: DailyForecastPoint[] = [];

    for (const entry of eligibleDaily) {
      const dataset =
        entry.provider.getDailyDatasetKey?.(input.location) ??
        `${getProviderDatasetKey(entry.provider, input.location)}:daily`;
      const cacheKey = {
        provider: entry.provider.id,
        dataset,
        locationKey: input.location.id,
      };

      let dailySlots: NormalizedForecastSlot[] | undefined;

      if (!input.refresh) {
        const cached = this.db.forecastCache.getValid(cacheKey, input.nowDate);
        if (cached && cached.slots.length > 0) {
          dailySlots = cached.slots;
        }
      }

      if (!dailySlots) {
        try {
          const fetched = await entry.provider.fetchDailyForecast!(input.location, input.signal);
          if (fetched.length > 0) {
            this.db.forecastCache.set({
              ...cacheKey,
              slots: fetched,
              ttlMinutes: Math.max(entry.config.fetchIntervalMinutes, 60),
            });
            dailySlots = fetched;
          }
        } catch {
          const stale = this.db.forecastCache.get(cacheKey, input.nowDate);
          if (stale && stale.slots.length > 0) {
            dailySlots = stale.slots;
          }
        }
      }

      if (!dailySlots || dailySlots.length === 0) {
        continue;
      }

      let combinedSlots: readonly NormalizedForecastSlot[] = dailySlots;
      if (entry.provider.id === CWA_PROVIDER_ID) {
        const existingCwa = input.existingOutcomes.find(
          (outcome): outcome is Extract<ProviderFetchOutcome, { ok: true }> =>
            outcome.ok && outcome.providerId === CWA_PROVIDER_ID && outcome.slots.length > 0,
        );
        if (existingCwa) {
          combinedSlots = mergeTownship3DayAnd1WeekSlots(existingCwa.slots, dailySlots);
        }
      }

      let points = aggregateSlotsToDailyForecast(combinedSlots, {
        startDate: preferredStartDate,
        maxDays: 7,
      });

      if (points.length < 5 && preferredStartDate !== todayDate) {
        const fromToday = aggregateSlotsToDailyForecast(combinedSlots, {
          startDate: todayDate,
          maxDays: 7,
        });
        if (fromToday.length > points.length) {
          points = fromToday;
        }
      }

      if (points.length >= 5) {
        return points;
      }

      if (points.length > bestPartial.length) {
        bestPartial = points;
      }
    }

    return bestPartial;
  }

  private resolveDefaultLocation(locationIdOverride?: string): LocationRef {
    const trimmedOverride = locationIdOverride?.trim();
    if (trimmedOverride) {
      const fromDefaultByLocationId = this.db.defaultLocations.getByLocationId(trimmedOverride);
      if (fromDefaultByLocationId) {
        return fromDefaultByLocationId.location;
      }

      const fromDefaultByRecordId = this.db.defaultLocations.getById(trimmedOverride);
      if (fromDefaultByRecordId) {
        return fromDefaultByRecordId.location;
      }

      const fromCatalog = findTaiwanLocationById(trimmedOverride);
      if (fromCatalog) {
        return fromCatalog;
      }

      throw new ApiError(
        404,
        'LOCATION_NOT_FOUND',
        `Location "${trimmedOverride}" was not found`,
      );
    }

    const primary = this.db.defaultLocations.getPrimary();
    if (!primary) {
      throw new ApiError(
        400,
        'NO_DEFAULT_LOCATION',
        'No default location configured. Add a default location or specify locationId.',
      );
    }

    return primary.location;
  }

  private buildLocationCatalog(primaryLocation: LocationRef): LocationRef[] {
    const byId = new Map<string, LocationRef>();
    for (const loc of TAIWAN_LOCATIONS) {
      byId.set(loc.id, loc);
    }
    for (const saved of this.db.defaultLocations.list()) {
      byId.set(saved.location.id, saved.location);
    }
    byId.set(primaryLocation.id, primaryLocation);
    return Array.from(byId.values());
  }
}
