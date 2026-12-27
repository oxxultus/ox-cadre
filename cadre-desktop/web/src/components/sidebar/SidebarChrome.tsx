import { ProfileAvatar } from "../ProfileForm";
import { useLocalProfile } from "../../hooks/useLocalProfile";
import {
  WorkflowIcon,
  UsersRound,
  BlocksIcon,
  ChevronDownIcon,
  ChevronUpIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  ChartNoAxesColumnIcon,
  SettingsIcon,
} from "lucide-react";
import { useGT } from "gt-react";
import { memo } from "react";
import { Link, useRouter } from "@tanstack/react-router";

import { useAtomValue } from "@effect/atom-react";
import { useEnvironmentIdentificationMode } from "../../hooks/useSettings";
import { useHiddenNavigationEntries } from "../../hooks/useHiddenNavigationEntries";
import { isHomeDraftOpen } from "../../homeDraft";
import { shortcutLabelForCommand } from "../../keybindings";
import {
  navigateHistory,
  useCanNavigateHistory,
  type HistoryDirection,
} from "../../navigationHistory";
import { hasMcpFailuresAtom } from "../../state/presentation";
import { primaryServerKeybindingsAtom } from "../../state/server";
import { cn } from "../../lib/utils";
import { useIssuesSupported, usePullRequestsSupported } from "../../state/environments";
import { CadreWordmark } from "../CadreMark";
import {
  resolveEnvironmentIdentificationPillLabel,
  resolveSidebarStageBackdropVariant,
  SidebarStageBackdrop,
  useEnvironmentStageLabel,
} from "../SidebarStageBackdrop";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { SidebarFooter, SidebarMenu, SidebarTrigger, useSidebarMobile } from "../ui/sidebar";
import { readPullRequestListPreferences } from "../pullRequest/pullRequestListPreferences";
import { readIssueListPreferences } from "../issue/issueListPreferences";
import { IssueGlyph } from "../issue/issuePresentation";
import * as Schema from "effect/Schema";
import { useLocalStorage } from "../../hooks/useLocalStorage";
import { SidebarThreadUndoNotice } from "./SidebarThreadUndoNotice";
import { SidebarHostPressureWarning } from "./SidebarHostPressureWarning";
import { SidebarProviderUpdatePill } from "./SidebarProviderUpdatePill";
import { SidebarUpdateArchitectureWarning, SidebarUpdatePill } from "./SidebarUpdatePill";
import { PullRequestGlyph } from "~/components/pullRequest/pullRequestIcons";
import { observeResize } from "~/lib/observeResize";
import { SharedTooltipTrigger } from "../ui/shared-tooltip";

export const SidebarChromeHeader = memo(function SidebarChromeHeader({
  isElectron,
}: {
  isElectron: boolean;
}) {
  const stageLabel = useEnvironmentStageLabel();
  const environmentIdentificationMode = useEnvironmentIdentificationMode();
  const gt = useGT();
  const backdropVariant = resolveSidebarStageBackdropVariant(
    stageLabel,
    environmentIdentificationMode,
  );
  const pillLabel =
    environmentIdentificationMode === "pill"
      ? resolveEnvironmentIdentificationPillLabel(stageLabel)
      : null;

  return (
    <div
      className={cn(
        "relative flex h-[var(--workspace-topbar-height)] shrink-0 flex-row items-center gap-2 pr-3",
        isElectron && "drag-region",
      )}
    >
      {backdropVariant ? <SidebarStageBackdrop variant={backdropVariant} /> : null}
      <div className="relative top-[calc(var(--workspace-controls-top)-env(safe-area-inset-top))] z-10 ml-[calc(var(--workspace-controls-left)-env(safe-area-inset-left))] flex shrink-0 items-center md:hidden">
        <SidebarTrigger
          variant={backdropVariant ? "media-navigation" : "ghost"}
          className="relative top-auto translate-y-0"
          aria-label={gt`Toggle main sidebar`}
        />
      </div>
      <div className="relative z-10 flex h-8 min-w-0 flex-1 flex-wrap content-start items-center gap-x-2 overflow-hidden py-0.5 md:ms-[calc(var(--workspace-controls-left)+var(--workspace-titlebar-control-size))] md:me-16">
        {pillLabel ? (
          <div className="ml-1 flex h-7 items-center">
            <Badge data-environment-identification="pill" size="sm" variant="secondary">
              {pillLabel}
            </Badge>
          </div>
        ) : null}
      </div>
    </div>
  );
});

export function SidebarBrandWidthProbe({
  isElectron,
  onWidthChange,
}: {
  isElectron: boolean;
  onWidthChange: (width: number) => void;
}) {
  const observeWidth = (probe: HTMLDivElement) => {
    return observeResize(probe, ([entry]) => {
      if (entry) onWidthChange(entry.borderBoxSize[0]?.inlineSize ?? probe.offsetWidth);
    });
  };

  return (
    <div
      aria-hidden="true"
      className="pointer-events-none invisible fixed top-0 left-0 flex w-max border-r border-transparent pr-3"
      ref={observeWidth}
    >
      <div className="ml-[calc(var(--workspace-controls-left)+var(--workspace-titlebar-control-size))] flex gap-1">
        <CadreWordmark />
        {isElectron ? <div className="w-[var(--workspace-titlebar-control-size)]" /> : null}
      </div>
    </div>
  );
}

export function HistoryNavigationButton({
  direction,
  onBackdrop,
}: {
  direction: HistoryDirection;
  onBackdrop: boolean;
}) {
  const keybindings = useAtomValue(primaryServerKeybindingsAtom);
  const enabled = useCanNavigateHistory(direction);
  const gt = useGT();
  const label = direction === "back" ? gt`Go back` : gt`Go forward`;
  const shortcutLabel = shortcutLabelForCommand(
    keybindings,
    direction === "back" ? "navigation.back" : "navigation.forward",
  );
  const Icon = direction === "back" ? ChevronLeftIcon : ChevronRightIcon;
  return (
    <SharedTooltipTrigger
      render={
        <Button
          aria-label={label}
          className={cn(
            "[-webkit-app-region:no-drag]",
            onBackdrop && "relative top-auto translate-y-0",
          )}
          disabled={!enabled}
          onClick={() => navigateHistory(direction)}
          size="icon-sm"
          variant={onBackdrop ? "media-navigation" : "ghost-muted"}
        />
      }
      label={
        <>
          {label}
          {shortcutLabel ? ` (${shortcutLabel})` : ""}
        </>
      }
      side="bottom"
    >
      <Icon className="size-4" />
    </SharedTooltipTrigger>
  );
}

export function SidebarBrand() {
  const gt = useGT();
  const router = useRouter();
  return (
    <Link
      aria-label={gt`Cadre home`}
      className="flex h-8 min-w-0 items-center rounded-lg px-2 font-semibold text-sidebar-foreground hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
      onClick={(event) => {
        // Modified clicks open another tab or window.
        if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
        // Home would replace itself with this same draft, leaving a duplicate Back stop.
        if (isHomeDraftOpen(router)) event.preventDefault();
      }}
      to="/"
    >
      <CadreWordmark />
    </Link>
  );
}

function SidebarProfile() {
  const gt = useGT();
  const hasMcpFailures = useAtomValue(hasMcpFailuresAtom);
  const { isMobile, setOpenMobile } = useSidebarMobile();
  const [profile] = useLocalProfile();
  const close = () => {
    if (isMobile) setOpenMobile(false);
  };
  return (
    <div className="group/footer flex min-h-12 items-center gap-1">
      <div
        data-sidebar-account=""
        className="group/account relative flex min-w-0 flex-1 items-center rounded-xl bg-sidebar-row-hover/50 pe-1.5 transition-colors hover:bg-sidebar-row-hover has-[:focus-visible]:bg-sidebar-row-hover motion-reduce:transition-none"
      >
        <Link
          to="/settings/profile"
          onClick={close}
          className="flex h-11 min-w-0 flex-1 items-center gap-2.5 rounded-xl px-2 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
        >
          <span className="size-7 shrink-0">
            <ProfileAvatar profile={profile} />
          </span>
          <span dir="auto" className="min-w-0 truncate">
            {profile.name || profile.username || gt`My profile`}
          </span>
        </Link>
        <SharedTooltipTrigger
          label={gt`Settings`}
          render={
            <Link
              to="/settings"
              activeOptions={{ exact: true }}
              aria-label={gt`Settings`}
              onClick={close}
              className="pointer-events-none grid size-8 shrink-0 place-items-center rounded-lg text-muted-foreground opacity-0 transition-[color,opacity] duration-150 outline-none group-has-[[data-sidebar-update]]/footer:pointer-events-auto group-has-[[data-sidebar-update]]/footer:opacity-100 group-hover/account:pointer-events-auto group-hover/account:opacity-100 group-has-[:focus-visible]/account:pointer-events-auto group-has-[:focus-visible]/account:opacity-100 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset motion-reduce:transition-none pointer-coarse:pointer-events-auto pointer-coarse:opacity-100 [@media(hover:none)]:pointer-events-auto [@media(hover:none)]:opacity-100"
            >
              <SettingsIcon className="size-4" />
            </Link>
          }
        />
        {hasMcpFailures ? (
          <span className="pointer-events-none absolute end-2.5 bottom-2.5 size-1.5 rounded-full bg-warning ring-1 ring-sidebar" />
        ) : null}
      </div>
      <SidebarMenu className="w-auto shrink-0 flex-row items-center empty:hidden">
        <SidebarUpdatePill />
      </SidebarMenu>
    </div>
  );
}

export function SidebarQuickLinks() {
  const gt = useGT();
  const { isMobile, setOpenMobile } = useSidebarMobile();
  const supported = usePullRequestsSupported();
  const issuesSupported = useIssuesSupported();
  const [hidden] = useHiddenNavigationEntries();
  const [expanded, setExpanded] = useLocalStorage("cadre.sidebar.moreTools", false, Schema.Boolean);
  const showPullRequests = supported && !hidden.includes("pullRequests");
  const showIssues = issuesSupported && !hidden.includes("issues");
  const closeMobile = () => {
    if (isMobile) setOpenMobile(false);
  };
  const rowClass =
    "flex h-9 items-center gap-3 rounded-lg px-3 text-sm font-medium hover:bg-sidebar-row-hover aria-[current=page]:bg-sidebar-row-hover";
  return (
    <>
      <Link to="/agents" onClick={closeMobile} className={rowClass}>
        <UsersRound className="size-4" />
        {gt`Agents`}
      </Link>
      {!hidden.includes("usage") ? (
        <Link to="/usage" onClick={closeMobile} className={rowClass}>
          <ChartNoAxesColumnIcon className="size-4" />
          {gt`Usage`}
        </Link>
      ) : null}
      <Link to="/extensions" onClick={closeMobile} className={rowClass}>
        <BlocksIcon className="size-4" />
        {gt`Tools`}
      </Link>
      <Link to="/workflows" onClick={closeMobile} className={rowClass}>
        <WorkflowIcon className="size-4" />
        {gt`Workflows`}
      </Link>
      {expanded && showPullRequests ? (
        <Link
          to="/pull-requests"
          search={readPullRequestListPreferences()}
          onClick={closeMobile}
          className={rowClass}
        >
          <PullRequestGlyph.pullRequest className="size-4" />
          {gt`Pull requests`}
        </Link>
      ) : null}
      {expanded && showIssues ? (
        <Link
          to="/issues"
          search={readIssueListPreferences()}
          onClick={closeMobile}
          className={rowClass}
        >
          <IssueGlyph.issue className="size-4" />
          {gt({ context: "sidebar link to the list of issues" })`Issues`}
        </Link>
      ) : null}
      {(showPullRequests || showIssues) && (
        <button
          type="button"
          className={cn(rowClass, "cursor-pointer")}
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
        >
          {expanded ? <ChevronUpIcon className="size-4" /> : <ChevronDownIcon className="size-4" />}
          {expanded ? gt`Collapse tools` : gt`More tools`}
        </button>
      )}
    </>
  );
}

export const SidebarChromeFooter = memo(function SidebarChromeFooter({
  isElectron,
}: {
  isElectron: boolean;
}) {
  return (
    <SidebarFooter className="@container">
      <div className="-mb-1 flex flex-col gap-2 empty:hidden">
        <SidebarProviderUpdatePill />
        <SidebarUpdateArchitectureWarning />
      </div>
      <div className={cn(isElectron && "drag-region")}>
        <div className="flex flex-col gap-1 [-webkit-app-region:no-drag]">
          <SidebarMenu className="flex-row items-center empty:hidden">
            <SidebarThreadUndoNotice />
            <SidebarHostPressureWarning />
          </SidebarMenu>
          <SidebarProfile />
        </div>
      </div>
    </SidebarFooter>
  );
});
