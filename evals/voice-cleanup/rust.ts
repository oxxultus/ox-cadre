import * as Config from "effect/Config";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as HttpClient from "effect/http/HttpClient";
import * as HttpClientRequest from "effect/http/HttpClientRequest";
import * as HttpClientResponse from "effect/http/HttpClientResponse";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { ChildProcess, ChildProcessSpawner } from "effect/process";
import {
  EnvironmentSpeechPostProcessingResult,
  type EnvironmentSpeechPostProcessingRequest,
} from "@t3tools/contracts";

const decodeReady = Schema.decodeUnknownSync(
  Schema.fromJsonString(Schema.Struct({ origin: Schema.String, pairingUrl: Schema.String })),
);
const decodeText = Schema.decodeUnknownEffect(EnvironmentSpeechPostProcessingResult);
const encodeSettings = Schema.encodeEffect(Schema.fromJsonString(Schema.Unknown));

export const startCadre = Effect.fn("voiceCleanup.startCadre")(function* (
  home: string,
  model: string,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const dir = path.join(home, "rust-preview");
  yield* fs.makeDirectory(dir, { recursive: true });
  yield* fs.writeFileString(
    path.join(dir, "settings.json"),
    yield* encodeSettings({
      speechPostProcessingModelSelection: { instanceId: "localCodex", model },
    }),
  );
  const binary = yield* Config.String("CADRE_RUST_SERVER_BIN").pipe(Config.withDefault(""));
  const args = ["--pair", "--home-dir", home, "--port", "0", "--editable", "--discover-codex"];
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const child = yield* spawner.spawn(
    ChildProcess.make(
      binary || "cargo",
      binary ? args : ["run", "--locked", "--quiet", "--bin", "cadre-server", "--", ...args],
      {
        cwd: path.resolve(import.meta.dirname, "../../cadre-server"),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "inherit",
        forceKillAfter: "5 seconds",
      },
    ),
  );
  const ready = yield* child.stdout.pipe(
    Stream.decodeText(),
    Stream.splitLines,
    Stream.runHead,
    Effect.map(Option.getOrThrow),
    Effect.map(decodeReady),
  );
  const credential = new URLSearchParams(new URL(ready.pairingUrl).hash.slice(1)).get("token");
  const client = yield* HttpClient.HttpClient;
  const session = yield* HttpClientRequest.post(ready.origin + "/api/auth/browser-session").pipe(
    HttpClientRequest.bodyJson({ credential }),
    Effect.flatMap(client.execute),
    Effect.flatMap(HttpClientResponse.filterStatusOk),
  );
  const cookie = session.headers["set-cookie"]?.split(";")[0];
  if (!cookie) return yield* Effect.die(new Error("Could not start an isolated Cadre session."));
  return (input: EnvironmentSpeechPostProcessingRequest) =>
    HttpClientRequest.post(ready.origin + "/api/voice/post-process").pipe(
      HttpClientRequest.setHeader("cookie", cookie),
      HttpClientRequest.bodyJson(input),
      Effect.flatMap(client.execute),
      Effect.flatMap(HttpClientResponse.filterStatusOk),
      Effect.flatMap((response) => response.json),
      Effect.flatMap(decodeText),
      Effect.map(({ text }) => ({ transcription: text })),
    );
});
