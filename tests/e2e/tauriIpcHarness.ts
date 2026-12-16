import type { Page } from "@playwright/test";
import type { Provider } from "../../src/types";
import type { PiCurrentState } from "../../src/lib/api/pi";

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
      canonicalWorkspaces: { ...fixture.canonicalWorkspaces },
      sessionMessages: { ...fixture.sessionMessages },
      piProviders: fixture.piProviders,
      piCurrentState: { ...fixture.piCurrentState },
      calls: [] as BrowserCall[],
    };

    browserWindow.__CC_SWITCH_E2E__ = { calls: state.calls };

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

    const invoke = async (
      command: string,
      rawPayload: Record<string, unknown> = {},
    ): Promise<unknown> => {
      record(command, rawPayload);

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
