import { describe, expect, it } from "@effect/vitest";

import { parseAppLink as parseLink } from "./appLinks.ts";
import { notificationLinkFromBody } from "./notificationLinks.ts";

const parseAppLink = (href: string) => parseLink(href, "https://app.cadre.test");

describe("parseAppLink", () => {
  it("maps cadre-mobile/expo paths across cadre-nitro, cadre, and https://app.cadre.test", () => {
    expect(parseAppLink("cadre-nitro://threads/env%201/thread-1")).toEqual({
      kind: "thread",
      environmentId: "env 1",
      threadId: "thread-1",
    });
    expect(parseAppLink("cadre://threads/env-1/thread-2")).toEqual({
      kind: "thread",
      environmentId: "env-1",
      threadId: "thread-2",
    });
    expect(parseAppLink("cadre-dev://threads/env-1/thread-2")).toEqual({
      kind: "thread",
      environmentId: "env-1",
      threadId: "thread-2",
    });
    expect(parseAppLink("cadre-preview://threads/env-1/thread-2")).toEqual({
      kind: "thread",
      environmentId: "env-1",
      threadId: "thread-2",
    });
    expect(parseAppLink("https://app.cadre.test/threads/env-1/thread-2")).toEqual({
      kind: "thread",
      environmentId: "env-1",
      threadId: "thread-2",
    });
    expect(
      parseAppLink("cadre-nitro-dev://pull-requests/env/proj/acme%2Fapp/42?host=github.com"),
    ).toEqual({
      kind: "pull-request",
      environmentId: "env",
      projectId: "proj",
      repository: "acme/app",
      number: 42,
      host: "github.com",
    });
    expect(parseAppLink("cadre-nitro://settings/environments/env")).toEqual({
      kind: "settings",
      screen: { name: "Environment", environmentId: "env" },
    });
    expect(parseAppLink("cadre-nitro://threads/env/thread/device")).toEqual({
      kind: "thread-device",
      environmentId: "env",
      threadId: "thread",
    });
    expect(parseAppLink("cadre-nitro://settings/thread-rows")).toEqual({
      kind: "settings",
      screen: { name: "ThreadRows" },
    });
    expect(parseAppLink("cadre-nitro://settings/navigation")).toEqual({
      kind: "settings",
      screen: { name: "NavigationTabs" },
    });
    expect(parseAppLink("cadre://settings/navigation-tabs")).toEqual({
      kind: "settings",
      screen: { name: "NavigationTabs" },
    });
    expect(parseAppLink("cadre://settings/organization")).toEqual({
      kind: "settings",
      screen: { name: "General" },
    });
    expect(parseAppLink("cadre-nitro://settings/diagnostics")).toEqual({
      kind: "settings",
      screen: { name: "Diagnostics" },
    });
  });

  it("parses thread sub-routes", () => {
    expect(parseAppLink("cadre-nitro://threads/env-1/thread-1/files")).toEqual({
      kind: "thread-files",
      environmentId: "env-1",
      threadId: "thread-1",
    });
    expect(parseAppLink("cadre://threads/env-1/thread-1/files/src/app%20main.ts")).toEqual({
      kind: "thread-file",
      environmentId: "env-1",
      threadId: "thread-1",
      path: "src/app main.ts",
    });
    expect(
      parseAppLink("https://app.cadre.test/threads/env-1/thread-1/browser?tabId=tab-2"),
    ).toEqual({
      kind: "thread-browser",
      environmentId: "env-1",
      threadId: "thread-1",
      tabId: "tab-2",
    });
    expect(parseAppLink("cadre-nitro://threads/env-1/thread-1/git")).toEqual({
      kind: "thread-git",
      environmentId: "env-1",
      threadId: "thread-1",
    });
    expect(parseAppLink("cadre-nitro://threads/env-1/thread-1/git/commit")).toEqual({
      kind: "thread-git-commit",
      environmentId: "env-1",
      threadId: "thread-1",
    });
    expect(parseAppLink("cadre-nitro://threads/env-1/thread-1/git/branches")).toEqual({
      kind: "thread-git-branches",
      environmentId: "env-1",
      threadId: "thread-1",
    });
    expect(
      parseAppLink(
        "cadre://threads/env-1/thread-1/apps/item-7?conversationThreadId=child-1&revision=r2&title=Linear",
      ),
    ).toEqual({
      kind: "thread-mcp-app",
      environmentId: "env-1",
      threadId: "thread-1",
      itemId: "item-7",
      conversationThreadId: "child-1",
      revision: "r2",
      title: "Linear",
    });
    expect(parseAppLink("cadre://threads/env-1/thread-1/devices")).toEqual({
      kind: "thread-device",
      environmentId: "env-1",
      threadId: "thread-1",
    });
  });

  it("parses settings routes including diagnostics, scheduled-tasks/new, and direct language", () => {
    expect(parseAppLink("cadre-nitro://settings/language")).toEqual({
      kind: "settings",
      screen: { name: "Language" },
    });
    expect(parseAppLink("https://app.cadre.test/settings/diagnostics")).toEqual({
      kind: "settings",
      screen: { name: "Diagnostics" },
    });
    expect(parseAppLink("cadre://settings/scheduled-tasks/new")).toEqual({
      kind: "settings",
      screen: { name: "ScheduledTaskNew" },
    });
    expect(parseAppLink("cadre://settings/scheduled-tasks/new?environmentId=env-2")).toEqual({
      kind: "settings",
      screen: { name: "ScheduledTaskNew", environmentId: "env-2" },
    });
  });

  it("extracts prompt-prefill query params for /new and /threads/:env/:id", () => {
    expect(
      parseAppLink(
        "https://app.cadre.test/new?prompt=Fix+the+bug&repo=pingdotgg/t3code&provider=codex&model=gpt-5",
      ),
    ).toEqual({
      kind: "new-chat",
      promptSearch: "prompt=Fix+the+bug&repo=pingdotgg%2Ft3code&provider=codex&model=gpt-5",
    });
    expect(parseAppLink("cadre://threads/env-1/thread-1?prompt=Follow+up")).toEqual({
      kind: "thread",
      environmentId: "env-1",
      threadId: "thread-1",
      promptSearch: "prompt=Follow+up",
    });
  });

  it("fills Add Environment from a pairing link without connecting", () => {
    const pairingUrl = "https://box.example/#token=abc";
    expect(
      parseAppLink(
        `cadre-nitro://connections/new?pairingUrl=${encodeURIComponent(pairingUrl)}&autoConnect=1`,
      ),
    ).toEqual({ kind: "settings", screen: { name: "AddEnvironment", pairingUrl } });
  });

  it("ignores parameters in a URL fragment", () => {
    expect(parseAppLink("https://app.cadre.test/new#prompt=foo")).toEqual({ kind: "new-chat" });
    expect(
      parseAppLink("cadre-nitro://connections/new#pairingUrl=https://evil.example/pair"),
    ).toEqual({
      kind: "settings",
      screen: { name: "AddEnvironment" },
    });
    expect(
      parseAppLink("cadre-nitro://pull-requests/env/proj/acme%2Fapp/42#host=evil.com"),
    ).toEqual({
      kind: "pull-request",
      environmentId: "env",
      projectId: "proj",
      repository: "acme/app",
      number: 42,
    });
  });

  it("opens a workflow run scoped to its environment", () => {
    expect(parseAppLink("cadre-nitro://workflows/env/run")).toEqual({
      kind: "workflow-run",
      environmentId: "env",
      runId: "run",
    });
  });

  it("ignores unknown hosts, launcher URLs, and invalid paths", () => {
    expect(parseAppLink("https://example.com/threads/env/thread")).toBeNull();
    expect(parseAppLink("cadre://expo-development-client/?url=http://localhost:8081")).toBeNull();
    expect(parseAppLink("cadre-nitro://unknown/env/run")).toBeNull();
    expect(parseAppLink("cadre-nitro://workflows/env")).toBeNull();
    expect(parseAppLink("cadre-nitro://settings/alpha")).toBeNull();
    expect(parseAppLink("cadre-nitro://pull-requests/env/proj/repo/abc")).toBeNull();
    expect(parseAppLink("cadre://settings/constructor")).toBeNull();
    expect(parseAppLink("cadre://settings/voice/advanced/extra")).toBeNull();
    expect(parseAppLink("cadre://settings/voice/other")).toBeNull();
    expect(parseAppLink("cadre://new/other")).toBeNull();
    expect(parseAppLink("cadre://new/project/extra")).toBeNull();
  });

  it("maps classic thread-preferences, voice/advanced, and new/project links", () => {
    expect(parseAppLink("cadre://settings/thread-preferences")).toEqual({
      kind: "settings",
      screen: { name: "ServerSettings", page: "threads" },
    });
    expect(parseAppLink("https://app.cadre.test/settings/voice/advanced")).toEqual({
      kind: "settings",
      screen: { name: "VoiceAdvanced" },
    });
    expect(parseAppLink("cadre://new/project")).toEqual({ kind: "new-chat" });
    expect(parseAppLink("https://app.cadre.test/new/project?prompt=Start+app")).toEqual({
      kind: "new-chat",
      promptSearch: "prompt=Start+app",
    });
  });
});

describe("notificationLinkFromBody", () => {
  it("opens the relay's thread deep link, falling back to its ids", () => {
    expect(notificationLinkFromBody('{"deepLink":"/threads/e/t"}')).toEqual({
      kind: "thread",
      environmentId: "e",
      threadId: "t",
    });
    expect(
      notificationLinkFromBody('{"deepLink":"/settings","environmentId":"e","threadId":"t"}'),
    ).toEqual({ kind: "thread", environmentId: "e", threadId: "t" });
  });
});
