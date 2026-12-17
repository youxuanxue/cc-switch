import React, {
  useCallback,
  useEffect,
  useImperativeHandle,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { toast } from "@/lib/toast";
import { useSkillsResync } from "./useSkillsResync";
import { Loader2 } from "lucide-react";
import PlatformPanel, {
  createSkillsInteractionGuard,
  type SkillsInteractionGuard,
  type SkillsInteractionOwner,
} from "./PlatformPanel";

import { Badge } from "@/components/ui/badge";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Checkbox } from "@/components/ui/checkbox";
import { Switch } from "@/components/ui/switch";
import { settingsApi, skillsApi } from "@/lib/api";
import {
  SKILLS_CORE_AGENTS,
  skillsCoreAgentLabel,
  skillsCoreApi,
  type SkillsCoreDoctor,
  type SkillsCorePreview,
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
}

const SkillsCorePanel = React.forwardRef<
  SkillsCorePanelHandle,
  SkillsCorePanelProps
>(({ onOpenDiscovery, onInteractionBlockedChange }, ref) => {
  const { t } = useTranslation();
  const [doctor, setDoctor] = useState<SkillsCoreDoctor | null>(null);
  const [preview, setPreview] = useState<SkillsCorePreview | null>(null);
  const [selectedAgents, setSelectedAgents] = useState<string[]>([]);
  const [selectedSkills, setSelectedSkills] = useState<string[]>([]);
  const [installName, setInstallName] = useState("");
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

  const loadDoctor = useCallback(async () => {
    setDoctorLoading(true);
    setDoctorError(null);
    try {
      const report = await skillsCoreApi.doctor();
      setDoctor(report);
      setDoctorError(null);
      return report;
    } catch (error) {
      setDoctorError(String(error));
      throw error;
    } finally {
      setDoctorLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadDoctor().catch(() => undefined);
  }, [loadDoctor]);

  useEffect(() => {
    onInteractionBlockedChange?.(interactionBlocked);
  }, [interactionBlocked, onInteractionBlockedChange]);

  const refreshPreview = useCallback(
    async (agents: string[]) => {
      const lease = interactionGuard.acquire("legacy");
      if (!lease) return;
      try {
        setSelectedAgents(agents);
        if (agents.length === 0) {
          setPreview(null);
          setSelectedSkills([]);
          return;
        }
        const next = await skillsCoreApi.previewOpen(agents);
        setPreview(next);
        setSelectedSkills([]);
      } catch (err) {
        toast.error(String(err));
      } finally {
        interactionGuard.release(lease);
      }
    },
    [interactionGuard],
  );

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
    [interactionGuard, loadDoctor],
  );

  const handleOpen = useCallback(() => {
    void run(() => skillsCoreApi.open(selectedAgents, selectedSkills));
  }, [run, selectedAgents, selectedSkills]);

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

  const toggleAgent = (token: string, checked: boolean) => {
    if (interactionBlocked) return;
    const next = checked
      ? [...selectedAgents, token]
      : selectedAgents.filter((a) => a !== token);
    void refreshPreview(next);
  };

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
      ) : !doctor.open ? (
        <Card>
          <CardHeader>
            <CardTitle>{t("skills.core.firstOpenTitle")}</CardTitle>
          </CardHeader>
          <CardContent className="space-y-4">
            <p className="text-sm text-muted-foreground">
              {t("skills.core.firstOpenHint")}
            </p>
            <p className="text-sm text-muted-foreground">
              {t("skills.core.candidatesHint")}
            </p>
            <div
              role="group"
              aria-label={t("skills.core.firstOpenTitle")}
              className="grid grid-cols-2 gap-2 md:grid-cols-4"
            >
              {SKILLS_CORE_AGENTS.map((token) => (
                <label key={token} className="flex items-start gap-2 text-sm">
                  <Checkbox
                    className="mt-0.5"
                    checked={selectedAgents.includes(token)}
                    onCheckedChange={(checked) => toggleAgent(token, checked)}
                    disabled={interactionBlocked}
                  />
                  <span>
                    {t(`skills.core.agents.${token}`, {
                      defaultValue: skillsCoreAgentLabel(token),
                    })}
                  </span>
                </label>
              ))}
            </div>
            {preview && preview.conflicts.length > 0 && (
              <p className="text-sm text-destructive">
                {t("skills.core.conflict", {
                  names: preview.conflicts.map((c) => c.name).join(", "),
                })}
              </p>
            )}
            {preview && preview.candidates.length > 0 && (
              <div className="space-y-2">
                <p className="text-sm font-medium">
                  {t("skills.core.candidates")}
                </p>
                {preview.candidates.map((cand) => {
                  const decision = skillDecisionCopy(
                    cand.name,
                    cand.description,
                    t,
                  );
                  return (
                    <label
                      key={cand.name}
                      className="flex items-start gap-2 rounded-md border p-3 text-sm"
                    >
                      <Checkbox
                        className="mt-0.5"
                        checked={selectedSkills.includes(cand.name)}
                        onCheckedChange={(checked) =>
                          setSelectedSkills((cur) =>
                            checked
                              ? [...cur, cand.name]
                              : cur.filter((n) => n !== cand.name),
                          )
                        }
                        disabled={
                          interactionBlocked || preview.conflicts.length > 0
                        }
                      />
                      <div className="min-w-0 space-y-1">
                        <span className="font-medium">{cand.name}</span>
                        <p className="text-muted-foreground">
                          {decision.summary}
                        </p>
                      </div>
                    </label>
                  );
                })}
              </div>
            )}
            <Button
              onClick={handleOpen}
              disabled={interactionBlocked || selectedAgents.length === 0}
            >
              {t("skills.core.open")}
            </Button>
          </CardContent>
        </Card>
      ) : (
        <>
          <Card>
            <CardHeader className="flex flex-row items-center justify-between">
              <CardTitle>{t("skills.core.inUse")}</CardTitle>
              <label className="flex items-center gap-2 text-sm">
                <span>{t("skills.core.followCatalog")}</span>
                <Switch
                  checked={doctor.follow_catalog}
                  disabled={interactionBlocked}
                  onCheckedChange={(on) =>
                    void run(() => skillsCoreApi.followCatalog(on))
                  }
                />
              </label>
            </CardHeader>
            <CardContent className="space-y-3">
              <div className="flex flex-wrap gap-2">
                {doctor.in_use_agents.map((token) => (
                  <Badge key={token} variant="secondary" className="gap-2">
                    {t(`skills.core.agents.${token}`, {
                      defaultValue: skillsCoreAgentLabel(token),
                    })}
                    <button
                      type="button"
                      className="text-xs underline"
                      disabled={interactionBlocked}
                      onClick={() =>
                        void run(() => skillsCoreApi.agentsRemove(token))
                      }
                    >
                      {t("skills.core.remove")}
                    </button>
                  </Badge>
                ))}
              </div>
              <div className="flex flex-wrap gap-2">
                {SKILLS_CORE_AGENTS.filter(
                  (token) => !doctor.in_use_agents.includes(token),
                ).map((token) => (
                  <Button
                    key={token}
                    size="sm"
                    variant="outline"
                    disabled={interactionBlocked}
                    onClick={() =>
                      void run(() => skillsCoreApi.agentsAdd(token))
                    }
                  >
                    {t("skills.core.addAgent", {
                      name: t(`skills.core.agents.${token}`, {
                        defaultValue: skillsCoreAgentLabel(token),
                      }),
                    })}
                  </Button>
                ))}
              </div>
            </CardContent>
          </Card>

          <Card>
            <CardHeader>
              <div className="flex items-center justify-between gap-2">
                <CardTitle>{t("skills.core.library")}</CardTitle>
                <Button
                  variant="outline"
                  size="sm"
                  disabled={interactionBlocked}
                  onClick={() => handleImport(true)}
                >
                  {t("skills.installFromZip.button")}
                </Button>
              </div>
            </CardHeader>
            <CardContent className="space-y-3">
              {doctor.library.length === 0 ? (
                <p className="text-sm text-muted-foreground">
                  {t("skills.core.libraryEmpty")}
                </p>
              ) : (
                doctor.library.map((skill) => (
                  <div
                    key={skill.name}
                    className="flex items-center justify-between gap-2 border-b py-2 last:border-0"
                  >
                    <div>
                      <div className="font-medium">{skill.name}</div>
                      <div className="text-xs text-muted-foreground">
                        {skill.provenance}
                        {skill.behind_catalog
                          ? ` · ${t("skills.core.behind")}`
                          : ""}
                      </div>
                    </div>
                    <div className="flex shrink-0 gap-1">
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
                      {skill.behind_catalog ? (
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={interactionBlocked}
                          onClick={() =>
                            void run(() => skillsCoreApi.upgrade(skill.name))
                          }
                        >
                          {t("skills.core.upgrade")}
                        </Button>
                      ) : null}
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={interactionBlocked}
                        onClick={() =>
                          void run(() => skillsCoreApi.uninstall([skill.name]))
                        }
                      >
                        {t("skills.uninstall")}
                      </Button>
                    </div>
                  </div>
                ))
              )}
              {doctor.library.some((skill) => skill.behind_catalog) ? (
                <Button
                  size="sm"
                  variant="outline"
                  disabled={interactionBlocked}
                  onClick={() => void run(() => skillsCoreApi.upgrade())}
                >
                  {t("skills.core.upgradeAll")}
                </Button>
              ) : null}
              <div className="flex gap-2">
                <input
                  className="h-9 flex-1 rounded-md border bg-background px-3 text-sm"
                  placeholder={t("skills.core.installPlaceholder")}
                  value={installName}
                  disabled={interactionBlocked}
                  onChange={(e) => setInstallName(e.target.value)}
                />
                <Button
                  disabled={interactionBlocked || !installName.trim()}
                  onClick={() =>
                    void run(() =>
                      skillsCoreApi.install(
                        installName
                          .split(/[,\s]+/)
                          .map((s) => s.trim())
                          .filter(Boolean),
                      ),
                    )
                  }
                >
                  {t("skills.install")}
                </Button>
              </div>
            </CardContent>
          </Card>

          <Card>
            <CardHeader>
              <CardTitle>{t("skills.core.doctor")}</CardTitle>
            </CardHeader>
            <CardContent className="space-y-2 text-sm">
              <div>
                {t("skills.core.aligned")}:{" "}
                {doctor.projections.filter((p) => p.aligned).length}/
                {doctor.projections.length}
              </div>
              {doctor.foreign.length > 0 && (
                <div>
                  {t("skills.core.foreign")}: {doctor.foreign.join(", ")}
                </div>
              )}
              {doctor.broken.length > 0 && (
                <div className="text-destructive">
                  {t("skills.core.broken")}: {doctor.broken.join(", ")}
                </div>
              )}
              <pre className="max-h-48 overflow-auto rounded bg-muted p-2 text-xs">
                {JSON.stringify(doctor, null, 2)}
              </pre>
            </CardContent>
          </Card>
        </>
      )}

      <PlatformPanel
        interactionGuard={interactionGuard}
        interactionOwner={interactionOwner}
        onSettled={async () => {
          await loadDoctor().catch(() => undefined);
        }}
      />
    </div>
  );
});

SkillsCorePanel.displayName = "SkillsCorePanel";

export default SkillsCorePanel;
