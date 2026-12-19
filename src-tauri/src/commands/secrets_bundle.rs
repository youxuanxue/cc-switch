use crate::services::secrets_bundle::{
    self, SecretsBundleCandidate, SecretsBundleExportResult, SecretsBundlePreviewResult,
    SecretsBundleRestoreResult, SecretsBundleScheduleConfig, SecretsBundleScheduleSnapshot,
};

#[tauri::command]
pub async fn list_secrets_bundle_candidates() -> Result<Vec<SecretsBundleCandidate>, String> {
    tauri::async_runtime::spawn_blocking(secrets_bundle::list_candidates)
        .await
        .map_err(|e| format!("Failed to list secrets bundle candidates: {e}"))?
}

#[tauri::command]
pub async fn inspect_secrets_bundle_path(path: String) -> Result<SecretsBundleCandidate, String> {
    tauri::async_runtime::spawn_blocking(move || secrets_bundle::inspect_custom_path(&path))
        .await
        .map_err(|e| format!("Failed to inspect path: {e}"))?
}

#[tauri::command]
pub async fn remove_secrets_bundle_custom_path(rel_path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || secrets_bundle::remove_custom_path(&rel_path))
        .await
        .map_err(|e| format!("Failed to remove custom path: {e}"))?
}

#[tauri::command]
pub async fn export_secrets_bundle(
    selected_rel_paths: Vec<String>,
    output_path: String,
    passphrase: String,
) -> Result<SecretsBundleExportResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        secrets_bundle::export_bundle(selected_rel_paths, &output_path, &passphrase)
    })
    .await
    .map_err(|e| format!("Failed to export secrets bundle: {e}"))?
}

#[tauri::command]
pub async fn preview_secrets_bundle(
    bundle_path: String,
    passphrase: String,
) -> Result<SecretsBundlePreviewResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        secrets_bundle::preview_bundle(&bundle_path, &passphrase)
    })
    .await
    .map_err(|e| format!("Failed to preview secrets bundle: {e}"))?
}

#[tauri::command]
pub async fn restore_secrets_bundle(
    bundle_path: String,
    passphrase: String,
    selected_rel_paths: Vec<String>,
) -> Result<SecretsBundleRestoreResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        secrets_bundle::restore_bundle(&bundle_path, &passphrase, selected_rel_paths)
    })
    .await
    .map_err(|e| format!("Failed to restore secrets bundle: {e}"))?
}

#[tauri::command]
pub async fn get_secrets_bundle_schedule() -> Result<SecretsBundleScheduleSnapshot, String> {
    tauri::async_runtime::spawn_blocking(secrets_bundle::get_schedule_snapshot)
        .await
        .map_err(|e| format!("Failed to get secrets bundle schedule: {e}"))?
}

#[tauri::command]
pub async fn save_secrets_bundle_schedule(
    config: SecretsBundleScheduleConfig,
) -> Result<SecretsBundleScheduleSnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || secrets_bundle::save_schedule(config))
        .await
        .map_err(|e| format!("Failed to save secrets bundle schedule: {e}"))?
}

#[tauri::command]
pub async fn set_secrets_bundle_keychain_passphrase(
    passphrase: Option<String>,
) -> Result<SecretsBundleScheduleSnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || {
        secrets_bundle::update_keychain_passphrase(passphrase)
    })
    .await
    .map_err(|e| format!("Failed to update Keychain passphrase: {e}"))?
}

#[tauri::command]
pub async fn run_secrets_bundle_scheduled_backup_now(
) -> Result<SecretsBundleScheduleSnapshot, String> {
    tauri::async_runtime::spawn_blocking(secrets_bundle::run_scheduled_backup_now)
        .await
        .map_err(|e| format!("Failed to run scheduled secrets bundle backup: {e}"))?
}
