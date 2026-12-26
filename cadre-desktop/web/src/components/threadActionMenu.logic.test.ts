import { describe, expect, it } from "vite-plus/test";

import type { ContextMenuItem } from "@t3tools/contracts";

import {
  buildSidebarThreadMenuItems,
  buildThreadActionMenuItems,
  type ThreadActionMenuState,
} from "./threadActionMenu.logic";

const baseState: ThreadActionMenuState = {
  canOperate: true,
  branch: null,
  isPinned: false,
  isSettled: false,
  autoSettleEnabled: true,
  isSnoozed: false,
  canSnoozeNow: true,
  isRegeneratingTitle: false,
  isRunning: false,
  hasCompletedRun: true,
  supports: {
    settlement: true,
    autoSettleOptOut: true,
    snooze: true,
    pinning: true,
    titleRegeneration: true,
  },
  snoozePresets: [
    { id: "hour", label: "In 1 hour", whenLabel: "3:00 PM", snoozedUntil: "2026-08-07T15:00:00Z" },
  ],
};

describe("buildThreadActionMenuItems", () => {
  it.each([false, true])(
    "disables both lifecycle directions without permission (reversed: %s)",
    (reversed) => {
      const items = buildThreadActionMenuItems({
        ...baseState,
        canOperate: false,
        isPinned: reversed,
        isSettled: reversed,
        isSnoozed: reversed,
      });
      const expected = reversed
        ? ["unpin", "unsnooze", "rename", "regenerate-title", "auto-settle", "archive", "delete"]
        : ["pin", "snooze", "rename", "regenerate-title", "auto-settle", "archive", "delete"];
      expect(items.filter(({ id }) => id === "archive")).toHaveLength(1);
      expect(items.some(({ id }) => /^(un)?settle$/.test(id))).toBe(false);
      expect(items.filter((item) => item.disabled).map((item) => item.id)).toEqual(expected);
      expect(
        items.find((item) => item.id === "snooze")?.children?.every((child) => child.disabled) ??
          true,
      ).toBe(true);
    },
  );

  it("disables archive, moving and turning into a project while the thread is running", () => {
    const items = buildThreadActionMenuItems({
      ...baseState,
      isRunning: true,
      canTurnIntoProject: true,
      canContinueElsewhere: true,
    });
    expect(items.find((item) => item.id === "archive")?.disabled).toBe(true);
    expect(items.find((item) => item.id === "turn-into-project")?.disabled).toBe(true);
    expect(items.find((item) => item.id === "continue-elsewhere")?.disabled).toBe(true);
  });
});

describe("buildSidebarThreadMenuItems", () => {
  it("keeps guest sharing, copying and triage open to read-only clients", () => {
    const items = buildSidebarThreadMenuItems({
      ...baseState,
      canOperate: false,
      canTriage: true,
      branch: "main",
      canShareWithGuest: true,
      canContinueElsewhere: true,
      canMoveWorkspace: true,
      confirmsDelete: true,
    });
    const disabled = (list: ReadonlyArray<ContextMenuItem>): string[] =>
      list.flatMap((item) => [
        ...(item.disabled ? [item.id] : []),
        ...disabled(item.children ?? []),
      ]);
    const more = (list: typeof items) => list.find(({ id }) => id === "more")?.children ?? [];
    expect(more(items).some(({ id }) => id === "thread-color")).toBe(false);
    const editable = buildSidebarThreadMenuItems({ ...baseState, confirmsDelete: true });
    expect(editable.length).toBeLessThanOrEqual(7);
    expect(more(editable).some(({ id }) => id === "thread-color")).toBe(true);
    expect(more(editable).at(-1)).toMatchObject({ id: "delete", destructive: true });
    expect(editable.find(({ id }) => id === "copy")?.children?.[0]?.id).toBe("copy-thread");
    expect(disabled(items)).toEqual([
      "pin",
      "rename",
      "regenerate-title",
      "move-workspace",
      "continue-elsewhere",
      "delete",
      "archive",
    ]);
  });
});
