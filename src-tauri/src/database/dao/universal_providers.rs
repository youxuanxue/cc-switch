//! 统一供应商 (Universal Provider) DAO
//!
//! 提供统一供应商的 CRUD 操作。

use crate::database::{lock_conn, to_json_string, Database};
use crate::error::AppError;
use crate::provider::{Provider, UniversalProvider};
use std::collections::HashMap;

/// 统一供应商的 Settings Key
const UNIVERSAL_PROVIDERS_KEY: &str = "universal_providers";

impl Database {
    /// The source and its WorkBuddy card must become visible together.
    pub(crate) fn save_workbuddy_source(
        &self,
        id: &str,
        source: Option<&UniversalProvider>,
        child: Option<&Provider>,
    ) -> Result<(), AppError> {
        let mut conn = lock_conn!(self.conn);
        let tx = conn.transaction()?;
        let raw: String = tx.query_row(
            "SELECT COALESCE((SELECT value FROM settings WHERE key = ?1), '{}')",
            [UNIVERSAL_PROVIDERS_KEY],
            |row| row.get(0),
        )?;
        let mut all: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&raw)
            .map_err(|_| AppError::Database("Invalid universal providers".into()))?;
        if let Some(provider) = source {
            all.insert(
                id.to_owned(),
                serde_json::to_value(provider)
                    .map_err(|source| AppError::JsonSerialize { source })?,
            );
        } else {
            all.remove(id);
        }
        let app = crate::app_config::AppType::WorkBuddy;
        if let Some(provider) = child {
            Self::save_provider_in(&tx, &app, provider)?;
        } else {
            tx.execute(
                "DELETE FROM providers WHERE app_type = ?1 AND id = ?2",
                rusqlite::params![app, format!("universal-workbuddy-{id}")],
            )?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO settings (key,value) VALUES (?1,?2)",
            [UNIVERSAL_PROVIDERS_KEY, &to_json_string(&all)?],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 获取所有统一供应商
    pub fn get_all_universal_providers(
        &self,
    ) -> Result<HashMap<String, UniversalProvider>, AppError> {
        let conn = lock_conn!(self.conn);

        let mut stmt = conn
            .prepare("SELECT value FROM settings WHERE key = ?")
            .map_err(|e| AppError::Database(e.to_string()))?;

        let result: Option<String> = stmt
            .query_row([UNIVERSAL_PROVIDERS_KEY], |row| row.get(0))
            .ok();

        match result {
            Some(json) => serde_json::from_str(&json)
                .map_err(|e| AppError::Database(format!("解析统一供应商数据失败: {e}"))),
            None => Ok(HashMap::new()),
        }
    }

    /// 获取单个统一供应商
    pub fn get_universal_provider(&self, id: &str) -> Result<Option<UniversalProvider>, AppError> {
        let providers = self.get_all_universal_providers()?;
        Ok(providers.get(id).cloned())
    }

    /// 保存统一供应商（添加或更新）
    pub fn save_universal_provider(&self, provider: &UniversalProvider) -> Result<(), AppError> {
        let mut providers = self.get_all_universal_providers()?;
        providers.insert(provider.id.clone(), provider.clone());
        self.save_all_universal_providers(&providers)
    }

    /// 删除统一供应商
    pub fn delete_universal_provider(&self, id: &str) -> Result<bool, AppError> {
        let mut providers = self.get_all_universal_providers()?;
        let existed = providers.remove(id).is_some();
        if existed {
            self.save_all_universal_providers(&providers)?;
        }
        Ok(existed)
    }

    /// 保存所有统一供应商（内部方法）
    fn save_all_universal_providers(
        &self,
        providers: &HashMap<String, UniversalProvider>,
    ) -> Result<(), AppError> {
        let conn = lock_conn!(self.conn);
        let json = to_json_string(providers)?;

        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)",
            [UNIVERSAL_PROVIDERS_KEY, &json],
        )
        .map_err(|e| AppError::Database(e.to_string()))?;

        Ok(())
    }
}
