import { projectMonogramColor } from "@t3tools/client-runtime/state/projects";
import type { ProjectIconColor } from "@t3tools/contracts";
import { projectMonogram } from "@t3tools/shared/projectMonogram";

export interface ProjectIdentity {
  readonly monogram: string;
  readonly color: ProjectIconColor;
}

export function deriveProjectIdentity(projectName: string): ProjectIdentity {
  return {
    monogram: projectMonogram(projectName),
    color: projectMonogramColor(projectName),
  };
}
