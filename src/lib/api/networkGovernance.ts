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

export interface NetworkGovernanceSnapshot {
  luluInstalled: boolean;
  luluReadable: boolean;
  profiles: EgressProfileStatus[];
  clashOverlay: ClashOverlayStatus;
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
};
