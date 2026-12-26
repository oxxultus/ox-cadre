import {
  ProjectMonogramText,
  sameThreadGroup,
  ProjectIconColor,
  type ProjectIconOverride,
  type ThreadGroup,
} from "@t3tools/contracts";
import { PROJECT_ICON_COLORS } from "@t3tools/shared/mobileTheme";
import { countProjectMonogramGraphemes, projectMonogram } from "@t3tools/shared/projectMonogram";
import * as Schema from "effect/Schema";
import emojiRegex from "emoji-regex";
import { msg } from "gt-i18n";
import { icons, type Icons } from "lucide";
import { searchIconNames } from "./iconSearch.ts";
import { initialProjectIconDraft } from "./state/projects.ts";
import type { EnvironmentThreadShell } from "./state/models.ts";
import { threadGroupEditTargets, threadGroupIcons, threadGroupName } from "./state/threadGroups.ts";

export const groupIconColorLabels = {
  gray: msg({ context: "colour name, project icon colour" })`Gray`,
  red: msg({ context: "colour name, project icon colour" })`Red`,
  orange: msg({ context: "colour name, project icon colour" })`Orange`,
  amber: msg({ context: "colour name, project icon colour" })`Amber`,
  yellow: msg({ context: "colour name, project icon colour" })`Yellow`,
  lime: msg({ context: "colour name, project icon colour" })`Lime`,
  green: msg({ context: "colour name, project icon colour" })`Green`,
  emerald: msg({ context: "colour name, project icon colour" })`Emerald`,
  teal: msg({ context: "colour name, project icon colour" })`Teal`,
  cyan: msg({ context: "colour name, project icon colour" })`Cyan`,
  sky: msg({ context: "colour name, project icon colour" })`Sky`,
  blue: msg({ context: "colour name, project icon colour" })`Blue`,
  indigo: msg({ context: "colour name, project icon colour" })`Indigo`,
  violet: msg({ context: "colour name, project icon colour" })`Violet`,
  purple: msg({ context: "colour name, project icon colour" })`Purple`,
  fuchsia: msg({ context: "colour name, project icon colour" })`Fuchsia`,
  pink: msg({ context: "colour name, project icon colour" })`Pink`,
  rose: msg({ context: "colour name, project icon colour" })`Rose`,
} as const;

export function threadColorOptions(selected: ProjectIconColor | null | undefined) {
  return [
    ...(selected
      ? [{ id: "thread-color:none", label: msg("Clear color"), image: "circle.slash" }]
      : []),
    ...ProjectIconColor.literals.map((color) => ({
      id: "thread-color:" + color,
      label: groupIconColorLabels[color],
      image: selected === color ? "checkmark" : "circle",
    })),
  ];
}

export function parseThreadColorAction(id: string) {
  if (id === "thread-color:none") return null;
  return ProjectIconColor.literals.find((color) => id === "thread-color:" + color);
}

const isMonogram = Schema.is(ProjectMonogramText);
const iconsByName: Icons = icons;
const suggestions = [
  "folder-code",
  "bug",
  "git-pull-request",
  "git-branch",
  "terminal",
  "code-xml",
  "list-todo",
  "calendar",
  "kanban",
  "briefcase",
  "target",
  "flag",
  "star",
  "heart",
  "rocket",
  "sparkles",
  "zap",
  "bot",
  "database",
  "server",
  "globe",
  "cloud",
  "layers",
  "blocks",
  "message-square",
  "users",
  "mail",
  "book-open",
  "palette",
  "lightbulb",
];

let iconNames: string[] | undefined;

export function groupIconNames(query: string): ReadonlyArray<string> {
  if (!query.trim()) return suggestions;
  iconNames ??= Object.keys(icons).map((name) =>
    (name.match(/[A-Z][a-z]*|[0-9]+[a-z]*/g) ?? []).join("-").toLowerCase(),
  );
  return searchIconNames(iconNames, query) ?? suggestions;
}

export function groupIconSvg(icon: Extract<ProjectIconOverride, { kind: "lucide" }>) {
  const key = icon.name
    .split("-")
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join("");
  const nodes = iconsByName[key] ?? icons.FolderCode;
  const color = PROJECT_ICON_COLORS[icon.color];
  const body = nodes
    .map(([tag, attrs]) => {
      const attributes = Object.entries(attrs)
        .map(([name, value]) => `${name}="${value}"`)
        .join(" ");
      return `<${tag} ${attributes}/>`;
    })
    .join("");
  return `<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="${color}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${body.replaceAll("currentColor", color)}</svg>`;
}

export interface IconDraft {
  originalIcon: ThreadGroup["icon"];
  mode: ProjectIconOverride["kind"];
  color: ProjectIconColor;
  iconName: string | undefined;
  emoji: string;
  letters: string;
}

export function projectIconDraft(
  name: string,
  icon: ProjectIconOverride | null | undefined,
): IconDraft {
  return { ...initialProjectIconDraft(icon, name), originalIcon: icon ?? undefined };
}

interface Draft extends IconDraft {
  id: string;
  originalName: string;
  name: string;
}

export function groupDraft(group: ThreadGroup, threads: readonly EnvironmentThreadShell[]): Draft {
  const { id, name } = group;
  const icon = group.icon ?? threadGroupIcons(threads).get(id);
  return {
    id,
    originalName: name,
    originalIcon: icon,
    name,
    mode: icon?.kind ?? "lucide",
    color: icon && icon.kind !== "emoji" ? icon.color : "blue",
    iconName: icon?.kind === "lucide" ? icon.name : undefined,
    emoji: icon?.kind === "emoji" ? icon.emoji : "",
    letters: icon?.kind === "monogram" ? icon.text : projectMonogram(name),
  };
}

export function threadGroupEdits(draft: Draft, threads: readonly EnvironmentThreadShell[]) {
  const next = editedThreadGroup(draft);
  if (!next) return [];
  const keepIcon = sameThreadGroup(next, { ...next, icon: draft.originalIcon });
  return threadGroupEditTargets(threads, draft.id).flatMap((thread) => {
    const live = thread.group!;
    const name = next.name === draft.originalName ? live.name : next.name;
    const group = { ...(keepIcon ? live : next), name };
    return sameThreadGroup(live, group) ? [] : [{ thread, group }];
  });
}

export function editedThreadGroup(draft: Draft): ThreadGroup | null {
  const name = threadGroupName(draft.name);
  if (!name) return null;
  const icon = editedIcon(draft);
  if (icon === null) return null;
  return icon ? { id: draft.id, name, icon } : { id: draft.id, name };
}

// An empty group has no override (undefined). An unfinished entry (null) cannot be saved.
export function editedIcon(draft: IconDraft): ProjectIconOverride | null | undefined {
  const { mode: kind, color, originalIcon } = draft;
  if (kind === "lucide") {
    return draft.iconName ? { kind, name: draft.iconName, color } : undefined;
  }
  if (kind === "emoji") {
    const emoji = draft.emoji.trim();
    if (originalIcon?.kind === kind && originalIcon.emoji === emoji) return originalIcon;
    return emoji.length <= 32 && emojiRegex().exec(emoji)?.[0] === emoji ? { kind, emoji } : null;
  }
  if (originalIcon?.kind === kind && originalIcon.text === draft.letters)
    return { ...originalIcon, color };
  const text = draft.letters.normalize("NFKC").trim().toUpperCase();
  return isMonogram(text) && countProjectMonogramGraphemes(text) <= 2
    ? { kind, text, color }
    : null;
}
