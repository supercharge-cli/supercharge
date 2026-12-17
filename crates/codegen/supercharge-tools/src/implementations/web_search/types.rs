use indexmap::IndexMap;

/// Configuration for the web search tool. Use `Disabled` when no API key is available or web search should be turned off. The `Enabled` variant
/// is inherently large (credentials, headers, domain filters) while `Disabled` is empty, but this config is built once per session and never
/// stored in bulk collections, so boxing would add indirection for no real benefit.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WebSearchConfig {
    #[default]
    Disabled,
    Enabled {
        api_key: String,
        base_url: String,
        model: String,
        #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
        extra_headers: IndexMap<String, String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        alpha_test_key: Option<String>,
        /// Authoritative domain allowlist from `[toolset.web_search] allowed_domains`. When set, it governs the client-side
        /// web_search tool and the model's own per-call `allowed_domains` is ignored (see `resolve_filters`), so a configured
        /// policy cannot be bypassed. Mutually exclusive with `excluded_domains`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allowed_domains: Option<Vec<String>>,
        /// Authoritative domain blocklist from `[toolset.web_search] excluded_domains`. Like `allowed_domains` it governs
        /// outright: the model cannot un-block a domain by naming it in its own per-call `allowed_domains`, which is what makes
        /// this a real block. Mutually exclusive with `allowed_domains`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        excluded_domains: Option<Vec<String>>,
        /// Exa key from env or `[toolset.web_search]`. Absent means Exa is not used.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exa_api_key: Option<String>,
        /// Linkup key from env or `[toolset.web_search]`. Used when Exa is unset or fails.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        linkup_api_key: Option<String>,
        /// Supercharge API key. Set when the chat provider is api.superchargeai.in.
        /// `web_search` then calls `POST {base}/search` with this same key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supercharge_api_key: Option<String>,
        /// Chat base URL for that key, normally `https://api.superchargeai.in/v1`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supercharge_base_url: Option<String>,
        /// Extra search providers keyed by id: nimble, tavily, brave, serper, keenable.
        #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
        provider_keys: IndexMap<String, String>,
    },
    /// Responses API web search is off, but Exa, Linkup, and/or Supercharge search is configured.
    Providers {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exa_api_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        linkup_api_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supercharge_api_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supercharge_base_url: Option<String>,
        #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
        provider_keys: IndexMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allowed_domains: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        excluded_domains: Option<Vec<String>>,
    },
}

impl std::fmt::Debug for WebSearchConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.redacted() {
            Self::Disabled => f.write_str("Disabled"),
            Self::Enabled {
                base_url,
                model,
                allowed_domains,
                excluded_domains,
                exa_api_key,
                linkup_api_key,
                supercharge_api_key,
                ..
            } => f
                .debug_struct("Enabled")
                .field("base_url", &base_url)
                .field("model", &model)
                .field("allowed_domains", &allowed_domains)
                .field("excluded_domains", &excluded_domains)
                .field("has_exa_api_key", &exa_api_key.is_some())
                .field("has_linkup_api_key", &linkup_api_key.is_some())
                .field("has_supercharge_api_key", &supercharge_api_key.is_some())
                .finish(),
            Self::Providers {
                allowed_domains,
                excluded_domains,
                exa_api_key,
                linkup_api_key,
                supercharge_api_key,
                ..
            } => f
                .debug_struct("Providers")
                .field("allowed_domains", &allowed_domains)
                .field("excluded_domains", &excluded_domains)
                .field("has_exa_api_key", &exa_api_key.is_some())
                .field("has_linkup_api_key", &linkup_api_key.is_some())
                .field("has_supercharge_api_key", &supercharge_api_key.is_some())
                .finish(),
        }
    }
}

pub const SUPERCHARGE_API_BASE: &str = "https://api.superchargeai.in/v1";

pub fn is_supercharge_api(base_url: &str) -> bool {
    let trimmed = base_url.trim().trim_end_matches('/');
    trimmed.eq_ignore_ascii_case(SUPERCHARGE_API_BASE)
        || trimmed
            .to_ascii_lowercase()
            .starts_with("https://api.superchargeai.in/")
        || trimmed.eq_ignore_ascii_case("https://api.superchargeai.in")
}

fn nonempty(value: &Option<String>) -> Option<String> {
    value
        .as_ref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl WebSearchConfig {
    /// Returns `true` when the Responses API web-search path is configured.
    pub fn is_enabled(&self) -> bool {
        matches!(self, Self::Enabled { .. })
    }

    /// Responses API path, or an Exa/Linkup key, so `web_search` can be registered.
    pub fn is_available(&self) -> bool {
        match self {
            Self::Disabled => false,
            Self::Enabled { .. } => true,
            Self::Providers {
                exa_api_key,
                linkup_api_key,
                supercharge_api_key,
                provider_keys,
                ..
            } => {
                nonempty(exa_api_key).is_some()
                    || nonempty(linkup_api_key).is_some()
                    || nonempty(supercharge_api_key).is_some()
                    || ["nimble", "tavily", "brave", "serper", "keenable"]
                        .iter()
                        .any(|id| provider_keys.get(*id).is_some_and(|key| !key.trim().is_empty()))
            }
        }
    }

    pub fn supercharge_api_key(&self) -> Option<String> {
        match self {
            Self::Enabled {
                supercharge_api_key,
                ..
            }
            | Self::Providers {
                supercharge_api_key,
                ..
            } => nonempty(supercharge_api_key),
            Self::Disabled => None,
        }
    }

    pub fn supercharge_base_url(&self) -> Option<String> {
        match self {
            Self::Enabled {
                supercharge_base_url,
                ..
            }
            | Self::Providers {
                supercharge_base_url,
                ..
            } => nonempty(supercharge_base_url),
            Self::Disabled => None,
        }
    }

    pub fn provider_key(&self, id: &str) -> Option<String> {
        let map = match self {
            Self::Enabled { provider_keys, .. } | Self::Providers { provider_keys, .. } => {
                provider_keys
            }
            Self::Disabled => return None,
        };
        nonempty(&map.get(id).cloned())
    }

    /// Store a Supercharge search key from `/search_setup`. A blank value leaves the chat key in place.
    pub fn with_supercharge_key(self, api_key: Option<String>) -> Self {
        let Some(key) = nonempty(&api_key) else {
            return self;
        };
        match self {
            Self::Disabled => Self::Providers {
                exa_api_key: None,
                linkup_api_key: None,
                supercharge_api_key: Some(key),
                supercharge_base_url: Some(SUPERCHARGE_API_BASE.to_string()),
                provider_keys: IndexMap::new(),
                allowed_domains: None,
                excluded_domains: None,
            },
            other => other.with_supercharge_account(SUPERCHARGE_API_BASE, Some(key)),
        }
    }

    pub fn with_named_search_keys(mut self, keys: impl IntoIterator<Item = (&'static str, Option<String>)>) -> Self {
        let mut incoming = IndexMap::new();
        for (id, key) in keys {
            if let Some(key) = nonempty(&key) {
                incoming.insert(id.to_string(), key);
            }
        }
        if incoming.is_empty() {
            return self;
        }
        if matches!(self, Self::Disabled) {
            self = Self::Providers {
                exa_api_key: None,
                linkup_api_key: None,
                supercharge_api_key: None,
                supercharge_base_url: None,
                provider_keys: IndexMap::new(),
                allowed_domains: None,
                excluded_domains: None,
            };
        }
        match &mut self {
            Self::Enabled { provider_keys, .. } | Self::Providers { provider_keys, .. } => {
                for (id, key) in incoming {
                    provider_keys.insert(id, key);
                }
            }
            Self::Disabled => {}
        }
        self
    }

    /// When the chat provider is the Supercharge API, reuse its key for `POST /v1/search`.
    pub fn with_supercharge_account(self, base_url: &str, api_key: Option<String>) -> Self {
        if !is_supercharge_api(base_url) {
            return self;
        }
        if self.supercharge_api_key().is_some() {
            return self;
        }
        let Some(key) = nonempty(&api_key) else {
            return self;
        };
        let search_base = Some(SUPERCHARGE_API_BASE.to_string());
        match self {
            Self::Disabled => Self::Providers {
                exa_api_key: None,
                linkup_api_key: None,
                supercharge_api_key: Some(key),
                supercharge_base_url: search_base,
                provider_keys: Default::default(),
                allowed_domains: None,
                excluded_domains: None,
            },
            Self::Enabled {
                api_key,
                base_url,
                model,
                extra_headers,
                alpha_test_key,
                allowed_domains,
                excluded_domains,
                exa_api_key,
                linkup_api_key,
                provider_keys,
                ..
            } => Self::Enabled {
                api_key,
                base_url,
                model,
                extra_headers,
                alpha_test_key,
                allowed_domains,
                excluded_domains,
                exa_api_key,
                linkup_api_key,
                supercharge_api_key: Some(key),
                supercharge_base_url: search_base,
                provider_keys,
            },
            Self::Providers {
                exa_api_key,
                linkup_api_key,
                allowed_domains,
                excluded_domains,
                provider_keys,
                ..
            } => Self::Providers {
                exa_api_key,
                linkup_api_key,
                supercharge_api_key: Some(key),
                supercharge_base_url: search_base,
                provider_keys,
                allowed_domains,
                excluded_domains,
            },
        }
    }

    pub fn exa_api_key(&self) -> Option<String> {
        match self {
            Self::Enabled { exa_api_key, .. } | Self::Providers { exa_api_key, .. } => {
                nonempty(exa_api_key)
            }
            Self::Disabled => None,
        }
    }

    pub fn linkup_api_key(&self) -> Option<String> {
        match self {
            Self::Enabled { linkup_api_key, .. } | Self::Providers { linkup_api_key, .. } => {
                nonempty(linkup_api_key)
            }
            Self::Disabled => None,
        }
    }

    pub fn domain_defaults(&self) -> (Option<Vec<String>>, Option<Vec<String>>) {
        match self {
            Self::Disabled => (None, None),
            Self::Enabled {
                allowed_domains,
                excluded_domains,
                ..
            }
            | Self::Providers {
                allowed_domains,
                excluded_domains,
                ..
            } => (allowed_domains.clone(), excluded_domains.clone()),
        }
    }

    /// Attach Exa/Linkup keys. `Disabled` with at least one key becomes `Providers`.
    /// An already-`Enabled` Responses config keeps that path and stores the keys beside it.
    /// Empty strings are treated as unset. `disable` leaves the config unchanged so a
    /// kill-switch cannot be overridden by ambient keys.
    pub fn with_search_providers(
        self,
        disable: bool,
        exa_api_key: Option<String>,
        linkup_api_key: Option<String>,
        allowed_domains: Option<Vec<String>>,
        excluded_domains: Option<Vec<String>>,
    ) -> Self {
        if disable {
            return Self::Disabled;
        }
        let exa_api_key = nonempty(&exa_api_key);
        let linkup_api_key = nonempty(&linkup_api_key);
        match self {
            Self::Disabled => {
                if exa_api_key.is_none() && linkup_api_key.is_none() {
                    Self::Disabled
                } else {
                    Self::Providers {
                        exa_api_key,
                        linkup_api_key,
                        supercharge_api_key: None,
                        supercharge_base_url: None,
                        provider_keys: Default::default(),
                        allowed_domains,
                        excluded_domains,
                    }
                }
            }
            Self::Enabled {
                api_key,
                base_url,
                model,
                extra_headers,
                alpha_test_key,
                allowed_domains: existing_allowed,
                excluded_domains: existing_excluded,
                supercharge_api_key,
                supercharge_base_url,
                provider_keys,
                ..
            } => Self::Enabled {
                api_key,
                base_url,
                model,
                extra_headers,
                alpha_test_key,
                allowed_domains: existing_allowed.or(allowed_domains),
                excluded_domains: existing_excluded.or(excluded_domains),
                exa_api_key,
                linkup_api_key,
                supercharge_api_key,
                supercharge_base_url,
                provider_keys,
            },
            Self::Providers {
                allowed_domains: existing_allowed,
                excluded_domains: existing_excluded,
                supercharge_api_key,
                supercharge_base_url,
                provider_keys,
                ..
            } => Self::Providers {
                exa_api_key,
                linkup_api_key,
                supercharge_api_key,
                supercharge_base_url,
                provider_keys,
                allowed_domains: existing_allowed.or(allowed_domains),
                excluded_domains: existing_excluded.or(excluded_domains),
            },
        }
    }

    /// Preferred backend name for status output. Never includes key material.
    pub fn backend_name(&self) -> &'static str {
        if !self.is_available() {
            return "none";
        }
        if self.supercharge_api_key().is_some() {
            "supercharge"
        } else if self.provider_key("nimble").is_some() {
            "nimble"
        } else if self.provider_key("tavily").is_some() {
            "tavily"
        } else if self.provider_key("brave").is_some() {
            "brave"
        } else if self.exa_api_key().is_some() {
            "exa"
        } else if self.provider_key("serper").is_some() {
            "serper"
        } else if self.provider_key("keenable").is_some() {
            "keenable"
        } else if self.linkup_api_key().is_some() {
            "linkup"
        } else {
            "default"
        }
    }

    /// Return a copy safe for returning to clients. The `api_key` is replaced with
    /// `"***REDACTED***"` and the optional extra access key field is stripped.
    pub fn redacted(&self) -> Self {
        match self {
            Self::Disabled => Self::Disabled,
            Self::Enabled {
                base_url,
                model,
                extra_headers,
                allowed_domains,
                excluded_domains,
                exa_api_key,
                linkup_api_key,
                supercharge_api_key,
                supercharge_base_url,
                provider_keys,
                ..
            } => Self::Enabled {
                api_key: "***REDACTED***".to_string(),
                base_url: base_url.clone(),
                model: model.clone(),
                extra_headers: extra_headers.clone(),
                alpha_test_key: None,
                allowed_domains: allowed_domains.clone(),
                excluded_domains: excluded_domains.clone(),
                exa_api_key: exa_api_key.as_ref().map(|_| "***REDACTED***".to_string()),
                linkup_api_key: linkup_api_key
                    .as_ref()
                    .map(|_| "***REDACTED***".to_string()),
                supercharge_api_key: supercharge_api_key
                    .as_ref()
                    .map(|_| "***REDACTED***".to_string()),
                supercharge_base_url: supercharge_base_url.clone(),
                provider_keys: provider_keys
                    .iter()
                    .map(|(id, _)| (id.clone(), "***REDACTED***".to_string()))
                    .collect(),
            },
            Self::Providers {
                exa_api_key,
                linkup_api_key,
                supercharge_api_key,
                supercharge_base_url,
                provider_keys,
                allowed_domains,
                excluded_domains,
            } => Self::Providers {
                exa_api_key: exa_api_key.as_ref().map(|_| "***REDACTED***".to_string()),
                linkup_api_key: linkup_api_key
                    .as_ref()
                    .map(|_| "***REDACTED***".to_string()),
                supercharge_api_key: supercharge_api_key
                    .as_ref()
                    .map(|_| "***REDACTED***".to_string()),
                supercharge_base_url: supercharge_base_url.clone(),
                provider_keys: provider_keys
                    .iter()
                    .map(|(id, _)| (id.clone(), "***REDACTED***".to_string()))
                    .collect(),
                allowed_domains: allowed_domains.clone(),
                excluded_domains: excluded_domains.clone(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_default_is_disabled() {
        let config = WebSearchConfig::default();
        assert!(!config.is_enabled());
    }

    #[test]
    fn test_config_redacted() {
        let mut headers = IndexMap::new();
        headers.insert("X-Custom".to_string(), "value".to_string());
        let config = WebSearchConfig::Enabled {
            api_key: "secret-key-12345".to_string(),
            base_url: "https://api.x.ai/v1".to_string(),
            model: "test-web-search-model".to_string(),
            extra_headers: headers,
            alpha_test_key: Some("alpha-secret".to_string()),
            allowed_domains: Some(vec!["docs.x.ai".to_string()]),
            excluded_domains: None,
            exa_api_key: Some("exa-secret".to_string()),
            linkup_api_key: None,
            supercharge_api_key: None,
            supercharge_base_url: None,
            provider_keys: Default::default(),
        };
        let redacted = config.redacted();
        assert!(!format!("{redacted:?}").contains("exa-secret"));
        assert!(!format!("{redacted:?}").contains("secret-key-12345"));
        match redacted {
            WebSearchConfig::Enabled {
                api_key,
                base_url,
                model,
                extra_headers,
                alpha_test_key,
                allowed_domains,
                excluded_domains,
                exa_api_key,
                linkup_api_key,
                supercharge_api_key,
                supercharge_base_url,
                ..
            } => {
                assert_eq!(api_key, "***REDACTED***");
                assert!(supercharge_api_key.is_none());
                assert!(supercharge_base_url.is_none());
                assert_eq!(base_url, "https://api.x.ai/v1");
                assert_eq!(model, "test-web-search-model");
                assert_eq!(extra_headers.get("X-Custom").unwrap(), "value");
                assert!(alpha_test_key.is_none());
                // Domain filters survive redaction (not secrets).
                assert_eq!(allowed_domains, Some(vec!["docs.x.ai".to_string()]));
                assert!(excluded_domains.is_none());
                assert_eq!(exa_api_key.as_deref(), Some("***REDACTED***"));
                assert!(linkup_api_key.is_none());
            }
            _ => panic!("Expected Enabled variant"),
        }
    }

    #[test]
    fn test_config_serde_roundtrip() {
        let config = WebSearchConfig::Enabled {
            api_key: "key".to_string(),
            base_url: "https://api.x.ai/v1".to_string(),
            model: "test-web-search-model".to_string(),
            extra_headers: IndexMap::new(),
            alpha_test_key: None,
            allowed_domains: None,
            excluded_domains: None,
            exa_api_key: None,
            linkup_api_key: None,
            supercharge_api_key: None,
            supercharge_base_url: None,
            provider_keys: Default::default(),
        };
        let json = serde_json::to_string(&config).unwrap();
        let parsed: WebSearchConfig = serde_json::from_str(&json).unwrap();
        assert!(parsed.is_enabled());
    }

    #[test]
    fn supercharge_chat_key_enables_search_on_the_same_account() {
        let config = WebSearchConfig::Disabled.with_supercharge_account(
            "https://api.superchargeai.in/v1",
            Some("sk-sc-test".into()),
        );
        assert!(config.is_available());
        assert_eq!(config.backend_name(), "supercharge");
        assert_eq!(config.supercharge_api_key().as_deref(), Some("sk-sc-test"));
        assert_eq!(
            config.supercharge_base_url().as_deref(),
            Some(SUPERCHARGE_API_BASE)
        );
        let other = WebSearchConfig::Disabled.with_supercharge_account(
            "https://api.openai.com/v1",
            Some("sk-other".into()),
        );
        assert!(!other.is_available());
    }

    #[test]
    fn test_config_deserialize_from_set_options_payload() {
        let json = r#"{
            "status": "enabled",
            "api_key": "xai-abc123",
            "base_url": "https://api.x.ai/v1",
            "model": "test-web-search-model"
        }"#;
        let config: WebSearchConfig = serde_json::from_str(json).unwrap();
        assert!(config.is_enabled());
    }
}
