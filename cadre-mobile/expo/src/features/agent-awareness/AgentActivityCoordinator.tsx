import {
  createMobileActivityAtom,
  installMobileActivity,
  installMobileInputAlerts,
  type MobileInputAlert,
  MOBILE_ACTIVITY_LIFETIME,
} from "@t3tools/client-runtime/state/mobile-agent-activity";
import { AsyncResult, Atom } from "effect/reactivity";
import { useMessages } from "gt-react-native";
import { useEffect, useState } from "react";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { Toast } from "../../components/ui/Toast";
import { Platform, View } from "react-native";

import { environmentCatalog } from "../../connection/catalog";
import { isAppActive, subscribeAppState } from "../../lib/appState";
import { appAtomRegistry } from "../../state/atom-registry";
import { mobilePreferencesAtom } from "../../state/preferences";
import { environmentPresentations } from "../../state/presentation";
import { environmentServerConfigsAtom } from "../../state/server";
import { environmentShell } from "../../state/shell";
import { environmentThreadShells } from "../../state/threads";
import { agentActivityText } from "../../widgets/agentActivityWidgetTimeline";
import {
  dismissEndedAgentLiveActivities,
  getAgentLiveActivities,
  startAgentLiveActivity,
} from "./agentLiveActivity";
import { syncAndroidAgentActivity } from "./androidNotifications";
import { supportsAgentAwarenessPush } from "./capabilities";
import { registerLocalAgentActivity } from "./remoteRegistration";

const inputAlerts = Atom.make((get) => {
  const preferences = get(mobilePreferencesAtom);
  return (
    AsyncResult.isSuccess(preferences) && preferences.value.inAppInputNotificationsEnabled !== false
  );
});

export function ThreadInputAlerts({ navigate }: { readonly navigate: (path: string) => void }) {
  const m = useMessages();
  const insets = useSafeAreaInsets();
  const [notice, setNotice] = useState<(MobileInputAlert & { dismiss: () => void }) | null>(null);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- Observe new thread requests even when native push is off.
  useEffect(
    () =>
      installMobileInputAlerts({
        registry: appAtomRegistry,
        enabled: inputAlerts,
        threads: environmentThreadShells.navigationThreadShellsAtom,
        isActive: isAppActive,
        onAppState: subscribeAppState,
        resolve: m,
        show: (alert, dismiss) => {
          setNotice({ ...alert, dismiss });
          return () => setNotice(null);
        },
      }),
    [m],
  );
  if (!notice) return null;
  return (
    <View
      pointerEvents="box-none"
      style={{
        position: "absolute",
        top: insets.top + 8,
        left: insets.left + 12,
        right: insets.right + 12,
      }}
    >
      <Toast
        message={notice.message}
        description={notice.title}
        tone="warning"
        onDismiss={notice.dismiss}
        action={{
          label: notice.action,
          onPress: () => {
            notice.dismiss();
            navigate(
              "/threads/" +
                encodeURIComponent(notice.environmentId) +
                "/" +
                encodeURIComponent(notice.threadId),
            );
          },
        }}
      />
    </View>
  );
}

const activity = createMobileActivityAtom({
  enabled: Atom.make((get) => {
    const preferences = get(mobilePreferencesAtom);
    return AsyncResult.isSuccess(preferences)
      ? preferences.value.liveActivitiesEnabled !== false
      : undefined;
  }),
  catalog: environmentCatalog.catalogValueAtom,
  threads: environmentThreadShells.navigationThreadShellsAtom,
  phase: environmentPresentations.connectionPhaseAtom,
  status: environmentShell.statusAtom,
});

export function AgentActivityCoordinator() {
  const m = useMessages();
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- Keep the native activity in sync with live threads for the app lifetime.
  useEffect(() => {
    if (!supportsAgentAwarenessPush()) return;
    return installMobileActivity({
      registry: appAtomRegistry,
      activity,
      publishes: (id) =>
        appAtomRegistry.get(environmentServerConfigsAtom).get(id)?.environment.capabilities
          .agentActivityPublishing !== false,
      resolve: m,
      isActive: isAppActive,
      onAppState: subscribeAppState,
      publish: async (card) => {
        if (Platform.OS === "android") {
          await syncAndroidAgentActivity(card?.android ?? null, MOBILE_ACTIVITY_LIFETIME);
          return;
        }
        dismissEndedAgentLiveActivities();
        const instances = getAgentLiveActivities();
        const [current] = instances;
        const extras = instances.slice(card ? 1 : 0);
        if (extras.length) await Promise.all(extras.map((instance) => instance.end("immediate")));
        if (!card) return;
        const props = {
          ...card.ios,
          text: agentActivityText([card.ios.activeCount, card.ios.attentionCount], m),
        };
        const staleDate = new Date(Date.now() + MOBILE_ACTIVITY_LIFETIME);
        if (current) {
          await current.update(props, staleDate);
          registerLocalAgentActivity(current);
        } else if (isAppActive()) {
          const started = startAgentLiveActivity(props, staleDate);
          if (started) registerLocalAgentActivity(started);
        }
      },
    });
  }, [m]);
  return null;
}
