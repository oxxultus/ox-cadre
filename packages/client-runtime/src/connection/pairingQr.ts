import { readPairingAppLink, resolveRemotePairingTarget } from "@t3tools/shared/remote";

const legacySchemes = new Set([
  "t3code:",
  "t3code-dev:",
  "t3code-preview:",
  "t3nitro:",
  "t3nitro-dev:",
]);

// Scans connect immediately. Never treat an arbitrary URL, login token, or app link as a grant.
export function pairingUrlFromQr(payload: string): string {
  try {
    const text = payload.trim();
    const outer = new URL(text);
    const wrapped =
      readPairingAppLink(text) ??
      (legacySchemes.has(outer.protocol) &&
      outer.host === "pair" &&
      (outer.pathname === "" || outer.pathname === "/")
        ? outer.searchParams.get("pairingUrl")?.trim()
        : null);
    const pairingUrl = wrapped ?? text;
    const url = new URL(pairingUrl);
    if (
      (url.protocol !== "https:" && url.protocol !== "http:") ||
      url.username ||
      url.password ||
      (url.pathname !== "/pair" && url.pathname !== "/pair/" && !(wrapped && url.pathname === "/"))
    )
      return "";

    const target = new URL(resolveRemotePairingTarget({ pairingUrl }).httpBaseUrl);
    if (
      target.username ||
      target.password ||
      (url.protocol === "https:" && target.protocol !== "https:")
    )
      return "";
    return pairingUrl;
  } catch {
    return "";
  }
}
