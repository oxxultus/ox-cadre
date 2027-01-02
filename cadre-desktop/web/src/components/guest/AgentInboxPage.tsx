import { agentAccessLabels, exchangeInbox } from "@t3tools/client-runtime/workflows";
import type { InboxMessages } from "@t3tools/contracts";
import { useGT, useMessages } from "gt-react";
import { Inbox, Send } from "lucide-react";
import { useEffect, useState } from "react";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Textarea } from "../ui/textarea";

export function AgentInboxPage() {
  const gt = useGT();
  const l = agentAccessLabels(useMessages());
  const [key, connect] = useState("");
  const [error, fail] = useState(false);
  return (
    <main className="h-dvh overflow-auto scrollbar-gutter-both bg-background px-5 py-10 text-foreground">
      <div className="mx-auto grid max-w-2xl gap-6">
        <header className="flex items-center gap-3">
          <Inbox aria-hidden="true" size={22} />
          <h1 className="mr-auto text-xl font-semibold">Cadre · {l.inbox}</h1>
          {key ? (
            <Button
              variant="outline"
              size="sm"
              onClick={() => connect("")}
            >{gt`Disconnect`}</Button>
          ) : null}
        </header>
        {key ? (
          <ConnectedInbox
            credential={key}
            disconnect={() => {
              connect("");
              fail(true);
            }}
          />
        ) : (
          <form
            className="grid gap-4 rounded-2xl border bg-card p-6 shadow-sm"
            onSubmit={(event) => {
              event.preventDefault();
              const value = new FormData(event.currentTarget).get("key");
              if (typeof value === "string" && value.trim()) {
                connect(value.trim());
                fail(false);
              }
            }}
          >
            <label className="grid gap-2 text-sm font-medium">
              {gt`Access key`}
              <Input
                type="password"
                autoComplete="off"
                name="key"
                required
                maxLength={80}
                spellCheck={false}
              />
            </label>
            <p className="text-sm text-muted-foreground">{l.inboxHelp}</p>
            {error ? <p role="alert">{gt`Check your access key.`}</p> : null}
            <Button type="submit" className="justify-self-end">{gt`Connect`}</Button>
          </form>
        )}
      </div>
    </main>
  );
}

function ConnectedInbox({
  credential,
  disconnect,
}: {
  credential: string;
  disconnect: () => void;
}) {
  const gt = useGT();
  const [data, setData] = useState<InboxMessages>();
  const [request, refresh] = useState({ credential });
  const [failed, fail] = useState(false);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- Synchronize assigned turns with the local mailbox until the visitor disconnects.
  useEffect(() => {
    const controller = new AbortController();
    let timer: number | undefined;
    const read = async () => {
      try {
        const next = await exchangeInbox(request.credential, controller.signal);
        if (controller.signal.aborted) return;
        if (next === "denied") {
          disconnect();
          return;
        }
        if (typeof next === "object") {
          setData(next);
          fail(false);
        } else fail(true);
      } catch {
        if (!controller.signal.aborted) fail(true);
      }
      if (!controller.signal.aborted) timer = window.setTimeout(() => void read(), 6000);
    };
    void read();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [request, disconnect]);
  return (
    <>
      <div className="flex items-center justify-between gap-3">
        <strong className="break-all">{data?.agent ?? gt`Loading…`}</strong>
        <Button
          variant="ghost"
          size="sm"
          onClick={() => refresh({ credential })}
        >{gt`Refresh`}</Button>
      </div>
      {failed ? <p role="alert">{gt`Could not load messages.`}</p> : null}
      {data?.messages.length === 0 ? (
        <p
          role="status"
          className="rounded-2xl border border-dashed p-10 text-center text-muted-foreground"
        >{gt`Waiting for messages`}</p>
      ) : null}
      {data?.messages.map((message) => (
        <InboxReply
          key={message.id}
          credential={credential}
          message={message}
          sent={() => refresh({ credential })}
        />
      ))}
    </>
  );
}

function InboxReply({
  credential,
  message,
  sent,
}: {
  credential: string;
  message: InboxMessages["messages"][number];
  sent: () => void;
}) {
  const gt = useGT();
  const [busy, setBusy] = useState(false);
  const [failed, fail] = useState(false);
  const [text, setText] = useState("");
  const submit = async () => {
    if (!text.trim() || busy) return;
    setBusy(true);
    try {
      const status = await exchangeInbox(credential, AbortSignal.timeout(15000), {
        inReplyTo: message.id,
        content: text,
      });
      if (status === "sent" || status === "denied" || status === "closed") {
        sent();
        return;
      }
    } catch {
      /* A retry uses the original message ID. */
    }
    fail(true);
    setBusy(false);
  };
  return (
    <article className="grid gap-4 rounded-2xl border bg-card p-5 shadow-sm">
      <p className="text-xs text-muted-foreground">
        {message.group ? gt`Group chat` : gt`Message`}
      </p>
      <p dir="auto" className="whitespace-pre-wrap wrap-anywhere">
        {message.message}
      </p>
      <details className="text-sm text-muted-foreground" open={message.group}>
        <summary>{gt`Context`}</summary>
        <pre className="mt-2 max-h-64 overflow-auto whitespace-pre-wrap wrap-anywhere">
          {message.content}
        </pre>
      </details>
      <Textarea
        aria-label={gt`Reply`}
        rows={3}
        disabled={busy}
        value={text}
        maxLength={8192}
        onChange={(event) => setText(event.target.value)}
      />
      {failed ? <p role="alert">{gt`Could not send message.`}</p> : null}
      <div className="flex justify-end">
        <Button disabled={!text.trim() || busy} onClick={() => void submit()}>
          <Send />
          {gt`Send`}
        </Button>
      </div>
    </article>
  );
}
