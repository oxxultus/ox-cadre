import { useAtomValue } from "@effect/atom-react";
import { agentAccessLabels, agentToolPrompts } from "@t3tools/client-runtime/workflows";
import type { EnvironmentId, WorkflowQuestion } from "@t3tools/contracts";
import { useMessages } from "gt-react";
import { useState } from "react";
import { formatEnvironmentQueryError } from "../../state/query";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { useMcpSignInDialog } from "../chat/McpSignInDialog";
import { Button } from "../ui/button";

export function AgentSignIn({
  environmentId,
  server,
  onComplete,
}: {
  environmentId: EnvironmentId;
  server: string;
  onComplete?: () => void;
}) {
  const m = useMessages();
  const l = agentAccessLabels(m);
  const start = useAtomCommand(serverEnvironment.mcpGatewaySignInStart, { reportFailure: false });
  const complete = useAtomCommand(serverEnvironment.mcpGatewaySignInComplete, {
    reportFailure: false,
  });
  const { begin, dialog } = useMcpSignInDialog({
    server,
    start: async () => {
      const result = await start({ environmentId, input: { server } });
      return result._tag === "Failure"
        ? { ok: false, message: formatEnvironmentQueryError(result.cause, m) }
        : { ok: true, value: result.value.authorizationUrl };
    },
    complete: async (callbackUrl) => {
      const result = await complete({ environmentId, input: { server, callbackUrl } });
      if (result._tag === "Failure")
        return { ok: false, message: formatEnvironmentQueryError(result.cause, m) };
      onComplete?.();
      return { ok: true, value: result.value };
    },
  });
  return (
    <>
      <Button size="sm" variant="outline" onClick={() => void begin()}>
        {l.signIn}
      </Button>
      {dialog}
    </>
  );
}

export function AgentToolPrompts({
  environmentId,
  questions,
  runId,
}: {
  environmentId: EnvironmentId;
  questions: readonly WorkflowQuestion[];
  runId: string;
}) {
  const m = useMessages();
  const l = agentAccessLabels(m);
  const [error, fail] = useState("");
  const [busy, setBusy] = useState(false);
  const answer = useAtomCommand(serverEnvironment.answerWorkflowQuestion);
  const allowed = useAtomValue(serverEnvironment.extensions.permissionAtom(environmentId));
  const prompts = agentToolPrompts(questions, runId);
  if (!prompts.length) return null;
  const send = async (name: string, choice: string) => {
    setBusy(true);
    fail("");
    const result = await answer({ environmentId, input: { runId, name, choice } });
    if (result._tag === "Failure") fail(formatEnvironmentQueryError(result.cause, m));
    setBusy(false);
  };
  return (
    <div className="grid max-h-64 gap-2 overflow-y-auto" role="status">
      {prompts.map((p) => (
        <div key={p.name} className="grid gap-2 rounded-2xl border bg-card p-4 text-sm">
          <strong className="wrap-anywhere">
            {p.agent} · {p.title}
          </strong>
          {p.signIn ? (
            <div className="flex items-center justify-between gap-3">
              <span className="text-muted-foreground">{l.signInHint}</span>
              {allowed ? <AgentSignIn environmentId={environmentId} server={p.server} /> : null}
            </div>
          ) : (
            <>
              <pre className="whitespace-pre-wrap wrap-anywhere text-xs">{p.body}</pre>
              {allowed ? (
                <div className="flex gap-2">
                  <Button size="sm" disabled={busy} onClick={() => void send(p.name, "Allow once")}>
                    {l.allow}
                  </Button>
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={busy}
                    onClick={() => void send(p.name, "Decline")}
                  >
                    {l.decline}
                  </Button>
                </div>
              ) : null}
            </>
          )}
        </div>
      ))}
      {error ? <p role="alert">{error}</p> : null}
    </div>
  );
}
