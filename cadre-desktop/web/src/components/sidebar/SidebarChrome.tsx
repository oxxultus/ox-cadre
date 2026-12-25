import { ProfileAvatar } from "../ProfileForm";
import { useLocalProfile } from "../../hooks/useLocalProfile";
import {
  LaptopIcon,
  ArrowLeftIcon,
  ArrowRightIcon,
  ChartNoAxesColumnIcon,
  SettingsIcon,
} from "lucide-react";
import { T, useGT } from "gt-react";
import { memo } from "react";
import { Link, useLocation, useRouter } from "@tanstack/react-router";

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
import {
  useIssuesSupported,
  usePullRequestsSupported,
  usePrimaryEnvironment,
} from "../../state/environments";
import { CadreWordmark } from "../CadreMark";
import {
  resolveEnvironmentIdentificationPillLabel,
  resolveSidebarStageBackdropVariant,
  SidebarStageBackdrop,
  useEnvironmentStageLabel,
} from "../SidebarStageBackdrop";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import {
  SidebarFooter,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarTrigger,
  useSidebarMobile,
} from "../ui/sidebar";
import { readPullRequestListPreferences } from "../pullRequest/pullRequestListPreferences";
import { readIssueListPreferences } from "../issue/issueListPreferences";
import { IssueGlyph } from "../issue/issuePresentation";
import { isSidebarUtilityPage, useNavigateToMainApp } from "./mainAppLocation";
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
      <div className="relative z-10 flex h-8 min-w-0 flex-1 flex-wrap content-start items-center gap-x-2 overflow-hidden py-0.5">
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
      <div className="ml-[var(--workspace-titlebar-content-left)] flex gap-1">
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
  const Icon = direction === "back" ? ArrowLeftIcon : ArrowRightIcon;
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
          variant={onBackdrop ? "media-navigation" : "ghost"}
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
      <Icon className="size-3.5" />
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

export function SidebarProfile() {
  const gt = useGT();
  const hasMcpFailures = useAtomValue(hasMcpFailuresAtom);
  const { isMobile, setOpenMobile } = useSidebarMobile();
  const [profile] = useLocalProfile();
  const close = () => {
    if (isMobile) setOpenMobile(false);
  };
  return (
    <div className="flex min-h-12 items-center gap-1">
      <Link
        to="/settings/profile"
        onClick={close}
        className="flex h-11 min-w-0 flex-1 items-center gap-2.5 rounded-lg px-2 text-sm hover:bg-sidebar-row-hover"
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
            aria-label={gt`Settings`}
            onClick={close}
            className="relative grid size-8 shrink-0 place-items-center rounded-lg text-muted-foreground hover:bg-sidebar-row-hover hover:text-foreground"
          >
            <SettingsIcon className="size-4" />
            {hasMcpFailures ? (
              <span className="absolute end-1 bottom-1 size-1.5 rounded-full bg-warning ring-1 ring-sidebar" />
            ) : null}
          </Link>
        }
      />
      <SidebarMenu className="w-auto shrink-0 flex-row items-center">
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
  const device = usePrimaryEnvironment();
  const connected = device?.connection.phase === "connected";
  const [hidden] = useHiddenNavigationEntries();
  const closeMobile = () => {
    if (isMobile) setOpenMobile(false);
  };
  const rowClass =
    "flex h-9 items-center gap-3 rounded-lg px-3 text-sm font-medium hover:bg-sidebar-row-hover";
  return (
    <>
      {!hidden.includes("usage") ? (
        <Link to="/usage" onClick={closeMobile} className={rowClass}>
          <ChartNoAxesColumnIcon className="size-4" />
          {gt`Usage`}
        </Link>
      ) : null}
      <Link
        to="/settings/devices"
        onClick={closeMobile}
        className={rowClass}
        aria-description={device?.label}
      >
        <LaptopIcon className="size-4" />
        {gt`Devices`}
        {device ? (
          <span
            aria-label={connected ? gt`Connected` : gt`Disconnected`}
            role="img"
            className={cn(
              "ms-auto size-1.5 shrink-0 rounded-full",
              connected ? "bg-success" : "bg-muted-foreground",
            )}
          />
        ) : null}
      </Link>
      {supported && !hidden.includes("pullRequests") ? (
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
      {issuesSupported && !hidden.includes("issues") ? (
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
    </>
  );
}

const SidebarUtilityMenu = memo(function SidebarUtilityMenu() {
  const navigateToMainApp = useNavigateToMainApp();
  const { isMobile, setOpenMobile } = useSidebarMobile();
  const isOnUtilityPage = useLocation({
    select: (location) => isSidebarUtilityPage(location.pathname),
  });
  const handleBackClick = () => {
    if (isMobile) setOpenMobile(false);
    void navigateToMainApp();
  };

  return (
    <SidebarMenu className="flex-row items-center empty:hidden">
      {isOnUtilityPage ? (
        <SidebarMenuItem className="min-w-0 flex-1">
          <SidebarMenuButton onClick={handleBackClick}>
            <ArrowLeftIcon />
            <span>
              <T>Back</T>
            </span>
          </SidebarMenuButton>
        </SidebarMenuItem>
      ) : null}
      <SidebarThreadUndoNotice />
      <SidebarHostPressureWarning />
    </SidebarMenu>
  );
});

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
          <SidebarUtilityMenu />
          <SidebarProfile />
        </div>
      </div>
    </SidebarFooter>
  );
});
