import { BubbleChatIcon, Robot01Icon } from "@hugeicons/core-free-icons";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "react-router";
import { Button } from "@/components/ui/button";
import { Icon } from "@/components/ui/icon";
import type { BotConfig, BotRuntimeStatus } from "@/features/bots/bot-types";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { cn } from "@/lib/cn";
import { startBot } from "./chat-api";

/** 【网页对话】【机器人入口】接收机器人档案、运行状态和显示方式，返回会话按钮。 */
export function BotChatButton({
  bot,
  runtime,
  row = false,
  active = false,
  onOpen,
}: {
  bot: BotConfig;
  runtime?: BotRuntimeStatus;
  row?: boolean;
  active?: boolean;
  onOpen?: () => void;
}) {
  const navigate = useNavigate();
  const client = useQueryClient();
  const t = useT();
  const open = useMutation({
    mutationFn: () => startBot(bot.id),
    onSuccess: (id) => {
      void client.invalidateQueries({ queryKey: ["bots", "runtime"] });
      void client.invalidateQueries({ queryKey: ["sessions"] });
      onOpen?.();
      void navigate(`/chat/${encodeURIComponent(id)}`);
    },
  });
  const label = t(runtime?.online ? m.openChat : m.startChat);
  return (
    <div className="min-w-0">
      <Button
        tone={row ? "ghost" : "primary"}
        onClick={() => open.mutate()}
        loading={open.isPending}
        title={label}
        aria-label={row ? `${label} · ${bot.name}` : label}
        className={
          row
            ? cn(
                "!h-10 w-full !justify-start !gap-2.5 !px-2 !text-sm !font-normal hover:!bg-app-hover",
                active && "!bg-card shadow-sm",
              )
            : ""
        }
      >
        {row ? (
          <>
            {!open.isPending && (
              <span className="relative grid size-6 shrink-0 place-items-center rounded-lg bg-card text-app-body shadow-outline">
                <Icon icon={Robot01Icon} />
                <span
                  className={cn(
                    "absolute -right-0.5 -bottom-0.5 size-2 rounded-full ring-2 ring-card",
                    runtime?.online ? "bg-lake-500" : "bg-app-border-strong",
                  )}
                />
              </span>
            )}
            <span className="truncate">{bot.name || bot.id}</span>
          </>
        ) : (
          <>
            <Icon icon={BubbleChatIcon} />
            {label}
          </>
        )}
      </Button>
      {open.isError && (
        <span
          role="alert"
          className="block max-w-56 truncate text-xs text-app-danger"
          title={open.error.message}
        >
          {open.error.message}
        </span>
      )}
    </div>
  );
}
