import { loadRepoEnv } from "../../../scripts/lib/public-config.ts";

interface BuildOptions {
  readonly transform?: { readonly define?: Readonly<Record<string, string>> };
}

/**
 * Dev mode outputs ESM for HMR, which leaves `import.meta.env` in the bundle, and Hermes cannot
 * parse it. Release builds strip it on their own.
 */
export default function stripImportMetaEnv(context: { readonly mode: string }) {
  const env = loadRepoEnv();
  const connect = {
    relay: env.CADRE_RELAY_URL,
    key: env.CADRE_CLERK_PUBLISHABLE_KEY,
    template: env.CADRE_CLERK_JWT_TEMPLATE,
    hosted: env.CADRE_HOSTED_APP_URL,
  };
  return {
    name: "t3-strip-import-meta-env",
    options(options: BuildOptions) {
      return {
        ...options,
        transform: {
          ...options.transform,
          define: {
            ...options.transform?.define,
            __CADRE_CONNECT__: JSON.stringify(connect),
            __CADRE_HOSTED_APP_URL__: JSON.stringify(connect.hosted ?? ""),
            ...(context.mode === "development" ? { "import.meta.env": "undefined" } : {}),
          },
        },
      };
    },
  };
}
