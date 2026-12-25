// Runs one case through the real search: messages into the server's index, its search, then each
// client's own ordering.
// oxlint-disable effecttsgo/node-builtin-import -- Local subprocess fixture with an in-memory database.
import * as NodeChildProcess from "node:child_process";
import * as NodePath from "node:path";
import {
  EnvironmentId,
  ThreadId,
  ProjectId,
  OrchestrationSearchThreadsResult,
} from "@t3tools/contracts";
import * as Schema from "effect/Schema";
import {
  foldSearchQuery,
  isMessageWordMatch,
  PALETTE_MESSAGE_LIMIT,
  rankMessageMatches,
  type ThreadSearchSubject,
} from "@t3tools/shared/paletteSearch";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";

import { filterCommandPaletteItems } from "../../cadre-mobile/expo/src/features/keyboard/commandPaletteItems.ts";
import { filterCommandPaletteItems as filterNitroPaletteItems } from "../../cadre-mobile/nitro/src/features/keyboard/commandPaletteItems.ts";
import {
  canLeadThreadList,
  searchThreadList,
} from "../../packages/client-runtime/src/state/threadList.ts";
import {
  leadFor,
  nextShownOrder,
  threadSearchMatchKey,
  threadSearchSubject,
} from "../../packages/client-runtime/src/state/threadSearch.ts";
import type { SearchCase } from "./cases.ts";

interface PaletteItem {
  readonly kind: "action";
  readonly value: string;
  readonly title: string;
  readonly searchTerms: ReadonlyArray<string>;
  readonly icon: null;
  readonly run: () => Promise<void>;
  readonly threadSearch?: ThreadSearchSubject;
  readonly threadContentMatch?: object;
  /** The open thread, which a palette lists last. */
  readonly secondary?: boolean;
}

interface PaletteSubmenu extends Omit<PaletteItem, "kind" | "run"> {
  readonly kind: "submenu";
  readonly groups: ReadonlyArray<{
    readonly value: string;
    readonly label: string;
    readonly items: ReadonlyArray<PaletteItem>;
  }>;
}

// The web app's types need its own tsconfig, so the module is loaded by URL and typed here.
const { buildNestedSearchItems, filterCommandPaletteGroups } = (await import(
  new URL("../../cadre-desktop/web/src/components/CommandPalette.logic.ts", import.meta.url).href
)) as {
  readonly buildNestedSearchItems: (
    items: ReadonlyArray<PaletteSubmenu>,
    query: string,
  ) => ReadonlyArray<PaletteItem>;
  readonly filterCommandPaletteGroups: (
    input: {
      readonly activeGroups: ReadonlyArray<never>;
      readonly query: string;
      readonly isInSubmenu: boolean;
      readonly allOptions: {
        readonly rootGroups: ReadonlyArray<never>;
        readonly nestedItems: ReadonlyArray<PaletteItem>;
      };
      readonly projectSearchItems: ReadonlyArray<PaletteItem>;
      readonly threadSearchItems: ReadonlyArray<PaletteItem>;
      readonly threadMessageItems: ReadonlyArray<PaletteItem>;
      readonly leadingMessageValue: string | null;
      readonly now: number;
    },
    resolveLabel: (message: string) => string,
  ) => ReadonlyArray<{ readonly items: ReadonlyArray<PaletteItem> }>;
};

export type Surface = "web palette" | "thread list" | "mobile palette" | "nitro palette";
/** Row titles per client surface, top first. A project's own row reads `project: <name>`. */
export type SurfaceRows = Readonly<Record<Surface, ReadonlyArray<string>>>;

const environmentId = EnvironmentId.make("local");
const decodeMatches = Schema.decodeSync(Schema.fromJsonString(OrchestrationSearchThreadsResult));
const fixture = (entry: SearchCase, now: DateTime.Utc) => {
  const rows = entry.threads.map((t) => ({
    ...t,
    at: DateTime.formatIso(DateTime.subtract(now, { days: t.daysAgo ?? 0, hours: 1 })),
  }));
  const threads = rows.map((t) => ({
    environmentId,
    id: ThreadId.make(t.title),
    title: t.title,
    projectId: ProjectId.make(t.project),
    createdAt: t.at,
    updatedAt: t.at,
    branch: null,
    latestUserMessageAt: t.messages?.length ? t.at : null,
    latestUserAuthoredMessageAt: t.messages?.length ? t.at : null,
    opens: null,
  }));
  const { matches } = decodeMatches(
    NodeChildProcess.execFileSync(
      "cargo",
      ["run", "--quiet", "--locked", "--example", "search-fixtures"],
      {
        encoding: "utf8",
        cwd: NodePath.resolve(import.meta.dirname, "../../cadre-server"),
        input: JSON.stringify({ query: entry.query, threads: rows }),
      },
    ),
  );
  return { threads, matches };
};

export const searchRows = Effect.fn("threadSearch.searchRows")(function* (entry: SearchCase) {
  const now = yield* DateTime.now;
  const nowMs = DateTime.toEpochMillis(now);
  const { threads, matches } = fixture(entry, now);
  const { query } = entry;
  const machines = new Map(entry.threads.map(({ title, machine }) => [title, machine]));
  const openTitles = new Set<string>(
    entry.threads.flatMap(({ title, open }) => (open ? [title] : [])),
  );
  const machineOf = (thread: { readonly title: string }) => machines.get(thread.title) ?? null;

  const subjects = new Map(
    threads.map((thread) => [
      thread.id,
      threadSearchSubject(thread, thread.projectId, machineOf(thread)),
    ]),
  );
  const rankMessages = (options: Parameters<typeof rankMessageMatches>[4]) =>
    rankMessageMatches(
      matches,
      (match) => subjects.get(match.threadId),
      foldSearchQuery(query),
      nowMs,
      options,
    );
  const matchByThread = new Map<string, (typeof matches)[number]>(
    matches.map((match) => [match.threadId, match]),
  );
  // One machine that answers once, before the user moves into the rows.
  const shownOrder = (ranked: typeof matches, limit: number, canLead: (id: string) => boolean) => {
    const ids = ranked.map((match) => match.threadId);
    const order = nextShownOrder(null, query, ids, limit, { canLead });
    return { ids: order.keys.slice(0, order.shown), lead: leadFor(order, query) };
  };
  const palette = shownOrder(
    rankMessages({ withoutTitleMatches: true }),
    PALETTE_MESSAGE_LIMIT,
    (id) => !openTitles.has(id) && isMessageWordMatch(matchByThread.get(id)?.quality),
  );
  const messageKeys = palette.ids;
  const projectTitles = [...new Set(entry.threads.map((thread) => thread.project))];

  const webThreads = threads.map((thread) => ({
    kind: "action" as const,
    value: thread.id,
    title: thread.title,
    searchTerms: [thread.title],
    icon: null,
    run: async () => undefined,
    threadSearch: subjects.get(thread.id)!,
    secondary: openTitles.has(thread.title),
  }));
  const webThreadById = new Map(webThreads.map((item) => [item.value, item]));
  const projectItems = (prefix: string, titleOf: (title: string) => string) =>
    projectTitles.map((title) => ({
      kind: "action" as const,
      value: `${prefix}:${title}`,
      title: titleOf(title),
      searchTerms: [title],
      icon: null,
      run: async () => undefined,
    }));
  const newThreadIn: PaletteSubmenu = {
    kind: "submenu",
    value: "action:new-thread-in",
    title: "New thread in...",
    searchTerms: [],
    icon: null,
    groups: [
      {
        value: "projects",
        label: "Projects",
        items: projectItems("new-thread-in", (title) => title),
      },
    ],
  };
  const web = filterCommandPaletteGroups(
    {
      activeGroups: [],
      query,
      isInSubmenu: false,
      allOptions: { rootGroups: [], nestedItems: buildNestedSearchItems([newThreadIn], query) },
      projectSearchItems: projectItems("project", (title) => `project: ${title}`),
      threadSearchItems: webThreads,
      threadMessageItems: messageKeys.map((id) => {
        const { source, snippet, quality } = matchByThread.get(id)!;
        return {
          ...webThreadById.get(ThreadId.make(id))!,
          threadContentMatch: { source, snippet, query, quality },
        };
      }),
      leadingMessageValue: palette.lead,
      now: nowMs,
    },
    (message) => message,
  );

  const mobileItems = [
    ...projectTitles.map((title) => ({
      key: `project:${title}`,
      kind: "project" as const,
      title: `project: ${title}`,
      searchTerms: [title],
      run: () => undefined,
    })),
    ...threads.map((thread) => ({
      key: thread.id,
      kind: "thread" as const,
      title: thread.title,
      searchTerms: [],
      threadSearch: subjects.get(thread.id)!,
      secondary: openTitles.has(thread.title),
      run: () => undefined,
    })),
  ];
  const [openThread] = openTitles;
  const listOrder = shownOrder(rankMessages({ picks: false }), Number.POSITIVE_INFINITY, (id) =>
    canLeadThreadList({
      match: { ...matchByThread.get(id)!, environmentId },
      subject: subjects.get(ThreadId.make(id)),
      openThreadKey: openThread === undefined ? null : `${environmentId}:${openThread}`,
      query,
      now: nowMs,
    }),
  );
  const list = searchThreadList(
    threads,
    query,
    new Map(
      listOrder.ids.map((id) => [
        threadSearchMatchKey({ environmentId, threadId: ThreadId.make(id) }),
        { leads: id === listOrder.lead },
      ]),
    ),
    nowMs,
    {
      projectTitleOf: (thread) => thread.projectId,
      environmentLabelOf: machineOf,
    },
  );

  const titles = (rows: ReadonlyArray<{ readonly title: string }>) =>
    rows.map(({ title }) => title);
  return {
    "web palette": titles(web.flatMap((group) => group.items)),
    "thread list": titles(list.results),
    "mobile palette": titles(
      filterCommandPaletteItems(
        mobileItems,
        query,
        messageKeys,
        nowMs,
        matchByThread,
        palette.lead,
      ),
    ),
    "nitro palette": titles(
      filterNitroPaletteItems(mobileItems, query, messageKeys, nowMs, matchByThread, palette.lead),
    ),
  } satisfies SurfaceRows;
});

export interface SurfaceResult {
  readonly surface: Surface;
  /** The expected thread's row, from 1, or null when it is not listed. */
  readonly row: number | null;
  readonly passed: boolean;
}

export const grade = (
  { thread, within, above }: SearchCase["expect"],
  rows: SurfaceRows,
): ReadonlyArray<SurfaceResult> =>
  (Object.keys(rows) as Surface[]).map((surface) => {
    const titles = rows[surface];
    const index = titles.indexOf(thread);
    const other = above === undefined ? -1 : titles.indexOf(above);
    return {
      surface,
      row: index === -1 ? null : index + 1,
      passed:
        index !== -1 && index < within && (above === undefined || (other !== -1 && index < other)),
    };
  });
