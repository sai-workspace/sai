import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { PageHeader } from "@/components/page-header";
import { ErrorNotice } from "@/components/error-notice";
import { RouteLoadingSurface } from "@/app/route-loading-surface";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Select, SelectItem } from "@/components/ui/select";
import { StatusPill } from "@/components/ui/status-pill";
import { useBots } from "@/features/bots/bot-queries";
import { get, post } from "@/lib/api/http";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";

const labels = {
  online: m.online,
  offline: m.wxNone,
  paused: m.paused,
  error: m.wxFailed,
  expired: m.wxExpired,
  starting: m.wxStarting,
};
const phases = {
  loading: m.loading,
  waiting: m.wxScan,
  scanned: m.wxScanned,
  verify: m.wxVerify,
  expired: m.wxExpired,
  failed: m.wxFailed,
};
interface Status {
  available: boolean;
  enabled: boolean;
  account: string | null;
  bot_id: string | null;
  connection: keyof typeof labels;
  login: keyof typeof phases | null;
  qr: boolean[] | null;
}
type Command =
  | { action: "login" | "cancel" }
  | { action: "verify"; code: string }
  | { action: "configure"; enabled: boolean; bot_id: string | null };

/** 【微信接入】【显示二维码】接收网关提供的点阵，返回本地矢量二维码。 */
function LoginCode({ modules }: { modules: boolean[] }) {
  const size = Math.sqrt(modules.length);
  const path = modules
    .map((on, i) => (on ? `M${i % size} ${Math.floor(i / size)}h1v1h-1z` : ""))
    .join("");
  return (
    <svg
      aria-hidden="true"
      viewBox={`0 0 ${size} ${size}`}
      className="size-44 rounded-lg bg-white p-2"
      shapeRendering="crispEdges"
    >
      <path d={path} fill="black" />
    </svg>
  );
}

/** 【微信接入】【设置页面】无参数，展示连接状态、登录进度和默认机器人选择。 */
export function WechatPage() {
  const t = useT(),
    client = useQueryClient(),
    bots = useBots();
  const [code, setCode] = useState("");
  const key = ["wechat"];
  const state = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => get<Status>("wechat", signal),
    gcTime: 0,
    refetchInterval: ({ state }) =>
      state.data?.login || state.data?.connection === "starting" ? 1200 : 8000,
  });
  const action = useMutation({
    mutationFn: (cmd: Command) => post<Status>("wechat", cmd),
    gcTime: 0,
    onSuccess: async (data) => {
      setCode("");
      await client.cancelQueries({ queryKey: key });
      client.setQueryData(key, data);
    },
  });
  const data = state.data,
    busy = action.isPending;
  const login = data?.login;
  const retry = login === "expired" || login === "failed";
  return (
    <>
      <PageHeader title={t(m.wxTitle)} showGateway={false} />
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto max-w-2xl px-4 py-5 sm:px-8 sm:py-7">
          {state.isPending && <RouteLoadingSurface />}
          {state.isError && (
            <ErrorNotice
              error={state.error}
              retry={state.refetch}
              stale={!!data}
            />
          )}
          {data && !data.available && (
            <div role="status" className="flex flex-wrap items-center gap-3 text-sm text-app-muted">
              <span>{t(m.wxDisabled)}</span>
              <Button
                size="compact"
                loading={state.isFetching}
                onClick={() => void state.refetch()}
              >
                {t(m.retry)}
              </Button>
            </div>
          )}
          {data?.available && (
            <>
              <section className="space-y-4 border-b border-app-border pb-5">
                <div className="flex flex-wrap items-center gap-2">
                  <h2 className="text-sm font-medium">
                    {t(m.wechat)} {data.account}
                  </h2>
                  <StatusPill
                    tone={
                      data.connection === "online"
                        ? "success"
                        : data.connection === "error"
                          ? "danger"
                          : "neutral"
                    }
                  >
                    {t(labels[data.connection])}
                  </StatusPill>
                </div>
                <p className="text-sm text-app-muted">
                  {t(!data.account ? m.wxSignInHelp : data.connection === "paused" ? m.wxPaused : m.wxPanel)}
                </p>
                {login && (
                  <div
                    className="flex flex-col items-start gap-3 rounded-xl border border-app-border p-4 text-sm"
                    aria-live="polite"
                  >
                    {data.qr && <LoginCode modules={data.qr} />}
                    {login === "verify" ? (
                      <form
                        className="flex max-w-full items-end gap-2"
                        onSubmit={(e) => {
                          e.preventDefault();
                          if (code && !busy)
                            action.mutate({ action: "verify", code });
                        }}
                      >
                        <Field
                          label={t(m.wxVerify)}
                          value={code}
                          inputMode="numeric"
                          autoComplete="one-time-code"
                          maxLength={16}
                          onChange={(e) =>
                            setCode(e.target.value.replace(/\D/g, ""))
                          }
                        />
                        <Button
                          tone="primary"
                          type="submit"
                          disabled={!code || busy}
                        >
                          {t(m.submit)}
                        </Button>
                      </form>
                    ) : (
                      <span>{t(phases[login])}</span>
                    )}
                  </div>
                )}
                <div className="flex flex-wrap gap-2">
                  {!login && data.account && data.connection !== "expired" && (
                    <Button
                      disabled={busy}
                      tone={data.enabled ? "secondary" : "primary"}
                      onClick={() =>
                        action.mutate({
                          action: "configure",
                          enabled: !data.enabled,
                          bot_id: data.bot_id,
                        })
                      }
                    >
                      {t(data.enabled ? m.wxOff : m.wxOn)}
                    </Button>
                  )}
                  {(!login || retry) && (
                    <Button
                      disabled={busy}
                      tone={data.account && !retry && data.connection !== "expired" ? "secondary" : "primary"}
                      onClick={() => action.mutate({ action: "login" })}
                    >
                      {t(retry || data.account ? m.wxOther : m.wxLogin)}
                    </Button>
                  )}
                  {login && (
                    <Button
                      tone="ghost"
                      disabled={busy}
                      onClick={() => action.mutate({ action: "cancel" })}
                    >
                      {t(m.wxCancel)}
                    </Button>
                  )}
                </div>
              </section>
              <section className="space-y-2 py-5">
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <h2 className="text-sm font-medium">{t(m.wxDefault)}</h2>
                  <Select
                    className="w-full sm:w-52"
                    aria-label={t(m.wxDefault)}
                    disabled={busy || !!login || bots.isPending}
                    value={data.bot_id ?? ""}
                    onValueChange={(id) =>
                      action.mutate({
                        action: "configure",
                        enabled: data.enabled,
                        bot_id: id || null,
                      })
                    }
                  >
                    <SelectItem value="">{t(m.wxAuto)}</SelectItem>
                    {bots.data
                      ?.filter(
                        (b) =>
                          b.enabled !== false && b.auto_connect_im !== false,
                      )
                      .map((b) => (
                        <SelectItem key={b.id} value={b.id} description={b.id}>
                          {b.name}
                        </SelectItem>
                      ))}
                  </Select>
                </div>
                <p className="text-xs leading-5 text-app-muted">
                  {t(m.wxHelp)}
                </p>
                {bots.isError && (
                  <ErrorNotice error={bots.error} retry={bots.refetch} />
                )}
              </section>
              {action.isError && (
                <p role="alert" className="text-sm text-app-danger">
                  {action.error.message}
                </p>
              )}
            </>
          )}
        </div>
      </div>
    </>
  );
}
