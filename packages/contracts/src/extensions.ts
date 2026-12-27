import * as Schema from "effect/Schema";

const text = Schema.String;
const optional = Schema.optionalKey(text);
const flag = Schema.optionalKey(Schema.Boolean);
const strings = Schema.Array(text);
export const ExtensionRequest = Schema.Struct({
  action: Schema.Literals([
    "list",
    "listMcp",
    "listChatTools",
    "configureConnector",
    "assignMcp",
    "setProjectAgents",
    "setToolAgents",
    "setMcpAgents",
    "createPlugin",
    "discover",
    "resolve",
    "inspect",
    "discard",
    "review",
    "install",
    "assign",
    "remove",
  ]),
  source: optional,
  clientId: optional,
  clientSecret: optional,
  installKind: Schema.optionalKey(Schema.Literals(["skill", "plugin"])),
  revision: optional,
  linked: flag,
  token: optional,
  consent: flag,
  deferList: flag,
  approvedDigest: optional,
  agent: optional,
  agents: Schema.optionalKey(strings),
  inherit: flag,
  model: optional,
  locale: optional,
  selected: Schema.optionalKey(Schema.Array(Schema.Number)),
  id: optional,
  digest: optional,
  project: optional,
  newProjects: flag,
  enabled: flag,
});
export type ExtensionRequest = typeof ExtensionRequest.Type;
const Kind = Schema.Literals(["plugin", "skill"]);
const Package = Schema.Struct({
  id: text,
  source: text,
  revision: text,
  linked: Schema.Boolean,
  custom: flag,
  verified: Schema.Boolean,
  kind: Kind,
  name: text,
  description: text,
  version: text,
  digest: text,
  approvedDigest: optional,
  count: Schema.Number,
  icon: optional,
  assignments: Schema.Record(text, strings),
  customProjects: Schema.optionalKey(strings),
  changed: flag,
  skills: Schema.Array(
    Schema.Struct({ name: text, path: text, description: text, manual: Schema.Boolean }),
  ),
  servers: Schema.Array(
    Schema.Struct({ name: text, url: optional, command: optional, script: optional }),
  ),
  findings: Schema.Array(
    Schema.Struct({
      level: Schema.Literals(["warn", "block"]),
      code: text,
      file: text,
      line: Schema.Number,
    }),
  ),
});
export type ExtensionPackage = typeof Package.Type;
const Inspection = Schema.Struct({
  token: text,
  entry: Package,
  previous: Schema.NullOr(Package),
  changed: strings,
  excerpts: Schema.Array(Schema.Struct({ file: text, line: Schema.Number, body: text })),
});
export type ExtensionInspection = typeof Inspection.Type;
const Candidate = Schema.Struct({
  name: text,
  source: text,
  agent: text,
  kind: Kind,
  shareable: flag,
});
export type ExtensionCandidate = typeof Candidate.Type;
const ToolServer = Schema.Struct({
  id: text,
  name: text,
  source: text,
  digest: text,
  summary: text,
  assigned: strings,
  stale: strings,
  managed: Schema.Boolean,
  reason: Schema.NullOr(
    Schema.Literals(["setup", "conflict", "disabled", "unavailable", "unsupported", "missing"]),
  ),
});
const BuiltinConnector = Schema.Struct({
  id: text,
  server: text,
  digest: text,
  title: text,
  version: Schema.Number,
  endpoint: text,
  auth: Schema.Literals(["none", "google", "oauth"]),
  policy: text,
  description: text,
  enabled: Schema.Boolean,
  needsSignIn: Schema.Boolean,
});
export type BuiltinConnector = typeof BuiltinConnector.Type;
export const ExtensionReply = Schema.Struct({
  connectors: Schema.optionalKey(Schema.Array(BuiltinConnector)),
  source: optional,
  mcp: Schema.optionalKey(
    Schema.Struct({
      project: text,
      servers: Schema.Array(ToolServer),
      defaultAgents: Schema.optionalKey(strings),
      customMcp: Schema.optionalKey(strings),
    }),
  ),
  items: Schema.optionalKey(Schema.Array(Package)),
  candidates: Schema.optionalKey(Schema.Array(Candidate)),
  providerPlugins: Schema.optionalKey(Schema.Array(Candidate)),
  pin: Schema.optionalKey(
    Schema.Struct({ repo: text, path: text, revision: text, verified: Schema.Boolean }),
  ),
  scan: Schema.optionalKey(Inspection),
  review: Schema.optionalKey(
    Schema.Struct({ risk: Schema.Literals(["block", "warn", "clear"]), summary: text }),
  ),
});
export type ExtensionReply = typeof ExtensionReply.Type;
