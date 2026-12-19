import type { Page } from "@playwright/test";
import type { Provider } from "../../src/types";
import type { PiCurrentState } from "../../src/lib/api/pi";
import type {
  PlatformDoctor,
  PlatformExportResponse,
  PlatformGrant,
  PlatformOperationResult,
  PlatformPlan,
} from "../../src/lib/api/platform";

type CursorAuthMode = "login" | "userApiKey";
type CursorRuntimeState =
  | "ready"
  | "needsLogin"
  | "needsApiKey"
  | "cliMissing"
  | "statusUnavailable";

interface CursorOfficialStatus {
  installed: boolean;
  version?: string;
  authMode: CursorAuthMode;
  hasUserApiKey: boolean;
  authenticated: boolean;
  state: CursorRuntimeState;
  error?: string;
}

interface SessionFixture {
  providerId: string;
  sessionId: string;
  title?: string;
  summary?: string;
  projectDir?: string | null;
  createdAt?: number;
  lastActiveAt?: number;
  sourcePath?: string;
  resumeCommand?: string;
}

interface SessionMessageFixture {
  role: string;
  content: string;
  ts?: number;
}

type CursorResumeContext =
  | { workspaceState: "ready"; workspace: string }
  | { workspaceState: "workspaceRequired" };

type CursorIndexStatus =
  | { state: "indexReady" }
  | { state: "indexUnavailable"; reason: string };

type GroupMode = "time" | "project";

export interface RecordedInvoke {
  command: string;
  payloadKeys: string[];
  payload: Record<string, unknown>;
}

export interface PlatformIpcFixture {
  doctor: PlatformDoctor;
  /** Returned in order for successive plan requests; the last plan is reusable. */
  plans?: PlatformPlan[];
  applyResult?: PlatformOperationResult;
  exportResult?: PlatformExportResponse;
  exportError?: string;
  recoveryPlan?: PlatformPlan;
  recoveryResult?: PlatformOperationResult;
}

export interface TauriIpcHarnessOptions {
  worktrees?: { removable: unknown[]; skipped: unknown[] };
  view?: "sessions" | "settings" | "auth" | "providers";
  piProviders?: Record<string, Provider>;
  piCurrentState?: PiCurrentState;
  /** Preferred: persisted as `cc-switch.sessionManager.groupMode`. */
  groupMode?: GroupMode;
  /** @deprecated Use `groupMode`. Mapped: byProject/grouped → project, flat → time. */
  listViewMode?: "flat" | "grouped" | "byProject";
  /** Sidebar app (`cc-switch-last-app`). Use `cursor` for Cursor-only session filter. */
  lastApp?: string;
  /** Project group keys pre-expanded in `cc-switch.sessionManager.expandedProjects`. */
  expandedProjects?: string[];
  sessions?: SessionFixture[];
  liveSessionIds?: string[];
  liveProbeError?: string;
  cursorStatus?: CursorOfficialStatus;
  cursorIndexStatus?: CursorIndexStatus;
  resumeContext?: CursorResumeContext;
  pickedDirectories?: Array<string | null>;
  pickedFiles?: Array<string | null>;
  pickedProfiles?: Array<string | null>;
  pickedProfileOutputs?: Array<string | null>;
  skillsCoreDoctorError?: string;
  /** Hold these IPC commands until releaseDeferredInvoke is called. */
  deferredCommands?: string[];
  platform?: PlatformIpcFixture;
  canonicalWorkspaces?: Record<string, string>;
  sessionMessages?: Record<string, SessionMessageFixture[]>;
}

const defaultCursorStatus: CursorOfficialStatus = {
  installed: true,
  version: "agent fixture",
  authMode: "login",
  hasUserApiKey: false,
  authenticated: true,
  state: "ready",
};

function resolveGroupMode(options: TauriIpcHarnessOptions): GroupMode {
  if (options.groupMode) {
    return options.groupMode;
  }
  if (options.listViewMode === "flat") {
    return "time";
  }
  if (
    options.listViewMode === "grouped" ||
    options.listViewMode === "byProject"
  ) {
    return "project";
  }
  return "project";
}

export async function installTauriIpcHarness(
  page: Page,
  options: TauriIpcHarnessOptions = {},
): Promise<void> {
  const groupMode = resolveGroupMode(options);
  const initialState = {
    worktrees: options.worktrees ?? { removable: [], skipped: [] },
    view: options.view ?? "sessions",
    groupMode,
    lastApp: options.lastApp ?? "claude",
    expandedProjects: options.expandedProjects ?? [],
    sessions: options.sessions ?? [],
    liveSessionIds: options.liveSessionIds ?? [],
    liveProbeError: options.liveProbeError,
    cursorStatus: options.cursorStatus ?? defaultCursorStatus,
    cursorIndexStatus: options.cursorIndexStatus ?? {
      state: "indexReady" as const,
    },
    resumeContext: options.resumeContext ?? {
      workspaceState: "ready" as const,
      workspace: "/work/acme/default",
    },
    pickedDirectories: options.pickedDirectories ?? [],
    pickedFiles: options.pickedFiles ?? [],
    pickedProfiles: options.pickedProfiles ?? [],
    pickedProfileOutputs: options.pickedProfileOutputs ?? [],
    skillsCoreDoctorError: options.skillsCoreDoctorError,
    deferredCommands: options.deferredCommands ?? [],
    platform: options.platform ?? {
      doctor: {
        schema: 1,
        pending_operation: null,
        checks: [],
        writer_evidence: [],
        service: {},
      },
    },
    canonicalWorkspaces: options.canonicalWorkspaces ?? {},
    sessionMessages: options.sessionMessages ?? {},
    piProviders: options.piProviders ?? {},
    piCurrentState: options.piCurrentState ?? {
      enabledProviderIds: [],
      defaultProviderId: null,
      defaultModelId: null,
    },
  };

  await page.addInitScript((fixture) => {
    type BrowserCallback = (...args: unknown[]) => unknown;
    type BrowserCall = {
      command: string;
      payloadKeys: string[];
      payload: Record<string, unknown>;
    };

    const browserWindow = window as typeof window & {
      isTauri?: boolean;
      __TAURI_INTERNALS__?: Record<string, unknown>;
      __TAURI_EVENT_PLUGIN_INTERNALS__?: Record<string, unknown>;
      __CC_SWITCH_E2E__?: {
        calls: BrowserCall[];
        release: (command: string) => number;
      };
    };

    Object.defineProperty(window.navigator, "platform", {
      configurable: true,
      value: "MacIntel",
    });

    localStorage.setItem("cc-switch-last-view", fixture.view);
    localStorage.setItem("cc-switch-last-app", fixture.lastApp);
    localStorage.setItem("language", "zh");
    localStorage.setItem(
      "cc-switch.sessionManager.groupMode",
      fixture.groupMode,
    );
    localStorage.setItem(
      "cc-switch.sessionManager.expandedProjects",
      JSON.stringify(fixture.expandedProjects),
    );

    const state = {
      settings: {
        showInTray: true,
        minimizeToTrayOnClose: true,
        useAppWindowControls: false,
        enableClaudePluginIntegration: false,
        showProfileSwitcher: false,
        onboardingTourSeen: true,
        newLayoutNoticeConfirmed: true,
        whatsNewSeenVersion: "3.20.1",
        language: "zh",
      },
      sessions: fixture.sessions,
      cursorStatus: { ...fixture.cursorStatus },
      cursorIndexStatus: { ...fixture.cursorIndexStatus },
      resumeContext: fixture.resumeContext,
      pickedDirectories: [...fixture.pickedDirectories],
      pickedFiles: [...fixture.pickedFiles],
      pickedProfiles: [...fixture.pickedProfiles],
      pickedProfileOutputs: [...fixture.pickedProfileOutputs],
      platformDoctor: { ...fixture.platform.doctor },
      globalClaudeMdSynced: false,
      installedBundled: [] as string[],
      inUseAgents: ["claude"] as string[],
      appliedProjects: [] as string[],
      grants: [] as PlatformGrant[],
      nextPlanIndex: 0,
      nextGrantNonce: 1,
      canonicalWorkspaces: { ...fixture.canonicalWorkspaces },
      sessionMessages: { ...fixture.sessionMessages },
      piProviders: fixture.piProviders,
      piCurrentState: { ...fixture.piCurrentState },
      deferredCommands: new Set(fixture.deferredCommands),
      deferredReleases: new Map<string, Array<() => void>>(),
      calls: [] as BrowserCall[],
    };

    browserWindow.__CC_SWITCH_E2E__ = {
      calls: state.calls,
      release(command) {
        const releases = state.deferredReleases.get(command) ?? [];
        state.deferredReleases.delete(command);
        for (const release of releases) release();
        return releases.length;
      },
    };

    const callbacks = new Map<
      number,
      { callback: BrowserCallback; once: boolean }
    >();
    const eventListeners = new Map<number, number>();
    let nextCallbackId = 1;
    let nextEventId = 1;

    const transformCallback = (callback?: BrowserCallback, once = false) => {
      const id = nextCallbackId++;
      if (callback) callbacks.set(id, { callback, once });
      return id;
    };

    const unregisterCallback = (id: number) => {
      callbacks.delete(id);
    };

    const runCallback = (id: number, data: unknown) => {
      const entry = callbacks.get(id);
      if (!entry) return;
      entry.callback(data);
      if (entry.once) callbacks.delete(id);
    };

    const cloneForLog = (value: unknown): unknown => {
      if (Array.isArray(value)) return value.map(cloneForLog);
      if (value && typeof value === "object") {
        return Object.fromEntries(
          Object.entries(value).flatMap(([key, nested]) =>
            nested === undefined ? [] : [[key, cloneForLog(nested)]],
          ),
        );
      }
      return value;
    };

    const record = (command: string, rawPayload: Record<string, unknown>) => {
      const payloadKeys = Object.keys(rawPayload);
      const payload = Object.fromEntries(
        Object.entries(rawPayload).flatMap(([key, value]) => {
          if (value === undefined) return [];
          return [
            [key, key === "userApiKey" ? "[REDACTED]" : cloneForLog(value)],
          ];
        }),
      );
      state.calls.push({ command, payloadKeys, payload });
    };

    const issueGrant = (plan: PlatformPlan): PlatformGrant => {
      const nonce = `grant-${state.nextGrantNonce++}`;
      const grant: PlatformGrant = {
        id: nonce,
        plan_digest: plan.plan_digest,
        device: plan.device,
        action:
          plan.action === "recover"
            ? "recover"
            : (plan.steps[0]?.operation ?? "cutover"),
        prestate_digest: plan.prestate_digest,
        implementation_digest: plan.implementation_digest,
        expires_at: "2026-12-17T23:59:00.000Z",
        nonce,
      };
      state.grants.push(grant);
      return grant;
    };

    const consumeGrant = (planDigest: string, grant: PlatformGrant) => {
      const index = state.grants.findIndex(
        (candidate) =>
          candidate.id === grant.id &&
          candidate.nonce === grant.nonce &&
          candidate.device === grant.device &&
          candidate.action === grant.action &&
          candidate.prestate_digest === grant.prestate_digest &&
          candidate.implementation_digest === grant.implementation_digest &&
          candidate.expires_at === grant.expires_at &&
          candidate.plan_digest === planDigest &&
          candidate.plan_digest === grant.plan_digest,
      );
      if (index < 0) throw new Error("grant_binding_mismatch");
      state.grants.splice(index, 1);
    };

    const waitForDeferred = async (command: string) => {
      if (!state.deferredCommands.has(command)) return;
      await new Promise<void>((resolve) => {
        const releases = state.deferredReleases.get(command) ?? [];
        releases.push(resolve);
        state.deferredReleases.set(command, releases);
      });
    };

    const invoke = async (
      command: string,
      rawPayload: Record<string, unknown> = {},
    ): Promise<unknown> => {
      record(command, rawPayload);
      await waitForDeferred(command);

      switch (command) {
        case "copy_text_to_clipboard":
          return navigator.clipboard.writeText(String(rawPayload.text));
        case "plugin:event|listen": {
          const eventId = nextEventId++;
          eventListeners.set(eventId, rawPayload.handler as number);
          return eventId;
        }
        case "plugin:event|unlisten":
          eventListeners.delete(rawPayload.eventId as number);
          return undefined;
        case "plugin:event|emit":
        case "plugin:event|emit_to":
          return undefined;
        case "plugin:path|resolve_directory":
          return "/home/e2e";
        case "plugin:path|join":
        case "plugin:path|resolve":
          return (rawPayload.paths as string[])
            .join("/")
            .replace(/\/{2,}/g, "/");
        case "plugin:path|normalize":
          return rawPayload.path;
        case "plugin:app|version":
          return "3.20.1";
        case "plugin:updater|check":
          return null;
        case "get_init_error":
          return null;
        case "get_settings":
          return { ...state.settings };
        case "is_portable_mode":
          return false;
        case "get_app_config_dir_override":
          return null;
        case "get_config_dir":
          return `/home/e2e/.${String(rawPayload.app ?? "config")}`;
        case "get_providers":
          return rawPayload.app === "pi" ? state.piProviders : {};
        case "get_pi_current_state":
          return { ...state.piCurrentState };
        case "set_pi_default_provider":
          state.piCurrentState.defaultProviderId = String(rawPayload.id);
          state.piCurrentState.defaultModelId = String(rawPayload.model);
          return true;
        case "get_current_provider":
          return "";
        case "get_proxy_status":
          return { running: false, active_targets: [] };
        case "get_proxy_takeover_status":
          return {};
        case "check_env_conflicts":
          return [];
        case "get_migration_result":
          return false;
        case "get_skills_migration_result":
          return null;
        case "list_secrets_bundle_candidates":
          return [];
        case "inspect_secrets_bundle_path":
          return {
            id: `custom:${String(rawPayload.path ?? "custom")}`,
            relPath: String(rawPayload.path ?? "custom"),
            kind: "file",
            exists: true,
            sizeBytes: 128,
            fileCount: 1,
            isCustom: true,
          };
        case "remove_secrets_bundle_custom_path":
          return null;
        case "export_secrets_bundle":
          return {
            outputPath: String(rawPayload.outputPath ?? "/tmp/bundle.enc"),
            fileCount: 1,
            totalBytes: 128,
            sha256: "e2e",
          };
        case "preview_secrets_bundle":
          return { createdAt: "2026-12-18T00:00:00Z", entries: [] };
        case "restore_secrets_bundle":
          return { restoredCount: 0, restoredBytes: 0 };
        case "get_secrets_bundle_schedule":
        case "save_secrets_bundle_schedule":
        case "set_secrets_bundle_keychain_passphrase":
        case "run_secrets_bundle_scheduled_backup_now":
          return {
            config: {
              enabled: false,
              intervalHours: 24,
              retainCount: 5,
              targetDir: "/home/e2e/.cc-switch/secrets-backups",
              selectedRelPaths: [],
              lastBackupAt: null,
              lastBackupFile: null,
              lastError: null,
            },
            keychainPassphraseSet: false,
            defaultIcloudDir: null,
          };
        case "get_network_governance_snapshot":
          return {
            luluInstalled: true,
            luluReadable: true,
            profiles: [],
            clashOverlay: {
              clashDir: "~/.config/clash",
              status: "missing_files",
              outputFile: null,
              ruleCount: null,
              message: "Missing overlay.yaml",
            },
          };
        case "save_egress_profile":
          return rawPayload.profile ?? null;
        case "delete_egress_profile":
          return null;
        case "verify_egress_profile_ip":
          return {
            profileId: String(rawPayload.profileId ?? "or4"),
            observedIp: "198.51.100.10",
            expectedIp: "198.51.100.10",
            matched: true,
            error: null,
          };
        case "launch_egress_target":
          return {
            profileId: String(rawPayload.profileId ?? "or4"),
            targetId: String(rawPayload.targetId ?? "antigravity"),
            observedIp: "198.51.100.10",
            pid: 12345,
          };
        case "toggle_egress_lightsail_tunnel":
          return null;
        case "apply_clash_overlay":
          return {
            outputPath: "~/.config/clash/merged.yaml",
            ruleCount: 0,
            reloaded: false,
            reloadMessage: "skipped",
          };
        case "skills_core_doctor":
          if (fixture.skillsCoreDoctorError) {
            throw new Error(fixture.skillsCoreDoctorError);
          }
          return {
            schema: 1,
            open: true,
            follow_catalog: true,
            catalog_ref: { repo: "fixture/catalog", revision: "fixture" },
            in_use_agents: ["claude"],
            library: [],
            projections: [
              {
                agent: "claude",
                aligned: true,
                skill_count: 0,
                description_chars: 0,
              },
            ],
            foreign: [],
            broken: [],
            duplicate: [],
            legacy_writers_stopped: [],
            reload: [],
          };
        case "platform_doctor":
          return { ...state.platformDoctor };
        case "platform_bundled_skills":
          return {
            platform_root: "/offline/platform",
            library_root: "/home/e2e/.cc-switch/skills",
            installed_agents: ["claude", "codex", "cursor"],
            global_claude_md_synced: Boolean(state.globalClaudeMdSynced),
            skills: [
              {
                name: "xj-review",
                path: "xj-review",
                description: "Code review to merge-ready.",
                installed: state.installedBundled.includes("xj-review"),
              },
              {
                name: "git-worktree-submodule",
                path: "git-worktree-submodule",
                description: "Manage shared-submodule worktrees.",
                installed: state.installedBundled.includes(
                  "git-worktree-submodule",
                ),
              },
            ],
          };
        case "platform_install_bundled_skills": {
          const names = (rawPayload.names as string[] | undefined) ?? [];
          for (const n of names) {
            if (!state.installedBundled.includes(n)) {
              state.installedBundled.push(n);
            }
          }
          if (state.inUseAgents.includes("claude")) {
            state.globalClaudeMdSynced = true;
          }
          return {
            schema: 1,
            open: true,
            follow_catalog: true,
            catalog_ref: { repo: "", revision: "" },
            in_use_agents: [...state.inUseAgents],
            library: state.installedBundled.map((name) => ({
              name,
              provenance: "local-draft",
              behind_catalog: false,
            })),
            projections: state.inUseAgents.map((agent) => ({
              agent,
              aligned: true,
              skill_count: state.installedBundled.length,
              description_chars: 100,
            })),
            foreign: [],
            broken: [],
            duplicate: [],
            legacy_writers_stopped: [],
            reload: [],
          };
        }
        case "platform_sync_global_claude_md":
          state.globalClaudeMdSynced = true;
          return true;
        case "platform_inspect_project": {
          const path = String(rawPayload.path ?? "");
          const applied = state.appliedProjects.includes(path);
          return {
            path,
            name: path.split("/").filter(Boolean).pop() ?? "project",
            is_git: true,
            branch: "main",
            status: applied ? "up_to_date" : "not_applied",
            installed_version: applied ? "2026-12-17-production.2" : null,
            bundled_version: "2026-12-17-production.2",
          };
        }
        case "platform_apply_project": {
          const path = String(rawPayload.path ?? "");
          if (!state.appliedProjects.includes(path)) {
            state.appliedProjects.push(path);
          }
          return {
            path,
            name: path.split("/").filter(Boolean).pop() ?? "project",
            is_git: true,
            branch: "main",
            status: "up_to_date",
            installed_version: "2026-12-17-production.2",
            bundled_version: "2026-12-17-production.2",
          };
        }
        case "platform_export": {
          const request = rawPayload.request as {
            output: string;
            frozen_catalogs: string[];
            approved: boolean;
          };
          if (!request.approved) throw new Error("export_approval_required");
          if (fixture.platform.exportError) {
            throw new Error(fixture.platform.exportError);
          }
          return {
            ...(fixture.platform.exportResult ?? {
              profile: {
                id: "portable-profile-v1",
                digest: "exported-e2e-digest",
                path: request.output,
              },
            }),
          };
        }
        case "platform_plan": {
          const plans = fixture.platform.plans ?? [];
          if (plans.length === 0) {
            throw new Error("platform_plan fixture is not configured");
          }
          const plan = plans[Math.min(state.nextPlanIndex, plans.length - 1)];
          state.nextPlanIndex += 1;
          return { ...plan };
        }
        case "platform_approve": {
          const request = rawPayload.request as { plan_digest: string };
          const plan = [
            ...(fixture.platform.plans ?? []),
            ...(fixture.platform.recoveryPlan
              ? [fixture.platform.recoveryPlan]
              : []),
          ].find((candidate) => candidate.plan_digest === request.plan_digest);
          if (!plan) throw new Error("plan_not_found");
          return { grant: issueGrant(plan) };
        }
        case "platform_apply": {
          const request = rawPayload.request as {
            plan_digest: string;
            grant: PlatformGrant;
          };
          consumeGrant(request.plan_digest, request.grant);
          state.platformDoctor = {
            ...state.platformDoctor,
            pending_operation: null,
          };
          return {
            ...(fixture.platform.applyResult ?? {
              status: "applied",
              operation_id: "operation-applied",
              verification: [
                {
                  id: "target",
                  status: "passed",
                  summary: "PlatformService verified the exact target state.",
                },
              ],
            }),
            plan_digest: request.plan_digest,
          };
        }
        case "platform_recover": {
          const request = rawPayload.request as {
            operation_id: string;
            direction: string;
            plan_digest?: string;
            grant?: PlatformGrant;
          };
          const preview = fixture.platform.recoveryPlan;
          if (
            !preview?.recovery ||
            preview.recovery.operation_id !== request.operation_id ||
            preview.recovery.direction !== request.direction
          ) {
            throw new Error("recovery_direction_blocked");
          }
          if (!request.plan_digest && !request.grant) return { ...preview };
          if (request.plan_digest !== preview.plan_digest || !request.grant) {
            throw new Error("recovery_requires_plan_and_grant");
          }
          consumeGrant(request.plan_digest, request.grant);
          state.platformDoctor = {
            ...state.platformDoctor,
            pending_operation: null,
          };
          return {
            ...(fixture.platform.recoveryResult ?? {
              status: "recovered",
              operation_id: request.operation_id,
              verification: [
                {
                  id: "recovery",
                  status: "passed",
                  summary:
                    "PlatformService verified the selected recovery direction.",
                },
              ],
            }),
            plan_digest: preview.plan_digest,
          };
        }
        case "get_installed_skills":
        case "list_profiles":
        case "scan_unmanaged_skills":
          return [];
        case "get_models_dev_sync_config":
          return {
            config: {
              autoSyncEnabled: false,
              includeCommonModels: true,
              selectedModelKeys: [],
              excludedCommonModelKeys: [],
              lastSyncAt: null,
              lastSyncError: null,
            },
            configPath: "/home/e2e/.cc-switch/models-dev.json",
          };
        case "list_sessions":
          return state.sessions.map((session) => ({ ...session }));
        case "list_wts_workspaces":
          return { isGitRepo: false, workspaces: [] };
        case "launch_session_terminal":
          return { action: "launched" };
        case "spawn_session_pty":
          return { action: "launched", ptyId: "e2e-session-pty" };
        case "prune_session_storage":
          return 0;
        case "scan_stale_build_caches":
          return {
            cacheRoot: "~/.cache/dev-boundary",
            days: 14,
            staleEntries: 0,
            reclaimableBytes: 0,
          };
        case "prune_stale_build_caches":
          return {
            removedEntries: 0,
            reclaimedBytes: 0,
            errors: [],
          };
        case "classify_stale_registered_wts_worktrees":
          return fixture.worktrees;
        case "remove_stale_registered_wts_worktrees": {
          const removed = (rawPayload.targets as unknown[]).length;
          return {
            removed,
            branchesRemoved: rawPayload.deleteBranches ? removed : 0,
            failed: [],
          };
        }
        case "classify_session_live_states":
          if (fixture.liveProbeError) throw new Error(fixture.liveProbeError);
          return (
            (rawPayload.items ?? []) as Array<Record<string, unknown>>
          ).map((item) => ({
            ...item,
            isLive: fixture.liveSessionIds.includes(String(item.sessionId)),
          }));
        case "get_session_messages": {
          const providerId = rawPayload.providerId as string;
          const sourcePath = rawPayload.sourcePath as string;
          return state.sessionMessages[`${providerId}:${sourcePath}`] ?? [];
        }
        case "stream_session_messages":
          // Force transcript loader to fall back to get_session_messages in e2e.
          throw new Error("stream_session_messages unavailable in e2e harness");
        case "get_cursor_official_status":
          return { ...state.cursorStatus };
        case "update_cursor_official_auth": {
          const authMode = rawPayload.authMode as CursorAuthMode;
          state.cursorStatus = {
            ...state.cursorStatus,
            authMode,
            hasUserApiKey:
              authMode === "userApiKey" || state.cursorStatus.hasUserApiKey,
            authenticated: true,
            state: "ready",
          };
          return { ...state.cursorStatus };
        }
        case "clear_cursor_user_api_key":
          state.cursorStatus = {
            ...state.cursorStatus,
            authMode: "userApiKey",
            hasUserApiKey: false,
            authenticated: false,
            state: "needsApiKey",
          };
          return { ...state.cursorStatus };
        case "get_cursor_session_index_status":
          return { ...state.cursorIndexStatus };
        case "get_cursor_session_resume_context": {
          const override = rawPayload.workspaceOverride;
          if (typeof override === "string") {
            const canonical = state.canonicalWorkspaces[override] ?? override;
            return { workspaceState: "ready", workspace: canonical };
          }
          return { ...state.resumeContext };
        }
        case "get_session_resume_state":
          return { appearance: "resume" };
        case "launch_cursor_session":
        case "launch_cursor_login":
        case "launch_cursor_login_and_session":
          return { state: "launched" };
        case "delete_session": {
          const providerId = rawPayload.providerId as string;
          const sessionId = rawPayload.sessionId as string;
          const sourcePath = rawPayload.sourcePath as string | undefined;
          state.sessions = state.sessions.filter(
            (session) =>
              !(
                session.providerId === providerId &&
                session.sessionId === sessionId &&
                (sourcePath === undefined || session.sourcePath === sourcePath)
              ),
          );
          return true;
        }
        case "delete_sessions": {
          const items = (rawPayload.items ?? []) as Array<{
            providerId: string;
            sessionId: string;
            sourcePath?: string;
          }>;
          for (const item of items) {
            state.sessions = state.sessions.filter(
              (session) =>
                !(
                  session.providerId === item.providerId &&
                  session.sessionId === item.sessionId &&
                  (item.sourcePath === undefined ||
                    session.sourcePath === item.sourcePath)
                ),
            );
          }
          return items.map((item) => ({
            providerId: item.providerId,
            sessionId: item.sessionId,
            sourcePath: item.sourcePath ?? "",
            success: true,
          }));
        }
        case "pick_directory":
          return state.pickedDirectories.shift() ?? null;
        case "open_file_dialog":
          return state.pickedFiles.shift() ?? null;
        case "open_portable_profile_dialog":
          return state.pickedProfiles.shift() ?? null;
        case "save_portable_profile_dialog":
          return state.pickedProfileOutputs.shift() ?? null;
        case "plugin:window|is_maximized":
        case "plugin:window|is_minimized":
        case "plugin:window|is_fullscreen":
          return false;
        case "plugin:window|is_focused":
        case "plugin:window|is_decorated":
        case "plugin:window|is_resizable":
        case "plugin:window|is_maximizable":
        case "plugin:window|is_minimizable":
        case "plugin:window|is_closable":
        case "plugin:window|is_visible":
        case "plugin:window|is_enabled":
          return true;
        case "plugin:window|scale_factor":
          return 1;
        case "plugin:window|inner_position":
        case "plugin:window|outer_position":
          return { x: 0, y: 0 };
        case "plugin:window|inner_size":
        case "plugin:window|outer_size":
          return { width: 1200, height: 800 };
        case "plugin:window|theme":
          return null;
        case "plugin:window|title":
          return "CC Switch";
        default:
          if (command.startsWith("plugin:window|")) return undefined;
          if (command.startsWith("list_") || command.startsWith("scan_")) {
            return [];
          }
          return undefined;
      }
    };

    browserWindow.__TAURI_INTERNALS__ = {
      invoke,
      transformCallback,
      unregisterCallback,
      runCallback,
      callbacks,
      metadata: {
        currentWindow: { label: "main" },
        currentWebview: { windowLabel: "main", label: "main" },
      },
      convertFileSrc: (filePath: string, protocol = "asset") =>
        `${protocol}://localhost/${encodeURIComponent(filePath)}`,
    };
    browserWindow.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
      unregisterListener: (_event: string, eventId: number) => {
        const callbackId = eventListeners.get(eventId);
        eventListeners.delete(eventId);
        if (callbackId !== undefined) unregisterCallback(callbackId);
      },
    };
    browserWindow.isTauri = true;
  }, initialState);
}

export async function getRecordedInvokes(
  page: Page,
): Promise<RecordedInvoke[]> {
  return await page.evaluate(() => {
    const browserWindow = window as typeof window & {
      __CC_SWITCH_E2E__?: { calls: RecordedInvoke[] };
    };
    return browserWindow.__CC_SWITCH_E2E__?.calls ?? [];
  });
}
