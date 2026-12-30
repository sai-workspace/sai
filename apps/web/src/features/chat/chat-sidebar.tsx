import {
  Add01Icon,
  PinIcon,
  Robot01Icon,
  Search01Icon,
} from "@hugeicons/core-free-icons";
import { useEffect, useState } from "react";
import { NavLink } from "react-router";
import { ErrorNotice } from "@/components/error-notice";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Icon } from "@/components/ui/icon";
import { Spinner } from "@/components/ui/spinner";
import { useBotRuntimes } from "@/features/bots/bot-queries";
import type { BotConfig } from "@/features/bots/bot-types";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { cn } from "@/lib/cn";
import { useContacts } from "./chat-api";
import { SharedSessions, type SharedSession } from "./shared-sessions";
import {
  previewText,
  sortedContacts,
  unread,
  type Preferences,
} from "./contact-state";

/** 【网页对话】【联系人】接收机器人、阅读记录与导航操作，按置顶和消息时间显示联系人。 */
export function ChatSidebar({
  bots,
  sessions,
  prefs,
  onOpen,
  add,
  pin,
  drafts,
}: {
  bots: BotConfig[];
  sessions: SharedSession[];
  prefs: Preferences;
  onOpen: () => void;
  add: () => void;
  pin: (id: string) => void;
  drafts: Set<string>;
}) {
  const t = useT();
  const [query, setQuery] = useState("");
  const [term, setTerm] = useState("");
  useEffect(() => {
    const timer = window.setTimeout(() => setTerm(query.trim()), 220);
    return () => clearTimeout(timer);
  }, [query]);
  const contacts = useContacts(term);
  const runtime = useBotRuntimes();
  const visible = sortedContacts(
    bots,
    contacts.data ?? new Map(),
    prefs.pinned,
    term,
  );
  return (
    <div className="flex h-full min-h-0 flex-col gap-3 px-3 pb-3">
      <div className="flex h-(--app-header-height) shrink-0 items-center justify-between px-1">
        <h2 className="font-semibold">{t(m.chat)}</h2>
        <Button
          size="compactIcon"
          tone="ghost"
          aria-label={t(m.addBot)}
          title={t(m.addBot)}
          onClick={add}
        >
          <Icon icon={Add01Icon} size={19} />
        </Button>
      </div>
      <Field
        label={t(m.contactSearch)}
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        placeholder={t(m.contactSearch)}
        suffix={<Icon icon={Search01Icon} className="text-app-muted" />}
        className="-mt-2 [&>label]:sr-only [&_span]:pointer-events-none"
        inputClassName="!min-h-9 !rounded-lg !border-transparent !bg-card/80 !text-xs"
      />
      <nav
        aria-label={t(m.openHistory)}
        className="flex min-h-0 flex-1 flex-col gap-1 overflow-y-auto px-0.5"
      >
        <SharedSessions sessions={sessions} term={term} drafts={drafts} onOpen={onOpen} />
        {!!sessions.length && !!visible.length && (
          <h3 className="px-2 pt-2 text-xs font-medium text-app-muted">{t(m.bots)}</h3>
        )}
        {contacts.isError && (
          <ErrorNotice error={contacts.error} retry={contacts.refetch} />
        )}
        {visible.map((bot) => {
          const id = bot.id;
          const contact = contacts.data?.get(id);
          const status = runtime.data?.get(id);
          const pinned = prefs.pinned.includes(id);
          const count = unread(contact?.received ?? 0, prefs.read[id]);
          const label = t(pinned ? m.unpinChat : m.pinChat);
          const progress = !!status?.pending_approvals
            ? t(m.pending)
            : contact?.running
              ? t(m.working)
              : null;
          return (
            <div key={id} className="group relative shrink-0">
              <NavLink
                to={`/chat/${encodeURIComponent(id)}`}
                onClick={onOpen}
                aria-label={bot.name}
                className={({ isActive }) =>
                  cn(
                    "flex items-center gap-2.5 rounded-xl py-2.5 pl-2 pr-7 hover:bg-app-hover",
                    isActive && "bg-card shadow-sm",
                  )
                }
              >
                <span className="relative grid size-9 shrink-0 place-items-center rounded-xl bg-muted text-app-body">
                  <Icon icon={Robot01Icon} size={20} />
                  <span
                    className={cn(
                      "absolute -right-0.5 -bottom-0.5 size-2.5 rounded-full ring-2 ring-card",
                      status?.online ? "bg-lake-500" : "bg-app-border-strong",
                    )}
                  />
                </span>
                <span className="min-w-0 flex-1">
                  <span className="flex items-center gap-1">
                    <span className="flex-1 truncate text-sm font-medium">
                      {bot.name || id}
                    </span>
                    {contact?.running && <Spinner size={12} />}
                    {count > 0 && (
                      <span
                        aria-label={t(m.unreadCount, { count })}
                        className="rounded-full bg-app-info px-1.5 text-[0.6875rem] text-white"
                      >
                        {count > 99 ? "99+" : count}
                      </span>
                    )}
                  </span>
                  <span className="mt-0.5 block truncate text-xs text-app-muted">
                    {drafts.has(id) && (
                      <span className="mr-1 text-app-warning">
                        [{t(m.draftLabel)}]
                      </span>
                    )}
                    {previewText(
                      contact?.matched ||
                        progress ||
                        contact?.preview ||
                        bot.description ||
                        t(status?.online ? m.online : m.offline),
                    )}
                  </span>
                </span>
              </NavLink>
              <Button
                tone="ghost"
                size="compactIcon"
                aria-label={label}
                title={label}
                aria-pressed={pinned}
                onClick={() => pin(id)}
                className={cn(
                  "absolute! right-0 top-1.5 text-app-muted",
                  !pinned &&
                    "md:opacity-0 md:group-hover:opacity-100 md:focus-visible:opacity-100",
                )}
              >
                <Icon icon={PinIcon} size={13} />
              </Button>
            </div>
          );
        })}
        {!visible.length && !sessions.length && (
          <p className="p-2 text-xs text-app-muted">
            {t(contacts.isPending ? m.loading : term ? m.noResults : m.noBots)}
          </p>
        )}
      </nav>
    </div>
  );
}
