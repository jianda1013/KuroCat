import { invoke } from '@tauri-apps/api/core';
import type { CatSkinConfig } from './catSkins';
import { applyDomTranslations } from './i18n';

applyDomTranslations();
const catId = new URLSearchParams(window.location.search).get('cat');
void invoke<CatSkinConfig[]>('get_cats').then((cats) => {
  console.log('[studio] cat', catId, cats.find((c) => c.id === catId) ?? null);
});
