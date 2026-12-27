import { readMiniAppSave, webMiniAppDocument } from "@t3tools/client-runtime/workflows";
import { expect, it, vi } from "vite-plus/test";

import { miniAppRelayDocument, miniAppSaves, readRelayMessage } from "./miniAppWebView";

it("keeps app HTML in an opaque frame and accepts saves only via that frame's relay", () => {
  const srcdoc = webMiniAppDocument({
    id: "timer",
    title: "Timer",
    author: "Iris",
    updatedAt: "",
    runId: "run",
    version: 1,
    revision: 4,
    canRestore: false,
    data: "{}",
    html: "</script><script>window.cadre.save({count:1})</script>",
  });
  const html = miniAppRelayDocument(srcdoc, "view-secret");
  expect(html.match(/<\/script>/gi)).toHaveLength(1);
  const frame = {
    contentWindow: {},
    srcdoc: "",
    setAttribute: vi.fn(),
    addEventListener: vi.fn(),
  };
  const listeners = new Map<string, (event: unknown) => void>();
  const messages: string[] = [];
  const host = {
    addEventListener: (name: string, fn: (event: unknown) => void) => listeners.set(name, fn),
    removeEventListener: (name: string) => listeners.delete(name),
    ReactNativeWebView: { postMessage: (text: string) => messages.push(text) },
  };
  const script = /<script>([\s\S]*)<\/script>/.exec(html)![1]!;
  new Function("window", "document", script)(host, {
    createElement: () => frame,
    body: { append: vi.fn() },
  });
  expect(frame.setAttribute).toHaveBeenCalledWith("sandbox", "allow-scripts");
  expect(frame.srcdoc).toBe(srcdoc);
  const data = { type: "cadre.miniApp.save", data: '{"count":1}', id: "other" };
  const post = (source: object, origin = "null") =>
    listeners.get("message")?.({ source, origin, data });
  post({});
  post(frame.contentWindow, "https://example.org");
  expect(messages).toHaveLength(0);
  post(frame.contentWindow);
  expect(messages).toHaveLength(1);
  expect(readMiniAppSave(readRelayMessage(messages[0]!, "view-secret"))).toBe(data.data);
  expect(readRelayMessage(messages[0]!, "different-view")).toBeNull();
  expect(readRelayMessage(JSON.stringify(data), "view-secret")).toBeNull();
  expect(readRelayMessage("bad message", "view-secret")).toBeNull();
  const loaded = frame.addEventListener.mock.calls[0]![1];
  loaded();
  loaded();
  post(frame.contentWindow);
  expect(messages).toHaveLength(1);
});

it("serializes rapid save snapshots on acknowledged revisions and retains the latest failed write for retry", async () => {
  const first = Promise.withResolvers<number>();
  const save = vi
    .fn<(revision: number, data: string) => Promise<number | string>>()
    .mockReturnValueOnce(first.promise)
    .mockResolvedValueOnce("offline")
    .mockResolvedValueOnce(14);
  const notify = vi.fn();
  const session = miniAppSaves(3, save, notify);
  const writing = session.send("1");
  void session.send("2");
  void session.send("3");
  expect(save.mock.calls).toEqual([[3, "1"]]);
  first.resolve(9);
  await writing;
  expect(save.mock.calls).toEqual([
    [3, "1"],
    [9, "3"],
  ]);
  expect(notify).toHaveBeenLastCalledWith({ revision: 9, saving: false, error: "offline" });
  void session.send("4");
  expect(save).toHaveBeenCalledTimes(2);
  await session.retry();
  expect(save).toHaveBeenLastCalledWith(9, "4");
  expect(notify).toHaveBeenLastCalledWith({ revision: 14, saving: false, error: "" });
});
