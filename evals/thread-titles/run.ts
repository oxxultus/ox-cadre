#!/usr/bin/env node
// oxlint-disable effecttsgo/node-builtin-import
import * as NodeUtil from "node:util";
import * as NodeCrypto from "node:crypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Effect from "effect/Effect";
import { ChildProcess, ChildProcessSpawner } from "effect/process";
import * as Duration from "effect/Duration";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import { threadTitleEvaluationCases } from "./cases.ts";
import {
  formatThreadTitleContext,
  type ThreadTitleMessage,
} from "@t3tools/provider-core/server/threadTitleContext";

const { values } = NodeUtil.parseArgs({
  options: {
    model: { type: "string" },
    case: { type: "string", multiple: true },
    out: { type: "string" },
    baseline: { type: "string" },
    initial: { type: "boolean", default: false },
  },
});
if (!values.model || !values.out)
  throw new Error("Use --model <configured-model> --out <directory>.");
for (const id of values.case ?? []) {
  if (!threadTitleEvaluationCases.some((fixture) => fixture.id === id)) {
    throw new Error(`Unknown case id: ${id}.`);
  }
}
const model = values.model;
const outputDirectory = values.out;
const Results = Schema.fromJsonString(
  Schema.Array(
    Schema.Struct({
      id: Schema.String,
      title: Schema.String,
      latencyMs: Schema.Number,
      linkedContextDigest: Schema.String,
    }),
  ),
);
const decodeResults = Schema.decodeUnknownEffect(Results);
const encodeReport = Schema.encodeEffect(Schema.fromJsonString(Schema.Unknown));

await Effect.runPromise(
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const cwd = yield* fs.makeTempDirectoryScoped({ prefix: "t3-title-evaluation-" });
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
    const input = path.join(cwd, "input.json");
    const reply = path.join(cwd, "reply.json");
    const decodeTitle = Schema.decodeEffect(
      Schema.fromJsonString(
        Schema.Struct({
          title: Schema.String,
          needsRefinement: Schema.optionalKey(Schema.Boolean),
        }),
      ),
    );
    const command = ChildProcess.make(
      "cargo",
      ["run", "--quiet", "--locked", "--example", "thread-title", "--", cwd],
      {
        cwd: path.resolve(import.meta.dirname, "../../cadre-server"),
        stdin: "ignore",
        stdout: "ignore",
        stderr: "inherit",
      },
    );
    const baseline = values.baseline
      ? yield* fs.readFileString(values.baseline).pipe(Effect.flatMap(decodeResults))
      : [];
    const results = [];
    const review = [];
    const answerKey = [];
    for (const fixture of threadTitleEvaluationCases) {
      if (values.case?.length && !values.case.includes(fixture.id)) continue;
      const previous = baseline.find((entry) => entry.id === fixture.id);
      if (values.baseline && !previous)
        return yield* Effect.die(new Error(`Baseline is missing ${fixture.id}.`));
      const firstMessage: ThreadTitleMessage | undefined = fixture.messages.find(
        (message) => message.role === "user",
      );
      if (!firstMessage)
        return yield* Effect.die(new Error(`Fixture ${fixture.id} has no user message.`));
      const context = formatThreadTitleContext(fixture.messages);
      const message = values.initial ? firstMessage.text : context.message;
      const attachments = values.initial ? firstMessage.attachments : context.attachments;
      const [elapsed, { generated, linkedContextDigest }] = yield* Effect.gen(function* () {
        // The Rust title generator uses the supplied conversation without fetching linked pages.
        const linkedContextDigest = NodeCrypto.createHash("sha256").update("").digest("hex");
        if (previous && previous.linkedContextDigest !== linkedContextDigest) {
          return yield* Effect.die(
            new Error(
              `Linked context changed for ${fixture.id}. Record a new baseline before comparing titles.`,
            ),
          );
        }
        yield* fs.writeFileString(
          input,
          yield* encodeReport({
            model,
            message,
            ...("projectTitle" in fixture ? { projectTitle: fixture.projectTitle } : {}),
            ...("instructions" in fixture ? { instructions: fixture.instructions } : {}),
            previousTitle: values.initial ? undefined : fixture.previousTitle,
            attachments: (attachments ?? [])
              .map((a) => "- " + a.name + " (" + a.mimeType + ", " + a.sizeBytes + " bytes)")
              .join("\n"),
          }),
        );
        const status = yield* spawner.exitCode(command);
        if (status !== 0) return yield* Effect.die(new Error("Cadre title generation failed."));
        const generated = yield* fs.readFileString(reply).pipe(Effect.flatMap(decodeTitle));
        return { generated, linkedContextDigest };
      }).pipe(Effect.timed);
      const oldTitle = previous?.title ?? fixture.previousTitle;
      const newFirst = NodeCrypto.randomInt(2) === 0;
      results.push({
        id: fixture.id,
        title: generated.title,
        latencyMs: Duration.toMillis(elapsed),
        needsRefinement: generated.needsRefinement ?? false,
        linkedContextDigest,
      });
      review.push({
        id: fixture.id,
        source: fixture.source,
        request: fixture.request,
        rubric: fixture.rubric,
        A: newFirst ? generated.title : oldTitle,
        B: newFirst ? oldTitle : generated.title,
        preferred: "",
        subjectAccuracy: "",
        recognitionAmongNearbyThreads: "",
      });
      answerKey.push({ id: fixture.id, candidate: newFirst ? "A" : "B" });
    }
    yield* fs.makeDirectory(outputDirectory, { recursive: true });
    for (const [name, report] of [
      ["results", results],
      ["review", review],
      ["answer-key", answerKey],
    ] as const) {
      yield* fs.writeFileString(
        path.join(outputDirectory, `${name}.json`),
        yield* encodeReport(report),
      );
    }
    yield* Effect.log(
      `Wrote ${results.length} cases to ${outputDirectory}. Score review.json before opening answer-key.json. Latency is in results.json.`,
    );
  }).pipe(Effect.provide(NodeServices.layer), Effect.scoped),
);
