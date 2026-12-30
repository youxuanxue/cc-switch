import React, {
  useCallback,
  useEffect,
  useImperativeHandle,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { Loader2 } from "lucide-react";

import { toast } from "@/lib/toast";
import { useSkillsResync } from "./useSkillsResync";
import {
  createSkillsInteractionGuard,
  type SkillsInteractionGuard,
  type SkillsInteractionOwner,
} from "./skillsInteractionGuard";

import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Checkbox } from "@/components/ui/checkbox";
import { Switch } from "@/components/ui/switch";
import { settingsApi, skillsApi } from "@/lib/api";
import { platformApi, type BundledPlatformCatalog } from "@/lib/api/platform";
import {
  APP_ICON_MAP,
  DEFAULT_VISIBLE_APPS,
  orderAppIds,
} from "@/config/appConfig";
import { APP_SPECS } from "@/config/appSpecs";
import type { VisibleApps } from "@/types";
import {
  appIdToSkillsCoreAgent,
  skillsCoreAgentLabel,
  skillsCoreApi,
  type SkillsCoreDoctor,
} from "@/lib/api/skillsCore";
import { formatSkillError } from "@/lib/errors/skillErrorParser";
import { skillDecisionCopy } from "@/lib/skillsCoreDecision";

export interface SkillsCorePanelHandle {
  openDiscovery: () => void;
  openImport: () => void;
  syncNow: () => void;
}

interface SkillsCorePanelProps {
  onOpenDiscovery: () => void;
  onInteractionBlockedChange?: (blocked: boolean) => void;
  visibleApps?: VisibleApps;
  appOrder?: string[];
}

interface UnifiedGlobalSkill {
  name: string;
  description: string;
  bundled: boolean;
  installed: boolean;
  behindCatalog: boolean;
}

const SkillsCorePanel = React.forwardRef<
  SkillsCorePanelHandle,
  SkillsCorePanelProps
>(
  (
    { onOpenDiscovery, onInteractionBlockedChange, visibleApps, appOrder },
    ref,
  ) => {
    const { t } = useTranslation();
    const [doctor, setDoctor] = useState<SkillsCoreDoctor | null>(null);
    const [bundled, setBundled] = useState<BundledPlatformCatalog | null>(null);
    const [interactionOwner, setInteractionOwner] =
      useState<SkillsInteractionOwner | null>(null);
    const interactionGuardRef = useRef<SkillsInteractionGuard | null>(null);
    if (!interactionGuardRef.current) {
      interactionGuardRef.current =
        createSkillsInteractionGuard(setInteractionOwner);
    }
    const interactionGuard = interactionGuardRef.current;
    const interactionBlocked = interactionOwner !== null;
    const [doctorLoading, setDoctorLoading] = useState(true);
    const [doctorError, setDoctorError] = useState<string | null>(null);

    const loadBundled = useCallback(async () => {
      try {
        if (typeof platformApi.bundledSkills !== "function") return;
        const catalog = await platformApi.bundledSkills();
        setBundled(catalog);
      } catch {
        // Non-fatal in unit tests or environments without bundled platform/
      }
    }, []);

    const loadDoctor = useCallback(async () => {
      setDoctorLoading(true);
      setDoctorError(null);
      try {
        const report = await skillsCoreApi.doctor();
        setDoctor(report);
        setDoctorError(null);
        void loadBundled();
        return report;
      } catch (error) {
        setDoctorError(String(error));
        throw error;
      } finally {
        setDoctorLoading(false);
      }
    }, [loadBundled]);

    useEffect(() => {
      void loadDoctor().catch(() => undefined);
    }, [loadDoctor]);

    useEffect(() => {
      onInteractionBlockedChange?.(interactionBlocked);
    }, [interactionBlocked, onInteractionBlockedChange]);

    const run = useCallback(
      async (
        action: () => Promise<SkillsCoreDoctor | void>,
        refreshAfterVoid = true,
      ) => {
        const lease = interactionGuard.acquire("legacy");
        if (!lease) return;
        try {
          const report = await action();
          if (report) {
            setDoctor(report);
            void loadBundled();
          } else if (refreshAfterVoid) {
            await loadDoctor();
          }
        } catch (err) {
          toast.error(String(err));
          await loadDoctor().catch(() => undefined);
        } finally {
          interactionGuard.release(lease);
        }
      },
      [interactionGuard, loadBundled, loadDoctor],
    );

    const handleImport = useCallback(
      (archive = false) => {
        if (interactionBlocked) return;
        void run(async () => {
          const path = archive
            ? await skillsApi.openZipFileDialog()
            : await settingsApi.selectConfigDirectory();
          if (!path) return;
          try {
            return await skillsCoreApi.importPaths([path]);
          } catch (error) {
            const message =
              error instanceof Error ? error.message : String(error);
            throw formatSkillError(message, t, "skills.import").description;
          }
        });
      },
      [interactionBlocked, run, t],
    );

    const resync = useSkillsResync();
    const handleSync = useCallback(() => {
      if (!interactionBlocked) void run(resync);
    }, [interactionBlocked, run, resync]);

    const handleDoctorRetry = useCallback(async () => {
      const lease = interactionGuard.acquire("legacy");
      if (!lease) return;
      try {
        await loadDoctor().catch(() => undefined);
      } finally {
        interactionGuard.release(lease);
      }
    }, [interactionGuard, loadDoctor]);

    useImperativeHandle(
      ref,
      () => ({
        openDiscovery: onOpenDiscovery,
        openImport: () => {
          void handleImport();
        },
        syncNow: handleSync,
      }),
      [handleImport, handleSync, onOpenDiscovery],
    );

    const effectiveVisible = visibleApps ?? DEFAULT_VISIBLE_APPS;
    const allSupportedAgents = [
      ...orderAppIds(appOrder)
        .filter((appId) => APP_SPECS[appId].skills && effectiveVisible[appId])
        .flatMap((appId) => {
          const base = {
            token: appIdToSkillsCoreAgent(appId),
            label: skillsCoreAgentLabel(appIdToSkillsCoreAgent(appId)),
            icon: APP_ICON_MAP[appId]?.icon ?? null,
          };
          if (appId === "workbuddy") {
            return [
              base,
              {
                token: "workbuddy-ai",
                label: skillsCoreAgentLabel("workbuddy-ai"),
                icon: APP_ICON_MAP.workbuddy?.icon ?? null,
              },
            ];
          }
          return [base];
        }),
      {
        token: "cursor",
        label: skillsCoreAgentLabel("cursor"),
        icon: null,
      },
    ];

    const activeAgents = doctor?.open ? doctor.in_use_agents : [];
    const installedSet = bundled?.installed_agents?.length
      ? new Set(bundled.installed_agents)
      : null;
    const sidebarSkillsAgents = installedSet
      ? allSupportedAgents.filter(
          ({ token }) =>
            installedSet.has(token) || activeAgents.includes(token),
        )
      : allSupportedAgents;
    const hasActiveAgents = Boolean(doctor?.open && activeAgents.length > 0);

    const handleToggleAgent = (token: string, nextChecked: boolean) => {
      if (interactionBlocked || !doctor) return;
      if (nextChecked) {
        if (!doctor.open) {
          void run(() => skillsCoreApi.open([token], []));
        } else {
          void run(() => skillsCoreApi.agentsAdd(token));
        }
      } else if (doctor.open) {
        void run(() => skillsCoreApi.agentsRemove(token));
      }
    };

    // Build one unified global skills list: 9 built-in skills + any extra custom/community skills
    const libraryByName = new Map(
      (doctor?.library ?? []).map((item) => [item.name.toLowerCase(), item]),
    );
    const bundledNames = new Set(
      (bundled?.skills ?? []).map((item) => item.name.toLowerCase()),
    );

    const unifiedSkills: UnifiedGlobalSkill[] = [
      ...(bundled?.skills ?? []).map((item) => {
        const lib = libraryByName.get(item.name.toLowerCase());
        return {
          name: item.name,
          description: item.description,
          bundled: true,
          installed: item.installed || Boolean(lib),
          behindCatalog: Boolean(lib?.behind_catalog),
        };
      }),
      ...(doctor?.library ?? [])
        .filter((item) => !bundledNames.has(item.name.toLowerCase()))
        .map((item) => ({
          name: item.name,
          description: "",
          bundled: false,
          installed: true,
          behindCatalog: Boolean(item.behind_catalog),
        })),
    ];

    const missingBundledNames = unifiedSkills
      .filter((s) => s.bundled && !s.installed)
      .map((s) => s.name);

    const alignedCount = doctor
      ? doctor.projections.filter((p) => p.aligned).length
      : 0;
    const totalProjections = doctor ? doctor.projections.length : 0;

    return (
      <div className="flex h-full flex-col gap-4 overflow-auto p-4">
        {doctorError && (
          <Alert variant="destructive" role="alert">
            <AlertTitle>{t("common.error")}</AlertTitle>
            <AlertDescription className="flex flex-wrap items-center gap-3">
              <span className="break-all">{doctorError}</span>
              <Button
                size="sm"
                variant="outline"
                disabled={doctorLoading || interactionBlocked}
                onClick={() => void handleDoctorRetry()}
              >
                {t("common.retry")}
              </Button>
            </AlertDescription>
          </Alert>
        )}

        {!doctor ? (
          <Card aria-busy={doctorLoading}>
            <CardContent className="flex items-center justify-center py-8 text-muted-foreground">
              {doctorLoading && (
                <p role="status">
                  <Loader2 className="mr-2 inline h-4 w-4 animate-spin" />
                  {t("skills.core.loading")}
                </p>
              )}
            </CardContent>
          </Card>
        ) : (
          <>
            {/* 1. 顶部：同步目标 AI 工具 */}
            <Card>
              <CardHeader className="pb-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="space-y-0.5">
                    <CardTitle>
                      {t("skills.core.installedToolsTitle", {
                        count: sidebarSkillsAgents.length,
                      })}
                    </CardTitle>
                    <p className="text-xs text-muted-foreground">
                      {t("skills.core.installedToolsHint")}
                    </p>
                  </div>
                  <div className="flex items-center gap-3">
                    {doctor.open && (
                      <>
                        <Badge variant="secondary">
                          {t("skills.core.aligned")}: {alignedCount}/
                          {totalProjections}
                        </Badge>
                        <label className="flex items-center gap-2 text-xs text-muted-foreground">
                          <span>{t("skills.core.followCatalog")}</span>
                          <Switch
                            checked={doctor.follow_catalog}
                            disabled={interactionBlocked}
                            onCheckedChange={(on) =>
                              void run(() => skillsCoreApi.followCatalog(on))
                            }
                          />
                        </label>
                      </>
                    )}
                  </div>
                </div>
              </CardHeader>
              <CardContent className="space-y-2">
                <div
                  role="group"
                  aria-label={t("skills.core.inUse")}
                  className="grid grid-cols-2 gap-2 sm:grid-cols-3 lg:grid-cols-5"
                >
                  {sidebarSkillsAgents.map(({ token, label, icon }) => {
                    const isActive = activeAgents.includes(token);
                    return (
                      <label
                        key={token}
                        className={`flex cursor-pointer items-center gap-2 rounded-lg border px-3 py-2 text-sm transition-colors ${
                          isActive
                            ? "border-primary bg-primary/10 font-medium"
                            : "border-border/80 bg-card/40 hover:bg-accent/40"
                        }`}
                      >
                        <Checkbox
                          checked={isActive}
                          disabled={interactionBlocked}
                          onCheckedChange={(checked) =>
                            handleToggleAgent(token, Boolean(checked))
                          }
                        />
                        {icon ? <span className="shrink-0">{icon}</span> : null}
                        <span className="truncate">{label}</span>
                      </label>
                    );
                  })}
                </div>
                {doctor.broken.length > 0 && (
                  <p className="text-xs text-destructive">
                    {t("skills.core.broken")}: {doctor.broken.join(", ")}
                  </p>
                )}
                {bundled && !bundled.global_claude_md_synced && (
                  <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs">
                    <span>{t("skills.core.globalClaudeMdBanner")}</span>
                    <Button
                      size="sm"
                      variant="outline"
                      disabled={interactionBlocked}
                      onClick={() =>
                        void run(async () => {
                          await platformApi.syncGlobalClaudeMd();
                          toast.success(
                            t("skills.core.globalClaudeMdSyncedToast"),
                          );
                        })
                      }
                    >
                      {t("skills.core.globalClaudeMdSync")}
                    </Button>
                  </div>
                )}
              </CardContent>
            </Card>

            {/* 2. 主体：唯一一张全局技能列表 */}
            <Card>
              <CardHeader className="pb-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="space-y-0.5">
                    <CardTitle>
                      {t("skills.core.library")}
                      {unifiedSkills.length > 0
                        ? `（${unifiedSkills.filter((s) => s.installed).length}/${unifiedSkills.length}）`
                        : ""}
                    </CardTitle>
                    <p className="text-xs text-muted-foreground">
                      {t("skills.core.libraryDirLabel")}{" "}
                      <code className="rounded bg-muted px-1 py-0.5 text-xs">
                        {bundled?.library_root ?? "~/.cc-switch/skills"}
                      </code>
                    </p>
                  </div>
                  <div className="flex flex-wrap items-center gap-2">
                    {missingBundledNames.length > 0 && (
                      <Button
                        size="sm"
                        disabled={interactionBlocked || !hasActiveAgents}
                        onClick={() =>
                          void run(async () => {
                            const next =
                              await platformApi.installBundledSkills(
                                missingBundledNames,
                              );
                            toast.success(
                              t("skills.core.enableAllBundledToast", {
                                count: missingBundledNames.length,
                              }),
                            );
                            return next;
                          })
                        }
                      >
                        {t("skills.core.enableAllBundled", {
                          count: missingBundledNames.length,
                        })}
                      </Button>
                    )}
                    {doctor.library.some((skill) => skill.behind_catalog) && (
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={interactionBlocked}
                        onClick={() => void run(() => skillsCoreApi.upgrade())}
                      >
                        {t("skills.core.upgradeAll")}
                      </Button>
                    )}
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={interactionBlocked || !hasActiveAgents}
                      onClick={() => handleImport(true)}
                    >
                      {t("skills.installFromZip.button")}
                    </Button>
                  </div>
                </div>
              </CardHeader>
              <CardContent>
                {!hasActiveAgents && (
                  <p className="mb-3 rounded-md bg-muted/50 px-3 py-2 text-xs text-muted-foreground">
                    {t("skills.core.selectToolFirst")}
                  </p>
                )}
                {unifiedSkills.length === 0 ? (
                  <p className="text-sm text-muted-foreground">
                    {t("skills.core.libraryEmpty")}
                  </p>
                ) : (
                  <div className="grid grid-cols-1 gap-2.5 md:grid-cols-2 lg:grid-cols-3">
                    {unifiedSkills.map((skill) => {
                      const copy = skillDecisionCopy(
                        skill.name,
                        skill.description,
                        t,
                      );
                      return (
                        <div
                          key={skill.name}
                          className={`flex flex-col justify-between gap-2.5 rounded-lg border p-3 text-sm transition-colors ${
                            skill.installed
                              ? "border-border bg-card/60"
                              : "border-border/60 bg-card/30"
                          }`}
                        >
                          <div className="space-y-1">
                            <div className="flex items-center justify-between gap-2">
                              <span className="truncate font-medium">
                                {skill.name}
                              </span>
                              <div className="flex shrink-0 items-center gap-1">
                                <Badge
                                  variant="outline"
                                  className="text-[11px]"
                                >
                                  {skill.bundled
                                    ? t("skills.core.tagBundled")
                                    : t("skills.core.tagCustom")}
                                </Badge>
                                <Badge
                                  variant={
                                    skill.installed ? "secondary" : "outline"
                                  }
                                  className="text-[11px]"
                                >
                                  {skill.installed
                                    ? t("skills.core.statusEnabled")
                                    : t("skills.core.statusDisabled")}
                                </Badge>
                              </div>
                            </div>
                            <p className="text-xs text-muted-foreground">
                              {copy.summary}
                            </p>
                          </div>

                          <div className="flex items-center justify-end gap-1.5">
                            {skill.installed ? (
                              <>
                                <Button
                                  size="sm"
                                  variant="outline"
                                  disabled={interactionBlocked}
                                  onClick={() =>
                                    void run(
                                      () => skillsApi.openSkillDir(skill.name),
                                      false,
                                    )
                                  }
                                >
                                  {t("skillsPage.openDir")}
                                </Button>
                                {skill.behindCatalog && (
                                  <Button
                                    size="sm"
                                    variant="outline"
                                    disabled={interactionBlocked}
                                    onClick={() =>
                                      void run(() =>
                                        skillsCoreApi.upgrade(skill.name),
                                      )
                                    }
                                  >
                                    {t("skills.core.upgrade")}
                                  </Button>
                                )}
                                <Button
                                  size="sm"
                                  variant="ghost"
                                  disabled={interactionBlocked}
                                  onClick={() =>
                                    void run(() =>
                                      skillsCoreApi.uninstall([skill.name]),
                                    )
                                  }
                                >
                                  {t("skills.uninstall")}
                                </Button>
                              </>
                            ) : (
                              <Button
                                size="sm"
                                variant="outline"
                                disabled={
                                  interactionBlocked || !hasActiveAgents
                                }
                                onClick={() =>
                                  void run(async () => {
                                    const next =
                                      await platformApi.installBundledSkills([
                                        skill.name,
                                      ]);
                                    toast.success(
                                      t("skills.core.enableToast", {
                                        name: skill.name,
                                      }),
                                    );
                                    return next;
                                  })
                                }
                              >
                                {t("skills.core.enable")}
                              </Button>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </CardContent>
            </Card>
          </>
        )}
      </div>
    );
  },
);

SkillsCorePanel.displayName = "SkillsCorePanel";

export default SkillsCorePanel;
