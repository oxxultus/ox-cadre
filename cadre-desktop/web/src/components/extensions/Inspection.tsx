import {
  extensionFindings,
  needsExtensionApproval,
  reviewModels,
} from "@t3tools/client-runtime/extensions";
import type {
  ExtensionRequest,
  ExtensionReply,
  ExtensionInspection,
  ServerProvider,
} from "@t3tools/contracts";
import { useGT, useLocale, useMessages } from "gt-react";
import { ShieldCheckIcon, ShieldAlertIcon, ScanTextIcon } from "lucide-react";
import { useState } from "react";
import { cn } from "../../lib/utils";
import { Button } from "../ui/button";
import { Checkbox } from "../ui/checkbox";
import {
  Dialog,
  DialogPopup,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
  DialogPanel,
} from "../ui/dialog";
import { Skeleton } from "../ui/skeleton";
import { Choice } from "./Choice";

export function Inspection({
  scan,
  providers,
  rpc,
  busy,
  onInstall,
  onCancel,
}: {
  scan: ExtensionInspection;
  providers: readonly ServerProvider[];
  rpc: (input: ExtensionRequest) => Promise<ExtensionReply | undefined>;
  busy: boolean;
  onInstall: (approveRisk: boolean) => Promise<void>;
  onCancel: () => void;
}) {
  const gt = useGT();
  const locale = useLocale();
  const [open, setOpen] = useState(false);
  const [consent, confirm] = useState(false);
  const [selected, select] = useState<number[]>([]);
  const [model, setModel] = useState("");
  const [review, setReview] = useState<ExtensionReply["review"]>();
  const { entry, previous, excerpts } = scan;
  const blocked = needsExtensionApproval(scan, review);
  const [approvalOpen, setApprovalOpen] = useState(false);
  const [accepted, setAccepted] = useState(false);
  const warn = entry.findings.length > 0 || review?.risk === "warn";
  const models = reviewModels(providers);
  const choice = models.find((m) => m.value === model) ?? models[0];
  const [failed, setFailed] = useState(false);
  const submit = async () => {
    if (!choice || !selected.length) return;
    const result = await rpc({
      action: "review",
      agent: choice.agent,
      model: choice.model,
      selected,
      locale: locale.split("-")[0] ?? "en",
      consent: true,
      token: scan.token,
    });
    setOpen(false);
    confirm(false);
    setFailed(!result?.review);
    if (result?.review) setReview(result.review);
  };
  const reasons = extensionFindings(useMessages());
  const Icon = blocked || warn ? ShieldAlertIcon : ShieldCheckIcon;
  return (
    <>
      <div className="flex flex-wrap items-center gap-2">
        <strong>{entry.name}</strong>
        <span className="text-muted-foreground">
          {entry.version && entry.version + " · "}
          {gt`Files`} {entry.count}
        </span>
      </div>
      <section
        className={cn(
          "flex gap-3 rounded-2xl border p-5",
          blocked
            ? "border-destructive/25 bg-destructive/5"
            : warn
              ? "border-warning/25 bg-warning/5"
              : "bg-muted/40",
        )}
      >
        <Icon
          className={cn(
            "mt-0.5 size-5 shrink-0",
            blocked ? "text-destructive" : warn ? "text-warning" : "text-success",
          )}
        />
        <div className="space-y-1">
          <h2 className="font-semibold">
            {blocked
              ? gt`Installation blocked`
              : warn
                ? gt`Review required`
                : gt`No blocking issues found`}
          </h2>
          <p className="text-muted-foreground">{gt`Files were inspected without execution. Static checks cannot guarantee runtime safety.`}</p>
        </div>
      </section>
      <div className="space-y-2 break-all text-xs text-muted-foreground">
        <div>{entry.source}</div>
        {entry.revision && (
          <div>
            {entry.verified ? gt`Verified commit` : gt`Unverified commit`} · {entry.revision}
          </div>
        )}
        <div>
          {gt`SHA-256`} · {entry.digest}
        </div>
      </div>
      {previous && (
        <section className="space-y-2">
          <h2 className="font-medium">
            {gt`Update`} · {previous.version || previous.digest.slice(0, 8)} →{" "}
            {entry.version || entry.digest.slice(0, 8)}
          </h2>
          <p className="text-muted-foreground">
            {entry.digest === previous.digest && !previous.changed
              ? gt`No changes found.`
              : gt`The previous version stays active until you install. Assign the new version again after updating.`}
          </p>
          <details>
            <summary className="cursor-pointer">{gt`Changed files and permissions`}</summary>
            <ul className="mt-2 space-y-1 text-xs">
              {scan.changed.map((f) => (
                <li key={f}>{f}</li>
              ))}
              {previous.servers.map((s) => (
                <li key={"old:" + s.name}>
                  − {s.name} · {s.url ?? s.script}
                </li>
              ))}
              {entry.servers.map((s) => (
                <li key={"new:" + s.name}>
                  + {s.name} · {s.url ?? s.script}
                </li>
              ))}
            </ul>
          </details>
        </section>
      )}
      {entry.findings.length > 0 && (
        <section>
          <h2 className="pb-3 font-medium">{gt`Findings`}</h2>
          {entry.findings.map((f) => (
            <div
              className="flex flex-wrap items-center gap-3 border-t py-3"
              key={f.code + ":" + f.file + ":" + f.line}
            >
              <span
                className={cn(
                  "text-xs font-semibold",
                  f.level === "block" ? "text-destructive" : "text-warning",
                )}
              >
                {f.level === "block" ? gt`Critical` : gt`Caution`}
              </span>
              <span>{reasons[f.code] ?? f.code}</span>
              <code className="ms-auto break-all text-xs text-muted-foreground">
                {f.file}
                {f.file && " · " + f.line}
              </code>
            </div>
          ))}
        </section>
      )}
      <section className="space-y-3 border-y py-4">
        <h2 className="font-medium">{gt`Components and permissions`}</h2>
        {entry.skills.map((s) => (
          <div key={s.name}>
            <strong>/{s.name}</strong>{" "}
            <span className="text-muted-foreground">{s.description}</span>
          </div>
        ))}
        {entry.servers.map((s) => (
          <div key={s.name} className="break-all">
            {"MCP"} · {s.name} · {s.url ?? [s.command, s.script].join(" ")}
          </div>
        ))}
        {(!previous || blocked) && (
          <p className="text-muted-foreground">
            {blocked
              ? gt`After approval, choose which projects and agents can use this item. It is never assigned automatically.`
              : gt`New items are enabled for available agents in existing and new projects. Conflicting names are skipped.`}
          </p>
        )}
      </section>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h2 className="font-medium">{gt`AI security review`}</h2>
          <p className="mt-1 max-w-lg text-muted-foreground">
            {!excerpts.length
              ? gt`No excerpts available`
              : choice
                ? gt`Optional. Check the exact excerpts before sending them to a model. Provider usage may be billed.`
                : gt`Connect Codex or Claude Code for an optional review.`}
          </p>
        </div>
        <Button
          variant="outline"
          disabled={busy || !choice || !excerpts.length || review?.risk === "block"}
          onClick={() => setOpen(true)}
        >
          <ScanTextIcon />
          {gt`Preview excerpts`}
        </Button>
      </div>
      {review && (
        <p className="whitespace-pre-wrap break-words rounded-xl bg-muted p-4">{review.summary}</p>
      )}
      {failed && (
        <p role="alert">{gt`Review did not complete. Retry or cancel this inspection.`}</p>
      )}
      {!blocked && (
        <label className="flex cursor-pointer items-center gap-2">
          <Checkbox
            checked={consent}
            disabled={busy}
            onCheckedChange={(v) => confirm(Boolean(v))}
          />
          {gt`I reviewed the source, findings and permissions.`}
        </label>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="outline" disabled={busy} onClick={onCancel}>
          {previous ? gt`Keep previous version` : gt`Cancel`}
        </Button>
        {blocked ? (
          <Button
            variant="destructive-outline"
            disabled={failed || busy}
            aria-haspopup="dialog"
            onClick={() => {
              setAccepted(false);
              setApprovalOpen(true);
            }}
          >
            {gt`Approve manually…`}
          </Button>
        ) : (
          <Button disabled={failed || !consent || busy} onClick={() => void onInstall(false)}>
            {entry.linked ? gt`Connect` : previous ? gt`Update` : gt`Install`}
          </Button>
        )}
      </div>
      {blocked && (
        <Dialog
          open={approvalOpen}
          onOpenChange={(next) => {
            if (!busy) setApprovalOpen(next);
          }}
        >
          <DialogPopup>
            <DialogHeader>
              <DialogTitle>{gt`Approve this blocked version?`}</DialogTitle>
              <DialogDescription>{gt`This item may read sensitive files, send data or run commands. Only approve it if you trust the source and understand the findings.`}</DialogDescription>
            </DialogHeader>
            <DialogPanel>
              <div className="space-y-4">
                <div className="space-y-1 break-all rounded-xl bg-muted p-3 text-sm">
                  <strong>{entry.name}</strong>
                  <p className="text-muted-foreground">{entry.source}</p>
                  <code className="text-xs text-muted-foreground">{entry.digest}</code>
                </div>
                <label className="flex cursor-pointer items-start gap-2 text-sm">
                  <Checkbox
                    checked={accepted}
                    disabled={busy}
                    onCheckedChange={(v) => setAccepted(Boolean(v))}
                  />
                  {gt`I understand the risks and approve only these files.`}
                </label>
              </div>
            </DialogPanel>
            <DialogFooter>
              <Button
                variant="outline"
                disabled={busy}
                onClick={() => setApprovalOpen(false)}
              >{gt`Cancel`}</Button>
              <Button
                variant="destructive"
                disabled={failed || busy || !accepted}
                onClick={() => {
                  setApprovalOpen(false);
                  void onInstall(true);
                }}
              >
                {entry.linked
                  ? gt`Approve and connect`
                  : previous
                    ? gt`Approve and update`
                    : gt`Approve and install`}
              </Button>
            </DialogFooter>
          </DialogPopup>
        </Dialog>
      )}
      <Dialog
        open={open}
        onOpenChange={(v) => {
          if (!busy) setOpen(v);
        }}
      >
        <DialogPopup>
          <DialogHeader>
            <DialogTitle>{gt`Review what goes to AI`}</DialogTitle>
            <DialogDescription>{gt`Only the selected excerpts and file names are sent. Check for personal or sensitive text before continuing.`}</DialogDescription>
          </DialogHeader>
          <DialogPanel>
            {busy && (
              <div role="status" className="space-y-2 py-3">
                <span className="sr-only">{gt`Reviewing…`}</span>
                <Skeleton className="h-3 w-3/4" />
                <Skeleton className="h-3 w-1/2" />
              </div>
            )}
            <div className="flex flex-col gap-4">
              <div className="flex justify-between gap-2">
                {gt`Model`}
                <Choice
                  label={gt`Model`}
                  options={models}
                  value={choice?.value ?? ""}
                  onChange={setModel}
                />
              </div>
              {excerpts.map((s, i) => (
                <div key={s.file} className="space-y-2">
                  <label className="flex items-center gap-2 break-all">
                    <Checkbox
                      disabled={busy}
                      checked={selected.includes(i)}
                      onCheckedChange={(v) =>
                        select(v ? [...selected, i] : selected.filter((n) => n !== i))
                      }
                    />
                    {s.file} · {s.line}
                  </label>
                  <pre className="max-h-36 overflow-auto whitespace-pre-wrap break-all rounded-lg bg-muted p-3 text-xs">
                    {s.body}
                  </pre>
                </div>
              ))}
            </div>
          </DialogPanel>
          <DialogFooter>
            <Button
              variant="ghost"
              disabled={busy}
              onClick={() => setOpen(false)}
            >{gt`Cancel`}</Button>
            <Button disabled={!selected.length || busy} onClick={() => void submit()}>
              {busy ? gt`Reviewing…` : gt`Send selected for review`}
            </Button>
          </DialogFooter>
        </DialogPopup>
      </Dialog>
    </>
  );
}
