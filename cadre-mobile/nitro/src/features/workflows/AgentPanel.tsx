import { useAtomValue } from "@effect/atom-react";
import {
  agentPanelState,
  agentAccessLabels,
  projectAccess,
  saveAgentAccess,
  saveMiniApp,
  agentToolList,
  agentTools,
  toggleAgentKey,
  boardRows,
  toggleBoardItem,
  type AgentTab,
  type AppData,
  type MiniApp,
  type AgentMessageOptions,
  initialAgentDraft,
  agentTitle,
  groupPick,
  agentModelLabel,
  type AgentDraftState,
} from "@t3tools/client-runtime/workflows";
import { runAgentPanelAction } from "@t3tools/client-runtime/state/server";
import { runAtomCommand, atomCommandFailureMessage } from "@t3tools/client-runtime/state/runtime";
import type { ExtensionReply, EnvironmentId, ProjectId, WorkflowRun } from "@t3tools/contracts";
import { AsyncResult } from "effect/reactivity";
import { useState, type ReactNode } from "react";
import { msg } from "gt-i18n";

import { type StackNavigationProp, useNavigation } from "nitro-ui-navigation";
import { Text, View, TextInput } from "nitro-ui-renderer";
import { useMessages } from "../../i18n/messages.ts";
import { selectSplitDetail, useSplitRole } from "../../navigation/splitView.ts";
import type { DetailRoutes } from "../../routes.ts";
import { appAtomRegistry } from "../../state/registry.ts";
import { serverEnvironment } from "../../state/server.ts";
import { environmentProjects } from "../../state/threads.ts";
import { Button } from "../../ui/Button.tsx";
import { useTheme } from "../../ui/theme.ts";
import { randomUUID } from "../../platform/native.ts";
function Stack({ children }: { children: ReactNode }) {
  return <View layout={{ gap: 10, padding: 10 }}>{children}</View>;
}
function Label({ children }: { children: string }) {
  const theme = useTheme();
  return (
    <Text color={theme.foreground} fontSize={15} numberOfLines={0}>
      {children}
    </Text>
  );
}
function Field({ text, change, placeholder }: FieldProps) {
  const theme = useTheme();
  return (
    <View
      layout={{ paddingLeft: 12, paddingRight: 12, borderWidth: 1 }}
      style={{
        background: theme.inputBackground,
        borderColor: theme.inputBorder,
        cornerRadius: 12,
      }}
    >
      <TextInput
        defaultValue={text}
        placeholder={placeholder}
        onTextChanged={(ev) => change(ev.text)}
        layout={{ height: 48 }}
      />
    </View>
  );
}

type FieldProps = { text: string; change: (s: string) => void; placeholder: string };
type Env = { environmentId: EnvironmentId; label?: string | null };
export function AgentPanel({
  open,
  onToggle,
  environments,
}: {
  open: boolean;
  onToggle: () => void;
  environments: readonly Env[];
}) {
  const m = useMessages();
  const [env, setEnv] = useState<EnvironmentId>();
  const [project, setProject] = useState<ProjectId>();
  const current = environments.find((e) => e.environmentId === env) ?? environments[0];
  const projects = useAtomValue(environmentProjects.projectsAtom).filter(
    (p) => p.environmentId === current?.environmentId,
  );
  const [agent, keep] = useState("");
  const selected = projects.find((p) => p.id === project) ?? projects[0];
  return (
    <Stack>
      <Button label={open ? m(msg("Workflows")) : m(msg("Agents"))} onPress={onToggle} />
      {open ? (
        <>
          {environments.length > 1
            ? environments.map((e) => (
                <Button
                  key={e.environmentId}
                  tone={current === e ? "primary" : "secondary"}
                  label={e.label ?? e.environmentId}
                  onPress={() => setEnv(e.environmentId)}
                />
              ))
            : null}
          {projects.map((p) => (
            <Button
              key={p.id}
              tone={selected === p ? "primary" : "secondary"}
              label={p.title}
              onPress={() => setProject(p.id)}
            />
          ))}
          {current && selected ? (
            <Tabs
              key={JSON.stringify([current.environmentId, selected.id])}
              environmentId={current.environmentId}
              initial={agent}
              keep={keep}
              projectId={selected.id}
              projects={projects}
            />
          ) : (
            <Label>{m(msg("Open a project to create an agent."))}</Label>
          )}
        </>
      ) : null}
    </Stack>
  );
}
type Target = { environmentId: EnvironmentId; projectId: ProjectId };
function Tabs({
  environmentId,
  projectId,
  projects,
  initial,
  keep,
}: Target & { initial: string; keep: (v: string) => void; projects: EditProps["projects"] }) {
  const m = useMessages();
  const registry = appAtomRegistry;
  const config = useAtomValue(serverEnvironment.configValueAtom(environmentId));
  const files = useAtomValue(serverEnvironment.workflowDefinition({ environmentId, input: {} }));
  const live = useAtomValue(serverEnvironment.workflowsLive({ environmentId, input: {} }));
  const canEdit = useAtomValue(
    serverEnvironment.saveWorkflowDefinition.permissionAtom(environmentId),
  );
  const canSend = useAtomValue(serverEnvironment.startWorkflow.permissionAtom(environmentId));
  const [draft, set] = useState(() => initialAgentDraft(initial));
  const [id, newId] = useState(randomUUID);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const update = (p: Partial<AgentDraftState>) => set((old) => ({ ...old, ...p }));
  const show = (tab: string) => {
    keep(tab.startsWith("cadre-agent-") ? tab : "");
    set(initialAgentDraft(tab));
    newId(randomUUID());
    setError("");
  };
  const source = AsyncResult.getOrElse(files, () => null);
  const feed = AsyncResult.getOrElse(live, () => null);
  if (!source || !feed)
    return (
      <Label>
        {files._tag === "Failure" || live._tag === "Failure"
          ? m(msg("Could not load agents."))
          : m(msg("Loading…"))}
      </Label>
    );
  const panel = agentPanelState(config, projectId, source.files, feed.runs, draft, id);
  const { tabs, people, active, room, turns, current, catalog, save } = panel;
  const selection = draft.access ?? projectAccess(projectId);
  const l = agentAccessLabels(m);
  const act = async (action: "delete" | "stop" | "send" | "save") => {
    if (busy) return;
    setBusy(true);
    setError("");
    const result = await runAgentPanelAction(
      registry,
      serverEnvironment,
      environmentId,
      action,
      panel,
      draft,
      id,
      m,
    );
    setBusy(false);
    if (result.error) setError(result.error);
    if (result.show !== undefined) show(result.show);
    if (result.sent) {
      update({ text: "", options: {} });
      newId(randomUUID());
    }
  };
  return (
    <Stack>
      {tabs.map((tab) => (
        <Button
          key={tab.id}
          disabled={busy}
          label={tab.title}
          tone={tab === active ? "primary" : "secondary"}
          onPress={() => show(tab.id)}
        />
      ))}
      {canEdit ? (
        <>
          <Button label={m(msg("New agent"))} disabled={busy} onPress={() => show("new")} />
          <Button
            label={m(msg("Group chat"))}
            disabled={busy || people.length < 2}
            onPress={() => show("room")}
          />
        </>
      ) : null}
      {active ? (
        <Stack>
          <Label>{agentTitle(active, config?.providers ?? [])}</Label>
          <AccessPanel
            key={active.id + active.version}
            tab={active}
            projectId={projectId}
            environmentId={environmentId}
            projects={projects}
            apps={source.miniApps?.[projectId] ?? {}}
            canEdit={!!canEdit}
            options={draft.options ?? {}}
            choose={(options) => update({ options })}
          />
          {(draft.options?.fresh ? [] : turns)
            .slice(0, 6)
            .reverse()
            .map((run) => (
              <Reply key={run.runId} environmentId={environmentId} run={run} />
            ))}
          {active.room ? (
            <>
              <Label>{m(msg("Messages and replies are shared with all members."))}</Label>
              <Button
                label={draft.twice ? m(msg("Two rounds")) : m(msg("One round"))}
                onPress={() => update({ twice: !draft.twice })}
              />
            </>
          ) : null}
          {canSend && (active.allowed || current) ? (
            current ? (
              <Button
                tone="danger"
                label={m(msg("Stop"))}
                disabled={busy}
                onPress={() => void act("stop")}
              />
            ) : (
              <>
                <Field
                  key={id}
                  text={draft.text}
                  change={(text) => update({ text })}
                  placeholder={m(msg("Message"))}
                />
                <Button
                  tone="primary"
                  label={m(msg("Send"))}
                  disabled={busy || !draft.text.trim()}
                  onPress={() => void act("send")}
                />
              </>
            )
          ) : null}
          {canEdit && !current ? (
            draft.confirm ? (
              <>
                <Label>
                  {m(msg("Remove this tab? Existing runs and copies in groups will remain."))}
                </Label>
                <Button label={m(msg("Cancel"))} onPress={() => update({ confirm: false })} />
                <Button
                  disabled={busy}
                  tone="danger"
                  label={m(msg("Delete"))}
                  onPress={() => void act("delete")}
                />
              </>
            ) : (
              <Button
                label={m(msg("Delete"))}
                tone="text"
                onPress={() => update({ confirm: true })}
              />
            )
          ) : null}
        </Stack>
      ) : canEdit ? (
        <Stack key={id}>
          <Field
            text={draft.name}
            change={(name) => update({ name })}
            placeholder={m(msg("Name"))}
          />
          {room ? (
            <>
              <Label>
                {m(
                  msg(
                    "Choose 2–6 agents in reply order. Each receives your message and earlier replies in this room.",
                  ),
                )}
              </Label>
              {people.map((p) => (
                <Button
                  key={p.id}
                  tone={draft.ids.includes(p.id) ? "primary" : "secondary"}
                  label={
                    draft.ids.includes(p.id)
                      ? String(draft.ids.indexOf(p.id) + 1) + " · " + p.title
                      : p.title
                  }
                  onPress={() => update({ ids: groupPick(draft.ids, p.id) })}
                />
              ))}
              <Label>{m(msg("Members and their roles are copied when you create a group."))}</Label>
            </>
          ) : (
            <>
              <Field
                text={draft.role}
                change={(role) => update({ role })}
                placeholder={m(msg("Role and instructions"))}
              />
              <Label>{l.projects}</Label>
              <Button
                tone={selection.allProjects ? "primary" : "secondary"}
                label={l.all}
                onPress={() => update({ access: { ...selection, allProjects: true } })}
              />
              <Button
                tone={!selection.allProjects ? "primary" : "secondary"}
                label={l.some}
                onPress={() => update({ access: { ...selection, allProjects: false } })}
              />
              {selection.allProjects ? (
                <Label>{l.scope}</Label>
              ) : (
                projects.map((p) => (
                  <Button
                    key={p.id}
                    label={p.title}
                    tone={selection.projectIds.includes(p.id) ? "primary" : "secondary"}
                    onPress={() =>
                      update({
                        access: {
                          ...selection,
                          projectIds: toggleAgentKey(selection.projectIds, p.id),
                        },
                      })
                    }
                  />
                ))
              )}
              <Button
                label={
                  catalog.selected
                    ? agentModelLabel({ modelSelection: catalog.selected }, config?.providers ?? [])
                    : m(msg("Choose model"))
                }
                onPress={() => update({ picking: !draft.picking })}
              />
              {draft.picking
                ? catalog.choices.map(({ selection, label }) => (
                    <Button
                      key={JSON.stringify(selection)}
                      label={label}
                      onPress={() => update({ model: selection, picking: false })}
                    />
                  ))
                : null}
              {catalog.efforts.map(({ selection, label }) => (
                <Button
                  key={JSON.stringify(selection)}
                  label={label}
                  tone={
                    JSON.stringify(selection) === JSON.stringify(catalog.selected)
                      ? "primary"
                      : "secondary"
                  }
                  onPress={() => update({ model: selection })}
                />
              ))}
            </>
          )}
          <Button
            tone="primary"
            disabled={busy || !save}
            label={m(msg("Create"))}
            onPress={() => void act("save")}
          />
        </Stack>
      ) : (
        <Label>{m(msg("Read only"))}</Label>
      )}
      {error ? <Label>{error}</Label> : null}
    </Stack>
  );
}

function Reply({ environmentId, run }: { environmentId: EnvironmentId; run: WorkflowRun }) {
  const m = useMessages();
  const navigation = useNavigation<StackNavigationProp<DetailRoutes>>();
  const splitRole = useSplitRole();
  const result = useAtomValue(
    serverEnvironment.workflowRun({ environmentId, input: { runId: run.runId } }),
  );
  const detail = AsyncResult.getOrElse(result, () => null);
  return (
    <Stack>
      {detail?.agentMessage ? <Label>{detail.agentMessage}</Label> : null}
      {detail?.steps.map((step) => (
        <Label key={step.name}>
          {step.name +
            " · " +
            (typeof step.result === "string" ? step.result : (step.detail ?? "…"))}
        </Label>
      ))}
      <Button
        label={m(msg("Workflows"))}
        onPress={() =>
          selectSplitDetail<DetailRoutes, "WorkflowRun">(navigation, splitRole, "WorkflowRun", {
            environmentId,
            runId: run.runId,
            title: run.title,
          })
        }
      />
    </Stack>
  );
}
type EditProps = Target & {
  tab: AgentTab;
  apps: AppData;
  canEdit: boolean;
  options: AgentMessageOptions;
  choose: (options: AgentMessageOptions) => void;
  projects: readonly { id: ProjectId; title: string }[];
};
function AccessPanel({
  environmentId,
  projectId,
  tab,
  apps,
  canEdit,
  projects,
  options,
  choose,
}: EditProps) {
  const m = useMessages(),
    l = agentAccessLabels(m);
  const registry = appAtomRegistry;
  const [access, set] = useState(tab.access);
  const [view, open] = useState<"settings" | "apps" | "tools" | null>(null);
  const [library, loaded] = useState<ExtensionReply>();
  const [err, fail] = useState(""),
    [busy, pending] = useState(false);
  const [doc, edit] = useState({ kind: "board" as MiniApp, body: "", revision: 0 });
  const allowed = useAtomValue(serverEnvironment.extensions.permissionAtom(environmentId));
  const load = async () => {
    pending(true);
    fail("");
    const result = await runAtomCommand(registry, serverEnvironment.extensions, {
      environmentId,
      input: { action: "list", project: projectId },
    });
    pending(false);
    if (result._tag === "Success") {
      loaded(result.value);
      open("tools");
    } else fail(atomCommandFailureMessage(result, m));
  };
  const submit = async (
    input: ReturnType<typeof saveAgentAccess> | ReturnType<typeof saveMiniApp>,
  ) => {
    pending(true);
    const result = await runAtomCommand(registry, serverEnvironment.saveWorkflowDefinition, {
      environmentId,
      input,
    });
    pending(false);
    if (result._tag !== "Success") fail(atomCommandFailureMessage(result, m));
    else if (!result.value.changed) fail(result.value.problems.map((p) => p.message).join("\n"));
    else {
      open(null);
      fail("");
    }
  };
  const rows = library ? agentToolList(tab, library) : [],
    keys = rows.map((r) => r.key),
    included = access.tools[projectId];
  const attach = (append: boolean) => {
    choose({ fresh: !!options.fresh, miniApp: doc.kind, append, appRevision: doc.revision });
    open(null);
  };
  if (view === "settings" || view === "tools")
    return (
      <Stack>
        <Label>{l.projects}</Label>
        <Button
          tone={access.allProjects ? "primary" : "secondary"}
          label={l.all}
          onPress={() => set({ ...access, allProjects: true })}
        />
        <Button
          tone={!access.allProjects ? "primary" : "secondary"}
          label={l.some}
          onPress={() => set({ ...access, allProjects: false })}
        />
        {access.allProjects ? (
          <Label>{l.scope}</Label>
        ) : (
          projects.map((p) => (
            <Button
              label={p.title}
              key={p.id}
              tone={access.projectIds.includes(p.id) ? "primary" : "secondary"}
              onPress={() =>
                set({ ...access, projectIds: toggleAgentKey(access.projectIds, p.id) })
              }
            />
          ))
        )}
        <Label>{l.mini}</Label>
        {(["board", "notes"] as const).map((k) => (
          <Stack key={k}>
            <Label>{l[k]}</Label>
            {(["off", "read", "write"] as const).map((v) => (
              <Button
                key={v}
                label={l[v]}
                tone={v === access[k] ? "primary" : "secondary"}
                onPress={() => set({ ...access, [k]: v })}
              />
            ))}
          </Stack>
        ))}
        <Button label={l.tools} disabled={busy || !allowed} onPress={() => void load()} />
        {view === "tools" ? (
          <>
            <Label>{l.hint}</Label>
            <Button
              tone={!included ? "primary" : "secondary"}
              label={l.inherit}
              onPress={() => set(agentTools(access, projectId, included ? null : keys))}
            />
            {rows.map((r) => (
              <Stack key={r.key}>
                <Button
                  label={r.name}
                  tone={(included ?? keys).includes(r.key) ? "primary" : "secondary"}
                  onPress={() =>
                    set(agentTools(access, projectId, toggleAgentKey(included ?? keys, r.key)))
                  }
                />
                <Label>{r.info}</Label>
              </Stack>
            ))}
          </>
        ) : null}
        {err ? <Label>{err}</Label> : null}
        <Button
          label={m(msg("Save"))}
          disabled={busy}
          onPress={() =>
            void submit(
              saveAgentAccess(tab, {
                ...access,
                projectIds: access.projectIds.filter((id) => projects.some((p) => p.id === id)),
              }),
            )
          }
        />
        <Button
          label={m(msg("Cancel"))}
          onPress={() => {
            open(null);
            fail("");
          }}
        />
      </Stack>
    );
  if (view === "apps")
    return (
      <Stack>
        <Label>{l[doc.kind] + " · " + l[tab.access[doc.kind]]}</Label>
        {doc.kind === "board"
          ? boardRows(doc.body).map((r) => (
              <Button
                key={r.index}
                disabled={!canEdit}
                tone={r.checked ? "primary" : "secondary"}
                label={r.title}
                onPress={() => edit({ ...doc, body: toggleBoardItem(doc.body, r.index) })}
              />
            ))
          : null}
        {canEdit ? (
          <Field
            text={doc.body}
            change={(body) => edit({ ...doc, body })}
            placeholder={l[doc.kind]}
          />
        ) : (
          <Label>{doc.body}</Label>
        )}
        {doc.body !== (apps[doc.kind]?.body ?? "") ? (
          <Button
            label={m(msg("Save"))}
            disabled={busy || !canEdit}
            onPress={() => void submit(saveMiniApp(projectId, doc.kind, doc.body, doc.revision))}
          />
        ) : (
          <>
            <Button label={l.attach} onPress={() => attach(false)} />
            {canEdit && tab.access[doc.kind] === "write" ? (
              <Button label={l.append} onPress={() => attach(true)} />
            ) : null}
          </>
        )}
        {err ? <Label>{err}</Label> : null}
        <Button
          label={m(msg("Close"))}
          onPress={() => {
            open(null);
            fail("");
          }}
        />
      </Stack>
    );
  return (
    <Stack>
      {canEdit && !tab.room ? (
        <Button
          label={l.settings}
          onPress={() => {
            open("settings");
            set(tab.access);
          }}
        />
      ) : null}
      {tab.allowed ? (
        <>
          <Button
            label={options.fresh ? l.resume : l.fresh}
            onPress={() => choose({ ...options, fresh: !options.fresh })}
          />
          {(["board", "notes"] as const)
            .filter((k) => tab.access[k] !== "off")
            .map((k) => (
              <Button
                key={k}
                label={l[k]}
                onPress={() => {
                  edit({ kind: k, body: apps[k]?.body ?? "", revision: apps[k]?.revision ?? 0 });
                  open("apps");
                }}
              />
            ))}
          {options.miniApp ? (
            <Button
              label={l[options.miniApp] + " · " + (options.append ? l.append : l.read) + " ×"}
              onPress={() => choose({ fresh: !!options.fresh })}
            />
          ) : null}
        </>
      ) : (
        <Label>{l.denied}</Label>
      )}
    </Stack>
  );
}
