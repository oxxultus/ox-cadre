import { cadreFace, cadreEyes } from "@t3tools/client-runtime/cadre-mark";
import type { ColorValue } from "react-native";
import Svg, { Path } from "react-native-svg";
import { withUniwind } from "uniwind";

const ThemedPath = withUniwind(Path);

export function CadreMark(props: {
  readonly height: number;
  readonly color?: ColorValue;
  readonly colorClassName?: string;
}) {
  const aspectRatio = 64 / 40;
  return (
    <Svg
      accessibilityLabel="Cadre"
      height={props.height}
      width={props.height * aspectRatio}
      viewBox="0 0 64 40"
    >
      <ThemedPath
        d={cadreFace + " " + cadreEyes}
        fillRule="evenodd"
        color={props.color}
        colorClassName={props.colorClassName}
        fill="currentColor"
      />
    </Svg>
  );
}
