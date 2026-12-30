use crate::services::network_governance::{
    self, BrowserSplitRoutingApplyResult, BrowserSplitRoutingConfig,
    BrowserSplitRoutingLaunchResult, BrowserSplitRoutingStatus, BrowserSplitRoutingVerifyResult,
    ClashOverlayApplyResult, EgressIpCheckResult, EgressLaunchResult, EgressProfile,
    NetworkGovernanceSnapshot,
};

#[tauri::command]
pub async fn get_network_governance_snapshot() -> Result<NetworkGovernanceSnapshot, String> {
    tauri::async_runtime::spawn_blocking(network_governance::get_snapshot)
        .await
        .map_err(|e| format!("Failed to get network governance snapshot: {e}"))?
}

#[tauri::command]
pub async fn save_egress_profile(profile: EgressProfile) -> Result<EgressProfile, String> {
    tauri::async_runtime::spawn_blocking(move || network_governance::save_profile(profile))
        .await
        .map_err(|e| format!("Failed to save egress profile: {e}"))?
}

#[tauri::command]
pub async fn delete_egress_profile(profile_id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || network_governance::delete_profile(&profile_id))
        .await
        .map_err(|e| format!("Failed to delete egress profile: {e}"))?
}

#[tauri::command]
pub async fn verify_egress_profile_ip(profile_id: String) -> Result<EgressIpCheckResult, String> {
    network_governance::verify_egress_profile_ip(&profile_id).await
}

#[tauri::command]
pub async fn launch_egress_target(
    profile_id: String,
    target_id: String,
) -> Result<EgressLaunchResult, String> {
    network_governance::launch_egress_target(&profile_id, &target_id).await
}

#[tauri::command]
pub async fn toggle_egress_lightsail_tunnel(
    profile_id: String,
    start: bool,
) -> Result<Option<u32>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        network_governance::toggle_lightsail_tunnel(&profile_id, start)
    })
    .await
    .map_err(|e| format!("Failed to toggle Lightsail tunnel: {e}"))?
}

#[tauri::command]
pub async fn apply_clash_overlay(
    bootstrap: bool,
    reload: bool,
) -> Result<ClashOverlayApplyResult, String> {
    network_governance::apply_clash_overlay(bootstrap, reload).await
}

#[tauri::command]
pub async fn save_browser_split_routing(
    config: BrowserSplitRoutingConfig,
) -> Result<BrowserSplitRoutingStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        network_governance::save_browser_split_routing(config)
    })
    .await
    .map_err(|e| format!("Failed to save browser split routing: {e}"))?
}

#[tauri::command]
pub async fn apply_browser_split_routing() -> Result<BrowserSplitRoutingApplyResult, String> {
    tauri::async_runtime::spawn_blocking(network_governance::apply_browser_split_routing)
        .await
        .map_err(|e| format!("Failed to apply browser split routing: {e}"))?
}

#[tauri::command]
pub async fn clear_browser_split_routing() -> Result<BrowserSplitRoutingStatus, String> {
    tauri::async_runtime::spawn_blocking(network_governance::clear_browser_split_routing)
        .await
        .map_err(|e| format!("Failed to clear browser split routing: {e}"))?
}

#[tauri::command]
pub async fn launch_chrome_with_split_pac() -> Result<BrowserSplitRoutingLaunchResult, String> {
    network_governance::launch_chrome_with_split_pac().await
}

#[tauri::command]
pub async fn verify_browser_split_routing() -> Result<BrowserSplitRoutingVerifyResult, String> {
    network_governance::verify_browser_split_routing().await
}
