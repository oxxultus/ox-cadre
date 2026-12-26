import { useRouter } from "@tanstack/react-router";
import { T, useGT } from "gt-react";
import {
  useProjectSettingsDialog,
  showProjectSettings,
  LazyProjectSettings,
} from "./projectSettingsDialogStore";
import { Dialog, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "./ui/dialog";
import { Skeleton } from "./ui/skeleton";
import { useAtomValue } from "@effect/atom-react";
import { lazy, Suspense, useEffect } from "react";

import { finishCustomSnooze, useCustomSnoozeRequest } from "./customSnoozeDialogStore";
import { mcpAppDialogRequestAtom } from "./mcp/useInAnotherAppDialogStore";

const LazyCustomSnoozeDialog = lazy(() =>
  import("./CustomSnoozeDialog").then((module) => ({ default: module.CustomSnoozeDialog })),
);
const LazyUseInAnotherAppDialog = lazy(() =>
  import("./mcp/UseInAnotherAppDialog").then((module) => ({
    default: module.UseInAnotherAppDialog,
  })),
);

export function CustomSnoozeDialogHost() {
  const request = useCustomSnoozeRequest((state) => state.request);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- resolves any pending snooze request promise with null when the dialog host unmounts
  useEffect(() => () => finishCustomSnooze(null), []);
  if (!request) return null;
  return (
    <Suspense fallback={null}>
      <LazyCustomSnoozeDialog />
    </Suspense>
  );
}

/** Hosted once at the root, so Cmd-K and Settings can open it from anywhere. */
export function UseInAnotherAppDialogHost() {
  const request = useAtomValue(mcpAppDialogRequestAtom);
  if (request === null) return null;
  return (
    <Suspense fallback={null}>
      <LazyUseInAnotherAppDialog requested={request.environmentId} />
    </Suspense>
  );
}

function ProjectSettingsLoading() {
  const gt = useGT();
  return (
    <>
      <DialogHeader>
        <DialogTitle>{gt`Project settings`}</DialogTitle>
        <Skeleton className="my-1 h-4 w-32" />
        <div className="flex h-10 items-center gap-5 overflow-hidden border-b">
          {["general", "chat", "actions", "repositories", "worktrees", "access", "manage"].map(
            (tab) => (
              <Skeleton key={tab} className={tab === "access" ? "h-4 w-20" : "h-4 w-12"} />
            ),
          )}
        </div>
      </DialogHeader>
      <DialogPanel>
        <div role="status" aria-busy="true" className="divide-y rounded-2xl border bg-card/60 px-4">
          <span className="sr-only">
            <T>Loading…</T>
          </span>
          {["name", "icon", "pin"].map((field) => (
            <div key={field} className="flex h-20 items-center gap-5">
              <div className="min-w-0 flex-1 space-y-2">
                <Skeleton className="h-4 w-20" />
                <Skeleton className="h-3 w-2/3" />
              </div>
              <Skeleton shape="card" className={field === "pin" ? "h-5 w-9" : "h-8 w-1/4"} />
            </div>
          ))}
        </div>
      </DialogPanel>
    </>
  );
}

export function ProjectSettingsDialogHost() {
  const projectKey = useProjectSettingsDialog((state) => state.projectKey);
  const router = useRouter();
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- release the router subscription when the popup closes or a settings link navigates away
  useEffect(() => {
    if (projectKey === null) return;
    return router.subscribe("onResolved", ({ fromLocation, toLocation }) => {
      if (fromLocation?.pathname !== toLocation.pathname) showProjectSettings(null);
    });
  }, [router, projectKey]);
  if (projectKey === null) return null;

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) showProjectSettings(null);
      }}
    >
      <DialogPopup className="flex h-[min(84dvh,42rem)] max-w-4xl flex-col overflow-hidden">
        <Suspense fallback={<ProjectSettingsLoading />}>
          <LazyProjectSettings
            key={projectKey}
            projectKey={projectKey}
            onCloseDialog={() => showProjectSettings(null)}
          />
        </Suspense>
      </DialogPopup>
    </Dialog>
  );
}
