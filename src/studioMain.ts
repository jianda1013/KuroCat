import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { KuroCatEngine } from './catEngine';
import { DEFAULT_BUILTIN_CATS, type CatSkinConfig } from './catSkins';
import {
  DEFAULT_STUDIO_STATE,
  STUDIO_PATTERNS,
  buildSkinFromStudio,
  patternHasFixedSocks,
  studioStateFromSkin,
  type StudioField,
  type StudioFur,
  type StudioPattern,
  type StudioState,
} from './catStudio';
import { applyDomTranslations, t } from './i18n';

const PREVIEW_ID = 'studio-preview';
let builtinIds = new Set(DEFAULT_BUILTIN_CATS.map((c) => c.id));

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const canvas = $<HTMLCanvasElement>('studio-preview');
const headingEl = $<HTMLHeadingElement>('studio-heading');
const nameEl = $<HTMLInputElement>('studio-name');
const colorEl = $<HTMLInputElement>('studio-color');
const colorHexEl = $<HTMLSpanElement>('studio-color-hex');
const patternsEl = $<HTMLDivElement>('studio-patterns');
const socksEl = $<HTMLInputElement>('studio-socks');
const socksWrapEl = $<HTMLLabelElement>('studio-socks-wrap');
const socksHintEl = $<HTMLDivElement>('studio-socks-hint');
const bodyEl = $<HTMLInputElement>('studio-body');
const fursEl = $<HTMLDivElement>('studio-furs');
const errorEl = $<HTMLDivElement>('studio-error');
const deleteBtn = $<HTMLButtonElement>('studio-delete');
const cancelBtn = $<HTMLButtonElement>('studio-cancel');
const saveBtn = $<HTMLButtonElement>('studio-save');

const engine = new KuroCatEngine(canvas, { embedded: true });

let base: CatSkinConfig | null = null;
let state: StudioState = { ...DEFAULT_STUDIO_STATE };
let dirty = new Set<StudioField>();
let busy = false;

function chip(label: string, value: string, group: HTMLElement, onPick: (v: string) => void): void {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'chip';
  btn.dataset.value = value;
  btn.textContent = label;
  btn.addEventListener('click', () => onPick(value));
  group.appendChild(btn);
}

function syncChips(group: HTMLElement, value: string): void {
  for (const b of group.querySelectorAll<HTMLButtonElement>('.chip')) {
    b.setAttribute('aria-pressed', b.dataset.value === value ? 'true' : 'false');
  }
}

function renderForm(): void {
  nameEl.value = state.name;
  colorEl.value = state.color;
  colorHexEl.textContent = state.color.toUpperCase();
  syncChips(patternsEl, state.pattern);
  syncChips(fursEl, state.fur);
  const fixed = patternHasFixedSocks(state.pattern);
  socksEl.checked = fixed || state.socks;
  socksEl.disabled = fixed;
  socksWrapEl.classList.toggle('disabled', fixed);
  socksHintEl.classList.toggle('hidden', !fixed);
  bodyEl.value = String(Math.round(state.body * 100));
}

function updatePreview(): void {
  const skin = buildSkinFromStudio(state, base, dirty, PREVIEW_ID);
  engine.setCatAppearance(PREVIEW_ID, { ...skin, id: PREVIEW_ID, builtin: false });
}

function change<K extends StudioField>(field: K, value: StudioState[K]): void {
  state = { ...state, [field]: value };
  dirty.add(field);
  errorEl.textContent = '';
  renderForm();
  updatePreview();
}

async function load(catId: string | null): Promise<void> {
  let found: CatSkinConfig | undefined;
  if (catId) {
    const [cats, ids] = await Promise.all([
      invoke<CatSkinConfig[]>('get_cats').catch(() => [] as CatSkinConfig[]),
      invoke<string[]>('get_builtin_cat_ids').catch(() => [...builtinIds]),
    ]);
    builtinIds = new Set(ids);
    found = cats.find((c) => c.id === catId);
  }
  base = found ?? null;
  state = found ? studioStateFromSkin(found) : { ...DEFAULT_STUDIO_STATE };
  dirty = new Set();
  errorEl.textContent = '';
  headingEl.textContent = found ? t('studio.edit_title') : t('studio.title');
  if (found) {
    deleteBtn.textContent = builtinIds.has(found.id) ? t('studio.reset') : t('studio.delete');
    deleteBtn.classList.remove('hidden');
  } else {
    deleteBtn.classList.add('hidden');
  }
  renderForm();
  updatePreview();
}

async function closeWindow(): Promise<void> {
  await getCurrentWindow().close();
}

async function run(action: () => Promise<unknown>): Promise<void> {
  if (busy) return;
  busy = true;
  saveBtn.disabled = deleteBtn.disabled = true;
  try {
    await action();
    await closeWindow();
  } catch (err) {
    console.error('[studio]', err);
    errorEl.textContent = t('studio.save_error');
  } finally {
    busy = false;
    saveBtn.disabled = deleteBtn.disabled = false;
  }
}

function init(): void {
  applyDomTranslations();
  for (const p of STUDIO_PATTERNS) {
    chip(t(`studio.pattern_${p}`), p, patternsEl, (v) => change('pattern', v as StudioPattern));
  }
  for (const f of ['short', 'fluffy'] as const) {
    chip(t(`studio.fur_${f}`), f, fursEl, (v) => change('fur', v as StudioFur));
  }
  nameEl.placeholder = t('studio.name_placeholder');
  nameEl.addEventListener('input', () => {
    state = { ...state, name: nameEl.value };
    dirty.add('name');
  });
  colorEl.addEventListener('input', () => change('color', colorEl.value.toLowerCase()));
  socksEl.addEventListener('change', () => change('socks', socksEl.checked));
  bodyEl.addEventListener('input', () => change('body', Number(bodyEl.value) / 100));

  saveBtn.addEventListener('click', () =>
    run(() =>
      invoke('save_studio_cat', {
        cat: buildSkinFromStudio(state, base, dirty, base?.id ?? ''),
        isNew: base === null,
      }),
    ),
  );
  deleteBtn.addEventListener('click', () => {
    if (base) {
      const id = base.id;
      void run(() => invoke('delete_studio_cat', { id }));
    }
  });
  cancelBtn.addEventListener('click', () => void closeWindow());
  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') void closeWindow();
  });

  void listen<string | null>('kuro-studio-load', (ev) => void load(ev.payload ?? null));

  engine.resize();
  engine.start();
  void load(new URLSearchParams(window.location.search).get('cat'));
}

init();
