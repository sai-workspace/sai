import { commonMessages } from "@/i18n/messages";
import { formatLocale, type Translation } from "@/i18n/language";

export const APP_LOCALE = "en-US";

/** 根据格式选项和地区返回日期时间格式化器。 */
export function dateTimeFormat(
  options?: Intl.DateTimeFormatOptions,
  locale: string = APP_LOCALE,
): Intl.DateTimeFormat {
  return new Intl.DateTimeFormat(locale, options);
}

/** 按指定选项和地区返回本地化时间文本。 */
export function formatDateTime(
  value: Date | string | number,
  options: Intl.DateTimeFormatOptions = {
    dateStyle: "medium",
    timeStyle: "short",
  },
  locale?: string,
): string {
  return dateTimeFormat(options, locale).format(new Date(value));
}

/** 根据日期返回浏览器本地时区的年月日键。 */
export function dayKey(value: Date): string {
  const parts = dateTimeFormat({
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
  }).formatToParts(value);
  const part = (type: string) =>
    parts.find((item) => item.type === type)?.value ?? "";
  return `${part("year")}-${part("month")}-${part("day")}`;
}

const relativeFormatters = new Map<string, Intl.RelativeTimeFormat>();

/** 根据语言地区返回可复用的相对时间格式化器。 */
function relativeFormatter(locale: string) {
  let formatter = relativeFormatters.get(locale);
  if (!formatter) {
    formatter = new Intl.RelativeTimeFormat(locale, { numeric: "auto" });
    relativeFormatters.set(locale, formatter);
  }
  return formatter;
}

const relativeUnits = [
  ["day", 86_400_000],
  ["hour", 3_600_000],
  ["minute", 60_000],
] as const;
const RELATIVE_WINDOW_MS = 7 * 86_400_000;

/** 根据更新时间、当前时刻及翻译快照返回相对时间或日期。 */
export function formatUpdatedAt(
  value: Date | string | number,
  now = Date.now(),
  translation?: Translation,
): string {
  const time = new Date(value).getTime();
  if (!Number.isFinite(time)) return "—";
  const locale = translation ? formatLocale(translation.language) : APP_LOCALE;
  const elapsed = Math.max(0, now - time);
  if (elapsed < 60_000)
    return translation ? translation.t(commonMessages.justNow) : "just now";
  if (elapsed < RELATIVE_WINDOW_MS) {
    const [unit, size] = relativeUnits.find(([, size]) => elapsed >= size)!;
    return relativeFormatter(locale).format(-Math.floor(elapsed / size), unit);
  }
  const sameYear = new Date(time).getFullYear() === new Date(now).getFullYear();
  return dateTimeFormat(
    {
      day: "numeric",
      month: "short",
      ...(sameYear ? {} : { year: "numeric" }),
    },
    locale,
  ).format(time);
}
