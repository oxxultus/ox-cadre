#!/usr/bin/env node
// oxlint-disable effecttsgo/node-builtin-import -- Node's typed junction API avoids Windows symlink privileges while keeping the probe isolated.

import * as NodeFSP from "node:fs/promises";
import * as NodeCrypto from "node:crypto";
import * as NodeModule from "node:module";
import { macOfficeUnpackPatterns } from "./lib/mac-update-assets.ts";
// plist is CommonJS; Node cannot load its named exports from an ES module.
import Plist from "plist";

import { getRawHeader, listPackage, statFile, type DirectoryRecord } from "@electron/asar";

import { fromYaml } from "@t3tools/shared/schemaYaml";
import * as HostProcess from "@t3tools/shared/HostProcess";
import { clerkFrontendApiHostnameFromPublishableKey } from "@t3tools/shared/relayAuth";
import { resolveSpawnCommand } from "@t3tools/shared/shell";
import rootPackageJson from "../package.json" with { type: "json" };
import desktopPackageJson from "../cadre-desktop/electron/package.json" with { type: "json" };
import gnomeCaptureBundle from "../cadre-desktop/electron/gnome-extension/bundle.json" with { type: "json" };
import serverPackageJson from "../cadre-server/package.json" with { type: "json" };

import {
  ReleasePackageManifestError,
  releasePackageFiles,
  updateReleasePackageVersions,
} from "./update-release-package-versions.ts";
import { applyWebBrandAssets } from "./apply-web-brand-assets.ts";
import {
  BRAND_ASSET_PATHS,
  resolveWebAssetBrandForChannel,
  type WebAssetBrand,
} from "./lib/brand-assets.ts";
import { getDefaultBuildArch } from "./lib/build-target-arch.ts";
import { loadRepoEnv } from "./lib/public-config.ts";
import { selectDesktopRuntimeExternalDependencies } from "./lib/desktop-external-packages.ts";
import { resolveCatalogDependencies } from "./lib/resolve-catalog.ts";
import { resolveTaggedSourceVersion } from "./lib/tagged-source-version.ts";

import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Config from "effect/Config";
import { resolveEntryType } from "@t3tools/shared/directoryEntries";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Option from "effect/Option";
import type { PlatformError } from "effect/PlatformError";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { Command, Flag } from "effect/cli";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

const LINUX_ICON_SIZES = [16, 22, 24, 32, 48, 64, 128, 256, 512] as const;
const DESKTOP_APP_ID = "com.oxxultus.cadre";
const APPLE_TEAM_ID_PATTERN = /^[A-Z0-9]{10}$/u;

const BuildPlatform = Schema.Literals(["mac", "linux", "win"]);
const BuildArch = Schema.Literals(["arm64", "x64", "universal"]);

const WorkspaceConfig = Schema.Struct({
  catalog: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  overrides: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  patchedDependencies: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  allowBuilds: Schema.optional(Schema.Record(Schema.String, Schema.Boolean)),
});
type WorkspaceConfig = typeof WorkspaceConfig.Type;

const StageWorkspaceConfig = Schema.Struct({
  enableGlobalVirtualStore: Schema.optional(Schema.Boolean),
  supportedArchitectures: Schema.Struct({
    os: Schema.Array(Schema.String),
    cpu: Schema.Array(Schema.String),
    libc: Schema.optional(Schema.Array(Schema.String)),
  }),
  // pnpm 11 reads build approvals only from pnpm-workspace.yaml; omission fails staged lifecycle installs.
  allowBuilds: Schema.optional(Schema.Record(Schema.String, Schema.Boolean)),
  patchedDependencies: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  overrides: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  packageExtensions: Schema.optional(
    Schema.Record(
      Schema.String,
      Schema.Struct({
        peerDependenciesMeta: Schema.Record(
          Schema.String,
          Schema.Struct({ optional: Schema.Boolean }),
        ),
      }),
    ),
  ),
  nodeLinker: Schema.optional(Schema.Literals(["hoisted"])),
});
type StageWorkspaceConfig = typeof StageWorkspaceConfig.Type;

// TypeScript is a typings-only peer; pnpm auto-installation would ship a compiler.
const STAGE_PACKAGE_EXTENSIONS = {
  "electron-webauthn": { peerDependenciesMeta: { typescript: { optional: true } } },
  "@electron-webauthn/macos": { peerDependenciesMeta: { typescript: { optional: true } } },
} as const;

const RepoRoot = Effect.service(Path.Path).pipe(
  Effect.flatMap((path) => path.fromFileUrl(new URL("..", import.meta.url))),
);
const encodeJsonString = Schema.encodeEffect(Schema.fromJsonString(Schema.Unknown));
const decodeReleasePackageManifest = Schema.decodeEffect(
  Schema.fromJsonString(Schema.Record(Schema.String, Schema.Unknown)),
);
const decodeWorkspaceConfig = Schema.decodeEffect(fromYaml(WorkspaceConfig));
const encodeStageWorkspaceConfig = Schema.encodeEffect(fromYaml(StageWorkspaceConfig));

export const readWorkspaceConfig = Effect.fn("readWorkspaceConfig")(function* () {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const repoRoot = yield* RepoRoot;
  const workspaceYaml = yield* fs.readFileString(path.join(repoRoot, "pnpm-workspace.yaml"));
  return yield* decodeWorkspaceConfig(workspaceYaml);
});

interface DesktopBuildIconAssets {
  readonly macIconPng: string;
  readonly linuxIconPng: string;
  readonly windowsIconIco: string;
}

interface PlatformConfig {
  readonly cliFlag: "--mac" | "--linux" | "--win";
  readonly defaultTarget: string;
  readonly archChoices: ReadonlyArray<typeof BuildArch.Type>;
}

export function resolveResourceMonitorRustTargets(
  platform: typeof BuildPlatform.Type,
  arch: typeof BuildArch.Type,
): ReadonlyArray<string> {
  if (platform === "mac") {
    if (arch === "universal") {
      return ["aarch64-apple-darwin", "x86_64-apple-darwin"];
    }
    return [arch === "arm64" ? "aarch64-apple-darwin" : "x86_64-apple-darwin"];
  }
  if (platform === "linux") {
    return [arch === "arm64" ? "aarch64-unknown-linux-gnu" : "x86_64-unknown-linux-gnu"];
  }
  return [arch === "arm64" ? "aarch64-pc-windows-msvc" : "x86_64-pc-windows-msvc"];
}

export function resourceMonitorExecutableName(platform: typeof BuildPlatform.Type): string {
  return platform === "win" ? "t3-resource-monitor.exe" : "t3-resource-monitor";
}

const PLATFORM_CONFIG: Record<typeof BuildPlatform.Type, PlatformConfig> = {
  mac: {
    cliFlag: "--mac",
    defaultTarget: "dmg",
    archChoices: ["arm64", "x64", "universal"],
  },
  linux: {
    cliFlag: "--linux",
    defaultTarget: "AppImage",
    archChoices: ["x64", "arm64"],
  },
  win: {
    cliFlag: "--win",
    defaultTarget: "nsis",
    archChoices: ["x64", "arm64"],
  },
};

interface BuildCliInput {
  readonly platform: Option.Option<typeof BuildPlatform.Type>;
  readonly target: Option.Option<string>;
  readonly arch: Option.Option<typeof BuildArch.Type>;
  readonly buildVersion: Option.Option<string>;
  readonly outputDir: Option.Option<string>;
  readonly skipBuild: Option.Option<boolean>;
  readonly keepStage: Option.Option<boolean>;
  readonly signed: Option.Option<boolean>;
  readonly verbose: Option.Option<boolean>;
  readonly mockUpdates: Option.Option<boolean>;
  readonly mockUpdateServerPort: Option.Option<number>;
  readonly wslRuntime: Option.Option<string>;
}

function detectHostBuildPlatform(hostPlatform: string): typeof BuildPlatform.Type | undefined {
  if (hostPlatform === "darwin") return "mac";
  if (hostPlatform === "linux") return "linux";
  if (hostPlatform === "win32") return "win";
  return undefined;
}

const getDefaultArch = Effect.fn("getDefaultArch")(function* (platform: typeof BuildPlatform.Type) {
  const config = PLATFORM_CONFIG[platform];
  if (!config) {
    return "x64";
  }

  return yield* getDefaultBuildArch(platform, config);
});

export class MacPasskeySigningConfigurationResolutionError extends Schema.TaggedError<MacPasskeySigningConfigurationResolutionError>()(
  "MacPasskeySigningConfigurationResolutionError",
  {
    cause: Schema.Defect(),
  },
) {
  static fromCause(
    cause: unknown,
  ): MacPasskeySigningConfigurationError | MacPasskeySigningConfigurationResolutionError {
    return isMacPasskeySigningConfigurationError(cause)
      ? cause
      : new MacPasskeySigningConfigurationResolutionError({ cause });
  }

  override get message(): string {
    return "Failed to resolve macOS passkey signing configuration.";
  }
}

export class StagePackageMutationOutsideStageError extends Schema.TaggedError<StagePackageMutationOutsideStageError>()(
  "StagePackageMutationOutsideStageError",
  {
    stageDir: Schema.String,
    targetPath: Schema.String,
    resolvedPath: Schema.String,
    operation: Schema.String,
  },
) {
  override get message(): string {
    return `Refusing to ${this.operation} outside stage directory (${this.stageDir}): ${this.targetPath} resolves to ${this.resolvedPath}`;
  }
}

export class KeyringNativePackageMissingError extends Schema.TaggedError<KeyringNativePackageMissingError>()(
  "KeyringNativePackageMissingError",
  {
    packageName: Schema.String,
    binaryFileName: Schema.String,
    packageEntryPath: Schema.String,
    platform: BuildPlatform,
    arch: BuildArch,
    cause: Schema.Defect(),
  },
) {
  override get message(): string {
    return `Keyring native package is missing: ${this.packageName}`;
  }
}

export class ClerkPasskeyNativePackageMissingError extends Schema.TaggedError<ClerkPasskeyNativePackageMissingError>()(
  "ClerkPasskeyNativePackageMissingError",
  {
    packageName: Schema.String,
    binaryFileName: Schema.String,
    packageEntryPath: Schema.String,
    platform: BuildPlatform,
    arch: BuildArch,
    cause: Schema.Defect(),
  },
) {
  override get message(): string {
    return `Clerk passkey native package is missing: ${this.packageName}`;
  }
}

export class UnsupportedHostBuildPlatformError extends Schema.TaggedError<UnsupportedHostBuildPlatformError>()(
  "UnsupportedHostBuildPlatformError",
  {
    hostPlatform: Schema.String,
  },
) {
  override get message(): string {
    return `Unsupported host platform '${this.hostPlatform}'.`;
  }
}

export class UnsupportedDesktopBuildArchitectureError extends Schema.TaggedError<UnsupportedDesktopBuildArchitectureError>()(
  "UnsupportedDesktopBuildArchitectureError",
  {
    platform: BuildPlatform,
    arch: BuildArch,
    supportedArchitectures: Schema.Array(BuildArch),
  },
) {
  override get message(): string {
    return `Unsupported architecture '${this.arch}' for ${this.platform}.`;
  }
}

const InvalidMockUpdateServerPortReason = Schema.Literals([
  "not-numeric",
  "not-integer",
  "out-of-range",
]);

export class InvalidMockUpdateServerPortError extends Schema.TaggedError<InvalidMockUpdateServerPortError>()(
  "InvalidMockUpdateServerPortError",
  {
    reason: InvalidMockUpdateServerPortReason,
    inputLength: Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)),
    cause: Schema.Defect(),
  },
) {
  override get message(): string {
    return "Invalid mock update server port.";
  }

  static fromConfigValue(configuredPort: string, cause: unknown) {
    return new InvalidMockUpdateServerPortError({
      reason: invalidMockUpdateServerPortReason(configuredPort),
      inputLength: configuredPort.length,
      cause,
    });
  }
}

export class DesktopBuildManifestRestoreError extends Schema.TaggedError<DesktopBuildManifestRestoreError>()(
  "DesktopBuildManifestRestoreError",
  { failures: Schema.Array(ReleasePackageManifestError) },
) {
  override get message(): string {
    return `Failed to restore release manifests: ${this.failures.map((failure) => failure.filePath).join(", ")}`;
  }
}

export class BuildCommandFailedError extends Schema.TaggedError<BuildCommandFailedError>()(
  "BuildCommandFailedError",
  {
    command: Schema.String,
    exitCode: Schema.Int,
    stdoutTail: Schema.optionalKey(Schema.String),
    stderrTail: Schema.optionalKey(Schema.String),
  },
) {
  override get message(): string {
    const outputSections = [
      `Command: ${this.command}`,
      formatOutputSection("stdout", this.stdoutTail ?? ""),
      formatOutputSection("stderr", this.stderrTail ?? ""),
    ].filter((section): section is string => section !== undefined);
    const outputSuffix = outputSections.length > 0 ? `\n\n${outputSections.join("\n\n")}` : "";
    return `Command exited with non-zero exit code (${this.exitCode})${outputSuffix}`;
  }
}

export const LINUX_DESKTOP_BUILD_PREREQUISITES = [
  { id: "cargo", description: "Rust compiler and Cargo", packages: ["cargo", "rustc"] },
  { id: "rust-target", description: "Requested Rust standard library", packages: [] },
  { id: "cc", description: "C/C++ build toolchain", packages: ["build-essential"] },
  { id: "make", description: "Make", packages: ["build-essential"] },
  {
    id: "libsecret",
    description: "libsecret development headers and pkg-config",
    packages: ["libsecret-1-dev", "pkg-config"],
  },
  { id: "imagemagick", description: "ImageMagick", packages: ["imagemagick"] },
] as const;

export class LinuxDesktopBuildPrerequisitesMissingError extends Schema.TaggedError<LinuxDesktopBuildPrerequisitesMissingError>()(
  "LinuxDesktopBuildPrerequisitesMissingError",
  {
    missing: Schema.Array(Schema.String),
    rustTarget: Schema.String,
  },
) {
  override get message(): string {
    const missingRequirements = LINUX_DESKTOP_BUILD_PREREQUISITES.filter((requirement) =>
      this.missing.includes(requirement.id),
    );
    const details = missingRequirements
      .map((requirement) =>
        requirement.packages.length > 0
          ? `  - ${requirement.description} (${requirement.packages.join(", ")})`
          : `  - ${requirement.description}`,
      )
      .join("\n");
    const packages = [
      ...new Set(missingRequirements.flatMap((requirement) => requirement.packages)),
    ];
    return [
      "Linux desktop build prerequisites are missing:",
      details,
      "",
      ...(packages.length > 0
        ? ["On Ubuntu/Debian, install them with:", `  sudo apt-get install ${packages.join(" ")}`]
        : []),
      ...(this.missing.includes("rust-target")
        ? ["Add the requested Rust target with:", `  rustup target add ${this.rustTarget}`]
        : []),
      "",
      "For other distributions, see docs/operations/00_development.md#linux-appimage-prerequisites.",
      "Then rerun `vp run dist:desktop:linux`.",
    ].join("\n");
  }
}

const MAC_DESKTOP_BUILD_PREREQUISITES = [
  { id: "rust", description: "Rust/Cargo and the requested Rust target" },
  { id: "clang", description: "Xcode Command Line Tools (clang)" },
  { id: "make", description: "Xcode Command Line Tools (make)" },
  { id: "sips", description: "macOS image tool (sips)" },
  { id: "iconutil", description: "macOS icon tool (iconutil)" },
  { id: "lipo", description: "Xcode universal-binary tool (lipo)" },
] as const;

export class MacDesktopBuildPrerequisitesMissingError extends Schema.TaggedError<MacDesktopBuildPrerequisitesMissingError>()(
  "MacDesktopBuildPrerequisitesMissingError",
  {
    missing: Schema.Array(Schema.String),
    rustTargets: Schema.Array(Schema.String),
  },
) {
  override get message(): string {
    const details = MAC_DESKTOP_BUILD_PREREQUISITES.filter((requirement) =>
      this.missing.includes(requirement.id),
    )
      .map((requirement) => `  - ${requirement.description}`)
      .join("\n");
    return [
      "macOS desktop build prerequisites are missing:",
      details,
      "",
      "Install Apple's build tools with:",
      "  xcode-select --install",
      "Install Rust from https://rustup.rs, then add the requested target(s):",
      `  rustup target add ${this.rustTargets.join(" ")}`,
      "",
      "Then rerun the desktop artifact command.",
    ].join("\n");
  }
}

const WINDOWS_DESKTOP_BUILD_PREREQUISITES = [
  { id: "rust", description: "Rust/Cargo and the requested MSVC Rust target" },
  { id: "python", description: "Python 3 for node-gyp" },
  {
    id: "msvc",
    description: "Visual Studio Build Tools with C++, Windows SDK, and Spectre libraries",
  },
  { id: "tar", description: "tar to inspect the bundled WSL runtime archive" },
] as const;

export class WindowsDesktopBuildPrerequisitesMissingError extends Schema.TaggedError<WindowsDesktopBuildPrerequisitesMissingError>()(
  "WindowsDesktopBuildPrerequisitesMissingError",
  {
    missing: Schema.Array(Schema.String),
    rustTarget: Schema.String,
  },
) {
  override get message(): string {
    const details = WINDOWS_DESKTOP_BUILD_PREREQUISITES.filter((requirement) =>
      this.missing.includes(requirement.id),
    )
      .map((requirement) => `  - ${requirement.description}`)
      .join("\n");
    return [
      "Windows desktop build prerequisites are missing:",
      details,
      "",
      "Install Rust from https://rustup.rs and add the requested target:",
      `  rustup target add ${this.rustTarget}`,
      "Install Python 3 and the Visual Studio Build Tools components listed in",
      "docs/operations/00_development.md#windows-installer-prerequisites.",
      "",
      "Then rerun the desktop artifact command.",
    ].join("\n");
  }
}

class InvalidRustServerError extends Schema.TaggedError<InvalidRustServerError>()(
  "InvalidRustServerError",
  { binary: Schema.String },
) {
  override get message(): string {
    return `Expected a compiled Cadre server executable at ${this.binary}. Build without --skip-build or set CADRE_BUNDLED_RUST_SERVER to an absolute executable path.`;
  }
}

export class ResourceMonitorBuildOutputMissingError extends Schema.TaggedError<ResourceMonitorBuildOutputMissingError>()(
  "ResourceMonitorBuildOutputMissingError",
  {
    binaryPath: Schema.String,
    rustTarget: Schema.String,
    platform: BuildPlatform,
    arch: BuildArch,
  },
) {
  override get message(): string {
    return `Resource monitor build for ${this.rustTarget} did not produce ${this.binaryPath}.`;
  }
}

const desktopIconPlatformNames = {
  mac: "macOS",
  linux: "Linux",
  win: "Windows",
} satisfies Record<typeof BuildPlatform.Type, string>;

export class LinuxBrowserSecretHostError extends Schema.TaggedError<LinuxBrowserSecretHostError>()(
  "LinuxBrowserSecretHostError",
  { hostPlatform: Schema.String },
) {
  override get message(): string {
    return `Linux desktop builds must run on a Linux host: the browser secret helper links against libsecret and cannot be built on '${this.hostPlatform}'.`;
  }
}

export class DesktopIconSourceMissingError extends Schema.TaggedError<DesktopIconSourceMissingError>()(
  "DesktopIconSourceMissingError",
  {
    platform: BuildPlatform,
    sourcePath: Schema.String,
  },
) {
  override get message(): string {
    return `Desktop ${desktopIconPlatformNames[this.platform]} icon source is missing at ${this.sourcePath}`;
  }
}

export class DesktopDmgBackgroundSourceMissingError extends Schema.TaggedError<DesktopDmgBackgroundSourceMissingError>()(
  "DesktopDmgBackgroundSourceMissingError",
  {
    channel: Schema.Literals(["latest", "nightly"]),
    sourcePath: Schema.String,
  },
) {
  override get message(): string {
    return `Desktop ${this.channel} DMG background source is missing at ${this.sourcePath}`;
  }
}

export class BundledClientAssetsMissingError extends Schema.TaggedError<BundledClientAssetsMissingError>()(
  "BundledClientAssetsMissingError",
  {
    indexPath: Schema.String,
    missingFiles: Schema.Array(Schema.String),
  },
) {
  override get message(): string {
    const preview = this.missingFiles.slice(0, 6).join(", ");
    const suffix = this.missingFiles.length > 6 ? ` (+${this.missingFiles.length - 6} more)` : "";
    return `Bundled client references missing files in ${this.indexPath}: ${preview}${suffix}. Rebuild web/server artifacts.`;
  }
}

export class UnsupportedDesktopBuildPlatformError extends Schema.TaggedError<UnsupportedDesktopBuildPlatformError>()(
  "UnsupportedDesktopBuildPlatformError",
  {
    platform: Schema.String,
  },
) {
  override get message(): string {
    return `Unsupported platform '${this.platform}'.`;
  }
}

const dependencyResolutionDescriptions = {
  "server-production": "production dependencies",
  "workspace-overrides": "overrides",
  "desktop-runtime": "desktop runtime dependencies",
} as const;
const DependencyResolutionKind = Schema.Literals([
  "server-production",
  "workspace-overrides",
  "desktop-runtime",
]);

export class DesktopBuildDependencyResolutionError extends Schema.TaggedError<DesktopBuildDependencyResolutionError>()(
  "DesktopBuildDependencyResolutionError",
  {
    kind: DependencyResolutionKind,
    manifestPath: Schema.String,
    cause: Schema.Defect(),
  },
) {
  override get message(): string {
    return `Could not resolve ${dependencyResolutionDescriptions[this.kind]} from ${this.manifestPath}.`;
  }
}

const DesktopBuildInputArtifact = Schema.Literals([
  "desktop-dist",
  "desktop-resources",
  "server-dist",
  "bundled-server-client",
]);
type DesktopBuildInputArtifact = typeof DesktopBuildInputArtifact.Type;
const desktopBuildInputArtifactNames = {
  "desktop-dist": "desktopDist",
  "desktop-resources": "desktopResources",
  "server-dist": "serverDist",
  "bundled-server-client": "bundled server client",
} satisfies Record<DesktopBuildInputArtifact, string>;

/** Effect is always inlined; absence signals externalized dependencies beyond the sidecar runtime closure. */
export class BundleNotSelfContainedError extends Schema.TaggedError<BundleNotSelfContainedError>()(
  "BundleNotSelfContainedError",
  { exitCode: Schema.Number, output: Schema.String },
) {
  override get message(): string {
    return `The packaged Cadre runtime failed validation (exit ${this.exitCode}).
${this.output}`;
  }
}

export class MissingDesktopBuildInputError extends Schema.TaggedError<MissingDesktopBuildInputError>()(
  "MissingDesktopBuildInputError",
  {
    artifact: DesktopBuildInputArtifact,
    artifactPath: Schema.String,
    buildCommand: Schema.Literal("vp run build:desktop"),
  },
) {
  override get message(): string {
    return `Missing ${desktopBuildInputArtifactNames[this.artifact]} at ${this.artifactPath}. Run '${this.buildCommand}' first.`;
  }
}

export class MacProvisioningProfileNotFoundError extends Schema.TaggedError<MacProvisioningProfileNotFoundError>()(
  "MacProvisioningProfileNotFoundError",
  {
    provisioningProfilePath: Schema.String,
  },
) {
  override get message(): string {
    return `macOS provisioning profile not found: ${this.provisioningProfilePath}`;
  }
}

export class DesktopBuildDistDirectoryMissingError extends Schema.TaggedError<DesktopBuildDistDirectoryMissingError>()(
  "DesktopBuildDistDirectoryMissingError",
  {
    distPath: Schema.String,
    platform: BuildPlatform,
    arch: BuildArch,
  },
) {
  override get message(): string {
    return `Build completed but dist directory was not found at ${this.distPath}`;
  }
}

export class DesktopBuildArtifactCopyError extends Schema.TaggedError<DesktopBuildArtifactCopyError>()(
  "DesktopBuildArtifactCopyError",
  { from: Schema.String, to: Schema.String, cause: Schema.Defect() },
) {
  override get message(): string {
    return `Failed to copy build artifact ${this.from} to ${this.to}.`;
  }
}

export class DesktopBuildNoArtifactsProducedError extends Schema.TaggedError<DesktopBuildNoArtifactsProducedError>()(
  "DesktopBuildNoArtifactsProducedError",
  {
    distPath: Schema.String,
    platform: BuildPlatform,
    arch: BuildArch,
  },
) {
  override get message(): string {
    return `Build completed but no files were produced in ${this.distPath}`;
  }
}

export class WslRuntimeArchiveMissingError extends Schema.TaggedError<WslRuntimeArchiveMissingError>()(
  "WslRuntimeArchiveMissingError",
  {
    archivePath: Schema.String,
  },
) {
  override get message(): string {
    return `WSL runtime archive not found at ${this.archivePath}.`;
  }
}

const WindowsPackagedPayloadValidationReason = Schema.Literals([
  "packaged-app-missing",
  "sidecar-missing",
  "sidecar-invalid",
  "unpacked-native-missing",
  "resource-monitor-missing",
  "wsl-runtime-missing",
  "wsl-runtime-invalid",
  "file-limit-exceeded",
]);

export class WindowsPackagedPayloadValidationError extends Schema.TaggedError<WindowsPackagedPayloadValidationError>()(
  "WindowsPackagedPayloadValidationError",
  {
    reason: WindowsPackagedPayloadValidationReason,
    packagedAppDir: Schema.String,
    missingFiles: Schema.optionalKey(Schema.Array(Schema.String)),
    fileCount: Schema.optionalKey(Schema.Int),
    fileLimit: Schema.optionalKey(Schema.Int),
    cause: Schema.optionalKey(Schema.Defect()),
  },
) {
  override get message(): string {
    if (this.reason === "file-limit-exceeded") {
      return `Windows packaged payload contains ${String(this.fileCount)} files; expected at most ${String(this.fileLimit)}.`;
    }
    if (this.reason === "unpacked-native-missing") {
      return `Windows server sidecar is missing ${String(this.missingFiles?.length ?? 0)} unpacked native files.`;
    }
    if (this.reason === "resource-monitor-missing") {
      return "Windows packaged payload is missing the resource monitor executable.";
    }
    if (this.reason === "wsl-runtime-missing") {
      return "Windows packaged payload is missing the WSL runtime archive or SHA-256 sidecar.";
    }
    if (this.reason === "wsl-runtime-invalid") {
      return "Windows packaged payload contains an invalid WSL runtime archive.";
    }
    if (this.reason === "sidecar-invalid") {
      return "Windows packaged payload contains an invalid server.asar sidecar.";
    }
    if (this.reason === "sidecar-missing") {
      return "Windows packaged payload is missing resources/server.asar.";
    }
    return `Windows packaged application directory was not found at ${this.packagedAppDir}.`;
  }
}

export class LinuxIconResizeError extends Schema.TaggedError<LinuxIconResizeError>()(
  "LinuxIconResizeError",
  {
    operation: Schema.Literal("resize"),
    iconSize: Schema.Int,
    primaryTool: Schema.Literal("magick"),
    fallbackTool: Schema.Literal("convert"),
    cause: Schema.Defect(),
  },
) {
  override get message(): string {
    return `Failed to ${this.operation} the Linux desktop icon to ${this.iconSize}x${this.iconSize} with \`${this.primaryTool}\` or \`${this.fallbackTool}\`. Install ImageMagick so either tool is available.`;
  }
}

const collectStreamAsString = <E>(stream: Stream.Stream<Uint8Array, E>): Effect.Effect<string, E> =>
  stream.pipe(
    Stream.decodeText(),
    Stream.runFold(
      () => "",
      (acc, chunk) => acc + chunk,
    ),
  );

const COMMAND_OUTPUT_TAIL_LENGTH = 20_000;

function appendOutputTail(acc: string, chunk: string): string {
  const next = acc + chunk;
  return next.length > COMMAND_OUTPUT_TAIL_LENGTH ? next.slice(-COMMAND_OUTPUT_TAIL_LENGTH) : next;
}

function formatOutputSection(label: string, output: string): string | undefined {
  const trimmed = output.trim();
  if (!trimmed) return undefined;
  return `${label} tail:\n${trimmed}`;
}

const collectCommandStream = <E>(
  stream: Stream.Stream<Uint8Array, E>,
  output: NodeJS.WriteStream,
  verbose: boolean,
): Effect.Effect<string, E> =>
  stream.pipe(
    Stream.decodeText(),
    Stream.runFoldEffect(
      () => "",
      (acc, chunk) =>
        Effect.as(
          verbose ? Effect.sync(() => output.write(chunk)) : Effect.void,
          appendOutputTail(acc, chunk),
        ),
    ),
  );

const spawnAndCollectOutput = Effect.fn("spawnAndCollectOutput")(function* (
  command: ChildProcess.Command,
) {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const child = yield* spawner.spawn(command);

  const [stdout, stderr, exitCode] = yield* Effect.all(
    [
      collectStreamAsString(child.stdout),
      collectStreamAsString(child.stderr),
      child.exitCode.pipe(Effect.map(Number)),
    ],
    { concurrency: "unbounded" },
  );

  return { stdout, stderr, exitCode } as const;
});

const resolveGitCommitHash = Effect.fn("resolveGitCommitHash")(function* (repoRoot: string) {
  const result = yield* spawnAndCollectOutput(
    ChildProcess.make("git", ["rev-parse", "--short=12", "HEAD"], {
      cwd: repoRoot,
    }),
  ).pipe(
    Effect.orElseSucceed(() => ({
      stdout: "",
      stderr: "",
      exitCode: 1,
    })),
  );

  if (result.exitCode !== 0) {
    return "unknown";
  }
  const hash = result.stdout.trim();
  if (!/^[0-9a-f]{7,40}$/i.test(hash)) {
    return "unknown";
  }
  return hash.toLowerCase();
});

const resolvePythonForNodeGyp = Effect.fn("resolvePythonForNodeGyp")(function* () {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const hostPlatform = yield* HostProcess.Platform;
  const env = yield* Config.all({
    configuredPython: Config.String("npm_config_python").pipe(
      Config.orElse(() => Config.String("PYTHON")),
      Config.option,
    ),
    localAppData: Config.String("LOCALAPPDATA").pipe(Config.option),
  });
  const isPython3 = (candidate: string) =>
    spawnAndCollectOutput(
      ChildProcess.make(candidate, [
        "-c",
        "import sys; raise SystemExit(0 if sys.version_info.major == 3 else 1)",
      ]),
    ).pipe(
      Effect.map((result) => result.exitCode === 0),
      Effect.orElseSucceed(() => false),
    );
  const configured = Option.getOrUndefined(env.configuredPython);
  if (configured && (yield* fs.exists(configured)) && (yield* isPython3(configured))) {
    return configured;
  }

  if (hostPlatform === "win32") {
    const localAppData = Option.getOrUndefined(env.localAppData);
    if (localAppData) {
      for (const version of ["Python313", "Python312", "Python311", "Python310"]) {
        const candidate = path.join(localAppData, "Programs", "Python", version, "python.exe");
        if ((yield* fs.exists(candidate)) && (yield* isPython3(candidate))) {
          return candidate;
        }
      }
    }
  }

  const probe = yield* spawnAndCollectOutput(
    ChildProcess.make("python", ["-c", "import sys;print(sys.executable)"]),
  ).pipe(
    Effect.orElseSucceed(() => ({
      stdout: "",
      stderr: "",
      exitCode: 1,
    })),
  );

  if (probe.exitCode !== 0) {
    return undefined;
  }

  const executable = probe.stdout.trim();
  if (!executable || !(yield* fs.exists(executable)) || !(yield* isPython3(executable))) {
    return undefined;
  }

  return executable;
});

interface ResolvedBuildOptions {
  readonly platform: typeof BuildPlatform.Type;
  readonly target: string;
  readonly arch: typeof BuildArch.Type;
  readonly version: string | undefined;
  readonly outputDir: string;
  readonly skipBuild: boolean;
  readonly keepStage: boolean;
  readonly signed: boolean;
  readonly verbose: boolean;
  readonly mockUpdates: boolean;
  readonly mockUpdateServerPort: number | undefined;
  readonly wslRuntime: string | undefined;
}

interface StagePackageJson {
  readonly name: string;
  readonly version: string;
  readonly buildVersion: string;
  readonly t3codeCommitHash: string;
  readonly t3codeWebAuthn?: MacWebAuthnEntitlements;
  readonly private: true;
  readonly packageManager: string;
  readonly description: string;
  readonly license: string;
  readonly homepage: string;
  readonly author: string;
  readonly main: string;
  readonly build: Record<string, unknown>;
  readonly dependencies: Record<string, unknown>;
  readonly devDependencies: {
    readonly electron: string;
  };
}

export const STAGE_INSTALL_ARGS = ["install", "--prod"] as const;
export const DESKTOP_ELECTRON_LANGUAGES = ["en-US"] as const;
export const DESKTOP_FILE_EXCLUSIONS = [
  // Cursor walks from argv[1] to platform assets; helpers and native addons need real paths outside ASAR.
  "!**/node_modules/@cursor/sdk-*/**/*",
  "!cadre-desktop/electron/prod-resources/cursor-sdk",
  "!cadre-desktop/electron/prod-resources/cursor-sdk/**/*",
  // The installed Claude CLI is supplied explicitly; exclude optional bundled executables, retaining SDK JavaScript.
  "!**/node_modules/@anthropic-ai/claude-agent-sdk-*/**/*",
  "!**/*.map",
  "!**/*.d.cts",
  "!cadre-desktop/electron/resources/browser-secret",
  "!cadre-desktop/electron/resources/browser-secret/**/*",
  "!cadre-desktop/electron/prod-resources/browser-secret",
  "!cadre-desktop/electron/prod-resources/browser-secret/**/*",
  "!cadre-desktop/electron/resources/speech-native",
  "!cadre-desktop/electron/resources/speech-native/**/*",
  "!cadre-desktop/electron/prod-resources/speech-native",
  "!cadre-desktop/electron/prod-resources/speech-native/**/*",
  "!cadre-desktop/electron/prod-resources/apple-speech",
  "!cadre-desktop/electron/prod-resources/apple-speech/**/*",
  "!cadre-desktop/electron/prod-resources/windows-server",
  "!cadre-desktop/electron/prod-resources/windows-server/**/*",
  "!cadre-desktop/electron/prod-resources/wsl-runtime.tar.gz",
  "!cadre-desktop/electron/prod-resources/wsl-runtime.tar.gz.sha256",
  "!cadre-desktop/electron/gnome-extension",
  "!cadre-desktop/electron/gnome-extension/**/*",
] as const;
// Windows terminal helpers cannot run on macOS and slow signing and notarization.
export const MAC_FILE_EXCLUSIONS = [
  "!**/node_modules/node-pty/prebuilds/win32-*/**/*",
  "!**/node_modules/node-pty/third_party/conpty/**/*",
] as const;
// Linux builds node-pty from source; its prebuilds target other platforms.
export const LINUX_FILE_EXCLUSIONS = [
  ...MAC_FILE_EXCLUSIONS,
  "!**/node_modules/node-pty/prebuilds/darwin-*/**/*",
] as const;

// Native packages (node-pty, objc-js) ship prebuilds for both Darwin architectures; only universal
// apps need both. macOS 27 warns that an arm64 app holding x64-only code won't open on macOS 28.
export function resolveMacFileExclusions(arch?: typeof BuildArch.Type) {
  if (arch === undefined || arch === "universal") {
    return [...MAC_FILE_EXCLUSIONS];
  }

  const unusedArch = arch === "arm64" ? "x64" : "arm64";
  return [...MAC_FILE_EXCLUSIONS, `!**/node_modules/**/prebuilds/darwin-${unusedArch}/**/*`];
}
// Large ASAR sidecars avoid NSIS extracting thousands of loose files during installs and updates.
export const WINDOWS_SERVER_ASAR_RESOURCE = "server.asar";
// Native modules and executables need real paths, so place them in ASAR's .unpacked sibling.
export const WINDOWS_NATIVE_ASAR_UNPACK_GLOB =
  "{**/*.node,**/*.dll,**/*.exe,**/*.so,**/*.so.*,**/*.dylib}";
export const WINDOWS_PACKAGED_PAYLOAD_FILE_LIMIT = 80;
export const WSL_RUNTIME_ARCHIVE_NAME = "wsl-runtime.tar.gz";
export const WSL_RUNTIME_ARCHIVE_HASH_NAME = `${WSL_RUNTIME_ARCHIVE_NAME}.sha256`;
export const WSL_RUNTIME_ARCHIVE_EXTRA_RESOURCE = {
  from: `cadre-desktop/electron/prod-resources/${WSL_RUNTIME_ARCHIVE_NAME}`,
  to: WSL_RUNTIME_ARCHIVE_NAME,
} as const;
export const WSL_RUNTIME_ARCHIVE_HASH_EXTRA_RESOURCE = {
  from: `cadre-desktop/electron/prod-resources/${WSL_RUNTIME_ARCHIVE_HASH_NAME}`,
  to: WSL_RUNTIME_ARCHIVE_HASH_NAME,
} as const;

export const bundlesWslRuntime = (input: {
  readonly platform: typeof BuildPlatform.Type;
  readonly runtimeArchivePath: string | undefined;
}): boolean => input.platform === "win" && input.runtimeArchivePath !== undefined;

export const WSL_RUNTIME_EXTRA_RESOURCES = [
  WSL_RUNTIME_ARCHIVE_EXTRA_RESOURCE,
  WSL_RUNTIME_ARCHIVE_HASH_EXTRA_RESOURCE,
] as const;
export const DESKTOP_EXTRA_RESOURCES = [
  { from: "LICENSE", to: "LICENSE.T3-Code.txt" },
  {
    from: "cadre-desktop/electron/prod-resources/resource-monitor",
    to: "resource-monitor",
  },
] as const;
export const LINUX_CAPTURE_EXTRA_RESOURCES = [
  {
    from: "cadre-desktop/electron/prod-resources/hyprland-capture",
    to: "hyprland-capture",
  },
  {
    from: "cadre-desktop/electron/prod-resources/kde-capture",
    to: "kde-capture",
  },
  {
    from: "cadre-desktop/electron/gnome-extension",
    to: "gnome-extension",
    filter: gnomeCaptureBundle.files,
  },
] as const;
export const LINUX_BROWSER_SECRET_EXTRA_RESOURCES = [
  { from: "cadre-desktop/electron/prod-resources/browser-secret", to: "browser-secret" },
] as const;
export const LINUX_REQUIRED_RESOURCE_EXECUTABLES = [
  `resource-monitor/${resourceMonitorExecutableName("linux")}`,
  "kde-capture/t3-kde-snap-shot",
  "hyprland-capture/t3-hyprland-snap-shot",
  "browser-secret/t3-browser-secret",
] as const;
export const MAC_APPLE_SPEECH_EXTRA_RESOURCES = [
  { from: "cadre-desktop/electron/prod-resources/apple-speech", to: "apple-speech" },
] as const;

export interface MacPasskeySigningConfiguration {
  readonly appId: string;
  readonly teamId: string;
  readonly rpDomains: readonly string[];
  readonly provisioningProfilePath: string;
}

export const InvalidMacPasskeyRpDomainReason = Schema.Literals([
  "empty",
  "scheme-not-allowed",
  "parse-failed",
  "credentials-not-allowed",
  "port-not-allowed",
  "path-not-allowed",
  "query-not-allowed",
  "fragment-not-allowed",
  "hostname-mismatch",
]);
export type InvalidMacPasskeyRpDomainReason = typeof InvalidMacPasskeyRpDomainReason.Type;

export class InvalidMacPasskeyRpDomainError extends Schema.TaggedError<InvalidMacPasskeyRpDomainError>()(
  "InvalidMacPasskeyRpDomainError",
  {
    reason: InvalidMacPasskeyRpDomainReason,
    inputLength: Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)),
    cause: Schema.optionalKey(Schema.Defect()),
  },
) {
  override get message(): string {
    return `Invalid passkey RP domain (${this.reason}).`;
  }
}

export class InvalidAppleTeamIdError extends Schema.TaggedError<InvalidAppleTeamIdError>()(
  "InvalidAppleTeamIdError",
  {
    teamId: Schema.String,
  },
) {
  override get message(): string {
    return `CADRE_APPLE_TEAM_ID '${this.teamId}' must be a 10-character Apple Developer Team ID.`;
  }
}

export class MissingMacPasskeyProvisioningProfileError extends Schema.TaggedError<MissingMacPasskeyProvisioningProfileError>()(
  "MissingMacPasskeyProvisioningProfileError",
  {},
) {
  override get message(): string {
    return "CADRE_MACOS_PROVISIONING_PROFILE must point to an Associated Domains provisioning profile.";
  }
}

export class MissingMacPasskeyDomainConfigurationError extends Schema.TaggedError<MissingMacPasskeyDomainConfigurationError>()(
  "MissingMacPasskeyDomainConfigurationError",
  {},
) {
  override get message(): string {
    return "CADRE_CLERK_PUBLISHABLE_KEY or CADRE_CLERK_PASSKEY_RP_DOMAINS is required for signed macOS passkey builds.";
  }
}

export class InvalidMacPasskeyPublishableKeyError extends Schema.TaggedError<InvalidMacPasskeyPublishableKeyError>()(
  "InvalidMacPasskeyPublishableKeyError",
  {
    cause: Schema.Defect(),
  },
) {
  override get message(): string {
    return "CADRE_CLERK_PUBLISHABLE_KEY is invalid.";
  }
}

export class MissingMacPasskeyRpDomainError extends Schema.TaggedError<MissingMacPasskeyRpDomainError>()(
  "MissingMacPasskeyRpDomainError",
  {},
) {
  override get message(): string {
    return "At least one Clerk passkey RP domain is required.";
  }
}

export const MacPasskeySigningConfigurationError = Schema.Union([
  InvalidMacPasskeyRpDomainError,
  InvalidAppleTeamIdError,
  MissingMacPasskeyProvisioningProfileError,
  MissingMacPasskeyDomainConfigurationError,
  InvalidMacPasskeyPublishableKeyError,
  MissingMacPasskeyRpDomainError,
]);
export type MacPasskeySigningConfigurationError = typeof MacPasskeySigningConfigurationError.Type;
export const isMacPasskeySigningConfigurationError = Schema.is(MacPasskeySigningConfigurationError);

function normalizePasskeyRpDomain(value: string): string {
  const normalized = value.trim().toLowerCase();
  const inputLength = value.length;
  if (normalized.length === 0) {
    throw new InvalidMacPasskeyRpDomainError({ reason: "empty", inputLength });
  }
  if (/^[a-z][a-z\d+.-]*:\/\//u.test(normalized)) {
    throw new InvalidMacPasskeyRpDomainError({
      reason: "scheme-not-allowed",
      inputLength,
    });
  }

  let parsed: URL;
  try {
    parsed = new URL(`https://${normalized}`);
  } catch (cause) {
    throw new InvalidMacPasskeyRpDomainError({ reason: "parse-failed", inputLength, cause });
  }

  let reason: InvalidMacPasskeyRpDomainReason | undefined;
  if (parsed.username.length > 0 || parsed.password.length > 0) {
    reason = "credentials-not-allowed";
  } else if (parsed.port.length > 0) {
    reason = "port-not-allowed";
  } else if (parsed.pathname !== "/") {
    reason = "path-not-allowed";
  } else if (parsed.search.length > 0) {
    reason = "query-not-allowed";
  } else if (parsed.hash.length > 0) {
    reason = "fragment-not-allowed";
  } else if (parsed.host !== normalized) {
    reason = "hostname-mismatch";
  }
  if (reason) {
    throw new InvalidMacPasskeyRpDomainError({ reason, inputLength });
  }

  return parsed.hostname;
}

export function resolveMacPasskeySigningConfiguration(
  env: Readonly<Record<string, string | undefined>>,
): MacPasskeySigningConfiguration {
  const teamId = env.CADRE_APPLE_TEAM_ID?.trim().toUpperCase() ?? "";
  if (!APPLE_TEAM_ID_PATTERN.test(teamId)) {
    throw new InvalidAppleTeamIdError({ teamId });
  }

  const provisioningProfilePath = env.CADRE_MACOS_PROVISIONING_PROFILE?.trim() ?? "";
  if (provisioningProfilePath.length === 0) {
    throw new MissingMacPasskeyProvisioningProfileError();
  }

  const configuredRpDomains = env.CADRE_CLERK_PASSKEY_RP_DOMAINS?.trim();
  let rpDomains: readonly string[];
  if (configuredRpDomains) {
    rpDomains = configuredRpDomains.split(",").map(normalizePasskeyRpDomain);
  } else {
    const publishableKey = env.CADRE_CLERK_PUBLISHABLE_KEY?.trim();
    if (!publishableKey) {
      throw new MissingMacPasskeyDomainConfigurationError();
    }
    let hostname: string;
    try {
      hostname = clerkFrontendApiHostnameFromPublishableKey(publishableKey);
    } catch (cause) {
      throw new InvalidMacPasskeyPublishableKeyError({ cause });
    }
    rpDomains = [normalizePasskeyRpDomain(hostname)];
  }

  const uniqueRpDomains = [...new Set(rpDomains)];
  if (uniqueRpDomains.length === 0) {
    throw new MissingMacPasskeyRpDomainError();
  }

  return {
    appId: DESKTOP_APP_ID,
    teamId,
    rpDomains: uniqueRpDomains,
    provisioningProfilePath,
  };
}

function escapeXml(value: string): string {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&apos;");
}

/** macOS refuses restricted entitlements absent from the provisioning profile. */
export interface MacWebAuthnEntitlements {
  readonly touchIdKeychainAccessGroup: string | undefined;
  readonly browserPasskeys: boolean;
}

const BROWSER_PASSKEYS_ENTITLEMENT = "com.apple.developer.web-browser.public-key-credential";

const ProvisioningProfilePlist = Schema.Struct({
  Entitlements: Schema.Struct({
    "keychain-access-groups": Schema.optional(Schema.Array(Schema.String)),
    [BROWSER_PASSKEYS_ENTITLEMENT]: Schema.optional(Schema.Boolean),
  }),
});
const isProvisioningProfilePlist = Schema.is(ProvisioningProfilePlist);

const readProfileEntitlements = (provisioningProfile: string) => {
  const start = provisioningProfile.indexOf("<?xml");
  const end = provisioningProfile.indexOf("</plist>", start);
  if (start === -1 || end === -1) return undefined;
  try {
    const profile: unknown = Plist.parse(provisioningProfile.slice(start, end + "</plist>".length));
    return isProvisioningProfilePlist(profile) ? profile.Entitlements : undefined;
  } catch {
    return undefined;
  }
};

export function resolveMacWebAuthnEntitlements(
  provisioningProfile: string,
  configuration: Pick<MacPasskeySigningConfiguration, "appId" | "teamId">,
): MacWebAuthnEntitlements {
  const entitlements = readProfileEntitlements(provisioningProfile);
  const keychainAccessGroup = `${configuration.teamId}.${configuration.appId}.webauthn`;
  const keychainGroupAuthorized = (entitlements?.["keychain-access-groups"] ?? []).some((group) =>
    group.endsWith("*")
      ? keychainAccessGroup.startsWith(group.slice(0, -1))
      : group === keychainAccessGroup,
  );
  return {
    touchIdKeychainAccessGroup: keychainGroupAuthorized ? keychainAccessGroup : undefined,
    browserPasskeys: entitlements?.[BROWSER_PASSKEYS_ENTITLEMENT] === true,
  };
}

export function renderMacPasskeyEntitlements(
  configuration: MacPasskeySigningConfiguration,
  webAuthn: MacWebAuthnEntitlements,
): string {
  const associatedDomains = configuration.rpDomains
    .map((domain) => `      <string>webcredentials:${escapeXml(domain)}</string>`)
    .join("\n");
  const keychainAccessGroups = webAuthn.touchIdKeychainAccessGroup
    ? `
    <key>keychain-access-groups</key>
    <array>
      <string>${escapeXml(webAuthn.touchIdKeychainAccessGroup)}</string>
    </array>`
    : "";
  const browserPasskeys = webAuthn.browserPasskeys
    ? `
    <key>${BROWSER_PASSKEYS_ENTITLEMENT}</key>
    <true/>`
    : "";

  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
    <key>com.apple.application-identifier</key>
    <string>${escapeXml(`${configuration.teamId}.${configuration.appId}`)}</string>
    <key>com.apple.developer.team-identifier</key>
    <string>${escapeXml(configuration.teamId)}</string>
    <key>com.apple.developer.associated-domains</key>
    <array>
${associatedDomains}
    </array>${keychainAccessGroups}${browserPasskeys}
    <key>com.apple.security.cs.allow-jit</key>
    <true/>
    <key>com.apple.security.cs.allow-unsigned-executable-memory</key>
    <true/>
    <key>com.apple.security.cs.disable-library-validation</key>
    <true/>
    <key>com.apple.security.automation.apple-events</key>
    <true/>
    <!-- The hardened runtime denies camera and microphone to the app and every
         child process, with no prompt, unless the app claims these. Terminals
         and coding agents inherit the app's TCC identity, so without these a
         command like ffmpeg or imagesnap gets silent access-denied. -->
    <key>com.apple.security.device.camera</key>
    <true/>
    <key>com.apple.security.device.audio-input</key>
    <true/>
  </dict>
</plist>
`;
}

export interface ClerkPasskeyNativeArtifact {
  readonly packageName: string;
  readonly binaryFileName: string;
}

export function resolveClerkPasskeyNativeArtifacts(
  platform: typeof BuildPlatform.Type,
  arch: typeof BuildArch.Type,
): readonly ClerkPasskeyNativeArtifact[] {
  const architectures = arch === "universal" ? (["arm64", "x64"] as const) : [arch];

  if (platform === "mac") {
    return architectures.map((architecture) => ({
      packageName: `@clerk/electron-passkeys-darwin-${architecture}`,
      binaryFileName: `electron-passkeys.darwin-${architecture}.node`,
    }));
  }

  if (platform === "win") {
    return architectures.map((architecture) => ({
      packageName: `@clerk/electron-passkeys-win32-${architecture}-msvc`,
      binaryFileName: `electron-passkeys.win32-${architecture}-msvc.node`,
    }));
  }

  return [];
}

export function resolveKeyringNativeArtifacts(
  platform: typeof BuildPlatform.Type,
  arch: typeof BuildArch.Type,
): readonly ClerkPasskeyNativeArtifact[] {
  const architectures = arch === "universal" ? (["arm64", "x64"] as const) : [arch];

  if (platform === "mac") {
    return architectures.map((architecture) => ({
      packageName: `@napi-rs/keyring-darwin-${architecture}`,
      binaryFileName: `keyring.darwin-${architecture}.node`,
    }));
  }

  if (platform === "win") {
    return architectures.map((architecture) => ({
      packageName: `@napi-rs/keyring-win32-${architecture}-msvc`,
      binaryFileName: `keyring.win32-${architecture}-msvc.node`,
    }));
  }

  return architectures.map((architecture) => ({
    packageName: `@napi-rs/keyring-linux-${architecture}-gnu`,
    binaryFileName: `keyring.linux-${architecture}-gnu.node`,
  }));
}

export const assertStagedPathWithinStageDir = Effect.fn("assertStagedPathWithinStageDir")(
  function* (stageDir: string, targetPath: string, operation: string) {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const resolvedStageDir = yield* fs.realPath(stageDir);
    const resolvedPath = yield* fs.realPath(targetPath);
    const relativePath = path.relative(resolvedStageDir, resolvedPath);
    if (
      relativePath === "" ||
      relativePath === ".." ||
      relativePath.startsWith(`..${path.sep}`) ||
      path.isAbsolute(relativePath)
    ) {
      return yield* new StagePackageMutationOutsideStageError({
        stageDir: resolvedStageDir,
        targetPath,
        resolvedPath,
        operation,
      });
    }
    return resolvedPath;
  },
);

/** electron-builder omits pnpm-nested platform packages; stage keyring's binary beside its loader, which checks there first. */
const stageKeyringNativeBinaries = Effect.fn("stageKeyringNativeBinaries")(function* (
  stageAppDir: string,
  platform: typeof BuildPlatform.Type,
  arch: typeof BuildArch.Type,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const packageEntryPath = yield* fs.realPath(
    path.join(stageAppDir, "node_modules", "@napi-rs", "keyring", "index.js"),
  );
  const packageDir = yield* assertStagedPathWithinStageDir(
    stageAppDir,
    path.dirname(packageEntryPath),
    "stage keyring native binaries",
  );
  const packageRequire = NodeModule.createRequire(packageEntryPath);

  for (const artifact of resolveKeyringNativeArtifacts(platform, arch)) {
    const sourcePath = yield* Effect.try({
      try: () => packageRequire.resolve(`${artifact.packageName}/${artifact.binaryFileName}`),
      catch: (cause) =>
        new KeyringNativePackageMissingError({
          packageName: artifact.packageName,
          binaryFileName: artifact.binaryFileName,
          packageEntryPath,
          platform,
          arch,
          cause,
        }),
    });
    yield* fs.copyFile(sourcePath, path.join(packageDir, artifact.binaryFileName));
  }
});

// Stage pnpm-nested Clerk binaries beside index.js so the loader finds them and electron-builder unpacks them.
const stageClerkPasskeyNativeBinaries = Effect.fn("stageClerkPasskeyNativeBinaries")(function* (
  stageAppDir: string,
  platform: typeof BuildPlatform.Type,
  arch: typeof BuildArch.Type,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const packageEntryPath = yield* fs.realPath(
    path.join(stageAppDir, "node_modules", "@clerk", "electron-passkeys", "index.js"),
  );
  const packageDir = yield* assertStagedPathWithinStageDir(
    stageAppDir,
    path.dirname(packageEntryPath),
    "stage Clerk passkey native binaries",
  );
  const packageRequire = NodeModule.createRequire(packageEntryPath);

  for (const artifact of resolveClerkPasskeyNativeArtifacts(platform, arch)) {
    const sourcePath = yield* Effect.try({
      try: () => packageRequire.resolve(artifact.packageName),
      catch: (cause) =>
        new ClerkPasskeyNativePackageMissingError({
          packageName: artifact.packageName,
          binaryFileName: artifact.binaryFileName,
          packageEntryPath,
          platform,
          arch,
          cause,
        }),
    });
    yield* fs.copyFile(sourcePath, path.join(packageDir, artifact.binaryFileName));
  }
});

// ONNX ships every native binding in one package. Smart unpack would put foreign ELF files
// next to the Linux app, and signing would pick up other architectures on macOS and Windows.
export const pruneOnnxBindings = Effect.fn("pruneOnnxBindings")(function* (
  stageDir: string,
  platform: typeof BuildPlatform.Type,
  arch: typeof BuildArch.Type,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const bin = yield* assertStagedPathWithinStageDir(
    stageDir,
    path.join(stageDir, "node_modules/onnxruntime-node/bin/napi-v6"),
    "prune onnxruntime-node bindings",
  );
  const { os, cpu } = createStageWorkspaceConfig({ platform, arch }).supportedArchitectures;
  for (const system of yield* fs.readDirectory(bin)) {
    const dir = path.join(bin, system);
    if (!os.includes(system)) {
      yield* fs.remove(dir, { recursive: true });
      continue;
    }
    for (const machine of yield* fs.readDirectory(dir)) {
      const machineDir = path.join(dir, machine);
      if (!cpu.includes(machine)) {
        yield* fs.remove(machineDir, { recursive: true });
      } else if (system === "darwin") {
        // The binding loads @rpath/libonnxruntime.1.dylib. The npm package ships the same bytes
        // under the full version too, and signing both turns them into distinct binaries.
        const staged = yield* assertStagedPathWithinStageDir(
          stageDir,
          machineDir,
          "prune ONNX dylib",
        );
        const library = path.join(staged, "libonnxruntime.1.dylib");
        if ((yield* fs.exists(library)) && (yield* fs.realPath(library)) === library) {
          for (const file of yield* fs.readDirectory(staged)) {
            if (/^libonnxruntime\.1\.\d+\.\d+\.dylib$/.test(file)) {
              yield* fs.remove(path.join(staged, file));
            }
          }
        }
      }
    }
  }
});

// The server loads the Cursor SDK with require(), which resolves to dist/cjs. The npm package
// repeats the same code as ES modules and as a Bun bundle.
export function createStageWorkspaceConfig(input: {
  readonly platform: typeof BuildPlatform.Type;
  readonly arch: typeof BuildArch.Type;
  readonly allowBuilds?: Record<string, boolean>;
  readonly patchedDependencies?: Record<string, string>;
  readonly overrides?: Record<string, string>;
}): StageWorkspaceConfig {
  const { platform, arch, allowBuilds, patchedDependencies, overrides } = input;
  const hostOs = platform === "mac" ? "darwin" : platform === "win" ? "win32" : "linux";
  const hostCpu = arch === "universal" ? ["arm64", "x64"] : [arch];
  // Linux AppImages require glibc native optional dependencies; tell pnpm explicitly.
  const supportedArchitectures =
    platform === "linux"
      ? {
          os: [hostOs],
          cpu: hostCpu,
          libc: ["glibc"],
        }
      : {
          os: [hostOs],
          cpu: hostCpu,
        };

  return {
    // Staging mutates installed packages in place; never link into a shared global virtual store.
    enableGlobalVirtualStore: false,
    supportedArchitectures,
    ...(allowBuilds && Object.keys(allowBuilds).length > 0 ? { allowBuilds } : {}),
    ...(patchedDependencies && Object.keys(patchedDependencies).length > 0
      ? { patchedDependencies }
      : {}),
    ...(overrides && Object.keys(overrides).length > 0 ? { overrides } : {}),
    packageExtensions: STAGE_PACKAGE_EXTENSIONS,
  };
}

export function createStagePatchedDependencies(
  patchedDependencies: Record<string, string>,
  dependencies: Record<string, unknown>,
): Record<string, string> {
  return Object.fromEntries(
    Object.entries(patchedDependencies).filter(([patchKey]) =>
      Object.hasOwn(dependencies, getPatchedDependencyPackageName(patchKey)),
    ),
  );
}

function getPatchedDependencyPackageName(patchKey: string): string {
  const versionSeparator = patchKey.lastIndexOf("@");
  return versionSeparator > 0 ? patchKey.slice(0, versionSeparator) : patchKey;
}

const AzureTrustedSigningOptionsConfig = Config.all({
  publisherName: Config.String("AZURE_TRUSTED_SIGNING_PUBLISHER_NAME"),
  endpoint: Config.String("AZURE_TRUSTED_SIGNING_ENDPOINT"),
  certificateProfileName: Config.String("AZURE_TRUSTED_SIGNING_CERTIFICATE_PROFILE_NAME"),
  codeSigningAccountName: Config.String("AZURE_TRUSTED_SIGNING_ACCOUNT_NAME"),
  fileDigest: Config.String("AZURE_TRUSTED_SIGNING_FILE_DIGEST").pipe(Config.withDefault("SHA256")),
  timestampDigest: Config.String("AZURE_TRUSTED_SIGNING_TIMESTAMP_DIGEST").pipe(
    Config.withDefault("SHA256"),
  ),
  timestampRfc3161: Config.String("AZURE_TRUSTED_SIGNING_TIMESTAMP_RFC3161").pipe(
    Config.withDefault("http://timestamp.acs.microsoft.com"),
  ),
});

const BuildEnvConfig = Config.all({
  platform: Config.schema(BuildPlatform, "T3CODE_DESKTOP_PLATFORM").pipe(Config.option),
  target: Config.String("T3CODE_DESKTOP_TARGET").pipe(Config.option),
  arch: Config.schema(BuildArch, "T3CODE_DESKTOP_ARCH").pipe(Config.option),
  version: Config.String("T3CODE_DESKTOP_VERSION").pipe(Config.option),
  outputDir: Config.String("T3CODE_DESKTOP_OUTPUT_DIR").pipe(Config.option),
  skipBuild: Config.Boolean("T3CODE_DESKTOP_SKIP_BUILD").pipe(Config.withDefault(false)),
  keepStage: Config.Boolean("T3CODE_DESKTOP_KEEP_STAGE").pipe(Config.withDefault(false)),
  signed: Config.Boolean("T3CODE_DESKTOP_SIGNED").pipe(Config.withDefault(false)),
  verbose: Config.Boolean("T3CODE_DESKTOP_VERBOSE").pipe(Config.withDefault(false)),
  mockUpdates: Config.Boolean("T3CODE_DESKTOP_MOCK_UPDATES").pipe(Config.withDefault(false)),
  mockUpdateServerPort: Config.String("T3CODE_DESKTOP_MOCK_UPDATE_SERVER_PORT").pipe(Config.option),
  wslRuntime: Config.String("T3CODE_DESKTOP_WSL_RUNTIME").pipe(Config.option),
});

const MockUpdateServerPortSchema = Schema.NumberFromString.check(
  Schema.isInt(),
  Schema.isBetween({ minimum: 1, maximum: 65535 }),
);
const decodeMockUpdateServerPort = Schema.decodeUnknownEffect(MockUpdateServerPortSchema);

function invalidMockUpdateServerPortReason(
  configuredPort: string,
): typeof InvalidMockUpdateServerPortReason.Type {
  const parsed = Number(configuredPort);
  if (!Number.isFinite(parsed)) return "not-numeric";
  if (!Number.isInteger(parsed)) return "not-integer";
  if (parsed < 1 || parsed > 65535) return "out-of-range";
  // Decoding already failed; valid integers here used unsupported representations.
  return "not-numeric";
}

const resolveBooleanFlag = (flag: Option.Option<boolean>, envValue: boolean) =>
  Option.getOrElse(flag, () => envValue);
const mergeOptions = <A>(a: Option.Option<A>, b: Option.Option<A>, defaultValue: A) =>
  Option.getOrElse(a, () => Option.getOrElse(b, () => defaultValue));

export const resolveMockUpdateServerPort = Effect.fn("resolveMockUpdateServerPort")(function* (
  mockUpdateServerPort: string | undefined,
) {
  const port = mockUpdateServerPort?.trim();
  if (!port) {
    return undefined;
  }

  return yield* decodeMockUpdateServerPort(port);
});

export const resolveBuildOptions = Effect.fn("resolveBuildOptions")(function* (
  input: BuildCliInput,
) {
  const path = yield* Path.Path;
  const repoRoot = yield* RepoRoot;
  const env = yield* BuildEnvConfig;
  const hostPlatform = yield* HostProcess.Platform;

  const platform = mergeOptions(
    input.platform,
    env.platform,
    detectHostBuildPlatform(hostPlatform),
  );

  if (!platform) {
    return yield* new UnsupportedHostBuildPlatformError({ hostPlatform });
  }

  const target = mergeOptions(input.target, env.target, PLATFORM_CONFIG[platform].defaultTarget);
  const defaultArch = yield* getDefaultArch(platform);
  const arch = mergeOptions(input.arch, env.arch, defaultArch);
  const supportedArchitectures = PLATFORM_CONFIG[platform].archChoices;
  if (!supportedArchitectures.includes(arch)) {
    return yield* new UnsupportedDesktopBuildArchitectureError({
      platform,
      arch,
      supportedArchitectures: [...supportedArchitectures],
    });
  }
  const version = mergeOptions(input.buildVersion, env.version, undefined);
  const releaseDir = resolveBooleanFlag(input.mockUpdates, env.mockUpdates)
    ? "release-mock"
    : "release";
  const outputDir = path.resolve(
    repoRoot,
    mergeOptions(input.outputDir, env.outputDir, releaseDir),
  );

  const skipBuild = resolveBooleanFlag(input.skipBuild, env.skipBuild);
  const keepStage = resolveBooleanFlag(input.keepStage, env.keepStage);
  const signed = resolveBooleanFlag(input.signed, env.signed);
  const verbose = resolveBooleanFlag(input.verbose, env.verbose);

  const mockUpdates = resolveBooleanFlag(input.mockUpdates, env.mockUpdates);
  const configuredMockUpdateServerPort = Option.getOrUndefined(env.mockUpdateServerPort);
  const mockUpdateServerPort =
    Option.getOrUndefined(input.mockUpdateServerPort) ??
    (configuredMockUpdateServerPort === undefined
      ? undefined
      : yield* resolveMockUpdateServerPort(configuredMockUpdateServerPort).pipe(
          Effect.mapError((cause) =>
            InvalidMockUpdateServerPortError.fromConfigValue(configuredMockUpdateServerPort, cause),
          ),
        ));

  const wslRuntime =
    Option.getOrUndefined(input.wslRuntime) ?? Option.getOrUndefined(env.wslRuntime);

  return {
    platform,
    target,
    arch,
    version,
    outputDir,
    skipBuild,
    keepStage,
    signed,
    verbose,
    mockUpdates,
    mockUpdateServerPort,
    wslRuntime,
  } satisfies ResolvedBuildOptions;
});

const runCommand = Effect.fn("runCommand")(function* (
  command: ChildProcess.Command,
  options: {
    readonly label: string;
    readonly verbose: boolean;
  },
) {
  const commandSpawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const child = yield* commandSpawner.spawn(command);
  const [stdout, stderr, exitCode] = yield* Effect.all(
    [
      collectCommandStream(child.stdout, process.stdout, options.verbose),
      collectCommandStream(child.stderr, process.stderr, options.verbose),
      child.exitCode.pipe(Effect.map(Number)),
    ],
    { concurrency: "unbounded" },
  );

  if (exitCode !== 0) {
    return yield* new BuildCommandFailedError({
      command: options.label,
      exitCode,
      ...(stdout.trim() ? { stdoutTail: stdout } : {}),
      ...(stderr.trim() ? { stderrTail: stderr } : {}),
    });
  }
});

export class DesktopBuildAlreadyRunningError extends Schema.TaggedError<DesktopBuildAlreadyRunningError>()(
  "DesktopBuildAlreadyRunningError",
  { lockPath: Schema.String },
) {
  override get message(): string {
    return `Another desktop build owns '${this.lockPath}'. Wait for it to finish. If a build was killed, confirm no desktop build is running, inspect and restore any changed release manifests, then remove this lock.`;
  }
}

const withDesktopBuildLock = Effect.fn("withDesktopBuildLock")(function* <A, E, R>(
  repoRoot: string,
  build: Effect.Effect<A, E, R>,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const lockPath = path.join(repoRoot, ".desktop-build.lock");
  return yield* Effect.acquireUseRelease(
    fs
      .makeDirectory(lockPath)
      .pipe(
        Effect.mapError((error) =>
          error.reason._tag === "AlreadyExists"
            ? new DesktopBuildAlreadyRunningError({ lockPath })
            : error,
        ),
      ),
    // Stop packaging children and finish stage cleanup before another build can enter.
    () => build.pipe(Effect.scoped),
    (_, exit) =>
      fs
        .remove(lockPath, { recursive: true })
        .pipe(
          Effect.catch((error) =>
            Exit.isFailure(exit) ? Effect.logError(error) : Effect.fail(error),
          ),
        ),
  );
});

// The artifact entry point holds the checkout lock through staging/packaging,
// so it calls this implementation without reacquiring its own lock.
const buildDesktopBundlesUnlocked = Effect.fn("buildDesktopBundlesUnlocked")(function* (
  repoRoot: string,
  appVersion: string,
  verbose: boolean,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const spawnCommand = yield* resolveSpawnCommand("vp", ["run", "build:desktop"]);
  yield* Effect.acquireUseRelease(
    Effect.forEach(releasePackageFiles, (relativePath) =>
      Effect.gen(function* () {
        const filePath = path.join(repoRoot, relativePath);
        const contents = yield* fs.readFileString(filePath);
        const needsRestore = yield* decodeReleasePackageManifest(contents).pipe(
          Effect.map((manifest) => manifest.version !== appVersion),
          // Let alignment report invalid manifests after any preceding writes.
          Effect.orElseSucceed(() => false),
        );
        return { filePath, contents, needsRestore };
      }),
    ),
    () =>
      Effect.gen(function* () {
        yield* updateReleasePackageVersions(appVersion, { rootDir: repoRoot });
        // The compiler must stop reading the aligned manifests before restoration.
        yield* runCommand(
          ChildProcess.make(spawnCommand.command, spawnCommand.args, {
            cwd: repoRoot,
            shell: spawnCommand.shell,
            env: { APP_VERSION: appVersion },
            extendEnv: true,
          }),
          { label: "vp run build:desktop", verbose },
        ).pipe(Effect.scoped);
      }),
    (originals, exit) =>
      Effect.gen(function* () {
        const [, failures] = yield* Effect.partition(
          originals.filter(({ needsRestore }) => needsRestore),
          ({ filePath, contents }) =>
            fs
              .writeFileString(filePath, contents)
              .pipe(
                Effect.mapError(
                  (cause) =>
                    new ReleasePackageManifestError({ operation: "write", filePath, cause }),
                ),
              ),
        );
        if (failures.length === 0) return;
        const error = new DesktopBuildManifestRestoreError({ failures });
        if (Exit.isFailure(exit)) {
          // Cleanup must not hide the original build or alignment failure.
          yield* Effect.logError(error);
        } else {
          return yield* error;
        }
      }),
  );
});

export const buildDesktopBundles = Effect.fn("buildDesktopBundles")(
  (repoRoot: string, appVersion: string, verbose: boolean) =>
    withDesktopBuildLock(repoRoot, buildDesktopBundlesUnlocked(repoRoot, appVersion, verbose)),
);

const desktopBuildProbeSucceeds = Effect.fn("desktopBuildProbeSucceeds")(function* (
  command: ChildProcess.Command,
  label: string,
) {
  return yield* runCommand(command, { label, verbose: false }).pipe(
    Effect.as(true),
    Effect.orElseSucceed(() => false),
  );
});

const rustTargetIsInstalled = Effect.fn("rustTargetIsInstalled")(function* (target: string) {
  const fs = yield* FileSystem.FileSystem;
  const result = yield* spawnAndCollectOutput(
    ChildProcess.make("rustc", ["--print", "target-libdir", "--target", target]),
  ).pipe(Effect.orElseSucceed(() => null));
  if (result === null || result.exitCode !== 0) return false;

  const targetLibDir = result.stdout.trim();
  if (targetLibDir === "") return false;
  const entries = yield* fs.readDirectory(targetLibDir).pipe(Effect.orElseSucceed(() => []));
  return entries.some((entry) => entry.startsWith("libstd-") && entry.endsWith(".rlib"));
});

export const preflightLinuxDesktopBuild = Effect.fn("preflightLinuxDesktopBuild")(function* (
  arch: typeof BuildArch.Type = "x64",
) {
  const reuseResourceMonitor = yield* Config.Boolean("T3CODE_DESKTOP_REUSE_RESOURCE_MONITOR").pipe(
    Config.withDefault(false),
  );
  const reuseCaptureHelpers = yield* Config.Boolean(
    "T3CODE_DESKTOP_REUSE_LINUX_CAPTURE_HELPERS",
  ).pipe(Config.withDefault(false));
  const needsRust = !reuseResourceMonitor || !reuseCaptureHelpers;
  const rustTarget = resolveResourceMonitorRustTargets("linux", arch)[0]!;

  const checks = yield* Effect.all(
    {
      cargo: needsRust
        ? desktopBuildProbeSucceeds(ChildProcess.make("cargo", ["--version"]), "cargo")
        : Effect.succeed(true),
      "rust-target": needsRust ? rustTargetIsInstalled(rustTarget) : Effect.succeed(true),
      cc: desktopBuildProbeSucceeds(ChildProcess.make("cc", ["--version"]), "cc"),
      make: desktopBuildProbeSucceeds(ChildProcess.make("make", ["--version"]), "make"),
      libsecret: desktopBuildProbeSucceeds(
        ChildProcess.make("pkg-config", ["--exists", "libsecret-1"]),
        "libsecret",
      ),
      imagemagick: Effect.all([
        desktopBuildProbeSucceeds(ChildProcess.make("magick", ["-version"]), "magick"),
        desktopBuildProbeSucceeds(ChildProcess.make("convert", ["-version"]), "convert"),
      ]).pipe(Effect.map(([magick, convert]) => magick || convert)),
    },
    { concurrency: "unbounded" },
  );
  const missing = LINUX_DESKTOP_BUILD_PREREQUISITES.filter(
    (requirement) => !checks[requirement.id],
  ).map((requirement) => requirement.id);

  if (missing.length > 0) {
    return yield* new LinuxDesktopBuildPrerequisitesMissingError({ missing, rustTarget });
  }
});

export const preflightMacDesktopBuild = Effect.fn("preflightMacDesktopBuild")(function* (
  arch: typeof BuildArch.Type,
) {
  const rustTargets = resolveResourceMonitorRustTargets("mac", arch);
  const reuseResourceMonitor = yield* Config.Boolean("T3CODE_DESKTOP_REUSE_RESOURCE_MONITOR").pipe(
    Config.withDefault(false),
  );
  const checks = yield* Effect.all(
    {
      rust: reuseResourceMonitor
        ? Effect.succeed(true)
        : Effect.all([
            desktopBuildProbeSucceeds(ChildProcess.make("cargo", ["--version"]), "cargo"),
            Effect.forEach(rustTargets, rustTargetIsInstalled).pipe(
              Effect.map((results) => results.every(Boolean)),
            ),
          ]).pipe(Effect.map(([cargo, targets]) => cargo && targets)),
      clang: desktopBuildProbeSucceeds(ChildProcess.make("clang", ["--version"]), "clang"),
      make: desktopBuildProbeSucceeds(ChildProcess.make("make", ["--version"]), "make"),
      sips: desktopBuildProbeSucceeds(ChildProcess.make("sips", ["--help"]), "sips"),
      iconutil: desktopBuildProbeSucceeds(
        ChildProcess.make("xcrun", ["--find", "iconutil"]),
        "iconutil",
      ),
      lipo:
        arch === "universal"
          ? desktopBuildProbeSucceeds(ChildProcess.make("lipo", ["-version"]), "lipo")
          : Effect.succeed(true),
    },
    { concurrency: "unbounded" },
  );
  const missing = MAC_DESKTOP_BUILD_PREREQUISITES.filter(
    (requirement) => !checks[requirement.id],
  ).map((requirement) => requirement.id);
  if (missing.length > 0) {
    return yield* new MacDesktopBuildPrerequisitesMissingError({ missing, rustTargets });
  }
});

function windowsVswherePrerequisiteScript(arch: typeof BuildArch.Type): string {
  const toolComponents =
    arch === "arm64"
      ? ["Microsoft.VisualStudio.Component.VC.Tools.ARM64"]
      : ["Microsoft.VisualStudio.Component.VC.Tools.x86.x64"];
  const spectreArch = arch === "arm64" ? "arm64" : "x64";
  return [
    "$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\\Installer\\vswhere.exe'",
    "if (!(Test-Path $vswhere)) { exit 1 }",
    `$install = & $vswhere -latest -products * -requires ${toolComponents.join(" ")} -property installationPath`,
    "if (!$install) { exit 1 }",
    "$kitsRoot = Get-ItemPropertyValue 'HKLM:\\SOFTWARE\\Microsoft\\Windows Kits\\Installed Roots' -Name KitsRoot10 -ErrorAction SilentlyContinue",
    "if (!$kitsRoot -or !(Test-Path (Join-Path $kitsRoot 'Lib'))) { exit 1 }",
    "$msvcToolset = Get-ChildItem (Join-Path $install 'VC\\Tools\\MSVC') -Directory | Sort-Object { [version]$_.Name } -Descending | Select-Object -First 1",
    "if (!$msvcToolset) { exit 1 }",
    `if (!(Test-Path (Join-Path $msvcToolset.FullName 'lib\\spectre\\${spectreArch}'))) { exit 1 }`,
  ].join("; ");
}

export const preflightWindowsDesktopBuild = Effect.fn("preflightWindowsDesktopBuild")(
  function* (input: { readonly arch: typeof BuildArch.Type; readonly bundlesWslRuntime: boolean }) {
    const rustTarget = resolveResourceMonitorRustTargets("win", input.arch)[0]!;
    const reuseResourceMonitor = yield* Config.Boolean(
      "T3CODE_DESKTOP_REUSE_RESOURCE_MONITOR",
    ).pipe(Config.withDefault(false));
    const python = yield* resolvePythonForNodeGyp();
    const checks = yield* Effect.all(
      {
        rust: reuseResourceMonitor
          ? Effect.succeed(true)
          : Effect.all([
              desktopBuildProbeSucceeds(ChildProcess.make("cargo", ["--version"]), "cargo"),
              rustTargetIsInstalled(rustTarget),
            ]).pipe(Effect.map(([cargo, target]) => cargo && target)),
        python: Effect.succeed(python !== undefined),
        msvc: reuseResourceMonitor
          ? Effect.succeed(true)
          : desktopBuildProbeSucceeds(
              ChildProcess.make("powershell.exe", [
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                windowsVswherePrerequisiteScript(input.arch),
              ]),
              "Visual Studio Build Tools",
            ),
        tar: input.bundlesWslRuntime
          ? desktopBuildProbeSucceeds(ChildProcess.make("tar.exe", ["--version"]), "tar")
          : Effect.succeed(true),
      },
      { concurrency: "unbounded" },
    );
    const missing = WINDOWS_DESKTOP_BUILD_PREREQUISITES.filter(
      (requirement) => !checks[requirement.id],
    ).map((requirement) => requirement.id);
    if (missing.length > 0) {
      return yield* new WindowsDesktopBuildPrerequisitesMissingError({ missing, rustTarget });
    }
  },
);

function trimTrailingSeparators(value: string): string {
  let end = value.length;
  while (end > 1 && (value[end - 1] === "/" || value[end - 1] === "\\")) end -= 1;
  return value.slice(0, end);
}

/** Stop UNC ancestor walks at the share; a bare server is not a directory root. */
function uncShareRootLength(value: string): number {
  const isUnc = value.startsWith("\\\\") || value.startsWith("//");
  if (!isUnc) return 0;
  const separator = /[\\/]/;
  const serverEnd = value.slice(2).search(separator);
  if (serverEnd < 0) return value.length;
  const shareStart = 2 + serverEnd + 1;
  const shareEnd = value.slice(shareStart).search(separator);
  return shareEnd < 0 ? value.length : shareStart + shareEnd;
}

export function ancestorNodeModulesPaths(
  startDir: string,
  separator: string,
): ReadonlyArray<string> {
  // Splitting/rebuilding can lose UNC or drive roots; preserve their prefixes with lastIndexOf.
  const paths: string[] = [];
  let current = trimTrailingSeparators(startDir);
  const uncRootLength = uncShareRootLength(current);
  for (;;) {
    const cut = Math.max(current.lastIndexOf("/"), current.lastIndexOf("\\"));
    if (cut < 0 || (uncRootLength > 0 && cut < uncRootLength)) break;
    const parent = cut === 0 ? current.slice(0, 1) : current.slice(0, cut);
    if (parent === current) break;
    paths.push(
      parent.endsWith(separator) ? `${parent}node_modules` : `${parent}${separator}node_modules`,
    );
    if (cut === 0) break;
    current = parent;
  }
  return paths;
}

export const copyDirectoryPreservingSymlinks = Effect.fn("copyDirectoryPreservingSymlinks")(
  function* (source: string, destination: string) {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;

    // fs.cp rewrites links into the source tree. Recreate local junctions so probes remain isolated without symlink privileges.
    yield* fs.copy(source, destination);

    const restoreRelativeSymlinks = Effect.fn("build-desktop-artifact.restoreRelativeSymlinks")(
      function* (
        sourceDirectory: string,
        destinationDirectory: string,
      ): Effect.fn.Return<void, PlatformError | BundleNotSelfContainedError> {
        for (const { name: entry, type } of yield* fs.readDirectoryEntries(sourceDirectory)) {
          const sourceEntry = path.join(sourceDirectory, entry);
          const destinationEntry = path.join(destinationDirectory, entry);
          const kind = type === "Unknown" ? (yield* fs.lstat(sourceEntry)).type : type;
          if (kind === "SymbolicLink") {
            const linkTarget = yield* fs.readLink(sourceEntry);
            const absoluteSourceTarget = path.isAbsolute(linkTarget)
              ? linkTarget
              : path.resolve(path.dirname(sourceEntry), linkTarget);
            const sourceRelativeTarget = path.relative(source, absoluteSourceTarget);
            if (
              sourceRelativeTarget === ".." ||
              sourceRelativeTarget.startsWith(`..${path.sep}`) ||
              path.isAbsolute(sourceRelativeTarget)
            ) {
              return yield* new BundleNotSelfContainedError({
                exitCode: -1,
                output: `Refusing to copy symlink ${sourceEntry}: its target ${absoluteSourceTarget} escapes the packaged tree.`,
              });
            }
            const target = path.join(destination, sourceRelativeTarget);
            yield* fs.remove(destinationEntry, { recursive: true, force: true });
            yield* Effect.tryPromise({
              try: () => NodeFSP.symlink(target, destinationEntry, "junction"),
              catch: (cause) =>
                new BundleNotSelfContainedError({
                  exitCode: -1,
                  output: `Could not isolate ${sourceEntry}: ${String(cause)}`,
                }),
            });
          } else if (kind === "Directory") {
            yield* restoreRelativeSymlinks(sourceEntry, destinationEntry);
          }
        }
      },
    );

    yield* restoreRelativeSymlinks(source, destination);
  },
);

const stageNativeHelper = Effect.fn("desktopArtifact.stageNativeHelper")(function* (
  input: { readonly stageResourcesDir: string; readonly arch: typeof BuildArch.Type },
  platform: "win" | "linux",
  folder: string,
  name: string,
) {
  const source = yield* Config.String("CADRE_NATIVE_HELPERS_DIR").pipe(Config.withDefault(""));
  if (!source) return false;
  const path = yield* Path.Path;
  const fs = yield* FileSystem.FileSystem;
  if (!path.isAbsolute(source)) return yield* new InvalidRustServerError({ binary: source });
  const binary = path.join(source, name);
  yield* validateServerBinary(binary, platform, input.arch);
  const destination = path.join(input.stageResourcesDir, folder, name);
  yield* fs.makeDirectory(path.dirname(destination), { recursive: true });
  yield* fs.copyFile(binary, destination);
  if (platform === "linux") yield* fs.chmod(destination, 0o755);
  return true;
});

export const stageLinuxCaptureHelper = Effect.fn("stageLinuxCaptureHelper")(function* (input: {
  readonly backend: "kde" | "hyprland";
  readonly repoRoot: string;
  readonly stageResourcesDir: string;
  readonly arch: typeof BuildArch.Type;
  readonly verbose: boolean;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  if (
    yield* stageNativeHelper(
      input,
      "linux",
      `${input.backend}-capture`,
      `t3-${input.backend}-snap-shot`,
    )
  ) {
    if (input.backend === "hyprland")
      yield* fs.copy(
        path.join(input.repoRoot, "native/hyprland-snap-shot/protocols"),
        path.join(input.stageResourcesDir, "hyprland-capture/protocols"),
      );
    return;
  }
  const [rustTarget] = resolveResourceMonitorRustTargets("linux", input.arch);
  // CI skips Rust on helper-cache hits; allow reuse without rebuilding.
  const reuseHelpers = yield* Config.Boolean("T3CODE_DESKTOP_REUSE_LINUX_CAPTURE_HELPERS").pipe(
    Config.withDefault(false),
  );
  const binaryPath = path.join(
    input.repoRoot,
    `native/${input.backend}-snap-shot/target`,
    rustTarget!,
    `release/t3-${input.backend}-snap-shot`,
  );
  if (!reuseHelpers) {
    const spawnCommand = yield* resolveSpawnCommand("cargo", [
      "build",
      "--locked",
      "--release",
      "--manifest-path",
      path.join(input.repoRoot, `native/${input.backend}-snap-shot/Cargo.toml`),
      "--target",
      rustTarget!,
    ]);
    yield* runCommand(
      ChildProcess.make(spawnCommand.command, spawnCommand.args, {
        cwd: input.repoRoot,
        shell: spawnCommand.shell,
      }),
      {
        label: `cargo build ${input.backend} capture helper (${rustTarget})`,
        verbose: input.verbose,
      },
    );
  } else if (!(yield* fs.exists(binaryPath))) {
    return yield* new ResourceMonitorBuildOutputMissingError({
      binaryPath,
      rustTarget: rustTarget!,
      platform: "linux",
      arch: input.arch,
    });
  }
  const destination = path.join(input.stageResourcesDir, `${input.backend}-capture`);
  yield* fs.makeDirectory(destination, { recursive: true });
  const executable = path.join(destination, `t3-${input.backend}-snap-shot`);
  yield* fs.copyFile(binaryPath, executable);
  yield* fs.chmod(executable, 0o755);
  if (input.backend === "hyprland") {
    // The official protocol XML includes the BSD notices required with binary distribution.
    yield* fs.copy(
      path.join(input.repoRoot, "native/hyprland-snap-shot/protocols"),
      path.join(destination, "protocols"),
    );
  }
});

export const stageResourceMonitor = Effect.fn("stageResourceMonitor")(function* (input: {
  readonly repoRoot: string;
  readonly stageResourcesDir: string;
  readonly platform: typeof BuildPlatform.Type;
  readonly arch: typeof BuildArch.Type;
  readonly verbose: boolean;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const manifestPath = path.join(input.repoRoot, "native/resource-monitor/Cargo.toml");
  const executableName = resourceMonitorExecutableName(input.platform);
  if (
    input.platform !== "mac" &&
    (yield* stageNativeHelper(input, input.platform, "resource-monitor", executableName))
  )
    return;
  const rustTargets = resolveResourceMonitorRustTargets(input.platform, input.arch);
  const reuseResourceMonitor = yield* Config.Boolean("T3CODE_DESKTOP_REUSE_RESOURCE_MONITOR").pipe(
    Config.withDefault(false),
  );
  const builtBinaries: string[] = [];

  for (const rustTarget of rustTargets) {
    if (!reuseResourceMonitor) {
      const spawnCommand = yield* resolveSpawnCommand("cargo", [
        "build",
        "--locked",
        "--release",
        "--manifest-path",
        manifestPath,
        "--target",
        rustTarget,
      ]);
      yield* runCommand(
        ChildProcess.make(spawnCommand.command, spawnCommand.args, {
          cwd: input.repoRoot,
          shell: spawnCommand.shell,
        }),
        {
          label: `cargo build resource monitor (${rustTarget})`,
          verbose: input.verbose,
        },
      );
    }

    const binaryPath = path.join(
      input.repoRoot,
      "native/resource-monitor/target",
      rustTarget,
      "release",
      executableName,
    );
    if (!(yield* fs.exists(binaryPath))) {
      return yield* new ResourceMonitorBuildOutputMissingError({
        binaryPath,
        rustTarget,
        platform: input.platform,
        arch: input.arch,
      });
    }
    if (reuseResourceMonitor) {
      yield* Effect.log(`[desktop-artifact] Reusing cached resource monitor (${rustTarget}).`);
    }
    builtBinaries.push(binaryPath);
  }

  const destinationDirectory = path.join(input.stageResourcesDir, "resource-monitor");
  const destinationPath = path.join(destinationDirectory, executableName);
  yield* fs.remove(destinationDirectory, { recursive: true, force: true }).pipe(Effect.ignore);
  yield* fs.makeDirectory(destinationDirectory, { recursive: true });

  if (builtBinaries.length === 1) {
    yield* fs.copyFile(builtBinaries[0]!, destinationPath);
  } else {
    yield* runCommand(
      ChildProcess.make("lipo", ["-create", ...builtBinaries, "-output", destinationPath]),
      {
        label: "lipo resource monitor universal binary",
        verbose: input.verbose,
      },
    );
  }

  if (input.platform !== "win") {
    yield* fs.chmod(destinationPath, 0o755);
  }
});

export const stageBrowserSecret = Effect.fn("stageBrowserSecret")(function* (input: {
  readonly repoRoot: string;
  readonly stageResourcesDir: string;
  readonly platform: typeof BuildPlatform.Type;
  readonly arch: typeof BuildArch.Type;
  readonly verbose: boolean;
}) {
  if (input.platform !== "linux") return;
  if (yield* stageNativeHelper(input, "linux", "browser-secret", "t3-browser-secret")) return;
  // The helper links host libsecret and only builds on Linux; reject cross-host packaging that would silently omit it.
  const hostPlatform = yield* HostProcess.Platform;
  if (hostPlatform !== "linux") {
    return yield* new LinuxBrowserSecretHostError({ hostPlatform });
  }
  const path = yield* Path.Path;
  yield* runCommand(
    ChildProcess.make(
      "node",
      [
        path.join(input.repoRoot, "cadre-desktop/electron/scripts/build-browser-secret.mjs"),
        "--arch",
        input.arch === "arm64" ? "arm64" : "x64",
        "--output",
        path.join(input.stageResourcesDir, "browser-secret", "t3-browser-secret"),
      ],
      { cwd: input.repoRoot },
    ),
    { label: "build Linux browser secret helper", verbose: input.verbose },
  );
});

export const stageAppleSpeech = Effect.fn("stageAppleSpeech")(function* (input: {
  readonly repoRoot: string;
  readonly stageResourcesDir: string;
  readonly platform: typeof BuildPlatform.Type;
  readonly arch: typeof BuildArch.Type;
  readonly verbose: boolean;
}) {
  if (input.platform !== "mac") return;
  const path = yield* Path.Path;
  yield* runCommand(
    ChildProcess.make(
      "node",
      [
        path.join(input.repoRoot, "cadre-desktop/electron/scripts/build-apple-speech.mjs"),
        "--arch",
        input.arch,
        "--output",
        path.join(input.stageResourcesDir, "apple-speech", "t3-apple-speech"),
      ],
      { cwd: input.repoRoot },
    ),
    { label: "build macOS Apple Speech helper", verbose: input.verbose },
  );
});

const generateMacIconSet = Effect.fn("build-desktop-artifact.generateMacIconSet")(function* (
  sourcePng: string,
  targetIcns: string,
  tmpRoot: string,
  path: Path.Path,
  verbose: boolean,
) {
  const fs = yield* FileSystem.FileSystem;
  const iconsetDir = path.join(tmpRoot, "icon.iconset");
  yield* fs.makeDirectory(iconsetDir, { recursive: true });

  const iconSizes = [16, 32, 128, 256, 512] as const;
  for (const size of iconSizes) {
    yield* runCommand(
      ChildProcess.make(
        {},
      )`sips -z ${size} ${size} ${sourcePng} --out ${path.join(iconsetDir, `icon_${size}x${size}.png`)}`,
      { label: `sips icon ${size}x${size}`, verbose },
    );

    const retinaSize = size * 2;
    yield* runCommand(
      ChildProcess.make(
        {},
      )`sips -z ${retinaSize} ${retinaSize} ${sourcePng} --out ${path.join(iconsetDir, `icon_${size}x${size}@2x.png`)}`,
      { label: `sips icon ${size}x${size}@2x`, verbose },
    );
  }

  yield* runCommand(ChildProcess.make({})`iconutil -c icns ${iconsetDir} -o ${targetIcns}`, {
    label: "iconutil icns",
    verbose,
  });
});

const stageMacIcons = Effect.fn("build-desktop-artifact.stageMacIcons")(function* (
  stageResourcesDir: string,
  sourcePng: string,
  verbose: boolean,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  if (!(yield* fs.exists(sourcePng))) {
    return yield* new DesktopIconSourceMissingError({
      platform: "mac",
      sourcePath: sourcePng,
    });
  }

  const tmpRoot = yield* fs.makeTempDirectoryScoped({
    prefix: "t3code-icon-build-",
  });

  const iconPngPath = path.join(stageResourcesDir, "icon.png");
  const iconIcnsPath = path.join(stageResourcesDir, "icon.icns");

  yield* runCommand(ChildProcess.make({})`sips -z 512 512 ${sourcePng} --out ${iconPngPath}`, {
    label: "sips mac icon",
    verbose,
  });

  yield* generateMacIconSet(sourcePng, iconIcnsPath, tmpRoot, path, verbose);
});

export const stageDesktopDmgBackground = Effect.fn("stageDesktopDmgBackground")(function* (
  stageResourcesDir: string,
  channel: "latest" | "nightly",
  verbose: boolean,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const sourcePath = path.join(stageResourcesDir, "dmg", `dmg-background-${channel}.svg`);
  if (!(yield* fs.exists(sourcePath))) {
    return yield* new DesktopDmgBackgroundSourceMissingError({ channel, sourcePath });
  }

  for (const output of [
    { suffix: "", width: 640, height: 432 },
    { suffix: "@2x", width: 1280, height: 864 },
  ] as const) {
    const targetPath = path.join(
      stageResourcesDir,
      "dmg",
      `dmg-background-${channel}${output.suffix}.png`,
    );
    yield* runCommand(
      ChildProcess.make(
        {},
      )`sips -s format png -z ${output.height} ${output.width} ${sourcePath} --out ${targetPath}`,
      {
        label: `sips ${channel} DMG background${output.suffix || "@1x"}`,
        verbose,
      },
    );
  }
});

const stageLinuxIcons = Effect.fn("build-desktop-artifact.stageLinuxIcons")(function* (
  stageResourcesDir: string,
  sourcePng: string,
  verbose: boolean,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  if (!(yield* fs.exists(sourcePng))) {
    return yield* new DesktopIconSourceMissingError({
      platform: "linux",
      sourcePath: sourcePng,
    });
  }

  const iconPath = path.join(stageResourcesDir, "icon.png");
  yield* fs.copyFile(sourcePng, iconPath);

  const iconsDir = path.join(stageResourcesDir, "icons");
  yield* fs.makeDirectory(iconsDir, { recursive: true });
  for (const iconSize of LINUX_ICON_SIZES) {
    const target = path.join(iconsDir, `${iconSize}x${iconSize}.png`);
    if ((yield* HostProcess.Platform) === "darwin") {
      yield* runCommand(
        ChildProcess.make("sips", [
          "-z",
          String(iconSize),
          String(iconSize),
          sourcePng,
          "--out",
          target,
        ]),
        { label: `sips linux icon ${iconSize}x${iconSize}`, verbose },
      );
    } else {
      yield* stageLinuxIconSize(sourcePng, target, iconSize, verbose);
    }
  }
});

export function stageLinuxIconSize(
  sourcePng: string,
  targetPng: string,
  iconSize: number,
  verbose: boolean,
) {
  const resize = (command: string) =>
    runCommand(
      ChildProcess.make(command, [sourcePng, "-resize", `${iconSize}x${iconSize}`, targetPng]),
      { label: `${command} linux icon ${iconSize}x${iconSize}`, verbose },
    );

  return resize("magick").pipe(
    Effect.catch((primaryCause) =>
      resize("convert").pipe(
        Effect.mapError(
          (fallbackCause) =>
            new LinuxIconResizeError({
              operation: "resize",
              iconSize,
              primaryTool: "magick",
              fallbackTool: "convert",
              cause: new AggregateError(
                [primaryCause, fallbackCause],
                "Both Linux icon resize tool attempts failed.",
                { cause: primaryCause },
              ),
            }),
        ),
      ),
    ),
  );
}

const stageWindowsIcons = Effect.fn("build-desktop-artifact.stageWindowsIcons")(function* (
  stageResourcesDir: string,
  sourceIco: string,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  if (!(yield* fs.exists(sourceIco))) {
    return yield* new DesktopIconSourceMissingError({
      platform: "win",
      sourcePath: sourceIco,
    });
  }

  const iconPath = path.join(stageResourcesDir, "icon.ico");
  yield* fs.copyFile(sourceIco, iconPath);
});

const validateBundledClientAssets = Effect.fn("build-desktop-artifact.validateBundledClientAssets")(
  function* (clientDir: string) {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const indexPath = path.join(clientDir, "index.html");
    const indexHtml = yield* fs.readFileString(indexPath);
    const refs = [...indexHtml.matchAll(/\b(?:src|href)=["']([^"']+)["']/g)]
      .map((match) => match[1])
      .filter((value): value is string => value !== undefined);
    const missing: string[] = [];

    for (const ref of refs) {
      const normalizedRef = ref.split("#")[0]?.split("?")[0] ?? "";
      if (!normalizedRef) continue;
      if (normalizedRef.startsWith("http://") || normalizedRef.startsWith("https://")) continue;
      if (normalizedRef.startsWith("data:") || normalizedRef.startsWith("mailto:")) continue;

      const ext = path.extname(normalizedRef);
      if (!ext) continue;

      const relativePath = normalizedRef.replace(/^\/+/, "");
      const assetPath = path.join(clientDir, relativePath);
      if (!(yield* fs.exists(assetPath))) {
        missing.push(normalizedRef);
      }
    }

    if (missing.length > 0) {
      return yield* new BundledClientAssetsMissingError({
        indexPath,
        missingFiles: missing,
      });
    }
  },
);

export function resolveDesktopRuntimeDependencies(
  dependencies: Record<string, string> | undefined,
  catalog: Record<string, string>,
): Record<string, string> {
  if (!dependencies || Object.keys(dependencies).length === 0) {
    return {};
  }

  return resolveCatalogDependencies(
    selectDesktopRuntimeExternalDependencies(dependencies),
    catalog,
    "cadre-desktop/electron",
  );
}

export const resolveGitHubPublishConfig = Effect.fn("resolveGitHubPublishConfig")(function* (
  updateChannel: "latest" | "nightly",
) {
  const env = yield* Config.all({
    updateRepository: Config.String("CADRE_DESKTOP_UPDATE_REPOSITORY").pipe(Config.option),
  });
  const rawRepo = (Option.getOrUndefined(env.updateRepository)?.trim() || "").trim();
  if (!rawRepo) return undefined;

  const [owner, repo, ...rest] = rawRepo.split("/");
  if (!owner || !repo || rest.length > 0) return undefined;

  return {
    provider: "github",
    owner,
    repo,
    releaseType: updateChannel === "nightly" ? "prerelease" : "release",
    ...(updateChannel === "nightly" ? { channel: "nightly" as const } : {}),
  };
});

export function resolveDesktopUpdateChannel(version: string): "latest" | "nightly" {
  return /-nightly\.\d{8}\.\d+$/.test(version) ? "nightly" : "latest";
}

export function isDesktopPreviewVersion(version: string): boolean {
  return /-pr\./.test(version) || /-preview\.\d{8}\.\d+$/.test(version);
}

export function resolveDesktopWebAssetBrand(version: string): WebAssetBrand {
  return resolveWebAssetBrandForChannel(resolveDesktopUpdateChannel(version));
}

export function resolveDesktopBuildIconAssets(version: string): DesktopBuildIconAssets {
  if (resolveDesktopUpdateChannel(version) === "nightly") {
    return {
      macIconPng: BRAND_ASSET_PATHS.nightlyMacIconPng,
      linuxIconPng: BRAND_ASSET_PATHS.nightlyLinuxIconPng,
      windowsIconIco: BRAND_ASSET_PATHS.nightlyWindowsIconIco,
    };
  }

  return {
    macIconPng: BRAND_ASSET_PATHS.productionMacIconPng,
    linuxIconPng: BRAND_ASSET_PATHS.productionLinuxIconPng,
    windowsIconIco: BRAND_ASSET_PATHS.productionWindowsIconIco,
  };
}

export function resolveMockUpdateServerUrl(mockUpdateServerPort: number | undefined): string {
  return `http://localhost:${mockUpdateServerPort ?? 3000}`;
}

// electron-builder reads user-agent syntax (pnpm/version), not packageManager syntax (pnpm@version).
export function resolvePackageManagerUserAgent(packageManager: string): string {
  const trimmed = packageManager.trim();
  const versionSeparator = trimmed.lastIndexOf("@");
  if (versionSeparator <= 0 || versionSeparator === trimmed.length - 1) {
    return trimmed;
  }

  return `${trimmed.slice(0, versionSeparator)}/${trimmed.slice(versionSeparator + 1)}`;
}

export function resolveDesktopProductName(version: string): string {
  return resolveDesktopUpdateChannel(version) === "nightly"
    ? "Cadre (Nightly)"
    : (desktopPackageJson.productName ?? "Cadre");
}

export const createBuildConfig = Effect.fn("createBuildConfig")(function* (
  platform: typeof BuildPlatform.Type,
  target: string,
  version: string,
  signed: boolean,
  mockUpdates: boolean,
  mockUpdateServerPort: number | undefined,
  macPasskeySigning:
    | {
        readonly entitlementsPath: string;
        readonly provisioningProfilePath: string;
      }
    | undefined,
  wslRuntimeBundled = false,
  arch?: typeof BuildArch.Type,
  officeUnpack: readonly string[] = [],
  rustServer = rustServerName(platform),
) {
  const buildConfig: Record<string, unknown> = {
    appId: `${DESKTOP_APP_ID}.rust`,
    productName: resolveDesktopProductName(version),
    artifactName: "Cadre-${version}-${arch}.${ext}",
    electronLanguages: [...DESKTOP_ELECTRON_LANGUAGES],
    // Electron helpers use the embedded JavaScript runtime.
    electronFuses: {
      enableNodeCliInspectArguments: false,
      // Nothing signs an unsigned macOS build after the flip, which voids its ad hoc signature.
      resetAdHocDarwinSignature: platform === "mac" && !signed,
    },
    files: [
      ...DESKTOP_FILE_EXCLUSIONS,
      ...(platform === "mac"
        ? resolveMacFileExclusions(arch)
        : platform === "linux"
          ? LINUX_FILE_EXCLUSIONS
          : []),
    ],
    directories: {
      buildResources: "cadre-desktop/electron/resources",
    },
    // Disable smart unpack so native packages' JS/metadata stay archived and avoid slowing NSIS with loose files.
    ...(platform === "win"
      ? {
          asar: { smartUnpack: false },
          asarUnpack: [WINDOWS_NATIVE_ASAR_UNPACK_GLOB],
        }
      : {
          asarUnpack: [
            ...(platform === "mac" ? ["cadre-desktop/web/dist/**/*"] : []),
            "**/node_modules/@transcribe-cpp/**/*.{dylib,so,so.*}",
            // Independent ZIP entries let the Mac updater reuse these assets across ASAR changes.
            ...(platform === "mac"
              ? ["cadre-desktop/web/dist/assets/*.{otf,ttf,woff,woff2,glb}", ...officeUnpack]
              : []),
          ],
        }),
    extraResources: [
      ...DESKTOP_EXTRA_RESOURCES,
      { from: rustServer, to: rustServerName(platform) },
      {
        from: "cadre-desktop/electron/prod-resources/speech-native",
        to: "speech-native",
      },
      ...(platform === "linux" ? LINUX_CAPTURE_EXTRA_RESOURCES : []),
      ...(platform === "linux" ? LINUX_BROWSER_SECRET_EXTRA_RESOURCES : []),
      ...(platform === "mac" ? MAC_APPLE_SPEECH_EXTRA_RESOURCES : []),
      ...(platform === "win" && wslRuntimeBundled ? WSL_RUNTIME_EXTRA_RESOURCES : []),
    ],
  };
  const updateChannel = resolveDesktopUpdateChannel(version);
  // Missing publish config infers a GitHub feed from tokens; staging has no repository, so manifest generation would crash.
  buildConfig.publish = null;
  if (!isDesktopPreviewVersion(version)) {
    const publishConfig = yield* resolveGitHubPublishConfig(updateChannel);
    if (publishConfig) {
      buildConfig.publish = [publishConfig];
    } else if (mockUpdates) {
      buildConfig.publish = [
        {
          provider: "generic",
          url: resolveMockUpdateServerUrl(mockUpdateServerPort),
        },
      ];
    }
  }

  if (platform === "mac") {
    const path = yield* Path.Path;
    const repoRoot = yield* RepoRoot;
    buildConfig.afterPack = path.join(repoRoot, "scripts/macos-after-pack.ts");
    buildConfig.mac = {
      target: target === "dmg" ? [target, "zip"] : [target],
      icon: "icon.icns",
      category: "public.app-category.developer-tools",
      extendInfo: {
        // macOS 26 offers Messages/Mail codes in every text field unless opted out.
        NSAutoFillRequiresTextContentTypeForOneTimeCodeOnMac: true,
        NSLocalNetworkUsageDescription:
          "Cadre connects to devices on your local network for remote environments and commands run by terminals and coding agents.",
        NSCalendarsUsageDescription: "Commands you run in Cadre may need access to your calendars.",
        NSCalendarsFullAccessUsageDescription:
          "Commands you run in Cadre may need to read and write your calendar events.",
        NSCalendarsWriteOnlyAccessUsageDescription:
          "Commands you run in Cadre may need to add events to your calendars.",
        NSScreenCaptureUsageDescription:
          "Cadre captures the active window when you use the window capture shortcut.",
        NSCameraUsageDescription:
          "Cadre lets commands run by terminals and coding agents use the camera.",
        NSMicrophoneUsageDescription:
          "Cadre lets commands run by terminals and coding agents use the microphone.",
        NSAppleEventsUsageDescription:
          "Cadre lets commands run by terminals and coding agents control other apps.",
        NSSpeechRecognitionUsageDescription:
          "Cadre transcribes your dictation on this Mac when you choose Apple Speech.",
        // macOS lists an app under Default web browser only when it opens web
        // pages as documents as well as http and https links (see protocols).
        CFBundleDocumentTypes: [
          {
            CFBundleTypeName: "Web page",
            CFBundleTypeRole: "Viewer",
            LSHandlerRank: "Alternate",
            LSItemContentTypes: ["public.html", "public.xhtml"],
          },
        ],
      },
      protocols: [
        {
          name: "Cadre",
          schemes: ["cadre", "cadre-dev"],
        },
        {
          name: "Web site URL",
          schemes: ["http", "https"],
          role: "Viewer",
        },
      ],
      ...(signed ? { sign: path.join(repoRoot, "scripts/sign-macos.ts") } : {}),
      ...(macPasskeySigning
        ? {
            entitlements: macPasskeySigning.entitlementsPath,
            provisioningProfile: macPasskeySigning.provisioningProfilePath,
          }
        : {}),
    };
  }

  if (platform === "mac" && target === "dmg") {
    buildConfig.dmg = {
      // Finder caches DMG backgrounds by volume name; give each installer its own.
      title: `${resolveDesktopProductName(version)} ${version} Installer`,
      background: `dmg/dmg-background-${updateChannel}.png`,
      window: {
        width: 640,
        // DMG bounds include Finder's 32px title bar; keep that artwork strip clear.
        height: 432,
      },
      contents: [
        { x: 166, y: 214, type: "file" },
        { x: 474, y: 214, type: "link", path: "/Applications" },
      ],
      iconSize: 120,
      iconTextSize: 12,
    };
  }

  if (platform === "linux") {
    // Pin the static AppImage runtime so hosts with only FUSE 3 do not need libfuse2.
    buildConfig.toolsets = { appimage: "1.0.3" };
    const path = yield* Path.Path;
    const repoRoot = yield* RepoRoot;
    buildConfig.afterPack = path.join(repoRoot, "scripts/linux-after-pack.ts");
    buildConfig.linux = {
      target: target === "AppImage" ? [target, "deb"] : [target],
      executableName: "cadre",
      icon: "icons",
      category: "Development",
      synopsis: "Desktop GUI for coding agents",
      maintainer: "T3 Tools <hello@t3.codes>",
      protocols: [
        {
          name: "Cadre",
          schemes: ["cadre", "cadre-dev"],
        },
      ],
      desktop: {
        entry: {
          // Match Electron's WM_CLASS from setDesktopName so docks use this launcher.
          StartupWMClass: "com.oxxultus.Cadre",
        },
      },
    };
    // electron-updater replaces an installed AppImage in place only when its name has no x.y.z version.
    if (buildConfig.publish) {
      buildConfig.appImage = {
        artifactName:
          updateChannel === "nightly" ? "T3-Code-Nightly-${arch}.${ext}" : "T3-Code-${arch}.${ext}",
      };
    }
    buildConfig.deb = {
      // FPM runs outside the staged app directory, so source paths must be absolute.
      fpm: [
        `${path.join(repoRoot, "cadre-desktop/electron/resources/linux/com.oxxultus.cadre.metainfo.xml")}=/usr/share/metainfo/com.oxxultus.cadre.metainfo.xml`,
        `${path.join(repoRoot, "LICENSE")}=/usr/share/doc/t3code/copyright`,
      ],
      // Debian 13 and Ubuntu 24.04 use 64-bit-time names; retain old-name fallbacks.
      depends: [
        "libasound2t64 | libasound2",
        "libatspi2.0-0t64 | libatspi2.0-0",
        "libgbm1",
        "libgtk-3-0t64 | libgtk-3-0",
        "libnotify4",
        "libnss3",
        "libsecret-1-0",
        "libuuid1",
        "libxss1",
        "libxtst6",
        "xdg-utils",
      ],
    };
  }

  if (platform === "win") {
    buildConfig.npmRebuild = false;
    buildConfig.nsis = {
      differentialPackage: true,
      include: "cadre-desktop/electron/resources/installer.nsh",
    };
    const winConfig: Record<string, unknown> = {
      target: [target],
      icon: "icon.ico",
      // Smart App Control validates unpacked native libraries independently; sign them too.
      signExts: [".node", ".dll"],
      // Resource editing sets product icons even when code signing is disabled.
      signAndEditExecutable: true,
    };
    if (signed && (yield* HostProcess.Platform) === "win32") {
      winConfig.azureSignOptions = yield* AzureTrustedSigningOptionsConfig;
    } else if (signed) {
      const path = yield* Path.Path;
      const { publisherName } = yield* AzureTrustedSigningOptionsConfig;
      winConfig.signtoolOptions = {
        sign: yield* path.fromFileUrl(new URL("./lib/windows-jsign.ts", import.meta.url)),
        signingHashAlgorithms: ["sha256"],
        publisherName: [publisherName],
      };
    }
    buildConfig.win = winConfig;
  }

  return buildConfig;
});

const assertPlatformBuildResources = Effect.fn("assertPlatformBuildResources")(function* (
  platform: typeof BuildPlatform.Type,
  stageResourcesDir: string,
  iconAssets: DesktopBuildIconAssets,
  verbose: boolean,
) {
  if (platform === "mac") {
    yield* stageMacIcons(stageResourcesDir, iconAssets.macIconPng, verbose);
    return;
  }

  if (platform === "linux") {
    yield* stageLinuxIcons(stageResourcesDir, iconAssets.linuxIconPng, verbose);
    return;
  }

  if (platform === "win") {
    yield* stageWindowsIcons(stageResourcesDir, iconAssets.windowsIconIco);
  }
});

// The digest verifies extraction and names the cache; hash the exact archive bytes that ship.
export const stageWslRuntimeArchive = Effect.fn("stageWslRuntimeArchive")(function* (input: {
  readonly sourceArchivePath: string;
  readonly archivePath: string;
  readonly hashPath: string;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const sourceExists = yield* fs
    .exists(input.sourceArchivePath)
    .pipe(Effect.orElseSucceed(() => false));
  if (!sourceExists) {
    return yield* new WslRuntimeArchiveMissingError({ archivePath: input.sourceArchivePath });
  }
  yield* fs.makeDirectory(path.dirname(input.archivePath), { recursive: true });
  yield* fs.copyFile(input.sourceArchivePath, input.archivePath);
  const hash = NodeCrypto.createHash("sha256");
  yield* fs
    .stream(input.archivePath)
    .pipe(Stream.runForEach((chunk) => Effect.sync(() => hash.update(chunk))));
  const digest = hash.digest("hex");
  yield* fs.writeFileString(input.hashPath, `${digest}\n`);
  yield* Effect.log(
    `[desktop-artifact] Staged WSL runtime archive at ${input.archivePath} (${digest}).`,
  );
});

// Match cliArchiveStem without its circular import. WSL uses the Windows host's architecture.
export const wslRuntimeArchiveStem = (version: string, arch: typeof BuildArch.Type): string =>
  `cadre-${version}-linux-${arch}`;

export const parseWslRuntimeArchiveMembers = (listing: string): ReadonlyArray<string> =>
  listing
    .split(/\r?\n/)
    .map((member) => member.replace(/^\.\//, "").replace(/\/$/, ""))
    .filter((member) => member.length > 0);

function collectUnpackedAsarFiles(
  directory: DirectoryRecord,
  parentPath = "",
  output: string[] = [],
): readonly string[] {
  for (const [name, entry] of Object.entries(directory.files)) {
    const entryPath = parentPath.length === 0 ? name : `${parentPath}/${name}`;
    if ("files" in entry) {
      collectUnpackedAsarFiles(entry, entryPath, output);
    } else if (entry.unpacked) {
      output.push(entryPath);
    }
  }
  return output;
}

const countPayloadFiles = Effect.fn("desktopArtifact.countPayloadFiles")(function* (root: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const pendingDirectories = [root];
  let count = 0;

  while (pendingDirectories.length > 0) {
    const directory = pendingDirectories.pop();
    if (directory === undefined) break;
    const entries = yield* fs.readDirectoryEntries(directory);
    for (const { name, type } of entries) {
      const entryPath = path.join(directory, name);
      const kind = yield* resolveEntryType(fs, entryPath, type);
      if (kind === "Directory") {
        pendingDirectories.push(entryPath);
      } else if (kind === "File") {
        count += 1;
      }
    }
  }

  return count;
});

const rustServerName = (platform: typeof BuildPlatform.Type) =>
  platform === "win" ? "cadre-server.exe" : "cadre-server";

const validateServerBinary = Effect.fn("desktopArtifact.validateServerBinary")(function* (
  binary: string,
  platform: typeof BuildPlatform.Type,
  arch: typeof BuildArch.Type,
) {
  const fs = yield* FileSystem.FileSystem;
  const stat = yield* fs.stat(binary);
  const invalid = () => new InvalidRustServerError({ binary });
  if (stat.type !== "File" || !stat.size || (platform !== "win" && !(stat.mode & 0o111)))
    return yield* invalid();
  if (platform === "mac") return;
  if (arch === "universal") return yield* invalid();
  if (platform === "linux") {
    if ((yield* readElfMachine(binary)) !== LINUX_ELF_MACHINES[arch]) return yield* invalid();
    return;
  }
  const header = yield* Effect.scoped(
    fs.open(binary).pipe(Effect.flatMap((file) => file.readAlloc(4096))),
  );
  if (Option.isNone(header) || header.value.length < 64) return yield* invalid();
  const bytes = header.value;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const pe = view.getUint32(60, true);
  if (
    view.getUint16(0, true) !== 0x5a4d ||
    pe < 64 ||
    pe + 26 > view.byteLength ||
    view.getUint32(pe, true) !== 0x4550 ||
    view.getUint16(pe + 4, true) !== (arch === "x64" ? 0x8664 : 0xaa64) ||
    view.getUint16(pe + 24, true) !== 0x20b ||
    (view.getUint16(pe + 22, true) & 0x2002) !== 2
  )
    return yield* invalid();
});

const validateRustResources = Effect.fn("desktopArtifact.validateRustResources")(function* (
  resources: string,
  platform: typeof BuildPlatform.Type,
  arch: typeof BuildArch.Type,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const asarPath = path.join(resources, "app.asar");
  yield* validateServerBinary(path.join(resources, rustServerName(platform)), platform, arch);
  if (yield* fs.exists(path.join(resources, WINDOWS_SERVER_ASAR_RESOURCE)))
    return yield* new BundleNotSelfContainedError({
      exitCode: 1,
      output: "Unexpected Node server sidecar in the Rust bundle.",
    });
  if (platform === "mac") {
    const index = yield* fs.stat(
      path.join(resources, "app.asar.unpacked", "cadre-desktop", "web", "dist", "index.html"),
    );
    if (index.type !== "File" || !index.size)
      return yield* new BundleNotSelfContainedError({
        exitCode: 1,
        output: "Missing unpacked web client.",
      });
  }
  const members = yield* Effect.try({
    try: () => {
      statFile(asarPath, path.join("cadre-desktop", "electron", "dist-electron", "boot.cjs"));
      const entry = statFile(asarPath, path.join("cadre-desktop", "web", "dist", "index.html"));
      if (Boolean(entry.unpacked) !== (platform === "mac") || !("size" in entry) || !entry.size) {
        throw new Error("Unexpected client asset layout in the Rust bundle.");
      }
      return listPackage(asarPath, { isPack: false }).map((name) => name.replaceAll("\\", "/"));
    },
    catch: () =>
      new BundleNotSelfContainedError({
        exitCode: 1,
        output: "Cadre is missing the desktop launcher or client assets.",
      }),
  });
  const extra = members.find((name) => name.startsWith("/apps/server/"));
  if (extra)
    return yield* new BundleNotSelfContainedError({
      exitCode: 1,
      output: `Unexpected Node server file in the Rust bundle: ${extra}`,
    });
});

/**
 * The fff probe needs a host of the target's platform and architecture; the
 * bundle self-check needs a Windows host. A cross build defers both to
 * scripts/verify-windows-desktop-artifact.ts.
 */
export const verifyWindowsPackagedRuntime = Effect.fn(
  "desktopArtifact.verifyWindowsPackagedRuntime",
)(function* (input: {
  readonly packagedAppDir: string;
  readonly appExecutableName: string;
  readonly targetArch: typeof BuildArch.Type;
  readonly verbose: boolean;
}) {
  const path = yield* Path.Path;
  const resources = path.join(input.packagedAppDir, "resources");
  return yield* validateRustResources(resources, "win", input.targetArch);
});

export const validateWindowsPackagedPayload = Effect.fn(
  "desktopArtifact.validateWindowsPackagedPayload",
)(function* (input: {
  readonly stageDistDir: string;
  readonly appExecutableName: string;
  readonly targetArch: typeof BuildArch.Type;
  readonly appVersion: string;
  readonly expectWslRuntime?: boolean;
  readonly fileLimit?: number;
  readonly verbose?: boolean;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const fileLimit = input.fileLimit ?? WINDOWS_PACKAGED_PAYLOAD_FILE_LIMIT;
  const isFile = (filePath: string) =>
    fs.stat(filePath).pipe(
      Effect.map((stat) => stat.type === "File"),
      Effect.orElseSucceed(() => false),
    );
  const stageEntries = yield* fs.readDirectoryEntries(input.stageDistDir);
  let packagedAppDir: string | undefined;

  for (const { name, type } of stageEntries) {
    if (!name.endsWith("-unpacked")) continue;
    const candidate = path.join(input.stageDistDir, name);
    const kind = yield* resolveEntryType(fs, candidate, type).pipe(
      Effect.orElseSucceed(() => null),
    );
    if (kind === "Directory") {
      packagedAppDir = candidate;
      break;
    }
  }

  if (packagedAppDir === undefined) {
    return yield* new WindowsPackagedPayloadValidationError({
      reason: "packaged-app-missing",
      packagedAppDir: path.join(input.stageDistDir, "win-unpacked"),
    });
  }

  const resourcesDir = path.join(packagedAppDir, "resources");
  const unpackedFiles: string[] = [];
  if (!(yield* isFile(path.join(resourcesDir, rustServerName("win")))))
    return yield* new InvalidRustServerError({
      binary: path.join(resourcesDir, rustServerName("win")),
    });
  const resourceMonitorPath = path.join(
    resourcesDir,
    "resource-monitor",
    resourceMonitorExecutableName("win"),
  );
  if (!(yield* isFile(resourceMonitorPath))) {
    return yield* new WindowsPackagedPayloadValidationError({
      reason: "resource-monitor-missing",
      packagedAppDir,
      missingFiles: ["resource-monitor/t3-resource-monitor.exe"],
    });
  }

  const wslArchivePath = path.join(resourcesDir, WSL_RUNTIME_ARCHIVE_NAME);
  const wslArchiveHashPath = path.join(resourcesDir, WSL_RUNTIME_ARCHIVE_HASH_NAME);
  const [hasWslArchive, hasWslArchiveHash] = yield* Effect.all([
    isFile(wslArchivePath),
    isFile(wslArchiveHashPath),
  ]);
  if (input.expectWslRuntime === true && (!hasWslArchive || !hasWslArchiveHash)) {
    return yield* new WindowsPackagedPayloadValidationError({
      reason: "wsl-runtime-missing",
      packagedAppDir,
      missingFiles: [
        ...(hasWslArchive ? [] : [WSL_RUNTIME_ARCHIVE_NAME]),
        ...(hasWslArchiveHash ? [] : [WSL_RUNTIME_ARCHIVE_HASH_NAME]),
      ],
    });
  }
  if (hasWslArchive !== hasWslArchiveHash) {
    return yield* new WindowsPackagedPayloadValidationError({
      reason: "wsl-runtime-missing",
      packagedAppDir,
      missingFiles: [hasWslArchive ? WSL_RUNTIME_ARCHIVE_HASH_NAME : WSL_RUNTIME_ARCHIVE_NAME],
    });
  }
  if (hasWslArchive && hasWslArchiveHash) {
    const invalidWslRuntime = (cause: unknown) =>
      new WindowsPackagedPayloadValidationError({
        reason: "wsl-runtime-invalid",
        packagedAppDir,
        cause,
      });
    const recordedHash = yield* fs
      .readFileString(wslArchiveHashPath)
      .pipe(Effect.mapError(invalidWslRuntime));
    const expectedHash = recordedHash.trim().toLowerCase();
    if (!/^[0-9a-f]{64}$/.test(expectedHash)) {
      return yield* invalidWslRuntime(new Error("invalid WSL runtime SHA-256 sidecar"));
    }
    const archiveHash = NodeCrypto.createHash("sha256");
    yield* fs.stream(wslArchivePath).pipe(
      Stream.runForEach((chunk) => Effect.sync(() => archiveHash.update(chunk))),
      Effect.mapError(invalidWslRuntime),
    );
    const actualHash = archiveHash.digest("hex");
    if (actualHash !== expectedHash) {
      return yield* invalidWslRuntime(
        new Error(`WSL runtime SHA-256 mismatch: expected ${expectedHash}, got ${actualHash}`),
      );
    }

    const listing = yield* spawnAndCollectOutput(
      ChildProcess.make("tar", ["-tzf", WSL_RUNTIME_ARCHIVE_NAME], {
        cwd: resourcesDir,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }),
    ).pipe(Effect.mapError(invalidWslRuntime));
    if (listing.exitCode !== 0) {
      return yield* invalidWslRuntime(
        new Error(`tar could not list WSL runtime archive: ${listing.stderr.trim()}`),
      );
    }
    const members = parseWslRuntimeArchiveMembers(listing.stdout);
    // The WSL installer finds cadre under the archive's single stem-named directory.
    const stem = wslRuntimeArchiveStem(input.appVersion, input.targetArch);
    const topLevel = new Set(members.map((member) => member.split("/")[0]));
    if (topLevel.size !== 1 || !topLevel.has(stem)) {
      return yield* invalidWslRuntime(
        new Error(
          `WSL runtime archive must contain a single top-level directory ${stem}, found ${[...topLevel].join(", ") || "nothing"}`,
        ),
      );
    }
    const requiredMembers = [stem + "/cadre", stem + "/client/index.html"];
    const missingMembers = requiredMembers.filter((member) => !members.includes(member));
    if (missingMembers.length > 0) {
      return yield* new WindowsPackagedPayloadValidationError({
        reason: "wsl-runtime-invalid",
        packagedAppDir,
        missingFiles: missingMembers,
        cause: new Error("WSL runtime archive is not a Linux CLI release archive"),
      });
    }
    const bundleEntry = members.find((member) => member.endsWith("/bin.mjs"));
    if (bundleEntry !== undefined) {
      return yield* invalidWslRuntime(
        new Error(`WSL runtime archive contains a server bundle entry ${bundleEntry}`),
      );
    }
  }

  const fileCount = yield* countPayloadFiles(packagedAppDir);
  if (fileCount > fileLimit) {
    return yield* new WindowsPackagedPayloadValidationError({
      reason: "file-limit-exceeded",
      packagedAppDir,
      fileCount,
      fileLimit,
    });
  }

  yield* verifyWindowsPackagedRuntime({
    packagedAppDir,
    appExecutableName: input.appExecutableName,
    targetArch: input.targetArch,
    verbose: input.verbose ?? false,
  });

  yield* Effect.log(
    `[desktop-artifact] Validated Windows payload (${String(fileCount)} files, ${String(unpackedFiles.length)} sidecar natives).`,
  );
  return { packagedAppDir, fileCount, unpackedFiles } as const;
});

export class MacPackagedAppMissingError extends Schema.TaggedError<MacPackagedAppMissingError>()(
  "MacPackagedAppMissingError",
  { stageDistDir: Schema.String },
) {
  override get message(): string {
    return `Expected electron-builder to leave a packaged .app with Contents/Resources/app.asar under ${this.stageDistDir}/mac*.`;
  }
}

export const validateMacPackagedPayload = Effect.fn("desktopArtifact.validateMacPackagedPayload")(
  function* (input: { readonly stageDistDir: string; readonly verbose?: boolean }) {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const asarPaths: string[] = [];
    for (const entry of yield* fs.readDirectory(input.stageDistDir)) {
      if (!entry.startsWith("mac")) continue;
      const outputDir = path.join(input.stageDistDir, entry);
      const apps = yield* fs.readDirectory(outputDir).pipe(Effect.orElseSucceed(() => []));
      for (const app of apps) {
        if (app.endsWith(".app")) {
          asarPaths.push(path.join(outputDir, app, "Contents/Resources/app.asar"));
        }
      }
    }
    if (asarPaths.length === 0) {
      return yield* new MacPackagedAppMissingError({ stageDistDir: input.stageDistDir });
    }
    for (const asarPath of asarPaths) {
      yield* validateRustResources(path.dirname(asarPath), "mac", "universal");
    }
    yield* Effect.log(
      `[desktop-artifact] Validated macOS payload (${String(asarPaths.length)} app bundle(s)).`,
    );
  },
);

export class LinuxPackagedAppMissingError extends Schema.TaggedError<LinuxPackagedAppMissingError>()(
  "LinuxPackagedAppMissingError",
  { stageDistDir: Schema.String },
) {
  override get message(): string {
    return `Expected electron-builder to leave resources/app.asar under ${this.stageDistDir}/linux*-unpacked.`;
  }
}

export class LinuxPackagedPayloadValidationError extends Schema.TaggedError<LinuxPackagedPayloadValidationError>()(
  "LinuxPackagedPayloadValidationError",
  {
    packagedAppDir: Schema.String,
    targetArch: Schema.String,
    missingFiles: Schema.Array(Schema.String),
    wrongArchitectureFiles: Schema.Array(Schema.String),
    cause: Schema.optionalKey(Schema.Defect()),
  },
) {
  override get message(): string {
    const problems = [
      ...this.missingFiles.map((file) => `missing ${file}`),
      ...this.wrongArchitectureFiles.map((file) => `not built for ${this.targetArch}: ${file}`),
    ];
    return problems.length === 0
      ? `Linux packaged payload at ${this.packagedAppDir} could not be validated.`
      : `Linux packaged payload at ${this.packagedAppDir} is invalid:\n  ${problems.join("\n  ")}`;
  }
}

const LINUX_ELF_MACHINES = { x64: 0x3e, arm64: 0xb7 } as const;

/** Returns ELF e_machine, or undefined when the file is not ELF. */
const readElfMachine = Effect.fn("desktopArtifact.readElfMachine")(function* (filePath: string) {
  const fs = yield* FileSystem.FileSystem;
  const header = yield* Effect.scoped(
    fs.open(filePath).pipe(Effect.flatMap((file) => file.readAlloc(20))),
  );
  if (Option.isNone(header)) return undefined;
  const bytes = header.value;
  if (
    bytes.length < 20 ||
    bytes[0] !== 0x7f ||
    bytes[1] !== 0x45 ||
    bytes[2] !== 0x4c ||
    bytes[3] !== 0x46
  ) {
    return undefined;
  }
  // EI_DATA 2 is big-endian.
  return bytes[5] === 2 ? (bytes[18]! << 8) | bytes[19]! : bytes[18]! | (bytes[19]! << 8);
});

export const validateLinuxPackagedPayload = Effect.fn(
  "desktopArtifact.validateLinuxPackagedPayload",
)(function* (input: { readonly stageDistDir: string; readonly verbose?: boolean }) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const appDirs = (yield* fs.readDirectory(input.stageDistDir)).filter(
    (entry) => entry.startsWith("linux") && entry.endsWith("-unpacked"),
  );
  if (appDirs.length === 0) {
    return yield* new LinuxPackagedAppMissingError({ stageDistDir: input.stageDistDir });
  }
  for (const appDir of appDirs) {
    const packagedAppDir = path.join(input.stageDistDir, appDir);
    // electron-builder names the x64 output linux-unpacked and others linux-<arch>-unpacked.
    const targetArch =
      appDir === "linux-unpacked" ? "x64" : appDir.slice("linux-".length, -"-unpacked".length);
    const expectedMachine =
      targetArch === "x64" || targetArch === "arm64" ? LINUX_ELF_MACHINES[targetArch] : undefined;
    const resourcesDir = path.join(packagedAppDir, "resources");
    const asarPath = path.join(resourcesDir, "app.asar");
    const invalid = (fields: {
      readonly missingFiles?: readonly string[];
      readonly wrongArchitectureFiles?: readonly string[];
      readonly cause?: unknown;
    }) =>
      new LinuxPackagedPayloadValidationError({
        packagedAppDir,
        targetArch,
        missingFiles: fields.missingFiles ?? [],
        wrongArchitectureFiles: fields.wrongArchitectureFiles ?? [],
        ...(fields.cause === undefined ? {} : { cause: fields.cause }),
      });
    if (expectedMachine === undefined) {
      return yield* invalid({ cause: new Error(`Unsupported Linux architecture ${targetArch}`) });
    }

    const unpackedFiles = yield* Effect.try({
      try: () => collectUnpackedAsarFiles(getRawHeader(asarPath).header),
      catch: (cause) => invalid({ cause }),
    });
    const missingFiles: string[] = [];
    const wrongArchitectureFiles: string[] = [];
    const checkFile = Effect.fn(function* (relativePath: string, mustBeElf: boolean) {
      const filePath = path.join(resourcesDir, ...relativePath.split("/"));
      const stat = yield* fs.stat(filePath).pipe(Effect.orElseSucceed(() => null));
      if (stat?.type !== "File") {
        missingFiles.push(relativePath);
        return;
      }
      const machine = yield* readElfMachine(filePath).pipe(
        Effect.mapError((cause) => invalid({ cause })),
      );
      if (machine === undefined ? !mustBeElf : machine === expectedMachine) return;
      // node-gyp-build picks prebuilds/<platform>-<arch>/ at runtime, so packages ship every arch's.
      const machineArch = Object.entries(LINUX_ELF_MACHINES).find(([, m]) => m === machine)?.[0];
      if (machineArch !== undefined && relativePath.includes(`/prebuilds/linux-${machineArch}/`)) {
        return;
      }
      wrongArchitectureFiles.push(relativePath);
    });
    for (const unpackedFile of unpackedFiles) {
      yield* checkFile(`app.asar.unpacked/${unpackedFile}`, false);
    }
    for (const helper of LINUX_REQUIRED_RESOURCE_EXECUTABLES) {
      yield* checkFile(helper, true);
    }
    if (missingFiles.length > 0 || wrongArchitectureFiles.length > 0) {
      return yield* invalid({ missingFiles, wrongArchitectureFiles });
    }

    if (targetArch === "arm64" || targetArch === "x64") {
      yield* validateRustResources(resourcesDir, "linux", targetArch);
    }
  }
  yield* Effect.log(
    `[desktop-artifact] Validated Linux payload (${String(appDirs.length)} app bundle(s)).`,
  );
});

const desktopServer = Effect.fn("desktopArtifact.desktopServer")(function* (
  options: ResolvedBuildOptions,
  stage: string,
) {
  const root = yield* RepoRoot;
  const path = yield* Path.Path;
  const fs = yield* FileSystem.FileSystem;
  const host = yield* HostProcess.Architecture;
  const hostPlatform = yield* HostProcess.Platform;
  const native =
    (options.platform === "mac" ? "darwin" : options.platform === "win" ? "win32" : "linux") ===
    hostPlatform;
  const manifest = path.join(root, "cadre-server/Cargo.toml");
  const target = yield* Config.String("CARGO_TARGET_DIR").pipe(
    Config.withDefault(path.join(root, "cadre-server/target")),
  );
  const run = (command: string, args: string[]) =>
    runCommand(ChildProcess.make(command, args, { cwd: root, extendEnv: true }), {
      label: [command, ...args].join(" "),
      verbose: options.verbose,
    }).pipe(Effect.scoped);
  const architectures = options.arch === "universal" ? (["arm64", "x64"] as const) : [options.arch];
  let binary = yield* Config.String("CADRE_BUNDLED_RUST_SERVER").pipe(Config.withDefault(""));
  if (!binary) {
    const slices: string[] = [];
    for (const arch of architectures) {
      const triple =
        native && arch === host
          ? ""
          : resolveResourceMonitorRustTargets(options.platform, arch)[0]!;
      if (!options.skipBuild) {
        yield* run("cargo", [
          "build",
          "--release",
          "--locked",
          "--manifest-path",
          manifest,
          ...(triple ? ["--target", triple] : []),
        ]);
      }
      slices.push(path.resolve(root, target, triple, "release", rustServerName(options.platform)));
    }
    if (options.arch === "universal") {
      binary = path.join(stage, "cadre-server-universal");
      yield* run("lipo", ["-create", ...slices, "-output", binary]);
    } else {
      binary = slices[0]!;
    }
  }
  if (!path.isAbsolute(binary) || !(yield* fs.exists(binary))) {
    return yield* new InvalidRustServerError({ binary });
  }
  yield* validateServerBinary(binary, options.platform, options.arch);
  if (options.platform === "mac")
    yield* run("lipo", [
      binary,
      "-verify_arch",
      ...architectures.map((a) => (a === "x64" ? "x86_64" : a)),
    ]);
  return binary;
});

const buildDesktopArtifactUnlocked = Effect.fn("buildDesktopArtifactUnlocked")(function* (
  options: ResolvedBuildOptions,
) {
  const repoRoot = yield* RepoRoot;
  const path = yield* Path.Path;
  const fs = yield* FileSystem.FileSystem;
  const hostPlatform = yield* HostProcess.Platform;
  if (hostPlatform === "linux" && options.platform === "linux") {
    yield* preflightLinuxDesktopBuild(options.arch);
  }
  if (hostPlatform === "darwin" && options.platform === "mac") {
    yield* preflightMacDesktopBuild(options.arch);
  }
  if (hostPlatform === "win32" && options.platform === "win") {
    yield* preflightWindowsDesktopBuild({
      arch: options.arch,
      bundlesWslRuntime: bundlesWslRuntime({
        platform: options.platform,
        runtimeArchivePath: options.wslRuntime,
      }),
    });
  }
  const workspaceConfig = yield* readWorkspaceConfig();
  const workspaceCatalog = workspaceConfig.catalog ?? {};
  const workspaceOverrides = workspaceConfig.overrides ?? {};
  const workspacePatchedDependencies = workspaceConfig.patchedDependencies ?? {};
  const workspaceAllowBuilds = workspaceConfig.allowBuilds ?? {};

  const platformConfig = PLATFORM_CONFIG[options.platform];
  if (!platformConfig) {
    return yield* new UnsupportedDesktopBuildPlatformError({
      platform: options.platform,
    });
  }

  const electronVersion = desktopPackageJson.dependencies.electron;

  const resolvedOverrides = yield* Effect.try({
    try: () =>
      resolveCatalogDependencies(workspaceOverrides, workspaceCatalog, "cadre-desktop/electron"),
    catch: (cause) =>
      new DesktopBuildDependencyResolutionError({
        kind: "workspace-overrides",
        manifestPath: "pnpm-workspace.yaml",
        cause,
      }),
  });

  const resolvedDesktopRuntimeDependencies = yield* Effect.try({
    try: () => resolveDesktopRuntimeDependencies(desktopPackageJson.dependencies, workspaceCatalog),
    catch: (cause) =>
      new DesktopBuildDependencyResolutionError({
        kind: "desktop-runtime",
        manifestPath: "cadre-desktop/electron/package.json",
        cause,
      }),
  });

  const appVersion =
    options.version ?? resolveTaggedSourceVersion(repoRoot, serverPackageJson.version);
  const iconAssets = resolveDesktopBuildIconAssets(appVersion);
  const commitHash = yield* resolveGitCommitHash(repoRoot);
  const mkdir = options.keepStage ? fs.makeTempDirectory : fs.makeTempDirectoryScoped;
  const stageRoot = yield* mkdir({
    prefix: `t3code-desktop-${options.platform}-stage-`,
  });

  const rustServer = yield* desktopServer(options, stageRoot);
  const stageAppDir = path.join(stageRoot, "app");
  const stageResourcesDir = path.join(stageAppDir, "cadre-desktop/electron/resources");
  const distDirs = {
    desktopDist: path.join(repoRoot, "cadre-desktop/electron/dist-electron"),
    desktopResources: path.join(repoRoot, "cadre-desktop/electron/resources"),
    webDist: path.join(repoRoot, "cadre-desktop/web/dist"),
  };
  const bundledClientEntry = path.join(distDirs.webDist, "index.html");

  if (!options.skipBuild) {
    yield* Effect.log("[desktop-artifact] Building desktop/server/web artifacts...");
    yield* buildDesktopBundlesUnlocked(repoRoot, appVersion, options.verbose);
  }

  const requiredBuildInputs = [
    { artifact: "desktop-dist", artifactPath: distDirs.desktopDist },
    { artifact: "desktop-resources", artifactPath: distDirs.desktopResources },
    { artifact: "server-dist", artifactPath: distDirs.webDist },
  ] as const;
  for (const input of requiredBuildInputs) {
    if (!(yield* fs.exists(input.artifactPath))) {
      return yield* new MissingDesktopBuildInputError({
        ...input,
        buildCommand: "vp run build:desktop",
      });
    }
  }

  if (!(yield* fs.exists(bundledClientEntry))) {
    return yield* new MissingDesktopBuildInputError({
      artifact: "bundled-server-client",
      artifactPath: bundledClientEntry,
      buildCommand: "vp run build:desktop",
    });
  }

  const webAssetBrand = resolveDesktopWebAssetBrand(appVersion);
  yield* applyWebBrandAssets(webAssetBrand, "cadre-desktop/web/dist");
  yield* Effect.log(`[desktop-artifact] Applied ${webAssetBrand} web client branding.`);
  yield* validateBundledClientAssets(path.dirname(bundledClientEntry));

  yield* fs.makeDirectory(path.join(stageAppDir, "cadre-desktop/electron"), { recursive: true });
  yield* fs.makeDirectory(path.join(stageAppDir, "cadre-desktop/web"), { recursive: true });
  yield* fs.copyFile(path.join(repoRoot, "LICENSE"), path.join(stageAppDir, "LICENSE"));

  yield* Effect.log("[desktop-artifact] Staging release app...");
  yield* fs.copy(
    distDirs.desktopDist,
    path.join(stageAppDir, "cadre-desktop/electron/dist-electron"),
  );
  yield* fs.copy(distDirs.desktopResources, stageResourcesDir);
  const speechDir = path.join(stageResourcesDir, "speech-native");
  yield* fs.makeDirectory(speechDir, { recursive: true });
  const speechPlatform =
    options.platform === "mac" ? "darwin" : options.platform === "win" ? "win32" : "linux";
  const speechArches = options.arch === "universal" ? ["arm64", "x64"] : [options.arch];
  for (const arch of speechArches) {
    const backend =
      options.platform === "mac" ? (arch === "arm64" ? "metal" : "cpu") : "cpu-vulkan";
    const name = [speechPlatform, arch, backend].join("-");
    const source = path.join(repoRoot, "cadre-server/node_modules/@transcribe-cpp", name);
    if (yield* fs.exists(source)) {
      yield* fs.copy(yield* fs.realPath(source), path.join(speechDir, name));
    } else {
      yield* Effect.logWarning("No local dictation library installed for " + name);
    }
  }
  if (options.platform === "linux") {
    const extensionDir = path.join(stageAppDir, "cadre-desktop/electron/gnome-extension");
    yield* fs.makeDirectory(extensionDir, { recursive: true });
    for (const file of gnomeCaptureBundle.files) {
      yield* fs.copyFile(
        path.join(repoRoot, "cadre-desktop/electron/gnome-extension", file),
        path.join(extensionDir, file),
      );
    }
  }
  if (options.platform === "mac" && options.target === "dmg") {
    yield* stageDesktopDmgBackground(
      stageResourcesDir,
      resolveDesktopUpdateChannel(appVersion),
      options.verbose,
    );
  }
  yield* fs.copy(
    path.dirname(bundledClientEntry),
    path.join(stageAppDir, "cadre-desktop/web/dist"),
  );
  yield* stageResourceMonitor({
    repoRoot,
    stageResourcesDir,
    platform: options.platform,
    arch: options.arch,
    verbose: options.verbose,
  });
  if (options.platform === "linux") {
    for (const backend of ["kde", "hyprland"] as const)
      yield* stageLinuxCaptureHelper({
        backend,
        repoRoot,
        stageResourcesDir,
        arch: options.arch,
        verbose: options.verbose,
      });
  }
  yield* stageBrowserSecret({
    repoRoot,
    stageResourcesDir,
    platform: options.platform,
    arch: options.arch,
    verbose: options.verbose,
  });
  yield* stageAppleSpeech({
    repoRoot,
    stageResourcesDir,
    platform: options.platform,
    arch: options.arch,
    verbose: options.verbose,
  });

  yield* assertPlatformBuildResources(
    options.platform,
    stageResourcesDir,
    {
      macIconPng: path.join(repoRoot, iconAssets.macIconPng),
      linuxIconPng: path.join(repoRoot, iconAssets.linuxIconPng),
      windowsIconIco: path.join(repoRoot, iconAssets.windowsIconIco),
    },
    options.verbose,
  );

  // electron-builder is filtering out stageResourcesDir directory in the AppImage for production
  const stageProdResourcesDir = path.join(stageAppDir, "cadre-desktop/electron/prod-resources");
  yield* fs.copy(stageResourcesDir, stageProdResourcesDir);

  const configuredMacPasskeySigning =
    options.platform === "mac" && options.signed
      ? yield* Effect.try({
          try: () => resolveMacPasskeySigningConfiguration(loadRepoEnv({ repoRoot })),
          catch: MacPasskeySigningConfigurationResolutionError.fromCause,
        })
      : undefined;
  const macPasskeySigning = configuredMacPasskeySigning
    ? {
        ...configuredMacPasskeySigning,
        provisioningProfilePath: path.resolve(
          repoRoot,
          configuredMacPasskeySigning.provisioningProfilePath,
        ),
      }
    : undefined;
  const macEntitlementsPath = macPasskeySigning
    ? path.join(stageAppDir, "entitlements.mac.plist")
    : undefined;
  let macWebAuthn: MacWebAuthnEntitlements | undefined;
  if (macPasskeySigning && macEntitlementsPath) {
    if (!(yield* fs.exists(macPasskeySigning.provisioningProfilePath))) {
      return yield* new MacProvisioningProfileNotFoundError({
        provisioningProfilePath: macPasskeySigning.provisioningProfilePath,
      });
    }
    macWebAuthn = resolveMacWebAuthnEntitlements(
      yield* fs.readFileString(macPasskeySigning.provisioningProfilePath),
      macPasskeySigning,
    );
    yield* Effect.log(
      `[desktop-artifact] In-app browser passkeys: Touch ID ${macWebAuthn.touchIdKeychainAccessGroup ? "enabled" : "disabled"}, browser passkeys ${macWebAuthn.browserPasskeys ? "enabled" : "disabled"}.`,
    );
    yield* fs.writeFileString(
      macEntitlementsPath,
      renderMacPasskeyEntitlements(macPasskeySigning, macWebAuthn),
    );
  }

  const stageDependencies = { ...resolvedDesktopRuntimeDependencies };
  const stagePatchedDependencies = createStagePatchedDependencies(
    workspacePatchedDependencies,
    stageDependencies,
  );
  const stagePackageJson: StagePackageJson = {
    name: "cadre",
    version: appVersion,
    buildVersion: appVersion,
    t3codeCommitHash: commitHash,
    // Read by cadre-desktop/electron/src/preview/Passkeys.ts; must match the signed entitlements.
    ...(macWebAuthn ? { t3codeWebAuthn: macWebAuthn } : {}),
    private: true,
    packageManager: rootPackageJson.packageManager,
    description:
      "Cadre is an open-source desktop app for coding agents. Work with your existing agent subscriptions, review code changes, and run commands in your projects. Connect from desktop, web, or mobile to continue working remotely.",
    license: "MIT",
    homepage: "https://github.com/oxxultus/ox-cadre",
    author: "oxxultus",
    main: "cadre-desktop/electron/dist-electron/boot.cjs",
    build: yield* createBuildConfig(
      options.platform,
      options.target,
      appVersion,
      options.signed,
      options.mockUpdates,
      options.mockUpdateServerPort,
      macPasskeySigning && macEntitlementsPath
        ? {
            entitlementsPath: macEntitlementsPath,
            provisioningProfilePath: macPasskeySigning.provisioningProfilePath,
          }
        : undefined,
      bundlesWslRuntime({ platform: options.platform, runtimeArchivePath: options.wslRuntime }),
      options.arch,
      options.platform === "mac" ? yield* macOfficeUnpackPatterns(repoRoot, stageAppDir) : [],
      rustServer,
    ),
    dependencies: stageDependencies,
    devDependencies: {
      electron: electronVersion,
    },
  };

  const stagePackageJsonString = yield* encodeJsonString(stagePackageJson);
  yield* fs.writeFileString(path.join(stageAppDir, "package.json"), `${stagePackageJsonString}\n`);
  const stageWorkspaceConfig = createStageWorkspaceConfig({
    platform: options.platform,
    arch: options.arch,
    allowBuilds: workspaceAllowBuilds,
    patchedDependencies: stagePatchedDependencies,
    overrides: resolvedOverrides,
  });
  const stageWorkspaceConfigString = yield* encodeStageWorkspaceConfig(stageWorkspaceConfig);
  yield* fs.writeFileString(
    path.join(stageAppDir, "pnpm-workspace.yaml"),
    stageWorkspaceConfigString,
  );

  if (Object.keys(stagePatchedDependencies).length > 0) {
    yield* fs.copy(path.join(repoRoot, "patches"), path.join(stageAppDir, "patches"));
  }

  yield* Effect.log("[desktop-artifact] Installing staged production dependencies...");
  const installCommand = yield* resolveSpawnCommand("vp", [...STAGE_INSTALL_ARGS]);
  yield* runCommand(
    ChildProcess.make(installCommand.command, installCommand.args, {
      cwd: stageAppDir,
      shell: installCommand.shell,
    }),
    { label: "vp install --prod", verbose: options.verbose },
  );
  yield* stageClerkPasskeyNativeBinaries(stageAppDir, options.platform, options.arch);
  yield* stageKeyringNativeBinaries(stageAppDir, options.platform, options.arch);
  if (
    options.wslRuntime !== undefined &&
    bundlesWslRuntime({ platform: options.platform, runtimeArchivePath: options.wslRuntime })
  ) {
    yield* stageWslRuntimeArchive({
      sourceArchivePath: options.wslRuntime,
      archivePath: path.join(stageAppDir, WSL_RUNTIME_ARCHIVE_EXTRA_RESOURCE.from),
      hashPath: path.join(stageAppDir, WSL_RUNTIME_ARCHIVE_HASH_EXTRA_RESOURCE.from),
    });
  }

  // electron-builder treats empty signing variables as enabled; scrub them before spawning.
  const buildEnv: NodeJS.ProcessEnv = {
    ...process.env,
  };
  // 7-Zip encodes DOS timestamps in local time, including for assets with a fixed mtime.
  if (options.platform === "mac") buildEnv.TZ = "UTC";
  buildEnv.npm_config_user_agent = resolvePackageManagerUserAgent(rootPackageJson.packageManager);
  for (const [key, value] of Object.entries(buildEnv)) {
    if (value === "") {
      delete buildEnv[key];
    }
  }
  if (options.platform === "linux") {
    // fpm uses system xz through tar; threading cuts compression time on many-core runners.
    buildEnv.XZ_DEFAULTS = "-T0";
  }
  if (options.platform === "win") {
    // Windows signs only through Azure Trusted Signing. Off Windows,
    // electron-builder's signtool manager would read CSC_LINK (the macOS
    // certificate) as a Windows certificate.
    delete buildEnv.CSC_LINK;
    delete buildEnv.CSC_KEY_PASSWORD;
  }
  if (!options.signed) {
    buildEnv.CSC_IDENTITY_AUTO_DISCOVERY = "false";
    delete buildEnv.CSC_LINK;
    delete buildEnv.CSC_KEY_PASSWORD;
    delete buildEnv.APPLE_API_KEY;
    delete buildEnv.APPLE_API_KEY_ID;
    delete buildEnv.APPLE_API_ISSUER;
  }

  if (hostPlatform === "win32") {
    const python = yield* resolvePythonForNodeGyp();
    if (python) {
      buildEnv.PYTHON = python;
      buildEnv.npm_config_python = python;
    }
    buildEnv.npm_config_msvs_version = buildEnv.npm_config_msvs_version ?? "2022";
    buildEnv.GYP_MSVS_VERSION = buildEnv.GYP_MSVS_VERSION ?? "2022";
  }
  if (options.verbose) {
    const debugNamespaces = [
      "electron-builder",
      "electron-builder:*",
      ...(options.platform === "mac" ? ["electron-osx-sign*", "electron-notarize*"] : []),
    ];
    buildEnv.DEBUG = [buildEnv.DEBUG, ...debugNamespaces].filter(Boolean).join(",");
  }

  yield* Effect.log(
    `[desktop-artifact] Building ${options.platform}/${options.target} (arch=${options.arch}, version=${appVersion})...`,
  );
  const builderArgs = [
    "exec",
    "--filter",
    "@t3tools/desktop",
    "--",
    "electron-builder",
    "--projectDir",
    stageAppDir,
    platformConfig.cliFlag,
    `--${options.arch}`,
    "--publish",
    "never",
  ];
  const builderCommand = yield* resolveSpawnCommand("vp", builderArgs, { env: buildEnv });
  yield* runCommand(
    ChildProcess.make(builderCommand.command, builderCommand.args, {
      cwd: repoRoot,
      env: buildEnv,
      shell: builderCommand.shell,
    }),
    {
      label: `vp exec --filter @t3tools/desktop -- electron-builder --projectDir ${stageAppDir} ${platformConfig.cliFlag} --${options.arch} --publish never`,
      verbose: options.verbose,
    },
  );

  const stageDistDir = path.join(stageAppDir, "dist");
  if (!(yield* fs.exists(stageDistDir))) {
    return yield* new DesktopBuildDistDirectoryMissingError({
      distPath: stageDistDir,
      platform: options.platform,
      arch: options.arch,
    });
  }

  if (options.platform === "win") {
    yield* validateWindowsPackagedPayload({
      stageDistDir,
      appExecutableName: `${resolveDesktopProductName(appVersion)}.exe`,
      targetArch: options.arch,
      appVersion,
      expectWslRuntime: bundlesWslRuntime({
        platform: options.platform,
        runtimeArchivePath: options.wslRuntime,
      }),
      verbose: options.verbose,
    });
  }
  if (options.platform === "linux") {
    yield* validateLinuxPackagedPayload({
      stageDistDir,
      verbose: options.verbose,
    });
  }
  // x64 builds on arm64 runners; the arm64 check covers the shared JS bundle.
  if (options.platform === "mac" && (options.arch === "arm64" || options.arch === "x64")) {
    yield* validateMacPackagedPayload({
      stageDistDir,
      verbose: options.verbose,
    });
  }

  const copiedArtifacts = yield* copyDesktopBuildArtifacts(
    stageDistDir,
    options.outputDir,
    options.target === "dir",
  );

  if (copiedArtifacts.length === 0) {
    return yield* new DesktopBuildNoArtifactsProducedError({
      distPath: stageDistDir,
      platform: options.platform,
      arch: options.arch,
    });
  }

  yield* Effect.log("[desktop-artifact] Done. Artifacts:").pipe(
    Effect.annotateLogs({ artifacts: copiedArtifacts }),
  );
});

const buildDesktopArtifact = Effect.fn("buildDesktopArtifact")(function* (
  options: ResolvedBuildOptions,
) {
  const repoRoot = yield* RepoRoot;
  return yield* withDesktopBuildLock(repoRoot, buildDesktopArtifactUnlocked(options));
});

export const copyDesktopBuildArtifacts = Effect.fn("copyDesktopBuildArtifacts")(function* (
  stageDistDir: string,
  outputDir: string,
  includeDirectories = false,
) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const stageEntries = yield* fs.readDirectoryEntries(stageDistDir);
  yield* fs.makeDirectory(outputDir, { recursive: true });

  const copiedArtifacts: string[] = [];
  for (const { name: entry, type } of stageEntries) {
    const from = path.join(stageDistDir, entry);
    const kind = yield* resolveEntryType(fs, from, type).pipe(Effect.orElseSucceed(() => null));
    if (kind !== "File" && !(includeDirectories && kind === "Directory")) continue;

    const to = path.join(outputDir, entry);
    // Replace whatever a reused output dir already holds at this path. fs.cp refuses to
    // overwrite a directory with a file or a file with a directory, and only merges into
    // an existing directory, so a stale entry of either type must go first.
    yield* fs.remove(to, { recursive: true, force: true });
    yield* Effect.tryPromise({
      try: () =>
        NodeFSP.cp(from, to, {
          recursive: true,
          force: true,
          verbatimSymlinks: true,
        }),
      catch: (cause) => new DesktopBuildArtifactCopyError({ from, to, cause }),
    });
    copiedArtifacts.push(to);
  }

  return copiedArtifacts;
});

const buildDesktopArtifactCli = Command.make("build-desktop-artifact", {
  platform: Flag.Literals("platform", BuildPlatform.literals).pipe(
    Flag.withDescription("Build platform (env: T3CODE_DESKTOP_PLATFORM)."),
    Flag.optional,
  ),
  target: Flag.String("target").pipe(
    Flag.withDescription(
      "Artifact target, for example dmg/AppImage/nsis (env: T3CODE_DESKTOP_TARGET).",
    ),
    Flag.optional,
  ),
  arch: Flag.Literals("arch", BuildArch.literals).pipe(
    Flag.withDescription("Build arch, for example arm64/x64/universal (env: T3CODE_DESKTOP_ARCH)."),
    Flag.optional,
  ),
  buildVersion: Flag.String("build-version").pipe(
    Flag.withDescription(
      "Compiled bundle and desktop package version (env: T3CODE_DESKTOP_VERSION).",
    ),
    Flag.optional,
  ),
  outputDir: Flag.String("output-dir").pipe(
    Flag.withDescription("Output directory for artifacts (env: T3CODE_DESKTOP_OUTPUT_DIR)."),
    Flag.optional,
  ),
  skipBuild: Flag.Boolean("skip-build").pipe(
    Flag.withDescription(
      "Skip `vp run build:desktop` and use existing dist artifacts (env: T3CODE_DESKTOP_SKIP_BUILD).",
    ),
    Flag.optional,
  ),
  keepStage: Flag.Boolean("keep-stage").pipe(
    Flag.withDescription("Keep temporary staging files (env: T3CODE_DESKTOP_KEEP_STAGE)."),
    Flag.optional,
  ),
  signed: Flag.Boolean("signed").pipe(
    Flag.withDescription(
      "Enable signing/notarization discovery; Windows uses Azure Trusted Signing (env: T3CODE_DESKTOP_SIGNED).",
    ),
    Flag.optional,
  ),
  verbose: Flag.Boolean("verbose").pipe(
    Flag.withDescription("Stream subprocess stdout (env: T3CODE_DESKTOP_VERBOSE)."),
    Flag.optional,
  ),
  mockUpdates: Flag.Boolean("mock-updates").pipe(
    Flag.withDescription("Enable mock updates (env: T3CODE_DESKTOP_MOCK_UPDATES)."),
    Flag.optional,
  ),
  mockUpdateServerPort: Flag.Int("mock-update-server-port").pipe(
    Flag.withSchema(Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 65535 }))),
    Flag.withDescription("Mock update server port (env: T3CODE_DESKTOP_MOCK_UPDATE_SERVER_PORT)."),
    Flag.optional,
  ),
  wslRuntime: Flag.String("wsl-runtime").pipe(
    Flag.withDescription(
      "Path to the Linux CLI release archive (cadre-<version>-linux-x64.tar.gz) to embed as the WSL runtime of a Windows build (env: T3CODE_DESKTOP_WSL_RUNTIME).",
    ),
    Flag.optional,
  ),
}).pipe(
  Command.withDescription("Build a desktop artifact for Cadre."),
  Command.withHandler((input) => Effect.flatMap(resolveBuildOptions(input), buildDesktopArtifact)),
);

const cliRuntimeLayer = Layer.mergeAll(Logger.layer([Logger.consolePretty()]), NodeServices.layer);

if (import.meta.main) {
  Command.run(buildDesktopArtifactCli, { version: "0.0.0" }).pipe(
    Effect.scoped,
    Effect.provide(cliRuntimeLayer),
    NodeRuntime.runMain,
  );
}
