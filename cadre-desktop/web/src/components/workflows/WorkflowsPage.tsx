import styles from "./workflows.module.css";
import { randomUUID } from "../../lib/utils";
import { useAtomValue } from "@effect/atom-react";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { atomCommandFailureMessage } from "@t3tools/client-runtime/state/runtime";
import {
  isAgentTab,
  readWorkflowQuestion,
  workflowStepDetail,
} from "@t3tools/client-runtime/workflows";
import type { EnvironmentId, ThreadId, WorkflowQuestion, WorkflowRun } from "@t3tools/contracts";
import { useGT, useMessages, useLocale } from "gt-react";
import { Check, ChevronRight, Clock3, GitFork, Plus, Workflow } from "lucide-react";
import { useState } from "react";
import {
  useConnectedEnvironmentIds,
  usePrimaryEnvironmentId,
  useEnvironments,
} from "../../state/environments";
import { useProjects } from "../../state/entities";
import { useEnvironmentQuery } from "../../state/query";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { buildThreadRouteParams } from "../../threadRoutes";
import { Button } from "../ui/button";
import { FlowSelect } from "./FlowSelect";
import { WorkflowEditor } from "./WorkflowEditor";

export function WorkflowsPage() {
  const gt = useGT();
  const { env, run } = useSearch({ from: "/_chat/workflows" });
  const navigate = useNavigate();
  const primary = usePrimaryEnvironmentId();
  const ids = useConnectedEnvironmentIds();
  const { environments } = useEnvironments();
  const id = ids.find((v) => v === (env ?? primary)) ?? (!env ? ids[0] : undefined);
  const open = (environmentId: string, runId?: string) =>
    void navigate({
      to: "/workflows",
      search: { env: environmentId, ...(runId ? { run: runId } : {}) },
    });
  const environmentsMenu =
    ids.length > 1 || !id ? (
      <FlowSelect
        label={gt`Environment`}
        value={id ?? ""}
        options={ids.map((e) => [
          e,
          environments.find((item) => item.environmentId === e)?.label ?? e,
        ])}
        onChange={(v) => open(v)}
      />
    ) : null;
  return (
    <main className={`${styles.cadreFlow} h-full min-w-0 flex-1 overflow-y-auto`}>
      {id ? (
        <FlowWorkspace
          key={id}
          environmentId={id}
          runId={run}
          open={(v) => open(id, v)}
          environmentsMenu={environmentsMenu}
        />
      ) : (
        <div className={styles.flowEmpty}>
          {gt`Connect to an environment to view workflows.`}
          {environmentsMenu}
        </div>
      )}
    </main>
  );
}

type WorkspaceProps = {
  environmentId: EnvironmentId;
  runId: string | undefined;
  open: (runId?: string) => void;
  environmentsMenu: React.ReactNode;
};
function FlowWorkspace({ environmentId, runId, open, environmentsMenu }: WorkspaceProps) {
  const gt = useGT();
  const locale = useLocale();
  const live = useEnvironmentQuery(serverEnvironment.workflowsLive({ environmentId, input: {} }));
  const projects = useProjects().filter((p) => p.environmentId === environmentId);
  const [project, setProject] = useState("");
  const [tab, setTab] = useState<"all" | "pending" | "editor">("all");
  const [editorId, setEditorId] = useState<string | null>(null);
  const [dirty, setDirty] = useState(false);
  const canEdit = useAtomValue(
    serverEnvironment.saveWorkflowDefinition.permissionAtom(environmentId),
  );
  const runs = (live.data?.runs ?? []).filter((r) => !project || r.tags?.includes(project));
  const pending = runs.filter(
    (r) => r.status === "paused" || live.data?.questions.some((q) => q.runId === r.runId),
  );
  const visible = tab === "pending" ? pending : runs;
  const current =
    tab === "pending" && !visible.some((r) => r.runId === runId)
      ? visible[0]?.runId
      : (runId ?? visible[0]?.runId);
  const change = (next: typeof tab, id: string | null = null) => {
    if (dirty && !window.confirm(gt`Discard unsaved workflow changes?`)) return;
    setDirty(false);
    setTab(next);
    setEditorId(id);
    open();
  };
  return (
    <div className={styles.flowContent}>
      <header className={styles.flowLine}>
        <h1>{gt`Workflows`}</h1>
        <div className={styles.flowActions}>
          {environmentsMenu}
          <Button
            disabled={!canEdit || !projects.length}
            onClick={() => change("editor", randomUUID())}
          >
            <Plus />
            {gt`New workflow`}
          </Button>
        </div>
      </header>
      <div className={styles.flowLine}>
        <div className={styles.flowTabs}>
          {(
            [
              ["all", gt`All runs`],
              ["pending", gt`Pending review`],
              ["editor", gt`Editor`],
            ] as const
          ).map(([key, title]) => (
            <button
              key={key}
              type="button"
              aria-pressed={key === tab}
              onClick={() => {
                if (tab !== key) change(key);
              }}
            >
              {title}
              {key === "pending" && pending.length > 0 ? <b>{pending.length}</b> : null}
            </button>
          ))}
        </div>
        {tab !== "editor" ? (
          <FlowSelect
            label={gt`Project`}
            value={project}
            options={[["", gt`All projects`], ...projects.map((p) => [p.id, p.title] as const)]}
            onChange={(v) => {
              setProject(v);
              open();
            }}
          />
        ) : null}
      </div>
      {live.error ? <p role="alert">{live.error}</p> : null}
      {tab === "editor" ? (
        <WorkflowEditor
          key={editorId}
          environmentId={environmentId}
          initialId={editorId}
          projectId={project}
          setDirty={setDirty}
          onRun={(id) => {
            setTab("all");
            setProject("");
            open(id);
          }}
        />
      ) : (
        <section className={`${styles.flowSurface} ${styles.flowRuns}`}>
          <aside>
            {visible.map((r) => (
              <button
                type="button"
                className={styles.flowRun}
                key={r.runId}
                aria-current={r.runId === current}
                onClick={() => open(r.runId)}
              >
                <span className={styles.flowLine}>
                  <strong>{r.title}</strong>
                  <ChevronRight size={15} />
                </span>
                <span className={styles.flowLine}>
                  <RunStatus status={r.status} />
                  <time>
                    {new Date(r.startedAt).toLocaleString(locale, {
                      dateStyle: "short",
                      timeStyle: "short",
                    })}
                  </time>
                </span>
              </button>
            ))}
            {!visible.length ? (
              <p className={styles.flowEmpty}>
                {live.isPending
                  ? gt`Loading…`
                  : tab === "pending"
                    ? gt`No pending approvals`
                    : gt`No runs yet`}
              </p>
            ) : null}
          </aside>
          {current ? (
            <Detail
              key={current}
              environmentId={environmentId}
              runId={current}
              workflows={live.data?.workflows.map((w) => w.name) ?? []}
              edit={(id) => change("editor", id)}
            />
          ) : (
            <div className={styles.flowEmpty}>
              <Workflow size={34} />
              <h2>
                {tab === "pending" ? gt`You're all caught up` : gt`Build your first workflow`}
              </h2>
              <p>
                {!projects.length
                  ? gt`Add a project first.`
                  : gt`Connect agent tasks, approvals, and timers.`}
              </p>
              {projects.length ? (
                <Button
                  variant="outline"
                  onClick={() => change("editor")}
                >{gt`Open editor`}</Button>
              ) : null}
            </div>
          )}
        </section>
      )}
    </div>
  );
}
function RunStatus({ status }: { status: WorkflowRun["status"] }) {
  const gt = useGT();
  const labels = {
    running: gt`Running`,
    completed: gt`Completed`,
    paused: gt`Paused`,
    waiting: gt`Waiting`,
    stopped: gt`Stopped`,
    cancelled: gt`Cancelled`,
    skipped: gt`Skipped`,
  };
  return (
    <span className={styles.flowStatus} data-state={status}>
      {labels[status]}
    </span>
  );
}
function Detail({
  environmentId,
  runId,
  edit,
  workflows,
}: {
  workflows: readonly string[];
  environmentId: EnvironmentId;
  runId: string;
  edit: (id: string) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const locale = useLocale();
  const detail = useEnvironmentQuery(
    serverEnvironment.workflowRun({ environmentId, input: { runId } }),
  );
  const resume = useAtomCommand(serverEnvironment.resumeWorkflowRun);
  const cancel = useAtomCommand(serverEnvironment.cancelWorkflowRun);
  const canManage = useAtomValue(serverEnvironment.cancelWorkflowRun.permissionAtom(environmentId));
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  if (!detail.data) return <div className={styles.flowEmpty}>{detail.error ?? gt`Loading…`}</div>;
  const { run, steps, questions } = detail.data;
  const act = async (action: "cancel" | "resume") => {
    if (action === "cancel" && !window.confirm(gt`Cancel this run?`)) return;
    setBusy(true);
    const result = await (action === "cancel" ? cancel : resume)({
      environmentId,
      input: { runId },
    });
    setBusy(false);
    setError(result._tag === "Success" ? "" : atomCommandFailureMessage(result, messages));
  };
  return (
    <article className={styles.flowDetail}>
      <div className={styles.flowLine}>
        <h2>{run.title}</h2>
        <RunStatus status={run.status} />
      </div>
      <div className={styles.flowLine}>
        <time>{new Date(run.startedAt).toLocaleString(locale)}</time>
        <div className={styles.flowActions}>
          {!isAgentTab(run.workflow) && !run.retired && workflows.includes(run.workflow) ? (
            <Button
              variant="ghost"
              size="sm"
              onClick={() => edit(run.workflow)}
            >{gt`Edit workflow`}</Button>
          ) : null}
          {canManage && run.status === "paused" ? (
            <Button
              size="sm"
              disabled={busy}
              onClick={() => void act("resume")}
            >{gt`Resume`}</Button>
          ) : null}
          {canManage && !run.endedAt ? (
            <Button
              variant="outline"
              size="sm"
              disabled={busy}
              onClick={() => void act("cancel")}
            >{gt`Cancel run`}</Button>
          ) : null}
        </div>
      </div>
      {error || detail.error ? <p role="alert">{error || detail.error}</p> : null}
      {run.detail ? <p>{run.detail}</p> : null}
      {steps.map((step) => (
        <div className={styles.flowRow} key={step.name}>
          <span className={styles.flowMarker} data-state={step.status}>
            {step.status === "completed" ? (
              <Check size={15} />
            ) : step.kind === "sleep" ? (
              <Clock3 size={15} />
            ) : (
              <GitFork size={15} />
            )}
          </span>
          <div className="min-w-0 flex-1">
            <div className={styles.flowLine}>
              <strong>{step.name}</strong>
              <time>{new Date(step.startedAt).toLocaleTimeString(locale)}</time>
            </div>
            {workflowStepDetail(step, locale) ? <p>{workflowStepDetail(step, locale)}</p> : null}
            {step.threadId ? (
              <Link
                to="/$environmentId/$threadId"
                params={buildThreadRouteParams({
                  environmentId: (step.environmentId ?? environmentId) as EnvironmentId,
                  threadId: step.threadId as ThreadId,
                })}
              >{gt`Open thread`}</Link>
            ) : null}
            {step.result !== null ? (
              <details>
                <summary>{gt`Result`}</summary>
                <pre>
                  {typeof step.result === "string"
                    ? step.result
                    : JSON.stringify(step.result, null, 2)}
                </pre>
              </details>
            ) : null}
          </div>
        </div>
      ))}
      {questions?.map((q) => (
        <Question key={q.name} environmentId={environmentId} question={q} />
      ))}
    </article>
  );
}
function Question({
  environmentId,
  question,
}: {
  environmentId: EnvironmentId;
  question: WorkflowQuestion;
}) {
  const gt = useGT();
  const messages = useMessages();
  const view = readWorkflowQuestion(question);
  const [reason, setReason] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const answer = useAtomCommand(serverEnvironment.answerWorkflowQuestion);
  const allowed = useAtomValue(
    serverEnvironment.answerWorkflowQuestion.permissionAtom(environmentId),
  );
  const respond = async (choice: string) => {
    setBusy(true);
    const result = await answer({
      environmentId,
      input: {
        runId: question.runId,
        name: question.name,
        choice,
        ...(reason.trim() ? { reason: reason.trim() } : {}),
      },
    });
    setBusy(false);
    if (result._tag !== "Success") setError(atomCommandFailureMessage(result, messages));
  };
  return (
    <div className={styles.flowApproval}>
      <h3>{view.title}</h3>
      {view.body ? <p>{view.body}</p> : null}
      <input
        placeholder={gt`Reason (optional)`}
        value={reason}
        onChange={(e) => setReason(e.target.value)}
      />
      <div className={styles.flowActions}>
        {view.choices.map((c, i) => (
          <Button
            key={c.value}
            title={c.description ?? c.value}
            variant={i === 0 ? "default" : "outline"}
            disabled={!allowed || busy || (c.requireReason && !reason.trim())}
            onClick={() => void respond(c.value)}
          >
            {c.value}
          </Button>
        ))}
      </div>
      {error ? <p role="alert">{error}</p> : null}
    </div>
  );
}
