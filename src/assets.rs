//! The files of web/, embedded at build time by build.rs: the gateway serves them, the core reads the translations.

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

// ---------------------------
//   get
// ---------------------------
/// An embedded file by its path under web/ ("i18n/en.json"): its bytes and entity tag.
pub fn get(name: &str) -> Option<(&'static [u8], &'static str)> {
    ASSETS
        .binary_search_by(|(path, _, _)| (*path).cmp(name))
        .ok()
        .map(|i| (ASSETS[i].1, ASSETS[i].2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_embedded_files() {
        let (bytes, tag) = get("i18n/en.json").unwrap();
        assert!(bytes.starts_with(b"{"));
        assert!(tag.starts_with('"') && tag.len() == 18);
        assert!(get("../Cargo.toml").is_none());
        assert!(ASSETS.windows(2).all(|w| w[0].0 < w[1].0), "sorted for the search");
    }

    /// The keys of an embedded translation.
    fn keys(language: &str) -> std::collections::BTreeSet<String> {
        let (bytes, _) = get(&format!("i18n/{language}.json")).unwrap_or_else(|| panic!("{language}.json is embedded"));
        let parsed: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(bytes).unwrap();
        assert!(parsed.values().all(serde_json::Value::is_string), "{language}: only texts");
        parsed.keys().cloned().collect()
    }

    #[test]
    fn every_language_has_every_text() {
        let english = keys("en");
        for language in crate::config::LANGUAGES {
            let found = keys(language);
            let missing: Vec<_> = english.difference(&found).collect();
            let extra: Vec<_> = found.difference(&english).collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "{language}: missing {missing:?}, extra {extra:?}"
            );
        }
    }

    #[test]
    fn the_page_uses_known_texts() {
        let english = keys("en");
        let call = regex::Regex::new(r#"(?:\bt\(|data-i18n=)"([a-z_]+\.[a-z_0-9]+)""#).unwrap();
        for (name, bytes, _) in ASSETS
            .iter()
            .filter(|(n, _, _)| std::path::Path::new(n).extension().is_some_and(|e| e == "js" || e == "html"))
        {
            let text = String::from_utf8_lossy(bytes);
            for found in call.captures_iter(&text) {
                assert!(english.contains(&found[1]), "{name}: {} has no English text", &found[1]);
            }
        }
    }
}
