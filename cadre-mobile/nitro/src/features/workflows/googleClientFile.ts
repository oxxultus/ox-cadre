import { readGoogleDesktopClient } from "@t3tools/client-runtime/workflows";
import { T3UIKit } from "app-t3uikit";
import { t3Platform } from "../../platform/native.ts";
import { discardAttachmentFiles } from "../../state/attachmentCache.ts";

export async function pickGoogleClient() {
  const result = await new T3UIKit().pickDocuments({
    selectionLimit: 1,
    includeVideos: false,
    maxVideoBytes: 0,
    maxImageBytes: 0,
    maxImageEdge: 0,
    imageMimeTypes: [],
    shutterLabel: "",
    recordingLabel: "",
    startVideoLabel: "",
    stopVideoLabel: "",
  });
  try {
    const file = result.attachments[0];
    if (result.failedNames.length || result.attachments.length > 1) return null;
    if (!file) return undefined;
    if (file.kind !== "file") return null;
    return await readGoogleDesktopClient({
      size: file.sizeBytes,
      text: () => t3Platform().readCacheFile(file.path),
    });
  } finally {
    discardAttachmentFiles(result.attachments);
  }
}
