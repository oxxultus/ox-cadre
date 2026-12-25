import { assert, describe } from "@effect/vitest";

import { createOxlintRuleHarness } from "../test/utils.ts";

const reports = (output: string) =>
  output.match(/t3code\(no-unreasoned-state-sync\)/g)?.length ?? 0;
const lint = (filename: string) =>
  createOxlintRuleHarness("t3code/no-unreasoned-state-sync", { filename });

const component = lint("cadre-desktop/web/src/Panel.tsx");

describe("t3code/no-unreasoned-state-sync", () => {
  component.invalid(
    "reports every effect hook, including member calls",
    `import React, { useEffect } from "react";
export function Panel() {
  useEffect(() => {}, []);
  React.useLayoutEffect(() => {});
  React.useInsertionEffect(() => {});
  return null;
}
`,
    (output) => assert.strictEqual(reports(output), 3),
  );

  component.valid(
    "ignores comments, strings and lookalike names",
    `// useEffect(() => {}) in a comment
/* React.useLayoutEffect(() => {}) */
const label = "useEffect(() => {})";
const pipeline = Effect.matchCauseEffect(effect, {});
const alias = useEffect;
`,
  );

  for (const filename of [
    "cadre-desktop/web/src/Panel.test.tsx",
    "cadre-desktop/web/src/Panel.spec.tsx",
    "cadre-desktop/web/tests/Panel.tsx",
  ]) {
    lint(filename).valid(
      `skips ${filename}`,
      `export function Panel() { useEffect(() => {}); return null; }`,
    );
  }
});
