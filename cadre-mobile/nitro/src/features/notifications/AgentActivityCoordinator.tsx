import {
  createMobileActivityAtom,
  installMobileActivity,
  installMobileInputAlerts,
  MOBILE_ACTIVITY_LIFETIME,
} from "@t3tools/client-runtime/state/mobile-agent-activity";
import { Atom } from "effect/reactivity";
import { Platform } from "nitro-ui-core";
import { useEffect } from "react";
import { useMessages } from "../../i18n/messages.ts";
import { currentAppState, onAppStateChange } from "../../platform/deviceSignals.ts";
import { t3Platform } from "../../platform/native.ts";
import {
  environmentCatalog,
  environmentPresentations,
  environmentShell,
} from "../../state/environments.ts";
import { preferencesAtom, preferencesLoadedAtom } from "../../state/preferences.ts";
import { appAtomRegistry } from "../../state/registry.ts";
import { serverEnvironment } from "../../state/server.ts";
import { environmentThreadShells } from "../../state/threads.ts";
import { agentActivityText } from "../../widgets/agentActivityWidget.ts";
import { appUrlScheme, registerLocalAgentActivity } from "./pushRegistration.ts";

import { openAppLink } from "../../navigation/rootNavigation.ts";
import { showToast } from "../../ui/uikit.ts";

const inputAlerts = Atom.make(
  (get) => get(preferencesLoadedAtom) && get(preferencesAtom).inAppInputNotificationsEnabled,
);
const activity = createMobileActivityAtom({
  enabled: Atom.make((get) =>
    get(preferencesLoadedAtom) ? get(preferencesAtom).liveActivitiesEnabled : undefined,
  ),
  catalog: environmentCatalog.catalogValueAtom,
  threads: environmentThreadShells.navigationThreadShellsAtom,
  phase: environmentPresentations.connectionPhaseAtom,
  status: environmentShell.statusAtom,
});

export function AgentActivityCoordinator() {
  const m = useMessages();
  useEffect(
    () =>
      installMobileInputAlerts({
        registry: appAtomRegistry,
        enabled: inputAlerts,
        threads: environmentThreadShells.navigationThreadShellsAtom,
        isActive: () => currentAppState() === "active",
        onAppState: onAppStateChange,
        resolve: m,
        show: ({ environmentId, threadId, message, title, action }, dismiss) =>
          showToast({
            message: [message, title].join(" · "),
            actionTitle: action,
            onAction: () => {
              dismiss();
              openAppLink({ kind: "thread", environmentId, threadId });
            },
            onDismiss: dismiss,
          }),
      }),
    [m],
  );
  useEffect(() => {
    const isActive = () => currentAppState() === "active";
    return installMobileActivity({
      registry: appAtomRegistry,
      activity,
      publishes: (id) =>
        appAtomRegistry.get(serverEnvironment.configValueAtom(id))?.environment.capabilities
          .agentActivityPublishing !== false,
      resolve: m,
      isActive,
      onAppState: onAppStateChange,
      publish: async (card) => {
        const platform = t3Platform();
        if (Platform.OS === "android") {
          await platform.syncAndroidAgentActivity(
            appUrlScheme(platform.getAppBuild().bundleId),
            card ? JSON.stringify(card.android) : undefined,
            MOBILE_ACTIVITY_LIFETIME,
          );
          return;
        }
        platform.dismissEndedAgentLiveActivities();
        if (!card) return platform.endAllAgentLiveActivities();
        const props = JSON.stringify({
          ...card.ios,
          text: agentActivityText([card.ios.activeCount, card.ios.attentionCount], m),
        });
        const staleDate = Date.now() + MOBILE_ACTIVITY_LIFETIME;
        const [current] = platform.getActiveAgentLiveActivityIds();
        if (current) {
          await platform.updateAgentLiveActivity(current, props, staleDate);
          registerLocalAgentActivity(current);
        } else if (isActive()) {
          const started = await platform.startAgentLiveActivity(props, staleDate);
          if (started) registerLocalAgentActivity(started);
        }
      },
    });
  }, [m]);
  return null;
}
