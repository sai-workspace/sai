import { useTranslation } from "@/i18n/use-translation";
import { formatLocale } from "@/i18n/language";
import { formatDateTime, formatUpdatedAt } from "./date-format";

/** 根据时间戳返回本地时间和相对时间，无法解析时保留会话提供的原文。 */
export function useTimeSince(value: string) {
  const translation = useTranslation();
  if (!Number.isFinite(Date.parse(value))) return { label: value, full: value };
  return {
    label: formatUpdatedAt(value, Date.now(), translation),
    full: formatDateTime(value, undefined, formatLocale(translation.language)),
  };
}
