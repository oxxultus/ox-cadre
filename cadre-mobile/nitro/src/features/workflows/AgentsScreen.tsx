import { useAtomValue } from "@effect/atom-react";
import { View } from "nitro-ui-renderer";
import { forgeEnvironmentsAtom } from "../../state/forge.ts";
import { useListBottomPadding } from "../../ui/bottomInsets.ts";
import { NavigationBar } from "../../ui/NavigationBar.tsx";
import { ScrollPage } from "../../ui/ScrollPage.tsx";
import { useTheme } from "../../ui/theme.ts";
import { useForgeListTitle } from "../forge/forgeList.tsx";
import { AgentPanel } from "./AgentPanel.tsx";
export function AgentsScreen() {
  const theme = useTheme();
  const title = useForgeListTitle("agents");
  const environments = useAtomValue(forgeEnvironmentsAtom);
  const bottom = useListBottomPadding(28);
  return (
    <View layout={{ flex: 1 }} style={{ background: theme.screen }}>
      <NavigationBar title={title} railCompose />
      <ScrollPage paddingBottom={bottom}>
        <AgentPanel environments={environments} />
      </ScrollPage>
    </View>
  );
}
