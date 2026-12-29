import { useAtomValue } from "@effect/atom-react";
import { errorDisplayMessage } from "@t3tools/client-runtime/errors";
import {
  deriveProjectGroupLabel,
  pickableProjectGroups,
  type ProjectGroup,
} from "@t3tools/client-runtime/state/project-grouping";
import {
  editedIcon,
  projectIconDraft,
  type IconDraft,
} from "@t3tools/client-runtime/thread-group-editor";
import {
  projectIconUpdate,
  hasDefaultProjectIcon,
  planProjectRemoval,
} from "@t3tools/client-runtime/state/projects";
import {
  runAtomCommand,
  squashAtomCommandFailure,
  type AtomCommandResult,
} from "@t3tools/client-runtime/state/runtime";
import {
  type EnvironmentProject,
  shellSnapshotSequence,
} from "@t3tools/client-runtime/state/shell";
import { AuthOrchestrationOperateScope, type ProjectIconOverride } from "@t3tools/contracts";
import { View } from "nitro-ui-renderer";
import { msg, plural, part } from "gt-i18n";
import { useRef, useState } from "react";
import { useNavigation, useRoute } from "nitro-ui-navigation";
import type { StackNavigationProp } from "nitro-ui-navigation";

import { m as mNow, type MessageResolver, useMessages } from "../../i18n/messages.ts";
import type { AddProjectRoutes, SettingsRoutes } from "../../routes.ts";
import { environmentPresentations, environmentShell } from "../../state/environments.ts";
import { projectEnvironment, projectGroupsAtom } from "../../state/projects.ts";
import { appAtomRegistry } from "../../state/registry.ts";
import { environmentThreadShells, readUnloadedThreadCount } from "../../state/threads.ts";
import { environmentSession, sessionHasScope } from "../../state/server.ts";
import { Atom } from "effect/reactivity";
import { IconPickerFields, ThreadGroupIcon } from "../home/ThreadGroupEditSheet.tsx";
import { Button } from "../../ui/Button.tsx";
import { ProjectFavicon } from "../../ui/ProjectFavicon.tsx";
import { GroupedRow, GroupedSection } from "../../ui/Grouped.tsx";
import {
  ActionRow,
  ConfirmRow,
  FieldRow,
  Note,
  SettingsPage,
  TextBlock,
  ToggleRow,
} from "./controls.tsx";
import { ProjectRepositoriesSection } from "./ProjectRepositoriesSection.tsx";

type Navigation = StackNavigationProp<SettingsRoutes & AddProjectRoutes>;

const checkoutCount = (count: number, m: MessageResolver) =>
  m(
    msg`${plural({ count }, { one: part`${{ count }} checkout`, other: part`${{ count }} checkouts` })}`,
  );

export function ProjectsScreen() {
  const navigation = useNavigation<Navigation>();
  const m = useMessages();
  const groups = useAtomValue(projectGroupsAtom);
  const open = pickableProjectGroups(groups);
  const archived = groups.filter((group) => group.archived);
  const row = (group: ProjectGroup<EnvironmentProject>) => (
    <GroupedRow
      key={group.key}
      icon={group.pinned ? "pin" : "folder"}
      title={group.label}
      subtitle={checkoutCount(group.members.length, m)}
      chevron
      onPress={() => navigation.push("Project", { groupKey: group.key })}
    />
  );
  return (
    <SettingsPage lazy>
      <GroupedSection key="add">
        <GroupedRow
          icon="plus"
          title={m(msg("Add project"))}
          subtitle={m(msg("Clone a repository, open a folder, or start a new one"))}
          chevron
          onPress={() => navigation.push("AddProject", undefined)}
        />
      </GroupedSection>
      {groups.length === 0 ? (
        <Note>{m(msg("Connect an environment with projects to manage them."))}</Note>
      ) : null}
      {open.length > 0 ? (
        <GroupedSection footer={m(msg("Grouped as Settings → General says."))}>
          {open.map(row)}
        </GroupedSection>
      ) : null}
      {archived.length > 0 ? (
        <GroupedSection
          title={m(msg({ context: "section heading for archived projects" })`Archived`)}
        >
          {archived.map(row)}
        </GroupedSection>
      ) : null}
    </SettingsPage>
  );
}

function failureText(result: AtomCommandResult<unknown, unknown>): string | null {
  if (result._tag === "Success") return null;
  const failure = squashAtomCommandFailure(result);
  return failure instanceof Error
    ? (errorDisplayMessage(failure, mNow) ?? failure.message)
    : mNow(msg("An error occurred."));
}

export function ProjectScreen() {
  const { groupKey } = useRoute().params as SettingsRoutes["Project"];
  const m = useMessages();
  const group = useAtomValue(projectGroupsAtom).find((entry) => entry.key === groupKey);
  if (group === undefined) {
    return (
      <SettingsPage lazy>
        <Note>{m(msg("This project is no longer on a connected environment."))}</Note>
      </SettingsPage>
    );
  }
  return <ProjectOverview key={group.key} group={group} />;
}

const canEditProjectAtom = Atom.family((key: string) =>
  Atom.make((get) => {
    const group = get(projectGroupsAtom).find((entry) => entry.key === key);
    return (
      group?.members.every(({ project }) =>
        sessionHasScope(
          get(environmentSession.sessionStateAtom(project.environmentId)),
          AuthOrchestrationOperateScope,
        ),
      ) ?? false
    );
  }),
);

function ProjectOverview(props: { readonly group: ProjectGroup<EnvironmentProject> }) {
  const navigation = useNavigation<Navigation>();
  const m = useMessages();
  const presentations = useAtomValue(environmentPresentations.presentationsAtom);
  const threads = useAtomValue(environmentThreadShells.threadShellsAtom);
  const members = props.group.members.map((member) => member.project);
  const representative = members[0]!;
  const displayName = deriveProjectGroupLabel({
    groupKey: props.group.key,
    representative,
    members,
  });
  const [showCheckouts, setShowCheckouts] = useState(false);
  const [iconDraft, setIconDraft] = useState<IconDraft | null>(null);
  const nextIcon = iconDraft && editedIcon(iconDraft);
  const [name, setName] = useState(displayName);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const labelOf = (project: EnvironmentProject) =>
    presentations.get(project.environmentId)?.entry.target.label ?? null;
  const connected = (project: EnvironmentProject) =>
    presentations.get(project.environmentId)?.connection.phase === "connected";
  const canOrganize = members.every(
    (member) =>
      connected(member) &&
      presentations.get(member.environmentId)?.serverConfig?.environment.capabilities
        .projectOrganization === true,
  );

  const runAll = async (
    targets: ReadonlyArray<EnvironmentProject>,
    action: (member: EnvironmentProject) => Promise<AtomCommandResult<unknown, unknown>>,
  ) => {
    if (pending) return false;
    setPending(true);
    setError(null);
    for (const member of targets) {
      const failure = failureText(await action(member));
      if (failure !== null) {
        setPending(false);
        setError(`${member.title}: ${failure}`);
        return false;
      }
    }
    setPending(false);
    return true;
  };
  const update = (input: {
    readonly title?: string;
    readonly pinned?: boolean;
    readonly archived?: boolean;
  }) =>
    runAll(members, (member) =>
      runAtomCommand(appAtomRegistry, projectEnvironment.update, {
        environmentId: member.environmentId,
        input: { projectId: member.id, ...input },
      }),
    );
  const canEditIcon = useAtomValue(canEditProjectAtom(props.group.key)) && members.every(connected);
  const saveIcon = async (icon: ProjectIconOverride | null) => {
    if (!canEditIcon) return;
    const saved = await runAll(members, (member) =>
      runAtomCommand(appAtomRegistry, projectEnvironment.update, {
        environmentId: member.environmentId,
        input: {
          projectId: member.id,
          ...projectIconUpdate(member, icon),
        },
      }),
    );
    if (saved) setIconDraft(null);
  };
  const plan = (targets: ReadonlyArray<EnvironmentProject>) =>
    planProjectRemoval(
      {
        members: targets.map((member) => ({ ...member, environmentLabel: labelOf(member) })),
        groupMemberCount: members.length,
        hasOtherMembers: false,
        displayName,
        threads,
        unloadedThreadCount: readUnloadedThreadCount(targets, threads),
        snapshotSequence: (environmentId) =>
          shellSnapshotSequence(
            appAtomRegistry.get(environmentShell.stateValueAtom(environmentId)),
          ),
      },
      m,
    );
  // The plan each row was armed with: later renders may hold threads its prompt never counted.
  const armedRemovals = useRef(new Map<string, ReturnType<typeof plan>>());
  const removalRow = (key: string, targets: ReadonlyArray<EnvironmentProject>) => {
    const removal = plan(targets);
    return {
      confirmTitle: removal.confirmationMessage,
      onArm: () => armedRemovals.current.set(key, removal),
      onConfirm: () => {
        const armed = armedRemovals.current.get(key) ?? removal;
        void runAll(targets, (member) =>
          runAtomCommand(appAtomRegistry, projectEnvironment.delete, {
            environmentId: member.environmentId,
            input: { projectId: member.id, force: true, ...armed.confirmedThreads(member) },
          }),
        ).then((removed) => {
          if (removed && targets.length === members.length) navigation.goBack();
        });
      },
    };
  };
  const trimmed = name.trim();

  return (
    <SettingsPage lazy>
      <GroupedSection title={m(msg("Project"))} footer={checkoutCount(members.length, m)}>
        <FieldRow
          placeholder={m(msg("Project name"))}
          defaultValue={displayName}
          onChange={setName}
        />
        <ActionRow
          icon="checkmark.circle"
          title={m(msg("Save project name"))}
          busy={pending}
          disabled={trimmed === "" || trimmed === displayName || !members.every(connected)}
          onPress={() => void update({ title: trimmed })}
        />
        <GroupedRow
          title={m(msg("Icon and color"))}
          disabled={!canEditIcon || pending}
          accessory={
            nextIcon ? (
              <ThreadGroupIcon icon={nextIcon} size={28} />
            ) : (
              <ProjectFavicon
                environmentId={representative.environmentId}
                projectTitle={displayName}
                workspaceRoot={representative.workspaceRoot}
                faviconPath={representative.faviconPath}
                projectIcon={representative.projectIcon}
                size={28}
              />
            )
          }
          onPress={() =>
            setIconDraft(
              iconDraft ? null : projectIconDraft(displayName, representative.projectIcon),
            )
          }
        />
        {iconDraft ? (
          <View layout={{ gap: 12, padding: 16 }}>
            <IconPickerFields draft={iconDraft} onChange={setIconDraft} />
            <Button
              label={m(msg("Save"))}
              disabled={!nextIcon || !canEditIcon || pending}
              onPress={() => {
                if (nextIcon) void saveIcon(nextIcon);
              }}
            />
            <Button
              label={m(msg("Cancel"))}
              tone="text"
              disabled={pending}
              onPress={() => setIconDraft(null)}
            />
            {members.some((member) => !hasDefaultProjectIcon(member)) ? (
              <Button
                label={m(msg("Reset project icon to default"))}
                tone="text"
                disabled={!canEditIcon || pending}
                onPress={() => void saveIcon(null)}
              />
            ) : null}
          </View>
        ) : null}
      </GroupedSection>
      <GroupedSection
        title={m(msg("Organize"))}
        {...(canOrganize
          ? {}
          : { footer: m(msg("Connect every machine with this project to change this.")) })}
      >
        <ToggleRow
          title={m(msg({ context: "verb, keep the project at the top" })`Pin`)}
          description={m(msg("Pinned projects come first in project pickers."))}
          value={props.group.pinned}
          disabled={!canOrganize || pending}
          onChange={(pinned) => void update({ pinned })}
        />
        <ToggleRow
          title={m(msg("Archive project"))}
          description={m(msg("Hidden from project pickers. Threads and files are kept."))}
          value={props.group.archived}
          disabled={!canOrganize || pending}
          onChange={(archived) => void update({ archived })}
        />
      </GroupedSection>
      <GroupedSection title={m(msg("Settings"))}>
        <GroupedRow
          icon="bubble.left"
          title={m(msg({ context: "settings page title" })`Threads`)}
          chevron
          onPress={() =>
            navigation.push("ServerSettings", { page: "threads", projectKey: props.group.key })
          }
        />
        <GroupedRow
          icon="arrow.triangle.branch"
          title={m(msg("Source control & issues"))}
          chevron
          onPress={() =>
            navigation.push("ServerSettings", {
              page: "source-control",
              projectKey: props.group.key,
            })
          }
        />
        <GroupedRow
          icon="folder"
          title={m(msg("Worktrees"))}
          chevron
          onPress={() =>
            navigation.push("ServerSettings", { page: "worktrees", projectKey: props.group.key })
          }
        />
      </GroupedSection>
      {members.map((member) => (
        <ProjectRepositoriesSection
          key={`${member.environmentId}:${member.id}`}
          member={member}
          title={
            members.length === 1
              ? m(msg("Working folders"))
              : m(
                  msg`Working folders · ${{ environment: labelOf(member) ?? m(msg("Environment")) }}`,
                )
          }
        />
      ))}
      <GroupedSection>
        <GroupedRow
          icon="folder"
          title={m(msg("Advanced settings"))}
          subtitle={m(msg("Checkouts"))}
          onPress={() => setShowCheckouts(!showCheckouts)}
        />
      </GroupedSection>
      {showCheckouts && (
        <GroupedSection title={m(msg("Checkouts"))}>
          {members.flatMap((member) => [
            <TextBlock
              key={`${member.environmentId}:${member.id}`}
              title={labelOf(member) ?? m(msg("Environment"))}
              lines={[member.workspaceRoot]}
            />,
            ...(members.length > 1
              ? [
                  <ConfirmRow
                    key={`${member.environmentId}:${member.id}:remove`}
                    icon="minus.circle"
                    title={m(msg("Remove checkout"))}
                    destructive
                    disabled={pending || !connected(member)}
                    {...removalRow(`${member.environmentId}:${member.id}`, [member])}
                  />,
                ]
              : []),
          ])}
        </GroupedSection>
      )}
      <GroupedSection>
        <ConfirmRow
          icon="trash"
          title={m(msg("Remove project"))}
          destructive
          disabled={pending || !members.every(connected)}
          {...removalRow("project", members)}
        />
      </GroupedSection>
      {error === null ? null : <Note tone="danger">{error}</Note>}
    </SettingsPage>
  );
}
