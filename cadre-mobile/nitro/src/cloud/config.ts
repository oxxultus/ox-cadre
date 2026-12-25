import { normalizeSecureRelayUrl } from "@t3tools/shared/relayUrl";

declare const __CADRE_CONNECT__: {
  readonly key?: string;
  readonly template?: string;
  readonly relay?: string;
  readonly hosted?: string;
};

const config = typeof __CADRE_CONNECT__ === "undefined" ? {} : __CADRE_CONNECT__;
export const CLERK_PUBLISHABLE_KEY = config.key?.trim() ?? "";
export const CLERK_RELAY_JWT_TEMPLATE = config.template?.trim() ?? "";
export const RELAY_URL = normalizeSecureRelayUrl(config.relay ?? "") ?? "";
export const HOSTED_APP_URL = normalizeSecureRelayUrl(config.hosted ?? "");
export const connectConfigured = Boolean(
  CLERK_PUBLISHABLE_KEY && CLERK_RELAY_JWT_TEMPLATE && RELAY_URL,
);
