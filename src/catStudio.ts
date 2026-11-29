import { isLightColor, type CatSkinConfig } from './catSkins';

export type StudioPattern = 'solid' | 'tabby' | 'tuxedo' | 'bicolor' | 'calico' | 'siamese';
export type StudioFur = 'short' | 'fluffy';

export interface StudioState {
  name: string;
  /** #rrggbb */
  color: string;
  pattern: StudioPattern;
  socks: boolean;
  /** 0 (slim) .. 1 (chubby) */
  body: number;
  fur: StudioFur;
}

export type StudioField = keyof StudioState;

export const DEFAULT_STUDIO_STATE: StudioState = {
  name: '',
  color: '#151518',
  pattern: 'solid',
  socks: false,
  body: 0.5,
  fur: 'short',
};

export const STUDIO_PATTERNS: StudioPattern[] = ['solid', 'tabby', 'tuxedo', 'bicolor', 'calico', 'siamese'];

const WARM_WHITE = '#faf8f2';
const CREAM = '#f3e9d6';
const CALICO_ORANGE = '#e8913a';
const EYE_TOP = '#a8913a';
const EYE_BOTTOM = '#ecc864';
const CHUBBY_MIN = 0.85;
const CHUBBY_SPAN = 0.35;

/** Patterns whose legs are already white, so the socks toggle has no effect (paws are always white). */
export function patternHasFixedSocks(pattern: StudioPattern): boolean {
  return pattern === 'bicolor' || pattern === 'calico';
}

const PATTERN_OWNED_FIELDS = ['bellyBibColor', 'maskColor', 'calicoPatchColor', 'stripeColor'] as const;

function rgbOf(hex: string): [number, number, number] {
  const h = hex.slice(1);
  return [0, 2, 4].map((i) => parseInt(h.slice(i, i + 2), 16)) as [number, number, number];
}

function hexOf(r: number, g: number, b: number): string {
  return `#${[r, g, b].map((v) => Math.round(Math.max(0, Math.min(255, v))).toString(16).padStart(2, '0')).join('')}`;
}

export function toHexColor(css: string | undefined, fallback: string): string {
  if (!css) return fallback;
  const s = css.trim().toLowerCase();
  if (/^#[0-9a-f]{6}$/.test(s)) return s;
  if (/^#[0-9a-f]{3}$/.test(s)) return `#${s[1]}${s[1]}${s[2]}${s[2]}${s[3]}${s[3]}`;
  const m = s.match(/^rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)/);
  if (m) return hexOf(Number(m[1]), Number(m[2]), Number(m[3]));
  return fallback;
}

function darken(hex: string, amount: number): string {
  const [r, g, b] = rgbOf(hex);
  return hexOf(r * (1 - amount), g * (1 - amount), b * (1 - amount));
}

export function isDark(hex: string): boolean {
  const [r, g, b] = rgbOf(hex);
  return (0.299 * r + 0.587 * g + 0.114 * b) / 255 < 0.16;
}

function isSolidLike(p: StudioPattern): boolean {
  return p === 'solid' || p === 'tabby' || p === 'tuxedo';
}

/** Paw colour when socks are off: the leg colour, except siamese whose paws are points. */
function bareFootColor(skin: CatSkinConfig, pattern: StudioPattern): string {
  if (pattern === 'siamese') return skin.maskColor || skin.armColor || skin.furColor;
  return skin.armColor || skin.furColor;
}

function colorHome(skin: CatSkinConfig, pattern: StudioPattern): string | undefined {
  if (pattern === 'bicolor' || pattern === 'siamese') return skin.maskColor;
  if (pattern === 'calico') return skin.calicoPatchColor;
  return skin.furColor;
}

function normalizePattern(raw: string | undefined): StudioPattern {
  return (STUDIO_PATTERNS as string[]).includes(raw || '') ? (raw as StudioPattern) : 'solid';
}

export function studioStateFromSkin(skin: CatSkinConfig): StudioState {
  const pattern = normalizePattern(skin.pattern);
  const color = toHexColor(colorHome(skin, pattern), DEFAULT_STUDIO_STATE.color);
  const paw = toHexColor(skin.pawColor, '');
  const socks = patternHasFixedSocks(pattern)
    ? true
    : paw !== '' && paw !== toHexColor(bareFootColor(skin, pattern), '');
  const body = Math.max(0, Math.min(1, ((skin.bodyChubbiness ?? 1) - CHUBBY_MIN) / CHUBBY_SPAN));
  return {
    name: skin.name || '',
    color,
    pattern,
    socks,
    body,
    fur: skin.longHair ? 'fluffy' : 'short',
  };
}

function applyColorAndPattern(out: CatSkinConfig, c: string, pattern: StudioPattern): void {
  for (const f of PATTERN_OWNED_FIELDS) delete out[f];
  out.pattern = pattern;
  if (isSolidLike(pattern)) {
    out.furColor = out.armColor = out.earOuterColor = out.tailColor = out.tailTipColor = c;
    if (pattern === 'tabby') out.stripeColor = darken(c, 0.35);
    if (pattern === 'tuxedo') out.bellyBibColor = WARM_WHITE;
  } else if (pattern === 'bicolor') {
    out.furColor = out.armColor = out.tailColor = out.tailTipColor = WARM_WHITE;
    out.maskColor = out.earOuterColor = c;
  } else if (pattern === 'calico') {
    out.furColor = out.armColor = WARM_WHITE;
    out.maskColor = CALICO_ORANGE;
    out.calicoPatchColor = out.earOuterColor = out.tailColor = out.tailTipColor = c;
  } else {
    out.furColor = out.armColor = CREAM;
    out.maskColor = out.earOuterColor = out.tailColor = out.tailTipColor = c;
  }
  const base = out.furColor;
  out.furSecondaryColor = darken(base, 0.2);
  out.outlineColor = darken(base, 0.3);
  if (isDark(base)) {
    out.whiskerColor = 'rgba(240, 240, 244, 0.8)';
    out.noseColor = '#26262b';
  } else {
    out.whiskerColor = 'rgba(127, 114, 104, 0.7)';
    out.noseColor = '#ee9aa6';
  }
}

/**
 * Turns studio inputs into a skin. `base === null` means a new cat (every field is applied);
 * otherwise only fields behind `dirty` inputs are rewritten and everything else is kept as stored.
 */
export function buildSkinFromStudio(
  state: StudioState,
  base: CatSkinConfig | null,
  dirty: ReadonlySet<StudioField>,
  id: string,
): CatSkinConfig {
  const isNew = base === null;
  const touched = (f: StudioField) => isNew || dirty.has(f);
  const out: CatSkinConfig = isNew
    ? {
        id,
        name: '',
        emoji: '🐈',
        furColor: state.color,
        eyeColorTop: EYE_TOP,
        eyeColorBottom: EYE_BOTTOM,
        eyeCatchlight: true,
      }
    : { ...base, id };

  if (touched('name')) out.name = state.name.trim() || 'My Cat';
  const recolor = touched('color') || touched('pattern');
  if (recolor) applyColorAndPattern(out, state.color, state.pattern);
  if (recolor || touched('socks')) {
    const white = state.socks || patternHasFixedSocks(state.pattern);
    out.pawColor = white ? WARM_WHITE : bareFootColor(out, state.pattern);
    // Set paw details explicitly: once saved, Rust serializes unset Options as null, which the
    // renderer reads as "none" rather than "use the default".
    if (isLightColor(toHexColor(out.pawColor, WARM_WHITE))) {
      out.pawOutlineColor = out.outlineColor || '#524840';
      delete out.armCreaseColor;
    } else {
      out.armCreaseColor = 'rgba(216, 218, 222, 0.62)';
      delete out.pawOutlineColor;
    }
  }
  if (touched('body')) out.bodyChubbiness = CHUBBY_MIN + state.body * CHUBBY_SPAN;
  if (touched('fur')) {
    out.longHair = state.fur === 'fluffy';
    out.tailFluffy = state.fur === 'fluffy';
    out.whiskerLength = state.fur === 'fluffy' ? 1.2 : 1.0;
  }
  return out;
}
