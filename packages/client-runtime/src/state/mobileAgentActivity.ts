import type { EnvironmentId, ThreadId } from "@t3tools/contracts";
import * as DateTime from "effect/DateTime";
import { Atom, type AtomRegistry } from "effect/reactivity";
import { msg, type M } from "gt-i18n";
import type { EnvironmentConnectionPhase } from "../connection/index.ts";
import { enabledEnvironmentIds, type EnvironmentCatalogState } from "./connections.ts";
import type { EnvironmentShellStatus } from "./environmentShells.ts";
import { threadFollowsConnection, type EnvironmentThreadShell } from "./models.ts";
import { THREAD_STATUS_TEXT } from "./threadActivityAnnouncement.ts";
import { threadKey } from "./entities.ts";
import { resolveThreadRequest } from "./threadStatus.ts";

export interface MobileInputAlert {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  readonly title: string;
  readonly message: string;
  readonly action: string;
}

export function installMobileInputAlerts(input: {
  readonly registry: AtomRegistry.AtomRegistry;
  readonly threads: Atom.Atom<ReadonlyArray<EnvironmentThreadShell>>;
  readonly enabled: Atom.Atom<boolean>;
  readonly isActive: () => boolean;
  readonly onAppState: (refresh: () => void) => () => void;
  readonly resolve: M;
  readonly show: (alert: MobileInputAlert, dismiss: () => void) => () => void;
}) {
  let previous = new Map<string, string | null>();
  const pending = new Map<string, MobileInputAlert>();
  let active: { key: string; close: () => void } | undefined;
  function close() {
    const current = active;
    active = undefined;
    current?.close();
  }
  function display() {
    if (active || !input.isActive()) return;
    const next = pending.entries().next().value;
    if (!next) return;
    const [key, alert] = next;
    pending.delete(key);
    const dismiss = () => {
      if (active?.close !== dispose) return;
      close();
      display();
    };
    const dispose = () => {
      clearTimeout(timer);
      hide();
    };
    const hide = input.show(alert, dismiss);
    // oxlint-disable-next-line effecttsgo/global-timers -- The foreground toast owns this one-shot dismissal until it closes.
    const timer = setTimeout(dismiss, 10000);
    active = { key, close: dispose };
  }
  function refresh() {
    const enabled = input.registry.get(input.enabled);
    const current = new Map<string, string | null>();
    if (enabled) {
      for (const thread of input.registry.get(input.threads)) {
        if (thread.archivedAt !== null || thread.deletedAt !== null) continue;
        const ref = { environmentId: thread.environmentId, threadId: thread.id };
        const key = threadKey(ref);
        const request = resolveThreadRequest(thread);
        const id =
          request &&
          request +
            ":" +
            (thread.source.pendingRuntimeRequest?.id ?? thread.latestRun?.runId ?? "");
        current.set(key, id);
        if (id === previous.get(key)) continue;
        pending.delete(key);
        if (request && previous.has(key)) {
          pending.set(key, {
            ...ref,
            title: thread.title,
            message: input.resolve(
              request === "approval" ? THREAD_STATUS_TEXT.approval : THREAD_STATUS_TEXT.input,
            ),
            action: input.resolve(msg("Open thread")),
          });
        }
      }
    }
    for (const key of pending.keys()) if (!current.has(key)) pending.delete(key);
    if (active && current.get(active.key) !== previous.get(active.key)) close();
    previous = current;
    display();
  }
  const stopEnabled = input.registry.subscribe(input.enabled, refresh);
  const stopThreads = input.registry.subscribe(input.threads, refresh, { immediate: true });
  const stopState = input.onAppState(refresh);
  return () => {
    stopState();
    stopEnabled();
    stopThreads();
    pending.clear();
    close();
  };
}

type Phase = "starting" | "running" | "waiting_for_approval" | "waiting_for_input";
interface ActivityTarget {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  readonly phase: Phase;
}

const order = { waiting_for_approval: 0, waiting_for_input: 1, running: 2, starting: 3 };

export function mobileActivityTargets(
  threads: ReadonlyArray<EnvironmentThreadShell>,
  live: ReadonlySet<EnvironmentId>,
) {
  const targets: ActivityTarget[] = [];
  for (const thread of threads) {
    if (!live.has(thread.environmentId) || thread.archivedAt !== null || thread.deletedAt !== null)
      continue;
    const request = resolveThreadRequest(thread);
    let phase: Phase;
    if (request === "approval") phase = "waiting_for_approval";
    else if (request === "input" || request === "action") phase = "waiting_for_input";
    else if (thread.runtime?.status === "starting" || thread.runtime?.status === "preparing")
      phase = "starting";
    else if (
      thread.remoteWorking ||
      (threadFollowsConnection(thread) && thread.runtime?.status !== "queued")
    )
      phase = "running";
    else continue;
    targets.push({ environmentId: thread.environmentId, threadId: thread.id, phase });
  }
  // ActivityKit and Android both open the first row. Streaming timestamps must not move that target.
  return targets.sort(
    (a, b) =>
      order[a.phase] - order[b.phase] ||
      a.environmentId.localeCompare(b.environmentId) ||
      a.threadId.localeCompare(b.threadId),
  );
}

export function createMobileActivityAtom(input: {
  readonly enabled: Atom.Atom<boolean | undefined>;
  readonly catalog: Atom.Atom<EnvironmentCatalogState>;
  readonly threads: Atom.Atom<ReadonlyArray<EnvironmentThreadShell>>;
  readonly phase: (id: EnvironmentId) => Atom.Atom<EnvironmentConnectionPhase | undefined>;
  readonly status: (id: EnvironmentId) => Atom.Atom<EnvironmentShellStatus>;
}) {
  const activity = Atom.make((get) => {
    const enabled = get(input.enabled);
    if (enabled === undefined) return undefined;
    if (!enabled) return null;
    const catalog = get(input.catalog);
    if (!catalog.isReady) return undefined;
    const live = new Set<EnvironmentId>();
    let hasEnvironments = false;
    for (const id of enabledEnvironmentIds(catalog)) {
      if (get(input.phase(id)) === "connected" && get(input.status(id)) === "live") live.add(id);
      hasEnvironments = true;
    }
    // No live shell yet is different from an authoritative empty list.
    if (hasEnvironments && !live.size) return undefined;
    return mobileActivityTargets(get(input.threads), live);
  });
  return Atom.withEquality(
    activity,
    (a, b) =>
      a === b ||
      (a != null &&
        b != null &&
        a.length === b.length &&
        a.every(
          (row, i) =>
            row.phase === b[i]?.phase &&
            row.environmentId === b[i]?.environmentId &&
            row.threadId === b[i]?.threadId,
        )),
  ).pipe(Atom.withLabel("mobile:agent-activity"));
}

export function mobileActivityCard(
  targets: ReadonlyArray<ActivityTarget>,
  resolve: M,
  updatedAt: string,
) {
  const labels = {
    starting: resolve(msg({ context: "agent status" })`Connecting`),
    running: resolve(THREAD_STATUS_TEXT.working),
    waiting_for_input: resolve(THREAD_STATUS_TEXT.input),
    waiting_for_approval: resolve(THREAD_STATUS_TEXT.approval),
  };
  const activeCount = targets.length;
  const attentionCount = targets.filter(
    (row) => row.phase === "waiting_for_approval" || row.phase === "waiting_for_input",
  ).length;
  // Bound the ActivityKit payload, keeping a question visible even behind many approvals.
  const visible = targets.slice(0, 3);
  const question = targets.find((row) => row.phase === "waiting_for_input");
  if (question && !visible.includes(question)) visible[2] = question;
  // Keep user text, workspace names and model details off the Lock Screen. The link is routing data only.
  const activities = visible.map(({ environmentId, threadId, phase }, index) => ({
    environmentId,
    threadId,
    phase,
    updatedAt,
    status: labels[phase],
    deepLink: `/threads/${encodeURIComponent(environmentId)}/${encodeURIComponent(threadId)}`,
    threadTitle: activeCount > 1 ? `Cadre · ${index + 1}` : "Cadre",
    projectTitle: "",
    modelTitle: "",
  }));
  const first = activities[0];
  if (!first) return null;
  const input =
    first.phase === "waiting_for_approval"
      ? activities.find((row) => row.phase === "waiting_for_input")
      : undefined;
  const android = {
    activity_title: first.status,
    activity_body:
      activeCount === 1
        ? resolve(msg("Open thread"))
        : (Object.keys(order) as Phase[])
            .flatMap((phase) => {
              const count = targets.filter((target) => target.phase === phase).length;
              return count ? [`${labels[phase]} · ${count}`] : [];
            })
            .join("\n"),
    activity_phase: first.phase,
    activity_path: first.deepLink,
    activity_active_count: String(activeCount),
    activity_open: input ? first.status : resolve(msg("Open thread")),
    ...(input ? { activity_input: input.status, activity_input_path: input.deepLink } : {}),
    activity_dismiss: resolve(msg("Dismiss")),
  };
  return {
    android,
    ios: {
      title: "Cadre",
      subtitle: first.status,
      activeCount,
      attentionCount,
      updatedAt,
      activities,
    },
  };
}

export type MobileActivityCard = ReturnType<typeof mobileActivityCard>;
export const MOBILE_ACTIVITY_LIFETIME = 10 * 60_000;

// While the shell owns the card, a slower relay snapshot cannot start a second or already-ended run.
export const mobileActivityDeliveryAtom = Atom.make<"local" | "relay" | undefined>(undefined).pipe(
  Atom.keepAlive,
);

export function installMobileActivity(input: {
  readonly registry: AtomRegistry.AtomRegistry;
  readonly activity: Atom.Atom<ReadonlyArray<ActivityTarget> | null | undefined>;
  readonly publishes: (id: EnvironmentId) => boolean;
  readonly resolve: M;
  readonly isActive: () => boolean;
  readonly onAppState: (refresh: () => void) => () => void;
  readonly publish: (card: MobileActivityCard) => Promise<void>;
}) {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let generation = 0;
  let queue = Promise.resolve();
  let published = false;
  const refresh = () => {
    clearTimeout(timer);
    const current = ++generation;
    const targets = input.registry.get(input.activity);
    input.registry.set(
      mobileActivityDeliveryAtom,
      targets === undefined
        ? undefined
        : targets?.some((row) => input.publishes(row.environmentId))
          ? "relay"
          : "local",
    );
    if (targets === undefined || (targets?.length && !input.isActive() && !published)) return;
    if (targets?.length && input.isActive()) {
      // oxlint-disable-next-line effecttsgo/global-timers -- Refresh the native expiry only while the app owns a foreground subscription.
      timer = setTimeout(refresh, MOBILE_ACTIVITY_LIFETIME / 2);
    }
    // Native starts and ends are asynchronous. A late start must never survive a stop or create a second card.
    queue = queue
      .then(async () => {
        if (generation !== current) return;
        const card =
          targets &&
          mobileActivityCard(targets, input.resolve, DateTime.formatIso(DateTime.nowUnsafe()));
        await input.publish(card);
        published = card !== null;
      })
      .catch(() => {
        // Notification access and Live Activities can be revoked at any time.
      });
  };
  const stop = input.registry.subscribe(input.activity, refresh, { immediate: true });
  const stopAppState = input.onAppState(() => {
    if (input.isActive()) refresh();
    else clearTimeout(timer);
  });
  return () => {
    generation++;
    stop();
    stopAppState();
    input.registry.set(mobileActivityDeliveryAtom, undefined);
    clearTimeout(timer);
  };
}
