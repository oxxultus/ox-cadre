import { threadActivity } from "@t3tools/client-runtime/state/thread-list";
import { ActivityIcon } from "lucide-react";
import { useGT } from "gt-react";
import { useState } from "react";
import type { SidebarThreadSummary } from "../../types";
import { useClientSettings } from "../../hooks/useSettings";
import { useUiStateStore } from "../../uiStateStore";
import { resolveThreadLastVisitedAt } from "../Sidebar.logic";
import { ThreadTopStatusLabel, resolveSidebarThreadStatus } from "./SidebarThreadRow";
import { Popover, PopoverTrigger, PopoverPopup, PopoverTitle } from "../ui/popover";

export function SidebarActivity(props: {
  threads: readonly SidebarThreadSummary[];
  projectTitle: (thread: SidebarThreadSummary) => string | null;
  onSelect: (thread: SidebarThreadSummary) => void;
}) {
  const gt = useGT();
  const [open, setOpen] = useState(false);
  const enabled = useClientSettings((s) => s.sidebarWorkingShelfEnabled);
  const visits = useUiStateStore((s) => s.threadLastVisitedAtById);
  if (!enabled) return null;
  const { running, unread } = threadActivity(
    props.threads.map((thread) =>
      thread.lastVisitedAt === undefined
        ? {
            ...thread,
            lastVisitedAt:
              resolveThreadLastVisitedAt(
                undefined,
                visits[thread.environmentId + ":" + thread.id],
              ) ?? null,
          }
        : thread,
    ),
  );
  const label = gt({ context: "sidebar section" })`Working`;
  const rows = (threads: readonly SidebarThreadSummary[]) =>
    threads.map((thread) => {
      const { status, topStatus } = resolveSidebarThreadStatus(
        thread,
        thread.lastVisitedAt ?? thread.createdAt,
        null,
        gt,
      );
      return (
        <button
          type="button"
          key={thread.environmentId + ":" + thread.id}
          className="flex w-full cursor-pointer items-center gap-3 rounded-lg px-2 py-2 text-start hover:bg-muted focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
          onClick={() => {
            setOpen(false);
            props.onSelect(thread);
          }}
        >
          <span className="flex min-w-0 flex-1 flex-col">
            <span className="truncate text-sm font-medium" dir="auto">
              {thread.title}
            </span>
            <span className="truncate text-xs text-muted-foreground">
              {props.projectTitle(thread) ?? gt`General chat`}
            </span>
          </span>
          {topStatus && (
            <span className="shrink-0 text-xs">
              <ThreadTopStatusLabel thread={thread} status={status} topStatus={topStatus} />
            </span>
          )}
        </button>
      );
    });
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger
        render={
          <button
            type="button"
            data-testid="sidebar-activity"
            className="relative inline-flex h-7 min-w-0 cursor-pointer items-center gap-1 rounded-lg px-1 text-xs font-medium whitespace-nowrap text-sidebar-muted-foreground hover:bg-sidebar-row-hover hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring data-popup-open:bg-sidebar-row-hover pointer-coarse:h-9"
          />
        }
      >
        <ActivityIcon
          className="size-4 shrink-0 @min-[210px]/brand:@max-[265px]/brand:hidden"
          aria-hidden
        />
        <span className="truncate @max-[210px]/brand:sr-only">{label}</span>
        {running.length > 0 && (
          <span className="shrink-0 rounded-md bg-info/10 px-1.5 text-info-foreground tabular-nums">
            {running.length}
          </span>
        )}
        {unread.length > 0 && (
          <span className="absolute top-0 end-0 size-1.5 rounded-full bg-success">
            <span className="sr-only">
              {gt`Unread results`} {unread.length}
            </span>
          </span>
        )}
      </PopoverTrigger>
      <PopoverPopup align="start" width="md" padding="compact">
        <div className="max-h-[min(65dvh,28rem)] overflow-y-auto">
          <PopoverTitle className="m-2">
            {label} · {running.length}
          </PopoverTitle>
          {rows(running)}
          {!running.length && !unread.length && (
            <p className="px-2 py-3 text-sm text-muted-foreground">{gt`No threads are running.`}</p>
          )}
          {unread.length > 0 && (
            <>
              <h3 className="px-2 pt-3 pb-1 text-xs font-medium text-muted-foreground">
                {gt`Unread results`} · {unread.length}
              </h3>
              {rows(unread)}
            </>
          )}
        </div>
      </PopoverPopup>
    </Popover>
  );
}
