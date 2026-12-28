use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

pub const ALLOW_OPTION: &str = "允许一次";
pub const LEGACY_MODEL_ID: &str = "default";

/// One saved model profile. Each profile owns its endpoint, model id, context/max tokens
/// and its own API key (stored separately under `secrets/models/<id>.key`, never here).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelProfile {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_preset")]
    pub provider_preset: String,
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default = "default_context_window")]
    pub context_window: u32,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
}

impl Default for ModelProfile {
    fn default() -> Self {
        let model = default_model();
        ModelProfile {
            id: LEGACY_MODEL_ID.into(),
            name: model.clone(),
            provider_preset: default_preset(),
            base_url: default_base_url(),
            model,
            context_window: default_context_window(),
            max_tokens: default_max_tokens(),
        }
    }
}

impl ModelProfile {
    pub fn display_name(&self) -> &str {
        let n = self.name.trim();
        if !n.is_empty() {
            n
        } else if !self.model.trim().is_empty() {
            self.model.trim()
        } else {
            self.id.trim()
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_preset")]
    pub provider_preset: String,
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default = "default_workspace_root")]
    pub workspace_root: String,
    #[serde(default = "default_chown_target")]
    pub chown_target: String,
    #[serde(default = "default_memory_gib")]
    pub memory_gib: f64,
    #[serde(default = "default_cpu_cores")]
    pub cpu_cores: f64,
    #[serde(default = "default_approval_timeout")]
    pub approval_timeout_sec: u64,
    #[serde(default = "default_context_window")]
    pub context_window: u32,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_idle_timeout_min")]
    pub idle_timeout_min: u64,
    /// Multi-model registry. The legacy scalar fields above always mirror the active model
    /// (`provider_preset` / `base_url` / `model` / `context_window` / `max_tokens`) so old
    /// clients and existing config.json files keep working.
    #[serde(default)]
    pub models: Vec<ModelProfile>,
    #[serde(default)]
    pub active_model_id: String,
}

fn default_preset() -> String {
    "scnet".into()
}
fn default_base_url() -> String {
    "https://api.scnet.cn/api/llm/v1".into()
}
fn default_model() -> String {
    "SCNet-Max".into()
}
fn default_workspace_root() -> String {
    "/vol1/1000/lingcode-workspaces".into()
}
fn default_chown_target() -> String {
    "cczhao12:Users".into()
}
fn default_memory_gib() -> f64 {
    3.0
}
fn default_cpu_cores() -> f64 {
    2.0
}
fn default_approval_timeout() -> u64 {
    60
}
fn default_context_window() -> u32 {
    128000
}
fn default_max_tokens() -> u32 {
    8192
}
fn default_idle_timeout_min() -> u64 {
    30
}

impl Default for Config {
    fn default() -> Self {
        let profile = ModelProfile::default();
        Config {
            provider_preset: profile.provider_preset.clone(),
            base_url: profile.base_url.clone(),
            model: profile.model.clone(),
            workspace_root: default_workspace_root(),
            chown_target: default_chown_target(),
            memory_gib: default_memory_gib(),
            cpu_cores: default_cpu_cores(),
            approval_timeout_sec: default_approval_timeout(),
            context_window: profile.context_window,
            max_tokens: profile.max_tokens,
            idle_timeout_min: default_idle_timeout_min(),
            active_model_id: profile.id.clone(),
            models: vec![profile],
        }
    }
}

impl Config {
    pub fn active_model(&self) -> Option<&ModelProfile> {
        self.models
            .iter()
            .find(|m| m.id == self.active_model_id)
            .or_else(|| self.models.first())
    }
}

pub fn validate_model_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn validate_base_url(base_url: &str) -> Result<(), String> {
    let base = base_url.trim();
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err("API 地址必须以 http:// 或 https:// 开头".into());
    }
    if base.chars().any(|ch| ch.is_whitespace()) {
        return Err("API 地址不能包含空白字符".into());
    }
    if base.len() > 2048 {
        return Err("API 地址过长（上限 2048 字符）".into());
    }
    Ok(())
}

pub fn validate_model_profile(m: &ModelProfile) -> Result<(), String> {
    if !validate_model_id(m.id.trim()) {
        return Err("模型配置 ID 只能包含字母、数字、-、_，长度 1~64".into());
    }
    let label = m.display_name().to_string();
    let label = if label.is_empty() { m.id.clone() } else { label };
    if m.name.chars().count() > 100 {
        return Err("模型名称不能超过 100 字符".into());
    }
    if m.provider_preset.trim().is_empty() || m.provider_preset.chars().count() > 64 {
        return Err(format!("模型「{label}」的服务商预设不能为空且不超过 64 字符"));
    }
    validate_base_url(&m.base_url).map_err(|e| format!("模型「{label}」：{e}"))?;
    let model = m.model.trim();
    if model.is_empty() || model.len() > 200 {
        return Err(format!("模型「{label}」的模型 ID 不能为空且不超过 200 字符"));
    }
    if !(4096..=2_000_000).contains(&m.context_window) {
        return Err(format!("模型「{label}」的上下文窗口需在 4096 ~ 2000000 之间"));
    }
    if !(256..=131072).contains(&m.max_tokens) {
        return Err(format!("模型「{label}」的最大输出 tokens 需在 256 ~ 131072 之间"));
    }
    Ok(())
}

/// Copy the active model's fields onto the legacy top-level scalars (backward compatibility).
pub fn sync_active_mirror(c: &mut Config) -> bool {
    let Some(a) = c.models.iter().find(|m| m.id == c.active_model_id).cloned() else {
        return false;
    };
    let mut changed = false;
    if c.provider_preset != a.provider_preset {
        c.provider_preset = a.provider_preset;
        changed = true;
    }
    if c.base_url != a.base_url {
        c.base_url = a.base_url;
        changed = true;
    }
    if c.model != a.model {
        c.model = a.model;
        changed = true;
    }
    if c.context_window != a.context_window {
        c.context_window = a.context_window;
        changed = true;
    }
    if c.max_tokens != a.max_tokens {
        c.max_tokens = a.max_tokens;
        changed = true;
    }
    changed
}

/// Migrate legacy flat config (`provider_preset`/`base_url`/`model`/...) into `models`,
/// repair IDs/active selection for persisted files and sync the legacy mirror.
/// Returns true when anything changed and should be persisted.
pub fn normalize_config(c: &mut Config) -> bool {
    let mut changed = false;
    if c.models.is_empty() {
        let model = c.model.trim().to_string();
        let mut preset = c.provider_preset.trim().to_string();
        if preset.is_empty() {
            preset = "custom".into();
        }
        let name = if model.is_empty() {
            "默认模型".to_string()
        } else {
            model.clone()
        };
        c.models.push(ModelProfile {
            id: LEGACY_MODEL_ID.to_string(),
            name,
            provider_preset: preset,
            base_url: c.base_url.trim().to_string(),
            model,
            context_window: c.context_window,
            max_tokens: c.max_tokens,
        });
        changed = true;
    }
    let mut used: HashSet<String> = HashSet::new();
    for i in 0..c.models.len() {
        let m = &mut c.models[i];
        let before = (
            m.id.clone(),
            m.name.clone(),
            m.provider_preset.clone(),
            m.base_url.clone(),
            m.model.clone(),
            m.context_window,
            m.max_tokens,
        );
        m.id = m.id.trim().to_string();
        m.name = m.name.trim().to_string();
        m.provider_preset = m.provider_preset.trim().to_string();
        m.base_url = m.base_url.trim().to_string();
        m.model = m.model.trim().to_string();
        if !validate_model_id(&m.id) || used.contains(&m.id) {
            let base = if m.id.is_empty() || !validate_model_id(&m.id) {
                format!("model-{}", i + 1)
            } else {
                format!("{}-{}", m.id, i + 1)
            };
            let mut cand = base;
            let mut n = i + 2;
            while used.contains(&cand) {
                cand = format!("model-{n}");
                n += 1;
            }
            m.id = cand;
        }
        used.insert(m.id.clone());
        if m.provider_preset.is_empty() {
            m.provider_preset = "custom".into();
        }
        if m.name.is_empty() {
            m.name = if m.model.is_empty() {
                m.id.clone()
            } else {
                m.model.clone()
            };
        }
        let after = (
            m.id.clone(),
            m.name.clone(),
            m.provider_preset.clone(),
            m.base_url.clone(),
            m.model.clone(),
            m.context_window,
            m.max_tokens,
        );
        if before != after {
            changed = true;
        }
    }
    if !c.models.iter().any(|m| m.id == c.active_model_id) {
        let first = c.models.first().map(|m| m.id.clone()).unwrap_or_default();
        if c.active_model_id != first {
            c.active_model_id = first;
            changed = true;
        }
    }
    if sync_active_mirror(c) {
        changed = true;
    }
    changed
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rule {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_action")]
    pub action: String, // ask | deny | allow
    #[serde(default = "default_severity")]
    pub severity: String, // low | medium | high
    #[serde(default = "default_tools")]
    pub tools: Vec<String>,
    #[serde(default = "default_field")]
    pub field: String, // command | path | content | any
    #[serde(default)]
    pub pattern: String,
    #[serde(default)]
    pub builtin: bool,
}

fn default_true() -> bool {
    true
}
fn default_action() -> String {
    "ask".into()
}
fn default_severity() -> String {
    "medium".into()
}
fn default_tools() -> Vec<String> {
    vec!["bash".into()]
}
fn default_field() -> String {
    "command".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WhitelistEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub rule_id: String,
    #[serde(default = "default_kind")]
    pub kind: String, // exact | regex
    #[serde(default)]
    pub pattern: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub created_at: u64,
}

fn default_kind() -> String {
    "exact".into()
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct RulesFile {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub whitelist: Vec<WhitelistEntry>,
}

pub fn default_rules() -> RulesFile {
    let mk = |id: &str, name: &str, desc: &str, action: &str, sev: &str, tools: &[&str], field: &str, pattern: &str| Rule {
        id: id.into(),
        name: name.into(),
        description: desc.into(),
        enabled: true,
        action: action.into(),
        severity: sev.into(),
        tools: tools.iter().map(|s| s.to_string()).collect(),
        field: field.into(),
        pattern: pattern.into(),
        builtin: true,
    };
    RulesFile {
        version: 1,
        rules: vec![
            mk(
                "rm-rf",
                "递归强制删除",
                "rm 带 -r/-f 参数的删除命令",
                "ask",
                "high",
                &["bash"],
                "command",
                r"(^|[\s;&|(])rm\s+(-[a-zA-Z]*[rf][a-zA-Z]*\s+)+",
            ),
            mk(
                "system-path-write",
                "写入系统路径",
                "写入 /etc、/usr、/bin 等系统目录",
                "ask",
                "high",
                &["write", "edit"],
                "path",
                r"^/(etc|usr|bin|sbin|lib|boot|root|var|sys|proc|dev)(/|$)",
            ),
            mk(
                "ssh-keys",
                "访问 SSH 密钥目录",
                "读取或修改 .ssh、authorized_keys、私钥文件",
                "deny",
                "high",
                &["bash", "read", "write", "edit"],
                "any",
                r"(\.ssh/|/root/\.ssh|authorized_keys|id_rsa|id_ed25519)",
            ),
            mk(
                "download-pipe-exec",
                "下载并管道执行",
                "curl/wget 输出直接通过管道交给 shell 执行",
                "deny",
                "high",
                &["bash"],
                "command",
                r"(curl|wget)\s+[^|;&]*\|\s*(ba)?sh\b",
            ),
            mk(
                "chmod-chown-root",
                "修改系统目录权限",
                "对系统目录执行 chmod/chown",
                "ask",
                "medium",
                &["bash"],
                "command",
                r"\b(chmod|chown)\s+[^;|&]*(/etc|/usr|/bin|/sbin|/boot|/var)\b",
            ),
            mk(
                "mkfs-dd",
                "磁盘破坏性操作",
                "格式化、dd 写盘、关机重启",
                "deny",
                "high",
                &["bash"],
                "command",
                r"\b(mkfs(\.\w+)?|dd\s+if=|shutdown|reboot|halt|poweroff)\b",
            ),
        ],
        whitelist: vec![],
    }
}

pub fn validate_rules(r: &RulesFile) -> Result<(), String> {
    let mut ids = HashSet::new();
    for (i, rule) in r.rules.iter().enumerate() {
        let id = rule.id.trim();
        if id.is_empty() {
            return Err(format!("第 {} 条规则缺少 id", i + 1));
        }
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!("规则 id 只能包含字母、数字、-、_：{id}"));
        }
        if !ids.insert(id.to_string()) {
            return Err(format!("规则 id 重复：{id}"));
        }
        if !["ask", "deny", "allow"].contains(&rule.action.as_str()) {
            return Err(format!("规则 {id} 的 action 必须是 ask/deny/allow"));
        }
        if !["low", "medium", "high"].contains(&rule.severity.as_str()) {
            return Err(format!("规则 {id} 的 severity 必须是 low/medium/high"));
        }
        if !["command", "path", "content", "any"].contains(&rule.field.as_str()) {
            return Err(format!("规则 {id} 的 field 必须是 command/path/content/any"));
        }
        if rule.tools.is_empty() {
            return Err(format!("规则 {id} 至少需要一个工具名或 *"));
        }
        for t in &rule.tools {
            let tl = t.trim().to_lowercase();
            if tl.is_empty()
                || !tl
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '*')
            {
                return Err(format!("规则 {id} 的工具名不合法：{t}"));
            }
        }
        if rule.pattern.trim().is_empty() {
            return Err(format!("规则 {id} 缺少匹配正则"));
        }
        regex::RegexBuilder::new(&rule.pattern)
            .case_insensitive(true)
            .size_limit(1 << 20)
            .build()
            .map_err(|e| format!("规则 {id} 正则无效：{e}"))?;
    }
    let mut wids = HashSet::new();
    for w in &r.whitelist {
        if w.id.trim().is_empty() {
            return Err("白名单条目缺少 id".into());
        }
        if !wids.insert(w.id.clone()) {
            return Err(format!("白名单 id 重复：{}", w.id));
        }
        if w.pattern.is_empty() {
            return Err(format!("白名单 {} 的匹配内容为空", w.id));
        }
        if w.kind != "exact" && w.kind != "regex" {
            return Err(format!("白名单 {} 的 kind 必须是 exact/regex", w.id));
        }
        if w.kind == "regex" {
            regex::RegexBuilder::new(&w.pattern)
                .case_insensitive(true)
                .size_limit(1 << 20)
                .build()
                .map_err(|e| format!("白名单 {} 正则无效：{e}", w.id))?;
        }
    }
    Ok(())
}

pub fn validate_config(c: &Config) -> Result<(), String> {
    // Legacy mirror fields must stay valid too (old clients read them).
    validate_base_url(&c.base_url)?;
    if c.model.trim().is_empty() || c.model.trim().len() > 200 {
        return Err("模型 ID 不能为空且不超过 200 字符".into());
    }
    if !(4096..=2_000_000).contains(&c.context_window) {
        return Err("上下文窗口需在 4096 ~ 2000000 之间".into());
    }
    if !(256..=131072).contains(&c.max_tokens) {
        return Err("最大输出 tokens 需在 256 ~ 131072 之间".into());
    }
    if c.models.is_empty() {
        return Err("至少需要配置一个模型".into());
    }
    if c.models.len() > 64 {
        return Err("模型数量不能超过 64 个".into());
    }
    let mut ids = HashSet::new();
    for m in &c.models {
        validate_model_profile(m)?;
        if !ids.insert(m.id.clone()) {
            return Err(format!("模型配置 ID 重复：{}", m.id));
        }
    }
    if c.active_model_id.trim().is_empty() {
        return Err("未选择当前模型".into());
    }
    if !ids.contains(&c.active_model_id) {
        return Err(format!("当前模型不存在：{}", c.active_model_id));
    }
    if !(0.25..=64.0).contains(&c.memory_gib) {
        return Err("内存限额需在 0.25 ~ 64 GiB 之间".into());
    }
    if !(0.1..=16.0).contains(&c.cpu_cores) {
        return Err("CPU 限额需在 0.1 ~ 16 核之间".into());
    }
    if !(5..=600).contains(&c.approval_timeout_sec) {
        return Err("审批超时需在 5 ~ 600 秒之间".into());
    }
    if !(1..=1440).contains(&c.idle_timeout_min) {
        return Err("空闲回收时间需在 1 ~ 1440 分钟之间".into());
    }
    validate_workspace_root(&c.workspace_root)?;
    validate_chown_target(&c.chown_target)?;
    Ok(())
}

pub fn validate_workspace_root(p: &str) -> Result<(), String> {
    let p = p.trim();
    if !p.starts_with('/') {
        return Err("工作目录必须是绝对路径".into());
    }
    if p.contains('\0') || p.contains('\n') || p.contains('\r') {
        return Err("工作目录包含非法字符".into());
    }
    let norm = normalize_lexical(p);
    if norm.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("工作目录不能包含 ..".into());
    }
    if norm == Path::new("/") || is_denied_root(&norm) {
        return Err(format!("不允许把工作目录设置为系统保留路径：{}", norm.display()));
    }
    if norm.components().count() < 4 {
        return Err("工作目录层级过浅（至少 3 层目录，如 /vol1/1000/lingcode-workspaces）".into());
    }
    Ok(())
}

pub fn validate_chown_target(t: &str) -> Result<(), String> {
    let t = t.trim();
    let ok = regex::Regex::new(r"(?i)^[a-z_][a-z0-9_-]{0,31}:[a-z_][a-z0-9_-]{0,31}$")
        .map(|re| re.is_match(t))
        .unwrap_or(false);
    if !ok {
        return Err("chown 目标格式应为 user:group（如 cczhao12:Users）".into());
    }
    Ok(())
}

/// Top-level / sensitive directories that must never be the target of recursive chown.
pub fn is_denied_root(p: &Path) -> bool {
    const DENIED: &[&str] = &[
        "/",
        "/vol1",
        "/vol1/@appcenter",
        "/vol1/@appdata",
        "/vol1/@appconf",
        "/vol1/@apphome",
        "/vol1/@appshare",
        "/vol1/@appmeta",
        "/vol1/@apptemp",
        "/etc",
        "/home",
        "/root",
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/var",
        "/tmp",
        "/proc",
        "/sys",
        "/dev",
        "/boot",
        "/opt",
        "/srv",
        "/mnt",
        "/media",
        "/run",
        "/fs",
    ];
    let s = p.to_string_lossy();
    if s == "/" {
        return true;
    }
    DENIED.iter().any(|d| *d == s)
        || p.components().count() <= 2
}

/// Lexically normalize a path (resolve `.` and `..` without touching the filesystem).
pub fn normalize_lexical(p: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in Path::new(p).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

/// Decide whether `cwd` is strictly inside (or equal to) `workspace_root` for chown.
/// Both paths are normalized lexically first; if they exist on disk they are also canonicalized
/// so symlink escapes are rejected.
pub fn validate_chown_cwd(cwd: &str, workspace_root: &str) -> Result<PathBuf, String> {
    if cwd.contains('\0') || cwd.contains('\n') || cwd.contains('\r') {
        return Err("cwd 含非法字符".into());
    }
    if !cwd.starts_with('/') || !workspace_root.starts_with('/') {
        return Err("路径必须是绝对路径".into());
    }
    let root_norm = normalize_lexical(workspace_root);
    if root_norm == Path::new("/") || is_denied_root(&root_norm) {
        return Err(format!("工作区根目录被拒绝：{}", root_norm.display()));
    }
    let cwd_norm = normalize_lexical(cwd);
    if cwd_norm == Path::new("/") || is_denied_root(&cwd_norm) {
        return Err(format!("cwd 命中系统保留路径拒绝列表：{}", cwd_norm.display()));
    }
    let root_canon = fs::canonicalize(&root_norm).unwrap_or_else(|_| root_norm.clone());
    let cwd_canon = fs::canonicalize(&cwd_norm).unwrap_or_else(|_| cwd_norm.clone());
    if cwd_canon == Path::new("/") || is_denied_root(&cwd_canon) {
        return Err(format!("cwd 规范化后命中拒绝列表：{}", cwd_canon.display()));
    }
    if !cwd_canon.starts_with(&root_canon) {
        return Err(format!(
            "cwd（{}）不在允许的工作区根目录（{}）内，拒绝执行 chown",
            cwd_canon.display(),
            root_canon.display()
        ));
    }
    // Also reject if the lexical path escapes via `..` even though canonicalize happened to succeed
    // on a non-existent path.
    if cwd.contains("..") && !cwd_norm.starts_with(&root_norm) {
        return Err("cwd 含 .. 且不在工作区根目录内".into());
    }
    Ok(cwd_canon)
}

pub fn validate_session_cwd(cwd: &str, workspace_root: &str) -> Result<PathBuf, String> {
    if cwd.contains('\0') || cwd.contains('\n') || cwd.contains('\r') {
        return Err("cwd 含非法字符".into());
    }
    if !cwd.starts_with('/') {
        return Err("cwd 必须是绝对路径".into());
    }
    let root_norm = normalize_lexical(workspace_root);
    let cwd_norm = normalize_lexical(cwd);
    if cwd_norm == Path::new("/") || is_denied_root(&cwd_norm) {
        return Err("不能使用系统保留路径作为工作目录".into());
    }
    if !cwd_norm.starts_with(&root_norm) {
        return Err(format!(
            "工作目录必须位于允许的工作区根目录（{}）内",
            root_norm.display()
        ));
    }
    Ok(cwd_norm)
}

pub fn atomic_write(path: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
        uuid::Uuid::new_v4().simple()
    ));
    {
        let mut f = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all().ok();
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn config_path(var: &Path) -> PathBuf {
    var.join("config.json")
}
pub fn secrets_dir(var: &Path) -> PathBuf {
    var.join("secrets")
}
pub fn api_key_path(var: &Path) -> PathBuf {
    secrets_dir(var).join("api_key")
}
pub fn models_secrets_dir(var: &Path) -> PathBuf {
    secrets_dir(var).join("models")
}
pub fn model_key_path(var: &Path, id: &str) -> PathBuf {
    models_secrets_dir(var).join(format!("{id}.key"))
}
pub fn mode_path(var: &Path) -> PathBuf {
    var.join("permission-mode")
}
pub fn rules_path(var: &Path) -> PathBuf {
    var.join("rules.json")
}
pub fn sessions_store_path(var: &Path) -> PathBuf {
    var.join("sessions.json")
}

pub fn load_or_init_config(var: &Path) -> Config {
    let p = config_path(var);
    if let Ok(raw) = fs::read_to_string(&p) {
        match serde_json::from_str::<Config>(&raw) {
            Ok(mut c) => {
                let changed = normalize_config(&mut c);
                match validate_config(&c) {
                    Ok(()) => {
                        if changed {
                            if let Err(e) = save_config(var, &c) {
                                eprintln!("[config] 迁移后写入 config.json 失败：{e}");
                            } else {
                                eprintln!("[config] 已将配置迁移/规范化为多模型结构");
                            }
                        }
                        migrate_legacy_model_key(var);
                        return c;
                    }
                    Err(e) => eprintln!("[config] config.json 校验失败，使用默认配置：{e}"),
                }
            }
            Err(e) => eprintln!("[config] config.json 解析失败，使用默认配置：{e}"),
        }
    }
    let c = Config::default();
    let _ = save_config(var, &c);
    migrate_legacy_model_key(var);
    c
}

pub fn save_config(var: &Path, c: &Config) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(c).map_err(|e| e.to_string())?;
    atomic_write(&config_path(var), &data, 0o600).map_err(|e| format!("写入 config.json 失败：{e}"))
}

/// Legacy single-key path (kept for backward compatibility / rollback).
pub fn load_api_key(var: &Path) -> Option<String> {
    fs::read_to_string(api_key_path(var))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Load one model's own API key. The legacy `secrets/api_key` is only ever used as a
/// one-time migration source for the default migrated profile (`id == "default"`); once
/// migrated (marker file present), clearing or deleting that model's key can never
/// resurrect the legacy key, and other models never read it.
pub fn load_model_key(var: &Path, id: &str) -> Option<String> {
    if !validate_model_id(id) {
        return None;
    }
    if let Ok(s) = fs::read_to_string(model_key_path(var, id)) {
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    if id == LEGACY_MODEL_ID && !legacy_key_migrated(var) {
        if let Some(k) = load_api_key(var) {
            if save_model_key(var, id, &k).is_ok() {
                let _ = atomic_write(&legacy_key_marker(var), b"1\n", 0o600);
            }
            return Some(k);
        }
    }
    None
}

fn legacy_key_marker(var: &Path) -> PathBuf {
    secrets_dir(var).join(".legacy_key_migrated")
}

fn legacy_key_migrated(var: &Path) -> bool {
    legacy_key_marker(var).exists()
}

pub fn save_model_key(var: &Path, id: &str, key: &str) -> Result<(), String> {
    if !validate_model_id(id) {
        return Err("模型配置 ID 不合法，无法保存 API Key".into());
    }
    let dir = models_secrets_dir(var);
    fs::create_dir_all(&dir).map_err(|e| format!("创建模型密钥目录失败：{e}"))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let p = model_key_path(var, id);
    if key.trim().is_empty() {
        let _ = fs::remove_file(&p);
        return Ok(());
    }
    atomic_write(&p, key.trim().as_bytes(), 0o600)
        .map_err(|e| format!("写入模型 API Key 文件失败：{e}"))
}

pub fn delete_model_key(var: &Path, id: &str) {
    if !validate_model_id(id) {
        return;
    }
    let _ = fs::remove_file(model_key_path(var, id));
    if id == LEGACY_MODEL_ID {
        let _ = fs::remove_file(api_key_path(var));
    }
}

/// On startup, copy an existing legacy `secrets/api_key` into the migrated default
/// profile's own key file. Never overwrites an existing per-model key.
pub fn migrate_legacy_model_key(var: &Path) {
    if legacy_key_migrated(var) {
        return;
    }
    let dst = model_key_path(var, LEGACY_MODEL_ID);
    if dst.exists() {
        let _ = atomic_write(&legacy_key_marker(var), b"1\n", 0o600);
        return;
    }
    if let Some(k) = load_api_key(var) {
        if save_model_key(var, LEGACY_MODEL_ID, &k).is_ok() {
            let _ = atomic_write(&legacy_key_marker(var), b"1\n", 0o600);
        }
    }
}

#[allow(dead_code)]
pub fn save_api_key(var: &Path, key: &str) -> Result<(), String> {
    let dir = secrets_dir(var);
    fs::create_dir_all(&dir).map_err(|e| format!("创建 secrets 目录失败：{e}"))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    if key.trim().is_empty() {
        let _ = fs::remove_file(api_key_path(var));
        return Ok(());
    }
    atomic_write(&api_key_path(var), key.trim().as_bytes(), 0o600)
        .map_err(|e| format!("写入 API Key 文件失败：{e}"))
}

pub fn load_or_init_mode(var: &Path) -> String {
    let p = mode_path(var);
    if let Ok(s) = fs::read_to_string(&p) {
        let m = s.trim().to_lowercase();
        if ["off", "auto", "smart", "strict"].contains(&m.as_str()) {
            return m;
        }
    }
    // 出厂默认：off（绝不覆盖用户已选择过的档位文件）
    let _ = atomic_write(&p, b"off\n", 0o644);
    "off".into()
}

pub fn write_mode(var: &Path, mode: &str) -> Result<(), String> {
    if !["off", "auto", "smart", "strict"].contains(&mode) {
        return Err("未知权限模式".into());
    }
    atomic_write(&mode_path(var), format!("{mode}\n").as_bytes(), 0o644)
        .map_err(|e| format!("写入 permission-mode 失败：{e}"))
}

pub fn load_or_init_rules(var: &Path) -> RulesFile {
    let p = rules_path(var);
    if let Ok(raw) = fs::read_to_string(&p) {
        match serde_json::from_str::<RulesFile>(&raw) {
            Ok(mut r) => {
                if r.version == 0 {
                    r.version = 1;
                }
                let _ = validate_rules(&r);
                return r;
            }
            Err(e) => eprintln!("[rules] rules.json 解析失败，回退默认规则：{e}"),
        }
    }
    let r = default_rules();
    let _ = save_rules(var, &r);
    r
}

pub fn save_rules(var: &Path, r: &RulesFile) -> Result<(), String> {
    validate_rules(r)?;
    let data = serde_json::to_vec_pretty(r).map_err(|e| e.to_string())?;
    atomic_write(&rules_path(var), &data, 0o644).map_err(|e| format!("写入 rules.json 失败：{e}"))
}

/// Parse the extension's approval title:
/// ```text
/// rules: id1|name1, id2|name2
/// tool: Bash
/// target: rm -rf /tmp/x
/// ```
pub fn parse_approval_title(title: &str) -> (Vec<(String, String)>, String, String) {
    let mut rules = Vec::new();
    let mut tool = String::new();
    let mut target = String::new();
    let mut in_target = false;
    for line in title.lines() {
        if in_target {
            target.push('\n');
            target.push_str(line);
            continue;
        }
        if let Some(rest) = line.strip_prefix("rules: ") {
            for item in rest.split(", ") {
                if item.trim().is_empty() {
                    continue;
                }
                let (id, name) = match item.split_once('|') {
                    Some((a, b)) => (a.trim().to_string(), b.trim().to_string()),
                    None => (item.trim().to_string(), item.trim().to_string()),
                };
                rules.push((id, name));
            }
        } else if let Some(rest) = line.strip_prefix("tool: ") {
            tool = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("target: ") {
            target = rest.to_string();
            in_target = true;
        }
    }
    if tool.is_empty() && target.is_empty() && rules.is_empty() {
        // Unknown title format: surface the raw title so the card still shows something useful.
        target = title.to_string();
    }
    (rules, tool, target)
}

/// Read messages from a Ling session JSONL file (entries of type "message").
pub fn parse_session_file(path: &Path) -> Vec<serde_json::Value> {
    let Ok(raw) = fs::read(path) else {
        return vec![];
    };
    let mut out = Vec::new();
    for line in raw.split(|b| *b == b'\n') {
        let line = String::from_utf8_lossy(line);
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("type").and_then(|t| t.as_str()) == Some("message") {
            if let Some(m) = v.get("message") {
                if m.get("role").is_some() {
                    out.push(m.clone());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chown_path_guard() {
        let root = "/tmp/lt-ws";
        let _ = fs::create_dir_all("/tmp/lt-ws/sub");
        assert!(validate_chown_cwd("/tmp/lt-ws", root).is_ok());
        assert!(validate_chown_cwd("/tmp/lt-ws/sub", root).is_ok());
        assert!(validate_chown_cwd("/etc", root).is_err());
        assert!(validate_chown_cwd("/tmp", root).is_err());
        assert!(validate_chown_cwd("/tmp/lt-ws-evil", root).is_err());
        assert!(validate_chown_cwd("/tmp/lt-ws/../etc", root).is_err());
        assert!(validate_chown_cwd("relative/path", root).is_err());
        assert!(validate_chown_cwd("/root/.ssh", root).is_err());
        assert!(validate_chown_cwd("/tmp/lt-ws/../../etc", root).is_err());
    }

    #[test]
    fn workspace_root_guard() {
        assert!(validate_workspace_root("/vol1/1000/lingcode-workspaces").is_ok());
        assert!(validate_workspace_root("/etc").is_err());
        assert!(validate_workspace_root("/vol1").is_err());
        assert!(validate_workspace_root("/vol1/1000").is_err());
        assert!(validate_workspace_root("relative").is_err());
        assert!(validate_workspace_root("/vol1/1000/lingcode-workspaces").is_ok());
        assert!(validate_workspace_root("/tmp/a").is_err());
        assert!(validate_workspace_root("/tmp/a/b").is_ok());
    }

    #[test]
    fn chown_target_guard() {
        assert!(validate_chown_target("cczhao12:Users").is_ok());
        assert!(validate_chown_target("root:root").is_ok());
        assert!(validate_chown_target("cczhao12").is_err());
        assert!(validate_chown_target("a:b;rm -rf /").is_err());
        assert!(validate_chown_target(":root").is_err());
    }

    #[test]
    fn approval_title_parse() {
        let t = "rules: rm-rf|递归强制删除, gate-echo|测试规则\ntool: Bash\ntarget: rm -rf /tmp/x\necho hi";
        let (rules, tool, target) = parse_approval_title(t);
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0], ("rm-rf".into(), "递归强制删除".into()));
        assert_eq!(rules[1].0, "gate-echo");
        assert_eq!(tool, "Bash");
        assert_eq!(target, "rm -rf /tmp/x\necho hi");
        let (r2, t2, tg2) = parse_approval_title("free form title");
        assert!(r2.is_empty());
        assert!(t2.is_empty());
        assert_eq!(tg2, "free form title");
    }

    #[test]
    fn rules_validation() {
        let d = default_rules();
        assert!(validate_rules(&d).is_ok());
        let mut bad = d.clone();
        bad.rules[0].pattern = "(".into();
        assert!(validate_rules(&bad).is_err());
        let mut dup = d.clone();
        dup.rules[1].id = dup.rules[0].id.clone();
        assert!(validate_rules(&dup).is_err());
        let mut wl = d.clone();
        wl.whitelist.push(WhitelistEntry {
            id: "w1".into(),
            rule_id: "rm-rf".into(),
            kind: "exact".into(),
            pattern: "echo ok".into(),
            note: String::new(),
            created_at: 0,
        });
        assert!(validate_rules(&wl).is_ok());
    }

    #[test]
    fn config_validation() {
        let c = Config::default();
        assert!(validate_config(&c).is_ok());
        let mut bad = c.clone();
        bad.base_url = "ftp://x".into();
        assert!(validate_config(&bad).is_err());
        let mut bad2 = c.clone();
        bad2.memory_gib = 0.0;
        assert!(validate_config(&bad2).is_err());
    }

    #[test]
    fn lexical_normalize() {
        assert_eq!(normalize_lexical("/a/b/../c/./d"), PathBuf::from("/a/c/d"));
        assert_eq!(normalize_lexical("/"), PathBuf::from("/"));
    }

    #[test]
    fn legacy_config_migrates_to_single_model() {
        let mut c = Config::default();
        c.models.clear();
        c.active_model_id.clear();
        c.provider_preset = "modelscope".into();
        c.base_url = "https://api-inference.modelscope.cn/v1".into();
        c.model = "deepseek-ai/DeepSeek-V4.1-Flash-1214".into();
        c.context_window = 100000;
        c.max_tokens = 10000;
        assert!(normalize_config(&mut c));
        assert_eq!(c.models.len(), 1);
        assert_eq!(c.models[0].id, LEGACY_MODEL_ID);
        assert_eq!(c.active_model_id, LEGACY_MODEL_ID);
        assert_eq!(c.models[0].base_url, c.base_url);
        assert_eq!(c.models[0].model, c.model);
        assert_eq!(c.models[0].context_window, 100000);
        assert_eq!(c.models[0].max_tokens, 10000);
        assert!(validate_config(&c).is_ok());
    }

    #[test]
    fn multi_model_validation_and_active_repair() {
        let mut c = Config::default();
        let mut b = c.models[0].clone();
        b.id = "scnet-fast".into();
        b.name = "SCNet Fast".into();
        b.model = "GLM-5.3-Flash".into();
        b.context_window = 64000;
        b.max_tokens = 4096;
        c.models.push(b);
        assert!(validate_config(&c).is_ok());
        // Same provider (scnet/base_url) with two different models is allowed.
        assert_eq!(c.models.iter().filter(|m| m.provider_preset == "scnet").count(), 2);
        // Unknown active id is repaired to the first model on normalize.
        c.active_model_id = "missing".into();
        assert!(validate_config(&c).is_err());
        assert!(normalize_config(&mut c));
        assert_eq!(c.active_model_id, LEGACY_MODEL_ID);
        assert!(validate_config(&c).is_ok());
    }

    #[test]
    fn model_profile_validation_cases() {
        let mut m = ModelProfile::default();
        assert!(validate_model_profile(&m).is_ok());
        m.id = "../evil".into();
        assert!(validate_model_profile(&m).is_err());
        let mut bad = ModelProfile::default();
        bad.base_url = "ftp://x".into();
        assert!(validate_model_profile(&bad).is_err());
        let mut bad = ModelProfile::default();
        bad.model = "".into();
        assert!(validate_model_profile(&bad).is_err());
        let mut bad = ModelProfile::default();
        bad.context_window = 1024;
        assert!(validate_model_profile(&bad).is_err());
        let mut bad = ModelProfile::default();
        bad.max_tokens = 999999;
        assert!(validate_model_profile(&bad).is_err());
        let mut c = Config::default();
        let mut dup = c.models[0].clone();
        dup.model = "GLM-5.3-Flash".into();
        c.models.push(dup);
        assert!(validate_config(&c).is_err(), "duplicate model ids must be rejected");
    }

    #[test]
    fn per_model_keys_are_isolated_and_legacy_migrates() {
        let dir = std::env::temp_dir().join(format!("ling-key-test-{}", uuid::Uuid::new_v4().simple()));
        let _ = fs::create_dir_all(&dir);
        save_api_key(&dir, "legacy-key-123").unwrap();
        migrate_legacy_model_key(&dir);
        assert_eq!(load_model_key(&dir, LEGACY_MODEL_ID).as_deref(), Some("legacy-key-123"));
        assert_eq!(load_model_key(&dir, "other-model"), None);
        save_model_key(&dir, "other-model", "other-key-456").unwrap();
        assert_eq!(load_model_key(&dir, "other-model").as_deref(), Some("other-key-456"));
        assert_eq!(load_model_key(&dir, LEGACY_MODEL_ID).as_deref(), Some("legacy-key-123"));
        delete_model_key(&dir, "other-model");
        assert_eq!(load_model_key(&dir, "other-model"), None);
        assert_eq!(load_model_key(&dir, LEGACY_MODEL_ID).as_deref(), Some("legacy-key-123"));
        // Clearing the default model's key after migration must not resurrect secrets/api_key.
        save_model_key(&dir, LEGACY_MODEL_ID, "").unwrap();
        migrate_legacy_model_key(&dir);
        assert_eq!(load_model_key(&dir, LEGACY_MODEL_ID), None);
        let _ = fs::remove_dir_all(&dir);
    }
}
