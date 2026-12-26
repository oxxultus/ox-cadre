import { ClientSettingsSchema } from "@t3tools/contracts";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import { fromLenientJson } from "./schemaJson.ts";

/** The desktop app keeps its client settings in this file in its state directory. */
export const CLIENT_SETTINGS_FILE_NAME = "client-settings.json";

const isSettingsRecord = Schema.is(Schema.Record(Schema.String, Schema.Unknown));
const decodeClientSettingsDocument = Schema.decodeEffect(
  fromLenientJson(Schema.Record(Schema.String, Schema.Unknown)),
);
const decodeClientSettingsValue = Schema.decodeUnknownEffect(ClientSettingsSchema);

/** Decodes the file's `{ settings: {...} }` document or its flat legacy shape. */
export const decodeClientSettingsJson = Effect.fnUntraced(function* (raw: string) {
  const document = yield* decodeClientSettingsDocument(raw);
  // Select the shape before validation so invalid legacy settings cannot become defaults.
  const settings = Object.hasOwn(document, "settings") ? document.settings : document;
  // Cadre previously persisted zero even when the animation slider had never been touched.
  if (
    isSettingsRecord(settings) &&
    settings.cadreMotionVersion === undefined &&
    settings.panelAnimationDurationMs === 0
  ) {
    const { panelAnimationDurationMs: _, ...legacy } = settings;
    return yield* decodeClientSettingsValue(legacy);
  }
  return yield* decodeClientSettingsValue(settings);
});
