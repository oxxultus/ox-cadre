import { useLayoutEffect, useRef, useState } from "react";
import { useGT } from "gt-react";
import { Bot, LayoutGrid, Plus, Search, UsersRound } from "lucide-react";
import { matchesAgentTab, moveAgentTab, type AgentTab } from "@t3tools/client-runtime/workflows";
import { cn } from "../../lib/utils";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Popover, PopoverTrigger, PopoverPopup } from "../ui/popover";

export function Avatar({
  member,
  room = false,
  photo,
}: {
  member: string;
  room?: boolean;
  photo?: string | undefined;
}) {
  if (!room && photo?.startsWith("data:image/jpeg;base64,"))
    return <img draggable={false} className="size-6 shrink-0 rounded-full" src={photo} alt="" />;
  const colors = [
    "bg-teal-500/15 text-teal-700 dark:text-teal-300",
    "bg-orange-500/15 text-orange-700 dark:text-orange-300",
    "bg-violet-500/15 text-violet-700 dark:text-violet-300",
    "bg-sky-500/15 text-sky-700 dark:text-sky-300",
  ];
  return (
    <span
      className={cn(
        "inline-flex size-6 shrink-0 items-center justify-center rounded-lg",
        colors[member.charCodeAt(0) % colors.length],
      )}
    >
      {room ? <UsersRound size={16} /> : <Bot size={17} />}
    </span>
  );
}

export function loadOrder(key: string): string[] {
  try {
    const list: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
    return Array.isArray(list) ? list.filter((id): id is string => typeof id === "string") : [];
  } catch {
    return [];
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
  const [shown, toggle] = useState(false),
    [search, filter] = useState("");
  const [drag, setDrag] = useState(""),
    [target, setTarget] = useState("");
  const current = useRef<HTMLButtonElement>(null);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- Keep the active tab inside the scrollable strip.
  useLayoutEffect(() => {
    if (active) current.current?.scrollIntoView({ inline: "nearest", block: "nearest" });
  }, [active]);
  const results = tabs.filter((tab) => matchesAgentTab(tab, search));
  const hint = gt`Drag to reorder or use Alt and the arrow keys.`;
  return (
    <nav aria-label={gt`Agents`} className="flex shrink-0 items-center gap-1 border-b pb-2">
      <div className="flex min-w-0 flex-1 gap-1 overflow-x-auto py-1 [scrollbar-width:thin]">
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
              "flex h-10 shrink-0 cursor-grab items-center gap-2 rounded-xl px-3 text-sm hover:bg-muted/60 aria-pressed:bg-muted aria-pressed:font-semibold",
              target === t.id && target !== drag && "ring-2 ring-foreground/30 ring-inset",
              drag === t.id && "opacity-50",
            )}
          >
            <Avatar member={t.title} room={t.room} photo={t.access.avatar} />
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
                  <Avatar member={t.title} room={t.room} photo={t.access.avatar} />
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
        <>
          <Button
            variant="ghost"
            size="sm"
            title={gt`New agent`}
            aria-label={gt`New agent`}
            onClick={() => open("new")}
          >
            <Plus />
            <span className="hidden xl:inline">{gt`New agent`}</span>
          </Button>
          <Button
            variant="ghost"
            size="sm"
            title={gt`Group chat`}
            aria-label={gt`Group chat`}
            disabled={tabs.filter((t) => !t.room && t.allowed).length < 2}
            onClick={() => open("room")}
          >
            <UsersRound />
            <span className="hidden xl:inline">{gt`Group chat`}</span>
          </Button>
        </>
      ) : null}
      <Button
        variant={visible ? "secondary" : "outline"}
        size="sm"
        aria-pressed={visible}
        onClick={showLibrary}
      >
        <LayoutGrid />
        {gt`Mini apps`}
      </Button>
    </nav>
  );
}
