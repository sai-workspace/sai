import { Shield01Icon } from "@hugeicons/core-free-icons";
import { Icon } from "@/components/ui/icon";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import type { PermissionRequestDto } from "./worker-types";

/** 按权限请求返回只读摘要，不呈现原始工具输入和裁决控件。 */
export function WorkerPermissionCard({
  request,
}: {
  request: PermissionRequestDto;
}) {
  const t = useT();
  return (
    <section className="mx-4 my-2 flex items-start gap-2 rounded-xl border border-app-border px-3 py-2 text-xs">
      <Icon icon={Shield01Icon} className="mt-0.5 shrink-0 text-app-warning" />
      <div className="min-w-0">
        <h3 className="font-medium">{t(m.permission)}</h3>
        <p className="mt-1 max-h-20 overflow-auto text-app-muted">
          {request.title || request.kind}
        </p>
      </div>
    </section>
  );
}
