import { useTranslation } from "react-i18next";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { isMac, isWindows, isLinux } from "@/lib/platform";

// Terminal options per platform
const MACOS_TERMINALS = [
  { value: "terminal", labelKey: "settings.terminal.options.macos.terminal" },
  { value: "iterm2", labelKey: "settings.terminal.options.macos.iterm2" },
  { value: "alacritty", labelKey: "settings.terminal.options.macos.alacritty" },
  { value: "kitty", labelKey: "settings.terminal.options.macos.kitty" },
  { value: "ghostty", labelKey: "settings.terminal.options.macos.ghostty" },
  { value: "otty", labelKey: "settings.terminal.options.macos.otty" },
  { value: "oxideterm", labelKey: "settings.terminal.options.macos.oxideterm" },
  { value: "wezterm", labelKey: "settings.terminal.options.macos.wezterm" },
  { value: "kaku", labelKey: "settings.terminal.options.macos.kaku" },
  { value: "warp", labelKey: "settings.terminal.options.macos.warp" },
] as const;

const WINDOWS_TERMINALS = [
  { value: "cmd", labelKey: "settings.terminal.options.windows.cmd" },
  {
    value: "powershell",
    labelKey: "settings.terminal.options.windows.powershell",
  },
  { value: "wt", labelKey: "settings.terminal.options.windows.wt" },
] as const;

const LINUX_TERMINALS = [
  {
    value: "gnome-terminal",
    labelKey: "settings.terminal.options.linux.gnomeTerminal",
  },
  { value: "konsole", labelKey: "settings.terminal.options.linux.konsole" },
  {
    value: "xfce4-terminal",
    labelKey: "settings.terminal.options.linux.xfce4Terminal",
  },
  { value: "alacritty", labelKey: "settings.terminal.options.linux.alacritty" },
  { value: "kitty", labelKey: "settings.terminal.options.linux.kitty" },
  { value: "ghostty", labelKey: "settings.terminal.options.linux.ghostty" },
  { value: "ptyxis", labelKey: "settings.terminal.options.linux.ptyxis" },
  { value: "kgx", labelKey: "settings.terminal.options.linux.gnomeConsole" },
  {
    value: "terminator",
    labelKey: "settings.terminal.options.linux.terminator",
  },
  { value: "wezterm", labelKey: "settings.terminal.options.linux.wezterm" },
  { value: "foot", labelKey: "settings.terminal.options.linux.foot" },
] as const;

// Get terminals for the current platform
function getTerminalOptions() {
  if (isMac()) {
    return MACOS_TERMINALS;
  }
  if (isWindows()) {
    return WINDOWS_TERMINALS;
  }
  if (isLinux()) {
    return LINUX_TERMINALS;
  }
  // Fallback to macOS options
  return MACOS_TERMINALS;
}

// Get default terminal for the current platform
function getDefaultTerminal(): string {
  if (isMac()) {
    return "terminal";
  }
  if (isWindows()) {
    return "cmd";
  }
  if (isLinux()) {
    return "gnome-terminal";
  }
  return "terminal";
}

export interface TerminalSettingsProps {
  value?: string;
  openMode?: "tab" | "window";
  onChange: (value: string) => void;
  onOpenModeChange?: (value: "tab" | "window") => void;
}

export function TerminalSettings({
  value,
  openMode,
  onChange,
  onOpenModeChange,
}: TerminalSettingsProps) {
  const { t } = useTranslation();
  return (
    <section className="space-y-2">
      <header className="space-y-1">
        <h3 className="text-sm font-medium">{t("settings.terminal.title")}</h3>
        <p className="text-xs text-muted-foreground">
          {t("settings.terminal.description")}
        </p>
      </header>
      <TerminalSelect
        value={value}
        onChange={onChange}
        openMode={openMode}
        onOpenModeChange={onOpenModeChange}
      />
      <p className="text-xs text-muted-foreground">
        {t("settings.terminal.fallbackHint")}
      </p>
    </section>
  );
}

/** 首选终端的下拉框（设置 → 通用 → 窗口与终端那一行的控件）。 */
export function TerminalSelect({
  value,
  onChange,
  openMode,
  onOpenModeChange,
  className,
}: TerminalSettingsProps & { className?: string }) {
  const { t } = useTranslation();
  const terminals = getTerminalOptions();
  const currentValue = value || getDefaultTerminal();

  const currentOpenMode = openMode === "window" ? "window" : "tab";
  const showItermOpenMode =
    isMac() && (currentValue === "iterm2" || currentValue === "iterm");
  return (
    <div className="flex flex-col items-start gap-2">
      <Select value={currentValue} onValueChange={onChange}>
        <SelectTrigger
          className={className ?? "w-[200px]"}
          aria-label={t("settings.terminal.title")}
        >
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {terminals.map((terminal) => (
            <SelectItem key={terminal.value} value={terminal.value}>
              {t(terminal.labelKey)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      {showItermOpenMode ? (
        <>
          <p className="pt-2 text-xs text-muted-foreground">
            {t("settings.terminal.openModeDescription")}
          </p>
          <Select
            value={currentOpenMode}
            onValueChange={(value) =>
              onOpenModeChange?.(value === "window" ? "window" : "tab")
            }
          >
            <SelectTrigger
              className="w-[200px]"
              aria-label={t("settings.terminal.openModeDescription")}
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="tab">
                {t("settings.terminal.openMode.tab")}
              </SelectItem>
              <SelectItem value="window">
                {t("settings.terminal.openMode.window")}
              </SelectItem>
            </SelectContent>
          </Select>
        </>
      ) : null}
    </div>
  );
}
