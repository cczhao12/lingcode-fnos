use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

pub const ALLOW_OPTION: &str = "允许一次";
pub const LEGACY_MODEL_ID: &str = "default";
pub const MAX_PROVIDERS: usize = 32;
pub const MAX_MODELS: usize = 64;

/// One model under a provider. Endpoint and API key belong to the provider, so a model
/// maps to exactly one link and one API credential.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProviderModel {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_context_window")]
    pub context_window: u32,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
}

impl Default for ProviderModel {
    fn default() -> Self {
        ProviderModel {
            id: String::new(),
            name: String::new(),
            model: String::new(),
            context_window: default_context_window(),
            max_tokens: default_max_tokens(),
        }
    }
}

impl ProviderModel {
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

/// One provider endpoint: exactly one base URL and one provider-level API key, with one or
/// more selectable models.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProviderConfig {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub models: Vec<ProviderModel>,
}

impl ProviderConfig {
    pub fn display_name(&self) -> String {
        let n = self.name.trim();
        if !n.is_empty() {
            n.to_string()
        } else if !self.base_url.trim().is_empty() {
            provider_name_from_url(&self.base_url)
        } else {
            self.id.clone()
        }
    }
}

/// Flattened model view used by legacy APIs/UI payloads.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelProfile {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub provider_preset: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_context_window")]
    pub context_window: u32,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
}

impl Default for ModelProfile {
    fn default() -> Self {
        ModelProfile {
            id: String::new(),
            name: String::new(),
            provider_preset: String::new(),
            base_url: String::new(),
            model: String::new(),
            context_window: default_context_window(),
            max_tokens: default_max_tokens(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedModel {
    pub provider: ProviderConfig,
    pub model: ProviderModel,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    // Legacy mirror fields: always reflect the active provider/model for old clients.
    #[serde(default)]
    pub provider_preset: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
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
    /// Provider registry: one link + one API key per provider, multiple models nested.
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
    #[serde(default)]
    pub active_provider_id: String,
    #[serde(default)]
    pub active_model_id: String,
    /// Previous multi-model flat registry, read only for migration (never persisted).
    #[serde(default, rename = "models", skip_serializing)]
    pub legacy_models: Vec<ModelProfile>,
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
        // Deliberately no built-in/placeholder provider: fresh installs start empty and
        // wait for the user to add a real provider endpoint + models.
        Config {
            provider_preset: String::new(),
            base_url: String::new(),
            model: String::new(),
            workspace_root: default_workspace_root(),
            chown_target: default_chown_target(),
            memory_gib: default_memory_gib(),
            cpu_cores: default_cpu_cores(),
            approval_timeout_sec: default_approval_timeout(),
            context_window: default_context_window(),
            max_tokens: default_max_tokens(),
            idle_timeout_min: default_idle_timeout_min(),
            providers: Vec::new(),
            active_provider_id: String::new(),
            active_model_id: String::new(),
            legacy_models: Vec::new(),
        }
    }
}

pub fn normalize_base_url(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    while s.ends_with('/') {
        s.pop();
    }
    s
}

pub fn provider_name_from_url(base_url: &str) -> String {
    let s = base_url.trim();
    let rest = s.split_once("://").map(|(_, r)| r).unwrap_or(s);
    let rest = rest.trim_end_matches('/').trim();
    if rest.is_empty() {
        "服务商".to_string()
    } else {
        rest.chars().take(100).collect()
    }
}

pub fn validate_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn validate_model_id(id: &str) -> bool {
    validate_id(id)
}

pub fn validate_provider_id(id: &str) -> bool {
    validate_id(id)
}

pub fn validate_base_url(raw: &str) -> Result<(), String> {
    let base = raw.trim();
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

pub fn validate_provider_model(m: &ProviderModel) -> Result<(), String> {
    if !validate_model_id(m.id.trim()) {
        return Err("模型配置 ID 只能包含字母、数字、-、_，长度 1~64".into());
    }
    let label = m.display_name();
    let label = if label.is_empty() { m.id.as_str() } else { label };
    if m.name.chars().count() > 100 {
        return Err("模型名称不能超过 100 字符".into());
    }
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

pub fn validate_provider_config(p: &ProviderConfig) -> Result<(), String> {
    if !validate_provider_id(p.id.trim()) {
        return Err("服务商配置 ID 只能包含字母、数字、-、_，长度 1~64".into());
    }
    let name = p.display_name();
    if name.is_empty() || name.chars().count() > 100 {
        return Err("服务商名称不能为空且不超过 100 字符".into());
    }
    validate_base_url(&p.base_url).map_err(|e| format!("服务商「{name}」：{e}"))?;
    if p.models.is_empty() {
        return Err(format!("服务商「{name}」至少需要配置一个模型"));
    }
    for m in &p.models {
        validate_provider_model(m).map_err(|e| format!("服务商「{name}」：{e}"))?;
    }
    Ok(())
}

impl Config {
    pub fn find_provider(&self, provider_id: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|p| p.id == provider_id)
    }

    pub fn find_model(&self, model_id: &str) -> Option<ResolvedModel> {
        if let Some(p) = self.providers.iter().find(|p| p.id == self.active_provider_id) {
            if let Some(m) = p.models.iter().find(|m| m.id == model_id) {
                return Some(ResolvedModel {
                    provider: p.clone(),
                    model: m.clone(),
                });
            }
        }
        for p in &self.providers {
            if let Some(m) = p.models.iter().find(|m| m.id == model_id) {
                return Some(ResolvedModel {
                    provider: p.clone(),
                    model: m.clone(),
                });
            }
        }
        None
    }

    pub fn resolved_active(&self) -> Option<ResolvedModel> {
        if let Some(p) = self.providers.iter().find(|p| p.id == self.active_provider_id) {
            if let Some(m) = p.models.iter().find(|m| m.id == self.active_model_id) {
                return Some(ResolvedModel {
                    provider: p.clone(),
                    model: m.clone(),
                });
            }
        }
        for p in &self.providers {
            if let Some(m) = p.models.iter().find(|m| m.id == self.active_model_id) {
                return Some(ResolvedModel {
                    provider: p.clone(),
                    model: m.clone(),
                });
            }
        }
        if let Some(p) = self.providers.iter().find(|p| p.id == self.active_provider_id) {
            if let Some(m) = p.models.first() {
                return Some(ResolvedModel {
                    provider: p.clone(),
                    model: m.clone(),
                });
            }
        }
        let p = self.providers.first()?;
        let m = p.models.first()?;
        Some(ResolvedModel {
            provider: p.clone(),
            model: m.clone(),
        })
    }

    /// Flattened view of every model with its provider's endpoint/name (legacy API shape).
    pub fn all_models(&self) -> Vec<ModelProfile> {
        let mut out = Vec::new();
        for p in &self.providers {
            let pname = p.display_name();
            for m in &p.models {
                out.push(ModelProfile {
                    id: m.id.clone(),
                    name: m.display_name().to_string(),
                    provider_preset: pname.clone(),
                    base_url: p.base_url.clone(),
                    model: m.model.clone(),
                    context_window: m.context_window,
                    max_tokens: m.max_tokens,
                });
            }
        }
        out
    }

    /// Provider models serialized for the extension env (`LING_CUSTOM_MODELS`).
    pub fn provider_models_env_json(provider: &ProviderConfig) -> String {
        let arr: Vec<serde_json::Value> = provider
            .models
            .iter()
            .filter(|m| !m.model.trim().is_empty())
            .map(|m| {
                serde_json::json!({
                    "id": m.model.trim(),
                    "name": m.display_name(),
                    "contextWindow": m.context_window,
                    "maxTokens": m.max_tokens,
                })
            })
            .collect();
        serde_json::to_string(&arr).unwrap_or_else(|_| "[]".into())
    }
}

fn gen_id(prefix: &str, used: &HashSet<String>) -> String {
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

/// Copy the active provider/model onto the legacy top-level scalars (backward compatibility).
pub fn sync_active_mirror(c: &mut Config) -> bool {
    let mut changed = false;
    if let Some(r) = c.resolved_active() {
        let pname = r.provider.display_name();
        if c.provider_preset != pname {
            c.provider_preset = pname;
            changed = true;
        }
        if c.base_url != r.provider.base_url {
            c.base_url = r.provider.base_url.clone();
            changed = true;
        }
        if c.model != r.model.model {
            c.model = r.model.model.clone();
            changed = true;
        }
        if c.context_window != r.model.context_window {
            c.context_window = r.model.context_window;
            changed = true;
        }
        if c.max_tokens != r.model.max_tokens {
            c.max_tokens = r.model.max_tokens;
            changed = true;
        }
    } else {
        if !c.provider_preset.is_empty() {
            c.provider_preset.clear();
            changed = true;
        }
        if !c.base_url.is_empty() {
            c.base_url.clear();
            changed = true;
        }
        if !c.model.is_empty() {
            c.model.clear();
            changed = true;
        }
    }
    changed
}

/// Migrate legacy flat configs / previous flat `models[]` into `providers[]`, repair IDs,
/// dedupe providers by base URL and models by API model ID, repair active selection and
/// sync the legacy mirror. Returns true when the persisted representation must be saved.
pub fn normalize_config(c: &mut Config) -> bool {
    let mut changed = false;

    if c.providers.is_empty() {
        let mut legacy: Vec<ModelProfile> = c.legacy_models.clone();
        if legacy.is_empty() {
            let base = normalize_base_url(&c.base_url);
            let model = c.model.trim().to_string();
            if !base.is_empty() || !model.is_empty() {
                let id = if c.active_model_id.trim().is_empty() {
                    LEGACY_MODEL_ID.to_string()
                } else {
                    c.active_model_id.trim().to_string()
                };
                let lm = ModelProfile {
                    id,
                    name: model.clone(),
                    provider_preset: c.provider_preset.trim().to_string(),
                    base_url: base,
                    model,
                    context_window: c.context_window,
                    max_tokens: c.max_tokens,
                };
                legacy.push(lm.clone());
                c.legacy_models = vec![lm];
            }
        }
        if !legacy.is_empty() {
            // Prefer the old active model when deduplicating identical model IDs.
            let active_old = c.active_model_id.trim().to_string();
            if !active_old.is_empty() {
                if let Some(pos) = legacy
                    .iter()
                    .position(|m| m.id.trim() == active_old && !m.model.trim().is_empty())
                {
                    let item = legacy.remove(pos);
                    legacy.insert(0, item);
                }
            }
            let mut providers: Vec<ProviderConfig> = Vec::new();
            let mut used_pids: HashSet<String> = HashSet::new();
            let mut used_mids: HashSet<String> = HashSet::new();
            let mut seen_actual: HashSet<String> = HashSet::new();
            for lm in &legacy {
                let base = normalize_base_url(&lm.base_url);
                let actual = lm.model.trim().to_string();
                if base.is_empty() || actual.is_empty() {
                    changed = true;
                    continue;
                }
                if !seen_actual.insert(actual.clone()) {
                    changed = true;
                    continue;
                }
                let idx = if let Some(i) = providers
                    .iter()
                    .position(|p| p.base_url.eq_ignore_ascii_case(&base))
                {
                    i
                } else {
                    let pid = gen_id("p", &used_pids);
                    used_pids.insert(pid.clone());
                    let name = provider_name_from_url(&base);
                    providers.push(ProviderConfig {
                        id: pid,
                        name,
                        base_url: base.clone(),
                        models: Vec::new(),
                    });
                    providers.len() - 1
                };
                let mut mid = lm.id.trim().to_string();
                if !validate_model_id(&mid) || !used_mids.insert(mid.clone()) {
                    mid = gen_id("m", &used_mids);
                    used_mids.insert(mid.clone());
                }
                let name = if lm.name.trim().is_empty() {
                    actual.clone()
                } else {
                    lm.name.trim().to_string()
                };
                providers[idx].models.push(ProviderModel {
                    id: mid,
                    name,
                    model: actual,
                    context_window: lm.context_window,
                    max_tokens: lm.max_tokens,
                });
            }
            if !providers.is_empty() {
                c.providers = providers;
                if c.active_model_id.trim().is_empty() {
                    c.active_model_id = LEGACY_MODEL_ID.to_string();
                }
                c.active_provider_id.clear();
                changed = true;
            }
        }
    }

    // Sanitize providers/models, merge duplicate provider URLs, dedupe IDs/model IDs.
    let mut cleaned: Vec<ProviderConfig> = Vec::new();
    let mut used_pids: HashSet<String> = HashSet::new();
    let mut used_mids: HashSet<String> = HashSet::new();
    let mut used_actual: HashSet<String> = HashSet::new();
    for p in c.providers.drain(..) {
        let base = normalize_base_url(&p.base_url);
        if base.is_empty() {
            changed = true;
            continue;
        }
        let mut name = p.name.trim().to_string();
        if name.is_empty() {
            name = provider_name_from_url(&base);
        }
        // Duplicate provider link: merge models into existing provider instead of duplicates.
        if let Some(existing) = cleaned
            .iter_mut()
            .find(|x| x.base_url.eq_ignore_ascii_case(&base))
        {
            changed = true;
            for mut m in p.models {
                m.id = m.id.trim().to_string();
                m.name = m.name.trim().to_string();
                m.model = m.model.trim().to_string();
                if m.model.is_empty() || !used_actual.insert(m.model.clone()) {
                    continue;
                }
                if !validate_model_id(&m.id) || !used_mids.insert(m.id.clone()) {
                    m.id = gen_id("m", &used_mids);
                    used_mids.insert(m.id.clone());
                }
                if m.name.is_empty() {
                    m.name = m.model.clone();
                }
                existing.models.push(m);
            }
            continue;
        }
        let mut pid = p.id.trim().to_string();
        if !validate_provider_id(&pid) || !used_pids.insert(pid.clone()) {
            pid = gen_id("p", &used_pids);
            used_pids.insert(pid.clone());
            changed = true;
        }
        let mut models: Vec<ProviderModel> = Vec::new();
        for mut m in p.models {
            m.id = m.id.trim().to_string();
            m.name = m.name.trim().to_string();
            m.model = m.model.trim().to_string();
            if m.model.is_empty() {
                changed = true;
                continue;
            }
            if !used_actual.insert(m.model.clone()) {
                changed = true;
                continue;
            }
            if !validate_model_id(&m.id) || !used_mids.insert(m.id.clone()) {
                m.id = gen_id("m", &used_mids);
                used_mids.insert(m.id.clone());
                changed = true;
            }
            if m.name.is_empty() {
                m.name = m.model.clone();
                changed = true;
            }
            models.push(m);
        }
        if models.is_empty() {
            changed = true;
            continue;
        }
        if p.id.trim() != pid || p.name.trim() != name || p.base_url.trim() != base {
            changed = true;
        }
        cleaned.push(ProviderConfig {
            id: pid,
            name,
            base_url: base,
            models,
        });
    }
    c.providers = cleaned;

    // Repair active provider/model selection.
    if c.providers.is_empty() {
        if !c.active_provider_id.is_empty() {
            c.active_provider_id.clear();
            changed = true;
        }
        if !c.active_model_id.is_empty() {
            c.active_model_id.clear();
            changed = true;
        }
    } else {
        let mut chosen: Option<(String, String)> = None;
        if let Some(p) = c.providers.iter().find(|p| p.id == c.active_provider_id) {
            if let Some(m) = p.models.iter().find(|m| m.id == c.active_model_id) {
                chosen = Some((p.id.clone(), m.id.clone()));
            }
        }
        if chosen.is_none() {
            if let Some(p) = c
                .providers
                .iter()
                .find(|p| p.models.iter().any(|m| m.id == c.active_model_id))
            {
                chosen = Some((p.id.clone(), c.active_model_id.clone()));
            }
        }
        if chosen.is_none() {
            if let Some(p) = c
                .providers
                .iter()
                .find(|p| p.id == c.active_provider_id)
                .or_else(|| c.providers.first())
            {
                if let Some(m) = p.models.first() {
                    chosen = Some((p.id.clone(), m.id.clone()));
                }
            }
        }
        if let Some((pid, mid)) = chosen {
            if c.active_provider_id != pid {
                c.active_provider_id = pid;
                changed = true;
            }
            if c.active_model_id != mid {
                c.active_model_id = mid;
                changed = true;
            }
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
    if !c.providers.is_empty() {
        if c.providers.len() > MAX_PROVIDERS {
            return Err(format!("服务商数量不能超过 {MAX_PROVIDERS} 个"));
        }
        let total_models: usize = c.providers.iter().map(|p| p.models.len()).sum();
        if total_models > MAX_MODELS {
            return Err(format!("模型数量不能超过 {MAX_MODELS} 个"));
        }
        // Legacy mirror fields must stay valid (old clients read them).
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
        let mut pids = HashSet::new();
        let mut bases = HashSet::new();
        let mut mids = HashSet::new();
        let mut actuals = HashSet::new();
        for p in &c.providers {
            validate_provider_config(p)?;
            if !pids.insert(p.id.clone()) {
                return Err(format!("服务商配置 ID 重复：{}", p.id));
            }
            let base_key = normalize_base_url(&p.base_url).to_ascii_lowercase();
            if !bases.insert(base_key) {
                return Err(format!("API 地址已被其他服务商使用：{}", p.base_url));
            }
            for m in &p.models {
                if !mids.insert(m.id.clone()) {
                    return Err(format!("模型配置 ID 重复：{}", m.id));
                }
                if !actuals.insert(m.model.trim().to_string()) {
                    return Err(format!(
                        "模型「{}」已存在于其他配置；同一模型只能对应一个链接和一个 API",
                        m.model.trim()
                    ));
                }
            }
        }
        let ap = c
            .providers
            .iter()
            .find(|p| p.id == c.active_provider_id)
            .ok_or_else(|| format!("当前服务商不存在：{}", c.active_provider_id))?;
        if !ap.models.iter().any(|m| m.id == c.active_model_id) {
            return Err(format!(
                "当前模型不存在或不属于当前服务商：{}",
                c.active_model_id
            ));
        }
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
                let migrating = c.providers.is_empty()
                    && (!c.legacy_models.is_empty()
                        || !c.base_url.trim().is_empty()
                        || !c.model.trim().is_empty());
                let changed = normalize_config(&mut c);
                match validate_config(&c) {
                    Ok(()) => {
                        if migrating {
                            migrate_legacy_provider_keys(var, &c);
                            c.legacy_models.clear();
                        }
                        if changed {
                            if let Err(e) = save_config(var, &c) {
                                eprintln!("[config] 迁移后写入 config.json 失败：{e}");
                            } else {
                                eprintln!("[config] 已将配置迁移/规范化为服务商-多模型结构");
                            }
                        }
                        return c;
                    }
                    Err(e) => eprintln!("[config] config.json 校验失败，使用空配置：{e}"),
                }
            }
            Err(e) => eprintln!("[config] config.json 解析失败，使用空配置：{e}"),
        }
    }
    let c = Config::default();
    let _ = save_config(var, &c);
    c
}

pub fn save_config(var: &Path, c: &Config) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(c).map_err(|e| e.to_string())?;
    atomic_write(&config_path(var), &data, 0o600).map_err(|e| format!("写入 config.json 失败：{e}"))
}

/// Legacy single-key path (kept read-only for one-time migration).
pub fn load_api_key(var: &Path) -> Option<String> {
    fs::read_to_string(api_key_path(var))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn providers_secrets_dir(var: &Path) -> PathBuf {
    secrets_dir(var).join("providers")
}

pub fn provider_key_path(var: &Path, id: &str) -> PathBuf {
    providers_secrets_dir(var).join(format!("{id}.key"))
}

/// Load a provider's API key. After migration there is no fallback to old per-model or
/// legacy single-key files, so clearing a provider key never resurrects old credentials.
pub fn load_provider_key(var: &Path, id: &str) -> Option<String> {
    if !validate_provider_id(id) {
        return None;
    }
    fs::read_to_string(provider_key_path(var, id))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn save_provider_key(var: &Path, id: &str, key: &str) -> Result<(), String> {
    if !validate_provider_id(id) {
        return Err("服务商配置 ID 不合法，无法保存 API Key".into());
    }
    let dir = providers_secrets_dir(var);
    fs::create_dir_all(&dir).map_err(|e| format!("创建服务商密钥目录失败：{e}"))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let p = provider_key_path(var, id);
    if key.trim().is_empty() {
        let _ = fs::remove_file(&p);
        return Ok(());
    }
    atomic_write(&p, key.trim().as_bytes(), 0o600)
        .map_err(|e| format!("写入服务商 API Key 文件失败：{e}"))
}

pub fn delete_provider_key(var: &Path, id: &str) {
    if !validate_provider_id(id) {
        return;
    }
    let _ = fs::remove_file(provider_key_path(var, id));
}

fn read_old_model_key(var: &Path, old_model_id: &str) -> Option<String> {
    if validate_model_id(old_model_id) {
        if let Ok(s) = fs::read_to_string(model_key_path(var, old_model_id)) {
            let t = s.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    if old_model_id == LEGACY_MODEL_ID {
        if let Some(k) = load_api_key(var) {
            return Some(k);
        }
    }
    None
}

/// One-time migration: copy the old per-model/default key into `secrets/providers/<pid>.key`.
/// The old files are left untouched for rollback, but new runtime code never falls back to them.
pub fn migrate_legacy_provider_keys(var: &Path, c: &Config) {
    for p in &c.providers {
        let dst = provider_key_path(var, &p.id);
        if dst.exists() {
            continue;
        }
        let mut chosen: Option<String> = None;
        if p.id == c.active_provider_id {
            if let Some(am) = p.models.iter().find(|m| m.id == c.active_model_id) {
                chosen = read_old_model_key(var, &am.id);
            }
        }
        if chosen.is_none() {
            for m in &p.models {
                if let Some(k) = read_old_model_key(var, &m.id) {
                    chosen = Some(k);
                    break;
                }
            }
        }
        if let Some(k) = chosen {
            if let Err(e) = save_provider_key(var, &p.id, &k) {
                eprintln!("[config] 迁移服务商 API Key 失败（{}）：{e}", p.id);
            }
        }
    }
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

    fn sample_config() -> Config {
        let mut c = Config::default();
        c.providers.push(ProviderConfig {
            id: "p-test".into(),
            name: "example.test".into(),
            base_url: "https://api.example.test/v1".into(),
            models: vec![
                ProviderModel {
                    id: "m-a".into(),
                    name: "Model A".into(),
                    model: "model-a".into(),
                    context_window: 50000,
                    max_tokens: 2048,
                },
                ProviderModel {
                    id: "m-b".into(),
                    name: "Model B".into(),
                    model: "model-b".into(),
                    context_window: 64000,
                    max_tokens: 4096,
                },
            ],
        });
        c.active_provider_id = "p-test".into();
        c.active_model_id = "m-b".into();
        sync_active_mirror(&mut c);
        c
    }

    #[test]
    fn config_validation() {
        // Fresh default is intentionally empty (no placeholder provider).
        let empty = Config::default();
        assert!(empty.providers.is_empty());
        assert!(validate_config(&empty).is_ok());

        let c = sample_config();
        assert!(validate_config(&c).is_ok());
        assert_eq!(c.model, "model-b");
        assert_eq!(c.context_window, 64000);

        let mut bad = c.clone();
        bad.providers[0].base_url = "ftp://x".into();
        assert!(validate_config(&bad).is_err());
        let mut bad2 = c.clone();
        bad2.memory_gib = 0.0;
        assert!(validate_config(&bad2).is_err());
    }

    #[test]
    fn provider_duplicate_url_and_duplicate_model_rejected() {
        let mut c = sample_config();
        let mut dup_provider = c.providers[0].clone();
        dup_provider.id = "p-dup".into();
        dup_provider.models = vec![ProviderModel {
            id: "m-c".into(),
            name: "Model C".into(),
            model: "model-c".into(),
            context_window: 32000,
            max_tokens: 1024,
        }];
        c.providers.push(dup_provider);
        assert!(validate_config(&c).is_err(), "same base_url provider must be rejected");

        let mut c2 = sample_config();
        let mut dup_model = c2.providers[0].models[0].clone();
        dup_model.id = "m-dup".into();
        c2.providers[0].models.push(dup_model);
        assert!(validate_config(&c2).is_err(), "same model id/API must map to one config");

        let mut c3 = sample_config();
        c3.providers.push(ProviderConfig {
            id: "p-other".into(),
            name: "other.test".into(),
            base_url: "https://other.test/v1".into(),
            models: vec![ProviderModel {
                id: "m-x".into(),
                name: "Duplicate API model".into(),
                model: "model-a".into(),
                context_window: 50000,
                max_tokens: 2048,
            }],
        });
        assert!(validate_config(&c3).is_err(), "same API model cannot exist under two providers");
    }

    #[test]
    fn lexical_normalize() {
        assert_eq!(normalize_lexical("/a/b/../c/./d"), PathBuf::from("/a/c/d"));
        assert_eq!(normalize_lexical("/"), PathBuf::from("/"));
    }

    #[test]
    fn legacy_scalar_config_migrates_to_provider() {
        let mut c = Config::default();
        c.provider_preset = "modelscope".into();
        c.base_url = "https://api-inference.modelscope.cn/v1/".into();
        c.model = "deepseek-ai/DeepSeek-V4.1-Flash-1214".into();
        c.context_window = 100000;
        c.max_tokens = 10000;
        c.active_model_id = "default".into();
        assert!(normalize_config(&mut c));
        assert_eq!(c.providers.len(), 1);
        assert_eq!(c.providers[0].base_url, "https://api-inference.modelscope.cn/v1");
        assert_eq!(c.providers[0].name, "api-inference.modelscope.cn/v1");
        assert_eq!(c.providers[0].models.len(), 1);
        assert_eq!(c.providers[0].models[0].id, "default");
        assert_eq!(c.providers[0].models[0].model, "deepseek-ai/DeepSeek-V4.1-Flash-1214");
        assert_eq!(c.active_provider_id, c.providers[0].id);
        assert_eq!(c.active_model_id, "default");
        assert_eq!(c.model, c.providers[0].models[0].model);
        assert!(validate_config(&c).is_ok());
    }

    #[test]
    fn legacy_flat_models_group_by_base_url_and_dedupe() {
        let mut c = Config::default();
        c.active_model_id = "mA".into();
        c.legacy_models = vec![
            ModelProfile {
                id: "mA".into(),
                name: "Model A".into(),
                provider_preset: "scnet".into(),
                base_url: "https://one.example/v1/".into(),
                model: "shared-model".into(),
                context_window: 50000,
                max_tokens: 2048,
            },
            ModelProfile {
                id: "mB".into(),
                name: "Model B".into(),
                provider_preset: "scnet".into(),
                base_url: "https://one.example/v1".into(),
                model: "other-model".into(),
                context_window: 64000,
                max_tokens: 4096,
            },
            ModelProfile {
                id: "mC".into(),
                name: "Duplicate A on another link".into(),
                provider_preset: "other".into(),
                base_url: "https://two.example/v1".into(),
                model: "shared-model".into(),
                context_window: 50000,
                max_tokens: 2048,
            },
        ];
        assert!(normalize_config(&mut c));
        assert_eq!(c.providers.len(), 1, "same base URL must not create duplicate providers");
        assert_eq!(c.providers[0].models.len(), 2);
        assert_eq!(c.providers[0].models[0].model, "shared-model");
        assert_eq!(c.providers[0].models[1].model, "other-model");
        assert_eq!(c.active_model_id, "mA");
        assert_eq!(c.active_provider_id, c.providers[0].id);
        assert!(validate_config(&c).is_ok());

        // Unknown active model is repaired to the first model.
        let mut c2 = sample_config();
        c2.active_model_id = "missing".into();
        assert!(validate_config(&c2).is_err());
        assert!(normalize_config(&mut c2));
        assert_eq!(c2.active_model_id, c2.providers[0].models[0].id);
        assert!(validate_config(&c2).is_ok());
    }

    #[test]
    fn provider_key_storage_and_legacy_migration() {
        let dir = std::env::temp_dir().join(format!("ling-key-test-{}", uuid::Uuid::new_v4().simple()));
        let _ = fs::create_dir_all(&dir);
        // Simulate old per-model key files.
        fs::create_dir_all(models_secrets_dir(&dir)).unwrap();
        atomic_write(&model_key_path(&dir, "default"), b"legacy-key-123", 0o600).unwrap();
        atomic_write(&model_key_path(&dir, "m-b"), b"other-key-456", 0o600).unwrap();
        let mut c = Config::default();
        c.legacy_models = vec![
            ModelProfile {
                id: "default".into(),
                name: "A".into(),
                provider_preset: "scnet".into(),
                base_url: "https://one.example/v1".into(),
                model: "model-a".into(),
                context_window: 50000,
                max_tokens: 2048,
            },
            ModelProfile {
                id: "m-b".into(),
                name: "B".into(),
                provider_preset: "scnet".into(),
                base_url: "https://one.example/v1".into(),
                model: "model-b".into(),
                context_window: 64000,
                max_tokens: 4096,
            },
        ];
        c.active_model_id = "m-b".into();
        normalize_config(&mut c);
        assert_eq!(c.providers.len(), 1);
        migrate_legacy_provider_keys(&dir, &c);
        assert_eq!(load_provider_key(&dir, &c.providers[0].id).as_deref(), Some("other-key-456"));
        // Clearing provider key does not fall back to old files.
        save_provider_key(&dir, &c.providers[0].id, "").unwrap();
        assert_eq!(load_provider_key(&dir, &c.providers[0].id), None);
        save_provider_key(&dir, &c.providers[0].id, "provider-key").unwrap();
        assert_eq!(load_provider_key(&dir, &c.providers[0].id).as_deref(), Some("provider-key"));
        delete_provider_key(&dir, &c.providers[0].id);
        assert_eq!(load_provider_key(&dir, &c.providers[0].id), None);
        let _ = fs::remove_dir_all(&dir);
    }
}
