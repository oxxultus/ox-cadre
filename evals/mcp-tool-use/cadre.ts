// oxlint-disable effecttsgo/node-builtin-import -- The capture builders need a synchronous catalog before loading cases.
import * as NodeChildProcess from "node:child_process";
import * as NodePath from "node:path";
import * as Schema from "effect/Schema";

const Catalog = Schema.Struct({
  tools: Schema.Array(
    Schema.Struct({
      name: Schema.String,
      description: Schema.optional(Schema.String),
      inputSchema: Schema.Record(Schema.String, Schema.Unknown),
    }),
  ),
});

const binary = process.env.CADRE_RUST_SERVER_BIN;
const options = { encoding: "utf8", maxBuffer: 4 * 1024 * 1024 } as const;
const catalog = binary
  ? NodeChildProcess.execFileSync(binary, ["mcp-catalog"], options)
  : NodeChildProcess.execFileSync(
      "cargo",
      [
        "run",
        "--quiet",
        "--locked",
        "--manifest-path",
        NodePath.resolve(import.meta.dirname, "../../cadre-server/Cargo.toml"),
        "--",
        "mcp-catalog",
      ],
      options,
    );
export const { tools: t3SourceTools } = Schema.decodeSync(Schema.fromJsonString(Catalog))(catalog);
if (
  !t3SourceTools.length ||
  new Set(t3SourceTools.map((t) => t.name)).size !== t3SourceTools.length
) {
  throw new Error("Invalid Cadre MCP catalog");
}
