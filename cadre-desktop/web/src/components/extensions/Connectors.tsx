import { useAtomValue } from "@effect/atom-react";
import {
  connectorLabels,
  connectorRequest,
  emptyGoogleClient,
  googlePersonalSetupUrl,
  readGoogleDesktopClient,
} from "@t3tools/client-runtime/workflows";
import type {
  BuiltinConnector,
  EnvironmentId,
  ExtensionReply,
  ExtensionRequest,
} from "@t3tools/contracts";
import { useGT, useMessages } from "gt-react";
import { BookOpen, Check, ExternalLink, FileText, FileUp, Mail, Plug } from "lucide-react";
import { useRef, useState } from "react";
import { ensureLocalApi } from "../../localApi";
import { formatEnvironmentQueryError } from "../../state/query";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { AgentSignIn } from "../workflows/AgentToolPrompts";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import {
  Dialog,
  DialogPopup,
  DialogPanel,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
} from "../ui/dialog";

type Props = {
  environmentId: EnvironmentId;
  cards: readonly BuiltinConnector[];
  busy: boolean;
  rpc: (input: ExtensionRequest) => Promise<ExtensionReply | undefined>;
};
function Connector({
  environmentId,
  card,
  busy,
  rpc,
}: Omit<Props, "cards"> & { card: BuiltinConnector }) {
  const m = useMessages();
  const gt = useGT();
  const l = connectorLabels(m);
  const signOut = useAtomCommand(serverEnvironment.mcpGatewaySignOut, { reportFailure: false });
  const authAllowed = useAtomValue(
    serverEnvironment.mcpGatewaySignInStart.permissionAtom(environmentId),
  );
  const [review, show] = useState(false);
  const [waiting, wait] = useState(false);
  const [error, fail] = useState("");
  const [client, setClient] = useState(emptyGoogleClient);
  const [manual, setManual] = useState(false);
  const picker = useRef<HTMLInputElement>(null);
  const google = !card.enabled && card.auth === "google";
  const Icon =
    card.id === "gmail"
      ? Mail
      : card.id === "notion"
        ? FileText
        : card.id === "microsoft-learn"
          ? BookOpen
          : Plug;
  const resetClient = (manualEntry: boolean) => {
    setClient(emptyGoogleClient);
    setManual(manualEntry);
    fail("");
  };
  const close = () => {
    show(false);
    resetClient(false);
  };
  const importFile = async (file: File) => {
    wait(true);
    resetClient(false);
    const credentials = await readGoogleDesktopClient(file).catch(() => null);
    if (credentials) setClient(credentials);
    else fail(l.invalidJson);
    wait(false);
  };
  const apply = async () => {
    wait(true);
    fail("");
    if (card.enabled && card.auth !== "none" && !card.needsSignIn) {
      const out = await signOut({ environmentId, input: { server: card.server } });
      if (out._tag === "Failure") {
        fail(formatEnvironmentQueryError(out.cause, m));
        return;
      }
    }
    const result = await rpc(connectorRequest(card, client.clientId, client.clientSecret));
    if (result?.connectors) close();
    else fail(gt`Check the connector settings and try again.`);
  };
  return (
    <article className="flex min-w-0 flex-col gap-3 rounded-2xl border border-border/70 bg-card/80 p-4">
      <div className="flex items-center gap-3">
        <span className="grid size-10 shrink-0 place-items-center rounded-xl bg-muted">
          <Icon className="size-5" />
        </span>
        <div className="min-w-0">
          <h3 className="truncate text-sm font-semibold">{card.title}</h3>
          <span className="text-xs text-muted-foreground">
            {!card.enabled ? l.off : card.needsSignIn ? l.required : l.ready}
          </span>
        </div>
      </div>
      <p className="grow text-sm leading-relaxed text-muted-foreground">{l.explain(card)}</p>
      <div className="flex flex-wrap items-center justify-end gap-2">
        <Button
          variant={card.enabled ? "ghost" : "outline"}
          size="sm"
          disabled={busy || waiting}
          onClick={() => show(true)}
        >
          {card.enabled ? l.disconnect : l.connect}
        </Button>
        {card.needsSignIn && authAllowed ? (
          <AgentSignIn
            environmentId={environmentId}
            server={card.server}
            onComplete={() => void rpc({ action: "list" })}
          />
        ) : null}
      </div>
      <Dialog
        open={review}
        onOpenChange={(v) => {
          if (!v && !waiting) close();
        }}
      >
        <DialogPopup>
          <DialogHeader>
            <DialogTitle>{card.title}</DialogTitle>
            <DialogDescription>{card.enabled ? l.remove : l.review}</DialogDescription>
          </DialogHeader>
          <DialogPanel>
            <div className="grid gap-3">
              <p className="text-sm">{google ? l.google : l.explain(card)}</p>
              {google ? (
                <>
                  {manual ? (
                    <>
                      <label className="grid gap-1 text-sm">
                        {l.id}
                        <Input
                          value={client.clientId}
                          autoComplete="off"
                          disabled={waiting}
                          onChange={(e) => setClient({ ...client, clientId: e.target.value })}
                        />
                      </label>
                      <label className="grid gap-1 text-sm">
                        {l.secret}
                        <Input
                          type="password"
                          autoComplete="new-password"
                          disabled={waiting}
                          value={client.clientSecret}
                          onChange={(e) => setClient({ ...client, clientSecret: e.target.value })}
                        />
                      </label>
                    </>
                  ) : (
                    <ol className="grid gap-4 text-sm">
                      <li className="flex gap-3">
                        <span
                          aria-hidden
                          className="grid size-6 shrink-0 place-items-center rounded-full bg-muted text-xs font-medium"
                        >
                          1
                        </span>
                        <div className="grid min-w-0 justify-items-start gap-2">
                          <Button
                            variant="outline"
                            size="sm"
                            disabled={waiting}
                            onClick={() => {
                              fail("");
                              void ensureLocalApi()
                                .shell.openExternal(googlePersonalSetupUrl)
                                .catch(() => fail(l.openError));
                            }}
                          >
                            {l.setup}
                            <ExternalLink aria-hidden />
                          </Button>
                          <p className="text-muted-foreground">{l.setupHint}</p>
                        </div>
                      </li>
                      <li className="flex gap-3">
                        <span
                          aria-hidden
                          className="grid size-6 shrink-0 place-items-center rounded-full bg-muted text-xs font-medium"
                        >
                          2
                        </span>
                        <div className="grid min-w-0 justify-items-start gap-2">
                          <input
                            type="file"
                            accept=".json,application/json"
                            ref={picker}
                            hidden
                            aria-label={l.importJson}
                            onChange={(event) => {
                              const file = event.currentTarget.files?.[0];
                              event.currentTarget.value = "";
                              if (file) void importFile(file);
                            }}
                          />
                          <Button
                            variant="outline"
                            size="sm"
                            disabled={waiting}
                            onClick={() => picker.current?.click()}
                          >
                            <FileUp aria-hidden />
                            {client.clientId ? l.replaceJson : l.importJson}
                          </Button>
                          {client.clientId ? (
                            <p role="status" className="flex gap-1.5">
                              <Check aria-hidden className="mt-0.5 size-4 shrink-0" />
                              {l.imported}
                            </p>
                          ) : null}
                        </div>
                      </li>
                    </ol>
                  )}
                  <div>
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={waiting}
                      onClick={() => resetClient(!manual)}
                    >
                      {manual ? l.useFile : l.manual}
                    </Button>
                  </div>
                </>
              ) : null}
              <p className="text-xs break-all text-muted-foreground">{card.endpoint}</p>
              {error ? (
                <p role="alert" className="text-destructive">
                  {error}
                </p>
              ) : null}
            </div>
          </DialogPanel>
          <DialogFooter>
            <Button variant="outline" disabled={waiting} onClick={close}>{gt`Cancel`}</Button>
            <Button
              disabled={waiting || busy || (google && !client.clientId.trim())}
              onClick={() => void apply().finally(() => wait(false))}
            >
              {card.enabled ? l.disconnect : l.connect}
            </Button>
          </DialogFooter>
        </DialogPopup>
      </Dialog>
    </article>
  );
}
export function Connectors({ cards, ...props }: Props) {
  const l = connectorLabels(useMessages());
  return (
    <section className="grid gap-3" aria-label={l.title}>
      <p className="text-sm text-muted-foreground">{l.help}</p>
      <div className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,15rem),1fr))] gap-3">
        {cards.map((c) => (
          <Connector
            key={props.environmentId + c.id + c.digest + String(c.enabled)}
            card={c}
            {...props}
          />
        ))}
      </div>
    </section>
  );
}
