import { useCallback, useEffect, useRef, useState } from "react";
import { FolderOpen, Loader2, ShieldCheck } from "lucide-react";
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
}

const DEFAULT_TARGETS: readonly PlatformTargetOption[] = SKILLS_CORE_AGENTS.map(
  (id) => ({ id, label: skillsCoreAgentLabel(id) }),
);

const EN = {
  title: "Production cutover",
  subtitle:
    "Select reviewed local artifacts. Core verifies every reference and owns every write.",
  action: "Operation",
  profileRestore: "Restore portable profile",
  projectApply: "Apply project governance",
  release: "Release directory",
  governance: "Governance directory",
  project: "Project directory",
  profile: "Portable profile file",
  browseRelease: "Choose release directory",
  browseGovernance: "Choose governance directory",
  browseProject: "Choose project directory",
  browseProfile: "Choose profile file",
  noPath: "No local path selected",
  exportTitle: "Export portable profile",
  exportHint:
    "Core exports the existing Skills ledger as JSON. Add each exact frozen catalog needed to reconstruct missing member sources; no latest catalog is inferred.",
  frozenCatalogs: "Frozen catalog JSON inputs",
  addFrozenCatalog: "Add frozen catalog JSON",
  removeFrozenCatalog: "Remove",
  noFrozenCatalogs:
    "No frozen catalogs selected. Core will use only sources already recorded in the ledger.",
  exportOutput: "Profile output JSON",
  chooseExportOutput: "Choose profile output",
  approveExport: "I approve writing this profile to the selected output.",
  exportNow: "Export profile",
  exportSuccess: "Portable profile exported",
  version: "Release version",
  digest: "Release digest",
  governanceVersion: "Governance version",
  governanceDigest: "Governance digest",
  generatorContract: "Generator contract",
  legacyGitlink: "Legacy gitlink",
  projectId: "Project ID",
  projectDigest: "Project lock digest",
  profileId: "Profile ID",
  profileDigest: "Profile digest",
  identityHint:
    "Copy identities from the reviewed artifact or lock. Core rejects any mismatch with the selected path.",
  targets: "Target agents",
  adapterHint:
    "Agent selection is explicit. Core adapters resolve destination paths; the UI sends no target override.",
  previewPlan: "Create read-only plan",
  selectionRequired:
    "Select release, governance and project artifacts with their identities. Profile restore also requires a portable profile and at least one target.",
  planDigest: "Plan digest",
  implementationDigest: "Implementation digest",
  prestateDigest: "Prestate digest",
  device: "Device",
  risk: "Risk",
  conflicts: "Conflicts",
  noConflicts: "No conflicts reported by Core.",
  exactSteps: "Exact plan",
  resolvedTargets: "Core-resolved targets",
  reversible: "Recoverable",
  irreversible: "Not automatically reversible",
  approveCurrent: "Approve current digest",
  grantReady: "A one-time grant for this exact plan is ready.",
  expiresAt: "Expires at",
  applyExact: "Apply exact plan",
  executeRecovery: "Execute recovery",
  noImplicitWrite:
    "Planning is read-only; approval writes only a device-local one-time grant.",
  operationFailed: "Platform operation failed",
  operationStatus: "Operation status",
  verification: "Verification",
  doctor: "Doctor",
  refreshDoctor: "Refresh doctor",
  loadingDoctor: "Running read-only checks…",
  noChecks: "No checks reported.",
  pendingOperation: "Pending operation",
  noPendingOperation: "No pending operation.",
  recovery: "Recovery",
  recoveryHint:
    "Choose a direction, preview a new plan and approve the digest bound to the operation, journal and direction before execution.",
  recoveryDirection: "Recovery direction",
  chooseDirection: "Choose a direction",
  rollback: "Roll back to original state",
  rollforward: "Roll forward to target state",
  previewRecovery: "Preview recovery (read-only)",
  noPendingForRecovery: "A pending operation is required for recovery.",
  actionCutover: "Cutover",
  actionRecover: "Recovery",
  stage: "Stage",
  noPlan:
    "No active plan. Any input change discards the current plan and grant.",
};

type PlatformCopy = Record<keyof typeof EN, string>;

const ZH: PlatformCopy = {
  title: "生产接管",
  subtitle: "选择已审查的本地产物。Core 校验所有引用，并独占所有写入。",
  action: "操作",
  profileRestore: "恢复 portable profile",
  projectApply: "应用项目治理",
  release: "Release 目录",
  governance: "Governance 目录",
  project: "Project 目录",
  profile: "Portable profile 文件",
  browseRelease: "选择 Release 目录",
  browseGovernance: "选择 Governance 目录",
  browseProject: "选择 Project 目录",
  browseProfile: "选择 profile 文件",
  noPath: "尚未选择本地路径",
  exportTitle: "导出 portable profile",
  exportHint:
    "Core 将现有 Skills 账本导出为 JSON。若成员缺少来源记录，请添加对应的精确 frozen catalog；不会猜测使用最新 catalog。",
  frozenCatalogs: "Frozen catalog JSON 输入",
  addFrozenCatalog: "添加 frozen catalog JSON",
  removeFrozenCatalog: "移除",
  noFrozenCatalogs:
    "未选择 frozen catalog；Core 只使用账本中已记录的成员来源。",
  exportOutput: "Profile 输出 JSON",
  chooseExportOutput: "选择 profile 输出路径",
  approveExport: "我批准将此 profile 写入所选输出路径。",
  exportNow: "导出 profile",
  exportSuccess: "Portable profile 已导出",
  version: "Release 版本",
  digest: "Release digest",
  governanceVersion: "Governance 版本",
  governanceDigest: "Governance digest",
  generatorContract: "生成器契约",
  legacyGitlink: "旧 gitlink",
  projectId: "Project ID",
  projectDigest: "项目锁 digest",
  profileId: "Profile ID",
  profileDigest: "Profile digest",
  identityHint:
    "从已审查产物或锁文件复制身份字段；Core 会拒绝与所选路径不匹配的引用。",
  targets: "目标 Agent",
  adapterHint:
    "显式选择 Agent，目标路径由 Core adapter 解析；UI 不发送 target override。",
  previewPlan: "生成只读计划",
  selectionRequired:
    "请选择 Release、Governance 和 Project 产物并补全身份字段；恢复 profile 还需选择 portable profile 和至少一个目标。",
  planDigest: "Plan digest",
  implementationDigest: "Implementation digest",
  prestateDigest: "前态 digest",
  device: "设备",
  risk: "风险",
  conflicts: "冲突",
  noConflicts: "Core 未报告冲突。",
  exactSteps: "精确计划",
  resolvedTargets: "Core 解析的目标",
  reversible: "可恢复",
  irreversible: "不承诺自动回滚",
  approveCurrent: "批准当前 digest",
  grantReady: "已取得当前精确计划的一次性 grant。",
  expiresAt: "过期时间",
  applyExact: "显式执行精确计划",
  executeRecovery: "执行恢复",
  noImplicitWrite: "生成计划不写设备；审批仅写入设备本地一次性 grant。",
  operationFailed: "Platform 操作失败",
  operationStatus: "操作状态",
  verification: "核对结果",
  doctor: "Doctor 核对",
  refreshDoctor: "刷新核对",
  loadingDoctor: "正在执行只读核对…",
  noChecks: "未返回核对项。",
  pendingOperation: "Pending operation",
  noPendingOperation: "无未完成 operation。",
  recovery: "人工恢复",
  recoveryHint:
    "选择方向、预览新计划并批准绑定操作、日志和方向的 digest 后才能执行。",
  recoveryDirection: "恢复方向",
  chooseDirection: "请选择方向",
  rollback: "回滚到原态",
  rollforward: "前滚到目标态",
  previewRecovery: "预览恢复计划（只读）",
  noPendingForRecovery: "必须存在 pending operation 才能恢复。",
  actionCutover: "接管",
  actionRecover: "恢复",
  stage: "阶段",
  noPlan: "当前没有计划。任何输入变化都会丢弃现有计划和 grant。",
};

function usePlatformCopy(): PlatformCopy {
  const { i18n } = useTranslation();
  const language = i18n.language ?? i18n.resolvedLanguage;
  return language?.toLowerCase().startsWith("zh") ? ZH : EN;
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
}: PlatformPanelProps) {
  const c = usePlatformCopy();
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
    lock_digest: "",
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

  const completeCommonRefs = Boolean(
    release.path &&
      release.version.trim() &&
      release.digest.trim() &&
      governance.path &&
      governance.version.trim() &&
      governance.digest.trim() &&
      governance.generator_contract.trim() &&
      governance.legacy_gitlink.trim() &&
      project.path &&
      project.id.trim() &&
      project.lock_digest.trim(),
  );
  const completeProfileRef = Boolean(
    profile.path && profile.id.trim() && profile.digest.trim(),
  );
  const canPlan =
    completeCommonRefs &&
    (action === "project_apply" ||
      (completeProfileRef && selectedTargets.length > 0));

  const handlePlan = () => {
    if (!canPlan) return;
    void run(async () => {
      setError(null);
      setResult(null);
      setGrant(null);
      try {
        const next = await platformApi.plan({
          release,
          governance,
          project,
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
    if (!plan || plan.conflicts.length > 0) return;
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
    if (
      !plan ||
      !grant ||
      grant.plan_digest !== plan.plan_digest ||
      plan.conflicts.length > 0
    ) {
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
        await loadDoctor();
      } catch (cause) {
        // Expired, consumed and replayed grants always require a fresh approval.
        setGrant(null);
        setError(errorMessage(cause));
        await loadDoctor();
      }
    });
  };

  const toggleTarget = (id: string, checked: boolean) => {
    invalidatePlan();
    setSelectedTargets((current) =>
      checked ? [...current, id] : current.filter((item) => item !== id),
    );
  };

  return (
    <section aria-label={c.title} className="flex flex-col gap-4 border-t pt-4">
      <div className="space-y-1">
        <h2 className="text-lg font-semibold">{c.title}</h2>
        <p className="text-sm text-muted-foreground">{c.subtitle}</p>
      </div>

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
            <legend className="text-sm font-medium">{c.frozenCatalogs}</legend>
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() =>
                void pickExportPath(
                  () => platformApi.openProfileDialog(),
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
            disabled={interactionBlocked || !exportOutput || !exportApproved}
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
                (path) => setGovernance((current) => ({ ...current, path })),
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
            fields={[
              ["id", c.projectId],
              ["lock_digest", c.projectDigest],
            ]}
            emptyLabel={c.noPath}
            disabled={interactionBlocked}
            onPick={() =>
              void pickPath(
                () => settingsApi.selectConfigDirectory(),
                (path) => setProject((current) => ({ ...current, path })),
              )
            }
            onChange={(next) => {
              invalidatePlan();
              setProject(next);
            }}
          />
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
                    disabled={interactionBlocked || action === "project_apply"}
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
                {plan.action === "recover" ? c.actionRecover : c.actionCutover}
              </Badge>
              <Badge variant="outline">
                {c.risk}: {plan.risk_level}
              </Badge>
            </div>
            <p className="text-sm text-muted-foreground">{plan.risk_summary}</p>
          </CardHeader>
          <CardContent className="space-y-5">
            <dl className="grid gap-3 text-sm md:grid-cols-2">
              <div className="md:col-span-2">
                <dt className="font-medium">{c.planDigest}</dt>
                <dd>
                  <code className="break-all text-xs">{plan.plan_digest}</code>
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
                      <code className="break-all text-xs">{target.path}</code>
                    </li>
                  ))}
                </ul>
              </div>
            )}

            <div>
              <h3 className="mb-2 text-sm font-medium">{c.conflicts}</h3>
              {plan.conflicts.length ? (
                <ul className="space-y-2">
                  {plan.conflicts.map((conflict) => (
                    <li
                      key={`${conflict.path}:${conflict.reason}`}
                      className="rounded-md border border-destructive p-3 text-sm text-destructive"
                    >
                      {conflict.path}: {conflict.reason}
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-sm text-muted-foreground">{c.noConflicts}</p>
              )}
            </div>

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
                  <p className="mt-1 text-xs text-muted-foreground">
                    {step.reversible ? c.reversible : c.irreversible}
                  </p>
                </li>
              ))}
            </ol>

            <p className="text-sm text-muted-foreground">{c.noImplicitWrite}</p>
            <div className="flex flex-wrap gap-2">
              <Button
                variant="outline"
                disabled={
                  interactionBlocked ||
                  plan.conflicts.length > 0 ||
                  Boolean(grant)
                }
                onClick={() => void handleApprove()}
              >
                <ShieldCheck className="mr-2 h-4 w-4" />
                {c.approveCurrent}
              </Button>
              <Button
                disabled={
                  interactionBlocked ||
                  !grant ||
                  grant.plan_digest !== plan.plan_digest ||
                  plan.conflicts.length > 0
                }
                onClick={() => void handleExecute()}
              >
                {plan.action === "recover" ? c.executeRecovery : c.applyExact}
              </Button>
            </div>
            {grant && (
              <div role="status" className="rounded-md bg-muted p-3 text-sm">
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
              <code className="break-all text-xs">{result.plan_digest}</code>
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
    </section>
  );
}
