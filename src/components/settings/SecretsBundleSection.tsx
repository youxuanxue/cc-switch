import { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { open, save } from "@tauri-apps/plugin-dialog";
import {
  FileKey2,
  FilePlus2,
  FolderPlus,
  Loader2,
  Lock,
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

  const loadCandidates = useCallback(async () => {
    setLoading(true);
    try {
      const list = await secretsBundleApi.listCandidates();
      setCandidates(list);
      setSelected((prev) => {
        if (prev.size > 0) return prev;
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

  const selectedCount = useMemo(
    () => candidates.filter((c) => c.exists && selected.has(c.relPath)).length,
    [candidates, selected],
  );

  const selectedBytes = useMemo(
    () =>
      candidates
        .filter((c) => c.exists && selected.has(c.relPath))
        .reduce((acc, c) => acc + c.sizeBytes, 0),
    [candidates, selected],
  );

  const handleExport = async () => {
    const paths = candidates
      .filter((c) => c.exists && selected.has(c.relPath))
      .map((c) => c.relPath);
    if (paths.length === 0) return;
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
        paths,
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
    </div>
  );
}
