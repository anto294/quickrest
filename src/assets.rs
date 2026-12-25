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

    /// The scripts of the page share their names: of two functions with one name, the last one
    /// loaded takes the place of the other without a word.
    #[test]
    fn no_two_scripts_of_the_page_define_a_name() {
        let page = String::from_utf8_lossy(get("index.html").unwrap().0).into_owned();
        let scripts = regex::Regex::new(r#"src="/static/([a-z0-9/_-]+\.js)""#).unwrap();
        let named = regex::Regex::new(r"(?m)^(?:async )?(?:function\*?|const|let|class) +([A-Za-z_$][\w$]*)").unwrap();
        let mut defined = std::collections::BTreeMap::new();
        for script in scripts.captures_iter(&page) {
            let name = script[1].to_string();
            let (bytes, _) = get(&name).unwrap_or_else(|| panic!("{name} is embedded"));
            for found in named.captures_iter(&String::from_utf8_lossy(bytes)) {
                let other = defined.insert(found[1].to_string(), name.clone());
                assert!(other.is_none(), "{}: defined in {} and in {name}", &found[1], other.unwrap());
            }
        }
        assert!(defined.len() > 100, "the names were found: {}", defined.len());
    }

    /// What each script of the page is for is told where the parts of QuickRest are.
    #[test]
    fn every_script_is_in_the_documentation() {
        let told = include_str!("../docs/internals/architecture.md");
        let script = |name: &&str| !name.contains('/') && name.rsplit_once('.').is_some_and(|(_, kind)| kind == "js");
        let scripts = ASSETS.iter().map(|(name, _, _)| *name).filter(script);
        let missing: Vec<_> = scripts.filter(|name| !told.contains(&format!("`{name}`"))).collect();
        assert!(missing.is_empty(), "not in docs/internals/architecture.md: {missing:?}");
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
