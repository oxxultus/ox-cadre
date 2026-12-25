import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

export const accountEmailSender = (relayApiZoneName: string) => ({
  domain: `mail.${relayApiZoneName}`,
  address: `noreply@mail.${relayApiZoneName}`,
});

export class AccountEmailFailed extends Schema.TaggedError<AccountEmailFailed>()(
  "AccountEmailFailed",
  { cause: Schema.Defect() },
) {}

export interface AccountEmailMessage {
  readonly from: { readonly email: string; readonly name: string };
  readonly to: string;
  readonly replyTo: string;
  readonly subject: string;
  readonly text: string;
  readonly html: string;
}

const deletionNoticeText =
  "Your Cadre Connect account has been deleted. Your local projects and conversations remain on your devices.";
const deletionNoticeHtml = `<!doctype html><html lang="en"><body><p>${deletionNoticeText}</p></body></html>`;

export const deletionNotice = (input: { readonly from: string; readonly to: string }) =>
  ({
    from: { email: input.from, name: "Cadre" },
    to: input.to,
    replyTo: input.from,
    subject: "Your Cadre account has been deleted",
    text: deletionNoticeText,
    html: deletionNoticeHtml,
  }) satisfies AccountEmailMessage;

export class AccountEmails extends Context.Service<
  AccountEmails,
  {
    readonly sendDeletionNotice: (input: {
      readonly to: string;
    }) => Effect.Effect<void, AccountEmailFailed>;
  }
>()("t3code-relay/accounts/AccountEmails") {}

export const layer = (options: {
  readonly from: string;
  readonly send: (message: AccountEmailMessage) => Effect.Effect<unknown, Error>;
}) =>
  Layer.succeed(AccountEmails, {
    sendDeletionNotice: Effect.fn("relay.account_emails.send_deletion_notice")(function* ({ to }) {
      yield* options
        .send(deletionNotice({ from: options.from, to }))
        .pipe(Effect.mapError((cause) => new AccountEmailFailed({ cause })));
    }),
  });
