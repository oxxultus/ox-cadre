import { DEFAULT_CLIENT_SETTINGS } from "@t3tools/contracts/settings";
import { __setClientSettingsForTests, getClientSettings } from "../../hooks/useSettings";
import { ensureLocalApi } from "../../localApi";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { DesktopLanguageStep } from "./DesktopLanguageStep";

it("saves a native language choice before desktop setup and skips the step on reload", async () => {
  const key = "cadre:desktop-language-selected:v1";
  const profileKey = "cadre:profile:v1";
  localStorage.removeItem(profileKey);
  const previous = getClientSettings();
  __setClientSettingsForTests(DEFAULT_CLIENT_SETTINGS);
  sessionStorage.removeItem(key);
  try {
    const step = () => (
      <DesktopLanguageStep>
        <p>Next step</p>
      </DesktopLanguageStep>
    );
    {
      await using screen = await render(step());
      using write = vi
        .spyOn(ensureLocalApi().persistence, "setClientSettings")
        .mockRejectedValueOnce(new Error("write failed"))
        .mockResolvedValue(undefined);
      const picker = screen.getByRole("combobox", { name: "Language" });
      await picker.click();
      await page.getByRole("option", { name: "한국어" }).click();
      await expect.element(picker).toHaveTextContent("한국어");
      const next = screen.getByRole("button", { name: "Continue" });
      await next.click();
      await expect
        .element(screen.getByRole("alert"))
        .toHaveTextContent("Could not save your language. Try again.");
      expect(sessionStorage.getItem(key)).toBeNull();
      await next.click();
      await expect.element(screen.getByRole("heading", { name: /프로필|profile/i })).toBeVisible();
      await screen.getByRole("textbox", { name: /^(?:이름|name)$/i }).fill("Cadre Tester");
      await screen.getByRole("textbox", { name: /사용자 이름|username/i }).fill("@cadre_test");
      await screen.getByRole("textbox", { name: /이메일|email/i }).fill("test@example.com");
      await screen.getByRole("button", { name: /계속|continue/i }).click();
      expect(JSON.parse(localStorage.getItem(profileKey) ?? "null")).toMatchObject({
        name: "Cadre Tester",
        username: "cadre_test",
        email: "test@example.com",
      });
      await expect.element(screen.getByText("Next step")).toBeVisible();
      expect(write).toHaveBeenCalledWith(expect.objectContaining({ language: "ko" }));
      expect(getClientSettings().language).toBe("ko");
      expect(screen.router?.state.location.pathname).toBe("/welcome");
    }
    await using reopened = await render(step());
    await expect.element(reopened.getByText("Next step")).toBeVisible();
  } finally {
    __setClientSettingsForTests(previous);
    sessionStorage.removeItem(key);
    localStorage.removeItem(profileKey);
  }
});

it("does not intercept direct links", async () => {
  await using screen = await render(<DesktopLanguageStep>Settings</DesktopLanguageStep>, {
    router: "/settings",
  });
  await expect.element(screen.getByText("Settings")).toBeVisible();
});
