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
};
