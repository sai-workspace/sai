import {
  LockKeyIcon,
  WifiDisconnected01Icon,
} from "@hugeicons/core-free-icons";
import { useGateway } from "@/app/runtime";
import { Button, buttonClassName } from "@/components/ui/button";
import { Icon } from "@/components/ui/icon";
import { StatusPill } from "@/components/ui/status-pill";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";

/** 【网关】【连接状态】无参数，返回已连接徽标、配对说明或连接错误提示。 */
export function ConnectionBanner() {
  const t = useT();
  const gateway = useGateway();
  if (!gateway.isError && gateway.data?.authenticated) {
    return (
      <span className="flex items-center gap-3 text-xs text-app-muted">
        <span className="hidden sm:inline">{t(m.readonly)}</span>
        <StatusPill tone="success">{t(m.connected)}</StatusPill>
      </span>
    );
  }
  return (
    <section
      className="mx-auto flex max-w-sm flex-1 flex-col items-center justify-center gap-3 px-6 pb-12 text-center"
      role="status"
    >
      <Icon
        icon={gateway.isError ? WifiDisconnected01Icon : LockKeyIcon}
        size={24}
        className="text-app-muted"
      />
      <h2 className="text-base font-semibold">
        {t(gateway.isError ? m.offlineGateway : m.unpaired)}
      </h2>
      <p className="text-sm text-app-muted">
        {t(gateway.isError ? m.offlineHelp : m.unpairedHelp)}
      </p>
      {gateway.isError ? (
        <Button
          className="mt-2"
          loading={gateway.isFetching}
          onClick={() => void gateway.refetch()}
        >
          {t(m.retry)}
        </Button>
      ) : (
        <a href="/m/pair" className={buttonClassName({ tone: "primary", className: "mt-2" })}>
          {t(m.startPairing)}
        </a>
      )}
    </section>
  );
}
