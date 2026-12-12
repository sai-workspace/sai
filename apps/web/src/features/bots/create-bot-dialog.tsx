import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useNavigate } from "react-router";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { ModalDialog } from "@/components/ui/modal-dialog";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { createBot, startBot } from "@/features/chat/chat-api";

/** 【网页对话】【添加联系人】接收关闭回调，返回创建、启动并打开机器人的表单。 */
export function CreateBotDialog({ close }: { close: () => void }) {
  const t = useT();
  const navigate = useNavigate();
  const client = useQueryClient();
  const [name, setName] = useState("");
  const [role, setRole] = useState("");
  const create = useMutation({
    mutationFn: async () => {
      // 1. 使用独立标识，重名或非拉丁名称不影响机器人归属
      const id =
        "bot-" +
        Array.from(crypto.getRandomValues(new Uint8Array(8)), (n) =>
          n.toString(16).padStart(2, "0"),
        ).join("");
      const created = await createBot(
        id,
        name.trim() || t(m.botExample),
        role.trim(),
      );
      // 2. 即使启动失败，也保留创建成功的联系人，进入聊天后允许手动重试
      await startBot(created.config.id).catch(() => undefined);
      await client.invalidateQueries({ queryKey: ["bots"] });
      void client.invalidateQueries({ queryKey: ["bot-chats"] });
      return created.config.id;
    },
    onSuccess: async (id) => {
      close();
      await navigate(`/chat/${encodeURIComponent(id)}`);
    },
  });
  return (
    <ModalDialog
      size="sm"
      title={t(m.addBot)}
      onClose={() => {
        if (!create.isPending) close();
      }}
    >
      <form
        className="flex flex-col gap-4 px-4 pb-4"
        onSubmit={(e) => {
          e.preventDefault();
          if (!create.isPending) create.mutate();
        }}
      >
        <Field
          autoFocus
          label={t(m.botName)}
          value={name}
          placeholder={t(m.botExample)}
          maxLength={64}
          onChange={(e) => setName(e.target.value)}
        />
        <Field
          label={t(m.botRole)}
          value={role}
          maxLength={1024}
          onChange={(e) => setRole(e.target.value)}
        />
        {create.isError && (
          <p role="alert" className="text-xs text-app-danger">
            {create.error.message}
          </p>
        )}
        <Button type="submit" tone="primary" loading={create.isPending}>
          {t(m.addBot)}
        </Button>
      </form>
    </ModalDialog>
  );
}
