import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Add01Icon, CheckListIcon } from "@hugeicons/core-free-icons";
import { PageHeader } from "@/components/page-header";
import { Button } from "@/components/ui/button";
import { Icon } from "@/components/ui/icon";
import { Select, SelectItem } from "@/components/ui/select";
import { SegmentedTabs } from "@/components/ui/segmented-tabs";
import { StatusPill } from "@/components/ui/status-pill";
import { Field } from "@/components/ui/field";
import { ErrorNotice } from "@/components/error-notice";
import { EmptyState } from "@/components/empty-state";
import { RouteLoadingSurface } from "@/app/route-loading-surface";
import { useBots } from "@/features/bots/bot-queries";
import { useTranslation } from "@/i18n/use-translation";
import { commonMessages as m } from "@/i18n/messages";
import { formatUpdatedAt } from "@/lib/date-format";
import { getList } from "@/lib/api/http";
import { filterRows, type Filter, type Row } from "./item-state";
import { ItemDialog, statusLabels } from "./item-dialog";

/** 【个人助手】【事项页面】无参数，按状态和所属机器人筛选事项，点击行打开详情。 */
export function ItemsPage() {
  const translation = useTranslation(),
    { t } = translation;
  const bots = useBots();
  const rows = useQuery({
    queryKey: ["items"],
    queryFn: ({ signal }) => getList<Row>("items", "items", signal),
    refetchInterval: 5000,
  });
  const [filter, setFilter] = useState<Filter>("open");
  const [bot, setBot] = useState(""),
    [term, setTerm] = useState("");
  const [active, setActive] = useState<Row | "new" | null>(null);
  const visible = filterRows(rows.data ?? [], bot, filter, term);
  const names = new Map(bots.data?.map((b) => [b.id, b.name]));
  const latest =
    active && active !== "new"
      ? rows.data?.find(
          (r) => r.item.id === active.item.id && r.bot_id === active.bot_id,
        )
      : undefined;
  const [warning, setWarning] = useState(false);
  return (
    <>
      <PageHeader title={t(m.workItems)}>
        <Button
          size="compact"
          tone="primary"
          disabled={!bots.data?.length}
          onClick={() => setActive("new")}
        >
          <Icon icon={Add01Icon} size={15} />
          {t(m.workNew)}
        </Button>
      </PageHeader>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto max-w-4xl px-4 py-5 sm:px-8 sm:py-6">
          <div className="flex flex-wrap items-end gap-3 border-b border-app-border pb-4">
            <div className="max-w-full overflow-auto self-end">
              <SegmentedTabs<Filter>
                label={t(m.filterByStatus)}
                value={filter}
                onChange={setFilter}
                items={[
                  { id: "open", label: t(m.workOpen) },
                  { id: "needs_you", label: t(m.needs_you) },
                  { id: "closed", label: t(m.workClosed) },
                  { id: "all", label: t(m.all) },
                ]}
              />
            </div>
            <div className="ml-auto flex w-full min-w-0 items-center gap-2 sm:w-auto">
              <Select
                aria-label={t(m.filterByBot)}
                value={bot}
                onValueChange={setBot}
                className="w-36 shrink-0"
              >
                <SelectItem value="">{t(m.workAll)}</SelectItem>
                {bots.data?.map((b) => (
                  <SelectItem value={b.id} key={b.id}>
                    {b.name}
                  </SelectItem>
                ))}
              </Select>
              <Field
                label={t(m.workSearch)}
                placeholder={t(m.workSearch)}
                className="min-w-0 flex-1 sm:w-44 [&_label]:sr-only"
                value={term}
                onChange={(e) => setTerm(e.target.value)}
              />
            </div>
          </div>
          {warning && (
            <p className="py-3 text-sm text-app-danger" role="alert">
              {t(m.workFailed)}
            </p>
          )}
          {bots.isError && (
            <ErrorNotice error={bots.error} retry={bots.refetch} />
          )}
          {rows.isError && (
            <ErrorNotice
              error={rows.error}
              retry={rows.refetch}
              stale={!!rows.data}
            />
          )}
          {(rows.isPending || bots.isPending) && <RouteLoadingSurface />}
          {rows.isSuccess && bots.isSuccess && !visible.length && (
            <EmptyState
              icon={CheckListIcon}
              label={t(
                !bots.data.length
                  ? m.workHint
                  : rows.data.length
                    ? m.noResults
                    : m.workEmpty,
              )}
            />
          )}
          <ul className="divide-y divide-app-border/70">
            {visible.map((row) => {
              const item = row.item;
              return (
                <li key={row.bot_id + ":" + item.id}>
                  <Button
                    tone="ghost"
                    className="!h-auto w-full !justify-start gap-3 !rounded-lg !px-2 py-3 text-left"
                    onClick={() => setActive(row)}
                  >
                    <span className="min-w-0 flex-1">
                      <span className="block truncate text-sm font-medium text-app-ink">
                        {item.title}
                      </span>
                      <span className="mt-1 block truncate text-xs font-normal text-app-muted">
                        {names.get(row.bot_id) ?? row.bot_id} · #{item.id} ·{" "}
                        {formatUpdatedAt(
                          item.updated_at,
                          Date.now(),
                          translation,
                        )}
                      </span>
                      {item.note && (
                        <span className="mt-1 block truncate text-xs font-normal text-app-ink">
                          {item.note}
                        </span>
                      )}
                    </span>
                    <StatusPill
                      tone={
                        item.status === "needs_you"
                          ? "warning"
                          : item.status === "done"
                            ? "success"
                            : item.status === "in_progress"
                              ? "info"
                              : "neutral"
                      }
                    >
                      {t(statusLabels[item.status])}
                    </StatusPill>
                  </Button>
                </li>
              );
            })}
          </ul>
        </div>
      </div>
      {active && (
        <ItemDialog
          bots={bots.data ?? []}
          bot={bot}
          row={active === "new" ? undefined : active}
          stale={
            active !== "new" && latest?.item.version !== active.item.version
          }
          close={() => setActive(null)}
          saved={(failed, id) => {
            setWarning(failed);
            setActive(null);
            if (active === "new") {
              setFilter("open");
              setTerm("");
              if (bot) setBot(id);
            }
          }}
        />
      )}
    </>
  );
}
