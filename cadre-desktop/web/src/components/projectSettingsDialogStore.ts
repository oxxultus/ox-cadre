import { lazyRouteComponent } from "@tanstack/react-router";
import { create } from "zustand";

export const LazyProjectSettings = lazyRouteComponent(
  () => import("./settings/ProjectSettingsPanel"),
  "ProjectSettingsPanel",
);

export const useProjectSettingsDialog = create<{ projectKey: string | null }>(() => ({
  projectKey: null,
}));

export function showProjectSettings(projectKey: string | null) {
  useProjectSettingsDialog.setState({ projectKey });
}
