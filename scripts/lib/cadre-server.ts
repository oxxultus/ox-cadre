// oxlint-disable-next-line effecttsgo/node-builtin-import -- Shared by synchronous subprocess probes and Effect scripts.
import * as NodePath from "node:path";
import * as NodeProcess from "node:process";

export const cadreServerExecutable = NodePath.resolve(
  import.meta.dirname,
  "../..",
  NodeProcess.env.CARGO_TARGET_DIR || "cadre-server/target",
  "debug",
  NodePath.sep === "\\" ? "cadre-server.exe" : "cadre-server",
);
