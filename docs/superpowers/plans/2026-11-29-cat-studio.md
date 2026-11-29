# Cat Studio Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A separate "Cat Studio" window where a user builds a custom desktop cat from five simple inputs (colour, pattern, socks, body, fur) plus a name, with a live preview. Saving adds the cat to the menu list and activates it.

**Architecture:** A pure TS module (`src/catStudio.ts`) maps studio inputs ↔ `CatSkinConfig`. A new Vite page (`studio.html` + `src/studioMain.ts`) hosts the form and a 2D `KuroCatEngine` preview, as `obsMain.ts` does. Rust adds `open_cat_studio`, `save_studio_cat` and `delete_studio_cat` commands. The save and delete commands reuse `upsert_custom_cat` / `delete_custom_cat` plus shared activation helpers that MCP is refactored onto, then call `reload_and_emit_all` so the main window and menu refresh through the existing `kuro-cats` / `kuro-settings` events.

**Tech Stack:** Tauri 2 (Rust), TypeScript, Vite 6 multi-page, Vitest (new dev dependency, for the TS pure module only).

**Spec:** `docs/superpowers/specs/2026-11-29-cat-studio-design.md`

## Global Constraints

- macOS-only Tauri 2 app. Build target is `['safari13', 'chrome90']`; no newer JS/CSS features than WKWebView on Safari 13 supports.
- The UI is English-only. Every new user-visible string goes in `locales/en-US.json` under `studio.*` (menu strings under `menu.*`) and is read with `t(...)` from `src/i18n.ts`.
- Exactly five inputs plus a name. No other controls in v1.
- The desktop cat must not change until Save. Only the studio's own preview reacts to input changes.
- Saving must never clobber fields the user didn't change in this session.
- New cat ids never equal a built-in id or an existing cat id. Suffix them `-2`, `-3`, … after `sanitize_cat_id(name)`.
- Warm white = `#faf8f2`; cream (siamese base) = `#f3e9d6`; calico orange = `#e8913a`; default eyes = top `#a8913a`, bottom `#ecc864`.
- Body slider value `b ∈ [0,1]` → `bodyChubbiness = 0.85 + b * 0.35`.
- Every commit message ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Name that sanitizes to empty or to a built-in id** (e.g. "!!!", "Calico"). Expect `custom-cat` / `calico-2`, never an overwrite. Test in Task 2.
2. **Editing a cat whose colours are `rgb()/rgba()`** (allowed by `is_valid_css_color`). The picker must show the equivalent hex, and an untouched Save must not rewrite the field. Tests in Task 1.
3. **Pattern switch tuxedo → solid** must remove `bellyBibColor`. Calico → solid must remove `maskColor` and `calicoPatchColor`. Test in Task 1.
4. **Deleting the active custom cat** falls back to `black`. **Resetting an active overridden built-in** keeps the same id active. Tests in Task 2.
5. **Opening the studio twice** (double-click the chip, or Edit while it's already open) focuses the existing window and loads the requested cat instead of creating a second window. Manual check in Task 3.

---

### Task 1: Pure mapping module `catStudio.ts` + Vitest

**Files:**
- Modify: `package.json` (add devDependency `vitest`, script `"test": "vitest run"`)
- Create: `src/catStudio.ts`
- Test: `src/catStudio.test.ts`
- Modify: `tsconfig.json` only if needed so `tsc` (run by `npm run build`) doesn't choke on test files (exclude `src/**/*.test.ts`)

**Interfaces:**
- Produces:
  ```ts
  export type StudioPattern = 'solid' | 'tabby' | 'tuxedo' | 'bicolor' | 'calico' | 'siamese';
  export type StudioFur = 'short' | 'fluffy';
  export interface StudioState { name: string; color: string /* #rrggbb */; pattern: StudioPattern; socks: boolean; body: number /* 0..1 */; fur: StudioFur; }
  export type StudioField = keyof StudioState;
  export const DEFAULT_STUDIO_STATE: StudioState; // name '', color '#151518', pattern 'solid', socks false, body 0.5, fur 'short'
  export function toHexColor(css: string | undefined, fallback: string): string; // '#rgb'|'#rrggbb'|'rgb()'|'rgba()' -> '#rrggbb'
  export function studioStateFromSkin(skin: CatSkinConfig): StudioState;
  export function buildSkinFromStudio(state: StudioState, base: CatSkinConfig | null, dirty: ReadonlySet<StudioField>, id: string): CatSkinConfig;
  ```
  `base === null` means a new cat: every field is treated as dirty and the defaults below fill the rest.

**Mapping rules** (from the spec; `c` = `state.color`):
- Colour home by pattern: solid/tabby/tuxedo → `furColor`; bicolor/siamese → `maskColor`; calico → `calicoPatchColor`.
- solid/tabby/tuxedo: `furColor`, `armColor`, `earOuterColor`, `tailColor`, `tailTipColor` = `c`. tabby: `stripeColor` = `c` darkened 35%. tuxedo: `bellyBibColor` = warm white.
- bicolor: `furColor`/`armColor`/`tailColor`/`tailTipColor` = warm white; `maskColor` = `earOuterColor` = `c`.
- calico: `furColor`/`armColor` = warm white; `maskColor` = calico orange; `calicoPatchColor` = `c`; `earOuterColor`/`tailColor`/`tailTipColor` = `c`.
- siamese: `furColor`/`armColor` = cream; `maskColor` = `earOuterColor` = `tailColor` = `tailTipColor` = `c`.
- Pattern-owned fields `bellyBibColor`, `maskColor`, `calicoPatchColor`, `stripeColor`: when `pattern` or `color` is dirty, delete all four, then set those the new pattern uses.
- Derived from the base coat (`furColor` after the pattern step) whenever `color` or `pattern` is dirty: `furSecondaryColor` = base darkened 20%; `outlineColor` = base darkened 30%. If the base is dark (luminance < 0.16, the threshold in `furShader3d.ts`): `whiskerColor` = `rgba(240, 240, 244, 0.8)`, `noseColor` = `#26262b`. Otherwise `whiskerColor` = `rgba(127, 114, 104, 0.7)`, `noseColor` = `#ee9aa6`.
- socks (dirty, or after colour/pattern changes): `pawColor` = warm white if on, else `armColor`.
- body: `bodyChubbiness = 0.85 + body * 0.35`.
- fur: fluffy → `tailFluffy = true`, `whiskerLength = 1.2`; short → `tailFluffy = false`, `whiskerLength = 1.0`.
- name: `name = state.name.trim() || 'My Cat'`; `id` = the `id` argument (decided by Rust in Task 2; for a new cat the studio passes `''`).
- New cats only: `eyeColorTop`/`eyeColorBottom` = the default eyes, `pattern` set, `eyeCatchlight = true`, `emoji = '🐈'`.
- Reverse: `color` = `toHexColor(home field, '#151518')`; `socks` = `toHexColor(pawColor) !== toHexColor(armColor ?? furColor)`; `body` = clamp((`bodyChubbiness ?? 1` − 0.85) / 0.35, 0, 1); `fur` = `tailFluffy ? 'fluffy' : 'short'`; `pattern` = `skin.pattern ?? 'solid'`.
- An untouched field keeps the `base` value byte-for-byte (including `rgba(...)` strings).

- [ ] **Step 1: Add vitest and write failing tests** in `src/catStudio.test.ts`:
  - `new tuxedo sets bib and white paws`: `buildSkinFromStudio({...DEFAULT_STUDIO_STATE, name:'Mochi', color:'#151518', pattern:'tuxedo', socks:true}, null, new Set(), '')` → `furColor '#151518'`, `bellyBibColor '#faf8f2'`, `pawColor '#faf8f2'`, `noseColor '#26262b'`, `pattern 'tuxedo'`, `name 'Mochi'`.
  - `calico puts picked colour on dark patch`: color `#3a2a22` → `furColor '#faf8f2'`, `maskColor '#e8913a'`, `calicoPatchColor '#3a2a22'`.
  - `bicolor puts picked colour on mask`: `maskColor === color`, `furColor '#faf8f2'`.
  - `siamese uses cream base`: `furColor '#f3e9d6'`, `maskColor === color`.
  - `socks off paws match legs`: solid, socks false → `pawColor === armColor`.
  - `body slider maps to chubbiness`: body 0 → 0.85; body 1 → 1.2 (toBeCloseTo).
  - `switching tuxedo to solid clears bib`: base = a tuxedo skin; dirty `{pattern}`, pattern 'solid' → `bellyBibColor` undefined.
  - `switching calico to solid clears mask and patch`.
  - `untouched save preserves base`: base with `whiskerColor 'rgba(1, 2, 3, 0.5)'`, `spots:[…]`, `eyeScale 1.15`; dirty = empty set → result deep-equals base (apart from `id`/`name` being re-applied identically).
  - `changing only body leaves colours`: dirty `{body}` → only `bodyChubbiness` differs from base.
  - `toHexColor handles rgb and short hex`: `toHexColor('rgba(240, 240, 244, 0.8)','#000000') === '#f0f0f4'`, `toHexColor('#abc','#000000') === '#aabbcc'`, `toHexColor(undefined,'#123456') === '#123456'`.
  - `round trip`: for each of the 6 patterns, `studioStateFromSkin(buildSkinFromStudio(s, null, new Set(), ''))` equals `s` (with `body` toBeCloseTo).
  - `reads the tuxedo cat made earlier`: the skin in `~/Library/Application Support/kurocat-mac/cats.json` (`my-tuxedo`, inline its JSON in the test) → `{pattern:'tuxedo', color:'#151518', socks:true, fur:'short'}`.

- [ ] **Step 2: Run** `npm install && npx vitest run src/catStudio.test.ts`. Expected: FAIL (module not found).

- [ ] **Step 3: Implement `src/catStudio.ts`** per the interfaces and rules above. `darken(hex, amount)` multiplies RGB by `1 - amount`. The luminance check reuses `0.299r + 0.587g + 0.114b` on 0..1 channels.

- [ ] **Step 4: Run** `npx vitest run` → all PASS; `npx tsc --noEmit` → no errors.

- [ ] **Step 5: Commit** `feat(studio): pure studio ↔ skin mapping with tests`.

---

### Task 2: Rust save, delete and id helpers + commands

**Files:**
- Modify: `src-tauri/src/cats.rs` (new fns + tests in the existing `mod tests` at ~1140)
- Modify: `src-tauri/src/mcp.rs:1975-1979` and `:2044-2050` (use the helpers instead of the inline activation and fallback logic)
- Modify: `src-tauri/src/lib.rs` (two `#[tauri::command]`s near `get_cats` at ~659; register them in `generate_handler!` near line 3049)

**Interfaces:**
- Produces (cats.rs):
  ```rust
  pub fn unique_new_cat_id(name: &str, taken: &[String]) -> String; // sanitize_cat_id(name), then -2, -3… while in `taken`
  pub fn save_cat_and_maybe_activate(cat: CatSkinConfig, activate: bool, is_new: bool) -> Result<CatSkinConfig, String>;
  //   is_new: assign id = unique_new_cat_id(&cat.name, ids of all_cats()). Then upsert_custom_cat; if activate, load_settings → cat_breed = id → save_settings
  pub fn delete_cat_with_fallback(id: &str) -> Result<bool, String>;
  //   delete_custom_cat; if removed && settings.cat_breed == id && !cat_exists(id) → cat_breed = "black"
  ```
- Produces (lib.rs, invoked from TS):
  - `save_studio_cat(app, cat: CatSkinConfig, is_new: bool) -> Result<CatSkinConfig, String>`: calls `save_cat_and_maybe_activate(cat, true, is_new)`, then `reload_and_emit_all(&app)`.
  - `delete_studio_cat(app, id: String) -> Result<bool, String>`: calls `delete_cat_with_fallback`, then `reload_and_emit_all(&app)`. Used for both Delete and "Reset to original".

- [ ] **Step 1: Write failing Rust tests** in `cats.rs` `mod tests`:
  - `unique_id_avoids_builtins`: `unique_new_cat_id("Calico", &["calico".into()]) == "calico-2"`.
  - `unique_id_counts_up`: taken `["mochi","mochi-2"]` → `"mochi-3"`.
  - `unique_id_empty_name`: `unique_new_cat_id("!!!", &[]) == "custom-cat"`.
  These are pure; the file-touching helpers are covered by the manual checks in Task 4 (no temp-dir seam exists for `cats_path`).

- [ ] **Step 2: Run** `cd src-tauri && cargo test unique_id`. Expected: FAIL (fn not found).

- [ ] **Step 3: Implement** the three helpers. Refactor MCP's `upsert_cat`/`patch_cat` activation and `delete_cat` fallback onto `save_cat_and_maybe_activate(.., is_new=false)` / `delete_cat_with_fallback`, with behaviour unchanged. Add the two commands and register them.

- [ ] **Step 4: Run** `cargo test` → all PASS; `cargo clippy --all-targets` → no new warnings.

- [ ] **Step 5: Commit** `feat(studio): save/delete studio cat commands`.

---

### Task 3: Studio window and page shell

**Files:**
- Create: `studio.html` (page skeleton: canvas `#studio-preview`, form `#studio-form`, buttons `#studio-delete`, `#studio-cancel`, `#studio-save`)
- Create: `src/studioMain.ts` (minimal: read the `cat` query param, `invoke('get_cats')`, log; filled in by Task 4)
- Modify: `vite.config.ts` (add `studio: path.resolve(__dirname, 'studio.html')` to `rollupOptions.input`)
- Modify: `src-tauri/capabilities/default.json` (add `"studio"` to `windows`)
- Modify: `src-tauri/src/lib.rs` (command `open_cat_studio`, registered in `generate_handler!`)

**Interfaces:**
- Produces: `#[tauri::command] async fn open_cat_studio(app: AppHandle, cat_id: Option<String>) -> Result<(), String>`. TS calls `invoke('open_cat_studio', { catId })`.
  - Calls `close_context_menu(app.clone())` first.
  - If window `studio` exists: emit `kuro-studio-load` with payload `cat_id` to it, then `show()` + `set_focus()`.
  - Else: `WebviewWindowBuilder::new(&app, "studio", WebviewUrl::App(format!("studio.html{}", cat_id.map(|id| format!("?cat={}", sanitize_cat_id(&id))).unwrap_or_default()).into()))` with `.title("Cat Studio")`, `.inner_size(720.0, 520.0)`, `.resizable(false)`, `.decorations(true)`, `.transparent(false)`, `.center()`, then build. Follow `open_context_menu`'s async pattern (lib.rs:1181 comment).
- Produces: event `kuro-studio-load` (payload `string | null`), consumed by Task 4.

- [ ] **Step 1: Implement** the files above. The page shows a placeholder heading using `t('studio.title')` (add `"studio": { "title": "Cat Studio" }` to `locales/en-US.json`).
- [ ] **Step 2: Verify** `npm run build` succeeds and `dist/studio.html` exists; `cd src-tauri && cargo build` succeeds.
- [ ] **Step 3: Manual check:** `npm run tauri:dev`. Temporarily trigger `invoke('open_cat_studio', { catId: null })` from the menu devtools console. The window opens. Calling it again focuses the same window, with no second window (Review Focus 5).
- [ ] **Step 4: Commit** `feat(studio): studio window and page shell`.

---

### Task 4: Studio form, live preview, save/delete

**Files:**
- Modify: `studio.html` (form markup + styles, matching the menu's chip and slider look in `src/style.css`; the layout sketch in the spec)
- Modify: `src/studioMain.ts`
- Modify: `locales/en-US.json` (`studio.*` strings: title, name, name_placeholder "My Cat", colour, pattern, pattern_solid/tabby/tuxedo/bicolor/calico/siamese, socks, socks_label "White socks", body, body_slim, body_chubby, fur, fur_short, fur_fluffy, save, cancel, delete, reset, save_error)

**Interfaces:**
- Consumes: Task 1 (`StudioState`, `DEFAULT_STUDIO_STATE`, `studioStateFromSkin`, `buildSkinFromStudio`, `StudioField`); Task 2 commands; Task 3 window, `kuro-studio-load` event; `KuroCatEngine` (`new KuroCatEngine(canvas)`, `.resize()`, `.start()`, `.setCatAppearance(id, skin)`) as used in `src/obsMain.ts:80,349-350,438`.

**Behaviour:**
- Load: the `?cat=<id>` param (or a `kuro-studio-load` payload) → find it in `get_cats`. Found → edit mode: `base = skin`, state = `studioStateFromSkin(skin)`. Missing or null → new mode: `base = null`, state = `DEFAULT_STUDIO_STATE`. Reset `dirty` to empty on every load.
- Every input change: update state, add the field to `dirty`, call `engine.setCatAppearance('studio-preview', buildSkinFromStudio(state, base, dirty, base?.id ?? 'studio-preview'))`. Use a non-built-in id so `resolveAppearance` takes the custom path.
- Save: `invoke('save_studio_cat', { cat: buildSkinFromStudio(state, base, dirty, base?.id ?? ''), isNew: base === null })`, then close the window (`getCurrentWindow().close()`). On error, show `t('studio.save_error')` inline and keep the window open.
- Delete/Reset button: hidden in new mode. In edit mode, the label is `t('studio.reset')` when `DEFAULT_BUILTIN_CATS` (src/catSkins.ts:361) contains the id, else `t('studio.delete')`. Click → `invoke('delete_studio_cat', { id })` → close.
- Cancel: close; nothing is saved.

- [ ] **Step 1: Implement** the form and logic.
- [ ] **Step 2: Verify** `npx tsc --noEmit` and `npm run build` pass; `npx vitest run` is still green.
- [ ] **Step 3: Manual check in `npm run tauri:dev`:**
  - New cat "Calico", pattern calico → saved id is `calico-2`; the desktop cat changes only after Save (Review Focus 1).
  - Open `my-tuxedo` for editing, change only Body, Save → `cats.json` still has `whiskerColor "rgba(240, 240, 244, 0.8)"` (Review Focus 2).
  - Edit tuxedo → solid → the bib disappears in the preview and after Save, in both 2D and 3D (Review Focus 3).
  - Delete the active custom cat → the pet becomes `black` (Review Focus 4).
- [ ] **Step 4: Commit** `feat(studio): form, live preview, save and delete`.

---

### Task 5: Menu entry points

**Files:**
- Modify: `src/menuMain.ts` `renderBreedPills` (~450-510)
- Modify: `src/style.css` (styles for `.breed-pill-create` and `.breed-edit-btn`)
- Modify: `locales/en-US.json` (`menu.create_cat` "Create cat", `menu.edit_cat` "Edit")

**Interfaces:**
- Consumes: the Task 3 command `open_cat_studio`.

**Behaviour:**
- After the loop, append a `button.breed-pill.breed-pill-create` labelled `＋ ${t('menu.create_cat')}`. Click → `invoke('open_cat_studio', { catId: null })`.
- For each pill with `cat.builtin === false`, add a small `span.breed-edit-btn` (✎, `title = t('menu.edit_cat')`). Its click calls `stopPropagation()` (so it doesn't also select the cat) and then `invoke('open_cat_studio', { catId: cat.id })`.
- The existing pill click delegation on `breedPillsEl` must ignore the create pill (it has no `data-breed`).

- [ ] **Step 1: Implement.**
- [ ] **Step 2: Verify** `npm run build` passes.
- [ ] **Step 3: Manual check:** the create pill opens an empty studio; ✎ on `my-tuxedo` opens it pre-filled; clicking the pill body still selects the cat; the count badge still counts only cats.
- [ ] **Step 4: Commit** `feat(menu): create and edit cat entry points`.
