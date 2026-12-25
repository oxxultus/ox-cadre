// oxlint-disable effecttsgo/node-builtin-import -- Tests exercise root env file precedence directly.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import { afterEach, describe, expect, it } from "vite-plus/test";

import { loadRepoEnv } from "./public-config.ts";

const temporaryDirectories: string[] = [];

afterEach(() => {
  for (const directory of temporaryDirectories.splice(0)) {
    NodeFS.rmSync(directory, { recursive: true, force: true });
  }
});

describe("loadRepoEnv", () => {
  it("accepts only explicit HTTPS origins for relay credentials and hosted pairing", () => {
    const repoRoot = "/nonexistent-cadre-test";
    const config = loadRepoEnv({
      repoRoot,
      baseEnv: { CADRE_HOSTED_APP_URL: "https://app.cadre.test/" },
    });
    expect(config.VITE_HOSTED_APP_URL).toBe("https://app.cadre.test");
    for (const url of [
      "http://relay.example",
      "https://host@relay.example",
      "https://relay.example/path",
      "https://relay.example/?host=example.org",
    ]) {
      expect(() => loadRepoEnv({ repoRoot, baseEnv: { CADRE_RELAY_URL: url } })).toThrow(
        "CADRE_RELAY_URL",
      );
    }
  });

  it("ignores the original deployment when building direct-only Cadre", () => {
    const env = loadRepoEnv({
      baseEnv: {
        T3CODE_RELAY_URL: "https://relay.t3.codes",
        T3CODE_CLERK_PUBLISHABLE_KEY: "pk_old",
      },
      repoRoot: "/nonexistent-cadre-test",
    });
    expect(env.CADRE_RELAY_URL).toBeUndefined();
    expect(env.EXPO_PUBLIC_CLERK_PUBLISHABLE_KEY).toBeUndefined();
    expect(env.VITE_CADRE_RELAY_URL).toBeUndefined();
  });

  it("applies process, root local, and root precedence in that order", () => {
    const repoRoot = makeTemporaryDirectory();
    NodeFS.writeFileSync(
      NodePath.join(repoRoot, ".env"),
      "CADRE_CLERK_PUBLISHABLE_KEY=pk_root\nCADRE_CLERK_JWT_TEMPLATE=template_root\nCADRE_CLERK_CLI_OAUTH_CLIENT_ID=oauth_root\nCADRE_RELAY_URL=https://root.example.test\n",
    );
    NodeFS.writeFileSync(
      NodePath.join(repoRoot, ".env.local"),
      "CADRE_CLERK_PUBLISHABLE_KEY=pk_local\nCADRE_CLERK_JWT_TEMPLATE=template_local\nCADRE_CLERK_CLI_OAUTH_CLIENT_ID=oauth_local\nCADRE_RELAY_URL=https://local.example.test\n",
    );

    expect(loadRepoEnv({ baseEnv: {}, repoRoot }).CADRE_RELAY_URL).toBe(
      "https://local.example.test",
    );
    expect(
      loadRepoEnv({
        baseEnv: {
          CADRE_CLERK_PUBLISHABLE_KEY: "pk_ci",
          CADRE_CLERK_JWT_TEMPLATE: "template_ci",
          CADRE_CLERK_CLI_OAUTH_CLIENT_ID: "oauth_ci",
          CADRE_RELAY_URL: "https://ci.example.test",
        },
        repoRoot,
      }),
    ).toMatchObject({
      CADRE_CLERK_PUBLISHABLE_KEY: "pk_ci",
      CADRE_CLERK_CLI_OAUTH_CLIENT_ID: "oauth_ci",
      VITE_CLERK_PUBLISHABLE_KEY: "pk_ci",
      EXPO_PUBLIC_CLERK_PUBLISHABLE_KEY: "pk_ci",
      CADRE_CLERK_JWT_TEMPLATE: "template_ci",
      VITE_CLERK_JWT_TEMPLATE: "template_ci",
      EXPO_PUBLIC_CLERK_JWT_TEMPLATE: "template_ci",
      CADRE_RELAY_URL: "https://ci.example.test",
      VITE_CADRE_RELAY_URL: "https://ci.example.test",
    });
  });
});

function makeTemporaryDirectory() {
  const directory = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "t3code-public-config-"));
  temporaryDirectories.push(directory);
  return directory;
}
