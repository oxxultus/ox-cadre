import { nativeLanguageName, SYSTEM_LANGUAGE } from "@t3tools/client-runtime/locales";
import { msg, useGT, useMessages } from "gt-react";

import { resolveWebLocaleSelection, SUPPORTED_LOCALES } from "../i18n/locales";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "./ui/select";

const systemDefault = msg("System default");

export function LanguageSelect({
  language,
  onChange,
  compact = false,
}: {
  readonly language: string;
  readonly onChange: (language: string) => void;
  readonly compact?: boolean;
}) {
  const gt = useGT();
  const m = useMessages();
  const value = SUPPORTED_LOCALES.includes(language) ? language : SYSTEM_LANGUAGE;
  const systemLabel = m(systemDefault);
  const systemLocale =
    !compact && value === SYSTEM_LANGUAGE
      ? resolveWebLocaleSelection(
          SYSTEM_LANGUAGE,
          navigator.languages,
          window.desktopBridge?.getPreferredSystemLanguages(),
        ).catalogLocale
      : undefined;
  return (
    <Select
      value={value}
      onValueChange={(next) => {
        if (next) onChange(next);
      }}
    >
      <SelectTrigger
        size={compact ? "sm" : "lg"}
        className={compact ? "w-full sm:w-40" : undefined}
        aria-label={gt`Language`}
      >
        <SelectValue>
          {value === SYSTEM_LANGUAGE
            ? systemLocale
              ? `${systemLabel} · ${nativeLanguageName(systemLocale)}`
              : systemLabel
            : nativeLanguageName(value)}
        </SelectValue>
      </SelectTrigger>
      <SelectPopup align={compact ? "end" : "start"} alignItemWithTrigger={false}>
        <SelectItem hideIndicator={compact} value={SYSTEM_LANGUAGE}>
          {systemLabel}
        </SelectItem>
        {SUPPORTED_LOCALES.map((locale) => (
          <SelectItem hideIndicator={compact} key={locale} value={locale}>
            <span lang={locale}>{nativeLanguageName(locale)}</span>
          </SelectItem>
        ))}
      </SelectPopup>
    </Select>
  );
}
