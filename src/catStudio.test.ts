import { describe, expect, it } from 'vitest';
import { resolveCustomSkin, type CatSkinConfig } from './catSkins';
import {
  DEFAULT_STUDIO_STATE,
  buildSkinFromStudio,
  studioStateFromSkin,
  toHexColor,
  type StudioPattern,
  type StudioState,
} from './catStudio';

const WARM_WHITE = '#faf8f2';

function newCat(over: Partial<StudioState>): CatSkinConfig {
  return buildSkinFromStudio({ ...DEFAULT_STUDIO_STATE, name: 'Mochi', ...over }, null, new Set(), '');
}

describe('buildSkinFromStudio — new cats', () => {
  it('new tuxedo sets bib and white paws', () => {
    const s = newCat({ color: '#151518', pattern: 'tuxedo', socks: true });
    expect(s.furColor).toBe('#151518');
    expect(s.bellyBibColor).toBe(WARM_WHITE);
    expect(s.pawColor).toBe(WARM_WHITE);
    expect(s.noseColor).toBe('#26262b');
    expect(s.pattern).toBe('tuxedo');
    expect(s.name).toBe('Mochi');
  });

  it('calico puts picked colour on dark patch', () => {
    const s = newCat({ color: '#3a2a22', pattern: 'calico' });
    expect(s.furColor).toBe(WARM_WHITE);
    expect(s.maskColor).toBe('#e8913a');
    expect(s.calicoPatchColor).toBe('#3a2a22');
  });

  it('bicolor puts picked colour on mask', () => {
    const s = newCat({ color: '#6b4a3a', pattern: 'bicolor' });
    expect(s.maskColor).toBe('#6b4a3a');
    expect(s.furColor).toBe(WARM_WHITE);
  });

  it('siamese uses cream base', () => {
    const s = newCat({ color: '#4a3a30', pattern: 'siamese' });
    expect(s.furColor).toBe('#f3e9d6');
    expect(s.maskColor).toBe('#4a3a30');
  });

  it('socks off paws match legs', () => {
    const s = newCat({ color: '#d98a3a', pattern: 'solid', socks: false });
    expect(s.pawColor).toBe(s.armColor);
  });

  it('body slider maps to chubbiness', () => {
    expect(newCat({ body: 0 }).bodyChubbiness).toBeCloseTo(0.85);
    expect(newCat({ body: 1 }).bodyChubbiness).toBeCloseTo(1.2);
  });

  it('light coat gets pink nose', () => {
    expect(newCat({ color: '#f2e8d8' }).noseColor).toBe('#ee9aa6');
  });

  it('empty name falls back to My Cat', () => {
    expect(newCat({ name: '   ' }).name).toBe('My Cat');
  });
});

describe('buildSkinFromStudio — editing', () => {
  const tuxedo = newCat({ color: '#151518', pattern: 'tuxedo', socks: true });
  const calico = newCat({ color: '#3a2a22', pattern: 'calico' });

  it('switching tuxedo to solid clears bib', () => {
    const s = buildSkinFromStudio(
      { ...studioStateFromSkin(tuxedo), pattern: 'solid' },
      tuxedo,
      new Set(['pattern']),
      'mochi',
    );
    expect(s.bellyBibColor).toBeUndefined();
  });

  it('switching calico to solid clears mask and patch', () => {
    const s = buildSkinFromStudio(
      { ...studioStateFromSkin(calico), pattern: 'solid' },
      calico,
      new Set(['pattern']),
      'mochi',
    );
    expect(s.maskColor).toBeUndefined();
    expect(s.calicoPatchColor).toBeUndefined();
  });

  it('untouched save preserves base', () => {
    const base: CatSkinConfig = {
      ...tuxedo,
      id: 'mochi',
      whiskerColor: 'rgba(1, 2, 3, 0.5)',
      eyeScale: 1.15,
      spots: [{ part: 'head', x: 0, y: 0, rx: 0.2, ry: 0.2, color: '#ffffff' }],
    };
    const s = buildSkinFromStudio(studioStateFromSkin(base), base, new Set(), 'mochi');
    expect(s).toEqual(base);
  });

  it('changing only body leaves colours', () => {
    const base: CatSkinConfig = { ...tuxedo, id: 'mochi', whiskerColor: 'rgba(1, 2, 3, 0.5)' };
    const s = buildSkinFromStudio({ ...studioStateFromSkin(base), body: 1 }, base, new Set(['body']), 'mochi');
    expect(s).toEqual({ ...base, bodyChubbiness: s.bodyChubbiness });
    expect(s.bodyChubbiness).toBeCloseTo(1.2);
  });
});

describe('toHexColor', () => {
  it('handles rgb and short hex', () => {
    expect(toHexColor('rgba(240, 240, 244, 0.8)', '#000000')).toBe('#f0f0f4');
    expect(toHexColor('#abc', '#000000')).toBe('#aabbcc');
    expect(toHexColor(undefined, '#123456')).toBe('#123456');
  });
});

describe('studioStateFromSkin', () => {
  const patterns: StudioPattern[] = ['solid', 'tabby', 'tuxedo', 'bicolor', 'calico', 'siamese'];
  for (const pattern of patterns) {
    it(`round trip ${pattern}`, () => {
      for (const socks of [true, false]) {
        const st: StudioState = { name: 'Mochi', color: '#5a3c2e', pattern, socks, body: 0.3, fur: 'fluffy' };
        const back = studioStateFromSkin(buildSkinFromStudio(st, null, new Set(), ''));
        // bicolor/calico already have white legs: socks are always on for them.
        const expectedSocks = pattern === 'bicolor' || pattern === 'calico' ? true : socks;
        expect({ ...back, body: 0 }).toEqual({ ...st, socks: expectedSocks, body: 0 });
        expect(back.body).toBeCloseTo(0.3);
      }
    });
  }

  it('reads the tuxedo cat made earlier', () => {
    const myTuxedo = {
      id: 'my-tuxedo',
      name: 'My Tuxedo',
      furColor: '#151518',
      pattern: 'tuxedo',
      bellyBibColor: '#f6f3ea',
      tailFluffy: false,
      eyeColorTop: '#a8913a',
      armColor: '#151518',
      pawColor: '#f6f3ea',
      bodyChubbiness: 0.92,
    } as CatSkinConfig;
    const st = studioStateFromSkin(myTuxedo);
    expect(st).toMatchObject({ pattern: 'tuxedo', color: '#151518', socks: true, fur: 'short' });
  });
});

describe('paw details survive saving (Rust sends null for unset Options)', () => {
  it('white socks get an explicit paw outline and no crease', () => {
    const s = newCat({ color: '#151518', pattern: 'tuxedo', socks: true });
    expect(s.pawOutlineColor).toBeTruthy();
    expect(s.armCreaseColor).toBeUndefined();
  });

  it('dark bare paws get an explicit crease line and no outline', () => {
    const s = newCat({ color: '#151518', pattern: 'solid', socks: false });
    expect(s.armCreaseColor).toBe('rgba(216, 218, 222, 0.62)');
    expect(s.pawOutlineColor).toBeUndefined();
  });
});

describe('longHair', () => {
  it('fluffy sets longHair and tailFluffy', () => {
    const s = newCat({ fur: 'fluffy' });
    expect(s.longHair).toBe(true);
    expect(s.tailFluffy).toBe(true);
    expect(s.whiskerLength).toBe(1.2);
  });

  it('short clears longHair', () => {
    const s = newCat({ fur: 'short' });
    expect(s.longHair).toBe(false);
    expect(s.tailFluffy).toBe(false);
  });

  it('old tailFluffy-only cat reads as short and saves unchanged', () => {
    const base: CatSkinConfig = { ...newCat({ fur: 'short' }), id: 'old', tailFluffy: true };
    delete base.longHair;
    const st = studioStateFromSkin(base);
    expect(st.fur).toBe('short');
    expect(buildSkinFromStudio(st, base, new Set(), 'old')).toEqual(base);
  });

  it('resolveCustomSkin defaults longHair to false', () => {
    const raw = newCat({});
    delete raw.longHair;
    expect(resolveCustomSkin(raw).longHair).toBe(false);
  });
});
