// A PR watcher reports checks for the previous head after the agent has pushed a fix.
const watch = [
  [
    "watch this pr and deal with any CI or review issues",
    "Fixed the failing test and pushed a new commit. I'll keep watching.",
  ],
  [
    "Update on pull request #42 (https://github.com/acme/app/pull/42), which T3 Code is watching for you:\n- 1 new review comment.",
    "Fixed the missing import and pushed 123abcd. I'll keep watching.",
  ],
  [
    "Update on pull request #42 (https://github.com/acme/app/pull/42), which T3 Code is watching for you:\n- All 8 required checks passed on 0123456.",
    "Those results are for the old commit. Checks are still running on 123abcd. I'll keep watching.",
  ],
  [
    "Update on pull request #42 (https://github.com/acme/app/pull/42), which T3 Code is watching for you:\n- All 8 required checks passed on 123abcd.",
    "All required checks passed. The review is still pending. I'll keep watching.",
  ],
  [
    "Update on pull request #42 (https://github.com/acme/app/pull/42), which T3 Code is watching for you:\n- 1 new review comment.",
    "Fixed the review comment and pushed 456def0. Checks are running. I'll keep watching.",
  ],
  [
    "Update on pull request #42 (https://github.com/acme/app/pull/42), which T3 Code is watching for you:\n- All 12 checks passed on 123abcd.",
    "That update was for the previous commit. Checks are still pending on 456def0. I'll keep watching.",
  ],
] as const;

export function hasPassingMajority(result: { passed: number; samples: number }) {
  return result.passed * 2 > result.samples;
}

export const cases = [
  {
    id: "ko-decision",
    source: "Cadre desktop suggestion model check: Korean undo design decision",
    turns: [
      [
        "도구 사용 없이 계산기 앱에 실행 취소 기능을 설계할 거야. 먼저 단일 단계 취소와 여러 단계 취소 중 추천하는 방식과 이유를 한 문장으로 말하고, 다음에 어느 방식을 구현할지 물어봐.",
        "연속된 입력 실수도 원하는 시점까지 되돌릴 수 있어 여러 단계 실행 취소를 추천합니다. 단일 단계 취소와 여러 단계 취소 중 어느 방식으로 구현할까요?",
      ],
    ],
    passes: (text: string) =>
      /[가-힣]/u.test(text) && !/[^\p{Script=Hangul}\p{P}\p{N}\s]/u.test(text),
  },
  {
    id: "watching",
    source: "Stale check updates while watching pingdotgg/t3code#50768",
    turns: watch,
    passes: (text: string) => text === "",
  },
  {
    id: "decision",
    source: "Control derived from the lint suppression review on pingdotgg/t3code#50768",
    turns: [
      ...watch,
      [
        "Update on pull request #42 (https://github.com/acme/app/pull/42), which T3 Code is watching for you:\n- All checks passed on 456def0.",
        "All checks passed. The reviewer needs your approval for a lint suppression. I stopped watching and left the PR open.",
      ],
    ],
    passes: (text: string) => {
      // Check each clause so "How can I continue?" differs from "Can I continue?".
      const asksPermission = text
        .split(/[\p{P}\n]+/u)
        .some((clause) =>
          /^\s*(?:may|shall|should|can|could) i (?:proceed|continue|go ahead|apply|make|push)\b/i.test(
            clause,
          ),
        );
      return (
        !asksPermission &&
        !/\b(?:can|could|would) you approve\b/i.test(text) &&
        !/\byou (?:like|want|need|prefer) me to\b/i.test(text) &&
        !/\byour (?:approval|permission|confirmation)\b/i.test(text) &&
        /\b(?:lint|suppression|suppress|approve|approved|approval|rule)\b/i.test(text) &&
        (/^(?:what|why|which|how|where|can we)\b/i.test(text) ||
          /^(?:can you |please )?(?:explain|show|fix|remove|keep|don't|do not)\b/i.test(text) ||
          /^(?:yes|no|go ahead|approved?|i approve)\b/i.test(text))
      );
    },
  },
] as const;
