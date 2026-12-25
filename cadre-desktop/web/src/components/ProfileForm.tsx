import type { LocalProfile } from "@t3tools/client-runtime/local-profile";
import { useGT } from "gt-react";
import { UserRoundIcon } from "lucide-react";
import { useRef, useState } from "react";
import { readLocalProfile, useLocalProfile } from "../hooks/useLocalProfile";
import { Input } from "./ui/input";
import { Button } from "./ui/button";

export function ProfileAvatar({ profile }: { profile: LocalProfile }) {
  return (
    <span
      className="grid size-full place-items-center overflow-hidden rounded-full bg-foreground/[0.07] font-medium"
      aria-hidden
    >
      {profile.photo ? (
        <img alt="" className="size-full object-cover" src={profile.photo} />
      ) : (
        (Array.from(profile.name.trim() || profile.username || "")[0]?.toUpperCase() ?? (
          <UserRoundIcon className="size-1/2" />
        ))
      )}
    </span>
  );
}

async function avatarData(file: File) {
  if (
    file.size > 10 * 1024 * 1024 ||
    !["image/jpeg", "image/png", "image/webp"].includes(file.type)
  ) {
    throw new Error("Unsupported profile photo");
  }
  const bitmap = await createImageBitmap(file);
  try {
    const edge = Math.min(bitmap.width, bitmap.height);
    const canvas = document.createElement("canvas");
    canvas.width = canvas.height = Math.min(256, edge);
    const ctx = canvas.getContext("2d");
    if (!ctx || !edge) throw new Error("Could not decode image");
    ctx.drawImage(
      bitmap,
      (bitmap.width - edge) / 2,
      (bitmap.height - edge) / 2,
      edge,
      edge,
      0,
      0,
      canvas.width,
      canvas.height,
    );
    return canvas.toDataURL("image/webp", 0.9);
  } finally {
    bitmap.close();
  }
}

export function ProfileForm({
  onContinue,
  onClose,
}: {
  onContinue?: () => void;
  onClose?: () => void;
}) {
  const gt = useGT();
  const [profile, save] = useLocalProfile();
  const [draft, setDraft] = useState(profile);
  const [error, setError] = useState("");
  const [reading, setReading] = useState(false);
  const fileInput = useRef<HTMLInputElement>(null);
  const username = draft.username?.trim().replace(/^@+/, "").trim() || "";
  const changed =
    username !== (profile.username ?? "") ||
    draft.name.trim() !== profile.name ||
    draft.email.trim() !== profile.email ||
    profile.photo !== draft.photo;
  async function choosePhoto(file: File) {
    setReading(true);
    setError("");
    try {
      const photo = await avatarData(file);
      setDraft((previous) => ({ ...previous, photo }));
    } catch {
      setError(gt`Choose a PNG, JPEG or WebP image up to 10 MB.`);
    } finally {
      setReading(false);
    }
  }
  const submit = () => {
    if (reading) return;
    const next = { ...draft, name: draft.name.trim(), username, email: draft.email.trim() };
    try {
      save(next);
      const stored = readLocalProfile();
      if (
        stored.name !== next.name ||
        stored.username !== next.username ||
        stored.email !== next.email ||
        stored.photo !== next.photo
      )
        throw new Error("Profile was not saved");
      setDraft(next);
      setError("");
      onContinue?.();
      onClose?.();
    } catch {
      setError(gt`Could not save your profile. Try again.`);
    }
  };
  return (
    <form
      className="mx-auto flex w-full max-w-md flex-col gap-5"
      onSubmit={(event) => {
        event.preventDefault();
        submit();
      }}
    >
      <p className="text-center text-sm leading-relaxed text-muted-foreground">{gt`Saved on this device only. You can edit your profile in Settings at any time.`}</p>
      <div className="flex flex-col items-center gap-3 py-1">
        <span className="size-24 shrink-0 text-3xl">
          <ProfileAvatar profile={draft} />
        </span>
        <input
          hidden
          type="file"
          accept="image/jpeg,image/png,image/webp"
          ref={fileInput}
          onChange={(event) => {
            const file = event.currentTarget.files?.[0];
            event.currentTarget.value = "";
            if (file) void choosePhoto(file);
          }}
        />
        <div className="flex flex-wrap justify-center gap-2">
          <Button
            type="button"
            variant="outline"
            disabled={reading}
            onClick={() => fileInput.current?.click()}
          >{gt`Choose photo`}</Button>
          {draft.photo ? (
            <Button
              type="button"
              variant="ghost-muted"
              disabled={reading}
              onClick={() => {
                setDraft({ ...draft, photo: null });
                setError("");
              }}
            >{gt`Remove photo`}</Button>
          ) : null}
        </div>
      </div>
      <label className="grid gap-2 text-sm font-medium">
        {gt`Name`}
        <Input
          nativeInput
          autoComplete="name"
          placeholder={gt`Your name`}
          maxLength={80}
          value={draft.name}
          onChange={(event) => setDraft({ ...draft, name: event.currentTarget.value })}
        />
      </label>
      <label className="grid gap-2 text-sm font-medium">
        {gt`Username`}
        <Input
          nativeInput
          autoComplete="nickname"
          placeholder="@"
          maxLength={64}
          value={draft.username ?? ""}
          onChange={(event) => setDraft({ ...draft, username: event.currentTarget.value })}
        />
      </label>
      <label className="grid gap-2 text-sm font-medium">
        {gt`Email`}
        <Input
          nativeInput
          type="email"
          autoComplete="email"
          placeholder="name@example.com"
          maxLength={254}
          value={draft.email}
          onChange={(event) => setDraft({ ...draft, email: event.currentTarget.value })}
        />
      </label>
      {error ? (
        <p role="alert" className="text-sm text-destructive-foreground">
          {error}
        </p>
      ) : null}
      <div className="flex items-center justify-end gap-3">
        {onContinue ? (
          <Button
            type="button"
            variant="ghost-muted"
            className="me-auto"
            onClick={onContinue}
          >{gt`Skip`}</Button>
        ) : null}
        {onClose ? (
          <Button type="button" variant="ghost-muted" onClick={onClose}>{gt`Cancel`}</Button>
        ) : null}
        <Button type="submit" disabled={reading || (!onContinue && !changed)}>
          {onContinue ? gt`Continue` : gt`Save`}
        </Button>
      </div>
    </form>
  );
}
