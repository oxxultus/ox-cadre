import { cadreFace, cadreEyes } from "@t3tools/client-runtime/cadre-mark";
import "./CadreMark.css";

export function CadreMark({ className }: { className?: string | undefined }) {
  return (
    <svg
      aria-hidden="true"
      focusable="false"
      viewBox="0 0 64 40"
      className={className}
      data-cadre-mark=""
    >
      <path d={cadreFace} className="fill-foreground" />
      <path d={cadreEyes} className="fill-background" />
    </svg>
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
