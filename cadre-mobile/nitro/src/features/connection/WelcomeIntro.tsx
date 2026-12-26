import type { ReactNode } from "react";
import { View } from "nitro-ui-renderer";

import { CadreMark } from "../../ui/CadreMark.tsx";
import { useTheme } from "../../ui/theme.ts";

export function WelcomeIntro({ children }: { readonly children: ReactNode }) {
  const theme = useTheme();
  return (
    <View
      layout={{
        width: "100%",
        maxWidth: 460,
        alignItems: "center",
        padding: 24,
        paddingTop: 36,
        paddingBottom: 20,
        borderWidth: 1,
      }}
      style={{ ...theme.panel, cornerRadius: 26 }}
    >
      <View layout={{ marginBottom: 24 }}>
        <CadreMark height={50} />
      </View>
      {children}
    </View>
  );
}
