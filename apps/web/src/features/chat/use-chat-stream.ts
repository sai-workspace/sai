import { useCallback, useEffect, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { connectionKey } from "@/app/query-client";
import { translate } from "@/i18n/language";
import { commonMessages as m } from "@/i18n/messages";
import { applyEvent } from "./chat-state";
import type { ChatEvent, ChatSnapshot, SendCommand } from "./chat-types";

interface Receipt {
  type: "command_ack";
  cseq: number;
  ok: boolean;
  error?: string;
}
type Phase = "opening" | "ready" | "retrying" | "offline";

/** 【网页对话】【连接网关】接收会话标识，返回实时快照、连接状态、命令发送和重连方法。 */
export function useChatStream(sessionId?: string, botChat = true) {
  const client = useQueryClient();
  const [snapshot, setSnapshot] = useState<ChatSnapshot | null>(null);
  const [phase, setPhase] = useState<Phase>("opening");
  const [attempt, setAttempt] = useState(0);
  const channel = useRef<SendCommand | null>(null);
  useEffect(() => {
    if (!sessionId) {
      setSnapshot(null);
      return;
    }
    let disposed = false;
    let failures = 0;
    let socket: WebSocket;
    let retry: number;
    let timer: number;
    let seq = 0;
    const pending = new Map<number, (ack?: Receipt) => void>();

    /** 【网页对话】【连接会话】无参数，等待完整快照后开放发送，断线时不重发未经确认的指令。 */
    function connect() {
      const url = new URL(
        `/ws/v1/sessions/${encodeURIComponent(sessionId!)}`,
        location.origin,
      );
      url.protocol = location.protocol === "https:" ? "wss:" : "ws:";
      if (botChat) url.searchParams.set("chat", "true");
      socket = new WebSocket(url);
      timer = window.setTimeout(() => socket.close(), 25000);
      socket.onmessage = ({ data }) => {
        if (disposed) return;
        let event: ChatEvent | Receipt;
        try {
          event = JSON.parse(data);
        } catch {
          socket.close();
          return;
        }
        if (event.type === "command_ack") {
          pending.get(event.cseq)?.(event);
          return;
        }
        if (event.type === "snapshot") {
          if (event.snapshot.sessionId !== sessionId) {
            socket.close();
            return;
          }
          window.clearTimeout(timer);
          failures = 0;
          setPhase("ready");
          channel.current = (command) =>
            new Promise((resolve, reject) => {
              if (socket.readyState !== WebSocket.OPEN)
                return reject(new Error(translate(m.disconnected)));
              const cseq = ++seq;
              const wait = window.setTimeout(
                () => pending.get(cseq)?.(),
                10000,
              );
              pending.set(cseq, (ack) => {
                window.clearTimeout(wait);
                pending.delete(cseq);
                if (ack?.ok) resolve();
                else
                  reject(
                    new Error(
                      ack?.error ||
                        translate(ack ? m.sendFailed : m.unconfirmed),
                    ),
                  );
              });
              socket.send(JSON.stringify({ ...command, cseq }));
            });
        }
        setSnapshot((previous) => applyEvent(previous, event));
        // 【网页对话】【档案刷新】常驻 Bot 改名后同步聊天标题和联系人列表
        if (event.type === "session_title") {
          void client.invalidateQueries({ queryKey: ["bots", "profiles"] });
        }
        if (
          [
            "prompt_finished",
            "prompt_rejected",
            "user_message",
            "session_title",
            "error",
          ].includes(event.type)
        ) {
          void client.invalidateQueries({
            queryKey: [botChat ? "bot-chats" : "shared-sessions"],
          });
        }
      };
      socket.onclose = ({ code }) => {
        window.clearTimeout(timer);
        channel.current = null;
        pending.forEach((finish) => finish());
        if (disposed) return;
        void client.invalidateQueries({ queryKey: connectionKey });
        if (code === 1008 || ++failures > 3) {
          setPhase("offline");
          return;
        }
        setPhase("retrying");
        retry = window.setTimeout(connect, 700 * 2 ** (failures - 1));
      };
    }
    // 1. 【网页对话】【建立连接】每次切换会话都使用新连接，避免将旧回执投递给新会话
    setPhase("opening");
    connect();
    return () => {
      disposed = true;
      window.clearTimeout(retry);
      window.clearTimeout(timer);
      channel.current = null;
      pending.forEach((finish) => finish());
      socket.onclose = null;
      socket.close();
    };
  }, [sessionId, botChat, attempt, client]);
  const send = useCallback<SendCommand>((command) => {
    if (!channel.current)
      return Promise.reject(new Error(translate(m.disconnected)));
    return channel.current(command);
  }, []);
  return { snapshot, phase, send, reconnect: () => setAttempt((n) => n + 1) };
}
