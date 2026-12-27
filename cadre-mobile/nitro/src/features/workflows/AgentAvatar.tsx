import { T3UIKit } from "app-t3uikit";
import * as Base64 from "effect/encoding/Base64";

import { t3Platform } from "../../platform/native.ts";
import { discardAttachmentFiles } from "../../state/attachmentCache.ts";
import { RemoteImage } from "../../ui/RemoteImage.tsx";

export function AgentAvatar({ uri, size }: { uri: string; size: number }) {
  return <RemoteImage url={uri} size={size} />;
}

export async function pickAvatar() {
  const result = await new T3UIKit().pickMedia({
    selectionLimit: 1,
    includeVideos: false,
    maxVideoBytes: 0,
    maxImageBytes: 18_000,
    maxImageEdge: 128,
    imageMimeTypes: ["image/jpeg"],
    shutterLabel: "",
    recordingLabel: "",
    startVideoLabel: "",
    stopVideoLabel: "",
  });
  try {
    const photo = result.attachments[0];
    if (!photo && !result.failedNames.length) return null;
    if (
      !photo ||
      photo.kind !== "image" ||
      photo.mimeType !== "image/jpeg" ||
      photo.sizeBytes > 18_000
    ) {
      throw new Error("Invalid avatar");
    }
    const bytes = new Uint8Array(await t3Platform().readCacheFileBytes(photo.path));
    return "data:image/jpeg;base64," + Base64.encode(bytes);
  } finally {
    discardAttachmentFiles(result.attachments);
  }
}
