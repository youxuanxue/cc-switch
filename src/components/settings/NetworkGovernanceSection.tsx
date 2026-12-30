import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  CheckCircle2,
  Globe,
  Loader2,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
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
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import {
  networkGovernanceApi,
  type BrowserSplitPacDirective,
  type BrowserSplitRoutingConfig,
  type BrowserSplitRoutingState,
  type BrowserSplitRoutingVerifyResult,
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
  ],
};

const DEFAULT_GOOGLE_SPLIT_DOMAINS: string[] = [
  "google.com",
  "googleapis.com",
  "gstatic.com",
  "googleusercontent.com",
  "googlevideo.com",
  "ggpht.com",
  "gvt1.com",
  "gvt2.com",
  "g.co",
  "goo.gl",
  "youtu.be",
  "youtube.com",
  "ytimg.com",
  "gmail.com",
  "googlemail.com",
  "recaptcha.net",
  "withgoogle.com",
  "deepmind.com",
  "deepmind.google",
  "ai.google.dev",
  "google.dev",
  "pki.goog",
  "goog",
  "google",
  "chromium.org",
  "android.com",
  "firebaseapp.com",
  "appspot.com",
  "gcr.io",
  "pkg.dev",
];

interface BrowserSplitDraft {
  enabled: boolean;
  egressProfileId: string;
  egressPacDirective: BrowserSplitPacDirective;
  fallbackProxy: string;
  bypassLocal: boolean;
  domainsText: string;
  syncToClashOverlay: boolean;
  clashPolicyGroup: string;
}

const DEFAULT_BROWSER_SPLIT_DRAFT: BrowserSplitDraft = {
  enabled: false,
  egressProfileId: "",
  egressPacDirective: "PROXY",
  fallbackProxy: "PROXY 127.0.0.1:7890; DIRECT",
  bypassLocal: true,
  domainsText: DEFAULT_GOOGLE_SPLIT_DOMAINS.join("\n"),
  syncToClashOverlay: false,
  clashPolicyGroup: "",
};

function configToSplitDraft(
  cfg: BrowserSplitRoutingConfig,
  fallbackProfileId: string,
): BrowserSplitDraft {
  return {
    enabled: cfg.enabled,
    egressProfileId: cfg.egressProfileId || fallbackProfileId,
    egressPacDirective: cfg.egressPacDirective,
    fallbackProxy: cfg.fallbackProxy || "PROXY 127.0.0.1:7890; DIRECT",
    bypassLocal: cfg.bypassLocal,
    domainsText: (cfg.domains.length > 0
      ? cfg.domains
      : DEFAULT_GOOGLE_SPLIT_DOMAINS
    ).join("\n"),
    syncToClashOverlay: cfg.syncToClashOverlay,
    clashPolicyGroup: cfg.clashPolicyGroup ?? "",
  };
}

function parseDomainsText(raw: string): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim().toLowerCase();
    if (!trimmed || trimmed.startsWith("#") || seen.has(trimmed)) continue;
    seen.add(trimmed);
    result.push(trimmed);
  }
  return result;
}

function browserSplitStatusBadgeVariant(
  status: BrowserSplitRoutingState,
): "secondary" | "outline" | "destructive" {
  switch (status) {
    case "applied":
      return "secondary";
    case "drifted":
    case "disabled":
      return "outline";
    case "profile_missing":
    case "unsupported_os":
      return "destructive";
  }
}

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

  const [splitDraft, setSplitDraft] = useState<BrowserSplitDraft>(
    DEFAULT_BROWSER_SPLIT_DRAFT,
  );
  const [splitDirty, setSplitDirty] = useState(false);
  const [savingSplit, setSavingSplit] = useState(false);
  const [applyingSplit, setApplyingSplit] = useState(false);
  const [clearingSplit, setClearingSplit] = useState(false);
  const [launchingChrome, setLaunchingChrome] = useState(false);
  const [verifyingSplit, setVerifyingSplit] = useState(false);
  const [splitVerifyResult, setSplitVerifyResult] =
    useState<BrowserSplitRoutingVerifyResult | null>(null);

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      const data = await networkGovernanceApi.getSnapshot();
      setSnapshot(data);
      if (data.browserSplitRouting) {
        setSplitDirty((dirty) => {
          if (!dirty) {
            const firstProfileId = data.profiles[0]?.profile.id ?? "";
            setSplitDraft(
              configToSplitDraft(
                data.browserSplitRouting.config,
                firstProfileId,
              ),
            );
          }
          return dirty;
        });
      }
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

  const buildSplitConfig = (): BrowserSplitRoutingConfig | null => {
    if (!splitDraft.egressProfileId.trim()) {
      toast.error(
        t("settings.networkGovernance.browserSplitMissingProfileError"),
      );
      return null;
    }
    const domains = parseDomainsText(splitDraft.domainsText);
    const group = splitDraft.clashPolicyGroup.trim();
    return {
      enabled: splitDraft.enabled,
      egressProfileId: splitDraft.egressProfileId.trim(),
      egressPacDirective: splitDraft.egressPacDirective,
      fallbackProxy: splitDraft.fallbackProxy.trim() || "DIRECT",
      bypassLocal: splitDraft.bypassLocal,
      domains,
      syncToClashOverlay: splitDraft.syncToClashOverlay,
      clashPolicyGroup: group ? group : null,
    };
  };

  const handleSaveBrowserSplit = async (): Promise<boolean> => {
    const config = buildSplitConfig();
    if (!config) return false;
    setSavingSplit(true);
    try {
      const status = await networkGovernanceApi.saveBrowserSplitRouting(config);
      setSplitDraft(
        configToSplitDraft(
          status.config,
          snapshot?.profiles[0]?.profile.id ?? "",
        ),
      );
      setSplitDirty(false);
      toast.success(t("settings.networkGovernance.browserSplitSavedToast"));
      void refresh();
      return true;
    } catch (err) {
      toast.error(String(err));
      return false;
    } finally {
      setSavingSplit(false);
    }
  };

  const handleApplyBrowserSplit = async () => {
    if (splitDirty) {
      const saved = await handleSaveBrowserSplit();
      if (!saved) return;
    }
    setApplyingSplit(true);
    try {
      const res = await networkGovernanceApi.applyBrowserSplitRouting();
      setSplitDraft(
        configToSplitDraft(
          res.status.config,
          snapshot?.profiles[0]?.profile.id ?? "",
        ),
      );
      setSplitDirty(false);
      toast.success(
        t("settings.networkGovernance.browserSplitAppliedToast", {
          count: res.domainCount,
        }),
      );
      void refresh();
    } catch (err) {
      toast.error(String(err));
    } finally {
      setApplyingSplit(false);
    }
  };

  const handleClearBrowserSplit = async () => {
    setClearingSplit(true);
    try {
      const status = await networkGovernanceApi.clearBrowserSplitRouting();
      setSplitDraft(
        configToSplitDraft(
          status.config,
          snapshot?.profiles[0]?.profile.id ?? "",
        ),
      );
      setSplitDirty(false);
      setSplitVerifyResult(null);
      toast.success(t("settings.networkGovernance.browserSplitClearedToast"));
      void refresh();
    } catch (err) {
      toast.error(String(err));
    } finally {
      setClearingSplit(false);
    }
  };

  const handleLaunchChromeSplit = async () => {
    if (splitDirty) {
      const saved = await handleSaveBrowserSplit();
      if (!saved) return;
    }
    setLaunchingChrome(true);
    try {
      const res = await networkGovernanceApi.launchChromeWithSplitPac();
      toast.success(
        t("settings.networkGovernance.browserSplitLaunchedToast", {
          ip: res.observedIp,
          pid: res.pid,
          count: res.domainCount,
        }),
      );
      void refresh();
    } catch (err) {
      toast.error(String(err));
    } finally {
      setLaunchingChrome(false);
    }
  };

  const handleVerifyBrowserSplit = async () => {
    setVerifyingSplit(true);
    try {
      const res = await networkGovernanceApi.verifyBrowserSplitRouting();
      setSplitVerifyResult(res);
      if (res.egressMatched && res.policyMatchesExpected) {
        toast.success(
          t("settings.networkGovernance.browserSplitVerifyOkToast", {
            ip: res.egressIp ?? res.egressExpectedIp ?? "",
          }),
        );
      } else {
        toast.error(
          res.message ||
            t("settings.networkGovernance.browserSplitVerifyFailToast"),
        );
      }
      void refresh();
    } catch (err) {
      toast.error(String(err));
    } finally {
      setVerifyingSplit(false);
    }
  };

  const clash = snapshot?.clashOverlay;
  const browserSplit = snapshot?.browserSplitRouting;
  const splitDomainCount = parseDomainsText(splitDraft.domainsText).length;
  const splitBusy =
    savingSplit ||
    applyingSplit ||
    clearingSplit ||
    launchingChrome ||
    verifyingSplit;
  const browserSplitUnsupported = browserSplit?.status === "unsupported_os";

  const renderBrowserSplitStatusLabel = (status: BrowserSplitRoutingState) => {
    switch (status) {
      case "applied":
        return t("settings.networkGovernance.browserSplitStatusApplied");
      case "drifted":
        return t("settings.networkGovernance.browserSplitStatusDrifted");
      case "disabled":
        return t("settings.networkGovernance.browserSplitStatusDisabled");
      case "profile_missing":
        return t("settings.networkGovernance.browserSplitStatusProfileMissing");
      case "unsupported_os":
        return t("settings.networkGovernance.browserSplitStatusUnsupportedOs");
    }
  };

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

      {/* 3. Chrome Native Split Routing (PAC) */}
      <div className="space-y-3 border-t border-border pt-5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h4 className="flex items-center gap-1.5 text-sm font-medium">
              <Globe className="h-4 w-4 text-muted-foreground" />
              {t("settings.networkGovernance.browserSplitTitle")}
            </h4>
            <p className="text-xs text-muted-foreground">
              {t("settings.networkGovernance.browserSplitHint")}
            </p>
          </div>
          {browserSplit && (
            <Badge
              variant={browserSplitStatusBadgeVariant(browserSplit.status)}
              className="text-[11px]"
            >
              {renderBrowserSplitStatusLabel(browserSplit.status)}
            </Badge>
          )}
        </div>

        {browserSplit && (
          <div className="space-y-1.5 rounded-lg border border-border/80 px-3 py-2 text-xs">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="font-mono text-muted-foreground">
                {browserSplit.managedPlistPath}
              </span>
              <span className="text-muted-foreground">
                {browserSplit.message}
              </span>
            </div>
            {browserSplit.chromeRunning && (
              <p className="text-amber-600 dark:text-amber-400">
                {t("settings.networkGovernance.browserSplitChromeRunningHint")}
              </p>
            )}
          </div>
        )}

        <div className="space-y-3 rounded-lg border border-border/80 p-3">
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <div className="space-y-1">
              <label
                htmlFor="browser-split-profile"
                className="text-xs font-medium text-muted-foreground"
              >
                {t("settings.networkGovernance.browserSplitProfileLabel")}
              </label>
              <Select
                value={splitDraft.egressProfileId}
                onValueChange={(value) => {
                  setSplitDraft((d) => ({ ...d, egressProfileId: value }));
                  setSplitDirty(true);
                }}
              >
                <SelectTrigger id="browser-split-profile">
                  <SelectValue
                    placeholder={t(
                      "settings.networkGovernance.browserSplitProfilePlaceholder",
                    )}
                  />
                </SelectTrigger>
                <SelectContent>
                  {snapshot?.profiles.map((ps) => (
                    <SelectItem key={ps.profile.id} value={ps.profile.id}>
                      {ps.profile.name} ({ps.profile.proxyHost}:
                      {ps.profile.proxyPort})
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>

            <div className="space-y-1">
              <label
                htmlFor="browser-split-directive"
                className="text-xs font-medium text-muted-foreground"
              >
                {t("settings.networkGovernance.browserSplitDirectiveLabel")}
              </label>
              <Select
                value={splitDraft.egressPacDirective}
                onValueChange={(value) => {
                  setSplitDraft((d) => ({
                    ...d,
                    egressPacDirective: value as BrowserSplitPacDirective,
                  }));
                  setSplitDirty(true);
                }}
              >
                <SelectTrigger id="browser-split-directive">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="PROXY">
                    {t("settings.networkGovernance.browserSplitDirectiveProxy")}
                  </SelectItem>
                  <SelectItem value="SOCKS5">
                    {t(
                      "settings.networkGovernance.browserSplitDirectiveSocks5",
                    )}
                  </SelectItem>
                </SelectContent>
              </Select>
            </div>
          </div>

          <div className="space-y-1">
            <label
              htmlFor="browser-split-fallback"
              className="text-xs font-medium text-muted-foreground"
            >
              {t("settings.networkGovernance.browserSplitFallbackLabel")}
            </label>
            <Input
              id="browser-split-fallback"
              className="font-mono text-xs"
              placeholder={t(
                "settings.networkGovernance.browserSplitFallbackPlaceholder",
              )}
              value={splitDraft.fallbackProxy}
              onChange={(e) => {
                setSplitDraft((d) => ({ ...d, fallbackProxy: e.target.value }));
                setSplitDirty(true);
              }}
            />
          </div>

          <div className="flex flex-wrap items-center gap-4 text-xs">
            <label className="flex cursor-pointer items-center gap-1.5">
              <Checkbox
                checked={splitDraft.bypassLocal}
                onCheckedChange={(v) => {
                  setSplitDraft((d) => ({ ...d, bypassLocal: Boolean(v) }));
                  setSplitDirty(true);
                }}
              />
              <span>
                {t("settings.networkGovernance.browserSplitBypassLocal")}
              </span>
            </label>

            <label className="flex cursor-pointer items-center gap-1.5">
              <Checkbox
                checked={splitDraft.syncToClashOverlay}
                onCheckedChange={(v) => {
                  setSplitDraft((d) => ({
                    ...d,
                    syncToClashOverlay: Boolean(v),
                  }));
                  setSplitDirty(true);
                }}
              />
              <span>
                {t("settings.networkGovernance.browserSplitSyncClash")}
              </span>
            </label>
          </div>

          {splitDraft.syncToClashOverlay && (
            <Input
              className="font-mono text-xs"
              placeholder={t(
                "settings.networkGovernance.browserSplitClashGroupPlaceholder",
              )}
              value={splitDraft.clashPolicyGroup}
              onChange={(e) => {
                setSplitDraft((d) => ({
                  ...d,
                  clashPolicyGroup: e.target.value,
                }));
                setSplitDirty(true);
              }}
            />
          )}

          <div className="space-y-1.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <label
                htmlFor="browser-split-domains"
                className="text-xs font-medium text-muted-foreground"
              >
                {t("settings.networkGovernance.browserSplitDomainsLabel")}{" "}
                <span className="font-mono text-[11px]">
                  (
                  {t("settings.networkGovernance.browserSplitDomainsCount", {
                    count: splitDomainCount,
                  })}
                  )
                </span>
              </label>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="h-7 px-2 text-xs"
                onClick={() => {
                  setSplitDraft((d) => ({
                    ...d,
                    domainsText: DEFAULT_GOOGLE_SPLIT_DOMAINS.join("\n"),
                  }));
                  setSplitDirty(true);
                }}
              >
                <RotateCcw className="mr-1 h-3 w-3" />
                {t("settings.networkGovernance.browserSplitResetDefaults")}
              </Button>
            </div>
            <Textarea
              id="browser-split-domains"
              rows={5}
              className="font-mono text-xs"
              value={splitDraft.domainsText}
              onChange={(e) => {
                setSplitDraft((d) => ({ ...d, domainsText: e.target.value }));
                setSplitDirty(true);
              }}
            />
          </div>

          <div className="space-y-2 pt-1">
            <div className="flex flex-wrap items-center gap-2">
              <Button
                size="sm"
                variant="outline"
                disabled={splitBusy || !splitDraft.egressProfileId}
                onClick={() => void handleSaveBrowserSplit()}
              >
                {savingSplit ? (
                  <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Save className="mr-1.5 h-3.5 w-3.5" />
                )}
                {t("settings.networkGovernance.browserSplitSave")}
              </Button>

              <Button
                size="sm"
                disabled={
                  splitBusy ||
                  browserSplitUnsupported ||
                  !splitDraft.egressProfileId
                }
                onClick={() => void handleApplyBrowserSplit()}
              >
                {applyingSplit ? (
                  <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                ) : (
                  <ShieldCheck className="mr-1.5 h-3.5 w-3.5" />
                )}
                {t("settings.networkGovernance.browserSplitApply")}
              </Button>

              <Button
                size="sm"
                variant="outline"
                disabled={splitBusy || browserSplitUnsupported}
                onClick={() => void handleClearBrowserSplit()}
              >
                {clearingSplit ? (
                  <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Trash2 className="mr-1.5 h-3.5 w-3.5" />
                )}
                {t("settings.networkGovernance.browserSplitClear")}
              </Button>

              <Button
                size="sm"
                variant="outline"
                disabled={
                  splitBusy ||
                  browserSplitUnsupported ||
                  !splitDraft.egressProfileId
                }
                onClick={() => void handleLaunchChromeSplit()}
              >
                {launchingChrome ? (
                  <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Play className="mr-1.5 h-3.5 w-3.5" />
                )}
                {t("settings.networkGovernance.browserSplitLaunchNoSudo")}
              </Button>

              <Button
                size="sm"
                variant="outline"
                disabled={splitBusy || !splitDraft.egressProfileId}
                onClick={() => void handleVerifyBrowserSplit()}
              >
                {verifyingSplit ? (
                  <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                ) : (
                  <CheckCircle2 className="mr-1.5 h-3.5 w-3.5" />
                )}
                {t("settings.networkGovernance.browserSplitVerify")}
              </Button>
            </div>

            <div className="space-y-0.5 text-[11px] text-muted-foreground">
              <p>{t("settings.networkGovernance.browserSplitApplyNote")}</p>
              <p>{t("settings.networkGovernance.browserSplitLaunchNote")}</p>
            </div>
          </div>

          {splitVerifyResult && (
            <div className="space-y-1.5 rounded-md border border-border/60 bg-muted/20 px-3 py-2 text-xs">
              <div className="flex flex-wrap items-center gap-1.5">
                <Badge
                  variant={
                    splitVerifyResult.egressMatched
                      ? "secondary"
                      : "destructive"
                  }
                  className="font-mono text-[11px]"
                >
                  {splitVerifyResult.egressMatched
                    ? t(
                        "settings.networkGovernance.browserSplitVerifyEgressOk",
                        {
                          ip:
                            splitVerifyResult.egressIp ??
                            splitVerifyResult.egressExpectedIp ??
                            "",
                        },
                      )
                    : t(
                        "settings.networkGovernance.browserSplitVerifyEgressFail",
                      )}
                </Badge>
                <Badge
                  variant={
                    splitVerifyResult.policyMatchesExpected
                      ? "secondary"
                      : "outline"
                  }
                  className="text-[11px]"
                >
                  {splitVerifyResult.policyMatchesExpected
                    ? t("settings.networkGovernance.browserSplitVerifyPolicyOk")
                    : t(
                        "settings.networkGovernance.browserSplitVerifyPolicyDrift",
                      )}
                </Badge>
                <Badge
                  variant={
                    splitVerifyResult.fallbackReachable === true
                      ? "secondary"
                      : splitVerifyResult.fallbackReachable === false
                        ? "destructive"
                        : "outline"
                  }
                  className="text-[11px]"
                >
                  {splitVerifyResult.fallbackReachable === true
                    ? t(
                        "settings.networkGovernance.browserSplitVerifyFallbackUp",
                      )
                    : splitVerifyResult.fallbackReachable === false
                      ? t(
                          "settings.networkGovernance.browserSplitVerifyFallbackDown",
                        )
                      : t(
                          "settings.networkGovernance.browserSplitVerifyFallbackNa",
                        )}
                </Badge>
              </div>
              {splitVerifyResult.message && (
                <p className="text-muted-foreground">
                  {splitVerifyResult.message}
                </p>
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
