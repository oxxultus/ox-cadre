import * as Schema from "effect/Schema";
import type { ScopedProjectRef } from "@t3tools/contracts";

export const ProjectSections = Schema.Array(
  Schema.Struct({
    id: Schema.String,
    name: Schema.String,
    collapsed: Schema.Boolean,
    projects: Schema.Array(Schema.String),
  }),
);
export const isProjectSections = Schema.is(ProjectSections);
export type ProjectSections = typeof ProjectSections.Type;
export type ProjectSection = ProjectSections[number];

export function sectionProjectKeys(refs: readonly ScopedProjectRef[]) {
  return refs.map((ref) => JSON.stringify([ref.environmentId, ref.projectId]));
}

export function sectionMembership(sections: ProjectSections) {
  return new Map(
    sections.flatMap((section) => section.projects.map((key) => [key, section] as const)),
  );
}

export function projectSectionFor(
  membership: ReadonlyMap<string, ProjectSection>,
  refs: readonly ScopedProjectRef[],
) {
  for (const key of sectionProjectKeys(refs)) {
    const section = membership.get(key);
    if (section) return section;
  }
  return null;
}

export function partitionProjects<T>(
  sections: ProjectSections,
  projects: readonly T[],
  refs: (project: T) => readonly ScopedProjectRef[],
  projectsCollapsed = false,
) {
  if (projectsCollapsed) return [{ section: null, projects: [] as T[] }];
  const membership = sectionMembership(sections);
  const categories = new Map<string | null, T[]>();
  categories.set(null, []);
  for (const section of sections) categories.set(section.id, []);
  for (const project of projects) {
    const section = projectSectionFor(membership, refs(project));
    categories.get(section?.id ?? null)?.push(project);
  }
  return [null, ...sections].map((section) => ({
    section,
    projects: categories.get(section?.id ?? null) ?? [],
  }));
}

export function moveSectionProjects(
  sections: ProjectSections,
  keys: readonly string[],
  destination: string | null,
): ProjectSections {
  if (destination !== null && !sections.some((s) => s.id === destination)) return sections;
  const moving = new Set(keys);
  return sections.map((s) => {
    if (s.id === destination) return { ...s, projects: [...new Set([...s.projects, ...moving])] };
    return s.projects.some((k) => moving.has(k))
      ? { ...s, projects: s.projects.filter((k) => !moving.has(k)) }
      : s;
  });
}

export function isSectionNameAvailable(sections: ProjectSections, id: string | null, name: string) {
  const normalized = name.trim().normalize().toLowerCase();
  return (
    normalized.length > 0 &&
    !sections.some((s) => s.id !== id && s.name.normalize().toLowerCase() === normalized)
  );
}

export function saveProjectSection(
  sections: ProjectSections,
  id: string | null,
  name: string,
  selection: ReadonlySet<string>,
): ProjectSections {
  if (!isSectionNameAvailable(sections, id, name)) return sections;
  const projects = [...selection];
  const rest = moveSectionProjects(sections, projects, null);
  if (id === null) {
    const next = String(1 + Math.max(0, ...sections.map((s) => Number(s.id) || 0)));
    return [...rest, { id: next, name: name.trim(), projects, collapsed: false }];
  }
  if (!sections.some((s) => s.id === id)) return sections;
  return rest.map((s) => (s.id === id ? { ...s, name: name.trim(), projects } : s));
}

export function toggleProjectSection(sections: ProjectSections, id: string): ProjectSections {
  return sections.map((s) => (s.id === id ? { ...s, collapsed: !s.collapsed } : s));
}

export function toggleSectionSelection(
  selected: ReadonlySet<string>,
  keys: readonly string[],
  checked: boolean,
) {
  const next = new Set(selected);
  for (const key of keys) {
    if (checked) next.add(key);
    else next.delete(key);
  }
  return next;
}
