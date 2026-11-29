# Longhair cats (2D) — design

Date: 2026-11-30

## Intent

The Cat Studio's "Fluffy" option should produce a real longhair cat, like a British Longhair, Persian
or Maine Coon. Today it only makes the tail slightly bushier and the whiskers longer, which the user
said is not what they meant by "furry". The user runs the 2D renderer (`renderMode: "2d"`).

## What the user chose

The four features were picked in the visual companion; ear tufts were left out.

1. **Fuzzy outline:** the body and head get a soft, tufted edge instead of a clean line.
2. **Chest ruff / mane:** a big fluffy bib that sticks out past the neck.
3. **Fluffy cheeks:** fur tufts flaring out from the sides of the face.
4. **Plume tail:** a thick, feathery tail.

The user also approved these proposals:

- Studio "Fluffy" turns on all four together. There are no per-feature toggles.
- **Ruff colour:** tuxedo, bicolor and calico use their white (`bellyBibColor`, or `furColor` for the
  white-bodied patterns), so the ruff blends with the bib. Solid and tabby use the coat colour
  lightened a few shades. A black longhair gets a soft charcoal ruff, not a cream one. **Siamese**
  lightens its cream body (`furColor`), not its points, so the ruff comes out near-white like a real
  Himalayan. *(My call, from the builder check.)*
- Cheeks and outline tufts match **the colour painted on that part of the cat**. Only the shape changes.
  - The **body** fringe uses `furColor`.
  - The **head** fringe and the **cheeks** use the head colour: `maskColor` for bicolor and siamese
    (whose masks cover the upper head and the sides of the face), and `furColor` for everything else,
    calico included.
  - The fringe is therefore drawn in two runs, head and body, split at the neck. *(My call: white tufts
    around a dark mask would look wrong.)*
  - The crown curve between the ears gets **no** fringe, so it doesn't read as the ear tufts the user
    ruled out. *(My call.)*
- The plume tail replaces today's bushy tail and is much thicker, with a feathery edge.
- **2D only.** In 3D, longhair cats keep today's bushier tail (`tailFluffy`).
- **Fur follows the body:** breathing, head tilt and typing lean. There is no independent fur motion.
- Built-in cats are unchanged.

## Goals

- Every studio pattern and colour renders as a believable longhair in 2D when Fluffy is on.
- The fur is **stable**: tufts never shimmer or jump between frames, because they are deterministic,
  not random per frame.
- No noticeable frame-time cost. The engine is perf-tuned (no shadow blur, idle pacing).

## Non-goals

- Longhair in 3D.
- Ear tufts.
- Per-feature toggles or a fur-length slider.
- Independent fur physics (wind, sway).

## Anti-goals

- Changing how any existing cat looks, including built-ins, cats made over MCP, and studio cats saved before this change.
- A spiky or "hedgehog" look. Tufts must read as soft fur in the app's cartoon style.

## Approaches considered

- **Procedural vector tufts in the existing 2D draw code (chosen).** The fur is generated from the
  same silhouette points the body path already uses, so it deforms with the cat for free and works
  for any colour.
- **Pre-drawn fur images overlaid:** rejected. Cats can be any colour, and images can't follow the
  body as it bends.
- **Drawing the fur once to an offscreen canvas and reusing it:** rejected. The silhouette changes every frame.
- **Individual hair strokes:** rejected. It clashes with the cartoon style and costs much more per frame.

## Design

### Data

- A new optional skin field **`longHair: boolean`** goes in TS `CatSkinConfig` (`src/catSkins.ts`), in
  `ResolvedSkin` (resolved to `false` when absent), in Rust `CatSkinConfig` (`src-tauri/src/cats.rs`,
  `#[serde(default)] long_hair: Option<bool>`), and in the MCP schema guide and tool enum docs
  (`cats.rs` `cat_schema_guide`, `mcp.rs` cat schema).
- It is a separate flag from `tailFluffy`, because the built-in Ragdoll already has `tailFluffy: true`
  and must not become longhair.

### Studio mapping (`src/catStudio.ts`)

- Fur set to **Fluffy** sets `longHair = true`, `tailFluffy = true` (for 3D) and `whiskerLength = 1.2`.
  **Short** sets `longHair = false`, `tailFluffy = false` and `whiskerLength = 1.0`.
- **Reverse inference:** `fur = longHair ? 'fluffy' : 'short'`, so the selected chip always matches what
  the preview shows. Studio cats saved before this change (`tailFluffy` only), and MCP cats with
  `tailFluffy`, open as "Short" and look exactly as before. Choosing Fluffy makes them longhair.
  Untouched fields are still never rewritten. *(My call, from the builder check: a highlighted
  "Fluffy" chip on a short-haired preview would be contradictory.)*

### Rendering (`src/catEngine.ts` custom-skin path only)

All four features apply only when `this.customSkin?.longHair` is true.

- **New module `src/longHair2d.ts` (pure, unit-testable):**
  - `furFringe(points, opts) → Vec2[]`: given a polyline along the silhouette and its outward side,
    returns a zig-zag tuft outline. Tuft count is proportional to the arc length, and tufts alternate
    between base and tip. Tip length is `opts.length` scaled by a deterministic per-index jitter
    (hash of the tuft index, ±25%). The result is identical for identical input.
  - `ruffColor(skin) → string`, `headFurColor(skin) → string` and `lightenHex(hex, amount) → string`,
    implementing the colour rules above.
- **Fuzzy outline:** after the body is filled, the outer edge gets a fringe. The fringe runs along
  `leftPts`/`rightPts` from the top of the sides (not the crown curve) down to just above the hind
  paws, in two runs: a head run in `headFurColor` and a body run in `furColor`. Tip length is about 5px
  in the engine's canvas units. Each run is stroked with the same outline colour and width as the body. The fringe is drawn **before** the body fill so the inner
  tuft bases are covered and only the tips show past the edge. The same fringe follows
  `headTilt`, because it is built from the already-tilted points.
- **Chest ruff:** a tufted fan anchored at the neck (between the head bottom and upper chest, around
  spine `t` 0.30–0.45), wider than the neck. It is drawn after the coat pattern so it overlaps the bib,
  and before the arms and paws so they stay in front. The colour comes from `ruffColor`.
- **Fluffy cheeks:** two tufted flares on the left and right jaw, rotating with `headTilt`, in
  `headFurColor`. They are drawn behind the face features (eyes, nose, mouth) and in front of the body.
- **Plume tail:** when `longHair` is on, the tail stroke width is about 30, up from 20 for `tailFluffy`.
  A `furFringe` is drawn along both sides of the tail's Bézier, sampled at about 12 points, with
  `tailColor` at the base blending to `tailTipColor` at the tip. It replaces the current fluffy tip ellipse.
- **Peek, scruff and sleep:** these must still look right. Fringe points come from the same deformed
  silhouette, so no special cases are expected; the builder verifies this visually.

### Studio preview

- No studio UI changes. "Fluffy" already exists, and the preview automatically shows the new look
  because it uses the same 2D engine.

## Testing

- **Unit tests (Vitest):**
  - `furFringe`: deterministic output, tuft count scales with length, tips lie outward within jitter
    bounds, empty input is safe.
  - `ruffColor` and `headFurColor`: for each pattern, including siamese → near-white ruff and
    bicolor → mask-coloured head fur.
  - `lightenHex`.
  - Studio mapping: Fluffy and Short set and clear `longHair`. Reverse inference reads an old cat with
    only `tailFluffy` as "short", and an untouched save leaves it unchanged.
- **Rust:** serde round-trip keeps `longHair`.
- **Visual check:** render `studio.html` in a browser through Vite (`npm run dev`). New-cat mode needs
  no Tauri calls. Screenshot a longhair tuxedo, solid black and calico next to the short-haired versions.
- **Regression:** a short-haired cat and the built-in black/ragdoll render as before. Compare
  screenshots before and after.

## Left to the builder

- Exact tuft counts, sizes and jitter amounts, tuned visually within "soft, not spiky".
- Exact ruff and cheek anchor offsets per face shape (`faceShape`, `headWidth`, `jawSquareness`).
- The lighten amount for the ruff on dark coats.
