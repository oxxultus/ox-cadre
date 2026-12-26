import { DEFAULT_MOBILE_THEME_ID } from "@t3tools/shared/mobileTheme";
import { cadreCanvasColors } from "@t3tools/client-runtime/cadre-mobile";

import { useAppearancePreferences } from "../../features/settings/appearance/AppearancePreferencesProvider";
import { useControlTheme } from "./useControlTheme";

export function useCadreCanvas(sidebar = false, preview?: "dark" | "light") {
  const { themeAppearance, themeVariablesByAppearance, themeIds } = useAppearancePreferences();
  const colorScheme = preview ?? themeAppearance;
  const themeId = themeIds[colorScheme];
  const colors = themeVariablesByAppearance[colorScheme];
  const [start, middle, base, end] = cadreCanvasColors(themeId, colorScheme, colors, sidebar);
  const dark = colorScheme === "dark";
  const backdrop = dark
    ? "radial-gradient(ellipse at 6% 4%, #30466a 0%, transparent 56%), radial-gradient(ellipse at 98% 6%, #322b50 0%, transparent 51%), radial-gradient(ellipse at 97% 94%, #193847 0%, transparent 55%), radial-gradient(ellipse at 5% 90%, #30232f 0%, transparent 46%)"
    : "radial-gradient(ellipse at 6% 5%, #c4e2ff 0%, transparent 54%), radial-gradient(ellipse at 95% 5%, #e5dcfb 0%, transparent 53%), radial-gradient(ellipse at 94% 92%, #caeff0 0%, transparent 54%), radial-gradient(ellipse at 4% 94%, #f9eae3 0%, transparent 46%)";
  return {
    backgroundColor: sidebar ? colors["--color-drawer"] : colors["--color-screen"],
    backgroundImage:
      themeId === DEFAULT_MOBILE_THEME_ID && !sidebar
        ? backdrop
        : `linear-gradient(150deg, ${start} 0%, ${middle} 32%, ${base} 61%, ${end} 100%)`,
  };
}

export function useCadrePanel() {
  const { colors, colorScheme } = useControlTheme();
  return {
    backgroundColor: colors["--color-glass-surface"],
    borderWidth: 1,
    borderColor: colors["--color-composer-border"],
    borderRadius: 22,
    boxShadow:
      colorScheme === "light" ? "0 5px 16px rgba(27,43,82,0.045)" : "0 5px 16px rgba(0,0,0,0.14)",
  };
}
