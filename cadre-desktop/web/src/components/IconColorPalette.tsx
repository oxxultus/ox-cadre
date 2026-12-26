import type { ProjectIconColor } from "@t3tools/contracts";
import { useMessages } from "gt-react";
import { CheckIcon } from "lucide-react";
import { cn } from "~/lib/utils";
import { PROJECT_ICON_COLORS } from "../projectIconColors";

export function IconColorPalette({
  label,
  color,
  onSelect,
}: {
  label: string;
  color: ProjectIconColor | null;
  onSelect: (value: ProjectIconColor) => void;
}) {
  const m = useMessages();
  return (
    <div
      role="group"
      aria-label={label}
      className="grid grid-cols-9 justify-items-center gap-y-2 py-1"
    >
      {PROJECT_ICON_COLORS.map((option) => (
        <button
          key={option.value}
          type="button"
          aria-label={m(option.label)}
          aria-pressed={color === option.value}
          className="flex aspect-square w-full max-w-9 items-center justify-center rounded-full outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
          onClick={() => onSelect(option.value)}
        >
          <span
            className={cn(
              "grid size-5 place-items-center rounded-full sm:size-6",
              option.swatchClassName,
              color === option.value &&
                "ring-2 ring-foreground/80 ring-offset-2 ring-offset-popover",
            )}
          >
            {color === option.value && (
              <CheckIcon aria-hidden className="size-4 text-white drop-shadow-sm" strokeWidth={3} />
            )}
          </span>
        </button>
      ))}
    </div>
  );
}
