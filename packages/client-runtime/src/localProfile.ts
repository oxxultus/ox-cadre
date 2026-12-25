import type { MergedUsage } from "@t3tools/shared/usageMerge";
import * as Schema from "effect/Schema";

export const LocalProfile = Schema.Struct({
  name: Schema.String.check(Schema.isMaxLength(80)),
  username: Schema.optionalKey(Schema.String.check(Schema.isMaxLength(64))),
  email: Schema.String.check(Schema.isMaxLength(254)),
  photo: Schema.NullOr(
    Schema.String.check(
      Schema.isMaxLength(400000),
      Schema.isPattern(/^data:image\/(?:webp|png);base64,[A-Za-z0-9+/]+=*$/),
    ),
  ),
});
export type LocalProfile = typeof LocalProfile.Type;
export const emptyProfile: LocalProfile = { name: "", email: "", photo: null };

export function profileActivity(usage: Pick<MergedUsage, "daily" | "totalTokens">, today: string) {
  let activeDays = 0;
  let peak = 0;
  let longest = 0;
  let streak = 0;
  let previous: number | undefined;
  // Daily totals are ordered by local calendar date. Parse date-only strings as UTC to skip DST shifts.
  for (const { day, totalTokens } of usage.daily) {
    if (totalTokens <= 0) continue;
    const date = Date.parse(day);
    activeDays++;
    peak = Math.max(peak, totalTokens);
    streak = previous !== undefined && date - previous === 86_400_000 ? streak + 1 : 1;
    longest = Math.max(longest, streak);
    previous = date;
  }
  const current = previous === Date.parse(today) ? streak : 0;
  return { tokens: usage.totalTokens, peak, activeDays, longest, current };
}
