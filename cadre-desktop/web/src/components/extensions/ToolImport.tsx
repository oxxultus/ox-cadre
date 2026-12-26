import { availableImports, mcpReason, type ToolServer } from "@t3tools/client-runtime/extensions";
import { resolveProviderInstanceDisplayName } from "@t3tools/client-runtime/state/provider-instance-display";
import type { ExtensionCandidate, ExtensionPackage, ServerProvider } from "@t3tools/contracts";
import { useGT, useMessages } from "gt-react";
import {
  ArrowLeftIcon,
  BlocksIcon,
  BookOpenIcon,
  CheckIcon,
  RefreshCwIcon,
  SearchIcon,
  ServerIcon,
} from "lucide-react";
import { useState, type WheelEvent } from "react";
import { cn } from "../../lib/utils";
import { Button } from "../ui/button";
import { Checkbox } from "../ui/checkbox";
import { InputGroup, InputGroupAddon, InputGroupInput } from "../ui/input-group";
import { Choice } from "./Choice";
import {
  Dialog,
  DialogPopup,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogPanel,
  DialogFooter,
} from "../ui/dialog";
import "./ToolImport.css";

export type ImportTab = "skill" | "plugin" | "mcp";

function rebound(event: WheelEvent<HTMLDivElement>) {
  const box = event.currentTarget;
  const content = box.firstElementChild;
  const end = box.scrollHeight - box.clientHeight;
  const dy = event.deltaY;
  if (
    !content ||
    end <= 1 ||
    event.ctrlKey ||
    Math.abs(dy) < 6 ||
    (dy < 0 ? box.scrollTop > 0 : box.scrollTop < end - 1) ||
    matchMedia("(prefers-reduced-motion: reduce)").matches ||
    content.getAnimations().length
  )
    return;
  const offset = -Math.sign(dy) * Math.min(7, Math.sqrt(Math.abs(dy)));
  content.animate(
    [
      { transform: "translateY(0)" },
      { transform: "translateY(" + offset + "px)", offset: 0.25 },
      { transform: "translateY(0)" },
    ],
    { duration: 260, easing: "ease-out" },
  );
}

function ToolMark({ kind, active }: { kind: ImportTab; active: boolean }) {
  const Icon = active
    ? CheckIcon
    : kind === "skill"
      ? BookOpenIcon
      : kind === "plugin"
        ? BlocksIcon
        : ServerIcon;
  return (
    <span
      aria-hidden
      data-tool-import-mark=""
      className={cn(
        "grid size-8 shrink-0 place-items-center",
        active
          ? "rounded-full bg-foreground text-background"
          : "rounded-lg bg-muted text-muted-foreground",
      )}
    >
      <Icon className="size-4" />
    </span>
  );
}

export function ToolImport({
  items,
  candidates,
  servers,
  providers,
  busy,
  checked,
  setChecked,
  select,
  tab,
  setTab,
  finish,
  previous,
  refresh,
  assign,
}: {
  items: readonly ExtensionPackage[];
  candidates: readonly ExtensionCandidate[];
  servers: readonly ToolServer[];
  providers: readonly ServerProvider[];
  busy: boolean;
  checked: readonly string[];
  setChecked: (sources: string[]) => void;
  select: (selection: readonly ExtensionCandidate[]) => void;
  tab: ImportTab;
  setTab: (tab: ImportTab) => void;
  finish: () => void;
  previous: (() => void) | undefined;
  refresh: () => void;
  assign: (server: ToolServer, agent: string, enabled: boolean) => Promise<boolean>;
}) {
  const gt = useGT();
  const messages = useMessages();
  const [search, setSearch] = useState("");
  const [instance, setInstance] = useState("");
  const [confirm, setConfirm] = useState<{
    server: ToolServer;
    agent: { value: string; label: string };
  }>();
  const agents = providers
    .filter((p) => p.enabled && p.installed)
    .map((p) => ({ value: p.instanceId, label: resolveProviderInstanceDisplayName(p) }));
  const agent = agents.find((p) => p.value === instance) ?? agents[0];
  const query = search.trim().toLowerCase();
  const matches = (name: string, provider: string) =>
    !query || (name + " " + provider).toLowerCase().includes(query);
  const tabs = [
    {
      id: "skill",
      label: gt`Skills`,
      count: candidates.filter((c) => c.kind === "skill").length,
      help: gt`Reviewed skills are copied to Cadre. Your original files stay in place.`,
    },
    {
      id: "plugin",
      label: gt`Plugins`,
      count: candidates.filter((c) => c.kind === "plugin").length,
      help: gt`Link compatible skills and MCP servers. Plugins stay with their provider and changes require a new review.`,
    },
    {
      id: "mcp",
      label: "MCP",
      count: servers.length,
      help: gt`Choose servers for this agent in new projects. Existing projects keep their permissions. Credentials are not copied.`,
    },
  ] as const;
  const index = tabs.findIndex((t) => t.id === tab);
  const current = tabs[index]!;
  const visible = candidates.filter((c) => c.kind === tab && matches(c.name, c.agent));
  const available = availableImports(candidates, items);
  const selection = new Set(checked);
  const selected = available.filter((c) => selection.has(c.source));
  const shown = available.filter((c) => c.kind === tab && matches(c.name, c.agent));
  const partial = shown.some((c) => selection.has(c.source));
  const all = !!shown.length && shown.every((c) => selection.has(c.source));
  const installed = new Set(items.map((item) => item.source));
  const filtered = servers.filter((s) => matches(s.name, s.source));
  const hasTools = items.length > 0 || servers.some((s) => s.assigned.length > 0);
  const toggle = (rows: readonly ExtensionCandidate[], value: boolean) => {
    const next = new Set(checked);
    for (const row of rows) {
      if (value) next.add(row.source);
      else next.delete(row.source);
    }
    setChecked([...next]);
  };
  return (
    <div className="flex min-w-0 flex-col gap-4">
      <div data-cadre-panel="tabs" className="rounded-xl bg-muted/80 p-1">
        <div role="group" aria-label={gt`Tools`} className="relative grid grid-cols-3">
          <span
            aria-hidden
            data-tool-import-indicator=""
            className="absolute inset-y-0 start-0 w-1/3 rounded-lg bg-background shadow-xs ring-1 ring-black/5"
            style={{ transform: "translateX(" + index * 100 + "%)" }}
          />
          {tabs.map((t) => (
            <button
              key={t.id}
              type="button"
              aria-pressed={tab === t.id}
              className="relative flex h-9 min-w-0 items-center justify-center gap-2 rounded-lg px-1 font-medium text-muted-foreground hover:text-foreground aria-pressed:text-foreground"
              onClick={() => {
                setTab(t.id);
                setSearch("");
              }}
            >
              <span className="truncate">{t.label}</span>
              <span className="text-xs text-muted-foreground tabular-nums">{t.count}</span>
            </button>
          ))}
        </div>
      </div>
      <p className="text-pretty leading-relaxed text-muted-foreground">{current.help}</p>
      <div className="flex flex-wrap items-center gap-2">
        <div className="min-w-40 flex-1">
          <InputGroup>
            <InputGroupInput
              aria-label={gt`Search tools`}
              placeholder={gt`Search tools`}
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
            <InputGroupAddon>
              <SearchIcon />
            </InputGroupAddon>
          </InputGroup>
        </div>
        {tab === "mcp" && agent ? (
          <Choice label={gt`Agent`} options={agents} value={agent.value} onChange={setInstance} />
        ) : null}
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label={gt`Refresh`}
          disabled={busy}
          onClick={refresh}
        >
          <RefreshCwIcon />
        </Button>
      </div>
      <section data-cadre-panel="import" aria-label={current.label} className="rounded-xl border">
        {tab !== "mcp" && shown.length > 0 && (
          <label className="flex cursor-pointer items-center gap-3 border-b px-4 py-3 text-xs font-medium">
            <Checkbox
              checked={all}
              indeterminate={!all && partial}
              disabled={busy}
              onCheckedChange={() => toggle(shown, !all)}
            />
            {all
              ? gt`Deselect all`
              : gt({ context: "all available import candidates" })`Select all`}
            <span className="ms-auto text-muted-foreground tabular-nums">
              {shown.filter((c) => selection.has(c.source)).length} / {shown.length}
            </span>
          </label>
        )}
        <div
          key={tab}
          data-tool-import-scroll=""
          className="max-h-[min(36dvh,24rem)] overflow-y-auto overscroll-contain rounded-xl"
          onWheel={rebound}
        >
          <div data-tool-import-rows="" className="divide-y divide-border/60">
            {tab === "mcp"
              ? filtered.map((server) => {
                  const checked = !!agent && server.assigned.includes(agent.value);
                  const stale = !!agent && server.stale.includes(agent.value);
                  return (
                    <div key={server.id} className="flex items-center gap-3 px-4 py-2.5">
                      <ToolMark kind="mcp" active={checked} />
                      <div className="min-w-0 flex-1">
                        <div className="truncate font-medium">{server.name}</div>
                        <p className="truncate text-xs text-muted-foreground">
                          {server.source} ·{" "}
                          {server.reason || stale ? mcpReason(server, messages) : server.summary}
                        </p>
                      </div>
                      <Button
                        size="sm"
                        disabled={!agent || busy || (!!server.reason && !stale && !checked)}
                        variant={checked || stale ? "ghost" : "outline"}
                        onClick={() => {
                          if (!agent) return;
                          if (checked || stale) void assign(server, agent.value, false);
                          else setConfirm({ server, agent });
                        }}
                      >
                        {checked || stale ? gt`Disconnect` : gt`Connect`}
                      </Button>
                    </div>
                  );
                })
              : visible.map((c) => {
                  const exists = installed.has(c.source);
                  const native = c.kind === "plugin" && c.shareable !== true;
                  const selected = selection.has(c.source) && !native;
                  return (
                    <label
                      key={c.source}
                      aria-description={c.source}
                      className={cn(
                        "flex items-center gap-3 px-4 py-2.5",
                        !exists && !native && "cursor-pointer hover:bg-muted/50",
                      )}
                    >
                      <Checkbox
                        disabled={busy || exists || native}
                        checked={exists || selected}
                        onCheckedChange={(v) => toggle([c], !!v)}
                      />
                      <ToolMark kind={c.kind} active={exists || selected} />
                      <span className="min-w-0 flex-1 truncate font-medium">{c.name}</span>
                      <span className="shrink-0 text-xs text-muted-foreground">
                        {c.agent}
                        {exists
                          ? " · " + (c.kind === "plugin" ? gt`Linked` : gt`Installed`)
                          : native
                            ? " · " + gt`Provider only`
                            : ""}
                      </span>
                    </label>
                  );
                })}
            {!(tab === "mcp" ? filtered : visible).length && (
              <p className="px-4 py-10 text-center text-muted-foreground">
                {query ? gt`No matching tools.` : gt`No tools found in this category.`}
              </p>
            )}
          </div>
        </div>
      </section>
      {tab === "mcp" && !agent && (
        <p className="text-muted-foreground">{gt`Connect an agent before sharing MCP servers.`}</p>
      )}
      <div className="flex flex-wrap items-center justify-end gap-2">
        {previous && (
          <div className="me-auto">
            <Button variant="ghost" disabled={busy} onClick={previous}>
              <ArrowLeftIcon />
              {gt`Back`}
            </Button>
          </div>
        )}
        {selected.length > 0 ? (
          <>
            <Button
              variant="ghost"
              disabled={busy}
              onClick={() => setChecked([])}
            >{gt`Clear selection`}</Button>
            <Button disabled={busy} onClick={() => select(selected)}>
              {gt`Inspect selected`} ({selected.length})
            </Button>
          </>
        ) : (
          <Button disabled={busy} onClick={finish}>
            {previous ? (hasTools ? gt`Continue` : gt`Skip`) : gt`Done`}
          </Button>
        )}
      </div>
      <Dialog
        open={!!confirm}
        onOpenChange={(open) => {
          if (!open) setConfirm(undefined);
        }}
      >
        <DialogPopup showCloseButton={false}>
          {confirm && (
            <>
              <DialogHeader>
                <DialogTitle>{confirm.server.name}</DialogTitle>
                <DialogDescription>
                  {confirm.server.source} → {confirm.agent.label} · {gt`New projects`}
                </DialogDescription>
              </DialogHeader>
              <DialogPanel>
                <div className="space-y-3 text-sm">
                  <code className="block rounded-lg bg-muted p-3 text-xs break-all whitespace-pre-wrap">
                    {confirm.server.summary}
                  </code>
                  <p>{gt`Allow this server in future projects? A local command runs with your account permissions. A remote server receives the data sent to its tools.`}</p>
                </div>
              </DialogPanel>
              <DialogFooter>
                <Button
                  variant="outline"
                  disabled={busy}
                  onClick={() => setConfirm(undefined)}
                >{gt`Cancel`}</Button>
                <Button
                  disabled={busy}
                  onClick={async () => {
                    await assign(confirm.server, confirm.agent.value, true);
                    setConfirm(undefined);
                  }}
                >{gt`Allow for new projects`}</Button>
              </DialogFooter>
            </>
          )}
        </DialogPopup>
      </Dialog>
    </div>
  );
}
