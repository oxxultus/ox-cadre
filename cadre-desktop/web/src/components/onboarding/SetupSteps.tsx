import "./SetupSteps.css";
import { useGT } from "gt-react";
import { CheckIcon } from "lucide-react";
import { cn } from "../../lib/utils";

export function SetupSteps({ step }: { readonly step: 1 | 2 | 3 | 4 | 5 }) {
  const gt = useGT();
  const steps = [gt`Language`, gt`Profile`, gt`Agents`, gt`Tools`, gt`Projects`];
  return (
    <ol
      data-cadre-panel="steps"
      className="mx-auto mb-3 flex w-fit max-w-full shrink-0 items-center justify-center gap-2 px-5 py-2.5 text-xs sm:gap-3 sm:text-sm"
    >
      {steps.map((label, index) => {
        const active = step === index + 1;
        const done = step > index + 1;
        return (
          <li
            key={label}
            aria-current={active ? "step" : undefined}
            className={cn(
              "flex min-w-0 items-center gap-2",
              active ? "font-medium text-foreground" : "text-muted-foreground",
            )}
          >
            {index > 0 ? (
              <span className="h-px w-3 shrink-0 bg-border sm:me-1 sm:w-5" aria-hidden />
            ) : null}
            <span
              aria-hidden
              data-cadre-setup-step=""
              className={cn(
                "grid size-5 shrink-0 place-items-center rounded-full text-xs tabular-nums sm:size-6",
                done || active ? "bg-foreground text-background" : "bg-muted text-muted-foreground",
              )}
            >
              {done ? <CheckIcon data-cadre-setup-done="" className="size-3.5" /> : index + 1}
            </span>
            <span className={active ? "truncate" : "max-sm:sr-only"}>{label}</span>
          </li>
        );
      })}
    </ol>
  );
}
