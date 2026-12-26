import { CheckIcon } from "lucide-react";
import { useGT } from "gt-react";
import { useCadreIcon } from "../../hooks/useCadreIcon";
import { SettingsSection } from "./settingsLayout";

export function AppIconPicker() {
  const gt = useGT();
  const [icon, select] = useCadreIcon();
  const shapes = { stack: gt`Stack`, duo: gt`Duo`, arc: gt`C frame` };
  const finishes = [gt`Titanium`, gt`Amber`, gt`Jade`, gt`Coral`, gt`Lime`, gt`Orchid`];
  const tones = { L: gt`Light`, D: gt`Dark` };
  const shape = icon.slice(0, -3) as keyof typeof shapes;
  const finish = icon.slice(-2);
  return (
    <SettingsSection
      id="app-icon"
      variant="plain"
      title={gt`App icon`}
      headerAction={
        <span className="text-sm text-muted-foreground">
          {shapes[shape]} · {tones[finish[0] as keyof typeof tones]} ·{" "}
          {finishes[Number(finish[1]) - 1]}
        </span>
      }
    >
      <div className="@container/icons grid gap-5 border-t py-4">
        <div className="flex flex-wrap gap-1">
          {Object.entries(shapes).map(([id, label]) => (
            <button
              key={id}
              type="button"
              aria-pressed={id === shape}
              onClick={() => select(`${id}-${finish}`)}
              className="flex cursor-pointer items-center gap-1.5 rounded-xl px-2 py-1.5 text-sm text-muted-foreground hover:bg-foreground/5 aria-pressed:bg-foreground/[0.07] aria-pressed:text-foreground"
            >
              <img
                src={`/app-icons/${id}-${finish}.png`}
                className="size-7"
                alt=""
                draggable={false}
              />
              {label}
            </button>
          ))}
        </div>
        {Object.entries(tones).map(([tone, label]) => (
          <div key={tone} className="flex flex-col gap-2">
            <span className="text-sm font-medium">{label}</span>
            <div className="grid min-w-0 grid-cols-3 gap-1 @min-[26rem]/icons:grid-cols-6 @min-[36rem]/icons:gap-3">
              {finishes.map((name, i) => {
                const id = `${shape}-${tone}${i + 1}`;
                const title = `${shapes[shape]} · ${label} · ${name}`;
                return (
                  <button
                    key={id}
                    type="button"
                    aria-label={title}
                    aria-pressed={icon === id}
                    onClick={() => select(id)}
                    className="relative flex min-w-0 cursor-pointer flex-col items-center gap-1 rounded-2xl p-1.5 text-muted-foreground transition-colors hover:bg-foreground/5 aria-pressed:bg-foreground/[0.06] aria-pressed:text-foreground aria-pressed:ring-1 aria-pressed:ring-foreground/40 aria-pressed:ring-inset motion-reduce:transition-none"
                  >
                    <img
                      src={`/app-icons/${id}.png`}
                      alt=""
                      draggable={false}
                      className="aspect-square w-full max-w-18"
                    />
                    <span className="max-w-full truncate text-xs">{name}</span>
                    {icon === id ? (
                      <span className="absolute top-1 right-1 grid size-4.5 place-items-center rounded-full bg-foreground text-background ring-2 ring-background">
                        <CheckIcon aria-hidden className="size-3" strokeWidth={2.5} />
                      </span>
                    ) : null}
                  </button>
                );
              })}
            </div>
          </div>
        ))}
      </div>
    </SettingsSection>
  );
}
