import { describe, expect, it } from 'vitest';
import { furFringe, headFurColor, lightenHex, plumeFringe, ruffColor } from './longHair2d';

const line = [
  { x: 0, y: 0 },
  { x: 100, y: 0 },
];

describe('furFringe', () => {
  it('is deterministic', () => {
    const opts = { length: 5, spacing: 10, side: 1 as const, seed: 3 };
    expect(furFringe(line, opts)).toEqual(furFringe(line, opts));
  });

  it('tuft count follows length', () => {
    const out = furFringe(line, { length: 5, spacing: 10, side: 1 });
    expect(out).toHaveLength(21);
    expect(out[0]).toEqual({ x: 0, y: 0 });
    expect(out[20]).toEqual({ x: 100, y: 0 });
  });

  it('tips point to the chosen side within jitter bounds', () => {
    for (const side of [1, -1] as const) {
      const out = furFringe(line, { length: 8, spacing: 10, side });
      for (let i = 1; i < out.length; i += 2) {
        const y = out[i].y;
        expect(Math.sign(y)).toBe(side === 1 ? -1 : 1);
        expect(Math.abs(y)).toBeGreaterThanOrEqual(8 * 0.75 - 1e-9);
        expect(Math.abs(y)).toBeLessThanOrEqual(8 * 1.25 + 1e-9);
      }
    }
  });

  it('different seeds give different tufts', () => {
    const a = furFringe(line, { length: 8, spacing: 10, side: 1, seed: 1 });
    const b = furFringe(line, { length: 8, spacing: 10, side: 1, seed: 2 });
    expect(a).not.toEqual(b);
  });

  it('tolerates tiny input', () => {
    expect(furFringe([], { length: 5, spacing: 10, side: 1 })).toEqual([]);
    expect(furFringe([{ x: 1, y: 1 }], { length: 5, spacing: 10, side: 1 })).toEqual([]);
  });
});

describe('lightenHex', () => {
  it('mixes toward white', () => {
    expect(lightenHex('#000000', 0.5)).toBe('#808080');
    expect(lightenHex('#ffffff', 0.3)).toBe('#ffffff');
  });
});

describe('ruffColor', () => {
  it('tuxedo uses the bib', () => {
    expect(ruffColor({ pattern: 'tuxedo', furColor: '#151518', bellyBibColor: '#faf8f2' })).toBe('#faf8f2');
  });
  it('calico uses its white body', () => {
    expect(ruffColor({ pattern: 'calico', furColor: '#faf8f2', bellyBibColor: null })).toBe('#faf8f2');
  });
  it('siamese is lighter than its cream body', () => {
    const c = ruffColor({ pattern: 'siamese', furColor: '#f3e9d6', bellyBibColor: null });
    const ch = (h: string, i: number) => parseInt(h.slice(1 + i * 2, 3 + i * 2), 16);
    for (let i = 0; i < 3; i++) expect(ch(c, i)).toBeGreaterThanOrEqual(ch('#f3e9d6', i));
    expect(c).not.toBe('#f3e9d6');
  });
  it('solid black gets a soft charcoal', () => {
    expect(ruffColor({ pattern: 'solid', furColor: '#151518', bellyBibColor: null })).toBe(lightenHex('#151518', 0.22));
  });
});

describe('headFurColor', () => {
  it('bicolor uses the mask', () => {
    expect(headFurColor({ pattern: 'bicolor', furColor: '#faf8f2', maskColor: '#6b4a3a' })).toBe('#6b4a3a');
  });
  it('siamese uses its cream body (its mask is a face oval that does not reach the head edge)', () => {
    expect(headFurColor({ pattern: 'siamese', furColor: '#f3e9d6', maskColor: '#4a382c' })).toBe('#f3e9d6');
  });
  it('tuxedo uses fur', () => {
    expect(headFurColor({ pattern: 'tuxedo', furColor: '#151518', maskColor: null })).toBe('#151518');
  });
});

describe('furFringe fixed count (no re-indexing as the body stretches)', () => {
  const stretched = (len: number) => [
    { x: 0, y: 0 },
    { x: len, y: 0 },
  ];

  it('uses the given count regardless of path length', () => {
    expect(furFringe(stretched(90), { length: 5, spacing: 10, side: 1, count: 9 })).toHaveLength(19);
    expect(furFringe(stretched(110), { length: 5, spacing: 10, side: 1, count: 9 })).toHaveLength(19);
  });

  it('a small stretch only slides tufts a little', () => {
    const a = furFringe(stretched(94), { length: 5, spacing: 10, side: 1, count: 9 });
    const b = furFringe(stretched(96), { length: 5, spacing: 10, side: 1, count: 9 });
    for (let i = 0; i < a.length; i++) {
      expect(Math.abs(a[i].x - b[i].x)).toBeLessThanOrEqual(2.01);
      expect(Math.abs(a[i].y - b[i].y)).toBeLessThan(1e-9);
    }
  });
});

describe('plumeFringe', () => {
  it('tuft peaks clear the tail outline so the silhouette is feathery', () => {
    for (const tailW of [24, 30, 36]) {
      const g = plumeFringe(tailW);
      const outlineRadius = (tailW + 3.4) / 2;
      // quadratic apex reaches half the tip length; the shortest jitter is 0.75
      expect(g.offset + g.length * 0.75 * 0.5).toBeGreaterThan(outlineRadius + 1);
    }
  });
});
