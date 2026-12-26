import type { ReactNode } from "react";
import { View } from "react-native";
import { useControlTheme } from "../../../components/ui/useControlTheme";

export function WorkspaceCardRow(props: {
  readonly plain?: boolean;
  readonly first: boolean;
  readonly last: boolean;
  readonly children: ReactNode;
}) {
  const { colors } = useControlTheme();
  if (props.plain) return props.children;
  const top = props.first ? 22 : 0;
  const bottom = props.last ? 22 : 0;
  return (
    <View
      style={{
        marginHorizontal: 16,
        marginTop: props.first ? 12 : 0,
        overflow: "hidden",
        backgroundColor: colors["--color-glass-surface"],
        borderColor: colors["--color-composer-border"],
        borderLeftWidth: 1,
        borderRightWidth: 1,
        borderTopWidth: props.first ? 1 : 0,
        borderBottomWidth: props.last ? 1 : 0,
        borderTopLeftRadius: top,
        borderTopRightRadius: top,
        borderBottomLeftRadius: bottom,
        borderBottomRightRadius: bottom,
        paddingBottom: props.last ? 6 : 0,
      }}
    >
      {props.children}
    </View>
  );
}
