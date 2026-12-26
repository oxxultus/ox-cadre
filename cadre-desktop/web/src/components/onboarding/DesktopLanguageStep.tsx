import { useLocation, useNavigate } from "@tanstack/react-router";
import { SYSTEM_LANGUAGE } from "@t3tools/client-runtime/locales";
import { T, useGT } from "gt-react";
import { ArrowRightIcon, LanguagesIcon } from "lucide-react";
import { useState, type ReactNode } from "react";

import {
  persistClientSettingsUpdate,
  useClientSettings,
  useClientSettingsHydrationStatus,
} from "../../hooks/useSettings";
import { whenLocaleReady } from "../../i18n/runtime";
import { SetupSteps } from "./SetupSteps";
import { CadreMark } from "../CadreMark";
import { ProfileForm } from "../ProfileForm";
import { LanguageSelect } from "../LanguageSelect";
import { WorkspacePageHeader } from "../WorkspacePageHeader";
import { Button } from "../ui/button";

const LANGUAGE_STEP_KEY = "cadre:desktop-language-selected:v1";

export function DesktopLanguageStep({ children }: { readonly children: ReactNode }) {
  const setup = useLocation({
    select: ({ pathname, searchStr }) =>
      pathname === "/" || (!searchStr && /^\/welcome\/?$/.test(pathname)),
  });
  const hydration = useClientSettingsHydrationStatus();
  const complete = useClientSettings((settings) => settings.onboardingCompletedAt !== null);
  const navigate = useNavigate();
  const [showProfile, setShowProfile] = useState(false);
  const [confirmed, setConfirmed] = useState(() => {
    try {
      return sessionStorage.getItem(LANGUAGE_STEP_KEY) === "true";
    } catch {
      return false;
    }
  });

  if (!setup || complete || confirmed || hydration === "failed" || hydration === "retrying") {
    return children;
  }
  if (hydration !== "ready") return null;
  if (!showProfile) return <LanguagePage onContinue={() => setShowProfile(true)} />;
  return (
    <main data-cadre-onboarding="" className="flex h-dvh min-h-0 flex-col">
      <WorkspacePageHeader electron />
      <SetupSteps step={2} />
      <div className="flex min-h-0 flex-1 overflow-y-auto scrollbar-gutter-both px-6 pt-3 pb-12">
        <div data-cadre-panel="welcome" className="m-auto grid w-full max-w-lg gap-3 p-6 sm:p-8">
          <h1 className="text-center text-3xl font-semibold tracking-tight">
            <T>Create your profile</T>
          </h1>
          <ProfileForm
            onContinue={() => {
              // A returning user can rerun setup with existing projects, which the home gate skips.
              void navigate({ to: "/welcome", replace: true }).then(() => {
                setConfirmed(true);
                try {
                  sessionStorage.setItem(LANGUAGE_STEP_KEY, "true");
                } catch {
                  // The current window can still advance if storage is unavailable.
                }
              });
            }}
          />
        </div>
      </div>
    </main>
  );
}

function LanguagePage({ onContinue }: { readonly onContinue: () => void }) {
  const gt = useGT();
  const savedLanguage = useClientSettings((settings) => settings.language);
  const [language, setLanguage] = useState(savedLanguage ?? SYSTEM_LANGUAGE);
  const [status, setStatus] = useState<"idle" | "saving" | "error">("idle");
  const saving = status === "saving";

  async function save() {
    if (saving) return;
    setStatus("saving");
    try {
      await persistClientSettingsUpdate((current) => ({ ...current, language }));
      await whenLocaleReady();
      onContinue();
    } catch {
      setStatus("error");
    }
  }

  return (
    <main data-cadre-onboarding="" className="flex h-dvh min-h-0 w-full flex-col">
      <WorkspacePageHeader electron />
      <SetupSteps step={1} />
      <div className="flex min-h-0 flex-1 overflow-y-auto scrollbar-gutter-both px-6 pt-3 pb-12">
        <form
          data-cadre-panel="welcome"
          className="m-auto w-full max-w-[29rem] p-6 sm:p-9"
          onSubmit={(event) => {
            event.preventDefault();
            void save();
          }}
        >
          <CadreMark className="mx-auto mb-5 size-22" />
          <h1 className="text-center text-3xl font-semibold tracking-tight text-balance text-foreground">
            <T>Welcome to Cadre</T>
          </h1>
          <p className="mt-3 text-center text-sm text-muted-foreground">
            <T>Choose the language you want to use in Cadre.</T>
          </p>
          <fieldset disabled={saving} className="mt-10 grid min-w-0 gap-2">
            <div className="flex items-center gap-2 text-sm font-medium">
              <LanguagesIcon className="size-4 text-muted-foreground" aria-hidden />
              {gt`Language`}
            </div>
            <LanguageSelect language={language} onChange={setLanguage} />
          </fieldset>
          {status === "error" ? (
            <p role="alert" className="mt-3 text-sm text-destructive">
              <T>Could not save your language. Try again.</T>
            </p>
          ) : null}
          <div className="mt-5 grid">
            <Button type="submit" size="lg" disabled={saving}>
              <T>Continue</T>
              <ArrowRightIcon aria-hidden />
            </Button>
          </div>
        </form>
      </div>
    </main>
  );
}
