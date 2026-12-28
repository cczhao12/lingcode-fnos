use crate::audit::{app_log, now_ms};
use crate::backup;
use crate::config::{self, ProviderConfig, ProviderModel, RulesFile};
use crate::session::{self, Session};
use crate::AppState;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, OriginalUri, Path as AxPath, Query, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

fn json_err(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({"error": msg.into()}))).into_response()
}

fn api_and_static_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/me", get(api_me))
        .route("/api/config", get(api_get_config).put(api_put_config))
        .route("/api/config/test", post(api_config_test))
        .route("/api/providers", get(api_list_providers).post(api_create_provider))
        .route(
            "/api/providers/{id}",
            get(api_get_provider)
                .put(api_update_provider)
                .patch(api_update_provider)
                .delete(api_delete_provider),
        )
        .route("/api/providers/{id}/models", post(api_create_provider_model))
        .route(
            "/api/providers/{id}/models/{mid}",
            put(api_update_provider_model)
                .patch(api_update_provider_model)
                .delete(api_delete_provider_model),
        )
        .route(
            "/api/providers/{id}/models/{mid}/activate",
            post(api_activate_provider_model).put(api_activate_provider_model),
        )
        .route("/api/models", get(api_list_models).post(api_create_model))
        .route(
            "/api/models/{id}",
            put(api_update_model).patch(api_update_model).delete(api_delete_model),
        )
        .route(
            "/api/models/{id}/activate",
            post(api_activate_model).put(api_activate_model),
        )
        .route("/api/permission-mode", get(api_get_mode).put(api_put_mode))
        .route("/api/rules", get(api_get_rules).put(api_put_rules))
        .route("/api/rules/whitelist", post(api_add_whitelist))
        .route("/api/rules/whitelist/{id}", axum::routing::delete(api_del_whitelist))
        .route("/api/sessions", get(api_list_sessions).post(api_create_session))
        .route(
            "/api/sessions/{id}",
            get(api_get_session).delete(api_delete_session).patch(api_patch_session),
        )
        .route(
            "/api/sessions/{id}/attachments",
            post(api_upload_attachment)
                .layer(DefaultBodyLimit::max(crate::attachments::MAX_UPLOAD_BODY_BYTES)),
        )
        .route(
            "/api/sessions/{id}/attachments/{aid}",
            get(api_download_attachment).delete(api_delete_attachment),
        )
        .route("/api/backups", get(api_list_backups).post(api_create_backup))
        .route("/api/backups/export", get(api_export_backup))
        .route(
            "/api/backups/import",
            post(api_import_backup)
                .layer(DefaultBodyLimit::max(backup::MAX_IMPORT_BODY_BYTES)),
        )
        .route("/api/backups/{id}", axum::routing::delete(api_delete_backup))
        .route("/api/backups/{id}/restore", post(api_restore_backup))
        .route("/api/ws", get(ws_handler))
        .fallback(static_handler)
}

pub fn build_router(app: Arc<AppState>) -> Router {
    // fnOS 统一网关转发时可能保留 /app/<appname> 前缀，也可能已经剥离：
    // 顶层同时挂载「带前缀（nest）」与「不带前缀」两套完全相同的路由，
    // 由 axum 路由器在中间件之前完成匹配（Router::layer 在路由之后执行，不能靠中间件改路径）。
    let mut router = api_and_static_routes();
    if !app.base_path.is_empty() {
        router = router.nest(&app.base_path, api_and_static_routes());
    }
    router
        .layer(middleware::from_fn_with_state(app.clone(), pre_mw))
        .with_state(app)
}

// ---------------------------------------------------------------------------
// Middleware: auth, origin check, base-path normalization
// ---------------------------------------------------------------------------

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

fn hostname_only(authority: &str) -> String {
    let a = authority.trim();
    if a.starts_with('[') {
        // IPv6 literal [::1]:port
        if let Some(end) = a.find(']') {
            return a[..=end].to_lowercase();
        }
    }
    a.split(':').next().unwrap_or("").to_lowercase()
}

fn origin_matches_host(origin: &str, host: &str) -> bool {
    let authority = origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(origin)
        .split('/')
        .next()
        .unwrap_or("");
    let oh = hostname_only(authority);
    let hh = hostname_only(host);
    !oh.is_empty() && !hh.is_empty() && oh == hh
}

async fn pre_mw(State(app): State<Arc<AppState>>, req: axum::extract::Request, next: Next) -> Response {
    let path = req.uri().path().to_string();

    if !app.dev_mode {
        // 1) Identity from fnOS gateway headers.
        if header_str(req.headers(), "x-trim-userid").trim().is_empty() {
            return json_err(StatusCode::UNAUTHORIZED, "未登录或缺少网关身份头（X-Trim-Userid）");
        }
        if header_str(req.headers(), "x-trim-isadmin").trim() != "true" {
            return json_err(StatusCode::FORBIDDEN, "仅 fnOS 管理员可以使用本应用");
        }
        // 2) Same-origin check for state-changing requests when a browser sends Origin.
        let method = req.method().clone();
        let is_state_change = matches!(method, Method::POST | Method::PUT | Method::DELETE | Method::PATCH);
        let origin = header_str(req.headers(), "origin");
        if is_state_change && !origin.is_empty() {
            let host = req
                .headers()
                .get("x-forwarded-host")
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| header_str(req.headers(), "host"));
            if !origin_matches_host(origin, host) {
                return json_err(StatusCode::FORBIDDEN, "跨站请求被拒绝（Origin 与 Host 不一致）");
            }
        }
    }

    let _ = &path;
    next.run(req).await
}

// ---------------------------------------------------------------------------
// Basic APIs
// ---------------------------------------------------------------------------

async fn api_me(State(app): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let user = if app.dev_mode {
        "dev".to_string()
    } else {
        let u = header_str(&headers, "x-trim-username").to_string();
        if u.is_empty() {
            header_str(&headers, "x-trim-userid").to_string()
        } else {
            u
        }
    };
    Json(json!({
        "user": user,
        "is_admin": true,
        "dev": app.dev_mode,
        "base_path": app.base_path,
        "version": env!("CARGO_PKG_VERSION"),
        "started_at": app.started_at,
    }))
    .into_response()
}

fn model_view(
    _app: &AppState,
    p: &ProviderConfig,
    m: &ProviderModel,
    cfg: &config::Config,
    provider_has_key: bool,
) -> Value {
    json!({
        "id": m.id,
        "name": m.display_name(),
        "model": m.model,
        "context_window": m.context_window,
        "max_tokens": m.max_tokens,
        "provider_id": p.id,
        "provider_name": p.display_name(),
        // Legacy flattened field kept for old clients.
        "provider_preset": p.display_name(),
        "base_url": p.base_url,
        "has_api_key": provider_has_key,
        "is_active": p.id == cfg.active_provider_id && m.id == cfg.active_model_id,
    })
}

fn provider_view(app: &AppState, p: &ProviderConfig, cfg: &config::Config) -> Value {
    let has_key = config::load_provider_key(&app.var, &p.id).is_some();
    let models: Vec<Value> = p
        .models
        .iter()
        .map(|m| model_view(app, p, m, cfg, has_key))
        .collect();
    let mut v = serde_json::to_value(p).unwrap_or_else(|_| json!({}));
    if let Some(obj) = v.as_object_mut() {
        obj.insert("name".into(), json!(p.display_name()));
        obj.insert("has_api_key".into(), json!(has_key));
        obj.insert("is_active".into(), json!(p.id == cfg.active_provider_id));
        obj.insert("model_count".into(), json!(p.models.len()));
        obj.insert("models".into(), Value::Array(models));
    }
    v
}

fn config_payload(app: &AppState) -> Value {
    let cfg = app.config_snapshot();
    let mut providers_json: Vec<Value> = Vec::new();
    let mut models_json: Vec<Value> = Vec::new();
    for p in &cfg.providers {
        let pv = provider_view(app, p, &cfg);
        if let Some(arr) = pv.get("models").and_then(|m| m.as_array()) {
            for mv in arr {
                models_json.push(mv.clone());
            }
        }
        providers_json.push(pv);
    }
    let active_model = models_json
        .iter()
        .find(|m| {
            m.get("is_active").and_then(|v| v.as_bool()) == Some(true)
                && m.get("id").and_then(|v| v.as_str()) == Some(cfg.active_model_id.as_str())
        })
        .cloned()
        .unwrap_or(Value::Null);
    let active_provider = providers_json
        .iter()
        .find(|p| p.get("id").and_then(|v| v.as_str()) == Some(cfg.active_provider_id.as_str()))
        .cloned()
        .unwrap_or(Value::Null);
    let active_has_key = active_model
        .get("has_api_key")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut cfg_json = serde_json::to_value(&cfg).unwrap_or_else(|_| json!({}));
    if let Some(obj) = cfg_json.as_object_mut() {
        obj.insert("providers".into(), Value::Array(providers_json.clone()));
        obj.insert("models".into(), Value::Array(models_json.clone()));
        obj.insert("active_provider_id".into(), json!(cfg.active_provider_id));
        obj.insert("active_model_id".into(), json!(cfg.active_model_id));
    }
    let cg = app
        .cgroup_status
        .lock()
        .map(|g| g.clone())
        .unwrap_or(crate::CgroupStatus {
            ok: false,
            message: "未知".into(),
            checked_at: 0,
        });
    json!({
        "config": cfg_json,
        "providers": providers_json,
        "models": models_json,
        "active_provider_id": cfg.active_provider_id,
        "active_model_id": cfg.active_model_id,
        "active_provider": active_provider,
        "active_model": active_model,
        "has_api_key": active_has_key,
        "permission_mode": app.mode(),
        "cgroup": cg,
        "runtime_exists": app.runtime_bin.exists(),
        "extension_exists": app.extension_path.exists(),
        "dev_mode": app.dev_mode,
        "base_path": app.base_path,
    })
}

async fn api_get_config(State(app): State<Arc<AppState>>) -> Response {
    Json(config_payload(&app)).into_response()
}

#[derive(Deserialize, Default, Clone)]
struct ProviderModelInput {
    id: Option<String>,
    name: Option<String>,
    model: Option<String>,
    context_window: Option<u32>,
    max_tokens: Option<u32>,
    #[serde(default)]
    activate: Option<bool>,
}

#[derive(Deserialize, Default, Clone)]
struct ProviderInput {
    id: Option<String>,
    name: Option<String>,
    base_url: Option<String>,
    api_key: Option<String>,
    #[serde(default)]
    clear_api_key: bool,
    models: Option<Vec<ProviderModelInput>>,
    #[serde(default)]
    activate: Option<bool>,
}

#[derive(Deserialize, Default, Clone)]
struct ModelInput {
    id: Option<String>,
    name: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    provider_preset: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    context_window: Option<u32>,
    max_tokens: Option<u32>,
    api_key: Option<String>,
    #[serde(default)]
    clear_api_key: bool,
    #[serde(default)]
    activate: Option<bool>,
    provider_id: Option<String>,
}

fn used_model_ids(cfg: &config::Config) -> HashSet<String> {
    cfg.providers
        .iter()
        .flat_map(|p| p.models.iter().map(|m| m.id.clone()))
        .collect()
}

fn used_actual_models(cfg: &config::Config) -> HashSet<String> {
    cfg.providers
        .iter()
        .flat_map(|p| p.models.iter().map(|m| m.model.trim().to_string()))
        .collect()
}

fn used_provider_ids(cfg: &config::Config) -> HashSet<String> {
    cfg.providers.iter().map(|p| p.id.clone()).collect()
}

fn gen_unique_id(prefix: &str, used: &HashSet<String>) -> String {
    loop {
        let id = format!(
            "{}-{}",
            prefix,
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        if !used.contains(&id) {
            return id;
        }
    }
}

fn new_provider_model(id: String) -> ProviderModel {
    ProviderModel {
        id,
        name: String::new(),
        model: String::new(),
        context_window: 128000,
        max_tokens: 8192,
    }
}

fn apply_provider_model_input(m: &mut ProviderModel, inp: &ProviderModelInput) {
    if let Some(v) = &inp.name {
        m.name = v.trim().to_string();
    }
    if let Some(v) = &inp.model {
        m.model = v.trim().to_string();
    }
    if let Some(v) = inp.context_window {
        m.context_window = v;
    }
    if let Some(v) = inp.max_tokens {
        m.max_tokens = v;
    }
    if m.name.trim().is_empty() {
        m.name = if m.model.trim().is_empty() {
            m.id.clone()
        } else {
            m.model.trim().to_string()
        };
    }
}

fn model_input_to_provider_model_input(inp: &ModelInput) -> ProviderModelInput {
    ProviderModelInput {
        id: inp.id.clone(),
        name: inp.name.clone(),
        model: inp.model.clone(),
        context_window: inp.context_window,
        max_tokens: inp.max_tokens,
        activate: inp.activate,
    }
}

fn build_new_model(
    used_ids: &mut HashSet<String>,
    used_actual: &mut HashSet<String>,
    inp: &ProviderModelInput,
) -> Result<ProviderModel, String> {
    let mut id = inp.id.clone().unwrap_or_default().trim().to_string();
    if id.is_empty() {
        id = gen_unique_id("m", used_ids);
    }
    if !config::validate_model_id(&id) {
        return Err("模型配置 ID 只能包含字母、数字、-、_，长度 1~64".into());
    }
    if used_ids.contains(&id) {
        return Err(format!("模型配置 ID 已存在：{id}"));
    }
    let mut m = new_provider_model(id.clone());
    apply_provider_model_input(&mut m, inp);
    config::validate_provider_model(&m)?;
    if !used_actual.insert(m.model.clone()) {
        return Err(format!(
            "模型「{}」已存在；同一模型只能对应一个链接和一个 API",
            m.model
        ));
    }
    used_ids.insert(id);
    Ok(m)
}

fn apply_provider_input_fields(p: &mut ProviderConfig, inp: &ProviderInput) {
    if let Some(v) = &inp.name {
        p.name = v.trim().to_string();
    }
    if let Some(v) = &inp.base_url {
        p.base_url = config::normalize_base_url(v);
    }
    if p.name.trim().is_empty() {
        p.name = config::provider_name_from_url(&p.base_url);
    }
}

fn validate_key_len(key: &str) -> Result<(), String> {
    if key.len() > 4096 {
        return Err("API Key 过长".into());
    }
    Ok(())
}

/// Persist config after validation, update in-memory snapshot and optionally bump epoch
/// (epoch bump makes idle Ling sessions respawn with the new active provider/model config).
fn persist_config(app: &AppState, cfg: &config::Config, bump_epoch: bool) -> Result<(), String> {
    config::validate_config(cfg)?;
    config::save_config(&app.var, cfg)?;
    app.set_config(cfg.clone());
    if bump_epoch {
        app.config_epoch.fetch_add(1, Ordering::SeqCst);
    }
    Ok(())
}

fn persist_err_response(app: &AppState, cfg: &config::Config, e: String) -> Response {
    let status = if config::validate_config(cfg).is_err() {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    let _ = app;
    json_err(status, e)
}

fn selection_payload(app: &Arc<AppState>, mut payload: Value, extra: Vec<(&str, Value)>) -> Value {
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        for (k, v) in extra {
            obj.insert(k.to_string(), v);
        }
    }
    let _ = app;
    payload
}

// ---------------------------------------------------------------------------
// Provider & model management REST
// ---------------------------------------------------------------------------

async fn api_list_providers(State(app): State<Arc<AppState>>) -> Response {
    let payload = selection_payload(&app, config_payload(&app), vec![]);
    Json(payload).into_response()
}

async fn api_get_provider(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let cfg = app.config_snapshot();
    let Some(p) = cfg.find_provider(&id) else {
        return json_err(StatusCode::NOT_FOUND, format!("服务商配置不存在：{id}"));
    };
    let provider = provider_view(&app, p, &cfg);
    let payload = selection_payload(&app, config_payload(&app), vec![("provider", provider)]);
    Json(payload).into_response()
}

async fn api_create_provider(
    State(app): State<Arc<AppState>>,
    Json(inp): Json<ProviderInput>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    if cfg.providers.len() >= config::MAX_PROVIDERS {
        return json_err(
            StatusCode::BAD_REQUEST,
            format!("服务商数量不能超过 {} 个", config::MAX_PROVIDERS),
        );
    }
    let base = config::normalize_base_url(inp.base_url.as_deref().unwrap_or(""));
    if let Err(e) = config::validate_base_url(&base) {
        return json_err(StatusCode::BAD_REQUEST, e);
    }
    if let Some(existing) = cfg
        .providers
        .iter()
        .find(|p| p.base_url.eq_ignore_ascii_case(&base))
    {
        return json_err(
            StatusCode::BAD_REQUEST,
            format!(
                "该 API 地址已由服务商「{}」配置；同一链接只能对应一个服务商，请直接在该服务商下添加模型",
                existing.display_name()
            ),
        );
    }
    let mut pid = inp.id.clone().unwrap_or_default().trim().to_string();
    let used_pids = used_provider_ids(&cfg);
    if pid.is_empty() {
        pid = gen_unique_id("p", &used_pids);
    }
    if !config::validate_provider_id(&pid) {
        return json_err(
            StatusCode::BAD_REQUEST,
            "服务商配置 ID 只能包含字母、数字、-、_，长度 1~64",
        );
    }
    if used_pids.contains(&pid) {
        return json_err(StatusCode::BAD_REQUEST, format!("服务商配置 ID 已存在：{pid}"));
    }
    let models_in = inp.models.clone().unwrap_or_default();
    if models_in.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "服务商至少需要添加一个模型");
    }
    let mut used_ids = used_model_ids(&cfg);
    let mut used_actual = used_actual_models(&cfg);
    let mut models: Vec<ProviderModel> = Vec::new();
    for mi in &models_in {
        match build_new_model(&mut used_ids, &mut used_actual, mi) {
            Ok(m) => models.push(m),
            Err(e) => return json_err(StatusCode::BAD_REQUEST, e),
        }
    }
    if used_ids.len() > config::MAX_MODELS {
        return json_err(
            StatusCode::BAD_REQUEST,
            format!("模型数量不能超过 {} 个", config::MAX_MODELS),
        );
    }
    let mut provider = ProviderConfig {
        id: pid.clone(),
        name: String::new(),
        base_url: base.clone(),
        models: models.clone(),
    };
    apply_provider_input_fields(&mut provider, &inp);
    if let Err(e) = config::validate_provider_config(&provider) {
        return json_err(StatusCode::BAD_REQUEST, e);
    }
    let first_model_id = provider.models[0].id.clone();
    cfg.providers.push(provider.clone());
    let must_activate = cfg.active_provider_id.is_empty();
    let activate = inp.activate.unwrap_or(must_activate) || must_activate;
    if activate {
        cfg.active_provider_id = pid.clone();
        cfg.active_model_id = first_model_id;
    }
    config::sync_active_mirror(&mut cfg);
    if let Some(k) = inp
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Err(e) = validate_key_len(k) {
            return json_err(StatusCode::BAD_REQUEST, e);
        }
        if let Err(e) = config::save_provider_key(&app.var, &pid, k) {
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    if let Err(e) = persist_config(&app, &cfg, activate) {
        return persist_err_response(&app, &cfg, e);
    }
    app_log(&format!(
        "已添加服务商配置（id={} base_url={} models={} active={}）",
        pid,
        base,
        provider.models.len(),
        activate
    ));
    let pv = provider_view(&app, &provider, &cfg);
    let payload = selection_payload(
        &app,
        config_payload(&app),
        vec![("provider", pv), ("model", json!(provider.models[0]))],
    );
    Json(payload).into_response()
}

async fn api_update_provider(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(inp): Json<ProviderInput>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let Some(idx) = cfg.providers.iter().position(|p| p.id == id) else {
        return json_err(StatusCode::NOT_FOUND, format!("服务商配置不存在：{id}"));
    };
    let was_active = cfg.active_provider_id == id;
    let old_key = config::load_provider_key(&app.var, &id).unwrap_or_default();
    let old_base = cfg.providers[idx].base_url.clone();
    let mut p = cfg.providers[idx].clone();
    p.id = id.clone();
    apply_provider_input_fields(&mut p, &inp);
    if let Err(e) = config::validate_base_url(&p.base_url) {
        return json_err(StatusCode::BAD_REQUEST, e);
    }
    if let Some(other) = cfg.providers.iter().find(|x| {
        x.id != id && x.base_url.eq_ignore_ascii_case(&p.base_url)
    }) {
        return json_err(
            StatusCode::BAD_REQUEST,
            format!(
                "该 API 地址已由服务商「{}」配置；同一链接只能对应一个服务商",
                other.display_name()
            ),
        );
    }
    if let Err(e) = config::validate_provider_config(&p) {
        return json_err(StatusCode::BAD_REQUEST, e);
    }
    if inp.clear_api_key {
        config::delete_provider_key(&app.var, &id);
    }
    if let Some(k) = inp
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Err(e) = validate_key_len(k) {
            return json_err(StatusCode::BAD_REQUEST, e);
        }
        if let Err(e) = config::save_provider_key(&app.var, &id, k) {
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    let new_key = config::load_provider_key(&app.var, &id).unwrap_or_default();
    let effective_changed = old_base != p.base_url || old_key != new_key;
    cfg.providers[idx] = p;
    config::sync_active_mirror(&mut cfg);
    let bump = was_active && effective_changed;
    if let Err(e) = persist_config(&app, &cfg, bump) {
        return persist_err_response(&app, &cfg, e);
    }
    app_log(&format!(
        "已更新服务商配置（id={} base_url={} key_changed={}）",
        id, cfg.providers[idx].base_url, key_changed_msg(&old_key, &new_key)
    ));
    let pv = provider_view(&app, &cfg.providers[idx], &cfg);
    let payload = selection_payload(&app, config_payload(&app), vec![("provider", pv)]);
    Json(payload).into_response()
}

fn key_changed_msg(old_key: &str, new_key: &str) -> bool {
    old_key != new_key
}

async fn api_delete_provider(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let Some(idx) = cfg.providers.iter().position(|p| p.id == id) else {
        return json_err(StatusCode::NOT_FOUND, format!("服务商配置不存在：{id}"));
    };
    let was_active = cfg.active_provider_id == id;
    cfg.providers.remove(idx);
    if was_active {
        if let Some(p) = cfg.providers.first() {
            cfg.active_provider_id = p.id.clone();
            cfg.active_model_id = p.models.first().map(|m| m.id.clone()).unwrap_or_default();
        } else {
            cfg.active_provider_id.clear();
            cfg.active_model_id.clear();
        }
    }
    config::sync_active_mirror(&mut cfg);
    if let Err(e) = persist_config(&app, &cfg, was_active) {
        return persist_err_response(&app, &cfg, e);
    }
    config::delete_provider_key(&app.var, &id);
    app_log(&format!(
        "已删除服务商配置（id={} active_switched={}）",
        id, was_active
    ));
    let payload = selection_payload(
        &app,
        config_payload(&app),
        vec![("deleted_id", json!(id))],
    );
    Json(payload).into_response()
}

async fn api_create_provider_model(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(inp): Json<ProviderModelInput>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let Some(idx) = cfg.providers.iter().position(|p| p.id == id) else {
        return json_err(StatusCode::NOT_FOUND, format!("服务商配置不存在：{id}"));
    };
    if used_model_ids(&cfg).len() >= config::MAX_MODELS {
        return json_err(
            StatusCode::BAD_REQUEST,
            format!("模型数量不能超过 {} 个", config::MAX_MODELS),
        );
    }
    let mut used_ids = used_model_ids(&cfg);
    let mut used_actual = used_actual_models(&cfg);
    let m = match build_new_model(&mut used_ids, &mut used_actual, &inp) {
        Ok(m) => m,
        Err(e) => return json_err(StatusCode::BAD_REQUEST, e),
    };
    cfg.providers[idx].models.push(m.clone());
    let must_activate = cfg.active_provider_id.is_empty();
    let activate = inp.activate.unwrap_or(false) || must_activate;
    if activate {
        cfg.active_provider_id = id.clone();
        cfg.active_model_id = m.id.clone();
    }
    config::sync_active_mirror(&mut cfg);
    if let Err(e) = persist_config(&app, &cfg, activate) {
        return persist_err_response(&app, &cfg, e);
    }
    app_log(&format!(
        "已添加模型配置（provider={} model_id={} model={} active={}）",
        id, m.id, m.model, activate
    ));
    let p = &cfg.providers[idx];
    let mv = model_view(
        &app,
        p,
        &m,
        &cfg,
        config::load_provider_key(&app.var, &p.id).is_some(),
    );
    let payload = selection_payload(&app, config_payload(&app), vec![("model", mv)]);
    Json(payload).into_response()
}

async fn api_update_provider_model(
    State(app): State<Arc<AppState>>,
    AxPath((id, mid)): AxPath<(String, String)>,
    Json(inp): Json<ProviderModelInput>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let Some(pidx) = cfg.providers.iter().position(|p| p.id == id) else {
        return json_err(StatusCode::NOT_FOUND, format!("服务商配置不存在：{id}"));
    };
    let Some(midx) = cfg.providers[pidx].models.iter().position(|m| m.id == mid) else {
        return json_err(StatusCode::NOT_FOUND, format!("模型配置不存在：{mid}"));
    };
    let was_active = cfg.active_provider_id == id && cfg.active_model_id == mid;
    let mut m = cfg.providers[pidx].models[midx].clone();
    apply_provider_model_input(&mut m, &inp);
    if let Err(e) = config::validate_provider_model(&m) {
        return json_err(StatusCode::BAD_REQUEST, e);
    }
    let duplicate_actual = cfg
        .providers
        .iter()
        .enumerate()
        .any(|(pi, p)| {
            p.models.iter().enumerate().any(|(mi, x)| {
                !(pi == pidx && mi == midx) && x.model.trim() == m.model.trim()
            })
        });
    if duplicate_actual {
        return json_err(
            StatusCode::BAD_REQUEST,
            format!(
                "模型「{}」已存在于其他配置；同一模型只能对应一个链接和一个 API",
                m.model.trim()
            ),
        );
    }
    let profile_changed = m != cfg.providers[pidx].models[midx];
    cfg.providers[pidx].models[midx] = m.clone();
    config::sync_active_mirror(&mut cfg);
    if let Err(e) = persist_config(&app, &cfg, was_active && profile_changed) {
        return persist_err_response(&app, &cfg, e);
    }
    app_log(&format!(
        "已更新模型配置（provider={} model_id={} model={} active={}）",
        id, mid, m.model, was_active
    ));
    let p = &cfg.providers[pidx];
    let mv = model_view(
        &app,
        p,
        &m,
        &cfg,
        config::load_provider_key(&app.var, &p.id).is_some(),
    );
    let payload = selection_payload(&app, config_payload(&app), vec![("model", mv)]);
    Json(payload).into_response()
}

async fn api_delete_provider_model(
    State(app): State<Arc<AppState>>,
    AxPath((id, mid)): AxPath<(String, String)>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let Some(pidx) = cfg.providers.iter().position(|p| p.id == id) else {
        return json_err(StatusCode::NOT_FOUND, format!("服务商配置不存在：{id}"));
    };
    let Some(midx) = cfg.providers[pidx].models.iter().position(|m| m.id == mid) else {
        return json_err(StatusCode::NOT_FOUND, format!("模型配置不存在：{mid}"));
    };
    if cfg.providers[pidx].models.len() <= 1 {
        return json_err(
            StatusCode::BAD_REQUEST,
            "该服务商至少保留一个模型；如需移除请删除整个服务商",
        );
    }
    let was_active = cfg.active_provider_id == id && cfg.active_model_id == mid;
    cfg.providers[pidx].models.remove(midx);
    if was_active {
        cfg.active_model_id = cfg.providers[pidx]
            .models
            .first()
            .map(|m| m.id.clone())
            .unwrap_or_default();
    }
    config::sync_active_mirror(&mut cfg);
    if let Err(e) = persist_config(&app, &cfg, was_active) {
        return persist_err_response(&app, &cfg, e);
    }
    app_log(&format!(
        "已删除模型配置（provider={} model_id={} active_switched={}）",
        id, mid, was_active
    ));
    let payload = selection_payload(
        &app,
        config_payload(&app),
        vec![("deleted_id", json!(mid))],
    );
    Json(payload).into_response()
}

async fn do_activate_model(
    app: &Arc<AppState>,
    expect_provider: Option<&str>,
    model_id: &str,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let Some(resolved) = cfg.find_model(model_id) else {
        return json_err(StatusCode::NOT_FOUND, format!("模型配置不存在：{model_id}"));
    };
    if let Some(pid) = expect_provider {
        if resolved.provider.id != pid {
            return json_err(
                StatusCode::NOT_FOUND,
                format!("模型配置不存在或不属于该服务商：{model_id}"),
            );
        }
    }
    let changed =
        cfg.active_provider_id != resolved.provider.id || cfg.active_model_id != resolved.model.id;
    if changed {
        cfg.active_provider_id = resolved.provider.id.clone();
        cfg.active_model_id = resolved.model.id.clone();
        config::sync_active_mirror(&mut cfg);
        if let Err(e) = persist_config(app, &cfg, true) {
            return persist_err_response(app, &cfg, e);
        }
        let key = app.current_key();
        app.audit.write(
            json!({
                "event": "model_switched",
                "active_provider_id": resolved.provider.id,
                "active_model_id": resolved.model.id,
                "provider": resolved.provider.display_name(),
                "model": resolved.model.model,
                "base_url": resolved.provider.base_url,
            }),
            key.as_deref(),
        );
        app_log(&format!(
            "当前模型已切换（provider={} model_id={} model={}）",
            resolved.provider.id, resolved.model.id, resolved.model.model
        ));
    }
    let has_key = config::load_provider_key(&app.var, &resolved.provider.id).is_some();
    let mv = model_view(
        app,
        &resolved.provider,
        &resolved.model,
        &cfg,
        has_key,
    );
    let payload = selection_payload(app, config_payload(app), vec![("active_model", mv)]);
    Json(payload).into_response()
}

async fn api_activate_provider_model(
    State(app): State<Arc<AppState>>,
    AxPath((id, mid)): AxPath<(String, String)>,
) -> Response {
    do_activate_model(&app, Some(&id), &mid).await
}

async fn api_activate_model(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Response {
    do_activate_model(&app, None, &id).await
}

async fn api_list_models(State(app): State<Arc<AppState>>) -> Response {
    let payload = selection_payload(&app, config_payload(&app), vec![]);
    Json(payload).into_response()
}

// ----- legacy flattened model endpoints (kept for backward compatibility) -----

fn find_model_position(cfg: &config::Config, model_id: &str) -> Option<(usize, usize)> {
    for (pi, p) in cfg.providers.iter().enumerate() {
        if let Some(mi) = p.models.iter().position(|m| m.id == model_id) {
            return Some((pi, mi));
        }
    }
    None
}

fn find_or_create_provider_by_url(cfg: &mut config::Config, base: &str) -> usize {
    let norm = config::normalize_base_url(base);
    if let Some(i) = cfg
        .providers
        .iter()
        .position(|p| p.base_url.eq_ignore_ascii_case(&norm))
    {
        return i;
    }
    let used = used_provider_ids(cfg);
    let pid = gen_unique_id("p", &used);
    let mut p = ProviderConfig {
        id: pid,
        name: String::new(),
        base_url: norm.clone(),
        models: Vec::new(),
    };
    p.name = config::provider_name_from_url(&norm);
    cfg.providers.push(p);
    cfg.providers.len() - 1
}

async fn api_create_model(
    State(app): State<Arc<AppState>>,
    Json(inp): Json<ModelInput>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    if used_model_ids(&cfg).len() >= config::MAX_MODELS {
        return json_err(
            StatusCode::BAD_REQUEST,
            format!("模型数量不能超过 {} 个", config::MAX_MODELS),
        );
    }
    let pidx = if let Some(pid) = inp
        .provider_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match cfg.providers.iter().position(|p| p.id == pid) {
            Some(i) => i,
            None => {
                return json_err(StatusCode::BAD_REQUEST, format!("服务商配置不存在：{pid}"))
            }
        }
    } else if let Some(base_raw) = inp
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let base = config::normalize_base_url(base_raw);
        if let Err(e) = config::validate_base_url(&base) {
            return json_err(StatusCode::BAD_REQUEST, e);
        }
        find_or_create_provider_by_url(&mut cfg, &base)
    } else if let Some(p) = cfg
        .providers
        .iter()
        .find(|p| p.id == cfg.active_provider_id)
        .or_else(|| cfg.providers.first())
    {
        cfg.providers.iter().position(|x| x.id == p.id).unwrap()
    } else {
        return json_err(
            StatusCode::BAD_REQUEST,
            "请先提供服务商 API 地址（base_url）或通过 /api/providers 创建服务商",
        );
    };

    let mut used_ids = used_model_ids(&cfg);
    let mut used_actual = used_actual_models(&cfg);
    let pm_inp = model_input_to_provider_model_input(&inp);
    let m = match build_new_model(&mut used_ids, &mut used_actual, &pm_inp) {
        Ok(m) => m,
        Err(e) => return json_err(StatusCode::BAD_REQUEST, e),
    };
    cfg.providers[pidx].models.push(m.clone());
    let pid = cfg.providers[pidx].id.clone();
    let must_activate = cfg.active_provider_id.is_empty();
    let activate = inp.activate.unwrap_or(must_activate) || must_activate;
    if activate {
        cfg.active_provider_id = pid.clone();
        cfg.active_model_id = m.id.clone();
    }
    config::sync_active_mirror(&mut cfg);

    let mut key_changed = false;
    if inp.clear_api_key {
        config::delete_provider_key(&app.var, &pid);
        key_changed = true;
    }
    if let Some(k) = inp
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Err(e) = validate_key_len(k) {
            return json_err(StatusCode::BAD_REQUEST, e);
        }
        if let Err(e) = config::save_provider_key(&app.var, &pid, k) {
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
        key_changed = true;
    }
    let bump = activate || (cfg.active_provider_id == pid && key_changed);
    if let Err(e) = persist_config(&app, &cfg, bump) {
        return persist_err_response(&app, &cfg, e);
    }
    app_log(&format!(
        "已添加模型配置（provider={} model_id={} model={} active={}）",
        pid, m.id, m.model, activate
    ));
    let p = &cfg.providers[pidx];
    let mv = model_view(
        &app,
        p,
        &m,
        &cfg,
        config::load_provider_key(&app.var, &p.id).is_some(),
    );
    let payload = selection_payload(&app, config_payload(&app), vec![("model", mv)]);
    Json(payload).into_response()
}

async fn api_update_model(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(inp): Json<ModelInput>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let Some((old_pi, old_mi)) = find_model_position(&cfg, &id) else {
        return json_err(StatusCode::NOT_FOUND, format!("模型配置不存在：{id}"));
    };
    let old_provider_id = cfg.providers[old_pi].id.clone();
    let old_base = cfg.providers[old_pi].base_url.clone();
    let was_active = cfg.active_provider_id == old_provider_id && cfg.active_model_id == id;
    let old_model = cfg.providers[old_pi].models[old_mi].clone();
    let mut m = old_model.clone();
    let pm_inp = model_input_to_provider_model_input(&inp);
    apply_provider_model_input(&mut m, &pm_inp);
    if let Err(e) = config::validate_provider_model(&m) {
        return json_err(StatusCode::BAD_REQUEST, e);
    }
    let duplicate_actual = cfg.providers.iter().enumerate().any(|(pi, p)| {
        p.models.iter().enumerate().any(|(mi, x)| {
            !(pi == old_pi && mi == old_mi) && x.model.trim() == m.model.trim()
        })
    });
    if duplicate_actual {
        return json_err(
            StatusCode::BAD_REQUEST,
            format!(
                "模型「{}」已存在于其他配置；同一模型只能对应一个链接和一个 API",
                m.model.trim()
            ),
        );
    }
    let requested_base = inp
        .base_url
        .as_deref()
        .map(config::normalize_base_url)
        .filter(|b| !b.is_empty());
    let mut target_pi = old_pi;
    let mut moved = false;
    let mut removed_old_provider: Option<String> = None;
    if let Some(base) = requested_base {
        if let Err(e) = config::validate_base_url(&base) {
            return json_err(StatusCode::BAD_REQUEST, e);
        }
        if !base.eq_ignore_ascii_case(&old_base) {
            let existing = cfg
                .providers
                .iter()
                .position(|p| p.id != old_provider_id && p.base_url.eq_ignore_ascii_case(&base));
            target_pi = if let Some(i) = existing {
                i
            } else {
                find_or_create_provider_by_url(&mut cfg, &base)
            };
            // Target index may shift if a provider was appended; re-find old provider index.
            let old_pi_now = cfg
                .providers
                .iter()
                .position(|p| p.id == old_provider_id)
                .unwrap_or(old_pi);
            let old_mi_now = cfg.providers[old_pi_now]
                .models
                .iter()
                .position(|x| x.id == id)
                .unwrap_or(old_mi);
            cfg.providers[old_pi_now].models.remove(old_mi_now);
            if cfg.providers[old_pi_now].models.is_empty() {
                removed_old_provider = Some(old_provider_id.clone());
                cfg.providers.remove(old_pi_now);
                if let Some(i) = cfg.providers.iter().position(|p| p.base_url.eq_ignore_ascii_case(&base)) {
                    target_pi = i;
                }
            } else if target_pi >= cfg.providers.len() {
                target_pi = cfg.providers.len() - 1;
            } else {
                target_pi = cfg.providers
                    .iter()
                    .position(|p| p.base_url.eq_ignore_ascii_case(&base))
                    .unwrap_or(target_pi);
            }
            moved = true;
        }
    }
    if moved {
        cfg.providers[target_pi].models.push(m.clone());
    } else {
        cfg.providers[old_pi].models[old_mi] = m.clone();
    }
    let new_provider_id = cfg.providers[target_pi].id.clone();
    if was_active {
        cfg.active_provider_id = new_provider_id.clone();
        cfg.active_model_id = m.id.clone();
    }
    // Key changes apply to the target provider (shared API key).
    let key_touched = inp.clear_api_key
        || inp
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some();
    if inp.clear_api_key {
        config::delete_provider_key(&app.var, &new_provider_id);
    }
    if let Some(k) = inp
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Err(e) = validate_key_len(k) {
            return json_err(StatusCode::BAD_REQUEST, e);
        }
        if let Err(e) = config::save_provider_key(&app.var, &new_provider_id, k) {
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    config::sync_active_mirror(&mut cfg);
    let profile_changed = m != old_model;
    let bump = (was_active && (profile_changed || moved))
        || (key_touched && cfg.active_provider_id == new_provider_id);
    if let Err(e) = persist_config(&app, &cfg, bump) {
        return persist_err_response(&app, &cfg, e);
    }
    if let Some(old_pid) = removed_old_provider {
        config::delete_provider_key(&app.var, &old_pid);
    }
    app_log(&format!(
        "已更新模型配置（provider={} model_id={} model={} active={}）",
        new_provider_id, m.id, m.model, was_active
    ));
    let p = &cfg.providers[target_pi];
    let mv = model_view(
        &app,
        p,
        &m,
        &cfg,
        config::load_provider_key(&app.var, &p.id).is_some(),
    );
    let payload = selection_payload(&app, config_payload(&app), vec![("model", mv)]);
    Json(payload).into_response()
}

async fn api_delete_model(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let Some((pidx, midx)) = find_model_position(&cfg, &id) else {
        return json_err(StatusCode::NOT_FOUND, format!("模型配置不存在：{id}"));
    };
    let pid = cfg.providers[pidx].id.clone();
    let was_active = cfg.active_provider_id == pid && cfg.active_model_id == id;
    cfg.providers[pidx].models.remove(midx);
    let mut removed_provider: Option<String> = None;
    if cfg.providers[pidx].models.is_empty() {
        removed_provider = Some(pid.clone());
        cfg.providers.remove(pidx);
    }
    if was_active {
        if !cfg.providers.is_empty() {
            let next_pi = cfg
                .providers
                .iter()
                .position(|p| p.id == pid)
                .unwrap_or(0)
                .min(cfg.providers.len() - 1);
            cfg.active_provider_id = cfg.providers[next_pi].id.clone();
            cfg.active_model_id = cfg.providers[next_pi]
                .models
                .first()
                .map(|m| m.id.clone())
                .unwrap_or_default();
        } else {
            cfg.active_provider_id.clear();
            cfg.active_model_id.clear();
        }
    }
    config::sync_active_mirror(&mut cfg);
    if let Err(e) = persist_config(&app, &cfg, was_active) {
        return persist_err_response(&app, &cfg, e);
    }
    if let Some(removed) = removed_provider {
        config::delete_provider_key(&app.var, &removed);
    }
    app_log(&format!(
        "已删除模型配置（provider={} model_id={} active_switched={}）",
        pid, id, was_active
    ));
    let payload = selection_payload(
        &app,
        config_payload(&app),
        vec![("deleted_id", json!(id))],
    );
    Json(payload).into_response()
}

#[derive(Deserialize)]
struct ConfigUpdate {
    provider_preset: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    workspace_root: Option<String>,
    chown_target: Option<String>,
    memory_gib: Option<f64>,
    cpu_cores: Option<f64>,
    approval_timeout_sec: Option<u64>,
    context_window: Option<u32>,
    max_tokens: Option<u32>,
    idle_timeout_min: Option<u64>,
    api_key: Option<String>,
    /// Legacy full flattened model registry replacement (grouped into providers by base_url).
    models: Option<Vec<ModelInput>>,
    active_model_id: Option<String>,
    active_provider_id: Option<String>,
}

async fn api_put_config(State(app): State<Arc<AppState>>, Json(upd): Json<ConfigUpdate>) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let old_provider_ids = used_provider_ids(&cfg);
    let old_providers_json = serde_json::to_value(&cfg.providers).ok();
    let old_active_pid = cfg.active_provider_id.clone();
    let old_active_mid = cfg.active_model_id.clone();
    let old_memory_gib = cfg.memory_gib;
    let old_cpu_cores = cfg.cpu_cores;
    let mut model_or_key_touched = false;
    let mut pending_provider_keys: Vec<(String, String)> = Vec::new();

    // 1) Optional full flat registry replacement -> grouped into providers by base URL.
    if upd.models.is_some() {
        model_or_key_touched = true;
    }
    if let Some(inputs) = upd.models {
        if inputs.is_empty() {
            return json_err(StatusCode::BAD_REQUEST, "至少需要保留一个模型");
        }
        if inputs.len() > config::MAX_MODELS {
            return json_err(
                StatusCode::BAD_REQUEST,
                format!("模型数量不能超过 {} 个", config::MAX_MODELS),
            );
        }
        let existing_by_base: HashMap<String, String> = cfg
            .providers
            .iter()
            .map(|p| (p.base_url.to_ascii_lowercase(), p.id.clone()))
            .collect();
        let mut new_providers: Vec<ProviderConfig> = Vec::new();
        let mut used_pids: HashSet<String> = HashSet::new();
        let mut used_ids: HashSet<String> = HashSet::new();
        let mut used_actual: HashSet<String> = HashSet::new();
        for inp in &inputs {
            let base_raw = inp.base_url.as_deref().unwrap_or("").trim();
            if base_raw.is_empty() {
                return json_err(
                    StatusCode::BAD_REQUEST,
                    format!("模型「{}」缺少服务商 API 地址", inp.model.as_deref().unwrap_or("")),
                );
            }
            let base = config::normalize_base_url(base_raw);
            if let Err(e) = config::validate_base_url(&base) {
                return json_err(StatusCode::BAD_REQUEST, e);
            }
            let idx = if let Some(i) = new_providers
                .iter()
                .position(|p| p.base_url.eq_ignore_ascii_case(&base))
            {
                i
            } else {
                let pid = existing_by_base
                    .get(&base.to_ascii_lowercase())
                    .cloned()
                    .filter(|id| !used_pids.contains(id))
                    .unwrap_or_else(|| gen_unique_id("p", &used_pids));
                used_pids.insert(pid.clone());
                new_providers.push(ProviderConfig {
                    id: pid,
                    name: config::provider_name_from_url(&base),
                    base_url: base.clone(),
                    models: Vec::new(),
                });
                new_providers.len() - 1
            };
            let pm_inp = model_input_to_provider_model_input(inp);
            let m = match build_new_model(&mut used_ids, &mut used_actual, &pm_inp) {
                Ok(m) => m,
                Err(e) => return json_err(StatusCode::BAD_REQUEST, e),
            };
            let pid = new_providers[idx].id.clone();
            if let Some(k) = inp
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Err(e) = validate_key_len(k) {
                    return json_err(StatusCode::BAD_REQUEST, e);
                }
                pending_provider_keys.push((pid, k.to_string()));
            } else if inp.clear_api_key {
                pending_provider_keys.push((pid, String::new()));
            }
            new_providers[idx].models.push(m);
        }
        if new_providers.len() > config::MAX_PROVIDERS {
            return json_err(
                StatusCode::BAD_REQUEST,
                format!("服务商数量不能超过 {} 个", config::MAX_PROVIDERS),
            );
        }
        cfg.providers = new_providers;
        cfg.active_provider_id.clear();
        // keep active_model_id; repair below
    }

    // 2) Active selection.
    if upd.active_model_id.is_some() || upd.active_provider_id.is_some() {
        model_or_key_touched = true;
    }
    if let Some(mid) = upd
        .active_model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match cfg.find_model(mid) {
            Some(r) => {
                cfg.active_provider_id = r.provider.id;
                cfg.active_model_id = r.model.id;
            }
            None => {
                return json_err(StatusCode::BAD_REQUEST, format!("当前模型不存在：{mid}"));
            }
        }
    } else if let Some(pid) = upd
        .active_provider_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(p) = cfg.providers.iter().find(|p| p.id == pid) else {
            return json_err(StatusCode::BAD_REQUEST, format!("当前服务商不存在：{pid}"));
        };
        let keep_model = p.models.iter().any(|m| m.id == cfg.active_model_id);
        cfg.active_provider_id = p.id.clone();
        if !keep_model {
            cfg.active_model_id = p.models.first().map(|m| m.id.clone()).unwrap_or_default();
        }
    } else if !cfg.providers.is_empty()
        && !cfg
            .providers
            .iter()
            .any(|p| p.id == cfg.active_provider_id && p.models.iter().any(|m| m.id == cfg.active_model_id))
    {
        if let Some(r) = cfg.find_model(&cfg.active_model_id).or_else(|| cfg.resolved_active()) {
            cfg.active_provider_id = r.provider.id;
            cfg.active_model_id = r.model.id;
        }
    }

    // 3) Legacy scalar model fields update/create the active provider/model.
    let has_legacy_model_update = upd.provider_preset.is_some()
        || upd.base_url.is_some()
        || upd.model.is_some()
        || upd.context_window.is_some()
        || upd.max_tokens.is_some();
    if has_legacy_model_update {
        model_or_key_touched = true;
    }
    if upd
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some()
    {
        model_or_key_touched = true;
    }
    if has_legacy_model_update {
        if cfg.providers.is_empty() {
            let base = config::normalize_base_url(upd.base_url.as_deref().unwrap_or(""));
            let actual = upd.model.as_deref().unwrap_or("").trim().to_string();
            if base.is_empty() || actual.is_empty() {
                return json_err(
                    StatusCode::BAD_REQUEST,
                    "尚未配置服务商；首次配置需同时提供 base_url 与 model",
                );
            }
            if let Err(e) = config::validate_base_url(&base) {
                return json_err(StatusCode::BAD_REQUEST, e);
            }
            let used_p = HashSet::new();
            let pid = gen_unique_id("p", &used_p);
            let mut used_m = HashSet::new();
            let mid = gen_unique_id("m", &used_m);
            used_m.insert(mid.clone());
            let m = ProviderModel {
                id: mid.clone(),
                name: actual.clone(),
                model: actual,
                context_window: upd.context_window.unwrap_or(128000),
                max_tokens: upd.max_tokens.unwrap_or(8192),
            };
            if let Err(e) = config::validate_provider_model(&m) {
                return json_err(StatusCode::BAD_REQUEST, e);
            }
            cfg.providers.push(ProviderConfig {
                id: pid.clone(),
                name: config::provider_name_from_url(&base),
                base_url: base,
                models: vec![m],
            });
            cfg.active_provider_id = pid;
            cfg.active_model_id = mid;
        } else if let Some(active) = cfg.resolved_active() {
            let old_pid = active.provider.id.clone();
            let model_id = active.model.id.clone();
            let old_base = active.provider.base_url.clone();
            let mut m = active.model.clone();
            if let Some(v) = &upd.model {
                m.model = v.trim().to_string();
            }
            if let Some(v) = upd.context_window {
                m.context_window = v;
            }
            if let Some(v) = upd.max_tokens {
                m.max_tokens = v;
            }
            if let Err(e) = config::validate_provider_model(&m) {
                return json_err(StatusCode::BAD_REQUEST, e);
            }
            let duplicate_actual = cfg.providers.iter().any(|p| {
                p.models.iter().any(|x| {
                    !(p.id == old_pid && x.id == model_id) && x.model.trim() == m.model.trim()
                })
            });
            if duplicate_actual {
                return json_err(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "模型「{}」已存在于其他配置；同一模型只能对应一个链接和一个 API",
                        m.model.trim()
                    ),
                );
            }
            let requested_base = upd
                .base_url
                .as_deref()
                .map(config::normalize_base_url)
                .filter(|b| !b.is_empty());
            let new_pid;
            if let Some(base) = requested_base {
                if let Err(e) = config::validate_base_url(&base) {
                    return json_err(StatusCode::BAD_REQUEST, e);
                }
                if base.eq_ignore_ascii_case(&old_base) {
                    new_pid = old_pid.clone();
                    if let Some(p) = cfg.providers.iter_mut().find(|p| p.id == old_pid) {
                        p.models.iter_mut().find(|x| x.id == model_id).map(|x| *x = m.clone());
                        if let Some(v) = &upd.provider_preset {
                            if !v.trim().is_empty() {
                                p.name = v.trim().to_string();
                            }
                        }
                    }
                } else {
                    if let Some(other) = cfg
                        .providers
                        .iter()
                        .find(|p| p.id != old_pid && p.base_url.eq_ignore_ascii_case(&base))
                    {
                        new_pid = other.id.clone();
                        let target_pi = cfg.providers.iter().position(|p| p.id == new_pid).unwrap();
                        if let Some(old_pi) = cfg.providers.iter().position(|p| p.id == old_pid) {
                            cfg.providers[old_pi].models.retain(|x| x.id != model_id);
                            if cfg.providers[old_pi].models.is_empty() {
                                cfg.providers.remove(old_pi);
                            }
                        }
                        let tpi = cfg.providers.iter().position(|p| p.id == new_pid).unwrap();
                        cfg.providers[tpi].models.push(m.clone());
                        let _ = target_pi;
                    } else if let Some(p) = cfg.providers.iter_mut().find(|p| p.id == old_pid) {
                        p.base_url = base.clone();
                        if p.name == config::provider_name_from_url(&old_base) || p.name.trim().is_empty() {
                            p.name = config::provider_name_from_url(&base);
                        }
                        if let Some(v) = &upd.provider_preset {
                            if !v.trim().is_empty() {
                                p.name = v.trim().to_string();
                            }
                        }
                        if let Some(x) = p.models.iter_mut().find(|x| x.id == model_id) {
                            *x = m.clone();
                        }
                        new_pid = old_pid.clone();
                    } else {
                        new_pid = old_pid.clone();
                    }
                }
            } else {
                new_pid = old_pid.clone();
                if let Some(p) = cfg.providers.iter_mut().find(|p| p.id == old_pid) {
                    if let Some(v) = &upd.provider_preset {
                        if !v.trim().is_empty() {
                            p.name = v.trim().to_string();
                        }
                    }
                    if let Some(x) = p.models.iter_mut().find(|x| x.id == model_id) {
                        *x = m.clone();
                    }
                }
            }
            cfg.active_provider_id = new_pid.clone();
            cfg.active_model_id = model_id;
        }
    }

    // 4) Apply pending legacy bulk keys, then top-level api_key for active provider.
    for (pid, key) in &pending_provider_keys {
        if key.is_empty() {
            config::delete_provider_key(&app.var, pid);
        } else if let Err(e) = config::save_provider_key(&app.var, pid, key) {
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    if let Some(k) = upd
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Err(e) = validate_key_len(k) {
            return json_err(StatusCode::BAD_REQUEST, e);
        }
        if cfg.active_provider_id.is_empty() {
            return json_err(StatusCode::BAD_REQUEST, "尚未选择服务商，无法保存 API Key");
        }
        if let Err(e) = config::save_provider_key(&app.var, &cfg.active_provider_id, k) {
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }

    // 5) Runtime / environment fields.
    if let Some(v) = upd.workspace_root {
        cfg.workspace_root = v.trim().to_string();
    }
    if let Some(v) = upd.chown_target {
        cfg.chown_target = v.trim().to_string();
    }
    if let Some(v) = upd.memory_gib {
        cfg.memory_gib = v;
    }
    if let Some(v) = upd.cpu_cores {
        cfg.cpu_cores = v;
    }
    if let Some(v) = upd.approval_timeout_sec {
        cfg.approval_timeout_sec = v;
    }
    if let Some(v) = upd.idle_timeout_min {
        cfg.idle_timeout_min = v;
    }

    if !cfg.providers.is_empty() {
        let active_pid = cfg.active_provider_id.clone();
        let active_mid = cfg.active_model_id.clone();
        if !cfg
            .providers
            .iter()
            .any(|p| p.id == active_pid && p.models.iter().any(|m| m.id == active_mid))
        {
            if let Some(r) = cfg.resolved_active() {
                cfg.active_provider_id = r.provider.id;
                cfg.active_model_id = r.model.id;
            }
        }
    }
    // Detect whether model/provider registry, active selection or keys actually changed
    // (needs epoch bump so idle Ling processes respawn with new model wiring).
    // Environment-only saves (memory/CPU/workspace/chown/timeouts) never restart processes.
    if !model_or_key_touched {
        let same_registry = old_providers_json == serde_json::to_value(&cfg.providers).ok();
        if !same_registry
            || old_active_pid != cfg.active_provider_id
            || old_active_mid != cfg.active_model_id
        {
            model_or_key_touched = true;
        }
    }
    config::sync_active_mirror(&mut cfg);
    if let Err(e) = persist_config(&app, &cfg, model_or_key_touched) {
        return persist_err_response(&app, &cfg, e);
    }
    let new_provider_ids = used_provider_ids(&cfg);
    for old_pid in old_provider_ids {
        if !new_provider_ids.contains(&old_pid) {
            config::delete_provider_key(&app.var, &old_pid);
        }
    }
    let root = cfg.workspace_root.clone();
    let _ = fs::create_dir_all(&root);

    // Resource limits changed: apply to every live session cgroup immediately instead of
    // waiting for the next process spawn. Limits also stay stored for future sessions.
    let limits_changed = (old_memory_gib - cfg.memory_gib).abs() > f64::EPSILON
        || (old_cpu_cores - cfg.cpu_cores).abs() > f64::EPSILON;
    if limits_changed {
        let probe_ok = app.cgroup_status.lock().map(|g| g.ok).unwrap_or(false);
        let (updated, skipped, errors) = session::reapply_cgroup_limits(&app).await;
        if errors.is_empty() {
            let mut msg = if updated > 0 {
                format!(
                    "限额已实时生效：内存 {:.2} GiB / CPU {:.2} 核（已写入运行中会话，无需重启）",
                    cfg.memory_gib, cfg.cpu_cores
                )
            } else {
                format!(
                    "限额已保存：内存 {:.2} GiB / CPU {:.2} 核（新会话进程启动时应用）",
                    cfg.memory_gib, cfg.cpu_cores
                )
            };
            if skipped > 0 {
                msg.push_str(&format!(
                    "；另有 {} 个会话未启用 cgroup，将在进程重建后生效",
                    skipped
                ));
            }
            app.set_cgroup_status(probe_ok || updated > 0, msg);
            app_log(&format!(
                "资源限额已更新并生效：内存 {:.2} GiB / CPU {:.2} 核（实时更新 {} 个运行中会话）",
                cfg.memory_gib, cfg.cpu_cores, updated
            ));
        } else {
            app.set_cgroup_status(
                false,
                format!("限额已保存，但部分运行中会话更新失败：{}", errors.join("；")),
            );
        }
    }
    if model_or_key_touched {
        app_log("配置已更新（模型/密钥相关配置变化，配置版本 epoch 递增，空闲会话进程将按新配置重建）");
    } else {
        app_log("运行环境配置已更新");
    }
    Json(config_payload(&app)).into_response()
}

#[derive(Deserialize, Default)]
struct TestReq {
    /// Test a saved model config by its id (also accepts a provider id: first/active model).
    profile_id: Option<String>,
    provider_id: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    context_window: Option<u32>,
    max_tokens: Option<u32>,
}

fn models_env_json_for(
    provider: Option<&ProviderConfig>,
    selected_model: &str,
    cw: u32,
    mt: u32,
) -> String {
    let mut arr: Vec<Value> = provider
        .map(|p| {
            p.models
                .iter()
                .map(|m| {
                    json!({
                        "id": m.model,
                        "name": m.display_name(),
                        "contextWindow": m.context_window,
                        "maxTokens": m.max_tokens,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if !arr
        .iter()
        .any(|v| v.get("id").and_then(|x| x.as_str()) == Some(selected_model))
    {
        arr.push(json!({
            "id": selected_model,
            "name": selected_model,
            "contextWindow": cw,
            "maxTokens": mt,
        }));
    }
    serde_json::to_string(&arr).unwrap_or_else(|_| "[]".into())
}

async fn api_config_test(State(app): State<Arc<AppState>>, Json(req): Json<TestReq>) -> Response {
    let cfg = app.config_snapshot();
    let mut resolved: Option<config::ResolvedModel> = None;
    if let Some(id) = req
        .profile_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(r) = cfg.find_model(id) {
            resolved = Some(r);
        } else if let Some(p) = cfg.find_provider(id) {
            let m = p
                .models
                .iter()
                .find(|m| m.id == cfg.active_model_id)
                .or_else(|| p.models.first())
                .cloned();
            if let Some(m) = m {
                resolved = Some(config::ResolvedModel {
                    provider: p.clone(),
                    model: m,
                });
            } else {
                return Json(json!({"ok": false, "error": format!("服务商下没有可用模型：{id}")}))
                    .into_response();
            }
        } else {
            return Json(json!({"ok": false, "error": format!("模型或服务商配置不存在：{id}")}))
                .into_response();
        }
    }
    if resolved.is_none() {
        if let Some(pid) = req
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match cfg.find_provider(pid) {
                Some(p) => {
                    let m = p
                        .models
                        .iter()
                        .find(|m| m.id == cfg.active_model_id)
                        .or_else(|| p.models.first())
                        .cloned()
                        .unwrap_or_default();
                    resolved = Some(config::ResolvedModel {
                        provider: p.clone(),
                        model: m,
                    });
                }
                None => {
                    return Json(json!({"ok": false, "error": format!("服务商配置不存在：{pid}")}))
                        .into_response()
                }
            }
        } else {
            resolved = cfg.resolved_active();
        }
    }
    let provider = resolved.as_ref().map(|r| r.provider.clone());
    let base_profile = resolved
        .as_ref()
        .map(|r| r.model.clone())
        .unwrap_or_default();
    let base_url = req
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| provider.as_ref().map(|p| p.base_url.clone()).unwrap_or_default());
    let model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| base_profile.model.trim().to_string());
    let key = req
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            provider
                .as_ref()
                .and_then(|p| config::load_provider_key(&app.var, &p.id))
        })
        .unwrap_or_default();
    let cw = req.context_window.unwrap_or(base_profile.context_window);
    let mt = req.max_tokens.unwrap_or(base_profile.max_tokens);
    if key.is_empty() {
        return Json(json!({"ok": false, "error": "尚未配置 API Key"})).into_response();
    }
    if !(base_url.starts_with("http://") || base_url.starts_with("https://"))
        || base_url.chars().any(|c| c.is_whitespace())
    {
        return Json(json!({"ok": false, "error": "API 地址必须以 http:// 或 https:// 开头"}))
            .into_response();
    }
    if model.is_empty() || model.len() > 200 {
        return Json(json!({"ok": false, "error": "模型 ID 不能为空且不超过 200 字符"}))
            .into_response();
    }
    if !(4096..=2_000_000).contains(&cw) {
        return Json(json!({"ok": false, "error": "上下文窗口需在 4096 ~ 2000000 之间"}))
            .into_response();
    }
    if !(256..=131072).contains(&mt) {
        return Json(json!({"ok": false, "error": "最大输出 tokens 需在 256 ~ 131072 之间"}))
            .into_response();
    }
    let models_json = models_env_json_for(provider.as_ref(), &model, cw, mt);
    let started = now_ms();
    let res = run_model_test(&app, &base_url, &model, &key, cw, mt, &models_json).await;
    let elapsed = now_ms().saturating_sub(started);
    let profile_id = resolved.as_ref().map(|r| r.model.id.clone());
    let provider_id = provider.as_ref().map(|p| p.id.clone());
    match res {
        Ok(reply) => Json(json!({
            "ok": true,
            "reply": reply,
            "elapsed_ms": elapsed,
            "model": model,
            "base_url": base_url,
            "profile_id": profile_id,
            "provider_id": provider_id,
        }))
        .into_response(),
        Err(e) => {
            let masked = mask_secret(&e, &key);
            Json(json!({
                "ok": false,
                "error": masked,
                "elapsed_ms": elapsed,
                "model": model,
                "base_url": base_url,
                "profile_id": profile_id,
                "provider_id": provider_id,
            }))
            .into_response()
        }
    }
}

fn mask_secret(s: &str, key: &str) -> String {
    if key.is_empty() {
        s.to_string()
    } else {
        s.replace(key, "***")
    }
}

/// Spawn a temporary Ling subprocess and run a short prompt through the custom provider.
async fn run_model_test(
    app: &Arc<AppState>,
    base_url: &str,
    model: &str,
    key: &str,
    context_window: u32,
    max_tokens: u32,
    models_json: &str,
) -> Result<String, String> {
    let tmp = app
        .tmp_dir()
        .join(format!("test-{}", uuid::Uuid::new_v4().simple()));
    let home = tmp.join("home");
    let agent = tmp.join("agent");
    let sessions = tmp.join("sessions");
    let ws = tmp.join("ws");
    for d in [&home, &agent, &sessions, &ws] {
        fs::create_dir_all(d).map_err(|e| format!("创建测试目录失败：{e}"))?;
    }
    let cleanup = |tmp: &Path| {
        let _ = fs::remove_dir_all(tmp);
    };

    let mut cmd = tokio::process::Command::new(&app.runtime_bin);
    cmd.current_dir(&ws);
    cmd.arg("--mode").arg("rpc");
    cmd.arg("--session-dir").arg(&sessions);
    cmd.arg("--session-id").arg(uuid::Uuid::new_v4().to_string());
    cmd.arg("--provider").arg("fnos-custom");
    cmd.arg("--model").arg(model);
    cmd.arg("--no-approve");
    cmd.arg("--no-extensions");
    cmd.arg("-e").arg(&app.extension_path);
    for k in [
        "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY",
        "http_proxy", "https_proxy", "all_proxy", "no_proxy",
    ] {
        cmd.env_remove(k);
    }
    cmd.env("HOME", &home);
    cmd.env("LINGCODE_CODING_AGENT_DIR", &agent);
    cmd.env("LINGCODE_CODING_AGENT_SESSION_DIR", &sessions);
    cmd.env(
        "PATH",
        format!(
            "{}:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            app.runtime_bin_dir.display()
        ),
    );
    cmd.env("LANG", "C.UTF-8");
    cmd.env("LING_CUSTOM_BASE_URL", base_url);
    cmd.env("LING_CUSTOM_API_KEY", key);
    cmd.env("LING_CUSTOM_MODEL", model);
    cmd.env("LING_CUSTOM_MODELS", models_json);
    cmd.env("LING_CUSTOM_CONTEXT_WINDOW", context_window.to_string());
    cmd.env("LING_CUSTOM_MAX_TOKENS", max_tokens.to_string());
    let err_file = fs::File::create(tmp.join("err.log")).map_err(|e| e.to_string())?;
    cmd.stdin(std::process::Stdio::piped());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::from(err_file));
    cmd.process_group(0);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            cleanup(&tmp);
            return Err(format!("启动 Ling 测试进程失败：{e}"));
        }
    };
    let pid = child.id().unwrap_or(0);
    let mut stdin = child.stdin.take().ok_or_else(|| "无法获取 stdin".to_string())?;
    let stdout = child.stdout.take().ok_or_else(|| "无法获取 stdout".to_string())?;

    let prompt = json!({
        "id": "test-1",
        "type": "prompt",
        "message": "只回复两个字：成功。不要调用任何工具。"
    });
    let mut line = serde_json::to_string(&prompt).unwrap_or_default();
    line.push('\n');
    let _ = tokio::io::AsyncWriteExt::write_all(&mut stdin, line.as_bytes()).await;
    let _ = tokio::io::AsyncWriteExt::flush(&mut stdin).await;

    let read_fut = async move {
        let mut reader = tokio::io::BufReader::new(stdout);
        let mut buf: Vec<u8> = Vec::with_capacity(16 * 1024);
        let mut reply = String::new();
        let mut err_msg: Option<String> = None;
        let mut settled = false;
        loop {
            buf.clear();
            match tokio::io::AsyncBufReadExt::read_until(&mut reader, b'\n', &mut buf).await {
                Ok(0) => break,
                Ok(_) => {
                    let s = String::from_utf8_lossy(&buf);
                    let s = s.trim();
                    if s.is_empty() {
                        continue;
                    }
                    let Ok(v) = serde_json::from_str::<Value>(s) else {
                        continue;
                    };
                    match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                        "message_end" => {
                            let m = &v["message"];
                            if m.get("role").and_then(|r| r.as_str()) == Some("assistant") {
                                if let Some(arr) = m.get("content").and_then(|c| c.as_array()) {
                                    for block in arr {
                                        if block.get("type").and_then(|t| t.as_str()) == Some("text") {
                                            if let Some(t) = block.get("text").and_then(|t| t.as_str()) {
                                                if !t.trim().is_empty() {
                                                    reply = t.trim().to_string();
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some(em) = m.get("errorMessage").and_then(|e| e.as_str()) {
                                    if !em.trim().is_empty() {
                                        err_msg = Some(em.to_string());
                                    }
                                }
                            }
                        }
                        "agent_settled" => {
                            settled = true;
                            break;
                        }
                        "extension_error" => {
                            err_msg = Some(format!("扩展错误：{}", v));
                            break;
                        }
                        _ => {}
                    }
                }
                Err(e) => {
                    err_msg = Some(format!("读取测试进程输出失败：{e}"));
                    break;
                }
            }
        }
        (reply, err_msg, settled)
    };

    let result = match tokio::time::timeout(Duration::from_secs(75), read_fut).await {
        Ok(v) => v,
        Err(_) => (String::new(), Some("测试超时（75 秒）".to_string()), false),
    };

    // Tear down the temporary process group.
    session::kill_pgroup(pid as i32, "TERM").await;
    let _ = tokio::time::timeout(Duration::from_millis(800), child.wait()).await;
    session::kill_pgroup(pid as i32, "KILL").await;
    let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
    let stderr_tail = fs::read_to_string(tmp.join("err.log"))
        .unwrap_or_default()
        .lines()
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ");
    cleanup(&tmp);

    let (reply, err_msg, _settled) = result;
    if let Some(e) = err_msg {
        if !reply.is_empty() && !e.contains("error") {
            return Ok(reply.chars().take(500).collect());
        }
        return Err(mask_secret(&e, key));
    }
    if reply.is_empty() {
        let tail = mask_secret(&stderr_tail, key);
        return Err(format!("模型没有返回有效回复（stderr: {tail}）"));
    }
    Ok(reply.chars().take(500).collect())
}

// ---------------------------------------------------------------------------
// Permission mode & rules
// ---------------------------------------------------------------------------

async fn api_get_mode(State(app): State<Arc<AppState>>) -> Response {
    Json(json!({"mode": app.mode()})).into_response()
}

async fn api_put_mode(State(app): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let mode = body.get("mode").and_then(|m| m.as_str()).unwrap_or("").trim().to_lowercase();
    if !["off", "auto", "smart", "strict"].contains(&mode.as_str()) {
        return json_err(StatusCode::BAD_REQUEST, "mode 必须是 off/auto/smart/strict");
    }
    if let Err(e) = config::write_mode(&app.var, &mode) {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    if mode == "off" {
        // Switching back to OFF immediately cancels all pending approval dialogs (fail-close).
        session::cancel_all_pending_everywhere(&app, "mode-off").await;
    }
    broadcast_all(&app, json!({"type": "permission_mode", "mode": mode})).await;
    let key = app.current_key();
    app.audit
        .write(json!({"event": "permission_mode_changed", "mode": mode}), key.as_deref());
    app_log(&format!("权限模式切换为 {mode}"));
    Json(json!({"mode": mode})).into_response()
}

async fn broadcast_all(app: &Arc<AppState>, env: Value) {
    let list: Vec<Arc<Session>> = {
        let map = app.sessions.lock().await;
        map.values().cloned().collect()
    };
    for s in list {
        session::emit(&s, env.clone());
    }
}

async fn api_get_rules(State(app): State<Arc<AppState>>) -> Response {
    Json(app.rules()).into_response()
}

async fn api_put_rules(State(app): State<Arc<AppState>>, Json(mut rules): Json<RulesFile>) -> Response {
    rules.version = 1;
    for w in rules.whitelist.iter_mut() {
        if w.id.trim().is_empty() {
            w.id = format!("wl-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
        }
        if w.created_at == 0 {
            w.created_at = now_ms();
        }
    }
    for r in rules.rules.iter_mut() {
        for t in r.tools.iter_mut() {
            *t = t.trim().to_lowercase();
        }
    }
    if let Err(e) = config::save_rules(&app.var, &rules) {
        return json_err(StatusCode::BAD_REQUEST, e);
    }
    let key = app.current_key();
    app.audit
        .write(json!({"event": "rules_updated", "rule_count": rules.rules.len(), "whitelist_count": rules.whitelist.len()}), key.as_deref());
    Json(rules).into_response()
}

async fn api_add_whitelist(State(app): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let rule_id = body.get("rule_id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let kind = body.get("kind").and_then(|v| v.as_str()).unwrap_or("exact").to_string();
    let pattern = body.get("pattern").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let note = body.get("note").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if pattern.trim().is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "白名单匹配内容不能为空");
    }
    if kind != "exact" && kind != "regex" {
        return json_err(StatusCode::BAD_REQUEST, "kind 必须是 exact 或 regex");
    }
    if rule_id.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "缺少 rule_id");
    }
    match session::add_whitelist_entry(&app, &rule_id, &kind, &pattern, &note) {
        Ok(e) => Json(json!({"ok": true, "entry": e})).into_response(),
        Err(e) => json_err(StatusCode::BAD_REQUEST, e),
    }
}

async fn api_del_whitelist(State(app): State<Arc<AppState>>, AxPath(id): AxPath<String>) -> Response {
    match session::remove_whitelist_entry(&app, &id) {
        Ok(true) => Json(json!({"ok": true})).into_response(),
        Ok(false) => json_err(StatusCode::NOT_FOUND, "白名单条目不存在"),
        Err(e) => json_err(StatusCode::BAD_REQUEST, e),
    }
}

// ---------------------------------------------------------------------------
// Sessions REST
// ---------------------------------------------------------------------------

async fn api_list_sessions(State(app): State<Arc<AppState>>) -> Response {
    Json(json!({"sessions": session::list_sessions(&app).await})).into_response()
}

async fn api_create_session(State(app): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let cwd = body.get("cwd").and_then(|v| v.as_str());
    let title = body.get("title").and_then(|v| v.as_str());
    match session::create_session(&app, cwd, title).await {
        Ok(meta) => Json(json!({"session": meta})).into_response(),
        Err(e) => json_err(StatusCode::BAD_REQUEST, e),
    }
}

async fn api_get_session(State(app): State<Arc<AppState>>, AxPath(id): AxPath<String>) -> Response {
    let sess = {
        let map = app.sessions.lock().await;
        map.get(&id).cloned()
    };
    let Some(sess) = sess else {
        return json_err(StatusCode::NOT_FOUND, "会话不存在");
    };
    let inner = sess.inner.lock().unwrap_or_else(|e| e.into_inner());
    Json(json!({
        "session": inner.meta,
        "running": inner.running,
        "busy": inner.busy,
        "has_process": inner.proc.is_some(),
        "pending_count": inner.pending.len(),
    }))
    .into_response()
}

async fn api_delete_session(State(app): State<Arc<AppState>>, AxPath(id): AxPath<String>) -> Response {
    match session::delete_session(&app, &id).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => json_err(StatusCode::NOT_FOUND, e),
    }
}

// ---------------------------------------------------------------------------
// File attachments (documents, spreadsheets, media, archives, text/code, ...)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct UploadAttachmentReq {
    name: String,
    #[serde(default)]
    #[allow(dead_code)]
    mime: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    size: Option<u64>,
    data: String,
}

fn rfc5987_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'.' | b'_' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

async fn api_upload_attachment(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(req): Json<UploadAttachmentReq>,
) -> Response {
    let exists = { app.sessions.lock().await.contains_key(&id) };
    if !exists {
        return json_err(StatusCode::NOT_FOUND, "会话不存在");
    }
    let max_b64 = crate::attachments::MAX_FILE_BYTES / 3 * 4 + 64;
    if req.data.len() > max_b64 {
        return json_err(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "文件超过大小上限（{} MB）",
                crate::attachments::MAX_FILE_BYTES / 1024 / 1024
            ),
        );
    }
    let data = match crate::attachments::decode_base64(&req.data) {
        Ok(d) => d,
        Err(e) => return json_err(StatusCode::BAD_REQUEST, e),
    };
    match crate::attachments::create_upload(&app.var, &id, &req.name, data) {
        Ok(meta) => {
            app_log(&format!(
                "已上传附件（session={} id={} name={} size={} category={}）",
                id, meta.id, meta.name, meta.size, meta.category
            ));
            Json(json!({"ok": true, "attachment": meta})).into_response()
        }
        Err(e) => json_err(StatusCode::BAD_REQUEST, e),
    }
}

async fn api_download_attachment(
    State(app): State<Arc<AppState>>,
    AxPath((id, aid)): AxPath<(String, String)>,
) -> Response {
    let Some((meta, path)) = crate::attachments::read_file(&app.var, &id, &aid) else {
        return json_err(StatusCode::NOT_FOUND, "附件不存在或已删除");
    };
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) => return json_err(StatusCode::INTERNAL_SERVER_ERROR, format!("读取附件失败：{e}")),
    };
    let mut headers = HeaderMap::new();
    // Always serve as an opaque download: prevents HTML/SVG active content from running
    // under the fnOS origin if a user opens the URL directly.
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let fallback: String = meta
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ' | '(' | ')') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cd = format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        fallback,
        rfc5987_encode(&meta.name)
    );
    match HeaderValue::from_str(&cd) {
        Ok(v) => {
            headers.insert(header::CONTENT_DISPOSITION, v);
        }
        Err(_) => {
            headers.insert(header::CONTENT_DISPOSITION, HeaderValue::from_static("attachment"));
        }
    }
    (headers, bytes).into_response()
}

async fn api_delete_attachment(
    State(app): State<Arc<AppState>>,
    AxPath((id, aid)): AxPath<(String, String)>,
) -> Response {
    match crate::attachments::delete_upload(&app.var, &id, &aid) {
        Ok(_) => Json(json!({"ok": true})).into_response(),
        Err(e) => json_err(StatusCode::BAD_REQUEST, e),
    }
}

async fn api_patch_session(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(body): Json<Value>,
) -> Response {
    let title = body.get("title").and_then(|v| v.as_str()).unwrap_or("");
    match session::rename_session(&app, &id, title).await {
        Ok(meta) => Json(json!({"session": meta})).into_response(),
        Err(e) => json_err(StatusCode::BAD_REQUEST, e),
    }
}

// ---------------------------------------------------------------------------
// WebSocket
// ---------------------------------------------------------------------------

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(app): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if !app.dev_mode {
        let origin = header_str(&headers, "origin");
        if origin.is_empty() {
            return json_err(StatusCode::FORBIDDEN, "缺少 Origin 头，拒绝 WebSocket 连接");
        }
        let host = headers
            .get("x-forwarded-host")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| header_str(&headers, "host"));
        if !origin_matches_host(origin, host) {
            return json_err(StatusCode::FORBIDDEN, "Origin 与 Host 不一致，拒绝 WebSocket 连接");
        }
    }
    let sid = match q.get("session") {
        Some(s) if !s.is_empty() => s.clone(),
        _ => return json_err(StatusCode::BAD_REQUEST, "缺少 session 参数"),
    };
    let sess = {
        let map = app.sessions.lock().await;
        map.get(&sid).cloned()
    };
    let Some(sess) = sess else {
        return json_err(StatusCode::NOT_FOUND, "会话不存在");
    };
    ws.on_upgrade(move |socket| handle_ws(app, sess, socket))
}

async fn send_json(sender: &mut futures_util::stream::SplitSink<WebSocket, Message>, v: &Value) -> bool {
    let txt = serde_json::to_string(v).unwrap_or_else(|_| "{}".into());
    sender.send(Message::Text(txt.into())).await.is_ok()
}

async fn handle_ws(app: Arc<AppState>, sess: Arc<Session>, socket: WebSocket) {
    let (mut sender, mut receiver) = socket.split();
    // Subscribe BEFORE snapshot so no broadcast is missed.
    let mut rx = sess.tx.subscribe();
    {
        let mut inner = sess.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.subscribers += 1;
    }

    let hello = {
        let inner = sess.inner.lock().unwrap_or_else(|e| e.into_inner());
        json!({
            "type": "hello",
            "session": inner.meta,
            "permission_mode": app.mode(),
            "seq": inner.seq,
        })
    };
    if !send_json(&mut sender, &hello).await {
        cleanup_ws(&app, &sess).await;
        return;
    }

    let snap = session::build_snapshot(&app, &sess).await;
    let cut = snap.cut_seq;
    let snap_env = json!({
        "type": "snapshot",
        "session_id": sess.id,
        "messages": snap.messages,
        "running": snap.running,
        "busy": snap.busy,
        "pending_approvals": snap.pending,
        "permission_mode": app.mode(),
        "meta": snap.meta,
        "has_proc": snap.has_proc,
        "seq": cut,
    });
    if !send_json(&mut sender, &snap_env).await {
        cleanup_ws(&app, &sess).await;
        return;
    }
    let mut last_sent = cut;
    let mut tick = tokio::time::interval(Duration::from_secs(20));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    tick.tick().await; // consume immediate first tick

    loop {
        tokio::select! {
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Text(txt))) => {
                        if let Ok(v) = serde_json::from_str::<Value>(txt.as_str()) {
                            handle_ws_client_msg(&app, &sess, v).await;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
            r = rx.recv() => {
                match r {
                    Ok((seq, env)) => {
                        if seq > last_sent {
                            if !send_json(&mut sender, &env).await { break; }
                            last_sent = seq;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let pending: Vec<Value> = {
                            let inner = sess.inner.lock().unwrap_or_else(|e| e.into_inner());
                            inner.ring.iter()
                                .filter(|e| e.get("seq").and_then(|s| s.as_u64()).unwrap_or(0) > last_sent)
                                .cloned()
                                .collect()
                        };
                        let mut failed = false;
                        for env in pending {
                            let seq = env.get("seq").and_then(|s| s.as_u64()).unwrap_or(0);
                            if seq > last_sent {
                                if !send_json(&mut sender, &env).await { failed = true; break; }
                                last_sent = seq;
                            }
                        }
                        if failed { break; }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = tick.tick() => {
                if sender.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
                let hb = {
                    let inner = sess.inner.lock().unwrap_or_else(|e| e.into_inner());
                    json!({"type": "heartbeat", "ts": now_ms(), "running": inner.running, "busy": inner.busy})
                };
                if !send_json(&mut sender, &hb).await { break; }
            }
        }
    }
    cleanup_ws(&app, &sess).await;
}

async fn cleanup_ws(app: &Arc<AppState>, sess: &Arc<Session>) {
    let (subs, has_pending) = {
        let mut inner = sess.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.subscribers = inner.subscribers.saturating_sub(1);
        (inner.subscribers, !inner.pending.is_empty())
    };
    if subs == 0 && has_pending {
        // Last front-end went away: fail-close pending approvals immediately.
        session::cancel_all_pending(app, sess, "no-client").await;
    }
}

async fn handle_ws_client_msg(app: &Arc<AppState>, sess: &Arc<Session>, v: Value) {
    let ty = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
    match ty {
        "prompt" => {
            let message = v.get("message").and_then(|m| m.as_str()).unwrap_or("");
            let behavior = v.get("behavior").and_then(|b| b.as_str());
            let images = v.get("images").cloned();
            let attachments = v.get("attachments").cloned();
            if let Err(e) = session::send_prompt(app, sess, message, behavior, images.as_ref(), attachments.as_ref()).await {
                let key = app.current_key();
                let msg = mask_secret(&e, key.as_deref().unwrap_or(""));
                session::emit(sess, json!({"type": "error", "message": msg, "scope": "prompt"}));
            }
        }
        "abort" => {
            if let Err(e) = session::send_abort(app, sess).await {
                session::emit(sess, json!({"type": "error", "message": e}));
            }
        }
        "approval_response" => {
            let rid = v
                .get("request_id")
                .or_else(|| v.get("id"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let allow = v.get("allow").and_then(|b| b.as_bool()).unwrap_or(false);
            let whitelist = v.get("whitelist").and_then(|b| b.as_bool()).unwrap_or(false);
            if let Err(e) = session::resolve_approval(app, sess, &rid, allow, whitelist).await {
                session::emit(sess, json!({"type": "error", "message": e, "scope": "approval"}));
            }
        }
        "ping" => {
            session::emit(sess, json!({"type": "pong", "ts": now_ms()}));
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Static files (www/) + index.html base-path injection
// ---------------------------------------------------------------------------

fn mime_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "webp" => "image/webp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "map" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn serve_index(app: &AppState) -> Response {
    let index_path = app.www.join("index.html");
    match fs::read_to_string(&index_path) {
        Ok(raw) => {
            // Only replace the quoted placeholder, never the `window.__BASE_PATH__` identifier.
            let safe_base: String = app
                .base_path
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '/' || *c == '-' || *c == '_')
                .collect();
            let injected = raw.replace("\"__BASE_PATH__\"", &format!("\"{safe_base}\""));
            let mut resp = Response::new(axum::body::Body::from(injected));
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-cache, no-store, must-revalidate"),
            );
            resp
        }
        Err(e) => {
            let msg = format!(
                "前端资源缺失：{}（{e}）。请确认 www/index.html 已随包安装。",
                index_path.display()
            );
            (StatusCode::INTERNAL_SERVER_ERROR, msg).into_response()
        }
    }
}


// ---------------------------------------------------------------------------
// Backups / snapshots (Stage 0 safety net)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct CreateSnapshotReq {
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Deserialize)]
struct ExportBackupQuery {
    secrets: Option<String>,
}

async fn api_list_backups(State(app): State<Arc<AppState>>) -> Response {
    let st = backup::schema_info(&app.var);
    let snapshots = backup::list_snapshots(&app.var);
    let history: Vec<_> = st.history.iter().rev().take(8).collect();
    Json(json!({
        "app_version": backup::APP_VERSION,
        "schema_version": backup::SCHEMA_VERSION,
        "data_schema_version": st.schema_version,
        "data_app_version": st.app_version,
        "schema_updated_at": st.updated_at,
        "snapshot_limit": backup::SNAPSHOT_KEEP,
        "history": history,
        "snapshots": snapshots,
    }))
    .into_response()
}

async fn api_create_backup(
    State(app): State<Arc<AppState>>,
    Json(req): Json<CreateSnapshotReq>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("手动快照");
    let note = req.note.as_deref().unwrap_or("");
    match backup::create_snapshot(&app.var, "manual", label, note) {
        Ok(meta) => {
            app.audit.write(
                json!({
                    "event": "backup_snapshot",
                    "snapshot": meta.id,
                    "label": meta.label,
                    "files": meta.files.len(),
                    "bytes": meta.total_bytes,
                }),
                None,
            );
            Json(json!({"ok": true, "snapshot": meta})).into_response()
        }
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn api_delete_backup(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let _guard = app.config_write.lock().await;
    match backup::delete_snapshot(&app.var, &id) {
        Ok(()) => {
            app.audit.write(json!({"event": "backup_delete", "snapshot": id}), None);
            Json(json!({"ok": true, "deleted": id})).into_response()
        }
        Err(e) => json_err(StatusCode::BAD_REQUEST, e),
    }
}

/// 停止运行中的 Ling 会话、清空内存会话表，并从磁盘重新加载配置/规则/权限模式/会话。
async fn reload_state_after_swap(app: &Arc<AppState>) -> Result<(), String> {
    session::shutdown_all(app).await;
    {
        let mut map = app.sessions.lock().await;
        map.clear();
    }
    let cfg = config::load_or_init_config(&app.var);
    let _ = config::load_or_init_mode(&app.var);
    let _ = config::load_or_init_rules(&app.var);
    app.set_config(cfg);
    app.config_epoch.fetch_add(1, Ordering::SeqCst);
    session::load_sessions(app).await
}

async fn api_restore_backup(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let _guard = app.config_write.lock().await;
    if let Err(e) = backup::validate_snapshot_for_restore(&app.var, &id) {
        return json_err(StatusCode::BAD_REQUEST, e);
    }
    let pre = match backup::create_snapshot(
        &app.var,
        "pre-restore",
        &format!("回滚前自动快照（目标 {id}）"),
        "",
    ) {
        Ok(s) => s,
        Err(e) => return json_err(StatusCode::INTERNAL_SERVER_ERROR, format!("创建回滚前快照失败：{e}")),
    };
    let affected = { app.sessions.lock().await.len() };
    session::shutdown_all(&app).await;
    let restore_result: Result<backup::SnapshotMeta, String> = (|| {
        let meta = backup::restore_snapshot_data(&app.var, &id)?;
        backup::run_migrations(&app.var, meta.schema_version.min(backup::SCHEMA_VERSION))?;
        backup::write_schema_state(
            &app.var,
            "restore",
            meta.schema_version,
            &meta.app_version,
            &format!("回滚到快照 {id}"),
        )?;
        Ok(meta)
    })();
    let reload = reload_state_after_swap(&app).await;
    match restore_result {
        Ok(meta) => {
            app.audit.write(
                json!({"event": "backup_restore", "snapshot": id, "pre_snapshot": pre.id, "sessions_reset": affected}),
                None,
            );
            Json(json!({
                "ok": true,
                "restored": meta,
                "pre_snapshot": pre,
                "sessions_reset": affected,
                "reload_warning": reload.err(),
                "note": "已回滚到快照并重新加载配置；运行中的会话已停止，会话列表按快照恢复，请刷新页面。",
            }))
            .into_response()
        }
        Err(e) => {
            app.audit.write(
                json!({"event": "backup_restore_failed", "snapshot": id, "error": e, "pre_snapshot": pre.id}),
                None,
            );
            json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("回滚失败：{e}（回滚前状态已保存为快照 {}）", pre.id),
            )
        }
    }
}

async fn api_export_backup(
    State(app): State<Arc<AppState>>,
    Query(q): Query<ExportBackupQuery>,
) -> Response {
    let include_secrets = matches!(q.secrets.as_deref(), Some("1") | Some("true") | Some("yes"));
    match backup::build_export(&app.var, include_secrets) {
        Ok((filename, bytes)) => {
            let size = bytes.len();
            app.audit.write(
                json!({"event": "backup_export", "includes_secrets": include_secrets, "bytes": size, "filename": filename}),
                None,
            );
            let mut resp = Response::new(axum::body::Body::from(bytes));
            let h = resp.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/x-tar"));
            h.insert(
                header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
                    .unwrap_or_else(|_| HeaderValue::from_static("attachment; filename=\"lingcode-fnos-backup.tar\"")),
            );
            h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp
        }
        Err(e) => json_err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn api_import_backup(State(app): State<Arc<AppState>>, body: Bytes) -> Response {
    let _guard = app.config_write.lock().await;
    let parsed = match backup::parse_import(&body) {
        Ok(p) => p,
        Err(e) => return json_err(StatusCode::BAD_REQUEST, e),
    };
    let pre = match backup::create_snapshot(
        &app.var,
        "pre-import",
        &format!(
            "导入备份前自动快照（来源 {} schema v{}）",
            backup::app_label(&parsed.from_app),
            parsed.from_schema
        ),
        "",
    ) {
        Ok(s) => s,
        Err(e) => return json_err(StatusCode::INTERNAL_SERVER_ERROR, format!("创建导入前快照失败：{e}")),
    };
    let affected = { app.sessions.lock().await.len() };
    session::shutdown_all(&app).await;
    let apply_result = backup::apply_import(&app.var, &parsed);
    let reload = reload_state_after_swap(&app).await;
    match apply_result {
        Ok(rep) => {
            app.audit.write(
                json!({
                    "event": "backup_import",
                    "files_written": rep.files_written,
                    "includes_secrets": rep.includes_secrets,
                    "from_schema": rep.from_schema,
                    "from_app": rep.from_app,
                    "pre_snapshot": pre.id,
                }),
                None,
            );
            Json(json!({
                "ok": true,
                "files_written": rep.files_written,
                "includes_secrets": rep.includes_secrets,
                "includes_sessions": rep.includes_sessions,
                "from_schema": rep.from_schema,
                "from_app": rep.from_app,
                "pre_snapshot": pre,
                "sessions_reset": affected,
                "reload_warning": reload.err(),
                "note": "备份已导入并重新加载配置；运行中的会话已停止，请刷新页面。",
            }))
            .into_response()
        }
        Err(e) => {
            app.audit.write(
                json!({"event": "backup_import_failed", "error": e, "pre_snapshot": pre.id}),
                None,
            );
            json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("导入失败：{e}（导入前状态已保存为快照 {}）", pre.id),
            )
        }
    }
}

async fn static_handler(
    State(app): State<Arc<AppState>>,
    OriginalUri(orig_uri): OriginalUri,
    method: Method,
    uri: Uri,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return json_err(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let raw_path = uri.path();
    // /app/<name> without trailing slash -> redirect so relative JS/CSS assets resolve correctly.
    // Inside a nested router `uri` is already stripped, so also consult OriginalUri.
    let hit_base = raw_path == app.base_path || orig_uri.path() == app.base_path;
    if !app.base_path.is_empty() && hit_base {
        let target = match uri.query() {
            Some(q) => format!("{}/?{q}", app.base_path),
            None => format!("{}/", app.base_path),
        };
        return (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, target)]).into_response();
    }
    let rel = raw_path.trim_start_matches('/');
    if rel.contains("..") || rel.contains('\\') || rel.contains('\0') {
        return json_err(StatusCode::BAD_REQUEST, "非法路径");
    }
    if rel.is_empty() {
        return serve_index(&app);
    }
    let www_root = &app.www;
    let candidate: PathBuf = www_root.join(rel);
    // Reject symlink/path escapes.
    let canon_root = fs::canonicalize(www_root).unwrap_or_else(|_| www_root.clone());
    if let Ok(canon) = fs::canonicalize(&candidate) {
        if !canon.starts_with(&canon_root) {
            return json_err(StatusCode::FORBIDDEN, "forbidden");
        }
        if canon.is_file() {
            if let Ok(bytes) = fs::read(&canon) {
                let mut resp = Response::new(axum::body::Body::from(bytes));
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static(mime_for(&canon)),
                );
                let cc = if rel.starts_with("assets/") {
                    "public, max-age=31536000, immutable"
                } else {
                    "no-cache"
                };
                resp.headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static(cc));
                return resp;
            }
        }
    }
    // SPA-style fallback for extension-less routes; real missing assets return 404.
    if !rel.contains('.') {
        return serve_index(&app);
    }
    (StatusCode::NOT_FOUND, "not found").into_response()
}

