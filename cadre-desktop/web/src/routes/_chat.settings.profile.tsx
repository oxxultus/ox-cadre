import { profileActivity } from "@t3tools/client-runtime/local-profile";
import { makeWindow } from "@t3tools/shared/usageFormat";
import { createFileRoute, Link } from "@tanstack/react-router";
import { useGT, useLocale } from "gt-react";
import { ChevronRightIcon, LockKeyholeIcon, PencilIcon } from "lucide-react";
import { useState } from "react";
import { ProfileAvatar, ProfileForm } from "../components/ProfileForm";
import { SettingsPageContainer } from "../components/settings/settingsLayout";
import { Button } from "../components/ui/button";
import { Skeleton } from "../components/ui/skeleton";
import { useLocalProfile } from "../hooks/useLocalProfile";
import { useUsage } from "../state/usage";

function ActivitySummary() {
  const gt = useGT();
  const locale = useLocale();
  const [period] = useState(() => makeWindow(30));
  const { merged, selectedEnvironments, isPending } = useUsage(period);
  const available = selectedEnvironments.some((environment) => environment.summary !== null);
  const activity = profileActivity(merged, period.untilDay);
  const tokens = new Intl.NumberFormat(locale, { notation: "compact", maximumFractionDigits: 1 });
  const days = new Intl.NumberFormat(locale, { style: "unit", unit: "day" });
  const metrics = [
    { label: gt`Total tokens`, value: activity.tokens, format: tokens },
    { label: gt`Peak daily tokens`, value: activity.peak, format: tokens },
    { label: gt`Active days`, value: activity.activeDays, format: days },
    { label: gt`Longest streak`, value: activity.longest, format: days },
    { label: gt`Current streak`, value: activity.current, format: days },
  ];
  return (
    <section className="mx-auto mt-12 w-full max-w-[45rem]">
      <div className="mb-3 flex items-center justify-between gap-4 text-sm text-muted-foreground">
        <h2>{gt`Last 30 days`}</h2>
        <Link
          to="/usage"
          className="inline-flex items-center gap-1 rounded-md py-1 hover:text-foreground"
        >
          {gt`Usage`}
          <ChevronRightIcon className="size-4 rtl:rotate-180" aria-hidden />
        </Link>
      </div>
      <div
        aria-busy={isPending}
        className="divide-y divide-border/60 rounded-2xl border border-border/70 px-2 sm:px-4"
      >
        {[metrics.slice(0, 3), metrics.slice(3)].map((row) => (
          <dl key={row.length} className="flex divide-x divide-border/60 py-4 text-center">
            {row.map(({ label, value, format }) => (
              <div
                key={label}
                className="flex min-w-0 flex-1 flex-col-reverse justify-end gap-1 px-1"
              >
                <dt className="text-pretty text-xs leading-snug text-muted-foreground sm:text-sm">
                  {label}
                </dt>
                <dd className="flex h-6 items-center justify-center text-sm font-medium tabular-nums sm:text-base">
                  {isPending ? (
                    <Skeleton className="h-4 w-12" />
                  ) : available ? (
                    format.format(value)
                  ) : (
                    gt`N/A`
                  )}
                </dd>
              </div>
            ))}
          </dl>
        ))}
      </div>
    </section>
  );
}

function ProfileSettings() {
  const gt = useGT();
  const [profile] = useLocalProfile();
  const [editing, setEditing] = useState(false);
  return (
    <SettingsPageContainer>
      <div id="local-profile">
        {editing ? (
          <>
            <h1 className="mb-3 text-center text-2xl font-medium tracking-tight">{gt`Edit profile`}</h1>
            <ProfileForm onClose={() => setEditing(false)} />
          </>
        ) : (
          <>
            <div className="flex flex-wrap items-center justify-end gap-x-4 gap-y-1 text-sm text-muted-foreground">
              <Button type="button" variant="ghost" onClick={() => setEditing(true)}>
                <PencilIcon aria-hidden />
                {gt`Edit`}
              </Button>
              <span className="inline-flex items-center gap-1.5 text-xs sm:text-sm">
                <LockKeyholeIcon className="size-3.5" aria-hidden />
                {gt`Saved on this device only`}
              </span>
            </div>
            <div className="mt-8 flex flex-col items-center text-center">
              <button
                type="button"
                className="size-26 rounded-full text-4xl transition-opacity hover:opacity-85 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                aria-label={gt`Edit profile`}
                onClick={() => setEditing(true)}
              >
                <ProfileAvatar profile={profile} />
              </button>
              <h1
                className="mt-4 max-w-full text-2xl font-semibold tracking-tight wrap-anywhere"
                dir="auto"
              >
                {profile.name || profile.username || gt`My profile`}
              </h1>
              {profile.username && profile.name ? (
                <p
                  className="mt-1.5 max-w-full text-sm text-muted-foreground wrap-anywhere"
                  dir="ltr"
                >
                  @{profile.username}
                </p>
              ) : null}
            </div>
            <ActivitySummary />
          </>
        )}
      </div>
    </SettingsPageContainer>
  );
}

export const Route = createFileRoute("/_chat/settings/profile")({ component: ProfileSettings });
