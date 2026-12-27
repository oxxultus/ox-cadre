import { useAtomValue } from "@effect/atom-react";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { scheduledTaskDefaultModel } from "@t3tools/client-runtime/scheduled-task-model";
import { atomCommandFailureMessage } from "@t3tools/client-runtime/state/runtime";
import {
  agentTabs,
  agentNameTaken,
  agentMention,
  orderAgentTabs,
  agentAccessLabels,
  projectAccess,
  toggleAgentKey,
  type AppData,
  type AgentMessageOptions,
  agentSend,
  agentTurns,
  agentDraft,
  agentTitle,
  agentModelLabel,
  groupPick,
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
  MessagesSquare,
  Square,
  Trash2,
  UsersRound,
  SlidersHorizontal,
  LayoutGrid,
  SquarePen,
  X,
} from "lucide-react";
import { useLayoutEffect, useRef, useState } from "react";
import { randomUUID, cn } from "../../lib/utils";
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
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Textarea } from "../ui/textarea";
import { FlowSelect } from "./FlowSelect";
import { AgentModelField } from "./WorkflowEditor";
import { AgentSettings, MiniApps, ProfileDetails } from "./AgentAccess";
import { AgentTabs, Avatar, loadOrder } from "./AgentTabs";
import { WebMiniApps } from "./WebMiniApps";
import styles from "./workflows.module.css";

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
    <main
      className={cn(
        styles.cadreFlow,
        "flex h-full min-w-0 flex-1 flex-col overflow-hidden px-4 pt-3 pb-5 sm:px-6",
      )}
    >
      <header className="flex flex-wrap items-center gap-2 pb-3">
        <strong className="mr-auto flex items-center gap-2 text-base">
          <UsersRound size={18} />
          {gt`Agents`}
        </strong>
        {ids.length > 1 || !environmentId ? (
          <FlowSelect
            label={gt`Environment`}
            value={environmentId ?? ""}
            options={ids.map((id) => [
              id,
              environments.find((e) => e.environmentId === id)?.label ?? id,
            ])}
            onChange={(v) => open(v)}
          />
        ) : null}
        {project && environmentId ? (
          <FlowSelect
            label={gt`Project`}
            value={project.id}
            options={projects.map((p) => [p.id, p.title])}
            onChange={(v) =>
              open(
                environmentId,
                v,
                search.tab?.startsWith("cadre-agent-") ? search.tab : undefined,
              )
            }
          />
        ) : null}
      </header>
      {environmentId && project ? (
        <Workspace
          key={JSON.stringify([environmentId, project.id])}
          environmentId={environmentId}
          projectId={project.id}
          tabId={search.tab}
          open={(v) => open(environmentId, project.id, v)}
        />
      ) : (
        <p>{gt`Open a project to create an agent.`}</p>
      )}
    </main>
  );
}

type Context = { environmentId: EnvironmentId; projectId: ProjectId; open: (tab?: string) => void };
function Workspace({
  environmentId,
  projectId,
  tabId,
  open,
}: Context & { tabId: string | undefined }) {
  const gt = useGT();
  const defs = useEnvironmentQuery(
    serverEnvironment.workflowDefinition({ environmentId, input: {} }),
  );
  const live = useEnvironmentQuery(serverEnvironment.workflowsLive({ environmentId, input: {} }));
  const orderKey = JSON.stringify(["cadre.agentTabs", environmentId, projectId]);
  const [order, setOrder] = useState(() => loadOrder(orderKey));
  const reorder = (ids: string[]) => {
    setOrder(ids);
    try {
      localStorage.setItem(orderKey, JSON.stringify(ids));
    } catch {
      /* Keep the order in memory when storage is unavailable. */
    }
  };
  const [panel, show] = useState<string | null>(null);
  const [attachment, attach] = useState<{ tab: string; id: string } | null>(null);
  const library = useEnvironmentQuery(
    serverEnvironment.webApps({ environmentId, input: panel ? { id: panel } : {} }),
  );
  const catalog = library.data?.apps ?? [];
  const tabs = orderAgentTabs(agentTabs(defs.data?.files ?? [], projectId), order);
  const active = tabs.find((a) => a.id === tabId) ?? (!tabId ? tabs[0] : undefined);
  const canEdit = useAtomValue(
    serverEnvironment.saveWorkflowDefinition.permissionAtom(environmentId),
  );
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
      <div className="relative flex min-h-0 flex-1 gap-4">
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
            key={active.id + active.version}
            apps={defs.data.miniApps?.[projectId] ?? {}}
            environmentId={environmentId}
            tab={active}
            tabs={tabs}
            catalog={catalog}
            show={show}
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
        {panel !== null ? (
          <WebMiniApps
            environmentId={environmentId}
            apps={catalog}
            id={panel}
            app={panel && library.data?.app?.id === panel ? library.data.app : undefined}
            show={show}
            attach={
              active?.allowed && !creating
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
  const [access, setAccess] = useState(() => projectAccess(projectId));
  const l = agentAccessLabels(messages);
  const draft = agentDraft(
    tabs,
    selected,
    room,
    draftId,
    projectId,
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
      <section className="mx-auto flex max-w-xl flex-col gap-5 rounded-3xl border bg-card/60 p-6 shadow-sm">
        <div className="flex items-center gap-3">
          {room ? <MessagesSquare /> : <Bot />}
          <h2>{room ? gt`Group chat` : gt`New agent`}</h2>
        </div>
        <label className="grid gap-2">
          {gt`Name`}
          <Input value={title} maxLength={60} onChange={(e) => setTitle(e.target.value)} />
        </label>
        {agentNameTaken(tabs, title) ? (
          <p role="alert">
            <strong>{gt`Name already in use`}</strong> · {gt`Choose a different name.`}
          </p>
        ) : null}
        {room ? (
          <>
            <p>{gt`Choose 2–6 agents in reply order. Each receives your message and earlier replies in this room.`}</p>
            <div className="grid gap-2 sm:grid-cols-2">
              {people.map((p) => (
                <button
                  key={p.id}
                  type="button"
                  className="flex items-center gap-2 rounded-xl border bg-card/50 p-3 text-left aria-pressed:border-primary aria-pressed:bg-primary/10"
                  disabled={!selected.includes(p.id) && selected.length >= 6}
                  aria-pressed={selected.includes(p.id)}
                  onClick={() => setSelected(groupPick(selected, p.id))}
                >
                  <Avatar member={p.title} photo={p.access.avatar} />
                  <span className="grid min-w-0 flex-1">
                    <strong className="truncate">{p.title}</strong>
                    <small className="truncate">{agentModelLabel(p.members[0]!, providers)}</small>
                  </span>
                  {selected.includes(p.id) ? selected.indexOf(p.id) + 1 : null}
                </button>
              ))}
            </div>
            <p>{gt`Groups use each agent’s current role and model.`}</p>
          </>
        ) : (
          <>
            <ProfileDetails access={access} set={setAccess} />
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
            <label className="grid gap-2">
              {gt`Role and instructions`}
              <Textarea rows={5} value={role} onChange={(e) => setRole(e.target.value)} />
            </label>
            <div className="grid gap-3">
              <strong>{l.projects}</strong>
              <div className="grid grid-cols-2 gap-1 rounded-xl bg-muted p-1">
                {[true, false].map((all) => (
                  <button
                    key={String(all)}
                    type="button"
                    aria-pressed={access.allProjects === all}
                    className="rounded-lg px-2 py-2 text-sm aria-pressed:bg-card aria-pressed:shadow-sm"
                    onClick={() => setAccess({ ...access, allProjects: all })}
                  >
                    {all ? l.all : l.some}
                  </button>
                ))}
              </div>
              {access.allProjects ? (
                <small>{l.scope}</small>
              ) : (
                <div className="grid max-h-44 gap-1 overflow-auto">
                  {projects
                    .filter(
                      (p) => p.environmentId === environmentId && !p.isScratch && !p.archivedAt,
                    )
                    .map((p) => (
                      <label key={p.id} className="flex items-center gap-2 py-1 text-sm">
                        <input
                          type="checkbox"
                          checked={access.projectIds.includes(p.id)}
                          onChange={() =>
                            setAccess({
                              ...access,
                              projectIds: toggleAgentKey(access.projectIds, p.id),
                            })
                          }
                        />
                        {p.title}
                      </label>
                    ))}
                </div>
              )}
            </div>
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
    [rounds, setRounds] = useState(1),
    [error, setError] = useState("");
  const [busy, setBusy] = useState(false),
    [limit, setLimit] = useState(6);
  const [confirm, setConfirm] = useState(false);
  const start = useAtomCommand(serverEnvironment.startWorkflow);
  const cancel = useAtomCommand(serverEnvironment.cancelWorkflowRun);
  const remove = useAtomCommand(serverEnvironment.deleteWorkflowDefinition);
  const canSend = useAtomValue(serverEnvironment.startWorkflow.permissionAtom(environmentId));
  const canRemove = useAtomValue(
    serverEnvironment.deleteWorkflowDefinition.permissionAtom(environmentId),
  );
  const current = turns.find((t) => !t.endedAt);
  const last = turns[0];
  const providers = useAtomValue(providersIgnoringCheckedAtAtom(environmentId));
  const edge = useRef<HTMLDivElement>(null);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- Keep the DOM scroll position on incoming replies.
  useLayoutEffect(() => {
    if (last?.updatedAt) edge.current?.scrollIntoView({ block: "nearest" });
  }, [last?.updatedAt]);
  const others = tabs.filter((t) => !t.room && t.allowed && t.id !== tab.id);
  const [person, select] = useState("");
  const [version, remember] = useState<number>();
  const direct = (id: string) => {
    select(id);
    remember(others.find((t) => t.id === id)?.version);
  };
  const [parallel, together] = useState(false);
  const target = others.find((t) => t.id === person);
  const mention = agentMention(tab, value);
  const recipient = tab.room ? mention?.id || person : "";
  const ask = !tab.room && person !== "";
  const send = async () => {
    if (ask && (!target || target.version !== version)) {
      setError(gt`Select an available agent.`);
      return;
    }
    if (!tab.allowed || busy || !canSend || current || !value.trim()) return;
    setBusy(true);
    setError("");
    const r = await start({
      environmentId,
      input: agentSend(tab, value, rounds, randomUUID(), {
        ...(attached || ask ? { fresh: !!options.fresh } : options),
        ...(attached ? { webAppId: attached.id } : {}),
        ...(tab.room
          ? recipient
            ? { recipientId: recipient }
            : { parallel }
          : target
            ? { askAgentId: target.id, askAgentVersion: target.version }
            : {}),
      }),
    });
    setBusy(false);
    if (r._tag !== "Success") setError(atomCommandFailureMessage(r, messages));
    else {
      setValue("");
      detach();
      direct("");
      choose({});
      showApps(false);
    }
  };
  const manage = async () => {
    setBusy(true);
    setError("");
    const res = current
      ? await cancel({ environmentId, input: { runId: current.runId } })
      : await remove({ environmentId, input: { name: tab.id } });
    setBusy(false);
    if (res._tag !== "Success") setError(atomCommandFailureMessage(res, messages));
    else if (!current) open();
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
    <section className="mx-auto flex min-h-0 min-w-0 w-full max-w-4xl flex-1 flex-col">
      <header className="flex items-center gap-3 border-b py-4">
        <Avatar room={tab.room} member={tab.title} photo={tab.access.avatar} />
        <div className="min-w-0 flex-1">
          <h2 className="truncate">{tab.title}</h2>
          <p className="truncate text-xs">{agentTitle(tab, providers)}</p>
          {!tab.room && tab.access.description ? (
            <p className="mt-1 line-clamp-2 text-sm">{tab.access.description}</p>
          ) : null}
        </div>
        {!tab.room && canRemove ? (
          <Button
            variant="ghost"
            aria-label={l.settings}
            title={l.settings}
            onClick={() => {
              retainOrder();
              configure(true);
            }}
          >
            <SlidersHorizontal />
            <span className="hidden sm:inline">{l.settings}</span>
          </Button>
        ) : null}
        {!current && canRemove ? (
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label={gt`Delete`}
            onClick={() => setConfirm(!confirm)}
          >
            <Trash2 />
          </Button>
        ) : null}
      </header>
      {confirm && !current ? (
        <div className="flex items-center gap-3 py-2">
          <p className="mr-auto">{gt`Remove this tab? History stays available. Groups need all their members to continue.`}</p>
          <Button variant="ghost" onClick={() => setConfirm(false)}>{gt`Cancel`}</Button>
          <Button disabled={busy} onClick={() => void manage()}>{gt`Delete`}</Button>
        </div>
      ) : null}
      {tab.allowed ? (
        <div className="mt-2 flex flex-wrap items-center gap-2">
          <Button
            variant={options.fresh ? "outline" : "ghost"}
            size="sm"
            onClick={() => choose({ ...options, fresh: !options.fresh })}
          >
            <SquarePen />
            {options.fresh ? l.resume : l.fresh}
          </Button>
          {!ask && !attached && (tab.access.board !== "off" || tab.access.notes !== "off") ? (
            <Button size="sm" variant="ghost" onClick={() => showApps(!mini)}>
              <LayoutGrid />
              {gt`Project board and notes`}
            </Button>
          ) : null}
          {attached ? (
            <Button variant="outline" size="sm" onClick={detach}>
              <LayoutGrid />
              <span className="max-w-40 truncate">{attached.title}</span>
              <X />
            </Button>
          ) : null}
          {!attached && !ask && options.miniApp ? (
            <Button variant="outline" size="sm" onClick={() => choose({ fresh: !!options.fresh })}>
              {l[options.miniApp]} · {options.append ? l.append : l.read}
              <X />
            </Button>
          ) : null}
        </div>
      ) : (
        <p className="py-4 text-sm">{l.denied}</p>
      )}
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
      <div className="min-h-0 flex-1 overflow-y-auto scrollbar-gutter-both py-4" role="log">
        {!options.fresh && turns.length > limit ? (
          <Button
            variant="ghost"
            onClick={() => setLimit(limit + 6)}
          >{gt`Load earlier messages`}</Button>
        ) : null}
        {options.fresh || turns.length === 0 ? (
          <div className="mx-auto mt-6 grid max-w-lg gap-3">
            {tab.members.map((m) => (
              <div key={m.id} className="flex gap-3 rounded-2xl border bg-card/50 p-4">
                <Avatar member={m.name} photo={tabs.find((t) => t.id === m.id)?.access.avatar} />
                <div className="min-w-0">
                  <strong>{m.name}</strong>
                  <p className="mt-1 line-clamp-4 whitespace-pre-wrap">{m.prompt}</p>
                </div>
              </div>
            ))}
          </div>
        ) : null}
        {(options.fresh ? [] : turns)
          .slice(0, limit)
          .reverse()
          .map((run) => (
            <Exchange
              catalog={catalog}
              show={show}
              key={run.runId}
              run={run}
              environmentId={environmentId}
            />
          ))}
        <div ref={edge} />
      </div>
      <div className="grid gap-2 rounded-2xl border bg-card/80 p-3 shadow-sm">
        <Textarea
          aria-label={gt`Message`}
          placeholder={tab.room ? gt`Message the group` : gt`Message`}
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
        {error ? <p role="alert">{error}</p> : null}
        <div className="flex flex-wrap items-center gap-2">
          {tab.room ? (
            <FlowSelect
              label={gt`Who replies`}
              value={recipient}
              options={[
                ["", gt`Everyone`],
                ...tab.members.map((m) => [m.id, "@" + m.name] as const),
              ]}
              onChange={(v) => {
                direct(v);
                if (mention) setValue(mention.rest);
              }}
            />
          ) : others.length ? (
            <FlowSelect
              label={gt`Ask another agent`}
              value={person}
              options={[
                ["", gt`Ask another agent`],
                ...others.map((t) => [t.id, "→ " + t.title] as const),
              ]}
              onChange={direct}
            />
          ) : null}
          {tab.room && !recipient ? (
            <FlowSelect
              label={gt`Reply order`}
              value={parallel ? "parallel" : "order"}
              options={[
                ["order", gt`In order`],
                ["parallel", gt`In parallel`],
              ]}
              onChange={(v) => together(v === "parallel")}
            />
          ) : null}
          {tab.room && !recipient ? (
            <FlowSelect
              label={gt`Rounds`}
              value={String(rounds)}
              options={[
                ["1", gt`One round`],
                ["2", gt`Two rounds`],
              ]}
              onChange={(v) => setRounds(Number(v))}
            />
          ) : null}
          <small className="mr-auto">
            {tab.room
              ? gt`Messages and replies are shared with all members.`
              : ask
                ? gt`The other agent receives the request, then your agent reviews the reply.`
                : gt`Supervised`}
          </small>
          {current ? (
            <Button disabled={busy || !canSend} variant="outline" onClick={() => void manage()}>
              <Square />
              {gt`Stop`}
            </Button>
          ) : (
            <Button
              size="icon"
              aria-label={gt`Send`}
              disabled={!tab.allowed || !canSend || busy || !value.trim()}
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
  environmentId,
  catalog,
  show,
}: { run: WorkflowRun; environmentId: EnvironmentId } & Pick<ChatProps, "catalog" | "show">) {
  const gt = useGT();
  const { data, error } = useEnvironmentQuery(
    serverEnvironment.workflowRun({ environmentId, input: { runId: run.runId } }),
  );
  if (!data) return <p>{error ?? gt`Loading…`}</p>;
  return (
    <div className="mb-5 flex flex-col gap-5 px-1">
      <div
        className="max-w-[85%] self-end rounded-2xl bg-card px-4 py-3 whitespace-pre-wrap shadow-sm wrap-anywhere"
        dir="auto"
      >
        {data.agentMessage}
      </div>
      {data.steps.map((step) => (
        <article className="flex gap-3" key={step.name}>
          <Avatar member={step.name} />
          <div className="grid min-w-0 flex-1 gap-1.5">
            <header className="flex items-center gap-3">
              <strong>{step.name}</strong>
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
            <div dir="auto" className="text-sm leading-relaxed whitespace-pre-wrap wrap-anywhere">
              {typeof step.result === "string"
                ? step.result
                : (step.detail ?? (step.status === "running" ? gt`Running` : null))}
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
