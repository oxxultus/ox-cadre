import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/models";
import { scopedThreadKey, scopeThreadRef } from "@t3tools/client-runtime/environment";
import { groupIconFallbacks } from "@t3tools/client-runtime/state/project-grouping";
import type { ContextMenuSource } from "@t3tools/contracts";
import { EllipsisIcon, FolderIcon, SquarePenIcon, PinIcon } from "lucide-react";
import { msg, T, useGT, useMessages, Var } from "gt-react";
import { memo, useState } from "react";

import { observeResize } from "~/lib/observeResize";
import { cn } from "~/lib/utils";
import { textDirection } from "~/textDirection";
import { contextMenuSourceOf } from "../../contextMenuSource";
import type { SidebarProjectSnapshot } from "../../sidebarProjectGrouping";
import { useUiStateStore } from "../../uiStateStore";
import { resolveSidebarFolderDot, resolveThreadLastVisitedAt } from "../Sidebar.logic";
import { ProjectFavicon } from "../ProjectFavicon";
import { Button } from "../ui/button";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";

export const PROJECT_DRAG_TYPE = "application/x-t3-project-folder";

const FOLDER_DOT_CLASS_NAME = {
  attention: "bg-warning",
  failed: "bg-error",
  unread: "bg-success",
  working: "bg-info",
} as const;

const FOLDER_DOT_LABEL = {
  attention: msg({ context: "project folder status, read after its name" })`, needs you`,
  failed: msg({ context: "project folder status, read after its name" })`, failed`,
  unread: msg({ context: "project folder status, read after its name" })`, done`,
  working: msg({ context: "project folder status, read after its name" })`, working`,
} as const;

function folderSection(group: SidebarProjectSnapshot) {
  return group.archived ? "archived" : group.pinned ? "pinned" : "open";
}

/** The folder's sidebar tree row; its thread rows name it as their parent. */
export function sidebarFolderRowId(projectKey: string) {
  return `folder:${projectKey}`;
}

/**
 * A project folder in the boring sidebar. It reads like a shelf header: a trailing
 * count and chevron, with the count only while closed and a status dot whenever hidden
 * threads need you.
 */
export const SidebarProjectFolderHeader = memo(function SidebarProjectFolderHeader(props: {
  group: SidebarProjectSnapshot;
  collapsed: boolean;
  hiddenThreads: readonly EnvironmentThreadShell[];
  onDragProject: ((key: string | null) => void) | undefined;
  draggedProject: SidebarProjectSnapshot | undefined;
  onDropProject: (group: SidebarProjectSnapshot) => void;
  onToggle: (group: SidebarProjectSnapshot) => void;
  onNewThread: (group: SidebarProjectSnapshot) => void;
  onContextMenu: (
    group: SidebarProjectSnapshot,
    position: { x: number; y: number },
    source: ContextMenuSource,
  ) => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const { group, collapsed, hiddenThreads } = props;
  const displayName = group.isScratch ? gt`General chat` : group.displayName;
  const [dragOver, setDragOver] = useState(false);
  const [cutOffName, setCutOffName] = useState<string | null>(null);
  const canDrop =
    props.onDragProject &&
    props.draggedProject &&
    props.draggedProject !== group &&
    folderSection(props.draggedProject) === folderSection(group);
  if (dragOver && !canDrop) setDragOver(false);
  const rowId = sidebarFolderRowId(group.projectKey);
  const localLastVisitedAtById = useUiStateStore((state) => state.threadLastVisitedAtById);
  const hasHiddenThreads = hiddenThreads.length > 0;
  const dot = hasHiddenThreads
    ? resolveSidebarFolderDot(
        hiddenThreads.map((thread) => ({
          ...thread,
          lastVisitedAt: resolveThreadLastVisitedAt(
            thread.lastVisitedAt,
            localLastVisitedAtById[
              scopedThreadKey(scopeThreadRef(thread.environmentId, thread.id))
            ],
          ),
        })),
      )
    : null;
  if (group.isScratch) {
    return (
      <li className="mx-2 mt-4 list-none">
        <button
          type="button"
          data-sidebar-row={rowId}
          aria-expanded={!collapsed}
          onClick={() => props.onToggle(group)}
          className="flex h-8 w-full cursor-pointer items-center justify-between rounded-md px-2 text-xs font-medium text-muted-foreground outline-none hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
        >
          {displayName}
          {collapsed && hiddenThreads.length > 0 && (
            <span className="tabular-nums">{hiddenThreads.length}</span>
          )}
        </button>
      </li>
    );
  }
  return (
    <li
      data-testid="sidebar-project-folder"
      className="group/project-folder relative mt-px me-2 ms-[calc(--spacing(2)-var(--project-indent,--spacing(0)))] list-none first:mt-0"
    >
      <button
        type="button"
        data-sidebar-row={rowId}
        data-project-folder={group.projectKey}
        aria-expanded={!collapsed}
        draggable={!!props.onDragProject}
        onDragStart={(event) => {
          event.dataTransfer.setData(PROJECT_DRAG_TYPE, "");
          event.dataTransfer.effectAllowed = "move";
          props.onDragProject?.(group.projectKey);
        }}
        onDragEnd={() => props.onDragProject?.(null)}
        onDragOver={(event) => {
          if (!canDrop || !event.dataTransfer.types.includes(PROJECT_DRAG_TYPE)) return;
          event.preventDefault();
          event.dataTransfer.dropEffect = "move";
          setDragOver(true);
        }}
        onDragLeave={(event) => {
          if (
            event.relatedTarget instanceof Node &&
            event.currentTarget.contains(event.relatedTarget)
          )
            return;
          setDragOver(false);
        }}
        onDrop={(event) => {
          if (!canDrop || !event.dataTransfer.types.includes(PROJECT_DRAG_TYPE)) return;
          event.preventDefault();
          setDragOver(false);
          props.onDropProject(group);
        }}
        data-thread-move-over={dragOver ? "" : undefined}
        onClick={() => props.onToggle(group)}
        onContextMenu={(event) => {
          event.preventDefault();
          props.onContextMenu(
            group,
            { x: event.clientX, y: event.clientY },
            contextMenuSourceOf(event),
          );
        }}
        className={cn(
          "flex h-9 w-full cursor-pointer items-center gap-3 rounded-lg text-start outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring [&[draggable=true]]:cursor-grab",
          "data-thread-move-over:bg-sidebar-row-hover data-thread-move-over:ring-1 data-thread-move-over:ring-inset data-thread-move-over:ring-primary/70",
          "ps-(--sidebar-row-content-inset) pe-3 sm:pe-2.5",
          "[--actions-inset:--spacing(18)] sm:[--actions-inset:--spacing(16)]",
          "group-hover/project-folder:pe-(--actions-inset) group-has-[[data-sidebar-action-for]:focus]/project-folder:pe-(--actions-inset) pointer-coarse:pe-(--actions-inset)",
        )}
      >
        <ProjectFavicon
          project={group}
          fallbackProjects={groupIconFallbacks(group.memberProjects, group)}
          fallbackIcon={FolderIcon}
          monogramTitle=""
          className="pointer-events-none ms-(--project-indent) size-4 shrink-0"
          defer
        />
        <SharedTooltipTrigger
          render={
            <span
              ref={(name) => {
                if (name === null) return;
                return observeResize(name, () =>
                  setCutOffName(name.scrollWidth > name.clientWidth ? displayName : null),
                );
              }}
              className="min-w-0 flex-1 truncate text-sm font-normal text-sidebar-foreground"
              dir={textDirection(displayName)}
            />
          }
          label={displayName}
          align="start"
          disabled={cutOffName !== displayName}
        >
          {displayName}
        </SharedTooltipTrigger>
        {group.pinned ? (
          <PinIcon
            aria-label={gt`Pinned`}
            role="img"
            className="h-3 w-4 shrink-0 text-sidebar-muted-foreground"
          />
        ) : null}
        {dot ? (
          <span className="flex w-4 shrink-0 justify-center">
            <span className={cn("size-1.5 rounded-full", FOLDER_DOT_CLASS_NAME[dot])} />
            <span className="sr-only">{m(FOLDER_DOT_LABEL[dot])}</span>
          </span>
        ) : null}
        {collapsed && hiddenThreads.length > 0 && (
          <span className="-mx-1 min-w-6 shrink-0 text-center text-xs tabular-nums text-sidebar-muted-foreground group-hover/project-folder:hidden group-has-[[data-sidebar-action-for]:focus]/project-folder:hidden pointer-coarse:hidden">
            {hiddenThreads.length}
          </span>
        )}
      </button>
      <span className="absolute inset-y-0 end-1.5 flex items-center gap-1.5 opacity-0 focus-within:opacity-100 group-hover/project-folder:opacity-100 pointer-coarse:opacity-100">
        <SharedTooltipTrigger
          render={
            <Button
              data-sidebar-action-for={rowId}
              size="icon-xs"
              variant="ghost-muted"
              aria-label={gt`New thread in ${{ project: displayName }}`}
              onClick={() => props.onNewThread(group)}
            />
          }
          label={
            <>
              <T>
                New thread in <Var>{displayName}</Var>
              </T>
            </>
          }
        >
          <SquarePenIcon aria-hidden />
        </SharedTooltipTrigger>
        <Button
          data-sidebar-action-for={rowId}
          size="icon-xs"
          variant="ghost-muted"
          aria-haspopup="menu"
          aria-label={gt`More actions for ${{ name: displayName }}`}
          onClick={(event) => {
            const rect = event.currentTarget.getBoundingClientRect();
            props.onContextMenu(
              group,
              { x: rect.left, y: rect.bottom },
              contextMenuSourceOf(event),
            );
          }}
        >
          <EllipsisIcon aria-hidden />
        </Button>
      </span>
    </li>
  );
});
