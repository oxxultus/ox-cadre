export const MOBILE_APP_ID = "com.oxxultus.cadre.mobile";
export const THREAD_LINK_PREFIX = "/threads/";

export function mobileLinkAssociations(env: {
  readonly CADRE_APPLE_TEAM_ID?: string | undefined;
  readonly CADRE_ANDROID_SHA256?: string | undefined;
}) {
  const team = env.CADRE_APPLE_TEAM_ID?.trim();
  const fingerprint = env.CADRE_ANDROID_SHA256?.trim().toUpperCase();
  if (team && !/^[A-Z0-9]{10}$/.test(team)) throw new Error("Invalid CADRE_APPLE_TEAM_ID");
  if (fingerprint && !/^(?:[0-9A-F]{2}:){31}[0-9A-F]{2}$/.test(fingerprint))
    throw new Error("Invalid CADRE_ANDROID_SHA256");

  return {
    apple: team
      ? {
          applinks: {
            apps: [],
            details: [{ appID: `${team}.${MOBILE_APP_ID}`, paths: [`${THREAD_LINK_PREFIX}*`] }],
          },
        }
      : undefined,
    android: fingerprint
      ? [
          {
            relation: ["delegate_permission/common.handle_all_urls"],
            target: {
              namespace: "android_app",
              package_name: MOBILE_APP_ID,
              sha256_cert_fingerprints: [fingerprint],
            },
          },
        ]
      : undefined,
  };
}
