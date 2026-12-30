import { http, HttpResponse } from "msw";
import type { AppId } from "@/lib/api/types";
import type { Provider, Settings } from "@/types";
import {
  addProvider,
  deleteProvider,
  deleteSession,
  getCurrentProviderId,
  getLiveProviderIds,
  getSessionMessages,
  getProviders,
  getWorkBuddyModelOwners,
  listProviders,
  listSessions,
  searchSessionContent,
  resetProviderState,
  setCurrentProviderId,
  ackPendingDeepLink,
  peekPendingDeepLink,
  updateProvider,
  updateSortOrder,
  getSettings,
  setSettings,
  getAppConfigDirOverride,
  setAppConfigDirOverrideState,
  clearCursorUserApiKeyState,
  getCursorLaunchResult,
  getCursorOfficialStatus,
  getCursorSessionIndexStatus,
  getCursorSessionResumeContext,
  recordCursorIpcCall,
  updateCursorOfficialAuthState,
  listCustomIcons,
  addCustomIcon,
  renameCustomIcon,
  deleteCustomIcon,
} from "./state";

const TAURI_ENDPOINT = "http://tauri.local";

const withJson = async <T>(request: Request): Promise<T> => {
  try {
    const body = await request.text();
    if (!body) return {} as T;
    return JSON.parse(body) as T;
  } catch {
    return {} as T;
  }
};

const success = <T>(payload: T) => HttpResponse.json(payload as any);

export const handlers = [
  http.post("http://tauri.local/get_qoder_auth_status", () =>
    HttpResponse.json({ installed: true, loggedIn: false }),
  ),
  http.post(`${TAURI_ENDPOINT}/fetch_models_dev`, () =>
    success(JSON.stringify({})),
  ),
  http.post(`${TAURI_ENDPOINT}/fetch_modelinfo_dev`, () =>
    success({
      models: JSON.stringify({ object: "list", data: [] }),
      vendors: JSON.stringify({ object: "list", data: [] }),
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/record_models_dev_sync_result`, () =>
    success(0),
  ),
  http.post(`${TAURI_ENDPOINT}/get_models_dev_sync_config`, () =>
    success({
      configPath: "C:/Users/test/.cc-switch/model-pricing.json",
      config: {
        source: "models.dev",
        autoSyncEnabled: true,
        includeCommonModels: true,
        selectedModelKeys: [],
        excludedCommonModelKeys: [],
        lastSyncAt: null,
        lastSyncError: null,
      },
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/get_migration_result`, () => success(false)),
  http.post(`${TAURI_ENDPOINT}/get_skills_migration_result`, () =>
    success(null),
  ),
  http.post(`${TAURI_ENDPOINT}/list_profiles`, () => success([])),
  http.post(`${TAURI_ENDPOINT}/get_providers`, async ({ request }) => {
    const { app } = await withJson<{ app: AppId }>(request);
    return success(getProviders(app));
  }),

  http.post(`${TAURI_ENDPOINT}/get_unreadable_providers`, () => success([])),
  http.post(`${TAURI_ENDPOINT}/get_unreadable_mcp_servers`, () => success([])),

  http.post(`${TAURI_ENDPOINT}/workbuddy_model_owners`, () =>
    success(getWorkBuddyModelOwners()),
  ),

  http.post(`${TAURI_ENDPOINT}/get_current_provider`, async ({ request }) => {
    const { app } = await withJson<{ app: AppId }>(request);
    return success(getCurrentProviderId(app));
  }),

  http.post(
    `${TAURI_ENDPOINT}/update_providers_sort_order`,
    async ({ request }) => {
      const { updates = [], app } = await withJson<{
        updates: { id: string; sortIndex: number }[];
        app: AppId;
      }>(request);
      updateSortOrder(app, updates);
      return success(true);
    },
  ),

  http.post(`${TAURI_ENDPOINT}/update_tray_menu`, () => success(true)),
  http.post(`${TAURI_ENDPOINT}/peek_pending_deeplink`, () =>
    success(peekPendingDeepLink()),
  ),
  // 默认下载失败：确认框退回内置图标或首字母
  http.post(`${TAURI_ENDPOINT}/fetch_deeplink_icon`, () => success(null)),
  http.post(`${TAURI_ENDPOINT}/ack_pending_deeplink`, async ({ request }) => {
    const { id } = await withJson<{ id: number }>(request);
    ackPendingDeepLink(id);
    return success(null);
  }),

  http.post(`${TAURI_ENDPOINT}/get_opencode_live_provider_ids`, () =>
    success(getLiveProviderIds("opencode")),
  ),

  http.post(`${TAURI_ENDPOINT}/get_opencode_default_model`, () =>
    success(null),
  ),

  http.post(`${TAURI_ENDPOINT}/set_opencode_default_model`, () =>
    success(null),
  ),

  http.post(`${TAURI_ENDPOINT}/get_openclaw_live_provider_ids`, () =>
    success(getLiveProviderIds("openclaw")),
  ),

  http.post(`${TAURI_ENDPOINT}/get_openclaw_default_model`, () =>
    success({ primary: null, fallback: [] }),
  ),

  http.post(`${TAURI_ENDPOINT}/scan_openclaw_config_health`, () => success([])),

  http.post(`${TAURI_ENDPOINT}/switch_provider`, async ({ request }) => {
    const { id, app } = await withJson<{ id: string; app: AppId }>(request);
    const providers = listProviders(app);
    if (!providers[id]) {
      return HttpResponse.json(false, { status: 404 });
    }
    setCurrentProviderId(app, id);
    return success(true);
  }),

  http.post(`${TAURI_ENDPOINT}/add_provider`, async ({ request }) => {
    const { provider, app } = await withJson<{
      provider: Provider & { id?: string };
      app: AppId;
    }>(request);

    const newId = provider.id ?? `mock-${Date.now()}`;
    addProvider(app, { ...provider, id: newId });
    return success({ clientConfigChanged: false });
  }),

  // 编辑器显示：测试里没有真实的 live 文件，关键字段直接取这一行（等于切到它之后的
  // 样子），不列出不生效的字段。
  http.post(
    `${TAURI_ENDPOINT}/get_provider_editor_view`,
    async ({ request }) => {
      const { settingsConfig = {} } = await withJson<{
        settingsConfig?: Record<string, unknown>;
      }>(request);
      return success({ settings: settingsConfig, inactive: [] });
    },
  ),

  http.post(`${TAURI_ENDPOINT}/update_provider`, async ({ request }) => {
    const { provider, app } = await withJson<{
      provider: Provider;
      app: AppId;
    }>(request);
    updateProvider(app, provider);
    return success({ clientConfigChanged: false });
  }),

  http.post(`${TAURI_ENDPOINT}/delete_provider`, async ({ request }) => {
    const { id, app } = await withJson<{ id: string; app: AppId }>(request);
    deleteProvider(app, id);
    return success({ clientConfigChanged: false });
  }),

  http.post(`${TAURI_ENDPOINT}/add_provider_to_live_config`, () =>
    success(true),
  ),

  http.post(`${TAURI_ENDPOINT}/remove_provider_from_live_config`, () =>
    success(true),
  ),

  http.post(`${TAURI_ENDPOINT}/import_default_config`, async () => {
    resetProviderState();
    return success(true);
  }),

  http.post(`${TAURI_ENDPOINT}/open_external`, () => success(true)),

  http.post(`${TAURI_ENDPOINT}/list_sessions`, () => success(listSessions())),

  http.post(`${TAURI_ENDPOINT}/list_wts_workspaces`, () =>
    success({ isGitRepo: true, workspaces: [] }),
  ),

  http.post(`${TAURI_ENDPOINT}/get_cursor_official_status`, () => {
    recordCursorIpcCall("get_cursor_official_status");
    return success(getCursorOfficialStatus());
  }),

  http.post(
    `${TAURI_ENDPOINT}/update_cursor_official_auth`,
    async ({ request }) => {
      const payload = await withJson<{
        authMode?: "login" | "userApiKey";
        userApiKey?: string;
      }>(request);
      recordCursorIpcCall("update_cursor_official_auth", payload);

      if (payload.authMode !== "login" && payload.authMode !== "userApiKey") {
        return HttpResponse.json("Unsupported Cursor auth mode", {
          status: 400,
        });
      }
      if (
        payload.userApiKey !== undefined &&
        payload.userApiKey.trim().length === 0
      ) {
        return HttpResponse.json("Cursor User API Key cannot be empty", {
          status: 400,
        });
      }

      return success(
        updateCursorOfficialAuthState(payload.authMode, payload.userApiKey),
      );
    },
  ),

  http.post(`${TAURI_ENDPOINT}/clear_cursor_user_api_key`, () => {
    recordCursorIpcCall("clear_cursor_user_api_key");
    return success(clearCursorUserApiKeyState());
  }),

  http.post(`${TAURI_ENDPOINT}/get_cursor_session_index_status`, () => {
    recordCursorIpcCall("get_cursor_session_index_status");
    return success(getCursorSessionIndexStatus());
  }),

  http.post(
    `${TAURI_ENDPOINT}/get_cursor_session_resume_context`,
    async ({ request }) => {
      const payload = await withJson<{
        sessionId: string;
        workspaceOverride?: string;
      }>(request);
      recordCursorIpcCall("get_cursor_session_resume_context", payload);
      return success(getCursorSessionResumeContext());
    },
  ),

  http.post(`${TAURI_ENDPOINT}/launch_cursor_session`, async ({ request }) => {
    const payload = await withJson<{
      sessionId: string;
      workspaceOverride?: string;
    }>(request);
    recordCursorIpcCall("launch_cursor_session", payload);
    return success(getCursorLaunchResult("launch_cursor_session"));
  }),

  http.post(`${TAURI_ENDPOINT}/launch_cursor_login`, () => {
    recordCursorIpcCall("launch_cursor_login");
    return success(getCursorLaunchResult("launch_cursor_login"));
  }),

  http.post(
    `${TAURI_ENDPOINT}/launch_cursor_login_and_session`,
    async ({ request }) => {
      const payload = await withJson<{
        sessionId: string;
        workspaceOverride?: string;
      }>(request);
      recordCursorIpcCall("launch_cursor_login_and_session", payload);
      return success(getCursorLaunchResult("launch_cursor_login_and_session"));
    },
  ),

  http.post(`${TAURI_ENDPOINT}/launch_session_terminal`, () =>
    success({ action: "launched" }),
  ),

  http.post(`${TAURI_ENDPOINT}/get_session_resume_state`, () =>
    success({ appearance: "resume" }),
  ),

  http.post(`${TAURI_ENDPOINT}/classify_stale_registered_wts_worktrees`, () =>
    success({ removable: [], skipped: [] }),
  ),

  http.post(`${TAURI_ENDPOINT}/remove_stale_registered_wts_worktrees`, () =>
    success({ removed: 0, branchesRemoved: 0, failed: [] }),
  ),

  http.post(`${TAURI_ENDPOINT}/prune_session_storage`, () => success(0)),

  http.post(`${TAURI_ENDPOINT}/scan_stale_build_caches`, () =>
    success({
      cacheRoot: "~/.cache/dev-boundary",
      days: 14,
      staleEntries: 0,
      reclaimableBytes: 0,
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/prune_stale_build_caches`, () =>
    success({
      removedEntries: 0,
      reclaimedBytes: 0,
      errors: [],
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/list_secrets_bundle_candidates`, () =>
    success([
      {
        id: "ssh",
        relPath: ".ssh",
        kind: "dir",
        exists: true,
        sizeBytes: 4096,
        fileCount: 2,
        isCustom: false,
      },
      {
        id: "cc-switch-db",
        relPath: ".cc-switch/cc-switch.db",
        kind: "file",
        exists: true,
        sizeBytes: 102400,
        fileCount: 1,
        isCustom: false,
      },
    ]),
  ),

  http.post(
    `${TAURI_ENDPOINT}/inspect_secrets_bundle_path`,
    async ({ request }) => {
      const payload = await withJson<{ path: string }>(request);
      const relPath = payload.path.replace(/^\/home\/[^/]+\//, "");
      return success({
        id: `custom:${relPath}`,
        relPath,
        kind: "file",
        exists: true,
        sizeBytes: 512,
        fileCount: 1,
        isCustom: true,
      });
    },
  ),

  http.post(`${TAURI_ENDPOINT}/remove_secrets_bundle_custom_path`, () =>
    success(null),
  ),

  http.post(`${TAURI_ENDPOINT}/export_secrets_bundle`, () =>
    success({
      outputPath: "/tmp/cc-switch-secrets-20261218.enc",
      fileCount: 2,
      totalBytes: 106496,
      sha256: "deadbeef",
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/preview_secrets_bundle`, () =>
    success({
      createdAt: "2026-12-18T12:00:00Z",
      entries: [
        {
          relPath: ".ssh/config",
          sizeBytes: 128,
          sha256: "aaa",
          willOverwrite: true,
        },
        {
          relPath: ".env.local",
          sizeBytes: 64,
          sha256: "bbb",
          willOverwrite: false,
        },
      ],
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/restore_secrets_bundle`, () =>
    success({
      restoredCount: 2,
      restoredBytes: 192,
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/get_secrets_bundle_schedule`, () =>
    success({
      config: {
        enabled: false,
        intervalHours: 24,
        retainCount: 5,
        targetDir: "/home/tester/iCloud/secrets-bundle",
        selectedRelPaths: [],
        lastBackupAt: null,
        lastBackupFile: null,
        lastError: null,
      },
      keychainPassphraseSet: true,
      defaultIcloudDir: "/home/tester/iCloud/secrets-bundle",
    }),
  ),

  http.post(
    `${TAURI_ENDPOINT}/save_secrets_bundle_schedule`,
    async ({ request }) => {
      const payload = await withJson<{ config: unknown }>(request);
      return success({
        config: payload.config,
        keychainPassphraseSet: true,
        defaultIcloudDir: "/home/tester/iCloud/secrets-bundle",
      });
    },
  ),

  http.post(
    `${TAURI_ENDPOINT}/set_secrets_bundle_keychain_passphrase`,
    async ({ request }) => {
      const payload = await withJson<{ passphrase: string | null }>(request);
      return success({
        config: {
          enabled: false,
          intervalHours: 24,
          retainCount: 5,
          targetDir: "/home/tester/iCloud/secrets-bundle",
          selectedRelPaths: [],
          lastBackupAt: null,
          lastBackupFile: null,
          lastError: null,
        },
        keychainPassphraseSet: Boolean(payload.passphrase),
        defaultIcloudDir: "/home/tester/iCloud/secrets-bundle",
      });
    },
  ),

  http.post(`${TAURI_ENDPOINT}/run_secrets_bundle_scheduled_backup_now`, () =>
    success({
      config: {
        enabled: true,
        intervalHours: 24,
        retainCount: 5,
        targetDir: "/home/tester/iCloud/secrets-bundle",
        selectedRelPaths: [".ssh"],
        lastBackupAt: "2026-12-19T00:00:00Z",
        lastBackupFile:
          "/home/tester/iCloud/secrets-bundle/cc-switch-secrets-20261219-000000.enc",
        lastError: null,
      },
      keychainPassphraseSet: true,
      defaultIcloudDir: "/home/tester/iCloud/secrets-bundle",
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/get_network_governance_snapshot`, () =>
    success({
      luluInstalled: true,
      luluReadable: true,
      profiles: [
        {
          profile: {
            id: "or4",
            name: "OR4",
            proxyHost: "127.0.0.1",
            proxyPort: 1171,
            expectedIp: "198.51.100.10",
            requireLuluIsolation: true,
            lightsail: { instance: "edge-or4", region: "us-west-2" },
            targets: [
              {
                id: "antigravity",
                name: "Antigravity",
                kind: "antigravity",
                binaryPath:
                  "/Applications/Antigravity.app/Contents/MacOS/Antigravity",
                processName: "Antigravity",
                isolatedHome: null,
                disableQuic: false,
                stripApiEnv: false,
                luluComponents: [],
              },
            ],
          },
          portListening: true,
          tunnelPid: null,
          targets: [
            {
              config: {
                id: "antigravity",
                name: "Antigravity",
                kind: "antigravity",
                binaryPath:
                  "/Applications/Antigravity.app/Contents/MacOS/Antigravity",
                processName: "Antigravity",
                isolatedHome: null,
                disableQuic: false,
                stripApiEnv: false,
                luluComponents: [],
              },
              binaryExists: true,
              processRunning: false,
              luluIsolated: true,
              components: [
                {
                  id: "antigravity-app",
                  label: "Antigravity.app",
                  status: "isolated",
                  isolated: true,
                  hasProxyAllow: true,
                  hasWildcardBlock: true,
                  hasNonProxyAllow: false,
                },
                {
                  id: "antigravity-helper",
                  label: "Antigravity Helper",
                  status: "isolated",
                  isolated: true,
                  hasProxyAllow: true,
                  hasWildcardBlock: true,
                  hasNonProxyAllow: false,
                },
                {
                  id: "antigravity-ls",
                  label: "language_server",
                  status: "isolated",
                  isolated: true,
                  hasProxyAllow: true,
                  hasWildcardBlock: true,
                  hasNonProxyAllow: false,
                },
              ],
            },
          ],
        },
      ],
      clashOverlay: {
        clashDir: "~/.config/clash",
        status: "drifted",
        outputFile: "merged.yaml",
        ruleCount: 42,
        message: "merged.yaml drifted from overlay merge",
      },
      browserSplitRouting: {
        config: {
          enabled: false,
          egressProfileId: "or4",
          egressPacDirective: "PROXY",
          fallbackProxy: "PROXY 127.0.0.1:7890; DIRECT",
          bypassLocal: true,
          domains: ["google.com", "googleapis.com"],
          syncToClashOverlay: false,
          clashPolicyGroup: null,
        },
        defaultDomains: [
          "google.com",
          "googleapis.com",
          "gstatic.com",
          "deepmind.google",
          "ai.google.dev",
        ],
        status: "disabled",
        managedPlistPath:
          "/Library/Managed Preferences/com.google.Chrome.plist",
        expectedPacSha256: null,
        appliedPacSha256: null,
        domainCount: 2,
        chromeRunning: false,
        message: "Browser split routing is disabled",
      },
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/save_egress_profile`, async ({ request }) => {
    const payload = await withJson<{ profile: unknown }>(request);
    return success(payload.profile);
  }),

  http.post(`${TAURI_ENDPOINT}/delete_egress_profile`, () => success(null)),

  http.post(`${TAURI_ENDPOINT}/verify_egress_profile_ip`, () =>
    success({
      profileId: "or4",
      observedIp: "198.51.100.10",
      expectedIp: "198.51.100.10",
      matched: true,
      error: null,
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/launch_egress_target`, () =>
    success({
      profileId: "or4",
      targetId: "antigravity",
      observedIp: "198.51.100.10",
      pid: 43210,
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/toggle_egress_lightsail_tunnel`, () =>
    success(99123),
  ),

  http.post(`${TAURI_ENDPOINT}/apply_clash_overlay`, () =>
    success({
      outputPath: "~/.config/clash/merged.yaml",
      ruleCount: 42,
      reloaded: true,
      reloadMessage: "HTTP 204 via 127.0.0.1:9090",
    }),
  ),

  http.post(
    `${TAURI_ENDPOINT}/save_browser_split_routing`,
    async ({ request }) => {
      const payload = await withJson<{
        config: {
          enabled: boolean;
          egressProfileId: string;
          egressPacDirective: "PROXY" | "SOCKS5";
          fallbackProxy: string;
          bypassLocal: boolean;
          domains: string[];
          syncToClashOverlay: boolean;
          clashPolicyGroup: string | null;
        };
      }>(request);
      const domains = payload.config?.domains ?? ["google.com"];
      return success({
        config: payload.config,
        defaultDomains: [
          "google.com",
          "googleapis.com",
          "gstatic.com",
          "deepmind.google",
          "ai.google.dev",
        ],
        status: payload.config?.enabled ? "drifted" : "disabled",
        managedPlistPath:
          "/Library/Managed Preferences/com.google.Chrome.plist",
        expectedPacSha256: "expected-sha256",
        appliedPacSha256: null,
        domainCount: domains.length,
        chromeRunning: false,
        message: "Browser split routing config saved",
      });
    },
  ),

  http.post(`${TAURI_ENDPOINT}/apply_browser_split_routing`, () =>
    success({
      status: {
        config: {
          enabled: true,
          egressProfileId: "or4",
          egressPacDirective: "PROXY",
          fallbackProxy: "PROXY 127.0.0.1:7890; DIRECT",
          bypassLocal: true,
          domains: ["google.com", "googleapis.com"],
          syncToClashOverlay: false,
          clashPolicyGroup: null,
        },
        defaultDomains: [
          "google.com",
          "googleapis.com",
          "gstatic.com",
          "deepmind.google",
          "ai.google.dev",
        ],
        status: "applied",
        managedPlistPath:
          "/Library/Managed Preferences/com.google.Chrome.plist",
        expectedPacSha256: "applied-sha256",
        appliedPacSha256: "applied-sha256",
        domainCount: 2,
        chromeRunning: false,
        message: "Managed Chrome policy applied",
      },
      domainCount: 2,
      pacSha256: "applied-sha256",
      chromeRunning: false,
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/clear_browser_split_routing`, () =>
    success({
      config: {
        enabled: false,
        egressProfileId: "or4",
        egressPacDirective: "PROXY",
        fallbackProxy: "PROXY 127.0.0.1:7890; DIRECT",
        bypassLocal: true,
        domains: ["google.com", "googleapis.com"],
        syncToClashOverlay: false,
        clashPolicyGroup: null,
      },
      defaultDomains: [
        "google.com",
        "googleapis.com",
        "gstatic.com",
        "deepmind.google",
        "ai.google.dev",
      ],
      status: "disabled",
      managedPlistPath: "/Library/Managed Preferences/com.google.Chrome.plist",
      expectedPacSha256: null,
      appliedPacSha256: null,
      domainCount: 2,
      chromeRunning: false,
      message: "Managed Chrome policy cleared",
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/launch_chrome_with_split_pac`, () =>
    success({
      pid: 54321,
      observedIp: "198.51.100.10",
      domainCount: 2,
      pacSha256: "launch-sha256",
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/verify_browser_split_routing`, () =>
    success({
      status: {
        config: {
          enabled: true,
          egressProfileId: "or4",
          egressPacDirective: "PROXY",
          fallbackProxy: "PROXY 127.0.0.1:7890; DIRECT",
          bypassLocal: true,
          domains: ["google.com", "googleapis.com"],
          syncToClashOverlay: false,
          clashPolicyGroup: null,
        },
        defaultDomains: [
          "google.com",
          "googleapis.com",
          "gstatic.com",
          "deepmind.google",
          "ai.google.dev",
        ],
        status: "applied",
        managedPlistPath:
          "/Library/Managed Preferences/com.google.Chrome.plist",
        expectedPacSha256: "applied-sha256",
        appliedPacSha256: "applied-sha256",
        domainCount: 2,
        chromeRunning: false,
        message: "Managed Chrome policy matches expected PAC",
      },
      egressIp: "198.51.100.10",
      egressExpectedIp: "198.51.100.10",
      egressMatched: true,
      fallbackReachable: true,
      policyMatchesExpected: true,
      message: "Egress IP matched and Chrome managed policy is in sync",
    }),
  ),

  http.post(
    `${TAURI_ENDPOINT}/classify_session_live_states`,
    async ({ request }) => {
      const { items = [] } = await withJson<{
        items?: {
          providerId: string;
          sessionId: string;
          sourcePath?: string | null;
        }[];
      }>(request);
      return success(
        items.map((item) => ({
          providerId: item.providerId,
          sessionId: item.sessionId,
          isLive: false,
        })),
      );
    },
  ),

  http.post(`${TAURI_ENDPOINT}/sync_session_index`, () => {
    const total = listSessions().length;
    return success({ running: false, processed: total, total });
  }),

  http.post(`${TAURI_ENDPOINT}/search_session_content`, async ({ request }) => {
    const { query, providerIds } = await withJson<{
      query: string;
      providerIds?: string[];
    }>(request);
    const total = listSessions().length;
    return success({
      hits: searchSessionContent(query, providerIds),
      status: { running: false, processed: total, total },
    });
  }),

  http.post(`${TAURI_ENDPOINT}/cancel_session_content_search`, () =>
    success(null),
  ),
  http.post(`${TAURI_ENDPOINT}/clear_session_index`, () => success(true)),

  http.post(`${TAURI_ENDPOINT}/get_session_messages`, async ({ request }) => {
    const { providerId, sourcePath } = await withJson<{
      providerId: string;
      sourcePath: string;
    }>(request);
    return success(getSessionMessages(providerId, sourcePath));
  }),

  http.post(`${TAURI_ENDPOINT}/delete_session`, async ({ request }) => {
    const { providerId, sessionId, sourcePath } = await withJson<{
      providerId: string;
      sessionId: string;
      sourcePath: string;
    }>(request);
    return success(deleteSession(providerId, sessionId, sourcePath));
  }),

  http.post(`${TAURI_ENDPOINT}/delete_sessions`, async ({ request }) => {
    const { items = [] } = await withJson<{
      items?: {
        providerId: string;
        sessionId: string;
        sourcePath: string;
      }[];
    }>(request);

    return success(
      items.map((item) => ({
        providerId: item.providerId,
        sessionId: item.sessionId,
        sourcePath: item.sourcePath,
        success: deleteSession(
          item.providerId,
          item.sessionId,
          item.sourcePath,
        ),
      })),
    );
  }),

  // MCP APIs
  http.post(`${TAURI_ENDPOINT}/resync_mcp_to_apps`, async ({ request }) => {
    const { apps } = await withJson<{ apps?: AppId[] | null }>(request);
    const targets = apps?.length
      ? apps
      : [
          "claude",
          "codex",
          "gemini",
          "grokbuild",
          "opencode",
          "hermes",
          "mcode",
        ];
    return success(targets.map((app) => ({ app, ok: true })));
  }),

  // Skills / 用量：新加的只读或重投影命令，测试里默认都成功
  http.post(`${TAURI_ENDPOINT}/resync_skills_to_apps`, () => success([])),
  http.post(`${TAURI_ENDPOINT}/get_missing_skills`, () => success([])),
  http.post(`${TAURI_ENDPOINT}/remove_missing_skills`, () => success([])),
  http.post(`${TAURI_ENDPOINT}/get_cc_switch_skills_dir`, () =>
    success("/home/test/.cc-switch/skills"),
  ),
  http.post(`${TAURI_ENDPOINT}/open_cc_switch_skills_dir`, () => success(true)),
  // 仓库访问令牌（#9666）：默认一个都没有，保存 / 删除原样回主机名
  http.post(`${TAURI_ENDPOINT}/get_skill_repo_tokens`, () =>
    success({ hosts: [], secureStorage: true }),
  ),
  http.post(`${TAURI_ENDPOINT}/set_skill_repo_token`, async ({ request }) => {
    const { host } = (await request.json()) as { host: string };
    return success(host);
  }),
  http.post(
    `${TAURI_ENDPOINT}/delete_skill_repo_token`,
    async ({ request }) => {
      const { host } = (await request.json()) as { host: string };
      return success(host);
    },
  ),
  http.post(`${TAURI_ENDPOINT}/get_session_usage_last_sync`, () =>
    success(null),
  ),

  http.post(`${TAURI_ENDPOINT}/restart_app`, () => success(true)),

  http.post(`${TAURI_ENDPOINT}/get_stream_check_config`, () =>
    success({ timeoutSecs: 8, maxRetries: 1, degradedThresholdMs: 6000 }),
  ),
  http.post(`${TAURI_ENDPOINT}/get_settings`, () => success(getSettings())),
  http.post(`${TAURI_ENDPOINT}/get_copilot_vscode_targets`, () => success([])),
  http.post(`${TAURI_ENDPOINT}/sync_copilot_vscode`, () => success(null)),
  http.post(`${TAURI_ENDPOINT}/get_copilot_vscode_sync_status`, () =>
    success({ pending: false, error: null }),
  ),

  http.post(`${TAURI_ENDPOINT}/check_env_conflicts`, () => success([])),

  http.post(`${TAURI_ENDPOINT}/save_settings`, async ({ request }) => {
    const { settings } = await withJson<{ settings: Settings }>(request);
    setSettings(settings);
    return success(true);
  }),

  http.post(
    `${TAURI_ENDPOINT}/set_app_config_dir_override`,
    async ({ request }) => {
      const { path } = await withJson<{ path: string | null }>(request);
      setAppConfigDirOverrideState(path ?? null);
      return success(true);
    },
  ),

  http.post(`${TAURI_ENDPOINT}/get_app_config_dir_override`, () =>
    success(getAppConfigDirOverride()),
  ),

  http.post(
    `${TAURI_ENDPOINT}/apply_claude_plugin_config`,
    async ({ request }) => {
      const { official } = await withJson<{ official: boolean }>(request);
      setSettings({ enableClaudePluginIntegration: !official });
      return success(true);
    },
  ),

  http.post(`${TAURI_ENDPOINT}/apply_claude_onboarding_skip`, () =>
    success(true),
  ),

  http.post(`${TAURI_ENDPOINT}/clear_claude_onboarding_skip`, () =>
    success(true),
  ),

  http.post(`${TAURI_ENDPOINT}/get_config_dir`, async ({ request }) => {
    const { app } = await withJson<{ app: AppId }>(request);
    return success(app === "claude" ? "/default/claude" : "/default/codex");
  }),

  http.post(`${TAURI_ENDPOINT}/is_portable_mode`, () => success(false)),

  http.post(`${TAURI_ENDPOINT}/pick_directory`, async ({ request }) => {
    const { defaultPath, default_path } = await withJson<{
      defaultPath?: string;
      default_path?: string;
    }>(request);
    const initial = defaultPath ?? default_path;
    return success(initial ? `${initial}/picked` : "/mock/selected-dir");
  }),

  http.post(`${TAURI_ENDPOINT}/open_file_dialog`, () =>
    success("/mock/import-settings.json"),
  ),

  http.post(
    `${TAURI_ENDPOINT}/import_config_from_file`,
    async ({ request }) => {
      const { filePath } = await withJson<{ filePath: string }>(request);
      if (!filePath) {
        return success({ success: false, message: "Missing file" });
      }
      setSettings({ language: "en" });
      return success({ success: true, backupId: "backup-123" });
    },
  ),

  http.post(`${TAURI_ENDPOINT}/export_config_to_file`, async ({ request }) => {
    const { filePath } = await withJson<{ filePath: string }>(request);
    if (!filePath) {
      return success({ success: false, message: "Invalid destination" });
    }
    return success({ success: true, filePath });
  }),

  http.post(`${TAURI_ENDPOINT}/save_file_dialog`, () =>
    success("/mock/export-settings.json"),
  ),

  // Sync current providers live (no-op success)
  http.post(`${TAURI_ENDPOINT}/sync_current_providers_live`, () =>
    success({ success: true }),
  ),

  http.post(`${TAURI_ENDPOINT}/get_pi_current_state`, () =>
    success({
      enabledProviderIds: [],
      defaultProviderId: null,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/get_omp_current_state`, () =>
    success({
      enabledProviderIds: [],
      defaultProviderId: null,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/get_stepcode_current_state`, () =>
    success({
      enabledProviderIds: [],
      defaultProviderId: null,
      defaultModel: null,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/set_stepcode_default_model`, () =>
    success(true),
  ),

  // Proxy status (for SettingsPage / ProxyPanel hooks)
  http.post(`${TAURI_ENDPOINT}/get_proxy_status`, () =>
    success({
      running: false,
      address: "127.0.0.1",
      port: 0,
      active_connections: 0,
      total_requests: 0,
      success_requests: 0,
      failed_requests: 0,
      success_rate: 0,
      uptime_seconds: 0,
      current_provider: null,
      current_provider_id: null,
      last_request_at: null,
      last_error: null,
      failover_count: 0,
      active_targets: [],
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/get_proxy_stack`, () =>
    success({ active: false, members: [] }),
  ),

  http.post(`${TAURI_ENDPOINT}/set_proxy_stack_member`, () => success(null)),

  http.post(`${TAURI_ENDPOINT}/set_proxy_stack_role_bindings`, () =>
    success(null),
  ),

  http.post(`${TAURI_ENDPOINT}/codex_forces_multi_agent_v2`, () =>
    success(false),
  ),

  http.post(`${TAURI_ENDPOINT}/restart_codex_app_server_daemon`, () =>
    success("restarted"),
  ),

  http.post(`${TAURI_ENDPOINT}/acknowledge_codex_stale_clients`, () =>
    success(null),
  ),

  http.post(`${TAURI_ENDPOINT}/get_proxy_takeover_status`, () =>
    success({
      claude: false,
      codex: false,
      gemini: false,
      grokbuild: false,
    }),
  ),

  // Failover / circuit breaker defaults
  http.post(`${TAURI_ENDPOINT}/get_auto_failover_enabled`, () =>
    success(false),
  ),
  http.post(`${TAURI_ENDPOINT}/get_failover_queue`, () => success([])),

  // 模式行：默认都在直连，直连那家就是当前供应商
  http.post(`${TAURI_ENDPOINT}/get_app_mode`, async ({ request }) => {
    const { appType } = await withJson<{ appType: AppId }>(request);
    return success({
      mode: "direct",
      attached: false,
      routeProviderId: null,
      directProviderId: getCurrentProviderId(appType) || null,
    });
  }),
  http.post(`${TAURI_ENDPOINT}/set_proxy_route`, () => success(null)),
  http.post(`${TAURI_ENDPOINT}/take_startup_attach_failures`, () =>
    success([]),
  ),
  http.post(`${TAURI_ENDPOINT}/take_tray_navigation`, () => success(null)),
  http.post(`${TAURI_ENDPOINT}/tray_app_page_seen`, () => success(null)),
  http.post(`${TAURI_ENDPOINT}/add_to_failover_queue`, () => success(true)),
  http.post(`${TAURI_ENDPOINT}/remove_from_failover_queue`, () =>
    success(true),
  ),
  http.post(`${TAURI_ENDPOINT}/platform_bundled_skills`, () =>
    success({
      platform_root: "/mock/platform",
      library_root: "/mock/.cc-switch/skills",
      installed_agents: [],
      global_claude_md_synced: true,
      skills: [],
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/platform_sync_global_claude_md`, () =>
    success(true),
  ),
  http.post(`${TAURI_ENDPOINT}/platform_install_bundled_skills`, () =>
    success({
      schema: 1,
      open: true,
      follow_catalog: true,
      catalog_ref: { repo: "", revision: "" },
      in_use_agents: [],
      library: [],
      projections: [],
      foreign: [],
      broken: [],
      duplicate: [],
      legacy_writers_stopped: [],
      reload: [],
    }),
  ),

  http.post(`${TAURI_ENDPOINT}/get_provider_health`, () =>
    success({
      provider_id: "mock-provider",
      app_type: "claude",
      is_healthy: true,
      consecutive_failures: 0,
      last_success_at: null,
      last_failure_at: null,
      last_error: null,
      updated_at: new Date().toISOString(),
    }),
  ),

  // 侧栏：今日花费、授权中心提醒；「应用」页：Claude Desktop 接入状态
  http.post(`${TAURI_ENDPOINT}/get_usage_summary`, () =>
    success({
      totalRequests: 0,
      totalCost: "0",
      totalInputTokens: 0,
      totalOutputTokens: 0,
      totalCacheCreationTokens: 0,
      totalCacheReadTokens: 0,
      successRate: 0,
      realTotalTokens: 0,
      cacheHitRate: 0,
    }),
  ),
  // 会话阅读页头部：没有导入过用量时不显示
  http.post(`${TAURI_ENDPOINT}/get_session_usage_summary`, () =>
    success({
      totalRequests: 0,
      totalCost: "0",
      totalInputTokens: 0,
      totalOutputTokens: 0,
      totalCacheCreationTokens: 0,
      totalCacheReadTokens: 0,
      successRate: 0,
      realTotalTokens: 0,
      cacheHitRate: 0,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/auth_get_status`, async ({ request }) => {
    const { authProvider } = await withJson<{ authProvider: string }>(request);
    return success({
      provider: authProvider,
      authenticated: false,
      default_account_id: null,
      accounts: [],
    });
  }),
  http.post(`${TAURI_ENDPOINT}/claude_account_submit_paste`, () =>
    success(null),
  ),
  http.post(`${TAURI_ENDPOINT}/get_claude_login_switch`, () =>
    success({
      active: true,
      blocked: null,
      live: null,
    }),
  ),
  // 应用页页头的「提示词：X ›」会读各应用的提示词列表
  http.post(`${TAURI_ENDPOINT}/get_prompts`, () => success({})),
  http.post(
    `${TAURI_ENDPOINT}/get_prompt_file_location`,
    async ({ request }) => {
      const { app } = await withJson<{ app: AppId }>(request);
      const file =
        app === "claude"
          ? "CLAUDE.md"
          : app === "gemini"
            ? "GEMINI.md"
            : app === "hermes"
              ? "SOUL.md"
              : "AGENTS.md";
      return success({
        path: `/home/test/.${app}/${file}`,
        displayPath: `~/.${app}/${file}`,
      });
    },
  ),
  http.post(`${TAURI_ENDPOINT}/open_prompt_folder`, () => success(true)),
  http.post(`${TAURI_ENDPOINT}/get_claude_desktop_status`, () =>
    success({
      supported: true,
      installed: false,
      configured: false,
      proxyRunning: false,
      staleRawModels: false,
      missingRouteMappings: false,
      gatewayTokenConfigured: false,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/get_agy_admin_gateway_path`, () =>
    success(null),
  ),

  http.post(`${TAURI_ENDPOINT}/get_agy_desktop_status`, () =>
    success({
      supported: true,
      installed: false,
      version: null,
      installPath: null,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/get_dsh_desktop_status`, () =>
    success({
      supported: true,
      installed: false,
      version: null,
      installPath: null,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/get_opencode_desktop_status`, () =>
    success({
      supported: true,
      installed: false,
      version: null,
      installPath: null,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/get_hermes_memory`, async ({ request }) => {
    const { kind } = await withJson<{ kind: string }>(request);
    return success(kind === "user" ? "user profile" : "agent notes");
  }),
  http.post(`${TAURI_ENDPOINT}/get_hermes_memory_limits`, () =>
    success({
      memory: 2200,
      user: 1375,
      memoryEnabled: true,
      userEnabled: true,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/get_custom_icons`, () =>
    success(listCustomIcons()),
  ),
  http.post(`${TAURI_ENDPOINT}/add_custom_icon`, async ({ request }) => {
    const { name, data } = await withJson<{ name: string; data: string }>(
      request,
    );
    return success(addCustomIcon(name, data));
  }),
  http.post(`${TAURI_ENDPOINT}/rename_custom_icon`, async ({ request }) => {
    const { id, name } = await withJson<{ id: string; name: string }>(request);
    return success(renameCustomIcon(id, name));
  }),
  http.post(`${TAURI_ENDPOINT}/delete_custom_icon`, async ({ request }) => {
    const { id } = await withJson<{ id: string }>(request);
    deleteCustomIcon(id);
    return success(null);
  }),

  // Read on mount by settings, provider and account components. Values are what
  // a fresh install with nothing signed in or configured returns.
  http.post(`${TAURI_ENDPOINT}/get_privacy_filter_config`, () =>
    success({ enabled: false, filterToolResults: false }),
  ),
  http.post(`${TAURI_ENDPOINT}/get_codex_session_compression`, () =>
    success(false),
  ),
  http.post(`${TAURI_ENDPOINT}/get_codex_sessions_disk_usage`, () =>
    success(0),
  ),
  http.post(`${TAURI_ENDPOINT}/get_global_proxy_url`, () => success(null)),
  http.post(
    `${TAURI_ENDPOINT}/get_proxy_config_for_app`,
    async ({ request }) => {
      const { appType } = await withJson<{ appType: string }>(request);
      // proxy_config column defaults (database/schema.rs)
      return success({
        appType,
        enabled: false,
        autoFailoverEnabled: false,
        maxRetries: 3,
        streamingFirstByteTimeout: 60,
        streamingIdleTimeout: 120,
        nonStreamingTimeout: 600,
        circuitFailureThreshold: 4,
        circuitSuccessThreshold: 2,
        circuitTimeoutSeconds: 60,
        circuitErrorRateThreshold: 0.6,
        circuitMinRequests: 10,
      });
    },
  ),
  http.post(`${TAURI_ENDPOINT}/get_hermes_model_config`, () => success(null)),
  http.post(`${TAURI_ENDPOINT}/get_openclaw_env`, () => success({})),
  http.post(`${TAURI_ENDPOINT}/get_current_omo_provider_id`, () => success("")),
  http.post(`${TAURI_ENDPOINT}/get_current_omo_slim_provider_id`, () =>
    success(""),
  ),
  http.post(`${TAURI_ENDPOINT}/get_claude_default_plan`, () => success(null)),
  http.post(`${TAURI_ENDPOINT}/dsh_account_status`, () =>
    success({
      signedIn: false,
      expired: false,
      issuer: null,
      grantFingerprint: null,
      profile: null,
      wallets: [],
      bonusWallets: [],
      usageUrl: null,
      topUpUrl: null,
      error: null,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/workbuddy_account_live_state`, () =>
    success({
      edition: "cn",
      installed: true,
      running: false,
      signedIn: false,
      recognized: false,
      imported: false,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/workbuddy_account_quota`, () =>
    success({
      snapshot: null,
      current: false,
      unavailable: "not_running",
      error: null,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/agy_account_last_quota`, () => success(null)),
  // 授权中心的 CodeBuddy 分区一打开就读本机登录状态：默认没装 / 没登录
  http.post(`${TAURI_ENDPOINT}/codebuddy_account_live`, () =>
    success({
      state: "none",
      account_id: null,
      label: null,
      domain: null,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/get_desktop_app_status`, () =>
    success({
      supported: false,
      installed: false,
      running: false,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/restart_desktop_app`, () => success(null)),
  // Step Code 官方账号（Step Plan）
  http.post(`${TAURI_ENDPOINT}/stepcode_account_live`, () =>
    success({
      status: "missing",
      accountId: null,
      login: null,
      profile: null,
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/stepcode_account_import_current`, () =>
    success({
      id: "stepcode-mock-account",
      provider: "stepcode_oauth",
      login: "step-user",
      avatar_url: null,
      authenticated_at: Math.floor(Date.now() / 1000),
      is_default: true,
      github_domain: "step_plan",
      requires_reauth: false,
      reauth_required: false,
      account_kind: "step_plan",
    }),
  ),
  http.post(`${TAURI_ENDPOINT}/stepcode_account_switch_provider`, () =>
    success("stepcode-mock-account"),
  ),
  http.post(`${TAURI_ENDPOINT}/stepcode_account_quota`, () =>
    success({
      tool: "stepcode",
      credentialStatus: "valid",
      credentialMessage: null,
      success: true,
      tiers: [],
      extraUsage: null,
      error: null,
      queriedAt: Date.now(),
    }),
  ),
];
