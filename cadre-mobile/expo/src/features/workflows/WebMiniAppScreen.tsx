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
import { type StaticScreenProps, useNavigation } from "@react-navigation/native";
import { msg, useMessages } from "gt-react-native";
import { View } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { WebView } from "react-native-webview";

import { AppBar } from "../../components/ui/AppBar";
import { AppText } from "../../components/ui/AppText";
import { Button } from "../../components/ui/Button";
import { uuidv4 as randomUUID } from "../../lib/uuid";
import { serverEnvironment } from "../../state/server";
import {
  miniAppRelayDocument,
  miniAppSaves,
  readRelayMessage,
  type SaveStatus,
} from "./miniAppWebView";

function Notice({ text }: { text: string }) {
  return <AppText className="text-center text-sm text-foreground-muted">{text}</AppText>;
}

// Only the draft that opened this screen may receive its selection.
export const agentAppsAtom = Atom.family((_composerId: string) =>
  Atom.make<{ options: AgentMessageOptions; library: boolean; request?: boolean }>({
    options: {},
    library: false,
  }),
);

export function WebMiniAppScreen({
  route,
}: StaticScreenProps<{
  environmentId: EnvironmentId;
  id: string;
  title: string;
  composerId?: string;
}>) {
  const navigation = useNavigation();
  const { environmentId, id, title, composerId } = route.params;
  const insets = useSafeAreaInsets();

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
    <View className="flex-1 bg-screen">
      <AppBar title={app?.title ?? title} onClose={() => navigation.goBack()} />
      <View className="flex-1 gap-2 px-3" style={{ paddingBottom: insets.bottom + 8 }}>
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
      <WebView<object>
        style={{ flex: 1, backgroundColor: "transparent" }}
        accessibilityLabel={app.title}
        source={session.source}
        contentInsetAdjustmentBehavior="never"
        // react-native-webview opens non-whitelisted URLs through Linking before calling the guard.
        originWhitelist={["*"]}
        onShouldStartLoadWithRequest={({ url }) => url === "about:blank" || url === "about:srcdoc"}
        javaScriptCanOpenWindowsAutomatically={false}
        setSupportMultipleWindows={false}
        allowsLinkPreview={false}
        allowFileAccess={false}
        allowFileAccessFromFileURLs={false}
        allowUniversalAccessFromFileURLs={false}
        domStorageEnabled={false}
        geolocationEnabled={false}
        mixedContentMode="never"
        thirdPartyCookiesEnabled={false}
        cacheEnabled={false}
        onMessage={(event) => receive(event.nativeEvent.data)}
        onContentProcessDidTerminate={stop}
        onRenderProcessGone={stop}
        onError={stop}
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
