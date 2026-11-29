import type { ResolvedSkin } from './catSkins';
import { isDark, toHexColor } from './catStudio';

export interface P2 {
  x: number;
  y: number;
}

export interface FringeOpts {
  /** Nominal tuft tip length (canvas units). */
  length: number;
  /** Arc length per tuft. */
  spacing: number;
  /** 1 = tips on the visual left of the walking direction (canvas y-down), -1 = right. */
  side: 1 | -1;
  seed?: number;
  /** Fixed tuft count. Pass it for animated outlines so tufts slide instead of re-indexing. */
  count?: number;
}

/** Deterministic jitter in [0.75, 1.25] — never random per frame, so fur doesn't shimmer. */
function jitter(i: number): number {
  const v = Math.sin(i * 12.9898) * 43758.5453;
  return 0.75 + (v - Math.floor(v)) * 0.5;
}

/** Point and unit tangent at arc length `d` along `path`. */
function sampleAt(path: readonly P2[], cum: number[], d: number): { p: P2; tx: number; ty: number } {
  let i = 1;
  while (i < path.length - 1 && cum[i] < d) i++;
  const a = path[i - 1];
  const b = path[i];
  const segLen = cum[i] - cum[i - 1] || 1;
  const u = Math.max(0, Math.min(1, (d - cum[i - 1]) / segLen));
  return {
    p: { x: a.x + (b.x - a.x) * u, y: a.y + (b.y - a.y) * u },
    tx: (b.x - a.x) / segLen,
    ty: (b.y - a.y) / segLen,
  };
}

/**
 * Zig-zag tuft outline along `path`: base, tip, base, tip, …, base. Starts and ends on the path.
 * Tips sit mid-interval, pushed out along the side normal by `length * jitter`.
 */
export function furFringe(path: readonly P2[], opts: FringeOpts): P2[] {
  if (path.length < 2) return [];
  const cum = [0];
  for (let i = 1; i < path.length; i++) {
    cum.push(cum[i - 1] + Math.hypot(path[i].x - path[i - 1].x, path[i].y - path[i - 1].y));
  }
  const total = cum[cum.length - 1];
  if (total <= 0) return [];
  const n = Math.max(1, Math.round(opts.count ?? total / opts.spacing));
  const seg = total / n;
  const seed = opts.seed ?? 0;
  const out: P2[] = [];
  for (let k = 0; k <= n; k++) {
    out.push(sampleAt(path, cum, k * seg).p);
    if (k === n) break;
    const { p, tx, ty } = sampleAt(path, cum, (k + 0.5) * seg);
    // Visual-left normal in a y-down canvas is (ty, -tx).
    const len = opts.length * jitter(k + seed * 101);
    out.push({ x: p.x + ty * opts.side * len, y: p.y - tx * opts.side * len });
  }
  return out;
}

/** Plume tail fringe geometry: base on the stroke edge, tips long enough to clear the outline. */
export function plumeFringe(tailW: number): { offset: number; length: number } {
  return { offset: tailW * 0.5, length: 12 };
}

/** Mixes a hex colour toward white: c + (255 - c) * amount. */
export function lightenHex(hex: string, amount: number): string {
  const h = toHexColor(hex, '#000000').slice(1);
  return `#${[0, 2, 4]
    .map((i) => {
      const c = parseInt(h.slice(i, i + 2), 16);
      return Math.round(c + (255 - c) * amount).toString(16).padStart(2, '0');
    })
    .join('')}`;
}

type RuffSkin = Pick<ResolvedSkin, 'pattern' | 'furColor' | 'bellyBibColor'>;
type HeadSkin = Pick<ResolvedSkin, 'pattern' | 'furColor' | 'maskColor'>;

/** Chest ruff colour: blends with the white on patterned cats, a lighter coat shade otherwise. */
export function ruffColor(s: RuffSkin): string {
  switch (s.pattern) {
    case 'tuxedo':
      return s.bellyBibColor || '#faf8f2';
    case 'bicolor':
    case 'calico':
      return s.furColor;
    case 'siamese':
      return lightenHex(s.furColor, 0.6);
    default: {
      const fur = toHexColor(s.furColor, '#151518');
      return lightenHex(fur, isDark(fur) ? 0.22 : 0.35);
    }
  }
}

/**
 * Colour of the head fringe and cheek fluff: the mask on bicolor (its mask covers the sides of the
 * head), the coat otherwise. Siamese masks are a face oval, so their head edge is the cream coat.
 */
export function headFurColor(s: HeadSkin): string {
  if (s.pattern === 'bicolor') return s.maskColor || s.furColor;
  return s.furColor;
}
