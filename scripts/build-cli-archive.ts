#!/usr/bin/env node
/** Runtime archives must run without host Node, npm, or compilers. */
import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Config from "effect/Config";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { Command, Flag } from "effect/cli";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

import * as HostProcess from "@t3tools/shared/HostProcess";
import { assertLinuxArm64PageCompatibility } from "./lib/linux-arm64-sea.ts";
import { signWithJsign } from "./lib/windows-jsign.ts";
import { windowsSystemTar } from "./lib/windows-tar.ts";

const BuildPlatform = Schema.Literals(["mac", "linux", "win"]);
const BuildArch = Schema.Literals(["arm64", "x64"]);
type BuildPlatform = typeof BuildPlatform.Type;
type BuildArch = typeof BuildArch.Type;

const RepoRoot = Effect.service(Path.Path).pipe(
  Effect.flatMap((path) => path.fromFileUrl(new URL("..", import.meta.url))),
);

export class CliArchiveLinuxArm64PageError extends Schema.TaggedError<CliArchiveLinuxArm64PageError>()(
  "CliArchiveLinuxArm64PageError",
  { executablePath: Schema.String, cause: Schema.Defect() },
) {
  override get message(): string {
    return `${this.executablePath} is not page-compatible with Linux arm64.`;
  }
}

export class CliArchiveCommandFailedError extends Schema.TaggedError<CliArchiveCommandFailedError>()(
  "CliArchiveCommandFailedError",
  { command: Schema.String, exitCode: Schema.Int },
) {
  override get message(): string {
    return `${this.command} exited with code ${this.exitCode}.`;
  }
}

export class CliArchiveInputMissingError extends Schema.TaggedError<CliArchiveInputMissingError>()(
  "CliArchiveInputMissingError",
  { inputPath: Schema.String, hint: Schema.String },
) {
  override get message(): string {
    return `Missing ${this.inputPath}. ${this.hint}`;
  }
}

export function cliArchivePlatformKey(platform: BuildPlatform, arch: BuildArch): string {
  const nodePlatform = platform === "mac" ? "darwin" : platform === "win" ? "win32" : "linux";
  return `${nodePlatform}-${arch}`;
}

export function cliArchiveStem(version: string, platform: BuildPlatform, arch: BuildArch): string {
  return `cadre-${version}-${cliArchivePlatformKey(platform, arch)}`;
}

export function cliArchiveFileName(version: string, platform: BuildPlatform, arch: BuildArch) {
  // Minimal hosts may lack xz, but tar and Node zlib handle gzip without it.
  return `${cliArchiveStem(version, platform, arch)}.${platform === "win" ? "zip" : "tar.gz"}`;
}

const runCommand = Effect.fn("runCommand")(function* (
  command: ChildProcess.Command,
  label: string,
) {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const child = yield* spawner.spawn(
    ChildProcess.isStandardCommand(command)
      ? ChildProcess.make(command.command, command.args, {
          ...command.options,
          stdout: "inherit",
          stderr: "inherit",
        })
      : command,
  );
  const exitCode = Number(yield* child.exitCode);
  if (exitCode !== 0) {
    return yield* new CliArchiveCommandFailedError({ command: label, exitCode });
  }
});

const requireInput = Effect.fn("requireInput")(function* (inputPath: string, hint: string) {
  const fs = yield* FileSystem.FileSystem;
  if (!(yield* fs.exists(inputPath))) {
    return yield* new CliArchiveInputMissingError({ inputPath, hint });
  }
});

/** Installed runtimes cannot rely on pnpm's store layout surviving archival. */
const stageWebClient = Effect.fn("stageWebClient")(function* (source: string, target: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  yield* fs.copy(source, target);
  const maps = (yield* fs.readDirectory(target, { recursive: true })).filter((entry) =>
    entry.endsWith(".map"),
  );
  for (const entry of maps) {
    yield* fs.remove(path.join(target, entry), { force: true });
  }
});

const MacSigningConfig = Config.all({
  identity: Config.String("T3CODE_CLI_MAC_SIGN_IDENTITY").pipe(Config.option),
  // oxlint-disable-next-line t3code/prefer-redacted-config -- not the key: notarytool's --key takes the path of the .p8 file
  appleApiKey: Config.String("APPLE_API_KEY").pipe(Config.option),
  appleApiKeyId: Config.String("APPLE_API_KEY_ID").pipe(Config.option),
  appleApiIssuer: Config.String("APPLE_API_ISSUER").pipe(Config.option),
});

export class CliArchiveNotarizationRejectedError extends Schema.TaggedError<CliArchiveNotarizationRejectedError>()(
  "CliArchiveNotarizationRejectedError",
  { submissionId: Schema.String, status: Schema.String },
) {
  override get message(): string {
    return `Apple notarization ${this.submissionId} is ${this.status}, not Accepted.`;
  }
}

const NotarySubmission = Schema.Struct({
  id: Schema.NonEmptyString,
  status: Schema.optional(Schema.String),
});
// Final failures from Apple's Notary API. "In Progress" is pending and has no log yet.
const rejectedNotaryStatuses: ReadonlySet<string> = new Set(["Invalid", "Rejected"]);
const decodeNotarySubmission = Schema.decodeEffect(Schema.fromJsonString(NotarySubmission));

/** Notarization runs only for a Developer ID identity with all three App Store Connect key values. */
const resolveNotaryCredentials = Effect.fn("resolveNotaryCredentials")(function* () {
  const signing = yield* MacSigningConfig;
  const identity = Option.getOrUndefined(signing.identity)?.trim() || "-";
  const key = Option.getOrUndefined(signing.appleApiKey);
  const keyId = Option.getOrUndefined(signing.appleApiKeyId);
  const issuer = Option.getOrUndefined(signing.appleApiIssuer);
  const credentials =
    identity !== "-" && key && keyId && issuer
      ? Option.some(["--key", key, "--key-id", keyId, "--issuer", issuer])
      : Option.none<ReadonlyArray<string>>();
  return { identity, credentials };
});

const notarytool = Effect.fn("notarytool")(function* (
  args: ReadonlyArray<string>,
  credentials: ReadonlyArray<string>,
) {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const child = yield* spawner.spawn(
    ChildProcess.make("xcrun", ["notarytool", ...args, ...credentials, "--output-format", "json"], {
      stdout: "pipe",
      stderr: "inherit",
    }),
  );
  const [stdout, exitCode] = yield* Effect.all(
    [Stream.mkString(Stream.decodeText(child.stdout)), child.exitCode],
    { concurrency: "unbounded" },
  );
  const submission = yield* decodeNotarySubmission(stdout).pipe(Effect.option);
  const status = Option.getOrUndefined(submission)?.status;
  // A finished submission reports its status even when notarytool exits non-zero for it.
  if (Option.isSome(submission) && status !== undefined && rejectedNotaryStatuses.has(status)) {
    yield* runCommand(
      ChildProcess.make("xcrun", ["notarytool", "log", submission.value.id, ...credentials]),
      "notarytool log",
    ).pipe(Effect.ignore);
    return yield* new CliArchiveNotarizationRejectedError({
      submissionId: submission.value.id,
      status,
    });
  }
  if (Number(exitCode) !== 0 || Option.isNone(submission)) {
    return yield* new CliArchiveCommandFailedError({
      command: `notarytool ${args[0]}`,
      exitCode: Number(exitCode),
    });
  }
  return submission.value;
}, Effect.scoped);

const requireAccepted = Effect.fn("requireAccepted")(function* (
  submission: typeof NotarySubmission.Type,
) {
  if (submission.status !== "Accepted") {
    return yield* new CliArchiveNotarizationRejectedError({
      submissionId: submission.id,
      status: submission.status ?? "without a status",
    });
  }
  yield* Effect.log(`[cli-archive] Notarized cadre (${submission.id}).`);
});

/** Apple Silicon requires signed binaries; notarization's hardened runtime also requires every native addon signed. */
export const signMacArchiveContents = Effect.fn("signMacArchiveContents")(function* (input: {
  readonly repoRoot: string;
  readonly contentDir: string;
  readonly executablePath: string;
  readonly notarySubmissionFile: Option.Option<string>;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const { identity, credentials } = yield* resolveNotaryCredentials();
  const deferred = Option.getOrUndefined(input.notarySubmissionFile);
  // A stale id would let await-notarization approve bytes from an earlier build.
  if (deferred !== undefined) yield* fs.remove(deferred, { force: true });

  const entitlements = path.join(input.repoRoot, "cadre-server/resources/cli-entitlements.plist");
  const libraries = (yield* fs.readDirectory(input.contentDir, { recursive: true }))
    .filter(
      (entry) =>
        entry.endsWith(".node") ||
        entry.endsWith(".dylib") ||
        entry.endsWith("spawn-helper") ||
        entry.endsWith("t3-resource-monitor"),
    )
    .map((entry) => path.join(input.contentDir, entry));

  for (const target of [...libraries, input.executablePath]) {
    yield* runCommand(
      ChildProcess.make("codesign", [
        "--force",
        "--sign",
        identity,
        ...(identity === "-" ? [] : ["--options", "runtime", "--timestamp"]),
        ...(target === input.executablePath ? ["--entitlements", entitlements] : []),
        target,
      ]),
      `codesign ${path.relative(input.contentDir, target)}`,
    );
  }
  if (identity === "-") {
    yield* Effect.log("[cli-archive] Signed ad hoc (no T3CODE_CLI_MAC_SIGN_IDENTITY).");
    return;
  }
  if (Option.isNone(credentials)) {
    yield* Effect.logWarning(
      "[cli-archive] Developer ID signed but not notarized (missing APPLE_API_KEY*).",
    );
    return;
  }
  // notarytool requires an archive; bare executables rely on online tickets because they cannot be stapled.
  const notarizeZip = path.join(path.dirname(input.executablePath), ".notarize-t3.zip");
  yield* runCommand(
    ChildProcess.make("ditto", ["-c", "-k", "--keepParent", input.executablePath, notarizeZip]),
    "ditto (notarization zip)",
  );
  const submission = yield* notarytool(
    ["submit", notarizeZip, ...(deferred === undefined ? ["--wait"] : [])],
    credentials.value,
  ).pipe(Effect.ensuring(fs.remove(notarizeZip, { force: true }).pipe(Effect.ignore)));
  if (deferred === undefined) {
    yield* requireAccepted(submission);
    return;
  }
  // The ticket lives with Apple, not in the archive, so the archive bytes are final before approval.
  yield* fs.writeFileString(deferred, submission.id);
  yield* Effect.log(
    `[cli-archive] Submitted cadre for notarization (${submission.id}). Run await-notarization before publishing.`,
  );
});

/** Publication gate for a deferred submission: fails unless Apple accepted it. */
export const awaitCliNotarization = Effect.fn("awaitCliNotarization")(function* (
  submissionFile: string,
) {
  const fs = yield* FileSystem.FileSystem;
  const { credentials } = yield* resolveNotaryCredentials();
  const submitted = yield* fs.exists(submissionFile);
  if (Option.isNone(credentials)) {
    if (submitted) {
      return yield* new CliArchiveInputMissingError({
        inputPath: "T3CODE_CLI_MAC_SIGN_IDENTITY and APPLE_API_KEY*",
        hint: `${submissionFile} names a submission, but its credentials are not set.`,
      });
    }
    yield* Effect.log("[cli-archive] No notarization to await (signing or APPLE_API_KEY* unset).");
    return;
  }
  if (!submitted) {
    return yield* new CliArchiveInputMissingError({
      inputPath: submissionFile,
      hint: "Notarization is configured, but build-cli-archive recorded no submission.",
    });
  }
  const id = (yield* fs.readFileString(submissionFile)).trim();
  yield* requireAccepted(yield* notarytool(["wait", id], credentials.value));
});

const WindowsSigningConfig = Config.all({
  endpoint: Config.String("AZURE_TRUSTED_SIGNING_ENDPOINT").pipe(Config.option),
  accountName: Config.String("AZURE_TRUSTED_SIGNING_ACCOUNT_NAME").pipe(Config.option),
  certificateProfileName: Config.String("AZURE_TRUSTED_SIGNING_CERTIFICATE_PROFILE_NAME").pipe(
    Config.option,
  ),
});

const signWindowsExecutable = Effect.fn("signWindowsExecutable")(function* (
  executablePath: string,
) {
  const signing = yield* WindowsSigningConfig;
  const endpoint = Option.getOrUndefined(signing.endpoint);
  const accountName = Option.getOrUndefined(signing.accountName);
  const profile = Option.getOrUndefined(signing.certificateProfileName);
  if (!endpoint || !accountName || !profile) {
    yield* Effect.log("[cli-archive] Windows signing disabled (missing Azure Trusted Signing).");
    return;
  }
  if ((yield* HostProcess.Platform) !== "win32") {
    yield* signWithJsign(executablePath);
    yield* Effect.log("[cli-archive] Signed cadre.exe (Azure Trusted Signing via jsign).");
    return;
  }
  const quote = (value: string) => `'${value.replaceAll("'", "''")}'`;
  const script = [
    "$ErrorActionPreference = 'Stop';",
    "Invoke-TrustedSigning",
    `-Endpoint ${quote(endpoint)}`,
    `-CodeSigningAccountName ${quote(accountName)}`,
    `-CertificateProfileName ${quote(profile)}`,
    "-FileDigest 'SHA256'",
    "-TimestampRfc3161 'http://timestamp.acs.microsoft.com'",
    "-TimestampDigest 'SHA256'",
    `-Files ${quote(executablePath)}`,
  ].join(" ");
  yield* runCommand(
    ChildProcess.make("pwsh", ["-NoProfile", "-NonInteractive", "-Command", script]),
    "Invoke-TrustedSigning cadre.exe",
  );
  yield* Effect.log("[cli-archive] Signed cadre.exe (Azure Trusted Signing).");
});

const buildCliArchive = Effect.fn("buildCliArchive")(function* (input: {
  readonly platform: BuildPlatform;
  readonly arch: BuildArch;
  readonly version: string;
  readonly outputDir: string;
  readonly resourceMonitorDir: Option.Option<string>;
  readonly notarySubmissionFile: Option.Option<string>;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const repoRoot = yield* RepoRoot;
  const executableName = input.platform === "win" ? "cadre.exe" : "cadre";
  const binaryName = input.platform === "win" ? "cadre-server.exe" : "cadre-server";
  const targetDir = path.resolve(
    repoRoot,
    yield* Config.String("CARGO_TARGET_DIR").pipe(Config.withDefault("cadre-server/target")),
  );
  const os = { mac: "apple-darwin", linux: "unknown-linux-gnu", win: "pc-windows-msvc" }[
    input.platform
  ];
  const triple = (input.arch === "arm64" ? "aarch64" : "x86_64") + "-" + os;
  const host = yield* HostProcess.Platform;
  const native =
    (host === "win32" ? "win" : host === "darwin" ? "mac" : host) === input.platform &&
    (yield* HostProcess.Architecture) === input.arch;
  const builtExecutable = path.join(targetDir, native ? "" : triple, "release", binaryName);
  const webClient = path.join(repoRoot, "cadre-desktop/web/dist");
  yield* requireInput(
    builtExecutable,
    "Run cargo build --release --locked --manifest-path cadre-server/Cargo.toml" +
      (native ? "" : " --target " + triple),
  );
  yield* requireInput(
    path.join(webClient, "index.html"),
    "Run vp run --filter @t3tools/web build first.",
  );

  const stem = cliArchiveStem(input.version, input.platform, input.arch);
  const stageRoot = yield* fs.makeTempDirectoryScoped({ prefix: "t3-cli-archive-" });
  const contentDir = path.join(stageRoot, stem);
  yield* fs.makeDirectory(contentDir, { recursive: true });

  yield* Effect.log(`[cli-archive] Staging ${stem}...`);
  yield* fs.copyFile(builtExecutable, path.join(contentDir, executableName));
  yield* stageWebClient(webClient, path.join(contentDir, "client"));
  if (Option.isSome(input.resourceMonitorDir)) {
    yield* fs.copy(input.resourceMonitorDir.value, path.join(contentDir, "resource-monitor"));
  }
  const executablePath = path.join(contentDir, executableName);
  if (input.platform === "linux" && input.arch === "arm64") {
    const bytes = yield* fs.readFile(executablePath);
    yield* Effect.try({
      try: () => assertLinuxArm64PageCompatibility(bytes),
      catch: (cause) => new CliArchiveLinuxArm64PageError({ executablePath, cause }),
    });
  }
  if (input.platform === "mac") {
    yield* signMacArchiveContents({
      repoRoot,
      contentDir,
      executablePath,
      notarySubmissionFile: input.notarySubmissionFile,
    });
  } else if (input.platform === "win") {
    yield* signWindowsExecutable(executablePath);
  }
  if (input.platform !== "win") {
    yield* fs.chmod(executablePath, 0o755);
  }

  yield* fs.makeDirectory(input.outputDir, { recursive: true });
  const archivePath = path.join(
    input.outputDir,
    cliArchiveFileName(input.version, input.platform, input.arch),
  );
  yield* fs.remove(archivePath, { force: true });
  if (input.platform === "win" && host !== "win32") {
    yield* runCommand(
      ChildProcess.make("zip", ["-q", "-r", "-X", path.resolve(archivePath), stem], {
        cwd: stageRoot,
      }),
      "zip",
    );
  } else if (input.platform === "win") {
    // Windows ships bsdtar, which writes zip natively. Name it by path: under
    // the Git Bash shell CI uses, a bare `tar` is GNU tar, which neither
    // writes zip nor accepts a drive-letter path.
    yield* runCommand(
      ChildProcess.make(windowsSystemTar(), ["-a", "-c", "-f", archivePath, "-C", stageRoot, stem]),
      "tar (zip)",
    );
  } else {
    // npm rejects Linux hardlink entries; macOS pnpm clones and bsdtar lacks this flag.
    yield* runCommand(
      ChildProcess.make("tar", [
        ...(input.platform === "linux" ? ["--hard-dereference"] : []),
        "-czf",
        archivePath,
        "-C",
        stageRoot,
        stem,
      ]),
      "tar (gzip)",
    );
  }
  const stat = yield* fs.stat(archivePath);
  yield* Effect.log(`[cli-archive] Wrote ${archivePath} (${String(stat.size)} bytes).`);
  return archivePath;
});

const command = Command.make(
  "build-cli-archive",
  {
    platform: Flag.Literals("platform", BuildPlatform.literals),
    arch: Flag.Literals("arch", BuildArch.literals),
    version: Flag.String("version").pipe(
      Flag.withDescription("Release version for the archive name."),
    ),
    outputDir: Flag.String("output-dir").pipe(Flag.withDefault("release-cli")),
    resourceMonitorDir: Flag.String("resource-monitor-dir").pipe(
      Flag.withDescription("Optional directory with native resource monitors."),
      Flag.optional,
    ),
    notarySubmissionFile: Flag.String("notary-submission-file").pipe(
      Flag.withDescription(
        "macOS: submit for notarization without waiting and write the submission id here. Publish only after await-notarization succeeds.",
      ),
      Flag.optional,
    ),
  },
  (input) => buildCliArchive(input).pipe(Effect.scoped),
).pipe(
  Command.withDescription("Package the cadre single-executable into a per-platform archive."),
  Command.withSubcommands([
    Command.make(
      "await-notarization",
      { submissionFile: Flag.String("submission-file") },
      (input) => awaitCliNotarization(input.submissionFile),
    ).pipe(
      Command.withDescription(
        "Wait for a --notary-submission-file submission; fail unless Accepted.",
      ),
    ),
  ]),
);

if (import.meta.main) {
  Command.run(command, { version: "0.0.0" }).pipe(
    Effect.provide(Layer.mergeAll(Logger.layer([Logger.consolePretty()]), NodeServices.layer)),
    NodeRuntime.runMain,
  );
}
