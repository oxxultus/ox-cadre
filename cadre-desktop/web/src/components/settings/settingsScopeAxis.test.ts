import { describe, expect, it } from "vite-plus/test";
import { EnvironmentId } from "@t3tools/contracts";
import {
  selectEnvironmentAxis,
  selectProjectAxis,
  settingsScopeForPage,
  settingsScopeEnvironmentLabels,
} from "./settingsScopeAxis";

describe("settings scope axes", () => {
  it("isolates global settings from retained project and checkout links", () => {
    const link = { project: "app", checkout: "app@first", machine: "first" };
    for (const page of [
      "providers",
      "secrets",
      "keybindings",
      "labs",
      "maintenance",
      "threads",
      "worktrees",
      "tools",
      "source-control",
      "voice",
      "devices",
      "browser",
    ]) {
      expect(settingsScopeForPage("/settings/" + page, link)).toEqual({ machine: "first" });
    }
    expect(settingsScopeForPage("/settings/providers", { project: "app" })).toEqual({});
    expect(settingsScopeForPage("/settings/projects", link)).toEqual(link);
  });

  it("drops a checkout narrowing from older links when either axis changes", () => {
    const checkout = { project: "app", checkout: "app@first", machine: "first" };
    expect(selectEnvironmentAxis(checkout, "second")).toEqual({
      project: "app",
      machine: "second",
    });
    expect(selectProjectAxis(checkout, "app")).toEqual({ project: "app", machine: "first" });
  });

  it("tells apart environments that share both a name and an address", () => {
    const devbox = (environmentId: string) => ({
      environmentId: EnvironmentId.make(environmentId),
      label: "devbox",
      displayUrl: "http://devbox:3773",
    });
    const environments = [devbox("old"), devbox("new")];
    expect(environments.map((env) => settingsScopeEnvironmentLabels(env, environments))).toEqual([
      { primary: "devbox", secondary: "old" },
      { primary: "devbox", secondary: "new" },
    ]);
  });
});
