import * as Schema from "effect/Schema";
import { useGT } from "gt-react";
import { FolderOpenIcon } from "lucide-react";
import { useLocalStorage } from "../hooks/useLocalStorage";
import { usePrimaryEnvironment } from "../state/environments";
import { Button } from "./ui/button";
import { toastManager } from "./ui/toast";

export function useProjectLocation(primary: ReturnType<typeof usePrimaryEnvironment> | undefined) {
  const gt = useGT();
  const environmentId = primary?.environmentId;
  const defaultPath = primary?.serverConfig?.newProjectsRoot;
  const [saved, setSaved] = useLocalStorage(
    `cadre:new-project-directory:${environmentId ?? ""}`,
    "",
    Schema.String,
  );
  const desktop = window.desktopBridge;
  const available = Boolean(
    defaultPath &&
    desktop?.pickFolder &&
    primary?.serverConfig?.environment.platform.os === "darwin",
  );
  const override = available && saved && saved !== defaultPath ? saved : undefined;
  const path = override ?? defaultPath;
  const choose = async (initialPath = path) => {
    if (!available || !initialPath) return null;
    try {
      return await desktop?.pickFolder({ initialPath });
    } catch {
      toastManager.add({ type: "error", title: gt`Couldn't open the folder picker` });
      return null;
    }
  };
  return { available, environmentId, path, override, choose, setSaved };
}

export function ProjectLocation() {
  const gt = useGT();
  const location = useProjectLocation(usePrimaryEnvironment());
  if (!location.available) return null;
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2 py-3">
      <div className="min-w-0 flex-1 basis-52">
        <div className="font-medium text-sm">{gt`New projects`}</div>
        <div dir="ltr" className="mt-1 break-all text-muted-foreground text-sm">
          {location.path}
        </div>
      </div>
      {location.override ? (
        <Button
          size="sm"
          variant="ghost"
          onClick={() => location.setSaved("")}
        >{gt`Reset to default`}</Button>
      ) : null}
      <Button
        size="sm"
        variant="outline"
        onClick={async () => {
          const folder = await location.choose();
          if (folder) location.setSaved(folder);
        }}
      >
        <FolderOpenIcon />
        {gt`Choose folder`}
      </Button>
    </div>
  );
}
