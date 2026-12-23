import { z } from 'zod';

/** Open-Meteo 逐時預報欄位 Schema（允許部分模型缺漏或回傳 null，例如 jma_seamless 無 PoP） */
export const OpenMeteoHourlySchema = z
  .object({
    time: z.array(z.string().min(1)).min(1),
    temperature_2m: z.array(z.number().nullable()),
    apparent_temperature: z.array(z.number().nullable()).optional(),
    precipitation_probability: z.array(z.number().nullable()).optional(),
    precipitation: z.array(z.number().nullable()).optional(),
    weather_code: z.array(z.number().nullable()),
  })
  .superRefine((hourly, ctx) => {
    const expectedLen = hourly.time.length;
    const arrayFields: Array<[keyof typeof hourly, readonly unknown[] | undefined]> = [
      ['temperature_2m', hourly.temperature_2m],
      ['apparent_temperature', hourly.apparent_temperature],
      ['precipitation_probability', hourly.precipitation_probability],
      ['precipitation', hourly.precipitation],
      ['weather_code', hourly.weather_code],
    ];

    for (const [field, arr] of arrayFields) {
      if (arr !== undefined && arr.length !== expectedLen) {
        ctx.addIssue({
          code: z.ZodIssueCode.custom,
          path: [field],
          message: `Open-Meteo hourly.${field} length (${arr.length}) does not match time length (${expectedLen})`,
        });
      }
    }
  });

export type OpenMeteoHourly = z.infer<typeof OpenMeteoHourlySchema>;

/** Open-Meteo /v1/forecast 成功回應 Schema */
export const OpenMeteoForecastResponseSchema = z.object({
  latitude: z.number(),
  longitude: z.number(),
  utc_offset_seconds: z.number().int().optional(),
  timezone: z.string().optional(),
  timezone_abbreviation: z.string().optional(),
  hourly: OpenMeteoHourlySchema,
});

export type OpenMeteoForecastResponse = z.infer<typeof OpenMeteoForecastResponseSchema>;

/** Open-Meteo 逐日預報欄位 Schema（供 7 日氣溫趨勢與降級回退使用） */
export const OpenMeteoDailySchema = z
  .object({
    time: z.array(z.string().min(1)).min(1),
    temperature_2m_max: z.array(z.number().nullable()),
    temperature_2m_min: z.array(z.number().nullable()),
    weather_code: z.array(z.number().nullable()).optional(),
    precipitation_probability_max: z.array(z.number().nullable()).optional(),
  })
  .superRefine((daily, ctx) => {
    const expectedLen = daily.time.length;
    const arrayFields: Array<[keyof typeof daily, readonly unknown[] | undefined]> = [
      ['temperature_2m_max', daily.temperature_2m_max],
      ['temperature_2m_min', daily.temperature_2m_min],
      ['weather_code', daily.weather_code],
      ['precipitation_probability_max', daily.precipitation_probability_max],
    ];

    for (const [field, arr] of arrayFields) {
      if (arr !== undefined && arr.length !== expectedLen) {
        ctx.addIssue({
          code: z.ZodIssueCode.custom,
          path: [field],
          message: `Open-Meteo daily.${field} length (${arr.length}) does not match time length (${expectedLen})`,
        });
      }
    }
  });

export type OpenMeteoDaily = z.infer<typeof OpenMeteoDailySchema>;

/** Open-Meteo /v1/forecast 逐日預報回應 Schema */
export const OpenMeteoDailyForecastResponseSchema = z.object({
  latitude: z.number(),
  longitude: z.number(),
  utc_offset_seconds: z.number().int().optional(),
  timezone: z.string().optional(),
  timezone_abbreviation: z.string().optional(),
  daily: OpenMeteoDailySchema,
});

export type OpenMeteoDailyForecastResponse = z.infer<typeof OpenMeteoDailyForecastResponseSchema>;

/** Open-Meteo API 錯誤回應格式（例如不支援的 model 或座標錯誤） */
export const OpenMeteoErrorResponseSchema = z.object({
  error: z.literal(true),
  reason: z.string().optional(),
});
