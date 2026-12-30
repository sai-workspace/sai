import { useQuery } from "@tanstack/react-query";
import { NavLink } from "react-router";
import { BubbleChatIcon } from "@hugeicons/core-free-icons";
import { poll } from "@/app/query-client";
import { Icon } from "@/components/ui/icon";
import { Spinner } from "@/components/ui/spinner";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { getList } from "@/lib/api/http";
import { cn } from "@/lib/cn";

interface Overview {
  sessionId: string;
  title: string;
  cwd: string;
  backend: string;
  hostKind?: string;
  live: boolean;
  state: string;
  pendingDecisions: number;
}

export const sessionPrefix = "session:";

/** 【网页对话】【共享目录】无参数，只返回当前服务内已加载的普通会话，不创建会话或启动 Bot。 */
export function useSharedSessions() {
  return useQuery({
    queryKey: ["shared-sessions"],
    queryFn: ({ signal }) => getList<Overview>("sessions", "sessions", signal),
    refetchInterval: poll.contacts,
    select: (rows) => rows.filter((s) => s.live && s.hostKind === "app-server" && s.sessionId)
      .map((s) => ({
        ...s,
        id: sessionPrefix + s.sessionId,
        name: s.title || s.sessionId,
        description: `${s.backend} · ${s.cwd}`,
      })),
  });
}

export type SharedSession = NonNullable<ReturnType<typeof useSharedSessions>["data"]>[number];

/** 【网页对话】【会话列表】根据目录、搜索词和草稿编号显示共享会话，选择时通知上层收起移动端侧栏。 */
export function SharedSessions({ sessions, term, drafts, onOpen }: {
  sessions: SharedSession[];
  term: string;
  drafts: Set<string>;
  onOpen: () => void;
}) {
  const t = useT();
  const rows = sessions.filter((s) =>
    `${s.name} ${s.description} ${s.sessionId}`.toLowerCase().includes(term.toLowerCase()),
  );
  if (!rows.length) return null;
  return (
    <>
      <h3 className="px-2 pt-1 text-xs font-medium text-app-muted">{t(m.sharedSessions)}</h3>
      {rows.map((row) => (
        <NavLink
          key={row.id}
          to={`/chat/${encodeURIComponent(row.id)}`}
          title={`${row.name}\n${row.description}\n${row.sessionId}`}
          onClick={onOpen}
          className={({ isActive }) => cn(
            "flex shrink-0 items-center gap-2.5 rounded-xl px-2 py-2 hover:bg-app-hover",
            isActive && "bg-card shadow-sm",
          )}
        >
          <Icon icon={BubbleChatIcon} size={17} className="shrink-0 text-app-muted" />
          <span className="min-w-0 flex-1">
            <span className="block truncate text-sm font-medium">{row.name}</span>
            <span className="mt-0.5 block truncate text-xs text-app-muted">
              {drafts.has(row.id) && <span className="mr-1 text-app-warning">[{t(m.draftLabel)}]</span>}
              {row.description}
            </span>
          </span>
          {row.pendingDecisions > 0 ? (
            <span className="shrink-0 text-xs text-app-warning">{t(m.pending)}</span>
          ) : row.state === "running" ? <Spinner size={12} /> : null}
        </NavLink>
      ))}
    </>
  );
}
