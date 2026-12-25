import { T } from "gt-react";
import { cn } from "~/lib/utils";

import { CommandBlock } from "./CommandBlock";

export function InstallT3Commands({
  command,
  className,
}: {
  readonly command: string;
  readonly className?: string;
}) {
  return (
    <div className={cn("space-y-2", className)}>
      <p className="text-xs text-muted-foreground">
        <T>Run this command on the computer with Cadre installed.</T>
      </p>
      <CommandBlock command={command.replace(/^t3(?=\s)/, "cadre")} />
    </div>
  );
}
