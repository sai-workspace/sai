import { StatusPill } from "@/components/ui/status-pill";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import type { SessionOverviewDto } from "./session-types";

const states = {
  waiting_decision: { tone: "warning", label: m.waiting_decision },
  running: { tone: "success", label: m.running },
  idle: { tone: "neutral", label: m.idle },
  error: { tone: "danger", label: m.errorState },
} as const;

/** 根据会话状态返回对应色调的本地化徽标。 */
export function SessionStatePill({
  state,
}: {
  state: SessionOverviewDto["state"];
}) {
  const t = useT();
  const { tone, label } = states[state];
  return <StatusPill tone={tone}>{t(label)}</StatusPill>;
}
