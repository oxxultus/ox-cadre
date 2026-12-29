import { useGT } from "gt-react";
import { useState } from "react";
import {
  ChevronRightIcon,
  EllipsisIcon,
  LayersIcon,
  FolderPlusIcon,
  PlusIcon,
  Trash2Icon,
} from "lucide-react";
import {
  isSectionNameAvailable,
  projectSectionFor,
  saveProjectSection,
  sectionMembership,
  sectionProjectKeys,
  toggleSectionSelection,
  type ProjectSection,
  type ProjectSections,
} from "@t3tools/client-runtime/state/project-sections";
import type { SidebarProjectSnapshot } from "../../sidebarProjectGrouping";
import { cn } from "../../lib/utils";
import { Button } from "../ui/button";
import { Checkbox } from "../ui/checkbox";
import { Input } from "../ui/input";
import {
  Dialog,
  DialogPopup,
  DialogHeader,
  DialogTitle,
  DialogFooter,
  DialogPanel,
} from "../ui/dialog";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";
import { PROJECT_DRAG_TYPE } from "./SidebarProjectFolderHeader";

export function ProjectSectionHeader(props: {
  section: ProjectSection | null;
  expanded: boolean;
  count?: number;
  dragging: boolean;
  onDrop: () => void;
  onToggle: () => void;
  onEdit: () => void;
  onAddProject?: () => void;
}) {
  const gt = useGT();
  const [over, setOver] = useState(false);
  if (!props.dragging && over) setOver(false);
  const title = props.section?.name ?? gt`Projects`;
  const edit = props.section ? gt`Edit project group` : gt`New project group`;
  return (
    <div
      data-project-section={props.section?.id ?? "projects"}
      className={cn(
        "group/projects flex items-center gap-0.5 rounded-lg pe-1 text-xs text-muted-foreground",
        props.section
          ? "mx-2 ps-5 font-medium hover:bg-sidebar-row-hover"
          : "mx-1 mt-3 ps-3.5 font-semibold sm:ps-3",
        over && "bg-sidebar-row-hover ring-1 ring-inset ring-foreground/25",
      )}
      onDragOver={(event) => {
        if (!props.dragging || !event.dataTransfer.types.includes(PROJECT_DRAG_TYPE)) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = "move";
        setOver(true);
      }}
      onDragLeave={(event) => {
        if (!(
          event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget)
        ))
          setOver(false);
      }}
      onDrop={(event) => {
        if (!props.dragging || !event.dataTransfer.types.includes(PROJECT_DRAG_TYPE)) return;
        event.preventDefault();
        event.stopPropagation();
        setOver(false);
        props.onDrop();
      }}
    >
      <button
        type="button"
        aria-label={title}
        aria-expanded={props.expanded}
        className={cn(
          "flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 rounded-md text-start outline-none hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
          props.section ? "h-7 text-sidebar-foreground/85" : "h-8",
        )}
        onClick={props.onToggle}
      >
        <ChevronRightIcon
          aria-hidden
          className={cn("size-3 shrink-0", props.expanded && "rotate-90")}
        />
        {props.section && (
          <LayersIcon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
        )}
        <span className="truncate">{title}</span>
        {!props.expanded && props.count !== undefined && (
          <span className="text-2xs font-normal text-muted-foreground tabular-nums">
            {props.count}
          </span>
        )}
      </button>
      <SharedTooltipTrigger
        label={edit}
        render={
          <Button size="icon-sm" variant="ghost-muted" aria-label={edit} onClick={props.onEdit} />
        }
      >
        {props.section ? <EllipsisIcon aria-hidden /> : <FolderPlusIcon aria-hidden />}
      </SharedTooltipTrigger>
      {props.onAddProject ? (
        <SharedTooltipTrigger
          label={gt`Add project`}
          render={
            <Button
              size="icon-sm"
              variant="ghost-muted"
              aria-label={gt`Add project`}
              onClick={props.onAddProject}
            />
          }
        >
          <PlusIcon aria-hidden />
        </SharedTooltipTrigger>
      ) : null}
    </div>
  );
}

export function ProjectSectionEditor(props: {
  section: ProjectSection | null;
  sections: ProjectSections;
  projects: readonly SidebarProjectSnapshot[];
  onChange: (sections: ProjectSections) => void;
  onClose: () => void;
}) {
  const gt = useGT();
  const { section, sections, projects, onClose, onChange } = props;
  const [name, setName] = useState(section?.name ?? "");
  const [selected, setSelected] = useState(() => new Set(section?.projects));
  const [deleting, setDeleting] = useState(false);
  const [query, setQuery] = useState("");
  const id = section?.id ?? null;
  const valid = isSectionNameAvailable(sections, id, name);
  const membership = sectionMembership(sections);
  const candidates = projects.filter((p) => !p.isScratch && !p.archived);
  const search = query.trim().normalize().toLowerCase();
  const visible = candidates.filter((p) =>
    (p.displayName + " " + p.workspaceRoot).normalize().toLowerCase().includes(search),
  );
  const submit = () => {
    if (deleting) onChange(sections.filter((s) => s.id !== id));
    else if (valid) onChange(saveProjectSection(sections, id, name, selected));
    else return;
    onClose();
  };
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogPopup className="max-w-[26rem]">
        <DialogHeader>
          <DialogTitle>
            {deleting ? gt`Delete group` : section ? gt`Edit project group` : gt`New project group`}
          </DialogTitle>
        </DialogHeader>
        <DialogPanel>
          {deleting ? (
            <div className="space-y-2">
              <strong className="block truncate">{section?.name}</strong>
              <p className="text-sm text-muted-foreground">{gt`Projects and chats will be kept.`}</p>
            </div>
          ) : (
            <div className="grid gap-3">
              <Input
                aria-label={gt`Group name`}
                placeholder={gt`Group name`}
                maxLength={60}
                value={name}
                onChange={(e) => setName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.nativeEvent.isComposing) submit();
                }}
              />
              {name.trim() && !valid ? (
                <p
                  role="alert"
                  className="text-xs text-destructive"
                >{gt`This name is already in use.`}</p>
              ) : null}
              {candidates.length > 0 ? (
                <div className="grid gap-1.5">
                  <div className="flex items-center justify-between text-xs font-medium text-muted-foreground">
                    <span>{gt`Projects`}</span>
                    <span>
                      {
                        candidates.filter((p) =>
                          sectionProjectKeys(p.memberProjectRefs).some((k) => selected.has(k)),
                        ).length
                      }{" "}
                      / {candidates.length}
                    </span>
                  </div>
                  {candidates.length > 7 && (
                    <Input
                      type="search"
                      aria-label={gt`Search projects`}
                      placeholder={gt`Search projects`}
                      value={query}
                      onChange={(e) => setQuery(e.target.value)}
                    />
                  )}
                  <div className="max-h-[min(36vh,17rem)] overflow-y-auto">
                    {visible.map((p) => {
                      const keys = sectionProjectKeys(p.memberProjectRefs);
                      const current = projectSectionFor(membership, p.memberProjectRefs);
                      return (
                        <label
                          key={p.projectKey}
                          className="flex min-h-9 cursor-pointer items-center gap-2.5 rounded-lg px-2 py-1 text-sm hover:bg-accent"
                        >
                          <Checkbox
                            checked={keys.some((k) => selected.has(k))}
                            onCheckedChange={(checked) =>
                              setSelected((prev) => toggleSectionSelection(prev, keys, checked))
                            }
                          />
                          <span className="min-w-0 flex-1 truncate">{p.displayName}</span>
                          {current && current.id !== id && (
                            <span className="max-w-32 truncate text-xs text-muted-foreground">
                              {current.name}
                            </span>
                          )}
                        </label>
                      );
                    })}
                    {visible.length === 0 && (
                      <p className="py-3 text-sm text-muted-foreground">{gt`No matching projects`}</p>
                    )}
                  </div>
                </div>
              ) : null}
            </div>
          )}
        </DialogPanel>
        <DialogFooter>
          {section && !deleting ? (
            <div className="me-auto">
              <Button
                size="icon-sm"
                variant="ghost"
                aria-label={gt`Delete group`}
                onClick={() => setDeleting(true)}
              >
                <Trash2Icon aria-hidden />
              </Button>
            </div>
          ) : null}
          <Button
            variant="outline"
            onClick={deleting ? () => setDeleting(false) : onClose}
          >{gt`Cancel`}</Button>
          <Button
            variant={deleting ? "destructive" : "default"}
            disabled={!deleting && !valid}
            onClick={submit}
          >
            {deleting ? gt`Delete group` : section ? gt`Save` : gt`Create`}
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}
