import { RegistryContext, useAtom, useAtomRefresh, useAtomValue } from "@effect/atom-react";
import { atomCommandFailureMessage, runAtomCommand } from "@t3tools/client-runtime/state/runtime";
import {
  readMiniAppSave,
  webMiniAppDocument,
  type AgentMessageOptions,
} from "@t3tools/client-runtime/workflows";
import type { EnvironmentId, WebMiniApp } from "@t3tools/contracts";
import { AsyncResult, Atom } from "effect/reactivity";
import { useContext, useState } from "react";
import { msg } from "gt-i18n";
import { type StackNavigationProp, useNavigation, useRoute } from "nitro-ui-navigation";
import { Text, View } from "nitro-ui-renderer";

import {
  miniAppRelayDocument,
  miniAppSaves,
  readRelayMessage,
  type SaveStatus,
} from "../../../../expo/src/features/workflows/miniAppWebView.ts";
import { useMessages } from "../../i18n/messages.ts";
import { randomUUID } from "../../platform/native.ts";
import type { DetailRoutes } from "../../routes.ts";
import { serverEnvironment } from "../../state/server.ts";
import { Button } from "../../ui/Button.tsx";
import { useBottomInset } from "../../ui/bottomInsets.ts";
import { useSafeArea } from "../../ui/safeArea.ts";
import { useTheme } from "../../ui/theme.ts";
import { WebView } from "../../ui/WebView.tsx";

function Notice({ text }: { text: string }) {
  const theme = useTheme();
  return (
    <Text fontSize={14} numberOfLines={0} textAlign="center" color={theme.muted}>
      {text}
    </Text>
  );
}

// Only the draft that opened this screen may receive its selection.
export const agentAppsAtom = Atom.family((_composerId: string) =>
  Atom.make<{ options: AgentMessageOptions; library: boolean; request?: boolean }>({
    options: {},
    library: false,
  }),
);

export function WebMiniAppScreen() {
  const navigation = useNavigation<StackNavigationProp<DetailRoutes>>();
  const { environmentId, id, composerId } = useRoute().params as DetailRoutes["WebMiniApp"];
  const theme = useTheme();
  const insets = useSafeArea("left", "right", "top");
  const bottom = useBottomInset();

  const m = useMessages();
  const query = serverEnvironment.webApps({ environmentId, input: { id } });
  const detail = useAtomValue(query);
  const refresh = useAtomRefresh(query);
  const app = AsyncResult.getOrElse(detail, () => null)?.app;
  const [draft, setDraft] = useAtom(agentAppsAtom(composerId ?? ""));
  const canSend = useAtomValue(serverEnvironment.startWorkflow.permissionAtom(environmentId));
  const canEdit = useAtomValue(serverEnvironment.changeWebApp.permissionAtom(environmentId));
  const [generation, reload] = useState(0);
  const [status, setStatus] = useState<SaveStatus | null>(null);
  const retry = () => {
    setStatus(null);
    reload(generation + 1);
    refresh();
  };
  return (
    <View
      layout={{
        flex: 1,
        gap: 8,
        paddingLeft: insets.left + 12,
        paddingRight: insets.right + 12,
        paddingTop: insets.top,
        paddingBottom: bottom + 8,
      }}
      style={{ background: theme.screen }}
    >
      {app && app.id === id ? (
        <>
          <AppFrame
            key={JSON.stringify([id, generation])}
            environmentId={environmentId}
            app={app}
            canEdit={!!canEdit}
            status={status}
            setStatus={setStatus}
            onReload={retry}
          />
          {composerId && canEdit && canSend ? (
            <Button
              fullWidth
              icon="bubble.left"
              label={m(msg("Discuss with agent"))}
              disabled={status?.saving}
              onPress={() => {
                setDraft({
                  library: false,
                  options: { fresh: !!draft.options.fresh, webAppId: id },
                });
                navigation.goBack();
              }}
            />
          ) : null}
        </>
      ) : detail.waiting || detail._tag === "Initial" ? (
        <Notice text={m(msg("Loading…"))} />
      ) : (
        <>
          <Notice text={m(msg("This app cannot be shown."))} />
          <Button label={m(msg("Retry"))} onPress={retry} />
        </>
      )}
    </View>
  );
}

function AppFrame({
  environmentId,
  app,
  canEdit,
  status,
  setStatus,
  onReload,
}: {
  environmentId: EnvironmentId;
  app: WebMiniApp;
  canEdit: boolean;
  status: SaveStatus | null;
  setStatus: (status: SaveStatus) => void;
  onReload: () => void;
}) {
  const m = useMessages();
  const registry = useContext(RegistryContext);
  const [crashed, setCrashed] = useState(false);
  const [session] = useState(() => {
    const secret = randomUUID();
    const saves = miniAppSaves(
      app.revision,
      async (revision, data) => {
        const result = await runAtomCommand(registry, serverEnvironment.changeWebApp, {
          environmentId,
          input: { action: "save", id: app.id, revision, data },
        });
        return result._tag === "Success"
          ? result.value.revision
          : atomCommandFailureMessage(result, m);
      },
      setStatus,
    );
    return {
      secret,
      saves,
      revision: app.revision,
      source: { html: miniAppRelayDocument(webMiniAppDocument(app), secret) },
    };
  });
  const stale = !status?.saving && app.revision > (status?.revision ?? session.revision);
  const receive = (text: string) => {
    if (!canEdit || stale || crashed) return;
    const data = readMiniAppSave(readRelayMessage(text, session.secret));
    if (data !== null) void session.saves.send(data);
  };
  const stop = () => setCrashed(true);
  if (crashed || stale)
    return (
      <>
        <Notice
          text={
            stale
              ? m(msg("This mini app changed on another device. Reload to see the latest data."))
              : m(msg("This app cannot be shown."))
          }
        />
        <Button label={m(msg("Reload"))} onPress={onReload} />
      </>
    );
  return (
    <>
      <WebView
        layout={{ flex: 1 }}
        source={session.source}
        allowedURLs={["about:blank", "about:srcdoc"]}
        opensLinksExternally={false}
        ephemeral
        nested
        onMessage={receive}
        onLoadError={stop}
        onTerminate={stop}
      />
      {!canEdit ? (
        <Notice text={m(msg("Read only"))} />
      ) : status?.error ? (
        <>
          <Notice text={status.error} />
          <Button label={m(msg("Retry"))} onPress={() => void session.saves.retry()} />
        </>
      ) : status?.saving ? (
        <Notice text={m(msg("Saving…"))} />
      ) : null}
    </>
  );
}
