import { invoke } from "@tauri-apps/api/core";

export interface LightsailTunnelSpec {
  instance: string;
  region: string;
}

export interface LuluComponentSpec {
  id: string;
  label: string;
  ruleKeyPrefix: string;
  pathContains: string;
}

export interface EgressTargetConfig {
  id: string;
  name: string;
  kind: string;
  binaryPath: string;
  processName: string;
  isolatedHome?: string | null;
  disableQuic: boolean;
  stripApiEnv: boolean;
  luluComponents: LuluComponentSpec[];
}

export interface EgressProfile {
  id: string;
  name: string;
  proxyHost: string;
  proxyPort: number;
  expectedIp: string;
  requireLuluIsolation: boolean;
  lightsail?: LightsailTunnelSpec | null;
  targets: EgressTargetConfig[];
}

export interface LuluComponentAudit {
  id: string;
  label: string;
  status: string;
  isolated: boolean;
  hasProxyAllow: boolean;
  hasWildcardBlock: boolean;
  hasNonProxyAllow: boolean;
}

export interface EgressTargetStatus {
  config: EgressTargetConfig;
  binaryExists: boolean;
  processRunning: boolean;
  luluIsolated: boolean;
  components: LuluComponentAudit[];
}

export interface EgressProfileStatus {
  profile: EgressProfile;
  portListening: boolean;
  tunnelPid?: number | null;
  targets: EgressTargetStatus[];
}

export interface ClashOverlayStatus {
  clashDir: string;
  status: string;
  outputFile?: string | null;
  ruleCount?: number | null;
  message: string;
}

export type BrowserSplitPacDirective = "PROXY" | "SOCKS5";

export type BrowserSplitRoutingState =
  | "disabled"
  | "applied"
  | "drifted"
  | "profile_missing"
  | "unsupported_os";

export interface BrowserSplitRoutingConfig {
  enabled: boolean;
  egressProfileId: string;
  egressPacDirective: BrowserSplitPacDirective;
  fallbackProxy: string;
  bypassLocal: boolean;
  domains: string[];
  syncToClashOverlay: boolean;
  clashPolicyGroup: string | null;
}

export interface BrowserSplitRoutingStatus {
  config: BrowserSplitRoutingConfig;
  defaultDomains: string[];
  status: BrowserSplitRoutingState;
  managedPlistPath: string;
  expectedPacSha256: string | null;
  appliedPacSha256: string | null;
  domainCount: number;
  chromeRunning: boolean;
  message: string;
}

export interface BrowserSplitRoutingApplyResult {
  status: BrowserSplitRoutingStatus;
  domainCount: number;
  pacSha256: string;
  chromeRunning: boolean;
}

export interface BrowserSplitRoutingLaunchResult {
  pid: number;
  observedIp: string;
  domainCount: number;
  pacSha256: string;
}

export interface BrowserSplitRoutingVerifyResult {
  status: BrowserSplitRoutingStatus;
  egressIp: string | null;
  egressExpectedIp: string | null;
  egressMatched: boolean;
  fallbackReachable: boolean | null;
  policyMatchesExpected: boolean;
  message: string;
}

export interface NetworkGovernanceSnapshot {
  luluInstalled: boolean;
  luluReadable: boolean;
  profiles: EgressProfileStatus[];
  clashOverlay: ClashOverlayStatus;
  browserSplitRouting: BrowserSplitRoutingStatus;
}

export interface EgressIpCheckResult {
  profileId: string;
  observedIp?: string | null;
  expectedIp: string;
  matched: boolean;
  error?: string | null;
}

export interface EgressLaunchResult {
  profileId: string;
  targetId: string;
  observedIp: string;
  pid: number;
}

export interface ClashOverlayApplyResult {
  outputPath: string;
  ruleCount: number;
  reloaded: boolean;
  reloadMessage: string;
}

export const networkGovernanceApi = {
  async getSnapshot(): Promise<NetworkGovernanceSnapshot> {
    return await invoke("get_network_governance_snapshot");
  },

  async saveProfile(profile: EgressProfile): Promise<EgressProfile> {
    return await invoke("save_egress_profile", { profile });
  },

  async deleteProfile(profileId: string): Promise<void> {
    await invoke("delete_egress_profile", { profileId });
  },

  async verifyProfileIp(profileId: string): Promise<EgressIpCheckResult> {
    return await invoke("verify_egress_profile_ip", { profileId });
  },

  async launchTarget(
    profileId: string,
    targetId: string,
  ): Promise<EgressLaunchResult> {
    return await invoke("launch_egress_target", { profileId, targetId });
  },

  async toggleLightsailTunnel(
    profileId: string,
    start: boolean,
  ): Promise<number | null> {
    return await invoke("toggle_egress_lightsail_tunnel", {
      profileId,
      start,
    });
  },

  async applyClashOverlay(
    bootstrap: boolean,
    reload: boolean,
  ): Promise<ClashOverlayApplyResult> {
    return await invoke("apply_clash_overlay", { bootstrap, reload });
  },

  async saveBrowserSplitRouting(
    config: BrowserSplitRoutingConfig,
  ): Promise<BrowserSplitRoutingStatus> {
    return await invoke("save_browser_split_routing", { config });
  },

  async applyBrowserSplitRouting(): Promise<BrowserSplitRoutingApplyResult> {
    return await invoke("apply_browser_split_routing");
  },

  async clearBrowserSplitRouting(): Promise<BrowserSplitRoutingStatus> {
    return await invoke("clear_browser_split_routing");
  },

  async launchChromeWithSplitPac(): Promise<BrowserSplitRoutingLaunchResult> {
    return await invoke("launch_chrome_with_split_pac");
  },

  async verifyBrowserSplitRouting(): Promise<BrowserSplitRoutingVerifyResult> {
    return await invoke("verify_browser_split_routing");
  },
};
