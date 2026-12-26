#!/usr/bin/env node
import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Schema from "effect/Schema";
import * as Path from "effect/Path";
import { Command, Flag } from "effect/cli";
import sharp from "sharp";
import { glassIcon, shapes } from "./lib/cadre-glass-icon.ts";
import { encodePngIco, WINDOWS_ICON_SIZES } from "./lib/icon-export.ts";

class CadreIconError extends Schema.TaggedError<CadreIconError>()("CadreIconError", {
  message: Schema.String,
  cause: Schema.optionalKey(Schema.Defect()),
}) {}
function png(svg: string, size: number, opaque = false) {
  return Effect.tryPromise({
    try: () => {
      const image = sharp(Buffer.from(svg)).resize(size);
      return (opaque ? image.removeAlpha() : image).png().toBuffer();
    },
    catch: (cause) => new CadreIconError({ message: `Could not render ${size}px icon`, cause }),
  });
}

const command = Command.make(
  "export-cadre-icons",
  {
    check: Flag.Boolean("check").pipe(Flag.withDefault(false)),
    androidOnly: Flag.Boolean("android-only").pipe(Flag.withDefault(false)),
  },
  ({ check, androidOnly }) =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const root = path.resolve(import.meta.dirname, "..");
      const web = "cadre-desktop/web/public";
      const expo = "cadre-mobile/expo/assets";
      const nitro = "cadre-mobile/nitro";
      const res = nitro + "/android/app/src/main/res/drawable-nodpi";
      const write = Effect.fn("writeIcon")(function* (contents: Buffer, ...paths: string[]) {
        for (const filename of paths) {
          const file = path.join(root, filename);
          if (yield* fs.exists(file)) {
            const prior = yield* fs.readFile(file);
            if (contents.equals(prior)) continue;
          }
          if (check) return yield* new CadreIconError({ message: "Stale Cadre icon " + filename });
          yield* fs.writeFile(file, contents);
        }
      });
      for (const [variant, tone, i] of [
        ["prod", "L", 0],
        ["dev", "D", 2],
        ["nightly", "D", 5],
      ] as const) {
        const production = variant === "prod";
        const prefix = production ? "black" : variant === "dev" ? "blueprint" : "nightly";
        const pack = "assets/" + variant + "/" + prefix;
        const legacy = "assets/" + variant + "/" + (production ? "t3-black" : prefix);
        const image = glassIcon("stack", tone, i);
        const bg = yield* png(glassIcon("stack", tone, i, "background"), 432, true);
        yield* write(
          bg,
          expo + "/android-icon-background" + (production ? "" : "-" + variant) + ".png",
          ...(production ? [res + "/ic_launcher_background.png"] : []),
        );
        if (production) {
          yield* write(
            yield* png(glassIcon("stack", tone, i, "foreground"), 432),
            expo + "/android-icon-foreground.png",
            res + "/ic_launcher_foreground.png",
          );
          const mask = glassIcon("stack", tone, i, "mask");
          yield* write(
            yield* png(mask, 432),
            expo + "/android-icon-mark.png",
            res + "/ic_launcher_monochrome.png",
          );
          yield* write(yield* png(mask, 96), expo + "/android-notification-icon.png");
        }
        if (androidOnly) continue;
        yield* write(
          yield* png(image, 1024),
          pack + "-macos-1024.png",
          pack + "-universal-1024.png",
        );
        const ios = yield* png(glassIcon("stack", tone, i, "full"), 1024, true);
        yield* write(
          ios,
          pack + "-ios-1024.png",
          ...(production
            ? [expo + "/cadre.png", nitro + "/ios/ReactNitro/AppIcon.icon/Assets/cadre.png"]
            : []),
        );
        const images = yield* Effect.forEach(WINDOWS_ICON_SIZES, (size) =>
          Effect.map(png(image, size), (contents) => ({ size, contents })),
        );
        yield* write(encodePngIco(images), legacy + "-windows.ico");
        const browser = (name: string, contents: Buffer, alias = name) =>
          write(contents, legacy + "-web-" + name, ...(production ? [web + "/" + alias] : []));
        yield* browser(
          "favicon.ico",
          encodePngIco(images.filter(({ size }) => [16, 32, 48].includes(size))),
        );
        for (const size of [16, 32, 192, 512]) {
          yield* browser(
            `${size < 100 ? "favicon" : "icon"}-${size}x${size}.png`,
            yield* png(image, size),
          );
        }
        yield* browser(
          "apple-touch-180.png",
          yield* png(glassIcon("stack", tone, i, "full"), 180, true),
          "apple-touch-icon.png",
        );
      }
      if (androidOnly) return;
      const designCopies = yield* fs.exists(path.join(root, "design/app-icons"));
      for (const shape of shapes) {
        for (const tone of ["L", "D"] as const) {
          for (let i = 0; i < 6; i++) {
            const name = `${shape}-${tone}${i + 1}.png`;
            yield* write(
              yield* png(glassIcon(shape, tone, i), 512),
              web + "/app-icons/" + name,
              ...(shape === "stack" && designCopies ? ["design/app-icons/" + name] : []),
            );
          }
        }
      }
    }),
);
if (import.meta.main) {
  Command.run(command, { version: "1.0.0" }).pipe(
    Effect.provide(NodeServices.layer),
    NodeRuntime.runMain,
  );
}
