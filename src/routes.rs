use crate::audit::{app_log, now_ms};
use crate::config::{self, ModelProfile, RulesFile};
use crate::session::{self, Session};
use crate::AppState;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{OriginalUri, Path as AxPath, Query, State};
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

fn model_view(app: &AppState, m: &ModelProfile) -> Value {
    let mut v = serde_json::to_value(m).unwrap_or_else(|_| json!({}));
    if let Some(obj) = v.as_object_mut() {
        obj.insert(
            "has_api_key".into(),
            json!(config::load_model_key(&app.var, &m.id).is_some()),
        );
    }
    v
}

fn config_payload(app: &AppState) -> Value {
    let cfg = app.config_snapshot();
    let models: Vec<Value> = cfg.models.iter().map(|m| model_view(app, m)).collect();
    let active_view = models
        .iter()
        .find(|m| {
            m.get("id").and_then(|v| v.as_str()) == Some(cfg.active_model_id.as_str())
        })
        .cloned()
        .unwrap_or(Value::Null);
    let active_has_key = active_view
        .get("has_api_key")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut cfg_json = serde_json::to_value(&cfg).unwrap_or_else(|_| json!({}));
    if let Some(obj) = cfg_json.as_object_mut() {
        obj.insert("models".into(), Value::Array(models.clone()));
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
        "models": models,
        "active_model_id": cfg.active_model_id,
        "active_model": active_view,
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
struct ModelInput {
    id: Option<String>,
    name: Option<String>,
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
}

fn next_model_id(models: &[ModelProfile], taken: &HashSet<String>) -> String {
    loop {
        let id = format!("m-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        if !models.iter().any(|m| m.id == id) && !taken.contains(&id) {
            return id;
        }
    }
}

fn apply_model_input(m: &mut ModelProfile, inp: &ModelInput) {
    if let Some(v) = &inp.name {
        m.name = v.trim().to_string();
    }
    if let Some(v) = &inp.provider_preset {
        m.provider_preset = v.trim().to_string();
    }
    if let Some(v) = &inp.base_url {
        m.base_url = v.trim().to_string();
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
    if m.provider_preset.trim().is_empty() {
        m.provider_preset = "custom".into();
    }
    if m.name.trim().is_empty() {
        m.name = if m.model.trim().is_empty() {
            m.id.clone()
        } else {
            m.model.trim().to_string()
        };
    }
}

fn new_profile(id: String) -> ModelProfile {
    ModelProfile {
        id,
        name: String::new(),
        provider_preset: "custom".into(),
        base_url: String::new(),
        model: String::new(),
        context_window: 128000,
        max_tokens: 8192,
    }
}

/// Persist config after validation, update in-memory snapshot and optionally bump epoch
/// (epoch bump makes idle Ling sessions respawn with the new active model config).
fn persist_config(app: &AppState, cfg: &config::Config, bump_epoch: bool) -> Result<(), String> {
    config::validate_config(cfg)?;
    config::save_config(&app.var, cfg)?;
    app.set_config(cfg.clone());
    if bump_epoch {
        app.config_epoch.fetch_add(1, Ordering::SeqCst);
    }
    Ok(())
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
    /// Full model registry replacement (each item may carry its own `api_key`).
    models: Option<Vec<ModelInput>>,
    /// Active model profile id after the update.
    active_model_id: Option<String>,
}

async fn api_put_config(State(app): State<Arc<AppState>>, Json(upd): Json<ConfigUpdate>) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let mut removed_ids: Vec<String> = Vec::new();
    let mut pending_keys: Vec<(String, String)> = Vec::new();

    // 1) Optional full registry replacement (supports independent api_key per model).
    if let Some(inputs) = upd.models {
        if inputs.is_empty() {
            return json_err(StatusCode::BAD_REQUEST, "至少需要保留一个模型");
        }
        if inputs.len() > 64 {
            return json_err(StatusCode::BAD_REQUEST, "模型数量不能超过 64 个");
        }
        let old_ids: HashSet<String> = cfg.models.iter().map(|m| m.id.clone()).collect();
        let mut seen: HashSet<String> = HashSet::new();
        let mut new_models: Vec<ModelProfile> = Vec::new();
        for inp in inputs {
            let mut id = inp.id.clone().unwrap_or_default().trim().to_string();
            if id.is_empty() {
                id = next_model_id(&cfg.models, &seen);
            }
            if !config::validate_model_id(&id) {
                return json_err(
                    StatusCode::BAD_REQUEST,
                    "模型配置 ID 只能包含字母、数字、-、_，长度 1~64",
                );
            }
            if !seen.insert(id.clone()) {
                return json_err(StatusCode::BAD_REQUEST, format!("模型配置 ID 重复：{id}"));
            }
            let mut m = cfg
                .models
                .iter()
                .find(|m| m.id == id)
                .cloned()
                .unwrap_or_else(|| new_profile(id.clone()));
            m.id = id.clone();
            apply_model_input(&mut m, &inp);
            if let Err(e) = config::validate_model_profile(&m) {
                return json_err(StatusCode::BAD_REQUEST, e);
            }
            if inp.clear_api_key {
                pending_keys.push((id.clone(), String::new()));
            } else if let Some(k) = inp
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if k.len() > 4096 {
                    return json_err(StatusCode::BAD_REQUEST, "API Key 过长");
                }
                pending_keys.push((id.clone(), k.to_string()));
            }
            new_models.push(m);
        }
        removed_ids = old_ids.into_iter().filter(|id| !seen.contains(id)).collect();
        cfg.models = new_models;
    }

    // 2) Active model selection.
    if let Some(v) = &upd.active_model_id {
        let id = v.trim().to_string();
        if !cfg.models.iter().any(|m| m.id == id) {
            return json_err(StatusCode::BAD_REQUEST, format!("当前模型不存在：{id}"));
        }
        cfg.active_model_id = id;
    } else if !cfg.models.iter().any(|m| m.id == cfg.active_model_id) {
        cfg.active_model_id = cfg.models.first().map(|m| m.id.clone()).unwrap_or_default();
    }

    // 3) Legacy scalar model fields update the active profile only.
    let active_id = cfg.active_model_id.clone();
    if upd.provider_preset.is_some()
        || upd.base_url.is_some()
        || upd.model.is_some()
        || upd.context_window.is_some()
        || upd.max_tokens.is_some()
    {
        if let Some(m) = cfg.models.iter_mut().find(|m| m.id == active_id) {
            if let Some(v) = &upd.provider_preset {
                m.provider_preset = v.trim().to_string();
                if m.provider_preset.is_empty() {
                    m.provider_preset = "custom".into();
                }
            }
            if let Some(v) = &upd.base_url {
                m.base_url = v.trim().to_string();
            }
            if let Some(v) = &upd.model {
                m.model = v.trim().to_string();
            }
            if let Some(v) = upd.context_window {
                m.context_window = v;
            }
            if let Some(v) = upd.max_tokens {
                m.max_tokens = v;
            }
        }
    }

    // 4) Keys: bulk per-model key updates, then legacy top-level api_key for active model.
    for (id, key) in &pending_keys {
        if key.is_empty() {
            config::delete_model_key(&app.var, id);
        } else if let Err(e) = config::save_model_key(&app.var, id, key) {
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    if let Some(k) = upd
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if k.len() > 4096 {
            return json_err(StatusCode::BAD_REQUEST, "API Key 过长");
        }
        if let Err(e) = config::save_model_key(&app.var, &cfg.active_model_id, k) {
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

    config::sync_active_mirror(&mut cfg);
    if let Err(e) = persist_config(&app, &cfg, true) {
        let status = if config::validate_config(&cfg).is_err() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        return json_err(status, e);
    }
    for id in &removed_ids {
        config::delete_model_key(&app.var, id);
    }
    let root = cfg.workspace_root.clone();
    let _ = fs::create_dir_all(&root);
    app_log("配置已更新（配置版本 epoch 递增，空闲会话进程将按新配置重建）");
    Json(config_payload(&app)).into_response()
}

// ---------------------------------------------------------------------------
// Model management REST (multi-model profiles, per-model params & API keys)
// ---------------------------------------------------------------------------

async fn api_list_models(State(app): State<Arc<AppState>>) -> Response {
    let cfg = app.config_snapshot();
    let models: Vec<Value> = cfg.models.iter().map(|m| model_view(&app, m)).collect();
    Json(json!({
        "ok": true,
        "models": models,
        "active_model_id": cfg.active_model_id,
    }))
    .into_response()
}

async fn api_create_model(
    State(app): State<Arc<AppState>>,
    Json(inp): Json<ModelInput>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    if cfg.models.len() >= 64 {
        return json_err(StatusCode::BAD_REQUEST, "模型数量不能超过 64 个");
    }
    let mut id = inp.id.clone().unwrap_or_default().trim().to_string();
    if id.is_empty() {
        let empty = HashSet::new();
        id = next_model_id(&cfg.models, &empty);
    }
    if !config::validate_model_id(&id) {
        return json_err(
            StatusCode::BAD_REQUEST,
            "模型配置 ID 只能包含字母、数字、-、_，长度 1~64",
        );
    }
    if cfg.models.iter().any(|m| m.id == id) {
        return json_err(StatusCode::BAD_REQUEST, format!("模型配置 ID 已存在：{id}"));
    }
    let mut m = new_profile(id.clone());
    apply_model_input(&mut m, &inp);
    if let Err(e) = config::validate_model_profile(&m) {
        return json_err(StatusCode::BAD_REQUEST, e);
    }
    let activate = inp.activate.unwrap_or(cfg.models.is_empty());
    cfg.models.push(m.clone());
    if activate {
        cfg.active_model_id = m.id.clone();
    }
    config::sync_active_mirror(&mut cfg);
    if inp.clear_api_key {
        config::delete_model_key(&app.var, &m.id);
    }
    if let Some(k) = inp
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if k.len() > 4096 {
            return json_err(StatusCode::BAD_REQUEST, "API Key 过长");
        }
        if let Err(e) = config::save_model_key(&app.var, &m.id, k) {
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    if let Err(e) = persist_config(&app, &cfg, activate) {
        let status = if config::validate_config(&cfg).is_err() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        return json_err(status, e);
    }
    app_log(&format!(
        "已添加模型配置（id={} model={} preset={} active={}）",
        m.id, m.model, m.provider_preset, activate
    ));
    let mut payload = config_payload(&app);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        obj.insert("model".into(), model_view(&app, &m));
    }
    Json(payload).into_response()
}

async fn api_update_model(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(inp): Json<ModelInput>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let Some(idx) = cfg.models.iter().position(|m| m.id == id) else {
        return json_err(StatusCode::NOT_FOUND, format!("模型配置不存在：{id}"));
    };
    let was_active = cfg.active_model_id == id;
    let old_key = if was_active {
        config::load_model_key(&app.var, &id).unwrap_or_default()
    } else {
        String::new()
    };
    let mut m = cfg.models[idx].clone();
    apply_model_input(&mut m, &inp);
    if let Err(e) = config::validate_model_profile(&m) {
        return json_err(StatusCode::BAD_REQUEST, e);
    }
    let profile_changed = m != cfg.models[idx];
    cfg.models[idx] = m.clone();
    config::sync_active_mirror(&mut cfg);

    // Only this model's key file is touched; other models stay untouched.
    if inp.clear_api_key {
        config::delete_model_key(&app.var, &id);
    }
    if let Some(k) = inp
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if k.len() > 4096 {
            return json_err(StatusCode::BAD_REQUEST, "API Key 过长");
        }
        if let Err(e) = config::save_model_key(&app.var, &id, k) {
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
    }
    let key_changed = if was_active {
        old_key != config::load_model_key(&app.var, &id).unwrap_or_default()
    } else {
        false
    };
    let bump = was_active && (profile_changed || key_changed);
    if let Err(e) = persist_config(&app, &cfg, bump) {
        let status = if config::validate_config(&cfg).is_err() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        return json_err(status, e);
    }
    app_log(&format!(
        "已更新模型配置（id={} model={} active={} bump={}）",
        m.id, m.model, was_active, bump
    ));
    let mut payload = config_payload(&app);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        obj.insert("model".into(), model_view(&app, &m));
    }
    Json(payload).into_response()
}

async fn api_delete_model(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let Some(idx) = cfg.models.iter().position(|m| m.id == id) else {
        return json_err(StatusCode::NOT_FOUND, format!("模型配置不存在：{id}"));
    };
    if cfg.models.len() <= 1 {
        return json_err(StatusCode::BAD_REQUEST, "至少需要保留一个模型，无法删除最后一个模型");
    }
    let was_active = cfg.active_model_id == id;
    cfg.models.remove(idx);
    if was_active {
        cfg.active_model_id = cfg.models.first().map(|m| m.id.clone()).unwrap_or_default();
    }
    config::sync_active_mirror(&mut cfg);
    if let Err(e) = persist_config(&app, &cfg, was_active) {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    config::delete_model_key(&app.var, &id);
    app_log(&format!(
        "已删除模型配置（id={} active_switched={}）",
        id, was_active
    ));
    let mut payload = config_payload(&app);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        obj.insert("deleted_id".into(), json!(id));
    }
    Json(payload).into_response()
}

async fn api_activate_model(
    State(app): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Response {
    let _guard = app.config_write.lock().await;
    let mut cfg = app.config_snapshot();
    let Some(model) = cfg.models.iter().find(|m| m.id == id).cloned() else {
        return json_err(StatusCode::NOT_FOUND, format!("模型配置不存在：{id}"));
    };
    let changed = cfg.active_model_id != id;
    if changed {
        cfg.active_model_id = id.clone();
        config::sync_active_mirror(&mut cfg);
        if let Err(e) = persist_config(&app, &cfg, true) {
            return json_err(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
        let key = app.current_key();
        app.audit.write(
            json!({
                "event": "model_switched",
                "active_model_id": model.id,
                "model": model.model,
                "provider_preset": model.provider_preset,
                "base_url": model.base_url,
            }),
            key.as_deref(),
        );
        app_log(&format!(
            "当前模型已切换（id={} model={} preset={}）",
            model.id, model.model, model.provider_preset
        ));
    }
    let mut payload = config_payload(&app);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        obj.insert("active_model".into(), model_view(&app, &model));
    }
    Json(payload).into_response()
}

#[derive(Deserialize, Default)]
struct TestReq {
    /// Test a specific saved model profile (uses its own endpoint/model/params/key).
    profile_id: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    context_window: Option<u32>,
    max_tokens: Option<u32>,
}

async fn api_config_test(State(app): State<Arc<AppState>>, Json(req): Json<TestReq>) -> Response {
    let cfg = app.config_snapshot();
    let profile = match req
        .profile_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => match cfg.models.iter().find(|m| m.id == id).cloned() {
            Some(p) => Some(p),
            None => {
                return Json(json!({"ok": false, "error": format!("模型配置不存在：{id}")}))
                    .into_response()
            }
        },
        None => None,
    };
    let base_profile = profile
        .clone()
        .or_else(|| cfg.active_model().cloned())
        .unwrap_or_default();
    let base_url = req
        .base_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| base_profile.base_url.clone());
    let model = req
        .model
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| base_profile.model.clone());
    // Explicit key > selected profile's own key > active model key (legacy no-profile call).
    let key = req
        .api_key
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            if let Some(p) = &profile {
                config::load_model_key(&app.var, &p.id)
            } else {
                app.current_key()
            }
        })
        .unwrap_or_default();
    let cw = req.context_window.unwrap_or(base_profile.context_window);
    let mt = req.max_tokens.unwrap_or(base_profile.max_tokens);
    if key.is_empty() {
        return Json(json!({"ok": false, "error": "尚未配置 API Key"}))
            .into_response();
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
    let started = now_ms();
    let res = run_model_test(&app, &base_url, &model, &key, cw, mt).await;
    let elapsed = now_ms().saturating_sub(started);
    let profile_id = profile.as_ref().map(|p| p.id.clone());
    match res {
        Ok(reply) => Json(json!({
            "ok": true,
            "reply": reply,
            "elapsed_ms": elapsed,
            "model": model,
            "base_url": base_url,
            "profile_id": profile_id,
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
            if let Err(e) = session::send_prompt(app, sess, message, behavior).await {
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

