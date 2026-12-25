# Cadre data and privacy

## Mac

Cadre stores your profile on this device. It does not attach your name, username, email or photo to prompts. You can edit or remove these values in **Settings → Profile**. The app stores projects and chats in its local data directory. Opening a folder lets the configured coding tools work with that folder according to the access mode you choose.

When you send a message, the selected provider may receive content from the conversation, attached files and project context. The provider's own privacy settings and policies apply. A Mac CLI can use its existing sign-in. Installing a CLI update can affect other apps that share that executable.

The release build checks GitHub Releases for app updates. When provider update checks are enabled, Cadre requests public version metadata for supported local tools from the npm registry or the ACP registry. These version requests do not include prompts, file contents or your profile. Installing an update requires confirmation.

## Mobile

Direct pairing connects this installation to the Cadre server you select. Verify the address before pairing. The app stores connection credentials and cached data on the phone. Remove an environment in the app to stop using it. Revoke access on the host to invalidate the session.

With Cadre Connect enabled, the configured account provider handles sign-in. The relay stores environment links and device registrations. A managed tunnel carries requests to the selected host. Enabling activity sharing can disclose project names, conversation titles, model names, and activity status to the configured relay. Disable sharing on the host to stop publishing activity.

Push notifications use the configured Apple or Firebase service. Review notification previews on a locked phone. Signing out, unlinking a computer, and removing local data are separate actions. Ask the operator of your private deployment about retention and account deletion.
