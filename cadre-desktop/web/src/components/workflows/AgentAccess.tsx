import { useAtomValue } from "@effect/atom-react";
import { Link } from "@tanstack/react-router";
import { atomCommandFailureMessage } from "@t3tools/client-runtime/state/runtime";
import {
  agentAccessLabels,
  agentNameTaken,
  saveAgentAccess,
  agentToolList,
  agentToolRequest,
  agentTools,
  toggleAgentKey,
  boardRows,
  toggleBoardItem,
  saveMiniApp,
  type AgentTab,
  type AppData,
  type MiniApp,
  type AgentMessageOptions,
} from "@t3tools/client-runtime/workflows";
import type { AgentAccess, EnvironmentId, ExtensionReply } from "@t3tools/contracts";
import { useMessages, useGT } from "gt-react";
import {
  UserRound,
  Folder,
  Blocks,
  LayoutGrid,
  ArrowUpRight,
  NotebookPen,
  ListChecks,
  Check,
} from "lucide-react";
import { useState } from "react";
import { useProjects } from "../../state/entities";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { AgentModelField } from "./WorkflowEditor";
import { Textarea } from "../ui/textarea";
import { FlowSelect } from "./FlowSelect";

type Target = { environmentId: EnvironmentId; tab: AgentTab; close: () => void };

function useSave(environmentId: EnvironmentId, close: () => void) {
  const messages = useMessages();
  const save = useAtomCommand(serverEnvironment.saveWorkflowDefinition);
  const [busy, pending] = useState(false),
    [error, fail] = useState("");
  const submit = async (
    input: ReturnType<typeof saveAgentAccess> | ReturnType<typeof saveMiniApp>,
  ) => {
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
  const duplicate = agentNameTaken(tabs, title, tab.id);
  const [library, loaded] = useState<ExtensionReply>(),
    [loadError, fail] = useState("");
  const read = useAtomCommand(serverEnvironment.extensions);
  const allowed = useAtomValue(serverEnvironment.extensions.permissionAtom(environmentId));
  const projects = useProjects().filter(
    (p) => p.environmentId === environmentId && !p.archivedAt && !p.isScratch,
  );
  const [project, select] = useState("");
  const [home, changeHome] = useState(tab.projectId);
  const workspaces = projects.filter((p) => access.allProjects || access.projectIds.includes(p.id));
  const scoped = workspaces.find((p) => p.id === home) ?? workspaces[0];
  const [loading, setLoading] = useState(false);
  const load = async (id: string) => {
    if (loading || !allowed) return;
    select(id);
    setLoading(true);
    fail("");
    loaded(undefined);
    const result = await read({ environmentId, input: agentToolRequest(id) });
    if (result._tag === "Success") loaded(result.value);
    else fail(atomCommandFailureMessage(result, messages));
    setLoading(false);
  };
  const rows = library ? agentToolList({ ...tab, projectId: project }, library) : [];
  const keys = rows.map((t) => t.key);
  const included = access.tools[project] ?? (project ? undefined : []);
  const { submit, busy, error } = useSave(environmentId, close);
  const pages = [
    ["profile", gt`Profile`, UserRound],
    ["projects", l.projects, Folder],
    ["tools", l.tools, Blocks],
    ["mini", gt`Project board and notes`, LayoutGrid],
  ] as const;
  return (
    <section className="mx-auto flex min-h-0 min-w-0 w-full max-w-4xl flex-col">
      <header className="flex flex-wrap items-center justify-between gap-3 py-4">
        <div>
          <h2 className="mb-1 text-xl font-semibold">{l.settings}</h2>
          <p className="text-sm text-muted-foreground">{l.updated}</p>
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
          {pages.map(([key, label, Icon]) => (
            <button
              key={key}
              type="button"
              aria-pressed={page === key}
              className="flex items-center gap-2 rounded-xl px-3 py-3 text-left text-sm hover:bg-muted/50 aria-pressed:bg-muted aria-pressed:font-semibold"
              onClick={() => {
                go(key);
                if (key === "tools" && !library) void load(project);
              }}
            >
              <Icon size={16} />
              {label}
            </button>
          ))}
          <span className="px-3 py-2 text-xs text-muted-foreground">{gt`Supervised`}</span>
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
          ) : page === "mini" ? (
            <>
              {(["board", "notes"] as const).map((k) => (
                <div key={k} className="flex flex-wrap items-center gap-3 border-t py-4 text-sm">
                  {k === "notes" ? <NotebookPen size={19} /> : <ListChecks size={19} />}
                  <strong className="mr-auto">{l[k]}</strong>
                  <div className={segments}>
                    {(["off", "read", "write"] as const).map((v) => (
                      <button
                        type="button"
                        key={v}
                        className={choice}
                        aria-pressed={access[k] === v}
                        onClick={() => set({ ...access, [k]: v })}
                      >
                        {l[v]}
                      </button>
                    ))}
                  </div>
                </div>
              ))}
            </>
          ) : (
            <>
              <p className="text-sm text-muted-foreground">{project ? l.hint : l.personalHint}</p>
              <div className="flex flex-wrap items-center gap-3">
                <FlowSelect
                  label={gt`Project`}
                  value={project}
                  options={[["", l.personal], ...workspaces.map((p) => [p.id, p.title] as const)]}
                  onChange={(id) => void load(id)}
                />
                <Link className="inline-flex items-center gap-1 text-sm underline" to="/extensions">
                  {gt`Tools`}
                  <ArrowUpRight size={15} />
                </Link>
              </div>
              {loadError ? (
                <p role="alert">{loadError}</p>
              ) : !allowed ? (
                <p>{gt`Read only`}</p>
              ) : loading ? (
                <p>{gt`Loading…`}</p>
              ) : library ? (
                <>
                  {project ? (
                    <label className="flex items-center gap-2 text-sm">
                      <input
                        type="checkbox"
                        checked={!included}
                        onChange={() => set(agentTools(access, project, included ? null : keys))}
                      />
                      {l.inherit}
                    </label>
                  ) : (
                    <>
                      {included?.length ? (
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => set(agentTools(access, "", null))}
                        >
                          {l.clearTools}
                        </Button>
                      ) : null}
                      {!rows.length ? (
                        <p className="text-sm text-muted-foreground">{l.toolEmpty}</p>
                      ) : null}
                    </>
                  )}
                  {rows.map((t) => (
                    <label key={t.key} className="flex items-center gap-3 border-t pt-4 text-sm">
                      <span className="grid min-w-0 flex-1">
                        <strong className="truncate">{t.name}</strong>
                        <small className="wrap-anywhere text-muted-foreground">{t.info}</small>
                      </span>
                      <input
                        type="checkbox"
                        checked={(included ?? keys).includes(t.key)}
                        onChange={() =>
                          set(agentTools(access, project, toggleAgentKey(included ?? keys, t.key)))
                        }
                      />
                    </label>
                  ))}
                </>
              ) : null}
            </>
          )}
        </div>
      </div>
    </section>
  );
}

export function MiniApps({
  environmentId,
  tab,
  close,
  apps,
  choose,
  canEdit,
}: Target & { apps: AppData; choose: (v: AgentMessageOptions) => void; canEdit: boolean }) {
  const l = agentAccessLabels(useMessages()),
    gt = useGT();
  const [kind, pick] = useState<MiniApp>(tab.access.board !== "off" ? "board" : "notes");
  const [snapshot] = useState(apps);
  const [body, change] = useState(snapshot[kind]?.body ?? "");
  const { submit, busy, error } = useSave(environmentId, close);
  const revision = snapshot[kind]?.revision ?? 0;
  const dirty = body !== (snapshot[kind]?.body ?? "");
  const attach = (append: boolean) => {
    choose({ miniApp: kind, appRevision: revision, append });
    close();
  };
  return (
    <aside className="my-3 grid max-h-[55vh] gap-3 overflow-y-auto rounded-2xl border bg-card/80 p-4">
      <div className="flex flex-wrap items-center gap-2">
        {(["board", "notes"] as const)
          .filter((k) => tab.access[k] !== "off")
          .map((k) => (
            <Button
              key={k}
              size="sm"
              disabled={dirty || busy}
              variant={kind === k ? "default" : "ghost"}
              onClick={() => {
                pick(k);
                change(snapshot[k]?.body ?? "");
              }}
            >
              {l[k]}
            </Button>
          ))}
        <span className="ml-auto text-sm">{l[tab.access[kind]]}</span>
        <Button variant="ghost" size="sm" onClick={close}>{gt`Close`}</Button>
      </div>
      {kind === "board"
        ? boardRows(body).map((r) => (
            <label key={r.index} className="flex items-center gap-2 text-sm wrap-anywhere">
              <input
                type="checkbox"
                disabled={!canEdit || busy}
                checked={r.checked}
                onChange={() => change(toggleBoardItem(body, r.index))}
              />
              {r.title}
            </label>
          ))
        : null}
      <Textarea
        aria-label={l[kind]}
        value={body}
        rows={4}
        readOnly={!canEdit}
        onChange={(e) => change(e.target.value)}
      />
      {error ? <p role="alert">{error}</p> : null}
      <div className="flex flex-wrap justify-end gap-2">
        {dirty ? (
          <Button
            disabled={busy}
            onClick={() => void submit(saveMiniApp(tab.projectId, kind, body, revision))}
          >
            <Check />
            {gt`Save`}
          </Button>
        ) : (
          <>
            <Button variant="outline" onClick={() => attach(false)}>
              {l.attach}
            </Button>
            {tab.access[kind] === "write" && canEdit ? (
              <Button onClick={() => attach(true)}>{l.append}</Button>
            ) : null}
          </>
        )}
      </div>
    </aside>
  );
}
