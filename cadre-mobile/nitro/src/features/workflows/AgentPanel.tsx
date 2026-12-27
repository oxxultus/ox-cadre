import { openMcpSignInSheet } from "../thread/McpSignInSheet.tsx";
import { promptSecret } from "../../ui/uikit.ts";
import { useAtom, useAtomValue } from "@effect/atom-react";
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
  agentTransferNotice,
  projectAccess,
  saveAgentAccess,
  saveMiniApp,
  agentConnectorChoices,
  agentToolPrompts,
  connectorLabels,
  connectorRequest,
  emptyGoogleClient,
  googlePersonalSetupUrl,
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
import { randomUUID, t3Platform } from "../../platform/native.ts";
import { pickGoogleClient } from "./googleClientFile.ts";
import { preferencesAtom, savePreferences } from "../../state/preferences.ts";
import { MenuOverlay } from "../../ui/MenuButton.tsx";
import { Pressable } from "../../ui/Pressable.tsx";
import { Markdown } from "../markdown/Markdown.tsx";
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
type Action = { id: string; title: string; run: () => void; destructive?: boolean };
function Actions({ items }: { items: Action[] }) {
  const m = useMessages();
  const select = (id: string) => items.find((item) => item.id === id)?.run();
  const theme = useTheme();
  return (
    <View layout={{ width: 48, height: 48, alignItems: "center", justifyContent: "center" }}>
      <Icon name="ellipsis" size={21} color={theme.foreground} />
      <MenuOverlay
        accessibilityTitle={m(msg("More actions"))}
        items={items.map(({ id, title, destructive }) => ({
          id,
          title,
          group: "",
          on: false,
          destructive: !!destructive,
        }))}
        onSelect={select}
      />
    </View>
  );
}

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
  const current = environments.find((e) => e.environmentId === env) ?? environments[0];
  const projects = useAtomValue(environmentProjects.projectsAtom).filter(
    (p) => p.environmentId === current?.environmentId && !p.isScratch && !p.archivedAt,
  );
  const [last, keep] = useState<{ environmentId: EnvironmentId; tab: string }>();
  if (!open)
    return (
      <Stack>
        <Button label={m(msg("Agents"))} onPress={onToggle} />
      </Stack>
    );
  const back = (
    <Button
      label={m(msg("Workflows"))}
      icon="chevron.left"
      tone="text"
      compact
      onPress={onToggle}
    />
  );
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
          back={back}
        />
      ) : (
        <>
          {back}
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
  back,
}: Target & {
  back: ReactNode;
  initial: string;
  keep: (v: string) => void;
  projects: EditProps["projects"];
}) {
  const m = useMessages();
  const registry = appAtomRegistry;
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
  const [removal, setRemoval] = useState<{ id: string; version: number }>();
  const [mode, setMode] = useState<"chat" | "settings" | "sort" | "advanced" | "leader">("chat");
  const [attachedProject, bindProject] = useState<string>();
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
        {back}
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
  const composerId = canChange && canSend && active?.allowed && !current && !busy ? id : undefined;
  const selectedApp = webApps.find((app) => app.id === options.webAppId);
  const requestApp =
    !!apps.request && !options.webAppId && !options.miniApp && !plan?.options.projectTask;
  const hint = active && plan ? agentReplyHint(m, active, plan, requestApp) : null;
  const invalidApp =
    (requestApp && !canChange) ||
    (!!options.webAppId && (!selectedApp || !canChange)) ||
    (!!options.miniApp &&
      (attachedProject !== active?.projectId ||
        !active?.allowed ||
        active.access[options.miniApp] === "off" ||
        (options.append && (!canEdit || active.access[options.miniApp] !== "write"))));
  const forwarding = !!plan?.options.askAgentId && !!options.miniApp;
  const blocked = !!plan?.error || forwarding || !!invalidApp;
  const choose = (options: AgentMessageOptions) => {
    if (library && options.miniApp) bindProject(active?.projectId);
    setApps({ library: false, options });
  };
  const toggleFresh = () => setApps({ ...apps, options: { ...options, fresh: !options.fresh } });
  const model = draft.model ?? catalog.selected;
  const modelLabel = model
    ? agentModelLabel({ modelSelection: model }, config?.providers ?? [])
    : m(msg("Choose model"));
  const models = (
    <ModelPicker catalog={catalog} label={modelLabel} picking={draft.picking} update={update} />
  );
  const l = agentAccessLabels(m);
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
      {
        ...draft,
        options: action === "send" && requestApp ? { ...options, createWebApp: true } : options,
      },
      id,
      m,
    );
    setBusy(false);
    if (result.error) setError(result.error);
    else if (typeof action === "object") setMode("chat");
    if (result.show !== undefined) show(result.show);
    if (result.sent) {
      update({ text: "" });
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
  const normal = !editing && !library && !confirming && !sorting && !leading;
  return (
    <>
      {normal ? (
        <View
          layout={{ flexDirection: "row", alignItems: "center", justifyContent: "space-between" }}
        >
          <View layout={{ flex: 1 }}>{back}</View>
          <Button
            tone="text"
            compact
            icon="square.grid.2x2"
            label={l.mini}
            disabled={busy}
            onPress={() => setApps({ ...apps, library: true })}
          />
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
      {library ? (
        <>
          <Button
            label={m(msg("Back"))}
            tone="text"
            icon="chevron.left"
            onPress={() => setApps({ ...apps, library: false })}
          />
          <MiniAppLibrary environmentId={environmentId} composerId={composerId} />
        </>
      ) : null}
      {active && (library || editing) ? (
        <AccessPanel
          key={JSON.stringify([active.id, active.version, active.projectId])}
          tab={active}
          environmentId={environmentId}
          projects={projects}
          apps={source.miniApps?.[active.projectId] ?? {}}
          canEdit={!!canEdit}
          options={options}
          libraryOpen={library}
          choose={choose}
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
                : agentTitle(active, config?.providers ?? [])
            }
          />
          {options.fresh && !current ? (
            <Button label={l.resume} tone="text" onPress={toggleFresh} />
          ) : (
            turns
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
              ))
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
              <Button
                label={m(msg("Stop"))}
                tone="danger"
                disabled={busy}
                onPress={() => void act("stop")}
              />
            ) : null
          ) : canSend && active.allowed ? (
            <>
              {requestApp || options.webAppId || options.miniApp ? (
                <Button
                  label={
                    (requestApp
                      ? m(msg("Request a new mini app"))
                      : options.miniApp
                        ? l[options.miniApp] + " · " + (options.append ? l.append : l.read)
                        : (selectedApp?.title ?? m(msg("This app cannot be shown.")))) + " ×"
                  }
                  icon="square.grid.2x2"
                  onPress={() => choose({ fresh: !!options.fresh })}
                />
              ) : null}
              {plan?.error ? (
                <Label>{m(msg("That agent is unavailable or lacks project access."))}</Label>
              ) : forwarding ? (
                <Label>{m(msg("Remove the board or notes before asking another agent."))}</Label>
              ) : invalidApp ? (
                <Label>{m(msg("This app cannot be shown."))}</Label>
              ) : hint ? (
                <Label>{hint}</Label>
              ) : null}
              <ChatComposer
                key={id}
                focus={requestApp || !!options.webAppId || !!options.miniApp}
                text={draft.text}
                change={(text) => update({ text })}
                placeholder={
                  requestApp ? m(msg("Describe the mini app you want")) : m(msg("Message"))
                }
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
                {mode !== "advanced" ? (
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
                    {models}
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
  const theme = useTheme();
  return (
    <View
      layout={{
        flexDirection: "row",
        alignItems: "center",
        gap: 6,
        padding: 6,
        paddingLeft: 16,
        borderWidth: 1,
      }}
      style={{
        background: theme.composerSurface,
        borderColor: theme.composerBorder,
        cornerRadius: 26,
      }}
    >
      <TextInput
        ref={focus ? focusOnMount : undefined}
        multiline
        defaultValue={text}
        placeholder={placeholder}
        onTextChanged={(event) => change(event.text)}
        layout={{ flex: 1, height: 52 }}
      />
      <Pressable
        onPress={send}
        disabled={disabled}
        layout={{ width: 44, height: 44, alignItems: "center", justifyContent: "center" }}
        style={{
          background: disabled ? theme.composerSendDisabled : theme.primary,
          cornerRadius: 22,
        }}
      >
        <Icon name="arrow.up" size={20} color={disabled ? theme.muted : theme.primaryForeground} />
      </Pressable>
    </View>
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
  const theme = useTheme();
  const navigation = useNavigation<StackNavigationProp<DetailRoutes>>();
  const splitRole = useSplitRole();
  const result = useAtomValue(
    serverEnvironment.workflowRun({ environmentId, input: { runId: run.runId } }),
  );
  const detail = AsyncResult.getOrElse(result, () => null);
  return (
    <Stack>
      {detail?.agentMessage ? (
        <View
          layout={{
            alignSelf: "flex-end",
            marginLeft: 40,
            paddingLeft: 14,
            paddingRight: 14,
            paddingTop: 10,
            paddingBottom: 10,
          }}
          style={{ background: theme.userBubble, cornerRadius: 18 }}
        >
          <Text fontSize={14} color={theme.userBubbleForeground} numberOfLines={0}>
            {detail.agentMessage}
          </Text>
        </View>
      ) : null}
      {detail?.steps.map((step) => {
        const message = typeof step.result === "string" ? step.result : step.said || step.detail;
        return (
          <View key={step.name} layout={{ gap: 4 }}>
            <Text fontWeight="semibold" fontSize={13} color={theme.muted}>
              {step.name.replace(/ · 2$/u, "")}
            </Text>
            {message ? <Markdown text={message} /> : <Label>…</Label>}
          </View>
        );
      })}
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
      {run.agentTransfer ? <Label>{agentTransferNotice(m, run.agentTransfer)}</Label> : null}
      {run.detail && run.status === "completed" ? <Label>{run.detail}</Label> : null}
      <Button
        label={m(msg("Details"))}
        tone="text"
        compact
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
type Project = { id: ProjectId; title: string };
type EditProps = {
  access: AgentAccess;
  set: (access: AgentAccess) => void;
  available: readonly Project[];
  work: Project | undefined;
  selectProject: (id: string) => void;
  environmentId: EnvironmentId;
  tab: AgentTab;
  apps: AppData;
  canEdit: boolean;
  options: AgentMessageOptions;
  libraryOpen: boolean;
  modelPicker: ReactNode;
  model: AgentDraftState["model"];
  close: () => void;
  tabs: readonly AgentTab[];
  choose: (options: AgentMessageOptions) => void;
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
  apps,
  canEdit,
  projects,
  options,
  choose,
  libraryOpen,
  modelPicker,
  model,
  close,
  tabs,
}: EditProps) {
  const m = useMessages(),
    l = agentAccessLabels(m);
  const registry = appAtomRegistry;
  const projectId = work?.id ?? tab.projectId;
  const selectedTab = { ...tab, projectId };
  const [title, rename] = useState(tab.title);
  const [role, assign] = useState(tab.members[0]?.prompt ?? "");
  const duplicate = agentNameTaken(tabs, title, tab.id);
  const [view, open] = useState<"apps" | "tools" | null>(null);
  const [library, loaded] = useState<ExtensionReply>();
  const [err, fail] = useState(""),
    [busy, pending] = useState(false);
  const [doc, edit] = useState({ kind: "board" as MiniApp, body: "", revision: 0 });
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
      if (!libraryOpen) close();
      open(null);
      fail("");
    }
  };
  const rows = agentConnectorChoices(access, library);
  const attach = (append: boolean) => {
    choose({ fresh: !!options.fresh, miniApp: doc.kind, append, appRevision: doc.revision });
    open(null);
  };
  if (!libraryOpen)
    return (
      <Stack>
        <Label>{l.settings}</Label>
        <Field text={title} placeholder={m(msg("Name"))} change={rename} multiline={false} />
        {duplicate ? <Label>{m(msg("Name already in use"))}</Label> : null}
        <Profile access={access} change={set} />
        <Field text={role} placeholder={m(msg("Role and instructions"))} change={assign} />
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
        <Label>{l.mini}</Label>
        {(["board", "notes"] as const).map((k) => (
          <Stack key={k}>
            <Label>{l[k]}</Label>
            <Row>
              {(["off", "read", "write"] as const).map((v) => (
                <Button
                  key={v}
                  label={l[v]}
                  tone={v === access[k] ? "primary" : "secondary"}
                  onPress={() => set({ ...access, [k]: v })}
                />
              ))}
            </Row>
          </Stack>
        ))}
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
  if (!tab.allowed) return null;
  if (view === "apps" && tab.access[doc.kind] !== "off")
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
            onPress={() =>
              void submit(saveMiniApp(tab.projectId, doc.kind, doc.body, doc.revision))
            }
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
  if (tab.access.board === "off" && tab.access.notes === "off") return null;
  return (
    <>
      <Label>{m(msg("Project mini apps"))}</Label>
      <Row>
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
      </Row>
    </>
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
        <Text fontSize={13} numberOfLines={1} color={theme.muted}>
          {model}
        </Text>
        {tab.access.description ? (
          <Text numberOfLines={2} fontSize={14} color={theme.foreground}>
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

function AgentLogin({ environmentId, server }: { environmentId: EnvironmentId; server: string }) {
  const l = agentAccessLabels(useMessages());
  return (
    <Button
      label={l.signIn}
      onPress={() => {
        openMcpSignInSheet({ environmentId, target: { gateway: true, server } });
      }}
    />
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
  const registry = appAtomRegistry;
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
    const opened = await t3Platform()
      .openURL(googlePersonalSetupUrl)
      .catch(() => false);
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
                  <Button
                    label={l.secret + (client.clientSecret ? " ✓" : "")}
                    onPress={() =>
                      void promptSecret({
                        title: l.secret,
                        placeholder: l.secret,
                        confirmText: m(msg("Save")),
                      }).then((v) => {
                        if (v !== null && v !== undefined)
                          setClient({ ...client, clientSecret: v });
                      })
                    }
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
            <AgentLogin environmentId={environmentId} server={service.server} />
          ) : null}
          <Button label={action} disabled={busy} onPress={() => show(true)} />
        </Row>
      )}
    </Stack>
  );
}
