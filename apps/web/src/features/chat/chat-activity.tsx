import { SparklesIcon } from "@hugeicons/core-free-icons";
import { useEffect, useState } from "react";
import { Icon } from "@/components/ui/icon";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import type { ChatPhase } from "./chat-types";

/** 【网页对话】【单行状态】接收当前阶段，返回低干扰的状态行。仅在思考期间计时，不记录原文。 */
export function ChatActivity({ phase }: { phase: ChatPhase }) {
  const t = useT();
  const [seconds, setSeconds] = useState(0);
  useEffect(() => {
    if (phase !== "thinking") return;
    const started = performance.now();
    const timer = window.setInterval(() => {
      setSeconds(Math.floor((performance.now() - started) / 1000));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [phase]);

  return (
    <div
      role="status"
      className="flex min-w-0 items-center gap-1.5 whitespace-nowrap text-xs leading-5 text-app-muted"
    >
      <Icon
        icon={SparklesIcon}
        size={14}
        className="shrink-0 motion-safe:animate-pulse"
      />
      <span className="truncate">
        {t(phase === "thinking" ? m.chatThinking : m.working)}
      </span>
      {seconds > 0 && (
        <span aria-hidden="true" className="tabular-nums">
          · {t(m.chatSeconds, { seconds })}
        </span>
      )}
    </div>
  );
}
