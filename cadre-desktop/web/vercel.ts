import { routes, type VercelConfig } from "@vercel/config/v1";

export const config: VercelConfig = {
  buildCommand:
    'vp run --filter @t3tools/web build && node ../../scripts/apply-web-brand-assets.ts --channel "${VITE_HOSTED_APP_CHANNEL:-latest}"',
  git: {
    deploymentEnabled: false,
  },
  // Vercel's cached node_modules is linked to the workspace's .pnpm-store.
  installCommand:
    "npm install -g vite-plus && vp exec -w -- env pnpm_config_store_dir=.pnpm-store vp install --ignore-scripts --filter '@t3tools/scripts...' --filter '@t3tools/web...'",
  rewrites: [
    // Apple fetches it without an extension; the .json file is served as application/json.
    routes.rewrite(
      "/.well-known/apple-app-site-association",
      "/.well-known/apple-app-site-association.json",
    ),
    routes.rewrite("/(.*)", "/index.html"),
  ],
};
