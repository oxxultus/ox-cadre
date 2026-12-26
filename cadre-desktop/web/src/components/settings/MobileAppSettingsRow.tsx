import { Link } from "@tanstack/react-router";
import { QrCodeIcon } from "lucide-react";
import { isLocalEnvironmentDisabled } from "../../localEnvironment";
import { usePrimaryEnvironment } from "~/state/environments";
import { msg, T, useGT, useMessages, Var } from "gt-react";

import { AndroidIcon, AppleIcon } from "../Icons";
import { Button } from "../ui/button";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "../ui/popover";
import { QRCodeSvg } from "../ui/qr-code";
import { SettingsRow } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";

export function PhonePairingShortcut() {
  const gt = useGT();
  const primary = usePrimaryEnvironment();
  if (
    !window.desktopBridge ||
    isLocalEnvironmentDisabled() ||
    !primary?.serverConfig?.environment.capabilities.privateDesktopRoutes
  )
    return null;
  return (
    <SettingsRow
      title={gt`Use Cadre on your phone`}
      control={
        <Button
          variant="outline"
          size="sm"
          render={<Link to="/settings/access" search={{ machine: primary.environmentId }} />}
        >
          <QrCodeIcon aria-hidden />
          <T>Pair phone</T>
        </Button>
      }
    />
  );
}

const stores = [
  {
    label: msg("iPhone and iPad"),
    store: "App Store",
    url: import.meta.env.VITE_CADRE_IOS_DOWNLOAD_URL?.trim() ?? "",
    Icon: AppleIcon,
  },
  {
    label: "Android",
    store: "Google Play",
    url: import.meta.env.VITE_CADRE_ANDROID_DOWNLOAD_URL?.trim() ?? "",
    Icon: AndroidIcon,
  },
].filter(({ url }) => url.startsWith("https://"));

export function MobileAppSettingsRow() {
  const searchableSetting = useSearchableSetting();
  const gt = useGT();
  const m = useMessages();
  if (stores.length === 0) return null;
  return (
    <SettingsRow
      {...searchableSetting("mobile-app")}
      description={gt`Connect to your server from your phone or tablet.`}
      control={
        <div className="flex items-center gap-2">
          {stores.map(({ label, store, url, Icon }) => (
            <Popover key={store}>
              <PopoverTrigger render={<Button size="sm" variant="outline" />}>
                <Icon />
                {m(label)}
              </PopoverTrigger>
              <PopoverPopup align="end">
                <div className="flex flex-col items-center gap-3">
                  <PopoverTitle>{store}</PopoverTitle>
                  <p className="text-xs text-muted-foreground">
                    <T>Scan with your phone camera.</T>
                  </p>
                  <div className="rounded-lg bg-white p-1.5">
                    <QRCodeSvg
                      value={url}
                      size={128}
                      level="M"
                      marginSize={1}
                      title={gt`${{ store }} link`}
                    />
                  </div>
                  <Button
                    size="sm"
                    variant="outline"
                    render={<a href={url} target="_blank" rel="noreferrer noopener" />}
                  >
                    <T>
                      Open <Var>{store}</Var>
                    </T>
                  </Button>
                </div>
              </PopoverPopup>
            </Popover>
          ))}
        </div>
      }
    />
  );
}
