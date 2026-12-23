import type { LocationRef, NormalizedForecastSlot, ProviderConfig } from '@weather/shared';

/**
 * 氣象資料來源統一介面（ADR-007：靜態整合，不建置動態外掛／Hook 系統）。
 * 每個氣象來源（例如 CWA、未來 Open-Meteo）實作此介面並由系統啟動時以靜態清單組裝。
 */
export interface WeatherProvider {
  readonly id: string;
  readonly name: string;
  readonly defaultFetchIntervalMinutes: number;
  supportsLocation(location: LocationRef): boolean;
  /** 可選：依查詢地點回傳快取用資料集識別鍵（避免同 Provider 不同資料集快取互相覆蓋） */
  getDatasetKey?(location: LocationRef): string;
  fetchForecast(location: LocationRef, signal?: AbortSignal): Promise<NormalizedForecastSlot[]>;
  /** 可選：此來源是否支援該地點之 7 天逐日預報 */
  supportsDailyForecast?(location: LocationRef): boolean;
  /** 可選：7 天逐日預報快取資料集識別鍵 */
  getDailyDatasetKey?(location: LocationRef): string;
  /** 可選：抓取 7 天預報原始時段（12 小時或逐日），與主查詢 36h 分時段解耦 */
  fetchDailyForecast?(
    location: LocationRef,
    signal?: AbortSignal,
  ): Promise<NormalizedForecastSlot[]>;
}

/** 單一 Provider 抓取結果（支援錯誤隔離與優雅降級） */
export type ProviderFetchOutcome =
  | {
      providerId: string;
      ok: true;
      slots: NormalizedForecastSlot[];
    }
  | {
      providerId: string;
      ok: false;
      error: string;
    };

/** 依 Provider 預設值建立執行期設定 */
export function createDefaultProviderConfig(
  provider: WeatherProvider,
  overrides: Partial<Omit<ProviderConfig, 'providerId'>> = {},
): ProviderConfig {
  return {
    providerId: provider.id,
    enabled: overrides.enabled ?? true,
    fetchIntervalMinutes: overrides.fetchIntervalMinutes ?? provider.defaultFetchIntervalMinutes,
    weight: overrides.weight ?? 1.0,
    ...(overrides.lastFetchedAt !== undefined ? { lastFetchedAt: overrides.lastFetchedAt } : {}),
    ...(overrides.lastError !== undefined ? { lastError: overrides.lastError } : {}),
  };
}
