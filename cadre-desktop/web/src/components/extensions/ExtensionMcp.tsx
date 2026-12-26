import type { EnvironmentId } from "@t3tools/contracts";
import { ToolsSections } from "../settings/ToolsSettingsPanel";
import { useSettingsProjectGroups } from "../settings/useSettingsProjectGroups";

export default function ExtensionMcp({ environmentId }: { environmentId: EnvironmentId }) {
  const groups = useSettingsProjectGroups();
  return (
    <div className="flex min-w-0 flex-col gap-8">
      <ToolsSections environmentId={environmentId} projects={null} groups={groups} />
    </div>
  );
}
