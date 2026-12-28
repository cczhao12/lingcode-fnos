use crate::audit::now_ms;
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub const MAX_FILE_BYTES: usize = 50 * 1024 * 1024;
pub const MAX_UPLOAD_BODY_BYTES: usize = 72 * 1024 * 1024;
pub const MAX_FILES_PER_PROMPT: usize = 8;
pub const MAX_SESSION_FILES: usize = 200;
pub const MAX_SESSION_BYTES: u64 = 500 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub category: String,
    pub preview: bool,
    /// Stored filename inside the session upload directory (`<id>__<safe-name>`).
    #[serde(default)]
    pub stored: String,
    #[serde(default)]
    pub created_at: u64,
}

struct Classified {
    category: &'static str,
    mime: &'static str,
    preview: bool,
}

fn classify_known(ext: &str, lower_name: &str) -> Option<Classified> {
    let c = |category, mime, preview| Some(Classified { category, mime, preview });
    match ext {
        // documents
        "pdf" => c("document", "application/pdf", false),
        "doc" => c("document", "application/msword", false),
        "docx" => c("document", "application/vnd.openxmlformats-officedocument.wordprocessingml.document", false),
        "odt" => c("document", "application/vnd.oasis.opendocument.text", false),
        "rtf" => c("document", "application/rtf", false),
        "epub" => c("document", "application/epub+zip", false),
        "mobi" => c("document", "application/x-mobipocket-ebook", false),
        // spreadsheets
        "xls" => c("spreadsheet", "application/vnd.ms-excel", false),
        "xlsx" => c("spreadsheet", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", false),
        "ods" => c("spreadsheet", "application/vnd.oasis.opendocument.spreadsheet", false),
        "csv" => c("spreadsheet", "text/csv", true),
        "tsv" => c("spreadsheet", "text/tab-separated-values", true),
        // presentations
        "ppt" => c("presentation", "application/vnd.ms-powerpoint", false),
        "pptx" => c("presentation", "application/vnd.openxmlformats-officedocument.presentationml.presentation", false),
        "odp" => c("presentation", "application/vnd.oasis.opendocument.presentation", false),
        // plain text
        "txt" | "log" | "ini" | "cfg" | "conf" | "env" | "srt" | "vtt" | "lrc" | "nfo"
        | "properties" => c("text", "text/plain", true),
        "md" | "markdown" => c("text", "text/markdown", true),
        "rst" => c("text", "text/x-rst", true),
        // code / structured text
        "json" | "jsonl" | "ndjson" | "geojson" => c("code", "application/json", true),
        "xml" | "plist" | "xaml" => c("code", "application/xml", true),
        "yaml" | "yml" => c("code", "application/yaml", true),
        "toml" => c("code", "application/toml", true),
        "html" | "htm" | "xhtml" => c("code", "text/html", true),
        "css" | "scss" | "sass" | "less" => c("code", "text/css", true),
        "js" | "mjs" | "cjs" | "jsx" => c("code", "text/javascript", true),
        "ts" | "tsx" | "mts" | "cts" => c("code", "text/typescript", true),
        "vue" | "svelte" => c("code", "text/plain", true),
        "py" | "pyi" | "pyw" => c("code", "text/x-python", true),
        "ipynb" => c("code", "application/json", true),
        "rb" | "erb" => c("code", "text/x-ruby", true),
        "php" => c("code", "text/x-php", true),
        "java" | "kt" | "kts" | "scala" | "groovy" | "gradle" => c("code", "text/plain", true),
        "go" => c("code", "text/x-go", true),
        "rs" => c("code", "text/x-rust", true),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => c("code", "text/x-c", true),
        "cs" => c("code", "text/x-csharp", true),
        "swift" => c("code", "text/x-swift", true),
        "m" | "mm" => c("code", "text/plain", true),
        "sh" | "bash" | "zsh" | "fish" => c("code", "text/x-shellscript", true),
        "ps1" | "bat" | "cmd" => c("code", "text/plain", true),
        "sql" => c("code", "application/sql", true),
        "graphql" | "gql" | "proto" => c("code", "text/plain", true),
        "lua" | "r" | "dart" | "ex" | "exs" | "erl" | "hrl" | "clj" | "cljs" | "hs" | "ml"
        | "mli" | "fs" | "fsx" | "pl" | "pm" | "vb" | "asm" | "s" | "sol" | "zig" | "nim"
        | "v" | "sv" | "vhd" | "vhdl" | "patch" | "diff" | "mk" | "cmake" | "tex" | "bib" => {
            c("code", "text/plain", true)
        }
        // audio
        "mp3" => c("audio", "audio/mpeg", false),
        "wav" => c("audio", "audio/wav", false),
        "flac" => c("audio", "audio/flac", false),
        "aac" => c("audio", "audio/aac", false),
        "ogg" | "oga" => c("audio", "audio/ogg", false),
        "m4a" => c("audio", "audio/mp4", false),
        "opus" => c("audio", "audio/opus", false),
        "wma" => c("audio", "audio/x-ms-wma", false),
        "mid" | "midi" => c("audio", "audio/midi", false),
        "amr" => c("audio", "audio/amr", false),
        "aiff" | "aif" => c("audio", "audio/aiff", false),
        // video
        "mp4" => c("video", "video/mp4", false),
        "m4v" => c("video", "video/x-m4v", false),
        "mov" => c("video", "video/quicktime", false),
        "webm" => c("video", "video/webm", false),
        "mkv" => c("video", "video/x-matroska", false),
        "avi" => c("video", "video/x-msvideo", false),
        "flv" => c("video", "video/x-flv", false),
        "wmv" => c("video", "video/x-ms-wmv", false),
        "mpg" | "mpeg" => c("video", "video/mpeg", false),
        "3gp" => c("video", "video/3gpp", false),
        "ogv" => c("video", "video/ogg", false),
        "rmvb" => c("video", "video/vnd.rn-realvideo", false),
        // archives
        "zip" => c("archive", "application/zip", false),
        "tar" => c("archive", "application/x-tar", false),
        "gz" | "tgz" => c("archive", "application/gzip", false),
        "bz2" | "tbz2" => c("archive", "application/x-bzip2", false),
        "xz" | "txz" => c("archive", "application/x-xz", false),
        "7z" => c("archive", "application/x-7z-compressed", false),
        "rar" => c("archive", "application/vnd.rar", false),
        "zst" => c("archive", "application/zstd", false),
        "lz4" => c("archive", "application/x-lz4", false),
        // images (web-decodable images normally use the inline image pipeline; these are attachment-only)
        "png" => c("image", "image/png", false),
        "jpg" | "jpeg" => c("image", "image/jpeg", false),
        "webp" => c("image", "image/webp", false),
        "gif" => c("image", "image/gif", false),
        "bmp" => c("image", "image/bmp", false),
        "svg" => c("image", "image/svg+xml", false),
        "avif" => c("image", "image/avif", false),
        "ico" => c("image", "image/x-icon", false),
        "tif" | "tiff" => c("image", "image/tiff", false),
        "heic" | "heif" => c("image", "image/heic", false),
        "psd" => c("image", "image/vnd.adobe.photoshop", false),
        _ => {
            match lower_name {
                "makefile" | "dockerfile" | "cmakelists.txt" | "jenkinsfile" | "vagrantfile"
                | "procfile" | "gemfile" | "rakefile" | ".gitignore" | ".dockerignore"
                | ".editorconfig" | ".gitattributes" | ".npmrc" | ".prettierrc" | ".eslintrc"
                | ".env" | "gitignore" | "dockerignore" | "editorconfig" | "gitattributes"
                | "npmrc" | "prettierrc" | "eslintrc" => c("code", "text/plain", true),
                _ => None,
            }
        }
    }
}

/// Blocked executable / installer / shortcut containers. Scripts (.sh/.py/.js/...) are plain
/// text and allowed as code; binary executables are rejected on extension and magic bytes.
fn blocked_ext(ext: &str) -> bool {
    matches!(
        ext,
        "exe" | "dll" | "msi" | "msp" | "com" | "scr" | "cpl" | "sys" | "drv" | "lnk" | "reg"
            | "vbs" | "vbe" | "wsf" | "wsh" | "hta" | "so" | "dylib"
    )
}

fn looks_executable(data: &[u8]) -> bool {
    if data.len() >= 2 && data[0] == b'M' && data[1] == b'Z' {
        return true;
    }
    if data.len() >= 4 && data[..4] == [0x7f, b'E', b'L', b'F'] {
        return true;
    }
    if data.len() >= 4 {
        let m = &data[..4];
        // Mach-O 32/64 (both endiannesses) and universal binary.
        if m == [0xfe, 0xed, 0xfa, 0xce]
            || m == [0xfe, 0xed, 0xfa, 0xcf]
            || m == [0xce, 0xfa, 0xed, 0xfe]
            || m == [0xcf, 0xfa, 0xed, 0xfe]
            || m == [0xca, 0xfe, 0xba, 0xbe]
        {
            return true;
        }
    }
    false
}

pub fn sanitize_filename(raw: &str) -> String {
    let base = raw
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or("")
        .trim();
    let mut cleaned = String::new();
    for ch in base.chars() {
        if ch == '\t' || ch == '\n' || ch == '\r' {
            cleaned.push(' ');
        } else if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    let mut name = cleaned.trim().trim_start_matches('.').trim().to_string();
    if name.is_empty() {
        return "file".into();
    }
    if name.chars().count() > 96 {
        let ext = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.chars().take(16).collect::<String>()))
            .unwrap_or_default();
        let ext_len = if ext.len() <= 17 { ext.chars().count() } else { 0 };
        let ext = if ext_len > 0 { ext } else { String::new() };
        let stem_len = 96usize.saturating_sub(ext_len).max(24);
        let stem: String = name.chars().take(stem_len).collect();
        name = format!("{}{}", stem, ext);
    }
    name
}

fn file_ext(lower_name: &str) -> &str {
    match lower_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 16 => ext,
        _ => "",
    }
}

/// Classify a filename into (category, mime, previewable). Rejects blocked executable types.
pub fn classify_name(raw_name: &str) -> Result<(String, String, bool), String> {
    let lower = raw_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Err("文件名不能为空".into());
    }
    let ext = file_ext(&lower);
    if blocked_ext(ext) {
        return Err(format!(
            "不支持的可执行文件类型（.{}）：出于安全考虑无法上传",
            ext
        ));
    }
    match classify_known(ext, &lower) {
        Some(c) => Ok((c.category.to_string(), c.mime.to_string(), c.preview)),
        None => Ok(("other".to_string(), "application/octet-stream".to_string(), false)),
    }
}

/// Lenient standard Base64 decoder (accepts whitespace/newlines, ignores `=` padding).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len() / 4 * 3 + 3);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    let mut saw_pad = false;
    for &b in bytes {
        if b == b'\r' || b == b'\n' || b == b' ' || b == b'\t' {
            continue;
        }
        if b == b'=' {
            saw_pad = true;
            continue;
        }
        if saw_pad {
            return Err("文件内容不是有效的 Base64 编码".into());
        }
        let v: u32 = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a') as u32 + 26,
            b'0'..=b'9' => (b - b'0') as u32 + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("文件内容不是有效的 Base64 编码".into()),
        };
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
            buf &= (1u32 << bits) - 1;
        }
    }
    // A single leftover 6-bit group cannot form a byte -> malformed input.
    if bits >= 6 {
        return Err("文件内容不是有效的 Base64 编码".into());
    }
    Ok(out)
}

pub fn validate_session_id(sid: &str) -> Result<(), String> {
    if sid.is_empty()
        || sid.len() > 64
        || !sid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("会话 ID 非法".into());
    }
    Ok(())
}

fn validate_aid(aid: &str) -> bool {
    (4..=48).contains(&aid.len())
        && aid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn uploads_root(var: &Path) -> PathBuf {
    var.join("uploads")
}

pub fn session_upload_dir(var: &Path, sid: &str) -> Result<PathBuf, String> {
    validate_session_id(sid)?;
    Ok(uploads_root(var).join(sid))
}

fn meta_path(var: &Path, sid: &str, aid: &str) -> Result<PathBuf, String> {
    Ok(session_upload_dir(var, sid)?.join(format!("{aid}.meta.json")))
}

fn set_mode(path: &Path, mode: u32) {
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

fn session_usage(dir: &Path) -> (usize, u64) {
    let mut count = 0usize;
    let mut total = 0u64;
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.ends_with(".meta.json"))
                .unwrap_or(false)
            {
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Ok(m) = serde_json::from_str::<AttachmentMeta>(&raw) {
                        count += 1;
                        total = total.saturating_add(m.size);
                    }
                }
            }
        }
    }
    (count, total)
}

/// Persist an uploaded file under `<var>/uploads/<session>/<id>__<safe-name>` plus a
/// `.meta.json` sidecar (both 0600, directory 0700). Returns metadata for the response.
pub fn create_upload(
    var: &Path,
    sid: &str,
    raw_name: &str,
    data: Vec<u8>,
) -> Result<AttachmentMeta, String> {
    let dir = session_upload_dir(var, sid)?;
    if raw_name.chars().count() > 400 {
        return Err("文件名过长（上限 400 字符）".into());
    }
    if data.is_empty() {
        return Err("文件内容为空，无法上传".into());
    }
    if data.len() > MAX_FILE_BYTES {
        return Err(format!(
            "文件超过大小上限（{} MB）",
            MAX_FILE_BYTES / 1024 / 1024
        ));
    }
    let name = sanitize_filename(raw_name);
    let (category, mime, preview) = classify_name(&name)?;
    if looks_executable(&data) {
        return Err("检测到可执行程序文件内容，出于安全考虑不支持上传".into());
    }
    fs::create_dir_all(&dir).map_err(|e| format!("创建附件目录失败：{e}"))?;
    set_mode(&dir, 0o700);
    let (count, total) = session_usage(&dir);
    if count >= MAX_SESSION_FILES {
        return Err(format!(
            "当前会话附件数量已达上限（{} 个），请删除会话后重试",
            MAX_SESSION_FILES
        ));
    }
    if total.saturating_add(data.len() as u64) > MAX_SESSION_BYTES {
        return Err(format!(
            "当前会话附件总大小已达上限（{} MB），请删除会话后重试",
            MAX_SESSION_BYTES / 1024 / 1024
        ));
    }
    let aid = format!("a{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let stored = format!("{aid}__{name}");
    let file_path = dir.join(&stored);
    fs::write(&file_path, &data).map_err(|e| format!("保存附件失败：{e}"))?;
    set_mode(&file_path, 0o600);
    let meta = AttachmentMeta {
        id: aid.clone(),
        name,
        mime,
        size: data.len() as u64,
        category,
        preview,
        stored: stored.clone(),
        created_at: now_ms(),
    };
    let mp = meta_path(var, sid, &aid)?;
    let raw = serde_json::to_vec_pretty(&meta).map_err(|e| e.to_string())?;
    if let Err(e) = fs::write(&mp, &raw) {
        let _ = fs::remove_file(&file_path);
        return Err(format!("保存附件元数据失败：{e}"));
    }
    set_mode(&mp, 0o600);
    Ok(meta)
}

pub fn get_meta(var: &Path, sid: &str, aid: &str) -> Option<AttachmentMeta> {
    if !validate_aid(aid) {
        return None;
    }
    let p = meta_path(var, sid, aid).ok()?;
    let raw = fs::read_to_string(p).ok()?;
    let meta: AttachmentMeta = serde_json::from_str(&raw).ok()?;
    if meta.id != aid {
        return None;
    }
    Some(meta)
}

/// Resolve metadata + absolute path of a stored attachment, refusing any path escape.
pub fn read_file(var: &Path, sid: &str, aid: &str) -> Option<(AttachmentMeta, PathBuf)> {
    let meta = get_meta(var, sid, aid)?;
    if meta.stored.contains('/') || meta.stored.contains('\\') || meta.stored.contains("..") {
        return None;
    }
    if !meta.stored.starts_with(&format!("{aid}__")) {
        return None;
    }
    let dir = session_upload_dir(var, sid).ok()?;
    let p = dir.join(&meta.stored);
    if !p.is_file() {
        return None;
    }
    Some((meta, p))
}

pub fn delete_upload(var: &Path, sid: &str, aid: &str) -> Result<bool, String> {
    if !validate_aid(aid) {
        return Err("附件 ID 非法".into());
    }
    let dir = session_upload_dir(var, sid)?;
    let mut removed = false;
    if let Some((_meta, p)) = read_file(var, sid, aid) {
        if fs::remove_file(&p).is_ok() {
            removed = true;
        }
    }
    let mp = dir.join(format!("{aid}.meta.json"));
    if mp.exists() {
        let _ = fs::remove_file(&mp);
        removed = true;
    }
    Ok(removed)
}

pub fn remove_session_dir(var: &Path, sid: &str) {
    if let Ok(dir) = session_upload_dir(var, sid) {
        if dir.is_dir() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Resolve attachment ids sent with a prompt into verified metadata + paths.
pub fn resolve_for_prompt(
    var: &Path,
    sid: &str,
    ids: &[String],
) -> Result<Vec<(AttachmentMeta, PathBuf)>, String> {
    if ids.len() > MAX_FILES_PER_PROMPT {
        return Err(format!("一次最多附加 {MAX_FILES_PER_PROMPT} 个文件"));
    }
    let mut out = Vec::with_capacity(ids.len());
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some((meta, path)) = read_file(var, sid, id) else {
            return Err(format!("附件不存在或已失效：{id}，请重新添加"));
        };
        out.push((meta, path));
    }
    Ok(out)
}

/// Build the text block appended to the user prompt so Ling knows which files were attached
/// and where they live. JSON-per-line format is also parsed by the web UI to render cards.
pub fn build_prompt_block(items: &[(AttachmentMeta, PathBuf)]) -> String {
    let mut out = String::from(
        "\n\n[附件清单] 用户随消息上传了以下附件文件（已保存在服务器，请按需使用工具读取或处理）：\n",
    );
    for (m, p) in items {
        let line = serde_json::json!({
            "id": m.id,
            "name": m.name,
            "mime": m.mime,
            "size": m.size,
            "category": m.category,
            "preview": m.preview,
            "path": p.to_string_lossy(),
        });
        out.push_str(&line.to_string());
        out.push('\n');
    }
    out.push_str("[/附件清单]");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes_and_rejects_invalid() {
        assert_eq!(decode_base64("SGVsbG8=").unwrap(), b"Hello");
        assert_eq!(decode_base64("AAEC").unwrap(), vec![0u8, 1, 2]);
        assert_eq!(decode_base64("SGVs\nbG8=").unwrap(), b"Hello");
        assert!(decode_base64("@@@").is_err());
        assert!(decode_base64("A").is_err());
        assert!(decode_base64("AA=A").is_err());
    }

    #[test]
    fn classification_covers_common_formats() {
        let c = |n: &str| classify_name(n).unwrap();
        assert_eq!(c("report.pdf"), ("document".into(), "application/pdf".into(), false));
        assert_eq!(c("sheet.XLSX").0, "spreadsheet");
        assert_eq!(c("deck.pptx").0, "presentation");
        assert_eq!(c("notes.md"), ("text".into(), "text/markdown".into(), true));
        assert_eq!(c("main.rs"), ("code".into(), "text/x-rust".into(), true));
        assert_eq!(c("data.csv").2, true);
        assert_eq!(c("photo.heic").0, "image");
        assert_eq!(c("song.mp3").0, "audio");
        assert_eq!(c("clip.mp4").0, "video");
        assert_eq!(c("bundle.tar.gz").0, "archive");
        assert_eq!(c("Makefile").2, true);
        assert_eq!(c("unknown.xyz").0, "other");
        assert!(classify_name("malware.exe").is_err());
        assert!(classify_name("library.dll").is_err());
    }

    #[test]
    fn filename_sanitization_blocks_traversal() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("C:\\Users\\a\\b.txt"), "b.txt");
        assert_eq!(sanitize_filename(".."), "file");
        assert_eq!(sanitize_filename("a\u{0000}b\nc.txt"), "a_b c.txt");
        let long = format!("{}.txt", "x".repeat(200));
        let s = sanitize_filename(&long);
        assert!(s.chars().count() <= 96 && s.ends_with(".txt"));
    }

    #[test]
    fn executable_magic_is_detected() {
        assert!(looks_executable(b"MZ\x90\x00rest"));
        assert!(looks_executable(b"\x7fELF\x02\x01"));
        assert!(!looks_executable(b"hello world"));
        assert!(!looks_executable(b"PK\x03\x04zip"));
    }

    #[test]
    fn upload_roundtrip_read_write_delete() {
        let dir = std::env::temp_dir().join(format!("ling-att-test-{}", uuid::Uuid::new_v4().simple()));
        let _ = fs::create_dir_all(&dir);
        let sid = "sess-1";
        let meta = create_upload(&dir, sid, "测试 报告.md", b"# hello\n".to_vec()).unwrap();
        assert_eq!(meta.category, "text");
        assert!(meta.preview);
        let (m2, path) = read_file(&dir, sid, &meta.id).unwrap();
        assert_eq!(m2.name, "测试 报告.md");
        assert!(path.to_string_lossy().contains(&meta.id));
        let block = build_prompt_block(&[(m2.clone(), path.clone())]);
        assert!(block.contains("[附件清单]") && block.contains("[/附件清单]"));
        assert!(block.contains(&meta.id) && block.contains("测试 报告.md"));
        let perms = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(perms, 0o600);
        // executable content disguised as .txt is rejected
        assert!(create_upload(&dir, sid, "evil.txt", b"MZ\x90\x00payload".to_vec()).is_err());
        assert!(create_upload(&dir, sid, "empty.txt", Vec::new()).is_err());
        assert!(resolve_for_prompt(&dir, sid, &["missing-id".into()]).is_err());
        let ids = vec![meta.id.clone()];
        assert_eq!(resolve_for_prompt(&dir, sid, &ids).unwrap().len(), 1);
        assert!(delete_upload(&dir, sid, &meta.id).unwrap());
        assert!(read_file(&dir, sid, &meta.id).is_none());
        remove_session_dir(&dir, sid);
        assert!(!session_upload_dir(&dir, sid).unwrap().exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
