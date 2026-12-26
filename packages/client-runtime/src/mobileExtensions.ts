import type {
  EnvironmentId,
  ExtensionPackage,
  ExtensionReply,
  ExtensionRequest,
  ServerProvider,
} from "@t3tools/contracts";
import { msg, type M } from "gt-i18n";
import { resolveProviderInstanceDisplayName } from "./state/providerInstanceDisplay.ts";
import {
  availableImports,
  toolRows,
  type ToolFilter,
  assignMcp,
  toolAgentRequest,
  toolAssignment,
  type AssignableTool,
  mcpReason,
  pluginLibrary,
  hasExtensionTools,
  extensionErrorMessage,
  runExtensionImport,
  type ImportResult,
  extensionCatalog,
  extensionFindings,
  needsExtensionApproval,
  extensionInstallRequest,
  reviewModels,
} from "./extensions.ts";
import type { EnvironmentProject } from "./state/models.ts";
import { atomCommandFailureMessage, type AtomCommandResult } from "./state/runtime.ts";

export interface ExtensionMenuState extends ExtensionReply {
  itemId?: string;
  pluginSource?: string;
  installKind?: "plugin" | "skill";
  filter?: ToolFilter;
  serverId?: string;
  grantTo?: string;
  search?: string;
  pickingProject?: boolean;
  agentPicker?:
    | { project: string; selected: readonly string[]; inherit: boolean; search: string }
    | undefined;
  project?: string;
  selected?: readonly number[];
  confirm?: "install" | "remove" | undefined;
  reviewOpen?: boolean;
  reviewFailed?: boolean;
  checked?: readonly string[];
  results?: readonly ImportResult[];
  approveBlocked?: boolean;
  batch?: AbortController;
  progress?: string;
  busy?: boolean;
  error?: string;
  adding?: boolean;
}
type Row =
  | {
      kind: "action";
      label: string;
      press: () => void;
      danger: boolean;
      detail?: string;
      checked?: boolean;
    }
  | { kind: "note"; label: string; danger: boolean }
  | { kind: "input"; label: string; value: string; change: (text: string) => void };

export function extensionMenu(input: {
  showMcp?: () => void;
  state: ExtensionMenuState;
  set: (next: ExtensionMenuState) => void;
  run: (input: ExtensionRequest) => Promise<AtomCommandResult<ExtensionReply, unknown>>;
  m: M;
  locale: string;
  environmentId: EnvironmentId;
  providers: readonly ServerProvider[];
  projects: readonly EnvironmentProject[];
}) {
  const { m, locale, state, run, environmentId, projects, providers } = input;
  const availableProjects = projects.filter(
    (p) => p.environmentId === environmentId && !p.archivedAt && !p.isScratch,
  );
  const active = availableProjects.find((p) => p.id === state.project) ?? availableProjects[0];
  const agents = providers.filter((a) => a.enabled && a.installed);
  const set = (next: ExtensionMenuState) =>
    input.set(
      next.items
        ? {
            ...(state.providerPlugins && { providerPlugins: state.providerPlugins }),
            ...(state.mcp && { mcp: state.mcp }),
            ...(active && { project: active.id }),
            filter: state.filter ?? "all",
            search: state.search ?? "",
            ...next,
          }
        : next,
    );
  const { items, scan, pin, review, candidates, source = "", selected = [] } = state;
  const title = m(msg("Tools"));
  const rows: Row[] = [];
  const note = (label: string, danger = false) => rows.push({ kind: "note", label, danger });
  const action = (label: string, press: () => void, danger = false) =>
    rows.push({ kind: "action", label, press, danger });
  const change = (patch: ExtensionMenuState) => set({ ...state, error: "", ...patch });
  const request = async (command: ExtensionRequest, retain: ExtensionMenuState = {}) => {
    if (state.busy) return;
    change({ busy: true });
    const result = await run(
      command.action === "list" && active ? { ...command, project: active.id } : command,
    );
    if (result._tag !== "Success") {
      change({
        busy: false,
        error: extensionErrorMessage(atomCommandFailureMessage(result, m), m),
        ...(command.action === "review" ? { reviewFailed: true } : {}),
      });
      return;
    }
    set({ ...retain, ...result.value });
  };
  const reset = () => set(items ? { items } : {});
  const inspect = (src: string, linked = false) => {
    const path = src.trim();
    if (path)
      void request(
        {
          action: path.startsWith("/") ? "inspect" : "resolve",
          source: path,
          linked,
          ...(state.installKind ? { installKind: state.installKind } : {}),
        },
        {
          items: items ?? [],
          source: path,
          ...(state.installKind ? { installKind: state.installKind } : {}),
        },
      );
  };
  const describe = (entry: ExtensionPackage) => {
    note(
      [entry.name, entry.version, entry.description, entry.source, entry.digest]
        .filter(Boolean)
        .join("\n"),
    );
    if (entry.approvedDigest) note(m(msg("Manually approved")), true);
    if (entry.kind === "plugin" && entry.skills.length)
      note(
        m(msg("Included skills")) +
          "\n" +
          entry.skills.map((s) => "/" + s.name + " · " + s.description).join("\n"),
      );
    for (const s of entry.servers)
      note("MCP · " + s.name + " · " + (s.url ?? [s.command, s.script].join(" ")));
    const reasons = extensionFindings(m);
    for (const f of entry.findings)
      note(
        [reasons[f.code] ?? f.code, f.file && f.file + ":" + f.line].filter(Boolean).join(" · "),
        f.level === "block",
      );
  };
  const plugins = pluginLibrary(items ?? [], state.providerPlugins);
  const plugin = plugins.find((row) => row.source === state.pluginSource);
  const item = items?.find((entry) => entry.id === state.itemId);
  const server = state.mcp?.servers.find((v) => v.id === state.serverId);
  const defaults = state.mcp?.defaultAgents ?? agents.map((a) => a.instanceId);
  const openPicker = (tool?: AssignableTool) => {
    if (!active) return;
    const access = tool && toolAssignment(tool, active.id, agents, state.mcp);
    change({
      agentPicker: {
        project: active.id,
        selected: access?.assigned ?? defaults,
        search: "",
        inherit: access?.inherited ?? false,
      },
    });
  };
  const assignmentLabel = (tool: AssignableTool) => {
    if (!active) return "";
    const access = toolAssignment(tool, active.id, agents, state.mcp);
    return access.inherited
      ? m(msg("Project default"))
      : m(msg("Exception")) + " · " + access.assigned.length;
  };
  if (state.error) note(state.error, true);
  if (state.busy) note(state.progress ?? m(msg("Checking…")));
  if (!items) {
    action(m(msg("Manage")), () => void request({ action: "list" }));
  } else if (state.agentPicker && active && state.agentPicker.project === active.id) {
    const picker = state.agentPicker;
    const tool = item ?? server;
    note(tool ? tool.name + " · " + active.title : m(msg("Project agents")) + " · " + active.title);
    if (!tool) note(m(msg("Applies to new tools and tools using project defaults.")));
    const update = (patch: Partial<typeof picker>) =>
      change({ agentPicker: { ...picker, ...patch } });
    if (tool && toolAssignment(tool, active.id, agents, state.mcp).canInherit) {
      rows.push({
        kind: "action",
        label: m(msg("Use project defaults")),
        checked: picker.inherit,
        danger: false,
        press: () => update({ inherit: !picker.inherit }),
      });
    }
    rows.push({
      kind: "input",
      label: m(msg("Search agents")),
      value: picker.search,
      change: (search) => update({ search }),
    });
    const chosen = picker.inherit ? defaults : picker.selected;
    for (const a of agents) {
      const label = resolveProviderInstanceDisplayName(a);
      if (!label.toLowerCase().includes(picker.search.trim().toLowerCase())) continue;
      const id = a.instanceId;
      const on = chosen.includes(id);
      rows.push({
        kind: "action",
        label,
        checked: on,
        danger: false,
        press: () =>
          update({
            inherit: false,
            selected: on ? chosen.filter((v) => v !== id) : [...chosen, id],
          }),
      });
    }
    action(
      m(msg("Save")),
      () =>
        void request(
          toolAgentRequest(
            active.id,
            agents.map((a) => a.instanceId).filter((id) => chosen.includes(id)),
            tool,
            picker.inherit,
          ),
          server ? { items, serverId: server.id } : item ? { itemId: item.id } : {},
        ),
    );
    action(m(msg("Cancel")), () => change({ agentPicker: undefined }));
  } else if (scan) {
    const blocked = needsExtensionApproval(scan, review);
    describe(scan.entry);
    note(
      m(
        msg(
          "Files were inspected without execution. Static checks cannot guarantee runtime safety.",
        ),
      ),
    );
    if (scan.previous)
      note(
        m(msg("Changed files and permissions")) +
          "\n" +
          scan.changed.join("\n") +
          "\n" +
          m(
            msg(
              "The previous version stays active until you install. Assign the new version again after updating.",
            ),
          ),
      );
    if (review) note(review.risk + " · " + review.summary, review.risk === "block");
    if (state.reviewFailed)
      note(m(msg("Review did not complete. Retry or cancel this inspection.")), true);
    if (blocked) note(m(msg("Installation blocked")), true);
    if (state.reviewOpen) {
      note(
        m(
          msg(
            "Only the selected excerpts and file names are sent. Check for personal or sensitive text before continuing.",
          ),
        ),
      );
      note(
        m(
          msg(
            "Optional. Check the exact excerpts before sending them to a model. Provider usage may be billed.",
          ),
        ),
      );
      scan.excerpts.forEach((s, index) => {
        const checked = selected.includes(index);
        note(s.body);
        action((checked ? "✓ " : "○ ") + s.file + ":" + s.line, () =>
          change({
            selected: checked ? selected.filter((i) => i !== index) : [...selected, index],
          }),
        );
      });
      if (selected.length) {
        note(m(msg("Send selected excerpts")));
        for (const choice of reviewModels(providers)) {
          action(
            choice.label,
            () =>
              void request(
                {
                  action: "review",
                  agent: choice.agent,
                  model: choice.model,
                  token: scan.token,
                  consent: true,
                  selected,
                  locale: locale.split("-")[0] ?? "en",
                },
                { items, scan, selected },
              ),
          );
        }
      }
      action(m(msg("Back")), () => change({ reviewOpen: false }));
    } else {
      if (review?.risk !== "block" && scan.excerpts.length && reviewModels(providers).length)
        action(m(msg("AI security review")), () =>
          change({ reviewOpen: true, confirm: undefined }),
        );
      if (!state.reviewFailed) {
        if (state.confirm === "install") {
          if (blocked) {
            note(
              m(
                msg(
                  "This item may read sensitive files, send data or run commands. Only approve it if you trust the source and understand the findings.",
                ),
              ),
              true,
            );
            note(
              m(
                msg(
                  "After approval, choose which projects and agents can use this item. It is never assigned automatically.",
                ),
              ),
            );
          } else if (!scan.previous) {
            note(m(msg("New tools use project defaults. Conflicting names are skipped.")));
          }
          action(
            blocked
              ? scan.entry.linked
                ? m(msg("Approve and connect"))
                : scan.previous
                  ? m(msg("Approve and update"))
                  : m(msg("Approve and install"))
              : scan.entry.linked
                ? m(msg("Connect"))
                : m(msg("Confirm installation")),
            () => void request(extensionInstallRequest(scan, blocked)),
            blocked,
          );
        } else
          action(
            blocked
              ? m(msg("Approve manually…"))
              : scan.entry.linked
                ? m(msg("Connect"))
                : m(msg("Install")),
            () => change({ confirm: "install" }),
            blocked,
          );
      }
    }
    action(
      m(msg("Cancel")),
      () => void request({ action: "discard", token: scan.token }, { items }),
    );
  } else if (pin) {
    note(
      [
        pin.repo,
        pin.path,
        pin.revision,
        pin.verified ? m(msg("Verified commit")) : m(msg("Unverified commit")),
      ].join("\n"),
    );
    action(
      m(msg("Download for inspection")),
      () =>
        void request(
          {
            action: "inspect",
            source,
            revision: pin.revision,
            ...(state.installKind ? { installKind: state.installKind } : {}),
          },
          { items, source },
        ),
    );
    action(m(msg("Cancel")), reset);
  } else if (server) {
    note(server.name + " · " + server.source);
    if (server.summary) note(server.summary);
    const reason = mcpReason(server, m);
    if (reason) note(reason);
    if (active && state.mcp?.project === active.id) {
      note(active.title);
      if (server.managed && state.mcp.customMcp && !server.reason) {
        action(assignmentLabel(server), () => openPicker(server));
      } else
        for (const a of agents) {
          const id = a.instanceId;
          const on = server.assigned.includes(id);
          const stale = server.stale.includes(id);
          const label = resolveProviderInstanceDisplayName(a);
          const save = (enabled: boolean) =>
            void request(assignMcp(server, active.id, id, enabled), { items, serverId: server.id });
          if (on || stale) action(m(msg("Remove access")) + " · " + label, () => save(false));
          if (!on && !server.reason) {
            if (state.grantTo === id) {
              note(
                m(
                  msg(
                    "This agent can use the server in this project. Local commands run with your permissions. A changed source requires a new review.",
                  ),
                ),
              );
              action(m(msg("Share with agent")) + " · " + label, () => save(true));
            } else
              action(m(msg("Grant access")) + " · " + label, () =>
                server.managed ? save(true) : change({ grantTo: id }),
              );
          }
        }
    }
    if (input.showMcp) action(m(msg("MCP settings")), input.showMcp);
    action(m(msg("Back")), reset);
  } else if (plugin) {
    note(plugin.agent + " · " + plugin.name);
    note(
      m(
        msg(
          "Providers manage plugins. Only compatible skills and MCP servers can be shared across agents. Provider sign-ins stay separate.",
        ),
      ),
    );
    if (plugin.shareable === false) note(m(msg("Provider only")));
    else action(m(msg("Review for sharing")), () => inspect(plugin.source, true));
    action(m(msg("Back")), reset);
  } else if (item) {
    describe(item);
    if (item.changed) note(m(msg("Source changed · disabled")), true);
    if (state.confirm === "remove") {
      note(m(msg("Removes access for every project. The original source stays in place.")));
      action(
        m(msg("Confirm removal")),
        () => void request({ action: "remove", id: item.id, digest: item.digest }),
        true,
      );
    } else {
      if (hasExtensionTools(item) || item.changed) {
        action(item.linked ? m(msg("Review for sharing")) : m(msg("Check update")), () =>
          inspect(item.source, item.linked),
        );
        note(m(msg("Changes apply on the next turn.")));
        if (active) {
          note(active.title);
          if (state.mcp?.customMcp && !item.changed) {
            action(assignmentLabel(item), () => openPicker(item));
          } else
            for (const agent of agents) {
              const on = item.assignments[active.id]?.includes(agent.instanceId) ?? false;
              if (!item.changed || on)
                action(
                  (on ? m(msg("Remove access")) : m(msg("Grant access"))) +
                    " · " +
                    resolveProviderInstanceDisplayName(agent),
                  () =>
                    void request(
                      {
                        action: "assign",
                        id: item.id,
                        digest: item.digest,
                        agent: agent.instanceId,
                        project: active.id,
                        enabled: !on,
                      },
                      { itemId: item.id },
                    ),
                );
            }
        }
      } else note(m(msg("Provider only")));
      action(
        item.linked ? m(msg("Disconnect")) : m(msg("Remove")),
        () => change({ confirm: "remove" }),
        true,
      );
    }
    action(m(msg("Back")), reset);
  } else if (candidates) {
    note(
      m(
        msg(
          "Copy standalone skills to Cadre. Originals stay in place. Provider plugins appear automatically under Plugins.",
        ),
      ),
    );
    const batch = async (request: Parameters<typeof runExtensionImport>[2]) => {
      if (state.busy) return;
      const controller = new AbortController();
      const send = async (input: ExtensionRequest) => {
        const result = await run(input);
        if (result._tag !== "Success") throw new Error(atomCommandFailureMessage(result, m));
        return result.value;
      };
      try {
        const results = await runExtensionImport(
          send,
          m,
          request,
          (current, total, name) => {
            change({
              busy: true,
              batch: controller,
              progress: current + " / " + total + " · " + name,
            });
          },
          controller.signal,
        );
        if (controller.signal.aborted) return;
        const nextItems =
          request.action === "install" ? ((await send({ action: "list" })).items ?? items) : items;
        set({
          items: nextItems,
          candidates,
          results,
          checked: results.filter((r) => r.status !== "installed").map((r) => r.candidate.source),
        });
      } catch (e) {
        set({ items, candidates, error: extensionErrorMessage(e, m) });
      }
    };
    const results = state.results;
    if (results) {
      const restricted = results.filter((row) => row.status === "blocked").length;
      const count =
        results.filter((row) => row.status === "ready").length +
        (state.approveBlocked ? restricted : 0);
      for (const row of results) {
        if (row.status === "failed") note(row.candidate.name + " · " + row.error, true);
        else if (row.status === "installed") note(row.candidate.name + " · " + m(msg("Installed")));
        else {
          note(
            row.status === "blocked" ? m(msg("Approval required")) : m(msg("Ready to import")),
            row.status === "blocked",
          );
          describe(row.entry);
        }
      }
      if (restricted)
        action(
          (state.approveBlocked ? "✓ " : "○ ") +
            m(
              msg(
                "I understand the risks and explicitly approve the blocked versions listed above. They will not be assigned automatically.",
              ),
            ),
          () => change({ approveBlocked: !state.approveBlocked }),
          true,
        );
      if (count > 0)
        action(
          m(msg("Accept all")) + " (" + count + ")",
          () => void batch({ action: "install", results, approveBlocked: !!state.approveBlocked }),
          !!state.approveBlocked,
        );
      action(m(msg("Back to import")), () =>
        set({ items, candidates, checked: state.checked ?? [] }),
      );
      action(m(msg("Done")), reset);
      return { title, rows };
    }
    const available = availableImports(candidates, items);
    const checked = state.checked ?? [];
    const chosen = available.filter((c) => checked.includes(c.source));
    if (!available.length) note(m(msg("No new standalone skills found.")));
    else {
      const all = chosen.length === available.length;
      action(
        all
          ? m(msg("Deselect all"))
          : m(msg({ context: "all available import candidates" })`Select all`),
        () => change({ checked: all ? [] : available.map((c) => c.source) }),
      );
      if (chosen.length)
        action(m(msg("Inspect selected")) + " (" + chosen.length + ")", () => {
          const first = chosen[0];
          if (first && chosen.length === 1) inspect(first.source);
          else void batch({ action: "inspect", candidates: chosen });
        });
    }
    for (const c of available) {
      const active = checked.includes(c.source);
      action((active ? "✓ " : "○ ") + c.agent + " · " + c.name, () =>
        change({
          checked: active ? checked.filter((x) => x !== c.source) : [...checked, c.source],
        }),
      );
    }
    action(m(msg("Back")), reset);
  } else if (state.adding) {
    rows.push({
      kind: "input",
      label: m(msg("GitHub or folder on the host")),
      value: source,
      change: (text) => change({ source: text }),
    });
    action(m(msg("Inspect files")), () => inspect(source));
    if (state.installKind === "plugin") {
      action(
        m(msg("Create example folder")),
        () =>
          void request({ action: "createPlugin" }, { items, adding: true, installKind: "plugin" }),
      );
      note(
        m(
          msg(
            "Creates a new folder in the host’s Cadre projects directory. Edit the files before inspection.",
          ),
        ),
      );
      note(
        m(
          msg(
            "Choose a folder with .cadre-plugin/plugin.json. Its skills and MCP servers are reviewed and assigned together.",
          ),
        ),
      );
    } else
      for (const [name, url] of extensionCatalog)
        action(name, () => inspect("https://github.com/" + url));
    action(m(msg("Cancel")), reset);
  } else {
    if (active)
      action(m(msg("Project")) + " · " + active.title, () =>
        change({ pickingProject: !state.pickingProject }),
      );
    else note(m(msg("Add a project first.")));
    if (state.pickingProject)
      for (const project of availableProjects)
        action(
          project.title,
          () =>
            void request(
              { action: "listMcp", project: project.id },
              { items, project: project.id },
            ),
        );
    if (active && state.mcp?.project === active.id && state.mcp.customMcp) {
      const names = agents
        .filter((a) => defaults.includes(a.instanceId))
        .map(resolveProviderInstanceDisplayName);
      rows.push({
        kind: "action",
        label: m(msg("Project agents")),
        detail:
          names.slice(0, 2).join(", ") + (names.length > 2 ? " +" + (names.length - 2) : "") ||
          m(msg("Not assigned")),
        danger: false,
        press: () => openPicker(),
      });
    }
    const filters = [
      ["all", m(msg("All"))],
      ["plugin", m(msg("Plugins"))],
      ["skill", m(msg("Skills"))],
      ["mcp", "MCP"],
    ] as const;
    for (const [value, label] of filters)
      action(((state.filter ?? "all") === value ? "✓ " : "") + label, () =>
        change({ filter: value }),
      );
    action(m(msg("Add skill")), () => change({ adding: true, installKind: "skill" }));
    action(m(msg("Custom plugin")), () => change({ adding: true, installKind: "plugin" }));
    action(m(msg("Import skills")), () => void request({ action: "discover" }, { items }));
    if (input.showMcp) action(m(msg("MCP settings")), input.showMcp);
    rows.push({
      kind: "input",
      label: m(msg("Search tools")),
      value: state.search ?? "",
      change: (search) => change({ search }),
    });
    for (const row of toolRows(
      items,
      state.providerPlugins,
      state.mcp,
      state.filter ?? "all",
      state.search ?? "",
    )) {
      const entry = row.kind === "mcp" ? undefined : row.entry;
      const status =
        row.kind === "mcp"
          ? mcpReason(row.server, m)
          : entry?.changed
            ? m(msg("Source changed · disabled"))
            : row.kind === "plugin" && row.shareable === false
              ? m(msg("Provider only"))
              : "";
      const label =
        row.kind === "mcp"
          ? "MCP"
          : row.kind === "skill"
            ? m(msg("Skill"))
            : entry?.custom
              ? m(msg("Custom plugin"))
              : m(msg("Plugin"));
      const assignable = row.kind === "mcp" ? (row.server.managed ? row.server : undefined) : entry;
      rows.push({
        kind: "action",
        label: row.name,
        danger: false,
        detail: [
          label,
          status || (assignable && state.mcp?.customMcp ? assignmentLabel(assignable) : ""),
        ]
          .filter(Boolean)
          .join(" · "),
        press: () =>
          change(
            row.kind === "mcp"
              ? { serverId: row.server.id }
              : row.kind === "plugin" && !row.entry
                ? { pluginSource: row.source }
                : { itemId: entry!.id },
          ),
      });
    }
    action(m(msg("Refresh")), () => void request({ action: "list" }));
    action(m(msg("Close")), () => set({}));
  }
  return { title, rows };
}
