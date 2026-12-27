import { useAtomValue } from "@effect/atom-react";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { scheduledTaskDefaultModel } from "@t3tools/client-runtime/scheduled-task-model";
import { atomCommandFailureMessage } from "@t3tools/client-runtime/state/runtime";
import {
  agentTabs,
  agentNameTaken,
  agentReplyHint,
  agentReplyPlan,
  canUseChatTools,
  commonAgentProject,
  orderAgentTabs,
  agentAccessLabels,
  projectAccess,
  type AppData,
  type AgentMessageOptions,
  agentSend,
  agentTurns,
  agentDraft,
  agentTitle,
  agentModelLabel,
  groupPick,
  leaderFirst,
  leaderChoices,
  saveGroupLeader,
  removeGroupMember,
  groupMemberLabel,
  type AgentTab,
} from "@t3tools/client-runtime/workflows";
import type {
  EnvironmentId,
  ThreadId,
  ModelSelection,
  ProjectId,
  WorkflowRun,
  WebMiniAppSummary,
} from "@t3tools/contracts";
import { useGT, useMessages } from "gt-react";
import {
  ArrowUp,
  Bot,
  ChevronRight,
  Crown,
  MessagesSquare,
  Square,
  Trash2,
  Check,
  SlidersHorizontal,
  Wrench,
  LayoutGrid,
  NotebookPen,
  SquarePen,
  X,
} from "lucide-react";
import { useLayoutEffect, useRef, useState } from "react";
import { observeResize } from "../../lib/observeResize";
import { randomUUID } from "../../lib/utils";
import {
  useConnectedEnvironmentIds,
  usePrimaryEnvironmentId,
  useEnvironments,
} from "../../state/environments";
import { useEnvironmentSettings } from "../../hooks/useSettings";
import { useManagedPolicy } from "../../state/managedPolicy";
import { useProjects } from "../../state/entities";
import { useEnvironmentQuery } from "../../state/query";
import { providersIgnoringCheckedAtAtom, serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { buildThreadRouteParams } from "../../threadRoutes";
import ChatMarkdown from "../ChatMarkdown";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Textarea } from "../ui/textarea";
import { FlowSelect } from "./FlowSelect";
import { AgentModelField } from "./WorkflowEditor";
import { AgentSettings, MiniApps, ProfileDetails } from "./AgentAccess";
import { AgentTabs, Avatar, GroupAvatar, loadOrder } from "./AgentTabs";
import { WebMiniApps } from "./WebMiniApps";

export function AgentsPage() {
  const gt = useGT();
  const search = useSearch({ from: "/_chat/agents" });
  const navigate = useNavigate();
  const primary = usePrimaryEnvironmentId();
  const ids = useConnectedEnvironmentIds();
  const { environments } = useEnvironments();
  const environmentId =
    ids.find((id) => id === (search.env ?? primary)) ?? (!search.env ? ids[0] : undefined);
  const projects = useProjects().filter(
    (p) => p.environmentId === environmentId && !p.archivedAt && !p.isScratch,
  );
  const project = projects.find((p) => p.id === search.project) ?? projects[0];
  const open = (env: string, project?: string, tab?: string) =>
    void navigate({
      to: "/agents",
      search: { env, ...(project ? { project } : {}), ...(tab ? { tab } : {}) },
    });
  return (
    <main className="flex h-full min-w-0 flex-1 flex-col overflow-hidden px-4 pt-3 pb-5 text-sm text-foreground sm:px-6 [&_h2]:text-lg [&_h2]:font-semibold [&_h3]:font-semibold [&_[role=alert]]:text-destructive">
      {ids.length > 1 || !environmentId ? (
        <div className="mb-2 flex justify-end">
          <FlowSelect
            label={gt`Environment`}
            value={environmentId ?? ""}
            options={ids.map((id) => [
              id,
              environments.find((e) => e.environmentId === id)?.label ?? id,
            ])}
            onChange={(v) => open(v)}
          />
        </div>
      ) : null}
      {environmentId ? (
        <Workspace
          key={environmentId}
          projectIds={projects.map((p) => p.id)}
          environmentId={environmentId}
          projectId={project?.id ?? null}
          tabId={search.tab}
          open={(v) => open(environmentId, project?.id, v)}
        />
      ) : (
        <p>{gt`Environment`}</p>
      )}
    </main>
  );
}

type Context = {
  environmentId: EnvironmentId;
  projectId: ProjectId | null;
  open: (tab?: string) => void;
};
function Workspace({
  environmentId,
  projectId,
  tabId,
  projectIds,
  open,
}: Context & { projectIds: readonly string[]; tabId: string | undefined }) {
  const gt = useGT();
  const defs = useEnvironmentQuery(
    serverEnvironment.workflowDefinition({ environmentId, input: {} }),
  );
  const live = useEnvironmentQuery(serverEnvironment.workflowsLive({ environmentId, input: {} }));
  const orderKey = JSON.stringify(["cadre.agentTabs", environmentId]);
  const [order, setOrder] = useState(
    () =>
      loadOrder(orderKey) ??
      loadOrder(JSON.stringify(["cadre.agentTabs", environmentId, projectId])) ??
      [],
  );
  const reorder = (ids: string[]) => {
    setOrder(ids);
    try {
      localStorage.setItem(orderKey, JSON.stringify(ids));
    } catch {
      /* Keep the order in memory when storage is unavailable. */
    }
  };
  const [panel, show] = useState<string | null>(null);
  const [attachment, attach] = useState<{ tab: string; id: string | null } | null>(null);
  const library = useEnvironmentQuery(
    serverEnvironment.webApps({ environmentId, input: panel ? { id: panel } : {} }),
  );
  const catalog = library.data?.apps ?? [];
  const tabs = orderAgentTabs(
    agentTabs(defs.data?.files ?? [], projectId ?? "", projectIds),
    order,
  );
  const active = tabs.find((a) => a.id === tabId) ?? (!tabId ? tabs[0] : undefined);
  const canEdit = useAtomValue(
    serverEnvironment.saveWorkflowDefinition.permissionAtom(environmentId),
  );
  const canSend = useAtomValue(serverEnvironment.startWorkflow.permissionAtom(environmentId));
  const creating = tabId === "new" || tabId === "room" || !tabs.length;
  if (!defs.data || !live.data)
    return <p role="status">{defs.error ?? live.error ?? gt`Loading…`}</p>;
  return (
    <>
      <AgentTabs
        tabs={tabs}
        active={creating ? undefined : active?.id}
        open={open}
        reorder={(ids) => {
          if (!tabId && active) open(active.id);
          reorder(ids);
        }}
        canEdit={canEdit}
        showLibrary={() => show(panel === null ? "" : null)}
        visible={panel !== null}
      />
      <div className="@container/agents flex min-h-0 flex-1 gap-5">
        <div
          className={
            panel === null ? "flex min-w-0 flex-1" : "hidden min-w-0 flex-1 @3xl/agents:flex"
          }
        >
          {creating ? (
            canEdit ? (
              <Create
                key={tabId}
                room={tabId === "room"}
                tabs={tabs}
                environmentId={environmentId}
                projectId={projectId}
                open={open}
              />
            ) : (
              <p>{gt`Read only`}</p>
            )
          ) : active ? (
            <Chat
              key={active.id + (active.room ? "" : active.version) + active.projectId}
              apps={defs.data.miniApps?.[active.projectId] ?? {}}
              environmentId={environmentId}
              tab={active}
              tabs={tabs}
              catalog={catalog}
              show={show}
              creatingApp={attachment?.tab === active.id && attachment.id === null}
              retainOrder={() => reorder(tabs.map((t) => t.id))}
              attached={
                attachment?.tab === active.id
                  ? catalog.find((a) => a.id === attachment.id)
                  : undefined
              }
              detach={() => attach(null)}
              turns={agentTurns(active, live.data.runs)}
              open={open}
            />
          ) : (
            <Button variant="ghost" onClick={() => open()}>{gt`Back`}</Button>
          )}
        </div>
        {panel !== null ? (
          <WebMiniApps
            environmentId={environmentId}
            apps={catalog}
            id={panel}
            app={panel && library.data?.app?.id === panel ? library.data.app : undefined}
            show={show}
            attach={
              active?.allowed && !creating && canSend
                ? (id) => {
                    attach({ tab: active.id, id });
                    show(null);
                  }
                : undefined
            }
            notice={library.error ?? (!library.data ? gt`Loading…` : undefined)}
          />
        ) : null}
      </div>
    </>
  );
}
function Create({
  environmentId,
  projectId,
  open,
  tabs,
  room,
}: Context & { tabs: AgentTab[]; room: boolean }) {
  const gt = useGT(),
    messages = useMessages();
  const [title, setTitle] = useState(""),
    [role, setRole] = useState("");
  const [selected, setSelected] = useState<string[]>([]);
  const l = agentAccessLabels(messages);
  const projects = useProjects();
  const settings = useEnvironmentSettings(environmentId),
    managedPolicy = useManagedPolicy(environmentId),
    providers = useAtomValue(providersIgnoringCheckedAtAtom(environmentId));
  const [model, setModel] = useState<ModelSelection | null>(null);
  const selection =
    model ??
    scheduledTaskDefaultModel(
      { settings, providers, managedPolicy },
      projects.find((p) => p.id === projectId && p.environmentId === environmentId) ?? null,
    );
  const [error, setError] = useState(""),
    [busy, setBusy] = useState(false);
  const save = useAtomCommand(serverEnvironment.saveWorkflowDefinition);
  const people = tabs.filter((t) => !t.room && t.allowed);
  const [draftId] = useState(randomUUID);
  const [access, setAccess] = useState(() => projectAccess(""));
  const shared = commonAgentProject(
    people.filter((p) => selected.includes(p.id)),
    projectId ?? "",
  );
  const draft = agentDraft(
    tabs,
    selected,
    room,
    draftId,
    projectId ?? "",
    title,
    role,
    selection,
    access,
  );
  const submit = async () => {
    if (!draft || busy) return;
    const input = draft;

    setBusy(true);
    const res = await save({ environmentId, input });
    setBusy(false);
    if (res._tag !== "Success") setError(atomCommandFailureMessage(res, messages));
    else if (!res.value.changed) setError(res.value.problems.map((p) => p.message).join("\n"));
    else open(input.name);
  };
  return (
    <div className="min-h-0 flex-1 overflow-auto scrollbar-gutter-both py-8">
      <section className="mx-auto flex max-w-xl flex-col gap-5 rounded-3xl bg-card/80 p-6 shadow-sm sm:p-8">
        <div className="flex items-center gap-3">
          {room ? <MessagesSquare /> : <Bot />}
          <h2>{room ? gt`Group chat` : gt`New agent`}</h2>
        </div>
        <label className="grid gap-2">
          {gt`Name`}
          <Input
            value={title}
            maxLength={60}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.nativeEvent.isComposing) void submit();
            }}
            onChange={(e) => setTitle(e.target.value)}
          />
        </label>
        {agentNameTaken(tabs, title) ? (
          <p role="alert">
            <strong>{gt`Name already in use`}</strong> · {gt`Choose a different name.`}
          </p>
        ) : null}
        {room ? (
          <>
            <p>{gt`Choose 2–6 agents. Only messages in this group are shared.`}</p>
            <div className="grid gap-2 sm:grid-cols-2">
              {people.map((p) => (
                <button
                  key={p.id}
                  type="button"
                  className="flex items-center gap-2 rounded-xl border bg-card/50 p-3 text-left aria-pressed:border-foreground/20 aria-pressed:bg-muted"
                  disabled={!selected.includes(p.id) && selected.length >= 6}
                  aria-pressed={selected.includes(p.id)}
                  onClick={() => setSelected(groupPick(selected, p.id))}
                >
                  <Avatar member={p.title} photo={p.access.avatar} />
                  <span className="grid min-w-0 flex-1">
                    <strong className="truncate">{p.title}</strong>
                    <small className="truncate">{agentModelLabel(p.members[0]!, providers)}</small>
                  </span>
                  {selected.includes(p.id) ? <Check size={16} /> : null}
                </button>
              ))}
            </div>
            {selected.length > 1 ? (
              <div className="grid gap-1.5">
                <div className="flex items-center gap-2">
                  <Crown size={16} aria-hidden="true" />
                  <span className="shrink-0 text-sm font-medium">{l.leader}</span>
                  <FlowSelect
                    label={l.leader}
                    value={selected[0]!}
                    options={leaderChoices(tabs, selected)}
                    onChange={(id) => setSelected(leaderFirst(selected, id))}
                  />
                </div>
                <p className="text-xs text-muted-foreground">{l.leaderHint}</p>
              </div>
            ) : null}
            {shared === undefined ? (
              <p role="alert">{gt`Choose agents with access to the same project.`}</p>
            ) : null}
          </>
        ) : (
          <>
            <div className="grid gap-2">
              <strong>{gt`Model`}</strong>
              <AgentModelField
                environmentId={environmentId}
                projectId={projectId}
                selection={selection}
                onChange={setModel}
                locked={busy}
              />
            </div>
            {!selection ? <p role="alert">{gt`Select a model`}</p> : null}
            <details className="border-t pt-4">
              <summary className="text-sm font-medium">{gt`Profile and instructions (optional)`}</summary>
              <div className="grid gap-4 pt-4">
                <ProfileDetails access={access} set={setAccess} />
                <label className="grid gap-2">
                  {gt`Role and instructions`}
                  <Textarea rows={3} value={role} onChange={(e) => setRole(e.target.value)} />
                </label>
              </div>
            </details>
          </>
        )}
        {error ? <p role="alert">{error}</p> : null}
        <div className="flex justify-end gap-2">
          {tabs.length ? (
            <Button variant="ghost" onClick={() => open()}>{gt`Cancel`}</Button>
          ) : null}
          <Button disabled={!draft || busy} onClick={() => void submit()}>
            {gt`Create`}
            <ChevronRight />
          </Button>
        </div>
      </section>
    </div>
  );
}

type ChatProps = Pick<Context, "environmentId" | "open"> & {
  tab: AgentTab;
  turns: WorkflowRun[];
  apps: AppData;
  tabs: AgentTab[];
  catalog: readonly WebMiniAppSummary[];
  attached: WebMiniAppSummary | undefined;
  creatingApp: boolean;
  show: (id: string) => void;
  detach: () => void;
  retainOrder: () => void;
};
function Chat({
  environmentId,
  tab,
  turns,
  open,
  apps,
  tabs,
  catalog,
  attached,
  creatingApp,
  show,
  detach,
  retainOrder,
}: ChatProps) {
  const [settings, configure] = useState(false),
    [mini, showApps] = useState(false);
  const [options, choose] = useState<AgentMessageOptions>({});
  const l = agentAccessLabels(useMessages());
  const gt = useGT(),
    messages = useMessages();
  const [value, setValue] = useState(""),
    [error, setError] = useState("");
  const [busy, setBusy] = useState(false),
    [limit, setLimit] = useState(6);
  const [confirm, setConfirm] = useState(false);
  const [removal, setRemoval] = useState<{ id: string; version: number }>();
  const removing =
    removal?.version === tab.version ? tab.members.find((m) => m.id === removal.id) : undefined;
  const start = useAtomCommand(serverEnvironment.startWorkflow);
  const cancel = useAtomCommand(serverEnvironment.cancelWorkflowRun);
  const save = useAtomCommand(serverEnvironment.saveWorkflowDefinition);
  const canEdit = useAtomValue(
    serverEnvironment.saveWorkflowDefinition.permissionAtom(environmentId),
  );
  const remove = useAtomCommand(serverEnvironment.deleteWorkflowDefinition);
  const canSend = useAtomValue(serverEnvironment.startWorkflow.permissionAtom(environmentId));
  const canRemove = useAtomValue(
    serverEnvironment.deleteWorkflowDefinition.permissionAtom(environmentId),
  );
  const current = turns.find((t) => !t.endedAt);
  const providers = useAtomValue(providersIgnoringCheckedAtAtom(environmentId));
  const log = useRef<HTMLDivElement>(null);
  const composer = useRef<HTMLTextAreaElement>(null);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- The app library can replace the composer on narrow screens.
  useLayoutEffect(() => {
    if (creatingApp || attached?.id) composer.current?.focus();
  }, [creatingApp, attached?.id]);
  const follow = useRef(true);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- Run detail and Markdown finish rendering after the run summary arrives.
  useLayoutEffect(() => {
    const view = log.current;
    const content = view?.firstElementChild;
    if (!view || !content) return;
    return observeResize([view, content], () => {
      if (follow.current) view.scrollTop = view.scrollHeight;
    });
  }, []);
  const plan = agentReplyPlan(tab, tabs, value);
  const mayUseTools = useAtomValue(serverEnvironment.extensions.permissionAtom(environmentId));
  const offerTools =
    mayUseTools && !attached && !creatingApp && canUseChatTools(tab, options, plan);
  const ask = !!plan.options.askAgentId;
  const create = creatingApp && !plan.options.projectTask;
  const blocked = plan.error || (ask && !attached && !create && !!options.miniApp);
  const send = async () => {
    if (blocked || confirm) return;
    if (!tab.allowed || busy || !canSend || current || !value.trim()) return;
    setBusy(true);
    setError("");
    follow.current = true;
    const r = await start({
      environmentId,
      input: agentSend(tab, value, plan.rounds, randomUUID(), {
        ...(attached
          ? { fresh: !!options.fresh, webAppId: attached.id }
          : creatingApp
            ? { fresh: !!options.fresh, createWebApp: create }
            : options),
        ...plan.options,
        ...(options.chatTools ? { chatTools: offerTools } : {}),
      }),
    });
    setBusy(false);
    if (r._tag !== "Success") setError(atomCommandFailureMessage(r, messages));
    else {
      setValue("");
      detach();
      choose({});
      showApps(false);
    }
  };
  const updateMembers = async (member: string, kick: boolean) => {
    const input = kick ? removeGroupMember(tab, member) : saveGroupLeader(tab, member);
    if (!input || (kick ? !canSend : !!current) || !canEdit || busy) return;
    retainOrder();
    setError("");
    setBusy(true);
    const res = await save({ environmentId, input });
    setBusy(false);
    if (res._tag !== "Success") setError(atomCommandFailureMessage(res, messages));
    else if (!res.value.changed) setError(res.value.problems.map((p) => p.message).join("\n"));
    else configure(false);
  };
  const manage = async () => {
    setBusy(true);
    setError("");
    if (current) {
      const res = await cancel({ environmentId, input: { runId: current.runId } });
      if (res._tag !== "Success") setError(atomCommandFailureMessage(res, messages));
    } else if (confirm) {
      const res = await remove({
        environmentId,
        input: { name: tab.id, expectedVersion: tab.version },
      });
      if (res._tag !== "Success") setError(atomCommandFailureMessage(res, messages));
      else if (!res.value.changed) setError(res.value.problems.map((p) => p.message).join("\n"));
      else open();
    }
    setBusy(false);
  };
  if (settings && canRemove && !tab.room)
    return (
      <AgentSettings
        tabs={tabs}
        tab={tab}
        environmentId={environmentId}
        close={() => {
          configure(false);
          open(tab.id);
        }}
      />
    );
  return (
    <section className="mx-auto flex min-h-0 min-w-0 w-full max-w-3xl flex-1 flex-col">
      <header className="flex items-center gap-3 border-b border-foreground/10 py-4">
        {tab.room ? (
          <GroupAvatar tab={tab} tabs={tabs} />
        ) : (
          <Avatar large member={tab.title} photo={tab.access.avatar} />
        )}
        <div className="min-w-0 flex-1">
          <h2 className="truncate">{tab.title}</h2>
          <p className="truncate text-xs text-muted-foreground">
            {tab.room ? groupMemberLabel(tab, l.leader) : agentTitle(tab, providers)}
          </p>
          {!tab.room && tab.access.description ? (
            <p className="mt-1 line-clamp-2 text-sm text-muted-foreground">
              {tab.access.description}
            </p>
          ) : null}
        </div>
        {tab.allowed && !current && turns.length > 0 ? (
          <Button
            variant={options.fresh ? "outline" : "ghost"}
            size="icon-sm"
            title={options.fresh ? l.resume : l.fresh}
            aria-label={options.fresh ? l.resume : l.fresh}
            onClick={() => choose({ ...options, fresh: !options.fresh })}
          >
            <SquarePen />
          </Button>
        ) : null}
        {tab.room && canEdit && tab.members.length > 0 && (canSend || (!current && tab.allowed)) ? (
          <Button
            variant="ghost"
            size="icon-sm"
            title={l.members}
            aria-label={l.members}
            aria-expanded={settings}
            onClick={() => {
              setConfirm(false);
              setRemoval(undefined);
              configure(!settings);
            }}
          >
            <Crown />
          </Button>
        ) : null}
        {!tab.room && canRemove ? (
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={l.settings}
            title={l.settings}
            onClick={() => {
              retainOrder();
              configure(true);
            }}
          >
            <SlidersHorizontal />
          </Button>
        ) : null}
        {!current && canRemove ? (
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label={gt`Delete`}
            onClick={() => {
              configure(false);
              setConfirm(!confirm);
            }}
          >
            <Trash2 />
          </Button>
        ) : null}
      </header>
      {settings && tab.room && canEdit && tab.members.length > 0 ? (
        <section
          aria-label={l.members}
          className="max-h-[50%] shrink-0 overflow-auto rounded-2xl bg-card/80 p-3"
        >
          <div className="flex items-center gap-3">
            <strong className="mr-auto">{l.members}</strong>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={gt`Close`}
              onClick={() => configure(false)}
            >
              <X />
            </Button>
          </div>
          {removing ? (
            <div className="grid gap-2" role="alert">
              <strong>{removing.name}</strong>
              <p className="text-xs text-muted-foreground">{l.kickHint}</p>
              <div className="flex flex-wrap justify-end gap-2">
                <Button
                  variant="ghost"
                  disabled={busy}
                  onClick={() => setRemoval(undefined)}
                >{gt`Cancel`}</Button>
                <Button
                  variant="destructive"
                  disabled={busy || !canSend}
                  onClick={() => void updateMembers(removing.id, true)}
                >
                  {l.kick}
                </Button>
              </div>
            </div>
          ) : (
            <>
              {!current && tab.allowed && tab.members.length > 1 ? (
                <div className="flex flex-wrap items-center gap-2 py-2">
                  <div className="mr-auto grid gap-1">
                    <span className="text-sm font-medium">{l.leader}</span>
                    <p className="text-xs text-muted-foreground">{l.leaderHint}</p>
                  </div>
                  <FlowSelect
                    label={l.leader}
                    value={tab.members[0]!.id}
                    options={tab.members.map((member) => [member.id, member.name] as const)}
                    onChange={(id) => void updateMembers(id, false)}
                  />
                </div>
              ) : null}
              {tab.members.map((member, i) => (
                <div key={member.id} className="flex items-center gap-2 border-t py-1">
                  <span className="mr-auto truncate">{member.name}</span>
                  {i === 0 ? <Crown className="size-4 shrink-0" aria-label={l.leader} /> : null}
                  {canSend ? (
                    <Button
                      variant="ghost"
                      size="sm"
                      aria-label={l.kick + " · " + member.name}
                      disabled={busy}
                      onClick={() => setRemoval({ id: member.id, version: tab.version })}
                    >
                      {l.kick}
                    </Button>
                  ) : null}
                </div>
              ))}
            </>
          )}
        </section>
      ) : null}
      {confirm && !current ? (
        <div className="flex flex-wrap items-center gap-3 rounded-2xl bg-card/80 p-3">
          <p className="mr-auto">
            {tab.room
              ? gt`Delete this group, its messages and its execution threads? This cannot be undone.`
              : l.removeAgent}
          </p>
          <Button variant="ghost" onClick={() => setConfirm(false)}>{gt`Cancel`}</Button>
          <Button
            variant="destructive"
            disabled={busy}
            onClick={() => void manage()}
          >{gt`Delete`}</Button>
        </div>
      ) : null}
      {!tab.allowed ? (
        <p className="py-4 text-sm">{tab.members.length ? l.denied : l.emptyGroup}</p>
      ) : null}
      {mini && !ask && !attached && tab.allowed ? (
        <MiniApps
          environmentId={environmentId}
          tab={tab}
          apps={apps}
          canEdit={canRemove}
          close={() => showApps(false)}
          choose={(v) => choose({ ...v, fresh: !!options.fresh })}
        />
      ) : null}
      <div
        ref={log}
        onScroll={(event) => {
          const view = event.currentTarget;
          follow.current = view.scrollHeight - view.scrollTop - view.clientHeight < 56;
        }}
        className="min-h-0 flex-1 overflow-y-auto overscroll-contain scrollbar-gutter-both"
        role="log"
      >
        <div className="py-4">
          {!options.fresh && turns.length > limit ? (
            <Button
              variant="ghost"
              onClick={() => setLimit(limit + 6)}
            >{gt`Load earlier messages`}</Button>
          ) : null}
          {options.fresh || turns.length === 0 ? (
            <div className="flex min-h-56 flex-col items-center justify-center gap-3 py-6 text-center">
              {tab.room ? (
                <GroupAvatar tab={tab} tabs={tabs} large />
              ) : (
                <Avatar large member={tab.title} photo={tab.access.avatar} />
              )}
              <h2>{tab.title}</h2>
              <p className="max-w-md text-sm leading-relaxed text-muted-foreground line-clamp-5">
                {tab.room
                  ? gt`Ask the group to discuss a topic or mention one member with @.`
                  : tab.access.description ||
                    tab.members[0]?.prompt ||
                    gt`Ask a question or name another agent to request help.`}
              </p>
            </div>
          ) : null}
          {(options.fresh ? [] : turns)
            .slice(0, limit)
            .reverse()
            .map((run) => (
              <Exchange
                catalog={catalog}
                tabs={tabs}
                show={show}
                key={run.runId}
                run={run}
                environmentId={environmentId}
              />
            ))}
        </div>
      </div>
      <div className="grid shrink-0 gap-2 rounded-3xl bg-card/90 p-3 shadow-sm ring-1 ring-foreground/5 focus-within:ring-foreground/15">
        {create || attached ? (
          <div>
            <Button variant="outline" size="sm" onClick={detach}>
              <LayoutGrid />
              <span className="max-w-52 truncate">
                {attached?.title ?? gt`Request a new mini app`}
              </span>
              <X />
            </Button>
          </div>
        ) : options.miniApp ? (
          <div>
            <Button variant="outline" size="sm" onClick={() => choose({ fresh: !!options.fresh })}>
              {l[options.miniApp]} · {options.append ? l.append : l.read}
              <X />
            </Button>
          </div>
        ) : null}
        <div className="[&_textarea]:max-h-48 [&_textarea]:resize-none [&_textarea]:bg-transparent [&_textarea]:px-1.5 [&_textarea]:text-base [&_textarea]:leading-6">
          <Textarea
            ref={composer}
            unstyled
            aria-label={gt`Message`}
            placeholder={
              create
                ? gt`Describe the mini app you want`
                : tab.room
                  ? gt`Message the group`
                  : gt`Message`
            }
            value={value}
            rows={2}
            disabled={!tab.allowed || !canSend || busy}
            onChange={(e) => setValue(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                void send();
              }
            }}
          />
        </div>
        {error ? <p role="alert">{error}</p> : null}
        {offerTools && options.chatTools ? (
          <p className="text-xs text-muted-foreground">{l.lookup}</p>
        ) : null}
        <div className="flex items-center gap-2">
          {offerTools ? (
            <Button
              variant={options.chatTools ? "outline" : "ghost"}
              size="sm"
              aria-pressed={!!options.chatTools}
              disabled={busy || !!current}
              onClick={() => choose({ ...options, chatTools: !options.chatTools })}
            >
              <Wrench />
              {l.useTools}
              {options.chatTools ? <Check /> : null}
            </Button>
          ) : null}
          <Button variant="ghost" size="sm" onClick={() => show("")}>
            <LayoutGrid />
            {l.mini}
          </Button>
          {!ask &&
          !attached &&
          !creatingApp &&
          tab.projectId &&
          (tab.access.board !== "off" || tab.access.notes !== "off") ? (
            <Button
              variant="ghost"
              size="icon-sm"
              title={gt`Project board and notes`}
              aria-label={gt`Project board and notes`}
              onClick={() => showApps(!mini)}
            >
              <NotebookPen />
            </Button>
          ) : null}
          <div
            aria-live="polite"
            className="mr-auto min-w-0 truncate text-xs text-muted-foreground"
          >
            {blocked ? gt`Select an available agent.` : agentReplyHint(messages, tab, plan, create)}
          </div>
          {current ? (
            <Button disabled={busy || !canSend} variant="outline" onClick={() => void manage()}>
              <Square />
              {gt`Stop`}
            </Button>
          ) : (
            <Button
              size="icon-sm-pill"
              aria-label={gt`Send`}
              disabled={!tab.allowed || !canSend || busy || confirm || blocked || !value.trim()}
              onClick={() => void send()}
            >
              <ArrowUp />
            </Button>
          )}
        </div>
      </div>
    </section>
  );
}

function Exchange({
  run,
  tabs,
  environmentId,
  catalog,
  show,
}: { run: WorkflowRun; environmentId: EnvironmentId } & Pick<
  ChatProps,
  "catalog" | "show" | "tabs"
>) {
  const gt = useGT();
  const { data, error } = useEnvironmentQuery(
    serverEnvironment.workflowRun({ environmentId, input: { runId: run.runId } }),
  );
  if (!data) return <p>{error ?? gt`Loading…`}</p>;
  return (
    <div className="mb-6 flex flex-col gap-7 px-1">
      <div
        className="max-w-[85%] self-end rounded-2xl bg-card px-4 py-3 whitespace-pre-wrap shadow-sm wrap-anywhere"
        dir="auto"
      >
        {data.agentMessage}
      </div>
      {data.steps.map((step) => (
        <article className="flex gap-3" key={step.name}>
          <Avatar
            member={step.name.replace(/ · 2$/u, "")}
            photo={tabs.find((t) => t.title === step.name.replace(/ · 2$/u, ""))?.access.avatar}
          />
          <div className="grid min-w-0 flex-1 gap-1.5">
            <header className="flex items-center gap-3">
              <strong>{step.name.replace(/ · 2$/u, "")}</strong>
              {step.threadId ? (
                <Link
                  className="text-xs text-muted-foreground hover:underline"
                  to="/$environmentId/$threadId"
                  params={buildThreadRouteParams({
                    environmentId,
                    threadId: step.threadId as ThreadId,
                  })}
                >{gt`Open thread`}</Link>
              ) : null}
            </header>
            <div dir="auto" className="min-w-0 text-sm leading-relaxed wrap-anywhere">
              {typeof step.result === "string" ? (
                <ChatMarkdown
                  text={step.result}
                  cwd={undefined}
                  environmentId={environmentId}
                  parseRawHtml={false}
                />
              ) : (
                (step.detail ?? (step.status === "running" ? gt`Running` : null))
              )}
            </div>
            {step.webAppId ? (
              <div>
                <Button
                  variant="outline"
                  disabled={!catalog.some((a) => a.id === step.webAppId)}
                  onClick={() => {
                    if (step.webAppId) show(step.webAppId);
                  }}
                >
                  <LayoutGrid />
                  {catalog.find((a) => a.id === step.webAppId)?.title ?? gt`Mini apps`}{" "}
                  <ChevronRight />
                </Button>
              </div>
            ) : null}
          </div>
        </article>
      ))}
      {run.status === "completed" && run.detail ? <p role="alert">{run.detail}</p> : null}
      {run.status === "paused" || run.status === "cancelled" ? (
        <Link
          className="text-muted-foreground hover:underline"
          to="/workflows"
          search={{ env: environmentId, run: run.runId }}
        >
          {run.status === "paused" ? gt`Paused` : gt`Cancelled`} · {gt`Workflows`}
        </Link>
      ) : null}
    </div>
  );
}
