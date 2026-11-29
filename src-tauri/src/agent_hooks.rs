//! One-click hook installer for Claude Code, Codex and Cursor.
//!
//! Merges KuroCat's `--hook` commands into each tool's user-level hooks JSON.
//! KuroCat's own entries are recognized by their command string, so anything the
//! user wrote is never modified, reordered or removed.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    Claude,
    Codex,
    Cursor,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::Claude, Tool::Codex, Tool::Cursor];

    pub fn source_name(self) -> &'static str {
        match self {
            Tool::Claude => "Claude",
            Tool::Codex => "Codex",
            Tool::Cursor => "Cursor",
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Tool::Claude => "Claude Code",
            Tool::Codex => "Codex",
            Tool::Cursor => "Cursor",
        }
    }

    /// (event name, matcher) pairs KuroCat registers for this tool.
    fn events(self) -> &'static [(&'static str, Option<&'static str>)] {
        match self {
            Tool::Claude => &[
                ("UserPromptSubmit", None),
                ("PreToolUse", Some(".*")),
                ("PostToolUse", Some(".*")),
                ("PostToolUseFailure", Some(".*")),
                ("PermissionRequest", None),
                ("Notification", None),
                ("Stop", None),
                ("SessionEnd", None),
            ],
            Tool::Codex => &[
                ("UserPromptSubmit", None),
                ("PreToolUse", Some(".*")),
                ("PostToolUse", Some(".*")),
                ("PermissionRequest", None),
                ("Interrupt", None),
                ("Stop", None),
                ("SessionEnd", None),
            ],
            Tool::Cursor => &[
                ("beforeSubmitPrompt", None),
                ("preToolUse", Some(".*")),
                ("postToolUse", Some(".*")),
                ("postToolUseFailure", Some(".*")),
                ("stop", None),
            ],
        }
    }

    /// Cursor uses flat `{command, matcher}` entries; Claude/Codex use matcher groups.
    fn is_flat(self) -> bool {
        matches!(self, Tool::Cursor)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkState {
    NotInstalled,
    NotConnected,
    Connected,
    NeedsReconnect,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolStatus {
    pub tool: Tool,
    pub state: LinkState,
    pub config_path: String,
    pub error: Option<String>,
}

pub struct HookEnv {
    pub home: PathBuf,
    pub codex_home: Option<PathBuf>,
    pub exe: String,
}

impl HookEnv {
    pub fn current() -> HookEnv {
        let home = std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."));
        let codex_home = std::env::var("CODEX_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "KuroCat Mac".to_string());
        HookEnv { home, codex_home, exe }
    }
}

pub fn hook_command(tool: Tool, exe: &str) -> String {
    format!("\"{}\" --hook --source {}", exe, tool.source_name())
}

fn tool_dir(tool: Tool, env: &HookEnv) -> PathBuf {
    match tool {
        Tool::Claude => env.home.join(".claude"),
        Tool::Codex => env.codex_home.clone().unwrap_or_else(|| env.home.join(".codex")),
        Tool::Cursor => env.home.join(".cursor"),
    }
}

pub fn config_path(tool: Tool, env: &HookEnv) -> PathBuf {
    let file = match tool {
        Tool::Claude => "settings.json",
        Tool::Codex | Tool::Cursor => "hooks.json",
    };
    tool_dir(tool, env).join(file)
}

/// A command is KuroCat's iff it carries `--hook --source <Tool>` and its first
/// quoted token is an executable whose file name starts with `KuroCat`.
fn is_ours(command: &str, tool: Tool) -> bool {
    if !command.contains(&format!("--hook --source {}", tool.source_name())) {
        return false;
    }
    let Some(rest) = command.trim_start().strip_prefix('"') else {
        return false;
    };
    let Some(end) = rest.find('"') else {
        return false;
    };
    Path::new(&rest[..end])
        .file_name()
        .map(|n| n.to_string_lossy().starts_with("KuroCat"))
        .unwrap_or(false)
}

fn display_path(path: &Path, env: &HookEnv) -> String {
    match path.strip_prefix(&env.home) {
        Ok(rel) => format!("~/{}", rel.to_string_lossy()),
        Err(_) => path.to_string_lossy().to_string(),
    }
}

/// Reads the config as a JSON object. Missing or empty file → `{}`.
fn load(path: &Path, env: &HookEnv) -> Result<Map<String, Value>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("Couldn't read {}: {}", display_path(path, env), e)),
    };
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    let bad = || format!("Couldn't read {} (not valid JSON) — not changed", display_path(path, env));
    let Value::Object(root) = serde_json::from_str::<Value>(&raw).map_err(|_| bad())? else {
        return Err(bad());
    };
    match root.get("hooks") {
        None => Ok(root),
        Some(Value::Object(events)) if events.values().all(Value::is_array) => Ok(root),
        Some(_) => Err(format!(
            "Couldn't read {} (\"hooks\" isn't in the expected format) — not changed",
            display_path(path, env)
        )),
    }
}

/// Every KuroCat command currently in the config.
fn our_commands(root: &Map<String, Value>, tool: Tool) -> Vec<String> {
    let mut out = Vec::new();
    let Some(Value::Object(hooks)) = root.get("hooks") else {
        return out;
    };
    for entries in hooks.values().filter_map(Value::as_array) {
        for entry in entries {
            let handlers: Vec<&Value> = if tool.is_flat() {
                vec![entry]
            } else {
                entry.get("hooks").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default()
            };
            for h in handlers {
                if let Some(cmd) = h.get("command").and_then(Value::as_str) {
                    if is_ours(cmd, tool) {
                        out.push(cmd.to_string());
                    }
                }
            }
        }
    }
    out
}

/// Removes KuroCat entries, dropping containers that only held them.
fn strip_ours(root: &mut Map<String, Value>, tool: Tool) {
    let Some(Value::Object(hooks)) = root.get_mut("hooks") else {
        return;
    };
    let had_any = !hooks.is_empty();
    let is_ours_handler =
        |h: &Value| h.get("command").and_then(Value::as_str).map(|c| is_ours(c, tool)).unwrap_or(false);
    let mut emptied = Vec::new();
    for (event, entries) in hooks.iter_mut() {
        let Some(arr) = entries.as_array_mut() else { continue };
        let before = arr.len();
        if tool.is_flat() {
            arr.retain(|e| !is_ours_handler(e));
        } else {
            arr.retain_mut(|group| {
                let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                    return true;
                };
                let n = handlers.len();
                handlers.retain(|h| !is_ours_handler(h));
                !(n > 0 && handlers.is_empty())
            });
        }
        if before > 0 && arr.is_empty() {
            emptied.push(event.clone());
        }
    }
    // shift_remove keeps the order of the user's remaining keys (plain remove swaps).
    for event in emptied {
        hooks.shift_remove(&event);
    }
    if had_any && hooks.is_empty() {
        root.shift_remove("hooks");
    }
}

fn add_ours(root: &mut Map<String, Value>, tool: Tool, exe: &str) {
    let cmd = hook_command(tool, exe);
    if tool.is_flat() && !root.contains_key("version") {
        root.insert("version".into(), json!(1));
    }
    let hooks = root.entry("hooks").or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(hooks) = hooks else { return };
    for (event, matcher) in tool.events() {
        let entry = if tool.is_flat() {
            let mut e = json!({ "command": cmd });
            if let Some(m) = matcher {
                e["matcher"] = json!(m);
            }
            e
        } else {
            let mut g = Map::new();
            if let Some(m) = matcher {
                g.insert("matcher".into(), json!(m));
            }
            g.insert("hooks".into(), json!([{ "type": "command", "command": cmd, "timeout": 3 }]));
            Value::Object(g)
        };
        let list = hooks.entry(event.to_string()).or_insert_with(|| json!([]));
        if let Some(arr) = list.as_array_mut() {
            arr.push(entry);
        }
    }
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Writes `bytes` to a new file with exactly `mode` (not widened by umask defaults).
fn write_with_mode(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let _ = fs::remove_file(path);
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(path)?;
    f.write_all(bytes)?;
    f.set_permissions(fs::Permissions::from_mode(mode))
}

fn write(path: &Path, original: Option<&[u8]>, root: &Map<String, Value>, env: &HookEnv) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let fail = |e: std::io::Error| format!("Couldn't write {}: {}", display_path(path, env), e);
    // Follow a symlinked config (dotfiles managers) so the link itself survives.
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mode = fs::metadata(&target).map(|m| m.permissions().mode() & 0o7777).unwrap_or(0o644);
    if let Some(bytes) = original {
        write_with_mode(&sibling(path, ".kurocat.bak"), bytes, mode).map_err(fail)?;
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(root.clone())).unwrap_or_default();
    text.push('\n');
    let tmp = sibling(&target, ".kurocat.tmp");
    let result = write_with_mode(&tmp, text.as_bytes(), mode).and_then(|_| fs::rename(&tmp, &target));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(fail)
}

fn link_state(root: &Map<String, Value>, tool: Tool, exe: &str) -> LinkState {
    let ours = our_commands(root, tool);
    if ours.is_empty() {
        LinkState::NotConnected
    } else if ours.iter().all(|c| *c == hook_command(tool, exe)) {
        LinkState::Connected
    } else {
        LinkState::NeedsReconnect
    }
}

pub fn status(tool: Tool, env: &HookEnv) -> ToolStatus {
    let path = config_path(tool, env);
    let mut st = ToolStatus {
        tool,
        state: LinkState::NotInstalled,
        config_path: display_path(&path, env),
        error: None,
    };
    if !tool_dir(tool, env).is_dir() {
        return st;
    }
    match load(&path, env) {
        Ok(root) => st.state = link_state(&root, tool, &env.exe),
        Err(e) => {
            st.state = LinkState::NotConnected;
            st.error = Some(e);
        }
    }
    st
}

fn modify(tool: Tool, env: &HookEnv, add: bool) -> Result<ToolStatus, String> {
    let dir = tool_dir(tool, env);
    if !dir.is_dir() {
        if !add {
            return Ok(status(tool, env));
        }
        return Err(format!(
            "{} isn't installed (no {} folder)",
            tool.display_name(),
            display_path(&dir, env)
        ));
    }
    let path = config_path(tool, env);
    let original = fs::read(&path).ok();
    if original.is_none() && !add {
        return Ok(status(tool, env));
    }
    let mut root = load(&path, env)?;
    strip_ours(&mut root, tool);
    if add {
        add_ours(&mut root, tool, &env.exe);
    }
    write(&path, original.as_deref(), &root, env)?;
    Ok(status(tool, env))
}

/// A "task finished" payload in the tool's own hook format, used by the menu's Test button.
pub fn test_payload(tool: Tool) -> Value {
    match tool {
        Tool::Claude | Tool::Codex => json!({ "hook_event_name": "Stop", "session_id": "kurocat-test" }),
        Tool::Cursor => json!({ "hook_event_name": "stop", "status": "completed" }),
    }
}

pub fn connect(tool: Tool, env: &HookEnv) -> Result<ToolStatus, String> {
    modify(tool, env, true)
}

pub fn disconnect(tool: Tool, env: &HookEnv) -> Result<ToolStatus, String> {
    modify(tool, env, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::fs;
    use std::path::PathBuf;

    const EXE: &str = "/Applications/KuroCat Mac.app/Contents/MacOS/KuroCat Mac";

    fn tmp_home(name: &str, dirs: &[&str]) -> PathBuf {
        let home = std::env::temp_dir().join(format!("kurocat-hooks-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        for d in dirs {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        home
    }

    fn env(home: &PathBuf, exe: &str) -> HookEnv {
        HookEnv { home: home.clone(), codex_home: None, exe: exe.to_string() }
    }

    fn read_json(p: &PathBuf) -> Value {
        serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn test_payload_is_done_event() {
        for tool in Tool::ALL {
            let ev = crate::mcp::parse_hook_payload(&test_payload(tool), Some(tool.source_name()), None, None)
                .unwrap_or_else(|| panic!("{:?} payload not parsed", tool));
            assert_eq!(ev.status.as_deref(), Some("done"), "{:?}", tool);
        }
    }

    #[test]
    fn writes_through_symlinked_config() {
        let home = tmp_home("symlink", &[".claude", "dotfiles"]);
        let target = home.join("dotfiles/settings.json");
        fs::write(&target, "{\"model\":\"opus\"}").unwrap();
        let link = home.join(".claude/settings.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        connect(Tool::Claude, &env(&home, EXE)).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert!(fs::read_to_string(&target).unwrap().contains("--hook --source Claude"));
    }

    #[test]
    fn preserves_file_mode_on_file_and_backup() {
        use std::os::unix::fs::PermissionsExt;
        let home = tmp_home("mode", &[".claude"]);
        let path = home.join(".claude/settings.json");
        fs::write(&path, "{\"env\":{\"TOKEN\":\"x\"}}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        connect(Tool::Claude, &env(&home, EXE)).unwrap();
        let mode = |p: &PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&home.join(".claude/settings.json.kurocat.bak")), 0o600);
    }

    #[test]
    fn disconnect_keeps_user_key_order() {
        let home = tmp_home("order", &[".claude"]);
        let path = home.join(".claude/settings.json");
        fs::write(&path, "{\"model\":\"opus\"}").unwrap();
        let e = env(&home, EXE);
        connect(Tool::Claude, &e).unwrap();
        let mut v = read_json(&path);
        v["theme"] = json!("dark");
        v["zz"] = json!(1);
        fs::write(&path, v.to_string()).unwrap();
        disconnect(Tool::Claude, &e).unwrap();
        let keys: Vec<String> = read_json(&path).as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["model", "theme", "zz"]);
    }

    #[test]
    fn non_array_event_is_left_untouched() {
        let home = tmp_home("nonarray", &[".claude"]);
        let path = home.join(".claude/settings.json");
        let bad = "{\"hooks\":{\"Stop\":{}}}";
        fs::write(&path, bad).unwrap();
        let err = connect(Tool::Claude, &env(&home, EXE)).unwrap_err();
        assert!(err.contains("settings.json"), "{}", err);
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }

    #[test]
    fn tool_failure_does_not_meow() {
        let ev = crate::mcp::parse_hook_payload(
            &json!({"hook_event_name":"PostToolUseFailure","tool_name":"Bash"}),
            Some("Claude"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(ev.status.as_deref(), Some("error"));
        assert_eq!(ev.sound, Some(false));
    }

    #[test]
    fn hook_command_quotes_exe() {
        assert_eq!(
            hook_command(Tool::Claude, EXE),
            "\"/Applications/KuroCat Mac.app/Contents/MacOS/KuroCat Mac\" --hook --source Claude"
        );
    }

    #[test]
    fn not_installed_when_dir_missing() {
        let home = tmp_home("notinst", &[]);
        let e = env(&home, EXE);
        assert_eq!(status(Tool::Cursor, &e).state, LinkState::NotInstalled);
        assert!(connect(Tool::Cursor, &e).is_err());
    }

    #[test]
    fn connect_creates_missing_file() {
        let home = tmp_home("create", &[".claude"]);
        let e = env(&home, EXE);
        let st = connect(Tool::Claude, &e).unwrap();
        assert_eq!(st.state, LinkState::Connected);
        let v = read_json(&home.join(".claude/settings.json"));
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], json!(hook_command(Tool::Claude, EXE)));
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["timeout"], json!(3));
        assert!(v["hooks"]["Notification"].is_array());
        assert_eq!(status(Tool::Claude, &e).state, LinkState::Connected);
    }

    #[test]
    fn preserves_user_hooks_on_same_event() {
        let home = tmp_home("preserve", &[".claude"]);
        let path = home.join(".claude/settings.json");
        let original = json!({"model":"opus","hooks":{"Stop":[{"hooks":[{"type":"command","command":"say done"}]}]}});
        fs::write(&path, serde_json::to_string_pretty(&original).unwrap()).unwrap();
        let e = env(&home, EXE);
        connect(Tool::Claude, &e).unwrap();
        let v = read_json(&path);
        assert_eq!(v.as_object().unwrap().keys().next().unwrap(), "model");
        assert_eq!(v["hooks"]["Stop"][0], original["hooks"]["Stop"][0]);
        assert_eq!(v["hooks"]["Stop"][1]["hooks"][0]["command"], json!(hook_command(Tool::Claude, EXE)));
        disconnect(Tool::Claude, &e).unwrap();
        assert_eq!(read_json(&path), original);
    }

    #[test]
    fn connect_is_idempotent() {
        let home = tmp_home("idem", &[".claude"]);
        let e = env(&home, EXE);
        connect(Tool::Claude, &e).unwrap();
        connect(Tool::Claude, &e).unwrap();
        let v = read_json(&home.join(".claude/settings.json"));
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn stale_exe_path_needs_reconnect_and_reconnect_replaces() {
        let home = tmp_home("stale", &[".claude"]);
        connect(Tool::Claude, &env(&home, EXE)).unwrap();
        let old = env(&home, "/Old/KuroCat.app/Contents/MacOS/KuroCat");
        assert_eq!(status(Tool::Claude, &old).state, LinkState::NeedsReconnect);
        connect(Tool::Claude, &old).unwrap();
        let v = read_json(&home.join(".claude/settings.json"));
        let stop = v["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1);
        assert_eq!(stop[0]["hooks"][0]["command"], json!(hook_command(Tool::Claude, &old.exe)));
        assert!(!v.to_string().contains("KuroCat Mac.app"));
    }

    #[test]
    fn recognizes_ours_with_spaces_in_path() {
        let home = tmp_home("spaces", &[".claude"]);
        let path = home.join(".claude/settings.json");
        let other = "\"/usr/local/bin/other\" --hook --source Claude";
        fs::write(
            &path,
            json!({"hooks":{"Stop":[
                {"hooks":[{"type":"command","command":other}]},
                {"hooks":[{"type":"command","command":hook_command(Tool::Claude, EXE)}]}
            ]}})
            .to_string(),
        )
        .unwrap();
        disconnect(Tool::Claude, &env(&home, EXE)).unwrap();
        let v = read_json(&path);
        let stop = v["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1);
        assert_eq!(stop[0]["hooks"][0]["command"], json!(other));
    }

    #[test]
    fn empty_file_is_treated_as_empty_object() {
        let home = tmp_home("empty", &[".claude"]);
        fs::write(home.join(".claude/settings.json"), "").unwrap();
        assert!(connect(Tool::Claude, &env(&home, EXE)).is_ok());
    }

    #[test]
    fn invalid_json_is_left_untouched() {
        for (i, bad) in ["{ nope", "{\"hooks\": []}"].iter().enumerate() {
            let home = tmp_home(&format!("invalid{}", i), &[".claude"]);
            let path = home.join(".claude/settings.json");
            fs::write(&path, bad).unwrap();
            let err = connect(Tool::Claude, &env(&home, EXE)).unwrap_err();
            assert!(err.contains("settings.json"), "{}", err);
            assert_eq!(fs::read_to_string(&path).unwrap(), *bad);
            assert!(!home.join(".claude/settings.json.kurocat.bak").exists());
        }
    }

    #[test]
    fn writes_backup_before_change() {
        let home = tmp_home("backup", &[".claude"]);
        let path = home.join(".claude/settings.json");
        fs::write(&path, "{\"model\":\"opus\"}").unwrap();
        connect(Tool::Claude, &env(&home, EXE)).unwrap();
        assert_eq!(
            fs::read_to_string(home.join(".claude/settings.json.kurocat.bak")).unwrap(),
            "{\"model\":\"opus\"}"
        );
    }

    #[test]
    fn codex_uses_codex_home_and_skips_config_toml() {
        let home = tmp_home("codex", &["custom"]);
        let toml = home.join("custom/config.toml");
        fs::write(&toml, "model = \"o3\"\n").unwrap();
        let e = HookEnv { home: home.clone(), codex_home: Some(home.join("custom")), exe: EXE.to_string() };
        assert_eq!(status(Tool::Codex, &e).state, LinkState::NotConnected);
        connect(Tool::Codex, &e).unwrap();
        let v = read_json(&home.join("custom/hooks.json"));
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], json!(hook_command(Tool::Codex, EXE)));
        assert!(v["hooks"]["PermissionRequest"].is_array());
        assert!(v["hooks"].get("PostToolUseFailure").is_none());
        assert_eq!(fs::read_to_string(&toml).unwrap(), "model = \"o3\"\n");
    }

    #[test]
    fn cursor_flat_format() {
        let home = tmp_home("cursor", &[".cursor"]);
        let e = env(&home, EXE);
        connect(Tool::Cursor, &e).unwrap();
        let path = home.join(".cursor/hooks.json");
        let v = read_json(&path);
        assert_eq!(v["version"], json!(1));
        assert_eq!(v["hooks"]["stop"][0]["command"], json!(hook_command(Tool::Cursor, EXE)));
        assert_eq!(v["hooks"]["preToolUse"][0]["matcher"], json!(".*"));
        assert_eq!(status(Tool::Cursor, &e).state, LinkState::Connected);

        fs::write(&path, "{\"version\":2}").unwrap();
        connect(Tool::Cursor, &e).unwrap();
        assert_eq!(read_json(&path)["version"], json!(2));
    }
}
