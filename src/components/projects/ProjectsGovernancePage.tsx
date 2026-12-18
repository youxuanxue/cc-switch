import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  CheckCircle2,
  FolderGit2,
  FolderPlus,
  GitBranch,
  Loader2,
  RefreshCw,
  Trash2,
} from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { settingsApi } from "@/lib/api";
import { platformApi, type ProjectGovernanceStatus } from "@/lib/api/platform";
import { toast } from "@/lib/toast";

const STORAGE_KEY = "cc-switch:managed-projects:v1";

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
  const [statuses, setStatuses] = useState<
    Record<string, ProjectGovernanceStatus>
  >({});
  const [loading, setLoading] = useState(false);
  const [applyingPath, setApplyingPath] = useState<string | null>(null);
  const [applyingAll, setApplyingAll] = useState(false);

  const refreshAll = useCallback(async (targetPaths: string[]) => {
    if (targetPaths.length === 0) {
      setStatuses({});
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
    void refreshAll(paths);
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
      const next = [...paths, selected];
      setPaths(next);
      saveStoredPaths(next);
      setStatuses((prev) => ({ ...prev, [selected]: info }));
      toast.success(t("projects.toast.added", { name: info.name }));
    } catch (err) {
      toast.error(String(err));
    }
  };

  const handleRemove = (target: string) => {
    const next = paths.filter((p) => p !== target);
    setPaths(next);
    saveStoredPaths(next);
    setStatuses((prev) => {
      const copy = { ...prev };
      delete copy[target];
      return copy;
    });
  };

  const handleApplyOne = async (target: string) => {
    setApplyingPath(target);
    try {
      const updated = await platformApi.applyProject(target);
      setStatuses((prev) => ({ ...prev, [target]: updated }));
      toast.success(t("projects.toast.applied", { name: updated.name }));
    } catch (err) {
      toast.error(String(err));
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
          okCount += 1;
        } catch (err) {
          toast.error(`${target}: ${String(err)}`);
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
                onClick={() => void refreshAll(paths)}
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
                const isBusy = applyingPath === projectPath || applyingAll;
                return (
                  <div
                    key={projectPath}
                    className="flex flex-wrap items-center justify-between gap-3 rounded-lg border bg-card/50 px-4 py-3"
                  >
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
                        onClick={() => handleRemove(projectPath)}
                      >
                        <Trash2 className="h-4 w-4" />
                      </Button>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </CardContent>
      </Card>
    </div>
  );
}
