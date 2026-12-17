//! Perakitan router axum: dashboard API (/api/*), gateway (/v1, /api/v1, alias lama),
//! Gemini (/v1beta), frontend SPA, middleware (secure headers, CORS, rate-limit auth, gzip).

pub mod auth;
pub mod cli_tools;
pub mod combos;
pub mod gateway_routes;
pub mod keys;
pub mod misc;
pub mod models;
pub mod oauth;
pub mod providers;
pub mod settings;
pub mod usage;

use crate::state::AppState;
use crate::util::real_ip;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use serde_json::json;
use std::net::SocketAddr;
use tower_http::compression::CompressionLayer;
use tower_http::cors::{Any, CorsLayer};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::set_header::SetResponseHeaderLayer;

async fn auth_rate_limit_mw(State(state): State<AppState>, req: Request, next: Next) -> Response {
    if req.uri().path() == "/api/auth/login" {
        let peer = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0);
        let ip = real_ip(req.headers(), peer);
        if !state
            .check_rate(&format!("auth-attempt:{ip}"), 30, 0, 0)
            .await
        {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"success": false, "error": "too many login attempts"})),
            )
                .into_response();
        }
    }
    next.run(req).await
}

async fn fallback_handler(req: Request) -> Response {
    let path = req.uri().path();
    if path.starts_with("/api/") || path.starts_with("/v1/") || path.starts_with("/v1beta") {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"success": false, "error": "not found"})),
        )
            .into_response();
    }
    crate::frontend::index().await
}

fn gateway_router() -> Router<AppState> {
    Router::new()
        .route("/", get(gateway_routes::gateway_root))
        .route("/models", get(gateway_routes::list_models))
        .route("/models/info", get(gateway_routes::models_info))
        .route("/models/{*rest}", get(gateway_routes::model_info))
        .route("/chat/completions", post(gateway_routes::chat_completions))
        .route("/api/chat", post(gateway_routes::chat_completions))
        .route("/messages", post(gateway_routes::anthropic_messages))
        .route("/messages/count_tokens", post(gateway_routes::count_tokens))
        .route("/responses", post(gateway_routes::responses))
        .route(
            "/responses/compact",
            post(gateway_routes::responses_compact),
        )
        .route("/embeddings", post(gateway_routes::embeddings))
        .route(
            "/images/generations",
            post(gateway_routes::images_generations),
        )
        .route("/audio/speech", post(gateway_routes::audio_speech))
        .route(
            "/audio/transcriptions",
            post(gateway_routes::audio_transcriptions),
        )
        .route("/audio/voices", get(gateway_routes::audio_voices))
        .route(
            "/videos/generations",
            post(gateway_routes::videos_generations),
        )
        .route("/videos/edits", post(gateway_routes::videos_edits))
        .route(
            "/videos/extensions",
            post(gateway_routes::videos_extensions),
        )
        .route("/videos/{id}/content", get(gateway_routes::video_content))
        .route("/videos/{id}", get(gateway_routes::video_get))
        .route("/search", post(gateway_routes::search))
        .route("/web/fetch", post(gateway_routes::web_fetch))
        .route("/systemone", post(gateway_routes::systemone))
}

fn gemini_router() -> Router<AppState> {
    Router::new()
        .route("/models", get(gateway_routes::gemini_list_models))
        .route(
            "/models/{*rest}",
            get(gateway_routes::gemini_model_info).post(gateway_routes::gemini_generate),
        )
}

/// Bangun router lengkap dengan state dan middleware.
pub async fn build_router(state: AppState) -> Router {
    let settings_snapshot = state.settings.read().await.clone();
    let cors_origins = settings_snapshot.cors_origins.clone();
    let cors = if cors_origins.trim() == "*" || cors_origins.trim().is_empty() {
        CorsLayer::permissive()
    } else {
        let origins: Vec<String> = cors_origins
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let mut layer = CorsLayer::new().allow_methods(Any);
        for origin in &origins {
            if let Ok(parsed) = origin.parse::<axum::http::HeaderValue>() {
                layer = layer.allow_origin(parsed);
            }
        }
        layer
            .allow_headers([
                axum::http::header::AUTHORIZATION,
                axum::http::header::CONTENT_TYPE,
                axum::http::HeaderName::from_static("x-api-key"),
                axum::http::HeaderName::from_static("x-9r-cli-token"),
            ])
            .allow_credentials(true)
    };

    let api = Router::new()
        // health / version / meta
        .route("/api/health", get(misc::health))
        .route("/api/version", get(misc::version))
        .route("/api/version/update", post(misc::version_update))
        .route("/api/version/shutdown", post(misc::shutdown))
        .route("/api/shutdown", post(misc::shutdown))
        .route("/api/locale", get(misc::locale_get).post(misc::locale_post))
        .route("/api/tags", get(models::tags))
        .route("/api/openapi.json", get(misc::openapi_json))
        .route("/api/docs", get(misc::api_docs))
        // auth
        .route("/api/auth/login", post(auth::login))
        .route("/api/auth/logout", post(auth::logout))
        .route("/api/auth/status", get(auth::status))
        .route("/api/auth/reset-password", post(auth::reset_password))
        .route("/api/init", get(auth::init_get).post(auth::init_post))
        .route("/api/auth/oidc/start", get(auth::oidc_start))
        .route("/api/auth/oidc/callback", get(auth::oidc_callback))
        .route("/api/auth/oidc/test", post(auth::oidc_test))
        .route("/api/auth/saml/metadata", get(auth::saml_metadata))
        .route("/api/auth/saml/start", get(auth::saml_start))
        .route("/api/auth/saml/acs", post(auth::saml_acs))
        .route("/api/auth/saml/test", post(auth::saml_test))
        // settings
        .route(
            "/api/settings",
            get(settings::get_settings).patch(settings::patch_settings),
        )
        .route("/api/settings/require-login", get(auth::require_login))
        .route(
            "/api/settings/database",
            get(settings::database_info).post(settings::database_action),
        )
        .route("/api/settings/proxy-test", post(settings::proxy_test))
        // keys & plans
        .route("/api/keys", get(keys::list_keys).post(keys::create_key))
        .route(
            "/api/keys/{id}",
            get(keys::get_key)
                .patch(keys::update_key)
                .delete(keys::delete_key),
        )
        .route("/api/plans", get(keys::list_plans).post(keys::create_plan))
        .route("/api/plans/{id}", axum::routing::delete(keys::delete_plan))
        // providers
        .route(
            "/api/providers",
            get(providers::list_providers).post(providers::create_provider),
        )
        .route("/api/providers/client", get(providers::providers_client))
        .route(
            "/api/providers/suggested-models",
            get(providers::suggested_models),
        )
        .route(
            "/api/providers/kilo/free-models",
            get(providers::kilo_free_models),
        )
        .route(
            "/api/providers/validate",
            post(providers::validate_provider),
        )
        .route("/api/providers/test-batch", post(providers::test_batch))
        .route(
            "/api/providers/web-login",
            post(providers::web_login_unsupported),
        )
        .route(
            "/api/providers/{id}",
            get(providers::get_provider)
                .patch(providers::update_provider)
                .delete(providers::delete_provider),
        )
        .route(
            "/api/providers/{id}/models",
            get(providers::provider_models),
        )
        .route(
            "/api/providers/{id}/test-models",
            get(providers::provider_test_models),
        )
        .route("/api/providers/{id}/test", post(providers::test_provider))
        .route(
            "/api/providers/{id}/overrides",
            get(providers::get_overrides).post(providers::set_overrides),
        )
        // provider nodes
        .route(
            "/api/provider-nodes",
            get(providers::list_nodes).post(providers::create_node),
        )
        .route(
            "/api/provider-nodes/validate",
            post(providers::validate_node),
        )
        .route(
            "/api/provider-nodes/{id}",
            axum::routing::patch(providers::update_node).delete(providers::delete_node),
        )
        // proxy pools
        .route(
            "/api/proxy-pools",
            get(providers::list_proxy_pools).post(providers::create_proxy_pool),
        )
        .route(
            "/api/proxy-pools/cloudflare-deploy",
            post(providers::deploy_proxy_pool_unsupported),
        )
        .route(
            "/api/proxy-pools/deno-deploy",
            post(providers::deploy_proxy_pool_unsupported),
        )
        .route(
            "/api/proxy-pools/netlify-deploy",
            post(providers::deploy_proxy_pool_unsupported),
        )
        .route(
            "/api/proxy-pools/vercel-deploy",
            post(providers::deploy_proxy_pool_unsupported),
        )
        .route(
            "/api/proxy-pools/{id}/test",
            post(providers::test_proxy_pool),
        )
        .route(
            "/api/proxy-pools/{id}",
            axum::routing::patch(providers::update_proxy_pool).delete(providers::delete_proxy_pool),
        )
        // oauth spesifik (statis didahulukan matchit)
        .route(
            "/api/oauth/codex/import-token",
            post(oauth::codex_import_token),
        )
        .route(
            "/api/oauth/codex/bulk-import",
            post(oauth::codex_bulk_import),
        )
        .route(
            "/api/oauth/commandcode/auto-import",
            post(oauth::auto_import_commandcode),
        )
        .route("/api/oauth/cursor/import", post(oauth::cursor_import))
        .route(
            "/api/oauth/cursor/auto-import",
            post(oauth::auto_import_cursor),
        )
        .route("/api/oauth/gitlab/pat", post(oauth::gitlab_pat))
        .route(
            "/api/oauth/grok-cli/bulk-import",
            post(oauth::grok_bulk_import),
        )
        .route("/api/oauth/iflow/cookie", post(oauth::iflow_cookie))
        .route("/api/oauth/kiro/api-key", post(oauth::kiro_api_key))
        .route("/api/oauth/kiro/import", post(oauth::kiro_import))
        .route(
            "/api/oauth/kiro/import-cli-proxy",
            post(oauth::auto_import_kiro),
        )
        .route("/api/oauth/kiro/auto-import", post(oauth::auto_import_kiro))
        .route(
            "/api/oauth/kiro/social-authorize",
            post(oauth::kiro_social_authorize),
        )
        .route(
            "/api/oauth/kiro/social-exchange",
            post(oauth::kiro_social_exchange),
        )
        .route(
            "/api/oauth/xiaomi-mimo/api-key",
            post(oauth::xiaomi_api_key),
        )
        .route(
            "/api/oauth/xiaomi-mimo/auto-import",
            post(oauth::auto_import_xiaomi),
        )
        .route(
            "/api/oauth/xiaomi-mimo/login/start",
            get(oauth::xiaomi_login_start),
        )
        .route(
            "/api/oauth/xiaomi-mimo/login/status",
            get(oauth::xiaomi_login_status),
        )
        .route(
            "/api/oauth/xiaomi-mimo/login/callback",
            get(oauth::xiaomi_login_callback),
        )
        .route("/api/oauth/zed/import", post(oauth::zed_import))
        .route("/api/oauth/zed/auto-import", post(oauth::auto_import_zed))
        .route(
            "/api/oauth/{provider}/authorize",
            get(oauth::authorize_get).post(oauth::authorize),
        )
        .route("/api/oauth/{provider}/{action}", post(oauth::oauth_action))
        // combos
        .route(
            "/api/combos",
            get(combos::list_combos).post(combos::create_combo),
        )
        .route("/api/combos/presets", get(combos::combo_presets))
        .route(
            "/api/combos/{id}",
            get(combos::get_combo)
                .patch(combos::update_combo)
                .delete(combos::delete_combo),
        )
        // models
        .route("/api/models", get(models::list_models))
        .route("/api/models/availability", get(models::models_availability))
        .route(
            "/api/models/catalog-sync",
            get(models::catalog_sync_get).post(models::catalog_sync_post),
        )
        .route(
            "/api/models/custom",
            post(models::upsert_custom_model).delete(models::delete_custom_model),
        )
        .route(
            "/api/models/alias",
            post(models::upsert_model_alias).delete(models::delete_model_alias),
        )
        .route(
            "/api/models/disabled",
            get(models::get_disabled).post(models::set_disabled),
        )
        .route("/api/models/test", post(models::test_model))
        .route(
            "/api/pricing",
            get(models::get_pricing).post(models::set_pricing),
        )
        .route("/api/quota/free-tier", get(usage::free_tier_list))
        .route("/api/token-saver/stats", get(usage::token_saver_stats))
        // usage
        .route("/api/usage/stats", get(usage::usage_stats))
        .route("/api/usage/history", get(usage::usage_history))
        .route("/api/usage/chart", get(usage::usage_chart))
        .route("/api/usage/logs", get(usage::usage_logs))
        .route("/api/usage/providers", get(usage::usage_providers))
        .route("/api/usage/request-details", get(usage::request_details))
        .route("/api/usage/request-logs", get(usage::request_logs))
        .route("/api/usage/stream", get(usage::usage_stream))
        .route(
            "/api/usage/{connectionId}/claude-reset",
            post(usage::quota_reset_unsupported),
        )
        .route(
            "/api/usage/{connectionId}/codex-reset-credits",
            post(usage::quota_reset_unsupported),
        )
        .route("/api/usage/{connectionId}", get(usage::usage_by_connection))
        // notifications / webhooks / teams / observability (additive dari tabel legacy)
        .route(
            "/api/notifications",
            get(usage::list_notifications).post(usage::create_notification),
        )
        .route(
            "/api/notifications/read-all",
            post(usage::read_all_notifications),
        )
        .route(
            "/api/notifications/{id}/read",
            post(usage::read_notification),
        )
        .route(
            "/api/webhooks",
            get(usage::list_webhooks).post(usage::create_webhook),
        )
        .route(
            "/api/webhooks/{id}",
            axum::routing::delete(usage::delete_webhook),
        )
        .route(
            "/api/teams",
            get(usage::list_teams).post(usage::create_team),
        )
        .route("/api/teams/{id}", axum::routing::delete(usage::delete_team))
        .route("/api/audit-log", get(usage::list_audit))
        .route("/api/security-log", get(usage::list_security))
        .route("/api/guardrails", get(usage::list_guardrails))
        // cli tools
        .route("/api/cli-tools/all-statuses", get(cli_tools::all_statuses))
        .route(
            "/api/cli-tools/claude-settings",
            get(cli_tools::claude_get).post(cli_tools::claude_post),
        )
        .route(
            "/api/cli-tools/codex-settings",
            get(cli_tools::codex_get).post(cli_tools::codex_post),
        )
        .route(
            "/api/cli-tools/opencode-settings",
            get(cli_tools::opencode_get).post(cli_tools::opencode_post),
        )
        .route(
            "/api/cli-tools/droid-settings",
            get(cli_tools::droid_get).post(cli_tools::droid_post),
        )
        .route(
            "/api/cli-tools/crush-settings",
            get(cli_tools::crush_get).post(cli_tools::crush_post),
        )
        .route(
            "/api/cli-tools/cline-settings",
            get(cli_tools::cline_get).post(cli_tools::cline_post),
        )
        .route(
            "/api/cli-tools/pi-settings",
            get(cli_tools::pi_get).post(cli_tools::pi_post),
        )
        .route(
            "/api/cli-tools/kilo-settings",
            get(cli_tools::kilo_get).post(cli_tools::kilo_post),
        )
        .route(
            "/api/cli-tools/omp-settings",
            get(cli_tools::omp_get).post(cli_tools::omp_post),
        )
        .route(
            "/api/cli-tools/antigravity-mitm",
            get(cli_tools::antigravity_mitm_get).post(cli_tools::antigravity_mitm_post),
        )
        .route(
            "/api/cli-tools/antigravity-mitm/alias",
            post(cli_tools::antigravity_mitm_alias),
        )
        .route(
            "/api/cli-tools/codex-profiles",
            get(cli_tools::codex_profiles_get).post(cli_tools::codex_profiles_post),
        )
        .route(
            "/api/cli-tools/hermes-profiles",
            get(cli_tools::hermes_profiles_get).post(cli_tools::hermes_profiles_post),
        )
        .route(
            "/api/cli-tools/cowork-settings",
            get(cli_tools::cowork_settings_get).post(cli_tools::cowork_settings_post),
        )
        .route(
            "/api/cli-tools/cowork-mcp-registry",
            get(cli_tools::cowork_mcp_registry),
        )
        .route(
            "/api/cli-tools/cowork-mcp-tools",
            get(cli_tools::cowork_mcp_tools),
        )
        .route(
            "/api/cli-tools/devin-settings",
            get(cli_tools::generic_tool_settings).post(cli_tools::generic_tool_settings),
        )
        .route(
            "/api/cli-tools/forge-settings",
            get(cli_tools::generic_tool_settings).post(cli_tools::generic_tool_settings),
        )
        .route(
            "/api/cli-tools/grok-build-settings",
            get(cli_tools::generic_tool_settings).post(cli_tools::generic_tool_settings),
        )
        .route(
            "/api/cli-tools/jcode-settings",
            get(cli_tools::generic_tool_settings).post(cli_tools::generic_tool_settings),
        )
        .route(
            "/api/cli-tools/smelt-settings",
            get(cli_tools::generic_tool_settings).post(cli_tools::generic_tool_settings),
        )
        .route(
            "/api/cli-tools/deepseek-tui-settings",
            get(cli_tools::generic_tool_settings).post(cli_tools::generic_tool_settings),
        )
        .route(
            "/api/cli-tools/copilot-settings",
            get(cli_tools::generic_tool_settings).post(cli_tools::generic_tool_settings),
        )
        .route(
            "/api/cli-tools/openclaw-settings",
            get(cli_tools::generic_tool_settings).post(cli_tools::generic_tool_settings),
        )
        // tunnel
        .route("/api/tunnel/status", get(misc::tunnel_status))
        .route("/api/tunnel/enable", post(misc::tunnel_enable))
        .route("/api/tunnel/disable", post(misc::tunnel_disable))
        .route("/api/tunnel/tailscale-check", get(misc::tailscale_check))
        .route(
            "/api/tunnel/tailscale-enable",
            post(misc::tailscale_enable_route),
        )
        .route(
            "/api/tunnel/tailscale-disable",
            post(misc::tailscale_disable),
        )
        .route(
            "/api/tunnel/tailscale-install",
            post(misc::tailscale_install),
        )
        // headroom
        .route("/api/headroom/status", get(misc::headroom_status))
        .route("/api/headroom/start", post(misc::headroom_start))
        .route("/api/headroom/stop", post(misc::headroom_stop))
        .route("/api/headroom/restart", post(misc::headroom_restart))
        .route("/api/headroom/extras", get(misc::headroom_extras))
        .route("/api/headroom/proxy/{*path}", any(misc::headroom_proxy))
        // pxpipe
        .route("/api/pxpipe/status", get(misc::pxpipe_status))
        .route("/api/pxpipe/health", get(misc::pxpipe_health))
        .route("/api/pxpipe/start", post(misc::pxpipe_start))
        .route("/api/pxpipe/stop", post(misc::pxpipe_stop))
        .route("/api/pxpipe/restart", post(misc::pxpipe_restart))
        .route("/api/pxpipe/install", post(misc::pxpipe_install))
        .route("/api/pxpipe/logs", get(misc::pxpipe_logs))
        .route("/api/pxpipe/stats", get(misc::pxpipe_stats))
        // translator
        .route("/api/translator/load", get(misc::translator_load))
        .route("/api/translator/save", post(misc::translator_save))
        .route(
            "/api/translator/translate",
            post(misc::translator_translate),
        )
        .route("/api/translator/send", post(misc::translator_send))
        .route(
            "/api/translator/console-logs",
            get(misc::translator_console_logs),
        )
        .route(
            "/api/translator/console-logs/stream",
            get(misc::translator_console_stream),
        )
        // mcp
        .route("/api/mcp/{plugin}/sse", get(misc::mcp_sse))
        .route("/api/mcp/{plugin}/message", post(misc::mcp_message))
        // skills (Prompt Skills)
        .route("/api/skills", get(misc::list_skills).post(misc::save_skill))
        .route("/api/skills/active", post(misc::set_active_skills))
        .route(
            "/api/skills/{name}",
            get(misc::get_skill).delete(misc::delete_skill),
        )
        // mitm
        .route("/api/mitm/status", get(misc::mitm_status))
        .route("/api/mitm/enable", post(misc::mitm_enable))
        .route("/api/mitm/disable", post(misc::mitm_disable))
        .route(
            "/api/mitm/aliases",
            get(misc::mitm_aliases_get).post(misc::mitm_aliases_post),
        )
        // media tts voices
        .route(
            "/api/media-providers/tts/voices",
            get(misc::media_voices_all),
        )
        .route(
            "/api/media-providers/tts/{provider}/voices",
            get(misc::media_voices),
        )
        .route("/metrics", get(misc::metrics));

    Router::new()
        .merge(api)
        .nest("/v1", gateway_router())
        .nest("/api/v1", gateway_router())
        .nest("/v1beta", gemini_router())
        .nest("/api/v1beta", gemini_router())
        // Rewrite legacy (next.config rewrites)
        .route("/v1/v1/models", get(gateway_routes::list_models))
        .route(
            "/v1/v1/chat/completions",
            post(gateway_routes::chat_completions),
        )
        .route("/v1/v1/responses", post(gateway_routes::responses))
        .route("/v1/v1/messages", post(gateway_routes::anthropic_messages))
        .route("/codex/{*path}", post(gateway_routes::responses))
        .route("/responses", post(gateway_routes::responses))
        .route(
            "/responses/compact",
            post(gateway_routes::responses_compact),
        )
        .route("/systemone", post(gateway_routes::systemone))
        // Frontend SPA
        .route("/", get(crate::frontend::index))
        .route("/login", get(crate::frontend::index))
        .route("/landing", get(crate::frontend::index))
        .route("/callback", get(crate::frontend::index))
        .route("/dashboard", get(crate::frontend::index))
        .route("/dashboard/{*path}", get(crate::frontend::index))
        .route("/manifest.webmanifest", get(crate::frontend::manifest))
        .route("/favicon.ico", get(crate::frontend::favicon))
        .route("/sw.js", get(crate::frontend::service_worker))
        .fallback(fallback_handler)
        .layer(CompressionLayer::new())
        .layer(cors)
        .layer(RequestBodyLimitLayer::new(50 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_rate_limit_mw,
        ))
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::HeaderName::from_static("x-content-type-options"),
            axum::http::HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::HeaderName::from_static("x-frame-options"),
            axum::http::HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::HeaderName::from_static("referrer-policy"),
            axum::http::HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::HeaderName::from_static("x-9router-version"),
            axum::http::HeaderValue::from_static(env!("CARGO_PKG_VERSION")),
        ))
        .with_state(state)
}

#[allow(dead_code)]
fn _headers_unused(_h: &HeaderMap) {}
