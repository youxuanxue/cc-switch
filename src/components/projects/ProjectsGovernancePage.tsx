import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertTriangle,
  CheckCircle2,
  FolderGit2,
  FolderPlus,
  GitBranch,
  Loader2,
  RefreshCw,
  Trash2,
} from "lucide-react";

import { ConfirmDialog } from "@/components/ConfirmDialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { settingsApi } from "@/lib/api";
import { platformApi, type ProjectGovernanceStatus } from "@/lib/api/platform";
import { toast } from "@/lib/toast";

const STORAGE_KEY = "cc-switch:managed-projects:v1";
const MIGRATED_KEY = "cc-switch:managed-projects:migrated:v1";

const RECOVERABLE_DRIFT_CODES = new Set([
  "managed_rule_modified",
  "managed_rule_missing",
  "managed_rule_mode_modified",
  "managed_governance_modified",
  "managed_governance_missing",
  "managed_governance_mode_modified",
  "managed_skill_modified",
  "agents_managed_block_modified",
  "agents_managed_block_missing",
  "foreign_rule_output",
  "foreign_governance_output",
  "foreign_skill_output",
]);

const KNOWN_PROJECT_ERROR_CODES = new Set([
  ...RECOVERABLE_DRIFT_CODES,
  "operation_lock_busy",
]);

interface ParsedProjectError {
  code: string;
  detail?: string;
  isRecoverableDrift: boolean;
}

function parseProjectApplyError(err: unknown): ParsedProjectError {
  const raw = err instanceof Error ? err.message : String(err);
  const sepIndex = raw.indexOf(":");
  if (sepIndex === -1) {
    return {
      code: raw,
      isRecoverableDrift: RECOVERABLE_DRIFT_CODES.has(raw),
    };
  }
  const code = raw.slice(0, sepIndex).trim();
  const detail = raw.slice(sepIndex + 1).trim();
  return {
    code,
    detail: detail || undefined,
    isRecoverableDrift: RECOVERABLE_DRIFT_CODES.has(code),
  };
}

function loadStoredPaths(): string[] {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed)
      ? parsed.filter((item): item is string => typeof item === "string")
      : [];
  } catch {
    return [];
  }
}

function saveStoredPaths(paths: string[]) {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(paths));
  } catch {
    // ignore storage errors
  }
}

export default function ProjectsGovernancePage() {
  const { t } = useTranslation();
  const [paths, setPaths] = useState<string[]>(() => loadStoredPaths());
  const mutationSeqRef = useRef(0);
  const migrationPromiseRef = useRef<Promise<unknown> | null>(null);
  const [statuses, setStatuses] = useState<
    Record<string, ProjectGovernanceStatus>
  >({});
  const [loading, setLoading] = useState(false);
  const [applyingPath, setApplyingPath] = useState<string | null>(null);
  const [applyingAll, setApplyingAll] = useState(false);
  const [driftErrors, setDriftErrors] = useState<
    Record<string, ParsedProjectError>
  >({});
  const [forceConfirmTarget, setForceConfirmTarget] = useState<string | null>(
    null,
  );

  const formatApplyError = useCallback(
    (parsed: ParsedProjectError, rawErr: unknown) => {
      if (KNOWN_PROJECT_ERROR_CODES.has(parsed.code)) {
        return t(`projects.errors.${parsed.code}`, {
          file: parsed.detail ?? "",
        });
      }
      return rawErr instanceof Error ? rawErr.message : String(rawErr);
    },
    [t],
  );

  const refreshAll = useCallback(async (targetPaths: string[]) => {
    if (targetPaths.length === 0) {
      setStatuses({});
      setLoading(false);
      return;
    }
    setLoading(true);
    try {
      const results = await Promise.all(
        targetPaths.map(async (p) => {
          try {
            const info = await platformApi.inspectProject(p);
            return [p, info] as const;
          } catch {
            return [
              p,
              {
                path: p,
                name: p.split("/").filter(Boolean).pop() ?? p,
                is_git: false,
                branch: null,
                status: "not_git",
                installed_version: null,
                bundled_version: "",
              },
            ] as const;
          }
        }),
      );
      setStatuses(Object.fromEntries(results));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    const startSeq = mutationSeqRef.current;
    const syncRegistry = async () => {
      if (typeof platformApi.listManagedProjects !== "function") return;
      try {
        const backendPaths = await platformApi.listManagedProjects();
        if (cancelled || mutationSeqRef.current !== startSeq) return;
        const alreadyMigrated = (() => {
          try {
            return localStorage.getItem(MIGRATED_KEY) === "1";
          } catch {
            return false;
          }
        })();
        let authoritative = backendPaths;
        if (!alreadyMigrated) {
          const localPaths = loadStoredPaths();
          const missingInBackend = localPaths.filter(
            (p) => !backendPaths.includes(p),
          );
          if (
            missingInBackend.length > 0 &&
            typeof platformApi.registerManagedProjects === "function"
          ) {
            const migrationPromise =
              platformApi.registerManagedProjects(missingInBackend);
            migrationPromiseRef.current = migrationPromise;
            try {
              authoritative = await migrationPromise;
            } finally {
              if (migrationPromiseRef.current === migrationPromise) {
                migrationPromiseRef.current = null;
              }
            }
            if (cancelled || mutationSeqRef.current !== startSeq) return;
          }
          try {
            localStorage.setItem(MIGRATED_KEY, "1");
          } catch {
            // ignore storage errors
          }
        }
        saveStoredPaths(authoritative);
        setPaths((prev) =>
          prev.length === authoritative.length &&
          prev.every((val, idx) => val === authoritative[idx])
            ? prev
            : authoritative,
        );
      } catch {
        // Keep localStorage paths if backend registry read fails
      }
    };
    void syncRegistry();
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    void refreshAll(paths);
  }, [paths, refreshAll]);

  const handleRefresh = useCallback(async () => {
    const startSeq = mutationSeqRef.current;
    if (typeof platformApi.listManagedProjects === "function") {
      setLoading(true);
      try {
        const backendPaths = await platformApi.listManagedProjects();
        if (mutationSeqRef.current !== startSeq) {
          setLoading(false);
          return;
        }
        saveStoredPaths(backendPaths);
        const unchanged =
          paths.length === backendPaths.length &&
          paths.every((val, idx) => val === backendPaths[idx]);
        if (!unchanged) {
          setPaths(backendPaths);
          return;
        }
        await refreshAll(backendPaths);
      } catch (err) {
        toast.error(String(err));
        setLoading(false);
      }
      return;
    }
    await refreshAll(paths);
  }, [paths, refreshAll]);

  const handleAddProject = async () => {
    try {
      const selected = await settingsApi.selectConfigDirectory();
      if (!selected) return;
      const info = await platformApi.inspectProject(selected);
      if (!info.is_git) {
        toast.error(t("projects.toast.notGit"));
        return;
      }
      if (paths.includes(selected)) {
        toast.warning(t("projects.toast.alreadyAdded", { name: info.name }));
        return;
      }
      mutationSeqRef.current += 1;
      if (migrationPromiseRef.current) {
        await migrationPromiseRef.current.catch(() => {});
      }
      let nextPaths: string[];
      let canonicalPath = selected;
      if (typeof platformApi.registerManagedProjects === "function") {
        const registered = await platformApi.registerManagedProjects([
          selected,
        ]);
        if (registered.includes(selected)) {
          canonicalPath = selected;
        } else {
          const added = registered.filter((p) => !paths.includes(p));
          if (added.length === 0) {
            saveStoredPaths(registered);
            setPaths((prev) =>
              prev.length === registered.length &&
              prev.every((val, idx) => val === registered[idx])
                ? prev
                : registered,
            );
            toast.warning(
              t("projects.toast.alreadyAdded", { name: info.name }),
            );
            return;
          }
          canonicalPath =
            added.length === 1
              ? added[0]
              : (added.find(
                  (p) =>
                    p.endsWith(`/${info.name}`) || p.endsWith(`\\${info.name}`),
                ) ?? added[0]);
        }
        nextPaths = registered;
      } else {
        nextPaths = [...paths, selected];
      }
      setPaths(nextPaths);
      saveStoredPaths(nextPaths);
      setStatuses((prev) => ({
        ...prev,
        [canonicalPath]: { ...info, path: canonicalPath },
      }));
      toast.success(t("projects.toast.added", { name: info.name }));
    } catch (err) {
      toast.error(String(err));
    }
  };

  const handleRemove = async (target: string) => {
    mutationSeqRef.current += 1;
    if (migrationPromiseRef.current) {
      await migrationPromiseRef.current.catch(() => {});
    }
    let nextPaths: string[];
    if (typeof platformApi.unregisterManagedProject === "function") {
      try {
        nextPaths = await platformApi.unregisterManagedProject(target);
      } catch (err) {
        toast.error(String(err));
        return;
      }
    } else {
      nextPaths = paths.filter((p) => p !== target);
    }
    setPaths(nextPaths);
    saveStoredPaths(nextPaths);
    setStatuses((prev) => {
      const copy = { ...prev };
      delete copy[target];
      return copy;
    });
    setDriftErrors((prev) => {
      if (!(target in prev)) return prev;
      const copy = { ...prev };
      delete copy[target];
      return copy;
    });
  };

  const handleApplyOne = async (target: string, force = false) => {
    setApplyingPath(target);
    try {
      const updated = force
        ? await platformApi.applyProject(target, { force: true })
        : await platformApi.applyProject(target);
      setStatuses((prev) => ({ ...prev, [target]: updated }));
      setDriftErrors((prev) => {
        if (!(target in prev)) return prev;
        const copy = { ...prev };
        delete copy[target];
        return copy;
      });
      toast.success(t("projects.toast.applied", { name: updated.name }));
    } catch (err) {
      const parsed = parseProjectApplyError(err);
      if (parsed.isRecoverableDrift) {
        setDriftErrors((prev) => ({ ...prev, [target]: parsed }));
      }
      toast.error(formatApplyError(parsed, err));
    } finally {
      setApplyingPath(null);
    }
  };

  const pendingPaths = paths.filter((p) => {
    const st = statuses[p]?.status;
    return st === "not_applied" || st === "outdated";
  });

  const handleApplyAll = async () => {
    if (pendingPaths.length === 0) return;
    setApplyingAll(true);
    let okCount = 0;
    try {
      for (const target of pendingPaths) {
        try {
          const updated = await platformApi.applyProject(target);
          setStatuses((prev) => ({ ...prev, [target]: updated }));
          setDriftErrors((prev) => {
            if (!(target in prev)) return prev;
            const copy = { ...prev };
            delete copy[target];
            return copy;
          });
          okCount += 1;
        } catch (err) {
          const parsed = parseProjectApplyError(err);
          if (parsed.isRecoverableDrift) {
            setDriftErrors((prev) => ({ ...prev, [target]: parsed }));
          }
          toast.error(`${target}: ${formatApplyError(parsed, err)}`);
        }
      }
      if (okCount > 0) {
        toast.success(t("projects.toast.appliedAll", { count: okCount }));
      }
    } finally {
      setApplyingAll(false);
    }
  };

  const bundledVersion =
    Object.values(statuses).find((s) => s.bundled_version)?.bundled_version ??
    "";

  const statusBadge = (status?: string) => {
    switch (status) {
      case "up_to_date":
        return (
          <Badge variant="secondary" className="gap-1 text-xs">
            <CheckCircle2 className="h-3 w-3" />
            {t("projects.status.upToDate")}
          </Badge>
        );
      case "outdated":
        return (
          <Badge variant="outline" className="text-xs text-amber-500">
            {t("projects.status.outdated")}
          </Badge>
        );
      case "not_applied":
        return (
          <Badge variant="outline" className="text-xs">
            {t("projects.status.notApplied")}
          </Badge>
        );
      case "not_git":
        return (
          <Badge variant="destructive" className="text-xs">
            {t("projects.status.notGit")}
          </Badge>
        );
      default:
        return (
          <Badge variant="outline" className="text-xs">
            {t("projects.status.checking")}
          </Badge>
        );
    }
  };

  return (
    <div className="flex h-full flex-col gap-4 overflow-auto p-4">
      <Card>
        <CardHeader className="pb-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="space-y-0.5">
              <CardTitle>
                {t("projects.listTitle", { count: paths.length })}
              </CardTitle>
              <p className="text-xs text-muted-foreground">
                {t("projects.description", {
                  version: bundledVersion ? ` (${bundledVersion})` : "",
                })}
              </p>
            </div>
            <div className="flex flex-wrap items-center gap-2">
              {pendingPaths.length > 0 && (
                <Button
                  size="sm"
                  disabled={applyingAll || applyingPath !== null}
                  onClick={() => void handleApplyAll()}
                >
                  {applyingAll && (
                    <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                  )}
                  {t("projects.applyAll", { count: pendingPaths.length })}
                </Button>
              )}
              <Button
                size="sm"
                variant="outline"
                disabled={loading || applyingAll}
                onClick={() => void handleRefresh()}
              >
                <RefreshCw
                  className={`mr-1.5 h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`}
                />
                {t("projects.refresh")}
              </Button>
              <Button
                size="sm"
                variant={paths.length === 0 ? "default" : "outline"}
                disabled={applyingAll}
                onClick={() => void handleAddProject()}
              >
                <FolderPlus className="mr-1.5 h-3.5 w-3.5" />
                {t("projects.add")}
              </Button>
            </div>
          </div>
        </CardHeader>
        <CardContent>
          {paths.length === 0 ? (
            <div className="flex flex-col items-center justify-center gap-3 rounded-lg border border-dashed py-12 text-center">
              <FolderGit2 className="h-8 w-8 text-muted-foreground/70" />
              <div className="space-y-1">
                <p className="text-sm font-medium">
                  {t("projects.emptyTitle")}
                </p>
                <p className="text-xs text-muted-foreground">
                  {t("projects.emptyDescription")}
                </p>
              </div>
              <Button size="sm" onClick={() => void handleAddProject()}>
                <FolderPlus className="mr-1.5 h-3.5 w-3.5" />
                {t("projects.addLocal")}
              </Button>
            </div>
          ) : (
            <div className="space-y-2.5">
              {paths.map((projectPath) => {
                const info = statuses[projectPath];
                const drift = driftErrors[projectPath];
                const isBusy = applyingPath === projectPath || applyingAll;
                return (
                  <div
                    key={projectPath}
                    className="space-y-2 rounded-lg border bg-card/50 px-4 py-3"
                  >
                    <div className="flex flex-wrap items-center justify-between gap-3">
                      <div className="min-w-0 space-y-1">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="font-medium">
                            {info?.name ??
                              projectPath.split("/").filter(Boolean).pop()}
                          </span>
                          {statusBadge(info?.status)}
                          {info?.branch && (
                            <span className="inline-flex items-center gap-1 rounded bg-muted px-1.5 py-0.5 text-xs text-muted-foreground">
                              <GitBranch className="h-3 w-3" />
                              {info.branch}
                            </span>
                          )}
                        </div>
                        <p className="truncate font-mono text-xs text-muted-foreground">
                          {projectPath}
                        </p>
                      </div>
                      <div className="flex shrink-0 items-center gap-2">
                        {info?.is_git !== false && (
                          <Button
                            size="sm"
                            variant={
                              info?.status === "up_to_date"
                                ? "outline"
                                : "default"
                            }
                            disabled={isBusy}
                            onClick={() => void handleApplyOne(projectPath)}
                          >
                            {applyingPath === projectPath && (
                              <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                            )}
                            {info?.status === "up_to_date"
                              ? t("projects.actions.reapply")
                              : info?.status === "outdated"
                                ? t("projects.actions.update")
                                : t("projects.actions.apply")}
                          </Button>
                        )}
                        <Button
                          size="icon"
                          variant="ghost"
                          className="h-8 w-8 text-muted-foreground hover:text-destructive"
                          aria-label={t("projects.actions.remove")}
                          disabled={isBusy}
                          onClick={() => void handleRemove(projectPath)}
                        >
                          <Trash2 className="h-4 w-4" />
                        </Button>
                      </div>
                    </div>
                    {drift && (
                      <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-300">
                        <div className="flex min-w-0 items-center gap-2">
                          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
                          <span className="break-all">
                            {formatApplyError(drift, drift.code)}
                          </span>
                        </div>
                        <Button
                          size="sm"
                          variant="destructive"
                          className="h-7 shrink-0 px-2.5 text-xs"
                          disabled={isBusy}
                          onClick={() => setForceConfirmTarget(projectPath)}
                        >
                          {t("projects.actions.forceApply")}
                        </Button>
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </CardContent>
      </Card>
      <ConfirmDialog
        isOpen={forceConfirmTarget !== null}
        title={t("projects.drift.confirmTitle")}
        message={t("projects.drift.confirmMessage", {
          name: forceConfirmTarget
            ? (statuses[forceConfirmTarget]?.name ??
              forceConfirmTarget.split("/").filter(Boolean).pop() ??
              forceConfirmTarget)
            : "",
          file: forceConfirmTarget
            ? (driftErrors[forceConfirmTarget]?.detail ?? "")
            : "",
        })}
        confirmText={t("projects.drift.confirmAction")}
        variant="destructive"
        pending={
          forceConfirmTarget !== null && applyingPath === forceConfirmTarget
        }
        onConfirm={() => {
          const target = forceConfirmTarget;
          setForceConfirmTarget(null);
          if (target) {
            void handleApplyOne(target, true);
          }
        }}
        onCancel={() => setForceConfirmTarget(null)}
      />
    </div>
  );
}
