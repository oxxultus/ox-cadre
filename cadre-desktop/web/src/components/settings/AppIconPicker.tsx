import { SharedTooltipTrigger } from "../ui/shared-tooltip";
import { useGT } from "gt-react";
import { useCadreIcon } from "../../hooks/useCadreIcon";
import { SettingsSection } from "./settingsLayout";

export function AppIconPicker() {
  const gt = useGT();
  const [icon, select] = useCadreIcon();
  const shapes = { stack: gt`Stack`, duo: gt`Duo`, arc: gt`C frame` };
  const finishes = [gt`Titanium`, gt`Amber`, gt`Jade`, gt`Coral`, gt`Lime`, gt`Orchid`];
  const tones = { D: gt`Dark`, L: gt`Light` };
  const shape = icon.slice(0, -3) as keyof typeof shapes;
  const finish = icon.slice(-2);
  return (
    <SettingsSection
      id="app-icon"
      variant="plain"
      title={gt`App icon`}
      headerAction={
        <span className="text-sm text-muted-foreground">
          {shapes[shape]} · {finishes[Number(finish[1]) - 1]}
        </span>
      }
    >
      <div className="grid gap-4 border-t py-4">
        <div className="flex gap-1">
          {Object.entries(shapes).map(([id, label]) => (
            <button
              key={id}
              type="button"
              aria-pressed={id === shape}
              onClick={() => select(`${id}-${finish}`)}
              className="cursor-pointer rounded-lg px-3 py-2 text-sm text-muted-foreground hover:bg-foreground/5 aria-pressed:bg-foreground/[0.07] aria-pressed:text-foreground"
            >
              {label}
            </button>
          ))}
        </div>
        {Object.entries(tones).map(([tone, label]) => (
          <div key={tone} className="flex flex-col gap-2 sm:flex-row sm:items-center sm:gap-6">
            <span className="w-18 text-sm text-muted-foreground">{label}</span>
            <div className="grid min-w-0 flex-1 grid-cols-6 gap-1 sm:gap-3">
              {finishes.map((name, i) => {
                const id = `${shape}-${tone}${i + 1}`;
                const title = `${shapes[shape]} · ${label} · ${name}`;
                return (
                  <SharedTooltipTrigger
                    key={id}
                    label={title}
                    render={
                      <button
                        type="button"
                        aria-label={title}
                        aria-pressed={icon === id}
                        onClick={() => select(id)}
                        className="aspect-square w-full max-w-20 cursor-pointer rounded-2xl p-0.5 hover:bg-foreground/5 aria-pressed:bg-foreground/5 aria-pressed:ring-2 aria-pressed:ring-foreground/80 aria-pressed:ring-inset"
                      />
                    }
                  >
                    <img
                      src={`/app-icons/${id}.png`}
                      alt=""
                      draggable={false}
                      className="size-full"
                    />
                  </SharedTooltipTrigger>
                );
              })}
            </div>
          </div>
        ))}
      </div>
    </SettingsSection>
  );
}
