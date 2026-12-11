//! Bundled 8-language translations with zero runtime disk dependency.

use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

pub const LANGUAGES: [&str; 8] = ["en", "de", "fr", "es", "it", "pt", "nl", "pl"];

const RAW_CATALOGS: [(&str, &str); 8] = [
    ("en", include_str!("../translations/en.json")),
    ("de", include_str!("../translations/de.json")),
    ("fr", include_str!("../translations/fr.json")),
    ("es", include_str!("../translations/es.json")),
    ("it", include_str!("../translations/it.json")),
    ("pt", include_str!("../translations/pt.json")),
    ("nl", include_str!("../translations/nl.json")),
    ("pl", include_str!("../translations/pl.json")),
];

struct I18nState {
    active: &'static str,
    catalogs: HashMap<&'static str, HashMap<String, String>>,
}

static STATE: LazyLock<RwLock<I18nState>> = LazyLock::new(|| {
    let mut catalogs = HashMap::with_capacity(RAW_CATALOGS.len());
    for (lang, raw) in RAW_CATALOGS {
        let map: HashMap<String, String> = serde_json::from_str(raw)
            .unwrap_or_else(|e| panic!("invalid bundled translation catalog {lang}.json: {e}"));
        catalogs.insert(lang, map);
    }
    let active = resolve_language(&crate::load_prefs().language);
    RwLock::new(I18nState { active, catalogs })
});

/// Language dropdown choices: `"auto"` plus the 8 bundled languages.
pub fn choices() -> Vec<(String, String)> {
    vec![
        ("auto".into(), "Auto".into()),
        ("en".into(), "English".into()),
        ("de".into(), "Deutsch".into()),
        ("fr".into(), "Français".into()),
        ("es".into(), "Español".into()),
        ("it".into(), "Italiano".into()),
        ("pt".into(), "Português".into()),
        ("nl".into(), "Nederlands".into()),
        ("pl".into(), "Polski".into()),
    ]
}

fn match_lang_code(raw: &str) -> Option<&'static str> {
    let prefix = raw
        .trim()
        .split(['_', '-', '.', '@'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    LANGUAGES.iter().copied().find(|&code| code == prefix)
}

fn resolve_from_env(setting: &str, env_values: [&str; 3]) -> &'static str {
    let trimmed = setting.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        if let Some(first) = env_values.into_iter().find(|v| !v.trim().is_empty())
            && let Some(code) = match_lang_code(first)
        {
            return code;
        }
        return "en";
    }
    match_lang_code(trimmed).unwrap_or("en")
}

/// Resolve a language setting (`"auto"` or language code) to one of [`LANGUAGES`],
/// falling back to `"en"`.
pub fn resolve_language(setting: &str) -> &'static str {
    let lc_all = std::env::var("LC_ALL").unwrap_or_default();
    let lc_messages = std::env::var("LC_MESSAGES").unwrap_or_default();
    let lang = std::env::var("LANG").unwrap_or_default();
    resolve_from_env(setting, [&lc_all, &lc_messages, &lang])
}

/// Update the active language immediately.
pub fn set_language(lang: &str) {
    let resolved = resolve_language(lang);
    let mut state = STATE.write().unwrap_or_else(|e| e.into_inner());
    state.active = resolved;
}

/// Reload the active language from persisted preferences (`settings.json`).
pub fn reload_prefs() {
    let pref_lang = crate::load_prefs().language;
    set_language(&pref_lang);
}

/// Return the currently active resolved language code (e.g. `"en"`, `"de"`).
pub fn current_language() -> String {
    let state = STATE.read().unwrap_or_else(|e| e.into_inner());
    state.active.to_string()
}

/// Look up a translation key in the active language, falling back to `"en"`,
/// then to `key` itself.
pub fn tr(key: &str) -> String {
    let state = STATE.read().unwrap_or_else(|e| e.into_inner());
    if let Some(val) = state
        .catalogs
        .get(state.active)
        .and_then(|cat| cat.get(key))
    {
        return val.clone();
    }
    if state.active != "en"
        && let Some(val) = state.catalogs.get("en").and_then(|cat| cat.get(key))
    {
        return val.clone();
    }
    key.to_string()
}

/// Look up a translation key and replace `{name}` placeholders using `pairs`.
pub fn trf(key: &str, pairs: &[(&str, &str)]) -> String {
    let mut text = tr(key);
    for (name, value) in pairs {
        let placeholder = format!("{{{name}}}");
        text = text.replace(&placeholder, value);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::Mutex;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn all_eight_catalogs_parse_and_match_english_keys() {
        let mut parsed: HashMap<&str, HashMap<String, String>> = HashMap::new();
        for (lang, raw) in RAW_CATALOGS {
            let map: HashMap<String, String> = serde_json::from_str(raw)
                .unwrap_or_else(|e| panic!("failed to parse {lang}.json: {e}"));
            assert!(!map.is_empty(), "{lang}.json must not be empty");
            parsed.insert(lang, map);
        }

        assert_eq!(parsed.len(), LANGUAGES.len());
        let en_keys: BTreeSet<&String> = parsed["en"].keys().collect();
        assert!(!en_keys.is_empty());

        for lang in LANGUAGES {
            let cat = &parsed[lang];
            for key in &en_keys {
                let val = cat
                    .get(*key)
                    .unwrap_or_else(|| panic!("missing key '{key}' in {lang}.json"));
                assert!(
                    !val.trim().is_empty(),
                    "empty translation for '{key}' in {lang}.json"
                );
            }
        }
    }

    #[test]
    fn choices_contains_auto_and_all_languages() {
        let list = choices();
        assert_eq!(list.len(), 9);
        assert_eq!(list[0], ("auto".to_string(), "Auto".to_string()));
        for lang in LANGUAGES {
            assert!(
                list.iter().any(|(code, _)| code == lang),
                "missing language {lang} in choices()"
            );
        }
    }

    #[test]
    fn resolve_language_handles_explicit_and_env_fallbacks() {
        assert_eq!(resolve_from_env("de", ["", "", ""]), "de");
        assert_eq!(resolve_from_env("FR_FR.UTF-8", ["", "", ""]), "fr");
        assert_eq!(resolve_from_env("pt-BR", ["", "", ""]), "pt");
        assert_eq!(resolve_from_env("unknown", ["", "", ""]), "en");

        assert_eq!(resolve_from_env("auto", ["de_DE.UTF-8", "fr_FR", "en_US"]), "de");
        assert_eq!(resolve_from_env("auto", ["", "es_ES.UTF-8", "pl_PL"]), "es");
        assert_eq!(resolve_from_env("auto", ["", "", "nl_NL.UTF-8"]), "nl");
        assert_eq!(resolve_from_env("auto", ["", "", "ja_JP.UTF-8"]), "en");
        assert_eq!(resolve_from_env("auto", ["", "", ""]), "en");
    }

    #[test]
    fn tr_and_trf_switch_languages_and_fallback() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = current_language();

        set_language("en");
        assert_eq!(current_language(), "en");
        assert_eq!(tr("settings"), "Settings");
        assert_eq!(tr("nonexistent_key_xyz"), "nonexistent_key_xyz");
        assert_eq!(trf("delay_secs", &[("n", "5")]), "5s");
        assert_eq!(
            trf("ocr_done", &[("n", "42")]),
            "OCR complete (42 chars)"
        );

        set_language("de");
        assert_eq!(current_language(), "de");
        assert_eq!(tr("settings"), "Einstellungen");
        assert_eq!(
            trf("ocr_done", &[("n", "42")]),
            "OCR abgeschlossen (42 Zeichen)"
        );

        set_language(&prev);
    }
}
