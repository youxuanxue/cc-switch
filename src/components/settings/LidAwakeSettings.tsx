import { useEffect, useState } from "react";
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
  const [enabled, setEnabled] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!isMac()) return;
    void settingsApi
      .getLidAwakeStatus()
      .then(setEnabled)
      .catch((error) => toast.error(`读取合盖不睡眠状态失败: ${String(error)}`));
  }, []);

  if (!isMac()) return null;

  const toggle = async (value: boolean) => {
    setBusy(true);
    try {
      setEnabled(await settingsApi.setLidAwake(value));
    } catch (error) {
      toast.error(`设置合盖不睡眠失败: ${String(error)}`);
    } finally {
      setBusy(false);
    }
  };

  return (
    <SettingsBlock title="合盖不睡眠">
      <SettingsCard>
        <SettingsRow
          label="合上屏幕时保持唤醒"
          description="需要管理员授权，设置会持久生效，重启后仍保留。长时间离开电脑前建议关闭。"
          control={
            <Switch
              checked={enabled}
              disabled={busy}
              onCheckedChange={(value) => void toggle(value)}
              aria-label="合盖不睡眠"
            />
          }
        />
      </SettingsCard>
    </SettingsBlock>
  );
}
