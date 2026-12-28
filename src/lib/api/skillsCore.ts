import { invoke } from "@tauri-apps/api/core";
import { APP_IDS_WITH } from "@/config/appSpecs";
import type { AppId } from "./types";

/** Map a sidebar AppId to its skills_core AgentToken (only `agy` uses legacy token `antigravity`). */
export function appIdToSkillsCoreAgent(appId: AppId): string {
  return appId === "agy" ? "antigravity" : appId;
}

/** SSOT: all sidebar apps with `APP_SPECS[app].skills === true`, plus standalone IDE `cursor`. */
export const SKILLS_CORE_AGENTS: readonly string[] = [
  ...APP_IDS_WITH.skills.map(appIdToSkillsCoreAgent),
  "workbuddy-ai",
  "cursor",
];

/** Fallback product names matching the sidebar. CLI tokens stay as-is. */
export const SKILLS_CORE_AGENT_LABELS: Record<string, string> = {
  claude: "Claude Code",
  codex: "Codex",
  gemini: "Gemini CLI",
  grokbuild: "Grok Build",
  opencode: "OpenCode",
  hermes: "Hermes",
  pi: "Pi",
  mcode: "MiniMax Code",
  kimi: "Kimi Code",
  dsh: "DeepSeek Harness",
  antigravity: "Antigravity",
  omp: "Oh My Pi",
  copilot: "GitHub Copilot CLI",
  workbuddy: "WorkBuddy",
  "workbuddy-ai": "WorkBuddy AI",
  codebuddy: "CodeBuddy CLI",
  zcode: "ZCode",
  qoder: "Qoder CLI",
  stepcode: "Step Code",
  cursor: "Cursor",
};

export function skillsCoreAgentLabel(token: string): string {
  return SKILLS_CORE_AGENT_LABELS[token] ?? token;
}

export interface SkillsCoreCatalogRef {
  repo: string;
  revision: string;
}

export interface SkillsCoreLibrarySkill {
  name: string;
  provenance: "catalog-managed" | "local-draft" | string;
  behind_catalog: boolean;
}

export interface SkillsCoreProjection {
  agent: string;
  aligned: boolean;
  skill_count: number;
  description_chars: number;
}

export interface SkillsCoreDoctor {
  schema: number;
  open: boolean;
  follow_catalog: boolean;
  catalog_ref: SkillsCoreCatalogRef;
  in_use_agents: string[];
  library: SkillsCoreLibrarySkill[];
  projections: SkillsCoreProjection[];
  foreign: string[];
  broken: string[];
  duplicate: string[];
  legacy_writers_stopped: string[];
  reload: string[];
}

export interface SkillsCoreCandidate {
  name: string;
  provenance: string;
  description?: string;
}

export interface SkillsCoreConflict {
  name: string;
}

export interface SkillsCorePreview {
  candidates: SkillsCoreCandidate[];
  conflicts: SkillsCoreConflict[];
}

export const skillsCoreApi = {
  previewOpen(agents: string[]): Promise<SkillsCorePreview> {
    return invoke("skills_core_preview_open", { agents });
  },
  open(agents: string[], skills: string[]): Promise<SkillsCoreDoctor> {
    return invoke("skills_core_open", { agents, skills });
  },
  doctor(): Promise<SkillsCoreDoctor> {
    return invoke("skills_core_doctor");
  },
  install(names: string[]): Promise<SkillsCoreDoctor> {
    return invoke("skills_core_install", { names });
  },
  uninstall(names: string[]): Promise<SkillsCoreDoctor> {
    return invoke("skills_core_uninstall", { names });
  },
  importPaths(paths: string[]): Promise<SkillsCoreDoctor> {
    return invoke("skills_core_import", { paths });
  },
  sync(check = false): Promise<SkillsCoreDoctor> {
    return invoke("skills_core_sync", { check });
  },
  upgrade(name?: string): Promise<SkillsCoreDoctor> {
    return invoke("skills_core_upgrade", { name: name ?? null });
  },
  followCatalog(on: boolean): Promise<SkillsCoreDoctor> {
    return invoke("skills_core_follow_catalog", { on });
  },
  agentsAdd(token: string): Promise<SkillsCoreDoctor> {
    return invoke("skills_core_agents_add", { token });
  },
  agentsRemove(token: string): Promise<SkillsCoreDoctor> {
    return invoke("skills_core_agents_remove", { token });
  },
  saveLocalDraft(name: string, body: string): Promise<SkillsCoreDoctor> {
    return invoke("skills_core_save_local_draft", { name, body });
  },
};
