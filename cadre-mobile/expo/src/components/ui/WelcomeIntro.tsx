import type { ReactNode } from "react";
import { View } from "react-native";

import { CadreMark } from "../CadreMark";
import { useCadrePanel } from "./useCadreSurface";

export function WelcomeIntro({ children }: { readonly children: ReactNode }) {
  const panel = useCadrePanel();
  return (
    <View
      className="w-full max-w-[460px] items-center px-6 pb-5 pt-9"
      style={{ ...panel, borderRadius: 26 }}
    >
      <View className="mb-6">
        <CadreMark height={50} colorClassName="accent-icon" />
      </View>
      {children}
    </View>
  );
}
