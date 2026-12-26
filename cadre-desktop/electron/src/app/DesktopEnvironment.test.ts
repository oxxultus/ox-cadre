import * as Option from "effect/Option";
import * as NodePath from "@effect/platform-node/NodePath";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as DesktopEnvironment from "./DesktopEnvironment.ts";
import * as DesktopConfig from "./DesktopConfig.ts";

const defaultInput = {
  dirname: "/repo/cadre-desktop/electron/dist-electron",
  homeDirectory: "/Users/alice",
  platform: "darwin",
  processArch: "arm64",
  appVersion: "0.0.22",
  appPath: "/Applications/Cadre.app/Contents/Resources/app.asar",
  isPackaged: false,
  resourcesPath: "/Applications/Cadre.app/Contents/Resources",
  runningUnderArm64Translation: false,
} satisfies DesktopEnvironment.MakeDesktopEnvironmentInput;

const layerEnvironment = (
  overrides: Partial<DesktopEnvironment.MakeDesktopEnvironmentInput> = {},
  env: Record<string, string | undefined> = {},
) =>
  DesktopEnvironment.layer({
    ...defaultInput,
    ...overrides,
  }).pipe(
    Layer.provide(
      Layer.mergeAll(NodeServices.layer, NodePath.layerPosix, DesktopConfig.layerTest(env)),
    ),
  );

const makeEnvironment = (
  overrides: Partial<DesktopEnvironment.MakeDesktopEnvironmentInput> = {},
  env: Record<string, string | undefined> = {},
) => DesktopEnvironment.DesktopEnvironment.pipe(Effect.provide(layerEnvironment(overrides, env)));

describe("DesktopEnvironment", () => {
  it.effect("uses the packaged Rust executable alongside the Windows app archive", () =>
    Effect.gen(function* () {
      const environment = yield* makeEnvironment({
        platform: "win32",
        bundledRustServer: "/install/resources/cadre-server.exe",
        isPackaged: true,
        appPath: "/install/resources/app.asar",
        resourcesPath: "/install/resources",
      });

      assert.equal(environment.appRoot, "/install/resources/app.asar");
      assert.equal(environment.serverRoot, "/install/resources/app.asar");
      assert.equal(environment.backendEntryPath, "/install/resources/cadre-server.exe");
      assert.equal(
        environment.clientAssetsDir,
        "/install/resources/app.asar/cadre-desktop/web/dist",
      );
    }),
  );

  it.effect("keeps implicit development state separate from production state", () =>
    Effect.gen(function* () {
      const development = yield* makeEnvironment(
        {},
        { VITE_DEV_SERVER_URL: "http://localhost:5173" },
      );
      const production = yield* makeEnvironment();
      const preview = yield* makeEnvironment(
        {},
        {
          CADRE_DESKTOP_RUST_SERVER: "/bin/cadre-server",
          CADRE_HOME: "/tmp/isolated",
        },
      );
      assert.equal(preview.appDataDirectory, "/tmp/isolated/data/desktop");
      assert.notEqual(preview.appDataDirectory, production.appDataDirectory);
      const bundle = yield* makeEnvironment(
        { isPackaged: true, bundledRustServer: "/install/resources/cadre-server" },
        { CADRE_PORT: "3000" },
      );
      assert.equal(bundle.baseDir, "/Users/alice/.cadre");
      assert.equal(bundle.appDataDirectory, "/Users/alice/.cadre/data/desktop");
      assert.equal(bundle.stateDir, "/Users/alice/.cadre/config");
      assert.equal(bundle.logDir, "/Users/alice/.cadre/logs");
      assert.deepEqual(bundle.configuredBackendPort, Option.some(4775));

      assert.equal(development.stateDir, "/Users/alice/.cadre/dev");
      assert.equal(production.stateDir, "/Users/alice/.cadre/userdata");
    }),
  );
});
