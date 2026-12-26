import { useSavedRemoteConnections } from "../../../state/use-remote-environment-registry";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { Pressable } from "react-native";
import { AppText } from "../../../components/ui/AppText";
import { SymbolView } from "../../../components/ui/AppSymbol";
import { useCadrePanel } from "../../../components/ui/useCadreSurface";
import { useCompactWorkspaceTabs } from "./useSystemWorkspaceTabBar";
import { NAVIGATION_TAB_ICONS } from "./navigation-tabs";
import { selectedNavigationTab, visibleNavigationTabs } from "./navigation-tab-order";
import { requireNativeView } from "expo";
import { useGT, useMessages } from "gt-react-native";
import { View, useWindowDimensions, type NativeSyntheticEvent, type ViewProps } from "react-native";
import { useControlTheme } from "../../../components/ui/useControlTheme";
import { nativeSidebarColumnWidth } from "../../../lib/layout";
import { useDeviceType } from "../../../native/native-layout-metrics";
import {
  WORKSPACE_TAB_LABELS,
  useNavigationTabOrder,
  useHiddenNavigationTabs,
} from "./navigation-tabs";
import { useWorkspaceTabs } from "./WorkspaceTabsContext";
import { useSelectWorkspaceTab } from "./useSelectWorkspaceTab";
import { useFloatingWorkspaceTabs, useSidebarWorkspaceTabs } from "./useSystemWorkspaceTabBar";
import { useWorkspaceCompose } from "./useWorkspaceCompose";
import { useAdaptiveWorkspaceLayout } from "../adaptive-workspace-context";

const NativeSidebarTabBar = requireNativeView<
  ViewProps & {
    tabs: readonly string[];
    selectedTab: string;
    tabLabels: Readonly<Record<string, string>>;
    selectedColor: string;
    appearance: string;
    showsCompose: boolean;
    composeLabel: string;
    compact?: boolean;
    onSelectionChange: (event: NativeSyntheticEvent<{ tab: string }>) => void;
    onCompose: () => void;
  }
>("T3NativeControls", "SidebarTabBar");

/**
 * The workspace tab bar wherever it's drawn. A sidebar column hosts it so it slides with the
 * column. A page uses that same width, or the whole window when the split is collapsed.
 */
export function WorkspaceTabDock(props: { readonly placement: "column" | "window" }) {
  const workspace = useWorkspaceTabs()!;
  const { layout } = useAdaptiveWorkspaceLayout();
  const deviceType = useDeviceType();
  const { width: windowWidth } = useWindowDimensions();
  const order = useNavigationTabOrder();
  const hidden = useHiddenNavigationTabs();
  const tabs = [...visibleNavigationTabs(order, hidden), "settings" as const];
  const selectTab = useSelectWorkspaceTab();
  const gt = useGT();
  const m = useMessages();
  const tabLabels = Object.fromEntries(
    tabs.map((tab) => [tab, tab === "settings" ? gt`Settings` : m(WORKSPACE_TAB_LABELS[tab])]),
  );
  const { colors, colorScheme } = useControlTheme();
  const compose = useWorkspaceCompose();
  const compact = useFloatingWorkspaceTabs();
  const sidebarPicker = useSidebarWorkspaceTabs() === "picker";
  const phone = useCompactWorkspaceTabs();
  const { savedConnectionsById } = useSavedRemoteConnections();
  const { bottom } = useSafeAreaInsets();
  const panel = useCadrePanel();
  const selected = selectedNavigationTab(
    order,
    workspace.state.selectedTab,
    workspace.settingsOpen,
    hidden,
  );
  if (phone) {
    const active = workspace.state.tabs[selected];
    const showCompose =
      selected === "threads" &&
      Object.keys(savedConnectionsById).length > 0 &&
      active.searchMode === "resting" &&
      compose;
    return (
      <View
        pointerEvents="box-none"
        style={{
          position: "absolute",
          left: 14,
          right: 14,
          bottom: Math.max(10, bottom - 3),
          alignItems: "center",
        }}
      >
        <View pointerEvents="box-none" style={{ width: "100%", maxWidth: 480 }}>
          {showCompose ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={compose.label}
              onPress={compose.onPress}
              className="mb-5 mr-2 size-14 items-center justify-center self-end active:opacity-70"
              style={{
                ...panel,
                backgroundColor: colors["--color-composer-surface"],
                borderRadius: 28,
              }}
            >
              <SymbolView
                name="square.and.pencil"
                size={21}
                tintColor={colors["--color-foreground"]}
              />
            </Pressable>
          ) : null}
          <View
            accessibilityRole="tablist"
            className="flex-row items-stretch p-1.5"
            style={{
              ...panel,
              borderRadius: 34,
              backgroundColor: colors["--color-glass-fallback"],
            }}
          >
            {tabs.map((tab) => {
              const current = selected === tab;
              const tint = current ? colors["--color-primary"] : colors["--color-foreground-muted"];
              const label = tab === "pullRequests" ? gt`Pull requests` : tabLabels[tab];
              return (
                <Pressable
                  key={tab}
                  accessibilityRole="tab"
                  accessibilityState={{ selected: current }}
                  accessibilityLabel={label}
                  onPress={() => selectTab(tab)}
                  className="flex-1 items-center justify-center gap-1 active:opacity-70"
                  style={{ minHeight: 54, borderRadius: 27 }}
                >
                  {current ? (
                    <View
                      pointerEvents="none"
                      className="absolute inset-0 rounded-full"
                      style={{
                        backgroundColor: tint,
                        opacity: colorScheme === "dark" ? 0.18 : 0.09,
                      }}
                    />
                  ) : null}
                  <SymbolView
                    name={tab === "settings" ? "gearshape" : NAVIGATION_TAB_ICONS[tab]}
                    size={20}
                    tintColor={tint}
                  />
                  <AppText
                    numberOfLines={1}
                    adjustsFontSizeToFit
                    minimumFontScale={0.76}
                    maxFontSizeMultiplier={1.3}
                    className="px-0.5 text-center font-t3-medium"
                    style={{ fontSize: 10.5, lineHeight: 14, color: tint }}
                  >
                    {label}
                  </AppText>
                </Pressable>
              );
            })}
          </View>
        </View>
      </View>
    );
  }

  // A split view keeps compose in its sidebar, beside the tabs, and never in the detail column.
  const sidebarCompose = sidebarPicker || (deviceType === "pad" && layout.usesSplitView);
  const onCompose = compact || sidebarCompose ? compose?.onPress : undefined;
  const width =
    props.placement === "column"
      ? undefined
      : layout.usesSplitView
        ? nativeSidebarColumnWidth(layout)
        : windowWidth;
  // UIKit loses accessible names when updating nil-titled items in place.
  const tabBarKey = tabs.map((tab) => `${tab}=${tabLabels[tab]}`).join(":");
  return (
    <View
      pointerEvents="box-none"
      style={{
        position: "absolute",
        left: 0,
        bottom: 0,
        height: 128,
        ...(width === undefined ? { right: 0 } : { width }),
      }}
    >
      <NativeSidebarTabBar
        key={tabBarKey}
        tabs={tabs}
        selectedTab={selected}
        tabLabels={tabLabels}
        selectedColor={colors["--color-primary"]}
        appearance={colorScheme}
        showsCompose={onCompose !== undefined}
        composeLabel={compose?.label ?? ""}
        compact={compact}
        onCompose={() => onCompose?.()}
        onSelectionChange={({ nativeEvent }) => {
          const tab = tabs.find((candidate) => candidate === nativeEvent.tab);
          if (tab) selectTab(tab);
        }}
        // Keep the host stable while UIKit updates the bars' intrinsic size and safe area together.
        style={{
          position: "absolute",
          bottom: 0,
          left: compact ? 8 : 0,
          maxWidth: layout.variant === "medium" && !sidebarCompose ? 280 : undefined,
          right: compact ? 12 + (onCompose ? 0 : 64) : sidebarCompose && !onCompose ? 74 : 0,
          height: 128,
        }}
      />
    </View>
  );
}
