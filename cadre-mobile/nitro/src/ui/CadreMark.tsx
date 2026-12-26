import { Image } from "nitro-ui-renderer";

import mark from "../../../expo/assets/splash/cadre-light.png";
import { useTheme } from "./theme.ts";

export function CadreMark({ height }: { readonly height: number }) {
  const theme = useTheme();
  return (
    <Image
      image={mark}
      resizeMode="contain"
      layout={{ width: height * (64 / 40), height }}
      style={{ tintColor: theme.foreground }}
    />
  );
}
