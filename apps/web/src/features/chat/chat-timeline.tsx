import {
  ArrowDown02Icon,
  ArrowDown01Icon,
  ArrowRight01Icon,
  CodeIcon,
  Copy01Icon,
  FileSearchIcon,
  Folder01Icon,
  SparklesIcon,
  Tick02Icon,
} from "@hugeicons/core-free-icons";
import { memo, useLayoutEffect, useRef, useState } from "react";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { BrandMark } from "@/components/ui/brand-mark";
import { Button } from "@/components/ui/button";
import { Icon } from "@/components/ui/icon";
import { Spinner } from "@/components/ui/spinner";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { cn } from "@/lib/cn";
import type { ChatSnapshot, Message } from "./chat-types";

/** 【网页对话】【复制消息】接收正文 text，返回复制按钮及操作结果。 */
function CopyMessage({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  const [failed, setFailed] = useState(false);
  const t = useT();
  return (
    <>
      <Button
        size="compactIcon"
        tone="ghost"
        aria-label={t(copied ? m.copied : m.copy)}
        title={t(copied ? m.copied : m.copy)}
        className="text-app-muted opacity-70 transition-opacity md:opacity-0 md:group-hover:opacity-100 md:focus-visible:opacity-100"
        onClick={async () => {
          setFailed(false);
          try {
            await navigator.clipboard.writeText(text);
            setCopied(true);
            setTimeout(() => setCopied(false), 1600);
          } catch {
            setFailed(true);
            setTimeout(() => setFailed(false), 2500);
          }
        }}
      >
        <Icon icon={copied ? Tick02Icon : Copy01Icon} size={14} />
      </Button>
      {failed && (
        <span role="status" className="text-xs text-app-muted">
          {t(m.copyFailed)}
        </span>
      )}
    </>
  );
}

/** 【网页对话】【呈现消息】接收时间线条目 item，按消息类型返回正文或可折叠的执行详情。 */
const MessageRow = memo(function MessageRow({ item }: { item: Message }) {
  const t = useT();
  const [expanded, setExpanded] = useState(false);
  switch (item.kind) {
    case "user":
      return (
        <div className="group flex items-center justify-end gap-2 pl-5">
          <CopyMessage text={item.text} />
          <div className="max-w-[90%] rounded-xl bg-app-ink px-3 py-2 whitespace-pre-wrap wrap-anywhere text-app-surface sm:max-w-[80%]">
            {item.text}
            {item.image_labels?.map((label, i) => (
              <div key={i} className="text-xs opacity-80">
                {label}
              </div>
            ))}
          </div>
        </div>
      );
    case "assistant":
      return (
        <article className="group flex min-w-0 items-start gap-2.5">
          <BrandMark className="mt-0.5 size-6 shrink-0" />
          <div className="min-w-0 flex-1">
            <div className="chat-markdown">
              <Markdown
                skipHtml
                remarkPlugins={[remarkGfm]}
                components={{
                  a: ({ href, children }) => (
                    <a href={href} rel="noopener noreferrer" target="_blank">
                      {children}
                    </a>
                  ),
                  img: ({ alt }) => <span>{alt}</span>,
                }}
              >
                {item.text}
              </Markdown>
            </div>
            <div className="mt-1 flex items-center gap-2 text-xs text-app-muted">
              <CopyMessage text={item.text} />
              {item.done_line}
            </div>
          </div>
        </article>
      );
    case "tool":
    case "thought": {
      const tool = item.kind === "tool";
      const body = tool
        ? item.output || JSON.stringify(item.raw_input, null, 2)
        : item.text;
      return (
        <div className="min-w-0 pl-1 text-xs text-app-muted">
          <Button
            className="max-w-full justify-start! px-1.5!"
            tone="ghost"
            size="compact"
            aria-expanded={expanded}
            onClick={() => setExpanded(!expanded)}
            disabled={!body}
          >
            <Icon icon={tool ? CodeIcon : SparklesIcon} className="shrink-0" />
            <span className="truncate">
              {tool ? item.title || item.name || t(m.tool) : t(m.thought)}
            </span>
            {tool && <span className="shrink-0">{item.status}</span>}
            {body && (
              <Icon
                icon={expanded ? ArrowDown01Icon : ArrowRight01Icon}
                size={13}
                className="shrink-0"
              />
            )}
          </Button>
          {expanded && body && (
            <pre className="mt-1 max-h-64 overflow-auto rounded-xl bg-app-surface-soft p-3 leading-5 whitespace-pre-wrap">
              {body}
            </pre>
          )}
        </div>
      );
    }
    case "notice":
      return (
        <p
          className={cn(
            "whitespace-pre-wrap wrap-anywhere text-sm",
            item.is_error ? "text-app-danger" : "text-app-muted",
          )}
        >
          {item.text}
        </p>
      );
    case "plan":
      return (
        <ol className="ml-8 space-y-1 text-sm">
          {item.items.map((step, i) => (
            <li className="flex justify-between gap-2" key={i}>
              {step.content}
              <span className="shrink-0 text-xs text-app-muted">
                {step.status}
              </span>
            </li>
          ))}
        </ol>
      );
  }
});

/** 【网页对话】【消息时间线】接收快照、连接状态和提示词回填回调，用户向上滚动时暂停自动跟随。 */
export function ChatTimeline({
  snapshot,
  opening,
  onPrompt,
}: {
  snapshot: ChatSnapshot | null;
  opening: boolean;
  onPrompt: (text: string) => void;
}) {
  const t = useT();
  const scroll = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const [away, setAway] = useState(false);
  const [limit, setLimit] = useState(60);
  const offset = useRef(0);
  const items = snapshot?.timeline ?? [];
  const running = snapshot?.state === "running";
  /** 【网页对话】【回到底部】无参数，定位到最后一条消息并恢复跟随，无返回值。 */
  function latest() {
    const node = scroll.current;
    if (node) node.scrollTop = node.scrollHeight;
    follow.current = true;
    setAway(false);
  }
  useLayoutEffect(() => {
    const node = scroll.current;
    if (!node) return;
    if (offset.current) {
      node.scrollTop += node.scrollHeight - offset.current;
      offset.current = 0;
    } else if (follow.current) latest();
  }, [snapshot, limit]);
  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      <div
        ref={scroll}
        className="min-h-0 flex-1 overflow-y-auto overscroll-contain [overflow-anchor:none]"
        onScroll={(e) => {
          const node = e.currentTarget;
          follow.current =
            node.scrollHeight - node.clientHeight - node.scrollTop < 60;
          setAway(!follow.current);
        }}
      >
        {opening ? (
          <div className="grid h-full place-items-center">
            <Spinner size={22} />
          </div>
        ) : !items.length && !running ? (
          <div className="chat-width flex min-h-full flex-col items-center justify-center gap-4 py-8">
            <BrandMark decorative className="size-10" />
            <h2 className="text-center text-base font-semibold sm:text-lg">
              {t(m.readyChat)}
            </h2>
            <div className="flex flex-wrap justify-center gap-2">
              {(
                [
                  [Folder01Icon, m.summarize, m.summarizePrompt],
                  [FileSearchIcon, m.review, m.reviewPrompt],
                  [CodeIcon, m.explain, m.explainPrompt],
                ] as const
              ).map(([icon, label, prompt]) => (
                <Button
                  key={label.id}
                  tone="secondary"
                  className="rounded-full! text-app-muted"
                  onClick={() => onPrompt(t(prompt))}
                >
                  <Icon icon={icon} size={15} />
                  {t(label)}
                </Button>
              ))}
            </div>
          </div>
        ) : (
          <div
            role="log"
            aria-label={t(m.chat)}
            className="chat-width flex min-w-0 flex-col gap-4 py-6 text-sm leading-6"
          >
            {items.length > limit && (
              <Button
                tone="ghost"
                onClick={() => {
                  offset.current = scroll.current?.scrollHeight ?? 0;
                  setLimit((n) => n + 60);
                }}
              >
                {t(m.earlier)}
              </Button>
            )}
            {items.slice(-limit).map((item) => (
              <MessageRow key={item.id} item={item} />
            ))}
            {running && (
              <span
                role="status"
                className="flex items-center gap-2 text-xs text-app-muted"
              >
                <Spinner size={14} />
                {t(m.working)}
              </span>
            )}
          </div>
        )}
      </div>
      {away && (
        <Button
          size="icon"
          tone="surface"
          className="absolute! bottom-2 left-1/2 -translate-x-1/2 rounded-full!"
          aria-label={t(m.latest)}
          onClick={latest}
        >
          <Icon icon={ArrowDown02Icon} />
        </Button>
      )}
    </div>
  );
}
