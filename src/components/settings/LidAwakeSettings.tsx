import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Switch } from "@/components/ui/switch";
import { settingsApi } from "@/lib/api/settings";
import { isMac } from "@/lib/platform";
import { toast } from "@/lib/toast";
import {
  SettingsBlock,
  SettingsCard,
  SettingsRow,
} from "@/components/settings/SettingsLayout";

export function LidAwakeSettings() {
  const { t } = useTranslation();
  const mac = isMac();
  const [enabled, setEnabled] = useState(false);
  const [loading, setLoading] = useState(mac);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!mac) return;
    let cancelled = false;
    setLoading(true);
    void settingsApi
      .getLidAwakeStatus()
      .then((status) => {
        if (!cancelled) setEnabled(status);
      })
      .catch((error) => {
        if (!cancelled) {
          toast.error(
            t("settings.lidAwake.loadError", { error: String(error) }),
          );
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [mac, t]);

  if (!mac) return null;

  const toggle = async (value: boolean) => {
    setBusy(true);
    try {
      setEnabled(await settingsApi.setLidAwake(value));
    } catch (error) {
      toast.error(t("settings.lidAwake.saveError", { error: String(error) }));
    } finally {
      setBusy(false);
    }
  };

  return (
    <SettingsBlock title={t("settings.lidAwake.title")}>
      <SettingsCard>
        <SettingsRow
          label={t("settings.lidAwake.label")}
          description={t("settings.lidAwake.description")}
          control={
            <Switch
              checked={enabled}
              disabled={loading || busy}
              onCheckedChange={(value) => void toggle(value)}
              aria-label={t("settings.lidAwake.ariaLabel")}
            />
          }
        />
      </SettingsCard>
    </SettingsBlock>
  );
}
