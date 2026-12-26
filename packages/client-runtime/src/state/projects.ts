import { ProjectIconColor, type ProjectIconOverride } from "@t3tools/contracts";
import { projectMonogram } from "@t3tools/shared/projectMonogram";
import {
  isExplicitRelativePath,
  isUncPath,
  isWindowsAbsolutePath,
  isWindowsDrivePath,
  normalizeProjectPathForComparison,
  normalizeProjectPathForDispatch,
} from "@t3tools/shared/path";
import type { EnvironmentProject } from "./models.ts";

export { normalizeProjectPathForComparison };

export const isWindowsPlatform = (platform: string): boolean => {
  return /^win(dows)?/i.test(platform);
};

export const collapsePosixRoot = (value: string, platform: string): string =>
  isWindowsPlatform(platform) ? value : value.replace(/^\/{2,}/, "/");

function getAbsolutePathKind(value: string): "unix" | "windows" | null {
  if (isWindowsDrivePath(value) || isUncPath(value)) {
    return "windows";
  }
  if (value.startsWith("/")) {
    return "unix";
  }
  return null;
}

export function preferredPathSeparator(value: string): "/" | "\\" {
  const absolutePathKind = getAbsolutePathKind(value);
  if (absolutePathKind === "windows") return "\\";
  if (absolutePathKind === "unix") return "/";
  return value.includes("\\") ? "\\" : "/";
}

export function hasTrailingPathSeparator(value: string): boolean {
  return (getAbsolutePathKind(value) === "unix" ? /\/$/ : /[\\/]$/).test(value);
}

export { isExplicitRelativePath as isExplicitRelativeProjectPath };

function splitPathSegments(value: string, separator: "/" | "\\"): string[] {
  return value.split(separator === "/" ? /\/+/ : /[\\/]+/).filter(Boolean);
}

function getLastPathSeparatorIndex(value: string): number {
  if (getAbsolutePathKind(value) === "unix") {
    return value.lastIndexOf("/");
  }
  return Math.max(value.lastIndexOf("/"), value.lastIndexOf("\\"));
}

function splitAbsolutePath(value: string): {
  root: string;
  separator: "/" | "\\";
  segments: string[];
} | null {
  if (isWindowsDrivePath(value)) {
    const root = `${value.slice(0, 2)}\\`;
    const segments = splitPathSegments(value.slice(root.length), "\\");
    return { root, separator: "\\", segments };
  }
  if (isUncPath(value) || /^\/\/(?!\/)/.test(value)) {
    const separator = isUncPath(value) ? "\\" : "/";
    const [server, share, ...segments] = splitPathSegments(value, separator);
    if (!server || !share) return null;
    return {
      root: `${separator}${separator}${server}${separator}${share}${separator}`,
      separator,
      segments,
    };
  }
  if (value.startsWith("/")) {
    return {
      root: "/",
      separator: "/",
      segments: splitPathSegments(value.slice(1), "/"),
    };
  }
  return null;
}

export function isFilesystemBrowseQuery(value: string, platform = ""): boolean {
  const allowWindowsPaths = isWindowsPlatform(platform);
  return (
    value.startsWith("./") ||
    value.startsWith("../") ||
    value.startsWith(".\\") ||
    value.startsWith("..\\") ||
    value.startsWith("/") ||
    value.startsWith("~/") ||
    (allowWindowsPaths && isWindowsAbsolutePath(value))
  );
}

export function isUnsupportedWindowsProjectPath(value: string, platform: string): boolean {
  return isWindowsAbsolutePath(value) && !isWindowsPlatform(platform);
}

export function resolveProjectPathForDispatch(
  value: string,
  cwd: string | null | undefined,
  platform: string,
): string {
  const trimmedValue = collapsePosixRoot(value.trim(), platform);
  const relativeTo = isExplicitRelativePath(trimmedValue) ? cwd : null;
  // The destination server expands `~/`, so it is a root of its own, and `..` cannot leave it here.
  const base =
    !relativeTo && trimmedValue.startsWith("~/")
      ? {
          root: "~/",
          separator: "/" as const,
          segments: splitPathSegments(trimmedValue.slice(2), "/"),
        }
      : splitAbsolutePath(normalizeProjectPathForDispatch(relativeTo || trimmedValue));
  if (!base) {
    return normalizeProjectPathForDispatch(trimmedValue);
  }
  const segments = relativeTo
    ? [...base.segments, ...splitPathSegments(trimmedValue, base.separator)]
    : base.segments;
  if (!relativeTo && !segments.some((segment) => segment === "." || segment === "..")) {
    return normalizeProjectPathForDispatch(trimmedValue);
  }

  const nextSegments: string[] = [];
  for (const segment of segments) {
    if (segment === ".") continue;
    if (segment === "..") {
      // `~/..` is the home folder's parent, which the server resolves; keep it.
      const last = nextSegments.at(-1);
      if (base.root === "~/" && (last === undefined || last === "..")) nextSegments.push(segment);
      else nextSegments.pop();
      continue;
    }
    nextSegments.push(segment);
  }

  return normalizeProjectPathForDispatch(`${base.root}${nextSegments.join(base.separator)}`);
}

/**
 * A folder picked in a native dialog is a physical path, so trimming it can name its sibling.
 * Project roots are stored trimmed, so POSIX paths ending in whitespace cannot be added as picked.
 * Windows file names cannot end in whitespace, so a picked Windows path keeps its usual handling.
 */
export function isUnrepresentablePickedProjectPath(value: string, platform: string): boolean {
  if (isWindowsPlatform(platform)) return false;
  // Some pickers append a separator: `/srv/demo /` still ends at a folder named `demo `.
  const path = value.replace(/\/+$/, "");
  return path !== path.trim();
}

export function findProjectByPath<T extends { workspaceRoot?: string; cwd?: string }>(
  projects: ReadonlyArray<T>,
  candidatePath: string,
): T | undefined {
  const normalizedCandidate = normalizeProjectPathForComparison(candidatePath);
  if (normalizedCandidate.length === 0) {
    return undefined;
  }
  return projects.find((project) => {
    const cwd = project.workspaceRoot ?? project.cwd;
    return cwd ? normalizeProjectPathForComparison(cwd) === normalizedCandidate : false;
  });
}

export function isScratchProject(
  project: { readonly workspaceRoot: string; readonly isScratch?: true },
  scratchWorkspaceRoot: string | null | undefined,
): boolean {
  return (
    project.isScratch === true ||
    (scratchWorkspaceRoot != null &&
      findProjectByPath([project], scratchWorkspaceRoot) !== undefined)
  );
}

export function projectMonogramColor(projectName: string): ProjectIconColor {
  // Same mapping as en-US, but Hermes on Android routes the locale-aware call through Java (~5 ms each).
  const seed = projectName.normalize("NFKC").trim().toLowerCase() || "project";
  let index = 0;
  for (const glyph of seed) {
    index = (index * 31 + (glyph.codePointAt(0) ?? 0)) % ProjectIconColor.literals.length;
  }
  return ProjectIconColor.literals[index] ?? "blue";
}

export interface ProjectIconDraft {
  readonly mode: ProjectIconOverride["kind"];
  readonly iconName: string;
  readonly color: ProjectIconColor;
  readonly letters: string;
  readonly emoji: string;
}

export function initialProjectIconDraft(
  current: ProjectIconOverride | null | undefined,
  name: string,
): ProjectIconDraft {
  return {
    mode: current?.kind ?? "lucide",
    iconName: current?.kind === "lucide" ? current.name : "folder-code",
    color: current && current.kind !== "emoji" ? current.color : projectMonogramColor(name),
    letters: current?.kind === "monogram" ? current.text : projectMonogram(name),
    emoji: current?.kind === "emoji" ? current.emoji : "💻",
  };
}

const SCRATCH_PROJECT_ICON = {
  kind: "lucide",
  name: "message-square-dashed",
  color: "gray",
} as const satisfies ProjectIconOverride;

export function projectIconUpdate(
  project: Pick<EnvironmentProject, "isScratch">,
  icon: ProjectIconOverride | null,
) {
  return {
    faviconPath: null,
    projectIcon: icon ?? (project.isScratch ? SCRATCH_PROJECT_ICON : null),
  };
}

export function hasDefaultProjectIcon(
  project: Pick<EnvironmentProject, "isScratch" | "faviconPath" | "projectIcon">,
): boolean {
  if (project.faviconPath != null) return false;
  const icon = project.projectIcon ?? null;
  if (!project.isScratch) return icon === null;
  return (
    icon?.kind === "lucide" &&
    icon.name === SCRATCH_PROJECT_ICON.name &&
    icon.color === SCRATCH_PROJECT_ICON.color
  );
}

export function inferProjectTitleFromPath(value: string): string {
  const normalized = normalizeProjectPathForDispatch(value);
  const absolutePath = splitAbsolutePath(normalized);
  if (absolutePath) {
    // A `//server/share` or `\\server\share` root has no segments of its own but is still named after its share.
    const rootName =
      absolutePath.separator === "/" || isUncPath(normalized)
        ? splitPathSegments(absolutePath.root, absolutePath.separator).findLast(Boolean)
        : undefined;
    return absolutePath.segments.findLast(Boolean) ?? rootName ?? normalized;
  }
  const segments = normalized.split(/[/\\]/);
  return segments.findLast(Boolean) ?? normalized;
}

export function appendBrowsePathSegment(currentPath: string, segment: string): string {
  const separator = preferredPathSeparator(currentPath);
  return `${getBrowseDirectoryPath(currentPath)}${segment}${separator}`;
}

export function getBrowseLeafPathSegment(currentPath: string): string {
  const lastSeparatorIndex = getLastPathSeparatorIndex(currentPath);
  return currentPath.slice(lastSeparatorIndex + 1);
}

export function getBrowseDirectoryPath(currentPath: string): string {
  if (hasTrailingPathSeparator(currentPath)) {
    return currentPath;
  }
  const lastSeparatorIndex = getLastPathSeparatorIndex(currentPath);
  return lastSeparatorIndex < 0 ? currentPath : currentPath.slice(0, lastSeparatorIndex + 1);
}

export function ensureBrowseDirectoryPath(currentPath: string): string {
  const trimmed = currentPath.trim();
  if (trimmed.length === 0 || hasTrailingPathSeparator(trimmed)) {
    return trimmed;
  }
  return `${trimmed}${preferredPathSeparator(trimmed)}`;
}

export function getBrowseParentPath(currentPath: string): string | null {
  const trimmed = normalizeProjectPathForDispatch(currentPath);
  const absolutePath = splitAbsolutePath(trimmed);
  if (absolutePath) {
    if (absolutePath.segments.length === 0) return null;
    if (absolutePath.segments.length === 1) return absolutePath.root;
    const parentSegments = absolutePath.segments.slice(0, -1).join(absolutePath.separator);
    return `${absolutePath.root}${parentSegments}${absolutePath.separator}`;
  }

  const separator = preferredPathSeparator(currentPath);
  const lastSeparatorIndex = getLastPathSeparatorIndex(trimmed);
  if (lastSeparatorIndex < 0) return null;
  if (lastSeparatorIndex === 2 && /^[a-zA-Z]:/.test(trimmed)) {
    return `${trimmed.slice(0, 2)}${separator}`;
  }
  return trimmed.slice(0, lastSeparatorIndex + 1);
}

export function canNavigateUp(currentPath: string): boolean {
  return hasTrailingPathSeparator(currentPath) && getBrowseParentPath(currentPath) !== null;
}

export * from "./projectCommands.ts";
export * from "./projectEntities.ts";
export * from "./projectRemoval.ts";
export * from "./projectTrackedFolders.ts";
