import { AuthProvidersManageScope, EnvironmentId } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  buildProviderEnvironmentOptions,
  resolveRemoteOperateAccess,
  resolveSelectedProviderEnvironmentId,
} from "./ProviderSettingsPanel.logic";

describe("remote operate access", () => {
  it("does not treat the old orchestration grant as provider management", () => {
    expect(
      resolveRemoteOperateAccess({
        session: {
          authenticated: true,
          scopes: ["orchestration:operate"],
          auth: { serverUpdateScope: "environment:maintain" },
        },
        isPending: false,
        hasError: false,
      }),
    ).toBe("denied");
  });

  it("accepts the orchestration grant from a server that predates providers:manage", () => {
    expect(
      resolveRemoteOperateAccess({
        session: { authenticated: true, scopes: ["orchestration:operate"], auth: {} },
        isPending: false,
        hasError: false,
      }),
    ).toBe("granted");
  });
  it("derives access from the environment session's granted scopes", () => {
    expect(
      resolveRemoteOperateAccess({
        session: { authenticated: true, scopes: [AuthProvidersManageScope] },
        isPending: false,
        hasError: false,
      }),
    ).toBe("granted");
    expect(
      resolveRemoteOperateAccess({
        session: { authenticated: true, scopes: ["orchestration:read"] },
        isPending: false,
        hasError: false,
      }),
    ).toBe("denied");
    expect(
      resolveRemoteOperateAccess({
        session: { authenticated: false },
        isPending: false,
        hasError: false,
      }),
    ).toBe("denied");
  });
});

describe("buildProviderEnvironmentOptions", () => {
  it("orders pinned environments ahead of the primary and unpinned environments", () => {
    const primary = EnvironmentId.make("env-primary");
    const alpha = EnvironmentId.make("env-alpha");
    const zeta = EnvironmentId.make("env-zeta");
    const beta = EnvironmentId.make("env-beta");

    const ordered = buildProviderEnvironmentOptions(
      [
        { environmentId: alpha, label: "Alpha" },
        { environmentId: primary, label: "Primary" },
        { environmentId: zeta, label: "Zeta", pinned: true },
        { environmentId: beta, label: "Beta", pinned: true },
      ],
      primary,
    );

    expect(ordered.map((env) => env.environmentId)).toEqual([beta, zeta, primary, alpha]);
    // Implicit selection ignores pin order so pinning does not silently switch the active server.
    expect(resolveSelectedProviderEnvironmentId(ordered, null, null)).toBe(alpha);
  });
});
