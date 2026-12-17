//! Lapisan database SQLite (sqlx) dengan skema identik legacy 9router 0.5.128.
//! Semua query memakai parameter binding (anti SQL injection). Blob JSON legacy
//! (`data` kolom, `settings.data`) dipertahankan apa adanya agar DB lama bisa dibuka langsung.

use crate::config::AppConfig;
use anyhow::{Context, Result};
use chrono::Utc;
use nine_router_core::settings::Settings;
use serde_json::{json, Value};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool};
use std::collections::BTreeMap;
use std::str::FromStr;

/// Buka pool SQLite + jalankan sqlx migrations (idempotent, aman di DB legacy).
pub async fn connect(cfg: &AppConfig) -> Result<SqlitePool> {
    let db_path = cfg.db_path();
    if let Some(parent) = db_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", db_path.display()))?
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .busy_timeout(std::time::Duration::from_secs(5))
        .foreign_keys(true);
    let pool = SqlitePool::connect_with(opts)
        .await
        .context("connect sqlite")?;
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .context("run migrations")?;
    // Tandai versi app Rust tanpa menimpa schemaVersion legacy.
    let _ = sqlx::query("INSERT INTO _meta(key,value) VALUES('rustAppVersion','1.0.0') ON CONFLICT(key) DO UPDATE SET value=excluded.value")
        .execute(&pool)
        .await;
    Ok(pool)
}

/// Waktu sekarang format legacy (ISO-8601 UTC dengan Z).
pub fn now_iso() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Baca settings dari DB (baris id=1) sebagai blob JSON mentah.
pub async fn get_settings_blob(pool: &SqlitePool) -> Result<String> {
    let row: Option<(String,)> = sqlx::query_as("SELECT data FROM settings WHERE id=1")
        .fetch_optional(pool)
        .await?;
    match row {
        Some((data,)) => Ok(data),
        None => {
            sqlx::query("INSERT INTO settings(id,data) VALUES(1,'{}')")
                .execute(pool)
                .await?;
            Ok("{}".to_string())
        }
    }
}

/// Baca settings bertipe (merge default Rust dengan blob legacy).
pub async fn get_settings(pool: &SqlitePool) -> Result<Settings> {
    Ok(Settings::from_blob(&get_settings_blob(pool).await?))
}

/// Simpan settings + catat perubahan ke settingsHistory dan auditLog (hash-chain).
pub async fn save_settings(pool: &SqlitePool, new: &Settings, actor: &str, ip: &str) -> Result<()> {
    let old_blob = get_settings_blob(pool).await?;
    let old: Value = serde_json::from_str(&old_blob).unwrap_or(json!({}));
    let new_blob = new.to_blob();
    let new_val: Value = serde_json::from_str(&new_blob).unwrap_or(json!({}));
    sqlx::query("UPDATE settings SET data=? WHERE id=1")
        .bind(&new_blob)
        .execute(pool)
        .await?;
    if let (Value::Object(o), Value::Object(n)) = (&old, &new_val) {
        for (k, v) in n {
            let before = o.get(k).map(|x| x.to_string()).unwrap_or_default();
            let after = v.to_string();
            if before != after && k != "passwordHash" {
                let _ = sqlx::query("INSERT INTO settingsHistory(key,oldValue,newValue,source,at) VALUES(?,?,?,?,?)")
                    .bind(k)
                    .bind(&before)
                    .bind(&after)
                    .bind("rust-api")
                    .bind(now_iso())
                    .execute(pool)
                    .await;
            }
        }
    }
    write_audit(
        pool,
        actor,
        "settings.update",
        "settings",
        &old_blob,
        &new_blob,
        ip,
    )
    .await?;
    Ok(())
}

/// Audit log dengan hash-chain (prevHash/entryHash SHA-256 seperti legacy).
pub async fn write_audit(
    pool: &SqlitePool,
    actor: &str,
    action: &str,
    target: &str,
    before: &str,
    after: &str,
    ip: &str,
) -> Result<()> {
    let prev: Option<(String,)> =
        sqlx::query_as("SELECT entryHash FROM auditLog ORDER BY id DESC LIMIT 1")
            .fetch_optional(pool)
            .await?;
    let prev_hash = prev.map(|r| r.0).unwrap_or_default();
    let ts = now_iso();
    let raw = format!("{prev_hash}|{ts}|{actor}|{action}|{target}|{after}");
    let hash = nine_router_core::auth::lookup_hash(&raw);
    sqlx::query("INSERT INTO auditLog(timestamp,actor,action,target,beforeJSON,afterJSON,ip,prevHash,entryHash) VALUES(?,?,?,?,?,?,?,?,?)")
        .bind(&ts)
        .bind(actor)
        .bind(action)
        .bind(target)
        .bind(before)
        .bind(after)
        .bind(ip)
        .bind(&prev_hash)
        .bind(&hash)
        .execute(pool)
        .await?;
    Ok(())
}

/// Catat securityLog (login gagal, rate-limit kena, dsb).
#[allow(clippy::too_many_arguments)]
pub async fn write_security_log(
    pool: &SqlitePool,
    typ: &str,
    severity: &str,
    ip: &str,
    actor: &str,
    method: &str,
    path: &str,
    status: i64,
    detail: &str,
    ua: &str,
) -> Result<()> {
    sqlx::query("INSERT INTO securityLog(at,type,severity,ip,actor,method,path,status,detail,userAgent) VALUES(?,?,?,?,?,?,?,?,?,?)")
        .bind(now_iso())
        .bind(typ)
        .bind(severity)
        .bind(ip)
        .bind(actor)
        .bind(method)
        .bind(path)
        .bind(status)
        .bind(detail)
        .bind(ua)
        .execute(pool)
        .await?;
    Ok(())
}

// ---------- KV ----------

pub async fn kv_get(pool: &SqlitePool, scope: &str, key: &str) -> Result<Option<Value>> {
    let row: Option<(String,)> = sqlx::query_as("SELECT value FROM kv WHERE scope=? AND key=?")
        .bind(scope)
        .bind(key)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|r| serde_json::from_str(&r.0).unwrap_or(Value::String(r.0))))
}

pub async fn kv_set(pool: &SqlitePool, scope: &str, key: &str, value: &Value) -> Result<()> {
    sqlx::query("INSERT INTO kv(scope,key,value) VALUES(?,?,?) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value")
        .bind(scope)
        .bind(key)
        .bind(value.to_string())
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn kv_list_scope(pool: &SqlitePool, scope: &str) -> Result<BTreeMap<String, Value>> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT key,value FROM kv WHERE scope=? ORDER BY key")
            .bind(scope)
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(k, v)| (k, serde_json::from_str(&v).unwrap_or(Value::String(v))))
        .collect())
}

pub async fn kv_delete(pool: &SqlitePool, scope: &str, key: &str) -> Result<()> {
    sqlx::query("DELETE FROM kv WHERE scope=? AND key=?")
        .bind(scope)
        .bind(key)
        .execute(pool)
        .await?;
    Ok(())
}

// ---------- Row types ----------

/// Baris apiKeys (kolom lebar legacy; field tak dikenal tetap aman karena query eksplisit).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ApiKeyRow {
    pub id: String,
    pub key: String,
    pub name: Option<String>,
    #[sqlx(rename = "machineId")]
    pub machine_id: Option<String>,
    #[sqlx(rename = "isActive")]
    pub is_active: Option<i64>,
    #[sqlx(rename = "createdAt")]
    pub created_at: String,
    #[sqlx(rename = "rateLimitRPM")]
    pub rate_limit_rpm: Option<i64>,
    #[sqlx(rename = "rateLimitTPM")]
    pub rate_limit_tpm: Option<i64>,
    #[sqlx(rename = "rateLimitConcurrency")]
    pub rate_limit_concurrency: Option<i64>,
    #[sqlx(rename = "tokenQuota")]
    pub token_quota: Option<i64>,
    #[sqlx(rename = "expiresAt")]
    pub expires_at: Option<String>,
    #[sqlx(rename = "lastUsedAt")]
    pub last_used_at: Option<String>,
    #[sqlx(rename = "usedCount")]
    pub used_count: Option<i64>,
    #[sqlx(rename = "hiddenModels")]
    pub hidden_models: Option<String>,
    #[sqlx(rename = "accessRestricted")]
    pub access_restricted: Option<i64>,
    #[sqlx(rename = "accessAllow")]
    pub access_allow: Option<String>,
    pub permissions: Option<String>,
    #[sqlx(rename = "ipWhitelist")]
    pub ip_whitelist: Option<String>,
    #[sqlx(rename = "requestLimit")]
    pub request_limit: Option<i64>,
    #[sqlx(rename = "usedRequests")]
    pub used_requests: Option<i64>,
    #[sqlx(rename = "limitMicros")]
    pub limit_micros: Option<i64>,
    #[sqlx(rename = "costSpent")]
    pub cost_spent: Option<f64>,
    #[sqlx(rename = "dailyCostLimit")]
    pub daily_cost_limit: Option<f64>,
    #[sqlx(rename = "planId")]
    pub plan_id: Option<String>,
}

impl ApiKeyRow {
    pub fn is_active(&self) -> bool {
        self.is_active.unwrap_or(1) != 0
    }
    /// Cek kedaluwarsa (kolom expiresAt ISO; kosong = tidak kedaluwarsa).
    pub fn is_expired(&self) -> bool {
        match &self.expires_at {
            Some(s) if !s.trim().is_empty() => s.as_str() < now_iso().as_str(),
            _ => false,
        }
    }
    pub fn hidden_models_list(&self) -> Vec<String> {
        parse_string_list(self.hidden_models.as_deref())
    }
    pub fn allowed_models(&self) -> Option<Vec<String>> {
        let raw = self.access_allow.clone().filter(|s| !s.trim().is_empty())?;
        Some(parse_string_list(Some(&raw)))
    }
}

/// Parse daftar string dari JSON array atau teks comma-separated (format legacy bervariasi).
pub fn parse_string_list(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else { return Vec::new() };
    let raw = raw.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    if raw.starts_with('[') {
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) {
            return items
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect();
        }
    }
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Baris providerConnections.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ConnectionRow {
    pub id: String,
    pub provider: String,
    #[sqlx(rename = "authType")]
    pub auth_type: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub priority: Option<i64>,
    #[sqlx(rename = "isActive")]
    pub is_active: Option<i64>,
    pub data: String,
    #[sqlx(rename = "createdAt")]
    pub created_at: String,
    #[sqlx(rename = "updatedAt")]
    pub updated_at: String,
    #[sqlx(rename = "lastUsedAt")]
    pub last_used_at: Option<String>,
    #[sqlx(rename = "consecutiveUseCount")]
    pub consecutive_use_count: Option<i64>,
    #[sqlx(rename = "disabledReason")]
    pub disabled_reason: Option<String>,
    #[sqlx(rename = "disabledAt")]
    pub disabled_at: Option<String>,
}

impl ConnectionRow {
    pub fn is_active(&self) -> bool {
        self.is_active.unwrap_or(1) != 0
    }
    pub fn data_value(&self) -> Value {
        serde_json::from_str(&self.data).unwrap_or(json!({}))
    }
}

/// Baris providerNodes (provider custom/openai-compatible).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct NodeRow {
    pub id: String,
    #[sqlx(rename = "type")]
    pub node_type: Option<String>,
    pub name: Option<String>,
    pub data: String,
    #[sqlx(rename = "createdAt")]
    pub created_at: String,
    #[sqlx(rename = "updatedAt")]
    pub updated_at: String,
    #[sqlx(rename = "rpmLimit")]
    pub rpm_limit: Option<i64>,
    #[sqlx(rename = "tpmLimit")]
    pub tpm_limit: Option<i64>,
    #[sqlx(rename = "concurrencyLimit")]
    pub concurrency_limit: Option<i64>,
    #[sqlx(rename = "tokenQuota")]
    pub token_quota: Option<i64>,
}

impl NodeRow {
    pub fn data_value(&self) -> Value {
        serde_json::from_str(&self.data).unwrap_or(json!({}))
    }
}

/// Baris combos (fallback chain).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ComboRow {
    pub id: String,
    pub name: String,
    pub kind: Option<String>,
    pub models: String,
    #[sqlx(rename = "createdAt")]
    pub created_at: String,
    #[sqlx(rename = "updatedAt")]
    pub updated_at: String,
    #[sqlx(rename = "budgetLimitMicros")]
    pub budget_limit_micros: Option<i64>,
    #[sqlx(rename = "budgetPeriod")]
    pub budget_period: Option<String>,
    #[sqlx(rename = "matchRules")]
    pub match_rules: Option<String>,
}

impl ComboRow {
    pub fn models_list(&self) -> Vec<String> {
        parse_string_list(Some(&self.models))
    }
}

/// Baris proxyPools.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ProxyPoolRow {
    pub id: String,
    #[sqlx(rename = "isActive")]
    pub is_active: Option<i64>,
    #[sqlx(rename = "testStatus")]
    pub test_status: Option<String>,
    pub data: String,
    #[sqlx(rename = "createdAt")]
    pub created_at: String,
    #[sqlx(rename = "updatedAt")]
    pub updated_at: String,
}

impl ProxyPoolRow {
    pub fn data_value(&self) -> Value {
        serde_json::from_str(&self.data).unwrap_or(json!({}))
    }
    pub fn is_active(&self) -> bool {
        self.is_active.unwrap_or(1) != 0
    }
}

// ---------- Usage ----------

/// Catatan satu request gateway ke usageHistory + usageDaily.
#[allow(clippy::too_many_arguments)]
pub async fn insert_usage(
    pool: &SqlitePool,
    timestamp: &str,
    provider: Option<&str>,
    model: Option<&str>,
    connection_id: Option<&str>,
    api_key_id: Option<&str>,
    endpoint: &str,
    prompt_tokens: i64,
    completion_tokens: i64,
    cost: f64,
    status: &str,
    meta: &Value,
) -> Result<()> {
    sqlx::query("INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(timestamp)
        .bind(provider)
        .bind(model)
        .bind(connection_id)
        .bind(api_key_id)
        .bind(endpoint)
        .bind(prompt_tokens)
        .bind(completion_tokens)
        .bind(cost)
        .bind(status)
        .bind(json!({"prompt_tokens":prompt_tokens,"completion_tokens":completion_tokens}).to_string())
        .bind(meta.to_string())
        .execute(pool)
        .await?;
    // usageDaily: akumulasi per hari (dateKey = YYYY-MM-DD UTC).
    let day = &timestamp[..10.min(timestamp.len())];
    let existing: Option<(String,)> = sqlx::query_as("SELECT data FROM usageDaily WHERE dateKey=?")
        .bind(day)
        .fetch_optional(pool)
        .await?;
    let mut agg: Value = existing
        .map(|r| serde_json::from_str(&r.0).unwrap_or(json!({})))
        .unwrap_or(json!({}));
    let bump = |agg: &mut Value, k: &str, delta: f64| {
        let cur = agg.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
        agg[k] = json!(cur + delta);
    };
    bump(&mut agg, "requests", 1.0);
    bump(&mut agg, "promptTokens", prompt_tokens as f64);
    bump(&mut agg, "completionTokens", completion_tokens as f64);
    bump(&mut agg, "cost", cost);
    sqlx::query("INSERT INTO usageDaily(dateKey,data) VALUES(?,?) ON CONFLICT(dateKey) DO UPDATE SET data=excluded.data")
        .bind(day)
        .bind(agg.to_string())
        .execute(pool)
        .await?;
    Ok(())
}

/// Total token (prompt+completion) seumur hidup untuk satu apiKey (untuk tokenQuota).
pub async fn key_lifetime_tokens(pool: &SqlitePool, api_key_id: &str) -> i64 {
    let row: Option<(i64,)> = sqlx::query_as(
        "SELECT COALESCE(SUM(promptTokens+completionTokens),0) FROM usageHistory WHERE apiKey=?",
    )
    .bind(api_key_id)
    .fetch_optional(pool)
    .await
    .unwrap_or(None);
    row.map(|r| r.0).unwrap_or(0)
}

/// Buat notifikasi (dedupeKey unik parsial di DB legacy).
pub async fn insert_notification(
    pool: &SqlitePool,
    typ: &str,
    severity: &str,
    title: &str,
    body: &str,
    dedupe_key: &str,
) -> Result<()> {
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT OR IGNORE INTO notifications(id,at,dedupeKey,type,severity,title,body) VALUES(?,?,?,?,?,?,?)")
        .bind(&id)
        .bind(now_iso())
        .bind(dedupe_key)
        .bind(typ)
        .bind(severity)
        .bind(title)
        .bind(body)
        .execute(pool)
        .await?;
    Ok(())
}
