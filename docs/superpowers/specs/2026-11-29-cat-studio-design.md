# Cat Studio — design

Date: 2026-11-29

## Intent

Let anyone who installs KuroCat build a desktop cat that looks like their own cat, through a
simple visual editor instead of hand-editing `cats.json` or going through an AI agent's
`upsert_cat` MCP tool. Prompted by making a tuxedo cat by hand from a photo: it worked, but no
normal user could do it.

## Goals

- A separate **Cat Studio** window with five inputs:
  1. **Coat colour** — colour picker.
  2. **Pattern** — one of the engine's existing patterns: solid, bicolor, tuxedo, tabby, calico, siamese.
  3. **White socks** — on/off.
  4. **Body** — slim ↔ chubby slider.
  5. **Fur** — short-haired / fluffy.
  Plus a **name** field.
- A live preview of the cat inside the studio window, rendered by the real engine.
- Save adds the cat to the existing appearance list in the menu and makes it the active cat.
- A person can create as many cats as they like and switch between them using the existing list.

## Non-goals

- Multiple user profiles per Mac. "Each user" means each person who installs the app.
- A true long-haired body in 2D/3D (a separate, later project).
- Exposing the full skin schema (eye shape, spots, ear shape, etc.). Power users still have
  `cats.json` and MCP.
- Photo-to-cat auto-detection.

## Anti-goals

- The studio must not feel like a settings form full of jargon. Five inputs plus a name, no more in v1.
- Saving must not clobber built-in cats or cats made via MCP with fields the studio doesn't expose.
- The desktop cat must not change until the user presses Save. The preview lives in the studio.

## Constraints

- macOS-only Tauri 2 app; the frontend is Vite multi-page TypeScript (`index.html`, `menu.html`, `obs.html`).
- The UI is English-only (`locales/en-US.json`).
- The build target is Safari 13+, so `<input type="color">` is fine on WKWebView.
- The window labels in `src-tauri/capabilities/default.json` must include the new window.

## Approaches considered

- **A. Inline panel in the menu popup.** Live-previews on the real desktop cat. Cheap, but cramped
  in the narrow popup and hard to grow.
- **B. Separate Cat Studio window (chosen by user).** Roomy, with its own preview, and can later grow
  (eye colour, etc.). Costs a new window and an embedded engine preview, which `obs.html` proves is feasible.

## Design

### Entry points

- A "＋ Create cat" chip at the end of `#breed-pills` in the menu opens the studio empty.
- Custom (non-built-in) cats get an "Edit" affordance that opens the studio pre-filled with that
  cat. *(My call: editing is needed, or tweaking a cat means re-creating it.)*
- In edit mode, the studio has a **Delete** button that calls the existing `delete_custom_cat`.
  *(My call.)*

### Window

- New page `studio.html` + `src/studioMain.ts`, added to the Vite `rollupOptions.input`.
- Rust command `open_cat_studio(cat_id: Option<String>)` builds or focuses a normal (decorated,
  non-transparent) window labelled `studio`, about 720×520. It follows the async-command pattern
  of `open_context_menu`. Opening it closes the menu popup.
- Add `"studio"` to the windows in the capabilities file.

### Layout

```
┌──────────────────────── Cat Studio ────────────────────────┐
│ ┌──────────────────┐   Name     [ Mochi              ]     │
│ │                  │   Colour   [■ #151518 ]               │
│ │   live preview   │   Pattern  (Solid)(Bicolor)(Tuxedo)   │
│ │   (real engine)  │            (Tabby)(Calico)(Siamese)   │
│ │                  │   Socks    [● White socks]            │
│ │                  │   Body     slim ──●──── chubby        │
│ └──────────────────┘   Fur      (Short)(Fluffy)            │
│                        [Delete]           [Cancel] [Save]  │
└────────────────────────────────────────────────────────────┘
```

### Preview

- Embeds the 2D `KuroCatEngine` on a canvas in the studio, as `obsMain.ts` does, using
  `setCatAppearance(id, skin)`. It re-applies on every input change, so updates are instant.
- 2D only in v1, to stay lightweight. *(My call; 3D can come later.)*

### Mapping inputs → `CatSkinConfig`

Implemented as a pure function `buildSkinFromStudio(input, base?)` in a new
`src/catStudio.ts` (unit-testable):

| Input | Fields set |
|---|---|
| Colour `c` | The **main colour**. Where it lands depends on the pattern (next rows). Derived from it: `furSecondaryColor`/`outlineColor` (= base darkened), `stripeColor` (tabby, `c` darkened more), and `whiskerColor`/`noseColor` chosen by the lightness of the base coat (dark coat → light whiskers, dark nose; light coat → grey whiskers, pink nose) |
| Pattern solid / tabby / tuxedo | Base coat = `c`: `furColor`, `armColor`, `earOuterColor`, `tailColor` = `c`. Tuxedo also sets `bellyBibColor` = warm white |
| Pattern bicolor | **Decided by the user:** white body, face/ears mask in `c`. `furColor` = warm white, `maskColor` = `c`, `earOuterColor` = `c` |
| Pattern calico | **Decided by the user:** white body with orange and dark patches. `furColor` = warm white, `maskColor` = orange (`#e8913a`, the engine's orange patch), `calicoPatchColor` = `c` (the engine's dark patch). Checked against `catEngine.ts` ~8515 and the built-in calico |
| Pattern siamese | **Decided by the user:** cream body, points in `c`. `furColor` = cream, `maskColor` = `c`, `earOuterColor`/`tailColor` = `c` |
| Socks on | `pawColor` = warm white |
| Socks off | `pawColor` = the colour of the legs for that pattern (`armColor`) |

Each pattern **owns** a set of fields: `bellyBibColor`, `maskColor`, `calicoPatchColor`, `stripeColor`. Switching pattern
clears the fields owned by the old pattern before setting the new ones, so a tuxedo switched to solid loses its bib.
Both the 2D engine and the 3D shader draw a bib whenever `bellyBibColor` is set.

**Reverse inference (editing).** The main colour is read from the pattern's "colour home": `furColor` for
solid/tabby/tuxedo, `maskColor` for bicolor/siamese, `calicoPatchColor` for calico. Socks = `pawColor` ≠ `armColor`.
`rgb()/rgba()` values are converted to hex for the picker.
| Body slider 0–1 | `bodyChubbiness` = lerp(0.85, 1.20) |
| Fur fluffy | `tailFluffy = true`, `whiskerLength` 1.2. Short: `tailFluffy = false` |
| Name | `name`; `id` = `sanitize_cat_id(name)`, made unique with a `-2`, `-3`… suffix for new cats |

- Eye colour isn't an input. It defaults to a gold/amber pair. *(My call; eye colour is a v2 candidate.)*
- **Editing an existing cat:** start from the stored skin (`base`). Rewrite only the fields behind
  inputs the user actually changed in this session (dirty tracking per input). Pressing Save without
  changes leaves the stored skin untouched, and tweaks made via MCP or `cats.json` (whiskers, nose,
  spots, contour) survive. *(My call, to honour the "must not clobber" anti-goal.)*

### Saving

- New Tauri command `save_studio_cat(cat: CatSkinConfig, activate: bool)`. It calls the existing
  `upsert_custom_cat`, sets `settings.cat_breed` to the saved id when `activate`, persists settings, then
  calls `reload_and_emit_all`. This is the same path the MCP `upsert_cat` uses, so the main window and
  menu refresh automatically.
- `delete_studio_cat(id)` wraps `delete_custom_cat`. If the deleted cat was active and **no** cat with
  that id still exists afterwards, it falls back to `black`.
- **Overridden built-ins** (a `cats.json` entry whose id matches a built-in; the menu already marks these with ✦):
  the studio shows **"Reset to original"** instead of Delete, using the same command. The active cat stays,
  because the built-in comes back under the same id. *(My call.)*
- **New cat ids** never match a built-in id or an existing cat. A `-2`, `-3`… suffix avoids both, so a studio cat
  named "Calico" can't silently replace the built-in calico. *(My call.)*
- After saving, the studio closes.

### Strings

- All new labels go in `locales/en-US.json` under `studio.*`.

## Testing

- Unit tests for `buildSkinFromStudio` and the reverse inference (`studioStateFromSkin`), if the
  repo has or can cheaply add a TS test runner; otherwise Rust tests for the save command's id/activation logic.
- Manual: create, edit and delete a cat; check the menu list, the active cat and the 3D view after saving.

## Left to the builder

- Exact darkening amounts and colour constants.
- Chip and visual styling, matching the menu's existing look.
- Window sizing and position details.
