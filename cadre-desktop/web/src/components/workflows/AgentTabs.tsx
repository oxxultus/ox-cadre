import { useLayoutEffect, useRef, useState } from "react";
import { useGT } from "gt-react";
import { Bot, LayoutGrid, Plus, Search, UsersRound } from "lucide-react";
import { matchesAgentTab, moveAgentTab, type AgentTab } from "@t3tools/client-runtime/workflows";
import { observeResize } from "../../lib/observeResize";
import { cn } from "../../lib/utils";
import { COLLAPSED_SIDEBAR_TITLEBAR_INSET_CLASS } from "../../workspaceTitlebar";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Popover, PopoverTrigger, PopoverPopup } from "../ui/popover";

export function Avatar({
  member,
  room = false,
  large = false,
  photo,
}: {
  member: string;
  room?: boolean;
  large?: boolean;
  photo?: string | undefined;
}) {
  if (!room && photo?.startsWith("data:image/jpeg;base64,"))
    return (
      <img
        draggable={false}
        className={cn("shrink-0 rounded-full object-cover", large ? "size-11" : "size-6")}
        src={photo}
        alt=""
      />
    );
  const colors = [
    "bg-teal-500/15 text-teal-700 dark:text-teal-300",
    "bg-orange-500/15 text-orange-700 dark:text-orange-300",
    "bg-violet-500/15 text-violet-700 dark:text-violet-300",
    "bg-sky-500/15 text-sky-700 dark:text-sky-300",
  ];
  return (
    <span
      className={cn(
        "inline-flex shrink-0 items-center justify-center",
        large ? "size-11 rounded-2xl" : "size-6 rounded-lg",
        colors[member.charCodeAt(0) % colors.length],
      )}
    >
      {room ? <UsersRound size={16} /> : <Bot size={large ? 27 : 17} />}
    </span>
  );
}

export function GroupAvatar({
  tab,
  tabs,
  large = false,
}: {
  tab: AgentTab;
  tabs: AgentTab[];
  large?: boolean;
}) {
  return (
    <span className="flex shrink-0 items-center -space-x-2" aria-hidden="true">
      {tab.members.slice(0, large ? 6 : 3).map((member) => (
        <span className="flex rounded-xl bg-card ring-2 ring-card" key={member.id}>
          <Avatar
            member={member.name}
            large={large}
            photo={tabs.find((t) => t.id === member.id)?.access.avatar}
          />
        </span>
      ))}
    </span>
  );
}
export function loadOrder(key: string): string[] | undefined {
  try {
    const list: unknown = JSON.parse(localStorage.getItem(key) ?? "null");
    return Array.isArray(list)
      ? list.filter((id): id is string => typeof id === "string")
      : undefined;
  } catch {
    return undefined;
  }
}

export function AgentTabs({
  tabs,
  active,
  open,
  reorder,
  canEdit,
  showLibrary,
  visible,
}: {
  tabs: AgentTab[];
  active: string | undefined;
  open: (tab: string) => void;
  reorder: (order: string[]) => void;
  canEdit: boolean;
  showLibrary: () => void;
  visible: boolean;
}) {
  const gt = useGT();
  const [adding, add] = useState(false);
  const [shown, toggle] = useState(false),
    [search, filter] = useState("");
  const [drag, setDrag] = useState(""),
    [target, setTarget] = useState("");
  const current = useRef<HTMLButtonElement>(null);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- Keep the active tab inside the scrollable strip.
  useLayoutEffect(() => {
    const tab = current.current;
    if (!active || !tab?.parentElement) return;
    const reveal = () => tab.scrollIntoView({ inline: "nearest", block: "nearest" });
    reveal();
    return observeResize([tab.parentElement, tab], reveal);
  }, [active]);
  const results = tabs.filter((tab) => matchesAgentTab(tab, search));
  const hint = gt`Drag to reorder or use Alt and the arrow keys.`;
  return (
    <nav
      aria-label={gt`Agents`}
      className={cn(
        "flex shrink-0 items-center gap-1.5 pb-2",
        COLLAPSED_SIDEBAR_TITLEBAR_INSET_CLASS,
      )}
    >
      <div className="flex min-w-0 flex-1 gap-1.5 overflow-x-auto px-1 py-1.5 [scrollbar-width:thin]">
        {tabs.map((t, i) => (
          <button
            key={t.id}
            ref={t.id === active ? current : null}
            type="button"
            aria-description={hint}
            draggable
            aria-pressed={active === t.id}
            aria-keyshortcuts="Alt+ArrowLeft Alt+ArrowRight"
            onDragStart={(e) => {
              e.dataTransfer.effectAllowed = "move";
              e.dataTransfer.setData("text/plain", t.id);
              setDrag(t.id);
            }}
            onDragOver={(e) => {
              if (drag) {
                e.preventDefault();
                setTarget(t.id);
                e.dataTransfer.dropEffect = "move";
              }
            }}
            onDragEnd={() => {
              setDrag("");
              setTarget("");
            }}
            onDrop={(e) => {
              if (drag) {
                e.preventDefault();
                reorder(moveAgentTab(tabs, drag, t.id));
                setDrag("");
                setTarget("");
              }
            }}
            onKeyDown={(e) => {
              if (!e.altKey || !["ArrowLeft", "ArrowRight"].includes(e.key)) return;
              e.preventDefault();
              const to = tabs[i + (e.key === "ArrowLeft" ? -1 : 1)];
              if (to) reorder(moveAgentTab(tabs, t.id, to.id));
            }}
            onClick={() => open(t.id)}
            className={cn(
              "flex h-10 min-w-25 shrink-0 cursor-grab items-center gap-2 rounded-xl bg-card/40 px-3 text-sm text-muted-foreground hover:bg-card/70 aria-pressed:bg-card aria-pressed:font-semibold aria-pressed:text-foreground aria-pressed:shadow-sm",
              target === t.id && target !== drag && "ring-2 ring-foreground/30 ring-inset",
              drag === t.id && "opacity-50",
            )}
          >
            {t.room ? (
              <GroupAvatar tab={t} tabs={tabs} />
            ) : (
              <Avatar member={t.title} photo={t.access.avatar} />
            )}
            <span className="max-w-40 truncate">{t.title}</span>
          </button>
        ))}
      </div>
      {tabs.length ? (
        <Popover
          open={shown}
          onOpenChange={(v) => {
            toggle(v);
            filter("");
          }}
        >
          <PopoverTrigger
            render={
              <Button
                size="icon-sm"
                variant="ghost"
                aria-label={gt`Find a tab`}
                title={gt`Find a tab`}
              />
            }
          >
            <Search />
          </PopoverTrigger>
          <PopoverPopup width="md" align="end">
            <Input
              placeholder={gt`Search agents and chats`}
              value={search}
              onChange={(e) => filter(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.nativeEvent.isComposing && results[0]) {
                  open(results[0].id);
                  toggle(false);
                }
              }}
            />
            <div className="mt-2 max-h-72 overflow-y-auto">
              {results.map((t) => (
                <button
                  key={t.id}
                  type="button"
                  aria-pressed={active === t.id}
                  className="flex w-full items-center gap-3 rounded-lg px-2 py-2 text-left text-sm hover:bg-muted aria-pressed:bg-muted"
                  onClick={() => {
                    open(t.id);
                    toggle(false);
                  }}
                >
                  {t.room ? (
                    <GroupAvatar tab={t} tabs={tabs} />
                  ) : (
                    <Avatar member={t.title} photo={t.access.avatar} />
                  )}
                  <span className="grid min-w-0">
                    <strong className="truncate">{t.title}</strong>
                    <small className="truncate text-muted-foreground">
                      {t.room ? t.members.map((m) => m.name).join(" · ") : t.access.description}
                    </small>
                  </span>
                </button>
              ))}
              {!results.length ? <p className="py-3 text-sm">{gt`No matches`}</p> : null}
            </div>
            <small className="mt-2 block text-muted-foreground">{hint}</small>
          </PopoverPopup>
        </Popover>
      ) : null}
      {canEdit ? (
        <Popover open={adding} onOpenChange={add}>
          <PopoverTrigger
            render={
              <Button
                variant="secondary"
                size="icon"
                title={gt`New tab`}
                aria-label={gt`New tab`}
              />
            }
          >
            <Plus />
          </PopoverTrigger>
          <PopoverPopup width="sm" align="end">
            <div className="grid gap-1">
              <Button
                variant="ghost"
                onClick={() => {
                  add(false);
                  open("new");
                }}
              >
                <Bot />
                {gt`New agent`}
              </Button>
              <Button
                variant="ghost"
                disabled={tabs.filter((t) => !t.room && t.allowed).length < 2}
                onClick={() => {
                  add(false);
                  open("room");
                }}
              >
                <UsersRound />
                {gt`Group chat`}
              </Button>
            </div>
          </PopoverPopup>
        </Popover>
      ) : null}
      <Button
        variant={visible ? "secondary" : "ghost"}
        size="icon-sm"
        aria-label={gt`Mini apps`}
        title={gt`Mini apps`}
        aria-pressed={visible}
        onClick={showLibrary}
      >
        <LayoutGrid />
      </Button>
    </nav>
  );
}
