import { RegistryContext, useAtom, useAtomRefresh, useAtomValue } from "@effect/atom-react";
import { atomCommandFailureMessage, runAtomCommand } from "@t3tools/client-runtime/state/runtime";
import { formatCompactRelativeTime } from "@t3tools/client-runtime/relative-time";
import type { EnvironmentId, WebMiniAppSummary } from "@t3tools/contracts";
import { foldSearchText } from "@t3tools/shared/path";
import { AsyncResult } from "effect/reactivity";
import { useContext, useState } from "react";
import { StackActions, useNavigation } from "@react-navigation/native";
import { msg, useMessages } from "gt-react-native";
import { View } from "react-native";

import { AppText, AppTextInput } from "../../components/ui/AppText";
import { SymbolView } from "../../components/ui/AppSymbol";
import { Button } from "../../components/ui/Button";
import { serverEnvironment } from "../../state/server";
import { agentAppsAtom } from "./WebMiniAppScreen";

function Label({ text }: { text: string }) {
  return <AppText className="text-base text-foreground">{text}</AppText>;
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
  return (
    <>
      <AppText className="text-xl font-t3-semibold text-foreground">
        {m(msg("My mini apps"))}
      </AppText>
      <AppTextInput
        className="min-h-12 rounded-xl bg-subtle px-3 text-base text-foreground"
        accessibilityLabel={m(msg("Search mini apps"))}
        placeholder={m(msg("Search mini apps"))}
        value={search}
        onChangeText={setSearch}
      />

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
  const navigation = useNavigation();
  const run = () =>
    navigation.dispatch(
      StackActions.push("WebMiniApp", { environmentId, id: app.id, title: app.title, composerId }),
    );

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
    <View className="gap-2 rounded-2xl border border-border bg-card p-4">
      <View className="flex-row items-center gap-3">
        <SymbolView name="square.grid.2x2" size={24} tintColorClassName="accent-primary-text" />
        <View className="flex-1 gap-1">
          <AppText numberOfLines={2} className="font-t3-semibold text-base text-foreground">
            {app.title}
          </AppText>
          <AppText numberOfLines={2} className="text-sm text-foreground-muted">
            {subtitle}
          </AppText>
        </View>
        <Button
          label={m(msg("Run"))}
          accessibilityLabel={m(msg`Run ${{ title: app.title }}`)}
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
