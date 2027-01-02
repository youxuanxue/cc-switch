import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import type { SessionMeta } from "@/types";
import {
  sessionsApi,
  type BuildCacheScanReport,
  type ClassifyStaleRegisteredWtsResult,
} from "@/lib/api/sessions";
import type { useSessionPrune } from "./useSessionPrune";
import { normalizeProjectDir, shortenHomePath } from "./utils";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs";
import {
  INACTIVE_CLEANUP_COOLDOWN_MS,
  excludeLiveSessions,
  normalizeStaleCleanupDays,
  sessionLiveProbeSourcePath,
  summarizeCleanupCandidates,
  type SessionCleanupMode,
} from "./sessionCapabilities";

function formatBytes(bytes: number): string {
  if (bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB"];
  let value = bytes;
  let idx = 0;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx += 1;
  }
  return idx === 0
    ? `${Math.round(value)} B`
    : `${value.toFixed(1)} ${units[idx]}`;
}

function parseDaysInput(value: string): number | null {
  const trimmed = value.trim();
  if (!/^\d+$/.test(trimmed)) {
    return null;
  }
  return normalizeStaleCleanupDays(Number(trimmed));
}

export function SessionManagerPruneDialogs({
  sessions: allSessions,
  currentDir,
  filterSummary,
  prune,
  now,
  onDeleted,
}: {
  sessions: SessionMeta[];
  currentDir?: string | null;
  filterSummary?: string;
  prune: ReturnType<typeof useSessionPrune>;
  now?: number;
  onDeleted: (keys: Set<string>) => void;
}) {
  const { t } = useTranslation();
  const initialDays = prune.staleCleanupDays;
  const [plan, setPlan] = useState<ClassifyStaleRegisteredWtsResult>();
  const [scanError, setScanError] = useState("");
  const [scope, setScope] = useState<string>();
  const [initialProject] = useState(currentDir);
  const [includeSessions, setIncludeSessions] = useState(true);
  const [directories, setDirectories] = useState(false);
  const [branches, setBranches] = useState(true);
  const [storage, setStorage] = useState(true);
  const [includeBuildCaches, setIncludeBuildCaches] = useState(false);
  const [buildCacheScan, setBuildCacheScan] =
    useState<BuildCacheScanReport | null>(null);
  const [busy, setBusy] = useState(false);
  const [progress, setProgress] = useState(0);
  const [report, setReport] =
    useState<Awaited<ReturnType<typeof prune.execute>>>();
  useEffect(() => {
    let cancelled = false;
    void sessionsApi
      .classifyStaleRegisteredWtsWorktrees()
      .then((data) => {
        if (!cancelled) setPlan(data);
      })
      .catch((error) => {
        if (!cancelled) setScanError(String(error));
      });
    return () => {
      cancelled = true;
    };
  }, []);
  const owners = useMemo(() => {
    const map = new Map<string, string>();
    for (const item of [...(plan?.removable ?? []), ...(plan?.skipped ?? [])]) {
      map.set(item.path, item.repoPath);
      map.set(item.repoPath, item.repoPath);
    }
    return map;
  }, [plan]);
  const project = useMemo(
    () => (dir?: string | null) => {
      const path = normalizeProjectDir(dir)?.replace(/\\/g, "/") ?? "";
      let prefix = path;
      while (prefix) {
        const owner = owners.get(prefix);
        if (owner) return owner;
        prefix = prefix.slice(0, Math.max(0, prefix.lastIndexOf("/")));
      }
      return path;
    },
    [owners],
  );
  const projects = useMemo(
    () =>
      [
        ...new Set(
          [
            ...owners.values(),
            ...allSessions.map((s) => project(s.projectDir)),
          ].filter(Boolean),
        ),
      ].sort(),
    [owners, allSessions, project],
  );
  const visibleProjects = new Set(
    allSessions.map((s) => project(s.projectDir)).filter(Boolean),
  );
  const selected =
    scope ??
    (project(initialProject) ||
      (visibleProjects.size === 1
        ? [...visibleProjects][0]
        : projects.length
          ? "?"
          : ""));
  const sessions = useMemo(
    () =>
      allSessions.filter(
        (s) => !selected || project(s.projectDir) === selected,
      ),
    [allSessions, selected, project],
  );
  const removable =
    plan?.removable.filter((i) => !selected || i.repoPath === selected) ?? [];
  const skipped =
    plan?.skipped.filter((i) => !selected || i.repoPath === selected) ?? [];
  const [mode, setMode] = useState<SessionCleanupMode>("stale");
  const [protectRecentInactive, setProtectRecentInactive] = useState(true);
  const [daysInput, setDaysInput] = useState(String(initialDays));
  const [liveKeys, setLiveKeys] = useState<Set<string>>(new Set());
  const [verified, setVerified] = useState<SessionMeta[]>();
  const [liveProbeError, setLiveProbeError] = useState<string | null>(null);

  const normalizedDays = parseDaysInput(daysInput);
  const candidateSummary = useMemo(() => {
    if (mode === "stale" && normalizedDays === null) {
      return {
        candidates: [] as SessionMeta[],
        skippedNotDeletable: 0,
        skippedRecent: 0,
      };
    }
    return summarizeCleanupCandidates(
      sessions,
      mode,
      normalizedDays ?? initialDays,
      now,
      {
        inactiveCooldownMs: protectRecentInactive
          ? INACTIVE_CLEANUP_COOLDOWN_MS
          : 0,
      },
    );
  }, [initialDays, mode, normalizedDays, now, protectRecentInactive, sessions]);

  useEffect(() => {
    if (!plan || report || busy) {
      return;
    }

    const { candidates } = candidateSummary;
    if (candidates.length === 0) {
      setLiveKeys(new Set());
      setLiveProbeError(null);
      setVerified(candidates);
      return;
    }

    let cancelled = false;
    setLiveProbeError(null);

    void sessionsApi
      .classifyLiveStates(
        candidates.map((session) => ({
          providerId: session.providerId,
          sessionId: session.sessionId,
          sourcePath: sessionLiveProbeSourcePath(session) ?? null,
        })),
      )
      .then((results) => {
        if (cancelled) {
          return;
        }
        if (
          results.length !== candidates.length ||
          results.some(
            (r, index) =>
              r.sessionId !== candidates[index].sessionId ||
              r.providerId !== candidates[index].providerId ||
              typeof r.isLive !== "boolean",
          )
        )
          throw new Error("Incomplete session status");
        const nextLiveKeys = new Set<string>();
        for (const result of results) {
          if (result.isLive) {
            nextLiveKeys.add(`${result.providerId}:${result.sessionId}`);
          }
        }
        setLiveKeys(nextLiveKeys);
      })
      .catch((error: unknown) => {
        if (cancelled) {
          return;
        }
        setLiveKeys(new Set());
        setLiveProbeError(
          error instanceof Error ? error.message : String(error),
        );
      })
      .finally(() => {
        if (!cancelled) {
          setVerified(candidates);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [candidateSummary, plan, report, busy]);

  const { targets, skippedLive } = useMemo(
    () => excludeLiveSessions(candidateSummary.candidates, liveKeys),
    [candidateSummary.candidates, liveKeys],
  );
  const isProbingLive = verified !== candidateSummary.candidates;
  const buildCacheDays =
    mode === "stale" ? (normalizedDays ?? initialDays) : initialDays;

  useEffect(() => {
    if (selected || report || busy) {
      return;
    }
    let cancelled = false;
    void sessionsApi
      .scanStaleBuildCaches(buildCacheDays)
      .then((scan) => {
        if (!cancelled) {
          setBuildCacheScan(scan);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setBuildCacheScan(null);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [selected, report, busy, buildCacheDays]);

  const cleanStorage = !selected && storage;
  const cleanBuildCaches =
    !selected &&
    includeBuildCaches &&
    (buildCacheScan?.reclaimableBytes ?? 0) > 0;
  const count = directories ? removable.length : 0;
  const branchRemovableCount = removable.filter((i) =>
    Boolean(i.branch),
  ).length;
  const canConfirm =
    plan &&
    selected !== "?" &&
    !busy &&
    !isProbingLive &&
    !liveProbeError &&
    (mode === "inactive" || normalizedDays !== null) &&
    ((includeSessions && targets.length > 0) ||
      count > 0 ||
      cleanStorage ||
      cleanBuildCaches);
  const close = () => {
    if (!busy) prune.setStaleCleanupOpen(false);
  };
  async function confirm() {
    if (!canConfirm) return;
    setScope(selected);
    setBusy(true);
    if (mode === "stale" && normalizedDays)
      prune.setStaleCleanupDays(normalizedDays);
    const result = await prune.execute(
      includeSessions ? targets : [],
      directories ? removable : [],
      branches && branchRemovableCount > 0,
      cleanStorage,
      setProgress,
      onDeleted,
      cleanBuildCaches ? buildCacheDays : null,
    );
    setReport(result);
    setBusy(false);
  }
  const reasons = new Map<string, string[]>();
  for (const item of skipped) {
    const key = item.skipReason ?? "unknown";
    if (!reasons.has(key)) reasons.set(key, []);
    reasons.get(key)!.push(item.path);
  }
  const remaining =
    skipped.length + (report ? removable.length - report.removed : 0);
  return (
    <Dialog open onOpenChange={close}>
      <DialogContent className="max-h-[88vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>
            {report
              ? t("sessionManager.cleanup.done", "清理结果")
              : t("sessionManager.cleanup.action", "清理")}
          </DialogTitle>
          <DialogDescription>
            {selected === "?"
              ? t("sessionManager.cleanup.choose")
              : selected
                ? shortenHomePath(selected)
                : t("sessionManager.cleanup.all", "全部项目")}
          </DialogDescription>
        </DialogHeader>
        <div className="space-y-3 px-6 py-3 text-sm">
          {report ? (
            <div role="status">
              {t("sessionManager.cleanup.summary", {
                defaultValue:
                  "已删除 {{sessions}} 个会话、{{removed}} 个工作目录、{{branchesRemoved}} 个本地分支，清理 {{storage}} 项缓存。",
                ...report,
              })}
              {report.buildCacheReclaimedBytes > 0 && (
                <p className="text-muted-foreground">
                  {t("sessionManager.cleanup.buildCachesSummary", {
                    size: formatBytes(report.buildCacheReclaimedBytes),
                  })}
                </p>
              )}
              {report.errors.map((err, i) => (
                <p role="alert" className="break-all text-destructive" key={i}>
                  {err}
                </p>
              ))}
            </div>
          ) : scanError ? (
            <p role="alert">{scanError}</p>
          ) : !plan ? (
            <p role="status">
              {t("sessionManager.cleanup.scanning", "正在检查工作目录…")}
            </p>
          ) : (
            <fieldset disabled={busy} className="min-w-0 space-y-3">
              <label className="flex items-center gap-3">
                {t("sessionManager.cleanup.scope", "范围")}
                <select
                  className="min-w-0 flex-1 rounded-md border bg-background px-2 py-1"
                  value={selected}
                  onChange={(e) => setScope(e.target.value)}
                >
                  {selected === "?" && (
                    <option disabled value="?">
                      {t("sessionManager.cleanup.choose")}
                    </option>
                  )}
                  <option value="">
                    {t("sessionManager.cleanup.all", "全部项目")}
                  </option>
                  {projects.map((p) => (
                    <option key={p} value={p}>
                      {shortenHomePath(p)}
                    </option>
                  ))}
                </select>
              </label>
              <div className="flex items-center gap-2">
                <Tabs
                  className="flex-1"
                  value={mode}
                  onValueChange={(v) => setMode(v as SessionCleanupMode)}
                >
                  <TabsList className="grid w-full grid-cols-2">
                    <TabsTrigger value="stale">
                      {t("sessionManager.cleanupModeStale")}
                    </TabsTrigger>
                    <TabsTrigger value="inactive">
                      {t("sessionManager.cleanupModeInactive")}
                    </TabsTrigger>
                  </TabsList>
                </Tabs>
                {mode === "stale" && (
                  <>
                    <Label htmlFor="idle-days">
                      {t("sessionManager.staleCleanupDaysLabel")}
                    </Label>
                    <Input
                      id="idle-days"
                      type="number"
                      className="w-20"
                      min={1}
                      max={3650}
                      value={daysInput}
                      onChange={(e) => setDaysInput(e.target.value)}
                    />
                  </>
                )}
              </div>
              {filterSummary && (
                <p className="text-xs text-muted-foreground">
                  {t("sessionManager.cleanup.filterScopeNotice", {
                    defaultValue:
                      "当前列表筛选（{{filter}}）仅作用于闲置会话；工作目录与缓存按所选项目范围扫描。",
                    filter: filterSummary,
                  })}
                </p>
              )}
              {mode === "inactive" && (
                <label className="flex gap-2">
                  <input
                    type="checkbox"
                    checked={protectRecentInactive}
                    onChange={(e) => setProtectRecentInactive(e.target.checked)}
                  />
                  {t("sessionManager.cleanup.protectRecentInactive", {
                    defaultValue: "保留最近 1 小时内活跃的会话",
                  })}
                </label>
              )}
              {mode === "stale" && normalizedDays === null && (
                <p role="alert">
                  {t("sessionManager.staleCleanupInvalidDays")}
                </p>
              )}
              {isProbingLive ? (
                <p>{t("sessionManager.cleanupProbingLive")}</p>
              ) : liveProbeError ? (
                <p role="alert">{liveProbeError}</p>
              ) : (
                <>
                  <label className="flex gap-2">
                    <input
                      type="checkbox"
                      checked={includeSessions && targets.length > 0}
                      disabled={!targets.length}
                      onChange={(e) => setIncludeSessions(e.target.checked)}
                    />
                    {t("sessionManager.cleanup.sessions", {
                      defaultValue: "闲置会话 {{count}}",
                      count: targets.length,
                    })}
                  </label>
                  {skippedLive + candidateSummary.skippedNotDeletable > 0 && (
                    <p className="text-muted-foreground">
                      {t("sessionManager.cleanup.protected", {
                        defaultValue:
                          "保留 {{live}} 个活跃会话、{{other}} 个不可删会话",
                        live: skippedLive,
                        other: candidateSummary.skippedNotDeletable,
                      })}
                    </p>
                  )}
                  {mode === "inactive" &&
                    candidateSummary.skippedRecent > 0 && (
                      <p className="text-muted-foreground">
                        {t("sessionManager.cleanup.protectedRecent", {
                          defaultValue:
                            "已保留 {{count}} 个最近 1 小时内活跃的会话",
                          count: candidateSummary.skippedRecent,
                        })}
                      </p>
                    )}
                </>
              )}
              {!selected && (
                <>
                  <label className="flex gap-2">
                    <input
                      type="checkbox"
                      checked={storage}
                      onChange={(e) => setStorage(e.target.checked)}
                    />
                    {t("sessionManager.cleanup.cache", "空目录和失效缓存")}
                  </label>
                  {buildCacheScan && (
                    <label className="flex gap-2">
                      <input
                        type="checkbox"
                        checked={
                          includeBuildCaches &&
                          buildCacheScan.reclaimableBytes > 0
                        }
                        disabled={buildCacheScan.reclaimableBytes === 0}
                        onChange={(e) =>
                          setIncludeBuildCaches(e.target.checked)
                        }
                      />
                      {t("sessionManager.cleanup.buildCaches", {
                        days: buildCacheScan.days,
                        size: formatBytes(buildCacheScan.reclaimableBytes),
                      })}
                    </label>
                  )}
                </>
              )}
              <label className="flex flex-wrap items-baseline gap-x-2">
                <input
                  type="checkbox"
                  checked={count > 0}
                  disabled={!removable.length}
                  onChange={(e) => setDirectories(e.target.checked)}
                />
                <span>
                  {t("sessionManager.cleanup.directories", {
                    defaultValue: "已合并的工作目录 {{count}}",
                    count: removable.length,
                  })}
                </span>
                <span className="text-xs text-muted-foreground">
                  {t("sessionManager.cleanup.directoriesCooldownHint", {
                    defaultValue: "（静置超 24 小时）",
                  })}
                </span>
              </label>
              {count > 0 && (
                <>
                  <label className="flex gap-2">
                    <input
                      type="checkbox"
                      checked={branches && branchRemovableCount > 0}
                      disabled={branchRemovableCount === 0}
                      onChange={(e) => setBranches(e.target.checked)}
                    />
                    {t("sessionManager.cleanup.branches", {
                      defaultValue: "对应的本地分支 {{count}}",
                      count: branchRemovableCount,
                    })}
                  </label>
                  <details open>
                    <summary className="cursor-pointer">
                      {t("sessionManager.cleanup.details", "查看删除清单")}
                    </summary>
                    {removable.map((i) => (
                      <p className="break-all" key={i.path}>
                        {shortenHomePath(i.path)}
                        {branches && i.branch
                          ? ` · ${i.branch}`
                          : !i.branch
                            ? ` · ${t("sessionManager.cleanup.detachedHead", "游离 HEAD（不删分支）")}`
                            : ""}
                      </p>
                    ))}
                  </details>
                </>
              )}
            </fieldset>
          )}
          {remaining > 0 && (
            <div className="space-y-1 border-t pt-3">
              <p>
                {t("sessionManager.cleanup.kept", {
                  defaultValue: "保留 {{count}} 个工作目录",
                  count: remaining,
                })}
              </p>
              {[...reasons].map(([reason, paths]) => (
                <details key={reason} className="text-muted-foreground">
                  <summary className="cursor-pointer">
                    {t(`sessionManager.cleanup.${reason}`)} · {paths.length}
                  </summary>
                  {paths.map((p) => (
                    <p key={p} className="break-all pl-4">
                      {shortenHomePath(p)}
                    </p>
                  ))}
                </details>
              ))}
            </div>
          )}
          {busy && (
            <progress
              className="w-full"
              max={count || 1}
              value={progress || undefined}
            />
          )}
        </div>
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={close}>
            {report ? t("common.close", "关闭") : t("common.cancel", "取消")}
          </Button>
          {!report && (
            <Button
              variant="destructive"
              disabled={!canConfirm}
              onClick={confirm}
            >
              {t("sessionManager.cleanup.confirm", "确认清理")}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
