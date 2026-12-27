import { thrownErrorMessage } from "@t3tools/client-runtime/errors";
import {
  type EnvironmentId,
  AuthProvidersManageScope,
  PROVIDER_DISPLAY_NAMES,
} from "@t3tools/contracts";
import {
  isAtomCommandInterrupted,
  settlePromise,
  squashAtomCommandFailure,
} from "@t3tools/client-runtime/state/runtime";
import { useRef, useState } from "react";
import { useMessages, T, useGT } from "gt-react";

import { useEnvironments, useProviderUpdateCandidates } from "~/state/environments";
import { serverEnvironment } from "~/state/server";
import { useEnvironmentsWithScope } from "~/state/session";
import { useAtomCommand } from "~/state/use-atom-command";
import {
  getProviderUpdateRunToastView,
  type ProviderUpdateRun,
} from "./ProviderUpdateLaunchNotification.logic";
import { Button } from "./ui/button";
import { stackedThreadToast, toastManager } from "./ui/toast";
import { SharedTooltipTrigger } from "./ui/shared-tooltip";

export function useCheckProviderUpdates(target?: EnvironmentId) {
  const m = useMessages();
  const gt = useGT();
  const { environments } = useEnvironments();
  const manageableIds = useEnvironmentsWithScope(environments, AuthProvidersManageScope);
  const refreshProviders = useAtomCommand(serverEnvironment.refreshProviders, {
    reportFailure: false,
  });
  const inFlight = useRef<Promise<void> | null>(null);

  const check = async (quiet: boolean) => {
    const checked = new Set<string>();
    const outdated = new Set<string>();
    const failures = await Promise.all(
      environments
        .filter(
          (environment) =>
            (target === undefined || environment.environmentId === target) &&
            environment.connection.phase === "connected" &&
            manageableIds.has(environment.environmentId),
        )
        .map(async ({ environmentId, label }) => {
          const result = await refreshProviders({
            environmentId,
            input: { checkForUpdates: true },
          });
          if (result._tag !== "Failure") {
            for (const provider of result.value.providers) {
              const advisory = provider.versionAdvisory;
              if (!advisory || advisory.status === "unknown") continue;
              const name =
                provider.displayName || PROVIDER_DISPLAY_NAMES[provider.driver] || provider.driver;
              checked.add(name);
              if (advisory.status === "behind_latest") outdated.add(name);
            }
            return [];
          }
          if (isAtomCommandInterrupted(result)) return null;
          const error = squashAtomCommandFailure(result);
          return [`${label}: ${thrownErrorMessage(error, m) ?? gt`Refresh failed.`}`];
        }),
    );
    const lines = failures.flatMap((failure) => failure ?? []);
    if (quiet || failures.includes(null)) return;
    if (lines.length === 0) {
      toastManager.add(
        stackedThreadToast({
          type: "info",
          title: outdated.size
            ? gt`Provider updates available`
            : checked.size
              ? gt`Providers are up to date`
              : gt`No supported providers to check`,
          description: Array.from(outdated.size ? outdated : checked).join(", "),
        }),
      );
      return;
    }
    toastManager.add(
      stackedThreadToast({
        type: "error",
        title: gt`Could not check provider updates`,
        description: <span className="whitespace-pre-line">{lines.join("\n")}</span>,
      }),
    );
  };

  // A repeat click must not start a second model rediscovery while one is running.
  return ({ quiet = false }: { readonly quiet?: boolean } = {}) => {
    if (inFlight.current) return inFlight.current;
    const running = check(quiet).finally(() => {
      inFlight.current = null;
    });
    inFlight.current = running;
    return running;
  };
}

function useProviderUpdateMachines(target?: EnvironmentId) {
  const { environments } = useEnvironments();
  const manageableIds = useEnvironmentsWithScope(environments, AuthProvidersManageScope);
  const candidatesByEnvironment = useProviderUpdateCandidates();
  return environments.flatMap((environment) => {
    if (
      (target !== undefined && environment.environmentId !== target) ||
      environment.connection.phase !== "connected" ||
      !manageableIds.has(environment.environmentId)
    ) {
      return [];
    }
    const candidates = candidatesByEnvironment.get(environment.environmentId) ?? [];
    return candidates.length > 0
      ? [{ environmentId: environment.environmentId, label: environment.label, candidates }]
      : [];
  });
}

export function useProviderUpdateCount() {
  return useProviderUpdateMachines().reduce(
    (count, machine) => count + machine.candidates.length,
    0,
  );
}

export function useProviderUpdates(target?: EnvironmentId) {
  const m = useMessages();
  const machines = useProviderUpdateMachines(target);
  const updateProvider = useAtomCommand(serverEnvironment.updateProvider, { reportFailure: false });
  const updateAll = async ({
    quiet = false,
    onMachineFinished,
  }: {
    readonly quiet?: boolean;
    readonly onMachineFinished?: (
      environmentId: ProviderUpdateRun["environmentId"],
      runs: readonly ProviderUpdateRun[],
    ) => void;
  } = {}) => {
    const batches = await Promise.all(
      machines.map(async ({ environmentId, label, candidates }) => {
        const runs = await Promise.all(
          candidates.map(async (candidate): Promise<ProviderUpdateRun> => ({
            environmentId,
            machineLabel: label,
            displayName: candidate.displayName,
            driver: candidate.driver,
            instanceId: candidate.instanceId,
            result: await updateProvider({
              environmentId,
              input: { provider: candidate.driver, instanceId: candidate.instanceId },
            }),
          })),
        );
        onMachineFinished?.(environmentId, runs);
        return runs;
      }),
    );
    const runs = batches.flat();
    const view = quiet ? null : getProviderUpdateRunToastView(runs, m);
    if (view) {
      toastManager.add(
        stackedThreadToast({
          ...view,
          description: <span className="whitespace-pre-line">{view.description}</span>,
        }),
      );
    }
    return runs;
  };

  return { machines, updateAll };
}

export function ProviderUpdatesAction({ environmentId }: { environmentId: EnvironmentId }) {
  const gt = useGT();
  const check = useCheckProviderUpdates(environmentId);
  const { machines, updateAll } = useProviderUpdates(environmentId);
  const pending = useRef(false);
  const [isPending, setIsPending] = useState<"check" | "update" | null>(null);
  const run = async (kind: "check" | "update") => {
    if (pending.current) return;
    pending.current = true;
    setIsPending(kind);
    if (kind === "check") await settlePromise(() => check());
    else await settlePromise(() => updateAll());
    pending.current = false;
    setIsPending(null);
  };
  return (
    <>
      <Button
        size="xs"
        variant="ghost-muted"
        disabled={isPending !== null}
        aria-busy={isPending === "check"}
        onClick={() => void run("check")}
      >
        {isPending === "check" ? gt`Checking…` : gt`Check for Updates`}
      </Button>
      {machines.length > 0 || isPending === "update" ? (
        <SharedTooltipTrigger
          render={
            <Button
              size="xs"
              variant="ghost-muted"
              disabled={isPending !== null}
              onClick={() => void run("update")}
            >
              {isPending === "update" ? <T>Updating…</T> : <T>Update all</T>}
            </Button>
          }
          label={machines.map((machine) => (
            <div key={machine.environmentId}>
              {machine.label}:{" "}
              {machine.candidates
                .map(
                  (candidate) =>
                    candidate.displayName ||
                    (PROVIDER_DISPLAY_NAMES[candidate.driver] ?? candidate.driver),
                )
                .join(", ")}
            </div>
          ))}
        />
      ) : null}
    </>
  );
}
