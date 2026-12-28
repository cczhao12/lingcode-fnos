//! 数据目录安全网（Stage 0 / v0.1.1）：
//! - `schema.json` 数据结构版本 + 幂等迁移框架（升级前自动快照）
//! - 快照：创建 / 列表 / 删除 / 回滚（升级前、手动、回滚前、导入前）
//! - 备份导出 / 导入：纯 Rust USTAR tar，无第三方依赖
//! - 离线 CLI 模式（`--snapshot <label>` / `--restore <id>`）复用同一套逻辑

use crate::audit::now_ms;
use crate::config;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const SCHEMA_VERSION: u32 = 2;
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const BACKUP_FORMAT: &str = "lingcode-fnos-backup";
pub const BACKUP_FORMAT_VERSION: u32 = 1;
pub const SNAPSHOT_KEEP: usize = 12;
pub const MAX_IMPORT_BODY_BYTES: usize = 136 * 1024 * 1024;

const MAX_ARCHIVE_BYTES: usize = 128 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 2000;
const SCHEMA_FILE: &str = "schema.json";
const SNAPSHOT_KINDS: [&str; 4] = ["pre-upgrade", "manual", "pre-restore", "pre-import"];

// ---------------------------------------------------------------------------
// Schema state
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub at: u64,
    pub action: String,
    pub from_schema: u32,
    pub to_schema: u32,
    pub from_app: String,
    pub to_app: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SchemaState {
    pub schema_version: u32,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
}

impl Default for SchemaState {
    fn default() -> Self {
        SchemaState {
            schema_version: 0,
            app_version: String::new(),
            updated_at: 0,
            history: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PrepareReport {
    pub fresh: bool,
    pub upgraded: bool,
    pub downgrade: bool,
    pub from_schema: u32,
    pub to_schema: u32,
    pub from_app: String,
    pub to_app: String,
    pub snapshot_id: Option<String>,
    pub migrated: bool,
}

fn schema_path(var: &Path) -> PathBuf {
    var.join(SCHEMA_FILE)
}

pub fn read_schema_state(var: &Path) -> Option<SchemaState> {
    let raw = fs::read_to_string(schema_path(var)).ok()?;
    serde_json::from_str::<SchemaState>(&raw).ok()
}

/// 当前记录的数据结构信息；没有 `schema.json` 时按磁盘内容推断。
pub fn schema_info(var: &Path) -> SchemaState {
    if let Some(st) = read_schema_state(var) {
        return st;
    }
    SchemaState {
        schema_version: infer_schema_version(var),
        app_version: String::new(),
        updated_at: 0,
        history: Vec::new(),
    }
}

pub fn infer_schema_version(var: &Path) -> u32 {
    if let Some(st) = read_schema_state(var) {
        return st.schema_version;
    }
    let raw = match fs::read_to_string(config::config_path(var)) {
        Ok(s) => s,
        Err(_) => return SCHEMA_VERSION, // 全新安装：无需迁移
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(v) => {
            if let Some(arr) = v.get("providers").and_then(|x| x.as_array()) {
                if !arr.is_empty() {
                    return 1;
                }
            }
            let has_models = v
                .get("models")
                .and_then(|x| x.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            let has_flat = !v
                .get("base_url")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .is_empty();
            if has_models || has_flat {
                return 0;
            }
            1
        }
        Err(_) => 0,
    }
}

pub fn write_schema_state(
    var: &Path,
    action: &str,
    from_schema: u32,
    from_app: &str,
    note: &str,
) -> Result<(), String> {
    let mut st = read_schema_state(var).unwrap_or_default();
    let now = now_ms();
    if st.history.len() >= 50 {
        let drop_n = st.history.len() - 49;
        st.history.drain(0..drop_n);
    }
    st.history.push(HistoryEntry {
        at: now,
        action: action.to_string(),
        from_schema,
        to_schema: SCHEMA_VERSION,
        from_app: from_app.to_string(),
        to_app: APP_VERSION.to_string(),
        note: note.to_string(),
    });
    st.schema_version = SCHEMA_VERSION;
    st.app_version = APP_VERSION.to_string();
    st.updated_at = now;
    let data = serde_json::to_vec_pretty(&st).map_err(|e| e.to_string())?;
    config::atomic_write(&schema_path(var), &data, 0o600)
        .map_err(|e| format!("写入 schema.json 失败：{e}"))
}

pub fn app_label(app: &str) -> String {
    let a = app.trim().trim_start_matches('v');
    if a.is_empty() {
        "旧版本".to_string()
    } else {
        format!("v{a}")
    }
}

// ---------------------------------------------------------------------------
// Migrations (idempotent)
// ---------------------------------------------------------------------------

/// 把任意 <= 当前 版本的数据结构按顺序迁移到 `SCHEMA_VERSION`。
/// 每一步都必须幂等：重复执行不改变结果、不重复写入。
pub fn run_migrations(var: &Path, from_schema: u32) -> Result<(), String> {
    let mut v = from_schema.min(SCHEMA_VERSION);
    while v < SCHEMA_VERSION {
        match v {
            0 => migrate_v0_to_v1(var)?,
            1 => migrate_v1_to_v2(var)?,
            _ => {}
        }
        v += 1;
    }
    // 末次归一化：即使 schema 已是当前版本，也保证配置/规则/权限模式结构完整。
    let _ = config::load_or_init_config(var);
    let _ = config::load_or_init_rules(var);
    let _ = config::load_or_init_mode(var);
    Ok(())
}

/// v0 -> v1：旧版扁平 `models[]` / 单模型字段迁移为 `providers[]` 与服务商级 Key。
fn migrate_v0_to_v1(var: &Path) -> Result<(), String> {
    let _ = config::load_or_init_config(var);
    Ok(())
}

/// v1 -> v2：归一化 config / rules / sessions 存储，保证 schema v2 结构一致。
/// 0.1.0 的用户数据本身已满足 v2 语义，这一步只做幂等整理。
fn migrate_v1_to_v2(var: &Path) -> Result<(), String> {
    let _ = config::load_or_init_config(var);
    let _ = config::load_or_init_rules(var);
    let _ = config::load_or_init_mode(var);
    let sp = config::sessions_store_path(var);
    if let Ok(raw) = fs::read_to_string(&sp) {
        if !raw.trim().is_empty() && serde_json::from_str::<Value>(&raw).is_err() {
            eprintln!("[backup] sessions.json 非法，已重置为空列表（升级前快照可用于恢复）");
            let _ = config::atomic_write(&sp, b"[]", 0o600);
        }
    }
    Ok(())
}

/// 启动时调用：首次安装写 schema；旧版本/旧 schema 先自动快照再迁移；同版本直接返回。
pub fn prepare_data_dir(var: &Path) -> Result<PrepareReport, String> {
    ensure_backup_dirs(var)?;
    let has_config = config::config_path(var).exists();
    match read_schema_state(var) {
        Some(st) => {
            if st.schema_version > SCHEMA_VERSION {
                return Ok(PrepareReport {
                    downgrade: true,
                    from_schema: st.schema_version,
                    to_schema: SCHEMA_VERSION,
                    from_app: st.app_version,
                    to_app: APP_VERSION.to_string(),
                    ..Default::default()
                });
            }
            let need_schema = st.schema_version < SCHEMA_VERSION;
            let need_upgrade = need_schema || st.app_version != APP_VERSION;
            if !need_upgrade {
                return Ok(PrepareReport {
                    from_schema: st.schema_version,
                    to_schema: SCHEMA_VERSION,
                    from_app: st.app_version,
                    to_app: APP_VERSION.to_string(),
                    ..Default::default()
                });
            }
            let label = if need_schema {
                format!(
                    "升级前自动快照：{}（schema v{}）→ v{}（schema v{}）",
                    app_label(&st.app_version),
                    st.schema_version,
                    APP_VERSION,
                    SCHEMA_VERSION
                )
            } else {
                format!("升级前自动快照：{} → v{}", app_label(&st.app_version), APP_VERSION)
            };
            let snap = create_snapshot(var, "pre-upgrade", &label, "由数据目录自动升级流程创建")?;
            if need_schema {
                run_migrations(var, st.schema_version)?;
            } else {
                let _ = config::load_or_init_config(var);
            }
            write_schema_state(var, "migrate", st.schema_version, &st.app_version, &label)?;
            Ok(PrepareReport {
                fresh: false,
                upgraded: true,
                downgrade: false,
                from_schema: st.schema_version,
                to_schema: SCHEMA_VERSION,
                from_app: st.app_version,
                to_app: APP_VERSION.to_string(),
                snapshot_id: Some(snap.id),
                migrated: need_schema,
            })
        }
        None if !has_config => {
            // 全新安装：初始化默认文件后直接写入当前 schema。
            let _ = config::load_or_init_config(var);
            let _ = config::load_or_init_mode(var);
            let _ = config::load_or_init_rules(var);
            let note = format!("首次初始化数据目录（v{APP_VERSION}，schema v{SCHEMA_VERSION}）");
            write_schema_state(var, "init", SCHEMA_VERSION, APP_VERSION, &note)?;
            Ok(PrepareReport {
                fresh: true,
                from_schema: SCHEMA_VERSION,
                to_schema: SCHEMA_VERSION,
                from_app: String::new(),
                to_app: APP_VERSION.to_string(),
                ..Default::default()
            })
        }
        None => {
            // 0.1.0 及更早版本的数据目录：没有 schema.json。
            let from_schema = infer_schema_version(var);
            let from_app = String::new();
            let label = format!(
                "升级前自动快照：{}（schema v{}）→ v{}（schema v{}）",
                app_label(&from_app),
                from_schema,
                APP_VERSION,
                SCHEMA_VERSION
            );
            let snap = create_snapshot(var, "pre-upgrade", &label, "由数据目录自动升级流程创建")?;
            run_migrations(var, from_schema)?;
            write_schema_state(var, "migrate", from_schema, &from_app, &label)?;
            Ok(PrepareReport {
                fresh: false,
                upgraded: true,
                downgrade: false,
                from_schema,
                to_schema: SCHEMA_VERSION,
                from_app,
                to_app: APP_VERSION.to_string(),
                snapshot_id: Some(snap.id),
                migrated: from_schema < SCHEMA_VERSION,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotMeta {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub note: String,
    pub created_at: u64,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub total_bytes: u64,
}

pub fn backups_dir(var: &Path) -> PathBuf {
    var.join("backups")
}
pub fn snapshots_dir(var: &Path) -> PathBuf {
    backups_dir(var).join("snapshots")
}
fn snapshot_dir(var: &Path, id: &str) -> PathBuf {
    snapshots_dir(var).join(id)
}

pub fn ensure_backup_dirs(var: &Path) -> Result<(), String> {
    for d in [backups_dir(var), snapshots_dir(var)] {
        fs::create_dir_all(&d).map_err(|e| format!("创建备份目录 {} 失败：{e}", d.display()))?;
        let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub fn valid_snapshot_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id != "."
        && id != ".."
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn sanitize_text(s: &str, max_chars: usize) -> String {
    let cleaned: String = s
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned.chars().take(max_chars).collect()
}

fn write_private(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目录 {} 失败：{e}", parent.display()))?;
    }
    let mut f = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(mode)
        .open(path)
        .map_err(|e| format!("写入 {} 失败：{e}", path.display()))?;
    f.write_all(data).map_err(|e| format!("写入 {} 失败：{e}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|e| format!("设置权限 {} 失败：{e}", path.display()))?;
    Ok(())
}

fn collect_tree(
    root: &Path,
    rel_dir: &str,
    files: &mut Vec<String>,
    total: &mut u64,
) -> Result<(), String> {
    let dir = root.join(rel_dir);
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(_) => return Ok(()),
    };
    let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    names.sort();
    for name in names {
        let rel = format!("{rel_dir}/{name}");
        let p = dir.join(&name);
        let md = match fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if md.file_type().is_symlink() {
            continue;
        }
        if md.is_dir() {
            collect_tree(root, &rel, files, total)?;
        } else if md.is_file() {
            *total += md.len();
            if *total > MAX_ARCHIVE_BYTES as u64 {
                return Err("数据目录内容超过快照上限（128 MiB）".into());
            }
            files.push(rel);
        }
    }
    Ok(())
}

fn copy_tree(
    src_root: &Path,
    rel_dir: &str,
    dst_root: &Path,
    dir_mode: u32,
    file_mode: u32,
) -> Result<(), String> {
    let src_dir = src_root.join(rel_dir);
    let dst_dir = dst_root.join(rel_dir);
    fs::create_dir_all(&dst_dir).map_err(|e| format!("创建目录 {} 失败：{e}", dst_dir.display()))?;
    let _ = fs::set_permissions(&dst_dir, fs::Permissions::from_mode(dir_mode));
    let rd = match fs::read_dir(&src_dir) {
        Ok(rd) => rd,
        Err(_) => return Ok(()),
    };
    let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    names.sort();
    for name in names {
        let rel = format!("{rel_dir}/{name}");
        let sp = src_dir.join(&name);
        let md = match fs::symlink_metadata(&sp) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if md.file_type().is_symlink() {
            continue;
        }
        if md.is_dir() {
            copy_tree(src_root, &rel, dst_root, dir_mode, file_mode)?;
        } else if md.is_file() {
            let data = fs::read(&sp).map_err(|e| format!("读取 {} 失败：{e}", sp.display()))?;
            write_private(&dst_root.join(&rel), &data, file_mode)?;
        }
    }
    Ok(())
}

pub fn create_snapshot(
    var: &Path,
    kind: &str,
    label: &str,
    note: &str,
) -> Result<SnapshotMeta, String> {
    if !SNAPSHOT_KINDS.contains(&kind) {
        return Err(format!("未知的快照类型：{kind}"));
    }
    ensure_backup_dirs(var)?;
    let now = now_ms();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let id = format!("{}-{kind}-{}", format_utc_compact(now), &suffix[..4]);
    let tmp = backups_dir(var).join(format!(".tmp-{suffix}"));
    fs::create_dir_all(tmp.join("data")).map_err(|e| format!("创建临时快照目录失败：{e}"))?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o700));
    let _ = fs::set_permissions(tmp.join("data"), fs::Permissions::from_mode(0o700));

    let cleanup = |tmp: &Path| {
        let _ = fs::remove_dir_all(tmp);
    };

    let mut files: Vec<String> = Vec::new();
    for name in ["config.json", "rules.json", "permission-mode", "sessions.json"] {
        let src = var.join(name);
        if src.is_file() {
            let data = match fs::read(&src) {
                Ok(d) => d,
                Err(e) => {
                    cleanup(&tmp);
                    return Err(format!("读取 {name} 失败：{e}"));
                }
            };
            if let Err(e) = write_private(&tmp.join("data").join(name), &data, 0o600) {
                cleanup(&tmp);
                return Err(e);
            }
            files.push(name.to_string());
        }
    }
    let mut total = 0u64;
    for dir in ["secrets", "sessions"] {
        if !var.join(dir).is_dir() {
            continue;
        }
        if let Err(e) = collect_tree(var, dir, &mut files, &mut total) {
            cleanup(&tmp);
            return Err(e);
        }
        if let Err(e) = copy_tree(var, dir, &tmp.join("data"), 0o700, 0o600) {
            cleanup(&tmp);
            return Err(e);
        }
    }

    let meta = SnapshotMeta {
        id: id.clone(),
        kind: kind.to_string(),
        label: sanitize_text(label, 160),
        note: sanitize_text(note, 400),
        created_at: now,
        app_version: APP_VERSION.to_string(),
        schema_version: infer_schema_version(var),
        files,
        total_bytes: total,
    };
    let meta_bytes = serde_json::to_vec_pretty(&meta).map_err(|e| e.to_string())?;
    if let Err(e) = write_private(&tmp.join("meta.json"), &meta_bytes, 0o600) {
        cleanup(&tmp);
        return Err(e);
    }
    let final_dir = snapshot_dir(var, &id);
    if let Err(e) = fs::rename(&tmp, &final_dir) {
        cleanup(&tmp);
        return Err(format!("保存快照失败：{e}"));
    }
    let _ = fs::set_permissions(&final_dir, fs::Permissions::from_mode(0o700));
    let _ = prune_snapshots(var, SNAPSHOT_KEEP);
    Ok(meta)
}

fn prune_snapshots(var: &Path, keep: usize) -> Result<(), String> {
    let list = list_snapshots(var);
    for old in list.into_iter().skip(keep) {
        if valid_snapshot_id(&old.id) {
            let _ = fs::remove_dir_all(snapshot_dir(var, &old.id));
        }
    }
    Ok(())
}

pub fn list_snapshots(var: &Path) -> Vec<SnapshotMeta> {
    let dir = snapshots_dir(var);
    let mut out = Vec::new();
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(_) => return out,
    };
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if !valid_snapshot_id(&name) {
            continue;
        }
        let mp = ent.path().join("meta.json");
        if let Ok(raw) = fs::read_to_string(&mp) {
            if let Ok(mut m) = serde_json::from_str::<SnapshotMeta>(&raw) {
                m.id = name;
                out.push(m);
            }
        }
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
    out
}

pub fn delete_snapshot(var: &Path, id: &str) -> Result<(), String> {
    if !valid_snapshot_id(id) {
        return Err("快照 ID 不合法".into());
    }
    let dir = snapshot_dir(var, id);
    match fs::symlink_metadata(&dir) {
        Ok(md) if md.is_dir() && !md.file_type().is_symlink() => {
            fs::remove_dir_all(&dir).map_err(|e| format!("删除快照失败：{e}"))
        }
        _ => Err(format!("快照不存在：{id}")),
    }
}

fn read_snapshot_meta(var: &Path, id: &str) -> Result<SnapshotMeta, String> {
    if !valid_snapshot_id(id) {
        return Err("快照 ID 不合法".into());
    }
    let dir = snapshot_dir(var, id);
    if !dir.is_dir() {
        return Err(format!("快照不存在：{id}"));
    }
    let raw = fs::read_to_string(dir.join("meta.json")).map_err(|_| format!("快照元数据缺失：{id}"))?;
    let mut meta: SnapshotMeta =
        serde_json::from_str(&raw).map_err(|e| format!("快照元数据损坏：{e}"))?;
    meta.id = id.to_string();
    Ok(meta)
}

pub fn validate_snapshot_for_restore(var: &Path, id: &str) -> Result<SnapshotMeta, String> {
    let meta = read_snapshot_meta(var, id)?;
    if !snapshot_dir(var, id).join("data").is_dir() {
        return Err(format!("快照数据目录缺失：{id}"));
    }
    Ok(meta)
}

/// 把快照 `data/` 中的受管文件复制回 `var`（不修改 schema.json；由调用方执行迁移并记录历史）。
pub fn restore_snapshot_data(var: &Path, id: &str) -> Result<SnapshotMeta, String> {
    let meta = validate_snapshot_for_restore(var, id)?;
    let data = snapshot_dir(var, id).join("data");
    for name in ["config.json", "rules.json", "permission-mode", "sessions.json"] {
        let src = data.join(name);
        let dst = var.join(name);
        if src.is_file() {
            let bytes = fs::read(&src).map_err(|e| format!("读取快照内 {name} 失败：{e}"))?;
            let mode = if name == "config.json" || name == "sessions.json" { 0o600 } else { 0o644 };
            config::atomic_write(&dst, &bytes, mode).map_err(|e| format!("写入 {name} 失败：{e}"))?;
        } else if dst.exists() {
            // 快照中不存在该文件：按快照状态移除，交由初始化/迁移重新生成默认值。
            let _ = fs::remove_file(&dst);
        }
    }
    for dir in ["secrets", "sessions"] {
        let dst = var.join(dir);
        match fs::symlink_metadata(&dst) {
            Ok(md) if md.is_dir() && !md.file_type().is_symlink() => {
                let _ = fs::remove_dir_all(&dst);
            }
            Ok(_) => {
                let _ = fs::remove_file(&dst);
            }
            Err(_) => {}
        }
        let src = data.join(dir);
        if src.is_dir() {
            copy_tree(&data, dir, var, 0o700, 0o600)?;
        }
    }
    Ok(meta)
}

// ---------------------------------------------------------------------------
// Restore orchestration (offline, used by CLI and tests)
// ---------------------------------------------------------------------------

pub struct RestoreReport {
    pub restored: SnapshotMeta,
    pub pre_snapshot: SnapshotMeta,
}

pub fn restore_snapshot(var: &Path, id: &str) -> Result<RestoreReport, String> {
    validate_snapshot_for_restore(var, id)?;
    ensure_backup_dirs(var)?;
    let pre = create_snapshot(var, "pre-restore", &format!("回滚前自动快照（目标 {id}）"), "")?;
    let meta = restore_snapshot_data(var, id)?;
    run_migrations(var, meta.schema_version.min(SCHEMA_VERSION))?;
    write_schema_state(var, "restore", meta.schema_version, &meta.app_version, &format!("回滚到快照 {id}"))?;
    Ok(RestoreReport {
        restored: meta,
        pre_snapshot: pre,
    })
}

// ---------------------------------------------------------------------------
// USTAR tar (pure Rust, minimal subset)
// ---------------------------------------------------------------------------

struct TarEntry {
    path: String,
    data: Vec<u8>,
    mode: u32,
}

fn octal_field(dst: &mut [u8], val: u64) -> Result<(), String> {
    let digits = dst.len().saturating_sub(1);
    let s = format!("{:0width$o}", val, width = digits);
    if s.len() > digits {
        return Err("tar 数值字段溢出".into());
    }
    dst[..digits].copy_from_slice(s.as_bytes());
    dst[digits] = 0;
    Ok(())
}

fn parse_octal(field: &[u8]) -> Result<u64, String> {
    let mut s = String::new();
    for &b in field {
        if b == 0 || b == b' ' {
            if s.is_empty() {
                continue;
            }
            break;
        }
        if !(b'0'..=b'7').contains(&b) {
            return Err("tar 数值字段非法".into());
        }
        s.push(b as char);
    }
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(&s, 8).map_err(|_| "tar 数值字段非法".into())
}

fn split_tar_path(path: &str) -> Result<(String, String), String> {
    if path.len() <= 100 && path.is_ascii() {
        return Ok((path.to_string(), String::new()));
    }
    let bytes = path.as_bytes();
    // 尝试在某个 '/' 处拆分 prefix/name
    for (i, &b) in bytes.iter().enumerate().rev() {
        if b == b'/' && i <= 155 && bytes.len() - i - 1 <= 100 && i > 0 {
            let prefix = &path[..i];
            let name = &path[i + 1..];
            if !name.is_empty() {
                return Ok((name.to_string(), prefix.to_string()));
            }
        }
    }
    if path.len() <= 100 {
        return Ok((path.to_string(), String::new()));
    }
    Err(format!("归档路径过长：{path}"))
}

fn tar_append(out: &mut Vec<u8>, path: &str, data: &[u8], mode: u32, mtime: u64) -> Result<(), String> {
    let (name, prefix) = split_tar_path(path)?;
    let mut hdr = [0u8; 512];
    hdr[..name.len()].copy_from_slice(name.as_bytes());
    octal_field(&mut hdr[100..108], mode as u64)?;
    octal_field(&mut hdr[108..116], 0)?;
    octal_field(&mut hdr[116..124], 0)?;
    octal_field(&mut hdr[124..136], data.len() as u64)?;
    octal_field(&mut hdr[136..148], mtime)?;
    for b in &mut hdr[148..156] {
        *b = b' ';
    }
    hdr[156] = b'0';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    if !prefix.is_empty() {
        hdr[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    }
    let sum: u32 = hdr.iter().map(|b| *b as u32).sum();
    let csum = format!("{:06o}\0 ", sum);
    hdr[148..156].copy_from_slice(csum.as_bytes());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(data);
    let pad = (512 - (data.len() % 512)) % 512;
    out.extend(std::iter::repeat(0u8).take(pad));
    Ok(())
}

fn tar_parse(data: &[u8]) -> Result<Vec<TarEntry>, String> {
    let mut out: Vec<TarEntry> = Vec::new();
    let mut off = 0usize;
    let mut total = 0usize;
    loop {
        if off + 512 > data.len() {
            if off == data.len() {
                break;
            }
            return Err("tar 归档已截断".into());
        }
        let hdr = &data[off..off + 512];
        if hdr.iter().all(|b| *b == 0) {
            break;
        }
        let stored = parse_octal(&hdr[148..156])?;
        let mut sum: u32 = 0;
        for (i, b) in hdr.iter().enumerate() {
            if (148..156).contains(&i) {
                sum = sum.wrapping_add(b' ' as u32);
            } else {
                sum = sum.wrapping_add(*b as u32);
            }
        }
        if sum as u64 != stored {
            return Err("tar 头校验和错误".into());
        }
        let size = parse_octal(&hdr[124..136])? as usize;
        if size > MAX_ENTRY_BYTES {
            return Err("归档内单个文件超过 64 MiB 上限".into());
        }
        let typeflag = hdr[156];
        let name_bytes = &hdr[0..100];
        let name_end = name_bytes.iter().position(|b| *b == 0).unwrap_or(100);
        let mut name = String::from_utf8_lossy(&name_bytes[..name_end]).to_string();
        if &hdr[257..262] == b"ustar" {
            let pb = &hdr[345..500];
            let pend = pb.iter().position(|b| *b == 0).unwrap_or(155);
            if pend > 0 {
                let prefix = String::from_utf8_lossy(&pb[..pend]).to_string();
                name = format!("{prefix}/{name}");
            }
        }
        let data_start = off + 512;
        let data_end = data_start.checked_add(size).ok_or("tar 大小溢出")?;
        if data_end > data.len() {
            return Err("tar 归档已截断".into());
        }
        off = data_start + ((size + 511) / 512) * 512;
        if typeflag == b'5' {
            continue; // 目录项忽略
        }
        if typeflag != b'0' && typeflag != 0 {
            return Err(format!("不支持的 tar 条目类型（可能是软链接/硬链接）：{name}"));
        }
        if out.len() >= MAX_ENTRIES {
            return Err("归档条目数量超过上限".into());
        }
        total += size;
        if total > MAX_ARCHIVE_BYTES {
            return Err("归档解压后总大小超过 128 MiB 上限".into());
        }
        out.push(TarEntry {
            path: name,
            data: data[data_start..data_end].to_vec(),
            mode: 0o644,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Export / Import
// ---------------------------------------------------------------------------

fn collect_dir_files(
    root: &Path,
    rel_dir: &str,
    entries: &mut Vec<TarEntry>,
    total: &mut usize,
    mode: u32,
) -> Result<(), String> {
    let dir = root.join(rel_dir);
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(_) => return Ok(()),
    };
    let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    names.sort();
    for name in names {
        let rel = format!("{rel_dir}/{name}");
        let p = dir.join(&name);
        let md = match fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if md.file_type().is_symlink() {
            continue;
        }
        if md.is_dir() {
            collect_dir_files(root, &rel, entries, total, mode)?;
        } else if md.is_file() {
            if md.len() > MAX_ENTRY_BYTES as u64 {
                return Err(format!("文件过大（>64 MiB），无法导出：{rel}"));
            }
            *total += md.len() as usize;
            if *total > MAX_ARCHIVE_BYTES {
                return Err("导出数据超过 128 MiB 上限".into());
            }
            let data = fs::read(&p).map_err(|e| format!("读取 {rel} 失败：{e}"))?;
            entries.push(TarEntry {
                path: rel,
                data,
                mode,
            });
        }
    }
    Ok(())
}

/// 生成备份 tar（内存中）。`include_secrets=false` 时不包含任何 API Key / 旧密钥文件。
pub fn build_export(var: &Path, include_secrets: bool) -> Result<(String, Vec<u8>), String> {
    let mut entries: Vec<TarEntry> = Vec::new();
    let mut total = 0usize;
    for (name, mode) in [
        ("config.json", 0o600u32),
        ("rules.json", 0o644u32),
        ("permission-mode", 0o644u32),
        ("sessions.json", 0o600u32),
    ] {
        let p = var.join(name);
        if p.is_file() {
            let data = fs::read(&p).map_err(|e| format!("读取 {name} 失败：{e}"))?;
            total += data.len();
            if total > MAX_ARCHIVE_BYTES {
                return Err("导出数据超过 128 MiB 上限".into());
            }
            entries.push(TarEntry {
                path: name.to_string(),
                data,
                mode,
            });
        }
    }
    let mut session_files: Vec<TarEntry> = Vec::new();
    collect_dir_files(var, "sessions", &mut session_files, &mut total, 0o600)?;
    let includes_sessions = !session_files.is_empty();
    entries.extend(session_files);

    if include_secrets {
        let mut secret_files: Vec<TarEntry> = Vec::new();
        collect_dir_files(var, "secrets", &mut secret_files, &mut total, 0o600)?;
        entries.extend(secret_files);
    }

    let manifest = json!({
        "format": BACKUP_FORMAT,
        "format_version": BACKUP_FORMAT_VERSION,
        "app_version": APP_VERSION,
        "schema_version": SCHEMA_VERSION,
        "exported_at": now_ms(),
        "includes_secrets": include_secrets,
        "includes_sessions": includes_sessions,
        "files": entries.iter().map(|e| json!({"path": e.path, "size": e.data.len()})).collect::<Vec<_>>(),
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    let now = now_ms();
    let mtime = now / 1000;
    let mut out: Vec<u8> = Vec::new();
    tar_append(&mut out, "manifest.json", &manifest_bytes, 0o600, mtime)?;
    for e in &entries {
        tar_append(&mut out, &e.path, &e.data, e.mode, mtime)?;
    }
    out.extend_from_slice(&[0u8; 1024]);
    let name = format!(
        "lingcode-fnos-backup-{}-{}{}.tar",
        APP_VERSION,
        format_utc_compact(now),
        if include_secrets { "-with-secrets" } else { "" }
    );
    Ok((name, out))
}

#[derive(Debug)]
pub struct ParsedImport {
    pub from_app: String,
    pub from_schema: u32,
    pub includes_secrets: bool,
    pub includes_sessions: bool,
    files: Vec<(String, Vec<u8>)>,
    secret_files: Vec<(String, Vec<u8>)>,
    session_files: Vec<(String, Vec<u8>)>,
}

pub struct ImportReport {
    #[allow(dead_code)]
    pub pre_snapshot: SnapshotMeta,
    pub files_written: usize,
    pub includes_secrets: bool,
    pub includes_sessions: bool,
    pub from_schema: u32,
    pub from_app: String,
}

fn valid_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel.len() > 200 || rel.starts_with('/') || rel.ends_with('/') {
        return false;
    }
    if rel.contains('\\') || rel.chars().any(|c| c.is_control()) {
        return false;
    }
    rel.split('/').all(|c| !c.is_empty() && c != "." && c != ".." && c.len() <= 100)
}

fn valid_leaf(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.contains('/')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

fn valid_secret_rel(rel: &str) -> bool {
    if rel == "secrets/api_key" {
        return true;
    }
    if let Some(rest) = rel.strip_prefix("secrets/providers/") {
        return rest.strip_suffix(".key").map(config::validate_provider_id).unwrap_or(false);
    }
    if let Some(rest) = rel.strip_prefix("secrets/models/") {
        return rest.strip_suffix(".key").map(config::validate_model_id).unwrap_or(false);
    }
    false
}

/// 仅校验归档（无副作用）：解析 tar、校验 manifest / 白名单路径 / 文件内容。
pub fn parse_import(tar_bytes: &[u8]) -> Result<ParsedImport, String> {
    if tar_bytes.is_empty() {
        return Err("导入文件为空".into());
    }
    if tar_bytes.len() > MAX_ARCHIVE_BYTES + 1024 * 1024 {
        return Err("导入文件超过 128 MiB 上限".into());
    }
    let entries = tar_parse(tar_bytes)?;
    let manifest_entry = entries
        .iter()
        .find(|e| e.path == "manifest.json")
        .ok_or("备份缺少 manifest.json，不是有效的 LingCode 备份")?;
    let manifest: Value =
        serde_json::from_slice(&manifest_entry.data).map_err(|e| format!("manifest.json 解析失败：{e}"))?;
    if manifest.get("format").and_then(|v| v.as_str()) != Some(BACKUP_FORMAT) {
        return Err("备份格式不匹配（不是 LingCode 备份）".into());
    }
    let fmt_ver = manifest.get("format_version").and_then(|v| v.as_u64()).unwrap_or(0);
    if fmt_ver != BACKUP_FORMAT_VERSION as u64 {
        return Err(format!("不支持的备份格式版本：{fmt_ver}"));
    }
    let from_schema = manifest.get("schema_version").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if from_schema > SCHEMA_VERSION {
        return Err(format!(
            "备份来自更新版本（schema v{from_schema} > 当前支持 v{SCHEMA_VERSION}），请先升级应用再导入"
        ));
    }
    let from_app = manifest
        .get("app_version")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let includes_secrets = manifest.get("includes_secrets").and_then(|v| v.as_bool()).unwrap_or(false);
    let includes_sessions = manifest.get("includes_sessions").and_then(|v| v.as_bool()).unwrap_or(false);

    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut secret_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut session_files: Vec<(String, Vec<u8>)> = Vec::new();
    for e in entries {
        if e.path == "manifest.json" {
            continue;
        }
        if !valid_rel_path(&e.path) {
            return Err(format!("备份包含非法路径：{}", e.path));
        }
        match e.path.as_str() {
            "config.json" | "rules.json" | "permission-mode" | "sessions.json" => {
                files.push((e.path, e.data));
            }
            p if p.starts_with("sessions/") => {
                let rest = &p["sessions/".len()..];
                if !valid_leaf(rest) {
                    return Err(format!("非法会话文件路径：{p}"));
                }
                session_files.push((p.to_string(), e.data));
            }
            p if p.starts_with("secrets/") => {
                if !includes_secrets {
                    return Err("备份声明不含密钥，但包含 secrets 文件".into());
                }
                if !valid_secret_rel(p) {
                    return Err(format!("不支持的密钥文件路径：{p}"));
                }
                secret_files.push((p.to_string(), e.data));
            }
            other => return Err(format!("备份中包含不支持的条目：{other}")),
        }
    }

    // 内容校验：全部通过后才允许应用
    for (path, data) in &files {
        match path.as_str() {
            "config.json" => {
                let mut c: config::Config = serde_json::from_slice(data)
                    .map_err(|e| format!("备份内 config.json 解析失败：{e}"))?;
                config::normalize_config(&mut c);
                config::validate_config(&c).map_err(|e| format!("备份内 config.json 校验失败：{e}"))?;
            }
            "rules.json" => {
                let r: config::RulesFile =
                    serde_json::from_slice(data).map_err(|e| format!("备份内 rules.json 解析失败：{e}"))?;
                config::validate_rules(&r).map_err(|e| format!("备份内 rules.json 校验失败：{e}"))?;
            }
            "permission-mode" => {
                let m = String::from_utf8_lossy(data).trim().to_lowercase();
                if !["off", "auto", "smart", "strict"].contains(&m.as_str()) {
                    return Err("备份内 permission-mode 取值非法".into());
                }
            }
            "sessions.json" => {
                serde_json::from_slice::<Vec<crate::session::SessionMeta>>(data)
                    .map_err(|e| format!("备份内 sessions.json 解析失败：{e}"))?;
            }
            _ => {}
        }
    }

    Ok(ParsedImport {
        from_app,
        from_schema,
        includes_secrets,
        includes_sessions,
        files,
        secret_files,
        session_files,
    })
}

/// 应用已校验的导入数据（不创建快照、不处理运行中会话，由调用方负责）。
pub fn apply_import(var: &Path, parsed: &ParsedImport) -> Result<ImportReport, String> {
    ensure_backup_dirs(var)?;
    let mut written = 0usize;
    for (path, data) in &parsed.files {
        let mode = if path == "config.json" || path == "sessions.json" { 0o600 } else { 0o644 };
        config::atomic_write(&var.join(path), data, mode).map_err(|e| format!("写入 {path} 失败：{e}"))?;
        written += 1;
    }
    let secrets_root = config::secrets_dir(var);
    if parsed.includes_secrets {
        match fs::symlink_metadata(&secrets_root) {
            Ok(md) if md.is_dir() && !md.file_type().is_symlink() => {
                let _ = fs::remove_dir_all(&secrets_root);
            }
            Ok(_) => {
                let _ = fs::remove_file(&secrets_root);
            }
            Err(_) => {}
        }
        for d in [
            secrets_root.clone(),
            config::providers_secrets_dir(var),
            config::models_secrets_dir(var),
        ] {
            fs::create_dir_all(&d).map_err(|e| format!("创建密钥目录 {} 失败：{e}", d.display()))?;
            let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o700));
        }
        for (path, data) in &parsed.secret_files {
            let text = String::from_utf8_lossy(data).trim().to_string();
            let dst = var.join(path);
            config::atomic_write(&dst, text.as_bytes(), 0o600)
                .map_err(|e| format!("写入 {path} 失败：{e}"))?;
            written += 1;
        }
    }
    if parsed.includes_sessions {
        let sessions_root = var.join("sessions");
        match fs::symlink_metadata(&sessions_root) {
            Ok(md) if md.is_dir() && !md.file_type().is_symlink() => {
                let _ = fs::remove_dir_all(&sessions_root);
            }
            Ok(_) => {
                let _ = fs::remove_file(&sessions_root);
            }
            Err(_) => {}
        }
        fs::create_dir_all(&sessions_root).map_err(|e| format!("创建会话目录失败：{e}"))?;
        for (path, data) in &parsed.session_files {
            config::atomic_write(&var.join(path), data, 0o600)
                .map_err(|e| format!("写入 {path} 失败：{e}"))?;
            written += 1;
        }
    }
    run_migrations(var, parsed.from_schema.min(SCHEMA_VERSION))?;
    let note = format!(
        "导入备份（来源 {} schema v{}）",
        app_label(&parsed.from_app),
        parsed.from_schema
    );
    write_schema_state(var, "import", parsed.from_schema, &parsed.from_app, &note)?;
    Ok(ImportReport {
        pre_snapshot: SnapshotMeta {
            id: String::new(),
            kind: "pre-import".into(),
            label: String::new(),
            note: String::new(),
            created_at: 0,
            app_version: String::new(),
            schema_version: 0,
            files: Vec::new(),
            total_bytes: 0,
        },
        files_written: written,
        includes_secrets: parsed.includes_secrets,
        includes_sessions: parsed.includes_sessions,
        from_schema: parsed.from_schema,
        from_app: parsed.from_app.clone(),
    })
}

/// 离线一站式导入（解析 -> 自动快照 -> 应用）。
#[allow(dead_code)]
pub fn import_backup(var: &Path, tar_bytes: &[u8]) -> Result<ImportReport, String> {
    let parsed = parse_import(tar_bytes)?;
    ensure_backup_dirs(var)?;
    let pre = create_snapshot(
        var,
        "pre-import",
        &format!(
            "导入备份前自动快照（来源 {} schema v{}）",
            app_label(&parsed.from_app),
            parsed.from_schema
        ),
        "",
    )?;
    let mut rep = apply_import(var, &parsed)?;
    rep.pre_snapshot = pre;
    Ok(rep)
}

// ---------------------------------------------------------------------------
// Misc helpers
// ---------------------------------------------------------------------------

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `YYYYMMDD-HHMMSS`（UTC）
pub fn format_utc_compact(ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rem) = (secs / 86400, secs % 86400);
    let (y, m, d) = civil_from_days(days as i64);
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_var(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ling-bk-{tag}-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn seed_var(dir: &Path) {
        let _ = config::load_or_init_config(dir);
        let _ = config::load_or_init_mode(dir);
        let _ = config::load_or_init_rules(dir);
        config::save_provider_key(dir, "p-demo", "sk-demo-secret").unwrap();
        config::atomic_write(&dir.join("sessions.json"), b"[]", 0o600).unwrap();
        fs::create_dir_all(dir.join("sessions")).unwrap();
        config::atomic_write(
            &dir.join("sessions/2026-01-01T00-00-00-000Z_abc.jsonl"),
            b"{\"type\":\"x\"}\n",
            0o600,
        )
        .unwrap();
    }

    #[test]
    fn tar_roundtrip_and_path_limits() {
        let mut out = Vec::new();
        let long_dir = "a".repeat(60);
        let long_path = format!("{long_dir}/{long_dir}/file.txt");
        tar_append(&mut out, "short.txt", b"hello", 0o644, 1).unwrap();
        tar_append(&mut out, &long_path, &vec![7u8; 1024], 0o600, 1).unwrap();
        out.extend_from_slice(&[0u8; 1024]);
        let entries = tar_parse(&out).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "short.txt");
        assert_eq!(entries[0].data, b"hello");
        assert_eq!(entries[1].path, long_path);
        assert_eq!(entries[1].data.len(), 1024);
    }

    #[test]
    fn tar_parse_rejects_bad_checksum_and_links() {
        let mut out = Vec::new();
        tar_append(&mut out, "a.txt", b"abc", 0o644, 1).unwrap();
        out.extend_from_slice(&[0u8; 1024]);
        // 篡改数据区一个字节，校验和仍基于头，不会触发头校验；篡改头内 name 触发校验失败
        let mut bad = out.clone();
        bad[0] = b'b';
        assert!(tar_parse(&bad).is_err());
        // 链接类型 typeflag=2
        let mut link = out.clone();
        link[156] = b'2';
        for b in &mut link[148..156] {
            *b = b' ';
        }
        let sum: u32 = link[..512].iter().map(|b| *b as u32).sum();
        link[148..156].copy_from_slice(format!("{:06o}\0 ", sum).as_bytes());
        assert!(tar_parse(&link).is_err());
    }

    #[test]
    fn snapshot_create_list_restore_delete() {
        let dir = temp_var("snap");
        seed_var(&dir);
        let _ = prepare_data_dir(&dir);
        let before = list_snapshots(&dir).len();
        let m = create_snapshot(&dir, "manual", "测试快照", "note").unwrap();
        assert!(valid_snapshot_id(&m.id));
        assert!(m.files.iter().any(|f| f == "config.json"));
        assert!(m.files.iter().any(|f| f == "secrets/providers/p-demo.key"));
        assert!(m.files.iter().any(|f| f.starts_with("sessions/")));
        assert_eq!(list_snapshots(&dir).len(), before + 1);
        // 快照内密钥权限 0600
        let mode = fs::metadata(snapshot_dir(&dir, &m.id).join("data/secrets/providers/p-demo.key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        // 改坏当前状态后回滚
        config::save_provider_key(&dir, "p-demo", "sk-changed").unwrap();
        fs::write(dir.join("rules.json"), b"{}").unwrap();
        let rep = restore_snapshot(&dir, &m.id).unwrap();
        assert!(rep.pre_snapshot.kind == "pre-restore");
        assert_eq!(
            config::load_provider_key(&dir, "p-demo").as_deref(),
            Some("sk-demo-secret")
        );
        let st = schema_info(&dir);
        assert_eq!(st.schema_version, SCHEMA_VERSION);
        assert_eq!(st.history.last().unwrap().action, "restore");

        delete_snapshot(&dir, &m.id).unwrap();
        assert!(delete_snapshot(&dir, &m.id).is_err());
        assert!(delete_snapshot(&dir, "../etc").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_upgrades_legacy_once_with_pre_upgrade_snapshot() {
        let dir = temp_var("upgrade");
        seed_var(&dir);
        // 没有 schema.json 的 0.1.0 数据目录
        assert!(!dir.join("schema.json").exists());
        let r1 = prepare_data_dir(&dir).unwrap();
        assert!(r1.upgraded && !r1.fresh && r1.migrated);
        assert_eq!(r1.from_schema, 1);
        let snap_id = r1.snapshot_id.clone().unwrap();
        let snaps = list_snapshots(&dir);
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].id, snap_id);
        assert_eq!(snaps[0].kind, "pre-upgrade");
        // 快照内保存的是升级前原始 config.json
        let snap_cfg = fs::read(snapshot_dir(&dir, &snap_id).join("data/config.json")).unwrap();
        assert_eq!(snap_cfg, fs::read(dir.join("config.json")).unwrap());
        let st = read_schema_state(&dir).unwrap();
        assert_eq!(st.schema_version, SCHEMA_VERSION);
        assert_eq!(st.history.len(), 1);
        assert_eq!(st.history[0].from_schema, 1);
        // 第二次启动：幂等，不再新增快照/历史
        let r2 = prepare_data_dir(&dir).unwrap();
        assert!(!r2.upgraded && !r2.fresh);
        assert!(r2.snapshot_id.is_none());
        assert_eq!(list_snapshots(&dir).len(), 1);
        assert_eq!(read_schema_state(&dir).unwrap().history.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_fresh_init_and_newer_schema_warns() {
        let dir = temp_var("fresh");
        let r = prepare_data_dir(&dir).unwrap();
        assert!(r.fresh);
        let st = read_schema_state(&dir).unwrap();
        assert_eq!(st.schema_version, SCHEMA_VERSION);
        assert_eq!(st.history[0].action, "init");

        let mut newer = st.clone();
        newer.schema_version = SCHEMA_VERSION + 5;
        fs::write(dir.join("schema.json"), serde_json::to_vec(&newer).unwrap()).unwrap();
        let r2 = prepare_data_dir(&dir).unwrap();
        assert!(r2.downgrade);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_import_roundtrip_and_rejections() {
        let src = temp_var("exp");
        seed_var(&src);
        let _ = prepare_data_dir(&src);
        // 不存在的 config 内容被替换成有效示例服务商
        let (name, tar) = build_export(&src, false).unwrap();
        assert!(name.ends_with(".tar") && !name.contains("with-secrets"));
        assert!(tar_parse(&tar).unwrap().iter().all(|e| !e.path.starts_with("secrets/")));

        let (_, tar_with_secrets) = build_export(&src, true).unwrap();
        let names: Vec<String> = tar_parse(&tar_with_secrets).unwrap().into_iter().map(|e| e.path).collect();
        assert!(names.contains(&"secrets/providers/p-demo.key".to_string()));

        // 导入到全新目录
        let dst = temp_var("imp");
        let rep = import_backup(&dst, &tar_with_secrets).unwrap();
        assert!(rep.includes_secrets);
        assert_eq!(
            config::load_provider_key(&dst, "p-demo").as_deref(),
            Some("sk-demo-secret")
        );
        assert!(dst.join("sessions/2026-01-01T00-00-00-000Z_abc.jsonl").is_file());
        assert!(rep.pre_snapshot.id.starts_with("2026") || valid_snapshot_id(&rep.pre_snapshot.id));
        assert_eq!(schema_info(&dst).schema_version, SCHEMA_VERSION);

        // 不含密钥的备份导入不应清掉目标已有 Key
        config::save_provider_key(&dst, "p-demo", "sk-keep").unwrap();
        let rep2 = import_backup(&dst, &tar).unwrap();
        assert!(!rep2.includes_secrets);
        assert_eq!(config::load_provider_key(&dst, "p-demo").as_deref(), Some("sk-keep"));

        // 损坏/非法归档
        assert!(parse_import(b"not a tar").is_err());
        let mut bad_cfg = Vec::new();
        let manifest = json!({"format": BACKUP_FORMAT, "format_version": 1, "schema_version": 2, "app_version": "0.1.1", "includes_secrets": false, "includes_sessions": false}).to_string();
        tar_append(&mut bad_cfg, "manifest.json", manifest.as_bytes(), 0o600, 1).unwrap();
        tar_append(&mut bad_cfg, "config.json", b"{not json", 0o600, 1).unwrap();
        bad_cfg.extend_from_slice(&[0u8; 1024]);
        assert!(parse_import(&bad_cfg).unwrap_err().contains("config.json"));
        // 路径穿越
        let mut bad_path = Vec::new();
        tar_append(&mut bad_path, "manifest.json", manifest.as_bytes(), 0o600, 1).unwrap();
        tar_append(&mut bad_path, "sessions/../../etc/passwd", b"x", 0o600, 1).unwrap();
        bad_path.extend_from_slice(&[0u8; 1024]);
        assert!(parse_import(&bad_path).is_err());
        // 更新版本 schema
        let manifest_new = json!({"format": BACKUP_FORMAT, "format_version": 1, "schema_version": SCHEMA_VERSION + 1, "app_version": "9.9.9", "includes_secrets": false, "includes_sessions": false}).to_string();
        let mut new_tar = Vec::new();
        tar_append(&mut new_tar, "manifest.json", manifest_new.as_bytes(), 0o600, 1).unwrap();
        new_tar.extend_from_slice(&[0u8; 1024]);
        assert!(parse_import(&new_tar).unwrap_err().contains("更新版本"));
        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&dst);
    }
}
