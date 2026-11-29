<div align="center">
  <img src="src-tauri/icons/128x128.png" alt="KuroCat" width="84" height="84" />
  <h1>KuroCat Mac</h1>
  <p>
    <strong>Open-source 3D / 2D transparent desktop typing cat &amp; AI coding companion — macOS-only build</strong><br />
    <sub>Rust + Tauri v2 · 6 Cats + BigFish Whale-Girl · Password Privacy Guard · OBS Alpha Overlay · Built-in MCP Studio</sub>
  </p>

  <p>
    <img src="https://img.shields.io/badge/Platform-macOS%2010.15%2B-818cf8?style=flat-square&logo=apple&logoColor=fff" alt="macOS 10.15+" />
    <img src="https://img.shields.io/badge/Arch-Apple%20Silicon%20%7C%20Intel-38bdf8?style=flat-square" alt="Apple Silicon and Intel" />
    <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MIT-22c55e?style=flat-square" alt="MIT License" /></a>
  </p>
</div>

> [!NOTE]
> **KuroCat Mac** is an unofficial, macOS-only fork of [qianyiai/KuroCat](https://github.com/qianyiai/KuroCat), shipped as a separate app (`com.jianda1013.kurocat-mac`) that can sit next to the original. Windows, Linux, Android and the website have been removed from this codebase. For other platforms or the official builds, use the upstream project.

## 📥 Install

**Homebrew (recommended — clears the quarantine flag for you):**

```bash
brew install --cask jianda1013/tap/kurocat-mac
```

**Manual download:** grab `KuroCat-Mac-<version>-macos-universal.dmg` from [Releases](https://github.com/jianda1013/KuroCat/releases/latest), drag **KuroCat Mac** into Applications, then see [First Run & Permissions](#-first-run--permissions).

Updates: `brew upgrade --cask kurocat-mac`, or use **Check Update** in the app, which installs the latest release from this repository.

## 🎬 Demos

<table>
  <tr>
    <td align="center" width="52%" valign="top">
      <img src="docs/wake-pet-demo-en.webp" alt="KuroCat 3D black cat: sleep, wake-up anger, and head-pat purring" width="380" />
      <br /><sub>Sleep → wake-up grump → head-pat purr</sub>
    </td>
    <td align="center" width="48%" valign="top">
      <img src="docs/whale-demo-en.webp" alt="KuroCat BigFish whale-girl demo" width="272" />
      <br /><sub>Mouse + typing + whale-tail patting · password cover</sub>
    </td>
  </tr>
</table>

## ✨ Highlights

- **3D figurine / 2D classic dual engine** — GPU-instanced keycaps, automatic 30 FPS power saving, 20%–150% smooth scaling.
- **AI coding companion** — live reactions for Claude Code, Codex, Cursor, Windsurf, Antigravity, OpenCode and more: auto-typing, tail-Enter on commands, status bubbles.
- **7 built-in skins + MCP AI studio** — 6 hand-crafted cats plus 🐳 BigFish (whale-girl), head-petting and synthesized purring; sculpt new cats through MCP.
- **65% / 108-key keyboard & independent mouse** — layout and perspective flip, customizable tail-key patting, distinct L/R/M click highlights, floating key bubbles.
- **Password privacy guard** — detects macOS password fields, stops forwarding keystrokes, and the cat closes its eyes.
- **OBS alpha source** — native transparent browser-source overlay, multi-monitor pinning, fullscreen Space support.

## 🛠️ Build from Source

**Requirements:** macOS 10.15+ (Apple Silicon or Intel), Xcode Command Line Tools, Node.js 18+, Rust (`cargo`).

```bash
git clone git@github.com:jianda1013/KuroCat.git
cd KuroCat
npm install
npm run tauri:dev      # Hot-reload development
npm run tauri:build    # Release .app / .dmg for this Mac's architecture
```

**Universal binary (Apple Silicon + Intel):**

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
npm run tauri -- build --target universal-apple-darwin
```

The `.app` is written to `src-tauri/target/<target>/release/bundle/macos/`.

**CI release:** pushing a `v*` tag builds, signs and verifies a universal `KuroCat-Mac-<tag>-macos-universal.dmg` and `.app.tar.gz` and attaches them to a **draft** GitHub Release; publish the draft to ship it (running the *Build macOS Release* workflow manually only uploads workflow artifacts). Then bump the Homebrew cask with `scripts/update-homebrew-cask.sh <version>`.

<details>
<summary><b>Release signing (optional — keeps Accessibility permissions across updates)</b></summary>

<br />

```bash
scripts/macos-codesign.sh create-cert /path/outside/repo/kurocat-signing
gh secret set MACOS_SIGNING_CERT_P12_BASE64 < /path/outside/repo/kurocat-signing/kurocat-signing.p12.base64
gh secret set MACOS_SIGNING_CERT_PASSWORD < /path/outside/repo/kurocat-signing/kurocat-signing.password
```

</details>

## 🍎 First Run & Permissions

- **"Unverified developer" or "damaged" warning** (the app is not notarized by Apple; Homebrew installs skip this): run once in Terminal:
  ```bash
  xattr -cr "/Applications/KuroCat Mac.app" && open "/Applications/KuroCat Mac.app"
  ```
- **Global keyboard & mouse reactions:** enable `KuroCat` under **System Settings → Privacy & Security** in both **Accessibility** and **Input Monitoring**. If permissions stop working after replacing the app, remove it with `−` and re-add it with `+`.
- **OBS overlay:** right-click the pet or the menu-bar icon → **Copy OBS Overlay URL** (`http://127.0.0.1:27421/obs`) and add it as a Browser Source — native alpha, no chroma key.

<a id="mcp"></a>

## 🤖 AI Companion & MCP Cat Studio

KuroCat ships a zero-dependency **Stdio** and local **Streamable HTTP (`127.0.0.1:27420`)** MCP server inside the app binary.

1. Launch KuroCat, right-click the pet → enable **MCP Extension** → **Copy MCP Config** (or **Send to AI Auto-Setup**).
2. Paste into Claude Desktop / Claude Code / Cursor / Windsurf / Cline and ask in natural language:

> 💬 *"Look at this photo of my calico cat — use KuroCat MCP to sculpt a matching 3D desktop pet, then switch to it!"*
> 💬 *"Scale KuroCat to 85%, switch to the 108-key viewer perspective, and hide floating key bubbles."*

<details>
<summary><b>Stdio / HTTP config &amp; built-in MCP tools</b></summary>

<br />

**Option A: Stdio**
```json
{
  "mcpServers": {
    "kurocat": {
      "command": "/Applications/KuroCat Mac.app/Contents/MacOS/KuroCat",
      "args": ["--mcp"]
    }
  }
}
```

**Option B: Local Streamable HTTP (while KuroCat is running)**
```json
{
  "mcpServers": {
    "kurocat": {
      "url": "http://127.0.0.1:27420/mcp"
    }
  }
}
```

| Tool | Description |
| --- | --- |
| `list_cats` | List built-in and custom skins plus the active character |
| `get_cat_schema` | Fetch fur patterns, spot coordinates and 2D/3D contour parameters |
| `upsert_cat` | Create or overwrite a custom cat with live hot-reload |
| `patch_cat` | Partially fine-tune an existing or built-in cat |
| `switch_cat` | Switch the active desktop pet by ID |
| `delete_cat` | Remove a custom cat (or reset an overridden built-in skin) |
| `get_settings` / `update_settings` | Read or update scale, opacity, keyboard layout, bubbles, purring, click-through and autostart |
| `set_agent_status` | Sync AI agent state (thinking, coding, running command, waiting, error, done) |
| `trigger_action` | Trigger animations (`pet`, `happy`, `angry`, `curious`, `sleep`, `wake`, `tail_pat`) |

Custom skins are stored in `~/Library/Application Support/kurocat-mac/cats.json` with live hot-reload (on first launch, existing settings and skins are copied over from the original KuroCat's `kuro-cat-pet` folder).

</details>

## 📄 License & Credits

Released under the [MIT License](LICENSE). Security reporting: see [`SECURITY.md`](./SECURITY.md).

- **Original project:** [qianyiai/KuroCat](https://github.com/qianyiai/KuroCat) — all credit for KuroCat's design and engine goes to its author and contributors.
- **🐳 BigFish (Whale-Girl)** runtime assets are adapted from the MIT-licensed [PC2005-cloud/dsh-pet](https://github.com/PC2005-cloud/dsh-pet) (derived from [QCYTSN/dsh-dafeiyu](https://github.com/QCYTSN/dsh-dafeiyu)); see `src/assets/dafeiyu/LICENSE-MIT.txt`.
- **Upstream contributors:** [@XYZliang](https://github.com/XYZliang), [@CandySunPlus](https://github.com/CandySunPlus), [@Jack-GPT](https://github.com/Jack-GPT), [@Mangome](https://github.com/Mangome), [@Zyred9](https://github.com/Zyred9), [@bj-wangxiaoxiao](https://github.com/bj-wangxiaoxiao), [@hacksmo](https://github.com/hacksmo), [@LiMuhua](https://github.com/LiMuhua), [@wte-81](https://github.com/wte-81), [@Perfect9s](https://github.com/Perfect9s), [@oitsukiii](https://github.com/oitsukiii), [@hsm-lv](https://github.com/hsm-lv).
