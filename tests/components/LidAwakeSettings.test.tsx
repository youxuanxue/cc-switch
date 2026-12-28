import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { LidAwakeSettings } from "@/components/settings/LidAwakeSettings";
import { settingsApi } from "@/lib/api/settings";
import { isMac } from "@/lib/platform";
import { toast } from "@/lib/toast";

vi.mock("@/lib/platform", () => ({
  isMac: vi.fn(),
}));

vi.mock("@/lib/api/settings", () => ({
  settingsApi: {
    getLidAwakeStatus: vi.fn(),
    setLidAwake: vi.fn(),
  },
}));

vi.mock("@/lib/toast", () => ({
  toast: {
    error: vi.fn(),
  },
}));

describe("LidAwakeSettings", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("renders nothing on non-macOS platforms", () => {
    vi.mocked(isMac).mockReturnValue(false);
    const { container } = render(<LidAwakeSettings />);
    expect(container).toBeEmptyDOMElement();
    expect(settingsApi.getLidAwakeStatus).not.toHaveBeenCalled();
  });

  it("loads initial status on macOS and toggles lid awake", async () => {
    vi.mocked(isMac).mockReturnValue(true);
    vi.mocked(settingsApi.getLidAwakeStatus).mockResolvedValue(false);
    vi.mocked(settingsApi.setLidAwake).mockResolvedValue(true);

    const user = userEvent.setup();
    render(<LidAwakeSettings />);

    const toggle = await screen.findByRole("switch", {
      name: "settings.lidAwake.ariaLabel",
    });
    await waitFor(() => expect(toggle).not.toBeDisabled());
    expect(toggle).toHaveAttribute("aria-checked", "false");

    await user.click(toggle);

    await waitFor(() => {
      expect(settingsApi.setLidAwake).toHaveBeenCalledWith(true);
      expect(toggle).toHaveAttribute("aria-checked", "true");
    });
  });

  it("shows an error toast and keeps previous state when setLidAwake fails", async () => {
    vi.mocked(isMac).mockReturnValue(true);
    vi.mocked(settingsApi.getLidAwakeStatus).mockResolvedValue(false);
    vi.mocked(settingsApi.setLidAwake).mockRejectedValue(
      new Error("User canceled"),
    );

    const user = userEvent.setup();
    render(<LidAwakeSettings />);

    const toggle = await screen.findByRole("switch", {
      name: "settings.lidAwake.ariaLabel",
    });
    await waitFor(() => expect(toggle).not.toBeDisabled());

    await user.click(toggle);

    await waitFor(() => {
      expect(toast.error).toHaveBeenCalledWith("settings.lidAwake.saveError");
    });
    expect(toggle).toHaveAttribute("aria-checked", "false");
  });
});
