import { AlertCircleIcon } from "@hugeicons/core-free-icons";
import { Button } from "./ui/button";
import { Icon } from "./ui/icon";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import { GatewayError } from "@/lib/api/errors";

/** 按错误类别、重试方法和缓存状态返回可恢复的行内提示。 */
export function ErrorNotice({
  error,
  retry,
  stale = false,
}: {
  error: unknown;
  retry: () => void;
  stale?: boolean;
}) {
  const t = useT();
  const status = error instanceof GatewayError ? error.status : 0;
  const message =
    status === 403
      ? m.forbidden
      : status === 404
        ? m.notFound
        : status === 429
          ? m.rateLimit
          : stale
            ? m.stale
            : m.failed;
  return (
    <div
      role="alert"
      className="my-3 flex items-center justify-center gap-2 px-3 py-2 text-xs text-app-muted"
    >
      <Icon icon={AlertCircleIcon} className="shrink-0 text-app-danger" />
      <span>{t(message)}</span>
      <Button size="compact" onClick={retry}>
        {t(m.retry)}
      </Button>
    </div>
  );
}
