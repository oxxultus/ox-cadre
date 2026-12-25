import { useCadreIcon } from "../hooks/useCadreIcon";

export function CadreMark({ className }: { className?: string }) {
  const [icon] = useCadreIcon();
  return (
    <img
      src={`/app-icons/${icon}.png`}
      alt=""
      aria-hidden="true"
      draggable={false}
      className={className}
    />
  );
}

export function CadreWordmark() {
  return (
    <span className="inline-flex shrink-0 items-center gap-1.5 text-lg font-semibold tracking-tight">
      <CadreMark className="size-6" />
      {"Cadre"}
    </span>
  );
}
