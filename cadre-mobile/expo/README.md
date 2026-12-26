# Cadre Mobile

> [!NOTE]
> Private Cadre builds use their own signing identities and update channels. See [Cadre Connect setup](../../docs/operations/02_connect-setup.md) for optional account discovery and notifications.

## Quickstart

> [!NOTE]
> Uses native modules so using Expo Go is not supported. You need to use the Expo Dev Client.

This app has three variants:

- `development`: Expo dev client, installable side-by-side as `Cadre Dev`
- `preview`: persistent internal preview build, installable side-by-side as `Cadre Preview`
- `production`: store/release build as `Cadre`

Run commands from `cadre-mobile/expo`.

On the desktop, open **Settings → Phone pairing & sharing**. For encrypted access at home and away, join both devices to the same Tailscale network, enable **Tailscale HTTPS** and leave **Network access** off. Choose **Create QR code**, review permissions, then scan the code in **Add environment** on the phone. The in-app scanner starts pairing as soon as it recognizes a valid code. If the connection fails, retry the scan or enter a new pairing link manually. For a trusted LAN, **Network access** also allows unencrypted local HTTP. With HTTPS off, pair using the LAN address to prefer it and learn an available Tailscale fallback. Pairing over Tailscale or HTTPS alone keeps the credential off plain LAN HTTP.

Account-based Cadre Connect is optional and disabled in a fresh clone. Public configuration belongs in the
repository-root `.env` or `.env.local`, not an `cadre-mobile/expo/.env` file. See
[`../../.env.example`](../../.env.example).

## Development

For simulator, emulator, or Android phone development, boot or connect a device, then install the
native client that matches this checkout before starting Metro:

```bash
vp run mobile:install ios [simulator-udid]
# Or: vp run mobile:install android [emulator-or-phone-serial]
vp run dev:client
```

Omit the device only when one is booted. Builds use `~/.cache/cadre/native-clients/artifacts`
and a local toolchain by default. Use `vp run mobile:install ios --prepare` to build without installing.
The optional Cadre cache reads `~/.config/cadre-task-cache/{endpoint,credentials}.json` only
with `CADRE_NATIVE_CLIENT_CACHE=on` or `read`. The upstream shared cache and workflows are not used.

`--session <name>` installs into an agent-device session opened elsewhere, such as a device pool
or a cloud simulator, instead of a local device: `vp run mobile:install android --session pool-1
--metro http://<this-machine>:8081`. Android defaults to x86_64. Use `--abi arm64-v8a` for ARM.
With a `ci-reader` login, the session host can download the client directly from the shared cache.
If that login is missing or the download fails, the helper resolves the client as for a local
install and sends it to the device. The writer token stays on the caller's machine.
Use `--prepare` to resolve the client before starting a device lease.

For a read-only decision, run `node ../../scripts/mobile-native-client.ts check <ios|android>
[device]`: exit 0 means compatible, 2 means an install is needed, and 1 means an operational error.
An externally installed client is unverified until the helper installs it once.

Start Metro for an already verified dev client:

```bash
vp run dev:client
```

Metro keeps its transform cache between ordinary starts. If the cache itself is causing stale or
invalid output, clear it for one development-client start:

```bash
vp run dev:client:reset
```

Run that reset once after installing or changing the Uniwind dependency patch. Cached transforms
can otherwise reference its previous pnpm package path. Ordinary Metro starts still keep the cache.

Component edits use Fast Refresh. See [mobile development lifecycle](../../docs/internals/13_mobile-development.md)
before changing runtime ownership or refresh behavior.

Build and run the local iOS dev client:

```bash
vp run ios:dev
```

After changing a native dependency patch, rerun CocoaPods before rebuilding an existing iOS
project. pnpm gives each patch hash a new package path; Pods can otherwise keep compiling the
previous directory.

If your Xcode account only has a Personal Team, use a bundle identifier you control and opt into the
reduced-capability local build. Personal Team builds omit the widget and share extensions, push
entitlement, and native Sign in with Apple entitlement; builds without this opt-in are unchanged.

```bash
CADRE_IOS_PERSONAL_TEAM=1 \
CADRE_IOS_PERSONAL_TEAM_BUNDLE_ID=com.example.cadre.dev \
vp run ios:dev
```

Build and install a self-contained Release app that does not need Metro:

```bash
vp run ios:release
```

The Personal Team equivalent also needs a unique bundle identifier:

```bash
CADRE_IOS_PERSONAL_TEAM=1 \
CADRE_IOS_PERSONAL_TEAM_BUNDLE_ID=com.example.cadre \
vp run ios:release
```

Build and run the local iOS preview app:

```bash
vp run ios:preview
```

Inspect the resolved Expo config for a variant:

```bash
vp run config:dev
vp run config:preview
```

Run static checks for mobile native code:

```bash
node ../../scripts/mobile-native-static-check.ts
```

The native lint task runs SwiftLint for Swift plus ktlint and detekt for Kotlin. Missing native tools are reported as warnings and skipped locally. CI installs the default toolset from `cadre-mobile/expo/Brewfile` before running the native checks.

## EAS Builds

Preview and production variants use Expo fingerprinting so OTA updates only reach binaries with matching native dependencies, config plugins, and patches. CI uses the `preview:dev` profile to reuse a compatible native build when possible.

The development variant uses `appVersion` to avoid recalculating the native fingerprint for each Metro launch manifest. `MOBILE_VERSION_POLICY` can override either default. If you distribute a custom Release build with the development identity and publish OTA updates to it, set `MOBILE_VERSION_POLICY=fingerprint` for both its build and updates. Changing the runtime policy requires a native rebuild for OTA matching; an existing dev client can still load local Metro bundles.

For preview or production EAS environments, set `CADRE_CLERK_PUBLISHABLE_KEY`,
`CADRE_CLERK_JWT_TEMPLATE`, and `CADRE_RELAY_URL`
as EAS environment variables. Expo config maps the canonical values into the mobile build.

Create a PR preview dev-client build manually:

```bash
vp run eas:ios:preview:dev
```

Create a cloud dev-client build:

```bash
vp run eas:ios:dev
```

Create a persistent preview build:

```bash
vp run eas:ios:preview
```

Android equivalents:

```bash
vp run eas:android:dev
vp run eas:android:preview:dev
vp run eas:android:preview
```
