import {
  Attachment01Icon,
  ArrowUp02Icon,
  Cancel01Icon,
  StopIcon,
  Folder01Icon,
} from "@hugeicons/core-free-icons";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Icon } from "@/components/ui/icon";
import { Select, SelectItem } from "@/components/ui/select";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { useChatOptions } from "./chat-api";
import type {
  ChatSnapshot,
  Command,
  ImagePayload,
  SendCommand,
} from "./chat-types";

export interface Draft {
  text: string;
  images: ImagePayload[];
  autoSend?: boolean;
}
interface Props {
  draft: Draft;
  update: (next: Draft) => void;
  send: SendCommand;
  snapshot: ChatSnapshot | null;
  create: (cwd?: string, backend?: string) => Promise<void>;
  creating: boolean;
  isNew: boolean;
  disabled: boolean;
}

/** 【网页对话】【读取图片】将用户选择的图片 file 转成网关要求的载荷，返回异步读取结果。 */
function readImage(file: File): Promise<ImagePayload> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(reader.error);
    reader.onload = () =>
      resolve({
        mimeType: file.type,
        base64Data: String(reader.result).split(",")[1]!,
      });
    reader.readAsDataURL(file);
  });
}

/** 【网页对话】【消息输入】根据会话、草稿和操作回调返回可自动增高的多行输入区及工具栏。 */
export function ChatComposer({
  draft,
  update,
  send,
  snapshot,
  create,
  creating,
  isNew,
  disabled,
}: Props) {
  const t = useT();
  const { workspaces, backends } = useChatOptions();
  const [backend, setBackend] = useState("");
  const [cwd, setCwd] = useState("");
  const [sending, setSending] = useState(false);
  const [error, setError] = useState("");
  const [reading, setReading] = useState(false);
  const field = useRef<HTMLTextAreaElement>(null);
  const upload = useRef<HTMLInputElement>(null);
  const busy = useRef(false);
  const running =
    !!snapshot &&
    (snapshot.state === "running" ||
      snapshot.state === "waiting_decision" ||
      snapshot.pendingPermissions.length > 0 ||
      snapshot.pendingElicitations.length > 0);
  const locked = disabled || creating || reading || sending;
  const canSend =
    !locked && !running && (!!draft.text.trim() || draft.images.length > 0);
  const currentBackend =
    backend ||
    backends.find((b) => b.isDefault && b.available)?.id ||
    backends.find((b) => b.available)?.id;
  const workspace = workspaces.find((w) => w.path === cwd) ?? workspaces[0];

  useLayoutEffect(() => {
    const input = field.current;
    if (input) {
      if (
        document.activeElement !== input &&
        draft.text &&
        !draft.autoSend &&
        !reading &&
        !sending &&
        window.matchMedia("(pointer:fine)").matches
      )
        input.focus();
      input.style.height = "auto";
      input.style.height = `${input.scrollHeight}px`;
    }
  }, [draft.text]);

  /** 【网页对话】【发送指令】提交 command，收到发送确认后清空本次草稿，无返回值。 */
  async function execute(command: Command) {
    if (busy.current || locked) return;
    busy.current = true;
    setSending(true);
    setError("");
    try {
      if (
        command.type === "prompt" &&
        new TextEncoder().encode(JSON.stringify(command)).length >
          1024 * 1024 - 64
      )
        throw new Error(t(m.messageLimit));
      await send(command);
      if (command.type === "prompt") update({ text: "", images: [] });
    } catch (e) {
      setError(e instanceof Error ? e.message : t(m.sendFailed));
    } finally {
      setSending(false);
      busy.current = false;
      if (command.type === "prompt") field.current?.focus();
    }
  }
  /** 【网页对话】【发送消息】无参数，新对话先建会话，已连接的会话直接投递，无返回值。 */
  function submit() {
    if (!canSend) return;
    if (isNew) void create(workspace?.path, currentBackend);
    else
      void execute({ type: "prompt", text: draft.text, images: draft.images });
  }
  useEffect(() => {
    if (!draft.autoSend || !canSend || !snapshot || busy.current) return;
    // 1. 【网页对话】【首条消息】先消耗一次性发送标记，重连和回执超时时保留草稿供用户核对
    update({ text: draft.text, images: draft.images });
    submit();
  }, [draft.autoSend, canSend, snapshot]);

  /** 【网页对话】【添加附件】接收文件列表 files，检查类型和网关帧大小后追加图片，无返回值。 */
  async function attach(files: File[]) {
    if (!files.length || reading || sending || creating) return;
    const bytes =
      draft.images.reduce((n, img) => n + img.base64Data.length * 0.75, 0) +
      files.reduce((n, file) => n + file.size, 0);
    if (
      bytes > 680 * 1024 ||
      files.some(
        (file) =>
          !["image/jpeg", "image/png", "image/webp"].includes(file.type),
      )
    ) {
      setError(t(m.imageError));
      return;
    }
    setError("");
    setReading(true);
    try {
      const images = await Promise.all(files.map(readImage));
      update({ text: draft.text, images: [...draft.images, ...images] });
    } catch {
      setError(t(m.attachmentFailed));
    } finally {
      setReading(false);
    }
  }
  return (
    <>
      {error && (
        <p role="alert" className="mb-2 break-words text-xs text-app-danger">
          {error}
        </p>
      )}
      <div className="chat-composer">
        {draft.images.length > 0 && (
          <div className="flex gap-2 overflow-x-auto p-1">
            {draft.images.map((image, index) => (
              <div key={index} className="relative shrink-0">
                <img
                  src={`data:${image.mimeType};base64,${image.base64Data}`}
                  alt=""
                  className="size-14 rounded-lg object-cover"
                />
                <Button
                  size="compactIcon"
                  tone="surface"
                  disabled={reading || sending || creating}
                  aria-label={t(m.removeImage)}
                  className="absolute! top-0 right-0 size-5! rounded-full!"
                  onClick={() =>
                    update({
                      ...draft,
                      images: draft.images.filter((_, i) => i !== index),
                    })
                  }
                >
                  <Icon icon={Cancel01Icon} size={12} />
                </Button>
              </div>
            ))}
          </div>
        )}
        <textarea
          rows={1}
          ref={field}
          aria-label={t(m.message)}
          placeholder={t(m.compose)}
          title={t(m.newLine)}
          value={draft.text}
          readOnly={creating || sending || reading}
          className="block max-h-[min(28dvh,15rem)] min-h-12 w-full resize-none overflow-y-auto border-0 bg-transparent px-2 py-1.5 text-base leading-6 text-app-ink outline-none! md:text-sm"
          onChange={(e) =>
            update({ text: e.target.value, images: draft.images })
          }
          onPaste={(e) => {
            if (e.clipboardData.files.length) {
              e.preventDefault();
              void attach(Array.from(e.clipboardData.files));
            }
          }}
          onKeyDown={(e) => {
            if (
              e.key === "Enter" &&
              !e.shiftKey &&
              !e.nativeEvent.isComposing &&
              e.keyCode !== 229
            ) {
              e.preventDefault();
              if (!e.repeat) submit();
            }
          }}
        />
        <div className="flex min-w-0 items-center gap-1.5 pt-1 sm:gap-2">
          <input
            type="file"
            hidden
            accept="image/png,image/jpeg,image/webp"
            multiple
            ref={upload}
            onChange={(e) => {
              void attach(Array.from(e.target.files ?? []));
              e.target.value = "";
            }}
          />
          <Button
            tone="subtle"
            size="compactIcon"
            className="rounded-full! text-app-muted"
            aria-label={t(m.attach)}
            title={t(m.attach)}
            disabled={creating || reading || sending}
            onClick={() => upload.current?.click()}
          >
            <Icon icon={Attachment01Icon} />
          </Button>
          {isNew ? (
            <>
              <Select
                variant="subtle"
                className="chat-option"
                aria-label={t(m.backend)}
                value={currentBackend ?? ""}
                disabled={creating || !backends.length}
                onValueChange={setBackend}
                placeholder={t(m.backend)}
              >
                {backends
                  .filter((b) => b.available)
                  .map((b) => (
                    <SelectItem key={b.id} value={b.id}>
                      {b.badge || b.id}
                    </SelectItem>
                  ))}
              </Select>
              <Select
                variant="subtle"
                className="chat-option"
                aria-label={t(m.workspace)}
                value={workspace?.path ?? ""}
                disabled={creating || !workspaces.length}
                onValueChange={setCwd}
                placeholder={t(m.workspace)}
              >
                {workspaces.map((w) => (
                  <SelectItem
                    key={w.path}
                    value={w.path}
                    triggerLabel={
                      <span className="flex items-center gap-1.5">
                        <Icon icon={Folder01Icon} size={14} />
                        <span className="truncate">
                          {w.name || w.displayPath}
                        </span>
                      </span>
                    }
                  >
                    {w.displayPath}
                  </SelectItem>
                ))}
              </Select>
            </>
          ) : (
            snapshot?.configOptions
              .filter(
                (o) =>
                  [
                    "model",
                    "thought_level",
                    "reasoning_effort",
                    "thinking",
                  ].includes(o.id) && o.options.length > 0,
              )
              .map((option) => (
                <Select
                  key={option.id}
                  variant="subtle"
                  aria-label={t(option.id === "model" ? m.model : m.effort)}
                  value={option.currentValue}
                  className="chat-option"
                  disabled={locked || running}
                  placeholder={option.currentValue}
                  onValueChange={(value) =>
                    void execute({
                      type: "set_config_option",
                      config_id: option.id,
                      value,
                    })
                  }
                >
                  {option.options.map((choice) => (
                    <SelectItem key={choice.value} value={choice.value}>
                      {choice.name || choice.value}
                    </SelectItem>
                  ))}
                </Select>
              ))
          )}
          <span className="flex-1" />
          {running ? (
            <Button
              size="icon"
              tone="primary"
              className="rounded-full!"
              aria-label={t(m.stop)}
              title={t(m.stop)}
              disabled={locked}
              onClick={() => void execute({ type: "cancel" })}
            >
              <Icon icon={StopIcon} size={16} />
            </Button>
          ) : (
            <Button
              size="icon"
              tone="info"
              className="chat-send"
              aria-label={t(m.send)}
              title={t(m.send)}
              disabled={!canSend}
              loading={creating || sending}
              onClick={submit}
            >
              {!creating && !sending && <Icon icon={ArrowUp02Icon} size={20} />}
            </Button>
          )}
        </div>
      </div>
    </>
  );
}
