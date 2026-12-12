import { Shield01Icon } from "@hugeicons/core-free-icons";
import { Icon } from "@/components/ui/icon";
import { Select, SelectItem } from "@/components/ui/select";
import { commonMessages as m } from "@/i18n/messages";
import { useT } from "@/i18n/use-translation";
import type { ChatOption } from "./chat-types";

// 【网页对话】【权限模式】沿用网关的执行模式编号，显示面向 Bot 的权限名称
const modes = [
  { value: "plan", label: m.modeRead, detail: m.modeReadHint },
  { value: "default", label: m.modeAsk, detail: m.modeAskHint },
  { value: "accept-edits", label: m.modeEdit, detail: m.modeEditHint },
  { value: "yolo", label: m.modeFull, detail: m.modeFullHint },
];

/** 【网页对话】【权限切换】接收网关选项、禁用状态和切换回调，仅展示服务端确认的当前值。 */
export function ChatPermission({
  option,
  disabled,
  onChange,
}: {
  option?: ChatOption;
  disabled: boolean;
  onChange: (value: string) => void;
}) {
  const t = useT();
  if (!option) return null;
  const available = modes.filter((mode) =>
    option.options.some((choice) => choice.value === mode.value),
  );
  if (!available.length) return null;
  return (
    <Select
      variant="subtle"
      aria-label={t(m.permissionMode)}
      className="chat-option shrink-0 max-sm:gap-1! max-sm:px-2!"
      popupClassName="w-[min(17.5rem,88vw)]"
      value={option.currentValue}
      placeholder={t(m.permissionMode)}
      disabled={disabled}
      onValueChange={(value) => {
        if (value !== option.currentValue) onChange(value);
      }}
    >
      {available.map(({ value, label, detail }) => (
        <SelectItem
          key={value}
          value={value}
          description={t(detail)}
          triggerLabel={
            <span
              className={`flex items-center gap-1 ${value === "yolo" ? "text-app-warning" : ""}`}
            >
              <Icon icon={Shield01Icon} className="max-[24rem]:hidden" size={14} />
              {t(label)}
            </span>
          }
        >
          {t(label)}
        </SelectItem>
      ))}
    </Select>
  );
}
