import { CheckIcon, CopyIcon, SquareTerminalIcon } from "lucide-react";
import { useCopyToClipboard } from "../../hooks/useCopyToClipboard";
import { thrownErrorMessage } from "@t3tools/client-runtime/errors";
import { msg, T, useMessages } from "gt-react";
import { useState } from "react";

import {
  desktopCliCommandStateAtom,
  getDesktopCliCommandBridge,
  refreshDesktopCliCommandState,
} from "~/state/desktopCliCommand";
import { useEnvironmentQuery } from "~/state/query";
import { Button } from "../ui/button";

import { stackedThreadToast, toastManager } from "../ui/toast";
import { SettingsRow } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";

const FAILURE_TITLES = {
  install: msg("Could not install cadre"),
  uninstall: msg("Could not remove cadre"),
  addToPath: msg("Could not add cadre to PATH"),
} as const;

/** The desktop `cadre` command's state, and its actions with a toast on failure. */
export function useDesktopCliCommand() {
  const m = useMessages();
  const bridge = getDesktopCliCommandBridge();
  const query = useEnvironmentQuery(bridge ? desktopCliCommandStateAtom : null);
  const [pending, setPending] = useState(false);

  const run = (action: keyof typeof FAILURE_TITLES) => {
    if (!bridge || pending) return;
    setPending(true);
    void bridge[action]()
      .then(refreshDesktopCliCommandState)
      .catch((error: unknown) => {
        toastManager.add(
          stackedThreadToast({
            type: "error",
            title: m(FAILURE_TITLES[action]),
            description:
              error instanceof Error
                ? (thrownErrorMessage(error, m) ?? error.message)
                : m(msg("Something went wrong.")),
          }),
        );
      })
      .finally(() => setPending(false));
  };

  return {
    state: bridge ? query.data : undefined,
    busy: pending || query.isPending,
    run,
  };
}

export function CliCommandSettingsRow() {
  const searchableSetting = useSearchableSetting();
  const { state, busy, run } = useDesktopCliCommand();
  const resolve = useMessages();
  const { copyToClipboard, isCopied } = useCopyToClipboard({
    target: {
      target: "command",
      unavailableMessage: msg("Clipboard API is unavailable while copying command."),
      failureMessage: msg("Failed to copy command to the clipboard."),
    },
  });

  if (!state?.supported) return null;
  const installed = state.installedPath !== null;
  const command = "cadre --help";
  const description = state.shadowedBy
    ? resolve(
        msg`Another cadre at ${{ path: state.shadowedBy }} runs first in a new terminal. Remove it to use Cadre's.`,
      )
    : state.wslDistro !== undefined
      ? !installed
        ? resolve(
            msg`Run Cadre's CLI as \`cadre\` from any terminal in WSL (${{ distro: state.wslDistro }}).`,
          )
        : state.onPath
          ? resolve(
              msg`Installed in WSL (${{ distro: state.wslDistro }}) at ${{ path: state.installedPath }}. Run ${{ command }} in a new WSL terminal to see available commands.`,
            )
          : resolve(
              msg`Installed in WSL (${{ distro: state.wslDistro }}) at ${{ path: state.installedPath }}, which is not on your PATH yet. Add its folder to your PATH to run \`cadre\`.`,
            )
      : !installed
        ? resolve(msg("Run Cadre's CLI as `cadre` from any terminal."))
        : state.onPath
          ? resolve(msg`Run ${{ command }} in a new terminal to see available commands.`)
          : state.pathSetup?.added
            ? resolve(
                msg`Installed at ${{ path: state.installedPath }} and added to PATH in ${{ file: state.pathSetup.file }}. Run ${{ command }} in a new terminal to see available commands.`,
              )
            : state.pathSetup
              ? resolve(
                  msg`Installed at ${{ path: state.installedPath }}, which is not on your PATH yet.`,
                )
              : resolve(
                  msg`Installed at ${{ path: state.installedPath }}, which is not on your PATH yet. Add its folder to your PATH to run \`cadre\`.`,
                );

  return (
    <SettingsRow
      {...searchableSetting("cli-command")}
      description={description}
      status={
        installed && state.onPath && !state.shadowedBy ? (
          <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
            {state.wslDistro === undefined ? (
              <span className="inline-flex min-w-0 items-center gap-2">
                <SquareTerminalIcon className="size-4 shrink-0" />
                <code className="min-w-0 select-text [overflow-wrap:anywhere]">
                  {state.installedPath}
                </code>
              </span>
            ) : null}
            <Button size="xs" variant="outline" onClick={() => copyToClipboard(command, undefined)}>
              {isCopied ? <CheckIcon /> : <CopyIcon />}
              {isCopied ? <T>Copied</T> : <T>Copy command</T>}
            </Button>
          </div>
        ) : null
      }
      control={
        <div className="flex flex-wrap gap-2">
          {state.pathSetup && !state.pathSetup.added ? (
            <Button size="sm" variant="outline" disabled={busy} onClick={() => run("addToPath")}>
              <T>Add to PATH</T>
            </Button>
          ) : null}
          <Button
            size="sm"
            variant="outline"
            disabled={busy || (!installed && Boolean(state.shadowedBy))}
            onClick={() => run(installed ? "uninstall" : "install")}
          >
            {installed
              ? resolve(msg({ context: "verb, uninstalls the cadre command" })`Remove`)
              : resolve(msg({ context: "verb, installs the cadre command" })`Install`)}
          </Button>
        </div>
      }
    />
  );
}
