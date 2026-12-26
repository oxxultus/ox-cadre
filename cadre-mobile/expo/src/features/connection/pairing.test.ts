import { buildPairingAppLink, resolveRemotePairingTarget } from "@t3tools/shared/remote";
import { describe, expect, it } from "vite-plus/test";

import { buildPairingUrl, extractPairingUrlFromQrPayload, parsePairingUrl } from "./pairing";

describe("buildPairingUrl", () => {
  it("uses HTTP for a schemeless IP address", () => {
    expect(buildPairingUrl("192.168.1.100:3773", "pairing-token")).toBe(
      "http://192.168.1.100:3773/#token=pairing-token",
    );
  });

  it("keeps HTTPS as the default for a schemeless hostname", () => {
    expect(buildPairingUrl("remote.example.com", "pairing-token")).toBe(
      "https://remote.example.com/#token=pairing-token",
    );
  });

  it("pairs with the address's own origin when the address carries a query", () => {
    const pairingUrl = buildPairingUrl(
      "https://remote.example.com/?host=https%3A%2F%2Fother.example.com",
      "pairing-token",
    );

    expect(pairingUrl).toBe("https://remote.example.com/#token=pairing-token");
    expect(resolveRemotePairingTarget({ pairingUrl })).toEqual({
      credential: "pairing-token",
      httpBaseUrl: "https://remote.example.com/",
      wsBaseUrl: "wss://remote.example.com/",
    });
  });
});

describe("extractPairingUrlFromQrPayload", () => {
  it("resolves a Cadre QR code to the same authenticated target as its direct URL", () => {
    const url = buildPairingUrl("192.168.1.100:3773", "device+one/=");
    const qr = buildPairingAppLink(url);
    expect(resolveRemotePairingTarget({ pairingUrl: extractPairingUrlFromQrPayload(qr) })).toEqual(
      resolveRemotePairingTarget({ pairingUrl: url }),
    );
    const other = qr.replace("//pair?", "//threads?");
    expect(() => extractPairingUrlFromQrPayload(other)).toThrow();
  });

  it("rejects unrelated links, missing grants, and insecure redirects before pairing", () => {
    for (const data of [
      "plain text",
      "https://example.org/reset#token=other",
      "https://example.org/pair",
      "file:///pair#token=x",
      "https://user@example.org/pair#token=x",
      "https://example.org/pair?host=http%3A%2F%2F192.168.1.8#token=x",
    ]) {
      expect(() => extractPairingUrlFromQrPayload(data)).toThrow();
    }
    const hosted = "https://example.org/pair?host=https%3A%2F%2Fmac.example.ts.net#token=x";
    expect(extractPairingUrlFromQrPayload(hosted)).toBe(hosted);
  });
  it.each(["t3code", "cadre", "cadre-dev", "cadre-preview", "cadre-nitro", "cadre-nitro-dev"])(
    "unwraps %s:// deep links that carry an encoded pairing url",
    (scheme) => {
      expect(
        extractPairingUrlFromQrPayload(
          `${scheme}://pair?pairingUrl=https%3A%2F%2Fremote.example.com%2Fpair%23token%3Dpairing-token`,
        ),
      ).toBe("https://remote.example.com/pair#token=pairing-token");
    },
  );
});

describe("parsePairingUrl", () => {
  it("reads hosted pairing links into backend host fields", () => {
    expect(
      parsePairingUrl(
        "https://app.t3.codes/pair?host=https%3A%2F%2Fdesktop.tailnet.ts.net%2F#token=pairing-token",
      ),
    ).toEqual({
      host: "https://desktop.tailnet.ts.net",
      code: "pairing-token",
    });
  });
});
