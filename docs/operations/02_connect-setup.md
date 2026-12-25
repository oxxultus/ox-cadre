# Cadre Connect setup

Deployment and client configuration for Cadre Connect. See [Cadre Connect](../internals/06_t3-connect.md) for trust boundaries and [infra/relay/README.md](../../infra/relay/README.md#deployment) for relay provisioning.

## Private deployment

Direct pairing uses the Cadre server and works without an account. Use an HTTPS endpoint reachable from the phone. The QR code contains a one-time credential. Do not upload it to a public QR service.

1. Use your own Cloudflare zones, PlanetScale project, Axiom account, AWS KMS key and Clerk application. Keep separate domains and accounts for staging and production. The relay deploys its own `CadreRelay` stack. It never needs access to upstream infrastructure.
2. Provision [the state key](../../infra/state-key/README.md), then follow [the relay instructions](../../infra/relay/README.md) with private values from [the relay template](../../infra/relay/.env.example). Review the Alchemy plan and cost in your account before deploying. The production stage owns the retained zones and database. Disable APNs with `APNS_ENABLED=false` until it is configured.
3. Deploy `cadre-desktop/web/dist` on your HTTPS domain after setting the public values below. Serve app routes through `index.html`, including `/connect`, `/approve-agent` and `/threads/*`. Keep `/.well-known/` out of that rewrite. The configured production Clerk frontend and app must share a parent domain.
4. Rebuild desktop and mobile from the same configuration. The Rust CLI reads exported environment variables at runtime. Browser login needs the web origin. Headless login uses Clerk's device flow. Link the machine in Sharing & access, sign in on the phone, then confirm the new device code on the host if required. Switching deployments requires a fresh link.

## Public application configuration

Cadre Connect is disabled in a fresh clone. Set these public identifiers in `.env` / `.env.local` (process env > `.env.local` > `.env`):

```dotenv
CADRE_CLERK_PUBLISHABLE_KEY=<publishable key>
CADRE_CLERK_JWT_TEMPLATE=<JWT template name>
CADRE_CLERK_CLI_OAUTH_CLIENT_ID=<public OAuth application client ID>
CADRE_RELAY_URL=https://relay.example.com
CADRE_HOSTED_APP_URL=https://app.example.com
```

`CLERK_SECRET_KEY` belongs only in relay secrets, never in client config. Client and bundled-server builds embed these values at build time; EAS preview/production environments need the publishable key, JWT template, and relay URL.

## Clerk setup

### CLI OAuth application

Create a public OAuth application in Clerk (authorization code + PKCE):

1. Redirect URI: `http://127.0.0.1:34338/callback`
2. Scopes: `openid`, `profile`, `email`, `offline_access`
3. Enable **Device authorization grant** (required for headless/SSH login; Clerk enables it per account on request).
4. Set `CADRE_CLERK_CLI_OAUTH_CLIENT_ID` to its public client ID.

### JWT template

Create a Clerk JWT template named `cadre-relay` with `{ "aud": "cadre-relay" }`. Set `CADRE_CLERK_JWT_TEMPLATE=cadre-relay` on clients and `CLERK_JWT_AUDIENCE=cadre-relay` on the relay.

### Desktop OAuth redirects

Enable Clerk's Native API, add `cadre-dev://app/` and `cadre://app/` to the SSO redirect allowlist, and add `cadre-dev://app` and `cadre://app` to `allowed_origins` via `PATCH https://api.clerk.com/v1/instance` (preserving existing entries).

### Mobile signing and association

Use `com.oxxultus.cadre.mobile` for production, `.dev` and `.preview` suffixes for development and preview. Nitro uses `com.oxxultus.cadre.nitro` and the `cadre-nitro://` scheme. Register the corresponding iOS App Groups, widget and sharing extensions before device signing. Build-time web association files are emitted for the production Expo application only when `CADRE_HOSTED_APP_URL` and the corresponding signing identity are set.

- Set `CADRE_APPLE_TEAM_ID` for Apple, and serve `/.well-known/apple-app-site-association.json` without the extension at `/.well-known/apple-app-site-association`.
- Set `CADRE_ANDROID_SHA256` to the colon-separated SHA-256 fingerprint of the Android signing certificate. Serve `/.well-known/assetlinks.json` with the JSON content type.
- Set `CADRE_EAS_OWNER` and `CADRE_EAS_PROJECT_ID` only for a project you control. Remote updates also require `CADRE_MOBILE_UPDATES_ENABLED=1`. Store URLs and the shared download page are optional. Leave them unset before publishing.

### Android native sign-in redirects

In Clerk **Native applications > Allowlist for mobile SSO redirect**, allow each variant's callback:

| Variant     | Callback                                             |
| ----------- | ---------------------------------------------------- |
| Development | `clerk://com.oxxultus.cadre.mobile.dev.callback`     |
| Preview     | `clerk://com.oxxultus.cadre.mobile.preview.callback` |
| Production  | `clerk://com.oxxultus.cadre.mobile.callback`         |

### Restricting sign-ups

Use Clerk's allowlist or Restricted mode for new sign-ups (an enabled empty allowlist blocks all sign-ups). Ban the account in Clerk to revoke existing sessions.

### Account deletion webhook

Under Clerk **Webhooks**, add an endpoint at `https://<relay domain>/v1/webhooks/clerk` subscribed to `user.deleted`, and set its signing secret as `CLERK_WEBHOOK_SIGNING_SECRET` on the relay. Deleting a user in Clerk then records the deletion, and the relay's five-minute cron tears down their managed tunnels and deletes their relay rows, retrying until a pass succeeds after the user's relay tokens have expired. Each deletion is a row in `relay_account_deletions`: pending while `completed_at` is null (`attempts` climbing means it keeps failing), then kept as the record of which account was deleted and when. Before restoring the relay database from a backup, export `relay_account_deletions`: the backup may predate some requests. After the restore, insert the exported rows that are missing, then set `completed_at` back to null on every row so the restored data is deleted again. Without the secret the route answers 404.

Each deletion whose `user.deleted` event carries the user's primary email address gets a notice once it completes. The address is kept in `notify_email` only until then. The relay sends through Cloudflare Email Sending from `noreply@mail.<RELAY_API_ZONE_NAME>`. The `prod` stage creates that sending subdomain, and every other stage sends from it, so those stages can send only after `prod` has deployed it. A notice that keeps failing is retried on each sweep and given up after a day; `notify_email` is cleared either way.

## Android FCM push setup

The relay sends Android push notifications directly via FCM HTTP v1 (no Expo Push account required):

1. Register each Android package (`com.oxxultus.cadre.mobile.{dev,preview}` / `com.oxxultus.cadre.mobile`) in Firebase and download `google-services.json`.
2. Pass `CADRE_ANDROID_GOOGLE_SERVICES_FILE=/abs/path/google-services.json` when prebuilding/building locally or as an EAS file variable (available to fingerprint generation as well).
3. Enable the FCM API and store the Firebase service-account JSON only in the relay's `FCM_SERVICE_ACCOUNT` secret (never in EAS app env or the repo). Set `APNS_ENABLED=false` for an Android-only relay stage.
4. For local smoke/watch verification without deploying a relay, use `vp run push:android:smoke` and `vp run push:android:watch` from `infra/relay`.

## Desktop passkeys

For a signed macOS build (`com.oxxultus.cadre`):

1. Create an explicit macOS App ID with **Associated Domains** and a matching distribution provisioning profile.
2. In Clerk Native API settings, add an iOS app with the same Apple Team ID and bundle ID, and verify `https://<frontend-api>/.well-known/apple-app-site-association` includes `<TEAM_ID>.com.oxxultus.cadre`.
3. Configure signing per [Apple signing and notarization](./03_release.md#apple-signing-and-notarization-macos). Local signed builds use `CADRE_APPLE_TEAM_ID`, `CADRE_MACOS_PROVISIONING_PROFILE`, and optionally `CADRE_CLERK_PASSKEY_RP_DOMAINS`. Bump the build version after changing Associated Domains so macOS refreshes cached Shared Web Credentials.

Unsigned `dev:desktop` cannot exercise passkeys. For renderer HMR with passkeys, launch an installed signed build against `vp run dev:web`:

```sh
VITE_DEV_SERVER_URL=http://127.0.0.1:5733 CADRE_PORT=13773 \
  "/Applications/Cadre.app/Contents/MacOS/Cadre"
```
