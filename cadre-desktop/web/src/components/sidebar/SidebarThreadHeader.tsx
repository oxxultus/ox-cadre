import { useGT } from "gt-react";
import { SearchIcon, SquarePenIcon } from "lucide-react";
import type { MouseEvent as ReactMouseEvent, ReactNode } from "react";
import { Button } from "../ui/button";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";
import { SidebarBrand, SidebarQuickLinks } from "./SidebarChrome";

export interface SidebarThreadHeaderProps {
  projectsHeader: ReactNode;
  activity: ReactNode;
  onNewThread: (event: ReactMouseEvent) => void;
  newThreadDisabled: boolean;
  newThreadShortcutLabel: string | null | undefined;
  newThreadInProjectShortcutLabel: string | null | undefined;
  showNewThreadInProjectHint: boolean;
  onSearch: () => void;
}

export function SidebarThreadHeader({
  projectsHeader,
  activity,
  onNewThread,
  newThreadDisabled,
  newThreadShortcutLabel,
  newThreadInProjectShortcutLabel,
  showNewThreadInProjectHint,
  onSearch,
}: SidebarThreadHeaderProps) {
  const gt = useGT();
  const newThreadLabel = newThreadShortcutLabel
    ? gt`New thread (${{ shortcut: newThreadShortcutLabel }})`
    : gt`New thread`;

  return (
    <div className="isolate flex flex-col gap-0.5 px-1">
      <div className="@container/brand mb-2 flex h-10 items-center gap-1">
        <SidebarBrand />
        <div className="ms-auto flex min-w-0 items-center gap-1 pointer-coarse:gap-3">
          {activity}
          <Button
            size="icon-sm"
            variant="ghost-muted"
            aria-label={gt`Search threads`}
            aria-haspopup="dialog"
            onClick={onSearch}
          >
            <SearchIcon aria-hidden />
          </Button>
        </div>
      </div>
      <SharedTooltipTrigger
        label={
          showNewThreadInProjectHint
            ? newThreadInProjectShortcutLabel
              ? gt`New thread in current project: Shift+click (${{ shortcut: newThreadInProjectShortcutLabel }})`
              : gt`New thread in current project: Shift+click`
            : newThreadLabel
        }
        render={
          <button
            type="button"
            aria-label={gt`New thread`}
            className="flex h-9 w-full cursor-pointer items-center gap-3 rounded-lg px-3 text-sm font-medium hover:bg-sidebar-row-hover disabled:opacity-50"
            disabled={newThreadDisabled}
            onClick={onNewThread}
          />
        }
      >
        <SquarePenIcon className="size-4" />
        <span className="truncate">{gt`New chat`}</span>
        <span className="ms-auto text-xs font-normal text-muted-foreground">
          {newThreadShortcutLabel}
        </span>
      </SharedTooltipTrigger>
      <SidebarQuickLinks />
      {projectsHeader}
    </div>
  );
}
