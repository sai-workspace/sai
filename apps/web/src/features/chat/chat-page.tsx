import {
  Add01Icon,
  HistoryIcon,
  SidebarLeftIcon,
} from "@hugeicons/core-free-icons";
import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { Link, useNavigate, useParams } from "react-router";
import { MobileNavigationButton } from "@/components/mobile-navigation";
import { Button, buttonClassName } from "@/components/ui/button";
import { Icon } from "@/components/ui/icon";
import { ModalDialog } from "@/components/ui/modal-dialog";
import { useSidebarWidth } from "@/components/ui/use-sidebar-width";
import { useBots, useBotRuntimes } from "@/features/bots/bot-queries";
import { ConnectionBanner } from "@/features/connection/connection-banner";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { BotChatButton } from "./bot-chat-button";
import { createSession } from "./chat-api";
import { ChatComposer, type Draft } from "./chat-composer";
import { ChatDecisions } from "./chat-decisions";
import { ChatSidebar } from "./chat-sidebar";
import { ChatTimeline } from "./chat-timeline";
import { useChatStream } from "./use-chat-stream";
import "./chat.css";

type Drafts = Map<string, Draft>;

/** 【网页对话】【工作台】无参数，按宽度选择会话侧栏或弹窗，切换对话时隔离编辑内容与连接。 */
export function ChatPage() {
  const { sessionId } = useParams();
  const [drawer, setDrawer] = useState(false);
  const [collapsed, setCollapsed] = useState(false);
  const drafts = useRef<Drafts>(new Map());
  const sidebar = useSidebarWidth("sai.chat.sidebar", 264, {
    min: 214,
    max: 384,
  });
  const t = useT();
  const conversations = (
    <ChatSidebar sessionId={sessionId} onOpen={() => setDrawer(false)} />
  );
  return (
    <div className="flex min-h-0 flex-1">
      {!collapsed && (
        <aside
          ref={sidebar.styleRef}
          style={sidebar.style}
          className="relative hidden w-(--sidebar-width) max-w-[36vw] shrink-0 bg-app-sidebar md:block"
        >
          {conversations}
          <div {...sidebar.handleProps} />
        </aside>
      )}
      {drawer && (
        <ModalDialog
          size="sm"
          title={t(m.openHistory)}
          closeOnBackdrop
          onClose={() => setDrawer(false)}
        >
          <div className="h-[min(68dvh,34rem)]">{conversations}</div>
        </ModalDialog>
      )}
      <ChatRoom
        key={sessionId ?? ""}
        sessionId={sessionId}
        drafts={drafts.current}
        collapsed={collapsed}
        toggle={() => setCollapsed(!collapsed)}
        history={() => setDrawer(true)}
      />
    </div>
  );
}

/** 【网页对话】【会话内容】根据会话标识、草稿及导航操作构建消息流和固定输入区。 */
function ChatRoom({
  sessionId,
  drafts,
  collapsed,
  toggle,
  history,
}: {
  sessionId?: string;
  drafts: Drafts;
  collapsed: boolean;
  toggle: () => void;
  history: () => void;
}) {
  const t = useT();
  const navigate = useNavigate();
  const client = useQueryClient();
  const { snapshot, phase, send, reconnect } = useChatStream(sessionId);
  const bots = useBots();
  const runtime = useBotRuntimes();
  const bot = bots.data?.find(
    (bot) =>
      sessionId === (runtime.data?.get(bot.id)?.session_id || `bot_${bot.id}`),
  );
  const offline = bot && runtime.data?.get(bot.id)?.online === false;
  const title =
    bot?.name || snapshot?.title || (sessionId ? t(m.chat) : t(m.newChat));
  const [draft, setDraft] = useState<Draft>(
    () => drafts.get(sessionId ?? "") ?? { text: "", images: [] },
  );
  const [creating, setCreating] = useState(false);
  const [error, setError] = useState("");
  const active = useRef(true);
  useEffect(() => {
    active.current = true;
    // 【网页对话】【草稿隔离】切走后再回来只能恢复草稿，不在新连接中自动发送
    if (sessionId && drafts.get(sessionId)?.autoSend) {
      const pending = drafts.get(sessionId)!;
      drafts.set(sessionId, { ...pending, autoSend: false });
    }
    return () => {
      active.current = false;
    };
  }, [drafts, sessionId]);
  /** 【网页对话】【暂存输入】接收当前会话的编辑内容，仅在页面内保存，无返回值。 */
  function update(value: Draft) {
    if (value.text || value.images.length) drafts.set(sessionId ?? "", value);
    else drafts.delete(sessionId ?? "");
    setDraft(value);
  }
  /** 【网页对话】【首条消息】按选择的工作区和后端创建会话，连接成功后再发送当前草稿。 */
  async function create(cwd?: string, backend?: string) {
    if (creating) return;
    setCreating(true);
    setError("");
    try {
      const session = await createSession(cwd, backend);
      void client.invalidateQueries({ queryKey: ["sessions"] });
      if (!active.current) return;
      drafts.set(session.sessionId, { ...draft, autoSend: true });
      drafts.delete("");
      await navigate(`/chat/${encodeURIComponent(session.sessionId)}`, {
        replace: true,
      });
    } catch (e) {
      setError(e instanceof Error ? e.message : t(m.sendFailed));
      setCreating(false);
    }
  }
  return (
    <section className="flex min-h-0 min-w-0 flex-1 flex-col bg-app-surface">
      <header className="flex h-(--app-header-height) shrink-0 items-center gap-1 border-b border-app-border px-2 sm:gap-2 sm:px-4">
        <MobileNavigationButton />
        <Button
          tone="ghost"
          size="icon"
          className="md:hidden"
          aria-label={t(m.openHistory)}
          onClick={history}
        >
          <Icon icon={HistoryIcon} size={18} />
        </Button>
        <Button
          tone="ghost"
          size="icon"
          className="max-md:hidden!"
          aria-label={t(collapsed ? m.expand : m.collapse)}
          onClick={toggle}
        >
          <Icon icon={SidebarLeftIcon} size={18} />
        </Button>
        <h1
          title={title}
          className="min-w-0 flex-1 truncate text-sm font-semibold"
        >
          {title}
        </h1>
        {bot && (
          <Link
            to={`/bots/${encodeURIComponent(bot.id)}`}
            className="text-xs text-app-muted hover:text-app-ink"
          >
            {t(m.profile)}
          </Link>
        )}
        <ConnectionBanner />
        <Link
          to="/chat"
          className={buttonClassName({
            tone: "ghost",
            size: "icon",
            className: collapsed ? "" : "md:hidden",
          })}
          aria-label={t(m.newChat)}
        >
          <Icon icon={Add01Icon} size={18} />
        </Link>
      </header>
      {sessionId && !snapshot && phase === "offline" ? (
        <div className="flex-1" />
      ) : (
        <ChatTimeline
          snapshot={snapshot}
          opening={!!sessionId && !snapshot}
          onPrompt={(text) => {
            if (!creating)
              update({
                ...draft,
                text: draft.text ? draft.text + "\n" + text : text,
              });
          }}
        />
      )}
      <div className="chat-width shrink-0 pb-[max(1rem,env(safe-area-inset-bottom))] pt-1">
        {sessionId && phase !== "ready" && (
          <div
            role="status"
            className="mb-2 flex items-center gap-2 text-xs text-app-muted"
          >
            {t(
              phase === "offline"
                ? m.disconnected
                : phase === "retrying"
                  ? m.reconnecting
                  : m.loading,
            )}
            {phase === "offline" && (
              <Button size="compact" onClick={reconnect}>
                {t(m.retryConnection)}
              </Button>
            )}
          </div>
        )}
        {offline && (
          <div className="mb-2 flex items-center justify-between gap-2 text-sm">
            <span>{t(m.botOffline)}</span>
            <BotChatButton bot={bot} onOpen={reconnect} />
          </div>
        )}
        {error && (
          <p
            role="alert"
            className="mb-2 wrap-anywhere text-sm text-app-danger"
          >
            {error}
          </p>
        )}
        {snapshot && (
          <ChatDecisions
            snapshot={snapshot}
            send={send}
            disabled={phase !== "ready"}
          />
        )}
        <ChatComposer
          draft={draft}
          update={update}
          send={send}
          snapshot={snapshot}
          create={create}
          isNew={!sessionId}
          creating={creating}
          disabled={!!offline || (!!sessionId && phase !== "ready")}
        />
      </div>
    </section>
  );
}
