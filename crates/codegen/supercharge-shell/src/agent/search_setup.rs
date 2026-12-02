//! `/search_setup`: the web-search provider keys and domain policy in `[toolset.web_search]`.
//!
//! Exa runs first, Linkup is the fallback, and the domain policy is authoritative for both;
//! see `supercharge_tools::implementations::web_search::router`.

use std::path::Path;

use supercharge_sampling_types::MAX_WEB_SEARCH_DOMAINS;

const SECTION: &str = "web_search";
const MAX_KEY_LEN: usize = 512;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebSearchSetup {
    pub exa_api_key: Option<String>,
    pub linkup_api_key: Option<String>,
    pub allowed_domains: Option<Vec<String>>,
    pub excluded_domains: Option<Vec<String>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WebSearchSetupError {
    /// An allowlist and a blocklist cannot both be set; the search API rejects the pair.
    BothDomainPolicies,
    KeyTooLong(&'static str),
    TooManyDomains(&'static str),
    Io(String),
}

impl std::fmt::Display for WebSearchSetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BothDomainPolicies => write!(
                f,
                "a domain allowlist and blocklist are mutually exclusive"
            ),
            Self::KeyTooLong(field) => write!(f, "{field} is longer than {MAX_KEY_LEN} bytes"),
            Self::TooManyDomains(field) => write!(
                f,
                "{field} takes at most {MAX_WEB_SEARCH_DOMAINS} domains"
            ),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for WebSearchSetupError {}

impl From<std::io::Error> for WebSearchSetupError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl WebSearchSetup {
    /// Trim, drop blanks, dedupe case-insensitively, and keep input order.
    pub fn normalize(mut self) -> Self {
        self.exa_api_key = normalize_key(self.exa_api_key);
        self.linkup_api_key = normalize_key(self.linkup_api_key);
        self.allowed_domains = normalize_domains(self.allowed_domains);
        self.excluded_domains = normalize_domains(self.excluded_domains);
        self
    }

    pub fn is_empty(&self) -> bool {
        self.exa_api_key.is_none()
            && self.linkup_api_key.is_none()
            && self.allowed_domains.is_none()
            && self.excluded_domains.is_none()
    }

    /// One line per configured knob, for the toast after saving.
    pub fn summary(&self) -> String {
        if self.is_empty() {
            return "Web search providers cleared; the /models backend is used.".to_owned();
        }
        let mut parts = Vec::new();
        if let Some(_key) = &self.exa_api_key {
            parts.push("Exa primary".to_owned());
        }
        if let Some(_key) = &self.linkup_api_key {
            parts.push(if self.exa_api_key.is_some() {
                "Linkup fallback"
            } else {
                "Linkup primary"
            }
            .to_owned());
        }
        if parts.is_empty() {
            parts.push("no search provider key".to_owned());
        }
        match (&self.allowed_domains, &self.excluded_domains) {
            (Some(domains), _) => parts.push(format!("{} allowed", domains.len())),
            (None, Some(domains)) => parts.push(format!("{} blocked", domains.len())),
            (None, None) => {}
        }
        format!("Web search saved: {}.", parts.join(", "))
    }
}

fn normalize_key(key: Option<String>) -> Option<String> {
    key.map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty())
}

fn normalize_domains(domains: Option<Vec<String>>) -> Option<Vec<String>> {
    let mut seen = std::collections::HashSet::new();
    let domains: Vec<String> = domains
        .unwrap_or_default()
        .into_iter()
        .map(|domain| domain.trim().to_lowercase())
        .filter(|domain| !domain.is_empty())
        .filter(|domain| seen.insert(domain.clone()))
        .collect();
    (!domains.is_empty()).then_some(domains)
}

/// Split a comma- or whitespace-separated list typed into the wizard.
pub fn parse_domains(text: &str) -> Vec<String> {
    text.split([',', ' ', '\t', '\n'])
        .map(str::trim)
        .filter(|domain| !domain.is_empty())
        .map(str::to_owned)
        .collect()
}

fn validate(setup: &WebSearchSetup) -> Result<(), WebSearchSetupError> {
    if let Some(key) = &setup.exa_api_key
        && key.len() > MAX_KEY_LEN
    {
        return Err(WebSearchSetupError::KeyTooLong("Exa API key"));
    }
    if let Some(key) = &setup.linkup_api_key
        && key.len() > MAX_KEY_LEN
    {
        return Err(WebSearchSetupError::KeyTooLong("Linkup API key"));
    }
    if setup.allowed_domains.is_some() && setup.excluded_domains.is_some() {
        return Err(WebSearchSetupError::BothDomainPolicies);
    }
    if setup
        .allowed_domains
        .as_ref()
        .is_some_and(|domains| domains.len() > MAX_WEB_SEARCH_DOMAINS)
    {
        return Err(WebSearchSetupError::TooManyDomains("allowed_domains"));
    }
    if setup
        .excluded_domains
        .as_ref()
        .is_some_and(|domains| domains.len() > MAX_WEB_SEARCH_DOMAINS)
    {
        return Err(WebSearchSetupError::TooManyDomains("excluded_domains"));
    }
    Ok(())
}

fn table_for_mut<'a>(
    document: &'a mut toml_edit::DocumentMut,
    key: &str,
) -> &'a mut toml_edit::Table {
    document
        .entry(key)
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .expect("entry always inserts a table")
}

/// Write the four keys, replacing whatever the previous setup had.
/// Removing the last key drops `[toolset.web_search]` and then an empty `[toolset]`, so a
/// cleared setup leaves no empty table behind.
pub fn persist_web_search_setup(setup: &WebSearchSetup) -> Result<(), WebSearchSetupError> {
    persist_web_search_setup_at(&crate::util::config::user_config_path(), setup)
}

pub fn persist_web_search_setup_at(
    path: &Path,
    setup: &WebSearchSetup,
) -> Result<(), WebSearchSetupError> {
    let setup = setup.clone().normalize();
    validate(&setup)?;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut document = match crate::util::config::read_to_string_or_empty(path)? {
        content if content.trim().is_empty() => toml_edit::DocumentMut::new(),
        content => content
            .parse::<toml_edit::DocumentMut>()
            .map_err(|error| WebSearchSetupError::Io(error.to_string()))?,
    };

    let toolset = table_for_mut(&mut document, "toolset");
    let section = toolset
        .entry(SECTION)
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .ok_or_else(|| {
            WebSearchSetupError::Io("[toolset.web_search] is not a table".to_owned())
        })?;

    for key in [
        "exa_api_key",
        "linkup_api_key",
        "allowed_domains",
        "excluded_domains",
    ] {
        section.remove(key);
    }
    if let Some(key) = &setup.exa_api_key {
        section["exa_api_key"] = toml_edit::value(key.as_str());
    }
    if let Some(key) = &setup.linkup_api_key {
        section["linkup_api_key"] = toml_edit::value(key.as_str());
    }
    let domains = [
        ("allowed_domains", setup.allowed_domains.as_ref()),
        ("excluded_domains", setup.excluded_domains.as_ref()),
    ];
    for (key, list) in domains {
        let Some(list) = list else { continue };
        let mut array = toml_edit::Array::new();
        for domain in list {
            array.push(domain.as_str());
        }
        section[key] = toml_edit::value(array);
    }

    if section.is_empty() {
        document["toolset"]
            .as_table_mut()
            .expect("toolset is a table")
            .remove(SECTION);
        if document["toolset"]
            .as_table()
            .is_some_and(toml_edit::Table::is_empty)
        {
            document.remove("toolset");
        }
    }

    crate::util::config::atomic_write_string(path, &document.to_string())?;
    Ok(())
}

/// What the wizard prefills from the merged config; env overrides are not shown.
pub fn load_existing_web_search_setup() -> WebSearchSetup {
    let Some(section) = crate::config::load_effective_config()
        .ok()
        .as_ref()
        .and_then(|config: &toml::Value| {
            let toolset = config.get("toolset")?;
            toolset.get(SECTION).cloned()
        })
    else {
        return WebSearchSetup::default();
    };
    let key = |name: &str| -> Option<String> {
        section
            .get(name)
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let domains = |name: &str| -> Option<Vec<String>> {
        let list = section.get(name)?.as_array()?;
        Some(
            list.iter()
                .filter_map(|value| value.as_str())
                .map(str::to_owned)
                .collect(),
        )
    };
    WebSearchSetup {
        exa_api_key: key("exa_api_key"),
        linkup_api_key: key("linkup_api_key"),
        allowed_domains: domains("allowed_domains"),
        excluded_domains: domains("excluded_domains"),
    }
    .normalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("search-setup-{name}-{nanos}.toml"))
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn writes_keys_and_preserves_unrelated_config() {
        let path = temp_path("preserve");
        std::fs::write(&path, "[ui]\ncompact_mode = true\n").unwrap();
        persist_web_search_setup_at(
            &path,
            &WebSearchSetup {
                exa_api_key: Some("  exa-key  ".into()),
                linkup_api_key: Some("linkup-key".into()),
                allowed_domains: Some(vec!["Docs.RS".into(), "docs.rs".into(), "".into()]),
                excluded_domains: None,
            },
        )
        .unwrap();
        let written = read(&path);
        assert!(written.contains("compact_mode = true"), "{written}");
        assert!(written.contains("[toolset.web_search]"), "{written}");
        assert!(written.contains(r#"exa_api_key = "exa-key""#), "{written}");
        assert!(written.contains(r#"linkup_api_key = "linkup-key""#), "{written}");
        assert!(written.contains(r#"allowed_domains = ["docs.rs"]"#), "{written}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn replacing_switches_domain_policy_and_drops_stale_keys() {
        let path = temp_path("replace");
        std::fs::write(
            &path,
            "[toolset.web_search]\nexa_api_key = \"old\"\nallowed_domains = [\"a.com\"]\n",
        )
        .unwrap();
        persist_web_search_setup_at(
            &path,
            &WebSearchSetup {
                excluded_domains: Some(vec!["b.com".into()]),
                ..WebSearchSetup::default()
            },
        )
        .unwrap();
        let written = read(&path);
        assert!(!written.contains("exa_api_key"), "{written}");
        assert!(!written.contains("allowed_domains"), "{written}");
        assert!(written.contains(r#"excluded_domains = ["b.com"]"#), "{written}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn clearing_every_key_removes_the_section_and_empty_toolset() {
        let path = temp_path("clear");
        std::fs::write(
            &path,
            "[toolset.web_search]\nexa_api_key = \"old\"\n\n[ui]\ncompact_mode = true\n",
        )
        .unwrap();
        persist_web_search_setup_at(&path, &WebSearchSetup::default()).unwrap();
        let written = read(&path);
        assert!(!written.contains("web_search"), "{written}");
        assert!(!written.contains("[toolset]"), "{written}");
        assert!(written.contains("compact_mode = true"), "{written}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn clearing_keeps_sibling_toolset_tables() {
        let path = temp_path("sibling");
        std::fs::write(
            &path,
            "[toolset.web_search]\nexa_api_key = \"old\"\n\n[toolset.web_fetch]\nallow_local = true\n",
        )
        .unwrap();
        persist_web_search_setup_at(&path, &WebSearchSetup::default()).unwrap();
        let written = read(&path);
        assert!(!written.contains("web_search"), "{written}");
        assert!(written.contains("allow_local = true"), "{written}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rejects_both_domain_policies_and_oversized_input() {
        let path = temp_path("invalid");
        let both = WebSearchSetup {
            allowed_domains: Some(vec!["a.com".into()]),
            excluded_domains: Some(vec!["b.com".into()]),
            ..WebSearchSetup::default()
        };
        assert_eq!(
            persist_web_search_setup_at(&path, &both),
            Err(WebSearchSetupError::BothDomainPolicies)
        );
        let too_many = WebSearchSetup {
            allowed_domains: Some(vec!["a".into(), "b".into(), "c".into(), "d".into(), "e".into(), "f".into()]),
            ..WebSearchSetup::default()
        };
        assert_eq!(
            persist_web_search_setup_at(&path, &too_many),
            Err(WebSearchSetupError::TooManyDomains("allowed_domains"))
        );
        let long_key = WebSearchSetup {
            exa_api_key: Some("k".repeat(MAX_KEY_LEN + 1)),
            ..WebSearchSetup::default()
        };
        assert_eq!(
            persist_web_search_setup_at(&path, &long_key),
            Err(WebSearchSetupError::KeyTooLong("Exa API key"))
        );
        assert!(!path.exists(), "a rejected setup must not create the file");
    }

    #[test]
    fn summary_names_the_active_providers() {
        assert_eq!(
            WebSearchSetup {
                exa_api_key: Some("e".into()),
                linkup_api_key: Some("l".into()),
                ..WebSearchSetup::default()
            }
            .summary(),
            "Web search saved: Exa primary, Linkup fallback."
        );
        assert_eq!(
            WebSearchSetup {
                linkup_api_key: Some("l".into()),
                excluded_domains: Some(vec!["a.com".into()]),
                ..WebSearchSetup::default()
            }
            .summary(),
            "Web search saved: Linkup primary, 1 blocked."
        );
    }

    #[test]
    fn parse_domains_splits_on_commas_and_whitespace() {
        assert_eq!(
            parse_domains("docs.rs, arxiv.org\nreddit.com  "),
            vec!["docs.rs", "arxiv.org", "reddit.com"]
        );
        assert!(parse_domains("   ").is_empty());
    }
}