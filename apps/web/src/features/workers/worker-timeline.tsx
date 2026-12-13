import {
  ArrowDown01Icon,
  CodeIcon,
  InformationCircleIcon,
  Robot01Icon,
  SparklesIcon,
  TaskDaily01Icon,
  UserIcon,
} from "@hugeicons/core-free-icons";
import { useLayoutEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/empty-state";
import { Icon } from "@/components/ui/icon";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { cn } from "@/lib/cn";
import type { TimelineItemDto } from "./worker-types";

const glyphs = {
  user: UserIcon,
  assistant: Robot01Icon,
  tool: CodeIcon,
  notice: InformationCircleIcon,
  thought: SparklesIcon,
  plan: TaskDaily01Icon,
};
const batchSize = 60;

/** 根据文本内容返回可展开的长消息，按纯文本渲染工具输出。 */
function MessageBody({ text }: { text: string }) {
  const [expanded, setExpanded] = useState(false);
  const t = useT();
  const clipped = text.length > 1600;
  return (
    <>
      <p className="whitespace-pre-wrap [overflow-wrap:anywhere]">
        {clipped && !expanded ? text.slice(0, 1600) + "…" : text}
      </p>
      {clipped && (
        <Button
          size="compact"
          tone="ghost"
          onClick={() => setExpanded(!expanded)}
        >
          {t(expanded ? m.less : m.more)}
        </Button>
      )}
    </>
  );
}

/** 接收一条会话投影，按类型返回消息、步骤列表或工具执行摘要。 */
function TimelineRow({ item }: { item: TimelineItemDto }) {
  const t = useT();
  const kind = item.kind;
  return (
    <li className="flex items-start gap-3 py-3">
      <span
        className={cn(
          "grid size-7 shrink-0 place-items-center rounded-lg",
          kind === "notice" && item.is_error
            ? "bg-destructive/5 text-app-danger"
            : "bg-app-surface-soft text-app-muted",
        )}
      >
        <Icon icon={glyphs[kind]} size={15} />
      </span>
      <div className="min-w-0 flex-1">
        <div className="mb-1 flex flex-wrap items-center gap-2 text-xs text-app-muted">
          <span className="font-medium">{t(m[kind])}</span>
          {kind === "tool" && <span>{item.status}</span>}
          {kind === "thought" && item.elapsed_ms !== undefined && (
            <span>{item.elapsed_ms} ms</span>
          )}
        </div>
        {kind === "plan" ? (
          <ol className="space-y-1">
            {item.items.map((step, index) => (
              <li
                key={index}
                className="flex items-baseline justify-between gap-3"
              >
                <span>{step.content}</span>
                <span className="shrink-0 text-xs text-app-muted">
                  {step.status}
                </span>
              </li>
            ))}
          </ol>
        ) : kind === "tool" ? (
          <>
            <p className="font-medium">{item.title || item.name}</p>
            {typeof item.raw_input?.command === "string" &&
              !item.title.includes(item.raw_input.command) && (
                <div className="mt-1 font-mono text-xs">
                  <MessageBody text={item.raw_input.command} />
                </div>
              )}
            {item.output && (
              <div className="mt-1 rounded-lg bg-muted/60 px-3 py-2 font-mono text-xs">
                <MessageBody text={item.output} />
              </div>
            )}
          </>
        ) : (
          <>
            <MessageBody text={item.text} />
            {kind === "user" &&
              item.image_labels?.map((label, i) => (
                <p key={i} className="text-xs text-app-muted">
                  {label}
                </p>
              ))}
            {kind === "assistant" && item.done_line && (
              <p className="mt-1 text-xs text-app-muted">{item.done_line}</p>
            )}
          </>
        )}
      </div>
    </li>
  );
}

/** 【机器人】【时间线】接收完整时间线，返回按批展开且尊重用户阅读位置的对话视图。 */
export function WorkerTimeline({ timeline }: { timeline: TimelineItemDto[] }) {
  const t = useT();
  const container = useRef<HTMLDivElement>(null);
  const [following, setFollowing] = useState(true);
  const [start, setStart] = useState(() =>
    Math.max(0, timeline.length - batchSize),
  );
  const previousHeight = useRef<number | null>(null);
  const first = Math.min(start, Math.max(0, timeline.length - batchSize));

  useLayoutEffect(() => {
    const view = container.current;
    if (!view) return;
    // 1. 加载更早的内容时保持原来的阅读位置
    if (previousHeight.current !== null) {
      view.scrollTop = view.scrollHeight - previousHeight.current;
      previousHeight.current = null;
    } else if (following) {
      // 2. 只有用户停留在底部时才跟随最新输出
      view.scrollTop = view.scrollHeight;
    }
  }, [timeline, first, following]);

  if (!timeline.length) return <EmptyState label={t(m.noActivity)} />;
  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      <div
        ref={container}
        className="min-h-0 flex-1 overflow-y-auto px-4 pb-6 [overflow-anchor:none] sm:px-6"
        onScroll={({ currentTarget: view }) =>
          setFollowing(
            view.scrollHeight - view.clientHeight - view.scrollTop < 40,
          )
        }
      >
        <div className="mx-auto max-w-3xl">
          {first > 0 && (
            <div className="flex justify-center py-2">
              <Button
                tone="ghost"
                size="compact"
                onClick={() => {
                  previousHeight.current =
                    container.current?.scrollHeight ?? null;
                  setStart(Math.max(0, first - batchSize));
                }}
              >
                {t(m.earlier)}
              </Button>
            </div>
          )}
          <ol>
            {timeline.slice(first).map((item) => (
              <TimelineRow key={item.id} item={item} />
            ))}
          </ol>
        </div>
      </div>
      {!following && (
        <Button
          tone="surface"
          size="compact"
          className="!absolute bottom-4 left-1/2 -translate-x-1/2"
          onClick={() => setFollowing(true)}
        >
          <Icon icon={ArrowDown01Icon} size={14} />
          {t(m.latest)}
        </Button>
      )}
    </div>
  );
}
