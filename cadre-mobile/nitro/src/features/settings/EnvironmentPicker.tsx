import { useAtomValue } from "@effect/atom-react";
import type {
  EnvironmentConnectionPhase,
  EnvironmentServerConfig,
} from "@t3tools/client-runtime/connection";
import { buildProjectGroups } from "@t3tools/client-runtime/state/project-grouping";
import {
  isSettingsConfigPending,
  isSettingsScopeConfigPending,
} from "@t3tools/client-runtime/state/shared-settings";
import type { EnvironmentId } from "@t3tools/contracts";
import { Atom } from "effect/reactivity";
import { msg } from "gt-i18n";
import { useMemo } from "react";

import { useLocale, useMessages } from "../../i18n/messages.ts";
import { environmentPresentations } from "../../state/environments.ts";
import { preferencesAtom } from "../../state/preferences.ts";
import { appAtomRegistry } from "../../state/registry.ts";
import { environmentProjects } from "../../state/threads.ts";
import type { NavigationFilter } from "../../ui/NavigationBar.tsx";
import { toggleSettingsEnvironment } from "./scopedServerSettings.ts";

export interface SettingsTarget {
  readonly environmentId: EnvironmentId;
  readonly label: string;
  readonly connection: { readonly phase: EnvironmentConnectionPhase };
  readonly serverConfig: EnvironmentServerConfig;
}

/** Connected environments whose server config has arrived, the ones server settings can show. */
export const settingsTargetsAtom = Atom.make((get): ReadonlyArray<SettingsTarget> => {
  const targets: SettingsTarget[] = [];
  for (const [environmentId, presentation] of get(environmentPresentations.presentationsAtom)) {
    if (presentation.connection.phase !== "connected" || presentation.serverConfig === null) {
      continue;
    }
    targets.push({
      environmentId,
      label: presentation.entry.target.label,
      connection: presentation.connection,
      serverConfig: presentation.serverConfig,
    });
  }
  return targets;
}).pipe(Atom.withLabel("nitro:settings-targets"));

export const settingsConfigPendingAtom = Atom.make((get): boolean =>
  isSettingsConfigPending(get(environmentPresentations.presentationsAtom).values()),
).pipe(Atom.withLabel("nitro:settings-config-pending"));

/** `null` means every connected environment is selected (multi-environment scope). */
const selectedEnvironmentIdsAtom = Atom.make<ReadonlySet<EnvironmentId> | null>(null).pipe(
  Atom.keepAlive,
  Atom.withLabel("nitro:settings-environment-ids"),
);

export function selectSettingsEnvironment(environmentId: EnvironmentId): void {
  appAtomRegistry.set(selectedEnvironmentIdsAtom, new Set([environmentId]));
}
export function selectAllSettingsEnvironments(): void {
  appAtomRegistry.set(selectedEnvironmentIdsAtom, null);
}

export function toggleSettingsScopeEnvironment(
  environmentId: EnvironmentId,
  availableTargets: ReadonlyArray<SettingsTarget>,
): void {
  const current = appAtomRegistry.get(selectedEnvironmentIdsAtom);
  const presentations = appAtomRegistry.get(environmentPresentations.presentationsAtom);
  const next = toggleSettingsEnvironment(
    current,
    availableTargets,
    environmentId,
    Array.from(presentations.values(), (presentation) => presentation.entry.target),
  );
  appAtomRegistry.set(selectedEnvironmentIdsAtom, next);
}

/** Multi-environment + project-group scope filter for Settings and Server Settings, matching RN. */
export function useSettingsScopeFilter(selectedProjectKey: string | null = null) {
  const availableTargets = useAtomValue(settingsTargetsAtom);
  const selectedIds = useAtomValue(selectedEnvironmentIdsAtom);
  const projects = useAtomValue(environmentProjects.projectsAtom);
  const groupingMode = useAtomValue(preferencesAtom, (p) => p.projectGroupingMode);
  const m = useMessages();
  const locale = useLocale();

  const selectedTargets = useMemo(
    () =>
      availableTargets.filter(
        (entry) => selectedIds === null || selectedIds.has(entry.environmentId),
      ),
    [availableTargets, selectedIds],
  );

  const projectGroups = useMemo(
    () =>
      [
        ...buildProjectGroups(
          {
            projects,
            settings: {
              sidebarProjectGroupingMode: groupingMode,
              sidebarProjectGroupingOverrides: {},
            },
          },
          m,
        ),
      ].sort((left, right) => left.label.localeCompare(right.label, locale)),
    [projects, groupingMode, m, locale],
  );

  const scopeConfigPending = useAtomValue(
    environmentPresentations.presentationsAtom,
    (presentations) =>
      isSettingsScopeConfigPending(presentations, {
        selectedIds,
        selectedProjectKey,
        projectGroups,
      }),
  );

  return {
    availableTargets,
    selectedTargets,
    scopeConfigPending,
    selectedIds,
    projectGroups,
    selectedProjectKey,
    selectAll: selectAllSettingsEnvironments,
    toggleEnvironment: (environmentId: EnvironmentId) =>
      toggleSettingsScopeEnvironment(environmentId, availableTargets),
  };
}

export function useSettingsEnvironmentMenu(): {
  readonly filters: {
    readonly items: ReadonlyArray<NavigationFilter>;
    readonly onSelect: (id: string) => void;
  } | null;
  readonly noServerTargets: boolean;
  readonly hasAgentFeedback: boolean;
} {
  const m = useMessages();
  const { availableTargets, selectedIds, selectedTargets, selectAll, toggleEnvironment } =
    useSettingsScopeFilter();

  const envGroup = m(msg({ context: "filter menu heading" })`Environment`);
  const items: NavigationFilter[] = [];

  // A selection whose environments are all gone keeps the menu so the user can pick a remaining one.
  if (
    availableTargets.length >= 2 ||
    (availableTargets.length > 0 && selectedTargets.length === 0)
  ) {
    items.push({
      id: "env:all",
      title: m(msg("All environments")),
      group: envGroup,
      on: selectedIds === null,
    });
    for (const entry of availableTargets) {
      items.push({
        id: `env:${entry.environmentId}`,
        title: entry.label,
        group: envGroup,
        on: selectedIds === null || selectedIds.has(entry.environmentId),
      });
    }
  }

  return {
    noServerTargets: selectedTargets.length === 0,
    hasAgentFeedback: selectedTargets.some(
      (target) => target.serverConfig.environment.capabilities.agentFeedback,
    ),
    filters:
      items.length === 0
        ? null
        : {
            items,
            onSelect: (id) => {
              if (id === "env:all") {
                selectAll();
                return;
              }
              if (id.startsWith("env:")) {
                const envId = id.slice(4) as EnvironmentId;
                toggleEnvironment(envId);
                return;
              }
            },
          },
  };
}
