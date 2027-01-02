import { EnvironmentId, RuntimeRequestId, ThreadId } from "@t3tools/contracts";
import * as Option from "effect/Option";
import { Atom, AtomRegistry } from "effect/reactivity";
import { mSource } from "gt-i18n";
import { describe, expect, it } from "vite-plus/test";

import { PrimaryConnectionTarget } from "../connection/model.ts";
import type { EnvironmentConnectionPhase } from "../connection/presentation.ts";
import {
  createMobileActivityAtom,
  installMobileActivity,
  installMobileInputAlerts,
  mobileActivityCard,
  mobileActivityDeliveryAtom,
  mobileActivityTargets,
} from "./mobileAgentActivity.ts";
import { presentThreadShell } from "./models.ts";
import { v2Now, v2ThreadShell } from "./orchestrationV2TestFixtures.ts";
import type { EnvironmentShellStatus } from "./shell.ts";

describe("mobile agent activity", () => {
  it("shows outstanding questions once per environment and closes a resolved prompt", () => {
    const registry = AtomRegistry.make();
    const enabled = Atom.make(true);
    const row = (environment: string, request?: string) =>
      presentThreadShell(EnvironmentId.make(environment), {
        ...v2ThreadShell,
        pendingRuntimeRequest: request
          ? { id: RuntimeRequestId.make(request), kind: "user_input", createdAt: v2Now }
          : null,
      });
    const threads = Atom.make([row("a", "old"), row("b")]);
    let foreground = false;
    let refresh = () => {};
    const events: string[] = [];
    const stop = installMobileInputAlerts({
      registry,
      enabled,
      threads,
      resolve: mSource,
      isActive: () => foreground,
      onAppState: (fn) => {
        refresh = fn;
        return () => {};
      },
      show: ({ environmentId, message }) => {
        events.push([environmentId, message].join(":"));
        return () => {
          events.push("closed");
        };
      },
    });
    try {
      registry.set(threads, [row("a", "next"), row("b", "new")]);
      registry.set(threads, [row("a"), row("b", "new")]);
      expect(events).toEqual([]);
      foreground = true;
      refresh();
      registry.set(threads, [row("a", "new"), row("b", "new")]);
      expect(events).toEqual(["b:Needs your input"]);
      registry.set(threads, [row("a", "new"), row("b")]);
      expect(events).toEqual(["b:Needs your input", "closed", "a:Needs your input"]);
      registry.set(enabled, false);
      registry.set(enabled, true);
      refresh();
      expect(events).toEqual(["b:Needs your input", "closed", "a:Needs your input", "closed"]);
    } finally {
      stop();
      registry.dispose();
    }
  });

  it("retargets a single private card across environments and only trusts live rows after reconnect", () => {
    const first = EnvironmentId.make("a");
    const second = EnvironmentId.make("b host");
    const id = ThreadId.make("shared/id");
    const running = {
      ...v2ThreadShell,
      id,
      title: "private question",
      activityRunStatus: "running" as const,
    };
    const wait = (kind: "user_input" | "command") =>
      presentThreadShell(second, {
        ...running,
        pendingRuntimeRequest: { id: RuntimeRequestId.make("secret"), kind, createdAt: v2Now },
      });
    const worker = presentThreadShell(first, running);
    const registry = AtomRegistry.make();
    const enabled = Atom.make(true);
    const threads = Atom.make([worker, wait("user_input")]);
    const phase = Atom.family((_id: EnvironmentId) =>
      Atom.make<EnvironmentConnectionPhase>("connected"),
    );
    const status = Atom.family((_id: EnvironmentId) => Atom.make<EnvironmentShellStatus>("cached"));
    const activity = createMobileActivityAtom({
      enabled,
      threads,
      phase,
      status,
      catalog: Atom.make({
        isReady: true,
        entries: new Map(
          [first, second].map((environmentId) => [
            environmentId,
            {
              target: new PrimaryConnectionTarget({
                environmentId,
                label: "private",
                httpBaseUrl: "https://example.test",
                wsBaseUrl: "wss://example.test",
              }),
              profile: Option.none(),
              enabled: true,
            },
          ]),
        ),
      }),
    });
    const stop = registry.mount(activity);
    const read = () =>
      mobileActivityCard(registry.get(activity) ?? [], mSource, "2026-04-01T00:00:00Z");
    expect(registry.get(activity)).toBeUndefined();
    registry.set(status(first), "live");
    registry.set(status(second), "live");
    const card = read();
    expect(card?.ios.activeCount).toBe(2);
    expect(card?.ios.activities[0]?.phase).toBe("waiting_for_input");
    expect(card?.ios.activities[0]?.deepLink).toBe("/threads/b%20host/shared%2Fid");
    expect(card?.android.activity_path).toBe(card?.ios.activities[0]?.deepLink);
    expect(JSON.stringify(card)).not.toMatch(/private|secret|gpt-5/);
    registry.set(threads, [wait("command"), worker]);
    expect(read()?.android.activity_phase).toBe("waiting_for_approval");
    registry.set(threads, [
      worker,
      wait("user_input"),
      ...["c", "d", "e", "f"].map((name) => ({ ...wait("command"), id: ThreadId.make(name) })),
    ]);
    const many = read();
    expect(many?.ios.activeCount).toBe(6);
    expect(many?.ios.attentionCount).toBe(5);
    expect(many?.ios.activities).toHaveLength(3);
    expect(many?.android.activity_path).toBe("/threads/b%20host/c");
    expect(many?.android.activity_input_path).toBe("/threads/b%20host/shared%2Fid");
    expect(many?.ios.activities[2]?.deepLink).toBe(many?.android.activity_input_path);
    expect(many?.android.activity_body).toContain("Needs approval · 4");
    registry.set(phase(second), "reconnecting");
    expect(read()?.android.activity_path).toBe("/threads/a/shared%2Fid");
    registry.set(status(second), "synchronizing");
    registry.set(phase(second), "connected");
    expect(read()?.ios.activeCount).toBe(1);
    registry.set(threads, [worker, presentThreadShell(second, v2ThreadShell)]);
    registry.set(status(second), "live");
    expect(read()?.android.activity_phase).toBe("running");
    registry.set(enabled, false);
    expect(read()).toBeNull();
    registry.set(enabled, true);
    expect(read()?.ios.activeCount).toBe(1);
    registry.set(threads, [
      presentThreadShell(first, { ...running, activityRunStatus: null, status: "cancelled" }),
    ]);
    expect(read()).toBeNull();
    stop();
    registry.dispose();
  });

  it("serializes a late native start with the last stop and releases relay ownership on disconnect", async () => {
    const registry = AtomRegistry.make();
    const environmentId = EnvironmentId.make("direct");
    const targets = mobileActivityTargets(
      [presentThreadShell(environmentId, { ...v2ThreadShell, activityRunStatus: "running" })],
      new Set([environmentId]),
    );
    const activity = Atom.make<typeof targets | undefined>(targets);
    const started = Promise.withResolvers<void>();
    const release = Promise.withResolvers<void>();
    const ended = Promise.withResolvers<void>();
    const calls: string[] = [];
    const stop = installMobileActivity({
      registry,
      activity,
      resolve: mSource,
      publishes: () => false,
      isActive: () => true,
      onAppState: () => () => {},
      publish: async (card) => {
        calls.push(card?.android.activity_phase ?? "end");
        if (!card) {
          ended.resolve();
          return;
        }
        started.resolve();
        await release.promise;
      },
    });
    try {
      await started.promise;
      expect(registry.get(mobileActivityDeliveryAtom)).toBe("local");
      registry.set(activity, []);
      release.resolve();
      await ended.promise;
      expect(calls).toEqual(["running", "end"]);
      expect(registry.get(mobileActivityDeliveryAtom)).toBe("local");
      registry.set(activity, undefined);
      expect(registry.get(mobileActivityDeliveryAtom)).toBeUndefined();
    } finally {
      stop();
      registry.dispose();
    }
  });
});
