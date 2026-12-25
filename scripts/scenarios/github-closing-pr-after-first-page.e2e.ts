import * as NodeServices from "@effect/platform-node/NodeServices";
import * as HostProcess from "@t3tools/shared/HostProcess";
import { writeFakeCli } from "@t3tools/provider-testing/fakeCli";
import * as NetService from "@t3tools/shared/Net";
import { expect } from "e2e";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import { FetchHttpClient, HttpClient, HttpClientResponse } from "effect/http";

import { cadreServerExecutable } from "../lib/cadre-server.ts";
import { APP_DIR, T3_HOME } from "../e2e.config.ts";
import { run, ScenarioError } from "./shell.ts";
import { prepareHome, SCENARIO_MACHINE_ENV, start } from "./start-app.ts";
import { makeState, runPromise, test, WEB } from "./t3.ts";

const decodeProject = Schema.decodeSync(
  Schema.fromJsonString(Schema.Struct({ id: Schema.String })),
);
const HOST = "github.com";
const SCOPE = "scenario/demo";
const HOME = `${T3_HOME}-github-issue-links`;

// Install only on the isolated server. The real GitHub adapter still builds and decodes requests.
const upstream = String.raw`
const host = "${HOST}";
const scope = "${SCOPE}";
const viewer = { login: "scenario-user" };
const createdAt = "2026-10-01T00:00:00Z";
const updatedAt = "2026-10-05T00:00:00Z";
const row = {
  __typename: "Issue", number: 42, title: "Release preparation",
  url: "https://" + host + "/" + scope + "/issues/42",
  state: "OPEN", stateReason: null, author: null, createdAt, updatedAt, closedAt: null,
};
const links = Array.from({ length: 101 }, (_, i) => ({
  number: 100 + i,
  title: i === 100 ? "Backfill release metadata" : "Fix release check " + (i + 1),
  url: "https://" + host + "/" + scope + "/pull/" + (100 + i),
  state: "OPEN",
  isDraft: false,
  repository: { nameWithOwner: scope },
}));
const timeline = [
  ...links.map((link) => ({
    __typename: "CrossReferencedEvent", id: "ref-" + link.number, createdAt, actor: null,
    source: { ...link, __typename: "PullRequest" },
  })),
  ...Array.from({ length: 100 }, (_, i) => ({
    __typename: "RenamedTitleEvent", id: "rename-" + i,
    createdAt: new Date(Date.parse(updatedAt) - (99 - i) * 60_000).toISOString(),
    actor: null, currentTitle: i === 99 ? row.title : "Release draft " + i,
  })),
];
function arg(query, field, argument, vars) {
  const args = query.match(new RegExp("\\b" + field + "\\s*\\(([^)]*)\\)"))?.[1] ?? "";
  const value = args.match(new RegExp("\\b" + argument + '\\s*:\\s*(\\$[\\w]+|[0-9]+|"[^"]*")'))?.[1];
  if (value === undefined) return undefined;
  if (value.startsWith("$")) return vars[value.slice(1)];
  return JSON.parse(value);
}

function page(nodes, query, field, vars) {
  const filter = arg(query, field, "query", vars)?.toLowerCase();
  const matches = filter ? nodes.filter((node) => node.name?.toLowerCase().includes(filter)) : nodes;
  const start = Number(arg(query, field, "after", vars) ?? 0);
  const end = start + (arg(query, field, "first", vars) ?? 100);
  const last = arg(query, field, "last", vars);
  return {
    nodes: last === undefined ? matches.slice(start, end) : matches.slice(-last),
    totalCount: matches.length,
    pageInfo: { hasNextPage: end < matches.length, endCursor: String(end) },
  };
}

const [command, flag, hostname, path, , query, ...variables] = process.argv.slice(2);
if (command !== "api" || flag !== "--hostname" || hostname !== host) process.exit(1);
function response() {
  const issue = {
    ...row, node_id: "I42", state: "open", html_url: row.url, user: viewer,
    labels: [], assignees: [], comments: 0, created_at: createdAt, updated_at: updatedAt,
    body: "Check the release notes.",
  };
  if (path === "user") return viewer;
  if (path === "repos/" + scope) return { permissions: { push: true } };
  if (path === "repos/" + scope + "/issues/42") return issue;
  if (path.startsWith("search/issues?")) return { total_count: 1, items: [issue] };
  if (path !== "graphql") process.exit(1);
  const vars = Object.fromEntries(variables.filter(x => x.includes("=")).map(x => x.split("=")));
  const node = {
    id: "I42", reactionGroups: [],
    closedByPullRequestsReferences: page(links, query, "closedByPullRequestsReferences", vars),
    timelineItems: page(timeline, query, "timelineItems", vars),
  };
  return { data: vars.cursor ? { node } : { viewer, nodes: [node] } };
}
console.log(JSON.stringify(response()));
`;

function startFixtureServer(webOrigin: string) {
  const ready = Promise.withResolvers<{ origin: string; token: string }>();
  const server = Effect.runFork(
    Effect.gen(function* () {
      yield* prepareHome(HOME);
      const port = yield* (yield* NetService.NetService).reserveLoopbackPort();
      const origin = `http://127.0.0.1:${port}`;
      const token = yield* Deferred.make<string>();
      const path = yield* Path.Path;
      const searchPath = (yield* HostProcess.Environment).PATH ?? "";
      writeFakeCli({ directory: path.join(HOME, "bin"), name: "gh", source: upstream });
      const child = yield* start({
        cwd: APP_DIR,
        command: cadreServerExecutable,
        args: [
          "dev",
          "--host",
          "127.0.0.1",
          "--port",
          String(port),
          "--base-dir",
          HOME,
          "--dev-url",
          webOrigin,
        ],
        env: {
          ...SCENARIO_MACHINE_ENV,
          PATH: `${path.join(HOME, "bin")}:${searchPath}`,
          HOME,
          T3CODE_AUTO_BOOTSTRAP_PROJECT_FROM_CWD: "0",
        },
        onLine: (line) => {
          const value = /^pairingUrl: .*#token=(\S+)/.exec(line)?.[1];
          return value === undefined
            ? Effect.void
            : Deferred.succeed(token, value).pipe(Effect.asVoid);
        },
      });
      const exited = child.exitCode.pipe(
        Effect.flatMap(
          (code) => new ScenarioError({ message: `Fixture server exited (${code}).` }),
        ),
      );
      ready.resolve({ origin, token: yield* Effect.raceFirst(Deferred.await(token), exited) });
      return yield* exited;
    }).pipe(Effect.scoped, Effect.provide([NodeServices.layer, NetService.layer])),
  );
  void Effect.runPromise(Fiber.join(server)).catch(ready.reject);
  return { ready: ready.promise, stop: () => Effect.runPromise(Fiber.interrupt(server)) };
}

test(
  "A closing pull request remains visible after its timeline reference ages out",
  WEB,
  async ({ t3, app, browser, screen }) => {
    const workspace = await t3.project("Release");
    const server = startFixtureServer(app.baseUrl ?? "");
    try {
      const { origin, token } = await server.ready;
      const repository = await runPromise(
        Effect.map(Path.Path, (path) => path.join(HOME, "release")),
      );
      await runPromise(run("git", ["clone", "--quiet", workspace, repository]));
      await runPromise(
        run("git", ["remote", "set-url", "origin", `https://${HOST}/${SCOPE}.git`], {
          cwd: repository,
        }),
      );
      const added = await runPromise(makeState(HOME).cli(["project", "add", repository]));
      const { id: projectId } = decodeProject(added.stdout);
      if (!projectId) throw new Error("The fixture project was not added.");
      const { environmentId } = await runPromise(
        HttpClient.get(`${origin}/.well-known/t3/environment`).pipe(
          Effect.flatMap(HttpClientResponse.filterStatusOk),
          Effect.flatMap(
            HttpClientResponse.schemaBodyJson(Schema.Struct({ environmentId: Schema.String })),
          ),
          Effect.provide(FetchHttpClient.layer),
        ),
      );
      const link = new URLSearchParams({
        key: "42",
        tracker: "github",
        scope: SCOPE,
        selectedHost: HOST,
        selectedEnvironmentId: environmentId,
        selectedProjectId: projectId,
      });

      await t3.open("/settings/connections");
      await screen.getByRole("button", "List", { exact: true }).tap();
      await screen.getByRole("button", "Add environment").tap();
      const dialog = screen.getByRole("dialog");
      await dialog.getByPlaceholder("backend.example.com").fill(origin);
      await dialog.getByPlaceholder("PAIRCODE").fill(token);
      await dialog.getByRole("button", "Add environment").tap();
      await screen.getByRole("button", "More actions for Cadre Rust Workspace").waitFor();
      await app.open(`/issues?${link}`);

      await screen.getByRole("button", /Fix release check 20/).waitFor();
      try {
        await expect(screen.getByRole("button", /Backfill release metadata/)).toBeVisible();
      } finally {
        await browser.evaluate(() => {
          const rows = document.querySelectorAll("button");
          const row =
            [...rows].find((button) => button.textContent?.includes("Backfill release metadata")) ??
            [...rows].find((button) => button.textContent?.includes("Fix release check 20"));
          row?.scrollIntoView({ block: "center" });
          return null;
        });
        await app.screenshot("last-linked-pull-request");
      }
    } finally {
      await server.stop();
    }
  },
);
