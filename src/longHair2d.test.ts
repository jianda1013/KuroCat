import { describe, expect, it } from 'vitest';
import { furFringe, headFurColor, lightenHex, ruffColor } from './longHair2d';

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
