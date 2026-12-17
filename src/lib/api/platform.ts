import { invoke } from "@tauri-apps/api/core";

/** Thin DTO bindings for src-tauri/src/commands/platform.rs. */
export interface PlatformReleaseRef {
  version: string;
  digest: string;
  path: string;
}

export interface PlatformGovernanceRef extends PlatformReleaseRef {
  generator_contract: string;
  legacy_gitlink: string;
}

export interface PlatformProjectRef {
  id: string;
  lock_digest: string;
  path: string;
}

export interface PlatformProfileRef {
  id: string;
  digest: string;
  path: string;
}

export interface PlatformExportRequest {
  output: string;
  frozen_catalogs: string[];
  approved: boolean;
}

export interface PlatformExportResponse {
  profile: PlatformProfileRef;
}

export type PlatformPlanAction = "profile_restore" | "project_apply";

export interface PlatformPlanRequest {
  release: PlatformReleaseRef;
  governance: PlatformGovernanceRef;
  project: PlatformProjectRef;
  profile: PlatformProfileRef | null;
  targets: string[];
  /** Optional adapter assertions; the normal UI leaves destination resolution to Core. */
  target_paths?: Record<string, string>;
  action: PlatformPlanAction;
}

export interface PlatformTargetRef {
  agent: string;
  path: string;
}

export interface PlatformConflict {
  path: string;
  reason: string;
  kind?: string;
}

export interface PlatformWriterEvidence {
  writer: string;
  stage: "discover" | "quiesce" | "verify_stopped" | string;
  status: "passed" | "failed" | "unknown" | string;
  detail: string;
}

export interface PlatformPlanStep {
  id: string;
  operation: string;
  target: string;
  description: string;
  risk: string;
  reversible: boolean;
}

export type PlatformRecoveryDirection = "rollback" | "rollforward";

export interface PlatformRecoveryRef {
  operation_id: string;
  direction: PlatformRecoveryDirection;
}

export interface PlatformPlan {
  schema: number;
  action: "cutover" | "recover" | string;
  plan_digest: string;
  device: string;
  prestate_digest: string;
  implementation_digest: string;
  release: PlatformReleaseRef;
  governance: PlatformGovernanceRef;
  project: PlatformProjectRef;
  profile: PlatformProfileRef | null;
  targets: string[];
  target_refs: PlatformTargetRef[];
  conflicts: PlatformConflict[];
  writer_evidence: PlatformWriterEvidence[];
  risk_level: string;
  risk_summary: string;
  steps: PlatformPlanStep[];
  recovery?: PlatformRecoveryRef;
}

export interface PlatformGrant {
  id: string;
  plan_digest: string;
  device: string;
  action: string;
  prestate_digest: string;
  implementation_digest: string;
  expires_at: string;
  nonce: string;
}

export interface PlatformApproveRequest {
  plan_digest: string;
}

export interface PlatformApproval {
  grant: PlatformGrant;
}

export interface PlatformApplyRequest {
  plan_digest: string;
  grant: PlatformGrant;
}

export interface PlatformRecoverPreviewRequest {
  operation_id: string;
  direction: PlatformRecoveryDirection;
  plan_digest?: never;
  grant?: never;
}

export interface PlatformRecoverExecuteRequest {
  operation_id: string;
  direction: PlatformRecoveryDirection;
  plan_digest: string;
  grant: PlatformGrant;
}

export type PlatformRecoverRequest =
  | PlatformRecoverPreviewRequest
  | PlatformRecoverExecuteRequest;

export interface PlatformCheck {
  id: string;
  status: "passed" | "failed" | "warning" | string;
  summary: string;
  evidence?: string;
}

export interface PlatformPendingOperation {
  operation_id: string;
  plan_digest: string;
  action: string;
  stage: string;
  summary?: string;
}

export interface PlatformDoctor {
  schema: number;
  pending_operation: PlatformPendingOperation | null;
  checks: PlatformCheck[];
  writer_evidence: PlatformWriterEvidence[];
  /** Service-owned inventory is displayed by dedicated Core surfaces, not reinterpreted here. */
  service: unknown;
}

export interface PlatformOperationResult {
  status: "applied" | "recovered" | "noop" | string;
  plan_digest: string;
  operation_id?: string;
  verification: PlatformCheck[];
}

export const platformApi = {
  openProfileDialog(filterTitle?: string): Promise<string | null> {
    return invoke(
      "open_portable_profile_dialog",
      filterTitle ? { filterTitle } : undefined,
    );
  },
  saveProfileDialog(
    defaultName = "portable-profile.json",
  ): Promise<string | null> {
    return invoke("save_portable_profile_dialog", { defaultName });
  },
  exportProfile(
    request: PlatformExportRequest,
  ): Promise<PlatformExportResponse> {
    return invoke("platform_export", { request });
  },
  plan(request: PlatformPlanRequest): Promise<PlatformPlan> {
    return invoke("platform_plan", { request });
  },
  approve(request: PlatformApproveRequest): Promise<PlatformApproval> {
    return invoke("platform_approve", { request });
  },
  apply(request: PlatformApplyRequest): Promise<PlatformOperationResult> {
    return invoke("platform_apply", { request });
  },
  recover(
    request: PlatformRecoverRequest,
  ): Promise<PlatformPlan | PlatformOperationResult> {
    return invoke("platform_recover", { request });
  },
  doctor(): Promise<PlatformDoctor> {
    return invoke("platform_doctor");
  },
};
