import {
  ORCHESTRATION_PROTOCOL_HEADER,
  ORCHESTRATION_PROTOCOL_VERSION_TEXT,
} from "@t3tools/contracts";
import * as HostProcess from "@t3tools/shared/HostProcess";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

import { run } from "../../scenarios/shell.ts";
import { MetricsError, nowMs } from "./run.ts";

const decodeTarget = Schema.decodeSync(
  Schema.fromJsonString(Schema.Struct({ target_directory: Schema.String })),
);
const decodeRuntime = Schema.decodeSync(
  Schema.fromJsonString(Schema.Struct({ pid: Schema.Int, origin: Schema.String })),
);
const decodeRun = Schema.decodeSync(
  Schema.fromJsonString(Schema.Struct({ threadId: Schema.String, status: Schema.String })),
);

export const nativeCheckout = Effect.fn("metrics.nativeCheckout")(function* (checkout: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  return yield* fs.exists(path.join(checkout, "cadre-server/Cargo.toml"));
});

export const buildCadre = Effect.fn("metrics.buildCadre")(function* (checkout: string) {
  const path = yield* Path.Path;
  const cwd = path.resolve(checkout, "cadre-server");
  const metadata = decodeTarget(
    (yield* run("cargo", ["metadata", "--format-version", "1", "--no-deps", "--locked"], { cwd }))
      .stdout,
  );
  yield* run("cargo", ["build", "--release", "--locked", "--bin", "cadre-server"], { cwd });
  return path.join(
    metadata.target_directory,
    "release",
    path.sep === "\\" ? "cadre-server.exe" : "cadre-server",
  );
});

export const replaySettings = (node: string, script: string) =>
  JSON.stringify([
    {
      instanceId: "devReplay",
      command: node,
      args: [script],
      models: ["multi-turn", "approval", "bench-stream", "bench-heavy"],
    },
  ]);

export const startCadre = Effect.fn("metrics.startCadre")(function* (checkout: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const node = yield* HostProcess.ExecutablePath;
  const environment = yield* HostProcess.Environment;
  const server = yield* buildCadre(checkout);
  const home = yield* fs.makeTempDirectoryScoped({ prefix: "cadre-metrics-" });
  const project = path.join(home, "project");
  yield* fs.makeDirectory(project);
  const config = path.join(home, "agents.json");
  yield* fs.writeFileString(
    config,
    replaySettings(node, path.resolve(checkout, "cadre-server/scripts/dev-replay-agent.ts")),
  );
  const env = { HOME: home, CADRE_HOME: home, PATH: environment.PATH };
  const started = yield* nowMs;
  const child = yield* spawner.spawn(
    ChildProcess.make(
      server,
      ["--editable", "--pair", "--acp-config", config, "--home-dir", home, "--port", "0"],
      {
        cwd: home,
        env,
        extendEnv: false,
        stdin: "ignore",
        stdout: "ignore",
        stderr: "inherit",
        forceKillAfter: Duration.seconds(5),
      },
    ),
  );
  const runtime = yield* fs
    .readFileString(path.join(home, "rust-preview/server-runtime.json"))
    .pipe(
      Effect.retry({ schedule: Schedule.spaced(Duration.millis(10)), times: 1000 }),
      Effect.map(decodeRuntime),
      Effect.raceFirst(
        child.exitCode.pipe(
          Effect.flatMap(
            (code) => new MetricsError({ message: "Cadre exited during startup (" + code + ")" }),
          ),
        ),
      ),
    );
  if (runtime.pid !== Number(child.pid))
    return yield* new MetricsError({ message: "Unexpected Cadre server PID" });
  const cli = (args: ReadonlyArray<string>) =>
    run(server, [...args, "--base-dir", home], { cwd: home, env });
  const headers = path.join(home, "headers");
  const request = Effect.fn("metrics.request")(function* (route: string, compressed: boolean) {
    const body = path.join(home, "payload");
    const { stdout } = yield* run("curl", [
      "-q",
      "--silent",
      "--show-error",
      "--fail",
      "--noproxy",
      "*",
      "--max-time",
      "10",
      "--http1.1",
      "--output",
      body,
      ...(route.startsWith("/api/") ? ["--header", "@" + headers] : []),
      ...(compressed ? ["--compressed", "-H", "Accept-Encoding: gzip"] : []),
      "--write-out",
      "%{size_request} %{size_download} %{size_header}",
      runtime.origin + route,
    ]);
    const [requestBytes = 0, payload = 0, head = 0] = stdout.trim().split(" ").map(Number);
    const decoded = Number((yield* fs.stat(body)).size);
    if (!(requestBytes > 0 && payload > 0 && head > 0 && decoded > 0))
      return yield* new MetricsError({ message: "No HTTP measurement for " + route });
    return {
      rxWireBytes: requestBytes,
      txWireBytes: head + payload,
      totalWireBytes: requestBytes + head + payload,
      rxDecodedBytes: requestBytes,
      txDecodedBytes: head + decoded,
      totalDecodedBytes: requestBytes + head + decoded,
    };
  });
  yield* request("/.well-known/t3/environment", false);
  const readyMs = (yield* nowMs) - started;
  const issued = yield* cli(["auth", "session", "issue", "--token-only"]);
  yield* fs.writeFileString(
    headers,
    "Authorization: Bearer " +
      issued.stdout.trim() +
      "\n" +
      ORCHESTRATION_PROTOCOL_HEADER +
      ": " +
      ORCHESTRATION_PROTOCOL_VERSION_TEXT +
      "\n",
    { mode: 0o600 },
  );
  yield* cli(["project", "add", project]);
  const turn = Effect.fn("metrics.replay")(function* () {
    const then = yield* nowMs;
    const launched = decodeRun(
      (yield* cli([
        "thread",
        "start",
        project,
        "Measure",
        "--provider",
        "devReplay",
        "--model",
        "multi-turn",
        "--wait",
        "--json",
      ])).stdout,
    );
    if (!["idle", "completed"].includes(launched.status))
      return yield* new MetricsError({ message: "Replay ended in state " + launched.status });
    return { threadId: launched.threadId, elapsedMs: (yield* nowMs) - then };
  });
  return { pid: runtime.pid, turn, readyMs, request };
});
