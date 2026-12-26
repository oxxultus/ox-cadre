import type { ProjectIconColor } from "@t3tools/contracts";
import { useGT, useMessages } from "gt-react";
import { CheckIcon, CircleOffIcon } from "lucide-react";
import { cn } from "~/lib/utils";
import { PROJECT_ICON_COLORS } from "../../projectIconColors";
import { Button } from "../ui/button";
import {
  Dialog,
  DialogDescription,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";

export function ThreadColorDialog({
  title,
  color,
  onChange,
  onClose,
}: {
  title: string;
  color: ProjectIconColor | null;
  onChange: (value: ProjectIconColor | null) => Promise<void>;
  onClose: () => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const select = (value: ProjectIconColor | null) => {
    onClose();
    if (value !== color) void onChange(value);
  };
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogPopup className="max-w-[25rem]">
        <DialogHeader>
          <DialogTitle>{gt`Thread color`}</DialogTitle>
          <DialogDescription>
            <span className="block truncate pe-5">{title}</span>
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          <div
            role="group"
            aria-label={gt`Thread color`}
            className="grid grid-cols-9 justify-items-center gap-y-2 py-1"
          >
            {PROJECT_ICON_COLORS.map((option) => (
              <button
                key={option.value}
                type="button"
                aria-label={m(option.label)}
                aria-pressed={color === option.value}
                className="flex aspect-square w-full max-w-9 items-center justify-center rounded-full outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                onClick={() => select(option.value)}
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
                    <CheckIcon
                      aria-hidden
                      className="size-4 text-white drop-shadow-sm"
                      strokeWidth={3}
                    />
                  )}
                </span>
              </button>
            ))}
          </div>
          <div className="border-t pt-3">
            <Button variant="ghost" size="sm" disabled={!color} onClick={() => select(null)}>
              <CircleOffIcon aria-hidden />
              {gt`Clear color`}
            </Button>
          </div>
        </DialogPanel>
      </DialogPopup>
    </Dialog>
  );
}
