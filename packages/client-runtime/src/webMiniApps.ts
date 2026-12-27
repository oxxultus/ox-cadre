import type { WebMiniApp } from "@t3tools/contracts";

const SAVE = "cadre.miniApp.save";
const MAX_DATA = 64 * 1024;

// Mount only in an opaque-origin iframe with sandbox="allow-scripts". The parent
// binds saves to its selected app and revision, never to an ID supplied by HTML.
export function webMiniAppDocument(app: WebMiniApp): string {
  const encoded = JSON.stringify(app.data).replaceAll("<", "\\u003c");
  return [
    "<!doctype html><meta charset=utf-8>",
    "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src blob: data:; base-uri 'none'; form-action 'none'; frame-src 'none'; worker-src 'none'; connect-src 'none'\">",
    '<meta name="referrer" content="no-referrer"><meta name="viewport" content="width=device-width, initial-scale=1">',
    "<style>body{font-family:system-ui,sans-serif;overflow-wrap:anywhere}button,input{font:inherit}button{cursor:pointer}</style>",
    "<script>(()=>{let data=" + encoded + ";",
    "Object.defineProperty(window,'cadre',{value:Object.freeze({load:()=>JSON.parse(data),save:value=>{",
    "const next=JSON.stringify(value);if(!next||new TextEncoder().encode(next).length>" +
      MAX_DATA +
      ")throw Error('Invalid mini app data');",
    "if(next!==data){data=next;parent.postMessage({type:'" +
      SAVE +
      "',data},'*')}}})});})();</script>",
    app.html,
  ].join("");
}

export function readMiniAppSave(value: unknown): string | null {
  if (
    typeof value !== "object" ||
    value === null ||
    !("type" in value) ||
    value.type !== SAVE ||
    !("data" in value) ||
    typeof value.data !== "string" ||
    value.data.length > MAX_DATA ||
    new TextEncoder().encode(value.data).length > MAX_DATA
  )
    return null;
  try {
    JSON.parse(value.data);
    return value.data;
  } catch {
    return null;
  }
}
