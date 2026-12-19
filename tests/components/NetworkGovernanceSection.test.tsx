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
});
