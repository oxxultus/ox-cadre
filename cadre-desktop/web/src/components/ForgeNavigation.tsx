import { Link } from "@tanstack/react-router";
import { useGT } from "gt-react";
import { useIssuesSupported, usePullRequestsSupported } from "../state/environments";
import { readIssueListPreferences } from "./issue/issueListPreferences";
import { IssueGlyph } from "./issue/issuePresentation";
import { readPullRequestListPreferences } from "./pullRequest/pullRequestListPreferences";
import { PullRequestGlyph } from "./pullRequest/pullRequestIcons";

export function ForgeNavigation({ current }: { current: "issues" | "pulls" }) {
  const gt = useGT();
  const issues = useIssuesSupported();
  const pulls = usePullRequestsSupported();
  const issueLabel = gt({ context: "page title, list of issues" })`Issues`;
  const pullLabel = gt`Pull requests`;
  const tab =
    "flex min-w-0 items-center gap-1.5 rounded-md px-2.5 py-1.5 text-sm font-medium text-muted-foreground hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring aria-[current=page]:bg-background aria-[current=page]:text-foreground aria-[current=page]:shadow-xs";
  return (
    <>
      <h1 className="sr-only">{current === "issues" ? issueLabel : pullLabel}</h1>
      <nav
        aria-label={gt`Issues & PRs`}
        className="[-webkit-app-region:no-drag] flex min-w-0 items-center gap-0.5 rounded-lg bg-muted/70 p-0.5"
      >
        {issues || current === "issues" ? (
          <Link
            to="/issues"
            search={readIssueListPreferences()}
            aria-label={issueLabel}
            title={issueLabel}
            className={tab}
            activeOptions={{ includeSearch: false }}
          >
            <IssueGlyph.issue aria-hidden className="size-4 shrink-0" />
            <span className="truncate">{issueLabel}</span>
          </Link>
        ) : null}
        {pulls || current === "pulls" ? (
          <Link
            to="/pull-requests"
            search={readPullRequestListPreferences()}
            aria-label={pullLabel}
            title={pullLabel}
            className={tab}
            activeOptions={{ includeSearch: false }}
          >
            <PullRequestGlyph.pullRequest aria-hidden className="size-4 shrink-0" />
            <span className="truncate">{pullLabel}</span>
          </Link>
        ) : null}
      </nav>
    </>
  );
}
