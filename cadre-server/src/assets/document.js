// Same document-bound handshake as packages/shared/src/mcpApp.ts.
(() => {
  const host = window.parent;
  const channel = new MessageChannel();
  const port = channel.port1;
  const post = port.postMessage.bind(port);
  const close = port.close.bind(port);
  const check = new Event("t3-mcp-app-document-check");
  const dispatch = document.dispatchEvent.bind(document);
  let live = true;
  let confirmed = false;
  document.addEventListener(
    check.type,
    (event) => {
      if (event === check) confirmed = true;
    },
    true,
  );
  document.currentScript.remove();
  const stop = () => {
    if (!live) return;
    live = false;
    post({ closed: true });
    close();
  };
  window.addEventListener(
    "pagehide",
    (event) => {
      if (event.isTrusted) stop();
    },
    true,
  );
  const setTheme = (theme) => {
    if (theme === "light" || theme === "dark") document.documentElement.style.colorScheme = theme;
  };
  setTheme(new URLSearchParams(location.search).get("t3-color-scheme"));
  port.onmessage = ({ data }) => {
    if (!live || !data) return;
    confirmed = false;
    dispatch(check);
    if (!confirmed) return stop();
    if ("alive" in data) return post({ alive: data.alive });
    const message = data.message;
    if (message?.jsonrpc === "2.0") {
      setTheme(
        message.method === "ui/notifications/host-context-changed"
          ? message.params?.theme
          : message.result?.hostContext?.theme,
      );
    }
    const event = new MessageEvent("message", { data: message, origin: data.origin });
    Object.defineProperty(event, "source", { value: host });
    window.dispatchEvent(event);
  };
  host.postMessage({ t3: "t3-mcp-app-document", proof: "__PROOF__" }, "*", [channel.port2]);
  try {
    void document.cookie;
  } catch (error) {
    if (error?.name === "SecurityError") {
      Object.defineProperty(document, "cookie", {
        configurable: true,
        get: () => "",
        set: () => {},
      });
    }
  }
})();
