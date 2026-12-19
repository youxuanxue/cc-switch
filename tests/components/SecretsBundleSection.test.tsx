import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { SecretsBundleSection } from "@/components/settings/SecretsBundleSection";
import { secretsBundleApi } from "@/lib/api/secretsBundle";

const openMock = vi.fn();
const saveMock = vi.fn();

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: (...args: unknown[]) => openMock(...args),
  save: (...args: unknown[]) => saveMock(...args),
}));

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

describe("SecretsBundleSection", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.clearAllMocks();
  });

  it("loads existing candidates and pre-checks them", async () => {
    render(<SecretsBundleSection />);

    await waitFor(() => {
      expect(screen.getByText("~/.ssh")).toBeInTheDocument();
      expect(screen.getByText("~/.cc-switch/cc-switch.db")).toBeInTheDocument();
    });

    const checkboxes = screen.getAllByRole("checkbox");
    expect(checkboxes).toHaveLength(3);
    expect(checkboxes[0]).toBeChecked();
    expect(checkboxes[1]).toBeChecked();
    expect(checkboxes[2]).not.toBeChecked();
  });

  it("persists and removes a custom file via backend API", async () => {
    openMock.mockResolvedValueOnce("/home/tester/.my-secret");
    const listSpy = vi.spyOn(secretsBundleApi, "listCandidates");
    const inspectSpy = vi.spyOn(secretsBundleApi, "inspectPath");
    const removeSpy = vi.spyOn(secretsBundleApi, "removeCustomPath");

    listSpy
      .mockResolvedValueOnce([
        {
          id: "ssh",
          relPath: ".ssh",
          kind: "dir",
          exists: true,
          sizeBytes: 4096,
          fileCount: 2,
          isCustom: false,
        },
      ])
      .mockResolvedValueOnce([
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
          id: "custom:.my-secret",
          relPath: ".my-secret",
          kind: "file",
          exists: true,
          sizeBytes: 512,
          fileCount: 1,
          isCustom: true,
        },
      ])
      .mockResolvedValueOnce([
        {
          id: "ssh",
          relPath: ".ssh",
          kind: "dir",
          exists: true,
          sizeBytes: 4096,
          fileCount: 2,
          isCustom: false,
        },
      ]);

    render(<SecretsBundleSection />);

    await waitFor(() => {
      expect(screen.getByText("~/.ssh")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText("settings.secretsBundle.addFile"));

    await waitFor(() => {
      expect(inspectSpy).toHaveBeenCalledWith("/home/tester/.my-secret");
      expect(screen.getByText("~/.my-secret")).toBeInTheDocument();
    });
    expect(toastSuccess).toHaveBeenCalled();

    fireEvent.click(
      screen.getByRole("button", {
        name: "settings.secretsBundle.removeCustom",
      }),
    );

    await waitFor(() => {
      expect(removeSpy).toHaveBeenCalledWith(".my-secret");
      expect(screen.queryByText("~/.my-secret")).not.toBeInTheDocument();
    });
  });

  it("exports selected items into an encrypted bundle", async () => {
    saveMock.mockResolvedValueOnce("/tmp/exported.enc");
    const exportSpy = vi.spyOn(secretsBundleApi, "exportBundle");

    render(<SecretsBundleSection />);

    await waitFor(() => {
      expect(screen.getByText("~/.ssh")).toBeInTheDocument();
    });

    const passInput = screen.getByPlaceholderText(
      "settings.secretsBundle.passphrasePlaceholder",
    );
    fireEvent.change(passInput, { target: { value: "strong-pass" } });

    const exportBtn = screen.getByText(/settings\.secretsBundle\.exportButton/);
    fireEvent.click(exportBtn);

    await waitFor(() => {
      expect(exportSpy).toHaveBeenCalledWith(
        [".ssh", ".cc-switch/cc-switch.db"],
        "/tmp/exported.enc",
        "strong-pass",
      );
    });
    expect(toastSuccess).toHaveBeenCalled();
  });

  it("previews an encrypted bundle and confirms selective restore", async () => {
    openMock.mockResolvedValueOnce("/tmp/incoming.enc");
    const restoreSpy = vi.spyOn(secretsBundleApi, "restoreBundle");

    render(<SecretsBundleSection />);

    await waitFor(() => {
      expect(screen.getByText("~/.ssh")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText("settings.secretsBundle.selectBundle"));
    await waitFor(() => {
      expect(screen.getByText("/tmp/incoming.enc")).toBeInTheDocument();
    });

    const restorePass = screen.getByPlaceholderText(
      "settings.secretsBundle.restorePassphrasePlaceholder",
    );
    fireEvent.change(restorePass, { target: { value: "strong-pass" } });

    fireEvent.click(screen.getByText("settings.secretsBundle.previewButton"));

    await waitFor(() => {
      expect(screen.getByText("~/.ssh/config")).toBeInTheDocument();
      expect(screen.getByText("~/.env.local")).toBeInTheDocument();
    });

    fireEvent.click(
      screen.getByText(/settings\.secretsBundle\.confirmRestore/),
    );

    await waitFor(() => {
      expect(restoreSpy).toHaveBeenCalledWith(
        "/tmp/incoming.enc",
        "strong-pass",
        [".ssh/config", ".env.local"],
      );
    });
    expect(toastSuccess).toHaveBeenCalled();
  });

  it("configures scheduled iCloud backup, updates Keychain passphrase, and runs backup now", async () => {
    const saveSchedSpy = vi.spyOn(secretsBundleApi, "saveSchedule");
    const keychainSpy = vi.spyOn(secretsBundleApi, "setKeychainPassphrase");
    const runNowSpy = vi.spyOn(secretsBundleApi, "runScheduledBackupNow");

    render(<SecretsBundleSection />);

    await waitFor(() => {
      expect(
        screen.getByText("settings.secretsBundle.keychainReady"),
      ).toBeInTheDocument();
    });

    fireEvent.change(
      screen.getByPlaceholderText("settings.secretsBundle.keychainPlaceholder"),
      { target: { value: "new-keychain-pass" } },
    );
    fireEvent.click(
      screen.getByText("settings.secretsBundle.keychainSaveButton"),
    );
    await waitFor(() => {
      expect(keychainSpy).toHaveBeenCalledWith("new-keychain-pass");
    });

    fireEvent.click(screen.getByText("settings.secretsBundle.scheduleEnabled"));
    fireEvent.click(
      screen.getByText("settings.secretsBundle.scheduleSaveButton"),
    );
    await waitFor(() => {
      expect(saveSchedSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          enabled: true,
          intervalHours: 24,
          retainCount: 5,
          targetDir: "/home/tester/iCloud/secrets-bundle",
        }),
      );
    });

    fireEvent.click(
      screen.getByText("settings.secretsBundle.scheduleRunNowButton"),
    );
    await waitFor(() => {
      expect(saveSchedSpy).toHaveBeenCalledTimes(2);
      expect(runNowSpy).toHaveBeenCalledTimes(1);
    });
    expect(saveSchedSpy.mock.invocationCallOrder[1]).toBeLessThan(
      runNowSpy.mock.invocationCallOrder[0],
    );

    // Uncheck all candidates -> Run Now & Save (when enabled) are disabled
    const checkboxes = screen.getAllByRole("checkbox");
    fireEvent.click(checkboxes[0]);
    fireEvent.click(checkboxes[1]);
    await waitFor(() => {
      expect(
        screen
          .getByText("settings.secretsBundle.scheduleRunNowButton")
          .closest("button"),
      ).toBeDisabled();
      expect(
        screen
          .getByText("settings.secretsBundle.scheduleSaveButton")
          .closest("button"),
      ).toBeDisabled();
    });
  });
});
