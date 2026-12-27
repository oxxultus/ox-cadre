import { resolveProviderInstanceDisplayName } from "@t3tools/client-runtime/state/provider-instance-display";
import {
  assignMcp,
  toolAssignment,
  toolAgentRequest,
  type AssignableTool,
  mcpReason,
  toolRows,
  type ToolFilter,
  type ToolServer,
  hasExtensionTools,
  pluginLibrary,
  extensionErrorMessage,
  extensionFindings,
  runExtensionImport,
  type ImportResult,
  extensionCatalog as catalog,
  extensionInstallRequest,
} from "@t3tools/client-runtime/extensions";
import { useAtomValue } from "@effect/atom-react";
import {
  type EnvironmentId,
  type ExtensionCandidate,
  type ExtensionInspection,
  type ExtensionPackage,
  type ExtensionReply,
  type ExtensionRequest,
  type ServerProvider,
} from "@t3tools/contracts";
import * as Cause from "effect/Cause";
import { useGT, useMessages } from "gt-react";
import {
  ArrowLeftIcon,
  ChevronRightIcon,
  BlocksIcon,
  DatabaseIcon,
  ServerIcon,
  Settings2Icon,
  GithubIcon,
  CloudIcon,
  FigmaIcon,
  PencilRulerIcon,
  FileTextIcon,
  PackageIcon,
  BracesIcon,
  PaintbrushIcon,
  GlobeIcon,
  MusicIcon,
  ChartColumnIcon,
  MessagesSquareIcon,
  BookOpenIcon,
  CheckIcon,
  DownloadIcon,
  FolderOpenIcon,
  GitBranchIcon,
  PlusIcon,
  RefreshCwIcon,
  SearchIcon,
  Trash2Icon,
  UnlinkIcon,
} from "lucide-react";
import { lazy, Suspense, useEffect, useEffectEvent, useRef, useState } from "react";
import { useEnvironments, usePrimaryEnvironmentId } from "../../state/environments";
import { useProjects } from "../../state/entities";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { cn } from "../../lib/utils";
import { SectionTabs } from "../SectionTabs";
import { Button } from "../ui/button";
import { Switch } from "../ui/switch";
import { Checkbox } from "../ui/checkbox";
import { Input } from "../ui/input";
import { InputGroup, InputGroupAddon, InputGroupInput } from "../ui/input-group";
import { Choice } from "./Choice";
import { Skeleton } from "../ui/skeleton";
import {
  Dialog,
  DialogPopup,
  DialogPanel,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
} from "../ui/dialog";
import { WorkspacePanel } from "../WorkspacePanel";
import { WorkspacePageHeader } from "../WorkspacePageHeader";
import { ToolImport, type ImportTab } from "./ToolImport";
import { Connectors } from "./Connectors";
import { Inspection } from "./Inspection";

const ExtensionMcp = lazy(() => import("./ExtensionMcp"));
type Tab = ToolFilter | "connector";
type Mode = "library" | "import" | "add" | "servers";
type AddMethod = "github" | "catalog" | "folder";
type Dispatch = (input: ExtensionRequest) => Promise<ExtensionReply | undefined>;
type Props = { environmentId: EnvironmentId; onDone?: () => void; onPrevious?: () => void };
function PluginIcon({
  name,
  icon,
  small = false,
}: {
  name: string;
  icon?: string | undefined;
  small?: boolean;
}) {
  const key = name.toLowerCase();
  const match = [
    [/github|git-hub/, GithubIcon, "bg-zinc-900 text-white dark:bg-zinc-700"],
    [/figma/, FigmaIcon, "bg-violet-100 text-violet-700 dark:bg-violet-950 dark:text-violet-300"],
    [
      /drive|cloud|storage/,
      CloudIcon,
      "bg-blue-100 text-blue-700 dark:bg-blue-950 dark:text-blue-300",
    ],
    [
      /pencil|layout/,
      PencilRulerIcon,
      "bg-orange-100 text-orange-700 dark:bg-orange-950 dark:text-orange-300",
    ],
    [
      /supabase|sql|database/,
      DatabaseIcon,
      ServerIcon,
      Settings2Icon,
      "bg-emerald-100 text-emerald-700 dark:bg-emerald-950 dark:text-emerald-300",
    ],
    [
      /document|docs|word|notion|pages|pdf/,
      FileTextIcon,
      "bg-sky-100 text-sky-700 dark:bg-sky-950 dark:text-sky-300",
    ],
    [
      /design|image|artwork/,
      PaintbrushIcon,
      "bg-pink-100 text-pink-700 dark:bg-pink-950 dark:text-pink-300",
    ],
    [
      /code|dev|script/,
      BracesIcon,
      "bg-stone-200 text-stone-700 dark:bg-stone-800 dark:text-stone-200",
    ],
    [
      /audio|music|sound/,
      MusicIcon,
      "bg-rose-100 text-rose-700 dark:bg-rose-950 dark:text-rose-300",
    ],
    [/web|browser/, GlobeIcon, "bg-cyan-100 text-cyan-700 dark:bg-cyan-950 dark:text-cyan-300"],
    [
      /analytics|sheet|data/,
      ChartColumnIcon,
      "bg-teal-100 text-teal-700 dark:bg-teal-950 dark:text-teal-300",
    ],
    [
      /chat|slack|message/,
      MessagesSquareIcon,
      "bg-fuchsia-100 text-fuchsia-700 dark:bg-fuchsia-950 dark:text-fuchsia-300",
    ],
    [
      /release|deploy/,
      PackageIcon,
      "bg-indigo-100 text-indigo-700 dark:bg-indigo-950 dark:text-indigo-300",
    ],
  ] as const;
  const style = match.find(([pattern]) => pattern.test(key));
  const Glyph = style?.[1];
  return (
    <span
      aria-hidden="true"
      className={cn(
        "grid shrink-0 place-items-center overflow-hidden font-semibold tracking-tight",
        small ? "size-10 rounded-xl text-base" : "size-18 rounded-2xl text-2xl",
        icon ? "bg-muted" : (style?.[2] ?? "bg-muted text-foreground"),
      )}
    >
      {icon ? (
        <img src={"data:image/png;base64," + icon} alt="" className="size-full object-contain" />
      ) : Glyph ? (
        <Glyph className={small ? "size-5" : "size-8"} strokeWidth={1.65} />
      ) : (
        name
          .split(/[\s_-]+/)
          .slice(0, 2)
          .map((part) => Array.from(part)[0])
          .join("")
          .toUpperCase() || <BlocksIcon />
      )}
    </span>
  );
}
function PackageDetails({ item }: { item: ExtensionPackage }) {
  const gt = useGT();
  return (
    <div className="space-y-3 text-sm">
      {item.approvedDigest && <p className="text-warning">{gt`Manually approved`}</p>}
      {item.changed && <p className="text-destructive">{gt`Source changed · disabled`}</p>}
      <div className="space-y-1 break-all text-xs text-muted-foreground">
        <p>{item.source}</p>
        {item.revision && (
          <p>
            {gt`Pinned commit`} · {item.revision}
          </p>
        )}
        <p>
          {gt`SHA-256`} · {item.digest}
        </p>
      </div>
      {item.kind === "plugin" && item.skills.length > 0 && (
        <section>
          <h3 className="font-medium">
            {gt`Included skills`} · {item.skills.length}
          </h3>
          {item.skills.map((s) => (
            <div key={s.path} className="border-b py-2 last:border-0">
              <div className="break-all font-medium">/{s.name}</div>
              <p className="break-words text-muted-foreground">{s.description}</p>
            </div>
          ))}
        </section>
      )}
      {item.servers.length > 0 && (
        <section>
          <h3 className="font-medium">
            {"MCP"} · {item.servers.length}
          </h3>
          {item.servers.map((s) => (
            <p key={s.name} className="break-all py-1">
              {s.name} · {s.url ?? [s.command, s.script].join(" ")}
            </p>
          ))}
        </section>
      )}
    </div>
  );
}
function ExtensionIcon({ kind }: { kind: string }) {
  const Icon = kind === "plugin" ? BlocksIcon : BookOpenIcon;
  return (
    <span className="grid size-9 shrink-0 place-items-center rounded-xl bg-muted text-foreground">
      <Icon className="size-[18px]" />
    </span>
  );
}
function ExtensionSkeleton({ layout }: { layout: Tab | "inspection" | "import" }) {
  const gt = useGT();
  const grid = layout === "plugin";
  const check = layout === "inspection";
  return (
    <div role="status" aria-busy="true">
      <span className="sr-only">{gt`Loading…`}</span>
      <div
        aria-hidden="true"
        className={
          grid
            ? "grid grid-cols-[repeat(auto-fill,minmax(min(100%,10rem),1fr))] gap-x-2 gap-y-5 pt-2"
            : "divide-y"
        }
      >
        {(grid ? [1, 2, 3, 4, 5, 6] : check ? [1] : [1, 2, 3, 4]).map((i) =>
          grid ? (
            <div key={i} className="flex flex-col items-center gap-2 py-4">
              <Skeleton shape="card" className="mb-1 size-18" />
              <Skeleton className="h-3.5 w-24" />
              <Skeleton className="h-3 w-14" />
            </div>
          ) : (
            <div key={i} className="flex items-center gap-3 py-4">
              {layout !== "mcp" && <Skeleton shape="card" className="size-9 shrink-0" />}
              <div className="min-w-0 flex-1 space-y-2">
                <Skeleton className={i % 2 ? "h-3.5 w-1/3" : "h-3.5 w-1/4"} />
                <Skeleton className={i % 2 ? "h-3 w-3/5" : "h-3 w-1/2"} />
              </div>
              {!check && <Skeleton className={layout === "import" ? "size-4" : "h-7 w-16"} />}
            </div>
          ),
        )}
      </div>
    </div>
  );
}

export function ExtensionsPage() {
  const gt = useGT();
  const primary = usePrimaryEnvironmentId();
  const { environments } = useEnvironments();
  const [chosen, choose] = useState("");
  const current = environments.find((e) => e.environmentId === chosen)?.environmentId ?? primary;
  return (
    <WorkspacePanel label={gt`Tools`}>
      <WorkspacePageHeader electron>
        <div className="ms-auto flex items-center gap-2">
          {environments.length > 1 && (
            <Choice
              label={gt`Environment`}
              value={current ?? ""}
              options={environments.map((e) => ({ value: e.environmentId, label: e.label }))}
              onChange={choose}
            />
          )}
        </div>
      </WorkspacePageHeader>
      <div className="min-h-0 flex-1 overflow-y-auto scrollbar-gutter-both">
        <div className="mx-auto w-full max-w-[64rem] px-5 pt-6 pb-14 sm:px-10">
          {current ? (
            <ExtensionManager key={current} environmentId={current} />
          ) : (
            <p>{gt`No environment connected`}</p>
          )}
        </div>
      </div>
    </WorkspacePanel>
  );
}

export function ExtensionManager({ environmentId, onDone, onPrevious }: Props) {
  const gt = useGT();
  const messages = useMessages();
  const onboard = Boolean(onDone);
  const primary = usePrimaryEnvironmentId();
  const allowed = useAtomValue(serverEnvironment.extensions.permissionAtom(environmentId));
  const run = useAtomCommand(serverEnvironment.extensions, { reportFailure: false });
  const providers = useAtomValue(serverEnvironment.providersValueAtom(environmentId)) ?? [];
  const projects = useProjects().filter(
    (p) => p.environmentId === environmentId && !p.archivedAt && !p.isScratch,
  );
  const [connectors, setConnectors] = useState<ExtensionReply["connectors"]>();
  const [library, setItems] = useState<readonly ExtensionPackage[]>();
  const items = library ?? [];
  const [providerPlugins, setProviderPlugins] = useState<ExtensionReply["providerPlugins"]>();
  const [mode, setMode] = useState<Mode>(onboard ? "import" : "library");
  const [tab, setTab] = useState<Tab>("all");
  const [installKind, setInstallKind] = useState<"skill" | "plugin">("skill");
  const [mcp, setMcp] = useState<ExtensionReply["mcp"]>();
  const [method, setMethod] = useState<AddMethod>("github");
  const [importTab, setImportTab] = useState<ImportTab>("skill");
  const [defaults, setDefaults] = useState<ExtensionReply["mcp"]>();
  const [checked, setChecked] = useState<string[]>([]);
  const [search, setSearch] = useState("");
  const importing = mode === "import";
  const [pending, setPending] = useState<ExtensionRequest["action"]>();
  const [progress, setProgress] = useState<{
    current: number;
    total: number;
    name: string;
    installing: boolean;
  }>();
  const [results, setResults] = useState<readonly ImportResult[]>();
  const activeImport = useRef<AbortController | null>(null);
  const busy = pending !== undefined || !!progress;
  const [error, setError] = useState("");
  const [scan, setScan] = useState<ExtensionInspection>();
  const [failedSource, setFailedSource] = useState<ExtensionCandidate>();
  const [candidates, setCandidates] = useState<readonly ExtensionCandidate[]>([]);
  const [pin, setPin] = useState<ExtensionReply["pin"]>();
  const [source, setSource] = useState("");
  const [project, setProject] = useState("");
  const activeProject = projects.find((p) => p.id === project)?.id ?? projects[0]?.id ?? "";
  const [notice, setNotice] = useState("");
  const inFlight = useRef(false);
  const send = async (input: ExtensionRequest) => {
    const result = await run({ environmentId, input });
    if (result._tag !== "Success") throw Cause.squash(result.cause);
    return result.value;
  };
  const rpc: Dispatch = async (input) => {
    if (inFlight.current) return;
    inFlight.current = true;
    setPending(input.action);
    setFailedSource(undefined);
    setError("");
    setNotice("");
    const execute = async () => {
      try {
        const data = await send(
          input.action === "list" ? { ...input, project: activeProject } : input,
        );
        if (data.mcp) {
          if (input.newProjects) setDefaults(data.mcp);
          else setMcp(data.mcp);
        }
        if (data.connectors) setConnectors(data.connectors);
        if (data.items) setItems(data.items);
        if (data.providerPlugins) setProviderPlugins(data.providerPlugins);
        if (data.scan) setScan(data.scan);
        if (data.pin) setPin(data.pin);
        if (data.candidates) setCandidates([...data.candidates, ...(data.providerPlugins ?? [])]);
        return data;
      } catch (e) {
        if (input.action === "inspect" && importing)
          setFailedSource(candidates.find((c) => c.source === input.source));
        setError(extensionErrorMessage(e, messages));
        return;
      }
    };
    return execute().finally(() => {
      inFlight.current = false;
      setPending(undefined);
    });
  };
  const discover = () => rpc({ action: "discover", newProjects: true });
  const initialize = useEffectEvent(() => (onboard ? discover() : rpc({ action: "list" })));
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- load the connected environment's verified registry when its permissions become available.
  useEffect(() => {
    if (!allowed) return;
    const controller = new AbortController();
    queueMicrotask(() => {
      if (!controller.signal.aborted) void initialize();
    });
    return () => {
      controller.abort();
      activeImport.current?.abort();
    };
  }, [allowed]);
  const refreshTools = useEffectEvent(() => {
    if (allowed && mode === "library" && !scan && !busy) void rpc({ action: "list" });
  });
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- provider files can change while the app is in the background.
  useEffect(() => {
    window.addEventListener("focus", refreshTools);
    return () => window.removeEventListener("focus", refreshTools);
  }, []);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- project membership can load after the registry or change remotely.
  useEffect(() => {
    if (!mcp || mcp.project === activeProject || error || busy || mode !== "library" || scan)
      return;
    const controller = new AbortController();
    queueMicrotask(() => {
      if (!controller.signal.aborted) refreshTools();
    });
    return () => controller.abort();
  }, [mcp, activeProject, busy, mode, error, scan]);
  const discard = useEffectEvent((token: string) => {
    void run({ environmentId, input: { action: "discard", token } });
  });
  const token = scan?.token;
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- release the server's temporary inspection bytes on navigation.
  useEffect(
    () => () => {
      if (token) discard(token);
    },
    [token],
  );
  const home = () => {
    setMode(onboard ? "import" : "library");
    setScan(undefined);
    setPin(undefined);
    setSource("");
    setMethod("github");
    setChecked([]);
    setError("");
    setResults(undefined);
  };
  const back = () => {
    if ((scan || results) && mode !== "library") {
      setScan(undefined);
      setResults(undefined);
      setError("");
    } else {
      if (mode === "servers") void rpc({ action: "list" });
      home();
    }
  };
  const inspect = async (src: string, linked = false, revision?: string) => {
    if (!importing) setSource(src);
    if (!src.startsWith("/") && !revision) {
      setMode("add");
      setPin(undefined);
      await rpc({ action: "resolve", source: src });
      return;
    }
    await rpc({
      action: "inspect",
      source: src,
      linked,
      ...(!linked && mode === "add" ? { installKind } : {}),
      ...(revision ? { revision } : {}),
    });
  };
  const batch = async (request: Parameters<typeof runExtensionImport>[2]) => {
    if (inFlight.current) return;
    inFlight.current = true;
    const controller = new AbortController();
    activeImport.current = controller;
    setError("");
    setNotice("");
    setFailedSource(undefined);
    const installing = request.action === "install";
    const execute = async () => {
      try {
        const rows = await runExtensionImport(
          send,
          messages,
          request,
          (current, total, name) => setProgress({ current, total, name, installing }),
          controller.signal,
        );
        if (controller.signal.aborted) return;
        setResults(rows);
        if (installing) {
          const fresh = await send({ action: "list" });
          if (fresh.items) setItems(fresh.items);
          if (fresh.providerPlugins) setProviderPlugins(fresh.providerPlugins);
          setChecked(
            rows.filter((row) => row.status !== "installed").map((row) => row.candidate.source),
          );
        }
      } catch (e) {
        setError(extensionErrorMessage(e, messages));
      }
    };
    return execute().finally(() => {
      inFlight.current = false;
      activeImport.current = null;
      setProgress(undefined);
    });
  };
  const checkSelected = (selected: readonly ExtensionCandidate[]) => {
    if (selected.length === 1 && selected[0]) {
      void inspect(selected[0].source, selected[0].kind === "plugin");
    } else if (selected.length) {
      void batch({ action: "inspect", candidates: selected });
    }
  };
  const installed = async (approveRisk: boolean) => {
    if (!scan) return;
    const ok = await rpc(extensionInstallRequest(scan, approveRisk));
    if (!ok) return;
    setTab(scan.entry.kind);
    setSearch("");
    home();
    setNotice(
      approveRisk
        ? gt`Manually approved. Choose projects and agents to enable this item.`
        : gt`Saved. Set access by project and agent in Tools.`,
    );
  };
  const title =
    results || progress
      ? gt`Import review`
      : scan
        ? scan.entry.linked
          ? gt`Review for sharing`
          : gt`Security check before installation`
        : importing
          ? gt`Import tools`
          : mode === "add"
            ? gt`Add tool`
            : mode === "servers"
              ? gt`MCP settings`
              : gt`Tools`;
  if (!allowed)
    return (
      <div className="flex flex-col items-center gap-4 py-10 text-muted-foreground text-sm">
        <p>{gt`Managing extensions requires project, file, settings and provider permissions.`}</p>
        {onDone && <Button onClick={onDone}>{gt`Skip`}</Button>}
      </div>
    );
  return (
    <div className="flex min-w-0 flex-col gap-6 text-sm">
      {((!onboard && mode !== "library") || scan || results) && (
        <div>
          <Button variant="ghost" size="sm" disabled={busy} onClick={back}>
            <ArrowLeftIcon />
            {(scan || results) && importing
              ? gt`Back to import`
              : scan && mode === "add"
                ? gt`Back to adding items`
                : gt`Back to tools`}
          </Button>
        </div>
      )}
      <div
        className={onboard ? "text-center" : "flex flex-wrap items-center justify-between gap-3"}
      >
        <h1 className="text-2xl font-semibold tracking-tight sm:text-3xl">{title}</h1>
        {onboard && !scan && !results && !progress && (
          <p className="mt-2 text-muted-foreground">{gt`Choose tools found on this computer. You can change access later in Tools.`}</p>
        )}
        {mode === "library" && !scan && (
          <div className="flex flex-wrap items-center gap-2">
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={gt`Refresh`}
              disabled={busy}
              onClick={() => void rpc({ action: "list" })}
            >
              <RefreshCwIcon />
            </Button>
            {tab !== "connector" && (
              <>
                <Button
                  variant="outline"
                  disabled={busy}
                  onClick={() => {
                    setImportTab(tab === "all" ? "skill" : tab);
                    setMode("import");
                    void discover();
                  }}
                >
                  <DownloadIcon />
                  {gt`Import tools`}
                </Button>
                <Button
                  variant="outline"
                  disabled={busy}
                  onClick={() => {
                    setMode("servers");
                    setError("");
                    setNotice("");
                  }}
                >
                  <Settings2Icon />
                  {gt`MCP settings`}
                </Button>
                <Button
                  disabled={busy}
                  onClick={() => {
                    setInstallKind(tab === "plugin" ? "plugin" : "skill");
                    setMode("add");
                    setNotice("");
                    setError("");
                  }}
                >
                  <PlusIcon />
                  {gt`Add tool`}
                </Button>
              </>
            )}
          </div>
        )}
      </div>
      {error && (
        <div
          role="alert"
          className="flex items-center justify-between gap-3 rounded-xl border border-destructive/20 p-3 text-destructive"
        >
          <span className="min-w-0 break-words">
            {failedSource && <strong>{failedSource.name} · </strong>}
            {error}
          </span>
          {!scan && mode !== "add" && (
            <Button
              variant="outline"
              disabled={busy}
              onClick={() =>
                failedSource
                  ? checkSelected([failedSource])
                  : importing
                    ? void discover()
                    : void rpc({ action: "list" })
              }
            >{gt`Retry`}</Button>
          )}
        </div>
      )}
      {notice && (
        <div role="status" className="flex items-center gap-2 rounded-xl bg-muted px-4 py-3">
          <CheckIcon className="size-4" />
          {notice}
        </div>
      )}
      {(pending === "inspect" || pending === "resolve" || pending === "install") && (
        <ExtensionSkeleton layout="inspection" />
      )}
      {progress ? (
        <div role="status" aria-live="polite" className="space-y-3">
          <div className="flex items-center gap-3">
            <span className="shrink-0 font-medium">
              {progress.installing ? gt`Importing…` : gt`Checking…`}
            </span>
            <span className="min-w-0 flex-1 truncate text-muted-foreground">{progress.name}</span>
            <span className="tabular-nums">
              {progress.current} / {progress.total}
            </span>
          </div>
          <progress
            className="block h-1.5 w-full accent-foreground"
            aria-label={title}
            value={progress.current}
            max={progress.total}
          />
          <ExtensionSkeleton layout="import" />
        </div>
      ) : results ? (
        <ImportReview
          rows={results}
          busy={busy}
          onDone={home}
          onAccept={(approveBlocked) => void batch({ action: "install", results, approveBlocked })}
        />
      ) : scan ? (
        <Inspection
          key={scan.token}
          scan={scan}
          busy={busy}
          providers={providers}
          rpc={rpc}
          onInstall={installed}
          onCancel={back}
        />
      ) : mode === "servers" ? (
        <Suspense fallback={<ExtensionSkeleton layout="mcp" />}>
          <ExtensionMcp environmentId={environmentId} />
        </Suspense>
      ) : mode === "library" ? (
        <Library
          connectors={connectors}
          environmentId={environmentId}
          mcp={mcp?.project === activeProject ? mcp : undefined}
          project={activeProject}
          setProject={(id) => {
            if (busy) return;
            setProject(id);
            void rpc({ action: "listMcp", project: id });
          }}
          loading={!library && !error}
          {...{
            items,
            providers,
            projects,
            busy,
            rpc,
            tab,
            setTab,
            search,
            setSearch,
          }}
          providerPlugins={providerPlugins}
          update={(src, linked, custom) => {
            if (!linked) setInstallKind(custom ? "plugin" : "skill");
            void inspect(src, linked);
          }}
          openServers={() => setMode("servers")}
        />
      ) : importing && (pending === "discover" || (!library && !error)) ? (
        <ExtensionSkeleton layout="import" />
      ) : importing ? (
        <ToolImport
          {...{ items, busy, candidates, checked, setChecked, providers }}
          servers={defaults?.servers ?? []}
          tab={importTab}
          setTab={setImportTab}
          previous={onPrevious}
          finish={onDone ?? back}
          refresh={() => void discover()}
          select={checkSelected}
          assign={async (server, agent, enabled) =>
            Boolean(
              await rpc({
                action: "assignMcp",
                newProjects: true,
                id: server.id,
                digest: server.digest,
                agent,
                enabled,
                consent: enabled,
              }),
            )
          }
        />
      ) : (
        <>
          <SectionTabs<"skill" | "plugin" | "mcp">
            options={[
              { value: "skill", label: gt`Skill` },
              { value: "plugin", label: gt`Custom plugin` },
              { value: "mcp", label: gt`MCP server` },
            ]}
            value={installKind}
            select={(kind) => {
              if (busy) return;
              if (kind === "mcp") {
                setMode("servers");
                return;
              }
              setInstallKind(kind);
              setSource("");
              setPin(undefined);
              setError("");
              setMethod("github");
            }}
          />
          {installKind === "plugin" && (
            <div className="space-y-3">
              <p className="text-muted-foreground">{gt`Choose a folder with .cadre-plugin/plugin.json. Its skills and MCP servers are reviewed and assigned together.`}</p>
              <div className="flex flex-wrap items-center gap-3">
                <Button
                  variant="outline"
                  disabled={busy}
                  onClick={async () => {
                    const result = await rpc({ action: "createPlugin" });
                    if (!result?.source) return;
                    setMethod("folder");
                    setPin(undefined);
                    setSource(result.source);
                  }}
                >
                  <PlusIcon />
                  {gt`Create example folder`}
                </Button>
                <p className="text-sm text-muted-foreground">{gt`Creates a new folder in the host’s Cadre projects directory. Edit the files before inspection.`}</p>
              </div>
            </div>
          )}
          <AddPanel
            custom={installKind === "plugin"}
            {...{ source, pin, busy, method, setMethod }}
            local={primary === environmentId}
            setSource={(s) => {
              setSource(s);
              setPin(undefined);
              setError("");
            }}
            inspect={inspect}
          />
        </>
      )}
    </div>
  );
}

function ImportReview({
  rows,
  busy,
  onDone,
  onAccept,
}: {
  rows: readonly ImportResult[];
  busy: boolean;
  onDone: () => void;
  onAccept: (approveBlocked: boolean) => void;
}) {
  const gt = useGT();
  const reasons = extensionFindings(useMessages());
  const [approveBlocked, setApproveBlocked] = useState(false);
  const ready = rows.filter((row) => row.status === "ready").length;
  const blocked = rows.filter((row) => row.status === "blocked").length;
  const failed = rows.filter((row) => row.status === "failed").length;
  const installed = rows.length - ready - blocked - failed;
  const count = ready + (approveBlocked ? blocked : 0);
  const labels = {
    ready: gt`Ready to import`,
    blocked: gt`Approval required`,
    failed: gt`Failed`,
    installed: gt`Installed`,
  };
  return (
    <>
      <div
        className="flex flex-wrap items-center gap-x-5 gap-y-2 text-sm tabular-nums"
        role="status"
      >
        <span>
          {labels.ready} {ready}
        </span>
        {blocked > 0 && (
          <span className="text-warning">
            {labels.blocked} {blocked}
          </span>
        )}
        {failed > 0 && (
          <span className="text-destructive">
            {labels.failed} {failed}
          </span>
        )}
        {installed > 0 && (
          <span>
            {labels.installed} {installed}
          </span>
        )}
      </div>
      <div className="max-h-[42dvh] divide-y overflow-y-auto border-y">
        {rows.map((row) => (
          <details key={row.candidate.source} className="py-1">
            <summary className="cursor-pointer rounded-md py-2 pe-2 hover:bg-muted/50">
              <span className="inline-flex w-[calc(100%-1.5rem)] items-center justify-between gap-3 align-middle">
                <span className="truncate font-medium">
                  {row.candidate.name}{" "}
                  <span className="font-normal text-muted-foreground">
                    {" "}
                    · {row.candidate.agent}
                  </span>
                </span>
                <span
                  className={cn(
                    "shrink-0 text-xs",
                    row.status === "failed"
                      ? "text-destructive"
                      : row.status === "blocked"
                        ? "text-warning"
                        : "text-muted-foreground",
                  )}
                >
                  {labels[row.status]}
                </span>
              </span>
              {row.status === "failed" ? (
                <span className="block ps-5 pt-1 text-xs text-destructive">{row.error}</span>
              ) : (
                row.status !== "installed" &&
                row.entry.findings.length > 0 && (
                  <span className="block ps-5 pt-1 text-xs text-muted-foreground">
                    {[...new Set(row.entry.findings.map((f) => reasons[f.code] ?? f.code))].join(
                      " · ",
                    )}
                  </span>
                )
              )}
            </summary>
            <div className="space-y-2 px-5 py-2">
              {row.status === "failed" ? (
                <p className="break-all text-muted-foreground">{row.candidate.source}</p>
              ) : (
                <>
                  <PackageDetails item={row.entry} />
                  {row.entry.findings.map((f) => (
                    <p
                      key={[f.file, f.line, f.level, f.code].join(":")}
                      className="break-words text-xs"
                    >
                      {reasons[f.code] ?? f.code} {f.file && f.file + ":" + f.line}
                    </p>
                  ))}
                </>
              )}
            </div>
          </details>
        ))}
      </div>
      {(ready > 0 || blocked > 0) && (
        <div className="space-y-3">
          {ready > 0 && (
            <p className="text-muted-foreground">{gt`New tools use project defaults. Conflicting names are skipped.`}</p>
          )}
          {blocked > 0 && (
            <label className="flex cursor-pointer items-start gap-2">
              <Checkbox
                checked={approveBlocked}
                disabled={busy}
                onCheckedChange={(v) => setApproveBlocked(!!v)}
              />
              <span>
                {gt`I understand the risks and explicitly approve the blocked versions listed above. They will not be assigned automatically.`}{" "}
                ({blocked})
              </span>
            </label>
          )}
        </div>
      )}
      <div className="flex flex-wrap items-center justify-end gap-2">
        <Button variant="outline" disabled={busy} onClick={onDone}>
          {installed > 0 ? gt`Done` : gt`Cancel`}
        </Button>
        {(ready > 0 || blocked > 0) && (
          <Button
            variant={approveBlocked ? "destructive" : "default"}
            disabled={busy || !count}
            onClick={() => onAccept(approveBlocked)}
          >
            {gt`Accept all`} ({count})
          </Button>
        )}
      </div>
    </>
  );
}

function AddPanel({
  custom,
  method,
  setMethod,
  source,
  setSource,
  pin,
  busy,
  local,
  inspect,
}: {
  custom: boolean;
  method: AddMethod;
  setMethod: (next: AddMethod) => void;
  source: string;
  setSource: (v: string) => void;
  pin: ExtensionReply["pin"];
  busy: boolean;
  local: boolean;
  inspect: (source: string, linked?: boolean, revision?: string) => Promise<void>;
}) {
  const gt = useGT();
  const folder = method === "folder";
  const pick = window.desktopBridge?.pickFolder;
  return (
    <>
      <SectionTabs
        options={[
          { value: "github", label: gt`Install from GitHub` },
          ...(custom ? [] : [{ value: "catalog" as const, label: gt`Catalog` }]),
          { value: "folder", label: gt`Local folder` },
        ]}
        value={method}
        select={(v) => {
          if (!busy) {
            setMethod(v);
            setSource("");
          }
        }}
      />
      {method === "catalog" ? (
        <div>
          {catalog.map(([label, url]) => (
            <button
              key={url}
              disabled={busy}
              onClick={() => {
                setMethod("github");
                void inspect("https://github.com/" + url);
              }}
              className="flex w-full items-center gap-3 border-b py-4 text-start hover:bg-muted"
            >
              <ExtensionIcon kind="skill" />
              <span className="flex min-w-0 flex-col gap-1">
                <span className="font-medium">{label}</span>
                <span className="truncate text-muted-foreground">{url}</span>
              </span>
            </button>
          ))}
        </div>
      ) : (
        <form
          className="flex gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            if (!busy && source.trim()) void inspect(source.trim());
          }}
        >
          <Input
            value={source}
            aria-label={folder ? gt`Local folder` : gt`Repository URL`}
            placeholder={
              custom
                ? folder
                  ? "/Users/…/my-plugin"
                  : "https://github.com/owner/my-plugin"
                : folder
                  ? "/Users/…/my-skill"
                  : "https://github.com/owner/repo/tree/main/skills/name"
            }
            disabled={busy}
            onChange={(e) => setSource(e.target.value)}
          />
          {local && folder && pick && (
            <Button
              variant="outline"
              type="button"
              aria-label={gt`Choose folder`}
              disabled={busy}
              onClick={async () => {
                const path = await pick({});
                if (path) setSource(path);
              }}
            >
              <FolderOpenIcon />
            </Button>
          )}
          <Button
            type="submit"
            disabled={busy || !source.trim() || folder !== source.trim().startsWith("/")}
          >
            {folder ? gt`Inspect files` : gt`Look up`}
          </Button>
        </form>
      )}
      {pin && (
        <section className="space-y-4 rounded-2xl border p-5">
          <div className="flex items-center gap-3">
            <GitBranchIcon className="size-5" />
            <span className="font-medium break-all">
              {pin.repo} / {pin.path}
            </span>
          </div>
          <div className="flex flex-wrap justify-between gap-2">
            <span>{gt`Pinned commit`}</span>
            <code className="break-all text-xs">{pin.revision}</code>
          </div>
          <div>
            {pin.verified
              ? gt`Commit signature verified by GitHub`
              : gt`Commit signature unverified`}
          </div>
          <Button
            disabled={busy}
            onClick={() => void inspect(source.trim(), false, pin.revision)}
          >{gt`Download for inspection`}</Button>
        </section>
      )}
      <p className="text-muted-foreground">{gt`Packages are inspected without running code. A signature identifies a source and does not guarantee safety.`}</p>
    </>
  );
}

function AgentAssignments({
  project,
  title,
  tool,
  agents,
  mcp,
  busy,
  rpc,
  close,
  confirm,
}: {
  project: string;
  title: string;
  tool: AssignableTool | undefined;
  agents: readonly ServerProvider[];
  mcp: NonNullable<ExtensionReply["mcp"]>;
  busy: boolean;
  rpc: Dispatch;
  close: () => void;
  confirm: (server: ToolServer, agent: ServerProvider) => void;
}) {
  const gt = useGT();
  const assignment = tool && toolAssignment(tool, project, agents, mcp);
  const defaults = mcp.defaultAgents ?? agents.map((a) => a.instanceId);
  const [inherit, setInherit] = useState(assignment?.inherited ?? false);
  const [chosen, setChosen] = useState(assignment?.assigned ?? defaults);
  const [search, setSearch] = useState("");
  const [failed, setFailed] = useState(false);
  const individual = tool && "assigned" in tool && !tool.managed;
  const direct = individual || !mcp.customMcp;
  const visible = agents.filter((a) =>
    resolveProviderInstanceDisplayName(a).toLowerCase().includes(search.trim().toLowerCase()),
  );
  const active = inherit ? defaults : chosen;
  const save = async () => {
    const ids = agents.map((a) => a.instanceId).filter((id) => active.includes(id));
    const data = await rpc(toolAgentRequest(project, ids, tool, inherit));
    if (data) close();
    else setFailed(true);
  };
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) close();
      }}
    >
      <DialogPopup>
        <DialogHeader>
          <DialogTitle>{tool?.name ?? gt`Project agents`}</DialogTitle>
          <DialogDescription>
            {title} ·{" "}
            {individual
              ? gt`Share with agent`
              : tool
                ? gt`Tool exception`
                : gt`Applies to new tools and tools using project defaults.`}
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          {assignment?.canInherit && !direct && (
            <label className="mb-4 flex items-center justify-between gap-3 border-b border-border/60 pb-4 text-sm font-medium">
              {gt`Use project defaults`}
              <Switch checked={inherit} disabled={busy} onCheckedChange={setInherit} />
            </label>
          )}
          <InputGroup>
            <InputGroupAddon>
              <SearchIcon aria-hidden />
            </InputGroupAddon>
            <InputGroupInput
              value={search}
              onChange={(event) => setSearch(event.target.value)}
              placeholder={gt`Search agents`}
              aria-label={gt`Search agents`}
            />
          </InputGroup>
          <div className="mt-3 max-h-[min(38dvh,22rem)] overflow-y-auto">
            {!visible.length && (
              <p className="p-3 text-center text-sm text-muted-foreground">{gt`No matches`}</p>
            )}
            {visible.map((agent) => {
              const id = agent.instanceId;
              const label = resolveProviderInstanceDisplayName(agent);
              const checked = (direct ? assignment?.assigned : active)?.includes(id) ?? false;
              const stale = tool && "assigned" in tool && tool.stale.includes(id);
              const unavailable = tool && ("assigned" in tool ? !!tool.reason : tool.changed);
              return (
                <label
                  key={id}
                  className="flex min-h-11 cursor-pointer items-center justify-between gap-3 rounded-lg px-2 py-2 text-sm hover:bg-muted/40"
                >
                  <span className="min-w-0 break-words">{label}</span>
                  <Checkbox
                    aria-label={label}
                    checked={checked}
                    indeterminate={stale ?? false}
                    disabled={busy || !!(unavailable && !checked && !stale)}
                    onCheckedChange={(on) => {
                      if (direct && tool) {
                        if ("assigned" in tool) {
                          if (!checked && !tool.reason && !tool.managed) confirm(tool, agent);
                          else void rpc(assignMcp(tool, project, id, stale ? false : Boolean(on)));
                        } else
                          void rpc({
                            action: "assign",
                            project,
                            id: tool.id,
                            agent: id,
                            digest: tool.digest,
                            enabled: Boolean(on),
                          });
                        return;
                      }
                      setInherit(false);
                      setChosen(
                        on ? [...active, id] : active.filter((candidate) => candidate !== id),
                      );
                    }}
                  />
                </label>
              );
            })}
          </div>
          {failed && (
            <p
              role="alert"
              className="mt-3 text-sm text-destructive"
            >{gt`Could not save changes. Refresh and try again.`}</p>
          )}
        </DialogPanel>
        <DialogFooter>
          <Button variant="outline" onClick={close} disabled={busy}>
            {direct ? gt`Close` : gt`Cancel`}
          </Button>
          {!direct && <Button onClick={() => void save()} disabled={busy}>{gt`Save`}</Button>}
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}

function Library({
  connectors,
  environmentId,
  search,
  setSearch,
  loading,
  items,
  providers,
  projects,
  project,
  setProject,
  tab,
  setTab,
  busy,
  rpc,
  update,
  providerPlugins,
  mcp,
  openServers,
}: {
  connectors: ExtensionReply["connectors"];
  environmentId: EnvironmentId;
  items: readonly ExtensionPackage[];
  providers: readonly ServerProvider[];
  projects: ReturnType<typeof useProjects>;
  project: string;
  setProject: (v: string) => void;
  search: string;
  setSearch: (v: string) => void;
  tab: Tab;
  setTab: (v: Tab) => void;
  busy: boolean;
  rpc: Dispatch;
  providerPlugins: ExtensionReply["providerPlugins"];
  mcp: ExtensionReply["mcp"];
  update: (src: string, linked: boolean, custom?: boolean) => void;
  openServers: () => void;
  loading: boolean;
}) {
  const gt = useGT();
  const messages = useMessages();
  const [selectedId, setSelectedId] = useState("");
  const selected = items.find((item) => item.id === selectedId);
  const [pluginSource, setPluginSource] = useState("");
  const plugins = pluginLibrary(items, providerPlugins);
  const preview = plugins.find((p) => p.source === pluginSource);
  const [remove, setRemove] = useState<ExtensionPackage>();
  const [confirm, setConfirm] = useState<{
    server: ToolServer;
    agent: ServerProvider;
    project: string;
  }>();
  const [details, setDetails] = useState<ToolServer>();
  const labels = projects.map((p) => ({ value: p.id, label: p.title }));
  const active = tab === "connector" ? undefined : projects.find((p) => p.id === project);
  const agents = providers.filter((p) => p.enabled && p.installed);
  const [editing, setEditing] = useState<{ project: string; id?: string }>();
  const agentNames = (ids: readonly string[]) => {
    const names = agents
      .filter((a) => ids.includes(a.instanceId))
      .map(resolveProviderInstanceDisplayName);
    return names.length > 2
      ? names.slice(0, 2).join(", ") + " +" + (names.length - 2)
      : names.join(", ") || gt`Not assigned`;
  };
  const edited =
    items.find((item) => item.id === editing?.id) ??
    mcp?.servers.find((server) => server.id === editing?.id);
  const visible = tab === "connector" ? [] : toolRows(items, providerPlugins, mcp, tab, search);
  const cards = connectors?.filter((c) =>
    [c.title, c.description, c.endpoint].some((s) =>
      s.toLowerCase().includes(search.trim().toLowerCase()),
    ),
  );
  const source = (item: ExtensionPackage) =>
    item.custom
      ? gt`Custom plugin`
      : item.linked
        ? plugins.find((p) => p.entry === item)?.agent || gt`Linked`
        : item.source.startsWith("/")
          ? gt`Local folder`
          : "GitHub";
  const assignedTo = (item: ExtensionPackage) =>
    projects
      .filter((p) => item.assignments[p.id]?.length)
      .map((p) => p.title)
      .join(", ");
  const manage = (item: ExtensionPackage) => (
    <div className="flex items-center justify-end gap-1">
      {(hasExtensionTools(item) || item.changed) && (
        <Button
          variant="ghost"
          size="sm"
          disabled={busy}
          onClick={() => {
            setSelectedId("");
            update(item.source, item.linked, item.custom);
          }}
        >
          <RefreshCwIcon />
          {item.linked ? gt`Review for sharing` : gt`Check update`}
        </Button>
      )}
      <Button
        size="icon-sm"
        variant="ghost-destructive"
        disabled={busy}
        aria-label={(item.linked ? gt`Disconnect` : gt`Remove`) + " " + item.name}
        onClick={() => {
          setSelectedId("");
          setRemove(item);
        }}
      >
        {item.linked ? <UnlinkIcon /> : <Trash2Icon />}
      </Button>
    </div>
  );
  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex min-w-0 items-center gap-2">
          {tab === "connector" ? (
            <strong>{gt`Connectors`}</strong>
          ) : active ? (
            <>
              <span className="text-muted-foreground">{gt`Project`}</span>
              <Choice
                label={gt`Project`}
                value={active.id}
                options={labels}
                onChange={setProject}
              />
            </>
          ) : (
            <span className="text-muted-foreground">
              {gt`Agent settings`} → {gt`Connectors`}
            </span>
          )}
        </div>
        <div className="min-w-40 max-w-xs flex-1">
          <InputGroup>
            <InputGroupAddon>
              <SearchIcon aria-hidden />
            </InputGroupAddon>
            <InputGroupInput
              aria-label={gt`Search tools`}
              value={search}
              onChange={(event) => setSearch(event.target.value)}
              placeholder={gt`Search tools`}
            />
          </InputGroup>
        </div>
      </div>
      {active && mcp?.customMcp && (
        <div data-cadre-panel="tools" className="flex items-center justify-between gap-4 px-5 py-4">
          <div className="min-w-0">
            <div className="text-sm font-medium">{gt`Project agents`}</div>
            <p className="mt-1 truncate text-xs text-muted-foreground">
              {agentNames(mcp.defaultAgents ?? agents.map((a) => a.instanceId))}
            </p>
          </div>
          <Button
            variant="outline"
            size="sm"
            disabled={busy || !agents.length}
            onClick={() => setEditing({ project: active.id })}
          >{gt`Change`}</Button>
        </div>
      )}
      {active && mcp && editing?.project === active.id && (!editing.id || edited) && (
        <AgentAssignments
          project={active.id}
          title={active.title}
          tool={edited}
          agents={agents}
          mcp={mcp}
          busy={busy}
          rpc={rpc}
          close={() => setEditing(undefined)}
          confirm={(server, agent) => {
            setEditing(undefined);
            setConfirm({ server, agent, project: active.id });
          }}
        />
      )}
      <SectionTabs<Tab>
        options={[
          { value: "all", label: gt`All` },
          { value: "plugin", label: gt`Plugins` },
          ...(connectors ? [{ value: "connector" as const, label: gt`Connectors` }] : []),
          { value: "skill", label: gt`Skills` },
          { value: "mcp", label: "MCP" },
        ]}
        value={tab}
        select={setTab}
      />
      {cards?.length && (tab === "connector" || tab === "all") ? (
        <Connectors environmentId={environmentId} cards={cards} rpc={rpc} busy={busy} />
      ) : null}
      {active && agents.length === 0 && (
        <p className="text-muted-foreground">{gt`Connect an agent first.`}</p>
      )}
      {loading || (busy && !mcp) ? (
        <ExtensionSkeleton layout="all" />
      ) : !visible.length &&
        cards?.length &&
        (tab === "all" || tab === "connector") ? null : !visible.length ? (
        <div className="py-12 text-center text-muted-foreground">
          {search ? gt`No matches` : gt`No tools found.`}
        </div>
      ) : (
        <div data-cadre-panel="tools" className="min-w-0 overflow-x-auto">
          <table className="w-full text-start text-sm">
            <thead>
              <tr className="text-xs text-muted-foreground">
                <th className="pb-3 text-start font-medium">
                  {gt`Tools`} · {visible.length}
                </th>
                {active && <th className="pb-3 text-end font-medium">{gt`Assignment`}</th>}
              </tr>
            </thead>
            <tbody>
              {visible.map((row) => {
                const server = row.kind === "mcp" ? row.server : undefined;
                const item = row.kind !== "mcp" ? row.entry : undefined;
                const native = row.kind === "plugin" && row.shareable === false;
                const reason = server
                  ? mcpReason(server, messages)
                  : item?.changed
                    ? gt`Source changed · disabled`
                    : native
                      ? gt`Provider only`
                      : !item
                        ? gt`Review for sharing`
                        : item.approvedDigest
                          ? gt`Manually approved`
                          : "";
                const label =
                  row.kind === "mcp"
                    ? server?.source
                    : item
                      ? source(item)
                      : row.kind === "plugin"
                        ? row.agent
                        : "";
                const type =
                  row.kind === "plugin"
                    ? item?.custom
                      ? ""
                      : gt`Plugin`
                    : row.kind === "skill"
                      ? gt`Skill`
                      : "MCP";
                const contents =
                  item?.kind === "plugin" && hasExtensionTools(item)
                    ? [
                        item.skills.length > 0 && gt`Skills` + " " + item.skills.length,
                        item.servers.length > 0 && "MCP " + item.servers.length,
                      ]
                        .filter(Boolean)
                        .join(" · ")
                    : "";
                const tool = item ?? server;
                const access = tool && active && toolAssignment(tool, active.id, agents, mcp);
                const canEdit = server
                  ? !server.reason
                  : item && !item.changed && hasExtensionTools(item);
                const hasAccess = access?.assigned.length || server?.stale.length;
                const assignmentLabel =
                  !access || !mcp
                    ? "–"
                    : access.inherited && mcp.customMcp
                      ? gt`Project default`
                      : server && !server.managed && !hasAccess
                        ? gt`Share with agent`
                        : (access.canInherit && mcp.customMcp ? gt`Exception` + " · " : "") +
                          agentNames(access.assigned);
                return (
                  <tr
                    key={
                      row.kind === "mcp"
                        ? row.server.id
                        : row.kind === "plugin"
                          ? row.source
                          : row.entry.id
                    }
                    className="group border-t border-border/60 hover:bg-muted/30"
                  >
                    <td className="w-full min-w-0 py-3 pe-3">
                      <button
                        type="button"
                        aria-haspopup="dialog"
                        className="flex w-full cursor-pointer items-center gap-3 rounded-lg text-start focus-visible:ring-inset focus-visible:ring-2 focus-visible:ring-ring"
                        onClick={() => {
                          if (server) setDetails(server);
                          else if (item) setSelectedId(item.id);
                          else if (row.kind === "plugin") setPluginSource(row.source);
                        }}
                      >
                        <span className="shrink-0">
                          {row.kind === "plugin" ? (
                            <PluginIcon small name={row.name} icon={item?.icon} />
                          ) : row.kind === "mcp" ? (
                            <span className="grid size-9 place-items-center rounded-xl bg-muted">
                              <ServerIcon className="size-[18px]" />
                            </span>
                          ) : (
                            <ExtensionIcon kind="skill" />
                          )}
                        </span>
                        <span className="flex min-w-0 flex-col gap-1">
                          <span className="break-all font-medium">{row.name}</span>
                          <span className="text-xs leading-5 text-muted-foreground">
                            {[type, label, contents].filter(Boolean).join(" · ")}
                            {reason && (
                              <span
                                className={cn(
                                  (item?.changed || server?.stale.length) && "text-warning",
                                )}
                              >
                                {" "}
                                · {reason}
                              </span>
                            )}
                          </span>
                        </span>
                      </button>
                    </td>
                    {active && (
                      <td className="text-end">
                        {tool && !native && (canEdit || hasAccess) ? (
                          <Button
                            size="sm"
                            variant="ghost"
                            disabled={busy || !mcp || !agents.length}
                            aria-label={row.name + " · " + assignmentLabel}
                            onClick={() => setEditing({ project: active.id, id: tool.id })}
                          >
                            <span className="max-w-[min(28vw,13rem)] truncate">
                              {assignmentLabel}
                            </span>
                            <ChevronRightIcon aria-hidden />
                          </Button>
                        ) : (
                          <span aria-label={reason} className="px-3 text-muted-foreground">
                            –
                          </span>
                        )}
                      </td>
                    )}
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
      <Dialog
        open={Boolean(confirm || details)}
        onOpenChange={(open) => {
          if (!open) {
            setConfirm(undefined);
            setDetails(undefined);
          }
        }}
      >
        <DialogPopup showCloseButton={false}>
          {(confirm || details) && (
            <>
              <DialogHeader>
                <DialogTitle>{(confirm?.server ?? details)?.name}</DialogTitle>
                <DialogDescription>
                  {confirm
                    ? [active?.title, resolveProviderInstanceDisplayName(confirm.agent)].join(" · ")
                    : "MCP · " + details?.source}
                </DialogDescription>
              </DialogHeader>
              <DialogPanel>
                <div className="space-y-3 text-sm">
                  {(confirm?.server ?? details)?.summary && (
                    <code className="block whitespace-pre-wrap break-all rounded-lg bg-muted p-3 text-xs">
                      {(confirm?.server ?? details)?.summary}
                    </code>
                  )}
                  {confirm ? (
                    <p>{gt`This agent can use the server in this project. Local commands run with your permissions. A changed source requires a new review.`}</p>
                  ) : (
                    details && (
                      <>
                        {mcpReason(details, messages) && <p>{mcpReason(details, messages)}</p>}
                        <p>
                          {details.managed
                            ? gt`Managed by Cadre. Changes to access apply on the next turn.`
                            : gt`Discovered in your provider. Sharing keeps the original configuration unchanged.`}
                        </p>
                      </>
                    )
                  )}
                </div>
              </DialogPanel>
              <DialogFooter>
                <Button
                  variant="outline"
                  onClick={() => {
                    setDetails(undefined);
                    setConfirm(undefined);
                  }}
                >
                  {confirm ? gt`Cancel` : gt`Close`}
                </Button>
                {details && <Button onClick={openServers}>{gt`MCP settings`}</Button>}
                {confirm && (
                  <>
                    {confirm.server.stale.includes(confirm.agent.instanceId) && (
                      <Button
                        variant="ghost"
                        disabled={busy}
                        onClick={() => {
                          void rpc(
                            assignMcp(
                              confirm.server,
                              confirm.project,
                              confirm.agent.instanceId,
                              false,
                            ),
                          );
                          setConfirm(undefined);
                        }}
                      >{gt`Remove access`}</Button>
                    )}
                    <Button
                      disabled={busy || confirm.project !== active?.id}
                      onClick={() => {
                        void rpc(
                          assignMcp(
                            confirm.server,
                            confirm.project,
                            confirm.agent.instanceId,
                            true,
                          ),
                        );
                        setConfirm(undefined);
                      }}
                    >{gt`Share with agent`}</Button>
                  </>
                )}
              </DialogFooter>
            </>
          )}
        </DialogPopup>
      </Dialog>
      <Dialog
        open={Boolean(preview)}
        onOpenChange={(open) => {
          if (!open) setPluginSource("");
        }}
      >
        <DialogPopup showCloseButton={false}>
          {preview && (
            <>
              <DialogHeader>
                <PluginIcon name={preview.name} />
                <DialogTitle>{preview.name}</DialogTitle>
                <DialogDescription>
                  {preview.agent} ·{" "}
                  {preview.shareable === false ? gt`Provider only` : gt`Not linked`}
                </DialogDescription>
              </DialogHeader>
              <DialogPanel>
                <p className="text-sm">
                  {preview.shareable === false
                    ? gt`No compatible skills or MCP servers to share. Check the original provider.`
                    : gt`Review compatible tools before sharing them with projects. Cadre reads the original files without copying the plugin.`}
                </p>
                <p className="mt-3 break-all text-xs text-muted-foreground">{preview.source}</p>
              </DialogPanel>
              <DialogFooter>
                <Button variant="outline" onClick={() => setPluginSource("")}>{gt`Close`}</Button>
                {preview.shareable !== false && (
                  <Button
                    disabled={busy}
                    onClick={() => {
                      setPluginSource("");
                      update(preview.source, true);
                    }}
                  >{gt`Review for sharing`}</Button>
                )}
              </DialogFooter>
            </>
          )}
        </DialogPopup>
      </Dialog>
      <Dialog
        open={Boolean(selected)}
        onOpenChange={(v) => {
          if (!v) setSelectedId("");
        }}
      >
        <DialogPopup>
          {selected && (
            <>
              <DialogHeader>
                {selected.kind === "plugin" && (
                  <PluginIcon name={selected.name} icon={selected.icon} />
                )}
                <DialogTitle>
                  {selected.name}{" "}
                  <span className="text-sm font-normal text-muted-foreground">
                    {selected.version}
                  </span>
                </DialogTitle>
                <DialogDescription>{selected.description || source(selected)}</DialogDescription>
              </DialogHeader>
              <DialogPanel>
                <p className="mb-4 text-sm">
                  {hasExtensionTools(selected) ? (
                    <>
                      {gt`Projects`} · {assignedTo(selected) || gt`None`}
                    </>
                  ) : (
                    gt`No compatible skills or MCP servers to share. Check the original provider.`
                  )}
                </p>
                <PackageDetails item={selected} />
              </DialogPanel>
              <DialogFooter>
                {manage(selected)}
                <Button onClick={() => setSelectedId("")}>{gt`Done`}</Button>
              </DialogFooter>
            </>
          )}
        </DialogPopup>
      </Dialog>
      <Dialog
        open={Boolean(remove)}
        onOpenChange={(open) => {
          if (!open) setRemove(undefined);
        }}
      >
        <DialogPopup>
          <DialogHeader>
            <DialogTitle>
              {remove?.linked ? gt`Disconnect` : gt`Remove`} · {remove?.name}
            </DialogTitle>
            <DialogDescription>{gt`Removes access for every project. The original source stays in place.`}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setRemove(undefined)}>{gt`Cancel`}</Button>
            <Button
              variant="destructive"
              disabled={busy}
              onClick={() => {
                if (remove) {
                  void rpc({ action: "remove", id: remove.id, digest: remove.digest });
                  setRemove(undefined);
                }
              }}
            >
              {remove?.linked ? gt`Disconnect` : gt`Remove`}
            </Button>
          </DialogFooter>
        </DialogPopup>
      </Dialog>
    </>
  );
}
