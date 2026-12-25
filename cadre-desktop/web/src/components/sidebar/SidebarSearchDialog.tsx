import { useGT } from "gt-react";
import {
  Clock3Icon,
  FolderIcon,
  FolderOpenIcon,
  MessageCircleIcon,
  SquarePenIcon,
  XIcon,
} from "lucide-react";
import { type KeyboardEvent, type ReactNode, useRef, useState } from "react";
import { useStore } from "zustand";
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/models";
import { scopedThreadKey, scopeThreadRef } from "@t3tools/client-runtime/environment";
import { foldSearchQuery } from "@t3tools/shared/paletteSearch";
import { useStableCallback } from "../../hooks/useStableCallback";
import { useSearchQueryHistoryStore } from "../../searchQueryHistoryStore";
import type { SidebarProjectSnapshot } from "../../sidebarProjectGrouping";
import { Button } from "../ui/button";
import { Dialog, DialogPopup, DialogTitle } from "../ui/dialog";
import { SidebarInput } from "../ui/sidebar";
import { searchResultElementId, type SearchHighlight } from "./SidebarSearchResults";

const filters = ["all", "chats", "actions", "projects"] as const;
type SearchFilter = (typeof filters)[number];
type SearchEntry = {
  key: string;
  title: string;
  icon: typeof FolderIcon;
  detail?: string | null | undefined;
  run: () => void;
};

export function SidebarSearchDialog(props: {
  highlight: SearchHighlight;
  results: readonly EnvironmentThreadShell[];
  recent: readonly EnvironmentThreadShell[];
  projects: readonly SidebarProjectSnapshot[];
  projectTitle: (thread: EnvironmentThreadShell) => string | null;
  onSelect: (thread: EnvironmentThreadShell) => void;
  onNewChat: () => void;
  newChatShortcut: string | null | undefined;
  onOpenFolder: () => void;
  onProject: (project: SidebarProjectSnapshot) => void;
  onQuery: (query: string) => void;
  onClose: () => void;
  pending: boolean;
  failed: boolean;
  children: (activeIndex: number, onHighlight: (index: number) => void) => ReactNode;
}) {
  const gt = useGT();
  const labels = {
    all: gt`All`,
    chats: gt`Chat`,
    actions: gt({ context: "search filter for quick actions" })`Actions`,
    projects: gt`Projects`,
  };
  const input = useRef<HTMLInputElement>(null);
  const viewport = useRef<HTMLDivElement>(null);
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<SearchFilter>("all");
  const history = useSearchQueryHistoryStore((state) => state.queries);
  const needle = foldSearchQuery(query.trim());
  const searching = query.trim().length > 0;
  const showChats = filter === "all" || filter === "chats";
  const matches = (title: string) => !searching || foldSearchQuery(title).includes(needle);
  const update = (value: string, next = filter) => {
    setQuery(value);
    setFilter(next);
    props.onQuery(next === "all" || next === "chats" ? value : "");
    props.highlight.setState({ key: null, isKeyboard: false, scrollIntoView: false });
    viewport.current?.scrollTo(0, 0);
    input.current?.focus();
  };
  const open = (action: () => void) => {
    if (searching) useSearchQueryHistoryStore.getState().remember(query);
    props.onClose();
    action();
  };
  const sections: { title: string; items: SearchEntry[]; clear?: boolean }[] = [];
  if (filter === "all" || filter === "actions") {
    const actions = [
      {
        key: "new",
        title: gt`New chat`,
        icon: SquarePenIcon,
        detail: props.newChatShortcut,
        run: () => open(props.onNewChat),
      },
      {
        key: "add",
        title: gt`Open folder`,
        icon: FolderOpenIcon,
        run: () => open(props.onOpenFolder),
      },
    ];
    sections.push({
      title: gt`Quick actions`,
      items: actions.filter((item) => matches(item.title)),
    });
  }
  if (!searching && showChats) {
    sections.push({
      title: labels.chats,
      items: props.recent.slice(0, filter === "all" ? 5 : 50).map((thread) => ({
        key: scopedThreadKey(scopeThreadRef(thread.environmentId, thread.id)),
        title: thread.title || gt`New chat`,
        icon: MessageCircleIcon,
        detail: props.projectTitle(thread),
        run: () => props.onSelect(thread),
      })),
    });
  }
  if (filter === "all" || filter === "projects") {
    sections.push({
      title: labels.projects,
      items: props.projects
        .filter((p) => !p.isScratch && (matches(p.displayName) || matches(p.workspaceRoot)))
        .slice(0, filter === "all" ? 5 : 50)
        .map((p) => ({
          key: `project:${p.projectKey}`,
          title: p.displayName,
          icon: FolderIcon,
          detail: p.workspaceRoot,
          run: () => open(() => props.onProject(p)),
        })),
    });
  }
  if (!searching && filter === "all" && history.length) {
    sections.push({
      title: gt`Recent searches`,
      clear: true,
      items: history.map((value) => ({
        key: `history:${value}`,
        title: value,
        icon: Clock3Icon,
        run: () => update(value),
      })),
    });
  }
  const hits = showChats && searching ? props.results : [];
  const entries = sections.flatMap((s) => s.items);
  const keys = [
    ...hits.map((t) => scopedThreadKey(scopeThreadRef(t.environmentId, t.id))),
    ...entries.map((item) => item.key),
  ];
  const highlight = useStore(props.highlight);
  const index = highlight.key === null ? -1 : keys.indexOf(highlight.key);
  const active = index < 0 && searching && keys.length ? 0 : index;
  const move = (i: number, keyboard: boolean) => {
    props.highlight.setState({
      key: keys[i] ?? null,
      isKeyboard: keyboard,
      scrollIntoView: keyboard,
    });
  };
  const hover = useStableCallback((i: number) => {
    if (active !== i) move(i, false);
  });
  const keyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    if (!keys.length) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const next = event.key === "ArrowDown" ? active + 1 : Math.max(0, active) - 1;
      move((next + keys.length) % keys.length, true);
    } else if (event.key === "Enter" && active >= 0) {
      event.preventDefault();
      const hit = hits[active];
      if (hit) props.onSelect(hit);
      else entries[active - hits.length]?.run();
    }
  };
  const clear = () => {
    useSearchQueryHistoryStore.getState().remember(query);
    update("");
  };
  const titleStyle =
    "flex h-8 items-center justify-between px-3 text-xs font-medium text-muted-foreground";
  return (
    <Dialog
      open
      onOpenChange={(value) => {
        if (!value) props.onClose();
      }}
    >
      <DialogPopup
        className="h-[min(32rem,75dvh)] max-w-3xl overflow-hidden"
        showCloseButton={false}
        bottomStickOnMobile={false}
        initialFocus={input}
      >
        <DialogTitle className="sr-only">{gt`Search threads`}</DialogTitle>
        <div className="flex min-h-14 items-center gap-2 border-b px-5">
          <SidebarInput
            nativeInput
            ref={input}
            type="text"
            dir="auto"
            value={query}
            placeholder={gt`Search Cadre`}
            aria-label={gt`Search threads`}
            onChange={(event) => update(event.currentTarget.value)}
            onKeyDown={keyDown}
            role="combobox"
            aria-autocomplete="list"
            aria-expanded={true}
            aria-controls="sidebar-thread-search-results"
            aria-activedescendant={active >= 0 ? searchResultElementId(active) : undefined}
            className="min-w-0 flex-1"
          />
          {query.length > 0 ? (
            <Button
              size="icon-sm"
              variant="ghost-muted"
              aria-label={gt`Clear thread search`}
              onClick={clear}
            >
              <XIcon />
            </Button>
          ) : null}
        </div>
        <div ref={viewport} className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-2">
          <div
            id="sidebar-thread-search-results"
            role="listbox"
            aria-label={gt`Thread search results`}
          >
            {hits.length > 0 ? (
              <div role="group" aria-label={labels.chats}>
                <div className={titleStyle}>{labels.chats}</div>
                {props.children(active, hover)}
              </div>
            ) : null}
            {sections.map(({ title, items, clear }) =>
              items.length > 0 ? (
                <div key={title} role="group" aria-label={title}>
                  <div className={titleStyle}>
                    {title}
                    {clear ? (
                      <Button
                        size="xs"
                        variant="ghost-muted"
                        onClick={() => {
                          useSearchQueryHistoryStore.getState().clear();
                          input.current?.focus();
                        }}
                      >{gt`Clear search history`}</Button>
                    ) : null}
                  </div>
                  {items.map((item) => {
                    const i = keys.indexOf(item.key);
                    const Icon = item.icon;
                    return (
                      <button
                        type="button"
                        key={item.key}
                        id={searchResultElementId(i)}
                        role="option"
                        aria-selected={i === active}
                        tabIndex={-1}
                        ref={
                          i === active && highlight.isKeyboard
                            ? (node) => {
                                node?.scrollIntoView({ block: "nearest" });
                              }
                            : undefined
                        }
                        className="flex h-10 w-full cursor-pointer items-center gap-3 rounded-lg px-3 text-left text-sm aria-selected:bg-foreground/[0.065]"
                        onPointerDown={(event) => event.preventDefault()}
                        onMouseMove={() => hover(i)}
                        onClick={item.run}
                      >
                        <Icon className="size-4 shrink-0 text-muted-foreground" aria-hidden />
                        <span className="min-w-0 flex-1 truncate" dir="auto">
                          {item.title}
                        </span>
                        {item.detail ? (
                          <span
                            className="max-w-[38%] truncate text-xs text-muted-foreground"
                            dir="auto"
                          >
                            {item.detail}
                          </span>
                        ) : null}
                      </button>
                    );
                  })}
                </div>
              ) : null,
            )}
          </div>
          {keys.length === 0 ? (
            <p role="status" className="p-8 text-center text-sm text-muted-foreground">
              {searching && showChats && props.pending
                ? gt`Searching thread messages…`
                : searching && showChats && props.failed
                  ? gt`Couldn't search thread messages`
                  : gt`No results found`}
            </p>
          ) : null}
        </div>
        <div className="flex shrink-0 gap-1 overflow-x-auto border-t p-2">
          {filters.map((id) => (
            <button
              key={id}
              type="button"
              aria-pressed={filter === id}
              onClick={() => update(query, id)}
              className="h-8 shrink-0 cursor-pointer rounded-lg px-3 text-sm text-muted-foreground hover:bg-foreground/5 aria-pressed:bg-foreground/[0.07] aria-pressed:font-medium aria-pressed:text-foreground"
            >
              {labels[id]}
            </button>
          ))}
        </div>
      </DialogPopup>
    </Dialog>
  );
}
