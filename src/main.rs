mod attachments;
mod audit;
mod backup;
mod cgroup;
mod config;
mod routes;
mod session;

use audit::{app_log, now_ms, AuditLog};
use config::{Config, RulesFile};
use serde::Serialize;
use session::Session;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone, Debug, Serialize)]
pub struct CgroupStatus {
    pub ok: bool,
    pub message: String,
    pub checked_at: u64,
}

pub struct AppState {
    pub dest: PathBuf,
    pub var: PathBuf,
    pub www: PathBuf,
    pub runtime_bin: PathBuf,
    pub runtime_bin_dir: PathBuf,
    pub extension_path: PathBuf,
    pub base_path: String,
    pub dev_mode: bool,
    pub config: RwLock<Config>,
    pub config_epoch: AtomicU64,
    /// Serializes config/model mutations so concurrent saves cannot overwrite each other.
    pub config_write: AsyncMutex<()>,
    pub sessions: AsyncMutex<HashMap<String, Arc<Session>>>,
    pub cgroup_status: Mutex<CgroupStatus>,
    pub rules_lock: Mutex<()>,
    pub audit: AuditLog,
    pub started_at: u64,
}

impl AppState {
    pub fn logs_dir(&self) -> PathBuf {
        self.var.join("logs")
    }
    pub fn sessions_dir(&self) -> PathBuf {
        self.var.join("sessions")
    }
    pub fn ling_home(&self) -> PathBuf {
        self.var.join("ling-home")
    }
    pub fn ling_agent(&self) -> PathBuf {
        self.var.join("ling-agent")
    }
    pub fn tmp_dir(&self) -> PathBuf {
        self.var.join("tmp")
    }
    pub fn mode(&self) -> String {
        config::load_or_init_mode(&self.var)
    }
    pub fn rules(&self) -> RulesFile {
        config::load_or_init_rules(&self.var)
    }
    /// API key of the currently active provider (`secrets/providers/<id>.key`).
    pub fn current_key(&self) -> Option<String> {
        let cfg = self.config_snapshot();
        let r = cfg.resolved_active()?;
        config::load_provider_key(&self.var, &r.provider.id)
    }
    pub fn active_resolved(&self) -> Option<config::ResolvedModel> {
        self.config_snapshot().resolved_active()
    }
    pub fn provider_key(&self, provider_id: &str) -> Option<String> {
        config::load_provider_key(&self.var, provider_id)
    }
    pub fn set_config(&self, cfg: Config) {
        if let Ok(mut g) = self.config.write() {
            *g = cfg;
        }
    }
    pub fn config_snapshot(&self) -> Config {
        self.config
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| Config::default())
    }
    pub fn epoch(&self) -> u64 {
        self.config_epoch.load(Ordering::SeqCst)
    }
    pub fn set_cgroup_status(&self, ok: bool, message: impl Into<String>) {
        if let Ok(mut g) = self.cgroup_status.lock() {
            *g = CgroupStatus {
                ok,
                message: message.into(),
                checked_at: now_ms(),
            };
        }
    }
}

struct Cli {
    dest: PathBuf,
    var: PathBuf,
    www: Option<PathBuf>,
    socket: Option<PathBuf>,
    tcp: Option<String>,
    base_path: Option<String>,
    dev: bool,
    snapshot: Option<String>,
    restore: Option<String>,
}

fn parse_cli() -> Result<Cli, String> {
    let mut args = std::env::args().skip(1).peekable();
    let mut cli = Cli {
        dest: std::env::var("TRIM_APPDEST")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(".")),
        var: PathBuf::new(),
        www: None,
        socket: None,
        tcp: None,
        base_path: None,
        dev: false,
        snapshot: None,
        restore: None,
    };
    let mut var_arg: Option<PathBuf> = None;
    while let Some(a) = args.next() {
        let mut need = |name: &str| -> Result<String, String> {
            args.next().ok_or_else(|| format!("参数 {name} 缺少取值"))
        };
        match a.as_str() {
            "--dest" => cli.dest = PathBuf::from(need("--dest")?),
            "--var" => var_arg = Some(PathBuf::from(need("--var")?)),
            "--www" => cli.www = Some(PathBuf::from(need("--www")?)),
            "--socket" => cli.socket = Some(PathBuf::from(need("--socket")?)),
            "--tcp" => cli.tcp = Some(need("--tcp")?),
            "--base-path" => cli.base_path = Some(need("--base-path")?),
            "--dev" => cli.dev = true,
            "--snapshot" => cli.snapshot = Some(need("--snapshot")?),
            "--restore" => cli.restore = Some(need("--restore")?),
            "--help" | "-h" => {
                println!("lingcode-fnos-server [--dest DIR] [--var DIR] [--www DIR] [--socket PATH | --tcp 127.0.0.1:PORT] [--base-path /app/name] [--dev]");
                println!("  --snapshot <label>   离线创建手动数据快照，成功时打印快照 ID 后退出");
                println!("  --restore <id>       离线回滚到指定快照（先自动保存回滚前快照）后退出");
                std::process::exit(0);
            }
            other => return Err(format!("未知参数：{other}")),
        }
    }
    cli.var = var_arg.unwrap_or_else(|| {
        std::env::var("TRIM_PKGVAR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| cli.dest.join("var"))
    });
    Ok(cli)
}

fn normalize_base_path(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    while s.ends_with('/') {
        s.pop();
    }
    if s.is_empty() {
        return String::new();
    }
    if !s.starts_with('/') {
        s = format!("/{s}");
    }
    s
}

fn init_dirs(app: &AppState) -> Result<(), String> {
    for d in [
        app.var.clone(),
        config::secrets_dir(&app.var),
        config::models_secrets_dir(&app.var),
        config::providers_secrets_dir(&app.var),
        app.ling_home(),
        app.ling_agent(),
        app.sessions_dir(),
        app.logs_dir(),
        app.tmp_dir(),
    ] {
        fs::create_dir_all(&d).map_err(|e| format!("创建目录 {} 失败：{e}", d.display()))?;
    }
    let _ = fs::set_permissions(
        config::secrets_dir(&app.var),
        fs::Permissions::from_mode(0o700),
    );
    let _ = fs::set_permissions(
        config::models_secrets_dir(&app.var),
        fs::Permissions::from_mode(0o700),
    );
    let _ = fs::set_permissions(
        config::providers_secrets_dir(&app.var),
        fs::Permissions::from_mode(0o700),
    );
    let _ = fs::set_permissions(
        config::api_key_path(&app.var),
        fs::Permissions::from_mode(0o600),
    );
    Ok(())
}

fn ensure_workspace_dir(app: &AppState) {
    let cfg = app.config_snapshot();
    let root = Path::new(&cfg.workspace_root);
    if !root.exists() {
        if let Err(e) = fs::create_dir_all(root) {
            app_log(&format!(
                "WARNING: 创建工作目录 {} 失败：{e}",
                root.display()
            ));
            return;
        }
        // Best-effort: hand the freshly created workspace root to the configured owner.
        let out = std::process::Command::new("chown")
            .arg(&cfg.chown_target)
            .arg(root)
            .output();
        match out {
            Ok(o) if o.status.success() => app_log(&format!(
                "已创建默认工作目录 {} 并设置属主 {}",
                root.display(),
                cfg.chown_target
            )),
            Ok(o) => app_log(&format!(
                "WARNING: 默认工作目录已创建，但 chown {} 失败：{}",
                cfg.chown_target,
                String::from_utf8_lossy(&o.stderr).trim()
            )),
            Err(e) => app_log(&format!("WARNING: 无法执行 chown：{e}")),
        }
    } else if let Err(e) = config::validate_workspace_root(&cfg.workspace_root) {
        app_log(&format!("WARNING: 当前配置的工作目录不合法：{e}"));
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    app_log("收到终止信号，开始清理会话进程组…");
}

#[tokio::main]
async fn main() {
    let cli = match parse_cli() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("参数错误：{e}");
            std::process::exit(2);
        }
    };
    let dest = fs::canonicalize(&cli.dest).unwrap_or(cli.dest.clone());
    let var = if cli.var.is_absolute() {
        cli.var.clone()
    } else {
        std::env::current_dir().unwrap_or_default().join(&cli.var)
    };
    let _ = fs::create_dir_all(&var);

    // 离线运维模式：不启动服务，只操作数据目录（升级脚本 / 故障恢复使用）。
    if let Some(label) = &cli.snapshot {
        let label = if label.trim().is_empty() { "手动快照（CLI）" } else { label.as_str() };
        match backup::create_snapshot(&var, "manual", label, "由 CLI --snapshot 创建") {
            Ok(m) => {
                println!("{}", m.id);
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("创建快照失败：{e}");
                std::process::exit(1);
            }
        }
    }
    if let Some(id) = &cli.restore {
        match backup::restore_snapshot(&var, id) {
            Ok(r) => {
                println!(
                    "已回滚到快照 {}（回滚前状态已保存为 {}）；如服务正在运行请重启服务",
                    r.restored.id, r.pre_snapshot.id
                );
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("回滚失败：{e}");
                std::process::exit(1);
            }
        }
    }

    // 安全网：首次安装写 schema；旧版本/旧 schema 先自动创建升级前快照再迁移。
    let prep = match backup::prepare_data_dir(&var) {
        Ok(p) => Some(p),
        Err(e) => {
            eprintln!("[backup] 数据目录升级前检查失败（继续启动，未创建升级前快照）：{e}");
            None
        }
    };

    let www = cli.www.clone().unwrap_or_else(|| dest.join("www"));
    let runtime_dir = dest.join("runtime/lingcode");
    let base_path_raw = match &cli.base_path {
        Some(b) => b.clone(),
        None => {
            if cli.tcp.is_some() && cli.dev {
                String::new()
            } else {
                std::env::var("TRIM_APPNAME")
                    .map(|n| format!("/app/{n}"))
                    .unwrap_or_else(|_| "/app/lingcode-fnos".to_string())
            }
        }
    };
    let base_path = normalize_base_path(&base_path_raw);

    let cfg = config::load_or_init_config(&var);
    let _ = config::load_or_init_mode(&var);
    let _ = config::load_or_init_rules(&var);

    let audit = AuditLog::new(&var.join("logs"));
    let app = Arc::new(AppState {
        dest: dest.clone(),
        var: var.clone(),
        www,
        runtime_bin: runtime_dir.join("lingcode"),
        runtime_bin_dir: runtime_dir.join("bin"),
        extension_path: dest.join("extensions/permission-gate/index.ts"),
        base_path: base_path.clone(),
        dev_mode: cli.dev,
        config: RwLock::new(cfg),
        config_epoch: AtomicU64::new(1),
        config_write: AsyncMutex::new(()),
        sessions: AsyncMutex::new(HashMap::new()),
        cgroup_status: Mutex::new(CgroupStatus {
            ok: false,
            message: "尚未检查".into(),
            checked_at: 0,
        }),
        rules_lock: Mutex::new(()),
        audit,
        started_at: now_ms(),
    });

    if let Err(e) = init_dirs(&app) {
        eprintln!("初始化数据目录失败：{e}");
        std::process::exit(1);
    }

    if let Some(p) = &prep {
        if p.fresh {
            app_log(&format!(
                "数据目录首次初始化：schema v{}，应用版本 v{}",
                p.to_schema, p.to_app
            ));
        } else if p.downgrade {
            app_log(&format!(
                "WARNING: 数据目录 schema v{} 高于当前支持的 v{}（可能由更新版本写入），已跳过迁移",
                p.from_schema, p.to_schema
            ));
        } else if p.upgraded {
            app_log(&format!(
                "检测到升级：{}（schema v{}）→ v{}（schema v{}），已自动创建升级前快照 {}（执行迁移={}）",
                if p.from_app.is_empty() { "旧版本".to_string() } else { format!("v{}", p.from_app) },
                p.from_schema,
                p.to_app,
                p.to_schema,
                p.snapshot_id.clone().unwrap_or_default(),
                p.migrated
            ));
        } else {
            app_log(&format!(
                "数据目录状态正常：应用 v{}，schema v{}",
                p.to_app, p.to_schema
            ));
        }
    }

    // cgroup v2 availability probe (advisory only; never blocks startup).
    {
        let sc = app.config_snapshot();
        match cgroup::probe_cgroup() {
            Ok(()) => app.set_cgroup_status(
                true,
                format!(
                    "cgroup v2 可用（memory + cpu）；已保存限额：内存 {:.2} GiB / CPU {:.2} 核（会话启动时应用，修改后实时生效）",
                    sc.memory_gib, sc.cpu_cores
                ),
            ),
            Err(e) => {
                app_log(&format!("WARNING: cgroup 限额不可用：{e}"));
                app.set_cgroup_status(false, format!("限额未生效：{e}"));
            }
        }
    }
    cgroup::cleanup_all();
    // Re-probe after cleanup_all removed the base directory.
    if let Err(e) = cgroup::probe_cgroup() {
        app.set_cgroup_status(false, format!("限额未生效：{e}"));
    }

    ensure_workspace_dir(&app);

    // Load persisted session metadata.
    if let Err(e) = session::load_sessions(&app).await {
        app_log(&format!("WARNING: 加载会话列表失败：{e}"));
    }

    // Background idle reaper.
    {
        let app_reap = app.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                tick.tick().await;
                session::reap_idle(&app_reap).await;
            }
        });
    }

    let router = routes::build_router(app.clone());

    app_log(&format!(
        "lingcode-fnos-server 启动：dest={} var={} www={} base_path='{}' dev={}",
        dest.display(),
        var.display(),
        app.www.display(),
        base_path,
        cli.dev
    ));
    if !app.runtime_bin.exists() {
        app_log(&format!(
            "WARNING: 未找到 Ling 运行时：{}",
            app.runtime_bin.display()
        ));
    }

    let serve_result: Result<(), String> = if let Some(addr) = &cli.tcp {
        if !(addr.starts_with("127.0.0.1:") || addr.starts_with("[::1]:")) {
            eprintln!("出于安全考虑，--tcp 只能监听 127.0.0.1 或 [::1]");
            std::process::exit(2);
        }
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => {
                app_log(&format!("监听 TCP http://{addr}"));
                axum::serve(listener, router)
                    .with_graceful_shutdown(shutdown_signal())
                    .await
                    .map_err(|e| e.to_string())
            }
            Err(e) => Err(format!("监听 {addr} 失败：{e}")),
        }
    } else {
        let sock = cli
            .socket
            .clone()
            .unwrap_or_else(|| dest.join("app.sock"));
        if sock.exists() {
            let _ = fs::remove_file(&sock);
        }
        match tokio::net::UnixListener::bind(&sock) {
            Ok(listener) => {
                let _ = fs::set_permissions(&sock, fs::Permissions::from_mode(0o666));
                app_log(&format!("监听 Unix Socket {}", sock.display()));
                axum::serve(listener, router)
                    .with_graceful_shutdown(shutdown_signal())
                    .await
                    .map_err(|e| e.to_string())
            }
            Err(e) => Err(format!("监听 {} 失败：{e}", sock.display())),
        }
    };

    // Graceful cleanup of all Ling process groups.
    session::shutdown_all(&app).await;
    cgroup::cleanup_all();
    if cli.tcp.is_none() {
        let sock = cli
            .socket
            .clone()
            .unwrap_or_else(|| dest.join("app.sock"));
        let _ = fs::remove_file(&sock);
    }
    if let Err(e) = serve_result {
        app_log(&format!("服务异常退出：{e}"));
        std::process::exit(1);
    }
    app_log("服务已停止");
}
