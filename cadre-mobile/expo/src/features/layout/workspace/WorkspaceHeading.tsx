import { useGT } from "gt-react-native";
import { AppText } from "../../../components/ui/AppText";
import { useCompactWorkspaceTabs } from "./useSystemWorkspaceTabBar";
import type { WorkspaceSearchTab } from "./workspace-tabs-state";

export function WorkspaceHeading({ tab }: { readonly tab: WorkspaceSearchTab }) {
  const gt = useGT();
  if (!useCompactWorkspaceTabs()) return null;
  const titles = {
    threads: gt({ context: "navigation tab, list of chat threads" })`Chats`,
    pullRequests: gt`Pull requests`,
    issues: gt`Issues`,
    workflows: gt({ context: "navigation tab, durable workflow runs" })`Workflows`,
    usage: gt({ context: "screen title" })`Usage`,
    settings: gt`Settings`,
  };
  return (
    <AppText
      accessibilityRole="header"
      className="font-t3-bold text-foreground"
      style={{
        fontSize: 28,
        lineHeight: 36,
        letterSpacing: -0.6,
        ...(tab === "issues" || tab === "pullRequests"
          ? { marginHorizontal: 20, marginTop: 12, marginBottom: 16 }
          : {}),
      }}
    >
      {titles[tab]}
    </AppText>
  );
}
