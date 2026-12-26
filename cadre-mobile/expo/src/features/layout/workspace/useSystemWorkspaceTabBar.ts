import { isDuoDevice } from "../../../lib/device-type";
import { Platform } from "react-native";
import { NATIVE_LIQUID_GLASS_SUPPORTED } from "../../../native/native-glass";
import { useAdaptiveWorkspaceLayout } from "../adaptive-workspace-context";
import { useDeviceType, useNativeLayoutMetrics } from "../../../native/native-layout-metrics";
import { useWorkspaceTabControls, useWorkspaceTabsSelector } from "./WorkspaceTabsContext";
import { workspaceUsesColumns } from "./workspace-tabs-state";

function useWorkspacePage() {
  const settingsOpen = useWorkspaceTabControls()?.settingsOpen ?? false;
  return (
    useWorkspaceTabsSelector((state) => !workspaceUsesColumns(state.selectedTab, settingsOpen)) ===
    true
  );
}

export function useSidebarWorkspaceTabs(): "picker" | "toolbar" | null {
  const { layout } = useAdaptiveWorkspaceLayout();
  const deviceType = useDeviceType();
  const metrics = useNativeLayoutMetrics();
  const page = useWorkspacePage();
  if (Platform.OS !== "ios" || !layout.usesSplitView || page) return null;
  if (deviceType === "pad") return null;
  // Portrait Duo has no system rail; keep its tabs in the sidebar like iPad.
  if (deviceType === "duo-unfolded" && (metrics?.verticalBarEdge ?? "none") === "none")
    return "picker";
  return (metrics?.verticalBarEdge ?? "none") === "none" ? "toolbar" : null;
}

export function useCompactWorkspaceTabs() {
  const { layout } = useAdaptiveWorkspaceLayout();
  const deviceType = useDeviceType();
  // The phone dock sits below the floating compose button.
  return (
    Platform.OS === "ios" &&
    deviceType !== "pad" &&
    !layout.usesSplitView &&
    !isDuoDevice(deviceType)
  );
}

/** The phone dock owns compose. iPad uses a floating native control on iOS 26+. */
export function useFloatingWorkspaceTabs() {
  const { layout } = useAdaptiveWorkspaceLayout();
  const deviceType = useDeviceType();
  const compactTabs = useCompactWorkspaceTabs();
  return (
    compactTabs || (NATIVE_LIQUID_GLASS_SUPPORTED && deviceType === "pad" && !layout.usesSplitView)
  );
}

export function useSystemWorkspaceTabBar() {
  const deviceType = useDeviceType();
  const { layout } = useAdaptiveWorkspaceLayout();
  const sidebarTabs = useSidebarWorkspaceTabs();
  const compactTabs = useCompactWorkspaceTabs();
  return (
    Platform.OS === "ios" &&
    deviceType !== "pad" &&
    layout.variant !== "medium" &&
    sidebarTabs === null &&
    !compactTabs
  );
}
