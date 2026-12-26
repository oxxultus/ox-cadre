import { resolveProviderInstanceDisplayName } from "./state/providerInstanceDisplay.ts";
import type {
  ExtensionCandidate,
  ExtensionPackage,
  ExtensionInspection,
  ExtensionReply,
  ExtensionRequest,
  ServerProvider,
} from "@t3tools/contracts";
import { msg, type M } from "gt-i18n";
export const extensionCatalog = [
  ["Frontend design", "anthropics/skills/tree/main/skills/frontend-design"],
  ["Brand guidelines", "anthropics/skills/tree/main/skills/brand-guidelines"],
  ["Document co-authoring", "anthropics/skills/tree/main/skills/doc-coauthoring"],
  ["Figma", "openai/skills/tree/main/skills/.curated/figma"],
  ["PDF", "openai/skills/tree/main/skills/.curated/pdf"],
] as const;

export function needsExtensionApproval(
  scan: ExtensionInspection,
  review: ExtensionReply["review"],
) {
  return (
    scan.entry.findings.some((row) => row.level === "block") ||
    review?.risk === "block" ||
    scan.previous?.approvedDigest === scan.entry.digest
  );
}

export function extensionInstallRequest(
  scan: ExtensionInspection,
  approveRisk: boolean,
): ExtensionRequest {
  return {
    action: "install",
    token: scan.token,
    consent: true,
    ...(approveRisk ? { approvedDigest: scan.entry.digest } : {}),
  };
}

export function reviewModels(providers: readonly ServerProvider[]) {
  return providers
    .filter(
      (p) =>
        p.enabled &&
        p.installed &&
        p.auth.status !== "unauthenticated" &&
        (p.driver === "codex" || p.driver === "claudeAgent"),
    )
    .flatMap((p) =>
      p.models.map((m) => ({
        value: JSON.stringify([p.instanceId, m.slug]),
        agent: p.instanceId,
        model: m.slug,
        label: resolveProviderInstanceDisplayName(p) + " · " + m.name,
      })),
    );
}
export function extensionFindings(m: M): Record<string, string> {
  return {
    credentials: m(msg("Reads credentials or environment variables")),
    network: m(msg("Network access")),
    command: m(msg("Command execution or install script")),
    outside: m(msg("Access outside the project")),
    encoded: m(msg("Encoded or hidden instructions")),
    pipe: m(msg("Downloads and executes code")),
    persist: m(msg("Persistence or sensitive system access")),
    inject: m(msg("Possible prompt injection")),
    secret: m(msg("Private key or credential file")),
    binary: m(msg("Uninspectable binary")),
    exfiltration: m(msg("Credential access combined with outbound traffic")),
    script: m(msg("Executable script included")),
    hooks: m(msg("Hooks are present and will not be activated")),
    linked: m(msg("Provider-managed files must remain unchanged")),
    http: m(msg("External MCP endpoint")),
    stdio: m(msg("Runs a local MCP process with your account permissions")),
    unsupported: m(msg("Unsupported MCP command, credentials or endpoint")),
    empty: m(msg("No supported skills or MCP servers")),
    limit: m(msg("Too many findings to review")),
  };
}

export function extensionErrorMessage(error: unknown, m: M) {
  const message = error instanceof Error ? error.message : typeof error === "string" ? error : "";
  switch (message) {
    case "Extension exceeds size limit":
      return m(msg("This package exceeds the inspection size limit."));
    case "Too many entries":
      return m(msg("This package contains too many files."));
    case "Invalid or duplicate skill":
      return m(msg("Invalid or duplicate skill name or unsupported SKILL.md size."));
    case "SKILL.md requires a name":
      return m(msg("The skill needs a name in SKILL.md."));
    case "Invalid Cadre plugin manifest":
      return m(msg("Check the name, version and description in .cadre-plugin/plugin.json."));
    case "Choose the matching skill or Cadre plugin folder":
      return m(
        msg(
          "Choose a SKILL.md folder for a skill or a .cadre-plugin/plugin.json package for a plugin.",
        ),
      );
    case "Conflicting MCP server name":
      return m(msg("Another tool uses this MCP name. Unassign it first."));
    case "Refresh the MCP list":
      return m(msg("The server changed. Refresh the list and review it again."));
    case "Install plugins through the provider":
      return m(
        msg(
          "Install plugins in your provider. For a standalone skill, choose its SKILL.md folder.",
        ),
      );
    case "No supported skills or MCP servers":
      return m(msg("No compatible skills or MCP servers to share. Check the original provider."));
    case "Invalid folder or symbolic link":
    case "Links and special files are not allowed":
    case "Hard links are not allowed":
      return m(msg("Links and special files cannot be imported."));
    case "Extension library is full":
      return m(msg("The extension library is full. Remove unused items and try again."));
    case "Stale review":
    case "Files changed. Inspect the extension again.":
      return m(msg("Files changed. Inspect this item again."));
    case "Extension management requires full project and provider permissions":
      return m(
        msg("Managing extensions requires project, file, settings and provider permissions."),
      );
    default:
      return !message || message.includes('"_tag": "AgentToolsListError"')
        ? m(msg("Could not complete the request."))
        : message;
  }
}

export type ImportResult = { candidate: ExtensionCandidate } & (
  | { status: "failed"; error: string }
  | { status: "ready" | "blocked" | "installed"; entry: ExtensionPackage }
);

export function hasExtensionTools(item: ExtensionPackage) {
  return item.skills.length > 0 || item.servers.length > 0;
}

export function pluginLibrary(
  items: readonly ExtensionPackage[],
  catalog: ExtensionReply["providerPlugins"],
) {
  const plugins = items.filter((entry) => entry.kind === "plugin");
  const bySource = new Map(plugins.map((entry) => [entry.source, entry]));
  const rows = (catalog ?? []).map((plugin) => {
    const entry = bySource.get(plugin.source);
    bySource.delete(plugin.source);
    return {
      name: entry?.name ?? plugin.name,
      source: plugin.source,
      agent: plugin.agent,
      entry,
      shareable: entry && !entry.changed ? hasExtensionTools(entry) : plugin.shareable,
    };
  });
  for (const entry of bySource.values()) {
    rows.push({
      name: entry.name,
      source: entry.source,
      agent: "",
      entry,
      shareable: hasExtensionTools(entry),
    });
  }
  return rows.sort((a, b) => a.name.localeCompare(b.name) || a.agent.localeCompare(b.agent));
}

export type ToolServer = NonNullable<ExtensionReply["mcp"]>["servers"][number];
export type AssignableTool = ToolServer | ExtensionPackage;
export function toolAssignment(
  tool: AssignableTool,
  project: string,
  agents: readonly ServerProvider[],
  mcp: ExtensionReply["mcp"],
) {
  const defaults = mcp?.defaultAgents ?? agents.map((agent) => agent.instanceId);
  const server = "assigned" in tool;
  const assigned = server ? tool.assigned : (tool.assignments[project] ?? []);
  const canInherit = server ? tool.managed : !tool.approvedDigest;
  const inherited =
    canInherit &&
    (server
      ? !mcp?.customMcp?.includes(tool.id)
      : !tool.customProjects?.includes(project) &&
        tool.assignments[project] !== undefined &&
        assigned.length === defaults.length &&
        defaults.every((id) => assigned.includes(id)));
  return { assigned, defaults, inherited, canInherit };
}

export function toolAgentRequest(
  project: string,
  agents: readonly string[],
  tool?: AssignableTool,
  inherit = false,
): ExtensionRequest {
  if (!tool) return { action: "setProjectAgents", project, agents };
  return {
    action: "assigned" in tool ? "setMcpAgents" : "setToolAgents",
    project,
    agents,
    inherit,
    id: tool.id,
    digest: tool.digest,
  };
}

export type ToolFilter = "all" | "plugin" | "skill" | "mcp";
export function toolRows(
  items: readonly ExtensionPackage[],
  plugins: ExtensionReply["providerPlugins"],
  mcp: ExtensionReply["mcp"],
  filter: ToolFilter,
  search: string,
) {
  const query = search.trim().toLowerCase();
  const rows = [
    ...pluginLibrary(items, plugins).map((row) => ({ ...row, kind: "plugin" as const })),
    ...items
      .filter((item) => item.kind === "skill")
      .map((entry) => ({ kind: "skill" as const, name: entry.name, entry })),
    ...(mcp?.servers ?? []).map((server) => ({ kind: "mcp" as const, name: server.name, server })),
  ];
  return rows.filter((row) => {
    if (filter !== "all" && row.kind !== filter) return false;
    if (!query) return true;
    if (row.kind === "mcp")
      return [row.name, row.server.source, row.server.summary]
        .join(" ")
        .toLowerCase()
        .includes(query);
    return [
      row.name,
      row.kind === "plugin" ? row.agent : "",
      row.entry?.description,
      ...(row.entry?.skills.map((s) => s.name) ?? []),
      ...(row.entry?.servers.map((s) => s.name) ?? []),
    ]
      .join(" ")
      .toLowerCase()
      .includes(query);
  });
}

export function mcpReason(server: ToolServer, m: M) {
  switch (server.reason) {
    case "disabled":
      return m(msg("Disabled at source"));
    case "missing":
      return m(msg("Source removed"));
    case "unsupported":
      return m(msg("Unsupported transport"));
    case "setup":
      return m(msg("Requires setup in MCP settings"));
    case "unavailable":
      return m(msg("Check the server command"));
    case "conflict":
      return m(msg("Name already in use"));
    default:
      return server.stale.length ? m(msg("Source changed · disabled")) : "";
  }
}

export function assignMcp(
  server: ToolServer,
  project: string,
  agent: string,
  enabled: boolean,
): ExtensionRequest {
  return {
    action: "assignMcp",
    id: server.id,
    digest: server.digest,
    project,
    agent,
    enabled,
    consent: enabled,
  };
}

export function availableImports(
  candidates: readonly ExtensionCandidate[],
  items: readonly ExtensionPackage[],
) {
  const existing = new Set(items.map((item) => item.source));
  return candidates.filter(
    (candidate) =>
      (candidate.kind === "skill" || candidate.shareable === true) &&
      !existing.has(candidate.source),
  );
}

type Send = (input: ExtensionRequest) => Promise<ExtensionReply>;

export async function runExtensionImport(
  send: Send,
  m: M,
  request:
    | { action: "inspect"; candidates: readonly ExtensionCandidate[] }
    | { action: "install"; results: readonly ImportResult[]; approveBlocked: boolean },
  progress: (current: number, total: number, name: string) => void,
  signal?: AbortSignal,
) {
  const previous = request.action === "install" ? request.results : undefined;
  const rows =
    request.action === "inspect"
      ? request.candidates.map((candidate) => ({ candidate }))
      : request.results;
  const eligible = (i: number) => {
    const result = previous?.[i];
    return (
      !result ||
      result.status === "ready" ||
      (result.status === "blocked" && request.action === "install" && request.approveBlocked)
    );
  };
  const total = rows.filter((_, index) => eligible(index)).length;
  const output: ImportResult[] = [];
  let current = 0;
  for (const [index, { candidate }] of rows.entries()) {
    if (signal?.aborted) break;
    const old = previous?.[index];
    if (old && !eligible(index)) {
      output.push(old);
      continue;
    }
    progress(++current, total, candidate.name);
    let token: string | undefined;
    try {
      const { scan } = await send({
        action: "inspect",
        source: candidate.source,
        linked: candidate.kind === "plugin",
      });
      if (!scan) throw new Error(m(msg("Could not complete the request.")));
      token = scan.token;
      if (signal?.aborted) break;
      const blocked = needsExtensionApproval(scan, undefined);
      if (scan.previous) throw new Error(m(msg("Already installed. Refresh the list.")));
      if (!old) {
        output.push({ candidate, entry: scan.entry, status: blocked ? "blocked" : "ready" });
        continue;
      }
      // Never reuse consent after a source change, or if the new scan requires stronger approval.
      if (
        old.status === "failed" ||
        old.entry.digest !== scan.entry.digest ||
        blocked !== (old.status === "blocked")
      ) {
        throw new Error(m(msg("Files changed. Inspect this item again.")));
      }
      await send({ ...extensionInstallRequest(scan, blocked), deferList: true });
      token = undefined;
      output.push({ candidate, status: "installed", entry: scan.entry });
    } catch (error) {
      output.push({ candidate, status: "failed", error: extensionErrorMessage(error, m) });
    } finally {
      // A selection can exceed the host's six live inspection slots.
      if (token) await send({ action: "discard", token }).catch(() => undefined);
    }
  }
  return output;
}
