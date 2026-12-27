import styles from "./workflows.module.css";
import { randomUUID } from "../../lib/utils";
import { useAtomValue } from "@effect/atom-react";
import { scheduledTaskDefaultModel } from "@t3tools/client-runtime/scheduled-task-model";
import { atomCommandFailureMessage } from "@t3tools/client-runtime/state/runtime";
import {
  isAgentTab,
  brokenWorkflowGate,
  firstWorkflowChoice,
  editWorkflowNodes,
  sameWorkflow,
  workflowDraft,
  workflowParents,
  workflowRows,
  type WorkflowDraft,
  type WorkflowNode,
} from "@t3tools/client-runtime/workflows";
import type {
  EnvironmentId,
  ProviderInstanceId,
  ModelSelection,
  ProjectId,
} from "@t3tools/contracts";
import { createModelSelection } from "@t3tools/shared/model";
import { useGT, useMessages } from "gt-react";
import {
  Bot,
  CheckCheck,
  Clock3,
  Copy,
  FileText,
  Play,
  Plus,
  RefreshCw,
  Trash2,
} from "lucide-react";
import { useState } from "react";
import { requestConfirmDialog } from "../../confirmDialog";
import { useEnvironmentSettings } from "../../hooks/useSettings";
import { getCustomModelOptionsByInstance, selectsPlanAgent } from "../../modelSelection";
import { providerInstanceEntriesFor } from "../../providerInstances";
import { useEnvironmentHttpBaseUrl } from "../../state/environments";
import { useProjects } from "../../state/entities";
import { useManagedPolicy } from "../../state/managedPolicy";
import { useEnvironmentQuery } from "../../state/query";
import { providersIgnoringCheckedAtAtom, serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { ProviderModelPicker } from "../chat/ProviderModelPicker";
import { TraitsPicker } from "../chat/TraitsPicker";
import { SETTINGS_PICKER_TRIGGER_CLASSNAME } from "../settings/settingsLayout";
import { Button } from "../ui/button";
import { FlowSelect } from "./FlowSelect";

const icons = { agent: Bot, ask: CheckCheck, sleep: Clock3, step: FileText };
type Props = {
  environmentId: EnvironmentId;
  initialId: string | null;
  projectId: string;
  setDirty: (value: boolean) => void;
  onRun: (id: string) => void;
};
export function WorkflowEditor(props: Props) {
  const gt = useGT();
  const query = useEnvironmentQuery(
    serverEnvironment.workflowDefinition({ environmentId: props.environmentId, input: {} }),
  );
  if (!query.data) return <p role="status">{query.error ?? gt`Loading…`}</p>;
  const files = query.data.files
    .filter((f) => !isAgentTab(f.name))
    .map((file) => ({
      name: file.name,
      flow: workflowDraft(file.source),
    }));
  return <Editor {...props} files={files} />;
}
function Editor({
  environmentId,
  initialId,
  projectId,
  setDirty,
  onRun,
  files,
}: Props & { files: readonly { name: string; flow: WorkflowDraft | null }[] }) {
  const gt = useGT();
  const messages = useMessages();
  const projects = useProjects().filter((p) => p.environmentId === environmentId);
  const settings = useEnvironmentSettings(environmentId);
  const providers = useAtomValue(providersIgnoringCheckedAtAtom(environmentId));
  const managedPolicy = useManagedPolicy(environmentId);
  const baseUrl = useEnvironmentHttpBaseUrl(environmentId);
  const canSave = useAtomValue(
    serverEnvironment.saveWorkflowDefinition.permissionAtom(environmentId),
  );
  const canStart = useAtomValue(serverEnvironment.startWorkflow.permissionAtom(environmentId));
  const save = useAtomCommand(serverEnvironment.saveWorkflowDefinition);
  const remove = useAtomCommand(serverEnvironment.deleteWorkflowDefinition);
  const start = useAtomCommand(serverEnvironment.startWorkflow);
  const hook = useAtomCommand(serverEnvironment.workflowHook);
  const defaultProject = projects.find((p) => p.id === projectId) ?? projects[0];
  const kinds = { agent: gt`Agent`, ask: gt`Approval`, step: gt`Output note`, sleep: gt`Timer` };
  const modelFor = (id: string) =>
    scheduledTaskDefaultModel(
      { settings, providers, managedPolicy },
      projects.find((p) => p.id === id) ?? null,
    );
  const newNode = (index: number, project: string, after: string[]): WorkflowNode => ({
    id: randomUUID(),
    name: gt`Step ${index}`,
    kind: "agent",
    after,
    prompt: "",
    modelSelection: modelFor(project),
  });
  const fresh = (): WorkflowDraft => ({
    projectId: defaultProject?.id ?? "",
    title: gt`Untitled workflow`,
    trigger: { type: "manual" },
    steps: [newNode(1, defaultProject?.id ?? "", [])],
  });
  const [name, setName] = useState(
    () =>
      initialId ??
      files.find((f) => !projectId || f.flow?.projectId === projectId)?.name ??
      randomUUID(),
  );
  const [draft, setDraft] = useState(() => files.find((f) => f.name === name)?.flow ?? fresh());
  const [selected, setSelected] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const original = files.find((f) => f.name === name);
  const [base, setBase] = useState(() => original?.flow);
  const broken = brokenWorkflowGate(draft.steps);
  const changed = !sameWorkflow(base, draft);
  const stale = !sameWorkflow(original?.flow, base);
  const node = draft.steps.find((n) => n.id === selected) ?? draft.steps[0];
  const choices = (kind: WorkflowNode["kind"]) =>
    kind === "ask" ? [gt`Approve`, gt`Decline`] : [];
  const update = (patch: Partial<WorkflowDraft>) => {
    setDraft({ ...draft, ...patch });
    setDirty(true);
    setNotice("");
    setError("");
  };
  const patch = (change: Partial<WorkflowNode> | null) => {
    if (node) update({ steps: editWorkflowNodes(draft.steps, node.id, change) });
  };
  const open = (value: string) => {
    if (changed && !stale && !window.confirm(gt`Discard unsaved workflow changes?`)) return;
    const next = files.find((f) => f.name === value);
    setName(value || randomUUID());
    setSelected("");
    setBase(next?.flow);
    setDraft(next?.flow ?? fresh());
    setDirty(false);
    setError("");
    setNotice("");
  };
  const add = (parallel: boolean) => {
    let index = draft.steps.length + 1;
    const names = new Set(draft.steps.map((step) => step.name));
    while (names.has(gt`Step ${index}`)) index++;
    const next = newNode(
      index,
      draft.projectId,
      node ? (parallel ? [...node.after] : [node.id]) : [],
    );
    setSelected(next.id);
    const when = node ? (parallel ? node.when : firstWorkflowChoice(node)) : null;
    update({ steps: [...draft.steps, { ...next, when }] });
  };
  const act = async (mode: "save" | "run" | "remove" | "copy" | "rotate") => {
    if (mode === "remove" || mode === "rotate") {
      const message =
        mode === "remove"
          ? gt`Delete this workflow? Existing runs will be kept.`
          : gt`Replace this webhook URL? The previous URL will stop working.`;
      if (!(
        (await requestConfirmDialog(message, { variant: "destructive" })) ?? window.confirm(message)
      ))
        return;
    }
    setBusy(true);
    setError("");
    setNotice("");
    const execute = async () => {
      try {
        if (mode === "copy" || mode === "rotate") {
          const r = await hook({ environmentId, input: { name, rotate: mode === "rotate" } });
          if (r._tag !== "Success") {
            setError(atomCommandFailureMessage(r, messages));
            return;
          }
          await navigator.clipboard.writeText(
            baseUrl ? new URL(r.value.path, baseUrl).href : r.value.path,
          );
          setNotice(gt`Webhook URL copied. Keep it private.`);
          return;
        }
        if (mode === "run") {
          const r = await start({ environmentId, input: { name, requestId: randomUUID() } });
          if (r._tag === "Success") onRun(r.value.runId);
          else setError(atomCommandFailureMessage(r, messages));
          return;
        }
        const result =
          mode === "save"
            ? await save({ environmentId, input: { name, source: JSON.stringify(draft) } })
            : await remove({ environmentId, input: { name } });
        if (result._tag !== "Success") {
          setError(atomCommandFailureMessage(result, messages));
          return;
        }
        if (result.value.problems.length) {
          setError(result.value.problems.map((p) => p.message).join("\n"));
          return;
        }
        setDirty(false);
        if (mode === "remove") {
          setBase(undefined);
          setDraft(fresh());
          setName(randomUUID());
          setSelected("");
          setNotice(gt`Workflow deleted`);
        } else {
          setBase(draft);
          setNotice(gt`Saved`);
        }
      } catch (e) {
        setError(String(e));
      }
    };
    return execute().finally(() => {
      setBusy(false);
    });
  };
  const rows = workflowRows(draft.steps);
  const width = Math.max(390, ...rows.map((row) => row.length * 196));
  const left = (i: number, count: number) => width / 2 + (i - (count - 1) / 2) * 196;
  const links = rows.flatMap((row, r) =>
    row.flatMap((n, i) =>
      n.after.map((parent) => {
        const a = rows.findIndex((nodes) => nodes.some((p) => p.id === parent));
        const group = rows[a] ?? [];
        const x = left(
            group.findIndex((p) => p.id === parent),
            group.length,
          ),
          y = a * 114 + 77;
        const tx = left(i, row.length),
          ty = r * 114 + 5;
        return (
          <path
            key={parent + n.id}
            d={`M ${x} ${y} C ${x} ${(y + ty) / 2} ${tx} ${(y + ty) / 2} ${tx} ${ty}`}
            stroke={n.id === node?.id ? "var(--flow-accent)" : "currentColor"}
            strokeDasharray={n.when?.step === parent ? "4 3" : undefined}
          />
        );
      }),
    ),
  );
  const parents = node ? workflowParents(draft.steps, node.id) : [];
  const conditions = parents
    .filter((p) => node?.after.includes(p.id) && p.kind === "ask")
    .flatMap(
      (p) =>
        p.choices?.map((v, i) => ({
          key: p.id + ":" + i,
          label: p.name + " · " + v,
          step: p.id,
          equals: v,
        })) ?? [],
    );
  const isHook = draft.trigger.type !== "manual" && draft.trigger.type !== "interval";
  const locked = busy || !canSave;
  return (
    <section className={styles.flowSurface}>
      <div className={`${styles.flowLine} ${styles.flowToolbar}`}>
        <FlowSelect
          value={original ? name : ""}
          label={gt`Workflow`}
          options={[
            ["", gt`New workflow`],
            ...files.map((f) => [f.name, f.flow?.title ?? f.name] as const),
          ]}
          onChange={open}
        />
        <div className={styles.flowActions}>
          {original && canSave ? (
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label={gt`Delete workflow`}
              disabled={busy || stale}
              onClick={() => void act("remove")}
            >
              <Trash2 />
            </Button>
          ) : null}
          <Button
            variant="outline"
            disabled={locked || !changed || !!broken || stale || !draft.projectId || !node}
            onClick={() => void act("save")}
          >{gt`Save`}</Button>
          <Button
            disabled={!canStart || !original || busy || changed || stale}
            onClick={() => void act("run")}
          >
            <Play />
            {gt`Run`}
          </Button>
        </div>
      </div>
      {error ? <p role="alert">{error}</p> : null}
      {notice ? (
        <p className={styles.flowNotice} role="status">
          {notice}
        </p>
      ) : null}
      {broken ? (
        <p role="alert">
          <button
            type="button"
            onClick={() => setSelected(broken.id)}
          >{gt`Review the condition for ${broken.name} before saving.`}</button>
        </p>
      ) : null}
      {stale ? (
        <p role="alert">
          {gt`This workflow changed elsewhere.`}{" "}
          <button type="button" onClick={() => open(original ? name : "")}>{gt`Reload`}</button>
        </p>
      ) : null}
      <fieldset disabled={locked} className={styles.flowFields}>
        <label>
          {gt`Workflow name`}
          <input value={draft.title} onChange={(e) => update({ title: e.target.value })} />
        </label>
        <label>
          {gt`Project`}
          <FlowSelect
            label={gt`Select a project`}
            value={draft.projectId}
            options={projects.map((p) => [p.id, p.title])}
            onChange={(v) => update({ projectId: v })}
          />
        </label>
        <label>
          {gt`Trigger`}
          <FlowSelect
            label={gt`Trigger`}
            value={draft.trigger.type}
            options={[
              ["manual", gt`Manual`],
              ["interval", gt`Interval`],
              ["webhook", gt`Webhook`],
              ["issues", gt`GitHub issue`],
              ["pullRequest", gt`GitHub pull request`],
            ]}
            onChange={(v) =>
              update({
                trigger:
                  v === "interval"
                    ? { type: v, minutes: 60 }
                    : { type: v as Exclude<WorkflowDraft["trigger"]["type"], "interval"> },
              })
            }
          />
        </label>
        {draft.trigger.type === "interval" ? (
          <label>
            {gt`Minutes`}
            <input
              type="number"
              min={1}
              value={draft.trigger.minutes}
              onChange={(e) =>
                update({ trigger: { type: "interval", minutes: Number(e.target.value) } })
              }
            />
          </label>
        ) : null}
        {isHook && original && !changed ? (
          <div className={styles.flowActions}>
            <Button size="sm" variant="outline" onClick={() => void act("copy")}>
              <Copy />
              {gt`Copy webhook URL`}
            </Button>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label={gt`Rotate URL`}
              onClick={() => void act("rotate")}
            >
              <RefreshCw />
            </Button>
          </div>
        ) : null}
      </fieldset>
      <div className={styles.flowGrid}>
        <div className={styles.flowCanvas}>
          <div className={styles.flowMap} style={{ width, height: rows.length * 114 }}>
            <svg
              aria-hidden="true"
              width={width}
              height={rows.length * 114}
              fill="none"
              strokeWidth="1.6"
            >
              {links}
            </svg>
            {rows.map((row, r) =>
              row.map((n, i) => {
                const Icon = icons[n.kind];
                return (
                  <button
                    type="button"
                    key={n.id}
                    className={styles.flowNode}
                    aria-pressed={n.id === node?.id}
                    style={{ left: left(i, row.length) - 88, top: r * 114 + 5 }}
                    onClick={() => setSelected(n.id)}
                  >
                    <Icon size={18} />
                    <span>
                      <strong>{n.name || kinds[n.kind]}</strong>
                      <small>
                        {n.when?.equals ??
                          (n.kind === "agent" ? n.modelSelection?.model : null) ??
                          kinds[n.kind]}
                      </small>
                    </span>
                  </button>
                );
              }),
            )}
          </div>
          <div className={styles.flowActions}>
            <Button
              variant="outline"
              size="sm"
              disabled={locked || draft.steps.length >= 32}
              onClick={() => add(false)}
            >
              <Plus />
              {gt`Add step`}
            </Button>
            {node ? (
              <Button
                variant="outline"
                size="sm"
                disabled={locked || draft.steps.length >= 32}
                onClick={() => add(true)}
              >{gt`Add parallel step`}</Button>
            ) : null}
          </div>
        </div>
        {node ? (
          <fieldset className={styles.flowInspector} disabled={locked}>
            <div className={styles.flowLine}>
              <h3>{gt`Step settings`}</h3>
              <Button
                size="icon-sm"
                variant="ghost"
                aria-label={gt`Remove step`}
                disabled={draft.steps.length === 1}
                onClick={() => patch(null)}
              >
                <Trash2 />
              </Button>
            </div>
            <label>
              {gt`Name`}
              <input value={node.name} onChange={(e) => patch({ name: e.target.value })} />
            </label>
            <label>
              {gt`Type`}
              <FlowSelect
                value={node.kind}
                label={gt`Type`}
                options={Object.entries(kinds)}
                onChange={(value) => {
                  const kind = value as WorkflowNode["kind"];
                  patch({
                    kind,
                    modelSelection: kind === "agent" ? modelFor(draft.projectId) : null,
                    choices: choices(kind),
                    retries: 0,
                    seconds: kind === "sleep" ? 60 : 0,
                  });
                }}
              />
            </label>
            {parents.length ? (
              <div>
                <strong>{gt`Run after`}</strong>
                {parents.map((p) => (
                  <label key={p.id} className={styles.flowCheck}>
                    <input
                      type="checkbox"
                      checked={node.after.includes(p.id)}
                      onChange={(e) =>
                        patch({
                          after: e.target.checked
                            ? [...node.after, p.id]
                            : node.after.filter((id) => id !== p.id),
                        })
                      }
                    />
                    {p.name}
                  </label>
                ))}
              </div>
            ) : null}
            {conditions.length || node.when ? (
              <label>
                {gt`Condition`}
                <FlowSelect
                  label={
                    node.when && broken?.id === node.id ? gt`Choose a condition` : gt`Condition`
                  }
                  value={
                    conditions.find(
                      (c) => c.step === node.when?.step && c.equals === node.when.equals,
                    )?.key ?? (node.when ? "invalid" : "")
                  }
                  options={[["", gt`Always`], ...conditions.map((c) => [c.key, c.label] as const)]}
                  onChange={(v) => {
                    const c = conditions.find((o) => o.key === v);
                    patch({ when: c ? { step: c.step, equals: c.equals } : null });
                  }}
                />
              </label>
            ) : null}
            {node.kind === "agent" ? (
              <>
                <strong>{gt`Model`}</strong>
                <AgentModelField
                  environmentId={environmentId}
                  projectId={projects.find((p) => p.id === draft.projectId)?.id ?? null}
                  selection={node.modelSelection}
                  locked={locked}
                  onChange={(modelSelection) => patch({ modelSelection })}
                />
                <label>
                  {gt`Retries on failure`}
                  <input
                    type="number"
                    min={0}
                    max={3}
                    value={node.retries ?? 0}
                    onChange={(e) => patch({ retries: Number(e.target.value) })}
                  />
                </label>
              </>
            ) : null}
            {node.kind === "sleep" ? (
              <label>
                {gt`Seconds`}
                <input
                  type="number"
                  min={1}
                  value={node.seconds ?? 60}
                  onChange={(e) => patch({ seconds: Number(e.target.value) })}
                />
              </label>
            ) : (
              <label>
                {node.kind === "ask"
                  ? gt`Question`
                  : node.kind === "step"
                    ? gt`Output note`
                    : gt`Instructions`}
                <textarea
                  rows={4}
                  value={node.prompt}
                  onChange={(e) => patch({ prompt: e.target.value })}
                />
              </label>
            )}
            {node.kind === "ask" ? (
              <label>
                {gt`Choices (one per line)`}
                <textarea
                  rows={3}
                  value={node.choices?.join("\n") ?? ""}
                  onChange={(e) => patch({ choices: e.target.value.split("\n") })}
                />
              </label>
            ) : null}
          </fieldset>
        ) : null}
      </div>
    </section>
  );
}

export function AgentModelField({
  environmentId,
  projectId,
  selection,
  locked,
  onChange,
}: {
  environmentId: EnvironmentId;
  projectId: ProjectId | null;
  selection: ModelSelection | null | undefined;
  locked: boolean;
  onChange: (model: ModelSelection) => void;
}) {
  const settings = useEnvironmentSettings(environmentId);
  const providers = useAtomValue(providersIgnoringCheckedAtAtom(environmentId));
  const patch = ({ modelSelection }: { modelSelection: ModelSelection }) =>
    onChange(modelSelection);
  const entries = providerInstanceEntriesFor(providers, settings, projectId);

  const active = selection?.instanceId ?? entries[0]?.instanceId ?? ("" as ProviderInstanceId);
  const entry = entries.find((e) => e.instanceId === active);
  return (
    <div className={styles.flowActions}>
      <ProviderModelPicker
        environmentId={environmentId}
        disabled={locked}
        activeInstanceId={active}
        model={selection?.model ?? ""}
        lockedProvider={null}
        instanceEntries={entries}
        modelOptionsByInstance={getCustomModelOptionsByInstance(
          settings,
          providers,
          active,
          selection?.model ?? "",
        )}
        isComposerOwned={false}
        triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
        onInstanceModelChange={(id, model) =>
          patch({ modelSelection: createModelSelection(id, model) })
        }
      />
      {selection && entry ? (
        <TraitsPicker
          provider={entry.driverKind}
          models={entry.models}
          model={selection.model}
          modelOptions={selection.options ?? []}
          allowPromptInjectedEffort={false}
          includePlanAgent={selectsPlanAgent(selection.options)}
          disabled={locked}
          triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
          onModelOptionsChange={(options) =>
            patch({
              modelSelection: createModelSelection(selection.instanceId, selection.model, options),
            })
          }
        />
      ) : null}
    </div>
  );
}
