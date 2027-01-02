import { tryCopyTextWithHaptic as copyText } from "../../lib/copyTextWithHaptic";
import { McpSignInSheet } from "../threads/McpSignInSheet";
import { RegistryContext, useAtomValue } from "@effect/atom-react";
import {
  agentReplyHint,
  agentReplyPlan,
  agentNameTaken,
  commonAgentProject,
  agentPanelState,
  matchesAgentTab,
  orderAgentTabs,
  moveAgentTab,
  agentAccessLabels,
  folderInstructions,
  agentTransferNotice,
  projectAccess,
  saveAgentAccess,
  mailboxModel,
  isMailbox,
  agentConnectorChoices,
  agentToolPrompts,
  connectorLabels,
  connectorRequest,
  emptyGoogleClient,
  googlePersonalSetupUrl,
  toggleAgentKey,
  type AgentTab,
  initialAgentDraft,
  agentTitle,
  groupPick,
  leaderFirst,
  leaderChoices,
  groupMemberLabel,
  agentModelLabel,
  type AgentDraftState,
} from "@t3tools/client-runtime/workflows";
import { runAgentPanelAction } from "@t3tools/client-runtime/state/server";
import { runAtomCommand, atomCommandFailureMessage } from "@t3tools/client-runtime/state/runtime";
import type {
  AgentAccess,
  ExtensionReply,
  ExtensionRequest,
  BuiltinConnector,
  EnvironmentId,
  ProjectId,
  WorkflowRun,
  AgentMailbox,
  AgentMailboxInput,
} from "@t3tools/contracts";
import { AsyncResult } from "effect/reactivity";
import { useContext, useState, type ReactNode } from "react";
import { msg, useMessages } from "gt-react-native";

import { View, TextInput, ScrollView } from "react-native";
import { tryOpenExternalUrl } from "../../lib/openExternalUrl";
import { pickGoogleClient } from "./googleClientFile";
import { uuidv4 as randomUUID } from "../../lib/uuid";
import { serverEnvironment } from "../../state/server";
import { useProjects } from "../../state/entities";
import { Button } from "../../components/ui/Button";
import { AppText as Text } from "../../components/ui/AppText";
import { mobilePreferencesAtom, saveMobilePreferences } from "../../state/preferences";
import { useAtomCommand } from "../../state/use-atom-command";
import { SettingsDragHandle } from "../settings/components/SettingsDragHandle";
import { Menu } from "../../components/ui/Menu";
import { SymbolView } from "../../components/ui/AppSymbol";
import { IconButton } from "../../components/ui/IconButton";
import { SelectableMarkdownText } from "../../native/SelectableMarkdownText";
import { useMarkdownPreviewStyles } from "../files/FileMarkdownPreview";
import { AgentAvatar, pickAvatar } from "./AgentAvatar";

function Row({ children }: { children: ReactNode }) {
  return (
    <ScrollView
      horizontal
      showsHorizontalScrollIndicator={false}
      keyboardShouldPersistTaps="handled"
      contentContainerStyle={{ gap: 8, alignItems: "center" }}
    >
      {children}
    </ScrollView>
  );
}
function Stack({ children }: { children: ReactNode }) {
  return <View className="gap-2 p-2">{children}</View>;
}
function Label({ children }: { children: string }) {
  return <Text className="text-sm text-foreground">{children}</Text>;
}
function Field({ text, change, placeholder, focus, multiline = true }: FieldProps) {
  return (
    <TextInput
      value={text}
      placeholder={placeholder}
      accessibilityLabel={placeholder}
      onChangeText={change}
      autoFocus={focus}
      multiline={multiline}
      className="min-h-12 rounded-xl bg-subtle px-3 py-2 text-base text-foreground"
    />
  );
}

type FieldProps = {
  text: string;
  change: (s: string) => void;
  placeholder: string;
  focus?: boolean;
  multiline?: boolean;
};
type Action = { id: string; title: string; run: () => void; destructive?: boolean };
function Actions({ items }: { items: Action[] }) {
  const m = useMessages();
  const select = (id: string) => items.find((item) => item.id === id)?.run();
  return (
    <Menu
      accessibilityLabel={m(msg("More actions"))}
      accessibilityRole="button"
      actions={items.map(({ id, title, destructive }) => ({
        id,
        title,
        attributes: { destructive: !!destructive },
      }))}
      onPressAction={({ nativeEvent }) => select(nativeEvent.event)}
    >
      <View className="size-12 items-center justify-center">
        <SymbolView name="ellipsis" size={21} tintColorClassName="accent-foreground" />
      </View>
    </Menu>
  );
}

type Env = { environmentId: EnvironmentId; label?: string | null };
export function AgentPanel({ environments }: { environments: readonly Env[] }) {
  const m = useMessages();
  const [env, setEnv] = useState<EnvironmentId>();
  const current = environments.find((e) => e.environmentId === env) ?? environments[0];
  const projects = useProjects().filter(
    (p) => p.environmentId === current?.environmentId && !p.isScratch && !p.archivedAt,
  );
  const [last, keep] = useState<{ environmentId: EnvironmentId; tab: string }>();
  return (
    <Stack>
      {environments.length > 1 ? (
        <Row>
          {environments.map((e) => (
            <Button
              key={e.environmentId}
              tone={current === e ? "primary" : "secondary"}
              label={e.label ?? e.environmentId}
              onPress={() => setEnv(e.environmentId)}
            />
          ))}
        </Row>
      ) : null}
      {current ? (
        <Tabs
          key={current.environmentId}
          environmentId={current.environmentId}
          initial={last?.environmentId === current.environmentId ? last.tab : ""}
          keep={(tab) => keep({ environmentId: current.environmentId, tab })}
          projectId={projects[0]?.id ?? null}
          projects={projects}
        />
      ) : (
        <>
          <Label>{m(msg("Environment"))}</Label>
        </>
      )}
    </Stack>
  );
}
type Target = { environmentId: EnvironmentId; projectId: ProjectId | null };
function Tabs({
  environmentId,
  projectId,
  projects,
  initial,
  keep,
}: Target & {
  initial: string;
  keep: (v: string) => void;
  projects: EditProps["projects"];
}) {
  const m = useMessages();
  const registry = useContext(RegistryContext);
  const config = useAtomValue(serverEnvironment.configValueAtom(environmentId));
  const files = useAtomValue(serverEnvironment.workflowDefinition({ environmentId, input: {} }));
  const live = useAtomValue(serverEnvironment.workflowsLive({ environmentId, input: {} }));
  const canEdit = useAtomValue(
    serverEnvironment.saveWorkflowDefinition.permissionAtom(environmentId),
  );
  const mayUseTools = useAtomValue(serverEnvironment.extensions.permissionAtom(environmentId));
  const canSend = useAtomValue(serverEnvironment.startWorkflow.permissionAtom(environmentId));
  const canStop = useAtomValue(serverEnvironment.cancelWorkflowRun.permissionAtom(environmentId));
  const canDelete = useAtomValue(
    serverEnvironment.deleteWorkflowDefinition.permissionAtom(environmentId),
  );
  const key = JSON.stringify([environmentId]);
  const preferences = useAtomValue(mobilePreferencesAtom);
  const savePreferences = useAtomCommand(saveMobilePreferences);
  const orders = AsyncResult.getOrElse(preferences, () => null)?.agentTabOrders;
  const persist = (order: string[]) =>
    void savePreferences({
      transform: (prefs) => ({ agentTabOrders: { ...prefs.agentTabOrders, [key]: order } }),
    });

  const [draft, set] = useState(() => initialAgentDraft(initial));
  const [id, newId] = useState(randomUUID);
  const options = draft.options ?? {};
  const [removal, setRemoval] = useState<{ id: string; version: number }>();
  const [mode, setMode] = useState<"chat" | "settings" | "sort" | "advanced" | "leader">("chat");
  const [working, selectProject] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const update = (p: Partial<AgentDraftState>) => set((old) => ({ ...old, ...p }));
  const show = (tab: string) => {
    keep(tab === "new" || tab === "room" ? "" : tab);
    set(initialAgentDraft(tab));
    if (mode !== "sort") setMode("chat");
    newId(randomUUID());
    setError("");
  };
  const source = AsyncResult.getOrElse(files, () => null);
  const feed = AsyncResult.getOrElse(live, () => null);
  if (!source || !feed)
    return (
      <>
        <Label>
          {files._tag === "Failure" || live._tag === "Failure"
            ? m(msg("Could not load agents."))
            : m(msg("Loading…"))}
        </Label>
      </>
    );
  const projectIds = projects.map((p) => p.id);
  const selection = draft.access ?? projectAccess("");
  const available =
    mode === "settings"
      ? projects.filter((p) => selection.allProjects || selection.projectIds.includes(p.id))
      : [];
  const work = available.find((p) => p.id === working) ?? available[0];
  const panel = agentPanelState(
    config,
    work?.id ?? projectId,
    source.files,
    feed.runs,
    draft,
    id,
    projectIds,
  );
  const { tabs, people, active, room, turns, current, catalog, save } = panel;
  const plan = active ? agentReplyPlan(active, tabs, draft.text) : undefined;
  const duplicate = !active && agentNameTaken(tabs, draft.name);
  const sharedProject =
    room &&
    commonAgentProject(
      people.filter((p) => draft.ids.includes(p.id)),
      projectId ?? "",
    );
  const sorted = orderAgentTabs(
    tabs,
    orders?.[key] ?? orders?.[JSON.stringify([environmentId, projectId])] ?? [],
  );
  if (draft.tabId === "" && sorted[0]) set({ ...draft, tabId: sorted[0].id });
  const hint = active && plan ? agentReplyHint(m, active, plan) : null;
  const blocked = !!plan?.error;
  const toggleFresh = () => update({ options: { fresh: !options.fresh } });
  const l = agentAccessLabels(m);
  const model = draft.model ?? catalog.selected;
  const modelLabel = model
    ? agentModelLabel({ modelSelection: model }, config?.providers ?? [], l.external)
    : m(msg("Choose model"));
  const models = (
    <ModelPicker catalog={catalog} label={modelLabel} picking={draft.picking} update={update} />
  );
  const act = async (action: Parameters<typeof runAgentPanelAction>[3]) => {
    if (busy || (action === "send" && (blocked || !canSend || !active?.allowed || current))) return;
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
    else if (typeof action === "object") setMode("chat");
    if (result.show !== undefined) show(result.show);
    if (result.sent) {
      update({ text: "", options: {} });
      newId(randomUUID());
    }
  };
  const removing =
    active && removal?.version === active.version
      ? active.members.find((m) => m.id === removal.id)
      : undefined;
  const canManageGroup =
    active?.room &&
    active.members.length > 0 &&
    canEdit &&
    (canSend || (active.allowed && !current));
  const actions: Action[] = [];
  const editing = mode === "settings" && active && !active.room && canEdit;
  if (canEdit) {
    actions.push({ id: "new", title: m(msg("New agent")), run: () => show("new") });
    if (people.length >= 2)
      actions.push({ id: "room", title: m(msg("Group chat")), run: () => show("room") });
  }
  if (active) {
    if (canManageGroup)
      actions.push({
        id: "leader",
        title: l.members,
        run: () => {
          setRemoval(undefined);
          setMode("leader");
        },
      });
    if (canEdit && !active.room)
      actions.push({
        id: "settings",
        title: l.settings,
        run: () => {
          selectProject(active.projectId);
          update({
            model: active.members[0]?.modelSelection ?? null,
            access: active.access,
            picking: false,
          });
          setMode("settings");
        },
      });
    if (sorted.length > 1)
      actions.push({ id: "sort", title: m(msg("Reorder tabs")), run: () => setMode("sort") });
    if (active.allowed && canSend && !current)
      actions.push({
        id: "fresh",
        title: options.fresh ? l.resume : l.fresh,
        run: toggleFresh,
      });
    if (canDelete && !current)
      actions.push({
        id: "delete",
        title: m(msg("Delete")),
        destructive: true,
        run: () => update({ confirm: true }),
      });
  }
  const sorting = mode === "sort" && !!active && sorted.length > 1;
  const confirming = !!active && canDelete && !current && draft.confirm;
  const leading = mode === "leader" && canManageGroup;
  const normal = !editing && !confirming && !sorting && !leading;
  return (
    <>
      {normal ? (
        <View className="flex-row items-center justify-between">
          <View className="flex-1" />
          {!busy && actions.length ? <Actions items={actions} /> : null}
        </View>
      ) : null}
      {normal || sorting ? (
        <AgentTabBar
          sorted={sorted}
          active={active}
          persist={persist}
          busy={busy}
          select={show}
          sorting={sorting}
          done={() => setMode("chat")}
        />
      ) : null}
      {active && editing ? (
        <AccessPanel
          key={JSON.stringify([active.id, active.version, active.projectId])}
          tab={active}
          environmentId={environmentId}
          projects={projects}
          modelPicker={models}
          model={model}
          tabs={tabs}
          access={selection}
          set={(access) => update({ access })}
          available={available}
          work={work}
          selectProject={selectProject}
          close={() => setMode("chat")}
        />
      ) : null}
      {leading && active ? (
        <Stack>
          <Label>{l.members}</Label>
          {removing ? (
            <Stack>
              <Label>{removing.name}</Label>
              <Label>{l.kickHint}</Label>
              <Row>
                <Button
                  label={m(msg("Cancel"))}
                  disabled={busy}
                  onPress={() => setRemoval(undefined)}
                />
                <Button
                  label={l.kick}
                  disabled={busy || !canSend}
                  onPress={() => {
                    persist(sorted.map((t) => t.id));
                    void act({ remove: removing.id });
                  }}
                />
              </Row>
            </Stack>
          ) : (
            <Stack>
              <Label>{l.leaderHint}</Label>
              {active.members.map((member, i) => (
                <Row key={member.id}>
                  <Button
                    label={i === 0 ? member.name + " · " + l.leader : member.name}
                    disabled={busy || i === 0 || !!current || !active.allowed}
                    tone={i === 0 ? "primary" : "secondary"}
                    onPress={() => {
                      persist(sorted.map((t) => t.id));
                      void act({ leader: member.id });
                    }}
                  />
                  {canSend ? (
                    <Button
                      tone="text"
                      label={l.kick}
                      disabled={busy}
                      onPress={() => setRemoval({ id: member.id, version: active.version })}
                    />
                  ) : null}
                </Row>
              ))}
              <Button label={m(msg("Cancel"))} disabled={busy} onPress={() => setMode("chat")} />
            </Stack>
          )}
        </Stack>
      ) : null}
      {confirming ? (
        <Stack>
          <Label>{active.title}</Label>
          <Label>
            {active.room
              ? m(
                  msg(
                    "Delete this group, its messages and its execution threads? This cannot be undone.",
                  ),
                )
              : l.removeAgent}
          </Label>
          <Row>
            <Button
              label={m(msg("Cancel"))}
              disabled={busy}
              onPress={() => update({ confirm: false })}
            />
            <Button
              disabled={busy}
              tone="danger"
              label={m(msg("Delete"))}
              onPress={() => void act("delete")}
            />
          </Row>
        </Stack>
      ) : null}
      {normal && active ? (
        <>
          <AgentHeader
            tab={active}
            model={
              active.room
                ? groupMemberLabel(active, l.leader)
                : agentTitle(active, config?.providers ?? [], l.external)
            }
          />
          {!active.room && isMailbox(active.members[0]?.modelSelection) ? (
            <MobileInbox
              key={JSON.stringify([environmentId, active.id, active.version])}
              tab={active}
              environmentId={environmentId}
            />
          ) : null}
          {options.fresh && !current ? (
            <Button label={l.resume} tone="text" onPress={toggleFresh} />
          ) : (
            turns
              .slice(0, 6)
              .reverse()
              .map((run) => <Reply key={run.runId} environmentId={environmentId} run={run} />)
          )}
          {!active.allowed ? (
            <Label>
              {active.members.length
                ? m(msg("Check project access in agent settings."))
                : l.emptyGroup}
            </Label>
          ) : null}
          {current && mayUseTools
            ? agentToolPrompts(feed?.questions ?? [], current.runId).map((p) => (
                <Stack key={p.name}>
                  <Label>{[p.agent, p.title].filter(Boolean).join(" · ")}</Label>
                  {p.signIn ? (
                    <>
                      <Label>{l.signInHint}</Label>
                      <AgentLogin environmentId={environmentId} server={p.server} />
                    </>
                  ) : (
                    <>
                      <Label>{p.body ?? ""}</Label>
                      <Row>
                        {(["Allow once", "Decline"] as const).map((choice) => (
                          <Button
                            key={choice}
                            label={choice === "Allow once" ? l.allow : l.decline}
                            disabled={busy}
                            onPress={() => {
                              setBusy(true);
                              setError("");
                              void runAtomCommand(
                                registry,
                                serverEnvironment.answerWorkflowQuestion,
                                { environmentId, input: { runId: p.runId, name: p.name, choice } },
                              ).then((result) => {
                                if (result._tag !== "Success")
                                  setError(atomCommandFailureMessage(result, m));
                                setBusy(false);
                              });
                            }}
                          />
                        ))}
                      </Row>
                    </>
                  )}
                </Stack>
              ))
            : null}
          {current ? (
            canStop ? (
              <Row>
                {current.status === "paused" ? (
                  <Button
                    disabled={busy}
                    label={m(msg("Resume"))}
                    onPress={() => void act("resume")}
                  />
                ) : null}
                <Button
                  label={m(msg("Stop"))}
                  tone="danger"
                  disabled={busy}
                  onPress={() => void act("stop")}
                />
              </Row>
            ) : null
          ) : canSend && active.allowed ? (
            <>
              {plan?.error ? (
                <Label>{m(msg("That agent is unavailable or lacks project access."))}</Label>
              ) : hint ? (
                <Label>{hint}</Label>
              ) : null}
              <ChatComposer
                key={id}
                focus={false}
                text={draft.text}
                change={(text) => update({ text })}
                placeholder={m(msg("Message"))}
                disabled={busy || blocked || !draft.text.trim()}
                send={() => void act("send")}
              />
            </>
          ) : null}
        </>
      ) : null}
      {normal && !active ? (
        canEdit ? (
          <Stack key={id}>
            <Label>{room ? m(msg("Group chat")) : m(msg("New agent"))}</Label>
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
                  {m(msg("Choose 2–6 agents. Only messages in this group are shared."))}
                </Label>
                {people.map((p) => (
                  <Button
                    key={p.id}
                    label={p.title}
                    disabled={!draft.ids.includes(p.id) && draft.ids.length >= 6}
                    tone={draft.ids.includes(p.id) ? "primary" : "secondary"}
                    onPress={() => update({ ids: groupPick(draft.ids, p.id) })}
                  />
                ))}
                {draft.ids.length >= 2 ? (
                  <Stack>
                    <Label>{l.leader}</Label>
                    <Label>{l.leaderHint}</Label>
                    <Row>
                      {leaderChoices(people, draft.ids).map(([id, name]) => (
                        <Button
                          key={id}
                          label={name}
                          tone={draft.ids[0] === id ? "primary" : "secondary"}
                          onPress={() => update({ ids: leaderFirst(draft.ids, id) })}
                        />
                      ))}
                    </Row>
                  </Stack>
                ) : null}
                {draft.ids.length >= 2 && sharedProject === undefined ? (
                  <Label>{m(msg("Choose agents with access to a shared project."))}</Label>
                ) : null}
              </>
            ) : (
              <>
                <Row>
                  <Button
                    tone={isMailbox(model) ? "secondary" : "primary"}
                    label={m(msg("Model"))}
                    onPress={() => update({ model: null, picking: false })}
                  />
                  <Button
                    tone={isMailbox(model) ? "primary" : "secondary"}
                    label={l.external}
                    onPress={() => update({ model: mailboxModel, picking: false })}
                  />
                </Row>
                {isMailbox(model) ? (
                  <Label>{l.inboxHelp}</Label>
                ) : mode !== "advanced" ? (
                  <Label>{catalog.selected ? modelLabel : m(msg("No models available"))}</Label>
                ) : null}
                <Button
                  tone="text"
                  label={
                    mode === "advanced"
                      ? m(msg("Show less"))
                      : m(msg("Model, profile and instructions (optional)"))
                  }
                  onPress={() => setMode(mode === "advanced" ? "chat" : "advanced")}
                />
                {mode === "advanced" ? (
                  <>
                    {!isMailbox(model) ? models : null}
                    <Profile access={selection} change={(access) => update({ access })} />
                    <Field
                      text={draft.role}
                      change={(role) => update({ role })}
                      placeholder={m(msg("Role and instructions"))}
                    />
                  </>
                ) : null}
              </>
            )}
            <Row>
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
              {tabs.length ? (
                <Button label={m(msg("Cancel"))} disabled={busy} onPress={() => show("")} />
              ) : null}
            </Row>
          </Stack>
        ) : (
          <Label>{m(msg("Read only"))}</Label>
        )
      ) : null}
      {error ? <Label>{error}</Label> : null}
    </>
  );
}

function ChatComposer({
  text,
  change,
  placeholder,
  focus,
  send,
  disabled,
}: FieldProps & { send: () => void; disabled: boolean }) {
  const m = useMessages();
  return (
    <View className="flex-row items-end gap-2 rounded-[26px] border border-composer-border bg-glass-surface p-1">
      <TextInput
        value={text}
        onChangeText={change}
        autoFocus={focus}
        multiline
        placeholder={placeholder}
        accessibilityLabel={placeholder}
        className="min-h-12 max-h-36 flex-1 pl-3 py-3 text-base text-foreground"
      />
      <IconButton
        variant="primary"
        accessibilityLabel={m(msg("Send"))}
        icon="arrow.up"
        disabled={disabled}
        onPress={send}
      />
    </View>
  );
}

function Reply({ environmentId, run }: { environmentId: EnvironmentId; run: WorkflowRun }) {
  const m = useMessages();
  const styles = useMarkdownPreviewStyles();
  const result = useAtomValue(
    serverEnvironment.workflowRun({ environmentId, input: { runId: run.runId } }),
  );
  const detail = AsyncResult.getOrElse(result, () => null);
  return (
    <Stack>
      {detail?.agentMessage ? (
        <View className="max-w-[88%] self-end rounded-2xl bg-user-bubble px-3.5 py-2.5">
          <Text selectable className="text-sm text-user-bubble-foreground">
            {detail.agentMessage}
          </Text>
        </View>
      ) : null}
      {detail?.steps.map((step) => {
        const message = typeof step.result === "string" ? step.result : step.said || step.detail;
        return (
          <View key={step.name} className="gap-1">
            <Text className="font-t3-semibold text-sm text-foreground-muted">
              {step.name.replace(/ · 2$/u, "")}
            </Text>
            {message ? (
              <SelectableMarkdownText markdown={message} textStyle={styles.nativeTextStyle} />
            ) : (
              <Label>
                {step.external && step.status === "running"
                  ? agentAccessLabels(m).waiting
                  : (step.detail ?? "…")}
              </Label>
            )}
          </View>
        );
      })}
      {run.agentTransfer ? <Label>{agentTransferNotice(m, run.agentTransfer)}</Label> : null}
      {run.detail && run.status === "completed" ? <Label>{run.detail}</Label> : null}
      {run.status === "paused" || run.status === "cancelled" ? (
        <Label>
          {(run.status === "paused" ? m(msg("Paused")) : m(msg("Cancelled"))) +
            (run.detail ? " · " + run.detail : "")}
        </Label>
      ) : null}
    </Stack>
  );
}
type Project = { id: ProjectId; title: string };
type EditProps = {
  access: AgentAccess;
  set: (access: AgentAccess) => void;
  available: readonly Project[];
  work: Project | undefined;
  selectProject: (id: string) => void;
  environmentId: EnvironmentId;
  tab: AgentTab;
  modelPicker: ReactNode;
  model: AgentDraftState["model"];
  close: () => void;
  tabs: readonly AgentTab[];
  projects: readonly Project[];
};
function AccessPanel({
  access,
  set,
  available,
  work,
  selectProject,
  environmentId,
  tab,
  projects,
  modelPicker,
  model,
  close,
  tabs,
}: EditProps) {
  const m = useMessages(),
    l = agentAccessLabels(m);
  const registry = useContext(RegistryContext);
  const projectId = work?.id ?? tab.projectId;
  const selectedTab = { ...tab, projectId };
  const [title, rename] = useState(tab.title);
  const [role, assign] = useState(tab.members[0]?.prompt ?? "");
  const duplicate = agentNameTaken(tabs, title, tab.id);
  const [view, open] = useState<"tools" | null>(null);
  const [library, loaded] = useState<ExtensionReply>();
  const [err, fail] = useState(""),
    [busy, pending] = useState(false);
  const allowed = useAtomValue(serverEnvironment.extensions.permissionAtom(environmentId));
  const load = async (input: ExtensionRequest = { action: "listChatTools" }) => {
    if (busy || !allowed) return;
    pending(true);
    fail("");
    const result = await runAtomCommand(registry, serverEnvironment.extensions, {
      environmentId,
      input,
    });
    pending(false);
    if (result._tag === "Success") {
      loaded(result.value);
      open("tools");
      return true;
    } else fail(atomCommandFailureMessage(result, m));
  };
  const submit = async (input: ReturnType<typeof saveAgentAccess>) => {
    pending(true);
    const result = await runAtomCommand(registry, serverEnvironment.saveWorkflowDefinition, {
      environmentId,
      input,
    });
    pending(false);
    if (result._tag !== "Success") fail(atomCommandFailureMessage(result, m));
    else if (!result.value.changed) fail(result.value.problems.map((p) => p.message).join("\n"));
    else {
      close();
      open(null);
      fail("");
    }
  };
  const rows = agentConnectorChoices(access, library);
  return (
    <Stack>
      <Label>{l.settings}</Label>
      <Field text={title} placeholder={m(msg("Name"))} change={rename} multiline={false} />
      {duplicate ? <Label>{m(msg("Name already in use"))}</Label> : null}
      <Profile access={access} change={set} />
      <Field text={role} placeholder={m(msg("Role and instructions"))} change={assign} />
      {isMailbox(tab.members[0]?.modelSelection) ? (
        <Label>{l.inboxHelp}</Label>
      ) : (
        <>
          {modelPicker}
          <Label>{l.projects}</Label>
          <Row>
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
          </Row>
          {access.allProjects ? (
            <Label>{l.scope}</Label>
          ) : (
            <Row>
              {projects.map((p) => (
                <Button
                  key={p.id}
                  label={p.title}
                  tone={access.projectIds.includes(p.id) ? "primary" : "secondary"}
                  onPress={() =>
                    set({ ...access, projectIds: toggleAgentKey(access.projectIds, p.id) })
                  }
                />
              ))}
            </Row>
          )}
          {available.length > 1 ? (
            <>
              <Label>{m(msg("Working project"))}</Label>
              <Row>
                {available.map((p) => (
                  <Button
                    key={p.id}
                    label={p.title}
                    tone={p.id === projectId ? "primary" : "secondary"}
                    onPress={() => selectProject(p.id)}
                  />
                ))}
              </Row>
            </>
          ) : null}
          <Button label={l.tools} disabled={busy || !allowed} onPress={() => void load()} />
          {view === "tools" && library && allowed ? (
            <>
              <Label>{l.automaticHint}</Label>
              {access.disabledConnectors?.length ? (
                <Button
                  label={l.resetTools}
                  onPress={() => set({ ...access, disabledConnectors: [] })}
                />
              ) : null}
              {rows.map((c) => (
                <Button
                  key={c.id}
                  tone={c.included ? "primary" : "secondary"}
                  label={(c.included ? "✓ " : "") + c.title}
                  onPress={() => set(c.toggle())}
                />
              ))}
              {!rows.length ? <Label>{l.toolEmpty}</Label> : null}
              <Label>{l.manageTools}</Label>
              {(library.connectors ?? []).map((c) => (
                <MobileConnector
                  key={environmentId + c.digest + String(c.enabled)}
                  service={c}
                  busy={busy}
                  environmentId={environmentId}
                  load={load}
                />
              ))}
            </>
          ) : null}
        </>
      )}
      {err ? <Label>{err}</Label> : null}
      <Button
        label={m(msg("Save"))}
        disabled={
          busy ||
          !model ||
          duplicate ||
          !title.trim() ||
          Array.from(access.description ?? "").length > 500
        }
        onPress={() =>
          model &&
          void submit(
            saveAgentAccess(
              selectedTab,
              {
                ...access,
                projectIds: access.projectIds.filter((id) => projects.some((p) => p.id === id)),
              },
              { title, role, model },
            ),
          )
        }
      />
      <Button label={m(msg("Cancel"))} disabled={busy} onPress={close} />
    </Stack>
  );
}

function AgentHeader({ tab, model }: { tab: AgentTab; model: string }) {
  const photo = tab.access.avatar?.startsWith("data:image/jpeg;base64,") ? (
    <AgentAvatar uri={tab.access.avatar} size={46} />
  ) : null;
  return (
    <View className="flex-row items-center gap-3">
      {photo}
      <View className="flex-1 gap-1">
        <Text numberOfLines={2} className="font-t3-semibold text-xl text-foreground">
          {tab.title}
        </Text>
        <Text numberOfLines={1} className="text-sm text-foreground-muted">
          {model}
        </Text>
        {tab.access.description ? (
          <Text numberOfLines={2} className="text-sm text-foreground">
            {tab.access.description}
          </Text>
        ) : null}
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
  sorting,
  done,
}: {
  sorting: boolean;
  done: () => void;
  persist: (order: string[]) => void;
  sorted: readonly AgentTab[];
  active: AgentTab | undefined;
  busy: boolean;
  select: (tab: string) => void;
}) {
  const m = useMessages();
  const [search, setSearch] = useState("");
  const index = sorted.findIndex((tab) => tab === active);
  const move = (offset: number) => {
    const target = sorted[index + offset];
    if (active && target) persist(moveAgentTab(sorted, active.id, target.id));
  };
  const filtered = sorted.filter((tab) => matchesAgentTab(tab, search));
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
      {!sorting && (sorted.length >= 5 || search) ? (
        <Field
          text={search}
          change={setSearch}
          placeholder={m(msg("Search agents and groups"))}
          multiline={false}
        />
      ) : null}
      {sorting ? (
        <Row>
          <Button label={m(msg("Done"))} onPress={done} tone="text" />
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
        </Row>
      ) : null}
      {sorting && !busy ? (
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
            className="flex-row items-center"
            style={{ height: TAB_ROW_HEIGHT, opacity }}
          >
            <View className="flex-1">{button(item)}</View>
            <SettingsDragHandle
              title={tab.title}
              canMoveUp={index > 0}
              canMoveDown={index < sorted.length - 1}
              onStep={(direction) => move(index, direction === "up" ? -1 : 1, true)}
              onStart={() => move(index, 0, false)}
              onMove={(dy) => move(index, Math.round(dy / TAB_ROW_HEIGHT), false)}
              onEnd={(dy, cancelled) =>
                move(index, cancelled ? 0 : Math.round(dy / TAB_ROW_HEIGHT), true)
              }
            />
          </View>
        );
      })}
    </View>
  );
}

function AgentLogin({
  environmentId,
  server,
  refresh,
}: {
  environmentId: EnvironmentId;
  server: string;
  refresh?: () => void;
}) {
  const l = agentAccessLabels(useMessages());
  const [shown, set] = useState(false);
  return (
    <>
      <Button label={l.signIn} onPress={() => set(true)} />
      {shown ? (
        <McpSignInSheet
          environmentId={environmentId}
          target={{ gateway: true, server }}
          onClose={() => {
            set(false);
            refresh?.();
          }}
        />
      ) : null}
    </>
  );
}
function MobileConnector({
  environmentId,
  service,
  busy,
  load,
}: {
  environmentId: EnvironmentId;
  service: BuiltinConnector;
  busy: boolean;
  load: (input?: ExtensionRequest) => Promise<boolean | undefined>;
}) {
  const m = useMessages();
  const l = connectorLabels(m);
  const [review, show] = useState(false);
  const [client, setClient] = useState(emptyGoogleClient);
  const [manual, setManual] = useState(false);
  const [error, fail] = useState("");
  const [pending, wait] = useState(false);
  const registry = useContext(RegistryContext);
  const google = !service.enabled && service.auth === "google";
  const resetClient = (manualEntry: boolean) => {
    setClient(emptyGoogleClient);
    setManual(manualEntry);
    fail("");
  };
  const close = () => {
    show(false);
    resetClient(false);
  };
  const importFile = async () => {
    wait(true);
    const credentials = await pickGoogleClient().catch(() => null);
    if (credentials !== undefined) {
      setClient(credentials ?? emptyGoogleClient);
      fail(credentials ? "" : l.invalidJson);
    }
    wait(false);
  };
  const openSetup = async () => {
    const opened = await tryOpenExternalUrl(googlePersonalSetupUrl, "provider-auth").catch(
      () => false,
    );
    fail(opened ? "" : l.openError);
  };
  const change = async () => {
    wait(true);
    if (service.enabled && !service.needsSignIn && service.auth !== "none") {
      const r = await runAtomCommand(registry, serverEnvironment.mcpGatewaySignOut, {
        environmentId,
        input: { server: service.server },
      });
      if (r._tag !== "Success") {
        fail(atomCommandFailureMessage(r, m));
        return;
      }
    }
    if (await load(connectorRequest(service, client.clientId, client.clientSecret))) close();
  };
  const action = service.enabled ? l.disconnect : l.connect;
  return (
    <Stack>
      <Label>
        {service.title +
          " · " +
          (service.enabled ? (service.needsSignIn ? l.required : l.ready) : l.off)}
      </Label>
      <Label>{l.explain(service)}</Label>
      {review ? (
        <>
          <Label>{service.enabled ? l.remove : l.review}</Label>
          <Label>{service.endpoint}</Label>
          {google ? (
            <>
              <Label>{l.google}</Label>
              {manual ? (
                <>
                  <Field
                    text={client.clientId}
                    change={(clientId) => setClient({ ...client, clientId })}
                    placeholder={l.id}
                    multiline={false}
                  />
                  <TextInput
                    placeholder={l.secret}
                    accessibilityLabel={l.secret}
                    secureTextEntry
                    autoCapitalize="none"
                    autoCorrect={false}
                    value={client.clientSecret}
                    onChangeText={(clientSecret) => setClient({ ...client, clientSecret })}
                    className="min-h-12 rounded-xl bg-subtle px-3 py-2 text-base text-foreground"
                  />
                </>
              ) : (
                <>
                  <Button label={l.setup} disabled={pending} onPress={() => void openSetup()} />
                  <Label>{l.setupHint}</Label>
                  <Button
                    label={client.clientId ? l.replaceJson : l.importJson}
                    disabled={pending}
                    onPress={() => void importFile()}
                  />
                  {client.clientId ? <Label>{l.imported}</Label> : null}
                </>
              )}
              <Button
                label={manual ? l.useFile : l.manual}
                disabled={pending}
                onPress={() => resetClient(!manual)}
              />
            </>
          ) : null}
          {error ? <Label>{error}</Label> : null}
          <Row>
            <Button disabled={pending || busy} label={m(msg("Cancel"))} onPress={close} />
            <Button
              disabled={pending || busy || (google && !client.clientId.trim())}
              label={action}
              onPress={() => void change().finally(() => wait(false))}
            />
          </Row>
        </>
      ) : (
        <Row>
          {service.needsSignIn ? (
            <AgentLogin
              environmentId={environmentId}
              server={service.server}
              refresh={() => void load()}
            />
          ) : null}
          <Button label={action} disabled={busy} onPress={() => show(true)} />
        </Row>
      )}
    </Stack>
  );
}

function MobileInbox({ tab, environmentId }: { tab: AgentTab; environmentId: EnvironmentId }) {
  const m = useMessages(),
    l = agentAccessLabels(m);
  const [result, setResult] = useState<AgentMailbox>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const registry = useContext(RegistryContext);
  const allowed = useAtomValue(serverEnvironment.agentMailbox.permissionAtom(environmentId));
  const folder = result?.folder;
  const [checked, setChecked] = useState(false);
  if (!allowed) return null;
  const submit = async (action: AgentMailboxInput["action"]) => {
    if (busy) return;
    setBusy(true);
    setChecked(false);
    setError("");
    setConfirm(false);
    const response = await runAtomCommand(registry, serverEnvironment.agentMailbox, {
      environmentId,
      input: {
        action,
        name: tab.id,
        version: tab.version,
        ...(folder ? { generation: folder.generation } : {}),
      },
    });
    setBusy(false);
    if (response._tag === "Success") {
      setResult(response.value);
      setChecked(action === "verify");
    } else setError(atomCommandFailureMessage(response, m));
  };
  return (
    <Stack>
      {result ? (
        <>
          {folder ? (
            folder.path ? (
              <>
                <Label>{folder.verified ? l.folderResume : l.folderGuide}</Label>
                <Label>{folder.path}</Label>
                <Row>
                  <Button
                    tone="secondary"
                    label={m(msg("Copy path"))}
                    onPress={() => void copyText(folder.path ?? "")}
                  />
                  <Button
                    tone="secondary"
                    label={l.folderCopy}
                    onPress={() => void copyText(folderInstructions(folder))}
                  />
                  {!folder.verified ? (
                    <Button
                      disabled={busy}
                      label={l.folderVerify}
                      onPress={() => void submit("verify")}
                    />
                  ) : null}
                </Row>
                {folder.verified ? (
                  <Label>{l.folderVerified}</Label>
                ) : checked ? (
                  <Label>{l.folderWaiting}</Label>
                ) : null}
              </>
            ) : (
              <Label>{l.folderMissing}</Label>
            )
          ) : !result.enabled && result.folderAvailable ? (
            <>
              <Label>{l.folderHelp}</Label>
              <Button
                disabled={busy}
                label={l.folderCreate}
                onPress={() => void submit("folder")}
              />
            </>
          ) : (
            <>
              <Label>{l.inboxHelp}</Label>
              <Label>{result.webUrl}</Label>
              <Row>
                <Button
                  tone="secondary"
                  label={l.browser}
                  onPress={() => void copyText(result.webUrl)}
                />
                <Button
                  tone="secondary"
                  label="MCP"
                  onPress={() => void copyText(result.endpoint + "/mcp")}
                />
                <Button
                  tone="secondary"
                  label="REST"
                  onPress={() => void copyText(result.endpoint + "/messages")}
                />
              </Row>
              {result.token ? (
                <>
                  <Label>{l.keyOnce}</Label>
                  <Button
                    tone="primary"
                    label={m(msg("Copy"))}
                    onPress={() => void copyText(result.token ?? "")}
                  />
                </>
              ) : null}
            </>
          )}
          {confirm ? <Label>{l.revokeConfirm}</Label> : null}
          <Row>
            <Button
              disabled={busy}
              label={folder ? l.folderDisconnect : result.enabled ? l.revoke : l.issue}
              onPress={() =>
                result.enabled && !confirm
                  ? setConfirm(true)
                  : void submit(result.enabled ? "revoke" : "issue")
              }
            />
            <Button
              disabled={busy}
              label={m(msg("Close"))}
              tone="text"
              onPress={() => {
                setResult(undefined);
                setConfirm(false);
                setError("");
              }}
            />
          </Row>
        </>
      ) : (
        <Button
          disabled={busy}
          label={l.inbox}
          tone="secondary"
          onPress={() => void submit("status")}
        />
      )}
      {error ? <Label>{error}</Label> : null}
    </Stack>
  );
}
