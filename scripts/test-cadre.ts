#!/usr/bin/env node
import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Schema from "effect/Schema";
import { Command } from "effect/cli";
import { ChildProcess, ChildProcessSpawner } from "effect/process";
import { cadreServerExecutable } from "./lib/cadre-server.ts";

class CadreTestFailed extends Schema.TaggedError<CadreTestFailed>()("CadreTestFailed", {
  command: Schema.String,
  exitCode: Schema.Int,
}) {
  override get message() {
    return `${this.command} exited with code ${this.exitCode}.`;
  }
}

export const testCadre = Effect.gen(function* () {
  const fs = yield* FileSystem.FileSystem;
  const home = yield* fs.makeTempDirectoryScoped({ prefix: "cadre-test-" });
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const run = Effect.fn("testCadre.run")(function* (command: string, args: string[]) {
    const child = yield* spawner.spawn(
      ChildProcess.make(command, args, {
        extendEnv: true,
        env: {
          CADRE_HOME: home,
          CADRE_RUST_HOME: home,
          CADRE_RUST_SERVER_BIN: cadreServerExecutable,
        },
        stdout: "inherit",
        stderr: "inherit",
      }),
    );
    const exitCode = Number(yield* child.exitCode);
    if (exitCode !== 0) {
      return yield* new CadreTestFailed({ command: [command, ...args].join(" "), exitCode });
    }
  });
  const server = [
    "--locked",
    "--manifest-path",
    "cadre-server/Cargo.toml",
    "--bin",
    "cadre-server",
  ];
  yield* run("cargo", ["test", ...server]);
  yield* run("cargo", ["build", ...server]);
  yield* fs.access(cadreServerExecutable);
  yield* run("vp", ["test", "run", "packages/client-runtime/src/rpc/rustServer.test.ts"]);
}).pipe(Effect.scoped);

if (import.meta.main) {
  Command.run(
    Command.make("test-cadre", {}, () => testCadre),
    { version: "0.0.0" },
  ).pipe(Effect.provide(NodeServices.layer), NodeRuntime.runMain);
}
