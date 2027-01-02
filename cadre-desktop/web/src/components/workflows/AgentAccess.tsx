import { useAtomValue } from "@effect/atom-react";
import { DiffFilePathCopyButton } from "../DiffFilePathCopyButton";
import { Connectors } from "../extensions/Connectors";
import { AgentSignIn } from "./AgentToolPrompts";
import { atomCommandFailureMessage } from "@t3tools/client-runtime/state/runtime";
import {
  agentAccessLabels,
  folderInstructions,
  agentNameTaken,
  saveAgentAccess,
  agentConnectorChoices,
  toggleAgentKey,
  isMailbox,
  type AgentTab,
} from "@t3tools/client-runtime/workflows";
import type {
  AgentAccess,
  AgentMailbox,
  AgentMailboxInput,
  EnvironmentId,
  ExtensionReply,
  ExtensionRequest,
} from "@t3tools/contracts";
import { useMessages, useGT } from "gt-react";
import { UserRound, Folder, Blocks } from "lucide-react";
import { useState } from "react";
import { useCopyToClipboard } from "../../hooks/useCopyToClipboard";
import { useProjects } from "../../state/entities";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { AgentModelField } from "./AgentModelField";
import { Textarea } from "../ui/textarea";
import { FlowSelect } from "./FlowSelect";

type Target = { environmentId: EnvironmentId; tab: AgentTab; close: () => void };

function useSave(environmentId: EnvironmentId, close: () => void) {
  const messages = useMessages();
  const save = useAtomCommand(serverEnvironment.saveWorkflowDefinition);
  const [busy, pending] = useState(false),
    [error, fail] = useState("");
  const submit = async (input: ReturnType<typeof saveAgentAccess>) => {
    if (busy) return;
    pending(true);
    const result = await save({ environmentId, input });
    pending(false);
    if (result._tag !== "Success") fail(atomCommandFailureMessage(result, messages));
    else if (!result.value.changed) fail(result.value.problems.map((p) => p.message).join("\n"));
    else close();
  };
  return { submit, busy, error };
}
const segments = "flex gap-1 rounded-xl bg-muted p-1";
const choice =
  "flex-1 rounded-lg px-3 py-2 text-sm font-medium text-muted-foreground hover:text-foreground aria-pressed:bg-card aria-pressed:text-foreground aria-pressed:shadow-sm";
async function profilePhoto(file: File) {
  if (
    file.size > 10 * 1024 * 1024 ||
    !["image/png", "image/jpeg", "image/webp"].includes(file.type)
  )
    throw new Error("Unsupported profile photo");
  const image = await createImageBitmap(file);
  try {
    const canvas = document.createElement("canvas");
    canvas.width = canvas.height = 96;
    const size = Math.min(image.width, image.height);
    const context = canvas.getContext("2d");
    if (!context) throw new Error("Canvas unavailable");
    context.fillStyle = "#fff";
    context.fillRect(0, 0, 96, 96);
    context.drawImage(
      image,
      (image.width - size) / 2,
      (image.height - size) / 2,
      size,
      size,
      0,
      0,
      96,
      96,
    );
    return canvas.toDataURL("image/jpeg", 0.78);
  } finally {
    image.close();
  }
}

export function ProfileDetails({
  access,
  set,
}: {
  access: AgentAccess;
  set: (v: AgentAccess) => void;
}) {
  const gt = useGT();
  const [error, fail] = useState(false);
  const [loading, wait] = useState(false);
  const photo = async (file: File) => {
    wait(true);
    fail(false);
    try {
      const avatar = await profilePhoto(file);
      set({ ...access, avatar });
    } catch {
      fail(true);
    }
    wait(false);
  };
  return (
    <>
      <div className="flex items-center gap-3">
        {access.avatar?.startsWith("data:image/jpeg;base64,") ? (
          <img alt="" className="size-14 rounded-full" src={access.avatar} />
        ) : (
          <span className="grid size-14 place-items-center rounded-full bg-muted">
            <UserRound />
          </span>
        )}
        <label className="cursor-pointer rounded-lg border px-3 py-2 text-sm focus-within:ring-2 focus-within:ring-inset">
          {gt`Choose photo`}
          <input
            className="sr-only"
            disabled={loading}
            type="file"
            accept="image/jpeg,image/png,image/webp"
            onChange={(e) => {
              const file = e.target.files?.[0];
              e.target.value = "";
              if (file) void photo(file);
            }}
          />
        </label>
        {access.avatar ? (
          <Button
            variant="ghost"
            onClick={() => {
              const copy = { ...access };
              delete copy.avatar;
              set(copy);
            }}
          >{gt`Remove photo`}</Button>
        ) : null}
      </div>
      {error ? <p role="alert">{gt`Choose a JPG, PNG or WebP under 10 MB.`}</p> : null}
      <label className="grid gap-2">
        {gt`Description`}
        <Textarea
          rows={2}
          maxLength={500}
          placeholder={gt`Shown on the profile. Not sent to the model.`}
          value={access.description ?? ""}
          onChange={(e) => set({ ...access, description: e.target.value })}
        />
      </label>
    </>
  );
}
export function AgentSettings({ environmentId, tab, close, tabs }: Target & { tabs: AgentTab[] }) {
  const gt = useGT(),
    messages = useMessages(),
    l = agentAccessLabels(messages);
  const [access, set] = useState(tab.access);
  const [page, go] = useState("profile");
  const [title, rename] = useState(tab.title);
  const [role, instruct] = useState(tab.members[0]!.prompt);
  const [model, pick] = useState(tab.members[0]!.modelSelection!);
  const external = isMailbox(model);
  const duplicate = agentNameTaken(tabs, title, tab.id);
  const [library, loaded] = useState<ExtensionReply>(),
    [loadError, fail] = useState("");
  const read = useAtomCommand(serverEnvironment.extensions);
  const allowed = useAtomValue(serverEnvironment.extensions.permissionAtom(environmentId));
  const projects = useProjects().filter(
    (p) => p.environmentId === environmentId && !p.archivedAt && !p.isScratch,
  );
  const [manage, showManage] = useState(false);
  const [home, changeHome] = useState(tab.projectId);
  const workspaces = projects.filter((p) => access.allProjects || access.projectIds.includes(p.id));
  const scoped = workspaces.find((p) => p.id === home) ?? workspaces[0];
  const [loading, setLoading] = useState(false);
  const load = async (input: ExtensionRequest = { action: "listChatTools" }) => {
    if (loading || !allowed) return;
    setLoading(true);
    fail("");
    const result = await read({
      environmentId,
      input: input.action === "list" ? { action: "listChatTools" } : input,
    });
    setLoading(false);
    if (result._tag !== "Success") {
      fail(atomCommandFailureMessage(result, messages));
      return;
    }
    loaded(result.value);
    return result.value;
  };
  const rows = agentConnectorChoices(access, library);
  const { submit, busy, error } = useSave(environmentId, close);
  const pages = [
    ["profile", gt`Profile`, UserRound],
    ["projects", l.projects, Folder],
    ["tools", l.tools, Blocks],
  ] as const;
  const visiblePages = external ? pages.slice(0, 1) : pages;
  return (
    <section className="mx-auto flex min-h-0 min-w-0 w-full max-w-4xl flex-col">
      <header className="flex flex-wrap items-center justify-between gap-3 py-4">
        <div>
          <h2 className="mb-1 text-xl font-semibold">{l.settings}</h2>
          <p className="text-sm text-muted-foreground">{external ? l.inboxHelp : l.updated}</p>
        </div>
        <div className="flex items-center gap-2">
          <Button variant="ghost" onClick={close}>{gt`Cancel`}</Button>
          <Button
            disabled={busy || duplicate || !title.trim() || !model}
            onClick={() =>
              void submit(
                saveAgentAccess(
                  { ...tab, projectId: scoped?.id ?? tab.projectId },
                  {
                    ...access,
                    projectIds: access.projectIds.filter((id) => projects.some((p) => p.id === id)),
                  },
                  { title, role, model },
                ),
              )
            }
          >{gt`Save`}</Button>
        </div>
      </header>
      {error ? <p role="alert">{error}</p> : null}
      <div className="grid min-h-0 items-start gap-4 overflow-auto pb-3 @2xl:grid-cols-[13rem_1fr]">
        <div className="grid min-w-0 gap-2 rounded-3xl border bg-card/75 p-3">
          <strong className="truncate border-b px-3 py-4">{tab.title}</strong>
          {visiblePages.map(([key, label, Icon]) => (
            <button
              key={key}
              type="button"
              aria-pressed={page === key}
              className="flex items-center gap-2 rounded-xl px-3 py-3 text-left text-sm hover:bg-muted/50 aria-pressed:bg-muted aria-pressed:font-semibold"
              onClick={() => {
                go(key);
                if (key === "tools") void load();
              }}
            >
              <Icon size={16} />
              {label}
            </button>
          ))}
          {!external ? (
            <span className="px-3 py-2 text-xs text-muted-foreground">{gt`Supervised`}</span>
          ) : null}
        </div>
        <div className="grid min-h-80 content-start gap-4 rounded-3xl border bg-card/80 p-5">
          <h3 className="font-semibold">{pages.find(([key]) => key === page)?.[1]}</h3>
          {page === "profile" ? (
            <>
              <label className="grid gap-2">
                {gt`Name`}
                <Input maxLength={60} value={title} onChange={(e) => rename(e.target.value)} />
              </label>
              {duplicate ? (
                <p role="alert">
                  <strong>{gt`Name already in use`}</strong> · {gt`Choose a different name.`}
                </p>
              ) : null}
              <ProfileDetails access={access} set={set} />
              {!external ? (
                <div className="grid gap-2">
                  <strong>{gt`Model`}</strong>
                  <AgentModelField
                    environmentId={environmentId}
                    projectId={scoped?.id ?? null}
                    selection={model}
                    onChange={pick}
                    locked={busy}
                  />
                </div>
              ) : null}
              <label className="grid gap-2">
                {gt`Role and instructions`}
                <Textarea rows={5} value={role} onChange={(e) => instruct(e.target.value)} />
              </label>
            </>
          ) : page === "projects" ? (
            <>
              <div className={segments}>
                {[true, false].map((all) => (
                  <button
                    key={String(all)}
                    type="button"
                    className={choice}
                    aria-pressed={access.allProjects === all}
                    onClick={() => set({ ...access, allProjects: all })}
                  >
                    {all ? l.all : l.some}
                  </button>
                ))}
              </div>
              {access.allProjects ? <small>{l.scope}</small> : null}
              {scoped ? (
                <div className="flex flex-wrap items-center justify-between gap-3 border-b py-3">
                  <span>{gt`Working project`}</span>
                  <FlowSelect
                    label={gt`Working project`}
                    value={scoped.id}
                    options={workspaces.map((p) => [p.id, p.title])}
                    onChange={changeHome}
                  />
                </div>
              ) : null}
              <div className="divide-y">
                {projects.map((p) => (
                  <label key={p.id} className="flex items-center gap-3 py-4 text-sm">
                    <Folder size={17} />
                    <span className="flex-1 truncate">{p.title}</span>
                    <input
                      type="checkbox"
                      disabled={access.allProjects}
                      checked={access.allProjects || access.projectIds.includes(p.id)}
                      onChange={() =>
                        set({ ...access, projectIds: toggleAgentKey(access.projectIds, p.id) })
                      }
                    />
                  </label>
                ))}
              </div>
            </>
          ) : (
            <>
              <p className="text-sm text-muted-foreground">{l.automaticHint}</p>
              {loadError ? <p role="alert">{loadError}</p> : null}
              {!allowed ? (
                <p>{gt`Read only`}</p>
              ) : library?.connectors ? (
                <>
                  <div className="flex flex-wrap gap-2">
                    <Button variant="outline" size="sm" onClick={() => showManage(!manage)}>
                      {manage ? gt`Back` : l.manageTools}
                    </Button>
                    {access.disabledConnectors?.length ? (
                      <Button
                        variant="ghost"
                        size="sm"
                        onClick={() => set({ ...access, disabledConnectors: [] })}
                      >
                        {l.resetTools}
                      </Button>
                    ) : null}
                  </div>
                  {manage ? (
                    <Connectors
                      cards={library.connectors}
                      environmentId={environmentId}
                      rpc={load}
                      busy={loading}
                    />
                  ) : null}
                  {!rows.length && !manage ? (
                    <p className="text-muted-foreground">{l.toolEmpty}</p>
                  ) : null}
                  {rows.map((t) => (
                    <div key={t.id} className="flex items-center gap-3 border-t pt-4 text-sm">
                      <label className="flex flex-1 min-w-0 items-center gap-3">
                        <span className="grid min-w-0 flex-1">
                          <strong className="truncate">{t.title}</strong>
                          <small className="wrap-anywhere text-muted-foreground">
                            {t.endpoint}
                          </small>
                        </span>
                        <input
                          type="checkbox"
                          checked={t.included}
                          onChange={() => set(t.toggle())}
                        />
                      </label>
                      {t.needsSignIn && !manage ? (
                        <AgentSignIn
                          server={t.server}
                          environmentId={environmentId}
                          onComplete={() => void load()}
                        />
                      ) : null}
                    </div>
                  ))}
                </>
              ) : (
                <p>{loading ? gt`Loading…` : l.toolEmpty}</p>
              )}
            </>
          )}
        </div>
      </div>
    </section>
  );
}

export function InboxSettings({ environmentId, tab }: Pick<Target, "environmentId" | "tab">) {
  const m = useMessages(),
    gt = useGT(),
    l = agentAccessLabels(m);
  const [result, setResult] = useState<AgentMailbox>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const run = useAtomCommand(serverEnvironment.agentMailbox);
  const allowed = useAtomValue(serverEnvironment.agentMailbox.permissionAtom(environmentId));
  const { copyToClipboard, isCopied } = useCopyToClipboard({ onError: (e) => setError(e.message) });
  const folder = result?.folder;
  const [checked, setChecked] = useState(false);
  if (!allowed) return null;
  const submit = async (action: AgentMailboxInput["action"]) => {
    if (busy) return;
    setBusy(true);
    setChecked(false);
    setError("");
    setConfirm(false);
    const response = await run({
      environmentId,
      input: {
        action,
        name: tab.id,
        version: tab.version,
        ...(folder ? { generation: folder.generation } : {}),
      },
    });
    setBusy(false);
    if (response._tag === "Success") {
      setResult(response.value);
      setChecked(action === "verify");
    } else setError(atomCommandFailureMessage(response, m));
  };
  return (
    <section className="my-2 grid min-w-0 gap-2 rounded-2xl border bg-card/75 px-4 py-3 text-sm">
      <div className="flex flex-wrap items-center gap-2">
        <strong className="mr-auto">{l.inbox}</strong>
        {result ? (
          <>
            {!result.enabled && result.folderAvailable ? (
              <Button size="sm" disabled={busy} onClick={() => void submit("folder")}>
                <Folder className="size-4" />
                {l.folderCreate}
              </Button>
            ) : null}
            {confirm ? (
              <>
                <span>{l.revokeConfirm}</span>
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => setConfirm(false)}
                >{gt`Cancel`}</Button>
              </>
            ) : null}
            <Button
              size="sm"
              variant={result.enabled || result.folderAvailable ? "outline" : "default"}
              disabled={busy}
              onClick={() =>
                result.enabled && !confirm
                  ? setConfirm(true)
                  : void submit(result.enabled ? "revoke" : "issue")
              }
            >
              {folder ? l.folderDisconnect : result.enabled ? l.revoke : l.issue}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={busy}
              onClick={() => {
                setResult(undefined);
                setConfirm(false);
                setError("");
              }}
            >{gt`Close`}</Button>
          </>
        ) : (
          <Button
            disabled={busy}
            size="sm"
            variant="outline"
            onClick={() => void submit("status")}
          >{gt`Connection settings`}</Button>
        )}
      </div>
      {folder ? (
        folder.path ? (
          <div className="grid min-w-0 gap-2">
            <p className="text-xs leading-relaxed text-muted-foreground">
              {folder.verified ? l.folderResume : l.folderGuide}
            </p>
            <div className="flex min-w-0 items-center gap-2 rounded-md bg-muted/60 px-2 py-1.5">
              <code className="min-w-0 flex-1 select-all break-all text-xs">{folder.path}</code>
              <DiffFilePathCopyButton filePath={folder.path} workspaceRoot={undefined} />
            </div>
            <div className="flex flex-wrap items-center gap-2">
              <Button
                size="sm"
                variant="outline"
                onClick={() => copyToClipboard(folderInstructions(folder), undefined)}
              >
                {isCopied ? gt`Copied` : l.folderCopy}
              </Button>
              {folder.verified ? (
                <span role="status" className="text-xs text-success">
                  {l.folderVerified}
                </span>
              ) : (
                <Button size="sm" disabled={busy} onClick={() => void submit("verify")}>
                  {l.folderVerify}
                </Button>
              )}
            </div>
            {checked && !folder.verified ? (
              <p role="status" className="text-xs text-muted-foreground">
                {l.folderWaiting}
              </p>
            ) : null}
          </div>
        ) : (
          <p role="alert">{l.folderMissing}</p>
        )
      ) : result && !result.enabled && result.folderAvailable ? (
        <p className="text-xs text-muted-foreground">{l.folderHelp}</p>
      ) : result ? (
        <>
          <p className="text-xs text-muted-foreground">{l.inboxHelp}</p>
          <div className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 text-xs">
            <span>{l.browser}</span>
            <code className="select-all break-all">{result.webUrl}</code>
            <span>MCP</span>
            <code className="select-all break-all">{result.endpoint}/mcp</code>
            <span>REST</span>
            <code className="select-all break-all">{result.endpoint}/messages</code>
          </div>
          {result.token ? (
            <label className="grid gap-1 text-xs">
              {l.keyOnce}
              <Input
                readOnly
                autoComplete="off"
                value={result.token}
                onFocus={(event) => event.currentTarget.select()}
              />
            </label>
          ) : null}
        </>
      ) : null}
      {error ? <p role="alert">{error}</p> : null}
    </section>
  );
}
