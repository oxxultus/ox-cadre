import { useAtomValue } from "@effect/atom-react";
import { Atom } from "effect/reactivity";
import { msg, type Msg } from "gt-i18n";

import { useMessages } from "../../i18n/messages.ts";
import { appAtomRegistry } from "../../state/registry.ts";
import { IssuesScreen } from "../issues/IssuesScreen.tsx";
import { PullRequestsScreen } from "../pull-requests/PullRequestsScreen.tsx";
import { AgentsScreen } from "../workflows/AgentsScreen.tsx";

export type ForgeList = "pulls" | "issues" | "agents";

export const forgeListAtom = Atom.make<ForgeList>("pulls").pipe(Atom.keepAlive);

export function selectForgeList(list: ForgeList): void {
  appAtomRegistry.set(forgeListAtom, list);
}

const LABELS: Record<ForgeList, string | Msg> = {
  pulls: msg("Pull requests"),
  issues: msg({ context: "screen title, list of issues" })`Issues`,
  agents: msg("Agents"),
};

/** The forge tab's leading title, a dropdown between pull requests, issues, and agents. */
export function useForgeListTitle(list: ForgeList) {
  const m = useMessages();
  return {
    text: m(LABELS[list]),
    menu: {
      items: (Object.keys(LABELS) as ForgeList[]).map((id) => ({
        id,
        title: m(LABELS[id]),
        group: m(msg({ context: "menu section, pull requests or issues" })`List`),
        on: id === list,
      })),
      onSelect: (id: string) => selectForgeList(id as ForgeList),
    },
  };
}

/** The forge tab root: pull requests, issues, or agents, switched from the title menu. */
export function ForgeListScreen() {
  const list = useAtomValue(forgeListAtom);
  if (list === "agents") return <AgentsScreen />;
  return list === "pulls" ? <PullRequestsScreen /> : <IssuesScreen />;
}
