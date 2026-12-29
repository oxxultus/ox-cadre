import { describe, expect, it } from "@effect/vitest";

import {
  DEFAULT_NAVIGATION_TAB_CAPACITY,
  enabledNavigationTabs,
  NAVIGATION_TAB_ORDER,
  overflowNavigationTabs,
  resolveHiddenNavigationTabs,
  resolveNavigationTabOrder,
  toggleNavigationTabVisibility,
  visibleNavigationTabs,
} from "./navigationTabs.ts";

describe("navigationTabs", () => {
  it("shares a single tab for issues and pull requests", () => {
    expect(resolveNavigationTabOrder(undefined)).toEqual(NAVIGATION_TAB_ORDER);
    expect(visibleNavigationTabs(undefined, undefined, DEFAULT_NAVIGATION_TAB_CAPACITY)).toEqual([
      "threads",
      "pullRequests",
      "usage",
    ]);
    expect(overflowNavigationTabs(undefined, undefined, DEFAULT_NAVIGATION_TAB_CAPACITY)).toEqual(
      [],
    );
  });

  it("completes partial or unknown saved orders without duplicates", () => {
    expect(resolveNavigationTabOrder(["issues", "unknown", "threads", "threads"])).toEqual([
      "threads",
      "pullRequests",
      "usage",
    ]);
  });

  it("toggles visibility and promotes overflow tabs into the bar", () => {
    const hidden = toggleNavigationTabVisibility([], "usage");
    expect(resolveHiddenNavigationTabs(hidden)).toEqual(["usage"]);
    expect(enabledNavigationTabs(NAVIGATION_TAB_ORDER, hidden)).toEqual([
      "threads",
      "pullRequests",
    ]);
    expect(visibleNavigationTabs(NAVIGATION_TAB_ORDER, hidden)).toEqual([
      "threads",
      "pullRequests",
    ]);
    expect(overflowNavigationTabs(NAVIGATION_TAB_ORDER, hidden)).toEqual([]);
    expect(toggleNavigationTabVisibility(hidden, "usage")).toEqual([]);
  });
});
