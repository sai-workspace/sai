import { useState } from "react";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { Field, fieldControlClassName } from "@/components/ui/field";
import { Select, SelectItem } from "@/components/ui/select";
import { ModalDialog } from "@/components/ui/modal-dialog";
import { commonMessages as m } from "@/i18n/messages";
import { useTranslation } from "@/i18n/use-translation";
import { formatUpdatedAt } from "@/lib/date-format";
import { post } from "@/lib/api/http";
import { statuses, type Row, type Status } from "./item-state";

export const statusLabels = {
  todo: m.todo,
  in_progress: m.in_progress,
  needs_you: m.needs_you,
  waiting: m.waiting,
  done: m.completed,
  cancelled: m.cancelled,
};

/** 【个人助手】【多行内容】传入标签、文本和更新方法，返回遵循统一表单样式的多行输入。 */
function TextField({
  label,
  value,
  set,
}: {
  label: string;
  value: string;
  set: (value: string) => void;
}) {
  return (
    <label className="block text-sm font-medium">
      {label}
      <textarea
        value={value}
        rows={2}
        maxLength={4000}
        onChange={(e) => set(e.target.value)}
        className={
          fieldControlClassName +
          " mt-1.5 block !h-auto resize-y py-2 font-normal"
        }
      />
    </label>
  );
}

/** 【个人助手】【事项详情】接收机器人、原始版本、过期标记及回调，返回编辑和回复对话框。 */
export function ItemDialog({
  bots,
  bot,
  row,
  stale,
  close,
  saved,
}: {
  bots: { id: string; name: string }[];
  bot: string;
  row?: Row;
  stale: boolean;
  close: () => void;
  saved: (failed: boolean, id: string) => void;
}) {
  const translation = useTranslation(),
    { t } = translation,
    client = useQueryClient(),
    item = row?.item;
  const [id, setId] = useState(row?.bot_id || bot || bots[0]?.id || "");
  const [title, setTitle] = useState(item?.title ?? ""),
    [description, setDescription] = useState(item?.description ?? "");
  const [goal, setGoal] = useState(item?.done_means ?? ""),
    [status, setStatus] = useState<Status>(item?.status ?? "todo");
  const [note, setNote] = useState(item?.note ?? ""),
    [comment, setComment] = useState("");
  const needsNote = status === "needs_you" || status === "waiting";
  const reply =
    item?.status === "needs_you" && status === item.status && !!comment.trim();
  const comments = item?.comments ?? [];
  const history =
    needsNote && comments.at(-1)?.text === note
      ? comments.slice(0, -1)
      : comments;
  const save = useMutation({
    mutationFn: (notify: boolean) => {
      const fields = { title, description, done_means: goal };
      const edit = item
        ? {
            action: "update",
            id: item.id,
            version: item.version,
            ...fields,
            status: reply && notify ? "in_progress" : status,
            note: needsNote && !(reply && notify) ? note : "",
            comment: comment.trim() || undefined,
          }
        : { action: "add", ...fields };
      return post<{ sent: boolean }>(`items/${encodeURIComponent(id)}`, {
        notify,
        edit,
      });
    },
    onSuccess: (result, notify) => {
      saved(notify && !result.sent, id);
      void client.invalidateQueries({ queryKey: ["items"] });
    },
    onError: () => void client.invalidateQueries({ queryKey: ["items"] }),
  });
  const disabled =
    save.isPending ||
    stale ||
    !title.trim() ||
    !id ||
    (needsNote && !note.trim());
  return (
    <ModalDialog
      size="md"
      title={
        item
          ? `${bots.find((b) => b.id === id)?.name ?? id} · #${item.id}`
          : t(m.workNew)
      }
      onClose={() => {
        if (!save.isPending) close();
      }}
      footer={
        <div className="flex flex-wrap justify-end gap-2">
          <Button
            disabled={disabled}
            tone={reply ? "secondary" : "primary"}
            onClick={() => save.mutate(false)}
          >
            {t(m.workSave)}
          </Button>
          {status !== "done" && status !== "cancelled" && (
            <Button
              disabled={disabled}
              tone={reply ? "primary" : "secondary"}
              onClick={() => save.mutate(true)}
            >
              {t(reply ? m.workAnswer : m.workSend)}
            </Button>
          )}
        </div>
      }
    >
      <div className="space-y-3 px-4 pb-4">
        <Field
          label={t(m.workTitle)}
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          maxLength={120}
          autoFocus={!item}
        />
        {item ? (
          <Select
            aria-label={t(m.workStatus)}
            value={status}
            className="w-full"
            onValueChange={(value) => {
              setStatus(value as Status);
              setNote(value === item.status ? item.note : "");
            }}
          >
            {statuses.map((s) => (
              <SelectItem value={s} key={s}>
                {t(statusLabels[s])}
              </SelectItem>
            ))}
          </Select>
        ) : (
          <Select
            aria-label={t(m.workBot)}
            value={id}
            className="w-full"
            onValueChange={setId}
          >
            {bots.map((b) => (
              <SelectItem value={b.id} key={b.id}>
                {b.name}
              </SelectItem>
            ))}
          </Select>
        )}
        {needsNote && (
          <Field
            label={t(status === "needs_you" ? m.workQuestion : m.workReason)}
            maxLength={500}
            value={note}
            onChange={(e) => setNote(e.target.value)}
          />
        )}
        <TextField
          label={t(m.workDetails)}
          value={description}
          set={setDescription}
        />
        <Field
          label={t(m.workGoal)}
          maxLength={500}
          value={goal}
          onChange={(e) => setGoal(e.target.value)}
        />
        {item && (
          <>
            {history.length > 0 && (
              <ol className="max-h-48 space-y-3 overflow-y-auto border-t border-app-border pt-3">
                {history.map((c, i) => (
                  <li key={i}>
                    <span className="text-xs text-app-muted">
                      {c.owner
                        ? t(m.workYou)
                        : bots.find((b) => b.id === id)?.name}{" "}
                      · {formatUpdatedAt(c.at, Date.now(), translation)}
                    </span>
                    <p className="mt-1 text-sm whitespace-pre-wrap [overflow-wrap:anywhere]">
                      {c.text}
                    </p>
                  </li>
                ))}
              </ol>
            )}
            <TextField
              label={t(m.workComment)}
              value={comment}
              set={setComment}
            />
          </>
        )}
        {(stale || save.isError) && (
          <p className="text-xs text-app-danger" role="alert">
            {stale ? t(m.workStale) : save.error?.message}
          </p>
        )}
      </div>
    </ModalDialog>
  );
}
