import { useAtom, useAtomValue } from "@effect/atom-react";
import {
  agentMention,
  agentNameTaken,
  agentPanelState,
  matchesAgentTab,
  orderAgentTabs,
  moveAgentTab,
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
import type {
  AgentAccess,
  ExtensionReply,
  EnvironmentId,
  ProjectId,
  WorkflowRun,
  WebMiniAppSummary,
} from "@t3tools/contracts";
import { AsyncResult } from "effect/reactivity";
import { useEffectEvent, useState, type ReactNode } from "react";
import { msg } from "gt-i18n";

import { type StackNavigationProp, useNavigation } from "nitro-ui-navigation";
import {
  Text,
  View,
  TextInput,
  ScrollView,
  ScrollViewContent,
  GestureRecognizerState,
  PanGestureRecognizer,
  type TextInputRef,
} from "nitro-ui-renderer";
import { useMessages } from "../../i18n/messages.ts";
import { selectSplitDetail, useSplitRole } from "../../navigation/splitView.ts";
import type { DetailRoutes } from "../../routes.ts";
import { appAtomRegistry } from "../../state/registry.ts";
import { serverEnvironment } from "../../state/server.ts";
import { environmentProjects } from "../../state/threads.ts";
import { Button } from "../../ui/Button.tsx";
import { Icon } from "../../ui/Icon.tsx";
import { useTheme } from "../../ui/theme.ts";
import { randomUUID } from "../../platform/native.ts";
import { preferencesAtom, savePreferences } from "../../state/preferences.ts";
import { AgentAvatar, pickAvatar } from "./AgentAvatar.tsx";
import { MiniAppCard, MiniAppLibrary } from "./MiniAppLibrary.tsx";
import { agentAppsAtom } from "./WebMiniAppScreen.tsx";

function focusOnMount(input: TextInputRef | null) {
  input?.focus();
}
function Row({ children }: { children: ReactNode }) {
  return (
    <ScrollView layout={{ flex: undefined, flexDirection: "row", height: 48 }}>
      <ScrollViewContent layout={{ flexDirection: "row", gap: 8, alignItems: "center" }}>
        {children}
      </ScrollViewContent>
    </ScrollView>
  );
}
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
function Field({ text, change, placeholder, focus, multiline = true }: FieldProps) {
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
        ref={focus ? focusOnMount : undefined}
        multiline={multiline}
        defaultValue={text}
        placeholder={placeholder}
        onTextChanged={(ev) => change(ev.text)}
        layout={{ height: multiline ? 88 : 48 }}
      />
    </View>
  );
}

type FieldProps = {
  text: string;
  change: (s: string) => void;
  placeholder: string;
  focus?: boolean;
  multiline?: boolean;
};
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
          <Row>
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
          </Row>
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
            <>
              <Label>{m(msg("Open a project to create an agent."))}</Label>
              {current ? <MiniAppLibrary environmentId={current.environmentId} /> : null}
            </>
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
  const key = JSON.stringify([environmentId, projectId]);
  const orders = useAtomValue(preferencesAtom, (prefs) => prefs.agentTabOrders);
  const persist = (order: string[]) =>
    void savePreferences({ agentTabOrders: { ...orders, [key]: order } });

  const [draft, set] = useState(() => initialAgentDraft(initial));
  const [id, newId] = useState(randomUUID);
  const [apps, setApps] = useAtom(agentAppsAtom(id));
  const { options, library } = apps;
  const libraryQuery = useAtomValue(serverEnvironment.webApps({ environmentId, input: {} }));
  const webApps = AsyncResult.getOrElse(libraryQuery, () => null)?.apps ?? [];
  const canChange = useAtomValue(serverEnvironment.changeWebApp.permissionAtom(environmentId));
  const [reply, setReply] = useState<AgentMessageOptions>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const update = (p: Partial<AgentDraftState>) => set((old) => ({ ...old, ...p }));
  const show = (tab: string) => {
    keep(tab.startsWith("cadre-agent-") ? tab : "");
    set(initialAgentDraft(tab));
    setReply({});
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
  const mention = active && agentMention(active, draft.text);
  const destination = mention ? { recipientId: mention.id } : reply;
  const duplicate = !active && agentNameTaken(tabs, draft.name);
  const sorted = orderAgentTabs(tabs, orders?.[key] ?? []);
  if (draft.tabId === "" && sorted[0]) set({ ...draft, tabId: sorted[0].id });
  const selection = draft.access ?? projectAccess(projectId);
  const composerId = canChange && canSend && active?.allowed && !current && !busy ? id : undefined;
  const selectedApp = webApps.find((app) => app.id === options.webAppId);
  const targets = people.filter((p) => p.id !== active?.id);
  const invalidApp = !!options.webAppId && (!selectedApp || !canChange);
  const invalidTarget =
    !!reply.askAgentId &&
    (!targets.some((p) => p.id === reply.askAgentId && p.version === reply.askAgentVersion) ||
      !!options.miniApp);
  const choose = (options: AgentMessageOptions) => {
    if (options.miniApp && reply.askAgentId) setReply({});
    setApps({ library: false, options });
  };
  const models = (
    <ModelPicker
      catalog={catalog}
      label={
        draft.model
          ? agentModelLabel({ modelSelection: draft.model }, config?.providers ?? [])
          : m(msg("Choose model"))
      }
      picking={draft.picking}
      update={update}
    />
  );
  const l = agentAccessLabels(m);
  const act = async (action: "delete" | "stop" | "send" | "save") => {
    if (busy || (action === "send" && (invalidTarget || invalidApp))) return;
    setBusy(true);
    setError("");
    const result = await runAgentPanelAction(
      registry,
      serverEnvironment,
      environmentId,
      action,
      panel,
      {
        ...draft,
        twice: !destination.recipientId && draft.twice,
        options: { ...options, ...destination },
      },
      id,
      m,
    );
    setBusy(false);
    if (result.error) setError(result.error);
    if (result.show !== undefined) show(result.show);
    if (result.sent) {
      update({ text: "", twice: false });
      setReply({});
      newId(randomUUID());
    }
  };
  return (
    <Stack>
      <AgentTabBar sorted={sorted} active={active} persist={persist} busy={busy} select={show} />
      <Row>
        <Button
          icon={library ? "chevron.left" : "square.grid.2x2"}
          label={library ? m(msg("Back")) : l.mini}
          disabled={busy}
          onPress={() => setApps({ ...apps, library: !library })}
        />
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
      </Row>
      {library ? <MiniAppLibrary environmentId={environmentId} composerId={composerId} /> : null}
      {active ? (
        <Stack>
          {!library ? (
            <>
              <AgentHeader tab={active} model={agentTitle(active, config?.providers ?? [])} />
              {active.room ? (
                <Label>{m(msg("Group members use their current profiles."))}</Label>
              ) : null}
            </>
          ) : null}
          <AccessPanel
            key={active.id + active.version}
            tab={active}
            projectId={projectId}
            environmentId={environmentId}
            projects={projects}
            apps={source.miniApps?.[projectId] ?? {}}
            canEdit={!!canEdit}
            options={options}
            libraryOpen={library}
            choose={choose}
            modelPicker={models}
            editModel={() =>
              update({ model: active.members[0]?.modelSelection ?? null, picking: false })
            }
            model={draft.model}
            tabs={tabs}
          />
          {library ? null : (
            <>
              {(options.fresh ? [] : turns)
                .slice(0, 6)
                .reverse()
                .map((run) => (
                  <Reply
                    key={run.runId}
                    environmentId={environmentId}
                    run={run}
                    apps={webApps}
                    composerId={composerId}
                  />
                ))}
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
                    <ReplyOptions
                      key={"replies-" + id}
                      active={active}
                      targets={targets}
                      reply={destination}
                      mention={mention?.name}
                      setReply={(next) => {
                        setReply(next);
                        if (next.recipientId) update({ twice: false });
                      }}
                      twice={draft.twice}
                      toggleRounds={() => update({ twice: !draft.twice })}
                      projectApp={!!options.miniApp}
                    />
                    {invalidTarget ? <Label>{m(msg("Choose an available agent."))}</Label> : null}
                    {options.webAppId ? (
                      <Button
                        label={(selectedApp?.title ?? m(msg("This app cannot be shown."))) + " ×"}
                        icon="square.grid.2x2"
                        onPress={() => choose({ fresh: !!options.fresh })}
                      />
                    ) : (
                      <Button
                        tone="text"
                        icon="square.grid.2x2"
                        label={l.mini}
                        onPress={() => setApps({ ...apps, library: true })}
                        disabled={busy}
                      />
                    )}
                    <Field
                      key={id}
                      focus={apps.request || !!options.webAppId || !!options.miniApp}
                      text={draft.text}
                      change={(text) => update({ text })}
                      placeholder={
                        apps.request ? m(msg("Describe the mini app you want")) : m(msg("Message"))
                      }
                    />
                    <Button
                      tone="primary"
                      label={m(msg("Send"))}
                      disabled={busy || invalidTarget || invalidApp || !draft.text.trim()}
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
            </>
          )}
        </Stack>
      ) : library ? null : canEdit ? (
        <Stack key={id}>
          <Field
            text={draft.name}
            change={(name) => update({ name })}
            placeholder={m(msg("Name"))}
            multiline={false}
          />
          {duplicate ? <Label>{m(msg("Name already in use"))}</Label> : null}
          {room ? (
            <>
              <Label>
                {draft.ids.length === 0
                  ? m(
                      msg(
                        "Choose 2–6 agents in reply order. Each receives your message and earlier replies in this room.",
                      ),
                    )
                  : m(msg("Choose 2–6 agents. You can change the reply mode before sending."))}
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
              {draft.ids.length >= 2 ? (
                <Label>
                  {m(msg("Members and their roles are copied when you create a group."))}
                </Label>
              ) : null}
            </>
          ) : (
            <>
              <Profile access={selection} change={(access) => update({ access })} />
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
              {models}
            </>
          )}
          <Button
            tone="primary"
            disabled={
              busy ||
              duplicate ||
              !save ||
              (!room && Array.from(selection.description ?? "").length > 500)
            }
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

function Reply({
  environmentId,
  run,
  apps,
  composerId,
}: {
  environmentId: EnvironmentId;
  run: WorkflowRun;
  apps: readonly WebMiniAppSummary[];
  composerId?: string;
}) {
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
            (step.said ?? (typeof step.result === "string" ? step.result : (step.detail ?? "…")))}
        </Label>
      ))}
      {apps
        .filter(
          (app) =>
            app.runId === run.runId || detail?.steps.some((step) => step.webAppId === app.id),
        )
        .map((app) => (
          <MiniAppCard
            key={JSON.stringify([app.id, app.revision])}
            app={app}
            environmentId={environmentId}
            composerId={composerId}
          />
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
  libraryOpen: boolean;
  modelPicker: ReactNode;
  model: AgentDraftState["model"];
  editModel: () => void;
  tabs: readonly AgentTab[];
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
  libraryOpen,
  modelPicker,
  model,
  editModel,
  tabs,
}: EditProps) {
  const m = useMessages(),
    l = agentAccessLabels(m);
  const registry = appAtomRegistry;
  const [access, set] = useState(tab.access);
  const [title, rename] = useState(tab.title);
  const [role, assign] = useState(tab.members[0]?.prompt ?? "");
  const duplicate = agentNameTaken(tabs, title, tab.id);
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
  if (!libraryOpen && (view === "settings" || view === "tools"))
    return (
      <Stack>
        <Field text={title} placeholder={m(msg("Name"))} change={rename} multiline={false} />
        {duplicate ? <Label>{m(msg("Name already in use"))}</Label> : null}
        <Profile access={access} change={set} />
        <Field text={role} placeholder={m(msg("Role and instructions"))} change={assign} />
        {modelPicker}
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
          disabled={
            busy ||
            !model ||
            duplicate ||
            !title.trim() ||
            !role.trim() ||
            Array.from(access.description ?? "").length > 500
          }
          onPress={() =>
            model &&
            void submit(
              saveAgentAccess(
                tab,
                {
                  ...access,
                  projectIds: access.projectIds.filter((id) => projects.some((p) => p.id === id)),
                },
                { title, role, model },
              ),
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
  if (libraryOpen && view === "apps")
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
      {canEdit && !tab.room && !libraryOpen ? (
        <Button
          label={l.settings}
          onPress={() => {
            open("settings");
            set(tab.access);
            rename(tab.title);
            assign(tab.members[0]?.prompt ?? "");
            editModel();
          }}
        />
      ) : null}
      {tab.allowed ? (
        <>
          {libraryOpen ? null : (
            <Button
              label={options.fresh ? l.resume : l.fresh}
              onPress={() => choose({ ...options, fresh: !options.fresh })}
            />
          )}
          {libraryOpen && (tab.access.board !== "off" || tab.access.notes !== "off") ? (
            <>
              <Label>{m(msg("Project mini apps"))}</Label>
              {(["board", "notes"] as const)
                .filter((k) => tab.access[k] !== "off")
                .map((k) => (
                  <Button
                    key={k}
                    label={l[k]}
                    onPress={() => {
                      edit({
                        kind: k,
                        body: apps[k]?.body ?? "",
                        revision: apps[k]?.revision ?? 0,
                      });
                      open("apps");
                    }}
                  />
                ))}
            </>
          ) : null}
          {!libraryOpen && options.miniApp ? (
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

function AgentHeader({ tab, model }: { tab: AgentTab; model: string }) {
  const photo = tab.access.avatar?.startsWith("data:image/jpeg;base64,") ? (
    <AgentAvatar uri={tab.access.avatar} size={46} />
  ) : null;
  const theme = useTheme();
  return (
    <View layout={{ flexDirection: "row", gap: 12, alignItems: "center" }}>
      {photo}
      <View layout={{ flex: 1, gap: 4 }}>
        <Text fontSize={19} fontWeight="semibold" color={theme.foreground} numberOfLines={2}>
          {tab.title}
        </Text>
        <Text fontSize={13} numberOfLines={0} color={theme.muted}>
          {model}
        </Text>
        {tab.access.description ? <Label>{tab.access.description}</Label> : null}
      </View>
    </View>
  );
}

function Profile({ access, change }: { access: AgentAccess; change: (a: AgentAccess) => void }) {
  const m = useMessages();
  const [error, fail] = useState(false);
  const [busy, pending] = useState(false);
  const photo = async () => {
    if (busy) return;
    pending(true);
    fail(false);
    try {
      const avatar = await pickAvatar();
      if (avatar !== null) {
        if (avatar.length > 24 * 1024) fail(true);
        else change({ ...access, avatar });
      }
    } catch {
      fail(true);
    }
    pending(false);
  };
  const length = Array.from(access.description ?? "").length;
  return (
    <>
      {access.avatar?.startsWith("data:image/jpeg;base64,") ? (
        <AgentAvatar uri={access.avatar} size={72} />
      ) : null}
      <Button label={m(msg("Choose photo"))} onPress={() => void photo()} disabled={busy} />
      {access.avatar ? (
        <Button
          tone="text"
          label={m(msg("Remove photo"))}
          disabled={busy}
          onPress={() => {
            const { avatar: _, ...rest } = access;
            change(rest);
            fail(false);
          }}
        />
      ) : null}
      {error ? <Label>{m(msg("Could not use this photo. Try another one."))}</Label> : null}
      <Field
        text={access.description ?? ""}
        placeholder={m(msg("About this agent"))}
        change={(description) => change({ ...access, description })}
      />
      <Label>{length + "/500"}</Label>
    </>
  );
}

function ModelPicker({
  catalog,
  label,
  picking,
  update,
}: {
  catalog: ReturnType<typeof agentPanelState>["catalog"];
  label: string;
  picking: boolean;
  update: (p: Partial<AgentDraftState>) => void;
}) {
  return (
    <>
      <Button label={label} onPress={() => update({ picking: !picking })} />
      {picking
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
            JSON.stringify(selection) === JSON.stringify(catalog.selected) ? "primary" : "secondary"
          }
          onPress={() => update({ model: selection })}
        />
      ))}
    </>
  );
}

function AgentTabBar({
  persist,
  sorted,
  active,
  busy,
  select,
}: {
  persist: (order: string[]) => void;
  sorted: readonly AgentTab[];
  active: AgentTab | undefined;
  busy: boolean;
  select: (tab: string) => void;
}) {
  const m = useMessages();
  const [search, setSearch] = useState("");
  const [sorting, reorder] = useState(false);
  const index = sorted.findIndex((tab) => tab === active);
  const move = (offset: number) => {
    const target = sorted[index + offset];
    if (active && target) persist(moveAgentTab(sorted, active.id, target.id));
  };
  const filtered = sorted.filter((tab) => matchesAgentTab(tab, search));
  const canSort = active && sorted.length > 1 && !search.trim();
  const button = (tab: AgentTab) => (
    <Button
      key={tab.id}
      disabled={busy}
      label={tab.title}
      tone={tab === active ? "primary" : "secondary"}
      icon={tab.room ? "person.2" : undefined}
      onPress={() => {
        if (tab !== active) select(tab.id);
      }}
    />
  );
  if (!sorted.length) return null;
  return (
    <>
      {sorted.length >= 5 || search ? (
        <Field
          text={search}
          change={setSearch}
          placeholder={m(msg("Search agents and groups"))}
          multiline={false}
        />
      ) : null}
      {canSort ? (
        <Row>
          <Button
            label={sorting ? m(msg("Done")) : m(msg("Reorder tabs"))}
            onPress={() => reorder(!sorting)}
            tone="text"
          />
          {sorting ? (
            <>
              <Button
                label={m(msg("Move tab left"))}
                icon="arrow.left"
                disabled={busy || index === 0}
                onPress={() => move(-1)}
              />
              <Button
                label={m(msg("Move tab right"))}
                icon="arrow.right"
                disabled={busy || index === sorted.length - 1}
                onPress={() => move(1)}
              />
            </>
          ) : null}
        </Row>
      ) : null}
      {canSort && sorting && !busy ? (
        <TabOrderList
          key={sorted.map((tab) => tab.id).join(",")}
          sorted={sorted}
          persist={persist}
          button={button}
        />
      ) : filtered.length === 0 ? (
        <Label>{m(msg("No matches"))}</Label>
      ) : (
        <Row>{filtered.map(button)}</Row>
      )}
    </>
  );
}

const TAB_ROW_HEIGHT = 56;

function TabOrderList({
  sorted,
  persist,
  button,
}: {
  sorted: readonly AgentTab[];
  persist: (order: string[]) => void;
  button: (tab: AgentTab) => ReactNode;
}) {
  const [drag, preview] = useState<{ from: number; to: number } | null>(null);
  const move = (from: number, steps: number, ended: boolean) => {
    const to = Math.max(0, Math.min(sorted.length - 1, from + steps));
    if (!ended) {
      if (drag?.from !== from || drag.to !== to) preview({ from, to });
      return;
    }
    preview(null);
    if (from !== to) persist(moveAgentTab(sorted, sorted[from]!.id, sorted[to]!.id));
  };
  const displayed =
    drag && drag.from !== drag.to
      ? orderAgentTabs(sorted, moveAgentTab(sorted, sorted[drag.from]!.id, sorted[drag.to]!.id))
      : sorted;
  // Keep native handles in their original slots so previewing a move never detaches the gesture.
  return (
    <View>
      {sorted.map((tab, index) => {
        const item = displayed[index]!;
        const opacity = drag && drag.to !== index ? 0.6 : 1;
        return (
          <View
            key={tab.id}
            layout={{ height: TAB_ROW_HEIGHT, flexDirection: "row", alignItems: "center" }}
            style={{ opacity }}
          >
            <View layout={{ flex: 1 }}>{button(item)}</View>
            <TabDragHandle
              onDrag={(dy, ended) => move(index, Math.round(dy / TAB_ROW_HEIGHT), ended)}
            />
          </View>
        );
      })}
    </View>
  );
}

function TabDragHandle({ onDrag }: { onDrag: (dy: number, ended: boolean) => void }) {
  const theme = useTheme();
  const drag = useEffectEvent(onDrag);
  const [recognizers] = useState(() => {
    const pan = new PanGestureRecognizer();
    pan.minimumNumberOfTouches = 1;
    pan.maximumNumberOfTouches = 1;
    pan.onPan = (gesture, view) => {
      switch (gesture.state) {
        case GestureRecognizerState.Began:
        case GestureRecognizerState.Changed:
          drag(gesture.translation(view).y, false);
          break;
        case GestureRecognizerState.Ended:
          drag(gesture.translation(view).y, true);
          break;
        case GestureRecognizerState.Cancelled:
        case GestureRecognizerState.Failed:
          drag(0, true);
          break;
      }
    };
    return [pan];
  });
  return (
    <View
      gestureRecognizers={recognizers}
      layout={{ width: 48, height: 48, alignItems: "center", justifyContent: "center" }}
    >
      <Icon name="line.3.horizontal" size={20} color={theme.muted} />
    </View>
  );
}

function ReplyOptions({
  active,
  targets,
  mention,
  reply,
  setReply,
  twice,
  toggleRounds,
  projectApp,
}: {
  active: AgentTab;
  targets: readonly AgentTab[];
  mention?: string;
  reply: AgentMessageOptions;
  setReply: (reply: AgentMessageOptions) => void;
  twice: boolean;
  toggleRounds: () => void;
  projectApp: boolean;
}) {
  const m = useMessages();
  const [picking, pick] = useState(false);
  if (active.room)
    return (
      <>
        <Label>{m(msg("Messages and replies are shared with all members."))}</Label>
        {mention ? (
          <Label>{"@" + mention}</Label>
        ) : (
          <Row>
            <Button
              label={m(msg("Everyone"))}
              tone={reply.recipientId ? "secondary" : "primary"}
              onPress={() => setReply({})}
            />
            {active.members.map((member) => (
              <Button
                key={member.id}
                label={member.name}
                tone={reply.recipientId === member.id ? "primary" : "secondary"}
                onPress={() => setReply({ recipientId: member.id })}
              />
            ))}
          </Row>
        )}
        {!reply.recipientId ? (
          <>
            <Row>
              <Button
                label={m(msg("In order"))}
                tone={!reply.parallel ? "primary" : "secondary"}
                onPress={() => setReply({})}
              />
              <Button
                label={m(msg("Simultaneous replies"))}
                tone={reply.parallel ? "primary" : "secondary"}
                onPress={() => setReply({ parallel: true })}
              />
            </Row>
            <Button
              label={twice ? m(msg("Two rounds")) : m(msg("One round"))}
              onPress={toggleRounds}
            />
          </>
        ) : null}
      </>
    );
  if (projectApp || (!targets.length && !reply.askAgentId)) return null;
  const target = targets.find((tab) => tab.id === reply.askAgentId);
  if (reply.askAgentId)
    return (
      <>
        <Button
          label={(target?.title ?? m(msg("Choose an available agent."))) + " ×"}
          onPress={() => setReply({})}
        />
        <Label>
          {m(msg("Your agent will write the request and summarize the other agent’s reply."))}
        </Label>
      </>
    );
  return (
    <>
      <Button
        label={picking ? m(msg("Cancel")) : m(msg("Ask another agent"))}
        onPress={() => pick(!picking)}
      />
      {picking ? (
        <Row>
          {targets.map((tab) => (
            <Button
              key={tab.id}
              label={tab.title}
              onPress={() => {
                pick(false);
                setReply({ askAgentId: tab.id, askAgentVersion: tab.version });
              }}
            />
          ))}
        </Row>
      ) : null}
    </>
  );
}
