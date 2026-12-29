import { useSafeAreaInsets } from "react-native-safe-area-context";
import { ScreenScrollView } from "../../components/ui/ScreenScrollView";
import { useEnvironments } from "../../state/environments";
import { AgentPanel } from "./AgentPanel";
export function AgentsScreen() {
  const { environments } = useEnvironments();
  const insets = useSafeAreaInsets();
  return (
    <ScreenScrollView
      contentInsetAdjustmentBehavior="automatic"
      contentContainerStyle={{ paddingBottom: insets.bottom + 96 }}
    >
      <AgentPanel environments={environments} />
    </ScreenScrollView>
  );
}
