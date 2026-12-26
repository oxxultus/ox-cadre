import { cadreEyes, cadreFace } from "../../packages/client-runtime/src/cadreMark.ts";

const finishes = [
  ["#e2effe", "#a9c5eb", "#7786bf", "#243659"],
  ["#fff2d4", "#ffc67c", "#e5872d", "#64320e"],
  ["#c4fff5", "#5ce1ce", "#0b9c9a", "#004d51"],
  ["#ffe4e2", "#ff9f9e", "#ee5573", "#702939"],
  ["#f0ffd2", "#b4e668", "#69a430", "#315121"],
  ["#f3e5ff", "#c9a5ff", "#9658ee", "#482a83"],
] as const;
export const shapes = ["stack", "duo", "arc"] as const;
type Layer = "tile" | "full" | "foreground" | "background" | "mask";

function gradient(id: string, colors: readonly string[], angle = 90) {
  return `<linearGradient id="${id}" x1="0" y1=".5" x2="1" y2=".5" gradientTransform="rotate(${angle} .5 .5)">${colors.map((c, i) => `<stop offset="${i / (colors.length - 1)}" stop-color="${c}"/>`).join("")}</linearGradient>`;
}

export function glassIcon(
  shape: (typeof shapes)[number],
  tone: "D" | "L",
  index: number,
  layer: Layer = "tile",
) {
  const [ice, mid, edge, deep] = finishes[index]!;
  const dark = tone === "D";
  const tile = layer === "tile";
  const adaptive = layer === "foreground" || layer === "mask";
  const radius = tile ? 190 : 0;
  const frame = `width="860" height="860" rx="${radius}"`;
  const face = (
    x: number,
    y: number,
    scale: number,
  ) => `<g transform="translate(${x} ${y}) scale(${scale}) translate(-32 -20)">
 <path d="${cadreFace}" fill="url(#lens)" stroke="url(#line)" stroke-width="1.15"/>
 <path d="M4 18Q4 5 18 3.5 Q32 2 46 3.5 Q55 4 58 10 C44 7 23 19 4 18Z" fill="#fff" opacity=".105"/>
 <path d="M8 31 C16 39 48 39 56 31" stroke="${mid}" stroke-width=".7" opacity=".48" fill="none"/>
 <path d="${cadreEyes}" fill="url(#eye)"/></g>`;
  const stack = `<g stroke="url(#line)" stroke-width="7">
 <rect x="192" y="183" width="476" height="282" rx="135" fill="url(#sheet)"/>
 <rect x="138" y="259" width="584" height="335" rx="158" fill="url(#sheet)"/>
 </g>${face(430, 477, 10.55)}`;
  const duo = `${face(328, 333, 7.95)}${face(526, 531, 8.1)}`;
  const arc = `<path d="M635 230 A287 287 0 1 0 635 630" fill="none" stroke="url(#line)" stroke-width="110" stroke-linecap="round"/>
 <path d="M635 230 A287 287 0 1 0 635 630" fill="none" stroke="url(#sheet)" stroke-width="97" stroke-linecap="round"/>
 ${face(475, 430, 8.75)}`;
  const symbol = shape === "stack" ? stack : shape === "duo" ? duo : arc;
  return `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
 <defs>
 ${gradient("body", dark ? [deep, "#162233", "#10121d", deep] : ["#ffffff", ice, mid, ice], 62)}
 ${gradient("sheet", dark ? [ice, edge, deep] : ["#fff", mid, edge], 78)}
 ${gradient("lens", ["#59677e", "#212a3d", "#0d1220", "#060911", "#182339"], 85)}
 ${gradient("eye", ["#fff", "#fff", ice])}
 ${gradient("line", ["#fff", ice, edge, mid, "#fff"], 58)}
 ${gradient("glint", ["#fff", ice, "#fff"], -30)}
 <clipPath id="clip"><rect ${frame}/></clipPath>
 <filter id="shadow" x="-50%" y="-50%" width="200%" height="210%"><feGaussianBlur stdDeviation="21"/></filter>
 <radialGradient id="light" cx=".21" cy=".04" r=".9"><stop stop-color="#fff" stop-opacity=".78"/><stop offset="1" stop-color="${mid}" stop-opacity="0"/></radialGradient>
 </defs>
 <g transform="${tile ? "translate(82 82)" : adaptive ? "translate(102 102) scale(.9535)" : "scale(1.191)"}">
 ${
   adaptive
     ? ""
     : `${tile ? `<rect y="24" ${frame} fill="#060f24" opacity=".26" filter="url(#shadow)"/>` : ""}
 <g clip-path="url(#clip)">
 <rect ${frame} fill="url(#body)"/>
 <path d="M-30 710C260 370 570 780 900 120V920H-30Z" fill="${edge}" opacity=".36"/>
 <path d="M-40 700C300 480 594 800 920 264V920H-40Z" fill="url(#sheet)" opacity=".52"/>
 <path d="M-20 836C355 524 680 938 922 410V932H-20Z" fill="url(#body)" opacity=".8"/>
 <path d="M-80 410Q70 -55 900 87V-10H-80Z" fill="#fff" opacity=".16"/>
 <rect ${frame} fill="url(#light)" opacity="${dark ? 0.33 : 0.96}"/>
 ${
   tile
     ? `<rect x="7" y="7" width="846" height="846" rx="183" fill="none" stroke="url(#line)" stroke-width="14" opacity=".88"/>
 <rect x="21" y="21" width="818" height="818" rx="170" fill="none" stroke="url(#glint)" stroke-width="4" opacity=".63"/>`
     : ""
 }
 </g>`
 }
 ${layer === "background" ? "" : layer === "mask" ? `<path d="${cadreFace} ${cadreEyes}" transform="translate(110 230) scale(10)" fill="white" fill-rule="evenodd"/>` : `<g transform="translate(0 33)" opacity=".46" filter="url(#shadow)"><rect x="115" y="267" width="630" height="392" rx="190" fill="${deep}"/></g>${symbol}`}
 </g></svg>`;
}
