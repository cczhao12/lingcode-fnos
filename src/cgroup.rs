use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

const CGROUP_ROOT: &str = "/sys/fs/cgroup";
const BASE_NAME: &str = "lingcode-fnos";

fn base_dir() -> PathBuf {
    Path::new(CGROUP_ROOT).join(BASE_NAME)
}

/// Probe cgroup v2 availability and enable controllers for our base cgroup.
pub fn probe_cgroup() -> Result<(), String> {
    if !Path::new(CGROUP_ROOT).join("cgroup.controllers").exists() {
        return Err("cgroup v2 未挂载（缺少 /sys/fs/cgroup/cgroup.controllers）".into());
    }
    let base = base_dir();
    fs::create_dir_all(&base).map_err(|e| format!("创建 {} 失败：{e}", base.display()))?;
    let subtree = base.join("cgroup.subtree_control");
    let cur = fs::read_to_string(&subtree).unwrap_or_default();
    let mut want = Vec::new();
    if !cur.split_whitespace().any(|c| c == "memory") {
        want.push("+memory");
    }
    if !cur.split_whitespace().any(|c| c == "cpu") {
        want.push("+cpu");
    }
    if !want.is_empty() {
        fs::write(&subtree, want.join(" ")).map_err(|e| {
            format!(
                "写入 {} 失败（无法启用 cpu/memory 控制器）：{e}",
                subtree.display()
            )
        })?;
    }
    let after = fs::read_to_string(&subtree).unwrap_or_default();
    if !after.split_whitespace().any(|c| c == "memory")
        || !after.split_whitespace().any(|c| c == "cpu")
    {
        return Err(format!(
            "cpu/memory 控制器未能启用（当前：{}）",
            after.trim()
        ));
    }
    Ok(())
}

/// Create the per-session cgroup and move `pid` into it.
/// Returns the cgroup directory on success; on failure returns an error message and cleans up.
pub fn setup_session_cgroup(
    session_id: &str,
    pid: u32,
    memory_bytes: u64,
    cpu_quota_us: u64,
) -> Result<PathBuf, String> {
    if !Path::new(CGROUP_ROOT).join("cgroup.controllers").exists() {
        return Err("cgroup v2 未挂载（缺少 /sys/fs/cgroup/cgroup.controllers）".into());
    }
    let base = base_dir();
    fs::create_dir_all(&base).map_err(|e| format!("创建 {} 失败：{e}", base.display()))?;

    // Enable cpu + memory controllers for children of the base cgroup.
    let subtree = base.join("cgroup.subtree_control");
    let cur = fs::read_to_string(&subtree).unwrap_or_default();
    let mut want = Vec::new();
    if !cur.split_whitespace().any(|c| c == "memory") {
        want.push("+memory");
    }
    if !cur.split_whitespace().any(|c| c == "cpu") {
        want.push("+cpu");
    }
    if !want.is_empty() {
        fs::write(&subtree, want.join(" ")).map_err(|e| {
            format!(
                "写入 {} 失败（无法启用 cpu/memory 控制器）：{e}",
                subtree.display()
            )
        })?;
    }

    let safe_id: String = session_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe_id.is_empty() {
        return Err("会话 ID 非法".into());
    }
    let dir = base.join(&safe_id);
    if dir.exists() {
        // Stale leftover from a previous run of the same session id.
        let _ = fs::write(dir.join("cgroup.kill"), "1");
        let _ = fs::remove_dir(&dir);
    }
    fs::create_dir(&dir).map_err(|e| format!("创建 cgroup 目录失败：{e}"))?;

    let res = (|| -> Result<(), String> {
        fs::write(dir.join("memory.max"), memory_bytes.to_string())
            .map_err(|e| format!("写 memory.max 失败：{e}"))?;
        fs::write(dir.join("cpu.max"), format!("{cpu_quota_us} 100000"))
            .map_err(|e| format!("写 cpu.max 失败：{e}"))?;
        fs::write(dir.join("cgroup.procs"), pid.to_string())
            .map_err(|e| format!("写 cgroup.procs 失败：{e}"))?;
        Ok(())
    })();

    match res {
        Ok(()) => Ok(dir),
        Err(e) => {
            cleanup_session_cgroup(&dir);
            Err(e)
        }
    }
}

pub fn cleanup_session_cgroup(dir: &Path) {
    if !dir.exists() {
        return;
    }
    // Kill anything still living in the cgroup, then try to remove the directory.
    let _ = fs::write(dir.join("cgroup.kill"), "1");
    for _ in 0..5 {
        if fs::remove_dir(dir).is_ok() || !dir.exists() {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

pub fn cleanup_all() {
    let base = base_dir();
    if let Ok(rd) = fs::read_dir(&base) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                cleanup_session_cgroup(&p);
            }
        }
    }
    let _ = fs::remove_dir(&base);
}

pub fn memory_bytes(memory_gib: f64) -> u64 {
    (memory_gib * 1024.0 * 1024.0 * 1024.0).round() as u64
}

pub fn cpu_quota(cpu_cores: f64) -> u64 {
    (cpu_cores * 100_000.0).round() as u64
}
