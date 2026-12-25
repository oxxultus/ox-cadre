import { useGT } from "gt-react";
import { PlusIcon, SearchIcon, SquarePenIcon } from "lucide-react";
import type { MouseEvent as ReactMouseEvent, ReactNode } from "react";
import { Button } from "../ui/button";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";
import { SidebarBrand, SidebarQuickLinks } from "./SidebarChrome";

export interface SidebarThreadHeaderProps {
  onAddProject: () => void;
  projectScope: ReactNode;
  onNewThread: (event: ReactMouseEvent) => void;
  newThreadDisabled: boolean;
  newThreadShortcutLabel: string | null | undefined;
  newThreadInProjectShortcutLabel: string | null | undefined;
  showNewThreadInProjectHint: boolean;
  onSearch: () => void;
}

export function SidebarThreadHeader({
  onAddProject,
  projectScope,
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
      <div className="mb-2 flex h-10 items-center gap-1">
        <SidebarBrand />
        <div className="ms-auto flex items-center gap-1 pointer-coarse:gap-3">
          {projectScope}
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
            className="mt-1 flex h-9 w-full cursor-pointer items-center gap-3 rounded-lg px-3 text-sm font-medium hover:bg-sidebar-row-hover disabled:opacity-50"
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
      <div className="mx-1 mt-4 flex items-center justify-between ps-2 text-xs font-medium text-muted-foreground">
        {gt`Projects`}
        <Button
          size="icon-sm"
          variant="ghost-muted"
          aria-label={gt`Add project`}
          onClick={onAddProject}
        >
          <PlusIcon />
        </Button>
      </div>
    </div>
  );
}
