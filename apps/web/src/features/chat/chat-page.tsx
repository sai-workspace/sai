import {
  SidebarLeftIcon,
  Robot01Icon,
  Add01Icon,
} from "@hugeicons/core-free-icons";
import { useEffect, useRef, useState } from "react";
import { Navigate, useParams } from "react-router";
import { useGateway } from "@/app/runtime";
import { MobileNavigationButton } from "@/components/mobile-navigation";
import { ErrorNotice } from "@/components/error-notice";
import { Button } from "@/components/ui/button";
import { Icon } from "@/components/ui/icon";
import { Spinner } from "@/components/ui/spinner";
import { ModalDialog } from "@/components/ui/modal-dialog";
import { useSidebarWidth } from "@/components/ui/use-sidebar-width";
import { useBots, useBotRuntimes } from "@/features/bots/bot-queries";
import { CreateBotDialog } from "@/features/bots/create-bot-dialog";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { useContacts } from "./chat-api";
import { sessionPrefix, useSharedSessions } from "./shared-sessions";
import { preferences, sortedContacts } from "./contact-state";
import type { Draft } from "./chat-composer";
import { ChatSidebar } from "./chat-sidebar";
import { ChatRoom } from "./chat-room";
import "./chat.css";

/** 【网页对话】【聊天入口】无参数，恢复设备上次选择的 Bot，首次使用提供创建入口。 */
export function ChatPage() {
  const { botId } = useParams();
  const device = useGateway().data?.deviceId;
  const key = "sai.contacts." + device;
  const t = useT();
  const [prefs, setPrefs] = useState(() => preferences(key));
  const [drawer, setDrawer] = useState(false);
  const [adding, setAdding] = useState(false);
  const [collapsed, setCollapsed] = useState(false);
  const [focused, setFocused] = useState(!document.hidden);
  const [draftIds, setDraftIds] = useState(new Set<string>());
  const drafts = useRef(new Map<string, Draft>());
  const bots = useBots(),
    contacts = useContacts(),
    runtimes = useBotRuntimes();
  const sidebar = useSidebarWidth("sai.contacts.width", 276, {
    min: 224,
    max: 384,
  });
  const list = bots.data ?? [];
  const shared = useSharedSessions();
  const sessions = shared.data ?? [];
  const session = sessions.find((row) => row.id === botId);
  const hasContacts = !!(list.length || sessions.length);
  const isSession = botId?.startsWith(sessionPrefix);
  const bot =
    list.find((b) => b.id === botId) ??
    list.find((b) => `bot_${b.id}` === botId);
  const current = bot?.id;
  const runtime = current ? runtimes.data?.get(current) : undefined;
  const [visibleBot, setVisibleBot] = useState<string>();
  useEffect(() => {
    const update = () => setFocused(!document.hidden);
    document.addEventListener("visibilitychange", update);
    return () => document.removeEventListener("visibilitychange", update);
  }, []);
  useEffect(() => {
    // 1. 只在消息实际可见并且时间线位于底部时推进已读位置
    setPrefs((prev) => {
      const read = { ...prev.read };
      let changed = false;
      for (const [id, summary] of contacts.data ?? []) {
        if (
          read[id] === undefined ||
          (focused &&
            visibleBot === id &&
            current === id &&
            !drawer &&
            read[id] !== summary.received)
        ) {
          read[id] = summary.received;
          changed = true;
        }
      }
      if (!changed && (!current || current === prev.current)) return prev;
      return { ...prev, current: current ?? prev.current, read };
    });
  }, [contacts.data, current, focused, drawer, visibleBot]);
  useEffect(() => {
    try {
      localStorage.setItem(key, JSON.stringify(prefs));
    } catch {}
  }, [key, prefs]);
  /** 【网页对话】【草稿】按机器人编号暂存编辑内容，只有草稿的有无发生变化时更新列表。 */
  function save(id: string, draft: Draft) {
    const exists = drafts.current.has(id);
    const filled = !!draft.text || draft.images.length > 0;
    if (filled) drafts.current.set(id, draft);
    else drafts.current.delete(id);
    if (exists !== filled) setDraftIds(new Set(drafts.current.keys()));
  }
  /** 【网页对话】【置顶】接收联系人编号，切换该联系人在当前设备上的置顶状态。 */
  function pin(id: string) {
    setPrefs((p) => ({
      ...p,
      pinned: p.pinned.includes(id)
        ? p.pinned.filter((i) => i !== id)
        : [id, ...p.pinned],
    }));
  }
  const add = () => {
    setDrawer(false);
    setAdding(true);
  };
  const loading =
    bots.isPending || (list.length > 0 && !bot && contacts.isPending);
  if (!loading && !list.length && !botId && sessions[0]) {
    return <Navigate replace to={`/chat/${encodeURIComponent(sessions[0].id)}`} />;
  }
  if (!isSession && !loading && list.length && (!botId || botId !== current)) {
    const target =
      current ??
      list.find((b) => b.id === prefs.current)?.id ??
      sortedContacts(list, contacts.data ?? new Map(), prefs.pinned)[0]!.id;
    return <Navigate replace to={`/chat/${encodeURIComponent(target)}`} />;
  }
  const side = (
    <ChatSidebar
      bots={list}
      sessions={sessions}
      prefs={prefs}
      drafts={draftIds}
      add={add}
      pin={pin}
      onOpen={() => setDrawer(false)}
    />
  );
  const nav = (
    <>
      <MobileNavigationButton />
      {hasContacts && (
        <>
          <Button
            tone="ghost"
            size="icon"
            className="md:hidden"
            aria-label={t(m.openHistory)}
            onClick={() => setDrawer(true)}
          >
            <Icon icon={Robot01Icon} size={18} />
          </Button>
          <Button
            tone="ghost"
            size="icon"
            className="max-md:hidden!"
            aria-label={t(collapsed ? m.expand : m.collapse)}
            onClick={() => setCollapsed(!collapsed)}
          >
            <Icon icon={SidebarLeftIcon} size={18} />
          </Button>
        </>
      )}
    </>
  );
  return (
    <div className="flex min-h-0 min-w-0 flex-1">
      {hasContacts && !collapsed && (
        <aside
          ref={sidebar.styleRef}
          style={sidebar.style}
          className="relative hidden w-(--sidebar-width) max-w-[36vw] shrink-0 bg-app-sidebar md:block"
        >
          {side}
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
          <div className="h-[min(68dvh,34rem)]">{side}</div>
        </ModalDialog>
      )}
      {adding && <CreateBotDialog close={() => setAdding(false)} />}
      {session ? (
        <ChatRoom
          key={session.id}
          bot={session}
          nav={nav}
          initial={drafts.current.get(session.id)}
          save={save}
          onVisible={setVisibleBot}
        />
      ) : runtimes.isError && !runtime && bot ? (
        <ErrorNotice error={runtimes.error} retry={runtimes.refetch} />
      ) : bot ? (
        <ChatRoom
          key={bot.id}
          bot={bot}
          runtime={runtime}
          nav={nav}
          initial={drafts.current.get(bot.id)}
          save={save}
          onVisible={setVisibleBot}
        />
      ) : (
        <section className="flex min-w-0 flex-1 flex-col bg-app-surface">
          <header className="flex h-(--app-header-height) items-center gap-2 border-b border-app-border px-3">
            {nav}
            <h1 className="text-sm font-semibold">{t(m.chat)}</h1>
          </header>
          <div className="flex flex-1 flex-col items-center justify-center gap-3 px-5 pb-12 text-center">
            {loading || shared.isPending ? (
              <Spinner />
            ) : shared.isError ? (
              <ErrorNotice error={shared.error} retry={shared.refetch} />
            ) : isSession ? (
              <p className="text-sm text-app-muted">{t(m.sessionUnavailable)}</p>
            ) : bots.isError ? (
              <ErrorNotice error={bots.error} retry={bots.refetch} />
            ) : (
              <>
                <div className="grid size-11 place-items-center rounded-2xl bg-app-surface-soft">
                  <Icon icon={Robot01Icon} size={24} />
                </div>
                <h2 className="text-base font-semibold sm:text-lg">
                  {t(m.emptyChat)}
                </h2>
                <p className="text-sm text-app-muted">{t(m.emptyHint)}</p>
                <Button tone="primary" onClick={add}>
                  <Icon icon={Add01Icon} />
                  {t(m.addBot)}
                </Button>
              </>
            )}
          </div>
        </section>
      )}
    </div>
  );
}
