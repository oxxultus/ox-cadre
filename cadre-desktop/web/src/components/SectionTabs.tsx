import { cn } from "../lib/utils";

export function SectionTabs<T extends string>({
  options,
  value,
  select,
}: {
  options: readonly { value: T; label: string }[];
  value: T;
  select: (v: T) => void;
}) {
  return (
    <div className="flex gap-7 overflow-x-auto border-b">
      {options.map((o) => (
        <button
          type="button"
          key={o.value}
          aria-pressed={value === o.value}
          onClick={() => select(o.value)}
          className={cn(
            "shrink-0 cursor-pointer border-b-2 py-3 font-medium text-sm focus-visible:ring-inset focus-visible:ring-2 focus-visible:ring-ring",
            value === o.value
              ? "border-foreground"
              : "border-transparent text-muted-foreground hover:text-foreground",
          )}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}
