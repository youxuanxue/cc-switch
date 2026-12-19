import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  CheckCircle2,
  Loader2,
  Play,
  Plus,
  RefreshCw,
  ShieldAlert,
  ShieldCheck,
  Square,
  Trash2,
} from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import {
  networkGovernanceApi,
  type EgressIpCheckResult,
  type EgressProfile,
  type EgressTargetConfig,
  type NetworkGovernanceSnapshot,
} from "@/lib/api/networkGovernance";
import { toast } from "@/lib/toast";

const DEFAULT_ANTIGRAVITY_TARGET: EgressTargetConfig = {
  id: "antigravity",
  name: "Antigravity",
  kind: "antigravity",
  binaryPath: "/Applications/Antigravity.app/Contents/MacOS/Antigravity",
  processName: "Antigravity",
  isolatedHome: null,
  disableQuic: false,
  stripApiEnv: false,
  luluComponents: [
    {
      id: "antigravity-app",
      label: "Antigravity.app",
      ruleKeyPrefix: "com.google.antigravity:",
      pathContains: "Antigravity.app/Contents/MacOS/Antigravity",
    },
    {
      id: "antigravity-helper",
      label: "Antigravity Helper",
      ruleKeyPrefix: "com.google.antigravity.helper:",
      pathContains: "Antigravity Helper",
    },
    {
      id: "antigravity-ls",
      label: "language_server",
      ruleKeyPrefix: "language_server:",
      pathContains: "Antigravity.app/Contents/Resources/bin/language_server",
    },
  ],
};

const DEFAULT_CHATGPT_TARGET: EgressTargetConfig = {
  id: "chatgpt",
  name: "ChatGPT",
  kind: "chatgpt",
  binaryPath: "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT",
  processName: "ChatGPT",
  isolatedHome: ".config/chatgpt0/codex",
  disableQuic: true,
  stripApiEnv: true,
  luluComponents: [
    {
      id: "chatgpt-app",
      label: "ChatGPT.app",
      ruleKeyPrefix: "com.openai.codex:",
      pathContains: "/Applications/ChatGPT.app",
    },
    {
      id: "chatgpt-helper",
      label: "Codex Helper (Aperitif)",
      ruleKeyPrefix: "com.openai.codex.helper:",
      pathContains: "Codex (Aperitif)",
    },
    {
      id: "chatgpt-codex-cli",
      label: "codex CLI",
      ruleKeyPrefix: "codex:",
      pathContains: "CodexCLI.app/Contents/MacOS/codex",
    },
    {
      id: "chatgpt-node-repl",
      label: "node_repl",
      ruleKeyPrefix: "node_repl:",
      pathContains: "cua_node/bin/node_repl",
    },
    {
      id: "chatgpt-skydive",
      label: "Skydive",
      ruleKeyPrefix: "com.openai.sky.dive:",
      pathContains: "Skydive.app/Contents/MacOS/Skydive",
    },
  ],
};

interface ProfileDraft {
  id: string;
  name: string;
  proxyHost: string;
  proxyPort: string;
  expectedIp: string;
  requireLuluIsolation: boolean;
  includeAntigravity: boolean;
  includeChatgpt: boolean;
  lightsailInstance: string;
  lightsailRegion: string;
}

const EMPTY_DRAFT: ProfileDraft = {
  id: "",
  name: "",
  proxyHost: "127.0.0.1",
  proxyPort: "1171",
  expectedIp: "",
  requireLuluIsolation: true,
  includeAntigravity: true,
  includeChatgpt: true,
  lightsailInstance: "",
  lightsailRegion: "",
};

export function NetworkGovernanceSection() {
  const { t } = useTranslation();
  const [snapshot, setSnapshot] = useState<NetworkGovernanceSnapshot | null>(
    null,
  );
  const [loading, setLoading] = useState(false);
  const [verifyingId, setVerifyingId] = useState<string | null>(null);
  const [ipChecks, setIpChecks] = useState<Record<string, EgressIpCheckResult>>(
    {},
  );
  const [launchingKey, setLaunchingKey] = useState<string | null>(null);
  const [togglingTunnelId, setTogglingTunnelId] = useState<string | null>(null);
  const [applyingClash, setApplyingClash] = useState(false);

  const [showAddForm, setShowAddForm] = useState(false);
  const [draft, setDraft] = useState<ProfileDraft>(EMPTY_DRAFT);
  const [savingProfile, setSavingProfile] = useState(false);

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      const data = await networkGovernanceApi.getSnapshot();
      setSnapshot(data);
    } catch (err) {
      toast.error(String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const handleVerifyIp = async (profileId: string) => {
    setVerifyingId(profileId);
    try {
      const res = await networkGovernanceApi.verifyProfileIp(profileId);
      setIpChecks((prev) => ({ ...prev, [profileId]: res }));
      if (res.matched) {
        toast.success(
          t("settings.networkGovernance.ipMatchedToast", {
            ip: res.observedIp ?? res.expectedIp,
          }),
        );
      } else {
        toast.error(
          res.error ?? t("settings.networkGovernance.ipMismatchFallback"),
        );
      }
    } catch (err) {
      toast.error(String(err));
    } finally {
      setVerifyingId(null);
    }
  };

  const handleLaunchTarget = async (profileId: string, targetId: string) => {
    const key = `${profileId}:${targetId}`;
    setLaunchingKey(key);
    try {
      const res = await networkGovernanceApi.launchTarget(profileId, targetId);
      toast.success(
        t("settings.networkGovernance.launchSuccess", {
          target: targetId,
          ip: res.observedIp,
          pid: res.pid,
        }),
      );
      void refresh();
    } catch (err) {
      toast.error(String(err));
    } finally {
      setLaunchingKey(null);
    }
  };

  const handleToggleTunnel = async (profileId: string, start: boolean) => {
    setTogglingTunnelId(profileId);
    try {
      await networkGovernanceApi.toggleLightsailTunnel(profileId, start);
      toast.success(
        start
          ? t("settings.networkGovernance.tunnelStarted")
          : t("settings.networkGovernance.tunnelStopped"),
      );
      void refresh();
    } catch (err) {
      toast.error(String(err));
    } finally {
      setTogglingTunnelId(null);
    }
  };

  const handleDeleteProfile = async (profileId: string) => {
    try {
      await networkGovernanceApi.deleteProfile(profileId);
      toast.success(t("settings.networkGovernance.profileDeleted"));
      void refresh();
    } catch (err) {
      toast.error(String(err));
    }
  };

  const handleSaveDraft = async () => {
    const port = Number.parseInt(draft.proxyPort, 10);
    if (
      !draft.name.trim() ||
      !draft.proxyHost.trim() ||
      Number.isNaN(port) ||
      port <= 0 ||
      port > 65535 ||
      !draft.expectedIp.trim()
    ) {
      toast.error(t("settings.networkGovernance.invalidProfileFields"));
      return;
    }

    const targets: EgressTargetConfig[] = [];
    if (draft.includeAntigravity) targets.push(DEFAULT_ANTIGRAVITY_TARGET);
    if (draft.includeChatgpt) targets.push(DEFAULT_CHATGPT_TARGET);

    const slug = draft.name
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9-]+/g, "-")
      .replace(/^-+|-+$/g, "");
    const profileId = draft.id.trim() || slug || `profile-${Date.now()}`;

    const profile: EgressProfile = {
      id: profileId,
      name: draft.name.trim(),
      proxyHost: draft.proxyHost.trim(),
      proxyPort: port,
      expectedIp: draft.expectedIp.trim(),
      requireLuluIsolation: draft.requireLuluIsolation,
      lightsail:
        draft.lightsailInstance.trim() && draft.lightsailRegion.trim()
          ? {
              instance: draft.lightsailInstance.trim(),
              region: draft.lightsailRegion.trim(),
            }
          : null,
      targets,
    };

    setSavingProfile(true);
    try {
      await networkGovernanceApi.saveProfile(profile);
      setShowAddForm(false);
      setDraft(EMPTY_DRAFT);
      toast.success(t("settings.networkGovernance.profileSaved"));
      void refresh();
    } catch (err) {
      toast.error(String(err));
    } finally {
      setSavingProfile(false);
    }
  };

  const handleApplyClashOverlay = async () => {
    setApplyingClash(true);
    try {
      const res = await networkGovernanceApi.applyClashOverlay(false, true);
      toast.success(
        t("settings.networkGovernance.clashApplied", {
          count: res.ruleCount,
          status: res.reloadMessage,
        }),
      );
      void refresh();
    } catch (err) {
      toast.error(String(err));
    } finally {
      setApplyingClash(false);
    }
  };

  const clash = snapshot?.clashOverlay;

  return (
    <div className="space-y-6">
      {/* 1. Fixed Egress & LuLu Firewall Isolation */}
      <div className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h4 className="text-sm font-medium">
              {t("settings.networkGovernance.egressTitle")}
            </h4>
            <p className="text-xs text-muted-foreground">
              {t("settings.networkGovernance.egressHint")}
            </p>
          </div>
          <div className="flex items-center gap-1.5">
            {snapshot && (
              <Badge
                variant={snapshot.luluReadable ? "outline" : "destructive"}
                className="text-[11px]"
              >
                {snapshot.luluReadable
                  ? t("settings.networkGovernance.luluReady")
                  : t("settings.networkGovernance.luluUnavailable")}
              </Badge>
            )}
            <Button
              size="sm"
              variant="outline"
              onClick={() => setShowAddForm((prev) => !prev)}
            >
              <Plus className="mr-1.5 h-3.5 w-3.5" />
              {t("settings.networkGovernance.addProfile")}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={loading}
              onClick={() => void refresh()}
            >
              <RefreshCw
                className={`h-3.5 w-3.5 ${loading ? "animate-spin" : ""}`}
              />
            </Button>
          </div>
        </div>

        {showAddForm && (
          <div className="space-y-3 rounded-lg border border-border/80 bg-muted/20 p-3">
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <Input
                placeholder={t("settings.networkGovernance.profileName")}
                value={draft.name}
                onChange={(e) =>
                  setDraft((d) => ({ ...d, name: e.target.value }))
                }
              />
              <Input
                placeholder={t("settings.networkGovernance.expectedIp")}
                value={draft.expectedIp}
                onChange={(e) =>
                  setDraft((d) => ({ ...d, expectedIp: e.target.value }))
                }
              />
              <Input
                placeholder={t("settings.networkGovernance.proxyHost")}
                value={draft.proxyHost}
                onChange={(e) =>
                  setDraft((d) => ({ ...d, proxyHost: e.target.value }))
                }
              />
              <Input
                placeholder={t("settings.networkGovernance.proxyPort")}
                value={draft.proxyPort}
                onChange={(e) =>
                  setDraft((d) => ({ ...d, proxyPort: e.target.value }))
                }
              />
              <Input
                placeholder={t("settings.networkGovernance.lightsailInstance")}
                value={draft.lightsailInstance}
                onChange={(e) =>
                  setDraft((d) => ({ ...d, lightsailInstance: e.target.value }))
                }
              />
              <Input
                placeholder={t("settings.networkGovernance.lightsailRegion")}
                value={draft.lightsailRegion}
                onChange={(e) =>
                  setDraft((d) => ({ ...d, lightsailRegion: e.target.value }))
                }
              />
            </div>

            <div className="flex flex-wrap items-center gap-4 text-xs">
              <label className="flex cursor-pointer items-center gap-1.5">
                <Checkbox
                  checked={draft.requireLuluIsolation}
                  onCheckedChange={(v) =>
                    setDraft((d) => ({
                      ...d,
                      requireLuluIsolation: Boolean(v),
                    }))
                  }
                />
                <span>{t("settings.networkGovernance.requireLulu")}</span>
              </label>
              <label className="flex cursor-pointer items-center gap-1.5">
                <Checkbox
                  checked={draft.includeAntigravity}
                  onCheckedChange={(v) =>
                    setDraft((d) => ({ ...d, includeAntigravity: Boolean(v) }))
                  }
                />
                <span>Antigravity (3 LuLu)</span>
              </label>
              <label className="flex cursor-pointer items-center gap-1.5">
                <Checkbox
                  checked={draft.includeChatgpt}
                  onCheckedChange={(v) =>
                    setDraft((d) => ({ ...d, includeChatgpt: Boolean(v) }))
                  }
                />
                <span>ChatGPT (5 LuLu)</span>
              </label>
            </div>

            <div className="flex justify-end gap-2">
              <Button
                size="sm"
                variant="ghost"
                onClick={() => setShowAddForm(false)}
              >
                {t("common.cancel")}
              </Button>
              <Button
                size="sm"
                disabled={savingProfile}
                onClick={() => void handleSaveDraft()}
              >
                {savingProfile && (
                  <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                )}
                {t("common.save")}
              </Button>
            </div>
          </div>
        )}

        {snapshot && snapshot.profiles.length === 0 ? (
          <div className="rounded-lg border border-dashed border-border p-4 text-xs text-muted-foreground">
            {t("settings.networkGovernance.noProfiles")}
          </div>
        ) : (
          <div className="space-y-3">
            {snapshot?.profiles.map((ps) => {
              const p = ps.profile;
              const check = ipChecks[p.id];
              const isVerifying = verifyingId === p.id;
              const isToggling = togglingTunnelId === p.id;

              return (
                <div
                  key={p.id}
                  className="space-y-3 rounded-lg border border-border/80 p-3"
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-sm font-medium">{p.name}</span>
                      <Badge
                        variant="outline"
                        className="font-mono text-[11px]"
                      >
                        socks5://{p.proxyHost}:{p.proxyPort}
                      </Badge>
                      <Badge
                        variant={ps.portListening ? "secondary" : "destructive"}
                        className="text-[11px]"
                      >
                        {ps.portListening
                          ? t("settings.networkGovernance.portUp")
                          : t("settings.networkGovernance.portDown")}
                      </Badge>
                      <Badge
                        variant="outline"
                        className="font-mono text-[11px]"
                      >
                        {t("settings.networkGovernance.expectIpLabel", {
                          ip: p.expectedIp,
                        })}
                      </Badge>
                      {check && (
                        <Badge
                          variant={check.matched ? "secondary" : "destructive"}
                          className="font-mono text-[11px]"
                        >
                          {check.matched
                            ? `OK: ${check.observedIp ?? p.expectedIp}`
                            : (check.observedIp ?? "FAIL")}
                        </Badge>
                      )}
                    </div>

                    <div className="flex flex-wrap items-center gap-1.5">
                      {p.lightsail && (
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={isToggling}
                          onClick={() =>
                            void handleToggleTunnel(p.id, !ps.tunnelPid)
                          }
                        >
                          {isToggling ? (
                            <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                          ) : ps.tunnelPid ? (
                            <Square className="mr-1.5 h-3.5 w-3.5" />
                          ) : (
                            <Play className="mr-1.5 h-3.5 w-3.5" />
                          )}
                          {ps.tunnelPid
                            ? t("settings.networkGovernance.stopTunnel")
                            : t("settings.networkGovernance.startTunnel")}
                        </Button>
                      )}
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={isVerifying}
                        onClick={() => void handleVerifyIp(p.id)}
                      >
                        {isVerifying ? (
                          <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                        ) : (
                          <CheckCircle2 className="mr-1.5 h-3.5 w-3.5" />
                        )}
                        {t("settings.networkGovernance.verifyIp")}
                      </Button>
                      <Button
                        size="icon"
                        variant="ghost"
                        className="h-7 w-7 text-muted-foreground hover:text-destructive"
                        aria-label={t(
                          "settings.networkGovernance.deleteProfile",
                        )}
                        onClick={() => void handleDeleteProfile(p.id)}
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </Button>
                    </div>
                  </div>

                  {/* Targets inside this profile */}
                  <div className="divide-y rounded-md border border-border/60">
                    {ps.targets.map((ts) => {
                      const tCfg = ts.config;
                      const launchKey = `${p.id}:${tCfg.id}`;
                      const isLaunching = launchingKey === launchKey;
                      return (
                        <div
                          key={tCfg.id}
                          className="flex flex-col gap-2 px-3 py-2.5 sm:flex-row sm:items-center sm:justify-between"
                        >
                          <div className="space-y-1">
                            <div className="flex flex-wrap items-center gap-2">
                              <span className="text-xs font-medium">
                                {tCfg.name}
                              </span>
                              {p.requireLuluIsolation && (
                                <Badge
                                  variant={
                                    ts.luluIsolated ? "outline" : "destructive"
                                  }
                                  className="gap-1 text-[11px]"
                                >
                                  {ts.luluIsolated ? (
                                    <ShieldCheck className="h-3 w-3" />
                                  ) : (
                                    <ShieldAlert className="h-3 w-3" />
                                  )}
                                  {ts.luluIsolated
                                    ? t("settings.networkGovernance.luluOk")
                                    : t(
                                        "settings.networkGovernance.luluBlocked",
                                      )}
                                </Badge>
                              )}
                              {ts.processRunning && (
                                <Badge
                                  variant="secondary"
                                  className="text-[11px]"
                                >
                                  {t("settings.networkGovernance.running")}
                                </Badge>
                              )}
                            </div>

                            {ts.components.length > 0 && (
                              <div className="flex flex-wrap gap-1">
                                {ts.components.map((comp) => (
                                  <Badge
                                    key={comp.id}
                                    variant={
                                      comp.isolated
                                        ? "secondary"
                                        : "destructive"
                                    }
                                    className="text-[10px] font-normal"
                                    title={comp.status}
                                  >
                                    {comp.label}: {comp.status}
                                  </Badge>
                                ))}
                              </div>
                            )}
                          </div>

                          <Button
                            size="sm"
                            disabled={
                              isLaunching ||
                              !ts.binaryExists ||
                              ts.processRunning ||
                              (p.requireLuluIsolation && !ts.luluIsolated)
                            }
                            onClick={() =>
                              void handleLaunchTarget(p.id, tCfg.id)
                            }
                          >
                            {isLaunching ? (
                              <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                            ) : (
                              <Play className="mr-1.5 h-3.5 w-3.5" />
                            )}
                            {t("settings.networkGovernance.verifyAndLaunch")}
                          </Button>
                        </div>
                      );
                    })}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* 2. Clash Overlay Merge & Reload */}
      <div className="space-y-3 border-t border-border pt-5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h4 className="text-sm font-medium">
              {t("settings.networkGovernance.clashTitle")}
            </h4>
            <p className="text-xs text-muted-foreground">
              {t("settings.networkGovernance.clashHint")}
            </p>
          </div>
          <Button
            size="sm"
            variant="outline"
            disabled={
              applyingClash ||
              !clash ||
              clash.status === "missing_files" ||
              clash.status === "broken_symlink"
            }
            onClick={() => void handleApplyClashOverlay()}
          >
            {applyingClash && (
              <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
            )}
            {t("settings.networkGovernance.clashApplyButton")}
          </Button>
        </div>

        {clash && (
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border/80 px-3 py-2 text-xs">
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-mono text-muted-foreground">
                {clash.clashDir}
              </span>
              <Badge
                variant={
                  clash.status === "synced"
                    ? "secondary"
                    : clash.status === "drifted"
                      ? "outline"
                      : "destructive"
                }
                className="text-[11px]"
              >
                {clash.status}
              </Badge>
              {clash.outputFile && clash.ruleCount != null && (
                <span className="text-muted-foreground">
                  {clash.outputFile} ({clash.ruleCount})
                </span>
              )}
            </div>
            <span className="text-muted-foreground">{clash.message}</span>
          </div>
        )}
      </div>
    </div>
  );
}
