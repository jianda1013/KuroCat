# One-click AI Tool Connect — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let a user connect Claude Code, Codex or Cursor to KuroCat with one click in the menu, and have the cat meow when work is done or needs input.

**Architecture:** A new Rust module `agent_hooks.rs` reads/merges/writes each tool's user-level hooks JSON, identifying KuroCat's own entries by their command string. Four Tauri commands expose status/connect/disconnect/test to the side menu (`menu.html` + `src/menuMain.ts`). `src/audio.ts::playAgentNotice` is rewritten to synthesize meows.

**Tech Stack:** Rust (Tauri 2, serde_json with `preserve_order`), TypeScript (Vite), Web Audio.

**Spec:** `docs/superpowers/specs/2026-11-29-agent-hook-connect-design.md`

## Global Constraints

- macOS only; exe path from `std::env::current_exe()`; may contain spaces ("KuroCat Mac") — always double-quoted in commands.
- Hook command format, exactly: `"<exe>" --hook --source <Claude|Codex|Cursor>`.
- Never modify or reorder entries that aren't KuroCat's. Unparseable file → no write, error returned.
- Backup to `<file>.kurocat.bak` (overwrite) before every write; write via temp file + rename.
- Claude/Codex handler shape: `{ "type": "command", "command": <cmd>, "timeout": 3 }`, appended as its own matcher group.
- Codex: never touch `config.toml`. Use `$CODEX_HOME/hooks.json` if `CODEX_HOME` is set, else `~/.codex/hooks.json`.
- Hooks reach the cat only when `settings.mcpEnabled` is true; Connect and Test must turn it on.
- UI copy is English, via `locales/en-US.json` keys.

## Review Focus

1. User already has their own hook on the same event (e.g. a `Stop` notifier) → it stays byte-identical in value and position; ours is added beside it. (Task 1 test `preserves_user_hooks_on_same_event`)
2. Config file is empty (0 bytes) → treated as `{}`; file is invalid JSON or `hooks` isn't an object → untouched, error mentions the path. (Task 1 tests `empty_file_is_treated_as_empty_object`, `invalid_json_is_left_untouched`)
3. App was moved/renamed after connecting → status is `needsReconnect`; Connect replaces the old entries instead of duplicating. (Task 1 test `stale_exe_path_needs_reconnect_and_reconnect_replaces`)
4. Exe path with spaces and a `KuroCat Mac` bundle name → still recognized as ours. (Task 1 test `recognizes_ours_with_spaces_in_path`)
5. Clicking Connect twice → no duplicate entries. (Task 1 test `connect_is_idempotent`)

---

### Task 1: `agent_hooks` core (merge, status, connect, disconnect)

**Files:**
- Create: `src-tauri/src/agent_hooks.rs` (logic + `#[cfg(test)] mod tests`)
- Modify: `src-tauri/src/lib.rs` (add `mod agent_hooks;` beside other `mod` lines near line 3-18)
- Modify: `src-tauri/Cargo.toml:27` → `serde_json = { version = "1", features = ["preserve_order"] }`

**Interfaces:**
- Produces:
  ```rust
  #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
  #[serde(rename_all = "lowercase")]
  pub enum Tool { Claude, Codex, Cursor }
  impl Tool { pub const ALL: [Tool; 3]; pub fn source_name(self) -> &'static str /* "Claude"|"Codex"|"Cursor" */ }

  #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
  #[serde(rename_all = "camelCase")]
  pub enum LinkState { NotInstalled, NotConnected, Connected, NeedsReconnect }

  #[derive(Clone, Debug, Serialize)]
  #[serde(rename_all = "camelCase")]
  pub struct ToolStatus { pub tool: Tool, pub state: LinkState, pub config_path: String, pub error: Option<String> }

  pub struct HookEnv { pub home: PathBuf, pub codex_home: Option<PathBuf>, pub exe: String }
  impl HookEnv { pub fn current() -> HookEnv /* HOME, CODEX_HOME, current_exe */ }

  pub fn hook_command(tool: Tool, exe: &str) -> String;
  pub fn config_path(tool: Tool, env: &HookEnv) -> PathBuf;
  pub fn status(tool: Tool, env: &HookEnv) -> ToolStatus;
  pub fn connect(tool: Tool, env: &HookEnv) -> Result<ToolStatus, String>;
  pub fn disconnect(tool: Tool, env: &HookEnv) -> Result<ToolStatus, String>;
  ```

Decisions the implementer needs:
- Installed check: dir exists — `~/.claude`, `$CODEX_HOME` or `~/.codex`, `~/.cursor`. Connect on NotInstalled → `Err("Claude Code isn't installed (no ~/.claude folder)")` (analogous text per tool).
- Paths: Claude `~/.claude/settings.json`; Codex `<codex_home>/hooks.json`; Cursor `~/.cursor/hooks.json`.
- Events — Claude: UserPromptSubmit, PreToolUse(matcher ".*"), PostToolUse(".*"), PostToolUseFailure(".*"), PermissionRequest, Notification, Stop, SessionEnd. Codex: UserPromptSubmit, PreToolUse(".*"), PostToolUse(".*"), PermissionRequest, Interrupt, Stop, SessionEnd. Cursor (`"version": 1` set only if absent): beforeSubmitPrompt, preToolUse(matcher ".*"), postToolUse(".*"), postToolUseFailure(".*"), stop — flat entries `{ "command": cmd[, "matcher": ".*"] }`.
- Ownership: a command is ours iff it contains `--hook --source <source_name>` and its first quoted token's file name starts with `KuroCat` (case-sensitive). Status `Connected` iff ours exist and every one equals `hook_command(tool, env.exe)`; else ours exist → `NeedsReconnect`.
- Strip (Claude/Codex): remove our handlers from each group's `hooks` array; drop groups left with empty `hooks`; drop events left empty; drop top-level `hooks` if it became empty. Cursor: remove our flat entries; drop empty event arrays; keep `version`.
- Connect = strip, then append ours. Disconnect on missing file → Ok, no file created. Output: `serde_json::to_string_pretty` + trailing `\n`. Create parent dir only for Codex/Claude/Cursor dir that already exists (it must, since installed).

- [ ] **Step 1: Write failing tests** in `agent_hooks.rs` using a fresh temp HOME per test (`std::env::temp_dir().join(format!("kurocat-hooks-{}-{}", name, std::process::id()))`, create `.claude`/`.codex`/`.cursor` as needed). `exe = "/Applications/KuroCat Mac.app/Contents/MacOS/KuroCat Mac"`.
  - `hook_command_quotes_exe`: `hook_command(Tool::Claude, exe) == "\"/Applications/KuroCat Mac.app/Contents/MacOS/KuroCat Mac\" --hook --source Claude"`.
  - `not_installed_when_dir_missing`: no `.cursor` → `status(Cursor).state == NotInstalled`; `connect(Cursor)` is `Err`.
  - `connect_creates_missing_file`: `.claude` exists, no settings.json → after connect, file parses, `hooks.Stop[0].hooks[0].command == hook_command(..)`, `hooks.Notification` exists, state `Connected`.
  - `preserves_user_hooks_on_same_event`: settings.json `{"model":"opus","hooks":{"Stop":[{"hooks":[{"type":"command","command":"say done"}]}]}}` → after connect `model` still first key, `hooks.Stop[0]` unchanged, `hooks.Stop[1]` is ours; after disconnect file value equals the original.
  - `connect_is_idempotent`: connect twice → `hooks.Stop.len() == 1`.
  - `stale_exe_path_needs_reconnect_and_reconnect_replaces`: connect with exe A, status with exe `/Old/KuroCat.app/Contents/MacOS/KuroCat` → `NeedsReconnect`; connect with exe B → only B's commands present, `Stop.len() == 1`.
  - `recognizes_ours_with_spaces_in_path`: disconnect removes an entry written with the spaced exe; leaves `"\"/usr/local/bin/other\" --hook --source Claude"` untouched.
  - `empty_file_is_treated_as_empty_object`: 0-byte settings.json → connect Ok.
  - `invalid_json_is_left_untouched`: content `{ nope` → connect `Err` containing `settings.json`; file bytes unchanged; no `.kurocat.bak` written. Same for `{"hooks": []}`.
  - `writes_backup_before_change`: original content present in `settings.json.kurocat.bak` after connect.
  - `codex_uses_codex_home_and_skips_config_toml`: `codex_home = Some(tmp/custom)`, pre-existing `config.toml` → hooks.json written under custom dir; `config.toml` bytes unchanged; no `PostToolUseFailure` key.
  - `cursor_flat_format`: connect → `version == 1`, `hooks.stop[0].command == hook_command(Cursor, ..)`, `hooks.preToolUse[0].matcher == ".*"`; existing `version: 2` is not overwritten.

- [ ] **Step 2: Run to confirm failure**
  Run: `cargo test --manifest-path src-tauri/Cargo.toml agent_hooks`
  Expected: compile errors / FAIL (functions not defined).

- [ ] **Step 3: Implement** the Interfaces above in `agent_hooks.rs`; add the `mod` line and the Cargo feature.

- [ ] **Step 4: Run tests**
  Run: `cargo test --manifest-path src-tauri/Cargo.toml` (whole suite — `preserve_order` must not break existing tests)
  Expected: all pass.

- [ ] **Step 5: Commit**
  ```bash
  git add src-tauri/src/agent_hooks.rs src-tauri/src/lib.rs src-tauri/Cargo.toml src-tauri/Cargo.lock
  git commit -m "feat(hooks): add one-click hook installer for Claude Code, Codex and Cursor"
  ```

### Task 2: Tauri commands and Test

**Files:**
- Modify: `src-tauri/src/lib.rs` (new commands near `get_agent_hooks_config` at ~697; register in `generate_handler!` at ~3043; fix `"KuroCat.exe"` fallback at ~704 to `"KuroCat Mac"`)
- Modify: `src-tauri/src/mcp.rs` only if `parse_hook_payload` needs `pub(crate)` for the fallback

**Interfaces:**
- Consumes: Task 1's `Tool`, `ToolStatus`, `HookEnv::current`, `status`, `connect`, `disconnect`, `hook_command`.
- Produces (Tauri, invoked from TS with these exact names/args):
  - `agent_hooks_status() -> Vec<ToolStatus>` (order: Claude, Codex, Cursor)
  - `agent_hooks_connect(tool: Tool) -> Result<ToolStatus, String>`
  - `agent_hooks_disconnect(tool: Tool) -> Result<ToolStatus, String>`
  - `agent_hooks_test(app: AppHandle, tool: Tool) -> Result<String, String>` returning `"spawned"` or `"fallback"`

- [ ] **Step 1: Write failing test** in `agent_hooks.rs` tests: `test_payload_is_done_event` — `test_payload(tool)` returns JSON that `crate::mcp::parse_hook_payload(&v, Some(tool.source_name()), None, None)` maps to `status == Some("done")` for all three tools. Payloads: Claude/Codex `{"hook_event_name":"Stop","session_id":"kurocat-test"}`, Cursor `{"hook_event_name":"stop","status":"completed"}`. Add `pub fn test_payload(tool: Tool) -> serde_json::Value` to Task 1's module.

- [ ] **Step 2: Run** `cargo test --manifest-path src-tauri/Cargo.toml test_payload_is_done_event` → FAIL.

- [ ] **Step 3: Implement** `test_payload` and the four commands. `agent_hooks_test`: spawn `/bin/sh -c <hook_command(tool, exe)>` with the payload on stdin, wait up to 2s; exit success → `"spawned"`. On spawn error/failure → build the event with `parse_hook_payload` and `app.emit("kuro-agent-event", &ev)`, return `"fallback"`.

- [ ] **Step 4: Run** `cargo test --manifest-path src-tauri/Cargo.toml` → all pass; `cargo build --manifest-path src-tauri/Cargo.toml` → ok.

- [ ] **Step 5: Commit** `feat(hooks): expose connect/disconnect/test commands`

### Task 3: Menu UI

**Files:**
- Modify: `menu.html` (inside `#mcp-card-body`, ~line 733, above `.mcp-copy-row`)
- Modify: `src/menuMain.ts` (render + click handling; `copy-hooks` handler at ~1196 stays)
- Modify: `locales/en-US.json` (`menu` object, near line 148)
- Modify: menu stylesheet that defines `.mcp-copy-btn` (find with `grep -rn "mcp-copy-btn" src *.css`)

**Interfaces:**
- Consumes: Task 2 commands; existing `applySettingsPatch`, `settings`, `t`, `kuro-menu-opened` listener (~1538).
- Produces: none for later tasks.

Markup: `<div class="agent-hooks" id="agent-hooks">` containing one `.agent-hook-row[data-tool]` per tool (name, status dot+label, action button `data-action="agent-hook-toggle"`), an inline `.agent-hook-error` per row, a `data-action="agent-hook-test"` button, and a `.agent-hook-note` line.

Behavior:
- `refreshAgentHooks()` invokes `agent_hooks_status` and renders; called on `kuro-menu-opened` and after every action.
- Button per state: notConnected → Connect; connected → Disconnect; needsReconnect → Reconnect (calls connect); notInstalled → no button, muted row.
- After a successful connect (or Test): if `!settings.mcpEnabled`, `await applySettingsPatch({ mcpEnabled: true })`. Show note `menu.agent_restart_note`; for Codex append `menu.agent_codex_trust_note`.
- Test button: enabled when any tool is connected; tests the first connected tool.
- Errors from invoke render in that row's `.agent-hook-error`.

Locale keys (add to `menu`), exact copy:
```
"agent_section": "AI Companion",
"agent_claude": "Claude Code", "agent_codex": "Codex", "agent_cursor": "Cursor",
"agent_connected": "Connected", "agent_not_connected": "Not connected",
"agent_needs_reconnect": "Needs reconnect", "agent_not_installed": "Not installed",
"agent_connect": "Connect", "agent_disconnect": "Disconnect", "agent_reconnect": "Reconnect",
"agent_test": "Test — make the cat meow",
"agent_restart_note": "Restart open sessions so the hooks take effect.",
"agent_codex_trust_note": "In Codex, run /hooks and trust KuroCat's hooks."
```
and change `"copy_hooks"` to `"Copy hook config (other tools)"`.

- [ ] **Step 1:** Implement markup, styles, locale keys, and `refreshAgentHooks` + handlers.
- [ ] **Step 2: Verify types/build** — Run: `npm run build` → exits 0.
- [ ] **Step 3: Verify in app** — Run `npm run tauri:dev`, open the menu, expand "AI & MCP": rows show real states for this machine; Connect Claude writes `~/.claude/settings.json` (diff it, check `.kurocat.bak`); Disconnect restores it; Test makes the cat show a done bubble.
- [ ] **Step 4: Commit** `feat(menu): AI Companion connect section`

### Task 4: Meow notices

**Files:**
- Modify: `src/audio.ts` — `playAgentNotice(kind)` at ~1342 (reference the existing synthesized trill in `playTreatFinish` ~1507)

**Interfaces:**
- Consumes/produces: signature unchanged, `playAgentNotice(kind: 'done' | 'waiting' | 'error'): void`; still routed through `getMasterOutput(ctx)` so volume/mute settings apply.

Sound targets: done = rising happy trill-meow (~0.5s, pitch up ~1.5×, slight vibrato); waiting = short questioning "mrrp?" (~0.3s, ends on upward inflection); error = low grumpy meow (~0.45s, falling pitch, harsher timbre). Builder may swap synthesis for small bundled samples in `src/assets/audio/` if synthesis sounds poor.

- [ ] **Step 1:** Implement the three sounds.
- [ ] **Step 2:** `npm run build` → exits 0.
- [ ] **Step 3: Listen** — in `npm run tauri:dev`, trigger each kind (e.g. `curl -s -X POST http://127.0.0.1:27420/hook -H 'Content-Type: application/json' -d '{"status":"done","source":"Test"}'`, then `waiting`, `error`) and confirm each is recognizably a meow and respects the mute setting.
- [ ] **Step 4: Commit** `feat(audio): meow for agent done/waiting/error notices`
