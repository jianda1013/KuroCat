# One-click AI tool connection ("Connect") — design

Date: 2026-11-29
Branch: `worktree-agent-webhook-notify`

## Intent

KuroCat already reacts to AI coding tools: a local HTTP server
(`127.0.0.1:<mcp_port>/hook`, default 27420) and the `KuroCat --hook --source <X>`
CLI accept hook payloads from Claude Code, Codex, Cursor and others; the cat shows
a status bubble and plays a notice when a task is done, needs input, or fails
(`src/agentCompanion.ts`, parser in `src-tauri/src/mcp.rs::parse_hook_payload`).

Nobody uses it because setup is unintuitive: the "Copy AI companion hook" menu
item copies one huge JSON blob covering ~12 tools, and the user must figure out
which piece goes in which file. The goal is that a user clicks **Connect** next
to their tool and it just works, and the cat **meows** when work is done or it
needs them.

## Goals

- In the menu, an "AI Companion" section listing **Claude Code, Codex, Cursor**
  with per-tool status and a Connect / Disconnect button.
- Connect writes the hook entries into the tool's own config file, merging with
  whatever is already there, and turns on the local server if it's off.
- Disconnect removes only KuroCat's entries.
- A **Test** button makes the cat react exactly as a real "done" event would.
- Replace the beep notices with cat sounds: a happy trill-meow for done, a
  questioning "mrrp?" for waiting/needs input, a grumpy meow for error.

## Non-goals

- Browser-based / cloud agents (claude.ai, Claude Code on the web, Codex cloud).
  They run on remote machines and cannot reach the user's localhost.
- One-click for the other tools (Windsurf, WorkBuddy, Qwen, Gemini, Antigravity,
  DeepSeek, OpenCode, Copilot). The existing copy-config item stays for them,
  relabeled "Copy hook config (other tools)".
- Per-project config files (e.g. `.claude/settings.json` in a repo). User-level only.
- Changing what the cat does on working/thinking events (auto-typing etc.).

## Anti-goals (failure even if it "works")

- Corrupting or reformatting a user's config, or dropping their existing hooks.
- Slowing down the AI tool (hook command must stay non-blocking; the existing
  CLI already guarantees <=250ms and prints `{}`).
- Silent "Connected" that doesn't actually fire (stale exe path).

## Constraints

- macOS only. App bundle is "KuroCat Mac"; exe path comes from
  `std::env::current_exe()` and contains spaces — always quote it.
- `run_hook_cli` drops events unless `settings.mcp_enabled` is true, so Connect
  must enable it.
- Hook port comes from `settings.mcp_port` (0 → 27420); the CLI reads settings
  itself, so the written command does not need `--port`.

## Approaches considered

- **A. One-click Connect that edits config files (chosen).** Only option with zero
  manual steps; Test gives instant proof. Most code: three config formats.
- B. Setup window with per-tool snippet + copy button. Less code, never edits
  files, but still a manual paste — doesn't fix the actual complaint.
- C. `KuroCat --install-hooks <tool>` CLI. Cheap but least intuitive; can be
  layered on A later since it would share the same Rust installer.

User picked A.

## Design

### Rust: `src-tauri/src/agent_hooks.rs` (new module)

One installer per tool, all sharing:

- `status(tool) -> Installed | NotInstalled, Connected | NeedsReconnect | NotConnected`
  - NotInstalled: the tool's home dir is missing (`~/.claude`, `~/.codex`, `~/.cursor`).
  - Connected: our entries exist and their command uses the current exe path.
  - NeedsReconnect: our entries exist with a different exe path (app moved/renamed).
- `connect(tool)`: read file (create if missing), back up, remove any old KuroCat
  entries, add fresh ones, write atomically (temp file + rename).
- `disconnect(tool)`: back up, remove KuroCat entries, write; leave empty
  containers alone except removing a `hooks` key we emptied.
- **Ownership rule:** an entry is KuroCat's if its command contains
  `--hook --source <Tool>` and the exe basename looks like KuroCat
  (`KuroCat`, `KuroCat Mac`). Never touch anything else.
- **Unparseable file:** do nothing, return an error the UI shows
  ("Couldn't read ~/.claude/settings.json — not changed").
- **Backup:** `<file>.kurocat.bak`, overwritten on each write.

Entries written (same as today's `get_agent_hooks_config`, with one addition):

- **Claude Code** → `~/.claude/settings.json` `hooks`: UserPromptSubmit,
  PreToolUse, PostToolUse, PostToolUseFailure, PermissionRequest, Stop,
  SessionEnd, **plus Notification** (permission/idle prompts; parser already
  handles them). Each appended as its own matcher group so user groups are untouched.
- **Codex** → `~/.codex/hooks.json` (same event set as today) **and**
  `~/.codex/config.toml`: `[features] codex_hooks = true` and a `notify` line.
  If the user already has a non-KuroCat `notify`, leave it and skip ours
  (hooks.json still covers done). Use `toml_edit` to preserve formatting/comments.
- **Cursor** → `~/.cursor/hooks.json` (`version: 1`): beforeSubmitPrompt,
  preToolUse, postToolUse, postToolUseFailure, stop.

Tauri commands: `agent_hooks_status() -> [ToolStatus]`,
`agent_hooks_connect(tool)`, `agent_hooks_disconnect(tool)`,
`agent_hooks_test(tool)`. `connect` also sets `mcp_enabled = true` (via the
existing settings path so the server starts). `test` spawns the exact command
we wrote with a sample "done" payload on stdin — proving the path works end to
end — falling back to an in-process event if spawn fails, and reports which.

Also fix the `"KuroCat.exe"` fallback in `get_agent_hooks_config`.

### Frontend: menu

Replace the "Copy AI companion hook" item with an "AI Companion" section in
`index.html` / `src/menuMain.ts`:

```
AI Companion
  Claude Code   ● Connected        [Disconnect]
  Codex         ⚠ Needs reconnect  [Reconnect]
  Cursor        – Not installed
  [Test — make the cat meow]
  Copy hook config (other tools)
```

Status is refreshed each time the menu opens. Errors show inline under the row.
A one-line note after connecting: "Restart Claude Code / Codex / Cursor sessions
for hooks to take effect." All strings English, via existing i18n keys.

### Sound: meows

In `src/audio.ts`, change `playAgentNotice(kind)` to cat vocalizations instead of
sine beeps: done = happy rising trill-meow, waiting = short questioning "mrrp?",
error = low grumpy meow. Synthesized like the existing treat trill-meow (or
small bundled samples if synthesis sounds bad — builder's call). Existing
1.2s throttle and sound/volume settings still apply.

### Tests

- Rust unit tests per tool with temp HOME: connect into empty / missing file,
  into file with user hooks (preserved byte-for-byte outside our entries where
  the format allows), idempotent re-connect, stale-path detection,
  disconnect leaves user hooks, unparseable file left untouched.
- Codex TOML: existing `notify` preserved; comments preserved.

## Left to the builder

- Exact meow synthesis parameters, or switching to samples.
- Whether the AI Companion rows live inline in the menu or in a small submenu,
  matching current menu styling.
- Verify Codex's current hooks.json format and feature-flag name against Codex
  docs before relying on the existing snippet (it may have changed).
