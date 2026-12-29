import { useAtomValue } from "@effect/atom-react";
import type {
  EnvironmentId,
  ProviderInstanceId,
  ModelSelection,
  ProjectId,
} from "@t3tools/contracts";
import { createModelSelection } from "@t3tools/shared/model";
import { useEnvironmentSettings } from "../../hooks/useSettings";
import { getCustomModelOptionsByInstance, selectsPlanAgent } from "../../modelSelection";
import { providerInstanceEntriesFor } from "../../providerInstances";
import { providersIgnoringCheckedAtAtom } from "../../state/server";
import { ProviderModelPicker } from "../chat/ProviderModelPicker";
import { TraitsPicker } from "../chat/TraitsPicker";
import { SETTINGS_PICKER_TRIGGER_CLASSNAME } from "../settings/settingsLayout";
export function AgentModelField({
  environmentId,
  projectId,
  selection,
  locked,
  onChange,
}: {
  environmentId: EnvironmentId;
  projectId: ProjectId | null;
  selection: ModelSelection | null | undefined;
  locked: boolean;
  onChange: (model: ModelSelection) => void;
}) {
  const settings = useEnvironmentSettings(environmentId);
  const providers = useAtomValue(providersIgnoringCheckedAtAtom(environmentId));
  const patch = ({ modelSelection }: { modelSelection: ModelSelection }) =>
    onChange(modelSelection);
  const entries = providerInstanceEntriesFor(providers, settings, projectId);

  const active = selection?.instanceId ?? entries[0]?.instanceId ?? ("" as ProviderInstanceId);
  const entry = entries.find((e) => e.instanceId === active);
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2">
      <ProviderModelPicker
        environmentId={environmentId}
        disabled={locked}
        activeInstanceId={active}
        model={selection?.model ?? ""}
        lockedProvider={null}
        instanceEntries={entries}
        modelOptionsByInstance={getCustomModelOptionsByInstance(
          settings,
          providers,
          active,
          selection?.model ?? "",
        )}
        isComposerOwned={false}
        triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
        onInstanceModelChange={(id, model) =>
          patch({ modelSelection: createModelSelection(id, model) })
        }
      />
      {selection && entry ? (
        <TraitsPicker
          provider={entry.driverKind}
          models={entry.models}
          model={selection.model}
          modelOptions={selection.options ?? []}
          allowPromptInjectedEffort={false}
          includePlanAgent={selectsPlanAgent(selection.options)}
          disabled={locked}
          triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
          onModelOptionsChange={(options) =>
            patch({
              modelSelection: createModelSelection(selection.instanceId, selection.model, options),
            })
          }
        />
      ) : null}
    </div>
  );
}
