//! KuroCat ships English only. Strings live in `locales/en-US.json` and are looked up by
//! dotted key; the `locale` arguments are kept so call sites stay unchanged.
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub const DEFAULT_LOCALE: &str = "en-US";

const RAW_EN_US: &str = include_str!("../../locales/en-US.json");

fn flatten_json(prefix: &str, val: &Value, out: &mut BTreeMap<String, String>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if k == "_version" {
                    continue;
                }
                let next = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten_json(&next, v, out);
            }
        }
        Value::String(s) => {
            out.insert(prefix.to_string(), s.clone());
        }
        _ => {}
    }
}

fn catalog() -> &'static BTreeMap<String, String> {
    static INSTANCE: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        let val: Value = serde_json::from_str(RAW_EN_US).expect("embedded locale JSON must be valid");
        let mut map = BTreeMap::new();
        flatten_json("", &val, &mut map);
        map
    })
}

/// The persisted language setting is always English now.
pub fn normalize_language_setting(_raw: &str) -> String {
    DEFAULT_LOCALE.to_string()
}

/// The effective UI locale is always English.
pub fn effective_locale(_setting: &str) -> &'static str {
    DEFAULT_LOCALE
}

pub fn t(_locale: &str, key: &str) -> String {
    catalog().get(key).cloned().unwrap_or_else(|| key.to_string())
}

pub fn tf(locale: &str, key: &str, vars: &[(&str, String)]) -> String {
    let mut text = t(locale, key);
    for (name, value) in vars {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

/// Look up `key` without needing a locale.
pub fn ui(key: &str) -> String {
    t(DEFAULT_LOCALE, key)
}

/// Like [`ui`], substituting `{name}` placeholders.
pub fn uif(key: &str, vars: &[(&str, String)]) -> String {
    tf(DEFAULT_LOCALE, key, vars)
}

pub fn platform_click_through_key() -> &'static str {
    "tray.click_through_macos"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_catalog_loads_and_substitutes() {
        assert!(catalog().len() >= 80, "expected full desktop catalog");
        assert_eq!(effective_locale("ja-JP"), "en-US");
        assert_eq!(normalize_language_setting("zh-TW"), "en-US");
        assert_eq!(tf("auto", "toast.up_to_date", &[("ver", "1.2.3".into())]), "Up to date (v1.2.3)");
        assert_eq!(t("auto", "no.such.key"), "no.such.key");
    }
}
