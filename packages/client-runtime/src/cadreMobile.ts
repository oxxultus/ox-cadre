import {
  DEFAULT_MOBILE_THEME_ID,
  flattenThemeColor,
  themeColorWithAlpha,
  themeColorWithContrast,
  type MobileThemeAppearance,
  type MobileThemeId,
  type MobileThemeVariables,
} from "@t3tools/shared/mobileTheme";

export function cadreMobileVariables(
  id: MobileThemeId,
  appearance: MobileThemeAppearance,
  colors: MobileThemeVariables,
): MobileThemeVariables {
  const dark = appearance === "dark";
  const branded = id === DEFAULT_MOBILE_THEME_ID;
  const base = branded ? (dark ? "#161922" : "#f4f7fb") : colors["--color-screen"];
  const glass = branded ? (dark ? "#242934" : "#ffffff") : colors["--color-grouped-card"];
  const rim = branded
    ? dark
      ? themeColorWithAlpha("#d9e5ff", 0.13)
      : themeColorWithAlpha("#ffffff", 0.92)
    : themeColorWithAlpha(colors["--color-border"], 0.62);
  const surfaces = [
    glass,
    colors["--color-grouped-card"],
    ...cadreCanvasColors(id, appearance, { ...colors, "--color-screen": base }),
  ];
  const muted = themeColorWithContrast(
    branded ? (dark ? "#b2bccd" : "#596479") : colors["--color-foreground-muted"],
    surfaces,
  );

  return {
    ...colors,
    "--color-screen": base,
    ...(branded && {
      "--color-primary": dark ? "#96b9ff" : "#204ed8",
      "--color-primary-foreground": dark ? "#101a30" : "#ffffff",
      "--color-primary-text": dark ? "#b6ceff" : "#2049bf",
    }),
    "--color-thread-canvas": base,
    "--color-foreground-muted": muted,
    "--color-foreground-secondary": branded
      ? muted
      : themeColorWithContrast(colors["--color-foreground-secondary"], surfaces),
    "--color-drawer-foreground-muted": branded ? muted : colors["--color-drawer-foreground-muted"],
    "--color-glass-surface": themeColorWithAlpha(glass, dark ? 0.75 : 0.68),
    "--color-glass-fallback": themeColorWithAlpha(glass, dark ? 0.93 : 0.94),
    "--color-composer-panel": themeColorWithAlpha(base, 0.86),
    "--color-composer-surface": themeColorWithAlpha(glass, dark ? 0.88 : 0.84),
    "--color-composer-border": rim,
  };
}

// Native navigation and scroll edges still need an opaque surface beneath the gradient.
export function cadreCanvasColors(
  id: MobileThemeId,
  appearance: MobileThemeAppearance,
  colors: MobileThemeVariables,
  sidebar = false,
) {
  const dark = appearance === "dark";
  const base = colors["--color-screen"];
  const tint = (color: string, amount: number) =>
    flattenThemeColor(themeColorWithAlpha(color, amount), base);
  const [ice, iris, sea] =
    id === DEFAULT_MOBILE_THEME_ID
      ? dark
        ? (["#273851", "#302c46", "#18303a"] as const)
        : (["#cce1fa", "#e4dcf6", "#d8f0f1"] as const)
      : ([
          tint(colors["--color-focus"], 0.14),
          tint(colors["--color-md-link"], 0.1),
          tint(colors["--color-focus"], 0.08),
        ] as const);
  const stops = [ice, tint(iris, 0.46), base, sea];
  if (!sidebar) return stops;
  const drawer = flattenThemeColor(colors["--color-drawer"], base);
  return stops.map((color) => flattenThemeColor(themeColorWithAlpha(color, 0.48), drawer));
}
