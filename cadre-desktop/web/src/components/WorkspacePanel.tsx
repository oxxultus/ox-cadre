import { useGT } from "gt-react";
import { XIcon } from "lucide-react";
import { useEffect, useEffectEvent, type ReactNode } from "react";
import { useCloseAppModal } from "./sidebar/mainAppLocation";
import { Button } from "./ui/button";
import { SidebarInset } from "./ui/sidebar";

export function WorkspacePanel({ label, children }: { label: string; children: ReactNode }) {
  const close = useCloseAppModal();
  const onEscape = useEffectEvent((event: KeyboardEvent) => {
    if (
      event.key !== "Escape" ||
      event.defaultPrevented ||
      event.isComposing ||
      document.querySelector(
        '[aria-modal="true"],[data-slot$="popup"][data-open],[data-context-menu="true"]',
      )
    )
      return;
    if (
      event.target instanceof Element &&
      event.target.closest(
        'input,textarea,[contenteditable="true"],[role="dialog"],[data-keybinding-capture]',
      )
    )
      return;
    event.preventDefault();
    void close();
  });
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- Escape returns to the thread even when focus is on the document.
  useEffect(() => {
    window.addEventListener("keydown", onEscape);
    return () => window.removeEventListener("keydown", onEscape);
  }, []);
  return (
    <SidebarInset
      data-app-modal=""
      aria-label={label}
      tabIndex={-1}
      className="h-dvh min-h-0 overflow-hidden"
    >
      {children}
    </SidebarInset>
  );
}
export function WorkspacePanelClose() {
  const gt = useGT();
  const close = useCloseAppModal();
  return (
    <Button
      size="icon-sm"
      variant="ghost"
      aria-label={gt`Close`}
      title={gt`Close (Esc)`}
      onClick={() => void close()}
    >
      <XIcon />
    </Button>
  );
}
