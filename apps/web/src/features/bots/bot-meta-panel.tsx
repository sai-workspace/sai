import { InboxIcon } from "@hugeicons/core-free-icons";
import { Link } from "react-router";
import { Icon } from "@/components/ui/icon";
import { buttonClassName } from "@/components/ui/button";
import { commonMessages as m } from "@/i18n/messages";
import { useTranslation } from "@/i18n/use-translation";
import { formatLocale } from "@/i18n/language";
import { formatDateTime } from "@/lib/date-format";
import { BotStatusPill } from "./bot-status-pill";
import type { BotConfig, BotRuntimeStatus } from "./bot-types";

/** 根据档案和运行信息返回角色、模型、活跃进程数和收件箱入口。 */
export function BotMetaPanel({
  bot,
  runtime,
  known,
}: {
  bot: BotConfig;
  runtime?: BotRuntimeStatus;
  known: boolean;
}) {
  const { t, language } = useTranslation();
  return (
    <section
      aria-label={t(m.profile)}
      className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-2 border-b border-app-border/70 px-4 py-3 text-xs text-app-muted md:px-6"
    >
      <BotStatusPill runtime={runtime} known={known} />
      <span>{t(bot.role_mode === "direct" ? m.direct : m.coordinator)}</span>
      <span className="max-w-[14rem] truncate">{bot.model || bot.backend}</span>
      {runtime && (
        <span className="hidden lg:inline">
          {t(m.started)}{" "}
          {formatDateTime(
            runtime.started_at,
            undefined,
            formatLocale(language),
          )}
        </span>
      )}
      {known && (
        <span>
          {t(m.activeWorkers)} {runtime?.active_workers ?? 0} /{" "}
          {bot.max_concurrent_workers}
        </span>
      )}
      <Link
        to={`/inbox?bot_id=${encodeURIComponent(bot.id)}`}
        className={buttonClassName({
          size: "compact",
          tone: "ghost",
          className: "ml-auto",
        })}
      >
        <Icon icon={InboxIcon} size={14} />
        {t(m.inbox)}
        {runtime && <span>{runtime.pending_approvals}</span>}
      </Link>
    </section>
  );
}
