import { archiveDeletionTargets, emptyArchive } from "@t3tools/client-runtime/state/threads";
import { useGT } from "gt-react-native";
import * as Dialog from "../../components/ui/Dialog";
import { orderPinnedEnvironmentsFirst } from "@t3tools/client-runtime/state/presentation";
import type { EnvironmentId } from "@t3tools/contracts";
import * as Arr from "effect/Array";
import * as Order from "effect/Order";
import { useFocusEffect } from "@react-navigation/native";
import { useCallback, useMemo, useState } from "react";

import { useEnvironments } from "../../state/environments";
import { useArchivedThreadListActions } from "../home/useThreadListActions";
import {
  ArchivedThreadsScreen,
  type ArchivedThreadsHeaderEnvironment,
} from "./ArchivedThreadsScreen";
import { buildArchivedThreadGroups, type ArchivedThreadSortOrder } from "./archivedThreadList";
import {
  refreshArchivedThreadsForEnvironment,
  useArchivedThreadSnapshots,
} from "./useArchivedThreadSnapshots";

export function ArchivedThreadsRouteScreen() {
  const { environments: allEnvironments } = useEnvironments();
  const [searchQuery, setSearchQuery] = useState("");
  const [selectedEnvironmentId, setSelectedEnvironmentId] = useState<EnvironmentId | null>(null);
  const [sortOrder, setSortOrder] = useState<ArchivedThreadSortOrder>("newest");
  const environments = useMemo<ReadonlyArray<ArchivedThreadsHeaderEnvironment>>(
    () =>
      orderPinnedEnvironmentsFirst(
        Arr.sort(
          allEnvironments
            .filter(
              (environment) =>
                environment.entry.enabled && environment.connection.phase === "connected",
            )
            .map((environment) => ({
              environmentId: environment.environmentId,
              label: environment.label,
              isPinned: environment.pinned,
            })),
          Order.mapInput(Order.String, (environment: ArchivedThreadsHeaderEnvironment) =>
            environment.label.toLocaleLowerCase(),
          ),
        ),
        (environment) => environment.isPinned,
      ),
    [allEnvironments],
  );
  const activeSelectedEnvironmentId = environments.some(
    (environment) => environment.environmentId === selectedEnvironmentId,
  )
    ? selectedEnvironmentId
    : null;
  const environmentIds = useMemo(
    () => environments.map((environment) => environment.environmentId),
    [environments],
  );
  const environmentLabels = useMemo(
    () =>
      Object.fromEntries(
        environments.map((environment) => [environment.environmentId, environment.label]),
      ),
    [environments],
  );
  const { error, isLoading, refresh, snapshots } = useArchivedThreadSnapshots(environmentIds);
  const groups = useMemo(
    () =>
      buildArchivedThreadGroups({
        snapshots,
        environmentLabels,
        environmentId: activeSelectedEnvironmentId,
        searchQuery,
        sortOrder,
      }),
    [activeSelectedEnvironmentId, environmentLabels, searchQuery, snapshots, sortOrder],
  );
  const refreshChangedEnvironment = (thread: { readonly environmentId: EnvironmentId }) => {
    refreshArchivedThreadsForEnvironment(thread.environmentId);
  };
  const { unarchiveThread, confirmDeleteThread, deleteArchivedThread } =
    useArchivedThreadListActions(refreshChangedEnvironment);

  const gt = useGT();
  const [clearing, setClearing] = useState(false);
  const targets = archiveDeletionTargets(groups);
  const confirmEmpty = () => {
    if (clearing || !targets.length) return;
    Dialog.confirm({
      title: gt`Empty archive` + " (" + targets.length + ")",
      message: gt`Permanently delete these archived conversations and their terminal history?`,
      confirmText: gt`Delete`,
      destructive: true,
      onConfirm: () => {
        setClearing(true);
        void emptyArchive(targets, deleteArchivedThread)
          .then((failed) => {
            if (failed)
              Dialog.alert(gt`Some archived threads could not be deleted.` + " (" + failed + ")");
          })
          .finally(() => {
            refresh();
            setClearing(false);
          });
      },
    });
  };

  useFocusEffect(
    useCallback(() => {
      refresh();
    }, [refresh]),
  );

  return (
    <ArchivedThreadsScreen
      environments={environments}
      error={error}
      groups={groups}
      isLoading={isLoading}
      onEmptyArchive={
        !clearing && !isLoading && !error && !searchQuery.trim() && targets.length
          ? confirmEmpty
          : null
      }
      onDeleteThread={confirmDeleteThread}
      onEnvironmentChange={setSelectedEnvironmentId}
      onRefresh={refresh}
      onSearchQueryChange={setSearchQuery}
      onSortOrderChange={setSortOrder}
      onUnarchiveThread={unarchiveThread}
      searchQuery={searchQuery}
      selectedEnvironmentId={activeSelectedEnvironmentId}
      sortOrder={sortOrder}
    />
  );
}
