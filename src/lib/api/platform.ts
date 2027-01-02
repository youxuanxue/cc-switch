import { invoke } from "@tauri-apps/api/core";
import type { SkillsCoreDoctor } from "./skillsCore";

/** Thin DTO bindings for src-tauri/src/commands/platform.rs. */
export interface BundledPlatformSkill {
  name: string;
  path: string;
  description: string;
  installed: boolean;
}

export interface BundledPlatformCatalog {
  platform_root: string;
  library_root: string;
  installed_agents: string[];
  global_claude_md_synced: boolean;
  skills: BundledPlatformSkill[];
}

export interface ProjectGovernanceStatus {
  path: string;
  name: string;
  is_git: boolean;
  branch: string | null;
  status: "not_applied" | "outdated" | "up_to_date" | "not_git" | string;
  installed_version: string | null;
  bundled_version: string;
}

export const platformApi = {
  bundledSkills(): Promise<BundledPlatformCatalog> {
    return invoke("platform_bundled_skills");
  },
  installBundledSkills(names: string[]): Promise<SkillsCoreDoctor> {
    return invoke("platform_install_bundled_skills", { names });
  },
  listManagedProjects(): Promise<string[]> {
    return invoke("platform_list_managed_projects");
  },
  registerManagedProjects(paths: string[]): Promise<string[]> {
    return invoke("platform_register_managed_projects", { paths });
  },
  unregisterManagedProject(path: string): Promise<string[]> {
    return invoke("platform_unregister_managed_project", { path });
  },
  inspectProject(path: string): Promise<ProjectGovernanceStatus> {
    return invoke("platform_inspect_project", { path });
  },
  applyProject(
    path: string,
    options?: { force?: boolean },
  ): Promise<ProjectGovernanceStatus> {
    return invoke(
      "platform_apply_project",
      options?.force ? { path, force: true } : { path },
    );
  },
  syncGlobalClaudeMd(): Promise<boolean> {
    return invoke("platform_sync_global_claude_md");
  },
};
