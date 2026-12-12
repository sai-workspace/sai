import { StatusPill } from "@/components/ui/status-pill";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import type { BotRuntimeStatus } from "./bot-types";

/** 接收运行记录及加载状态，返回在线、暂停、离线或未知徽标。 */
export function BotStatusPill({
  runtime,
  known,
}: {
  runtime?: BotRuntimeStatus;
  known: boolean;
}) {
  const t = useT();
  if (!known) return <StatusPill>{t(m.unknown)}</StatusPill>;
  if (runtime?.paused)
    return <StatusPill tone="warning">{t(m.paused)}</StatusPill>;
  if (runtime?.online)
    return <StatusPill tone="success">{t(m.online)}</StatusPill>;
  return <StatusPill>{t(m.offline)}</StatusPill>;
}
