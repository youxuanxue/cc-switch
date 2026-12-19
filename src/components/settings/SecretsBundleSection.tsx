import { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { open, save } from "@tauri-apps/plugin-dialog";
import {
  Clock,
  Cloud,
  FileKey2,
  FilePlus2,
  FolderOpen,
  FolderPlus,
  KeyRound,
  Loader2,
  Lock,
  Play,
  RefreshCw,
  Trash2,
  Unlock,
} from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import {
  secretsBundleApi,
  type SecretsBundleCandidate,
  type SecretsBundlePreviewResult,
  type SecretsBundleScheduleConfig,
  type SecretsBundleScheduleSnapshot,
} from "@/lib/api/secretsBundle";
import { toast } from "@/lib/toast";

function formatBytes(bytes: number): string {
  if (bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB"];
  let val = bytes;
  let idx = 0;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return idx === 0 ? `${Math.round(val)} B` : `${val.toFixed(1)} ${units[idx]}`;
}

export function SecretsBundleSection() {
  const { t } = useTranslation();
  const [candidates, setCandidates] = useState<SecretsBundleCandidate[]>([]);
  const [selected, setSelected] = useState<Set<string>>(() => new Set());
  const [loading, setLoading] = useState(false);

  // Export state
  const [exportPassphrase, setExportPassphrase] = useState("");
  const [exporting, setExporting] = useState(false);

  // Restore state
  const [restoreBundlePath, setRestoreBundlePath] = useState("");
  const [restorePassphrase, setRestorePassphrase] = useState("");
  const [previewing, setPreviewing] = useState(false);
  const [preview, setPreview] = useState<SecretsBundlePreviewResult | null>(
    null,
  );
  const [restoreSelected, setRestoreSelected] = useState<Set<string>>(
    () => new Set(),
  );
  const [restoring, setRestoring] = useState(false);

  // Schedule state
  const [schedule, setSchedule] =
    useState<SecretsBundleScheduleSnapshot | null>(null);
  const [schedDraft, setSchedDraft] =
    useState<SecretsBundleScheduleConfig | null>(null);
  const [keychainInput, setKeychainInput] = useState("");
  const [savingKeychain, setSavingKeychain] = useState(false);
  const [savingSchedule, setSavingSchedule] = useState(false);
  const [runningScheduleNow, setRunningScheduleNow] = useState(false);

  const loadCandidates = useCallback(async () => {
    setLoading(true);
    try {
      const [list, sched] = await Promise.all([
        secretsBundleApi.listCandidates(),
        secretsBundleApi.getSchedule(),
      ]);
      setCandidates(list);
      setSchedule(sched);
      setSchedDraft(sched.config);
      setSelected((prev) => {
        if (prev.size > 0) return prev;
        if (sched.config.selectedRelPaths.length > 0) {
          const existingSet = new Set(
            list.filter((c) => c.exists).map((c) => c.relPath),
          );
          const picked = sched.config.selectedRelPaths.filter((p) =>
            existingSet.has(p),
          );
          if (picked.length > 0) return new Set(picked);
        }
        return new Set(list.filter((c) => c.exists).map((c) => c.relPath));
      });
    } catch (err) {
      toast.error(String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadCandidates();
  }, [loadCandidates]);

  const toggleItem = (relPath: string, checked: boolean) => {
    setSelected((prev) => {
      const next = new Set(prev);
      if (checked) {
        next.add(relPath);
      } else {
        next.delete(relPath);
      }
      return next;
    });
  };

  const handleAddCustom = async (directory: boolean) => {
    try {
      const picked = await open({
        directory,
        multiple: false,
      });
      if (!picked || typeof picked !== "string") return;
      const item = await secretsBundleApi.inspectPath(picked);
      const list = await secretsBundleApi.listCandidates();
      setCandidates(list);
      setSelected((prev) => {
        const next = new Set(prev);
        next.add(item.relPath);
        if (
          list.some(
            (c) => c.relPath === ".cc-switch/secrets-bundle-custom.json",
          )
        ) {
          next.add(".cc-switch/secrets-bundle-custom.json");
        }
        return next;
      });
      toast.success(
        t("settings.secretsBundle.addedCustomToast", { path: item.relPath }),
      );
    } catch (err) {
      toast.error(String(err));
    }
  };

  const handleRemoveCustom = async (relPath: string) => {
    try {
      await secretsBundleApi.removeCustomPath(relPath);
      const list = await secretsBundleApi.listCandidates();
      setCandidates(list);
      setSelected((prev) => {
        const next = new Set(prev);
        next.delete(relPath);
        if (
          !list.some(
            (c) => c.relPath === ".cc-switch/secrets-bundle-custom.json",
          )
        ) {
          next.delete(".cc-switch/secrets-bundle-custom.json");
        }
        return next;
      });
    } catch (err) {
      toast.error(String(err));
    }
  };

  const selectedExistingPaths = useMemo(
    () =>
      candidates
        .filter((c) => c.exists && selected.has(c.relPath))
        .map((c) => c.relPath),
    [candidates, selected],
  );

  const selectedCount = selectedExistingPaths.length;

  const selectedBytes = useMemo(
    () =>
      candidates
        .filter((c) => c.exists && selected.has(c.relPath))
        .reduce((acc, c) => acc + c.sizeBytes, 0),
    [candidates, selected],
  );

  const handleExport = async () => {
    if (selectedExistingPaths.length === 0) return;
    if (exportPassphrase.trim().length < 4) {
      toast.error(t("settings.secretsBundle.passphraseTooShort"));
      return;
    }
    const stamp = new Date().toISOString().slice(0, 10).replace(/-/g, "");
    const outputPath = await save({
      defaultPath: `cc-switch-secrets-${stamp}.enc`,
      filters: [{ name: "Encrypted Bundle", extensions: ["enc"] }],
    });
    if (!outputPath) return;

    setExporting(true);
    try {
      const res = await secretsBundleApi.exportBundle(
        selectedExistingPaths,
        outputPath,
        exportPassphrase,
      );
      setExportPassphrase("");
      toast.success(
        t("settings.secretsBundle.exportSuccess", {
          count: res.fileCount,
          size: formatBytes(res.totalBytes),
        }),
      );
    } catch (err) {
      toast.error(String(err));
    } finally {
      setExporting(false);
    }
  };

  const handlePickBundle = async () => {
    const picked = await open({
      directory: false,
      multiple: false,
      filters: [{ name: "Encrypted Bundle", extensions: ["enc"] }],
    });
    if (picked && typeof picked === "string") {
      setRestoreBundlePath(picked);
      setPreview(null);
      setRestoreSelected(new Set());
    }
  };

  const handlePreviewRestore = async () => {
    if (!restoreBundlePath || restorePassphrase.trim().length < 4) {
      toast.error(t("settings.secretsBundle.passphraseTooShort"));
      return;
    }
    setPreviewing(true);
    try {
      const res = await secretsBundleApi.previewBundle(
        restoreBundlePath,
        restorePassphrase,
      );
      setPreview(res);
      setRestoreSelected(new Set(res.entries.map((e) => e.relPath)));
    } catch (err) {
      setPreview(null);
      toast.error(String(err));
    } finally {
      setPreviewing(false);
    }
  };

  const handleConfirmRestore = async () => {
    if (!preview || restoreSelected.size === 0) return;
    setRestoring(true);
    try {
      const res = await secretsBundleApi.restoreBundle(
        restoreBundlePath,
        restorePassphrase,
        [...restoreSelected],
      );
      setRestorePassphrase("");
      setPreview(null);
      toast.success(
        t("settings.secretsBundle.restoreSuccess", {
          count: res.restoredCount,
          size: formatBytes(res.restoredBytes),
        }),
      );
      void loadCandidates();
    } catch (err) {
      toast.error(String(err));
    } finally {
      setRestoring(false);
    }
  };

  const handlePickScheduleDir = async () => {
    const picked = await open({ directory: true, multiple: false });
    if (picked && typeof picked === "string") {
      setSchedDraft((prev) => (prev ? { ...prev, targetDir: picked } : prev));
    }
  };

  const handleSaveKeychain = async (value: string | null) => {
    setSavingKeychain(true);
    try {
      const next = await secretsBundleApi.setKeychainPassphrase(value);
      setSchedule(next);
      setKeychainInput("");
      toast.success(
        value
          ? t("settings.secretsBundle.keychainSaved")
          : t("settings.secretsBundle.keychainCleared"),
      );
    } catch (err) {
      toast.error(String(err));
    } finally {
      setSavingKeychain(false);
    }
  };

  const handleSaveSchedule = async () => {
    if (!schedDraft) return;
    if (schedDraft.enabled && selectedExistingPaths.length === 0) return;
    setSavingSchedule(true);
    try {
      const next = await secretsBundleApi.saveSchedule({
        ...schedDraft,
        selectedRelPaths: selectedExistingPaths,
      });
      setSchedule(next);
      setSchedDraft(next.config);
      toast.success(t("settings.secretsBundle.scheduleSaved"));
    } catch (err) {
      toast.error(String(err));
    } finally {
      setSavingSchedule(false);
    }
  };

  const handleRunScheduleNow = async () => {
    if (!schedDraft || selectedExistingPaths.length === 0) return;
    setRunningScheduleNow(true);
    try {
      const saved = await secretsBundleApi.saveSchedule({
        ...schedDraft,
        selectedRelPaths: selectedExistingPaths,
      });
      setSchedule(saved);
      setSchedDraft(saved.config);

      const next = await secretsBundleApi.runScheduledBackupNow();
      setSchedule(next);
      setSchedDraft(next.config);
      toast.success(t("settings.secretsBundle.scheduleRunSuccess"));
    } catch (err) {
      try {
        const latest = await secretsBundleApi.getSchedule();
        setSchedule(latest);
        setSchedDraft(latest.config);
      } catch {
        // Ignore follow-up refresh failures
      }
      toast.error(String(err));
    } finally {
      setRunningScheduleNow(false);
    }
  };

  return (
    <div className="space-y-6">
      {/* 1. Pack & Export */}
      <div className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h4 className="text-sm font-medium">
              {t("settings.secretsBundle.packTitle")}
            </h4>
            <p className="text-xs text-muted-foreground">
              {t("settings.secretsBundle.packHint")}
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            <Button
              size="sm"
              variant="outline"
              disabled={loading || exporting}
              onClick={() => void handleAddCustom(false)}
            >
              <FilePlus2 className="mr-1.5 h-3.5 w-3.5" />
              {t("settings.secretsBundle.addFile")}
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={loading || exporting}
              onClick={() => void handleAddCustom(true)}
            >
              <FolderPlus className="mr-1.5 h-3.5 w-3.5" />
              {t("settings.secretsBundle.addFolder")}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={loading || exporting}
              onClick={() => void loadCandidates()}
            >
              <RefreshCw
                className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`}
              />
            </Button>
          </div>
        </div>

        <div className="divide-y rounded-lg border border-border/80">
          {candidates.map((item) => {
            const isChecked = item.exists && selected.has(item.relPath);
            return (
              <div
                key={item.relPath}
                className="flex items-center justify-between gap-3 px-3 py-2 text-sm"
              >
                <label
                  className={`flex min-w-0 flex-1 items-center gap-2.5 ${
                    item.exists
                      ? "cursor-pointer"
                      : "cursor-not-allowed opacity-50"
                  }`}
                >
                  <Checkbox
                    checked={isChecked}
                    disabled={!item.exists || exporting}
                    onCheckedChange={(v) =>
                      toggleItem(item.relPath, Boolean(v))
                    }
                  />
                  <span className="truncate font-mono text-xs">
                    ~/{item.relPath}
                  </span>
                  <Badge variant="outline" className="text-[11px]">
                    {item.kind === "dir"
                      ? t("settings.secretsBundle.kindDir")
                      : t("settings.secretsBundle.kindFile")}
                  </Badge>
                </label>
                <div className="flex shrink-0 items-center gap-2 text-xs text-muted-foreground">
                  {item.exists ? (
                    <span>{formatBytes(item.sizeBytes)}</span>
                  ) : (
                    <span>{t("settings.secretsBundle.missing")}</span>
                  )}
                  {item.isCustom && (
                    <Button
                      size="icon"
                      variant="ghost"
                      className="h-6 w-6 text-muted-foreground hover:text-destructive"
                      aria-label={t("settings.secretsBundle.removeCustom")}
                      onClick={() => void handleRemoveCustom(item.relPath)}
                    >
                      <Trash2 className="h-3.5 w-3.5" />
                    </Button>
                  )}
                </div>
              </div>
            );
          })}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <Input
            type="password"
            className="max-w-xs"
            placeholder={t("settings.secretsBundle.passphrasePlaceholder")}
            value={exportPassphrase}
            disabled={exporting}
            onChange={(e) => setExportPassphrase(e.target.value)}
          />
          <Button
            size="sm"
            disabled={
              exporting ||
              selectedCount === 0 ||
              exportPassphrase.trim().length < 4
            }
            onClick={() => void handleExport()}
          >
            {exporting ? (
              <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
            ) : (
              <Lock className="mr-1.5 h-3.5 w-3.5" />
            )}
            {t("settings.secretsBundle.exportButton", {
              count: selectedCount,
              size: formatBytes(selectedBytes),
            })}
          </Button>
        </div>
      </div>

      {/* 2. Preview & Restore */}
      <div className="space-y-3 border-t border-border pt-5">
        <div>
          <h4 className="text-sm font-medium">
            {t("settings.secretsBundle.restoreTitle")}
          </h4>
          <p className="text-xs text-muted-foreground">
            {t("settings.secretsBundle.restoreHint")}
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <Button
            size="sm"
            variant="outline"
            disabled={previewing || restoring}
            onClick={() => void handlePickBundle()}
          >
            <FileKey2 className="mr-1.5 h-3.5 w-3.5" />
            {t("settings.secretsBundle.selectBundle")}
          </Button>
          {restoreBundlePath && (
            <span className="max-w-xs truncate font-mono text-xs text-muted-foreground">
              {restoreBundlePath}
            </span>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <Input
            type="password"
            className="max-w-xs"
            placeholder={t(
              "settings.secretsBundle.restorePassphrasePlaceholder",
            )}
            value={restorePassphrase}
            disabled={previewing || restoring}
            onChange={(e) => setRestorePassphrase(e.target.value)}
          />
          <Button
            size="sm"
            variant="outline"
            disabled={
              previewing ||
              restoring ||
              !restoreBundlePath ||
              restorePassphrase.trim().length < 4
            }
            onClick={() => void handlePreviewRestore()}
          >
            {previewing ? (
              <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
            ) : (
              <Unlock className="mr-1.5 h-3.5 w-3.5" />
            )}
            {t("settings.secretsBundle.previewButton")}
          </Button>
        </div>

        {preview && (
          <div className="space-y-3 rounded-lg border border-border/80 p-3">
            <div className="divide-y">
              {preview.entries.map((entry) => {
                const checked = restoreSelected.has(entry.relPath);
                return (
                  <label
                    key={entry.relPath}
                    className="flex cursor-pointer items-center justify-between gap-2 py-1.5 text-xs"
                  >
                    <span className="flex min-w-0 items-center gap-2">
                      <Checkbox
                        checked={checked}
                        disabled={restoring}
                        onCheckedChange={(v) => {
                          setRestoreSelected((prev) => {
                            const next = new Set(prev);
                            if (v) next.add(entry.relPath);
                            else next.delete(entry.relPath);
                            return next;
                          });
                        }}
                      />
                      <span className="truncate font-mono">
                        ~/{entry.relPath}
                      </span>
                    </span>
                    <span className="flex shrink-0 items-center gap-2 text-muted-foreground">
                      <span>{formatBytes(entry.sizeBytes)}</span>
                      <Badge
                        variant={entry.willOverwrite ? "outline" : "secondary"}
                        className="text-[11px]"
                      >
                        {entry.willOverwrite
                          ? t("settings.secretsBundle.statusOverwrite")
                          : t("settings.secretsBundle.statusNew")}
                      </Badge>
                    </span>
                  </label>
                );
              })}
            </div>
            <div className="flex justify-end">
              <Button
                size="sm"
                disabled={restoring || restoreSelected.size === 0}
                onClick={() => void handleConfirmRestore()}
              >
                {restoring && (
                  <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                )}
                {t("settings.secretsBundle.confirmRestore", {
                  count: restoreSelected.size,
                })}
              </Button>
            </div>
          </div>
        )}
      </div>

      {/* 3. Scheduled Auto-Backup (iCloud Drive + Keychain) */}
      {schedDraft && (
        <div className="space-y-3 border-t border-border pt-5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <h4 className="flex items-center gap-1.5 text-sm font-medium">
                <Clock className="h-4 w-4" />
                {t("settings.secretsBundle.scheduleTitle")}
              </h4>
              <p className="text-xs text-muted-foreground">
                {t("settings.secretsBundle.scheduleHint")}
              </p>
            </div>
            <Badge
              variant={
                schedule?.keychainPassphraseSet ? "secondary" : "outline"
              }
              className="gap-1 text-[11px]"
            >
              <KeyRound className="h-3 w-3" />
              {schedule?.keychainPassphraseSet
                ? t("settings.secretsBundle.keychainReady")
                : t("settings.secretsBundle.keychainMissing")}
            </Badge>
          </div>

          <div className="flex flex-wrap items-center gap-4 text-xs">
            <label className="flex cursor-pointer items-center gap-2">
              <Checkbox
                checked={schedDraft.enabled}
                onCheckedChange={(v) =>
                  setSchedDraft((d) => (d ? { ...d, enabled: Boolean(v) } : d))
                }
              />
              <span>{t("settings.secretsBundle.scheduleEnabled")}</span>
            </label>
            <label className="flex items-center gap-1.5">
              <span className="text-muted-foreground">
                {t("settings.secretsBundle.scheduleInterval")}
              </span>
              <Input
                type="number"
                min={1}
                max={720}
                className="h-7 w-20 text-xs"
                value={schedDraft.intervalHours}
                onChange={(e) =>
                  setSchedDraft((d) =>
                    d
                      ? {
                          ...d,
                          intervalHours: Math.min(
                            720,
                            Math.max(
                              1,
                              Number.parseInt(e.target.value, 10) || 24,
                            ),
                          ),
                        }
                      : d,
                  )
                }
              />
            </label>
            <label className="flex items-center gap-1.5">
              <span className="text-muted-foreground">
                {t("settings.secretsBundle.scheduleRetain")}
              </span>
              <Input
                type="number"
                min={1}
                max={100}
                className="h-7 w-20 text-xs"
                value={schedDraft.retainCount}
                onChange={(e) =>
                  setSchedDraft((d) =>
                    d
                      ? {
                          ...d,
                          retainCount: Math.min(
                            100,
                            Math.max(
                              1,
                              Number.parseInt(e.target.value, 10) || 5,
                            ),
                          ),
                        }
                      : d,
                  )
                }
              />
            </label>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <Input
              className="min-w-[240px] flex-1 font-mono text-xs"
              placeholder={t("settings.secretsBundle.scheduleTargetDir")}
              value={schedDraft.targetDir}
              onChange={(e) =>
                setSchedDraft((d) =>
                  d ? { ...d, targetDir: e.target.value } : d,
                )
              }
            />
            <Button
              size="sm"
              variant="outline"
              onClick={() => void handlePickScheduleDir()}
            >
              <FolderOpen className="mr-1.5 h-3.5 w-3.5" />
              {t("settings.secretsBundle.scheduleBrowse")}
            </Button>
            {schedule?.defaultIcloudDir &&
              schedDraft.targetDir !== schedule.defaultIcloudDir && (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() =>
                    setSchedDraft((d) =>
                      d
                        ? { ...d, targetDir: schedule.defaultIcloudDir ?? "" }
                        : d,
                    )
                  }
                >
                  <Cloud className="mr-1.5 h-3.5 w-3.5" />
                  {t("settings.secretsBundle.scheduleUseIcloud")}
                </Button>
              )}
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <Input
              type="password"
              className="max-w-xs"
              placeholder={t("settings.secretsBundle.keychainPlaceholder")}
              value={keychainInput}
              disabled={savingKeychain}
              onChange={(e) => setKeychainInput(e.target.value)}
            />
            <Button
              size="sm"
              variant="outline"
              disabled={savingKeychain || keychainInput.trim().length < 4}
              onClick={() => void handleSaveKeychain(keychainInput)}
            >
              {savingKeychain && (
                <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
              )}
              {t("settings.secretsBundle.keychainSaveButton")}
            </Button>
            {schedule?.keychainPassphraseSet && (
              <Button
                size="sm"
                variant="ghost"
                disabled={savingKeychain}
                onClick={() => void handleSaveKeychain(null)}
              >
                {t("settings.secretsBundle.keychainClearButton")}
              </Button>
            )}
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <Button
              size="sm"
              variant="outline"
              disabled={
                savingSchedule ||
                runningScheduleNow ||
                (schedDraft.enabled && selectedCount === 0)
              }
              onClick={() => void handleSaveSchedule()}
            >
              {savingSchedule && (
                <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
              )}
              {t("settings.secretsBundle.scheduleSaveButton")}
            </Button>
            <Button
              size="sm"
              disabled={
                runningScheduleNow ||
                savingSchedule ||
                selectedCount === 0 ||
                !schedule?.keychainPassphraseSet
              }
              onClick={() => void handleRunScheduleNow()}
            >
              {runningScheduleNow ? (
                <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
              ) : (
                <Play className="mr-1.5 h-3.5 w-3.5" />
              )}
              {t("settings.secretsBundle.scheduleRunNowButton")}
            </Button>
          </div>

          {(schedule?.config.lastBackupAt || schedule?.config.lastError) && (
            <p className="text-xs text-muted-foreground">
              {schedule.config.lastError
                ? t("settings.secretsBundle.scheduleLastError", {
                    error: schedule.config.lastError,
                  })
                : t("settings.secretsBundle.scheduleLastSuccess", {
                    time: schedule.config.lastBackupAt ?? "",
                    file: schedule.config.lastBackupFile ?? "",
                  })}
            </p>
          )}
        </div>
      )}
    </div>
  );
}
