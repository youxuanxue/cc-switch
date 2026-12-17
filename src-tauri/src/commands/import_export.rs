use serde_json::{json, Value};
use std::path::PathBuf;
use tauri::State;
use tauri_plugin_dialog::DialogExt;

use crate::commands::sync_support::{
    post_sync_warning_from_result, run_post_import_sync, success_payload_with_warning,
};
use crate::database::backup::BackupEntry;
use crate::database::Database;
use crate::error::AppError;
use crate::services::provider::ProviderService;
use crate::services::skill::skill_state_write_guard;
use crate::services::sync_protocol::run_with_sync_lock;
use crate::store::AppState;

async fn run_with_database_restore_lock<T, Start, Fut>(
    start_operation: Start,
) -> Result<T, AppError>
where
    Start: FnOnce() -> Fut,
    Fut: std::future::Future<Output = T>,
{
    run_with_sync_lock(async { Ok(start_operation().await) }).await
}

// ─── File import/export ──────────────────────────────────────

/// 导出数据库为 SQL 备份
#[tauri::command]
pub async fn export_config_to_file(
    #[allow(non_snake_case)] filePath: String,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let target_path = PathBuf::from(&filePath);
        db.export_sql(&target_path)?;
        Ok::<_, AppError>(json!({
            "success": true,
            "message": "SQL exported successfully",
            "filePath": filePath
        }))
    })
    .await
    .map_err(|e| format!("导出配置失败: {e}"))?
    .map_err(|e: AppError| e.to_string())
}

/// 从 SQL 备份导入数据库
#[tauri::command]
pub async fn import_config_from_file(
    #[allow(non_snake_case)] filePath: String,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    import_config_from_file_inner(filePath, state.inner().clone()).await
}

async fn import_config_from_file_inner(
    file_path: String,
    app_state_for_sync: AppState,
) -> Result<Value, String> {
    let db = app_state_for_sync.db.clone();
    run_with_database_restore_lock(move || {
        tauri::async_runtime::spawn_blocking(move || {
            let path_buf = PathBuf::from(&file_path);
            let backup_id = {
                // SQL restore replaces the `skills` table. Exclude local Skill
                // mutations while the database image is being swapped.
                let _skill_state_guard = skill_state_write_guard();
                db.import_sql(&path_buf)?
            };
            let warning =
                post_sync_warning_from_result(Ok(run_post_import_sync(&app_state_for_sync)));
            if let Some(msg) = warning.as_ref() {
                log::warn!("[Import] post-import sync warning: {msg}");
            }
            Ok::<_, AppError>(success_payload_with_warning(backup_id, warning))
        })
    })
    .await
    .map_err(|e| format!("导入配置失败: {e}"))?
    .map_err(|e| format!("导入配置失败: {e}"))?
    .map_err(|e: AppError| e.to_string())
}

#[tauri::command]
pub async fn sync_current_providers_live(state: State<'_, AppState>) -> Result<Value, String> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app_state = AppState::new(db);
        ProviderService::sync_current_to_live(&app_state)?;
        Ok::<_, AppError>(json!({
            "success": true,
            "message": "Live configuration synchronized"
        }))
    })
    .await
    .map_err(|e| format!("同步当前供应商失败: {e}"))?
    .map_err(|e: AppError| e.to_string())
}

// ─── File dialogs ────────────────────────────────────────────

const SQL_DIALOG_EXTENSIONS: &[&str] = &["sql"];
const PORTABLE_PROFILE_DIALOG_EXTENSIONS: &[&str] = &["json"];
const PORTABLE_PROFILE_DIALOG_FILTER: &str = "Portable Profile (JSON)";

fn resolve_json_dialog_filter(filter_title: Option<&str>) -> &str {
    match filter_title
        .map(str::trim)
        .filter(|title| !title.is_empty())
    {
        Some(title) => title,
        None => PORTABLE_PROFILE_DIALOG_FILTER,
    }
}

#[tauri::command]
pub async fn save_file_dialog<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    #[allow(non_snake_case)] defaultName: String,
) -> Result<Option<String>, String> {
    let dialog = app.dialog();
    let result = dialog
        .file()
        .add_filter("SQL", SQL_DIALOG_EXTENSIONS)
        .set_file_name(&defaultName)
        .blocking_save_file();

    Ok(result.map(|p| p.to_string()))
}

#[tauri::command]
pub async fn open_file_dialog<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<Option<String>, String> {
    let dialog = app.dialog();
    let result = dialog
        .file()
        .add_filter("SQL", SQL_DIALOG_EXTENSIONS)
        .blocking_pick_file();

    Ok(result.map(|p| p.to_string()))
}

/// Open a platform JSON artifact (portable profile by default, or an explicit
/// caller-specified filter title such as frozen catalog); deliberately separate
/// from the SQL picker.
#[tauri::command]
pub async fn open_portable_profile_dialog<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    #[allow(non_snake_case)] filterTitle: Option<String>,
) -> Result<Option<String>, String> {
    let filter_name = resolve_json_dialog_filter(filterTitle.as_deref());
    let result = app
        .dialog()
        .file()
        .add_filter(filter_name, PORTABLE_PROFILE_DIALOG_EXTENSIONS)
        .blocking_pick_file();
    Ok(result.map(|path| path.to_string()))
}

/// Save portable-profile JSON without changing the legacy SQL save dialog.
#[tauri::command]
pub async fn save_portable_profile_dialog<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    #[allow(non_snake_case)] defaultName: String,
) -> Result<Option<String>, String> {
    let result = app
        .dialog()
        .file()
        .add_filter(
            "Portable Profile (JSON)",
            PORTABLE_PROFILE_DIALOG_EXTENSIONS,
        )
        .set_file_name(&defaultName)
        .blocking_save_file();
    Ok(result.map(|path| path.to_string()))
}

#[tauri::command]
pub async fn open_zip_file_dialog<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<Option<String>, String> {
    let dialog = app.dialog();
    let result = dialog
        .file()
        .add_filter("ZIP / Skill", &["zip", "skill"])
        .blocking_pick_file();

    Ok(result.map(|p| p.to_string()))
}

// ─── Database backup management ─────────────────────────────

/// Manually create a database backup
#[tauri::command]
pub async fn create_db_backup(state: State<'_, AppState>) -> Result<String, String> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || match db.backup_database_file()? {
        Some(path) => Ok(path
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default()),
        None => Err(AppError::Config(
            "Database file not found, backup skipped".to_string(),
        )),
    })
    .await
    .map_err(|e| format!("Backup failed: {e}"))?
    .map_err(|e: AppError| e.to_string())
}

/// List all database backup files
#[tauri::command]
pub async fn list_db_backups() -> Result<Vec<BackupEntry>, String> {
    // 备份文件锁的持有方（定时备份、恢复）会在锁内等数据库，不能在主线程上等它。
    Ok(tauri::async_runtime::spawn_blocking(Database::list_backups)
        .await
        .map_err(|e| e.to_string())??)
}

/// Restore database from a backup file
#[tauri::command]
pub async fn restore_db_backup(
    state: State<'_, AppState>,
    filename: String,
) -> Result<String, String> {
    restore_db_backup_inner(state.inner().clone(), filename).await
}

async fn restore_db_backup_inner(
    app_state_for_sync: AppState,
    filename: String,
) -> Result<String, String> {
    let db = app_state_for_sync.db.clone();
    run_with_database_restore_lock(move || {
        tauri::async_runtime::spawn_blocking(move || {
            let restored = {
                let _skill_state_guard = skill_state_write_guard();
                db.restore_from_backup(&filename)?
            };
            let warning =
                post_sync_warning_from_result(Ok(run_post_import_sync(&app_state_for_sync)));
            if let Some(message) = warning {
                // This legacy command returns only the restored filename, so keep
                // restore success and surface incomplete projection in the log.
                log::warn!("[Restore] post-import sync warning: {message}");
            }
            Ok::<_, AppError>(restored)
        })
    })
    .await
    .map_err(|e| format!("Restore failed: {e}"))?
    .map_err(|e| format!("Restore failed: {e}"))?
    .map_err(|e: AppError| e.to_string())
}

/// Rename a database backup file
#[tauri::command]
pub async fn rename_db_backup(
    #[allow(non_snake_case)] oldFilename: String,
    #[allow(non_snake_case)] newName: String,
) -> Result<String, String> {
    Ok(tauri::async_runtime::spawn_blocking(move || {
        Database::rename_backup(&oldFilename, &newName)
    })
    .await
    .map_err(|e| e.to_string())??)
}

/// Delete a database backup file
#[tauri::command]
pub async fn delete_db_backup(filename: String) -> Result<(), String> {
    Ok(
        tauri::async_runtime::spawn_blocking(move || Database::delete_backup(&filename))
            .await
            .map_err(|e| e.to_string())??,
    )
}

// ─── Backup storage overview ─────────────────────────────────

/// 列出本机各类备份的位置与大小
#[tauri::command]
pub async fn list_backup_locations(
) -> Result<Vec<crate::services::backup_storage::BackupLocation>, String> {
    tauri::async_runtime::spawn_blocking(crate::services::backup_storage::list_locations)
        .await
        .map_err(|e| e.to_string())
}

/// 删除一类备份（只认类别 id），返回释放的字节数
#[tauri::command]
pub async fn delete_backup_location(id: String) -> Result<u64, String> {
    Ok(tauri::async_runtime::spawn_blocking(move || {
        crate::services::backup_storage::delete_location(&id)
    })
    .await
    .map_err(|e| e.to_string())??)
}

/// 在文件管理器中显示一类备份所在的目录
#[tauri::command]
pub async fn reveal_backup_location(handle: tauri::AppHandle, id: String) -> Result<bool, String> {
    let dir = crate::services::backup_storage::location_dir(&id)?;
    crate::host_open::reveal_path(&handle, &dir).map_err(|e| format!("打开文件夹失败: {e}"))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::{
        import_config_from_file_inner, resolve_json_dialog_filter, restore_db_backup_inner,
        run_with_database_restore_lock, PORTABLE_PROFILE_DIALOG_EXTENSIONS, SQL_DIALOG_EXTENSIONS,
    };
    use crate::database::Database;
    use crate::platform::transaction::{
        CanonicalPrestate, LockRole, OperationStore, ProcessLock, TransactionError,
    };
    use crate::services::sync_protocol::sync_mutex;
    use crate::store::AppState;
    use crate::test_support::EnvVars;
    use serde_json::json;
    use serial_test::serial;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const MARKER_KEY: &str = "manual_restore_test_marker";
    const RESTORE_CHILD_ENV: &str = "CC_SWITCH_TEST_MANUAL_RESTORE_CHILD";

    struct TestHome {
        temp: tempfile::TempDir,
        _env: EnvVars,
    }

    impl TestHome {
        fn new() -> Self {
            let temp = tempfile::tempdir().expect("create isolated restore test home");
            let env = EnvVars::new().set("CC_SWITCH_TEST_HOME", temp.path());
            let config_dir = temp.path().join(".cc-switch");
            std::fs::create_dir_all(&config_dir).expect("create isolated config directory");
            std::fs::File::create(config_dir.join("cc-switch.db"))
                .expect("create isolated database sentinel");
            let home = Self { temp, _env: env };
            assert_eq!(crate::config::get_app_config_dir(), home.config_dir());
            home
        }

        fn config_dir(&self) -> PathBuf {
            self.temp.path().join(".cc-switch")
        }
    }

    struct RestoreSource {
        sql_path: PathBuf,
        backup_filename: String,
    }

    fn restore_source(config_dir: &Path) -> RestoreSource {
        let source = Database::memory().expect("create source database");
        source
            .set_setting(MARKER_KEY, "restored")
            .expect("seed restored marker");
        let sql_path = config_dir.join("manual-restore.sql");
        source
            .export_sql(&sql_path)
            .expect("export real SQL restore source");
        let backup = source
            .backup_database_file()
            .expect("create real database backup")
            .expect("source backup path");
        RestoreSource {
            sql_path,
            backup_filename: backup
                .file_name()
                .expect("backup filename")
                .to_string_lossy()
                .into_owned(),
        }
    }

    fn target_state() -> AppState {
        let db = Arc::new(Database::init().expect("initialize target database"));
        db.set_setting(MARKER_KEY, "original")
            .expect("seed original marker");
        AppState::new(db)
    }

    fn assert_marker(state: &AppState, expected: &str) {
        assert_eq!(
            state.db.get_setting(MARKER_KEY).expect("read marker"),
            Some(expected.to_owned())
        );
    }

    fn create_pending_operation(config_dir: &Path) {
        let operation_id = uuid::Uuid::new_v4().to_string();
        let operation_root = config_dir
            .join("platform/device/operations")
            .join(&operation_id);
        std::fs::create_dir_all(&operation_root).expect("create pending operation root");
        let prestate = CanonicalPrestate::new(Vec::new()).expect("empty canonical prestate");
        let journal = json!({
            "schema": 1,
            "operation_id": operation_id,
            "binding": {
                "device_id": "restore-test-device",
                "action": "platform.apply",
                "prestate_digest": prestate.digest.clone(),
                "params_digest": "0".repeat(64),
                "implementation_digest": "0".repeat(64)
            },
            "grant_nonce": uuid::Uuid::new_v4(),
            "prestate": prestate,
            "phase": "intent_persisted",
            "staging": null,
            "backups": null,
            "commit_point": null,
            "committed_state": null,
            "blocked_reason": null,
            "blocked_from": null
        });
        std::fs::write(
            operation_root.join("journal.json"),
            serde_json::to_vec(&journal).expect("serialize pending journal"),
        )
        .expect("write pending journal");
        assert!(matches!(
            OperationStore::open(&config_dir.join("platform/device")).ensure_no_pending(),
            Err(TransactionError::PendingOperation)
        ));
    }

    #[test]
    fn portable_profile_picker_filter_is_json_and_does_not_change_sql() {
        assert_eq!(PORTABLE_PROFILE_DIALOG_EXTENSIONS, &["json"]);
        assert_eq!(SQL_DIALOG_EXTENSIONS, &["sql"]);
        assert!(PORTABLE_PROFILE_DIALOG_EXTENSIONS
            .iter()
            .all(|extension| !SQL_DIALOG_EXTENSIONS.contains(extension)));
        assert_eq!(resolve_json_dialog_filter(None), "Portable Profile (JSON)");
        assert_eq!(
            resolve_json_dialog_filter(Some("   ")),
            "Portable Profile (JSON)"
        );
        assert_eq!(
            resolve_json_dialog_filter(Some("Frozen Catalog (JSON)")),
            "Frozen Catalog (JSON)"
        );
    }

    #[tokio::test]
    #[serial]
    async fn manual_restore_starts_blocking_work_after_global_lock_acquisition() {
        let _home = TestHome::new();
        let guard = sync_mutex().lock().await;
        let entered = Arc::new(AtomicBool::new(false));
        let entered_in_task = Arc::clone(&entered);
        let restore = run_with_database_restore_lock(move || {
            tokio::task::spawn_blocking(move || {
                entered_in_task.store(true, Ordering::SeqCst);
            })
        });
        tokio::pin!(restore);

        assert!(
            tokio::time::timeout(Duration::from_millis(40), restore.as_mut())
                .await
                .is_err(),
            "restore must wait while another sync operation holds the global lock"
        );
        assert!(!entered.load(Ordering::SeqCst));

        drop(guard);
        tokio::time::timeout(Duration::from_secs(1), restore.as_mut())
            .await
            .expect("restore should start after lock release")
            .expect("restore gate should open")
            .expect("blocking restore task should complete");
        assert!(entered.load(Ordering::SeqCst));
    }

    #[tokio::test]
    #[serial]
    async fn pending_platform_operation_blocks_both_restores_without_changing_database() {
        let home = TestHome::new();
        let source = restore_source(&home.config_dir());
        let state = target_state();
        create_pending_operation(&home.config_dir());

        let import_error = import_config_from_file_inner(
            source.sql_path.to_string_lossy().into_owned(),
            state.clone(),
        )
        .await
        .expect_err("pending operation must block SQL import");
        assert!(import_error.contains("another operation is pending"));
        assert_marker(&state, "original");

        let restore_error = restore_db_backup_inner(state.clone(), source.backup_filename.clone())
            .await
            .expect_err("pending operation must block backup restore");
        assert!(restore_error.contains("another operation is pending"));
        assert_marker(&state, "original");
    }

    #[tokio::test]
    #[serial]
    async fn manual_sql_import_and_backup_restore_succeed_without_pending_operation() {
        let home = TestHome::new();
        let source = restore_source(&home.config_dir());
        let state = target_state();

        import_config_from_file_inner(
            source.sql_path.to_string_lossy().into_owned(),
            state.clone(),
        )
        .await
        .expect("SQL import should remain compatible without pending operations");
        assert_marker(&state, "restored");

        state
            .db
            .set_setting(MARKER_KEY, "original")
            .expect("reset marker before backup restore");
        restore_db_backup_inner(state.clone(), source.backup_filename)
            .await
            .expect("backup restore should remain compatible without pending operations");
        assert_marker(&state, "restored");
    }

    #[tokio::test]
    #[serial]
    async fn skills_core_open_does_not_block_sql_import_or_backup_restore() {
        let home = TestHome::new();
        let catalog_dir = home.temp.path().join("catalog");
        std::fs::create_dir_all(&catalog_dir).expect("create catalog dir");
        std::fs::write(catalog_dir.join("catalog.yaml"), "schema: 1\nskills: []\n")
            .expect("write minimal catalog");
        let _catalog_env = EnvVars::new().set("CC_SWITCH_CATALOG", &catalog_dir);

        let source = restore_source(&home.config_dir());
        let state = target_state();
        crate::skills_core::open(&state.db, &["codex".into()], &[])
            .expect("normal Skills Core open should succeed");
        assert!(
            crate::skills_core::marker_path().is_file(),
            "Skills Core open should write ownership marker"
        );

        import_config_from_file_inner(
            source.sql_path.to_string_lossy().into_owned(),
            state.clone(),
        )
        .await
        .expect("normal Skills Core open must not block SQL import");
        assert_marker(&state, "restored");

        state
            .db
            .set_setting(MARKER_KEY, "original")
            .expect("reset marker before backup restore");
        restore_db_backup_inner(state.clone(), source.backup_filename)
            .await
            .expect("normal Skills Core open must not block backup restore");
        assert_marker(&state, "restored");
    }

    #[tokio::test]
    #[serial]
    async fn restore_path_errors_leave_database_unchanged() {
        let home = TestHome::new();
        let state = target_state();

        import_config_from_file_inner(
            home.config_dir()
                .join("missing.sql")
                .to_string_lossy()
                .into_owned(),
            state.clone(),
        )
        .await
        .expect_err("missing SQL path must fail");
        assert_marker(&state, "original");
        restore_db_backup_inner(state.clone(), "../outside.db".to_owned())
            .await
            .expect_err("backup traversal must fail");
        assert_marker(&state, "original");
    }

    #[tokio::test]
    async fn manual_restore_platform_lock_child() {
        let Ok(root) = std::env::var(RESTORE_CHILD_ENV) else {
            return;
        };
        let root = PathBuf::from(root);
        let _env = EnvVars::new().set("CC_SWITCH_TEST_HOME", &root);
        let state = target_state();
        std::fs::write(root.join("restore-started"), b"started").expect("signal child start");

        import_config_from_file_inner(
            root.join(".cc-switch/manual-restore.sql")
                .to_string_lossy()
                .into_owned(),
            state.clone(),
        )
        .await
        .expect("child restore should run after Platform apply releases its lock");
        assert_marker(&state, "restored");
    }

    #[test]
    #[serial]
    fn platform_apply_and_manual_restore_hold_one_cross_process_lock_at_a_time() {
        let home = TestHome::new();
        let _source = restore_source(&home.config_dir());
        let lock_path = home
            .config_dir()
            .join("platform/device/locks/platform.lock");
        let platform_apply = ProcessLock::new(lock_path.clone(), LockRole::Desktop)
            .acquire()
            .expect("hold Platform apply lock");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::import_export::tests::manual_restore_platform_lock_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(RESTORE_CHILD_ENV, home.temp.path())
            .env("CC_SWITCH_TEST_HOME", home.temp.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn real restore process");

        let deadline = Instant::now() + Duration::from_secs(10);
        while !home.temp.path().join("restore-started").exists() {
            if let Some(status) = child.try_wait().expect("poll restore process") {
                panic!("restore process exited before lock competition: {status}");
            }
            assert!(Instant::now() < deadline, "restore child did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(150));
        assert!(
            child.try_wait().expect("poll blocked restore").is_none(),
            "manual restore crossed a live Platform apply lock"
        );
        assert!(matches!(
            ProcessLock::new(lock_path.clone(), LockRole::CloudSync).try_acquire(),
            Err(TransactionError::LockBusy)
        ));

        drop(platform_apply);
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll released restore") {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().expect("kill timed-out restore process");
                child.wait().expect("reap timed-out restore process");
                panic!("restore did not finish after Platform apply unlocked");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success(), "real child restore failed: {status}");
        let _next_apply = ProcessLock::new(lock_path, LockRole::Desktop)
            .acquire()
            .expect("Platform apply should reacquire the lock after restore exits");
    }
}
