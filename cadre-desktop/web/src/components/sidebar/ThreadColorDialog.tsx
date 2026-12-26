import type { ProjectIconColor } from "@t3tools/contracts";
import { useGT } from "gt-react";
import { CircleOffIcon } from "lucide-react";
import { IconColorPalette } from "../IconColorPalette";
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
          <IconColorPalette label={gt`Thread color`} color={color} onSelect={select} />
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
