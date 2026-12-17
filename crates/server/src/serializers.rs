//! Konversi baris DB legacy ke JSON API. Nama field mengikuti kolom DB (camelCase legacy)
//! agar dashboard & klien lama dapat membacanya. Secret koneksi hanya dikembalikan ke
//! dashboard terautentikasi (endpoint /api/providers memang khusus admin lokal).

use crate::db::{ApiKeyRow, ComboRow, ConnectionRow, NodeRow, ProxyPoolRow};
use nine_router_core::auth;
use serde_json::{json, Value};

/// Satu koneksi provider -> JSON.
pub fn connection_json(c: &ConnectionRow) -> Value {
    json!({
        "id": c.id,
        "provider": c.provider,
        "authType": c.auth_type,
        "name": c.name,
        "email": c.email,
        "priority": c.priority,
        "isActive": c.is_active(),
        "data": c.data_value(),
        "createdAt": c.created_at,
        "updatedAt": c.updated_at,
        "lastUsedAt": c.last_used_at,
        "consecutiveUseCount": c.consecutive_use_count.unwrap_or(0),
        "disabledReason": c.disabled_reason.clone().unwrap_or_default(),
        "disabledAt": c.disabled_at.clone().unwrap_or_default()
    })
}

/// Satu provider node -> JSON.
pub fn node_json(n: &NodeRow) -> Value {
    json!({
        "id": n.id,
        "type": n.node_type,
        "name": n.name,
        "data": n.data_value(),
        "createdAt": n.created_at,
        "updatedAt": n.updated_at,
        "rpmLimit": n.rpm_limit.unwrap_or(0),
        "tpmLimit": n.tpm_limit.unwrap_or(0),
        "concurrencyLimit": n.concurrency_limit.unwrap_or(0),
        "tokenQuota": n.token_quota.unwrap_or(0)
    })
}

/// Satu proxy pool -> JSON (kredensial URL/proxy di-mask sebagian).
pub fn proxy_json(p: &ProxyPoolRow) -> Value {
    let mut data = p.data_value();
    if let Value::Object(ref mut map) = data {
        for key in ["url", "proxy", "address"] {
            if let Some(Value::String(u)) = map.get(key).cloned() {
                map.insert(key.to_string(), Value::String(mask_url_credentials(&u)));
            }
        }
    }
    json!({
        "id": p.id,
        "isActive": p.is_active(),
        "testStatus": p.test_status.clone().unwrap_or_else(|| "unknown".into()),
        "data": data,
        "createdAt": p.created_at,
        "updatedAt": p.updated_at
    })
}

fn mask_url_credentials(url: &str) -> String {
    if let Some(at) = url.rfind('@') {
        if let Some(scheme) = url.find("://") {
            if at > scheme + 3 {
                return format!("{}://{}@{}", &url[..scheme + 3], "••••", &url[at + 1..]);
            }
        }
    }
    url.to_string()
}

/// Satu API key -> JSON untuk dashboard admin. Field `key` plaintext disertakan karena
/// alur connect CLI legacy membutuhkannya (reuse key); endpoint ini wajib terautentikasi dashboard.
pub fn api_key_json(k: &ApiKeyRow) -> Value {
    json!({
        "id": k.id,
        "key": k.key,
        "keyDisplay": auth::mask_key(&k.key),
        "name": k.name,
        "machineId": k.machine_id,
        "isActive": k.is_active(),
        "createdAt": k.created_at,
        "rateLimitRPM": k.rate_limit_rpm.unwrap_or(0),
        "rateLimitTPM": k.rate_limit_tpm.unwrap_or(0),
        "rateLimitConcurrency": k.rate_limit_concurrency.unwrap_or(0),
        "tokenQuota": k.token_quota.unwrap_or(0),
        "expiresAt": k.expires_at.clone().unwrap_or_default(),
        "lastUsedAt": k.last_used_at.clone().unwrap_or_default(),
        "usedCount": k.used_count.unwrap_or(0),
        "hiddenModels": k.hidden_models_list(),
        "accessRestricted": k.access_restricted.unwrap_or(0) != 0,
        "accessAllow": k.allowed_models(),
        "permissions": serde_json::from_str::<Value>(k.permissions.as_deref().unwrap_or("null")).unwrap_or(Value::Null),
        "ipWhitelist": crate::db::parse_string_list(k.ip_whitelist.as_deref()),
        "requestLimit": k.request_limit.unwrap_or(0),
        "usedRequests": k.used_requests.unwrap_or(0),
        "limitMicros": k.limit_micros.unwrap_or(0),
        "costSpent": k.cost_spent.unwrap_or(0.0),
        "dailyCostLimit": k.daily_cost_limit.unwrap_or(0.0),
        "planId": k.plan_id.clone().unwrap_or_default()
    })
}

/// Satu combo -> JSON.
pub fn combo_json(c: &ComboRow) -> Value {
    json!({
        "id": c.id,
        "name": c.name,
        "kind": c.kind,
        "models": c.models_list(),
        "createdAt": c.created_at,
        "updatedAt": c.updated_at,
        "budgetLimitMicros": c.budget_limit_micros.unwrap_or(0),
        "budgetPeriod": c.budget_period.clone().unwrap_or_default(),
        "matchRules": serde_json::from_str::<Value>(c.match_rules.as_deref().unwrap_or("[]")).unwrap_or(json!([]))
    })
}
