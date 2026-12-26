import { useAuth } from "@clerk/expo";
import { useAtomValue } from "@effect/atom-react";
import { useIsFocused, useNavigation } from "@react-navigation/native";
import type { NativeStackNavigationProp } from "@react-navigation/native-stack";
import { useGT } from "gt-react-native";
import { useEffect, useRef, useState } from "react";
import { Pressable, StatusBar, StyleSheet, View } from "react-native";
import Animated, { FadeIn } from "react-native-reanimated";
import { useSafeAreaInsets } from "react-native-safe-area-context";

import { AppActivityIndicator } from "../../components/ui/AppActivityIndicator";
import { SymbolView } from "../../components/ui/AppSymbol";
import { AppText as Text } from "../../components/ui/AppText";
import { ScreenScrollView } from "../../components/ui/ScreenScrollView";
import { useCadreCanvas } from "../../components/ui/useCadreSurface";
import { WelcomeIntro } from "../../components/ui/WelcomeIntro";
import { useControlTheme } from "../../components/ui/useControlTheme";
import { releaseLaunchSplashForWelcome } from "../../lib/launch-splash";
import { resetRootStack } from "../../lib/root-stack-reset";
import { rootNavigationRef, whenRootNavigationReady } from "../../lib/rootNavigation";
import { environmentCatalog } from "../../connection/catalog";
import { accountSheetPresentedAtom, openAccount } from "../layout/account-presentation";

export function WelcomeRouteScreen() {
  const gt = useGT();
  const navigation = useNavigation<NativeStackNavigationProp<ReactNavigation.RootParamList>>();
  const insets = useSafeAreaInsets();
  const signIn = gt`Sign in to ${{ product: "Cadre Connect" }}`;
  const pair = gt`Connect locally instead`;
  const focused = useIsFocused();
  const accountPresented = useAtomValue(accountSheetPresentedAtom);
  const { colors, colorScheme } = useControlTheme();
  const canvas = useCadreCanvas();
  const { isSignedIn } = useAuth({ treatPendingAsSignedOut: false });
  const paired = useAtomValue(
    environmentCatalog.catalogValueAtom,
    (catalog) => catalog.entries.size > 0,
  );

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- React mounts Welcome before iOS presents it; hiding the launch splash before then shows what is under it.
  useEffect(
    () =>
      navigation.addListener("transitionEnd", (event) => {
        if (event.data.closing) return;
        releaseLaunchSplashForWelcome();
        uncoverSignOut?.();
      }),
    [navigation],
  );

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- Clerk and pairing finish outside this screen. Leave any link or subsequent setup sheet in control.
  useEffect(() => {
    if (accountPresented) return;
    if (focused) {
      if (isSignedIn || paired) navigation.goBack();
      return;
    }
    const routes = navigation.getState()?.routes;
    if (
      isSignedIn &&
      routes?.at(-2)?.name === "Welcome" &&
      routes.at(-1)?.name === "SettingsAuth"
    ) {
      resetRootStack(navigation, (state) => ({
        ...state,
        index: state.index - 2,
        routes: state.routes.slice(0, -2),
      }));
    }
  }, [accountPresented, focused, isSignedIn, navigation, paired]);

  if (isSignedIn) {
    return (
      <View className="flex-1 items-center justify-center" style={canvas}>
        <AppActivityIndicator />
      </View>
    );
  }

  return (
    <View className="flex-1" style={canvas}>
      {focused ? (
        <StatusBar barStyle={colorScheme === "dark" ? "light-content" : "dark-content"} />
      ) : null}
      <ScreenScrollView
        contentInsetAdjustmentBehavior="never"
        showsVerticalScrollIndicator={false}
        alwaysBounceVertical={false}
        contentContainerStyle={{
          flexGrow: 1,
          justifyContent: "center",
          alignItems: "center",
          paddingTop: insets.top + 24,
          paddingHorizontal: 20,
          paddingBottom: Math.max(insets.bottom, 20) + 24,
        }}
      >
        <WelcomeIntro>
          <Text
            accessibilityRole="header"
            className="text-center font-t3-bold"
            style={{
              fontSize: 32,
              lineHeight: 39,
              letterSpacing: -1.25,
              color: colors["--color-foreground"],
            }}
          >
            {gt`Welcome to ${{ product: "Cadre" }}`}
          </Text>
          <Text
            className="mt-3 max-w-[246px] text-center"
            style={{ fontSize: 17, lineHeight: 24, color: colors["--color-foreground-muted"] }}
          >
            {gt`Sign in once to connect to all your computers.`}
          </Text>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel={signIn}
            onPress={openAccount}
            className="mt-9 min-h-[54px] w-full flex-row items-center justify-center gap-2.5 rounded-[18px] px-4 py-3 active:opacity-75"
            style={{ backgroundColor: colors["--color-primary"] }}
          >
            <Text
              className="shrink text-center font-t3-bold"
              style={{ fontSize: 17, color: colors["--color-primary-foreground"] }}
            >
              {signIn}
            </Text>
            <SymbolView
              name="arrow.right"
              size={17}
              weight="semibold"
              tintColor={colors["--color-primary-foreground"]}
            />
          </Pressable>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel={pair}
            accessibilityHint={gt`Pair with a QR code or address`}
            onPress={() => navigation.navigate("ConnectionsNew", { mode: "direct" })}
            className="mt-1.5 min-h-[54px] w-full items-center justify-center px-4 py-3 active:opacity-70"
          >
            <Text
              className="text-center underline"
              style={{
                fontSize: 15,
                color: colors["--color-foreground-muted"],
                textDecorationColor: colors["--color-border"],
              }}
            >
              {pair}
            </Text>
          </Pressable>
        </WelcomeIntro>
      </ScreenScrollView>
    </View>
  );
}

const SIGN_OUT_FADE_MS = 250;
const SIGN_OUT_COVER_MS = 4_000;
const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
let uncoverSignOut: (() => void) | null = null;

/**
 * Signing out removes the account's environments in the background. With none left the app has
 * nothing to show, so it fades to Welcome's background and opens Welcome behind it. Welcome's
 * route cannot fade itself: a modal cross-dissolve dims both screens over the black window.
 */
export function WelcomeAfterSignOut() {
  const { isSignedIn } = useAuth({ treatPendingAsSignedOut: false });
  const empty = useAtomValue(environmentCatalog.catalogValueAtom, (catalog) =>
    catalog.isReady ? catalog.entries.size === 0 : undefined,
  );
  const canvas = useCadreCanvas();
  const accountPresented = useAtomValue(accountSheetPresentedAtom);
  const wasSignedIn = useRef(false);
  const [cover, setCover] = useState<"hidden" | "fading" | "ready">("hidden");
  const covering = cover !== "hidden";

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- Clerk and the catalog change outside React; a sign-out that empties the catalog starts the cover.
  useEffect(() => {
    if (isSignedIn) wasSignedIn.current = true;
    if (isSignedIn !== false || !empty || !wasSignedIn.current) return;
    wasSignedIn.current = false;
    setCover("fading");
  }, [empty, isSignedIn]);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- keep the cover until Welcome reports its native presentation has finished.
  useEffect(() => {
    if (!covering) return;
    const uncover = () => setCover("hidden");
    uncoverSignOut = uncover;
    let cancelled = false;
    void wait(SIGN_OUT_FADE_MS).then(() => {
      if (!cancelled) setCover("ready");
    });
    const limit = setTimeout(uncover, SIGN_OUT_COVER_MS);
    return () => {
      cancelled = true;
      clearTimeout(limit);
      if (uncoverSignOut === uncover) uncoverSignOut = null;
    };
  }, [covering]);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- UIKit cannot present Welcome until the account sheet has finished dismissing.
  useEffect(() => {
    if (cover !== "ready" || accountPresented) return;
    whenRootNavigationReady(() =>
      resetRootStack(rootNavigationRef, (state) => {
        const home = state.routes.find((route) => route.name === "Home") ?? { name: "Home" };
        return { ...state, index: 1, routes: [home, { name: "Welcome" }] };
      }),
    );
  }, [accountPresented, cover]);

  if (!covering) return null;
  return (
    <Animated.View
      entering={FadeIn.duration(SIGN_OUT_FADE_MS)}
      style={[StyleSheet.absoluteFill, canvas]}
    />
  );
}
