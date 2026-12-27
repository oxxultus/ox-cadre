import { useAtomValue } from "@effect/atom-react";
import { useGT, useMessages } from "gt-react";
import { useEffect, useRef, useState } from "react";
import { ArrowLeft, ArrowUpRight, LayoutGrid, Paperclip, RotateCcw, Trash2, X } from "lucide-react";
import type { EnvironmentId, WebMiniApp, WebMiniAppSummary } from "@t3tools/contracts";
import { atomCommandFailureMessage } from "@t3tools/client-runtime/state/runtime";
import { readMiniAppSave, webMiniAppDocument } from "@t3tools/client-runtime/workflows";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { Input } from "../ui/input";

type Panel = {
  environmentId: EnvironmentId;
  apps: readonly WebMiniAppSummary[];
  app: WebMiniApp | undefined;
  id: string;
  show: (v: string | null) => void;
  attach: ((id: string) => void) | undefined;
  notice: string | undefined;
};

export function WebMiniApps({ environmentId, apps, app, id, show, attach, notice }: Panel) {
  const gt = useGT();
  const [search, filter] = useState("");
  const [reload, refresh] = useState(0);
  const canEdit = useAtomValue(serverEnvironment.changeWebApp.permissionAtom(environmentId));
  const results = apps.filter((a) =>
    (a.title + " " + a.author).toLocaleLowerCase().includes(search.toLocaleLowerCase().trim()),
  );
  return (
    <aside className="absolute inset-0 z-10 flex min-h-0 flex-col gap-3 bg-background py-3 @4xl:static @4xl:w-[min(42%,26rem)] @4xl:shrink-0 @4xl:border-l @4xl:pl-4">
      <header className="flex items-center gap-2">
        {id ? (
          <Button size="icon-sm" variant="ghost" aria-label={gt`Back`} onClick={() => show("")}>
            <ArrowLeft />
          </Button>
        ) : (
          <LayoutGrid size={18} />
        )}
        <strong className="min-w-0 flex-1 truncate">{app?.title ?? gt`Mini apps`}</strong>
        {app && attach ? (
          <Button size="sm" variant="outline" onClick={() => attach(app.id)}>
            <Paperclip />
            {gt`Attach to chat`}
          </Button>
        ) : null}
        <Button size="icon-sm" variant="ghost" aria-label={gt`Close`} onClick={() => show(null)}>
          <X />
        </Button>
      </header>
      {notice ? <p role="status">{notice}</p> : null}
      {app ? (
        <Runner
          key={JSON.stringify([app.id, app.version, reload])}
          environmentId={environmentId}
          app={app}
          canEdit={canEdit}
          back={() => show("")}
          reload={() => refresh((x) => x + 1)}
        />
      ) : id ? (
        !notice ? (
          <p>{gt`This app has been removed.`}</p>
        ) : null
      ) : (
        <>
          <p className="text-xs">{gt`All agents on this server can use these apps and their saved data. Ask an agent to build a mini app in chat.`}</p>
          {apps.length > 5 ? (
            <Input
              placeholder={gt`Search mini apps`}
              value={search}
              onChange={(e) => filter(e.target.value)}
            />
          ) : null}
          <div className="flex-1 space-y-2 overflow-auto">
            {results.map((a) => (
              <button
                key={a.id}
                type="button"
                className="flex w-full items-center gap-3 rounded-xl border bg-card/60 p-3 text-left hover:bg-muted"
                onClick={() => show(a.id)}
              >
                <span className="grid size-10 shrink-0 place-items-center rounded-xl bg-muted text-lg font-semibold">
                  {Array.from(a.title)[0]}
                </span>
                <span className="grid min-w-0 flex-1">
                  <strong className="truncate">{a.title}</strong>
                  <small className="truncate">
                    {a.author} · v{a.version}
                  </small>
                </span>
                <ArrowUpRight size={16} />
              </button>
            ))}
            {!results.length && !notice ? (
              <p className="rounded-xl border border-dashed p-4 text-center text-sm">
                {apps.length ? gt`No matches` : gt`No mini apps yet`}
              </p>
            ) : null}
          </div>
        </>
      )}
    </aside>
  );
}

function Runner({
  environmentId,
  app,
  back,
  reload,
  canEdit,
}: {
  environmentId: EnvironmentId;
  app: WebMiniApp;
  back: () => void;
  reload: () => void;
  canEdit: boolean;
}) {
  const gt = useGT(),
    messages = useMessages();
  const frame = useRef<HTMLIFrameElement>(null);
  const change = useAtomCommand(serverEnvironment.changeWebApp);
  const [source] = useState(() => webMiniAppDocument(app));
  const [revision, setRevision] = useState(app.revision);
  const [busy, pending] = useState(false),
    [error, fail] = useState("");
  const [confirm, ask] = useState<"delete" | "restore" | null>(null);
  const [writer] = useState(() => ({
    revision: app.revision,
    active: false,
    next: "",
    failed: false,
  }));
  const stale = !busy && app.revision > revision;
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- Accept saves only from this sandbox, bound to the mounted app and its original revision.
  useEffect(() => {
    if (!canEdit || confirm || stale) return;
    const save = async () => {
      writer.active = true;
      pending(true);
      while (writer.next) {
        const data = writer.next;
        writer.next = "";
        const result = await change({
          environmentId,
          input: { id: app.id, action: "save", data, revision: writer.revision },
        });
        if (result._tag !== "Success") {
          writer.failed = true;
          fail(atomCommandFailureMessage(result, messages));
          break;
        }
        writer.revision = result.value.revision;
        setRevision(writer.revision);
      }
      writer.active = false;
      pending(false);
    };
    const receive = (e: MessageEvent<unknown>) => {
      if (
        e.origin !== "null" ||
        !frame.current ||
        e.source !== frame.current.contentWindow ||
        writer.failed
      )
        return;
      const data = readMiniAppSave(e.data);
      if (data === null) return;
      writer.next = data;
      if (!writer.active) void save();
    };
    window.addEventListener("message", receive);
    return () => window.removeEventListener("message", receive);
  }, [canEdit, confirm, stale, app.id, change, environmentId, messages, writer]);
  const apply = async (action: "delete" | "restore") => {
    if (!canEdit || writer.active || busy) return;
    pending(true);
    const result = await change({ environmentId, input: { id: app.id, action, revision } });
    pending(false);
    ask(null);
    if (result._tag !== "Success") fail(atomCommandFailureMessage(result, messages));
    else if (action === "delete") back();
  };
  return (
    <>
      <div className="flex flex-wrap items-center gap-2">
        <small className="mr-auto">
          {app.author} · v{app.version} ·{" "}
          {canEdit ? (busy ? gt`Saving…` : gt`Shared`) : gt`Read only`}
        </small>
        {canEdit && !confirm ? (
          <>
            {app.canRestore ? (
              <Button
                size="sm"
                variant="ghost"
                disabled={busy || stale}
                onClick={() => ask("restore")}
              >
                <RotateCcw />
                {gt`Restore`}
              </Button>
            ) : null}
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label={gt`Delete`}
              disabled={busy || stale}
              onClick={() => ask("delete")}
            >
              <Trash2 />
            </Button>
          </>
        ) : null}
      </div>
      {stale || error ? (
        <div role="alert">
          {error || gt`Saved data changed elsewhere.`}{" "}
          <Button onClick={reload} size="sm" variant="outline">{gt`Reload`}</Button>
        </div>
      ) : null}
      {confirm ? (
        <div className="grid gap-2 rounded-xl border p-3">
          <p>
            {confirm === "delete"
              ? gt`Delete this app and its data for all agents?`
              : gt`Restore the previous app version? Saved data will stay the same.`}
          </p>
          <div className="flex justify-end gap-2">
            <Button variant="ghost" disabled={busy} onClick={() => ask(null)}>{gt`Cancel`}</Button>
            <Button disabled={busy || stale} onClick={() => void apply(confirm)}>
              {confirm === "delete" ? gt`Delete` : gt`Restore`}
            </Button>
          </div>
        </div>
      ) : null}
      <iframe
        ref={frame}
        title={app.title}
        sandbox="allow-scripts"
        referrerPolicy="no-referrer"
        srcDoc={source}
        inert={Boolean(confirm || stale || error)}
        className="min-h-0 w-full flex-1 rounded-2xl border bg-white"
      />
    </>
  );
}
