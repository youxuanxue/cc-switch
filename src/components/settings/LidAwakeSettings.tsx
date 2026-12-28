import { useEffect, useState } from "react";
import { Switch } from "@/components/ui/switch";
import { settingsApi } from "@/lib/api/settings";
import { isMac } from "@/lib/platform";
import { toast } from "@/lib/toast";
import { SettingsBlock, SettingsCard, SettingsRow } from "@/components/settings/SettingsLayout";

export function LidAwakeSettings() {
  const [enabled, setEnabled] = useState(false);
  const [busy, setBusy] = useState(false);
  useEffect(() => { if (isMac()) void settingsApi.getLidAwakeStatus().then(setEnabled); }, []);
  if (!isMac()) return null;
  const toggle = async (value: boolean) => {
    setBusy(true);
    try { setEnabled(await settingsApi.setLidAwake(value)); }
    finally { setBusy(false); }
  };
  return (
    <SettingsBlock title="合盖不睡眠">
      <SettingsCard>
        <SettingsRow
          label="合上屏幕时保持唤醒"
          description="需要管理员授权，设置会持久生效，重启后仍保留。长时间离开电脑前建议关闭。"
          control={<Switch checked={enabled} disabled={busy} onCheckedChange={(v) => void toggle(v)} aria-label="合盖不睡眠" />}
        />
      </SettingsCard>
    </SettingsBlock>
  );
}
