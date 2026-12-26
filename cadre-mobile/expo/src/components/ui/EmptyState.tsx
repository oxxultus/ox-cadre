import { CadreMark } from "../CadreMark";
import { useCadrePanel } from "./useCadreSurface";
import { SymbolView } from "./AppSymbol";
import { Pressable, View } from "react-native";
import type { ReactNode } from "react";

import { AppText as Text } from "./AppText";
import { Button } from "./Button";

export function EmptyState(props: {
  readonly title: string;
  readonly detail: string;
  readonly actionLabel?: string;
  readonly onAction?: () => void;
  readonly action?: ReactNode;
  readonly branded?: boolean;
  readonly variant?: "card" | "plain";
}) {
  const panel = useCadrePanel();
  if (props.variant === "plain") {
    return (
      <View className="items-center px-6 py-8" style={{ ...panel, borderRadius: 26 }}>
        {props.branded ? (
          <View className="mb-5">
            <CadreMark height={50} colorClassName="accent-icon" />
          </View>
        ) : null}
        <Text
          textRole="title"
          className="text-center font-t3-bold text-foreground"
          style={props.branded ? { fontSize: 26, lineHeight: 34, letterSpacing: -0.5 } : undefined}
        >
          {props.title}
        </Text>
        <Text
          textRole="body"
          className="mt-2 text-center font-sans leading-normal text-foreground-muted"
        >
          {props.detail}
        </Text>
        {props.action ? (
          <View className="mt-5">{props.action}</View>
        ) : props.actionLabel && props.onAction ? (
          <View className="mt-8 w-full">
            {props.branded ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={props.actionLabel}
                onPress={props.onAction}
                className="min-h-14 flex-row items-center justify-center gap-4 rounded-[18px] bg-primary px-6 active:opacity-70"
              >
                <Text className="shrink text-center text-base font-t3-bold text-primary-foreground">
                  {props.actionLabel}
                </Text>
                <SymbolView
                  name="arrow.right"
                  size={18}
                  tintColorClassName="accent-primary-foreground"
                />
              </Pressable>
            ) : (
              <Button
                fullWidth
                icon="arrow.right"
                tone="primary"
                label={props.actionLabel}
                onPress={props.onAction}
              />
            )}
          </View>
        ) : null}
      </View>
    );
  }

  return (
    <View className="p-5" style={panel}>
      <Text textRole="headline" className="font-t3-bold text-foreground">
        {props.title}
      </Text>
      <Text textRole="footnote" className="mt-2 font-sans leading-relaxed text-foreground-muted">
        {props.detail}
      </Text>
      {props.action ? (
        <View className="mt-4 self-start">{props.action}</View>
      ) : props.actionLabel && props.onAction ? (
        <View className="mt-4 self-start">
          <Button tone="primary" label={props.actionLabel} onPress={props.onAction} />
        </View>
      ) : null}
    </View>
  );
}
