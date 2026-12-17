//! Model catalog: parsing `model-catalog.json` legacy (format v0/v2/v3) menjadi struktur internal.
//! Format v3 (terbaru di mesin ini): `{v, etag, syncedAt, models: {"alias:model": {vision,pdf,audioInput,videoInput}}, providers: {...}, prices: {...}}`.
//! Harga disimpan mentah sebagai Value agar bentuk upstream tidak hilang.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// Satu entri model ternormalisasi.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogModel {
    /// "alias/model" — sama dengan id yang dipakai client di /v1/models.
    pub id: String,
    pub provider_alias: String,
    pub model_id: String,
    #[serde(default)]
    pub vision: bool,
    #[serde(default)]
    pub pdf: bool,
    #[serde(default)]
    pub audio_input: bool,
    #[serde(default)]
    pub video_input: bool,
    /// Harga mentah dari catalog bila ada (bentuk legacy dipertahankan).
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub price: Value,
}

/// Catalog ternormalisasi + metadata mentah.
#[derive(Debug, Clone, Default)]
pub struct ModelCatalog {
    pub models: Vec<CatalogModel>,
    pub providers: HashMap<String, Value>,
    pub prices: HashMap<String, Value>,
    pub synced_at_ms: i64,
    pub etag: String,
}

impl ModelCatalog {
    /// Parse isi file model-catalog.json (semua versi). Mengembalikan catalog kosong untuk input tak dikenal.
    pub fn parse(raw: &Value) -> Self {
        let mut out = ModelCatalog {
            synced_at_ms: raw.get("syncedAt").and_then(|v| v.as_i64()).unwrap_or(0),
            etag: raw
                .get("etag")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            ..Default::default()
        };
        if let Some(providers) = raw.get("providers").and_then(|v| v.as_object()) {
            for (k, v) in providers {
                out.providers.insert(k.clone(), v.clone());
            }
        }
        if let Some(prices) = raw.get("prices").and_then(|v| v.as_object()) {
            for (k, v) in prices {
                out.prices.insert(k.clone(), v.clone());
            }
        }
        let Some(models) = raw.get("models") else {
            return out;
        };
        // Bentuk object-map (v3) dan array (v0/v2 sebagian build).
        match models {
            Value::Object(map) => {
                for (full_id, meta) in map {
                    // Kunci memakai ":" atau "/" sebagai pemisah alias/model.
                    let (alias, model_id) = split_catalog_id(full_id);
                    out.models.push(CatalogModel {
                        id: format!("{alias}/{model_id}"),
                        price: out.prices.get(full_id).cloned().unwrap_or(Value::Null),
                        provider_alias: alias.to_string(),
                        model_id: model_id.to_string(),
                        vision: meta
                            .get("vision")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        pdf: meta.get("pdf").and_then(|v| v.as_bool()).unwrap_or(false),
                        audio_input: meta
                            .get("audioInput")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        video_input: meta
                            .get("videoInput")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                    });
                }
            }
            Value::Array(items) => {
                for item in items {
                    let raw_id = item
                        .get("id")
                        .or_else(|| item.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    if raw_id.is_empty() {
                        continue;
                    }
                    let (alias, model_id) = split_catalog_id(raw_id);
                    out.models.push(CatalogModel {
                        id: format!("{alias}/{model_id}"),
                        price: item.get("price").cloned().unwrap_or(Value::Null),
                        provider_alias: alias.to_string(),
                        model_id: model_id.to_string(),
                        vision: item
                            .get("vision")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        pdf: item.get("pdf").and_then(|v| v.as_bool()).unwrap_or(false),
                        audio_input: item
                            .get("audioInput")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        video_input: item
                            .get("videoInput")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                    });
                }
            }
            _ => {}
        }
        out.models.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Parse dari teks JSON file.
    pub fn from_json_text(text: &str) -> Self {
        match serde_json::from_str::<Value>(text) {
            Ok(v) => Self::parse(&v),
            Err(_) => Self::default(),
        }
    }

    /// Estimasi biaya USD untuk satu request dari harga catalog.
    /// Legacy menyimpan harga dalam berbagai bentuk; mendukung {input,output} per 1M token (USD)
    /// dan {prompt,completion} — selain itu biaya 0 (tidak dikarang).
    pub fn estimate_cost_usd(
        &self,
        full_model_id: &str,
        prompt_tokens: i64,
        completion_tokens: i64,
    ) -> f64 {
        let price = self
            .prices
            .get(full_model_id)
            .or_else(|| {
                // Kunci catalog bisa memakai ":" — coba varian alias:model.
                let colon = full_model_id.replacen('/', ":", 1);
                self.prices.get(&colon)
            })
            .cloned()
            .unwrap_or(Value::Null);
        let in_price = price
            .get("input")
            .or_else(|| price.get("prompt"))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let out_price = price
            .get("output")
            .or_else(|| price.get("completion"))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        (prompt_tokens.max(0) as f64 * in_price + completion_tokens.max(0) as f64 * out_price)
            / 1_000_000.0
    }
}

/// Pisahkan "alias:model" atau "alias/model" (pemissah pertama). Tanpa pemisah: alias kosong.
pub fn split_catalog_id(id: &str) -> (&str, &str) {
    let id = id.trim();
    if let Some(pos) = id.find(':') {
        // Hindari memotong URL (mis. "http://") — model id tidak mengandung "://".
        if !id[..pos].contains('/') {
            return (&id[..pos], &id[pos + 1..]);
        }
    }
    match id.find('/') {
        Some(pos) => (&id[..pos], &id[pos + 1..]),
        None => ("", id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_v3_object_map() {
        let raw = serde_json::json!({
            "v":3, "syncedAt": 123,
            "models": {"kr:claude-sonnet-4.5": {"vision": true}, "ocg:deepseek-flash": {}},
            "providers": {"kr": {"name": "Kiro"}},
            "prices": {"kr:claude-sonnet-4.5": {"input": 3.0, "output": 15.0}}
        });
        let c = ModelCatalog::parse(&raw);
        assert_eq!(c.models.len(), 2);
        assert_eq!(c.models[0].id, "kr/claude-sonnet-4.5");
        assert!(
            (c.estimate_cost_usd("kr/claude-sonnet-4.5", 1_000_000, 500_000) - 10.5).abs() < 1e-9
        );
    }
}
