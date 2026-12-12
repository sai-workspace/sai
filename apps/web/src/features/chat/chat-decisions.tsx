import { useState } from "react";
import { Link } from "react-router";
import { isBotReview } from "./chat-state";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import type {
  ChatSnapshot,
  Command,
  Question,
  SendCommand,
} from "./chat-types";

type Answers = Record<string, string | string[] | boolean | number>;

/** 【网页对话】【人工提问】根据 request 的字段生成回答表单，调用 answer 提交，等待期间禁用操作。 */
function QuestionForm({
  request,
  answer,
  disabled,
}: {
  request: Question;
  answer: (cmd: Command) => void;
  disabled: boolean;
}) {
  const t = useT();
  const [values, setValues] = useState<Answers>(() =>
    Object.fromEntries(
      request.fields.map((field) => {
        const k = field.kind;
        return [
          field.key,
          "default" in k ? k.default : k.type === "multi_select" ? [] : "",
        ];
      }),
    ),
  );
  const valid = request.fields.every((field) => {
    const value = values[field.key];
    if (field.kind.type === "multi_select")
      return (
        Array.isArray(value) &&
        value.length >= (field.kind.min_items ?? (field.required ? 1 : 0)) &&
        value.length <= (field.kind.max_items ?? Infinity)
      );
    if (!String(value ?? "").trim()) return !field.required;
    if (field.kind.type === "number")
      return (
        Number.isFinite(Number(value)) &&
        (!field.kind.integer || Number.isInteger(Number(value)))
      );
    return true;
  });
  /** 【网页对话】【提交答案】接收操作类型 action，转换数值字段并按当前请求编号发送，无返回值。 */
  function submit(action: "accept" | "decline") {
    const content = { ...values };
    for (const field of request.fields) {
      const key = field.key;
      if (content[key] === "") delete content[key];
      else if (field.kind.type === "number")
        content[key] = Number(content[key]);
    }
    answer({
      type: "answer_elicitation",
      request_id: request.requestId,
      action,
      content: action === "accept" ? content : undefined,
    });
  }
  return (
    <>
      <h3 className="font-medium">{request.message || t(m.question)}</h3>
      {request.fields.map((field) => {
        const { key, kind } = field;
        const value = values[key];
        const choices =
          kind.type === "boolean"
            ? [
                { value: true, label: t(m.yes) },
                { value: false, label: t(m.no) },
              ]
            : "options" in kind
              ? kind.options
              : null;
        return (
          <div key={key} className="space-y-1.5">
            {field.description && (
              <p className="text-xs text-app-muted">{field.description}</p>
            )}
            {choices ? (
              <>
                <p>{field.title}</p>
                <div className="flex flex-wrap gap-2">
                  {choices.map((option) => {
                    const selected = Array.isArray(value)
                      ? value.includes(String(option.value))
                      : value === option.value;
                    return (
                      <Button
                        key={String(option.value)}
                        disabled={disabled}
                        aria-pressed={selected}
                        tone={selected ? "primary" : "secondary"}
                        onClick={() => {
                          const next = Array.isArray(value)
                            ? selected
                              ? value.filter((v) => v !== option.value)
                              : [...value, String(option.value)]
                            : option.value;
                          setValues({ ...values, [key]: next });
                        }}
                      >
                        {option.label}
                      </Button>
                    );
                  })}
                </div>
              </>
            ) : (
              <Field
                label={field.title || key}
                disabled={disabled}
                value={String(value ?? "")}
                onChange={(e) =>
                  setValues({ ...values, [key]: e.target.value })
                }
              />
            )}
            {field.otherKey && (
              <Field
                label={field.otherTitle || field.otherKey}
                disabled={disabled}
                onChange={(e) =>
                  setValues({ ...values, [field.otherKey!]: e.target.value })
                }
              />
            )}
          </div>
        );
      })}
      <div className="flex justify-end gap-2">
        <Button disabled={disabled} onClick={() => submit("decline")}>
          {t(m.decline)}
        </Button>
        <Button
          disabled={disabled || !valid}
          tone="primary"
          onClick={() => submit("accept")}
        >
          {t(m.submit)}
        </Button>
      </div>
    </>
  );
}

/** 【网页对话】【人工处理】接收会话快照、发送方法及连接状态，返回当前待审批或待回答的请求。 */
export function ChatDecisions({
  snapshot,
  send,
  disabled,
}: {
  snapshot: ChatSnapshot;
  send: SendCommand;
  disabled: boolean;
}) {
  const t = useT();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const permission = snapshot.pendingPermissions[0];
  const question =
    snapshot.pendingElicitations.find((q) => !isBotReview(q.requestId)) ??
    snapshot.pendingElicitations[0];
  const review = !permission && question && isBotReview(question.requestId);
  if (!permission && !question) return null;
  /** 【网页对话】【处理请求】提交用户选择的命令 cmd，失败时保留表单并显示错误，无返回值。 */
  async function answer(cmd: Command) {
    setPending(true);
    setError("");
    try {
      await send(cmd);
    } catch (e) {
      setError(e instanceof Error ? e.message : t(m.failed));
    } finally {
      setPending(false);
    }
  }
  return (
    <section className="mb-2 max-h-[35dvh] space-y-2 overflow-y-auto rounded-xl border border-app-border bg-card p-3 text-sm shadow-sm">
      <p className="flex flex-wrap items-center gap-x-2 text-xs text-app-muted">
        {t(review ? m.reviewNote : m.approvalNote)}
        {review && (
          <Link to="/inbox" className="font-medium text-app-ink underline">
            {t(m.inbox)}
          </Link>
        )}
      </p>
      {question?.fields[0]?.key === "confirm_bot_tool" && !permission ? (
        <div className="space-y-2">
          <pre className="max-h-36 overflow-auto rounded-lg bg-app-surface-soft p-2 text-xs whitespace-pre-wrap wrap-anywhere">
            {question.message}
          </pre>
          <div className="flex justify-end gap-2">
            <Button
              disabled={pending || disabled}
              onClick={() =>
                void answer({
                  type: "answer_elicitation",
                  request_id: question.requestId,
                  action: "decline",
                })
              }
            >
              {t(m.decline)}
            </Button>
            <Button
              disabled={pending || disabled}
              tone="primary"
              onClick={() =>
                void answer({
                  type: "answer_elicitation",
                  request_id: question.requestId,
                  action: "accept",
                  content: { confirm_bot_tool: true },
                })
              }
            >
              {t(m.allowOnce)}
            </Button>
          </div>
        </div>
      ) : permission ? (
        <>
          <div className="text-xs text-app-warning">{t(m.permission)}</div>
          <h3 className="font-medium">{permission.title || permission.kind}</h3>
          {permission.rawInput != null && (
            <pre className="max-h-36 overflow-auto rounded-lg bg-app-surface-soft p-2 text-xs whitespace-pre-wrap">
              {JSON.stringify(permission.rawInput, null, 2)}
            </pre>
          )}
          <div className="flex flex-wrap gap-2">
            {permission.options.map((option) => (
              <Button
                key={option.optionId}
                disabled={pending || disabled}
                onClick={() =>
                  void answer({
                    type: "answer_permission",
                    request_id: permission.requestId,
                    option_id: option.optionId,
                  })
                }
              >
                {option.name}
              </Button>
            ))}
          </div>
        </>
      ) : (
        question && (
          <QuestionForm
            key={question.requestId}
            request={question}
            answer={answer}
            disabled={disabled || pending}
          />
        )
      )}
      {error && (
        <p role="alert" className="text-xs text-app-danger">
          {error}
        </p>
      )}
    </section>
  );
}
