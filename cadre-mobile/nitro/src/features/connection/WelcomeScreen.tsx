import { connectConfigured } from "../../cloud/config.ts";
import { msg } from "gt-i18n";
import { ScrollView, ScrollViewContent, Text, useRootContext, View } from "nitro-ui-renderer";

import { WelcomeIntro } from "./WelcomeIntro.tsx";
import { useMessages } from "../../i18n/messages.ts";
import { useViewControllerSize } from "../../navigation/createSheetStackNavigator.tsx";
import { Icon } from "../../ui/Icon.tsx";
import { Pressable } from "../../ui/Pressable.tsx";
import { useBottomInset } from "../../ui/bottomInsets.ts";
import { useSafeArea } from "../../ui/safeArea.ts";
import { useTheme } from "../../ui/theme.ts";

const buttonLayout = {
  minHeight: 54,
  alignSelf: "stretch",
  flexDirection: "row",
  alignItems: "center",
  justifyContent: "center",
  gap: 10,
  paddingLeft: 16,
  paddingRight: 16,
  paddingTop: 12,
  paddingBottom: 12,
} as const;

export function WelcomeScreen(props: {
  readonly onSignIn: () => void;
  readonly onPair: () => void;
}) {
  const m = useMessages();
  const theme = useTheme();
  const { height } = useViewControllerSize(useRootContext());
  const insets = useSafeArea("top", "left", "right");
  const bottomInset = useBottomInset();
  return (
    <View layout={{ flex: 1 }} style={{ background: theme.canvas }}>
      <ScrollView contentInsetAdjustmentBehavior="never" showsVerticalScrollIndicator={false}>
        <ScrollViewContent
          layout={{
            alignItems: "center",
            justifyContent: "center",
            minHeight: height,
            paddingTop: insets.top + 24,
            paddingLeft: insets.left + 20,
            paddingRight: insets.right + 20,
            paddingBottom: bottomInset + 24,
          }}
        >
          <WelcomeIntro>
            <Text
              fontSize={32}
              lineHeight={39}
              fontWeight="bold"
              color={theme.foreground}
              numberOfLines={0}
              textAlign="center"
            >
              {m(msg("Get started with Cadre"))}
            </Text>
            <Text
              fontSize={17}
              lineHeight={24}
              color={theme.muted}
              numberOfLines={0}
              textAlign="center"
              layout={{ marginTop: 12, maxWidth: 246 }}
            >
              {connectConfigured
                ? m(msg("Sign in once to connect to all your computers."))
                : m(msg("Pair with a QR code or address"))}
            </Text>
            <Pressable
              onPress={connectConfigured ? props.onSignIn : props.onPair}
              layout={{
                marginTop: 36,
                ...buttonLayout,
              }}
              style={{ background: theme.primary, cornerRadius: 18 }}
            >
              <Text
                fontSize={17}
                fontWeight="bold"
                color={theme.primaryForeground}
                numberOfLines={0}
                textAlign="center"
                layout={{ flexShrink: 1 }}
              >
                {connectConfigured
                  ? m(msg`Sign in to ${{ product: "Cadre Connect" }}`)
                  : m(msg("Add Environment"))}
              </Text>
              <Icon name="arrow.right" size={17} color={theme.primaryForeground} />
            </Pressable>
            {connectConfigured && (
              <Pressable onPress={props.onPair} layout={{ ...buttonLayout, marginTop: 6 }}>
                <View layout={{ maxWidth: "100%" }}>
                  <Text fontSize={15} color={theme.muted} numberOfLines={0} textAlign="center">
                    {m(msg("Connect locally instead"))}
                  </Text>
                  <View layout={{ height: 1 }} style={{ background: theme.border }} />
                </View>
              </Pressable>
            )}
          </WelcomeIntro>
        </ScrollViewContent>
      </ScrollView>
    </View>
  );
}
