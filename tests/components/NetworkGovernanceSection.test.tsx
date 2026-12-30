import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { NetworkGovernanceSection } from "@/components/settings/NetworkGovernanceSection";
import { networkGovernanceApi } from "@/lib/api/networkGovernance";

vi.mock("react-i18next", () => ({
  useTranslation: () => ({
    t: (key: string, params?: Record<string, unknown>) =>
      params ? `${key}:${JSON.stringify(params)}` : key,
  }),
}));

const toastSuccess = vi.fn();
const toastError = vi.fn();
vi.mock("@/lib/toast", () => ({
  toast: {
    success: (...args: unknown[]) => toastSuccess(...args),
    error: (...args: unknown[]) => toastError(...args),
  },
}));

describe("NetworkGovernanceSection", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.clearAllMocks();
  });

  it("renders LuLu component pills, verifies IP, launches target, toggles tunnel, and applies Clash overlay", async () => {
    const verifySpy = vi.spyOn(networkGovernanceApi, "verifyProfileIp");
    const launchSpy = vi.spyOn(networkGovernanceApi, "launchTarget");
    const tunnelSpy = vi.spyOn(networkGovernanceApi, "toggleLightsailTunnel");
    const clashSpy = vi.spyOn(networkGovernanceApi, "applyClashOverlay");
    const deleteSpy = vi.spyOn(networkGovernanceApi, "deleteProfile");

    render(<NetworkGovernanceSection />);

    await waitFor(() => {
      expect(screen.getByText("OR4")).toBeInTheDocument();
      expect(screen.getByText("Antigravity.app: isolated")).toBeInTheDocument();
      expect(
        screen.getByText("Antigravity Helper: isolated"),
      ).toBeInTheDocument();
      expect(screen.getByText("language_server: isolated")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText("settings.networkGovernance.verifyIp"));
    await waitFor(() => {
      expect(verifySpy).toHaveBeenCalledWith("or4");
      expect(screen.getByText("OK: 198.51.100.10")).toBeInTheDocument();
    });

    fireEvent.click(
      screen.getByText("settings.networkGovernance.verifyAndLaunch"),
    );
    await waitFor(() => {
      expect(launchSpy).toHaveBeenCalledWith("or4", "antigravity");
    });

    fireEvent.click(screen.getByText("settings.networkGovernance.startTunnel"));
    await waitFor(() => {
      expect(tunnelSpy).toHaveBeenCalledWith("or4", true);
    });

    fireEvent.click(
      screen.getByText("settings.networkGovernance.clashApplyButton"),
    );
    await waitFor(() => {
      expect(clashSpy).toHaveBeenCalledWith(false, true);
    });

    fireEvent.click(
      screen.getByRole("button", {
        name: "settings.networkGovernance.deleteProfile",
      }),
    );
    await waitFor(() => {
      expect(deleteSpy).toHaveBeenCalledWith("or4");
    });
  });

  it("saves a new egress profile with Antigravity and ChatGPT targets", async () => {
    const saveSpy = vi.spyOn(networkGovernanceApi, "saveProfile");

    render(<NetworkGovernanceSection />);
    await waitFor(() => {
      expect(screen.getByText("OR4")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText("settings.networkGovernance.addProfile"));
    fireEvent.change(
      screen.getByPlaceholderText("settings.networkGovernance.profileName"),
      { target: { value: "OR5" } },
    );
    fireEvent.change(
      screen.getByPlaceholderText("settings.networkGovernance.expectedIp"),
      { target: { value: "203.0.113.5" } },
    );

    fireEvent.click(screen.getByText("common.save"));

    await waitFor(() => {
      expect(saveSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          id: "or5",
          name: "OR5",
          expectedIp: "203.0.113.5",
          requireLuluIsolation: true,
        }),
      );
    });
  });

  it("generates a unique non-empty id for pure non-ASCII profile names", async () => {
    const saveSpy = vi.spyOn(networkGovernanceApi, "saveProfile");

    render(<NetworkGovernanceSection />);
    await waitFor(() => {
      expect(screen.getByText("OR4")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText("settings.networkGovernance.addProfile"));
    fireEvent.change(
      screen.getByPlaceholderText("settings.networkGovernance.profileName"),
      { target: { value: "\u7f8e\u897f" } },
    );
    fireEvent.change(
      screen.getByPlaceholderText("settings.networkGovernance.expectedIp"),
      { target: { value: "203.0.113.9" } },
    );

    fireEvent.click(screen.getByText("common.save"));

    await waitFor(() => {
      expect(saveSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          id: expect.stringMatching(/^profile-\d+$/),
          name: "\u7f8e\u897f",
          expectedIp: "203.0.113.9",
        }),
      );
    });
  });

  it("saves browser split routing config with ClashX SSOT sync toggle and policy group", async () => {
    const saveSplitSpy = vi.spyOn(
      networkGovernanceApi,
      "saveBrowserSplitRouting",
    );

    render(<NetworkGovernanceSection />);
    await waitFor(() => {
      expect(
        screen.getByText(
          "settings.networkGovernance.browserSplitStatusDisabled",
        ),
      ).toBeInTheDocument();
    });

    const fallbackInput = screen.getByLabelText(
      "settings.networkGovernance.browserSplitFallbackLabel",
    );
    fireEvent.change(fallbackInput, {
      target: { value: "PROXY 127.0.0.1:7891; DIRECT" },
    });

    fireEvent.click(
      screen.getByText("settings.networkGovernance.browserSplitSyncClash"),
    );
    const clashGroupInput = screen.getByPlaceholderText(
      "settings.networkGovernance.browserSplitClashGroupPlaceholder",
    );
    fireEvent.change(clashGroupInput, { target: { value: "Google-Egress" } });

    const domainsInput = screen.getByLabelText(
      /settings\.networkGovernance\.browserSplitDomainsLabel/,
    );
    fireEvent.change(domainsInput, {
      target: { value: "Google.com\n# comment\nGOOGLE.COM\nopenai.com\n" },
    });

    fireEvent.click(
      screen.getByText("settings.networkGovernance.browserSplitSave"),
    );

    await waitFor(() => {
      expect(saveSplitSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          egressProfileId: "or4",
          fallbackProxy: "PROXY 127.0.0.1:7891; DIRECT",
          domains: ["google.com", "openai.com"],
          syncToClashOverlay: true,
          clashPolicyGroup: "Google-Egress",
        }),
      );
    });
  });

  it("auto-saves dirty browser split draft before Apply without firing a stale refresh", async () => {
    const getSnapshotSpy = vi.spyOn(networkGovernanceApi, "getSnapshot");
    const saveSplitSpy = vi.spyOn(
      networkGovernanceApi,
      "saveBrowserSplitRouting",
    );
    const applySplitSpy = vi.spyOn(
      networkGovernanceApi,
      "applyBrowserSplitRouting",
    );

    render(<NetworkGovernanceSection />);
    await waitFor(() => {
      expect(getSnapshotSpy).toHaveBeenCalledTimes(1);
    });

    const fallbackInput = screen.getByLabelText(
      "settings.networkGovernance.browserSplitFallbackLabel",
    );
    fireEvent.change(fallbackInput, {
      target: { value: "PROXY 127.0.0.1:8888; DIRECT" },
    });

    fireEvent.click(
      screen.getByText("settings.networkGovernance.browserSplitApply"),
    );

    await waitFor(() => {
      expect(saveSplitSpy).toHaveBeenCalledTimes(1);
      expect(applySplitSpy).toHaveBeenCalledTimes(1);
      expect(getSnapshotSpy).toHaveBeenCalledTimes(2);
    });
    expect(saveSplitSpy.mock.invocationCallOrder[0]).toBeLessThan(
      applySplitSpy.mock.invocationCallOrder[0],
    );
  });

  it("auto-saves dirty browser split draft before Launch Chrome without sudo and skips intermediate refresh", async () => {
    const getSnapshotSpy = vi.spyOn(networkGovernanceApi, "getSnapshot");
    const saveSplitSpy = vi.spyOn(
      networkGovernanceApi,
      "saveBrowserSplitRouting",
    );
    const launchSpy = vi.spyOn(
      networkGovernanceApi,
      "launchChromeWithSplitPac",
    );

    render(<NetworkGovernanceSection />);
    await waitFor(() => {
      expect(getSnapshotSpy).toHaveBeenCalledTimes(1);
    });

    const domainsInput = screen.getByLabelText(
      /settings\.networkGovernance\.browserSplitDomainsLabel/,
    );
    fireEvent.change(domainsInput, {
      target: { value: "google.com\nyoutube.com" },
    });

    fireEvent.click(
      screen.getByText("settings.networkGovernance.browserSplitLaunchNoSudo"),
    );

    await waitFor(() => {
      expect(saveSplitSpy).toHaveBeenCalledTimes(1);
      expect(launchSpy).toHaveBeenCalledTimes(1);
      expect(getSnapshotSpy).toHaveBeenCalledTimes(2);
      expect(toastSuccess).toHaveBeenCalledWith(
        expect.stringContaining(
          "settings.networkGovernance.browserSplitLaunchedToast",
        ),
      );
    });
  });

  it("clears managed policy, verifies status display, and resets domains from backend defaultDomains", async () => {
    const clearSpy = vi.spyOn(networkGovernanceApi, "clearBrowserSplitRouting");
    const verifySpy = vi.spyOn(
      networkGovernanceApi,
      "verifyBrowserSplitRouting",
    );

    render(<NetworkGovernanceSection />);
    await waitFor(() => {
      expect(
        screen.getByText(
          "settings.networkGovernance.browserSplitStatusDisabled",
        ),
      ).toBeInTheDocument();
    });

    const domainsInput = screen.getByLabelText(
      /settings\.networkGovernance\.browserSplitDomainsLabel/,
    ) as HTMLTextAreaElement;
    fireEvent.change(domainsInput, { target: { value: "example.com" } });
    expect(domainsInput.value).toBe("example.com");

    fireEvent.click(
      screen.getByText("settings.networkGovernance.browserSplitResetDefaults"),
    );
    expect(domainsInput.value).toBe(
      [
        "google.com",
        "googleapis.com",
        "gstatic.com",
        "deepmind.google",
        "ai.google.dev",
      ].join("\n"),
    );

    fireEvent.click(
      screen.getByText("settings.networkGovernance.browserSplitVerify"),
    );
    await waitFor(() => {
      expect(verifySpy).toHaveBeenCalledTimes(1);
      expect(
        screen.getByText(
          'settings.networkGovernance.browserSplitVerifyEgressOk:{"ip":"198.51.100.10"}',
        ),
      ).toBeInTheDocument();
      expect(
        screen.getByText(
          "settings.networkGovernance.browserSplitVerifyPolicyOk",
        ),
      ).toBeInTheDocument();
      expect(
        screen.getByText(
          "settings.networkGovernance.browserSplitVerifyFallbackUp",
        ),
      ).toBeInTheDocument();
      expect(
        screen.getByText(
          "Egress IP matched and Chrome managed policy is in sync",
        ),
      ).toBeInTheDocument();
    });

    fireEvent.click(
      screen.getByText("settings.networkGovernance.browserSplitClear"),
    );
    await waitFor(() => {
      expect(clearSpy).toHaveBeenCalledTimes(1);
      expect(
        screen.queryByText(
          "settings.networkGovernance.browserSplitVerifyPolicyOk",
        ),
      ).not.toBeInTheDocument();
    });
  });

  it("disables Apply, Clear, and Launch actions when browser split routing reports unsupported_os", async () => {
    vi.spyOn(networkGovernanceApi, "getSnapshot").mockResolvedValue({
      luluInstalled: false,
      luluReadable: false,
      profiles: [
        {
          profile: {
            id: "or4",
            name: "OR4",
            proxyHost: "127.0.0.1",
            proxyPort: 1171,
            expectedIp: "198.51.100.10",
            requireLuluIsolation: false,
            lightsail: null,
            targets: [],
          },
          portListening: true,
          tunnelPid: null,
          targets: [],
        },
      ],
      clashOverlay: {
        clashDir: "~/.config/clash",
        status: "missing_files",
        outputFile: null,
        ruleCount: null,
        message: "Missing overlay.yaml",
      },
      browserSplitRouting: {
        config: {
          enabled: false,
          egressProfileId: "or4",
          egressPacDirective: "PROXY",
          fallbackProxy: "PROXY 127.0.0.1:7890; DIRECT",
          bypassLocal: true,
          domains: [],
          syncToClashOverlay: false,
          clashPolicyGroup: null,
        },
        defaultDomains: ["google.com", "deepmind.google"],
        status: "unsupported_os",
        managedPlistPath:
          "/Library/Managed Preferences/com.google.Chrome.plist",
        expectedPacSha256: null,
        appliedPacSha256: null,
        domainCount: 0,
        chromeRunning: false,
        message: "Managed Chrome split routing is only supported on macOS",
      },
    });

    render(<NetworkGovernanceSection />);
    await waitFor(() => {
      expect(
        screen.getByText(
          "settings.networkGovernance.browserSplitStatusUnsupportedOs",
        ),
      ).toBeInTheDocument();
    });

    expect(
      screen.getByRole("button", {
        name: "settings.networkGovernance.browserSplitApply",
      }),
    ).toBeDisabled();
    expect(
      screen.getByRole("button", {
        name: "settings.networkGovernance.browserSplitClear",
      }),
    ).toBeDisabled();
    expect(
      screen.getByRole("button", {
        name: "settings.networkGovernance.browserSplitLaunchNoSudo",
      }),
    ).toBeDisabled();

    const domainsInput = screen.getByLabelText(
      /settings\.networkGovernance\.browserSplitDomainsLabel/,
    ) as HTMLTextAreaElement;
    expect(domainsInput.value).toBe("google.com\ndeepmind.google");
  });
});
