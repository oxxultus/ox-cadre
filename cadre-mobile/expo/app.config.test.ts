import { afterEach, expect, it, vi } from "vite-plus/test";

import { mobileLinkAssociations } from "../../scripts/lib/mobile-links.ts";

const links = {
  CADRE_HOSTED_APP_URL: "https://cadre.example",
  CADRE_APPLE_TEAM_ID: "A123456789",
  CADRE_ANDROID_SHA256: Array(32).fill("AB").join(":"),
};

vi.mock("../../scripts/lib/public-config.ts", () => ({
  loadRepoEnv: () => ({
    APP_VARIANT: process.env.APP_VARIANT,
    CADRE_HOSTED_APP_URL: process.env.CADRE_HOSTED_APP_URL,
    CADRE_APPLE_TEAM_ID: process.env.CADRE_APPLE_TEAM_ID,
  }),
}));

afterEach(() => {
  vi.unstubAllEnvs();
});

async function loadConfig(variant: string | undefined) {
  vi.resetModules();
  vi.stubEnv("APP_VARIANT", variant);
  const hosted = variant === "production";
  vi.stubEnv("CADRE_HOSTED_APP_URL", hosted ? links.CADRE_HOSTED_APP_URL : undefined);
  vi.stubEnv("CADRE_APPLE_TEAM_ID", hosted ? links.CADRE_APPLE_TEAM_ID : undefined);
  return (await import("./app.config.ts")).default;
}

it.each(["prod"])("rejects APP_VARIANT=%j before selecting production IDs", async (value) => {
  await expect(loadConfig(value)).rejects.toThrow(
    "APP_VARIANT must be development, preview, or production.",
  );
});

it.each([undefined, "production"])(
  "keeps app and web link identifiers aligned for APP_VARIANT=%j",
  async (value) => {
    const config = await loadConfig(value);
    const identifier = "com.oxxultus.cadre.mobile";
    expect(config.ios?.bundleIdentifier).toBe(identifier);
    expect(config.android?.package).toBe(identifier);
    if (!value) {
      expect(config.ios?.associatedDomains).toEqual([]);
      expect(config.android?.intentFilters).toEqual([]);
      return;
    }
    const { apple, android } = mobileLinkAssociations(links);
    const host = new URL(links.CADRE_HOSTED_APP_URL).hostname;
    expect(config.ios?.associatedDomains).toContain(`applinks:${host}`);
    expect(apple?.applinks.details).toEqual([
      { appID: `${config.ios?.appleTeamId}.${identifier}`, paths: ["/threads/*"] },
    ]);
    expect(config.android?.intentFilters?.[0]?.data).toEqual([
      { scheme: "https", host, pathPrefix: "/threads/" },
    ]);
    expect(android?.[0]?.target.package_name).toBe(identifier);
  },
);
