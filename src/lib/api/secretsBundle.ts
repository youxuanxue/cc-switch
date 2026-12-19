import { invoke } from "@tauri-apps/api/core";

export interface SecretsBundleCandidate {
  id: string;
  relPath: string;
  kind: "file" | "dir";
  exists: boolean;
  sizeBytes: number;
  fileCount: number;
  isCustom: boolean;
}

export interface SecretsBundleExportResult {
  outputPath: string;
  fileCount: number;
  totalBytes: number;
}

export interface SecretsBundlePreviewEntry {
  relPath: string;
  sizeBytes: number;
  sha256: string;
  willOverwrite: boolean;
}

export interface SecretsBundlePreviewResult {
  formatVersion: number;
  createdAt: string;
  entries: SecretsBundlePreviewEntry[];
}

export interface SecretsBundleRestoreResult {
  restoredCount: number;
  restoredBytes: number;
  skippedCount: number;
}

export interface SecretsBundleScheduleConfig {
  enabled: boolean;
  intervalHours: number;
  retainCount: number;
  targetDir: string;
  selectedRelPaths: string[];
  lastBackupAt?: string | null;
  lastBackupFile?: string | null;
  lastError?: string | null;
}

export interface SecretsBundleScheduleSnapshot {
  config: SecretsBundleScheduleConfig;
  keychainPassphraseSet: boolean;
  defaultIcloudDir?: string | null;
}

export const secretsBundleApi = {
  async listCandidates(): Promise<SecretsBundleCandidate[]> {
    return await invoke("list_secrets_bundle_candidates");
  },

  async inspectPath(path: string): Promise<SecretsBundleCandidate> {
    return await invoke("inspect_secrets_bundle_path", { path });
  },

  async removeCustomPath(relPath: string): Promise<void> {
    await invoke("remove_secrets_bundle_custom_path", { relPath });
  },

  async exportBundle(
    selectedRelPaths: string[],
    outputPath: string,
    passphrase: string,
  ): Promise<SecretsBundleExportResult> {
    return await invoke("export_secrets_bundle", {
      selectedRelPaths,
      outputPath,
      passphrase,
    });
  },

  async previewBundle(
    bundlePath: string,
    passphrase: string,
  ): Promise<SecretsBundlePreviewResult> {
    return await invoke("preview_secrets_bundle", {
      bundlePath,
      passphrase,
    });
  },

  async restoreBundle(
    bundlePath: string,
    passphrase: string,
    selectedRelPaths: string[],
  ): Promise<SecretsBundleRestoreResult> {
    return await invoke("restore_secrets_bundle", {
      bundlePath,
      passphrase,
      selectedRelPaths,
    });
  },

  async getSchedule(): Promise<SecretsBundleScheduleSnapshot> {
    return await invoke("get_secrets_bundle_schedule");
  },

  async saveSchedule(
    config: SecretsBundleScheduleConfig,
  ): Promise<SecretsBundleScheduleSnapshot> {
    return await invoke("save_secrets_bundle_schedule", { config });
  },

  async setKeychainPassphrase(
    passphrase: string | null,
  ): Promise<SecretsBundleScheduleSnapshot> {
    return await invoke("set_secrets_bundle_keychain_passphrase", {
      passphrase,
    });
  },

  async runScheduledBackupNow(): Promise<SecretsBundleScheduleSnapshot> {
    return await invoke("run_secrets_bundle_scheduled_backup_now");
  },
};
