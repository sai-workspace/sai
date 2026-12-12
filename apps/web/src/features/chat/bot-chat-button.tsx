import { BubbleChatIcon } from "@hugeicons/core-free-icons";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "react-router";
import { Button } from "@/components/ui/button";
import { Icon } from "@/components/ui/icon";
import type { BotConfig, BotRuntimeStatus } from "@/features/bots/bot-types";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { startBot } from "./chat-api";

/** 【网页对话】【启动机器人】接收机器人档案和在线状态，返回进入固定聊天或启动该机器人的入口。 */
export function BotChatButton({
  bot,
  runtime,
}: {
  bot: BotConfig;
  runtime?: BotRuntimeStatus;
}) {
  const t = useT(),
    navigate = useNavigate(),
    client = useQueryClient();
  const open = useMutation({
    mutationFn: async () => {
      if (!runtime?.online) await startBot(bot.id);
    },
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: ["bots", "runtime"] });
      await navigate(`/chat/${encodeURIComponent(bot.id)}`);
    },
  });
  return (
    <div className="flex min-w-0 items-center gap-2">
      {open.isError && (
        <span role="alert" className="truncate text-xs text-app-danger">
          {open.error.message}
        </span>
      )}
      <Button
        tone="primary"
        className="shrink-0"
        loading={open.isPending}
        onClick={() => open.mutate()}
      >
        <Icon icon={BubbleChatIcon} />
        {t(runtime?.online ? m.openChat : m.startChat)}
      </Button>
    </div>
  );
}
