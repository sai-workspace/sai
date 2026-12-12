import {
  Database01Icon,
  Search01Icon,
  TaskDaily01Icon,
} from "@hugeicons/core-free-icons";
import { Link } from "react-router";
import { Icon } from "@/components/ui/icon";
import { StatusPill } from "@/components/ui/status-pill";
import { commonMessages as m } from "@/i18n/messages";
import { formatLocale } from "@/i18n/language";
import { useTranslation } from "@/i18n/use-translation";
import { formatDateTime } from "@/lib/date-format";
import type { UpNextItem } from "./up-next-types";

const icons = {
  routine: TaskDaily01Icon,
  look_around: Search01Icon,
  memory_upkeep: Database01Icon,
};

/** 接收单条计划，返回本地触发时间、任务类型、机器人及补执行状态。 */
export function UpNextRow({ item }: { item: UpNextItem }) {
  const { language, t } = useTranslation();
  return (
    <li className="flex items-center gap-3 border-b border-app-border/70 py-3 last:border-none sm:gap-5">
      <time
        dateTime={item.next_fire_at}
        className="w-12 shrink-0 text-sm font-medium tabular-nums"
      >
        {formatDateTime(
          item.next_fire_at,
          { hour: "2-digit", minute: "2-digit", hourCycle: "h23" },
          formatLocale(language),
        )}
      </time>
      <Icon
        icon={icons[item.kind]}
        size={18}
        className="hidden shrink-0 text-app-muted sm:block"
      />
      <div className="min-w-0 flex-1">
        <h3 className="font-medium">{item.title}</h3>
        <div className="mt-1 flex flex-wrap items-center gap-x-3 text-xs text-app-muted">
          <Link
            to={`/bots/${encodeURIComponent(item.bot_id)}`}
            className="hover:underline"
          >
            {item.bot_name}
          </Link>
          <span>{t(m[item.kind])}</span>
        </div>
      </div>
      {item.catch_up_due && (
        <StatusPill tone="warning">{t(m.catchUp)}</StatusPill>
      )}
    </li>
  );
}
