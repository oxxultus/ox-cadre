import { RegistryContext, useAtom, useAtomRefresh, useAtomValue } from "@effect/atom-react";
import { atomCommandFailureMessage, runAtomCommand } from "@t3tools/client-runtime/state/runtime";
import { formatCompactRelativeTime } from "@t3tools/client-runtime/relative-time";
import type { EnvironmentId, WebMiniAppSummary } from "@t3tools/contracts";
import { foldSearchText } from "@t3tools/shared/path";
import { AsyncResult } from "effect/reactivity";
import { useContext, useState } from "react";
import { msg } from "gt-i18n";
import { type StackNavigationProp, useNavigation } from "nitro-ui-navigation";
import { Text, TextInput, View } from "nitro-ui-renderer";

import { useMessages } from "../../i18n/messages.ts";
import type { DetailRoutes } from "../../routes.ts";
import { serverEnvironment } from "../../state/server.ts";
import { Button } from "../../ui/Button.tsx";
import { Icon } from "../../ui/Icon.tsx";
import { useTheme } from "../../ui/theme.ts";
import { agentAppsAtom } from "./WebMiniAppScreen.tsx";

function Label({ text }: { text: string }) {
  const theme = useTheme();
  return (
    <Text fontSize={15} numberOfLines={0} color={theme.foreground}>
      {text}
    </Text>
  );
}

type LibraryProps = { environmentId: EnvironmentId; composerId?: string };

export function MiniAppLibrary({ environmentId, composerId }: LibraryProps) {
  const m = useMessages();
  const [search, setSearch] = useState("");
  const [draft, setDraft] = useAtom(agentAppsAtom(composerId ?? ""));
  const query = serverEnvironment.webApps({ environmentId, input: {} });
  const result = useAtomValue(query);
  const refresh = useAtomRefresh(query);
  const library = AsyncResult.getOrElse(result, () => null);
  const needle = foldSearchText(search.trim());
  const apps = library?.apps.filter(
    (app) => !needle || foldSearchText(app.title + " " + app.author).includes(needle),
  );
  const theme = useTheme();
  return (
    <>
      <Text fontSize={19} fontWeight="semibold" color={theme.foreground}>
        {m(msg("My mini apps"))}
      </Text>
      <View
        layout={{ paddingLeft: 12, paddingRight: 12 }}
        style={{ background: theme.inputBackground, cornerRadius: 12 }}
      >
        <TextInput
          placeholder={m(msg("Search mini apps"))}
          onTextChanged={(event) => setSearch(event.text)}
          layout={{ height: 44 }}
        />
      </View>

      {result._tag === "Failure" ? (
        <>
          <Label text={m(msg("Could not load mini apps."))} />
          <Button label={m(msg("Retry"))} onPress={refresh} />
        </>
      ) : !apps ? (
        <Label text={m(msg("Loading…"))} />
      ) : !apps.length ? (
        <Label
          text={
            needle
              ? m(msg("No matches"))
              : m(msg("Ask an agent to create a mini app in chat. All agents can use it."))
          }
        />
      ) : (
        apps.map((app) => (
          <MiniAppCard
            key={JSON.stringify([app.id, app.revision])}
            environmentId={environmentId}
            app={app}
            composerId={composerId}
            library
          />
        ))
      )}
      {composerId ? (
        <Button
          icon="bubble.left"
          fullWidth
          tone="contrast"
          label={m(msg("Request a new mini app"))}
          onPress={() =>
            setDraft({ library: false, request: true, options: { fresh: !!draft.options.fresh } })
          }
        />
      ) : null}
    </>
  );
}

export function MiniAppCard({
  environmentId,
  app,
  composerId,
  library = false,
}: LibraryProps & { app: WebMiniAppSummary; library?: boolean }) {
  const m = useMessages();
  const registry = useContext(RegistryContext);
  const [draft, setDraft] = useAtom(agentAppsAtom(composerId ?? ""));
  const canChange = useAtomValue(serverEnvironment.changeWebApp.permissionAtom(environmentId));
  const [confirm, setConfirm] = useState<"delete" | "restore" | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const navigation = useNavigation<StackNavigationProp<DetailRoutes>>();
  const theme = useTheme();
  const run = () =>
    navigation.push("WebMiniApp", { environmentId, id: app.id, title: app.title, composerId });

  const change = async () => {
    if (!canChange || !confirm || busy) return;
    setBusy(true);
    setError("");
    const result = await runAtomCommand(registry, serverEnvironment.changeWebApp, {
      environmentId,
      input: { action: confirm, id: app.id, revision: app.revision },
    });
    setBusy(false);
    setConfirm(null);
    if (result._tag !== "Success") setError(atomCommandFailureMessage(result, m));
    else if (confirm === "delete" && composerId && draft.options.webAppId === app.id) {
      setDraft({ library: true, options: { fresh: !!draft.options.fresh } });
    }
  };
  const subtitle = [
    app.author,
    "v" + app.version,
    formatCompactRelativeTime(app.updatedAt, m),
  ].join(" · ");
  return (
    <View
      layout={{ gap: 8, padding: 16, borderWidth: 1 }}
      style={{ background: theme.card, borderColor: theme.border, cornerRadius: 16 }}
    >
      <View layout={{ flexDirection: "row", alignItems: "center", gap: 10 }}>
        <Icon name="square.grid.2x2" color={theme.primaryText} size={24} />
        <View layout={{ flex: 1, gap: 4 }}>
          <Text fontSize={16} fontWeight="semibold" color={theme.foreground} numberOfLines={2}>
            {app.title}
          </Text>
          <Text fontSize={13} color={theme.muted} numberOfLines={2}>
            {subtitle}
          </Text>
        </View>
        <Button
          label={m(msg("Run"))}
          icon="play.fill"
          tone="contrast"
          onPress={run}
          disabled={busy}
        />
      </View>

      {confirm && canChange ? (
        <>
          <Label
            text={
              confirm === "delete"
                ? m(msg("Remove this mini app and its saved data for all agents?"))
                : m(msg("Restore the previous version? Saved data will stay the same."))
            }
          />
          <Button label={m(msg("Cancel"))} disabled={busy} onPress={() => setConfirm(null)} />
          <Button
            tone={confirm === "delete" ? "danger" : "primary"}
            disabled={busy}
            label={confirm === "delete" ? m(msg("Remove")) : m(msg("Restore"))}
            onPress={() => void change()}
          />
        </>
      ) : (
        <>
          {library && composerId ? (
            <Button
              label={m(msg("Include in message"))}
              icon="bubble.left"
              onPress={() =>
                setDraft({
                  library: false,
                  options: { fresh: !!draft.options.fresh, webAppId: app.id },
                })
              }
            />
          ) : null}
          {canChange && app.canRestore ? (
            <Button
              label={m(msg("Restore previous version"))}
              icon="arrow.uturn.backward"
              tone="text"
              onPress={() => setConfirm("restore")}
            />
          ) : null}
          {canChange && library ? (
            <Button
              label={m(msg("Remove"))}
              icon="trash"
              tone="text"
              onPress={() => setConfirm("delete")}
            />
          ) : null}
        </>
      )}
      {error ? <Label text={error} /> : null}
    </View>
  );
}
