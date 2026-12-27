import { createModelSelection, formatModelSlugName } from "@t3tools/shared/model";
import { foldSearchText } from "@t3tools/shared/path";
import { isReasoningSelect } from "./modelTraits.ts";
import {
  scheduledTaskDefaultModel,
  taskModelChoices,
  type ScheduledTaskModelSource,
} from "./scheduledTaskModel.ts";
import { sameData } from "./state/sameData.ts";
import { mSource, msg, part, plural } from "gt-i18n";
import type { M } from "gt-i18n";
import {
  AgentAccess,
  type ExtensionReply,
  type WorkflowDefinitionFiles,
  type IssueRef,
  type ServerProvider,
  type ProjectId,
  type PullRequestRef,
  WorkflowIssueAddress,
  WorkflowPullRequestAddress,
  WorkflowReferenceKind,
  type WorkflowQuestion,
  type WorkflowRun,
  ModelSelection,
  type WorkflowRunDetail,
  type WorkflowRunsAboutInput,
  type WorkflowRunsSnapshot,
  type WorkflowRunSubject,
  type WorkflowStep,
  type WorkflowSummary,
} from "@t3tools/contracts";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import { markdownLinkDestinationScanner } from "@t3tools/shared/markdownLinks";
import { formatDuration } from "@t3tools/shared/orchestrationTimingCopy";
import { graphemeCutIndex } from "@t3tools/shared/String";
import { isWebUrl, parseUrl } from "@t3tools/shared/url";

export interface WorkflowQuestionChoice {
  readonly value: string;
  /** What picking it does. */
  readonly description: string | null;
  /** The server refuses it without a reason. */
  readonly requireReason: boolean;
}

export interface WorkflowQuestionLink {
  readonly label: string;
  readonly url: string;
}

export interface WorkflowQuestionView {
  readonly title: string;
  readonly choices: ReadonlyArray<WorkflowQuestionChoice>;
  readonly body: string | null;
  readonly links: ReadonlyArray<WorkflowQuestionLink>;
}

function field(value: unknown, key: string): unknown {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Readonly<Record<string, unknown>>)[key]
    : undefined;
}

const text = (value: unknown): string | null =>
  typeof value === "string" && value.trim() !== "" ? value : null;

/**
 * What a question shows. `request` is whatever the workflow handed `ask`, so a part that is
 * missing or of another shape is left out instead of failing the whole list.
 */
export function readWorkflowQuestion(question: WorkflowQuestion): WorkflowQuestionView {
  const choices = field(question.request, "choices");
  const details = field(question.request, "choiceDetails");
  const links = field(question.request, "links");
  const detailOf = (value: string) =>
    Array.isArray(details) ? details.find((detail) => field(detail, "value") === value) : undefined;
  return {
    title: text(field(question.request, "title")) ?? question.name,
    choices: Array.isArray(choices)
      ? choices
          .filter((choice): choice is string => typeof choice === "string")
          .map((value) => {
            const detail = detailOf(value);
            return {
              value,
              description: text(field(detail, "description")),
              requireReason: field(detail, "requireReason") === true,
            };
          })
      : [],
    body: text(field(field(question.request, "data"), "body")),
    links: Array.isArray(links)
      ? links.flatMap((link) => {
          const label = text(field(link, "label"));
          const url = field(link, "url");
          return label !== null && typeof url === "string" && isWebUrl(url) ? [{ label, url }] : [];
        })
      : [],
  };
}

/**
 * What a run's detail is read again on, out of the live list: the run's last change once it has
 * ended. Steps do not move a run's `updatedAt`, so one under way is read again on any change.
 */
export function workflowRunRefreshKey(
  snapshot: WorkflowRunsSnapshot | undefined,
  runId: string,
): unknown {
  const run = snapshot?.runs.find((candidate) => candidate.runId === runId);
  return run === undefined || run.endedAt === null ? snapshot : run.updatedAt;
}

/**
 * The list with a run it leaves out, as read on its own, so a link to an old run still opens on
 * it and its questions can be answered.
 */
export function withWorkflowRun(
  snapshot: WorkflowRunsSnapshot,
  detail: WorkflowRunDetail | null,
): WorkflowRunsSnapshot {
  if (detail === null || snapshot.runs.some((run) => run.runId === detail.run.runId)) {
    return snapshot;
  }
  return {
    ...snapshot,
    runs: [...snapshot.runs, detail.run],
    questions: [...snapshot.questions, ...(detail.questions ?? [])],
  };
}

/** The runs `node` invoked: the detail reaches past the list's window, and the list's copies are live. */
export function workflowRunChildren(
  node: WorkflowRunNode,
  detail: Pick<WorkflowRunDetail, "children"> | null | undefined,
): ReadonlyArray<WorkflowRun> {
  const children = new Map((detail?.children ?? []).map((child) => [child.runId, child]));
  for (const { run } of node.children) children.set(run.runId, run);
  return [...children.values()];
}

export interface WorkflowRunNode {
  readonly run: WorkflowRun;
  /** The runs it invoked, in the order they started. */
  readonly children: ReadonlyArray<WorkflowRunNode>;
  /** Questions open on this run. */
  readonly questions: ReadonlyArray<WorkflowQuestion>;
}

/** One workflow and the runs of it that nobody has to act on. */
export interface WorkflowSection {
  readonly name: string;
  readonly active: ReadonlyArray<WorkflowRunNode>;
  readonly finished: ReadonlyArray<WorkflowRunNode>;
  /** It has never run here, as far as the list goes back. */
  readonly neverRan: boolean;
}

export interface WorkflowRunGroups {
  /** Runs a person has to act on: one has a question open or is paused, itself or below it. */
  readonly needsYou: ReadonlyArray<WorkflowRunNode>;
  /** Every workflow there is, busiest first, each with its other runs. */
  readonly workflows: ReadonlyArray<WorkflowSection>;
}

const needsPerson = (node: WorkflowRunNode): boolean =>
  node.questions.length > 0 || node.run.status === "paused" || node.children.some(needsPerson);

/**
 * The list a person reads: what waits on them first, then each workflow with its runs. A run
 * that another invoked sits under that one, so a piece of work is one entry, and a workflow that
 * has not run yet is still listed, since the list is also how one learns what exists. `runs` is
 * newest first and that order is kept.
 */
/**
 * The runs a list shows: without those a workflow skipped as not its to do, unless asked for
 * them. A skipped run that another run invoked stays, as a step of that one.
 */
export function listedWorkflowRuns(
  runs: ReadonlyArray<WorkflowRun>,
  showSkipped: boolean,
): { readonly runs: ReadonlyArray<WorkflowRun>; readonly skipped: number } {
  const hidden = (run: WorkflowRun) => run.status === "skipped" && run.parentRunId === null;
  const skipped = runs.filter(hidden).length;
  return { runs: showSkipped ? runs : runs.filter((run) => !hidden(run)), skipped };
}

export function groupWorkflowRuns(
  workflows: ReadonlyArray<WorkflowSummary>,
  runs: ReadonlyArray<WorkflowRun>,
  questions: ReadonlyArray<WorkflowQuestion>,
): WorkflowRunGroups {
  const listed = new Set(runs.map((run) => run.runId));
  const childrenOf = new Map<string, WorkflowRun[]>();
  const roots: WorkflowRun[] = [];
  for (const run of runs) {
    if (run.parentRunId === null || !listed.has(run.parentRunId)) {
      roots.push(run);
      continue;
    }
    const siblings = childrenOf.get(run.parentRunId);
    if (siblings) siblings.push(run);
    else childrenOf.set(run.parentRunId, [run]);
  }
  const node = (run: WorkflowRun): WorkflowRunNode => ({
    run,
    questions: questions.filter((question) => question.runId === run.runId),
    children: (childrenOf.get(run.runId) ?? [])
      .slice()
      .sort((left, right) => left.startedAt.localeCompare(right.startedAt))
      .map(node),
  });
  const needsYou: WorkflowRunNode[] = [];
  const sections = new Map<string, { active: WorkflowRunNode[]; finished: WorkflowRunNode[] }>();
  const sectionOf = (name: string) => {
    const known = sections.get(name);
    if (known) return known;
    const made = { active: [], finished: [] };
    sections.set(name, made);
    return made;
  };
  for (const root of roots.map(node)) {
    if (needsPerson(root)) needsYou.push(root);
    else if (root.run.endedAt === null) sectionOf(root.run.workflow).active.push(root);
    else sectionOf(root.run.workflow).finished.push(root);
  }
  const hasRuns = new Set(runs.map((run) => run.workflow));
  const names = [
    ...new Set([...sections.keys(), ...workflows.map((workflow) => workflow.name), ...hasRuns]),
  ];
  const rank = (name: string) => {
    const section = sections.get(name);
    if (section !== undefined && section.active.length > 0) return 0;
    return section !== undefined && section.finished.length > 0 ? 1 : 2;
  };
  return {
    needsYou,
    workflows: names
      .map((name) => ({
        name,
        active: sections.get(name)?.active ?? [],
        finished: sections.get(name)?.finished ?? [],
        neverRan: !hasRuns.has(name),
      }))
      .slice()
      .sort(
        (left, right) => rank(left.name) - rank(right.name) || left.name.localeCompare(right.name),
      ),
  };
}

/** Every run of these, parents before the runs they invoked. */
function flattenWorkflowRunNodes(
  nodes: ReadonlyArray<WorkflowRunNode>,
): ReadonlyArray<WorkflowRunNode> {
  return nodes.flatMap((node) => [node, ...flattenWorkflowRunNodes(node.children)]);
}

/** Every run in the list, in the order it is listed. */
export function allWorkflowRunNodes(groups: WorkflowRunGroups): ReadonlyArray<WorkflowRunNode> {
  return flattenWorkflowRunNodes([
    ...groups.needsYou,
    ...groups.workflows.flatMap((section) => [...section.active, ...section.finished]),
  ]);
}

export type WorkflowListTab = "needs-you" | "running" | "all";

/**
 * The three lists a person switches between. Each is whole pieces of work, newest change first: a
 * run that another invoked is reached through that one.
 */
export function workflowRunLists(
  groups: WorkflowRunGroups,
): Readonly<Record<WorkflowListTab, ReadonlyArray<WorkflowRunNode>>> {
  const byChange = (nodes: ReadonlyArray<WorkflowRunNode>) =>
    [...nodes].sort((left, right) => right.run.updatedAt.localeCompare(left.run.updatedAt));
  const running = groups.workflows.flatMap((section) => section.active);
  const finished = groups.workflows.flatMap((section) => section.finished);
  return {
    "needs-you": byChange(groups.needsYou),
    running: byChange(running),
    all: [...byChange(groups.needsYou), ...byChange(running), ...byChange(finished)],
  };
}

/**
 * The filter value for the questions listed as Other: asked with no kind, or with one their
 * workflow does not declare. A workflow cannot declare a blank kind.
 */
const WORKFLOW_OTHER_KIND = "";

export interface WorkflowQuestionKind {
  /** The kind as its workflow declares it, or `WORKFLOW_OTHER_KIND`. */
  readonly kind: string;
  /** What its workflow calls it. Null for Other, which the caller words. */
  readonly label: string | null;
  /** How many open questions in these runs are listed under it. */
  readonly count: number;
}

/**
 * The kind a question of this run is listed under: its own when the run's workflow declares it,
 * else `WORKFLOW_OTHER_KIND`. The question keeps the kind it was asked with either way.
 */
function workflowListedKind(
  workflows: ReadonlyArray<WorkflowSummary>,
  node: WorkflowRunNode,
  question: WorkflowQuestion,
): string {
  const declared = workflows.find((workflow) => workflow.name === node.run.workflow)?.asks ?? [];
  return question.kind !== undefined && declared.some(({ kind }) => kind === question.kind)
    ? question.kind
    : WORKFLOW_OTHER_KIND;
}

/** The first run among these, or the runs they invoked, that itself asks a question listed under this kind. */
function workflowRunAskingKind(
  workflows: ReadonlyArray<WorkflowSummary>,
  nodes: ReadonlyArray<WorkflowRunNode>,
  kind: string,
): WorkflowRunNode | null {
  return (
    flattenWorkflowRunNodes(nodes).find((node) =>
      node.questions.some((question) => workflowListedKind(workflows, node, question) === kind),
    ) ?? null
  );
}

/**
 * The declared kinds of the open questions, in declared order, then Other. `sources` is one per
 * environment, counted together. `picked` stays listed at zero, so a filter with nothing left
 * can be undone. Empty when no question is of a declared kind and none is picked.
 */
export function workflowQuestionKinds(
  sources: ReadonlyArray<{
    readonly workflows: ReadonlyArray<WorkflowSummary>;
    readonly nodes: ReadonlyArray<WorkflowRunNode>;
  }>,
  picked: string | null = null,
): ReadonlyArray<WorkflowQuestionKind> {
  const counts = new Map<string, number>();
  const labels = new Map<string, string>();
  for (const { workflows, nodes } of sources) {
    for (const node of flattenWorkflowRunNodes(nodes)) {
      for (const question of node.questions) {
        const kind = workflowListedKind(workflows, node, question);
        counts.set(kind, (counts.get(kind) ?? 0) + 1);
      }
    }
    for (const workflow of workflows) {
      for (const { kind, label } of workflow.asks ?? []) {
        if (!labels.has(kind)) labels.set(kind, label);
      }
    }
  }
  if (picked !== null && !counts.has(picked)) counts.set(picked, 0);
  const other = counts.get(WORKFLOW_OTHER_KIND);
  counts.delete(WORKFLOW_OTHER_KIND);
  if (counts.size === 0 && picked === null) return [];
  const order = [...new Set([...labels.keys(), ...counts.keys()])];
  return [
    ...order.flatMap((kind) => {
      const count = counts.get(kind);
      return count === undefined ? [] : [{ kind, label: labels.get(kind) ?? kind, count }];
    }),
    ...(other === undefined ? [] : [{ kind: WORKFLOW_OTHER_KIND, label: null, count: other }]),
  ];
}

/** Whether a run, or one it invoked, has an open question listed under this kind. */
export function workflowRunAsksKind(
  workflows: ReadonlyArray<WorkflowSummary>,
  node: WorkflowRunNode,
  kind: string,
): boolean {
  return workflowRunAskingKind(workflows, [node], kind) !== null;
}

/** The list to open on: what waits on a person, else what is under way, else everything. */
export function defaultWorkflowListTab(groups: WorkflowRunGroups): WorkflowListTab {
  if (groups.needsYou.length > 0) return "needs-you";
  return groups.workflows.some((section) => section.active.length > 0) ? "running" : "all";
}

const CHIP_TONES = 5;
const CHIP_WORDS = /[\p{L}\p{N}][\p{L}\p{M}\p{N}]*/gu;

// graphemeCutIndex walks back over a cluster on every call, so scan a bounded prefix: a chip shows at
// most two graphemes, and real ones (ZWJ families with skin tones) stay well under this many code points.
const CHIP_SCAN_CODE_POINTS = 32;

function firstGraphemes(value: string, count: number): string {
  const characters = [...value].slice(0, CHIP_SCAN_CODE_POINTS);
  let end = 0;
  for (let taken = 0; taken < count && end < characters.length; taken += 1) {
    end += 1;
    while (end < characters.length && graphemeCutIndex(characters, end) !== end) {
      end += 1;
    }
  }
  return characters.slice(0, end).join("");
}

/** A workflow's mark in the list: two letters and one of a few colours, the same every time. */
export function workflowChip(name: string): { readonly letters: string; readonly tone: number } {
  const parts = name.match(CHIP_WORDS) ?? [];
  const letters =
    parts.length > 1
      ? `${firstGraphemes(parts[0]!, 1)}${firstGraphemes(parts[1]!, 1)}`
      : firstGraphemes(parts[0] ?? name, 2);
  let hash = 0;
  for (const char of name) hash = (hash * 31 + char.codePointAt(0)!) % 9973;
  return { letters: letters.toUpperCase(), tone: hash % CHIP_TONES };
}

export type WorkflowRunTone = "input" | "failed" | "working" | "quiet" | "done";

/** A run's state as the one word the thread list would use for it. */
export function workflowRunState(
  node: WorkflowRunNode,
  resolve: M = mSource,
): {
  readonly word: string;
  readonly tone: WorkflowRunTone;
} {
  const { run } = node;
  const input = {
    word: resolve(msg({ context: "workflow run status: it waits on a person" })`Needs you`),
    tone: "input",
  } as const;
  const working = {
    word: resolve(msg({ context: "workflow run status" })`Working`),
    tone: "working",
  } as const;
  if (node.questions.length > 0) return input;
  switch (run.status) {
    case "paused":
      return {
        word: resolve(msg({ context: "workflow run status" })`Paused`),
        tone: "failed",
      };
    case "running":
    case "waiting": {
      // Something below it holds it up; say that over what it does meanwhile.
      if (node.children.some(needsPerson)) return input;
      if (run.status === "running") return working;
      const detail = run.detail ?? "";
      if (detail.startsWith("agent ")) return working;
      if (detail.startsWith("sleep ")) {
        return {
          word: resolve(msg({ context: "workflow run status" })`Sleeping`),
          tone: "quiet",
        };
      }
      if (detail.startsWith("queue ")) {
        return {
          word: resolve(msg({ context: "workflow run status: it waits for a free place" })`Queued`),
          tone: "quiet",
        };
      }
      return { word: resolve(msg({ context: "workflow run status" })`Waiting`), tone: "quiet" };
    }
    case "completed":
      return { word: resolve(msg({ context: "workflow run status" })`Done`), tone: "done" };
    case "stopped":
      return { word: resolve(msg({ context: "workflow run status" })`Stopped`), tone: "quiet" };
    case "skipped":
      return { word: resolve(msg({ context: "workflow run status" })`Skipped`), tone: "quiet" };
    case "cancelled":
      return {
        word: resolve(msg({ context: "workflow run status" })`Cancelled`),
        tone: "quiet",
      };
  }
}

const firstLine = (text: string) => text.trim().split("\n", 1)[0]!.trim();

/** What a run is at right now, as the line under its title. */
export function workflowRunNow(node: WorkflowRunNode, resolve: M = mSource): string {
  const { run } = node;
  const detail = run.detail?.trim() ?? "";
  const asked = node.questions[0];
  if (asked !== undefined) {
    const more = node.questions.length - 1;
    const question = readWorkflowQuestion(asked).title;
    return more > 0
      ? resolve(msg`Asks: ${{ question }} and ${{ more }} more`)
      : resolve(msg`Asks: ${{ question }}`);
  }
  const below = flattenWorkflowRunNodes(node.children);
  const holding = below.find(
    (child) => child.questions.length > 0 || child.run.status === "paused",
  );
  switch (run.status) {
    case "paused":
      return detail === "" ? resolve(msg("A step failed")) : firstLine(detail);
    case "running":
    case "waiting":
      if (holding !== undefined) {
        return `${holding.run.title}: ${workflowRunNow(holding, resolve)}`;
      }
      if (run.status === "running") return resolve(msg("Running its own steps"));
      if (detail.startsWith("agent ")) {
        return resolve(msg`${{ step: detail.slice(6) }} is working`);
      }
      if (detail.startsWith("sleep ")) {
        return resolve(msg`Sleeping at ${{ step: detail.slice(6) }}`);
      }
      if (detail.startsWith("queue ")) {
        return resolve(msg`Queued for ${{ pool: detail.slice(6) }}`);
      }
      if (below.some((child) => child.run.endedAt === null)) {
        const open = below.filter((child) => child.run.endedAt === null);
        return open.length === 1
          ? resolve(msg`Runs ${{ run: open[0]!.run.title }}`)
          : resolve(
              msg`${plural(
                { count: open.length },
                {
                  one: part`${{ count: open.length }} run under way`,
                  other: part`${{ count: open.length }} runs under way`,
                },
              )}`,
            );
      }
      return detail === ""
        ? resolve(msg({ context: "what a workflow run is doing now" })`Waiting`)
        : resolve(msg`Waiting for ${{ step: detail }}`);
    case "completed": {
      const line = workflowResultLines(run.result)[0];
      if (line === undefined) {
        return resolve(msg({ context: "what a workflow run is doing now" })`Finished`);
      }
      return firstLine(line.label === null ? line.value : `${line.label}: ${line.value}`);
    }
    case "stopped":
    case "skipped":
    case "cancelled":
      return detail === "" ? resolve(msg("Ended early")) : firstLine(detail);
  }
}

/** A run's result as lines a person can read: a sentence, or the fields of an object. */
export function workflowResultLines(
  result: WorkflowRun["result"],
): ReadonlyArray<{ readonly label: string | null; readonly value: string }> {
  if (result === null) return [];
  if (typeof result !== "object") return [{ label: null, value: String(result) }];
  if (Array.isArray(result)) return [{ label: null, value: JSON.stringify(result) }];
  return Object.entries(result).map(([label, value]) => ({
    label,
    value: typeof value === "string" ? value : JSON.stringify(value),
  }));
}

// A step this short is bookkeeping between the parts of a run that take time.
const QUICK_STEP_MS = 1_000;

export interface WorkflowBeat {
  readonly kind: WorkflowStep["kind"] | "run";
  readonly name: string;
  readonly status: WorkflowStep["status"];
  readonly attempts: number;
  /** A failure's reason, or when a sleep wakes. */
  readonly detail: string | null;
  /** What it produced: a value, an agent's data or reply, the answer to a question. */
  readonly result: WorkflowStep["result"];
  /** What an agent said in closing, when its result is data. */
  readonly said: string | null;
  /** For a step queued for a place in a pool, how many are ahead of it. */
  readonly ahead: number | undefined;
  readonly startMs: number;
  /** When it ended, or `nowMs` while it is under way. */
  readonly endMs: number;
  readonly thread: { readonly threadId: string; readonly environmentId: string | null } | null;
  /** The run this step invoked and waited for. */
  readonly childRun: WorkflowRun | null;
  /** Another beat was under way at the same time. */
  readonly parallel: boolean;
}

export interface WorkflowQuickSteps {
  readonly kind: "quick";
  readonly steps: ReadonlyArray<WorkflowStep>;
  readonly startMs: number;
  readonly endMs: number;
}

export type WorkflowTimelineRow = WorkflowBeat | WorkflowQuickSteps;

export interface WorkflowTimeline {
  readonly rows: ReadonlyArray<WorkflowTimelineRow>;
  readonly startMs: number;
  readonly endMs: number;
}

/**
 * A run's steps as the story of the run: what took time or involved someone is a beat, and the
 * quick steps between two beats fold into one row, since a journal of them hides where the run
 * is. An invoked run takes the place of the two steps that started and awaited it.
 */
export function buildWorkflowTimeline(input: {
  readonly run: Pick<WorkflowRun, "runId" | "startedAt" | "endedAt">;
  readonly steps: ReadonlyArray<WorkflowStep>;
  readonly children: ReadonlyArray<WorkflowRun>;
  readonly nowMs: number;
}): WorkflowTimeline {
  const childByStep = new Map(
    input.children
      .filter((child) => child.parentRunId === input.run.runId && child.parentStep !== null)
      .map((child) => [child.parentStep, child] as const),
  );
  const startMs = Date.parse(input.run.startedAt);
  // A caller's clock can be a minute old. Now is never before anything the run has done.
  const nowMs = Math.max(
    input.nowMs,
    startMs,
    ...input.steps.map((step) => Date.parse(step.endedAt ?? step.startedAt)),
  );
  const endMs = input.run.endedAt === null ? nowMs : Date.parse(input.run.endedAt);
  const rows: WorkflowTimelineRow[] = [];
  const beats: WorkflowBeat[] = [];
  let quick: WorkflowStep[] = [];
  const flush = () => {
    if (quick.length === 0) return;
    rows.push({
      kind: "quick",
      steps: quick,
      startMs: Date.parse(quick[0]!.startedAt),
      endMs: Date.parse(quick.at(-1)!.endedAt ?? quick.at(-1)!.startedAt),
    });
    quick = [];
  };
  for (const step of input.steps) {
    // The step that started an invoked run is told by the wait that follows it.
    if (step.kind === "step" && step.name.endsWith("/start")) {
      if (childByStep.has(step.name.slice(0, -"/start".length))) continue;
    }
    const stepStart = Date.parse(step.startedAt);
    const stepEnd = step.endedAt === null ? nowMs : Date.parse(step.endedAt);
    const childRun = step.kind === "wait" ? (childByStep.get(step.name) ?? null) : null;
    // A place given at once is bookkeeping too; a wait for one is a beat.
    const isBeat =
      (step.kind !== "step" && step.kind !== "queue") ||
      step.status !== "completed" ||
      step.attempts > 1 ||
      stepEnd - stepStart >= QUICK_STEP_MS;
    if (!isBeat) {
      quick.push(step);
      continue;
    }
    flush();
    const beat: WorkflowBeat = {
      kind: childRun === null ? step.kind : "run",
      name: step.name,
      status: step.status,
      attempts: step.attempts,
      detail: workflowStepDetail(step),
      result: step.result,
      said: step.said,
      ahead: step.ahead,
      startMs: stepStart,
      endMs: Math.max(stepStart, stepEnd),
      thread:
        step.threadId === null
          ? null
          : { threadId: step.threadId, environmentId: step.environmentId },
      childRun,
      parallel: false,
    };
    beats.push(beat);
    rows.push(beat);
  }
  flush();
  const overlaps = (left: WorkflowBeat, right: WorkflowBeat) =>
    left !== right && left.startMs < openEnd(right) && right.startMs < openEnd(left);
  return {
    rows: rows.map((row) =>
      row.kind === "quick"
        ? row
        : { ...row, parallel: beats.some((other) => overlaps(row, other)) },
    ),
    startMs,
    endMs: Math.max(endMs, ...beats.map((beat) => beat.endMs), startMs + 1),
  };
}

/** When a beat stops overlapping what starts after it: one still under way never does. */
const openEnd = (beat: WorkflowBeat) =>
  beat.status === "running" ? Number.POSITIVE_INFINITY : beat.endMs;

/** What a person answered a question with, when a step's result is such an answer. */
export function workflowAnswer(result: WorkflowStep["result"]): {
  readonly choice: string;
  readonly reason: string | null;
  /** The client, tool or agent thread that answered, by name; null on an answer kept before this. */
  readonly answeredBy: string | null;
  /** The client session that answered; null for a tool, an agent, or an answer kept before this. */
  readonly answeredBySession: string | null;
  readonly answeredAt: string | null;
} | null {
  const choice = field(result, "choice");
  return typeof choice === "string"
    ? {
        choice,
        reason: text(field(result, "reason")),
        answeredBy: text(field(result, "answeredBy")),
        answeredBySession: text(field(result, "answeredBySession")),
        answeredAt: text(field(result, "answeredAt")),
      }
    : null;
}

/** Who withdrew a question unanswered, and why, when a step's result says so. */
export function workflowWithdrawal(
  result: WorkflowStep["result"],
): { readonly by: string; readonly reason: string | null } | null {
  const withdrawn = field(result, "withdrawn");
  const by = field(withdrawn, "by");
  const reason = field(withdrawn, "reason");
  return typeof by === "string"
    ? { by, reason: typeof reason === "string" && reason.trim() !== "" ? reason : null }
    : null;
}

/**
 * Whether the client whose session on the run's environment is `sessionId` gave `answer`. Decided
 * by session, never by name: two browsers share "Chrome on Linux" and every phone its app's name.
 */
export const isOwnWorkflowAnswer = (
  answer: { readonly answeredBySession: string | null },
  sessionId: string | null | undefined,
): boolean => answer.answeredBySession !== null && answer.answeredBySession === sessionId;

/** Steps that were under way at the same time, shown side by side. */
export interface WorkflowTogether {
  readonly kind: "together";
  readonly beats: ReadonlyArray<WorkflowBeat>;
}

export type WorkflowFeedRow = WorkflowTimelineRow | WorkflowTogether;

/**
 * The timeline as it is read: beats that overlapped become one row, so two reviewers at once look
 * like two reviewers at once and not like one after the other.
 */
export function buildWorkflowFeed(timeline: WorkflowTimeline): ReadonlyArray<WorkflowFeedRow> {
  const rows: WorkflowFeedRow[] = [];
  let together: WorkflowBeat[] = [];
  let until = 0;
  const flush = () => {
    if (together.length === 1) rows.push(together[0]!);
    else if (together.length > 1) rows.push({ kind: "together", beats: together });
    together = [];
  };
  for (const row of timeline.rows) {
    if (row.kind === "quick") {
      flush();
      rows.push(row);
      continue;
    }
    if (together.length > 0 && row.parallel && row.startMs < until) {
      together.push(row);
      until = Math.max(until, openEnd(row));
      continue;
    }
    flush();
    together = [row];
    until = openEnd(row);
  }
  flush();
  return rows;
}

/** The steps of a feed that take a place in the run's flow: every beat, in order. */
const beatsOf = (rows: ReadonlyArray<WorkflowFeedRow>) =>
  rows.flatMap((row) => (row.kind === "quick" ? [] : row.kind === "together" ? row.beats : [row]));

/**
 * The step a paused run stopped at: the last that failed, unless the run went on after it, since
 * then the workflow caught that failure. Null when the run is not paused at a step.
 */
export function workflowPausedBeat(
  rows: ReadonlyArray<WorkflowFeedRow>,
  status: WorkflowRun["status"],
): WorkflowBeat | null {
  if (status !== "paused") return null;
  const failed = beatsOf(rows).findLast((beat) => beat.status === "failed");
  if (failed === undefined) return null;
  const wentOn = rows.some((row) =>
    row.kind === "together"
      ? row.beats.some((beat) => beat !== failed && beat.startMs >= failed.endMs)
      : row !== failed && row.startMs >= failed.endMs,
  );
  return wentOn ? null : failed;
}

const FACT_LENGTH = 48;
const FACTS_SHOWN = 6;
// A string this long is the agent talking, not a fact about its work.
const PROSE_LENGTH = 80;

const words = (key: string) =>
  key
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .replace(/[_-]+/g, " ")
    .toLowerCase();

function factValue(value: unknown): string | null {
  if (typeof value === "boolean") return value ? "yes" : "no";
  if (typeof value === "number") return String(value);
  if (typeof value === "string") {
    const text = value.trim();
    return text !== "" && text.length <= FACT_LENGTH && !text.includes("\n") ? text : null;
  }
  if (Array.isArray(value) && value.length > 0 && value.length <= 4) {
    const parts = value.map(factValue);
    const joined = parts.join(", ");
    return parts.every((part) => part !== null) && joined.length <= FACT_LENGTH ? joined : null;
  }
  return null;
}

/**
 * What an agent step has to say for itself: its words, and the short facts of its result. With no
 * closing words kept, the longest piece of prose in the result stands in for them.
 */
export function workflowAgentSummary(beat: Pick<WorkflowBeat, "result" | "said">): {
  readonly said: string | null;
  readonly facts: ReadonlyArray<{ readonly label: string; readonly value: string }>;
} {
  const { result } = beat;
  const kept = beat.said?.trim() ?? "";
  if (typeof result === "string") {
    return { said: kept !== "" ? kept : result.trim() === "" ? null : result.trim(), facts: [] };
  }
  if (result === null || typeof result !== "object" || Array.isArray(result)) {
    return { said: kept === "" ? null : kept, facts: [] };
  }
  const entries = Object.entries(result);
  const prose =
    kept !== ""
      ? null
      : (entries
          .filter(
            (entry): entry is [string, string] =>
              typeof entry[1] === "string" && entry[1].trim().length >= PROSE_LENGTH,
          )
          .slice()
          .sort((left, right) => right[1].length - left[1].length)[0] ?? null);
  return {
    said: kept !== "" ? kept : (prose?.[1].trim() ?? null),
    facts: entries
      .flatMap(([key, value]) => {
        const text = factValue(value);
        return text === null ? [] : [{ label: words(key), value: text }];
      })
      .slice(0, FACTS_SHOWN),
  };
}

const decodeIssueAddress = Schema.decodeUnknownOption(WorkflowIssueAddress);
const decodePullRequestAddress = Schema.decodeUnknownOption(WorkflowPullRequestAddress);

/** A reference's issue, when it is one and its address reads as one. */
export function workflowReferenceIssue(reference: WorkflowRunSubject): IssueRef | null {
  return reference.kind === WorkflowReferenceKind.issue
    ? Option.getOrNull(decodeIssueAddress(reference.address))
    : null;
}

/** A reference's pull request, when it is one and its address reads as one. */
export function workflowReferencePullRequest(reference: WorkflowRunSubject): PullRequestRef | null {
  return reference.kind === WorkflowReferenceKind.pullRequest
    ? Option.getOrNull(decodePullRequestAddress(reference.address))
    : null;
}

/** A reference's thread, when it is one, in the run's own environment. */
export function workflowReferenceThreadId(reference: WorkflowRunSubject): string | null {
  const threadId = field(reference.address, "threadId");
  return reference.kind === WorkflowReferenceKind.thread && typeof threadId === "string"
    ? threadId
    : null;
}

/**
 * What a reference is called in a chip: `#412` for an issue or pull request on a git host, a
 * tracker's own key such as `ENG-12`, and otherwise the title, or the host of its web address.
 */
export function workflowReferenceLabel(reference: WorkflowRunSubject): string {
  const pullRequest = workflowReferencePullRequest(reference);
  if (pullRequest !== null) return `#${pullRequest.number}`;
  const issue = workflowReferenceIssue(reference);
  if (issue !== null) return /^\d+$/.test(issue.key) ? `#${issue.key}` : issue.key;
  if (reference.title !== "") return reference.title;
  const url = reference.url === null ? null : parseUrl(reference.url);
  return url?.host ?? reference.kind;
}

const tenthFormats = new Map<string | undefined, Intl.NumberFormat>();

/**
 * A step's time in one shape down a column: 0.3s, 9.7s, 12s, then minutes. `locale` is the app's
 * formatting locale; `undefined` follows the host's, like `Intl`.
 */
export function workflowStepTime(
  ms: number,
  resolve: M = mSource,
  locale: string | undefined,
): string {
  if (ms < 9_950 && ms % 1000 !== 0) {
    let format = tenthFormats.get(locale);
    if (!format) {
      format = new Intl.NumberFormat(locale, {
        minimumFractionDigits: 1,
        maximumFractionDigits: 1,
      });
      tenthFormats.set(locale, format);
    }
    // Round with toFixed first: Intl rounds 1.45 up to 1.5, where the column has always read 1.4.
    const seconds = format.format(Number((Math.max(ms, 100) / 1000).toFixed(1)));
    return resolve(msg`${{ seconds }}s`);
  }
  const seconds = Math.round(ms / 1000);
  if (seconds < 60) return resolve(msg`${{ seconds }}s`);
  return formatDuration(ms, resolve);
}

function stripMarkdownLinks(text: string): string {
  const scan = markdownLinkDestinationScanner(text);
  const brackets = /\\[!\\[\]]|!\[|[[\]]/g;
  const openers: Array<{ index: number; image: boolean; linkGeneration: number }> = [];
  const matchedOpeners = new Set<number>();
  const destinationEnds = new Map<number, number>();
  let linkGeneration = 0;
  for (let match = brackets.exec(text); match; match = brackets.exec(text)) {
    if (match[0].endsWith("[") && !match[0].startsWith("\\")) {
      const image = match[0] === "![";
      openers.push({ index: match.index, image, linkGeneration });
      continue;
    }
    if (match[0] !== "]") continue;
    const opener = openers.pop();
    if (opener === undefined) continue;
    if (!opener.image && opener.linkGeneration !== linkGeneration) continue;
    const dest = scan(match.index + 1);
    if (dest === null) continue;
    // A link deactivates all earlier link openers, even across image boundaries.
    if (!opener.image) linkGeneration += 1;
    matchedOpeners.add(opener.index);
    destinationEnds.set(match.index, dest.end);
    brackets.lastIndex = dest.end;
  }
  if (matchedOpeners.size === 0) return text;

  let out = "";
  let cursor = 0;
  let labelDepth = 0;
  for (let match = brackets.exec(text); match; match = brackets.exec(text)) {
    const index = match.index;
    const end = destinationEnds.get(index);
    if (matchedOpeners.has(index)) {
      out += text.slice(cursor, index);
      cursor = brackets.lastIndex;
      labelDepth += 1;
    } else if (end !== undefined) {
      out += text.slice(cursor, index);
      cursor = end;
      brackets.lastIndex = end;
      labelDepth -= 1;
    } else if (labelDepth > 0 && match[0].startsWith("\\")) {
      out += text.slice(cursor, index) + match[0][1];
      cursor = brackets.lastIndex;
    }
  }
  return out + text.slice(cursor);
}

/**
 * The first prose sentence of a reply, as one line of plain text: headings, tables, and fenced
 * code blocks are skipped; indented text is a fallback. List marks, code, emphasis, and links read as words.
 * Code keeps its text, and an underscore inside a word, as in snake_case, is not emphasis.
 */
export function workflowOneLine(text: string): string {
  let fence: string | null = null;
  let fenceQuoteDepth = 0;
  let indented: string | undefined;
  const line =
    text
      .split(/\r\n?|\n/)
      .find((candidate) => {
        const quote = /^(?: {0,3}>[ \t]?)+/.exec(candidate)?.[0] ?? "";
        const quoteDepth = quote.replace(/[^>]/g, "").length;
        const content = candidate.slice(quote.length);
        const [, marker, rest] = /^ {0,3}(`{3,}|~{3,})([^\n]*)$/.exec(content) ?? [];
        if (quoteDepth < fenceQuoteDepth) fence = null;
        if (fence !== null) {
          if (
            quoteDepth === fenceQuoteDepth &&
            marker?.startsWith(fence) &&
            /^[ \t]*$/.test(rest ?? "")
          ) {
            fence = null;
          }
          return false;
        }
        if (marker !== undefined && !(marker[0] === "`" && rest?.includes("`"))) {
          fence = marker;
          fenceQuoteDepth = quoteDepth;
          return false;
        }
        if (
          /^\s*$/.test(content) ||
          /^ {0,3}#{1,6}(?:[ \t]|$)/.test(content) ||
          /^[ \t]*\|/.test(candidate)
        )
          return false;
        if (!/^(?: {4}| {0,3}\t)/.test(content)) return true;
        indented ??= candidate;
        return false;
      })
      ?.trim() ??
    indented?.trim() ??
    "";
  const code: string[] = [];
  const stripped = line
    .replace(/^(?:>\s*)+/, "")
    .replace(/^([-*]|\d+\.)\s+/, "")
    .replace(/(`+)(.+?)\1(?!`)/g, (_, _ticks, inner: string) => `\0${code.push(inner) - 1}\0`);
  const plain = stripMarkdownLinks(stripped)
    .replace(/(?<![\p{L}\p{M}\p{N}_/])(__|_)(\S(?:.*?\S)?)\1(?![\p{L}\p{M}\p{N}_/])/gu, "$2")
    // A glob star is not an emphasis delimiter: none opens beside a path separator or as `*.ext`,
    // and none closes after a separator, so `src/**/*.ts` and `*.ts,*.tsx` stay as written.
    .replace(
      /(?<![/\\*])(?!\*\.[\p{L}\p{N}_{*])(\*{1,3})(?![*/])(\S(?:.*?\S)??)(?<![/\\*])\1(?!\*)/gu,
      "$2",
    );
  // CJK sentences end in full-width marks with no space after them, before any closing quote.
  // Code is still a placeholder here, so its punctuation never ends the sentence.
  const end = /(?<!(?:^|\s)["'“‘])[.!?]["'”’]?(?=\s|$)|[。！？]["'”’）」』]?/.exec(plain);
  const sentence = end === null ? plain : plain.slice(0, end.index + end[0].length);
  return sentence.replace(/\0(\d+)\0/g, (match, index: string) => code[Number(index)] ?? match);
}

/**
 * What asks a server for the runs about a pull request: its web address and its reference, with
 * the host that address names when the reference has none, as the server keeps subjects by host.
 */
export function workflowRunsAboutPullRequest(
  ref: Pick<PullRequestRef, "projectId" | "repository" | "number"> & {
    readonly host?: string | undefined;
  },
  url: string,
): WorkflowRunsAboutInput {
  const host = ref.host === undefined || ref.host === "" ? parseUrl(url)?.hostname : ref.host;
  return {
    subject: url,
    pullRequest: {
      projectId: ref.projectId,
      repository: ref.repository,
      number: ref.number,
      ...(host === undefined || host === "" ? {} : { host }),
    },
  };
}

/**
 * What asks a server for the runs about an issue: its web address and its reference, with the
 * host the issue was read from when the reference has none.
 */
export function workflowRunsAboutIssue(
  ref: Pick<IssueRef, "projectId" | "tracker" | "scope" | "key"> & {
    readonly host?: string | undefined;
  },
  detail: { readonly url: string; readonly host: string },
): WorkflowRunsAboutInput {
  const host = ref.host === undefined || ref.host === "" ? detail.host : ref.host;
  return {
    subject: detail.url,
    issue: {
      projectId: ref.projectId,
      tracker: ref.tracker,
      scope: ref.scope,
      key: ref.key,
      ...(host === "" ? {} : { host }),
    },
  };
}

const FlowNodeSchema = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  kind: Schema.Literals(["ask", "agent", "step", "sleep"]),
  after: Schema.Array(Schema.String),
  prompt: Schema.String,
  modelSelection: Schema.optional(Schema.NullOr(ModelSelection)),
  choices: Schema.optional(Schema.Array(Schema.String)),
  seconds: Schema.optional(Schema.Number),
  retries: Schema.optional(Schema.Number),
  when: Schema.optional(
    Schema.NullOr(Schema.Struct({ step: Schema.String, equals: Schema.String })),
  ),
});
const FlowSchema = Schema.Struct({
  access: Schema.optionalKey(AgentAccess),
  title: Schema.String,
  projectId: Schema.String,
  trigger: Schema.Union([
    Schema.Struct({ type: Schema.Literals(["manual", "webhook", "issues", "pullRequest"]) }),
    Schema.Struct({ type: Schema.Literal("interval"), minutes: Schema.Number }),
  ]),
  steps: Schema.Array(FlowNodeSchema),
});
export type WorkflowDraft = typeof FlowSchema.Type;
export type WorkflowNode = typeof FlowNodeSchema.Type;
const decodeDraft = Schema.decodeUnknownOption(Schema.fromJsonString(FlowSchema));
export function workflowDraft(source: string) {
  return Option.getOrNull(decodeDraft(source));
}
export function workflowRows(nodes: readonly WorkflowNode[]) {
  const rows: WorkflowNode[][] = [];
  const done = new Set<string>();
  while (done.size < nodes.length) {
    const next = nodes.filter((n) => !done.has(n.id) && n.after.every((id) => done.has(id)));
    if (!next.length) break;
    rows.push(next);
    for (const n of next) done.add(n.id);
  }
  return rows;
}
export function workflowParents(nodes: readonly WorkflowNode[], id: string) {
  const blocked = new Set([id]);
  for (const row of workflowRows(nodes)) {
    for (const n of row) if (n.after.some((p) => blocked.has(p))) blocked.add(n.id);
  }
  return nodes.filter((n) => !blocked.has(n.id));
}
export function editWorkflowNodes(
  nodes: readonly WorkflowNode[],
  id: string,
  change: Partial<WorkflowNode> | null,
) {
  const next = nodes.flatMap((n) =>
    n.id !== id ? [n] : change === null ? [] : [{ ...n, ...change }],
  );
  return next.map((n) => {
    const after = n.after.filter((p) => next.some((v) => v.id === p));
    const previous = nodes.find((before) => before.id === n.id);
    const question = next.find(
      (q) =>
        q.kind === "ask" &&
        after.includes(q.id) &&
        (!previous?.after.includes(q.id) ||
          (id === q.id && nodes.find((v) => v.id === q.id)?.kind !== "ask")),
    );
    // A missing or renamed choice must never turn an approval gate into an unconditional edge.
    return { ...n, after, ...(question && !n.when ? { when: firstWorkflowChoice(question) } : {}) };
  });
}

export function firstWorkflowChoice(node: WorkflowNode) {
  return node.kind === "ask" ? { step: node.id, equals: node.choices?.[0] ?? "" } : null;
}

export function brokenWorkflowGate(nodes: readonly WorkflowNode[]) {
  return nodes.find((n) => {
    const gate = n.when;
    return (
      gate &&
      !(
        n.after.includes(gate.step) &&
        nodes.some(
          (p) => p.id === gate.step && p.kind === "ask" && p.choices?.includes(gate.equals),
        )
      )
    );
  });
}

export function sameWorkflow(
  a: WorkflowDraft | null | undefined,
  b: WorkflowDraft | null | undefined,
) {
  return sameData(a, b);
}

export function workflowStepDetail(step: WorkflowStep, locale?: string) {
  if (step.kind !== "sleep" || step.detail === null || step.status === "failed") return step.detail;
  if (step.status === "completed") return null;
  const due = Date.parse(step.detail);
  return Number.isFinite(due)
    ? new Intl.DateTimeFormat(locale, { dateStyle: "short", timeStyle: "medium" }).format(due)
    : step.detail;
}

export type AgentTab = {
  readonly id: string;
  readonly version: number;
  readonly room: boolean;
  readonly access: AgentAccess;
  readonly projectId: string;
  readonly allowed: boolean;
  readonly projectIds: readonly string[];
  readonly flow: WorkflowDraft;
  readonly title: string;
  readonly members: readonly WorkflowNode[];
};

function agentNameKey(name: string) {
  return name.normalize("NFKC").trim().replace(/\s+/gu, " ").toLowerCase();
}

export function agentNameTaken(tabs: readonly AgentTab[], title: string, exceptId?: string) {
  const key = agentNameKey(title);
  return key !== "" && tabs.some((tab) => tab.id !== exceptId && agentNameKey(tab.title) === key);
}

export function matchesAgentTab(tab: AgentTab, query: string) {
  const term = foldSearchText(agentNameKey(query));
  if (!term) return true;
  const matches = (v: string) => foldSearchText(agentNameKey(v)).includes(term);
  return (
    matches(tab.title) ||
    matches(tab.access.description ?? "") ||
    tab.members.some((m) => matches(m.name))
  );
}

export function isAgentTab(name: string) {
  return /^cadre-(agent|room)-[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/iu.test(name);
}

export function agentTabs(
  files: readonly { name: string; source: string; workflows: readonly string[] }[],
  projectId: string,
  projectIds: readonly string[] = [projectId],
): AgentTab[] {
  const tabs = files
    .flatMap(({ name, source, workflows }) => {
      if (!isAgentTab(name)) return [];
      const flow = workflowDraft(source);
      const version = Number(workflows[0]?.split("@")[1]);
      if (
        !flow ||
        !Number.isSafeInteger(version) ||
        (!flow.steps.length && !name.startsWith("cadre-room-")) ||
        flow.steps.some((s) => s.kind !== "agent" || !s.modelSelection)
      )
        return [];
      const access = flow.access ?? projectAccess(flow.projectId);
      const allowed = projectIds.filter(
        (id) => access.allProjects || access.projectIds.includes(id),
      );
      const project =
        allowed.includes(flow.projectId) || name.startsWith("cadre-room-")
          ? flow.projectId
          : (allowed[0] ?? flow.projectId);
      return [
        {
          access,
          projectId: project,
          projectIds: allowed,
          flow,
          allowed: !project || allowed.includes(project),
          id: name,
          version,
          title: flow.title,
          room: name.startsWith("cadre-room-"),
          members: flow.steps,
        },
      ];
    })
    .sort((a, b) => a.version - b.version);
  const people = new Map(tabs.filter((t) => !t.room).map((t) => [t.id, t]));
  return tabs.map((t) => {
    if (!t.room) return t;
    const members = t.members.map((n) => people.get(n.id));
    const allowed =
      members.length > 0 &&
      members.every((m) => m && (!t.projectId || m.projectIds.includes(t.projectId)));
    const grant = (key: MiniApp) =>
      !t.projectId || !allowed || members.some((m) => m?.access[key] === "off")
        ? "off"
        : members.every((m) => m?.access[key] === "write")
          ? "write"
          : "read";
    return {
      ...t,
      members: t.members.map((node, i) => {
        const person = members[i]?.members[0];
        return person
          ? {
              ...node,
              name: person.name,
              prompt: person.prompt,
              modelSelection: person.modelSelection,
            }
          : node;
      }),
      allowed,
      access: { ...t.access, board: grant("board"), notes: grant("notes") },
    };
  });
}

function createAgentTab(
  uuid: string,
  projectId: string,
  title: string,
  role: string,
  model: ModelSelection | null,
  members: readonly AgentTab[],
  access: AgentAccess,
) {
  const label = title.trim();
  const room = members.length > 0;
  const id = (room ? "cadre-room-" : "cadre-agent-") + uuid;
  const bytes = (text: string) => new TextEncoder().encode(text).length;
  if (!label || bytes(label) > 80 || !isAgentTab(id)) return null;
  if (
    room
      ? members.length < 2 ||
        members.length > 6 ||
        members.some((m) => m.room) ||
        new Set(members.map((m) => m.title)).size !== members.length
      : !model || bytes(role) > 4096
  )
    return null;
  const steps: WorkflowNode[] = room
    ? members.map((member, i) => ({
        id: member.id,
        kind: "agent",
        name: member.title,
        prompt: member.members[0]!.prompt,
        modelSelection: member.members[0]!.modelSelection,
        after: members.slice(0, i).map((m) => m.id),
      }))
    : [{ id, kind: "agent", name: label, prompt: role.trim(), modelSelection: model, after: [] }];
  const flow: WorkflowDraft = {
    projectId,
    ...(!room ? { access } : {}),
    title: label,
    trigger: { type: "manual" },
    steps,
  };
  return { name: id, source: JSON.stringify(flow) };
}

export function orderAgentTabs(tabs: readonly AgentTab[], order: readonly string[]): AgentTab[] {
  const positions = new Map(order.map((id, index) => [id, index]));
  return [...tabs].sort(
    (a, b) => (positions.get(a.id) ?? order.length) - (positions.get(b.id) ?? order.length),
  );
}
export function moveAgentTab(tabs: readonly AgentTab[], id: string, toId: string): string[] {
  const ids = tabs.map((t) => t.id);
  const from = ids.indexOf(id),
    to = ids.indexOf(toId);
  if (from >= 0 && to >= 0 && from !== to) {
    ids.splice(from, 1);
    ids.splice(to, 0, id);
  }
  return ids;
}
export function agentTurns(tab: AgentTab, runs: readonly WorkflowRun[]) {
  return runs.filter((run) => run.workflow === tab.id && run.tags?.[0] === tab.projectId);
}

type AgentReplyPlan = {
  options: AgentMessageOptions;
  rounds: number;
  target?: string;
  error?: boolean;
};

// Resolve only explicit requests to a known participant. Discussing an agent is not a handoff.
export function agentReplyPlan(
  tab: AgentTab,
  tabs: readonly AgentTab[],
  message: string,
): AgentReplyPlan {
  const normal = agentNameKey(message);
  const task = /^\/(?:project|프로젝트)(?:\s|$)/iu.test(message.trimStart());
  const text = task ? normal.replace(/^\/\S+\s*/u, "") : normal;
  const options: AgentMessageOptions = task ? { projectTask: true } : {};
  const invalid = { options, rounds: 1, error: true };
  if (task && !tab.projectId) return invalid;
  const direct = (id: string): AgentReplyPlan => {
    const agent = tabs.find((t) => t.id === id && !t.room);
    if (!agent || (tab.projectId && !agent.projectIds.includes(tab.projectId))) return invalid;
    if (agent.id === tab.id) return { options, rounds: 1 };
    if (tab.room && !tab.members.some((m) => m.id === id)) return invalid;
    return {
      target: agent.title,
      rounds: 1,
      options: tab.room
        ? { ...options, recipientId: id }
        : { ...options, askAgentId: id, askAgentVersion: agent.version },
    };
  };
  if (!text) return task ? invalid : { options, rounds: 1 };
  const people = tabs
    .filter((t) => !t.room)
    .map((t) => ({ id: t.id, key: agentNameKey(t.title) }))
    .sort((a, b) => b.key.length - a.key.length);
  const negated =
    /(?:하지\s*(?:마|않)|시키지\s*마|보내지\s*마|묻지\s*마|말고|don't|do not|never ask)/u.test(
      text,
    );
  if (!negated) {
    const mention = text.startsWith("@");
    const ask = /^(?:please )?(?:ask|tell|have|delegate to) /u.exec(text);
    if (mention || ask) {
      const rest = text.slice(ask?.[0].length ?? 1);
      const target = people.find(
        (p) =>
          rest.startsWith(p.key) && /^(?:$|[\s,:，：]|에게|한테)/u.test(rest.slice(p.key.length)),
      );
      if (target) return direct(target.id);
      if (mention && !(tab.room && /^@(?:all|모두)(?:$|[\s,:])/u.test(text))) return invalid;
    }
    const request =
      /(?:요청|부탁|의뢰|전달|위임)(?:을|를)?\s*(?:해(?:줘|주세요|주라|줄래)?|하자|하라고|할래|하세요|바라)(?=$|[\s!?.,])|(?:물어|맡겨|시켜|보내)(?:봐|줘|줄|\s|$)/u;
    if (request.test(text)) {
      const targets = new Set<string>();
      for (const part of text.matchAll(/(?:에게|한테)/gu)) {
        const before = text.slice(0, part.index).trimEnd();
        const after = text.slice(part.index + part[0].length);
        if (!request.test(after) || /^(?:서|받)/u.test(after)) continue;
        const found = people.find(
          (p) =>
            before.endsWith(p.key) &&
            (!before.slice(0, -p.key.length) ||
              /[\s@,.:!?]$/u.test(before.slice(0, -p.key.length))),
        );
        if (found) targets.add(found.id);
        else if (!tab.room || !/(?:모두|다들|전원|너희|너네)$/u.test(before)) return invalid;
      }
      if (targets.size > 1) return invalid;
      for (const id of targets) return direct(id);
    }
  }
  if (!tab.room || tab.members.length < 2) return { options, rounds: 1 };
  if (
    !negated &&
    /의논|논의|토론|토의|상의(?:해|하|를|할|해서)|합의|반론|반박|교차\s*검토|서로.{0,20}(?:검토|의견|대화)|\b(?:discuss|debate|deliberate|consensus)\b/u.test(
      text,
    )
  )
    return { options: { ...options, discussion: true }, rounds: 2 };
  if (
    !negated &&
    /동시에|병렬|각자|독립적|\b(?:parallel|independently|simultaneously)\b/u.test(text)
  )
    options.parallel = true;
  return { options, rounds: 1 };
}

export function agentReplyHint(m: M, tab: AgentTab, plan: AgentReplyPlan, createApp: boolean) {
  if (plan.options.projectTask) {
    return m(msg("Project")) + (plan.target ? " → " + plan.target : "");
  }
  if (plan.target) return "→ " + plan.target;
  if (createApp) return tab.room && tab.members[0] ? "→ " + tab.members[0].name : null;
  if (plan.options.discussion) return m(msg("Discussion"));
  if (plan.options.parallel) return m(msg("In parallel"));
  return tab.projectId ? m(msg("Use /project for project work.")) : null;
}

export function agentSend(
  tab: AgentTab,
  message: string,
  rounds: number,
  requestId: string,
  options: AgentMessageOptions = {},
) {
  const { createWebApp, ...rest } = options;
  const create = createWebApp && !rest.projectTask && !rest.miniApp && !rest.webAppId;
  // A creation request needs one author, even when sent to a group.
  const recipientId = rest.recipientId ?? (create && tab.room ? tab.members[0]?.id : undefined);
  return {
    name: tab.id,
    requestId,
    input: {
      ...rest,
      ...(create ? { createWebApp: true } : {}),
      projectId: tab.projectId,
      version: tab.version,
      message: options.projectTask
        ? message.trim().replace(/^\/(?:project|프로젝트)\s+/iu, "")
        : message.trim(),
      ...(recipientId ? { recipientId, parallel: false } : {}),
      rounds: tab.room && !recipientId ? rounds : 1,
    },
  };
}

export function agentModelLabel(
  node: Pick<WorkflowNode, "modelSelection">,
  providers: readonly ServerProvider[],
) {
  const pick = node.modelSelection;
  if (!pick) return "";
  const provider = providers.find((p) => p.instanceId === pick.instanceId);
  const model = provider?.models.find((m) => m.slug === pick.model);
  const desc = model?.capabilities?.optionDescriptors?.find(isReasoningSelect);
  const effort = desc?.options.find(
    (o) => o.id === pick.options?.find((p) => p.id === desc.id)?.value,
  );
  const providerName =
    provider?.displayName === "localGoogle"
      ? "Antigravity"
      : (provider?.displayName ?? provider?.driver);
  const modelName =
    !model?.name || model.name === pick.model ? formatModelSlugName(pick.model) : model.name;
  return [providerName, modelName, effort?.label].filter(Boolean).join(" · ");
}

export function agentTitle(tab: AgentTab, providers: readonly ServerProvider[]) {
  return tab.members
    .map((m) =>
      [tab.room ? m.name : null, agentModelLabel(m, providers)].filter(Boolean).join(" · "),
    )
    .join(" → ");
}

function agentModelChoices(
  config: ScheduledTaskModelSource | null | undefined,
  project: ProjectId | null,
  model: ModelSelection | null,
) {
  const all = config ? taskModelChoices(config, project) : [];
  const choices = all.map(({ instanceId, model: m }) => ({
    label: [config?.providers.find((p) => p.instanceId === instanceId)?.displayName, m.name]
      .filter(Boolean)
      .join(" · "),
    selection: createModelSelection(instanceId, m.slug),
  }));
  const active = all.find(
    (t) => t.instanceId === model?.instanceId && t.model.slug === model.model,
  );
  const desc = active?.model.capabilities?.optionDescriptors?.find(isReasoningSelect);
  const efforts =
    desc && active
      ? desc.options.map((o) => ({
          label: o.label,
          selection: createModelSelection(active.instanceId, active.model.slug, [
            { id: desc.id, value: o.id },
          ]),
        }))
      : [];
  return { choices, efforts, selected: active ? model : null };
}

// Room order is independent of tab order. The first profile chairs discussions.
export function leaderFirst(ids: readonly string[], leader: string) {
  return ids.includes(leader) ? [leader, ...ids.filter((id) => id !== leader)] : [...ids];
}

export function leaderChoices(tabs: readonly AgentTab[], ids: readonly string[]) {
  return ids.flatMap((id) => {
    const member = tabs.find((t) => t.id === id && !t.room);
    return member ? [[id, member.title] as const] : [];
  });
}

export function saveGroupLeader(tab: AgentTab, leader: string) {
  if (
    !tab.room ||
    !tab.allowed ||
    tab.members[0]?.id === leader ||
    !tab.members.some((m) => m.id === leader)
  )
    return null;
  const ids = leaderFirst(
    tab.members.map((m) => m.id),
    leader,
  );
  const steps = ids.map((id, i) => ({
    ...tab.flow.steps.find((node) => node.id === id)!,
    after: ids.slice(0, i),
  }));
  return {
    name: tab.id,
    expectedVersion: tab.version,
    source: JSON.stringify({ ...tab.flow, steps }),
  };
}

export function removeGroupMember(tab: AgentTab, member: string) {
  if (!tab.room || !tab.members.some((m) => m.id === member)) return null;
  return { name: tab.id, expectedVersion: tab.version, removeMemberId: member, source: "" };
}

export function groupMemberLabel(tab: AgentTab, leader: string) {
  return tab.members
    .map((member, i) => (i === 0 ? `${member.name} (${leader})` : member.name))
    .join(" · ");
}

export function groupPick(ids: string[], id: string) {
  return ids.includes(id) ? ids.filter((i) => i !== id) : ids.length < 6 ? [...ids, id] : ids;
}
export function commonAgentProject(chosen: readonly AgentTab[], fallback: string) {
  const first = chosen[0];
  if (!first) return fallback;
  if (chosen.some((t) => !t.projectId)) return "";
  return [first.projectId, fallback, ...first.projectIds].find((id) =>
    chosen.every((t) => t.projectIds.includes(id)),
  );
}

export function agentDraft(
  tabs: AgentTab[],
  ids: string[],
  room: boolean,
  uuid: string,
  project: string,
  title: string,
  role: string,
  model: ModelSelection | null,
  access = projectAccess(""),
) {
  const chosen = ids.flatMap((id) => tabs.filter((t) => t.id === id && !t.room));
  if (agentNameTaken(tabs, title) || (room && (chosen.length < 2 || chosen.length !== ids.length)))
    return null;
  const shared = room
    ? commonAgentProject(chosen, project)
    : access.allProjects || access.projectIds.length
      ? project
      : "";
  if (shared === undefined) return null;
  return createAgentTab(uuid, shared, title, role, model, room ? chosen : [], access);
}

export type AgentDraftState = {
  tabId: string;
  name: string;
  role: string;
  model: ModelSelection | null;
  ids: string[];
  text: string;
  confirm: boolean;
  picking: boolean;
  options?: AgentMessageOptions;
  access?: AgentAccess;
};
export function initialAgentDraft(tabId = ""): AgentDraftState {
  return {
    tabId,
    name: "",
    role: "",
    model: null,
    ids: [],
    text: "",
    confirm: false,
    picking: false,
  };
}
export function agentPanelState(
  config: ScheduledTaskModelSource | null | undefined,
  project: ProjectId | null,
  files: Parameters<typeof agentTabs>[0],
  runs: readonly WorkflowRun[],
  draft: AgentDraftState,
  id: string,
  projectIds?: readonly string[],
) {
  const tabs = agentTabs(files, project ?? "", projectIds);
  const people = tabs.filter((t) => !t.room && t.allowed);
  const active =
    tabs.find((t) => t.id === draft.tabId) ?? (draft.tabId === "" ? tabs[0] : undefined);
  const room = draft.tabId === "room";
  const turns = active ? agentTurns(active, runs) : [];
  const current = turns.find((r) => !r.endedAt);
  const preferred =
    draft.model ?? scheduledTaskDefaultModel(config ?? null, project ? { id: project } : null);
  const catalog = agentModelChoices(config, project, preferred);
  const save = agentDraft(
    tabs,
    draft.ids,
    room,
    id,
    project ?? "",
    draft.name,
    draft.role,
    catalog.selected,
    draft.access,
  );
  return { tabs, people, active, room, turns, current, catalog, save };
}

export { webMiniAppDocument, readMiniAppSave } from "./webMiniApps.ts";
export type MiniApp = "board" | "notes";
export type AppData = NonNullable<WorkflowDefinitionFiles["miniApps"]>[string];
export type AgentMessageOptions = {
  projectTask?: boolean;
  createWebApp?: boolean;
  discussion?: boolean;
  fresh?: boolean;
  parallel?: boolean;
  recipientId?: string;
  askAgentId?: string;
  askAgentVersion?: number;
  webAppId?: string;
  miniApp?: MiniApp;
  append?: boolean;
  appRevision?: number;
};
export function projectAccess(projectId: string): AgentAccess {
  return {
    allProjects: false,
    projectIds: projectId ? [projectId] : [],
    tools: {},
    board: "off",
    notes: "off",
  };
}
export function saveAgentAccess(
  tab: AgentTab,
  access: AgentAccess,
  profile?: { title: string; role: string; model: ModelSelection },
) {
  const title = profile?.title.trim() ?? tab.title;
  const steps = profile
    ? tab.members.map((m) => ({
        ...m,
        name: title,
        prompt: profile.role.trim(),
        modelSelection: profile.model,
      }))
    : tab.members;
  return {
    name: tab.id,
    expectedVersion: tab.version,
    source: JSON.stringify({
      ...tab.flow,
      projectId:
        access.allProjects || access.projectIds.includes(tab.projectId)
          ? tab.projectId
          : (access.projectIds[0] ?? ""),
      title,
      steps,
      access,
    }),
  };
}
export function saveMiniApp(projectId: string, kind: MiniApp, body: string, revision: number) {
  return { name: "cadre-mini-app", source: "", miniApp: { projectId, kind, body, revision } };
}
export function toggleAgentKey(values: readonly string[], id: string) {
  return values.includes(id) ? values.filter((k) => k !== id) : [...values, id];
}
// Google's Gmail MCP onboarding link. OAuth endpoints and scopes stay fixed on the server.
export const googlePersonalSetupUrl =
  "https://console.cloud.google.com/auth/overview/personal?apis=ws%2Cwsmcp%2Ctasksmcp&clientType=desktop&isAgent=true";

const decodeDesktopClient = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      installed: Schema.Struct({ client_id: Schema.String, client_secret: Schema.String }),
    }),
  ),
);

export const emptyGoogleClient = { clientId: "", clientSecret: "" };

export async function readGoogleDesktopClient(file: {
  readonly size: number;
  readonly text: () => Promise<string | undefined>;
}) {
  if (!Number.isSafeInteger(file.size) || file.size < 1 || file.size > 65536) return null;
  const json = await file.text();
  if (!json || json.length > 65536) return null;
  const decoded = decodeDesktopClient(json.trim());
  if (Option.isNone(decoded)) return null;
  const { client_id: clientId, client_secret: clientSecret } = decoded.value.installed;
  if (
    clientId.length > 512 ||
    !/^[A-Za-z0-9_-]+\.apps\.googleusercontent\.com$/.test(clientId) ||
    !/^[A-Za-z0-9_-]{1,512}$/.test(clientSecret)
  )
    return null;
  return { clientId, clientSecret };
}

export function connectorRequest(
  c: import("@t3tools/contracts").BuiltinConnector,
  clientId = "",
  clientSecret = "",
) {
  return {
    action: "configureConnector" as const,
    id: c.id,
    digest: c.digest,
    enabled: !c.enabled,
    consent: !c.enabled,
    ...(!c.enabled && c.auth === "google"
      ? {
          clientId: clientId.trim(),
          ...(clientSecret.trim() ? { clientSecret: clientSecret.trim() } : {}),
        }
      : {}),
  };
}

export function connectorLabels(m: M) {
  return {
    title: m(msg("Connectors")),
    help: m(
      msg("Built into Cadre. Connect once for all agents. Manage access in each agent’s settings."),
    ),
    review: m(
      msg(
        "Agents can use this service in personal and group chats. Group members can see their replies.",
      ),
    ),
    off: m(msg("Not connected")),
    ready: m(msg("Connected")),
    required: m(msg("Sign-in required")),
    connect: m(msg("Connect")),
    disconnect: m(msg("Disconnect")),
    remove: m(msg("Disconnect this service for all agents?")),
    google: m(msg("Use a Google desktop OAuth client. Cadre requests read-only Gmail access.")),
    setup: m(msg("Open Google personal setup")),
    setupHint: m(
      msg("Select Desktop app, enable the AI agent option, then download the JSON file."),
    ),
    importJson: m(msg("Import JSON file")),
    replaceJson: m(msg("Choose another file")),
    imported: m(msg("Client loaded. Connect, then sign in with the same Google account.")),
    invalidJson: m(msg("Choose the desktop client JSON file downloaded from Google.")),
    manual: m(msg("Enter manually")),
    useFile: m(msg("Use a JSON file")),
    openError: m(msg("Unable to open link.")),
    id: m(msg("Client ID")),
    secret: m(msg("Client secret")),
    explain: (c: import("@t3tools/contracts").BuiltinConnector) => {
      switch (c.id) {
        case "gmail":
          return m(msg("Search and read email, conversations and labels."));
        case "notion":
          return m(msg("Search pages and databases. Changes require approval."));
        case "microsoft-learn":
          return m(msg("Find Microsoft documentation and code samples."));
        default:
          return c.description;
      }
    },
  };
}

export function agentTransferNotice(m: M, transfer: NonNullable<WorkflowRun["agentTransfer"]>) {
  const labels = transfer.targets.join(" · ");
  switch (transfer.status) {
    case "sent":
      return m(msg("Sent to thread")) + " · " + labels;
    case "choose":
      return [m(msg("Which thread? Reply with the project and thread name.")), labels]
        .filter(Boolean)
        .join(" ");
    case "empty":
      return m(msg("There is no previous reply to send."));
    case "unavailable":
      return m(msg("Not sent. Check thread availability and project access."));
  }
}

export function agentConnectorChoices(access: AgentAccess, library: ExtensionReply | undefined) {
  const excluded = access.disabledConnectors ?? [];
  return (library?.connectors ?? [])
    .filter((c) => c.enabled)
    .map((c) => ({
      ...c,
      included: !excluded.includes(c.id),
      toggle: () => ({ ...access, disabledConnectors: toggleAgentKey(excluded, c.id) }),
    }));
}
export function agentToolPrompts(
  questions: readonly WorkflowQuestion[],
  runId: string | undefined,
) {
  return questions.flatMap((q) => {
    if (q.runId !== runId || (q.kind !== "mcp-sign-in" && q.kind !== "mcp-approval")) return [];
    const server = text(field(q.request, "server"));
    if (!server) return [];
    const view = readWorkflowQuestion(q);
    return [
      {
        server,
        agent: text(field(q.request, "agent")),
        signIn: q.kind === "mcp-sign-in",
        name: q.name,
        runId: q.runId,
        title: view.title,
        body: view.body,
      },
    ];
  });
}
export function agentAccessLabels(m: M) {
  return {
    settings: m(msg("Agent settings")),
    leader: m(msg("Group leader")),
    members: m(msg("Group members")),
    kick: m(msg("Remove from group")),
    kickHint: m(
      msg(
        "Remove this agent from this group only? Past messages stay. If the leader leaves, the next member takes over.",
      ),
    ),
    leaderHint: m(msg("The leader assigns questions and wraps up the discussion.")),
    removeAgent: m(
      msg(
        "Delete this agent from all groups? Messages stay. If this agent leads a group, the next member takes over.",
      ),
    ),
    emptyGroup: m(msg("No members left. This chat is read-only.")),
    projects: m(msg("Project access")),
    all: m(msg("All projects")),
    some: m(msg("Selected projects")),
    tools: m(msg("Connectors")),
    automaticHint: m(
      msg(
        "These connectors are available to this agent in personal and group chats. Project threads use their own tools.",
      ),
    ),
    manageTools: m(msg("Manage connectors")),
    resetTools: m(msg("Enable all connectors")),
    toolEmpty: m(msg("No connectors enabled. Connect a service in Tools.")),
    allow: m(msg("Allow once")),
    decline: m(msg("Decline")),
    signIn: m(msg("Sign in")),
    signInHint: m(msg("Sign in to continue this request.")),
    mini: m(msg("Mini apps")),
    board: m(msg("Release board")),
    notes: m(msg("Meeting notes")),
    off: m(msg("Blocked")),
    read: m(msg("Read")),
    write: m(msg("Edit")),
    attach: m(msg("Include in message")),
    append: m(msg("Add reply to mini app")),
    denied: m(msg("Choose an allowed project or change agent settings.")),
    fresh: m(msg("New thread")),
    resume: m(msg("Continue conversation")),
    scope: m(msg("This includes future projects in this environment.")),
    updated: m(msg("Changes apply to new tasks. Previous threads stay in their projects.")),
  };
}
export function boardRows(body: string) {
  return body
    .split("\n")
    .map((line, index) => ({
      index,
      checked: line.startsWith("- [x] "),
      title: line.replace(/^- \[[ x]\] /u, ""),
    }))
    .filter((row) => row.title.trim());
}
export function toggleBoardItem(body: string, index: number) {
  const rows = body.split("\n");
  const row = boardRows(body).find((r) => r.index === index);
  if (row) rows[index] = (row.checked ? "- [ ] " : "- [x] ") + row.title;
  return rows.join("\n");
}
