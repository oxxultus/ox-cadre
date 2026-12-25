import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

const encodeWait = Schema.encodeSync(
  Schema.fromJsonString(
    Schema.Struct({
      taskIds: Schema.Array(Schema.String),
      waiting: Schema.Boolean,
      needsUserAction: Schema.Boolean,
    }),
  ),
);
const valid = Schema.is(
  Schema.Struct({
    taskIds: Schema.Array(Schema.String),
    waiting: Schema.optional(Schema.Boolean),
    needsUserAction: Schema.optional(Schema.Boolean),
  }),
);

// Each simulated session keeps its original tasks when an agent clears a wait.
export const makeBackgroundWait = (running: ReadonlyArray<string>) =>
  Effect.sync(() => {
    const tasks = new Set(running);
    return (input: unknown) =>
      Effect.sync(() => {
        if (
          !valid(input) ||
          !input.taskIds.length ||
          input.taskIds.length > 100 ||
          input.taskIds.some((id) => !id.trim() || new TextEncoder().encode(id).length > 512)
        ) {
          return { text: "Invalid background task IDs", isError: true };
        }
        const waiting = input.waiting !== false;
        const ids = [...new Set(input.taskIds)];
        if (waiting && new Set([...tasks, ...ids]).size > 256)
          return { text: "Task limit", isError: true };
        if (waiting) for (const id of ids) tasks.add(id);
        const taskIds = ids.filter((id) => tasks.has(id));
        if (!waiting) for (const id of taskIds) if (!running.includes(id)) tasks.delete(id);
        return {
          text: encodeWait({
            taskIds,
            waiting,
            needsUserAction: waiting && input.needsUserAction === true,
          }),
          isError: false,
        };
      });
  });
export type BackgroundWait = Effect.Success<ReturnType<typeof makeBackgroundWait>>;
