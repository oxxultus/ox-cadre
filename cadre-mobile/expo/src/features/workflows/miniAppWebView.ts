// Android exposes ReactNativeWebView to every frame. Only the outer document knows
// the per-view secret. The child gets an opaque origin and no native authority.
export function miniAppRelayDocument(srcdoc: string, secret: string) {
  const literal = (value: string) => JSON.stringify(value).replaceAll("<", "\\u003c");
  return `<!doctype html><html><head>
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; frame-src about:; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; base-uri 'none'; form-action 'none'; connect-src 'none'">
<style>html,body{margin:0;height:100%}iframe{display:block;width:100%;height:100%;border:0}</style>
</head><body><script>(function(){
const frame=document.createElement("iframe");
frame.setAttribute("sandbox","allow-scripts");
frame.setAttribute("referrerpolicy","no-referrer");
frame.setAttribute("allow","camera 'none'; microphone 'none'; geolocation 'none'; clipboard-read 'none'; clipboard-write 'none'");
let loaded=false;
function receive(event){
  if(event.source!==frame.contentWindow||event.origin!=="null")return;
  const message=event.data;
  if(!message||typeof message.type!=="string"||typeof message.data!=="string")return;
  window.ReactNativeWebView.postMessage(JSON.stringify({secret:${literal(secret)},message:{type:message.type,data:message.data}}));
}
window.addEventListener("message",receive);
frame.addEventListener("load",function(){
  if(loaded)window.removeEventListener("message",receive);
  loaded=true;
});
frame.srcdoc=${literal(srcdoc)};
document.body.append(frame);
})();</script></body></html>`;
}

export function readRelayMessage(text: string, secret: string): unknown {
  try {
    const value: unknown = JSON.parse(text);
    if (
      value &&
      typeof value === "object" &&
      "secret" in value &&
      value.secret === secret &&
      "message" in value
    ) {
      return value.message;
    }
  } catch {
    return null;
  }
  return null;
}

export type SaveStatus = { revision: number; saving: boolean; error: string };

// A running WebView must survive the query refresh caused by its own writes.
// Save full snapshots in order, keeping only the newest while a write is pending.
export function miniAppSaves(
  revision: number,
  save: (revision: number, data: string) => Promise<number | string>,
  notify: (status: SaveStatus) => void,
) {
  let pending: string | null = null;
  let writing = false;
  let failed = false;
  async function flush() {
    if (writing || pending === null) return;
    writing = true;
    failed = false;
    notify({ revision, saving: true, error: "" });
    while (pending !== null) {
      const data: string = pending;
      pending = null;
      const result = await save(revision, data);
      if (typeof result === "string") {
        pending ??= data;
        failed = true;
        writing = false;
        notify({ revision, saving: false, error: result });
        return;
      }
      revision = result;
    }
    writing = false;
    notify({ revision, saving: false, error: "" });
  }
  return {
    send(data: string) {
      pending = data;
      if (!failed) return flush();
    },
    retry: flush,
  };
}
