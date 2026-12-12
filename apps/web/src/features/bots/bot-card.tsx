import { ArrowRight01Icon, Robot01Icon } from "@hugeicons/core-free-icons";
import { Link } from "react-router";
import { Icon } from "@/components/ui/icon";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { cn } from "@/lib/cn";
import { BotStatusPill } from "./bot-status-pill";
import type { BotConfig, BotRuntimeStatus } from "./bot-types";

/** 根据档案和运行状态返回可进入详情的机器人列表行。 */
export function BotCard({
  bot,
  runtime,
  known,
}: {
  bot: BotConfig;
  runtime?: BotRuntimeStatus;
  known: boolean;
}) {
  const t = useT();
  return (
    <Link
      to={`/bots/${encodeURIComponent(bot.id)}`}
      className="group flex items-center gap-3 rounded-xl px-3 py-3 hover:bg-app-hover sm:gap-4"
    >
      <span
        className={cn(
          "grid size-9 shrink-0 place-items-center rounded-xl",
          runtime?.online
            ? "bg-lake-500/10 text-lake-700"
            : "bg-muted text-app-muted",
        )}
      >
        <Icon icon={Robot01Icon} size={20} />
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2">
          <h2 className="truncate text-sm font-semibold">
            {bot.name || bot.id}
          </h2>
          <BotStatusPill known={known} runtime={runtime} />
        </div>
        <p className="mt-1 truncate text-xs text-app-muted">
          {bot.description || bot.id}
        </p>
        <p className="mt-1 flex flex-wrap gap-x-3 text-xs text-app-muted md:hidden">
          <span>{bot.backend}</span>
          {known && (
            <>
              <span>
                {t(m.workerCount, { count: runtime?.active_workers ?? 0 })}
              </span>
              <span>
                {t(m.pendingCount, { count: runtime?.pending_approvals ?? 0 })}
              </span>
            </>
          )}
        </p>
      </div>
      <span className="hidden w-32 truncate text-xs text-app-muted md:block">
        {bot.model || bot.backend}
      </span>
      <span className="hidden w-28 text-right text-xs tabular-nums md:block">
        {known ? (runtime?.active_workers ?? 0) : "—"}
      </span>
      <span
        className={cn(
          "hidden w-28 text-right text-xs tabular-nums md:block",
          !!runtime?.pending_approvals && "text-app-warning",
        )}
      >
        {known ? (runtime?.pending_approvals ?? 0) : "—"}
      </span>
      <Icon
        icon={ArrowRight01Icon}
        className="shrink-0 text-app-activity-chevron group-hover:text-app-ink"
      />
    </Link>
  );
}
