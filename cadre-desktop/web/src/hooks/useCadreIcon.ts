import { CadreIconSchema, DEFAULT_CADRE_ICON } from "@t3tools/contracts";
import { useEffect } from "react";
import { useLocalStorage } from "./useLocalStorage";

export function useCadreIcon() {
  return useLocalStorage("cadre:app-icon:v1", DEFAULT_CADRE_ICON, CadreIconSchema);
}

export function useSyncCadreIcon() {
  const [icon] = useCadreIcon();
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- sync the local selection with the native Dock and browser tab on startup and changes
  useEffect(() => {
    const href = `/app-icons/${icon}.png`;
    for (const link of document.querySelectorAll<HTMLLinkElement>('link[rel="icon"]')) {
      link.href = href;
      link.type = "image/png";
      link.sizes.value = "512x512";
    }
    void window.desktopBridge?.setAppIcon?.(icon).catch((error: unknown) => {
      console.error("Could not update the Dock icon", error);
    });
  }, [icon]);
}
