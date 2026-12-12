import {
  BubbleChatQuestionIcon,
  Flag01Icon,
  Idea01Icon,
  Shield01Icon,
} from "@hugeicons/core-free-icons";
import { Link } from "react-router";
import { Icon } from "@/components/ui/icon";
import { StatusPill } from "@/components/ui/status-pill";
import { commonMessages as m } from "@/i18n/messages";
import { formatLocale } from "@/i18n/language";
import { useTranslation } from "@/i18n/use-translation";
import { useTimeSince } from "@/lib/time-since";
import { formatDateTime } from "@/lib/date-format";
import { InboxApprovalActions } from "./inbox-approval-actions";
import { InboxKindApproval } from "./inbox-kind-approval";
import { InboxKindGoalBlocked } from "./inbox-kind-goal-blocked";
import { InboxKindQuestion } from "./inbox-kind-question";
import { InboxKindSuggestion } from "./inbox-kind-suggestion";
import type { NeedsYouItem } from "./inbox-types";

const icons = {
  approval: Shield01Icon,
  egress_approval: Shield01Icon,
  question: BubbleChatQuestionIcon,
  suggestion: Idea01Icon,
  goal_blocked: Flag01Icon,
};

/** 接收待办记录，返回来源、时限和对应类型的详情与可用操作。 */
export function InboxItem({ item }: { item: NeedsYouItem }) {
  const { t, language } = useTranslation();
  const { payload } = item;
  const created = useTimeSince(item.created_at);
  const kind = payload.kind;
  return (
    <article className="flex gap-3 border-b border-app-border/80 py-4 last:border-none sm:gap-4">
      <span className="grid size-8 shrink-0 place-items-center rounded-xl bg-muted text-app-muted">
        <Icon icon={icons[kind]} size={18} />
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-app-muted">
          <Link
            to={`/bots/${encodeURIComponent(item.bot_id)}`}
            className="font-medium text-app-ink hover:underline"
          >
            {item.bot_name}
          </Link>
          <StatusPill
            tone={
              kind === "goal_blocked"
                ? "danger"
                : kind.endsWith("approval")
                  ? "warning"
                  : "info"
            }
          >
            {t(m[kind])}
          </StatusPill>
          <time
            className="ml-auto"
            dateTime={item.created_at}
            title={created.full}
          >
            {created.label}
          </time>
        </div>
        <h2 className="mt-2 text-sm font-semibold">{item.title}</h2>
        {item.detail && (
          <p className="mt-1 whitespace-pre-wrap wrap-anywhere text-sm text-app-body">
            {item.detail}
          </p>
        )}
        <div className="mt-2 text-xs leading-relaxed text-app-muted empty:hidden">
          {kind === "approval" || kind === "egress_approval" ? (
            item.approval_scopes?.length ? (
              <InboxApprovalActions id={item.id} scopes={item.approval_scopes} />
            ) : (
              <InboxKindApproval payload={payload} />
            )
          ) : kind === "question" ? (
            <InboxKindQuestion payload={payload} />
          ) : kind === "suggestion" ? (
            <InboxKindSuggestion payload={payload} />
          ) : (
            <InboxKindGoalBlocked payload={payload} />
          )}
        </div>
        {item.expires_at && (
          <p className="mt-2 text-xs text-app-warning">
            {t(m.expires, {
              time: formatDateTime(
                item.expires_at,
                undefined,
                formatLocale(language),
              ),
            })}
          </p>
        )}
      </div>
    </article>
  );
}
