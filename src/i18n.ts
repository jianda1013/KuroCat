// KuroCat ships English only: strings live in locales/en-US.json and are looked up by dotted key.
import enUS from '../locales/en-US.json';

export type ShippedLocale = 'en-US';
export type LanguageSetting = ShippedLocale;

const CATALOG: Record<string, string> = {};

function flatten(prefix: string, obj: Record<string, unknown>, out: Record<string, string>): void {
  for (const [k, v] of Object.entries(obj)) {
    if (k === '_version') continue;
    const next = prefix ? `${prefix}.${k}` : k;
    if (typeof v === 'string') {
      out[next] = v;
    } else if (v && typeof v === 'object' && !Array.isArray(v)) {
      flatten(next, v as Record<string, unknown>, out);
    }
  }
}

flatten('', enUS, CATALOG);

export function isMacPlatform(): boolean {
  return typeof navigator !== 'undefined' && /Mac/i.test(navigator.platform || navigator.userAgent);
}

/** Kept for existing callers; the UI locale is always English. */
export function setActiveLocale(_setting?: string | null, _backendResolved?: string | null): ShippedLocale {
  if (typeof document !== 'undefined') {
    document.documentElement.lang = 'en';
  }
  return 'en-US';
}

export function getActiveLocale(): ShippedLocale {
  return 'en-US';
}

export function t(key: string, vars?: Record<string, string | number>): string {
  const raw = CATALOG[key] ?? key;
  if (!vars) return raw;
  let out = raw;
  for (const [k, v] of Object.entries(vars)) {
    out = out.replace(new RegExp(`\\{${k}\\}`, 'g'), String(v));
  }
  return out;
}

export function localizeBreedName(id: string, fallbackName: string, builtin?: boolean): string {
  if (builtin !== false) {
    const localized = CATALOG[`breeds.${id}`];
    if (localized) return localized;
  }
  return fallbackName;
}

export function applyDomTranslations(root: Document | HTMLElement = document): void {
  const resolveKey = (rawKey: string) =>
    rawKey === 'menu.toggle_lock' ? 'menu.toggle_lock_macos' : rawKey;

  root.querySelectorAll<HTMLElement>('[data-i18n]').forEach((el) => {
    const rawKey = el.dataset.i18n;
    if (!rawKey) return;
    el.textContent = t(resolveKey(rawKey));
  });
  root.querySelectorAll<HTMLElement>('[data-i18n-title]').forEach((el) => {
    const rawKey = el.dataset.i18nTitle;
    if (!rawKey) return;
    el.title = t(resolveKey(rawKey));
  });
}
