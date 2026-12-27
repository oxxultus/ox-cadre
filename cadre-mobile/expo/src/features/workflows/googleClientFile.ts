import { readGoogleDesktopClient } from "@t3tools/client-runtime/workflows";
import { removeDocumentPickerCacheFiles } from "../../lib/composerImages";
import { beginForegroundHandoff } from "../../lib/foreground-handoff";

export async function pickGoogleClient() {
  const { getDocumentAsync } = await import("expo-document-picker");
  const finish = beginForegroundHandoff();
  try {
    const result = await getDocumentAsync({ multiple: false, copyToCacheDirectory: true });
    if (result.canceled) return undefined;
    try {
      const { File } = await import("expo-file-system");
      const asset = result.assets[0];
      if (!asset) return null;
      return await readGoogleDesktopClient(new File(asset.uri));
    } finally {
      await removeDocumentPickerCacheFiles(result.assets.map((asset) => asset.uri));
    }
  } finally {
    finish();
  }
}
