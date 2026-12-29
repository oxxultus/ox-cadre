import {
  filterVisibleThreadListThreads,
  threadActivity,
} from "@t3tools/client-runtime/state/thread-list";
import type { EnvironmentThreadShell } from "@t3tools/client-runtime/state/shell";
import { orderPinnedEnvironmentsFirst } from "@t3tools/client-runtime/state/presentation";
import type { EnvironmentId, EnvironmentMachineKind } from "@t3tools/contracts";
import * as Arr from "effect/Array";
import * as Order from "effect/Order";

import { msg } from "gt-react-native";

import { ENVIRONMENT_MACHINE_SYMBOLS } from "../../components/EnvironmentMachineSymbol";
import type { AppBarMenuItem } from "../../components/ui/AppBar.types";
import type { MessageResolver } from "../../i18n/messages";
import type { WorkspaceEnvironment } from "../../state/workspaceModel";

export interface HomeListFilterMenuEnvironment {
  readonly environmentId: EnvironmentId;
  readonly label: string;
  readonly icon: (typeof ENVIRONMENT_MACHINE_SYMBOLS)[EnvironmentMachineKind];
}

export function homeListFilterEnvironments(
  environments: ReadonlyArray<WorkspaceEnvironment>,
  machineByEnvironmentId: ReadonlyMap<EnvironmentId, EnvironmentMachineKind>,
) {
  return orderPinnedEnvironmentsFirst(
    Arr.sort(
      environments
        .filter((environment) => environment.isEnabled)
        .map((environment) => ({
          environmentId: environment.environmentId,
          label: environment.environmentLabel,
          icon: ENVIRONMENT_MACHINE_SYMBOLS[
            machineByEnvironmentId.get(environment.environmentId) ?? "server"
          ],
          connectionState: environment.connectionState,
          isPinned: environment.isPinned,
        })),
      Order.mapInput(Order.String, (environment: { readonly label: string }) => environment.label),
    ),
    (environment) => environment.isPinned,
  );
}

export interface HomeListFilterMenuProject {
  readonly key: string;
  readonly label: string;
}

export function activityMenu(
  threads: readonly EnvironmentThreadShell[],
  select: (thread: EnvironmentThreadShell) => void,
  resolve: MessageResolver,
  selectMultiple?: () => void,
) {
  const { running, unread } = threadActivity(filterVisibleThreadListThreads(threads));
  const label = resolve(msg({ context: "thread list section" })`Working`);
  const results = resolve(msg("Unread results"));
  const item = (thread: EnvironmentThreadShell, pending: boolean) => ({
    id: thread.environmentId + ":" + thread.id,
    title: thread.title,
    subtitle: pending ? label : results,
    icon: pending ? "waveform" : "checkmark.circle",
    onPress: () => select(thread),
  });
  const items: AppBarMenuItem[] = [
    ...running.map((t) => item(t, true)),
    ...unread.map((t) => item(t, false)),
  ];
  if (!items.length)
    items.push({
      id: "empty",
      title: resolve(msg("No threads are running.")),
      disabled: true,
      onPress: () => undefined,
    });
  if (selectMultiple)
    items.push({
      id: "select-threads",
      title: resolve(msg("Select threads")),
      icon: "checkmark.circle",
      onPress: selectMultiple,
    });
  return {
    count: running.length,
    title:
      label +
      " · " +
      running.length +
      (unread.length ? "   " + results + " · " + unread.length : ""),
    items,
  };
}
