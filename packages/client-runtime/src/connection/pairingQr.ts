import { readPairingAppLink } from "@t3tools/shared/remote";

const legacySchemes = new Set([
  "t3code:",
  "t3code-dev:",
  "t3code-preview:",
  "t3nitro:",
  "t3nitro-dev:",
]);

// In-app scanners also accept existing mobile QR codes without registering those OS schemes.
export function pairingUrlFromQr(payload: string): string {
  const text = payload.trim();
  const cadre = readPairingAppLink(text);
  if (cadre) return cadre;
  try {
    const url = new URL(text);
    if (legacySchemes.has(url.protocol)) return url.searchParams.get("pairingUrl")?.trim() || text;
  } catch {
    return text;
  }
  return text;
}
