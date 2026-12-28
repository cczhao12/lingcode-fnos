use crate::audit::{app_log, now_ms, tool_key, tool_target};
use crate::cgroup;
use crate::config::{self, WhitelistEntry, ALLOW_OPTION};
use crate::AppState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{broadcast, oneshot};

const RING_CAP: usize = 2000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub session_file: Option<String>,
}

pub struct Proc {
    pub pid: u32,
    pub pgid: i32,
    pub stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    pub generation: u64,
    pub epoch: u64,
    pub cgroup_dir: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct PendingApproval {
    pub request_id: String,
    pub tool: String,
    pub target: String,
    pub rules: Vec<(String, String)>,
    pub title: String,
    pub options: Vec<String>,
    pub created_at: u64,
    pub deadline: u64,
    pub timeout_ms: u64,
}

impl PendingApproval {
    pub fn to_json(&self, session_id: &str) -> Value {
        json!({
            "type": "approval_request",
            "id": self.request_id,
            "request_id": self.request_id,
            "session_id": session_id,
            "tool": self.tool,
            "target": self.target,
            "rules": self.rules.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
            "title": self.title,
            "options": self.options,
            "created_at": self.created_at,
            "deadline": self.deadline,
            "timeout_ms": self.timeout_ms,
        })
    }
}

pub struct Inner {
    pub meta: SessionMeta,
    pub proc: Option<Proc>,
    pub running: bool,
    pub busy: bool,
    pub pending: HashMap<String, PendingApproval>,
    pub ring: VecDeque<Value>,
    pub seq: u64,
    pub waiters: HashMap<String, oneshot::Sender<(Value, u64)>>,
    pub last_activity: u64,
    pub subscribers: usize,
    pub generation_counter: u64,
    pub turn_seq: u64,
}

pub struct Session {
    pub id: String,
    pub inner: Mutex<Inner>,
    pub tx: broadcast::Sender<(u64, Value)>,
    pub spawn_lock: tokio::sync::Mutex<()>,
}

fn lock_inner(session: &Session) -> MutexGuard<'_, Inner> {
    session.inner.lock().unwrap_or_else(|e| e.into_inner())
}

impl Session {
    pub fn new(meta: SessionMeta) -> Arc<Session> {
        let (tx, _rx) = broadcast::channel(2048);
        Arc::new(Session {
            id: meta.id.clone(),
            inner: Mutex::new(Inner {
                meta,
                proc: None,
                running: false,
                busy: false,
                pending: HashMap::new(),
                ring: VecDeque::with_capacity(256),
                seq: 0,
                waiters: HashMap::new(),
                last_activity: now_ms(),
                subscribers: 0,
                generation_counter: 0,
                turn_seq: 0,
            }),
            tx,
            spawn_lock: tokio::sync::Mutex::new(()),
        })
    }

    pub fn meta(&self) -> SessionMeta {
        lock_inner(self).meta.clone()
    }
}

/// Push an envelope to the session ring buffer and broadcast it to subscribers.
pub fn emit(session: &Arc<Session>, mut env: Value) {
    let (seq, send_res) = {
        let mut inner = lock_inner(session);
        inner.seq += 1;
        let seq = inner.seq;
        env["seq"] = json!(seq);
        inner.ring.push_back(env.clone());
        while inner.ring.len() > RING_CAP {
            inner.ring.pop_front();
        }
        let res = session.tx.send((seq, env));
        (seq, res)
    };
    let _ = (seq, send_res);
}

// ---------------------------------------------------------------------------
// Session store persistence
// ---------------------------------------------------------------------------

pub async fn persist_sessions(app: &Arc<AppState>) -> Result<(), String> {
    let list = {
        let map = app.sessions.lock().await;
        let mut v: Vec<SessionMeta> = map.values().map(|s| s.meta()).collect();
        v.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        v
    };
    let data = serde_json::to_vec_pretty(&list).map_err(|e| e.to_string())?;
    config::atomic_write(&config::sessions_store_path(&app.var), &data, 0o600)
        .map_err(|e| format!("写入 sessions.json 失败：{e}"))
}

fn discover_session_file(app: &AppState, id: &str) -> Option<String> {
    let dir = app.sessions_dir();
    let suffix = format!("_{id}.jsonl");
    let rd = fs::read_dir(&dir).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.ends_with(&suffix) || name == format!("{id}.jsonl") {
            if let Ok(md) = ent.metadata() {
                let mt = md.modified().unwrap_or(std::time::UNIX_EPOCH);
                if best.as_ref().map(|(t, _)| mt > *t).unwrap_or(true) {
                    best = Some((mt, ent.path()));
                }
            }
        }
    }
    best.map(|(_, p)| p.to_string_lossy().to_string())
}

pub async fn load_sessions(app: &Arc<AppState>) -> Result<(), String> {
    let raw = fs::read_to_string(config::sessions_store_path(&app.var)).unwrap_or_default();
    let mut metas: Vec<SessionMeta> = if raw.trim().is_empty() {
        vec![]
    } else {
        serde_json::from_str(&raw).map_err(|e| format!("sessions.json 解析失败：{e}"))?
    };
    let mut changed = false;
    for m in metas.iter_mut() {
        if m.session_file.is_none() {
            if let Some(f) = discover_session_file(app, &m.id) {
                m.session_file = Some(f);
                changed = true;
            }
        }
    }
    {
        let mut map = app.sessions.lock().await;
        for m in metas {
            map.insert(m.id.clone(), Session::new(m));
        }
    }
    if changed {
        let _ = persist_sessions(app).await;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CRUD operations used by REST routes
// ---------------------------------------------------------------------------

pub async fn list_sessions(app: &Arc<AppState>) -> Vec<Value> {
    let map = app.sessions.lock().await;
    let mut out: Vec<Value> = map
        .values()
        .map(|s| {
            let inner = lock_inner(s);
            json!({
                "id": inner.meta.id,
                "title": inner.meta.title,
                "cwd": inner.meta.cwd,
                "created_at": inner.meta.created_at,
                "updated_at": inner.meta.updated_at,
                "running": inner.running,
                "busy": inner.busy,
                "has_process": inner.proc.is_some(),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        let ua = a["updated_at"].as_u64().unwrap_or(0);
        let ub = b["updated_at"].as_u64().unwrap_or(0);
        ub.cmp(&ua)
    });
    out
}

pub async fn create_session(
    app: &Arc<AppState>,
    cwd: Option<&str>,
    title: Option<&str>,
) -> Result<SessionMeta, String> {
    let cfg = app.config_snapshot();
    let cwd_raw = cwd
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cfg.workspace_root.clone());
    let cwd_path = config::validate_session_cwd(&cwd_raw, &cfg.workspace_root)?;
    fs::create_dir_all(&cwd_path).map_err(|e| format!("创建工作目录失败：{e}"))?;
    let now = now_ms();
    let meta = SessionMeta {
        id: uuid::Uuid::new_v4().to_string(),
        title: title
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "新会话".to_string()),
        cwd: cwd_path.to_string_lossy().to_string(),
        created_at: now,
        updated_at: now,
        session_file: None,
    };
    let sess = Session::new(meta.clone());
    app.sessions.lock().await.insert(meta.id.clone(), sess);
    persist_sessions(app).await?;
    Ok(meta)
}

pub async fn delete_session(app: &Arc<AppState>, id: &str) -> Result<(), String> {
    let sess = {
        let mut map = app.sessions.lock().await;
        map.remove(id).ok_or_else(|| "会话不存在".to_string())?
    };
    let (pgid, cgroup_dir, file, pending) = {
        let mut inner = lock_inner(&sess);
        let pgid = inner.proc.as_ref().map(|p| p.pgid);
        let cg = inner.proc.as_ref().and_then(|p| p.cgroup_dir.clone());
        let pending: Vec<PendingApproval> = inner.pending.drain().map(|(_, v)| v).collect();
        inner.waiters.clear();
        (pgid, cg, inner.meta.session_file.clone(), pending)
    };
    let _ = pending;
    if let Some(pg) = pgid {
        kill_pgroup(pg, "TERM").await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        kill_pgroup(pg, "KILL").await;
    }
    if let Some(dir) = cgroup_dir {
        cgroup::cleanup_session_cgroup(&dir);
    }
    if let Some(f) = file {
        let p = PathBuf::from(&f);
        let sessions_dir = app.sessions_dir();
        let canon_dir = fs::canonicalize(&sessions_dir).unwrap_or(sessions_dir);
        if let Ok(canon_f) = fs::canonicalize(&p) {
            if canon_f.starts_with(&canon_dir) {
                let _ = fs::remove_file(&canon_f);
            }
        }
    }
    crate::attachments::remove_session_dir(&app.var, id);
    persist_sessions(app).await?;
    Ok(())
}

pub async fn rename_session(app: &Arc<AppState>, id: &str, title: &str) -> Result<SessionMeta, String> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 80 {
        return Err("标题不能为空且不超过 80 字".into());
    }
    let sess = {
        let map = app.sessions.lock().await;
        map.get(id).cloned().ok_or_else(|| "会话不存在".to_string())?
    };
    let meta = {
        let mut inner = lock_inner(&sess);
        inner.meta.title = title.to_string();
        inner.meta.updated_at = now_ms();
        inner.meta.clone()
    };
    emit(&sess, json!({"type": "session_meta", "meta": meta}));
    persist_sessions(app).await?;
    Ok(meta)
}

// ---------------------------------------------------------------------------
// Process group helpers
// ---------------------------------------------------------------------------

pub async fn kill_pgroup(pgid: i32, sig: &str) {
    if pgid <= 0 {
        return;
    }
    let arg = format!("-{pgid}");
    let res = tokio::process::Command::new("kill")
        .arg(format!("-{sig}"))
        .arg("--")
        .arg(&arg)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;
    if let Err(e) = res {
        app_log(&format!("[kill] 执行 kill -{sig} -- {arg} 失败：{e}"));
    }
}

async fn pgroup_alive(pgid: i32) -> bool {
    if pgid <= 0 {
        return false;
    }
    let arg = format!("-{pgid}");
    match tokio::process::Command::new("kill")
        .arg("-0")
        .arg("--")
        .arg(&arg)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
    {
        Ok(st) => st.success(),
        Err(_) => false,
    }
}

async fn wait_proc_gone(session: &Arc<Session>, timeout_ms: u64) -> bool {
    let deadline = now_ms() + timeout_ms;
    loop {
        if lock_inner(session).proc.is_none() {
            return true;
        }
        if now_ms() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

pub async fn terminate_session_proc(session: &Arc<Session>, grace_ms: u64) {
    let (pgid, generation) = {
        let inner = lock_inner(session);
        match &inner.proc {
            Some(p) => (p.pgid, p.generation),
            None => return,
        }
    };
    kill_pgroup(pgid, "TERM").await;
    if !wait_proc_gone(session, grace_ms).await {
        // Still present and same generation? Escalate.
        let still_same = {
            let inner = lock_inner(session);
            inner
                .proc
                .as_ref()
                .map(|p| p.generation == generation)
                .unwrap_or(false)
        };
        if still_same {
            kill_pgroup(pgid, "KILL").await;
            let _ = wait_proc_gone(session, 1500).await;
        }
    }
}

// ---------------------------------------------------------------------------
// RPC stdin write / request helper
// ---------------------------------------------------------------------------

pub async fn write_json_line(stdin: &Arc<tokio::sync::Mutex<ChildStdin>>, v: &Value) -> bool {
    let mut line = match serde_json::to_string(v) {
        Ok(s) => s,
        Err(e) => {
            app_log(&format!("[rpc] 序列化失败：{e}"));
            return false;
        }
    };
    line.push('\n');
    let mut guard = stdin.lock().await;
    let res = async {
        guard.write_all(line.as_bytes()).await?;
        guard.flush().await
    }
    .await;
    match res {
        Ok(()) => true,
        Err(e) => {
            app_log(&format!("[rpc] 写入 stdin 失败：{e}"));
            false
        }
    }
}

pub async fn rpc_request(
    _app: &Arc<AppState>,
    session: &Arc<Session>,
    mut payload: Value,
    timeout: Duration,
) -> Option<(Value, u64)> {
    let id = format!("srv-{}", uuid::Uuid::new_v4());
    payload["id"] = json!(id);
    let (tx, rx) = oneshot::channel::< (Value, u64) >();
    let stdin = {
        let mut inner = lock_inner(session);
        let p = inner.proc.as_ref()?;
        let stdin = p.stdin.clone();
        inner.waiters.insert(id.clone(), tx);
        stdin
    };
    if !write_json_line(&stdin, &payload).await {
        lock_inner(session).waiters.remove(&id);
        return None;
    }
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(v)) => Some(v),
        _ => {
            lock_inner(session).waiters.remove(&id);
            None
        }
    }
}

async fn respond_ui(session: &Arc<Session>, _request_id: &str, value: Value) -> bool {
    let stdin = { lock_inner(session).proc.as_ref().map(|p| p.stdin.clone()) };
    match stdin {
        Some(s) => write_json_line(&s, &value).await,
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Spawn Ling subprocess
// ---------------------------------------------------------------------------

pub async fn ensure_proc(app: &Arc<AppState>, session: &Arc<Session>) -> Result<(), String> {
    let _spawn_guard = session.spawn_lock.lock().await;

    // Reuse a live process that matches the current config epoch.
    let (existing_stale_pgid, existing_generation) = {
        let mut inner = lock_inner(session);
        if let Some(p) = &inner.proc {
            if p.epoch == app.epoch() || inner.running || inner.busy {
                inner.last_activity = now_ms();
                return Ok(());
            }
            (Some(p.pgid), Some(p.generation))
        } else {
            (None, None)
        }
    };
    if let (Some(pgid), Some(gen)) = (existing_stale_pgid, existing_generation) {
        // Config changed while idle: stop the old process and spawn a fresh one below.
        kill_pgroup(pgid, "TERM").await;
        if !wait_proc_gone(session, 2500).await {
            let same = lock_inner(session)
                .proc
                .as_ref()
                .map(|p| p.generation == gen)
                .unwrap_or(false);
            if same {
                kill_pgroup(pgid, "KILL").await;
                let _ = wait_proc_gone(session, 1500).await;
            }
        }
    }

    if !app.runtime_bin.exists() {
        return Err(format!(
            "未找到 Ling 运行时：{}（请确认 fpk 内 runtime/lingcode/ 完整）",
            app.runtime_bin.display()
        ));
    }
    if !app.extension_path.exists() {
        return Err(format!(
            "未找到权限扩展：{}",
            app.extension_path.display()
        ));
    }
    let cfg = app.config_snapshot();
    let epoch = app.epoch();
    let resolved = cfg.resolved_active().ok_or_else(|| {
        "尚未配置模型服务商，请先在「设置 → 模型」中添加服务商和模型".to_string()
    })?;
    let provider = resolved.provider;
    let active = resolved.model;
    if let Err(e) = config::validate_provider_model(&active) {
        return Err(format!("当前模型配置无效：{e}"));
    }
    if let Err(e) = config::validate_base_url(&provider.base_url) {
        return Err(format!("服务商「{}」配置无效：{e}", provider.display_name()));
    }
    // Endpoint + API key are provider-level: one link and one API per provider, shared by
    // all models under it. Switching models never reuses another provider's credentials.
    let key = config::load_provider_key(&app.var, &provider.id).ok_or_else(|| {
        format!(
            "服务商「{}」尚未配置 API Key，请先在「设置 → 模型」中填写并保存",
            provider.display_name()
        )
    })?;

    let (cwd_str, resume_file) = {
        let inner = lock_inner(session);
        (inner.meta.cwd.clone(), inner.meta.session_file.clone())
    };
    let cwd_path = config::validate_session_cwd(&cwd_str, &cfg.workspace_root)?;
    fs::create_dir_all(&cwd_path).map_err(|e| format!("创建工作目录失败：{e}"))?;
    let resume = resume_file.filter(|f| Path::new(f).is_file());

    let mut cmd = tokio::process::Command::new(&app.runtime_bin);
    cmd.current_dir(&cwd_path);
    cmd.arg("--mode").arg("rpc");
    cmd.arg("--session-dir").arg(app.sessions_dir());
    if let Some(f) = &resume {
        cmd.arg("--session").arg(f);
    } else {
        cmd.arg("--session-id").arg(&session.id);
    }
    cmd.arg("--provider").arg("fnos-custom");
    cmd.arg("--model").arg(active.model.trim());
    cmd.arg("--no-approve");
    cmd.arg("--no-extensions");
    cmd.arg("-e").arg(&app.extension_path);

    for k in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
    ] {
        cmd.env_remove(k);
    }
    let path_env = format!(
        "{}:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        app.runtime_bin_dir.display()
    );
    cmd.env("HOME", app.ling_home());
    cmd.env("LINGCODE_CODING_AGENT_DIR", app.ling_agent());
    cmd.env("LINGCODE_CODING_AGENT_SESSION_DIR", app.sessions_dir());
    cmd.env("PATH", path_env);
    cmd.env("LANG", "C.UTF-8");
    cmd.env("NO_COLOR", "1");
    cmd.env("TERM", "dumb");
    cmd.env("LING_PERMISSION_MODE_FILE", config::mode_path(&app.var));
    cmd.env("LING_PERMISSION_RULES_FILE", config::rules_path(&app.var));
    cmd.env("LING_CUSTOM_BASE_URL", provider.base_url.trim());
    cmd.env("LING_CUSTOM_API_KEY", &key);
    cmd.env("LING_CUSTOM_MODEL", active.model.trim());
    cmd.env(
        "LING_CUSTOM_MODELS",
        config::Config::provider_models_env_json(&provider),
    );
    cmd.env("LING_CUSTOM_CONTEXT_WINDOW", active.context_window.to_string());
    cmd.env("LING_CUSTOM_MAX_TOKENS", active.max_tokens.to_string());

    let log_path = app
        .logs_dir()
        .join(format!("ling-{}.log", &session.id[..session.id.len().min(8)]));
    let log_file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| format!("打开 Ling 日志文件失败：{e}"))?;

    cmd.stdin(std::process::Stdio::piped());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::from(log_file));
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(|e| format!("启动 Ling 失败：{e}"))?;
    let pid = child.id().unwrap_or(0);
    let stdin = child.stdin.take().ok_or_else(|| "无法获取 Ling stdin".to_string())?;
    let stdout = child.stdout.take().ok_or_else(|| "无法获取 Ling stdout".to_string())?;

    let generation = {
        let mut inner = lock_inner(session);
        inner.generation_counter += 1;
        let gen = inner.generation_counter;
        inner.proc = Some(Proc {
            pid,
            pgid: pid as i32,
            stdin: Arc::new(tokio::sync::Mutex::new(stdin)),
            generation: gen,
            epoch,
            cgroup_dir: None,
        });
        inner.running = false;
        inner.busy = false;
        inner.last_activity = now_ms();
        gen
    };
    app_log(&format!(
        "已启动 Ling 子进程（session={} pid={} resume={} provider={} model_profile={} model={}）",
        session.id,
        pid,
        resume.is_some(),
        provider.id,
        active.id,
        active.model
    ));

    // Resource limits via cgroup v2.
    let mem = cgroup::memory_bytes(cfg.memory_gib);
    let cpu = cgroup::cpu_quota(cfg.cpu_cores);
    match cgroup::setup_session_cgroup(&session.id, pid, mem, cpu) {
        Ok(dir) => {
            {
                let mut inner = lock_inner(session);
                if let Some(p) = inner.proc.as_mut() {
                    if p.generation == generation {
                        p.cgroup_dir = Some(dir);
                    }
                }
            }
            // Report the limits that are actually present in the cgroup (verify, don't assume).
            let live = cgroup::read_limits(&base_cgroup_dir(&session.id));
            match live {
                Some((m, q)) => app.set_cgroup_status(
                    true,
                    format!(
                        "限额已生效：内存 {:.2} GiB / CPU {:.2} 核（会话进程已应用）",
                        m as f64 / (1024.0 * 1024.0 * 1024.0),
                        q as f64 / 100_000.0
                    ),
                ),
                None => app.set_cgroup_status(
                    true,
                    format!(
                        "限额已生效：内存 {:.2} GiB / CPU {:.2} 核",
                        cfg.memory_gib, cfg.cpu_cores
                    ),
                ),
            }
        }
        Err(e) => {
            app_log(&format!("WARNING: cgroup 限额未生效（session={}）：{e}", session.id));
            app.set_cgroup_status(false, format!("限额未生效：{e}"));
        }
    }

    spawn_reader(app.clone(), session.clone(), stdout, child, generation);

    // Ask Ling for the session file path (also warms up the RPC channel).
    if let Some((resp, _)) = rpc_request(
        app,
        session,
        json!({"type": "get_state"}),
        Duration::from_secs(8),
    )
    .await
    {
        if let Some(sf) = resp["data"]["sessionFile"].as_str() {
            if !sf.is_empty() {
                set_session_file(app, session, sf).await;
            }
        }
    }
    if lock_inner(session).meta.session_file.is_none() {
        if let Some(f) = discover_session_file(app, &session.id) {
            set_session_file(app, session, &f).await;
        }
    }
    Ok(())
}

fn base_cgroup_dir(session_id: &str) -> PathBuf {
    let safe_id: String = session_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    PathBuf::from("/sys/fs/cgroup/lingcode-fnos").join(safe_id)
}

/// Re-apply the current config's resource limits to every live session cgroup immediately.
/// Returns (updated_count, skipped_count_without_cgroup, errors).
pub async fn reapply_cgroup_limits(app: &Arc<AppState>) -> (usize, usize, Vec<String>) {
    let cfg = app.config_snapshot();
    let mem = cgroup::memory_bytes(cfg.memory_gib);
    let cpu = cgroup::cpu_quota(cfg.cpu_cores);
    let sessions: Vec<Arc<Session>> = {
        let map = app.sessions.lock().await;
        map.values().cloned().collect()
    };
    let mut updated = 0usize;
    let mut skipped = 0usize;
    let mut errors: Vec<String> = Vec::new();
    for s in sessions {
        let (has_proc, dir) = {
            let inner = lock_inner(&s);
            match &inner.proc {
                Some(p) => (true, p.cgroup_dir.clone()),
                None => (false, None),
            }
        };
        if !has_proc {
            continue;
        }
        let Some(dir) = dir else {
            skipped += 1;
            continue;
        };
        match cgroup::apply_limits(&dir, mem, cpu) {
            Ok(()) => {
                updated += 1;
                app_log(&format!(
                    "[cgroup] 已实时更新会话 {} 限额：内存 {:.2} GiB / CPU {:.2} 核",
                    s.id, cfg.memory_gib, cfg.cpu_cores
                ));
            }
            Err(e) => {
                let msg = format!(
                    "会话 {} 限额更新失败：{e}",
                    &s.id[..s.id.len().min(8)]
                );
                app_log(&format!("WARNING: {msg}"));
                errors.push(msg);
            }
        }
    }
    (updated, skipped, errors)
}

async fn set_session_file(app: &Arc<AppState>, session: &Arc<Session>, sf: &str) {
    let changed = {
        let mut inner = lock_inner(session);
        if inner.meta.session_file.as_deref() == Some(sf) {
            false
        } else {
            inner.meta.session_file = Some(sf.to_string());
            true
        }
    };
    if changed {
        let _ = persist_sessions(app).await;
    }
}

fn spawn_reader(
    app: Arc<AppState>,
    session: Arc<Session>,
    stdout: ChildStdout,
    mut child: Child,
    generation: u64,
) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) => break,
                Ok(_) => {
                    while matches!(buf.last(), Some(b'\n') | Some(b'\r')) {
                        buf.pop();
                    }
                    if buf.is_empty() {
                        continue;
                    }
                    let line = String::from_utf8_lossy(&buf);
                    if line.trim().is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<Value>(&line) {
                        Ok(v) => handle_rpc_message(&app, &session, generation, v).await,
                        Err(e) => {
                            app_log(&format!(
                                "[rpc] 跳过无法解析的 JSON 帧（session={}）：{e}",
                                session.id
                            ));
                        }
                    }
                }
                Err(e) => {
                    app_log(&format!(
                        "[rpc] 读取 Ling stdout 失败（session={}）：{e}",
                        session.id
                    ));
                    break;
                }
            }
        }
        let status = child.wait().await;
        on_proc_exit(&app, &session, generation, status).await;
    });
}

async fn on_proc_exit(
    app: &Arc<AppState>,
    session: &Arc<Session>,
    generation: u64,
    status: std::io::Result<std::process::ExitStatus>,
) {
    let (pending_items, cgroup_dir) = {
        let mut inner = lock_inner(session);
        match &inner.proc {
            Some(p) if p.generation == generation => {}
            _ => return, // stale task from an older process
        }
        let cg = inner.proc.as_ref().and_then(|p| p.cgroup_dir.clone());
        inner.proc = None;
        inner.running = false;
        inner.busy = false;
        inner.meta.updated_at = now_ms();
        inner.waiters.clear();
        let pend: Vec<PendingApproval> = inner.pending.drain().map(|(_, v)| v).collect();
        (pend, cg)
    };
    if let Some(dir) = cgroup_dir {
        cgroup::cleanup_session_cgroup(&dir);
    }
    let key = app.current_key();
    for p in pending_items {
        emit(
            session,
            json!({
                "type": "approval_resolved",
                "id": p.request_id,
                "request_id": p.request_id,
                "resolution": "process-exit",
                "allowed": false,
            }),
        );
        app.audit.write(
            json!({
                "event": "approval_resolved",
                "session_id": session.id,
                "request_id": p.request_id,
                "resolution": "process-exit",
                "allowed": false,
                "tool": p.tool,
                "target": p.target,
            }),
            key.as_deref(),
        );
    }
    let st = match status {
        Ok(s) => format!("{s}"),
        Err(e) => format!("wait 失败：{e}"),
    };
    app_log(&format!(
        "Ling 子进程已退出（session={} status={}）",
        session.id, st
    ));
    emit(session, json!({"type": "process_exit", "reason": "exited"}));
    let _ = persist_sessions(app).await;
}

// ---------------------------------------------------------------------------
// RPC message dispatch
// ---------------------------------------------------------------------------

async fn handle_rpc_message(
    app: &Arc<AppState>,
    session: &Arc<Session>,
    generation: u64,
    v: Value,
) {
    // Ignore frames from an old process generation.
    let current_ok = {
        let inner = lock_inner(session);
        inner
            .proc
            .as_ref()
            .map(|p| p.generation == generation)
            .unwrap_or(false)
    };
    if !current_ok {
        return;
    }
    let ty = v.get("type").and_then(|t| t.as_str()).unwrap_or("").to_string();
    match ty.as_str() {
        "response" => {
            let id = v.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
            if id.starts_with("srv-") {
                let waiter = lock_inner(session).waiters.remove(&id);
                if let Some(tx) = waiter {
                    let seq = lock_inner(session).seq;
                    let _ = tx.send((v, seq));
                }
            } else {
                emit(session, json!({"type": "rpc", "event": v}));
            }
        }
        "extension_ui_request" => {
            handle_extension_ui(app, session, v).await;
        }
        "agent_start" => {
            {
                let mut inner = lock_inner(session);
                inner.running = true;
                inner.busy = true;
                inner.last_activity = now_ms();
            }
            emit(session, json!({"type": "rpc", "event": v}));
        }
        "agent_settled" => {
            let settled_ms = now_ms();
            {
                let mut inner = lock_inner(session);
                inner.running = false;
                inner.busy = false;
                inner.last_activity = settled_ms;
                inner.meta.updated_at = settled_ms;
            }
            emit(session, json!({"type": "rpc", "event": v}));
            let _ = persist_sessions(app).await;
            // File ownership normalization after each settled run (async, never blocks RPC).
            spawn_chown(app.clone(), session.clone());
        }
        "tool_execution_start" => {
            let tool = v.get("toolName").and_then(|t| t.as_str()).unwrap_or("").to_string();
            let args = v.get("args").cloned().unwrap_or(Value::Null);
            let key = app.current_key();
            app.audit.write(
                json!({
                    "event": "tool_execution_start",
                    "session_id": session.id,
                    "tool": tool,
                    "tool_key": tool_key(&tool),
                    "tool_call_id": v.get("toolCallId").cloned().unwrap_or(Value::Null),
                    "target": tool_target(&tool, &args),
                }),
                key.as_deref(),
            );
            lock_inner(session).last_activity = now_ms();
            emit(session, json!({"type": "rpc", "event": v}));
        }
        "tool_execution_end" => {
            let tool = v.get("toolName").and_then(|t| t.as_str()).unwrap_or("").to_string();
            let is_error = v.get("isError").and_then(|b| b.as_bool()).unwrap_or(false);
            let exit_code = v
                .pointer("/result/details/exitCode")
                .or_else(|| v.pointer("/result/details/exit_code"))
                .cloned()
                .unwrap_or(Value::Null);
            let key = app.current_key();
            app.audit.write(
                json!({
                    "event": "tool_execution_end",
                    "session_id": session.id,
                    "tool": tool,
                    "tool_key": tool_key(&tool),
                    "tool_call_id": v.get("toolCallId").cloned().unwrap_or(Value::Null),
                    "is_error": is_error,
                    "exit_code": exit_code,
                }),
                key.as_deref(),
            );
            lock_inner(session).last_activity = now_ms();
            emit(session, json!({"type": "rpc", "event": v}));
        }
        _ => {
            lock_inner(session).last_activity = now_ms();
            emit(session, json!({"type": "rpc", "event": v}));
        }
    }
}

// ---------------------------------------------------------------------------
// Extension UI / approval bridge
// ---------------------------------------------------------------------------

async fn handle_extension_ui(app: &Arc<AppState>, session: &Arc<Session>, v: Value) {
    let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
    let req_id = v.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
    match method.as_str() {
        "select" => {
            let options: Vec<String> = v
                .get("options")
                .and_then(|o| o.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            if !options.iter().any(|o| o == ALLOW_OPTION) {
                // Not our permission dialog; fail-close immediately.
                let resp = json!({"type": "extension_ui_response", "id": req_id, "cancelled": true});
                respond_ui(session, &req_id, resp).await;
                emit(
                    session,
                    json!({"type": "ui_notify", "notifyType": "warning", "message": "已自动取消未知的扩展选择框"}),
                );
                return;
            }
            let title = v.get("title").and_then(|t| t.as_str()).unwrap_or("").to_string();
            let (rules, tool, target) = config::parse_approval_title(&title);
            let timeout_sec = app.config_snapshot().approval_timeout_sec.clamp(5, 600);
            let timeout_ms = timeout_sec * 1000;
            let created = now_ms();
            let pending = PendingApproval {
                request_id: req_id.clone(),
                tool,
                target,
                rules,
                title,
                options,
                created_at: created,
                deadline: created + timeout_ms,
                timeout_ms,
            };
            let subscribers = {
                let mut inner = lock_inner(session);
                if inner.subscribers > 0 {
                    inner.pending.insert(req_id.clone(), pending.clone());
                }
                inner.subscribers
            };
            if subscribers == 0 {
                // Fail-close: nobody online to approve -> cancel immediately.
                let resp = json!({"type": "extension_ui_response", "id": req_id, "cancelled": true});
                respond_ui(session, &req_id, resp).await;
                let key = app.current_key();
                app.audit.write(
                    json!({
                        "event": "approval_resolved",
                        "session_id": session.id,
                        "request_id": req_id,
                        "resolution": "no-client",
                        "allowed": false,
                        "tool": pending.tool,
                        "target": pending.target,
                    }),
                    key.as_deref(),
                );
                app_log(&format!(
                    "审批请求 {} 无在线前端，已按 fail-close 立即取消（session={}）",
                    req_id, session.id
                ));
                return;
            }
            let key = app.current_key();
            app.audit.write(
                json!({
                    "event": "approval_request",
                    "session_id": session.id,
                    "request_id": req_id,
                    "timeout_ms": timeout_ms,
                    "tool": pending.tool,
                    "target": pending.target,
                    "rules": pending.rules.iter().map(|(i, n)| json!({"id": i, "name": n})).collect::<Vec<_>>(),
                }),
                key.as_deref(),
            );
            emit(session, pending.to_json(&session.id));

            // Backend-side timeout (fail-close).
            let app2 = app.clone();
            let sess2 = session.clone();
            let rid = req_id.clone();
            let t_ms = timeout_ms;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(t_ms)).await;
                let removed = lock_inner(&sess2).pending.remove(&rid);
                if let Some(p) = removed {
                    let resp = json!({"type": "extension_ui_response", "id": rid, "cancelled": true});
                    respond_ui(&sess2, &rid, resp).await;
                    let key = app2.current_key();
                    app2.audit.write(
                        json!({
                            "event": "approval_resolved",
                            "session_id": sess2.id,
                            "request_id": rid,
                            "resolution": "timeout",
                            "allowed": false,
                            "tool": p.tool,
                            "target": p.target,
                        }),
                        key.as_deref(),
                    );
                    emit(
                        &sess2,
                        json!({
                            "type": "approval_resolved",
                            "id": rid,
                            "request_id": rid,
                            "resolution": "timeout",
                            "allowed": false,
                        }),
                    );
                }
            });
        }
        "confirm" | "input" | "editor" => {
            let resp = json!({"type": "extension_ui_response", "id": req_id, "cancelled": true});
            respond_ui(session, &req_id, resp).await;
            app_log(&format!(
                "已自动取消未知扩展对话框 method={method}（session={}）",
                session.id
            ));
        }
        "notify" => {
            let msg = v.get("message").and_then(|m| m.as_str()).unwrap_or("");
            let kind = v.get("notifyType").and_then(|m| m.as_str()).unwrap_or("info");
            emit(
                session,
                json!({"type": "ui_notify", "notifyType": kind, "message": msg}),
            );
        }
        _ => {
            // Fire-and-forget UI methods (setStatus/setWidget/...) are ignored.
        }
    }
}

pub async fn resolve_approval(
    app: &Arc<AppState>,
    session: &Arc<Session>,
    request_id: &str,
    allow: bool,
    add_whitelist: bool,
) -> Result<Value, String> {
    let (pending, stdin) = {
        let mut inner = lock_inner(session);
        let p = inner
            .pending
            .remove(request_id)
            .ok_or_else(|| "审批请求不存在、已处理或已超时".to_string())?;
        let stdin = inner
            .proc
            .as_ref()
            .map(|p| p.stdin.clone())
            .ok_or_else(|| "会话进程已退出，审批失效".to_string())?;
        (p, stdin)
    };
    if allow && add_whitelist {
        let rule_id = pending
            .rules
            .first()
            .map(|(id, _)| id.clone())
            .unwrap_or_else(|| "*".to_string());
        let pattern = pending.target.trim().to_string();
        if !pattern.is_empty() {
            if let Err(e) = add_whitelist_entry(app, &rule_id, "exact", &pattern, "审批卡片一键加白名单") {
                app_log(&format!("WARNING: 添加白名单失败：{e}"));
            }
        }
    }
    let resp = if allow {
        json!({"type": "extension_ui_response", "id": request_id, "value": ALLOW_OPTION})
    } else {
        json!({"type": "extension_ui_response", "id": request_id, "cancelled": true})
    };
    if !write_json_line(&stdin, &resp).await {
        return Err("写入 Ling 审批回包失败（进程可能已退出）".into());
    }
    let key = app.current_key();
    let resolution = if allow { "allowed" } else { "rejected" };
    app.audit.write(
        json!({
            "event": "approval_resolved",
            "session_id": session.id,
            "request_id": request_id,
            "resolution": resolution,
            "allowed": allow,
            "tool": pending.tool,
            "target": pending.target,
        }),
        key.as_deref(),
    );
    emit(
        session,
        json!({
            "type": "approval_resolved",
            "id": request_id,
            "request_id": request_id,
            "resolution": resolution,
            "allowed": allow,
        }),
    );
    Ok(json!({"ok": true, "resolution": resolution}))
}

/// Cancel every pending approval of a session (used on mode switch to off / disconnect).
pub async fn cancel_all_pending(app: &Arc<AppState>, session: &Arc<Session>, resolution: &str) {
    let items: Vec<PendingApproval> = {
        let mut inner = lock_inner(session);
        inner.pending.drain().map(|(_, v)| v).collect()
    };
    let key = app.current_key();
    for p in items {
        let resp = json!({"type": "extension_ui_response", "id": p.request_id, "cancelled": true});
        respond_ui(session, &p.request_id, resp).await;
        app.audit.write(
            json!({
                "event": "approval_resolved",
                "session_id": session.id,
                "request_id": p.request_id,
                "resolution": resolution,
                "allowed": false,
                "tool": p.tool,
                "target": p.target,
            }),
            key.as_deref(),
        );
        emit(
            session,
            json!({
                "type": "approval_resolved",
                "id": p.request_id,
                "request_id": p.request_id,
                "resolution": resolution,
                "allowed": false,
            }),
        );
    }
}

pub async fn cancel_all_pending_everywhere(app: &Arc<AppState>, resolution: &str) {
    let list: Vec<Arc<Session>> = {
        let map = app.sessions.lock().await;
        map.values().cloned().collect()
    };
    for s in list {
        cancel_all_pending(app, &s, resolution).await;
    }
}

// ---------------------------------------------------------------------------
// Prompt / abort
// ---------------------------------------------------------------------------

fn make_title(message: &str) -> String {
    let first = message.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let t: String = first.chars().take(40).collect();
    if t.is_empty() {
        "新会话".into()
    } else {
        t
    }
}

const MAX_PROMPT_IMAGES: usize = 4;
const MAX_IMAGE_BASE64_LEN: usize = 7_000_000;

fn normalize_prompt_images(images: Option<&Value>) -> Result<Option<Vec<Value>>, String> {
    let Some(v) = images else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let arr = v
        .as_array()
        .ok_or_else(|| "images 必须是图片数组".to_string())?;
    if arr.is_empty() {
        return Ok(None);
    }
    if arr.len() > MAX_PROMPT_IMAGES {
        return Err(format!("一次最多附加 {MAX_PROMPT_IMAGES} 张图片"));
    }
    let mut out = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("第 {} 张图片格式无效", i + 1))?;
        let ty = obj
            .get("type")
            .and_then(|x| x.as_str())
            .unwrap_or("image");
        if ty != "image" {
            return Err(format!("第 {} 个附件不是图片类型", i + 1));
        }
        let raw_mime = obj
            .get("mimeType")
            .or_else(|| obj.get("mediaType"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let mime = match raw_mime.as_str() {
            "image/jpg" | "image/pjpeg" => "image/jpeg",
            "image/png" => "image/png",
            "image/jpeg" => "image/jpeg",
            "image/webp" => "image/webp",
            "image/gif" => "image/gif",
            _ => {
                return Err(format!(
                    "第 {} 张图片类型不支持：{}（仅支持 PNG/JPEG/WebP/GIF）",
                    i + 1,
                    if raw_mime.is_empty() { "未知" } else { raw_mime.as_str() }
                ))
            }
        };
        let data = obj
            .get("data")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim();
        if data.is_empty() {
            return Err(format!("第 {} 张图片内容为空", i + 1));
        }
        if data.len() > MAX_IMAGE_BASE64_LEN {
            return Err(format!(
                "第 {} 张图片过大（单张上限约 5MB）",
                i + 1
            ));
        }
        out.push(json!({
            "type": "image",
            "data": data,
            "mimeType": mime,
        }));
    }
    Ok(Some(out))
}

fn normalize_attachment_ids(v: Option<&Value>) -> Result<Vec<String>, String> {
    let Some(v) = v else {
        return Ok(Vec::new());
    };
    if v.is_null() {
        return Ok(Vec::new());
    }
    let arr = v
        .as_array()
        .ok_or_else(|| "attachments 必须是附件 ID 数组".to_string())?;
    if arr.len() > crate::attachments::MAX_FILES_PER_PROMPT {
        return Err(format!(
            "一次最多附加 {} 个文件",
            crate::attachments::MAX_FILES_PER_PROMPT
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let id = match item {
            Value::String(s) => s.trim().to_string(),
            Value::Object(o) => o
                .get("id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
            _ => String::new(),
        };
        if id.is_empty() {
            return Err(format!("第 {} 个附件 ID 无效", i + 1));
        }
        out.push(id);
    }
    Ok(out)
}

pub async fn send_prompt(
    app: &Arc<AppState>,
    session: &Arc<Session>,
    message: &str,
    behavior: Option<&str>,
    images: Option<&Value>,
    attachments: Option<&Value>,
) -> Result<(), String> {
    let normalized_images = normalize_prompt_images(images)?;
    let has_images = normalized_images.is_some();
    let file_ids = normalize_attachment_ids(attachments)?;
    let resolved_files = if file_ids.is_empty() {
        Vec::new()
    } else {
        crate::attachments::resolve_for_prompt(&app.var, &session.id, &file_ids)?
    };
    let has_files = !resolved_files.is_empty();
    if message.trim().is_empty() && !has_images && !has_files {
        return Err("消息不能为空".into());
    }
    if message.len() > 512 * 1024 {
        return Err("消息过长（上限 512KB）".into());
    }
    // The file manifest block is appended to the prompt text so Ling learns each file's
    // server path (it can read/process them with tools) and the web UI can render cards.
    let effective_message = if has_files {
        let block = crate::attachments::build_prompt_block(&resolved_files);
        if message.trim().is_empty() {
            block.trim_start().to_string()
        } else {
            format!("{}{}", message.trim_end(), block)
        }
    } else {
        message.to_string()
    };
    ensure_proc(app, session).await?;

    let (busy_before, stdin, title_update) = {
        let inner = lock_inner(session);
        let p = inner
            .proc
            .as_ref()
            .ok_or_else(|| "Ling 进程未启动".to_string())?;
        let need_title = inner.meta.title == "新会话" || inner.meta.title.trim().is_empty();
        (
            inner.running || inner.busy,
            p.stdin.clone(),
            if need_title {
                if message.trim().is_empty() {
                    if let Some((fm, _)) = resolved_files.first() {
                        Some(fm.name.chars().take(40).collect::<String>())
                    } else if has_images {
                        Some("图片任务".to_string())
                    } else {
                        Some("新会话".to_string())
                    }
                } else {
                    Some(make_title(message))
                }
            } else {
                None
            },
        )
    };

    let id = format!("srv-prompt-{}", uuid::Uuid::new_v4());
    let mut payload = json!({"id": id, "type": "prompt", "message": effective_message});
    if let Some(imgs) = normalized_images {
        payload["images"] = Value::Array(imgs);
    }
    if busy_before {
        let b = match behavior {
            Some("steer") => "steer",
            _ => "followUp",
        };
        payload["streamingBehavior"] = json!(b);
    }
    let (tx, rx) = oneshot::channel::<(Value, u64)>();
    lock_inner(session).waiters.insert(id.clone(), tx);
    if !write_json_line(&stdin, &payload).await {
        lock_inner(session).waiters.remove(&id);
        return Err("写入 Ling stdin 失败".into());
    }
    let resp = match tokio::time::timeout(Duration::from_secs(15), rx).await {
        Ok(Ok((v, _))) => v,
        _ => {
            lock_inner(session).waiters.remove(&id);
            return Err("Ling 未在 15 秒内响应发送请求".into());
        }
    };
    if resp.get("success").and_then(|b| b.as_bool()) != Some(true) {
        let err = resp
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("Ling 拒绝了该消息")
            .to_string();
        return Err(err);
    }
    let meta_now = {
        let mut inner = lock_inner(session);
        inner.busy = true;
        inner.turn_seq = inner.turn_seq.wrapping_add(1);
        inner.last_activity = now_ms();
        inner.meta.updated_at = now_ms();
        if let Some(t) = title_update {
            if inner.meta.title == "新会话" || inner.meta.title.trim().is_empty() {
                inner.meta.title = t;
            }
        }
        inner.meta.clone()
    };
    emit(session, json!({"type": "session_meta", "meta": meta_now}));
    let _ = persist_sessions(app).await;
    Ok(())
}

pub async fn send_abort(_app: &Arc<AppState>, session: &Arc<Session>) -> Result<(), String> {
    let (stdin, generation, pgid, active, turn_seq) = {
        let inner = lock_inner(session);
        match &inner.proc {
            Some(p) => (
                p.stdin.clone(),
                p.generation,
                p.pgid,
                inner.running || inner.busy,
                inner.turn_seq,
            ),
            None => return Ok(()),
        }
    };
    if !active {
        return Ok(());
    }
    let payload = json!({"id": format!("srv-abort-{}", uuid::Uuid::new_v4()), "type": "abort"});
    let _ = write_json_line(&stdin, &payload).await;
    let sess2 = session.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let still = {
            let inner = lock_inner(&sess2);
            match &inner.proc {
                // Only force-kill when the *same* turn is still stuck; a newer prompt
                // (turn_seq changed) must never be killed by an old abort watchdog.
                Some(p) => {
                    p.generation == generation
                        && inner.turn_seq == turn_seq
                        && (inner.running || inner.busy)
                }
                None => false,
            }
        };
        if still {
            app_log(&format!(
                "停止请求 5 秒未生效，强制终止进程组（session={}）",
                sess2.id
            ));
            kill_pgroup(pgid, "TERM").await;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let still2 = {
                let inner = lock_inner(&sess2);
                inner
                    .proc
                    .as_ref()
                    .map(|p| p.generation == generation)
                    .unwrap_or(false)
            };
            if still2 {
                kill_pgroup(pgid, "KILL").await;
            }
            emit(
                &sess2,
                json!({"type": "ui_notify", "notifyType": "warning", "message": "停止超时，已强制终止当前回合进程"}),
            );
        }
    });
    Ok(())
}

// ---------------------------------------------------------------------------
// Snapshot building (for WS reconnect)
// ---------------------------------------------------------------------------

pub struct Snapshot {
    pub messages: Vec<Value>,
    pub cut_seq: u64,
    pub running: bool,
    pub busy: bool,
    pub pending: Vec<Value>,
    pub meta: SessionMeta,
    pub has_proc: bool,
}

pub async fn build_snapshot(app: &Arc<AppState>, session: &Arc<Session>) -> Snapshot {
    let has_proc = { lock_inner(session).proc.is_some() };
    if has_proc {
        if let Some((resp, cut)) = rpc_request(
            app,
            session,
            json!({"type": "get_messages"}),
            Duration::from_secs(8),
        )
        .await
        {
            if resp.get("success").and_then(|b| b.as_bool()) == Some(true) {
                let messages = resp
                    .pointer("/data/messages")
                    .and_then(|m| m.as_array())
                    .cloned()
                    .unwrap_or_default();
                let inner = lock_inner(session);
                return Snapshot {
                    messages,
                    cut_seq: cut,
                    running: inner.running,
                    busy: inner.busy,
                    pending: inner
                        .pending
                        .values()
                        .map(|p| p.to_json(&inner.meta.id))
                        .collect(),
                    meta: inner.meta.clone(),
                    has_proc,
                };
            }
        }
    }
    let inner = lock_inner(session);
    let messages = inner
        .meta
        .session_file
        .as_ref()
        .map(|f| config::parse_session_file(Path::new(f)))
        .unwrap_or_default();
    Snapshot {
        messages,
        cut_seq: inner.seq,
        running: inner.running,
        busy: inner.busy,
        pending: inner
            .pending
            .values()
            .map(|p| p.to_json(&inner.meta.id))
            .collect(),
        meta: inner.meta.clone(),
        has_proc,
    }
}

// ---------------------------------------------------------------------------
// Whitelist helpers
// ---------------------------------------------------------------------------

pub fn add_whitelist_entry(
    app: &Arc<AppState>,
    rule_id: &str,
    kind: &str,
    pattern: &str,
    note: &str,
) -> Result<WhitelistEntry, String> {
    let _g = app.rules_lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut rules = config::load_or_init_rules(&app.var);
    if let Some(existing) = rules
        .whitelist
        .iter()
        .find(|w| w.rule_id == rule_id && w.kind == kind && w.pattern == pattern)
    {
        return Ok(existing.clone());
    }
    let entry = WhitelistEntry {
        id: format!("wl-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
        rule_id: rule_id.to_string(),
        kind: kind.to_string(),
        pattern: pattern.to_string(),
        note: note.to_string(),
        created_at: now_ms(),
    };
    rules.whitelist.push(entry.clone());
    config::save_rules(&app.var, &rules)?;
    Ok(entry)
}

pub fn remove_whitelist_entry(app: &Arc<AppState>, id: &str) -> Result<bool, String> {
    let _g = app.rules_lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut rules = config::load_or_init_rules(&app.var);
    let before = rules.whitelist.len();
    rules.whitelist.retain(|w| w.id != id);
    if rules.whitelist.len() == before {
        return Ok(false);
    }
    config::save_rules(&app.var, &rules)?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// chown after settled
// ---------------------------------------------------------------------------

fn spawn_chown(app: Arc<AppState>, session: Arc<Session>) {
    let (cwd, cfg) = {
        let inner = lock_inner(&session);
        (inner.meta.cwd.clone(), app.config_snapshot())
    };
    let key = app.current_key();
    tokio::task::spawn_blocking(move || {
        let target = cfg.chown_target.clone();
        match config::validate_chown_cwd(&cwd, &cfg.workspace_root) {
            Err(e) => {
                app_log(&format!("[chown] 拒绝执行（session={} cwd={}）：{e}", session.id, cwd));
                app.audit.write(
                    json!({
                        "event": "chown_skipped",
                        "session_id": session.id,
                        "cwd": cwd,
                        "reason": e,
                    }),
                    key.as_deref(),
                );
            }
            Ok(path) => {
                let out = std::process::Command::new("chown")
                    .arg("-R")
                    .arg("--from=root:root")
                    .arg(&target)
                    .arg(&path)
                    .output();
                match out {
                    Ok(o) if o.status.success() => {
                        app_log(&format!(
                            "[chown] 属主归一完成：{} → {}",
                            path.display(),
                            target
                        ));
                        app.audit.write(
                            json!({
                                "event": "chown_done",
                                "session_id": session.id,
                                "cwd": path.to_string_lossy(),
                                "target": target,
                            }),
                            key.as_deref(),
                        );
                    }
                    Ok(o) => {
                        let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        app_log(&format!(
                            "WARNING: [chown] 执行失败（{}）：{}",
                            path.display(),
                            err
                        ));
                    }
                    Err(e) => app_log(&format!("WARNING: [chown] 无法执行：{e}")),
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Idle reaper & shutdown
// ---------------------------------------------------------------------------

pub async fn reap_idle(app: &Arc<AppState>) {
    let cfg = app.config_snapshot();
    let idle_ms = cfg.idle_timeout_min.saturating_mul(60_000);
    let now = now_ms();
    let sessions: Vec<Arc<Session>> = {
        let map = app.sessions.lock().await;
        map.values().cloned().collect()
    };
    for s in sessions {
        let due = {
            let mut inner = lock_inner(&s);
            let has = inner.proc.is_some() && !inner.running && !inner.busy;
            if has && now.saturating_sub(inner.last_activity) >= idle_ms {
                inner.last_activity = now; // debounce
                true
            } else {
                false
            }
        };
        if due {
            app_log(&format!(
                "会话 {} 空闲超过 {} 分钟，结束 Ling 子进程（会话文件保留，可随时恢复）",
                s.id, cfg.idle_timeout_min
            ));
            let app2 = app.clone();
            tokio::spawn(async move {
                terminate_session_proc(&s, 3000).await;
                let _ = app2;
            });
        }
    }
}

pub async fn shutdown_all(app: &Arc<AppState>) {
    let sessions: Vec<Arc<Session>> = {
        let map = app.sessions.lock().await;
        map.values().cloned().collect()
    };
    let mut pgids: Vec<i32> = Vec::new();
    for s in &sessions {
        // Cancel pending approvals first (best effort).
        let items: Vec<PendingApproval> = {
            let mut inner = lock_inner(s);
            let items: Vec<PendingApproval> = inner.pending.drain().map(|(_, v)| v).collect();
            if let Some(p) = &inner.proc {
                pgids.push(p.pgid);
            }
            items
        };
        for p in items {
            let resp = json!({"type": "extension_ui_response", "id": p.request_id, "cancelled": true});
            respond_ui(s, &p.request_id, resp).await;
        }
    }
    if pgids.is_empty() {
        return;
    }
    app_log(&format!("正在结束 {} 个 Ling 进程组…", pgids.len()));
    for pg in &pgids {
        kill_pgroup(*pg, "TERM").await;
    }
    let deadline = now_ms() + 5000;
    loop {
        let mut any = false;
        for pg in &pgids {
            if pgroup_alive(*pg).await {
                any = true;
            }
        }
        if !any || now_ms() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    for pg in &pgids {
        if pgroup_alive(*pg).await {
            kill_pgroup(*pg, "KILL").await;
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Cleanup cgroups for all sessions.
    for s in &sessions {
        let dir = {
            let inner = lock_inner(s);
            inner.proc.as_ref().and_then(|p| p.cgroup_dir.clone())
        };
        if let Some(d) = dir {
            cgroup::cleanup_session_cgroup(&d);
        }
    }
}

