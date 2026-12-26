import { useCadreCanvas } from "./ui/useCadreSurface";
import { StatusBar, View } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { AppActivityIndicator } from "./ui/AppActivityIndicator";
import { useAppearancePreferences } from "../features/settings/appearance/AppearancePreferencesProvider";

import { AppText as Text } from "./ui/AppText";
import { CadreMark } from "./CadreMark";

export function LoadingScreen(props: {
  readonly message: string;
  readonly embedded?: boolean;
  readonly messagePlacement?: "above-spinner" | "below-spinner";
}) {
  const { themeAppearance: colorScheme } = useAppearancePreferences();
  const insets = useSafeAreaInsets();
  const canvas = useCadreCanvas();
  const messagePlacement = props.messagePlacement ?? "below-spinner";

  return (
    <View
      className="flex-1"
      style={props.embedded ? undefined : { ...canvas, paddingTop: insets.top }}
    >
      <StatusBar barStyle={colorScheme === "dark" ? "light-content" : "dark-content"} />
      <View className="flex-1 items-center justify-center gap-5 px-6">
        <CadreMark height={44} colorClassName="accent-icon" />
        {messagePlacement === "above-spinner" ? (
          <Text className="font-t3-bold text-lg text-foreground">{props.message}</Text>
        ) : null}
        <AppActivityIndicator size="large" />
        {messagePlacement === "below-spinner" ? (
          <Text className="font-t3-bold text-lg text-foreground">{props.message}</Text>
        ) : null}
      </View>
    </View>
  );
}
