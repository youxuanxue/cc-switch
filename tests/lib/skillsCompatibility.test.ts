import { describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { skillsApi } from "@/lib/api/skills";
import { skillsCoreApi } from "@/lib/api/skillsCore";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

describe("Skills IPC compatibility without the retired panel", () => {
  it.each([
    ["get_skill_backups", skillsApi.getBackups],
    ["scan_unmanaged_skills", skillsApi.scanUnmanaged],
    ["check_skill_updates", skillsApi.checkUpdates],
    ["resync_skills_to_apps", skillsApi.resyncToApps],
  ] as const)(
    "keeps %s results and failures visible to existing callers",
    async (command, request) => {
      const response = { fixture: command };
      vi.mocked(invoke)
        .mockResolvedValueOnce(response)
        .mockRejectedValueOnce(new Error("locked"));
      await expect(request()).resolves.toBe(response);
      if (command === "check_skill_updates") {
        expect(invoke).toHaveBeenCalledWith(command, { ids: undefined });
      } else {
        expect(invoke).toHaveBeenCalledWith(command);
      }
      await expect(request()).rejects.toThrow("locked");
    },
  );

  it("sends draft content only to Core, including when the projection fails", async () => {
    vi.mocked(invoke).mockRejectedValueOnce(new Error("projection failed"));
    await expect(skillsCoreApi.saveLocalDraft("notes", "body")).rejects.toThrow(
      "projection failed",
    );
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("skills_core_save_local_draft", {
      name: "notes",
      body: "body",
    });
  });
});
