import { Image } from "expo-image";
import { beginForegroundHandoff } from "../../lib/foreground-handoff";

export function AgentAvatar({ uri, size }: { uri: string; size: number }) {
  return <Image source={{ uri }} style={{ width: size, height: size, borderRadius: size / 2 }} />;
}

export async function pickAvatar() {
  const finish = beginForegroundHandoff();
  try {
    const { launchImageLibraryAsync } = await import("expo-image-picker");
    const result = await launchImageLibraryAsync({ mediaTypes: ["images"], selectionLimit: 1 });
    if (result.canceled) return null;
    const { ImageManipulator, SaveFormat } = await import("expo-image-manipulator");
    const { File } = await import("expo-file-system");
    const asset = result.assets[0]!;
    const context = ImageManipulator.manipulate(asset.uri, { maxWidth: 128, maxHeight: 128 });
    try {
      const image = await context
        .resize(asset.width >= asset.height ? { width: 128 } : { height: 128 })
        .renderAsync();
      try {
        const saved = await image.saveAsync({
          format: SaveFormat.JPEG,
          compress: 0.72,
          base64: true,
        });
        const file = new File(saved.uri);
        if (file.exists) file.delete();
        if (!saved.base64) throw new Error("Empty avatar");
        return "data:image/jpeg;base64," + saved.base64;
      } finally {
        image.release();
      }
    } finally {
      context.release();
    }
  } finally {
    finish();
  }
}
