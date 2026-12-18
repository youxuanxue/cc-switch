import { useCallback, useEffect, useRef, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  FolderOpen,
  Loader2,
  ShieldCheck,
} from "lucide-react";
import { useTranslation } from "react-i18next";

import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Checkbox } from "@/components/ui/checkbox";
import { fieldClass } from "@/components/ui/input";
import { settingsApi } from "@/lib/api";
import {
  platformApi,
  type PlatformDoctor,
  type PlatformGovernanceRef,
  type PlatformGrant,
  type PlatformOperationResult,
  type PlatformPlan,
  type PlatformPlanAction,
  type PlatformProfileRef,
  type PlatformProjectRef,
  type PlatformRecoveryDirection,
  type PlatformReleaseRef,
} from "@/lib/api/platform";
import { SKILLS_CORE_AGENTS, skillsCoreAgentLabel } from "@/lib/api/skillsCore";

export type SkillsInteractionOwner = "legacy" | "platform";

export interface SkillsInteractionLease {
  readonly owner: SkillsInteractionOwner;
  readonly version: number;
}

export interface SkillsInteractionGuard {
  acquire: (owner: SkillsInteractionOwner) => SkillsInteractionLease | null;
  release: (lease: SkillsInteractionLease) => void;
}

export function createSkillsInteractionGuard(
  onOwnerChange: (owner: SkillsInteractionOwner | null) => void,
): SkillsInteractionGuard {
  let current: SkillsInteractionLease | null = null;
  let version = 0;

  return {
    acquire(owner) {
      if (current) return null;
      current = { owner, version: ++version };
      onOwnerChange(owner);
      return current;
    },
    release(lease) {
      if (current?.owner !== lease.owner || current.version !== lease.version) {
        return;
      }
      current = null;
      onOwnerChange(null);
    },
  };
}

export interface PlatformTargetOption {
  id: string;
  label: string;
}

export interface PlatformPanelProps {
  targets?: readonly PlatformTargetOption[];
  interactionGuard?: SkillsInteractionGuard;
  interactionOwner?: SkillsInteractionOwner | null;
  onInteractionBlockedChange?: (blocked: boolean) => void;
  onSettled?: () => void | Promise<void>;
  defaultCollapsed?: boolean;
}

const DEFAULT_TARGETS: readonly PlatformTargetOption[] = SKILLS_CORE_AGENTS.map(
  (id) => ({ id, label: skillsCoreAgentLabel(id) }),
);

const PLATFORM_COPY_KEYS = [
  "title",
  "subtitle",
  "action",
  "profileRestore",
  "projectApply",
  "release",
  "governance",
  "project",
  "profile",
  "browseRelease",
  "browseGovernance",
  "browseProject",
  "browseProfile",
  "noPath",
  "exportTitle",
  "exportHint",
  "frozenCatalogs",
  "addFrozenCatalog",
  "removeFrozenCatalog",
  "noFrozenCatalogs",
  "exportOutput",
  "chooseExportOutput",
  "approveExport",
  "exportNow",
  "exportSuccess",
  "version",
  "digest",
  "governanceVersion",
  "governanceDigest",
  "generatorContract",
  "legacyGitlink",
  "projectId",
  "profileId",
  "profileDigest",
  "identityHint",
  "targets",
  "adapterHint",
  "previewPlan",
  "selectionRequired",
  "planDigest",
  "implementationDigest",
  "prestateDigest",
  "device",
  "risk",
  "exactSteps",
  "resolvedTargets",
  "reversible",
  "irreversible",
  "approveCurrent",
  "grantReady",
  "expiresAt",
  "applyExact",
  "executeRecovery",
  "noImplicitWrite",
  "operationFailed",
  "operationStatus",
  "verification",
  "doctor",
  "refreshDoctor",
  "loadingDoctor",
  "noChecks",
  "pendingOperation",
  "noPendingOperation",
  "recovery",
  "recoveryHint",
  "recoveryDirection",
  "chooseDirection",
  "rollback",
  "rollforward",
  "previewRecovery",
  "noPendingForRecovery",
  "actionCutover",
  "actionRecover",
  "stage",
  "noPlan",
] as const;

type PlatformCopyKey = (typeof PLATFORM_COPY_KEYS)[number];
type PlatformCopy = Record<PlatformCopyKey, string>;

function usePlatformCopy(): PlatformCopy {
  const { t } = useTranslation();
  return Object.fromEntries(
    PLATFORM_COPY_KEYS.map((key) => [key, t(`skills.platform.${key}`)]),
  ) as PlatformCopy;
}

const errorMessage = (error: unknown) =>
  error instanceof Error ? error.message : String(error);

function TextField({
  label,
  value,
  disabled,
  onChange,
}: {
  label: string;
  value: string;
  disabled: boolean;
  onChange: (value: string) => void;
}) {
  return (
    <label className="space-y-1 text-xs font-medium">
      <span>{label}</span>
      <input
        aria-label={label}
        className={`${fieldClass} h-control font-mono text-xs`}
        value={value}
        disabled={disabled}
        onChange={(event) => onChange(event.target.value)}
      />
    </label>
  );
}

function ArtifactEditor<T extends { path: string }>({
  label,
  browseLabel,
  value,
  fields,
  emptyLabel,
  disabled,
  onPick,
  onChange,
}: {
  label: string;
  browseLabel: string;
  value: T;
  fields: readonly (readonly [keyof T, string])[];
  emptyLabel: string;
  disabled: boolean;
  onPick: () => void;
  onChange: (value: T) => void;
}) {
  return (
    <fieldset className="space-y-3 rounded-md border p-3">
      <legend className="px-1 text-sm font-medium">{label}</legend>
      <div className="flex items-center gap-2">
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={disabled}
          onClick={onPick}
        >
          <FolderOpen className="mr-2 h-4 w-4" />
          {browseLabel}
        </Button>
        <code className="min-w-0 flex-1 break-all text-xs text-muted-foreground">
          {value.path || emptyLabel}
        </code>
      </div>
      <div className="grid gap-2 md:grid-cols-2">
        {fields.map(([key, fieldLabel]) => (
          <TextField
            key={String(key)}
            label={fieldLabel}
            value={String(value[key])}
            disabled={disabled}
            onChange={(next) => onChange({ ...value, [key]: next })}
          />
        ))}
      </div>
    </fieldset>
  );
}

export default function PlatformPanel({
  targets = DEFAULT_TARGETS,
  interactionGuard: providedGuard,
  interactionOwner: providedOwner,
  onInteractionBlockedChange,
  onSettled,
  defaultCollapsed = false,
}: PlatformPanelProps) {
  const c = usePlatformCopy();
  const [expanded, setExpanded] = useState(!defaultCollapsed);
  const [localOwner, setLocalOwner] = useState<SkillsInteractionOwner | null>(
    null,
  );
  const localGuardRef = useRef<SkillsInteractionGuard | null>(null);
  if (!localGuardRef.current) {
    localGuardRef.current = createSkillsInteractionGuard(setLocalOwner);
  }
  const interactionGuard = providedGuard ?? localGuardRef.current;
  const interactionOwner =
    providedOwner === undefined ? localOwner : providedOwner;
  const busy = interactionOwner === "platform";
  const interactionBlocked = interactionOwner !== null;
  const [action, setAction] = useState<PlatformPlanAction>("profile_restore");
  const [release, setRelease] = useState<PlatformReleaseRef>({
    version: "",
    digest: "",
    path: "",
  });
  const [governance, setGovernance] = useState<PlatformGovernanceRef>({
    version: "",
    digest: "",
    generator_contract: "",
    legacy_gitlink: "",
    path: "",
  });
  const [project, setProject] = useState<PlatformProjectRef>({
    id: "",
    path: "",
  });
  const [profile, setProfile] = useState<PlatformProfileRef>({
    id: "",
    digest: "",
    path: "",
  });
  const [frozenCatalogs, setFrozenCatalogs] = useState<string[]>([]);
  const [exportOutput, setExportOutput] = useState("");
  const [exportApproved, setExportApproved] = useState(false);
  const [exportedProfile, setExportedProfile] =
    useState<PlatformProfileRef | null>(null);
  const [selectedTargets, setSelectedTargets] = useState<string[]>([]);
  const [direction, setDirection] = useState<PlatformRecoveryDirection | "">(
    "",
  );
  const [plan, setPlan] = useState<PlatformPlan | null>(null);
  const [grant, setGrant] = useState<PlatformGrant | null>(null);
  const [result, setResult] = useState<PlatformOperationResult | null>(null);
  const [doctor, setDoctor] = useState<PlatformDoctor | null>(null);
  const [doctorLoading, setDoctorLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const run = useCallback(
    async (action: () => Promise<void>) => {
      const lease = interactionGuard.acquire("platform");
      if (!lease) return;
      try {
        await action();
      } finally {
        interactionGuard.release(lease);
      }
    },
    [interactionGuard],
  );

  const loadDoctor = useCallback(async () => {
    setDoctorLoading(true);
    try {
      setDoctor(await platformApi.doctor());
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setDoctorLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadDoctor();
  }, [loadDoctor]);

  useEffect(() => {
    onInteractionBlockedChange?.(busy);
  }, [busy, onInteractionBlockedChange]);

  const invalidatePlan = useCallback(() => {
    setPlan(null);
    setGrant(null);
    setResult(null);
    setError(null);
  }, []);

  const pickPath = (
    dialog: () => Promise<string | null>,
    update: (path: string) => void,
  ) =>
    run(async () => {
      setError(null);
      try {
        const path = await dialog();
        if (path) {
          invalidatePlan();
          update(path);
        }
      } catch (cause) {
        setError(errorMessage(cause));
      }
    });

  const invalidateExport = useCallback(() => {
    setExportApproved(false);
    setExportedProfile(null);
    setError(null);
  }, []);

  const pickExportPath = (
    dialog: () => Promise<string | null>,
    update: (path: string) => void,
  ) =>
    run(async () => {
      setError(null);
      try {
        const path = await dialog();
        if (path) {
          invalidateExport();
          update(path);
        }
      } catch (cause) {
        setError(errorMessage(cause));
      }
    });

  const handleExport = () => {
    if (!exportOutput || !exportApproved) return;
    void run(async () => {
      setError(null);
      setExportedProfile(null);
      try {
        const exported = await platformApi.exportProfile({
          output: exportOutput,
          frozen_catalogs: frozenCatalogs,
          approved: true,
        });
        setExportedProfile(exported.profile);
      } catch (cause) {
        setError(errorMessage(cause));
      } finally {
        // Every export attempt requires its own explicit confirmation.
        setExportApproved(false);
      }
    });
  };

  const completeReleaseRef = Boolean(
    release.path && release.version.trim() && release.digest.trim(),
  );
  const completeProjectRefs = Boolean(
    governance.path &&
      governance.version.trim() &&
      governance.digest.trim() &&
      governance.generator_contract.trim() &&
      project.path &&
      project.id.trim(),
  );
  const completeProfileRef = Boolean(
    profile.path && profile.id.trim() && profile.digest.trim(),
  );
  const canPlan =
    completeReleaseRef &&
    (action === "project_apply"
      ? completeProjectRefs
      : completeProfileRef && selectedTargets.length > 0);

  const handlePlan = () => {
    if (!canPlan) return;
    void run(async () => {
      setError(null);
      setResult(null);
      setGrant(null);
      try {
        const normalizedGovernance: PlatformGovernanceRef = {
          ...governance,
          legacy_gitlink: governance.legacy_gitlink?.trim() || undefined,
        };
        const next = await platformApi.plan({
          release,
          governance: action === "project_apply" ? normalizedGovernance : null,
          project: action === "project_apply" ? project : null,
          profile: action === "profile_restore" ? profile : null,
          targets: action === "profile_restore" ? selectedTargets : [],
          action,
        });
        setPlan(next);
      } catch (cause) {
        setPlan(null);
        setError(errorMessage(cause));
      }
    });
  };

  const handleRecoveryPreview = () => {
    const pending = doctor?.pending_operation;
    if (!pending || !direction) return;
    void run(async () => {
      setError(null);
      setResult(null);
      setGrant(null);
      try {
        const next = await platformApi.recover({
          operation_id: pending.operation_id,
          direction,
        });
        if ("verification" in next) {
          throw new Error("Recovery preview returned an execution result");
        }
        setPlan(next);
      } catch (cause) {
        setPlan(null);
        setError(errorMessage(cause));
      }
    });
  };

  const handleApprove = () => {
    if (!plan) return;
    void run(async () => {
      setError(null);
      setGrant(null);
      try {
        const approval = await platformApi.approve({
          plan_digest: plan.plan_digest,
        });
        setGrant(approval.grant);
      } catch (cause) {
        setError(errorMessage(cause));
      }
    });
  };

  const handleExecute = () => {
    if (!plan || !grant || grant.plan_digest !== plan.plan_digest) {
      return;
    }
    void run(async () => {
      setError(null);
      setResult(null);
      try {
        let next: PlatformOperationResult;
        if (plan.action === "recover") {
          if (!plan.recovery) {
            throw new Error("Recovery plan is missing its operation binding");
          }
          const recovered = await platformApi.recover({
            operation_id: plan.recovery.operation_id,
            direction: plan.recovery.direction,
            plan_digest: plan.plan_digest,
            grant,
          });
          if (!("verification" in recovered)) {
            throw new Error(
              "Recovery execution returned a plan instead of a result",
            );
          }
          next = recovered;
        } else {
          next = await platformApi.apply({
            plan_digest: plan.plan_digest,
            grant,
          });
        }
        setResult(next);
        setGrant(null);
      } catch (cause) {
        // Expired, consumed and replayed grants always require a fresh approval.
        setGrant(null);
        setError(errorMessage(cause));
      } finally {
        await loadDoctor();
        await onSettled?.();
      }
    });
  };

  const toggleTarget = (id: string, checked: boolean) => {
    invalidatePlan();
    setSelectedTargets((current) =>
      checked ? [...current, id] : current.filter((item) => item !== id),
    );
  };

  useEffect(() => {
    if (doctor?.pending_operation) {
      setExpanded(true);
    }
  }, [doctor?.pending_operation]);

  return (
    <section aria-label={c.title} className="flex flex-col gap-4 border-t pt-4">
      <button
        type="button"
        aria-expanded={expanded}
        onClick={() => setExpanded((prev) => !prev)}
        className="flex w-full items-center justify-between gap-3 rounded-lg border bg-card/50 px-4 py-3 text-left transition-colors hover:bg-accent/40"
      >
        <div className="space-y-0.5">
          <h2 className="text-sm font-semibold">{c.title}</h2>
          <p className="text-xs text-muted-foreground">{c.subtitle}</p>
        </div>
        {expanded ? (
          <ChevronDown className="h-4 w-4 shrink-0 text-muted-foreground" />
        ) : (
          <ChevronRight className="h-4 w-4 shrink-0 text-muted-foreground" />
        )}
      </button>

      {expanded && (
        <>
          {error && (
            <Alert variant="destructive" role="alert">
              <AlertTitle>{c.operationFailed}</AlertTitle>
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          )}

          <Card>
            <CardHeader>
              <CardTitle>{c.exportTitle}</CardTitle>
              <p className="text-sm text-muted-foreground">{c.exportHint}</p>
            </CardHeader>
            <CardContent className="space-y-4">
              <fieldset className="space-y-2" disabled={interactionBlocked}>
                <legend className="text-sm font-medium">
                  {c.frozenCatalogs}
                </legend>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  onClick={() =>
                    void pickExportPath(
                      () =>
                        platformApi.openProfileDialog("Frozen Catalog (JSON)"),
                      (path) =>
                        setFrozenCatalogs((current) =>
                          current.includes(path) ? current : [...current, path],
                        ),
                    )
                  }
                >
                  <FolderOpen className="mr-2 h-4 w-4" />
                  {c.addFrozenCatalog}
                </Button>
                {frozenCatalogs.length === 0 ? (
                  <p className="text-sm text-muted-foreground">
                    {c.noFrozenCatalogs}
                  </p>
                ) : (
                  <ul className="space-y-2">
                    {frozenCatalogs.map((path) => (
                      <li key={path} className="flex items-center gap-2">
                        <code className="min-w-0 flex-1 break-all text-xs">
                          {path}
                        </code>
                        <Button
                          type="button"
                          size="sm"
                          variant="ghost"
                          aria-label={`${c.removeFrozenCatalog}: ${path}`}
                          onClick={() => {
                            invalidateExport();
                            setFrozenCatalogs((current) =>
                              current.filter((item) => item !== path),
                            );
                          }}
                        >
                          {c.removeFrozenCatalog}
                        </Button>
                      </li>
                    ))}
                  </ul>
                )}
              </fieldset>

              <div className="space-y-2">
                <div className="text-sm font-medium">{c.exportOutput}</div>
                <div className="flex items-center gap-2">
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={interactionBlocked}
                    onClick={() =>
                      void pickExportPath(
                        () => platformApi.saveProfileDialog(),
                        setExportOutput,
                      )
                    }
                  >
                    <FolderOpen className="mr-2 h-4 w-4" />
                    {c.chooseExportOutput}
                  </Button>
                  <code className="min-w-0 flex-1 break-all text-xs text-muted-foreground">
                    {exportOutput || c.noPath}
                  </code>
                </div>
              </div>

              <label className="flex items-start gap-2 text-sm">
                <Checkbox
                  checked={exportApproved}
                  disabled={interactionBlocked || !exportOutput}
                  onCheckedChange={(checked) => {
                    setExportApproved(checked);
                    setExportedProfile(null);
                  }}
                />
                <span>{c.approveExport}</span>
              </label>
              <Button
                disabled={
                  interactionBlocked || !exportOutput || !exportApproved
                }
                onClick={() => void handleExport()}
              >
                {busy && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
                {c.exportNow}
              </Button>
              {exportedProfile && (
                <div role="status" className="rounded-md bg-muted p-3 text-sm">
                  <div>{c.exportSuccess}</div>
                  <code className="mt-1 block break-all text-xs">
                    {exportedProfile.path}
                  </code>
                  <code className="mt-1 block break-all text-xs">
                    {exportedProfile.digest}
                  </code>
                </div>
              )}
            </CardContent>
          </Card>

          <Card>
            <CardHeader>
              <CardTitle>{c.previewPlan}</CardTitle>
            </CardHeader>
            <CardContent className="space-y-4">
              <label className="block max-w-md space-y-1.5 text-sm font-medium">
                <span>{c.action}</span>
                <select
                  aria-label={c.action}
                  className={`${fieldClass} h-control`}
                  value={action}
                  disabled={interactionBlocked}
                  onChange={(event) => {
                    invalidatePlan();
                    setAction(event.target.value as PlatformPlanAction);
                  }}
                >
                  <option value="profile_restore">{c.profileRestore}</option>
                  <option value="project_apply">{c.projectApply}</option>
                </select>
              </label>
              <p className="text-sm text-muted-foreground">{c.identityHint}</p>

              <ArtifactEditor
                label={c.release}
                browseLabel={c.browseRelease}
                value={release}
                fields={[
                  ["version", c.version],
                  ["digest", c.digest],
                ]}
                emptyLabel={c.noPath}
                disabled={interactionBlocked}
                onPick={() =>
                  void pickPath(
                    () => settingsApi.selectConfigDirectory(),
                    (path) => setRelease((current) => ({ ...current, path })),
                  )
                }
                onChange={(next) => {
                  invalidatePlan();
                  setRelease(next);
                }}
              />
              {action === "project_apply" && (
                <>
                  <ArtifactEditor
                    label={c.governance}
                    browseLabel={c.browseGovernance}
                    value={governance}
                    fields={[
                      ["version", c.governanceVersion],
                      ["digest", c.governanceDigest],
                      ["generator_contract", c.generatorContract],
                      ["legacy_gitlink", c.legacyGitlink],
                    ]}
                    emptyLabel={c.noPath}
                    disabled={interactionBlocked}
                    onPick={() =>
                      void pickPath(
                        () => settingsApi.selectConfigDirectory(),
                        (path) =>
                          setGovernance((current) => ({ ...current, path })),
                      )
                    }
                    onChange={(next) => {
                      invalidatePlan();
                      setGovernance(next);
                    }}
                  />
                  <ArtifactEditor
                    label={c.project}
                    browseLabel={c.browseProject}
                    value={project}
                    fields={[["id", c.projectId]]}
                    emptyLabel={c.noPath}
                    disabled={interactionBlocked}
                    onPick={() =>
                      void pickPath(
                        () => settingsApi.selectConfigDirectory(),
                        (path) =>
                          setProject((current) => ({ ...current, path })),
                      )
                    }
                    onChange={(next) => {
                      invalidatePlan();
                      setProject(next);
                    }}
                  />
                </>
              )}
              {action === "profile_restore" && (
                <ArtifactEditor
                  label={c.profile}
                  browseLabel={c.browseProfile}
                  value={profile}
                  fields={[
                    ["id", c.profileId],
                    ["digest", c.profileDigest],
                  ]}
                  emptyLabel={c.noPath}
                  disabled={interactionBlocked}
                  onPick={() =>
                    void pickPath(
                      () => platformApi.openProfileDialog(),
                      (path) => setProfile((current) => ({ ...current, path })),
                    )
                  }
                  onChange={(next) => {
                    invalidatePlan();
                    setProfile(next);
                  }}
                />
              )}

              <fieldset
                className="space-y-2"
                disabled={interactionBlocked || action === "project_apply"}
              >
                <legend className="text-sm font-medium">{c.targets}</legend>
                <div className="grid grid-cols-2 gap-2 md:grid-cols-4">
                  {targets.map((target) => (
                    <label
                      key={target.id}
                      className="flex items-center gap-2 text-sm"
                    >
                      <Checkbox
                        checked={selectedTargets.includes(target.id)}
                        disabled={
                          interactionBlocked || action === "project_apply"
                        }
                        onCheckedChange={(checked) =>
                          toggleTarget(target.id, checked)
                        }
                      />
                      <span>{target.label}</span>
                    </label>
                  ))}
                </div>
              </fieldset>
              <p className="text-sm text-muted-foreground">{c.adapterHint}</p>
              {!canPlan && (
                <p className="text-sm text-muted-foreground">
                  {c.selectionRequired}
                </p>
              )}
              <Button
                disabled={interactionBlocked || !canPlan}
                onClick={() => void handlePlan()}
              >
                {busy && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
                {c.previewPlan}
              </Button>
            </CardContent>
          </Card>

          <Card>
            <CardHeader>
              <div className="flex items-center justify-between gap-2">
                <CardTitle>{c.doctor}</CardTitle>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={doctorLoading || interactionBlocked}
                  onClick={() => void run(loadDoctor)}
                >
                  {c.refreshDoctor}
                </Button>
              </div>
            </CardHeader>
            <CardContent className="space-y-3 text-sm">
              {doctorLoading && (
                <p role="status" className="text-muted-foreground">
                  <Loader2 className="mr-2 inline h-4 w-4 animate-spin" />
                  {c.loadingDoctor}
                </p>
              )}
              {doctor?.pending_operation ? (
                <div className="rounded-md border border-warning p-3">
                  <div className="font-medium">{c.pendingOperation}</div>
                  <code className="break-all text-xs">
                    {doctor.pending_operation.operation_id}
                  </code>
                  <div>
                    {doctor.pending_operation.action} · {c.stage}:{" "}
                    {doctor.pending_operation.stage}
                  </div>
                </div>
              ) : (
                <p className="text-muted-foreground">{c.noPendingOperation}</p>
              )}
              {doctor?.checks.length ? (
                <ul className="space-y-2" aria-label={c.verification}>
                  {doctor.checks.map((check) => (
                    <li key={check.id}>
                      <Badge
                        variant={
                          check.status === "failed" ? "destructive" : "outline"
                        }
                      >
                        {check.status}
                      </Badge>{" "}
                      {check.summary}
                      {check.evidence && (
                        <p className="mt-1 text-muted-foreground">
                          {check.evidence}
                        </p>
                      )}
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-muted-foreground">{c.noChecks}</p>
              )}
            </CardContent>
          </Card>

          <Card>
            <CardHeader>
              <CardTitle>{c.recovery}</CardTitle>
              <p className="text-sm text-muted-foreground">{c.recoveryHint}</p>
            </CardHeader>
            <CardContent className="space-y-3">
              <label className="block max-w-md space-y-1.5 text-sm font-medium">
                <span>{c.recoveryDirection}</span>
                <select
                  aria-label={c.recoveryDirection}
                  className={`${fieldClass} h-control`}
                  value={direction}
                  disabled={interactionBlocked || !doctor?.pending_operation}
                  onChange={(event) => {
                    invalidatePlan();
                    setDirection(
                      event.target.value as PlatformRecoveryDirection | "",
                    );
                  }}
                >
                  <option value="">{c.chooseDirection}</option>
                  <option value="rollback">{c.rollback}</option>
                  <option value="rollforward">{c.rollforward}</option>
                </select>
              </label>
              {!doctor?.pending_operation && (
                <p className="text-sm text-muted-foreground">
                  {c.noPendingForRecovery}
                </p>
              )}
              <Button
                variant="outline"
                disabled={
                  interactionBlocked || !doctor?.pending_operation || !direction
                }
                onClick={() => void handleRecoveryPreview()}
              >
                {c.previewRecovery}
              </Button>
            </CardContent>
          </Card>

          {plan ? (
            <Card aria-label={`${c.planDigest}: ${plan.plan_digest}`}>
              <CardHeader>
                <div className="flex flex-wrap items-center gap-2">
                  <CardTitle>{c.exactSteps}</CardTitle>
                  <Badge variant="secondary">
                    {plan.action === "recover"
                      ? c.actionRecover
                      : c.actionCutover}
                  </Badge>
                  <Badge variant="outline">
                    {c.risk}: {plan.risk_level}
                  </Badge>
                </div>
                <p className="text-sm text-muted-foreground">
                  {plan.risk_summary}
                </p>
              </CardHeader>
              <CardContent className="space-y-5">
                <dl className="grid gap-3 text-sm md:grid-cols-2">
                  <div className="md:col-span-2">
                    <dt className="font-medium">{c.planDigest}</dt>
                    <dd>
                      <code className="break-all text-xs">
                        {plan.plan_digest}
                      </code>
                    </dd>
                  </div>
                  <div>
                    <dt className="font-medium">{c.device}</dt>
                    <dd>{plan.device}</dd>
                  </div>
                  <div className="md:col-span-2">
                    <dt className="font-medium">{c.prestateDigest}</dt>
                    <dd className="break-all font-mono text-xs">
                      {plan.prestate_digest}
                    </dd>
                  </div>
                  <div className="md:col-span-2">
                    <dt className="font-medium">{c.implementationDigest}</dt>
                    <dd className="break-all font-mono text-xs">
                      {plan.implementation_digest}
                    </dd>
                  </div>
                </dl>

                {plan.target_refs.length > 0 && (
                  <div>
                    <h3 className="mb-2 text-sm font-medium">
                      {c.resolvedTargets}
                    </h3>
                    <ul className="space-y-1 text-sm">
                      {plan.target_refs.map((target) => (
                        <li key={target.agent}>
                          <span className="font-medium">{target.agent}</span>{" "}
                          <code className="break-all text-xs">
                            {target.path}
                          </code>
                        </li>
                      ))}
                    </ul>
                  </div>
                )}

                <ol className="space-y-2" aria-label={c.exactSteps}>
                  {plan.steps.map((step, index) => (
                    <li key={step.id} className="rounded-md border p-3 text-sm">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-medium">
                          {index + 1}. {step.operation}
                        </span>
                        <Badge variant="outline">{step.target}</Badge>
                      </div>
                      <p className="mt-1 text-muted-foreground">
                        {step.description}
                      </p>
                    </li>
                  ))}
                </ol>

                <p className="text-sm text-muted-foreground">
                  {c.noImplicitWrite}
                </p>
                <div className="flex flex-wrap gap-2">
                  <Button
                    variant="outline"
                    disabled={interactionBlocked || Boolean(grant)}
                    onClick={() => void handleApprove()}
                  >
                    <ShieldCheck className="mr-2 h-4 w-4" />
                    {c.approveCurrent}
                  </Button>
                  <Button
                    disabled={
                      interactionBlocked ||
                      !grant ||
                      grant.plan_digest !== plan.plan_digest
                    }
                    onClick={() => void handleExecute()}
                  >
                    {plan.action === "recover"
                      ? c.executeRecovery
                      : c.applyExact}
                  </Button>
                </div>
                {grant && (
                  <div
                    role="status"
                    className="rounded-md bg-muted p-3 text-sm"
                  >
                    <div>{c.grantReady}</div>
                    <div className="mt-1 text-xs text-muted-foreground">
                      {c.expiresAt}: {grant.expires_at}
                    </div>
                  </div>
                )}
              </CardContent>
            </Card>
          ) : (
            <p className="text-sm text-muted-foreground">{c.noPlan}</p>
          )}

          {result && (
            <Card>
              <CardHeader>
                <CardTitle>{c.operationStatus}</CardTitle>
              </CardHeader>
              <CardContent className="space-y-3 text-sm">
                <div className="flex items-center gap-2">
                  <Badge variant="secondary">{result.status}</Badge>
                  <code className="break-all text-xs">
                    {result.plan_digest}
                  </code>
                </div>
                {result.operation_id && <div>{result.operation_id}</div>}
                <ul aria-label={c.verification}>
                  {result.verification.map((check) => (
                    <li key={check.id}>
                      {check.status}: {check.summary}
                    </li>
                  ))}
                </ul>
              </CardContent>
            </Card>
          )}
        </>
      )}
    </section>
  );
}
