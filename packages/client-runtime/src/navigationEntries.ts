import { msg } from "gt-i18n";

export const OPTIONAL_NAVIGATION_ENTRIES = ["pullRequests", "issues", "usage"] as const;

export const NAVIGATION_ENTRY_LABELS = {
  pullRequests: msg("Issues & PRs"),
  usage: msg("Usage"),
};

export const SIDEBAR_ENTRIES = ["pullRequests", "usage"] as const;
type Entry = (typeof OPTIONAL_NAVIGATION_ENTRIES)[number];

export function isSidebarEntryHidden(
  hidden: readonly Entry[],
  entry: (typeof SIDEBAR_ENTRIES)[number],
) {
  return hidden.includes(entry) && (entry !== "pullRequests" || hidden.includes("issues"));
}

export function setSidebarEntryVisible(
  hidden: readonly Entry[],
  entry: (typeof SIDEBAR_ENTRIES)[number],
  visible: boolean,
) {
  const group: readonly Entry[] = entry === "pullRequests" ? ["pullRequests", "issues"] : [entry];
  const next = hidden.filter((value) => !group.includes(value));
  return visible ? next : [...next, ...group];
}
