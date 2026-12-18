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
    vi.clearAllMocks();
  });

  it("loads preset candidates, pre-checks existing ones, and disables missing ones", async () => {
    render(<SecretsBundleSection />);

    await waitFor(() => {
      expect(screen.getByText("~/.ssh")).toBeInTheDocument();
      expect(screen.getByText("~/.cc-switch/cc-switch.db")).toBeInTheDocument();
      expect(screen.getByText("~/.aws")).toBeInTheDocument();
    });

    const checkboxes = screen.getAllByRole("checkbox");
    expect(checkboxes).toHaveLength(3);
    expect(checkboxes[0]).toBeChecked();
    expect(checkboxes[1]).toBeChecked();
    expect(checkboxes[2]).not.toBeChecked();
    expect(checkboxes[2]).toBeDisabled();
  });

  it("allows adding and removing a custom file under $HOME", async () => {
    openMock.mockResolvedValueOnce("/home/tester/.my-secret");
    render(<SecretsBundleSection />);

    await waitFor(() => {
      expect(screen.getByText("~/.ssh")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText("settings.secretsBundle.addFile"));

    await waitFor(() => {
      expect(screen.getByText("~/.my-secret")).toBeInTheDocument();
    });
    expect(toastSuccess).toHaveBeenCalled();

    fireEvent.click(
      screen.getByRole("button", {
        name: "settings.secretsBundle.removeCustom",
      }),
    );

    await waitFor(() => {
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
});
