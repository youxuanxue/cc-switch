import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { SkillStorageLocationSettings } from "@/components/settings/SkillStorageLocationSettings";
import { SkillSyncMethodSettings } from "@/components/settings/SkillSyncMethodSettings";
import { skillsApi } from "@/lib/api/skills";
import { createTestQueryClient } from "../utils/testQueryClient";

vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}));
vi.mock("@/hooks/useSkills", () => ({
  useCcSwitchSkillsDir: () => ({ data: "/custom/skills" }),
}));
afterEach(() => {
  vi.restoreAllMocks();
});

function storage(count: number | undefined) {
  const client = createTestQueryClient();
  const settings = { language: "ja", skillStorageLocation: "cc_switch" };
  client.setQueryData(["settings"], settings);
  const migrated = vi.fn();
  const migrate = vi
    .spyOn(skillsApi, "migrateStorage")
    .mockResolvedValue({ migratedCount: 1, skippedCount: 0, errors: [] });
  render(
    <QueryClientProvider client={client}>
      <SkillStorageLocationSettings
        installedCount={count}
        value="cc_switch"
        onMigrated={migrated}
      />
    </QueryClientProvider>,
  );
  return {
    client,
    settings,
    migrate,
    migrated,
    target: screen.getByRole("button", {
      name: "settings.skillStorage.unified",
    }),
  };
}

it("opens the actual folder and prevents migration while library size is unknown", () => {
  const open = vi
    .spyOn(skillsApi, "openCcSwitchSkillsDir")
    .mockResolvedValue(undefined);
  const { target, migrate } = storage(undefined);
  expect(screen.getByText("/custom/skills")).toBeVisible();
  fireEvent.click(
    screen.getByRole("button", { name: "skills.storageSheet.openFolderAria" }),
  );
  expect(open).toHaveBeenCalledOnce();
  expect(target).toBeDisabled();
  expect(migrate).not.toHaveBeenCalled();
});

it("confirms moves, then updates and invalidates the cache before notifying the settings form", async () => {
  const { client, settings, migrate, migrated, target } = storage(1);
  const invalidate = vi.spyOn(client, "invalidateQueries");
  const set = vi.spyOn(client, "setQueryData");
  fireEvent.click(target);
  expect(migrate).not.toHaveBeenCalled();
  fireEvent.click(
    await screen.findByRole("button", { name: "common.confirm" }),
  );
  await waitFor(() => expect(migrated).toHaveBeenCalledWith("unified"));
  expect(migrate).toHaveBeenCalledWith("unified");
  expect(client.getQueryData(["settings"])).toEqual({
    ...settings,
    skillStorageLocation: "unified",
  });
  expect(invalidate).toHaveBeenCalledWith({ queryKey: ["settings"] });
  expect(set.mock.invocationCallOrder[0]).toBeLessThan(
    invalidate.mock.invocationCallOrder[0],
  );
  expect(invalidate.mock.invocationCallOrder[0]).toBeLessThan(
    migrated.mock.invocationCallOrder[0],
  );
});

it("does not switch the form or cache after a rejected migration", async () => {
  const { client, settings, migrate, migrated, target } = storage(0);
  migrate.mockRejectedValueOnce(new Error("destination occupied"));
  fireEvent.click(target);
  await waitFor(() => expect(target).toBeEnabled());
  expect(migrate).toHaveBeenCalledOnce();
  expect(client.getQueryData(["settings"])).toEqual(settings);
  expect(migrated).not.toHaveBeenCalled();
});

it.each(["auto", "symlink", "copy"] as const)(
  "displays the actual %s sync mode and forwards a change",
  (value) => {
    const onChange = vi.fn();
    render(<SkillSyncMethodSettings value={value} onChange={onChange} />);
    const labels = {
      auto: "skills.storageSheet.syncAuto",
      symlink: "settings.skillSync.symlink",
      copy: "settings.skillSync.copy",
    };
    for (const [method, name] of Object.entries(labels)) {
      expect(screen.getByRole("button", { name })).toHaveAttribute(
        "aria-pressed",
        String(method === value),
      );
    }
    const next = value === "copy" ? "auto" : "copy";
    fireEvent.click(screen.getByRole("button", { name: labels[next] }));
    expect(onChange).toHaveBeenCalledWith(next);
  },
);
