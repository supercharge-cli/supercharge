//! Interactive `/setup` provider configuration.
//!
//! Collects an OpenAI-compatible base URL and credential, lists models from
//! that endpoint, and writes the chosen model into `config.toml`.

use std::net::IpAddr;
use std::num::NonZeroU64;
use std::path::Path;

use indexmap::IndexMap;
use serde_json::Value;
use thiserror::Error;

use crate::agent::config::{self, ModelEntry, ModelEntryConfig};
use crate::remote::client::DEFAULT_CONTEXT_WINDOW;
use crate::sampling::ApiBackend;
use supercharge_sampler::AuthScheme;

const MAX_MODELS: usize = 500;
const MAX_BASE_URL_LEN: usize = 500;
const MAX_API_KEY_LEN: usize = 8192;
const MAX_MODEL_ID_LEN: usize = 200;

/// Reject values that are clearly UI/auth error text rather than credentials.
pub fn is_plausible_provider_api_key(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.len() > MAX_API_KEY_LEN {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !lower.contains("authentication required")
        && !lower.contains("credentials were rejected")
        && !lower.contains("run /login")
        && !lower.contains("run `/login`")
        && !lower.contains("re-authenticate")
        && !lower.contains("session has expired")
}

fn sanitize_provider_api_key(raw: &str) -> String {
    if is_plausible_provider_api_key(raw) {
        raw.trim().to_owned()
    } else {
        String::new()
    }
}
pub const SETUP_PROVIDER_ID: &str = "setup";
pub const CUSTOM_PROVIDER_ID: &str = "custom";
pub const CUSTOM_MODEL_ID: &str = "__custom__";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SetupWireFormat {
    #[default]
    Openai,
    Anthropic,
    Responses,
}

impl SetupWireFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Anthropic => "anthropic",
            Self::Responses => "responses",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Openai => "Chat Completions",
            Self::Anthropic => "Messages",
            Self::Responses => "Responses",
        }
    }

    pub fn api_backend(self) -> &'static str {
        match self {
            Self::Openai => "chat_completions",
            Self::Anthropic => "messages",
            Self::Responses => "responses",
        }
    }

    pub fn auth_scheme(self) -> &'static str {
        match self {
            Self::Openai | Self::Responses => "bearer",
            Self::Anthropic => "x_api_key",
        }
    }

    pub fn parse(raw: &str) -> Self {
        if raw.eq_ignore_ascii_case("anthropic") || raw.eq_ignore_ascii_case("messages") {
            Self::Anthropic
        } else if raw.eq_ignore_ascii_case("responses") {
            Self::Responses
        } else {
            Self::Openai
        }
    }

    pub fn from_api_backend(raw: &str) -> Self {
        Self::parse(raw)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupProviderProfile {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub base_url: &'static str,
    pub default_model: &'static str,
    pub format: SetupWireFormat,
    pub curated: &'static [&'static str],
}

/// Built-in provider profiles, plus a Custom row in the TUI.
pub fn setup_provider_profiles() -> impl Iterator<Item = &'static SetupProviderProfile> {
    SETUP_PROVIDERS.iter()
}

/// Whether a built-in provider works without an API key: its default endpoint is a
/// loopback server (a local model server where a key is optional). Remote endpoints always
/// count as needing a key, so this fails closed.
pub fn setup_provider_key_optional(profile: &SetupProviderProfile) -> bool {
    base_url_key_optional(profile.base_url)
}

/// Label for anonymous usage stats: the built-in provider id whose endpoint matches
/// `base_url`, `local` for a loopback server, otherwise `custom`. Never the URL itself,
/// so private or self-hosted endpoints are not reported.
pub fn usage_provider_label(base_url: &str) -> &'static str {
    let Ok(url) = url::Url::parse(base_url.trim()) else {
        return "custom";
    };
    let Some(host) = url.host_str() else {
        return "custom";
    };
    if is_loopback_host(host) {
        return "local";
    }
    let path = url.path().trim_end_matches('/');
    let mut host_match: Option<&'static str> = None;
    for profile in SETUP_PROVIDERS {
        let Ok(known) = url::Url::parse(profile.base_url) else {
            continue;
        };
        if !known
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case(host))
        {
            continue;
        }
        if known.path().trim_end_matches('/') == path {
            return profile.id;
        }
        host_match.get_or_insert(profile.id);
    }
    host_match.unwrap_or("custom")
}

pub fn find_setup_provider(id: &str) -> Option<&'static SetupProviderProfile> {
    SETUP_PROVIDERS.iter().find(|profile| profile.id == id)
}

const SETUP_PROVIDERS: &[SetupProviderProfile] = &[
    SetupProviderProfile {
        id: "supercharge",
        name: "Supercharge",
        description: "Supercharge API — chat and web search on one key",
        base_url: "https://api.superchargeai.in/v1",
        default_model: "openai/gpt-6-luna",
        format: SetupWireFormat::Openai,
        curated: &["openai/gpt-6-luna"],
    },
    SetupProviderProfile {
        id: "pollinations",
        name: "Pollinations",
        description: "Recommended — large free/cheap model list",
        base_url: "https://gen.pollinations.ai/v1",
        default_model: "openai",
        format: SetupWireFormat::Openai,
        curated: &[
            "openai",
            "fast-model",
            "qwen-coder",
            "kimi-code",
            "deepseek",
        ],
    },
    SetupProviderProfile {
        id: "openscale",
        name: "OpenScale",
        description: "Public model catalog via OpenAI-compatible Chat Completions",
        base_url: "https://api.openscale.so/v1",
        default_model: "deepseek/deepseek-v4.1-flash",
        format: SetupWireFormat::Openai,
        curated: &["deepseek/deepseek-v4.1-flash", "z-ai/glm-5.3-flash"],
    },
    SetupProviderProfile {
        id: "openai",
        name: "OpenAI",
        description: "api.openai.com",
        base_url: "https://api.openai.com/v1",
        default_model: "gpt-5.4",
        format: SetupWireFormat::Openai,
        curated: &["gpt-5.4", "gpt-4.1", "gpt-4o", "gpt-4o-mini"],
    },
    SetupProviderProfile {
        id: "anthropic",
        name: "Anthropic",
        description: "Claude via the Anthropic Messages API",
        base_url: "https://api.anthropic.com/v1",
        default_model: "claude-sonnet-4-6",
        format: SetupWireFormat::Anthropic,
        curated: &[
            "claude-opus-4-6",
            "claude-sonnet-4-6",
            "claude-haiku-4-5-20251001",
        ],
    },
    SetupProviderProfile {
        id: "openrouter",
        name: "OpenRouter",
        description: "Pay-per-use multi-provider aggregator",
        base_url: "https://openrouter.ai/api/v1",
        default_model: "anthropic/claude-sonnet-4-6",
        format: SetupWireFormat::Openai,
        curated: &[
            "anthropic/claude-sonnet-4-6",
            "openai/gpt-5.4",
            "google/gemini-2.5-pro",
            "deepseek/deepseek-chat-v3",
        ],
    },
    SetupProviderProfile {
        id: "deepseek",
        name: "DeepSeek",
        description: "V4 / chat / reasoner",
        base_url: "https://api.deepseek.com/v1",
        default_model: "deepseek-chat",
        format: SetupWireFormat::Openai,
        curated: &["deepseek-v4-pro", "deepseek-v4-flash", "deepseek-chat"],
    },
    SetupProviderProfile {
        id: "google",
        name: "Google AI Studio",
        description: "Gemini via OpenAI-compatible endpoint",
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        default_model: "gemini-2.5-pro",
        format: SetupWireFormat::Openai,
        curated: &["gemini-2.5-pro", "gemini-2.5-flash"],
    },
    SetupProviderProfile {
        id: "groq",
        name: "Groq",
        description: "Fast Llama inference",
        base_url: "https://api.groq.com/openai/v1",
        default_model: "llama-3.3-70b-versatile",
        format: SetupWireFormat::Openai,
        curated: &["llama-3.3-70b-versatile", "mixtral-8x7b-32768"],
    },
    SetupProviderProfile {
        id: "zai",
        name: "Z.AI / GLM",
        description: "Zhipu GLM direct API",
        base_url: "https://api.z.ai/api/paas/v4",
        default_model: "glm-5.1",
        format: SetupWireFormat::Openai,
        curated: &["glm-5.1", "glm-4.7"],
    },
    SetupProviderProfile {
        id: "kimi-coding",
        name: "Kimi Coding",
        description: "Moonshot OpenAI-compatible",
        base_url: "https://api.moonshot.ai/v1",
        default_model: "kimi-k2.6",
        format: SetupWireFormat::Openai,
        curated: &["kimi-k2.6", "kimi-k2.5"],
    },
    SetupProviderProfile {
        id: "kimi",
        name: "Moonshot (Kimi Anthropic)",
        description: "Kimi via Anthropic-compatible endpoint",
        base_url: "https://api.moonshot.ai/anthropic",
        default_model: "kimi-k2.6",
        format: SetupWireFormat::Anthropic,
        curated: &["kimi-k2.6", "kimi-k2.5"],
    },
    SetupProviderProfile {
        id: "qwen",
        name: "Qwen Cloud",
        description: "DashScope OpenAI-compatible",
        base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        default_model: "qwen3.6-plus",
        format: SetupWireFormat::Openai,
        curated: &["qwen3.6-plus", "qwen3-coder-plus", "qwen-max"],
    },
    SetupProviderProfile {
        id: "mistral-auth",
        name: "Mistral Auth",
        description: "Browser sign-in for the Mistral console. Uses Chat Completions at api.mistral.ai.",
        base_url: "https://api.mistral.ai/v1",
        default_model: "large-model-latest",
        format: SetupWireFormat::Openai,
        curated: &["large-model-latest", "codestral-latest"],
    },
    SetupProviderProfile {
        id: "mistral-oidc",
        name: "Mistral CLI",
        description: "OIDC sign-in. Short-lived tokens refreshed against auth.mistral.ai.",
        base_url: "https://api.mistral.ai/v1",
        default_model: "large-model-latest",
        format: SetupWireFormat::Openai,
        curated: &["large-model-latest", "codestral-latest"],
    },
    SetupProviderProfile {
        id: "mistral",
        name: "Mistral API Key",
        description: "Opens the Vibe key page, then you paste that key. Chat Completions at api.mistral.ai.",
        base_url: "https://api.mistral.ai/v1",
        default_model: "large-model-latest",
        format: SetupWireFormat::Openai,
        curated: &["large-model-latest", "codestral-latest"],
    },
    SetupProviderProfile {
        id: "sarvam",
        name: "Sarvam",
        description: "Chat Completions at api.sarvam.ai/v2. Paste the API subscription key.",
        base_url: "https://api.sarvam.ai/v2",
        default_model: "sarvam-105b",
        format: SetupWireFormat::Openai,
        curated: &[
            "sarvam-105b",
            "glm5.3",
            "glm5.3-flash",
            "gemma4",
            "deepseekv4.1-flash-1017",
        ],
    },
    SetupProviderProfile {
        id: "together",
        name: "Together AI",
        description: "Open models inference",
        base_url: "https://api.together.xyz/v1",
        default_model: "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        format: SetupWireFormat::Openai,
        curated: &[
            "meta-llama/Llama-3.3-70B-Instruct-Turbo",
            "deepseek-ai/DeepSeek-V3",
        ],
    },
    SetupProviderProfile {
        id: "fireworks",
        name: "Fireworks AI",
        description: "OpenAI-compatible hosted models",
        base_url: "https://api.fireworks.ai/inference/v1",
        default_model: "accounts/fireworks/models/llama-v3p3-70b-instruct",
        format: SetupWireFormat::Openai,
        curated: &["accounts/fireworks/models/llama-v3p3-70b-instruct"],
    },
    SetupProviderProfile {
        id: "grok",
        name: "xAI (Grok)",
        description: "Grok direct API",
        base_url: "https://api.x.ai/v1",
        default_model: "grok-4-0709",
        format: SetupWireFormat::Openai,
        curated: &["grok-4-0709", "grok-3", "grok-3-mini"],
    },
    SetupProviderProfile {
        id: "routingrun",
        name: "Routing.run",
        description: "Open-source model routing",
        base_url: "https://api.routing.run/v1",
        default_model: "route/glm-5.1",
        format: SetupWireFormat::Openai,
        curated: &["route/glm-5.1", "deepseek-v4-pro"],
    },
    SetupProviderProfile {
        id: "zenllm",
        name: "ZenLLM",
        description: "200+ model aggregator",
        base_url: "https://api.zenllm.org/v1",
        default_model: "zhipu/glm-5.1",
        format: SetupWireFormat::Openai,
        curated: &["zhipu/glm-5.1", "deepseek/deepseek-v3"],
    },
    SetupProviderProfile {
        id: "wiro",
        name: "Wiro",
        description: "Chat Completions at llm.wiro.ai. API Key Only: paste the key. Signature projects: paste key:secret in the same field.",
        base_url: "https://llm.wiro.ai/v1",
        default_model: "openai/gpt-5-6-sol",
        format: SetupWireFormat::Openai,
        curated: &["openai/gpt-5-6-sol", "qwen/qwen2-5-7b-instruct"],
    },
    SetupProviderProfile {
        id: "free-ai",
        name: "Free.ai",
        description: "Self-hosted Chat Completions at api.free.ai. Setup lists grant-eligible self-hosted chat models only, not the full public catalog.",
        base_url: "https://api.free.ai/v1",
        default_model: "qwen7b",
        format: SetupWireFormat::Openai,
        curated: &["qwen7b", "qwen3-8b"],
    },
    SetupProviderProfile {
        id: supercharge_sampler::opencode_inference::GO_PROVIDER_ID,
        name: "OpenCode Go",
        description: "Subscription inference via Chat Completions",
        base_url: supercharge_sampler::opencode_inference::GO_CHAT_BASE_URL,
        default_model: "glm-5.3-flash",
        format: SetupWireFormat::Openai,
        curated: &["glm-5.3-flash", "glm-5.2", "kimi-k2.7-code"],
    },
    SetupProviderProfile {
        id: supercharge_sampler::opencode_inference::ZEN_PROVIDER_ID,
        name: "OpenCode Zen",
        description: "Pay-as-you-go inference via Chat Completions",
        base_url: supercharge_sampler::opencode_inference::ZEN_CHAT_BASE_URL,
        default_model: "glm-5.3",
        format: SetupWireFormat::Openai,
        curated: &["glm-5.3", "glm-5.3-flash", "minimax-m3"],
    },
    SetupProviderProfile {
        id: "agentrouter",
        name: "AgentRouter",
        description: "GPT Sol models — Responses API, ZCode identity headers sent automatically",
        base_url: "https://agentrouter.org/v1",
        default_model: "gpt-5.6-sol",
        format: SetupWireFormat::Responses,
        curated: &["gpt-5.6-sol", "gpt-6.1-sol", "gpt-6-astra"],
    },
    SetupProviderProfile {
        id: "nous",
        name: "Nous Research",
        description: "Nous Portal OAuth — free-tier models",
        base_url: "https://inference-api.nousresearch.com/v1",
        default_model: "Hermes-4.3-36B",
        format: SetupWireFormat::Openai,
        curated: &[
            "Hermes-4.3-36B",
            "Hermes-4-70B",
            "deepseek/deepseek-v4-flash",
        ],
    },
    SetupProviderProfile {
        id: "ollama",
        name: "Ollama (local)",
        description: "Local OpenAI-compatible server, key optional",
        base_url: "http://127.0.0.1:11434/v1",
        default_model: "llama3.3",
        format: SetupWireFormat::Openai,
        curated: &["llama3.3", "qwen2.5-coder", "codellama"],
    },
    SetupProviderProfile {
        id: "codex",
        name: "ChatGPT (Codex)",
        description: "ChatGPT plan via Codex browser sign-in (Responses API)",
        base_url: crate::agent::codex_oauth::CHATGPT_CODEX_BASE_URL,
        default_model: "gpt-6.1-terra",
        format: SetupWireFormat::Responses,
        curated: crate::agent::codex_oauth::CURATED_MODELS,
    },
    SetupProviderProfile {
        id: "lmstudio",
        name: "LM Studio",
        description: "Local desktop server, key optional",
        base_url: "http://127.0.0.1:1234/v1",
        default_model: "local-model",
        format: SetupWireFormat::Openai,
        curated: &["local-model"],
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProviderModel {
    pub id: String,
    pub name: String,
    /// True when this model accepts a reasoning / thinking effort level.
    pub supports_thinking: bool,
    /// Context window reported by the provider's `/models` entry, when present.
    pub context_window: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSetup {
    pub base_url: String,
    pub api_key: String,
    pub model_id: String,
    pub model_name: String,
    pub format: SetupWireFormat,
    pub provider_id: String,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProviderSetupError {
    #[error("provider base URL is empty")]
    EmptyBaseUrl,
    #[error("provider base URL is too long")]
    BaseUrlTooLong,
    #[error("provider base URL must use http or https")]
    InvalidScheme,
    #[error("plain HTTP is only allowed for localhost development endpoints")]
    InsecureHttp,
    #[error("provider base URL is invalid")]
    InvalidUrl,
    #[error("provider API key looks like an error message, not a credential")]
    InvalidApiKey,
    #[error("provider API key is too long")]
    ApiKeyTooLong,
    #[error("model identifier is empty or too long")]
    InvalidModel,
    #[error("{0}")]
    InvalidProvider(String),
    #[error("{0}")]
    Fetch(String),
    #[error("provider configuration I/O failed: {0}")]
    Io(String),
}

impl From<std::io::Error> for ProviderSetupError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// Trim, add https when missing, reject non-http(s), and drop a trailing `/models`.
pub fn normalize_provider_base_url(raw: &str) -> Result<String, ProviderSetupError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProviderSetupError::EmptyBaseUrl);
    }
    if trimmed.len() > MAX_BASE_URL_LEN {
        return Err(ProviderSetupError::BaseUrlTooLong);
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = url::Url::parse(&with_scheme).map_err(|_| ProviderSetupError::InvalidUrl)?;
    match parsed.scheme() {
        "https" => {}
        "http" => {
            if !is_loopback_host(parsed.host_str().unwrap_or_default()) {
                return Err(ProviderSetupError::InsecureHttp);
            }
        }
        _ => return Err(ProviderSetupError::InvalidScheme),
    }
    if parsed.host_str().is_none() {
        return Err(ProviderSetupError::InvalidUrl);
    }
    let mut normalized = with_scheme.trim_end_matches('/').to_owned();
    if let Some(stripped) = normalized.strip_suffix("/models") {
        normalized = stripped.trim_end_matches('/').to_owned();
    }
    if normalized.ends_with("://") {
        return Err(ProviderSetupError::InvalidUrl);
    }
    Ok(normalized)
}

fn setup_wire_format_from_config(config: &toml::Value) -> SetupWireFormat {
    config
        .get("model_providers")
        .and_then(|providers| providers.get(SETUP_PROVIDER_ID))
        .and_then(|provider| provider.get("api_backend"))
        .and_then(toml::Value::as_str)
        .map(SetupWireFormat::from_api_backend)
        .unwrap_or(SetupWireFormat::Openai)
}

fn setup_profile_id_from_config(config: &toml::Value) -> Option<String> {
    config
        .get("model_providers")
        .and_then(|providers| providers.get(SETUP_PROVIDER_ID))
        .and_then(|provider| provider.get("id"))
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

/// Convert `/setup` model rows into catalog entries for `/model` and chat routing.
pub fn provider_models_to_catalog(
    models: Vec<ProviderModel>,
    base_url: &str,
    api_key: &str,
    format: SetupWireFormat,
) -> IndexMap<String, ModelEntry> {
    let api_backend = match format {
        SetupWireFormat::Openai => ApiBackend::ChatCompletions,
        SetupWireFormat::Anthropic => ApiBackend::Messages,
        SetupWireFormat::Responses => ApiBackend::Responses,
    };
    let auth_scheme = match format {
        SetupWireFormat::Openai | SetupWireFormat::Responses => AuthScheme::Bearer,
        SetupWireFormat::Anthropic => AuthScheme::XApiKey,
    };
    let mut extra_headers = IndexMap::new();
    if format == SetupWireFormat::Anthropic {
        extra_headers.insert("anthropic-version".to_owned(), "2023-06-01".to_owned());
    }
    let api_key = api_key.trim();
    let stored_key = if api_key.is_empty() {
        None
    } else {
        Some(api_key.to_owned())
    };
    let context_window =
        NonZeroU64::new(DEFAULT_CONTEXT_WINDOW).expect("default context window is non-zero");

    let mut catalog = IndexMap::with_capacity(models.len());
    for model in models {
        let entry_config = ModelEntryConfig {
            id: Some(model.id.clone()),
            model_family: None,
            model: model.id.clone(),
            base_url: base_url.to_owned(),
            name: Some(model.name.clone()),
            description: None,
            max_completion_tokens: None,
            temperature: None,
            top_p: None,
            api_key: stored_key.clone(),
            env_key: None,
            api_backend: api_backend.clone(),
            auth_scheme: Some(auth_scheme),
            reasoning_effort: None,
            // Thinking-capable provider models get the per-session `reasoning_effort`
            // select (off + the levels the model is known to accept).
            supports_reasoning_effort: model.supports_thinking,
            reasoning_efforts: if model.supports_thinking {
                let ids = reasoning_effort_ids_for_model(&model.id);
                let ids: &[&str] = if ids.is_empty() {
                    &["high", "medium", "low"]
                } else {
                    ids
                };
                crate::agent::session_config::effort_options_from_ids(ids)
            } else {
                Vec::new()
            },
            extra_headers: extra_headers.clone(),
            // The provider's reported window when known; the default only as a fallback.
            context_window: model
                .context_window
                .and_then(NonZeroU64::new)
                .unwrap_or(context_window),
            auto_compact_threshold_percent: None,
            system_prompt_label: None,
            api_base_url: None,
            use_concise: false,
            agent_type: config::default_agent_type(),
            inference_idle_timeout_secs: None,
            max_retries: None,
            hidden: false,
            supported_in_api: true,
            supports_backend_search: false,
            compactions_remaining: None,
            compaction_at_tokens: None,
            show_model_fingerprint: false,
            stream_tool_calls: None,
            laziness_detector: config::LazinessDetectorPerModelConfig::default(),
            ..Default::default()
        };
        catalog.insert(
            model.id.clone(),
            ModelEntry::from_config_entry(&entry_config),
        );
    }
    catalog
}

/// Fetch the provider catalog the same way `/setup` does and shape it for `/model`.
pub fn fetch_setup_provider_catalog(
    endpoints: &config::EndpointsConfig,
) -> Result<IndexMap<String, ModelEntry>, ProviderSetupError> {
    let toml_config = crate::config::load_effective_config()
        .map_err(|error| ProviderSetupError::Io(error.to_string()))?;
    let base_url = endpoints
        .models_base_url
        .as_deref()
        .filter(|url| !url.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| endpoints.api_base_url.clone());
    let normalized = normalize_provider_base_url(base_url.as_str())?;
    let api_key = catalog_fetch_api_key(&toml_config);
    let format = setup_wire_format_from_config(&toml_config);
    let provider_id = setup_profile_id_from_config(&toml_config);
    // A ChatGPT plan login has no API key; its catalog needs the OAuth bearer.
    let codex_bearer = crate::agent::codex_oauth::covers_base_url(&normalized)
        .then(crate::agent::codex_oauth::resolve_access_token)
        .transpose()
        .map_err(|error| ProviderSetupError::Io(error.to_string()))?;
    if let Some(bearer) = codex_bearer.as_deref() {
        let models = crate::agent::codex_oauth::fetch_models(bearer)
            .map_err(ProviderSetupError::Io)?;
        return Ok(provider_models_to_catalog(
            models,
            &normalized,
            "",
            format,
        ));
    }
    let list_url = endpoints
        .models_list_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty());
    let models = fetch_provider_models_with_list_url(
        &normalized,
        &api_key,
        format,
        provider_id.as_deref(),
        list_url,
    )?;
    Ok(provider_models_to_catalog(
        models,
        &normalized,
        &api_key,
        format,
    ))
}

pub fn resolve_provider_models_list_url(base_url: &str, provider_id: Option<&str>) -> String {
    // Mistral's own catalog, including when the saved provider id is `setup`.
    // Every other host keeps its own list URL.
    if is_mistral_setup_provider(provider_id) || is_mistral_api_base(base_url) {
        return mistral_model_catalog_url(base_url);
    }
    // The Codex catalog is not OpenAI-shaped: it lives at `/models` (no `/v1`)
    // and gates newer models behind `client_version`. The generic `/v1/models`
    // path 404s here.
    if crate::agent::codex_oauth::covers_base_url(base_url)
        || provider_id == Some(crate::agent::codex_oauth::CODEX_PROVIDER_ID)
    {
        return crate::agent::codex_oauth::models_list_url();
    }
    supercharge_sampler::opencode_inference::models_list_url_for(provider_id, base_url)
        .map(str::to_owned)
        .unwrap_or_else(|| provider_models_list_url(base_url))
}

fn is_mistral_setup_provider(provider_id: Option<&str>) -> bool {
    // Console sign-in and the pasted Vibe key both use Vibe's catalog.
    matches!(provider_id, Some("mistral" | "mistral-auth" | "mistral-oidc"))
}

fn is_mistral_api_base(base_url: &str) -> bool {
    base_url.contains("://api.mistral.ai")
}

/// Vibe's model picker. `api_base` already ends in `/v1`, and the catalog is
/// `{api_base}/model-catalog?surface=vibe-code`.
fn mistral_model_catalog_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let base = if base.ends_with("/v1") {
        base.to_owned()
    } else {
        format!("{base}/v1")
    };
    format!("{base}/model-catalog?surface=vibe-code")
}

pub fn provider_models_list_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.is_empty() {
        return String::new();
    }
    if openai_compat_base_includes_version(&base) {
        return format!("{base}/models");
    }
    format!("{base}/v1/models")
}

/// True when `base` already names the version segment the provider expects
/// (`/v1` or `/v2`, or a non-versioned OpenAI-compatible prefix).
fn openai_compat_base_includes_version(base: &str) -> bool {
    let lower = base.to_ascii_lowercase();
    lower.ends_with("/v1")
        || lower.ends_with("/v2")
        || lower.ends_with("/anthropic")
        || lower.ends_with("paas/v4")
        || lower.contains("/openai")
        || lower.contains("compatible-mode")
        || lower.contains("/v1/")
        || lower.contains("/v2/")
}

/// Chat endpoint for a provider base URL, mirroring `provider_models_list_url`'s
/// `/v1` handling.
fn provider_chat_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if openai_compat_base_includes_version(base) {
        format!("{base}/chat/completions")
    } else {
        format!("{base}/v1/chat/completions")
    }
}

/// Effort levels a provider actually accepts for `model`, learned from the
/// provider's own rejection of [`supercharge_sampler::thinking_probe::SENTINEL_EFFORT`].
///
/// Sends one tiny request with that illegal effort. A 400/422 that names the
/// real levels is the answer. Returns `None` when the provider accepts the
/// sentinel or the reply says nothing useful, so callers fall back to their
/// default menu.
pub fn probe_supported_efforts(
    base_url: &str,
    api_key: &str,
    format: SetupWireFormat,
    model: &str,
    timeout: std::time::Duration,
) -> Option<Vec<String>> {
    if format == SetupWireFormat::Anthropic {
        return None;
    }
    let base_url = normalize_provider_base_url(base_url).ok()?;
    let endpoint = provider_chat_url(&base_url);
    let mut body = serde_json::Map::new();
    body.insert("model".into(), serde_json::json!(model));
    body.insert(
        "messages".into(),
        serde_json::json!([{ "role": "user", "content": "Reply with OK." }]),
    );
    body.insert("max_tokens".into(), serde_json::json!(16));
    body.insert("stream".into(), serde_json::json!(false));
    body.insert(
        "reasoning_effort".into(),
        serde_json::json!(supercharge_sampler::thinking_probe::SENTINEL_EFFORT),
    );
    let client = crate::http::shared_startup_blocking_client();
    let request = client
        .post(&endpoint)
        .timeout(timeout)
        .json(&serde_json::Value::Object(body));
    let request = apply_catalog_auth(request, &endpoint, &base_url, api_key, format);
    let response = request.send().ok()?;
    let status = response.status();
    let text = response.text().unwrap_or_default();
    match status.as_u16() {
        // The provider took the sentinel, so it does not gate effort values.
        200..=299 => None,
        400 | 422 => parse_supported_efforts(&text).or(Some(Vec::new())),
        _ => None,
    }
}

/// Pull the supported effort ids out of a provider's rejection, keeping only
/// levels this client can send. Order follows the provider's own listing.
fn parse_supported_efforts(body: &str) -> Option<Vec<String>> {
    supercharge_sampler::thinking_probe::parse_thinking_rejection(body).map(|(_, efforts)| efforts)
}

fn looks_anthropic(base_url: &str, format: SetupWireFormat) -> bool {
    if format == SetupWireFormat::Anthropic {
        return true;
    }
    let lower = base_url.to_ascii_lowercase();
    lower.contains("api.anthropic.com")
        || lower.ends_with("/anthropic")
        || lower.contains("/anthropic/")
}

fn is_non_chat_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    lower.contains("embed")
        || lower.contains("whisper")
        || lower.contains("tts")
        || lower.contains("dall-e")
        || lower.contains("dalle")
        || lower.contains("moderation")
        || lower.contains("image")
        || lower.contains("audio")
        || lower.contains("speech")
        || lower.contains("transcri")
        || lower.contains("jev")
        || lower.contains("systemone")
}

fn model_entry_input_cost(entry: &Value) -> Option<f64> {
    let cost = entry.get("cost").or_else(|| entry.get("pricing"));
    match cost {
        Some(Value::Object(map)) => map
            .get("input")
            .or_else(|| map.get("prompt"))
            .and_then(Value::as_f64)
            .or_else(|| {
                map.get("input")
                    .or_else(|| map.get("prompt"))
                    .and_then(Value::as_u64)
                    .map(|n| n as f64)
            }),
        Some(Value::Array(items)) => items.iter().find_map(|item| {
            item.get("input")
                .and_then(Value::as_f64)
                .or_else(|| item.get("input").and_then(Value::as_u64).map(|n| n as f64))
        }),
        _ => None,
    }
}

fn model_entry_free_flag(entry: &Value) -> bool {
    matches!(
        entry.get("free").or_else(|| entry.get("official_app_only")),
        Some(Value::Bool(true))
    )
}

/// Grant-eligible Free.ai chat models are self-hosted only.
/// External and premium catalog entries are excluded from `/setup` listing.
fn freeai_grant_chat_model(entry: &Value) -> bool {
    let Some(obj) = entry.as_object() else {
        return false;
    };
    obj.get("self_hosted").and_then(Value::as_bool) == Some(true)
        && obj
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|typ| typ.eq_ignore_ascii_case("chat"))
}

/// Zen official-app-only chat models are not usable from this client.
pub fn zen_official_app_only_model(entry: &Value, id: &str) -> bool {
    if let Some(cost) = model_entry_input_cost(entry) {
        return cost <= 0.0;
    }
    if model_entry_free_flag(entry) {
        return true;
    }
    let lower = id.to_ascii_lowercase();
    lower.ends_with("-free") || lower.contains("-free-")
}

pub fn zen_unsupported_model_message(id: &str) -> String {
    format!(
        "`{id}` is limited to the official application free tier. Use a paid OpenCode Zen model or OpenCode Go."
    )
}

/// Name-based guess for whether a model accepts a thinking/reasoning parameter.
/// Used only when the provider's `/models` metadata says nothing (see [`model_metadata_thinking`]).
pub fn infer_thinking_from_id(id: &str) -> bool {
    let s = id.to_ascii_lowercase();
    // Strip a vendor prefix such as `openai/` or `accounts/x/models/`.
    let s = s.rsplit('/').next().unwrap_or(&s);
    if s.contains("reason") || s.contains("think") {
        return true;
    }
    // Explicit non-thinking variants.
    if s.contains("non-reasoning")
        || s.contains("instruct") && !s.contains("qwen3")
        || s.contains("embed")
    {
        return false;
    }
    let tokens: Vec<&str> = s
        .split(|c: char| c == '-' || c == '_' || c == ':' || c == '.')
        .collect();
    let first = tokens.first().copied().unwrap_or("");
    let version_after = |prefix: &str| -> Option<f32> {
        let rest = s.strip_prefix(prefix)?;
        let num: String = rest
            .trim_start_matches(['-', '_'])
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        num.trim_end_matches('.').parse().ok()
    };
    // o-series: o1, o3, o4-mini, ...
    if first.len() >= 2 && first.starts_with('o') && first[1..].chars().all(|c| c.is_ascii_digit())
    {
        return true;
    }
    if let Some(v) = version_after("gpt") {
        return v >= 5.0 && !s.contains("chat-latest");
    }
    if s.starts_with("gpt-oss") {
        return true;
    }
    if s.starts_with("claude") {
        // claude-3-7-sonnet, claude-sonnet-4, claude-opus-4-1, claude-4.5-...
        let nums: Vec<u32> = tokens.iter().filter_map(|t| t.parse().ok()).collect();
        return match nums.as_slice() {
            [3, 7, ..] => true,
            [major, ..] => *major >= 4 && *major < 100,
            [] => false,
        };
    }
    if let Some(v) = version_after("gemini") {
        return v >= 2.5;
    }
    if s.starts_with("deepseek-r") || s.contains("deepseek-reasoner") || s.contains("-r1") {
        return true;
    }
    if s.starts_with("qwq") || s.starts_with("qwen3") || s.starts_with("qvq") {
        return true;
    }
    if s.starts_with("magistral")
        || s.starts_with("kimi-k2-thinking")
        || s.starts_with("glm-4.5")
        || s.starts_with("glm-4.6")
        || s.starts_with("glm-5")
    {
        return true;
    }
    false
}

/// Canonical effort ids a thinking model accepts, strongest first.
/// Recent frontier families (and ids that say `xhigh`/`-max`) get `xhigh`; other thinking
/// models get the three-level set. Non-thinking ids return an empty slice.
pub fn reasoning_effort_ids_for_model(id: &str) -> &'static [&'static str] {
    if !infer_thinking_from_id(id) {
        return &[];
    }
    let s = id.to_ascii_lowercase();
    let s = s.rsplit('/').next().unwrap_or(&s).to_owned();
    let gpt_ver: Option<f32> = s.strip_prefix("gpt-").and_then(|r| {
        let n: String = r
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        n.trim_end_matches('.').parse().ok()
    });
    if gpt_ver.is_some_and(|v| v >= 5.1)
        || s.contains("xhigh")
        || s.contains("-max")
        || s.contains("4.6")
        || s.contains("4.20")
    {
        return &["xhigh", "high", "medium", "low"];
    }
    &["high", "medium", "low"]
}

/// What a `/models` entry says about thinking support, if anything.
/// Looks at explicit flags, `supported_parameters` (OpenRouter style), and nested
/// `capabilities`/`features`/`architecture` objects.
pub fn model_metadata_thinking(entry: &Value) -> Option<bool> {
    let obj = entry.as_object()?;
    const FLAGS: [&str; 8] = [
        "supports_reasoning_effort",
        "supportsReasoningEffort",
        "supports_reasoning",
        "supportsReasoning",
        "supports_thinking",
        "supportsThinking",
        "reasoning",
        "thinking",
    ];
    const PARAMS: [&str; 6] = [
        "reasoning",
        "reasoning_effort",
        "include_reasoning",
        "thinking",
        "enable_thinking",
        "thinking_budget",
    ];
    let flag_in = |o: &serde_json::Map<String, Value>| -> Option<bool> {
        FLAGS.iter().find_map(|k| match o.get(*k) {
            Some(Value::Bool(b)) => Some(*b),
            Some(Value::Object(inner)) => inner
                .get("supported")
                .or_else(|| inner.get("enabled"))
                .and_then(Value::as_bool)
                .or(Some(true)),
            _ => None,
        })
    };
    if let Some(b) = flag_in(obj) {
        return Some(b);
    }
    for key in ["reasoning_efforts", "reasoningEfforts"] {
        if let Some(a) = obj.get(key).and_then(Value::as_array) {
            return Some(!a.is_empty());
        }
    }
    for key in [
        "capabilities",
        "features",
        "architecture",
        "meta",
        "metadata",
    ] {
        match obj.get(key) {
            Some(Value::Object(nested)) => {
                if let Some(b) = flag_in(nested) {
                    return Some(b);
                }
            }
            Some(Value::Array(items)) => {
                if items
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|i| matches!(i.to_ascii_lowercase().as_str(), "reasoning" | "thinking"))
                {
                    return Some(true);
                }
            }
            _ => {}
        }
    }
    let params_indicate_thinking = |params: &Value| -> Option<bool> {
        if let Some(items) = params.as_array() {
            if items.is_empty() {
                return None;
            }
            return Some(
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|p| PARAMS.contains(&p.to_ascii_lowercase().as_str())),
            );
        }
        if let Some(map) = params.as_object() {
            if map.is_empty() {
                return None;
            }
            return Some(PARAMS.iter().any(|name| map.contains_key(*name)));
        }
        None
    };
    for key in ["supported_parameters", "supportedParameters", "parameters"] {
        if let Some(flag) = obj.get(key).and_then(params_indicate_thinking) {
            return Some(flag);
        }
    }
    for key in ["output_modalities", "input_modalities"] {
        if let Some(items) = obj.get(key).and_then(Value::as_array) {
            for item in items {
                for params_key in ["supported_parameters", "supportedParameters", "parameters"] {
                    if let Some(flag) = item.get(params_key).and_then(params_indicate_thinking) {
                        return Some(flag);
                    }
                }
            }
        }
    }
    None
}

/// Context window from a `/models` entry. Providers use different keys:
/// `context_window`, `context_length` (OpenRouter and most OpenAI-compatible gateways),
/// `max_context_length`, `max_input_tokens` (Anthropic-style), `contextWindow`,
/// `inputTokenLimit`, or nested `top_provider.context_length` / `limits.context_window`.
pub(crate) fn provider_model_context_window(entry: &Value) -> Option<u64> {
    let obj = entry.as_object()?;
    let as_u64 = |v: &Value| {
        let direct = v
            .as_u64()
            .or_else(|| v.as_f64().filter(|f| *f >= 1.0).map(|f| f as u64))
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
        direct
            .or_else(|| {
                v.get("value").and_then(|inner| {
                    inner
                        .as_u64()
                        .or_else(|| inner.as_f64().filter(|f| *f >= 1.0).map(|f| f as u64))
                        .or_else(|| inner.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
                })
            })
            .filter(|n| *n > 0)
    };
    const KEYS: [&str; 9] = [
        "context_window",
        "context_length",
        "max_context_length",
        "max_context_window",
        "contextWindow",
        "contextLength",
        "max_input_tokens",
        "maxInputTokens",
        "inputTokenLimit",
    ];
    KEYS.iter()
        .find_map(|k| obj.get(*k).and_then(as_u64))
        .or_else(|| {
            ["top_provider", "limits", "limit", "capabilities"]
                .iter()
                .filter_map(|k| obj.get(*k).and_then(Value::as_object))
                .find_map(|nested| {
                    KEYS.iter()
                        .chain(["context", "max_tokens"].iter())
                        .find_map(|k| nested.get(*k).and_then(as_u64))
                })
        })
        .or_else(|| {
            obj.get("input_modalities")
                .and_then(Value::as_array)
                .and_then(|items| {
                    items.iter().find_map(|item| {
                        item.get("supported_inputs")
                            .and_then(Value::as_object)
                            .and_then(|inputs| {
                                KEYS.iter().find_map(|k| inputs.get(*k).and_then(as_u64))
                            })
                            .or_else(|| KEYS.iter().find_map(|k| item.get(*k).and_then(as_u64)))
                    })
                })
        })
}

fn model_entry_supports_thinking(entry: &Value, id: &str, name: &str) -> bool {
    model_metadata_thinking(entry)
        .unwrap_or_else(|| infer_thinking_from_id(id) || infer_thinking_from_id(name))
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Vibe `/model-catalog?surface=vibe-code` entries, in catalog order.
/// Entries without function calling, or served by another provider, are dropped.
fn parse_mistral_model_catalog(body: &Value) -> Option<Vec<ProviderModel>> {
    let entries = body.get("models")?.as_array()?;
    if !entries
        .iter()
        .any(|entry| entry.get("label").and_then(Value::as_str).is_some())
    {
        return None;
    }
    let mut models = Vec::new();
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let label = obj
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if id.is_empty() || label.is_empty() || id.len() > MAX_MODEL_ID_LEN {
            continue;
        }
        if obj
            .get("provider")
            .and_then(Value::as_str)
            .is_some_and(|provider| !provider.eq_ignore_ascii_case("mistral"))
        {
            continue;
        }
        let function_calling = obj
            .get("capabilities")
            .and_then(Value::as_object)
            .and_then(|caps| caps.get("function_calling"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !function_calling {
            continue;
        }
        let supports_thinking = obj
            .get("parameters")
            .and_then(Value::as_object)
            .and_then(|params| params.get("reasoning"))
            .and_then(Value::as_array)
            .is_some_and(|levels| {
                levels.iter().any(|level| {
                    level
                        .as_str()
                        .is_some_and(|value| !matches!(value.trim(), "" | "none" | "off"))
                })
            });
        models.push(ProviderModel {
            id: id.to_owned(),
            name: label.to_owned(),
            context_window: obj
                .get("max_context_length")
                .and_then(Value::as_u64)
                .filter(|n| *n > 0),
            supports_thinking,
        });
        if models.len() >= MAX_MODELS {
            break;
        }
    }
    Some(models)
}

/// Parse an OpenAI- or Anthropic-compatible `/models` JSON body.
pub fn parse_openai_models_list(body: &Value) -> Vec<ProviderModel> {
    parse_openai_models_list_for(body, None)
}

fn parse_openai_models_list_for(body: &Value, provider_id: Option<&str>) -> Vec<ProviderModel> {
    if is_mistral_setup_provider(provider_id)
        && let Some(models) = parse_mistral_model_catalog(body)
    {
        return models;
    }
    let entries = body
        .get("data")
        .or_else(|| body.get("models"))
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| body.as_array().cloned())
        .unwrap_or_default();

    let mut models = Vec::new();
    for entry in entries {
        let (id, name) = if let Some(id) = entry.as_str() {
            (id.trim(), id.trim())
        } else {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let Some(id) = obj
                .get("id")
                .or_else(|| obj.get("model"))
                .or_else(|| obj.get("modelId"))
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
            else {
                continue;
            };
            let name = ["display_name", "title", "name"]
                .into_iter()
                .filter_map(|key| obj.get(key).and_then(Value::as_str))
                .map(str::trim)
                .find(|name| !name.is_empty())
                .unwrap_or(id);
            (id, name)
        };
        if id.is_empty() || id.len() > MAX_MODEL_ID_LEN || is_non_chat_model(id) {
            continue;
        }
        if provider_id == Some(supercharge_sampler::opencode_inference::ZEN_PROVIDER_ID)
            && zen_official_app_only_model(&entry, id)
        {
            continue;
        }
        if provider_id == Some("free-ai") && !freeai_grant_chat_model(&entry) {
            continue;
        }
        models.push(ProviderModel {
            id: id.to_owned(),
            name: name.to_owned(),
            context_window: provider_model_context_window(&entry),
            supports_thinking: model_entry_supports_thinking(&entry, id, name),
        });
        if models.len() >= MAX_MODELS {
            break;
        }
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    models
}

fn apply_catalog_auth(
    mut request: reqwest::blocking::RequestBuilder,
    endpoint: &str,
    base_url: &str,
    api_key: &str,
    format: SetupWireFormat,
) -> reqwest::blocking::RequestBuilder {
    // agentrouter.org rejects clients it cannot identify, even with a valid key.
    if supercharge_sampler::agentrouter::is_agentrouter_base_url(base_url) {
        let session_id = supercharge_sampler::agentrouter::new_session_id();
        for (name, value) in supercharge_sampler::agentrouter::static_identity_headers(&session_id)
        {
            request = request.header(name, value);
        }
    }
    if supercharge_sampler::opencode_inference::is_canonical_inference_url_str(endpoint) {
        let session_id = supercharge_sampler::opencode_inference::new_session_id();
        for (name, value) in supercharge_sampler::opencode_inference::identity_headers(&session_id)
        {
            request = request.header(name, value);
        }
    }
    let key = api_key.trim();
    if key.is_empty() {
        return request;
    }
    if looks_anthropic(base_url, format) {
        if key.starts_with("sk-ant-oat") || key.starts_with("eyJ") {
            request = request.bearer_auth(key);
        } else {
            request = request.header("x-api-key", key);
        }
        request = request.header("anthropic-version", "2023-06-01");
    } else {
        request = request.bearer_auth(key);
        if base_url.contains("openrouter.ai") {
            request = request.header("X-Title", "Supercharge AI");
        }
    }
    request
}

fn fetch_models_once(
    endpoint: &str,
    base_url: &str,
    api_key: &str,
    format: SetupWireFormat,
    provider_id: Option<&str>,
) -> Result<Vec<ProviderModel>, ProviderSetupError> {
    let client = crate::http::shared_startup_blocking_client();
    let request = apply_catalog_auth(client.get(endpoint), endpoint, base_url, api_key, format);
    let response = request
        .send()
        .map_err(|error| ProviderSetupError::Fetch(error.to_string()))?;
    let status = response.status();
    let body = response
        .text()
        .map_err(|error| ProviderSetupError::Fetch(error.to_string()))?;
    if !status.is_success() {
        return Err(ProviderSetupError::Fetch(provider_http_error(
            status.as_u16(),
            &body,
            api_key,
        )));
    }
    let parsed: Value = serde_json::from_str(&body)
        .map_err(|error| ProviderSetupError::Fetch(format!("invalid models JSON: {error}")))?;
    Ok(parse_openai_models_list_for(&parsed, provider_id))
}

/// Fetch the live catalog using the saved credential, or anonymously when absent.
/// Failed requests and empty catalogs are errors, never curated-model fallbacks.
pub fn fetch_provider_models(
    base_url: &str,
    api_key: &str,
    format: SetupWireFormat,
    provider_id: Option<&str>,
) -> Result<Vec<ProviderModel>, ProviderSetupError> {
    fetch_provider_models_with_list_url(base_url, api_key, format, provider_id, None)
}

pub fn fetch_provider_models_with_list_url(
    base_url: &str,
    api_key: &str,
    format: SetupWireFormat,
    provider_id: Option<&str>,
    models_list_url: Option<&str>,
) -> Result<Vec<ProviderModel>, ProviderSetupError> {
    let mut api_key = api_key.to_owned();
    if provider_id == Some("nous") {
        match super::nous_oauth::resolve_access_token() {
            Ok(token) => api_key = token,
            Err(err) if api_key.trim().is_empty() => {
                return Err(ProviderSetupError::Fetch(err));
            }
            Err(_) => {}
        }
    }
    // The ChatGPT Codex backend has no models-list endpoint; its catalog is fixed.
    if provider_id == Some(crate::agent::codex_oauth::CODEX_PROVIDER_ID) {
        return Ok(crate::agent::codex_oauth::CURATED_MODELS
            .iter()
            .map(|id| ProviderModel {
                id: (*id).to_owned(),
                name: (*id).to_owned(),
                context_window: None,
                supports_thinking: true,
            })
            .collect());
    }
    let api_key = api_key.as_str();
    let base_url = normalize_provider_base_url(base_url)?;
    if api_key.len() > MAX_API_KEY_LEN {
        return Err(ProviderSetupError::ApiKeyTooLong);
    }
    let endpoint = models_list_url
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| resolve_provider_models_list_url(&base_url, provider_id));
    let models = fetch_models_once(&endpoint, &base_url, api_key, format, provider_id)?;
    if models.is_empty() {
        return Err(ProviderSetupError::Fetch(
            "provider returned no models".to_owned(),
        ));
    }
    Ok(models)
}

const MAX_PROVIDER_ERROR_MESSAGE_CHARS: usize = 120;

/// Error text for a non-2xx model-list reply. Never the raw body: only the HTTP status, a
/// short error code, and the provider's own message (from a JSON `error`), truncated and
/// with the sent key and anything key-like masked. HTML or other bodies are dropped.
pub fn provider_http_error(status: u16, body: &str, api_key: &str) -> String {
    let parsed: Option<Value> = serde_json::from_str(body.trim()).ok();
    let error = parsed.as_ref().map(|v| v.get("error").unwrap_or(v));
    let field = |keys: &[&str]| -> Option<String> {
        let e = error?;
        keys.iter()
            .find_map(|k| e.get(*k).and_then(Value::as_str))
            .map(str::to_owned)
    };
    let is_code = |c: &str| {
        !c.is_empty()
            && c.len() <= 64
            && c.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
            && mask_key_like(c) == c
    };
    let (code, message) = match error.and_then(Value::as_str) {
        Some(text) if is_code(text) => (Some(text.to_owned()), None),
        Some(text) => (None, Some(text.to_owned())),
        None => (
            field(&["code", "type", "status"]).filter(|c| is_code(c)),
            field(&["message", "detail"]),
        ),
    };
    let code = code.or_else(|| default_http_error_code(status).map(str::to_owned));
    let message = message
        .map(|m| mask_key_like(&redact_secret(m.trim(), api_key)))
        .map(|m| m.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|m| !m.is_empty())
        .map(|m| truncate_chars(&m, MAX_PROVIDER_ERROR_MESSAGE_CHARS));
    let mut out = format!("provider returned HTTP {status}");
    if let Some(code) = code {
        out.push_str(&format!(" ({code})"));
    }
    if let Some(message) = message {
        out.push_str(": ");
        out.push_str(&message);
    }
    out
}

fn default_http_error_code(status: u16) -> Option<&'static str> {
    Some(match status {
        400 => "bad_request",
        401 => "unauthorized",
        402 => "payment_required",
        403 => "forbidden",
        404 => "not_found",
        408 => "timeout",
        429 => "rate_limited",
        500..=599 => "server_error",
        _ => return None,
    })
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Mask words that look like credentials: known key prefixes, JWTs, and long opaque tokens.
pub fn mask_key_like(text: &str) -> String {
    static KEY_LIKE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?x)
            \b(?:sk|pk|rk|gsk|xai)[-_][A-Za-z0-9_\-]{6,}
            | \beyJ[A-Za-z0-9_\-]+\.[A-Za-z0-9_\-.]+
            | \bAIza[A-Za-z0-9_\-]{10,}
            | [A-Za-z0-9_\-]*[0-9][A-Za-z0-9_\-]*[A-Za-z][A-Za-z0-9_\-]{18,}
            | [A-Za-z0-9_\-]*[A-Za-z][A-Za-z0-9_\-]*[0-9][A-Za-z0-9_\-]{18,}
            ",
        )
        .expect("static key mask regex")
    });
    KEY_LIKE.replace_all(text, "[redacted]").into_owned()
}

fn redact_secret(text: &str, secret: &str) -> String {
    let secret = secret.trim();
    if secret.is_empty() {
        return text.to_owned();
    }
    text.replace(secret, "[redacted]")
}

pub fn persist_provider_setup(setup: &ProviderSetup) -> Result<(), ProviderSetupError> {
    persist_provider_setup_at(&crate::util::config::user_config_path(), setup)?;
    // The on-disk catalog is the previous provider's list. The next launch and
    // `/model` should fetch again so a model added since the last fetch shows up.
    let cache = crate::util::supercharge_home::supercharge_home().join("models_cache.json");
    match std::fs::remove_file(&cache) {
        Ok(()) => tracing::info!("/setup: removed models_cache.json"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => tracing::warn!(%error, "/setup: could not remove models_cache.json"),
    }
    Ok(())
}

pub fn persist_provider_setup_at(
    path: &Path,
    setup: &ProviderSetup,
) -> Result<(), ProviderSetupError> {
    let base_url = normalize_provider_base_url(&setup.base_url)?;
    let api_key = sanitize_provider_api_key(&setup.api_key);
    if !setup.api_key.trim().is_empty() && api_key.is_empty() {
        return Err(ProviderSetupError::InvalidApiKey);
    }
    if api_key.len() > MAX_API_KEY_LEN {
        return Err(ProviderSetupError::ApiKeyTooLong);
    }
    let model_id = setup.model_id.trim();
    if model_id.is_empty() || model_id.len() > MAX_MODEL_ID_LEN {
        return Err(ProviderSetupError::InvalidModel);
    }
    let model_name = setup.model_name.trim();
    let model_name = if model_name.is_empty() {
        model_id
    } else {
        model_name
    };

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut document = match crate::util::config::read_to_string_or_empty(path) {
        Ok(content) if !content.trim().is_empty() => content
            .parse::<toml_edit::DocumentMut>()
            .map_err(|error| ProviderSetupError::Io(error.to_string()))?,
        Ok(_) => toml_edit::DocumentMut::new(),
        Err(error) => return Err(error.into()),
    };

    apply_provider_setup_to_document(
        &mut document,
        &base_url,
        api_key.as_str(),
        model_id,
        model_name,
        setup.format,
        setup.provider_id.trim(),
    )?;
    crate::util::config::atomic_write_string(path, &document.to_string())?;
    Ok(())
}

fn document_table_mut<'a>(
    document: &'a mut toml_edit::DocumentMut,
    name: &str,
) -> Result<&'a mut toml_edit::Table, ProviderSetupError> {
    document
        .entry(name)
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .ok_or_else(|| ProviderSetupError::Io(format!("[{name}] is not a table")))
}

fn child_table_mut<'a>(
    table: &'a mut toml_edit::Table,
    name: &str,
    path: &str,
) -> Result<&'a mut toml_edit::Table, ProviderSetupError> {
    table
        .entry(name)
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .ok_or_else(|| ProviderSetupError::Io(format!("[{path}] is not a table")))
}

fn apply_provider_setup_to_document(
    document: &mut toml_edit::DocumentMut,
    base_url: &str,
    api_key: &str,
    model_id: &str,
    model_name: &str,
    format: SetupWireFormat,
    provider_id: &str,
) -> Result<(), ProviderSetupError> {
    {
        let endpoints = document_table_mut(document, "endpoints")?;
        endpoints.insert("api_base_url", toml_edit::value(base_url));
        endpoints.insert("models_base_url", toml_edit::value(base_url));
        endpoints.insert(
            "models_list_url",
            toml_edit::value(resolve_provider_models_list_url(
                base_url,
                (!provider_id.is_empty()).then_some(provider_id),
            )),
        );
    }
    {
        let models = document_table_mut(document, "models")?;
        models.insert("default", toml_edit::value(model_id));
    }
    // `/setup` never writes `allowed_models`. A leftover list (only setup/Studio-written ids, or
    // one that would block the model just saved) is dropped so every model of the new provider
    // is switchable; a hand-written list that admits the new default is left alone.
    drop_stale_allowlist(document, model_id);
    // Role models still pointing at a Studio model or an earlier setup provider would keep
    // calling a dead endpoint (401s) after the switch; point them at the new default.
    repoint_stale_role_models(document, model_id, base_url);

    {
        let providers = document_table_mut(document, "model_providers")?;
        let provider = child_table_mut(providers, SETUP_PROVIDER_ID, "model_providers.setup")?;
        provider.insert("base_url", toml_edit::value(base_url));
        provider.insert("api_backend", toml_edit::value(format.api_backend()));
        provider.insert(
            "id",
            toml_edit::value(if provider_id.is_empty() {
                CUSTOM_PROVIDER_ID
            } else {
                provider_id
            }),
        );
        if api_key.is_empty() {
            provider.remove("api_key");
        } else {
            provider.insert("api_key", toml_edit::value(api_key));
        }
        // Mistral bills a request to the console's Vibe plan only when it carries this
        // label; without it a subscription key falls back to the pay-per-use API budget.
        if provider_id == "mistral" || provider_id == "mistral-auth" || provider_id == "mistral-oidc" {
            let body = child_table_mut(provider, "extra_body", "model_providers.setup.extra_body")?;
            let metadata = child_table_mut(
                body,
                "metadata",
                "model_providers.setup.extra_body.metadata",
            )?;
            metadata.insert("call_source", toml_edit::value("vibe_code"));
        } else {
            provider.remove("extra_body");
        }
    }

    let models = document_table_mut(document, "model")?;
    let model = child_table_mut(models, model_id, &format!("model.{model_id}"))?;
    model.insert("model", toml_edit::value(model_id));
    model.insert("base_url", toml_edit::value(base_url));
    model.insert("name", toml_edit::value(model_name));
    model.insert("api_backend", toml_edit::value(format.api_backend()));
    model.insert("auth_scheme", toml_edit::value(format.auth_scheme()));
    model.insert("model_provider", toml_edit::value(SETUP_PROVIDER_ID));
    if format == SetupWireFormat::Anthropic {
        let headers = model
            .entry("extra_headers")
            .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()))
            .as_table_like_mut()
            .ok_or_else(|| {
                ProviderSetupError::Io(format!("[model.{model_id}.extra_headers] is not a table"))
            })?;
        headers.insert("anthropic-version", toml_edit::value("2023-06-01"));
    } else if let Some(headers) = model
        .get_mut("extra_headers")
        .and_then(toml_edit::Item::as_table_like_mut)
    {
        // HTTP header names are case-insensitive; retain all unrelated headers.
        let stale: Vec<String> = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("anthropic-version"))
            .map(|(name, _)| name.to_owned())
            .collect();
        for name in stale {
            headers.remove(&name);
        }
    }
    // `/setup` owns this table's endpoint and credential: drop leftovers that would route the
    // request elsewhere or outrank the key just entered.
    model.remove("api_base_url");
    if api_key.is_empty() {
        model.remove("api_key");
    } else {
        model.insert("api_key", toml_edit::value(api_key));
        model.remove("env_key");
        model.remove("auth_provider");
    }
    fill_supercharge_search_key(document, base_url, api_key);
    // Earlier `/setup` runs leave their `[model.*]` tables behind. Those rows are
    // merged into the catalog on top of the new provider's list, so the picker
    // shows both providers. Keep the model just saved and any table the user
    // wrote by hand (no `model_provider = "setup"`).
    drop_other_setup_models(document, model_id);
    // Browser sign-in and a pasted key are different saved entries. Writing one
    // must leave the other's credential table alone, and neither aliases a
    // process-wide MISTRAL_API_KEY.
    if uses_isolated_provider_credentials(provider_id) {
        let slots = document_table_mut(document, "provider_credentials")?;
        let slot = child_table_mut(
            slots,
            provider_id,
            &format!("provider_credentials.{provider_id}"),
        )?;
        if api_key.is_empty() {
            slot.remove("api_key");
        } else {
            slot.insert("api_key", toml_edit::value(api_key));
        }
        if provider_id == "mistral" || provider_id == "mistral-auth" || provider_id == "mistral-oidc"
        {
            slot.insert(
                "mode",
                toml_edit::value(match provider_id {
                    "mistral-auth" => "browser",
                    "mistral-oidc" => "oidc",
                    _ => "api_key",
                }),
            );
        }
        slot.insert("base_url", toml_edit::value(base_url));
    }
    Ok(())
}

/// `/setup` for the Supercharge API also saves that key for web search when none is saved yet.
/// An explicit `/search_setup` key is left as it is.
fn fill_supercharge_search_key(
    document: &mut toml_edit::DocumentMut,
    base_url: &str,
    api_key: &str,
) {
    if api_key.is_empty()
        || !supercharge_tools::implementations::web_search::is_supercharge_api(base_url)
    {
        return;
    }
    let toolset = document_table_mut(document, "toolset").ok();
    let Some(toolset) = toolset else {
        return;
    };
    let section = match child_table_mut(toolset, "web_search", "toolset.web_search") {
        Ok(section) => section,
        Err(_) => return,
    };
    let existing = section
        .get("supercharge_api_key")
        .and_then(toml_edit::Item::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty());
    if existing.is_some() {
        return;
    }
    section.insert("supercharge_api_key", toml_edit::value(api_key));
}

fn drop_other_setup_models(document: &mut toml_edit::DocumentMut, keep: &str) {
    let Some(models) = document
        .get_mut("model")
        .and_then(toml_edit::Item::as_table_mut)
    else {
        return;
    };
    let stale: Vec<String> = models
        .iter()
        .filter(|(id, model)| {
            *id != keep
                && model.get("model_provider").and_then(toml_edit::Item::as_str)
                    == Some(SETUP_PROVIDER_ID)
        })
        .map(|(id, _)| id.to_owned())
        .collect();
    for id in stale {
        tracing::info!(model = %id, "/setup: removing model saved for an earlier provider");
        models.remove(&id);
    }
}

fn setup_model_ids(document: &toml_edit::DocumentMut) -> std::collections::HashSet<String> {
    document
        .get("model")
        .and_then(toml_edit::Item::as_table_like)
        .map(|models| {
            models
                .iter()
                .filter(|(_, m)| {
                    m.get("model_provider").and_then(toml_edit::Item::as_str)
                        == Some(SETUP_PROVIDER_ID)
                })
                .map(|(id, _)| id.to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Drop `[models] allowed_models` when it is a leftover: every entry is an exact id an earlier
/// setup or Studio wrote, or the list would not admit `new_default` (the model `/setup` just
/// saved). A hand-written list that admits the new default stays, and so do invalid globs.
fn drop_stale_allowlist(document: &mut toml_edit::DocumentMut, new_default: &str) {
    let setup_models = setup_model_ids(document);
    let Some(models) = document
        .get_mut("models")
        .and_then(toml_edit::Item::as_table_like_mut)
    else {
        return;
    };
    let Some(list) = models
        .get("allowed_models")
        .and_then(toml_edit::Item::as_array)
    else {
        return;
    };
    let Some(patterns) = list
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect::<Option<Vec<String>>>()
    else {
        return;
    };
    if patterns.is_empty() {
        models.remove("allowed_models");
        return;
    }
    let is_glob = |p: &str| p.contains(['*', '?', '[', ']', '{', '}', '!']);
    let tool_written = patterns.iter().all(|p| {
        !is_glob(p)
            && (p == new_default
                || setup_models.contains(p)
                || crate::agent::remote_config::is_studio_model_id(p))
    });
    let blocks_new_default =
        match crate::agent::remote_config::ModelGlobSet::compile(Some(&patterns)) {
            Ok(Some(set)) => !set.matches(new_default, new_default),
            _ => false,
        };
    if tool_written || blocks_new_default {
        tracing::info!(?patterns, "/setup: removing stale [models] allowed_models");
        models.remove("allowed_models");
    }
}

/// `[models]` keys that name the model a background feature runs on.
pub(crate) const ROLE_MODEL_KEYS: &[(&str, &str)] = &[
    ("models", "web_search"),
    ("models", "session_summary"),
    ("models", "prompt_suggestion"),
    ("models", "image_description"),
    ("ui", "fork_secondary_model"),
];

/// Point role models at `new_default` when they reference a Studio model (`studio-*`) or a model
/// an earlier `/setup` saved for a different endpoint. A role model the user configured for a
/// model table of their own (own endpoint, not setup-managed) or a built-in id is left alone.
fn repoint_stale_role_models(
    document: &mut toml_edit::DocumentMut,
    new_default: &str,
    base_url: &str,
) {
    let stale: Vec<(&str, &str)> = ROLE_MODEL_KEYS
        .iter()
        .copied()
        .filter(|(table, key)| {
            let Some(value) = document
                .get(table)
                .and_then(|t| t.get(key))
                .and_then(toml_edit::Item::as_str)
                .map(str::trim)
            else {
                return false;
            };
            if value.is_empty() || value == new_default {
                return false;
            }
            if crate::agent::remote_config::is_studio_model_id(value) {
                return true;
            }
            document
                .get("model")
                .and_then(|m| m.get(value))
                .is_some_and(|m| {
                    m.get("model_provider").and_then(toml_edit::Item::as_str)
                        == Some(SETUP_PROVIDER_ID)
                        && m.get("base_url").and_then(toml_edit::Item::as_str) != Some(base_url)
                })
        })
        .collect();
    for (table, key) in stale {
        if let Some(t) = document
            .get_mut(table)
            .and_then(toml_edit::Item::as_table_like_mut)
        {
            tracing::info!(role = %format!("{table}.{key}"), "/setup: pointing role model at the new default");
            t.insert(key, toml_edit::value(new_default));
        }
    }
}

/// Key stored for one Mistral setup entry. The active `setup` key is used only
/// when that entry is the selected provider. The other entry's slot is ignored.
/// Codex keeps its tokens in `~/.codex/auth.json` (shared with the Codex CLI),
/// so no key is stored in config.toml at all.
fn uses_isolated_provider_credentials(provider_id: &str) -> bool {
    matches!(
        provider_id,
        "mistral"
            | "mistral-auth"
            | "mistral-oidc"
            | supercharge_sampler::opencode_inference::GO_PROVIDER_ID
            | supercharge_sampler::opencode_inference::ZEN_PROVIDER_ID
            | crate::agent::codex_oauth::CODEX_PROVIDER_ID
    )
}

pub fn catalog_fetch_api_key(config: &toml::Value) -> String {
    let id = setup_profile_id_from_config(config);
    if let Some(id) = id.as_deref()
        && uses_isolated_provider_credentials(id)
    {
        return isolated_provider_api_key(config, id).unwrap_or_default();
    }
    provider_setup_api_key_from_toml(config).unwrap_or_default()
}

pub fn isolated_provider_api_key(config: &toml::Value, provider_id: &str) -> Option<String> {
    let slotted = config
        .get("provider_credentials")
        .and_then(|slots| slots.get(provider_id))
        .and_then(|slot| slot.get("api_key"))
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_owned);
    if slotted.is_some() {
        return slotted;
    }
    let active_id = setup_profile_id_from_config(config);
    if active_id.as_deref() != Some(provider_id) {
        return None;
    }
    provider_setup_api_key_from_toml(config)
}

pub fn active_setup_provider_id(config: &toml::Value) -> Option<String> {
    setup_profile_id_from_config(config)
}

/// Table holding per-provider credential slots and custom provider definitions.
pub const PROVIDER_CREDENTIALS_TABLE: &str = "provider_credentials";
const MAX_CUSTOM_PROVIDER_NAME_LEN: usize = 80;
const MAX_CUSTOM_PROVIDER_ID_LEN: usize = 48;

/// Whether an endpoint works without a credential: a loopback model server.
pub fn base_url_key_optional(base_url: &str) -> bool {
    url::Url::parse(base_url.trim())
        .ok()
        .and_then(|u| u.host_str().map(is_loopback_host))
        .unwrap_or(false)
}

/// A custom provider saved by ACP `provider_add_custom` in
/// `[provider_credentials.<id>]` with `custom = true`. The key never leaves the CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedCustomProvider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub format: SetupWireFormat,
    pub api_key: String,
    /// Model `setup/save` picks without a `modelId`: the one chosen when the provider was
    /// added or updated, else the first model the endpoint listed. `None` only when the
    /// provider was saved with `validate: false` and no `defaultModel`.
    pub default_model: Option<String>,
}

/// Custom provider ids are lowercase slugs (`a-z`, `0-9`, `-`, at most 48 chars) that do
/// not shadow a built-in id or the reserved `setup` / `custom` ids.
pub fn validate_custom_provider_id(id: &str) -> Result<(), ProviderSetupError> {
    let ok_chars = id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if id.is_empty()
        || id.len() > MAX_CUSTOM_PROVIDER_ID_LEN
        || !ok_chars
        || id.starts_with('-')
        || id.ends_with('-')
    {
        return Err(ProviderSetupError::InvalidProvider(format!(
            "invalid provider id `{id}`: use 1-{MAX_CUSTOM_PROVIDER_ID_LEN} lowercase letters, digits or `-`"
        )));
    }
    if id == SETUP_PROVIDER_ID || id == CUSTOM_PROVIDER_ID || find_setup_provider(id).is_some() {
        return Err(ProviderSetupError::InvalidProvider(format!(
            "provider id `{id}` is reserved by a built-in provider"
        )));
    }
    Ok(())
}

/// Display names are trimmed, non-empty, at most 80 chars and free of control characters.
pub fn validate_custom_provider_name(name: &str) -> Result<String, ProviderSetupError> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_CUSTOM_PROVIDER_NAME_LEN
        || name.chars().any(char::is_control)
    {
        return Err(ProviderSetupError::InvalidProvider(format!(
            "provider name must be 1-{MAX_CUSTOM_PROVIDER_NAME_LEN} printable characters"
        )));
    }
    Ok(name.to_owned())
}

/// Default id for a custom provider: `custom-<slug of name>`.
pub fn custom_provider_id_from_name(name: &str) -> String {
    let mut slug = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let mut id = format!("custom-{}", if slug.is_empty() { "provider" } else { slug });
    id.truncate(MAX_CUSTOM_PROVIDER_ID_LEN);
    id.trim_end_matches('-').to_owned()
}

fn credential_slot<'a>(config: &'a toml::Value, provider_id: &str) -> Option<&'a toml::Value> {
    config.get(PROVIDER_CREDENTIALS_TABLE)?.get(provider_id)
}

fn slot_str(slot: &toml::Value, key: &str) -> Option<String> {
    slot.get(key)
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

fn custom_provider_from_slot(id: &str, slot: &toml::Value) -> Option<SavedCustomProvider> {
    if slot.get("custom").and_then(toml::Value::as_bool) != Some(true) {
        return None;
    }
    let base_url = normalize_provider_base_url(&slot_str(slot, "base_url")?).ok()?;
    Some(SavedCustomProvider {
        id: id.to_owned(),
        name: slot_str(slot, "name").unwrap_or_else(|| id.to_owned()),
        base_url,
        format: slot_str(slot, "format")
            .map(|f| SetupWireFormat::parse(&f))
            .unwrap_or_default(),
        api_key: slot_str(slot, "api_key")
            .filter(|k| is_plausible_provider_api_key(k))
            .unwrap_or_default(),
        default_model: slot_str(slot, "default_model").filter(|m| m.len() <= MAX_MODEL_ID_LEN),
    })
}

/// Every custom provider saved in config, in file order.
pub fn saved_custom_providers(config: &toml::Value) -> Vec<SavedCustomProvider> {
    config
        .get(PROVIDER_CREDENTIALS_TABLE)
        .and_then(toml::Value::as_table)
        .map(|slots| {
            slots
                .iter()
                .filter_map(|(id, slot)| custom_provider_from_slot(id, slot))
                .collect()
        })
        .unwrap_or_default()
}

pub fn saved_custom_provider(
    config: &toml::Value,
    provider_id: &str,
) -> Option<SavedCustomProvider> {
    custom_provider_from_slot(provider_id, credential_slot(config, provider_id)?)
}

/// Key stored for a provider by ACP `provider_set_key` (or a pasted-key setup of an
/// isolated provider), read from its own slot only, never from another provider.
pub fn stored_provider_api_key(config: &toml::Value, provider_id: &str) -> Option<String> {
    credential_slot(config, provider_id)
        .and_then(|slot| slot_str(slot, "api_key"))
        .filter(|k| is_plausible_provider_api_key(k))
}

fn read_document(path: &Path) -> Result<toml_edit::DocumentMut, ProviderSetupError> {
    match crate::util::config::read_to_string_or_empty(path) {
        Ok(content) if !content.trim().is_empty() => content
            .parse::<toml_edit::DocumentMut>()
            .map_err(|error| ProviderSetupError::Io(error.to_string())),
        Ok(_) => Ok(toml_edit::DocumentMut::new()),
        Err(error) => Err(error.into()),
    }
}

fn checked_api_key(raw: &str) -> Result<String, ProviderSetupError> {
    let api_key = sanitize_provider_api_key(raw);
    if !raw.trim().is_empty() && api_key.is_empty() {
        return Err(ProviderSetupError::InvalidApiKey);
    }
    if api_key.len() > MAX_API_KEY_LEN {
        return Err(ProviderSetupError::ApiKeyTooLong);
    }
    Ok(api_key)
}

/// Write (or replace) a custom provider definition. Does not make it active; select it
/// with `setup/save { providerId }` like a built-in provider.
pub fn persist_custom_provider_at(
    path: &Path,
    provider: &SavedCustomProvider,
) -> Result<(), ProviderSetupError> {
    validate_custom_provider_id(&provider.id)?;
    let name = validate_custom_provider_name(&provider.name)?;
    let base_url = normalize_provider_base_url(&provider.base_url)?;
    let api_key = checked_api_key(&provider.api_key)?;
    let mut document = read_document(path)?;
    {
        let slots = document_table_mut(&mut document, PROVIDER_CREDENTIALS_TABLE)?;
        let slot = child_table_mut(
            slots,
            &provider.id,
            &format!("{PROVIDER_CREDENTIALS_TABLE}.{}", provider.id),
        )?;
        slot.insert("custom", toml_edit::value(true));
        slot.insert("name", toml_edit::value(name));
        slot.insert("base_url", toml_edit::value(base_url));
        slot.insert("format", toml_edit::value(provider.format.as_str()));
        match provider.default_model.as_deref().map(str::trim) {
            Some(model) if !model.is_empty() => {
                if model.len() > MAX_MODEL_ID_LEN {
                    return Err(ProviderSetupError::InvalidModel);
                }
                slot.insert("default_model", toml_edit::value(model));
            }
            _ => {
                slot.remove("default_model");
            }
        }
        if api_key.is_empty() {
            slot.remove("api_key");
        } else {
            slot.insert("api_key", toml_edit::value(api_key));
        }
    }
    crate::util::config::atomic_write_string(path, &document.to_string())?;
    Ok(())
}

/// Store a pasted key in a provider's own slot (`[provider_credentials.<id>]`), keeping
/// a custom definition's other fields. An empty key clears the slot's key.
pub fn persist_provider_key_at(
    path: &Path,
    provider_id: &str,
    base_url: &str,
    api_key: &str,
) -> Result<(), ProviderSetupError> {
    let base_url = normalize_provider_base_url(base_url)?;
    let api_key = checked_api_key(api_key)?;
    let mut document = read_document(path)?;
    {
        let slots = document_table_mut(&mut document, PROVIDER_CREDENTIALS_TABLE)?;
        let slot = child_table_mut(
            slots,
            provider_id,
            &format!("{PROVIDER_CREDENTIALS_TABLE}.{provider_id}"),
        )?;
        if api_key.is_empty() {
            slot.remove("api_key");
        } else {
            slot.insert("api_key", toml_edit::value(api_key));
        }
        if provider_id == "mistral" {
            slot.insert("mode", toml_edit::value("api_key"));
        }
        slot.insert("base_url", toml_edit::value(base_url));
    }
    crate::util::config::atomic_write_string(path, &document.to_string())?;
    Ok(())
}

/// Drop a provider's slot: a custom definition, or a built-in provider's stored key.
/// Returns whether a slot existed. Never touches the active `[model_providers.setup]`.
pub fn remove_provider_credentials_at(
    path: &Path,
    provider_id: &str,
) -> Result<bool, ProviderSetupError> {
    let mut document = read_document(path)?;
    let removed = document
        .get_mut(PROVIDER_CREDENTIALS_TABLE)
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|slots| slots.remove(provider_id))
        .is_some();
    if removed {
        crate::util::config::atomic_write_string(path, &document.to_string())?;
    }
    Ok(removed)
}

/// Credential written by `/setup` for custom-endpoint catalog fetches.
pub fn provider_setup_api_key_from_toml(config: &toml::Value) -> Option<String> {
    let base_url = config
        .get("endpoints")
        .and_then(|endpoints| {
            ["models_base_url", "api_base_url", "xai_api_base_url"]
                .into_iter()
                .filter_map(|key| endpoints.get(key).and_then(toml::Value::as_str))
                .find(|url| !url.trim().is_empty())
        })
        .or_else(|| {
            config
                .get("model_providers")?
                .get(SETUP_PROVIDER_ID)?
                .get("base_url")?
                .as_str()
        })
        .and_then(|url| normalize_provider_base_url(url).ok());
    config
        .get("model_providers")
        .and_then(|providers| providers.get(SETUP_PROVIDER_ID))
        .and_then(|provider| provider.get("api_key"))
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty() && is_plausible_provider_api_key(key))
        .map(str::to_owned)
        .or_else(|| {
            config
                .get("model")
                .and_then(toml::Value::as_table)
                .and_then(|models| {
                    models.values().find_map(|entry| {
                        let is_setup_model =
                            entry.get("model_provider").and_then(toml::Value::as_str)
                                == Some(SETUP_PROVIDER_ID);
                        let entry_url = entry.get("base_url").and_then(toml::Value::as_str);
                        let matches_provider = match (base_url.as_deref(), entry_url) {
                            (Some(base_url), Some(entry_url)) => {
                                normalize_provider_base_url(entry_url).ok().as_deref()
                                    == Some(base_url)
                            }
                            _ => is_setup_model,
                        };
                        if !matches_provider {
                            return None;
                        }
                        entry
                            .get("api_key")
                            .and_then(toml::Value::as_str)
                            .map(str::trim)
                            .filter(|key| !key.is_empty() && is_plausible_provider_api_key(key))
                            .map(str::to_owned)
                    })
                })
        })
}

/// Resolve `/format` only from persisted setup, never environment defaults or
/// an arbitrary catalog model. An explicit foreign provider/URL is not ours.
pub fn saved_format_target_from_toml(
    config: &toml::Value,
    active_model: Option<&str>,
) -> Option<ProviderSetup> {
    let provider = config.get("model_providers")?.get(SETUP_PROVIDER_ID)?;
    let base_url = normalize_provider_base_url(provider.get("base_url")?.as_str()?).ok()?;
    let models = config.get("model")?;
    let belongs_to_provider = |id: &str| {
        let Some(model) = models.get(id) else {
            return false;
        };
        let binding = model.get("model_provider").and_then(toml::Value::as_str);
        if binding.is_some_and(|binding| binding != SETUP_PROVIDER_ID) {
            return false;
        }
        match model.get("base_url").and_then(toml::Value::as_str) {
            Some(url) => {
                normalize_provider_base_url(url).ok().as_deref() == Some(base_url.as_str())
            }
            None => binding == Some(SETUP_PROVIDER_ID),
        }
    };
    let model_id = active_model
        .filter(|id| belongs_to_provider(id))
        .or_else(|| {
            config
                .get("models")?
                .get("default")?
                .as_str()
                .filter(|id| belongs_to_provider(id))
        })?;
    if model_id.trim().is_empty() {
        return None;
    }
    let model = models.get(model_id)?;
    // Only this provider or the validated target may supply credentials.
    let api_key = provider
        .get("api_key")
        .or_else(|| model.get("api_key"))
        .and_then(toml::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Some(ProviderSetup {
        base_url,
        api_key,
        model_id: model_id.to_owned(),
        model_name: model
            .get("name")
            .and_then(toml::Value::as_str)
            .unwrap_or(model_id)
            .to_owned(),
        format: model
            .get("api_backend")
            .or_else(|| provider.get("api_backend"))
            .and_then(toml::Value::as_str)
            .map(SetupWireFormat::from_api_backend)
            .unwrap_or_default(),
        provider_id: provider
            .get("id")
            .and_then(toml::Value::as_str)
            .unwrap_or(CUSTOM_PROVIDER_ID)
            .to_owned(),
    })
}

pub fn load_saved_format_target(active_model: Option<&str>) -> Option<ProviderSetup> {
    load_saved_format_target_at(&crate::util::config::user_config_path(), active_model)
}

fn load_saved_format_target_at(path: &Path, active_model: Option<&str>) -> Option<ProviderSetup> {
    let content = crate::util::config::read_to_string_or_empty(path).ok()?;
    let config = toml::from_str::<toml::Value>(&content).ok()?;
    saved_format_target_from_toml(&config, active_model)
}

pub struct ExistingProviderSetup {
    pub base_url: String,
    pub api_key: String,
    pub format: SetupWireFormat,
    pub provider_id: String,
}

pub fn load_existing_provider_setup() -> Option<(String, String)> {
    load_existing_provider_setup_details().map(|setup| (setup.base_url, setup.api_key))
}

/// Credentials for a single `[model.<id>]` entry (base URL + key + format).
fn model_entry_provider_setup(
    parsed: &toml::Value,
    model_id: &str,
) -> Option<ExistingProviderSetup> {
    let model = parsed.get("model")?.get(model_id)?;
    let provider_binding = model
        .get("model_provider")
        .and_then(toml::Value::as_str)
        .map(str::to_owned);
    let provider = provider_binding.as_deref().and_then(|id| {
        parsed
            .get("model_providers")
            .and_then(|providers| providers.get(id))
    });
    let base_url = model
        .get("base_url")
        .or_else(|| model.get("api_base_url"))
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            provider?
                .get("base_url")
                .and_then(toml::Value::as_str)
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(str::to_owned)
        })?;
    let provider_id = provider_binding
        .clone()
        .unwrap_or_else(|| CUSTOM_PROVIDER_ID.to_owned());
    let api_key = model
        .get("api_key")
        .and_then(toml::Value::as_str)
        .map(sanitize_provider_api_key)
        .filter(|key| !key.is_empty())
        .or_else(|| {
            provider?
                .get("api_key")
                .and_then(toml::Value::as_str)
                .map(sanitize_provider_api_key)
                .filter(|key| !key.is_empty())
        })
        .or_else(|| {
            provider_setup_api_key_from_toml(parsed)
                .map(|key| sanitize_provider_api_key(&key))
                .filter(|key| !key.is_empty())
        })
        .unwrap_or_default();
    let format = model
        .get("api_backend")
        .and_then(toml::Value::as_str)
        .map(SetupWireFormat::from_api_backend)
        .or_else(|| {
            provider?
                .get("api_backend")
                .and_then(toml::Value::as_str)
                .map(SetupWireFormat::from_api_backend)
        })
        .unwrap_or_else(|| setup_wire_format_from_config(parsed));
    Some(ExistingProviderSetup {
        base_url,
        api_key,
        format,
        provider_id,
    })
}

/// First `[model.*]` entry that carries a usable base URL (direct or via its provider).
fn first_model_entry_setup(parsed: &toml::Value) -> Option<ExistingProviderSetup> {
    let models = parsed.get("model")?.as_table()?;
    for id in models.keys() {
        if let Some(setup) = model_entry_provider_setup(parsed, id) {
            return Some(setup);
        }
    }
    None
}

fn first_model_provider_setup(parsed: &toml::Value) -> Option<ExistingProviderSetup> {
    let providers = parsed.get("model_providers")?.as_table()?;
    for (id, provider) in providers {
        let Some(base_url) = provider
            .get("base_url")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_owned)
        else {
            continue;
        };
        let api_key = provider
            .get("api_key")
            .and_then(toml::Value::as_str)
            .map(sanitize_provider_api_key)
            .unwrap_or_default();
        let format = provider
            .get("api_backend")
            .and_then(toml::Value::as_str)
            .map(SetupWireFormat::from_api_backend)
            .unwrap_or_default();
        return Some(ExistingProviderSetup {
            base_url,
            api_key,
            format,
            provider_id: id.clone(),
        });
    }
    None
}

pub fn load_existing_provider_setup_details() -> Option<ExistingProviderSetup> {
    load_existing_provider_setup_details_at(&crate::util::config::user_config_path())
}

/// Path-injectable form of [`load_existing_provider_setup_details`].
pub(crate) fn load_existing_provider_setup_details_at(
    path: &Path,
) -> Option<ExistingProviderSetup> {
    let content = crate::util::config::read_to_string_or_empty(path).unwrap_or_default();
    let parsed = if content.trim().is_empty() {
        None
    } else {
        toml::from_str::<toml::Value>(&content).ok()
    };

    if let Some(parsed) = parsed.as_ref() {
        let base_url = parsed
            .get("endpoints")
            .and_then(|endpoints| {
                endpoints
                    .get("models_base_url")
                    .or_else(|| endpoints.get("api_base_url"))
                    .or_else(|| endpoints.get("xai_api_base_url"))
            })
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_owned);
        // Only credentials persisted for this provider count. Ambient first-party
        // key variables are not a provider setup: filling one in here would point a
        // launch at a first-party endpoint nobody configured, and would attach an
        // inherited key to whatever base URL happens to be present.
        let api_key = provider_setup_api_key_from_toml(parsed)
            .map(|key| sanitize_provider_api_key(&key))
            .filter(|key| !key.is_empty())
            .unwrap_or_default();
        if let Some(base_url) = base_url {
            return Some(ExistingProviderSetup {
                base_url,
                api_key,
                format: setup_wire_format_from_config(parsed),
                provider_id: setup_profile_id_from_config(parsed)
                    .unwrap_or_else(|| CUSTOM_PROVIDER_ID.to_owned()),
            });
        }
        if let Some(setup) = first_model_provider_setup(parsed) {
            return Some(setup);
        }
        if let Some(setup) = first_model_entry_setup(parsed) {
            return Some(setup);
        }
    }
    None
}

/// Prefer the active model's own endpoint when `/models` is opened mid-session.
pub fn load_existing_provider_setup_for_model(model_id: &str) -> Option<ExistingProviderSetup> {
    load_existing_provider_setup_for_model_at(&crate::util::config::user_config_path(), model_id)
}

fn load_existing_provider_setup_for_model_at(
    path: &Path,
    model_id: &str,
) -> Option<ExistingProviderSetup> {
    let content = crate::util::config::read_to_string_or_empty(path).ok()?;
    if content.trim().is_empty() {
        return load_existing_provider_setup_details_at(path);
    }
    let parsed = toml::from_str::<toml::Value>(&content).ok()?;
    model_entry_provider_setup(&parsed, model_id)
        .or_else(|| load_existing_provider_setup_details_at(path))
}

#[cfg(test)]
mod effort_probe_tests {
    use super::*;

    #[test]
    fn mistral_lists_the_vibe_model_catalog() {
        assert_eq!(
            resolve_provider_models_list_url("https://api.mistral.ai/v1", Some("mistral-auth")),
            "https://api.mistral.ai/v1/model-catalog?surface=vibe-code"
        );
        let body = serde_json::json!({
            "models": [
                {
                    "id": "mistral-large-4-0",
                    "label": "Mistral Large 4",
                    "provider": "mistral",
                    "max_context_length": 1048576,
                    "parameters": {"reasoning": ["low", "medium", "high"]},
                    "capabilities": {"function_calling": true}
                },
                {
                    "id": "zai-glm-5-3",
                    "label": "GLM 5.3 (Mistral Hosted)",
                    "provider": "mistral",
                    "parameters": {"reasoning": ["high"]},
                    "capabilities": {"function_calling": true}
                },
                {
                    "id": "embed",
                    "label": "Embed",
                    "provider": "mistral",
                    "capabilities": {"function_calling": false}
                },
                {
                    "id": "other",
                    "label": "Other host",
                    "provider": "elsewhere",
                    "capabilities": {"function_calling": true}
                }
            ]
        });
        let models = parse_openai_models_list_for(&body, Some("mistral-oidc"));
        assert_eq!(
            models.iter().map(|model| model.name.as_str()).collect::<Vec<_>>(),
            vec!["Mistral Large 4", "GLM 5.3 (Mistral Hosted)"]
        );
        assert!(models[0].supports_thinking);
        assert_eq!(models[0].context_window, Some(1_048_576));
    }

    #[test]
    fn reads_supported_values_from_a_rejection() {
        let body = r#"{"error":{"message":"Bad request (400): reasoning_effort 'test' is not supported for this model; supported values: ['low', 'high', 'max']"}}"#;
        assert_eq!(
            parse_supported_efforts(body),
            Some(vec!["low".to_owned(), "high".to_owned(), "max".to_owned()])
        );
    }

    #[test]
    fn keeps_only_levels_this_client_can_send() {
        let body = "supported values: ['low', 'turbo', 'xhigh']";
        assert_eq!(
            parse_supported_efforts(body),
            Some(vec!["low".to_owned(), "xhigh".to_owned()])
        );
    }

    #[test]
    fn message_without_the_marker_yields_nothing() {
        assert_eq!(parse_supported_efforts("model not found"), None);
        assert_eq!(parse_supported_efforts("supported values: []"), None);
    }

    #[test]
    fn chat_url_respects_the_v1_suffix() {
        assert_eq!(
            provider_chat_url("https://api.example.com/v1"),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            provider_chat_url("https://api.example.com"),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            provider_chat_url("https://api.sarvam.ai/v2"),
            "https://api.sarvam.ai/v2/chat/completions"
        );
        assert_eq!(
            provider_models_list_url("https://api.sarvam.ai/v2"),
            "https://api.sarvam.ai/v2/models"
        );
    }
}

#[cfg(test)]
mod tests {
    /// The Codex catalog is not OpenAI-shaped: `/v1/models` 404s, so the generic
    /// resolver would leave the picker on the curated fallback list.
    #[test]
    fn codex_models_list_url_is_not_openai_shaped() {
        let url = super::resolve_provider_models_list_url(
            "https://chatgpt.com/backend-api/codex",
            Some(crate::agent::codex_oauth::CODEX_PROVIDER_ID),
        );
        assert_eq!(url, crate::agent::codex_oauth::models_list_url());
        assert!(!url.contains("/v1/models"));
        assert!(url.contains("client_version="));
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn usage_provider_label_never_reports_urls() {
        for profile in SETUP_PROVIDERS {
            let label = usage_provider_label(profile.base_url);
            // Profiles sharing an endpoint report the first one's id.
            assert!(
                label == "local" || SETUP_PROVIDERS.iter().any(|p| p.id == label),
                "{} mapped to {label}",
                profile.id
            );
            // A trailing slash does not change the label.
            assert_eq!(
                usage_provider_label(&format!("{}/", profile.base_url)),
                label
            );
        }
        assert_eq!(usage_provider_label("http://127.0.0.1:9999/v1"), "local");
        assert_eq!(usage_provider_label("http://localhost:8080/v1"), "local");
        assert_eq!(
            usage_provider_label("https://llm.corp.internal/v1"),
            "custom"
        );
        assert_eq!(usage_provider_label("not a url"), "custom");
    }

    /// Spawn a local endpoint that records `(path, authorization, body)` of every request.
    async fn recording_endpoint() -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<(String, String, serde_json::Value)>>>,
    ) {
        use axum::{body::Bytes, extract::Request};
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let app = axum::Router::new().fallback(move |req: Request| {
            let log = log.clone();
            async move {
                let path = req.uri().path().to_owned();
                let auth = req
                    .headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                let body: Bytes = axum::body::to_bytes(req.into_body(), 1 << 20)
                    .await
                    .unwrap_or_default();
                let body = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                log.lock().unwrap().push((path, auth, body));
                axum::response::Response::builder()
                    .status(401)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        r#"{"error":{"message":"recorded"}}"#,
                    ))
                    .unwrap()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/v1"), seen)
    }

    fn setup(url: &str, key: &str, model: &str) -> ProviderSetup {
        ProviderSetup {
            base_url: url.to_owned(),
            api_key: key.to_owned(),
            model_id: model.to_owned(),
            model_name: model.to_owned(),
            format: SetupWireFormat::Openai,
            provider_id: CUSTOM_PROVIDER_ID.to_owned(),
        }
    }

    #[test]
    fn setup_never_writes_allowlist_and_drops_stale_routing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[model.model-b]\nmodel = \"model-b\"\napi_base_url = \"https://old.example/v1\"\nenv_key = \"OLD_PROVIDER_KEY\"\n",
        )
        .unwrap();
        persist_provider_setup_at(
            &path,
            &setup(
                "https://provider-b.example/v1",
                "sk-provider-b-222",
                "model-b",
            ),
        )
        .unwrap();
        let raw: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(raw["models"].get("allowed_models").is_none());
        let table = raw["model"]["model-b"].as_table().unwrap();
        assert!(!table.contains_key("api_base_url"));
        assert!(!table.contains_key("env_key"));
        assert_eq!(table["api_key"].as_str(), Some("sk-provider-b-222"));
    }

    #[test]
    fn supercharge_setup_saves_the_chat_key_for_search_unless_one_exists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let setup = ProviderSetup {
            provider_id: "supercharge".into(),
            ..setup(
                "https://api.superchargeai.in/v1",
                "sk-sc-chat",
                "openai/gpt-6-luna",
            )
        };
        persist_provider_setup_at(&path, &setup).unwrap();
        let raw: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            raw["toolset"]["web_search"]["supercharge_api_key"].as_str(),
            Some("sk-sc-chat")
        );
        std::fs::write(
            &path,
            "[toolset.web_search]\nsupercharge_api_key = \"sk-sc-search\"\n",
        )
        .unwrap();
        persist_provider_setup_at(&path, &setup).unwrap();
        let raw: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            raw["toolset"]["web_search"]["supercharge_api_key"].as_str(),
            Some("sk-sc-search")
        );
    }

    #[test]
    fn setup_drops_leftover_setup_allowlist_but_keeps_hand_written_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &setup("https://provider-a.example/v1", "sk-a-111", "model-a"),
        )
        .unwrap();
        // What 1.3.42 could leave behind: only setup-written model ids.
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replace("[models]\n", "[models]\nallowed_models = [\"model-a\"]\n");
        std::fs::write(&path, text).unwrap();
        persist_provider_setup_at(
            &path,
            &setup("https://provider-b.example/v1", "sk-b-222", "model-b"),
        )
        .unwrap();
        let raw: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(raw["models"].get("allowed_models").is_none());

        // Hand-written lists that admit the model being saved survive /setup.
        for hand in [r#"["model-*"]"#, r#"["model-c", "my-own-model"]"#] {
            let text = std::fs::read_to_string(&path).unwrap().replace(
                "[models]\n",
                &format!("[models]\nallowed_models = {hand}\n"),
            );
            std::fs::write(&path, text).unwrap();
            persist_provider_setup_at(
                &path,
                &setup("https://provider-c.example/v1", "sk-c-333", "model-c"),
            )
            .unwrap();
            let raw: toml::Value =
                toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert!(
                raw["models"].get("allowed_models").is_some(),
                "{hand} is hand-written"
            );
            let mut doc: toml::Value = raw.clone();
            doc["models"]
                .as_table_mut()
                .unwrap()
                .remove("allowed_models");
            std::fs::write(&path, toml::to_string(&doc).unwrap()).unwrap();
        }
    }

    const FIELD_DEFAULT: &str = "community/morriszdweck/glm-5.3-flash-free";
    const FIELD_STUDIO: &str = "studio-bkf6jzvemvbu80ni-d56c25911e6255bf";

    /// The config a real user had after Supercharge Studio and then /setup: a Studio model with
    /// a dead key, a /setup default, and every role model plus `allowed_models` on the Studio id.
    fn write_field_config(path: &std::path::Path) {
        persist_provider_setup_at(
            path,
            &setup(
                "https://gen.pollinations.example/v1",
                "sk-poll-111",
                FIELD_DEFAULT,
            ),
        )
        .unwrap();
        let text = std::fs::read_to_string(path).unwrap().replace(
            "[models]\n",
            &format!(
                "[models]\nweb_search = \"{s}\"\nsession_summary = \"{s}\"\nprompt_suggestion = \"{s}\"\nimage_description = \"{s}\"\nallowed_models = [\"{s}\"]\n",
                s = FIELD_STUDIO
            ),
        );
        let text = format!(
            "{text}\n[model.{s}]\nmodel = \"glm-4-flash\"\nbase_url = \"https://llm-api.studio-upstream.example/v1\"\napi_key = \"sk-dead-quota\"\nname = \"Studio model\"\n\n[ui]\nfork_secondary_model = \"{s}\"\n",
            s = FIELD_STUDIO
        );
        std::fs::write(path, text).unwrap();
    }

    fn field_catalog(
        cfg: &crate::agent::config::Config,
    ) -> indexmap::IndexMap<String, crate::agent::config::ModelEntry> {
        let listed = crate::agent::config::resolve_model_list(cfg, None);
        let template = listed.get(FIELD_DEFAULT).unwrap().clone();
        let mut prefetched = listed.clone();
        for id in ["fast-model", "large-model"] {
            let mut entry = template.clone();
            entry.info.model = id.to_owned();
            prefetched.insert(id.to_owned(), entry);
        }
        crate::agent::remote_config::resolve_model_catalog(cfg, Some(prefetched))
    }

    /// Regression (1.3.44 field report): a Studio-only `allowed_models` locked every /setup model
    /// out and sessions ran on the dead Studio model. On load the list is ignored, the default is
    /// used, and role models resolve to the default; the next /setup removes the list and repoints
    /// every role model.
    #[test]
    fn studio_leftovers_never_lock_out_or_hijack_the_setup_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        write_field_config(&path);

        // On load, before any /setup.
        let raw: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let cfg = crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap();
        assert!(
            crate::agent::remote_config::stale_user_allowlist_reason(
                &cfg,
                cfg.models.allowed_models.as_deref().unwrap()
            )
            .is_some()
        );
        let catalog = field_catalog(&cfg);
        for id in [FIELD_DEFAULT, "fast-model", "large-model"] {
            assert!(
                catalog.get(id).is_some_and(|e| e.info.user_selectable),
                "{id} must be switchable"
            );
        }
        assert!(crate::agent::remote_config::validate_selectable(&cfg, &catalog).is_ok());
        let (picked, _, _) =
            crate::agent::remote_config::resolve_default_model(&cfg, &catalog, false);
        assert_eq!(
            picked, FIELD_DEFAULT,
            "the session must run on models.default"
        );
        let roles = crate::config::ModelOverrideConfig::resolve(None, None, &raw, None);
        assert_eq!(roles.web_search, FIELD_DEFAULT);
        assert_eq!(roles.session_summary.as_deref(), Some(FIELD_DEFAULT));
        assert_eq!(roles.image_description.as_deref(), Some(FIELD_DEFAULT));
        assert_eq!(
            roles.prompt_suggestion,
            crate::config::PromptSuggestModelPin::Pinned(FIELD_DEFAULT.to_owned())
        );

        // /setup again (same provider) and then a provider switch: list gone, roles repointed.
        for (url, model) in [
            ("https://gen.pollinations.example/v1", FIELD_DEFAULT),
            ("https://provider-b.example/v1", "model-b1"),
        ] {
            if model != FIELD_DEFAULT {
                std::fs::remove_file(&path).unwrap();
                write_field_config(&path);
            }
            persist_provider_setup_at(&path, &setup(url, "sk-new-222", model)).unwrap();
            let raw: toml::Value =
                toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert!(raw["models"].get("allowed_models").is_none(), "{model}");
            for key in [
                "web_search",
                "session_summary",
                "prompt_suggestion",
                "image_description",
            ] {
                assert_eq!(raw["models"][key].as_str(), Some(model), "models.{key}");
            }
            assert_eq!(raw["ui"]["fork_secondary_model"].as_str(), Some(model));
            assert_eq!(raw["models"]["default"].as_str(), Some(model));
            let cfg = crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap();
            let listed = crate::agent::config::resolve_model_list(&cfg, None);
            let (picked, _, _) = crate::agent::remote_config::resolve_default_model(
                &cfg,
                &crate::agent::remote_config::resolve_model_catalog(&cfg, Some(listed)),
                false,
            );
            assert_eq!(picked, model);
        }
    }

    /// Hand-written lists that admit the default are policy and stay enforced, on load and
    /// across /setup; a list that would block the default is ignored.
    #[test]
    fn hand_written_allowlist_that_admits_the_default_is_still_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &setup(
                "https://gen.pollinations.example/v1",
                "sk-poll-111",
                FIELD_DEFAULT,
            ),
        )
        .unwrap();
        let base = std::fs::read_to_string(&path).unwrap();
        for hand in [
            format!(r#"["{FIELD_DEFAULT}", "my-own-model"]"#),
            r#"["community/*"]"#.to_owned(),
        ] {
            let text = base.replace(
                "[models]\n",
                &format!("[models]\nallowed_models = {hand}\n"),
            );
            std::fs::write(&path, &text).unwrap();
            let raw: toml::Value = toml::from_str(&text).unwrap();
            let cfg = crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap();
            assert_eq!(
                crate::agent::remote_config::stale_user_allowlist_reason(
                    &cfg,
                    cfg.models.allowed_models.as_deref().unwrap()
                ),
                None,
                "{hand}"
            );
            let catalog = field_catalog(&cfg);
            assert!(catalog[FIELD_DEFAULT].info.user_selectable, "{hand}");
            assert!(
                !catalog["fast-model"].info.user_selectable,
                "{hand} must still block fast-model"
            );
            assert!(
                !catalog["large-model"].info.user_selectable,
                "{hand} must still block large-model"
            );
            let (picked, _, _) =
                crate::agent::remote_config::resolve_default_model(&cfg, &catalog, false);
            assert_eq!(picked, FIELD_DEFAULT);
            // Re-running /setup for the same default keeps the policy.
            persist_provider_setup_at(
                &path,
                &setup(
                    "https://gen.pollinations.example/v1",
                    "sk-poll-222",
                    FIELD_DEFAULT,
                ),
            )
            .unwrap();
            let raw: toml::Value =
                toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert!(
                raw["models"].get("allowed_models").is_some(),
                "{hand} is hand-written"
            );
        }
        // A list that blocks the default is not a usable policy: ignored on load.
        let text = base.replace(
            "[models]\n",
            "[models]\nallowed_models = [\"my-own-model\"]\n",
        );
        let raw: toml::Value = toml::from_str(&text).unwrap();
        let cfg = crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap();
        let catalog = field_catalog(&cfg);
        assert!(catalog.values().all(|e| e.info.user_selectable));
    }

    /// Regression: setup A, then setup B; every model B's /models lists must be switchable,
    /// including when a leftover setup-written allowlist is still on disk.
    #[test]
    fn after_switching_provider_every_listed_model_is_switchable() {
        use indexmap::IndexMap;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &setup("https://provider-a.example/v1", "sk-a-111", "model-a"),
        )
        .unwrap();
        persist_provider_setup_at(
            &path,
            &setup("https://provider-b.example/v1", "sk-b-222", "model-b1"),
        )
        .unwrap();
        let clean = std::fs::read_to_string(&path).unwrap();
        // Leftover from 1.3.42 on load (written behind setup's back, so no migration ran).
        let leftover = clean.replace(
            "[models]\n",
            "[models]\nallowed_models = [\"model-a\", \"model-b1\"]\n",
        );
        for (label, text) in [("clean", clean.as_str()), ("leftover", leftover.as_str())] {
            let raw: toml::Value = toml::from_str(text).unwrap();
            let cfg = crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap();
            // B's /models lists more than the one model setup saved.
            let listed = crate::agent::config::resolve_model_list(&cfg, None);
            let template = listed.get("model-b1").unwrap().clone();
            let mut prefetched: IndexMap<String, crate::agent::config::ModelEntry> =
                IndexMap::new();
            for id in ["model-b1", "model-b2", "model-b3"] {
                let mut entry = template.clone();
                entry.info.model = id.to_owned();
                prefetched.insert(id.to_owned(), entry);
            }
            let catalog =
                crate::agent::remote_config::resolve_model_catalog(&cfg, Some(prefetched));
            for id in ["model-b1", "model-b2", "model-b3"] {
                assert!(
                    catalog.get(id).is_some_and(|e| e.info.user_selectable),
                    "{label}: {id} must be switchable"
                );
            }
            assert!(crate::agent::remote_config::validate_selectable(&cfg, &catalog).is_ok());
        }
        // A hand-written list is still enforced, and the error says how to fix it.
        let mut raw: toml::Value = toml::from_str(&clean).unwrap();
        raw["models"].as_table_mut().unwrap().insert(
            "allowed_models".to_owned(),
            toml::Value::Array(vec!["model-b1".into(), "other".into()]),
        );
        let cfg = crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap();
        let msg = crate::agent::remote_config::allowlist_denied_message(&cfg);
        assert!(
            msg.contains("allowed_models")
                && msg.contains("[models]")
                && msg.contains("config.toml"),
            "{msg}"
        );
    }

    /// Regression: a second `/setup` that switches provider A -> B (different key) must make the
    /// next request, after a full restart (config re-read from disk), use B's key, base URL and model.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn second_setup_switching_provider_sends_new_key_url_and_model() {
        let (url_a, seen_a) = recording_endpoint().await;
        let (url_b, seen_b) = recording_endpoint().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for (url, key, model, format) in [
            (
                &url_a,
                "sk-provider-a-111",
                "model-a",
                SetupWireFormat::Anthropic,
            ),
            (
                &url_b,
                "sk-provider-b-222",
                "model-b",
                SetupWireFormat::Openai,
            ),
        ] {
            persist_provider_setup_at(
                &path,
                &ProviderSetup {
                    base_url: url.clone(),
                    api_key: key.to_owned(),
                    model_id: model.to_owned(),
                    model_name: model.to_owned(),
                    format,
                    provider_id: CUSTOM_PROVIDER_ID.to_owned(),
                },
            )
            .unwrap();
        }
        let raw: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            provider_setup_api_key_from_toml(&raw).as_deref(),
            Some("sk-provider-b-222")
        );
        let cfg = crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap();
        let default = cfg
            .models
            .default
            .clone()
            .expect("setup writes [models] default");
        assert_eq!(default, "model-b");
        let catalog = crate::agent::config::resolve_model_list(&cfg, None);
        let entry = crate::agent::config::find_model_by_id(&catalog, &default).unwrap();
        let creds = crate::agent::config::resolve_credentials(entry, None);
        assert_eq!(creds.api_key.as_deref(), Some("sk-provider-b-222"));
        assert_eq!(creds.base_url, url_b);
        assert!(
            !entry
                .extra_headers
                .keys()
                .any(|h| h.eq_ignore_ascii_case("anthropic-version")),
            "provider A's Messages headers must not stick to provider B"
        );
        let sampler =
            crate::agent::config::sampling_config_for_model(entry, creds, None, None, None, None);
        let client = supercharge_sampler::SamplingClient::new(sampler).unwrap();
        let request: supercharge_sampling_types::types::ChatCompletionRequest =
            serde_json::from_value(json!({"messages": [{"role": "user", "content": "hi"}]}))
                .unwrap();
        let _ = client.chat_completion(request).await;

        assert!(
            seen_a.lock().unwrap().is_empty(),
            "nothing may reach provider A"
        );
        let seen = seen_b.lock().unwrap();
        let (req_path, auth, body) = seen.first().expect("request reached provider B");
        assert!(req_path.starts_with("/v1/"), "{req_path}");
        assert_eq!(auth, "Bearer sk-provider-b-222");
        assert_eq!(body["model"], "model-b");
    }

    fn with_models_server<T>(
        response: fn(&str) -> (&'static str, &'static str),
        fetch: impl FnOnce(&str) -> T,
    ) -> (T, Vec<String>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::mpsc;
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (stop, stopped) = mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            loop {
                match stopped.try_recv() {
                    Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(error) => panic!("accept model request: {error}"),
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0; 1024];
                while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).unwrap();
                    assert!(read > 0, "request ended before headers");
                    bytes.extend_from_slice(&buffer[..read]);
                    assert!(bytes.len() < 32 * 1024, "request headers too large");
                }
                let request = String::from_utf8(bytes).unwrap().to_ascii_lowercase();
                let (status, body) = response(&request);
                requests.push(request);
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            requests
        });
        let result = fetch(&base_url);
        stop.send(()).unwrap();
        (result, server.join().unwrap())
    }

    fn fetch_saved_models(
        base_url: &str,
        format: SetupWireFormat,
    ) -> Result<Vec<ProviderModel>, ProviderSetupError> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: base_url.to_owned(),
                api_key: "saved-key".to_owned(),
                model_id: "previous-model".to_owned(),
                model_name: "Previous model".to_owned(),
                format,
                provider_id: "openai".to_owned(),
            },
        )
        .unwrap();
        let config: toml::Value = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let key = provider_setup_api_key_from_toml(&config).unwrap();
        fetch_provider_models(
            config["endpoints"]["models_base_url"].as_str().unwrap(),
            &key,
            setup_wire_format_from_config(&config),
            setup_profile_id_from_config(&config).as_deref(),
        )
    }

    #[test]
    fn wire_formats_preserve_aliases_and_backend_serialization() {
        for (format, legacy_name, backend_name, display_name, auth_scheme, backend) in [
            (
                SetupWireFormat::Openai,
                "openai",
                "chat_completions",
                "Chat Completions",
                "bearer",
                ApiBackend::ChatCompletions,
            ),
            (
                SetupWireFormat::Anthropic,
                "anthropic",
                "messages",
                "Messages",
                "x_api_key",
                ApiBackend::Messages,
            ),
            (
                SetupWireFormat::Responses,
                "responses",
                "responses",
                "Responses",
                "bearer",
                ApiBackend::Responses,
            ),
        ] {
            assert_eq!(format.as_str(), legacy_name);
            assert_eq!(format.api_backend(), backend_name);
            assert_eq!(format.display_name(), display_name);
            assert_eq!(format.auth_scheme(), auth_scheme);
            for alias in [legacy_name, backend_name] {
                assert_eq!(SetupWireFormat::parse(alias), format);
                assert_eq!(SetupWireFormat::parse(&alias.to_ascii_uppercase()), format);
                assert_eq!(SetupWireFormat::from_api_backend(alias), format);
            }
            assert_eq!(serde_json::to_value(&backend).unwrap(), json!(backend_name));
            assert_eq!(
                serde_json::from_value::<ApiBackend>(json!(format.api_backend())).unwrap(),
                backend
            );
        }
        assert_eq!(SetupWireFormat::default(), SetupWireFormat::Openai);
        assert_eq!(SetupWireFormat::parse("unknown"), SetupWireFormat::Openai);
    }

    #[test]
    #[serial_test::serial]
    fn provider_setup_prefill_never_invents_a_provider_from_ambient_keys() {
        use supercharge_test_support::EnvGuard;
        let _xai = EnvGuard::set("XAI_API_KEY", "ambient-first-party-key");
        let _grok = EnvGuard::set("GROK_API_KEY", "ambient-grok-key");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        assert!(
            load_existing_provider_setup_details_at(&path).is_none(),
            "an unconfigured machine must not produce a provider setup, even with \
             XAI_API_KEY/GROK_API_KEY present: that would pre-fill /setup with an \
             api.x.ai endpoint nobody chose"
        );

        // A saved provider keeps its own key; the ambient variable is not substituted.
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: "https://inference.example.com/v1".to_owned(),
                api_key: "saved-provider-key".to_owned(),
                model_id: "saved-model".to_owned(),
                model_name: "Saved model".to_owned(),
                format: SetupWireFormat::Openai,
                provider_id: "openai".to_owned(),
            },
        )
        .unwrap();
        let existing = load_existing_provider_setup_details_at(&path).expect("saved setup");
        assert_eq!(existing.api_key, "saved-provider-key");
        assert_eq!(existing.base_url, "https://inference.example.com/v1");
        assert_ne!(existing.base_url, "https://api.x.ai/v1");
    }

    #[test]
    fn live_responses_models_use_saved_bearer_key_and_models_endpoint() {
        let (models, requests) = with_models_server(
            |_| ("200 OK", r#"{"data":[{"id":"responses-model"}]}"#),
            |base_url| fetch_saved_models(base_url, SetupWireFormat::Responses),
        );
        assert_eq!(models.unwrap()[0].id, "responses-model");
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("get /v1/models http/1.1\r\n"));
        assert!(requests[0].contains("authorization: bearer saved-key\r\n"));
        assert!(!requests[0].contains("x-api-key:"));
        assert!(!requests[0].contains("anthropic-version:"));
    }

    #[test]
    fn catalog_preserves_all_three_wire_formats() {
        for (format, backend, auth_scheme) in [
            (
                SetupWireFormat::Openai,
                ApiBackend::ChatCompletions,
                AuthScheme::Bearer,
            ),
            (
                SetupWireFormat::Anthropic,
                ApiBackend::Messages,
                AuthScheme::XApiKey,
            ),
            (
                SetupWireFormat::Responses,
                ApiBackend::Responses,
                AuthScheme::Bearer,
            ),
        ] {
            let catalog = provider_models_to_catalog(
                vec![ProviderModel {
                    id: "test-model".to_owned(),
                    name: "Test Model".to_owned(),
                    context_window: None,
                    supports_thinking: false,
                }],
                "https://api.example.com/v1",
                " test-key ",
                format,
            );
            let entry = catalog.get("test-model").unwrap();
            assert_eq!(entry.info.api_backend, backend);
            assert_eq!(entry.info.auth_scheme, auth_scheme);
            assert_eq!(entry.api_key.as_deref(), Some("test-key"));
            assert_eq!(
                entry
                    .info
                    .extra_headers
                    .get("anthropic-version")
                    .map(String::as_str),
                (format == SetupWireFormat::Anthropic).then_some("2023-06-01")
            );
        }
    }

    #[test]
    fn agentrouter_profile_uses_responses_api() {
        let profile = find_setup_provider("agentrouter").expect("agentrouter profile");
        assert_eq!(profile.base_url, "https://agentrouter.org/v1");
        assert_eq!(profile.format, SetupWireFormat::Responses);
        assert_eq!(profile.default_model, "gpt-5.6-sol");
        assert_eq!(
            provider_models_list_url(profile.base_url),
            "https://agentrouter.org/v1/models"
        );
    }

    #[test]
    fn agentrouter_catalog_fetch_carries_zcode_identity() {
        let client = crate::http::shared_startup_blocking_client();
        let request = apply_catalog_auth(
            client.get("https://agentrouter.org/v1/models"),
            "https://agentrouter.org/v1/models",
            "https://agentrouter.org/v1",
            "test-key",
            SetupWireFormat::Responses,
        )
        .build()
        .unwrap();
        assert_eq!(
            request
                .headers()
                .get("user-agent")
                .and_then(|v| v.to_str().ok()),
            Some(supercharge_sampler::agentrouter::USER_AGENT_VALUE),
            "the shared client's default UA must be replaced by the ZCode one"
        );
        assert_eq!(
            request.headers().get_all("user-agent").iter().count(),
            1,
            "exactly one user-agent line"
        );
        assert!(request.headers().contains_key("x-session-id"));
        assert!(request.headers().contains_key("x-zcode-agent"));
        assert!(request.headers().contains_key("authorization"));
    }

    #[test]
    fn non_agentrouter_catalog_fetch_has_no_zcode_identity() {
        let client = crate::http::shared_startup_blocking_client();
        let request = apply_catalog_auth(
            client.get("https://api.example.com/v1/models"),
            "https://api.example.com/v1/models",
            "https://api.example.com/v1",
            "test-key",
            SetupWireFormat::Openai,
        )
        .build()
        .unwrap();
        assert!(!request.headers().contains_key("x-zcode-agent"));
        assert!(!request.headers().contains_key("x-session-id"));
    }

    fn format_target_config() -> toml::Value {
        toml::from_str(
            r#"
            [models]
            default = "saved"
            [model_providers.setup]
            base_url = "https://api.example.com/v1"
            api_key = "saved-key"
            api_backend = "messages"
            id = "custom"
            [model.saved]
            model_provider = "setup"
            name = "Saved Model"
            [model.active]
            base_url = "https://api.example.com/v1/"
            [model.foreign]
            model_provider = "other"
            base_url = "https://api.example.com/v1"
            api_key = "foreign-key"
            [model.stale]
            model_provider = "setup"
            base_url = "https://other.example.com/v1"
        "#,
        )
        .unwrap()
    }

    #[test]
    fn saved_format_target_loads_real_config_document_and_model_override() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert!(load_saved_format_target_at(&path, None).is_none());
        let mut config = format_target_config();
        config["model"]["saved"].as_table_mut().unwrap().insert(
            "api_backend".to_owned(),
            toml::Value::String("responses".to_owned()),
        );
        std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
        let setup = load_saved_format_target_at(&path, Some("foreign")).unwrap();
        assert_eq!(setup.model_id, "saved");
        assert_eq!(setup.format, SetupWireFormat::Responses);
        assert_eq!(setup.api_key, "saved-key");
        persist_provider_setup_at(&path, &setup).unwrap();
        let setup = load_saved_format_target_at(&path, Some("saved")).unwrap();
        assert_eq!(setup.format, SetupWireFormat::Responses);
        assert_eq!(setup.model_name, "Saved Model");
        std::fs::write(&path, "[invalid").unwrap();
        assert!(load_saved_format_target_at(&path, Some("saved")).is_none());
        std::fs::write(&path, "").unwrap();
        assert!(load_saved_format_target_at(&path, Some("saved")).is_none());
    }

    #[test]
    fn saved_format_target_uses_only_provider_models() {
        let config = format_target_config();
        for (active, expected) in [
            (Some("active"), "active"),
            (Some("saved"), "saved"),
            (Some("foreign"), "saved"),
            (Some("stale"), "saved"),
            (Some("catalog-only"), "saved"),
            (None, "saved"),
        ] {
            let target = saved_format_target_from_toml(&config, active).unwrap();
            assert_eq!(target.model_id, expected);
            assert_eq!(target.api_key, "saved-key");
            assert_eq!(target.base_url, "https://api.example.com/v1");
            assert_eq!(target.format, SetupWireFormat::Anthropic);
            assert_eq!(target.provider_id, "custom");
        }
        assert_eq!(
            saved_format_target_from_toml(&config, None)
                .unwrap()
                .model_name,
            "Saved Model"
        );
    }

    #[test]
    fn saved_format_target_requires_saved_setup_and_safe_default() {
        assert!(
            saved_format_target_from_toml(&toml::Value::Table(Default::default()), Some("active"))
                .is_none()
        );
        let mut config = format_target_config();
        config["models"]["default"] = toml::Value::String("foreign".to_owned());
        assert!(saved_format_target_from_toml(&config, None).is_none());
        assert!(saved_format_target_from_toml(&config, Some("stale")).is_none());
        assert_eq!(
            saved_format_target_from_toml(&config, Some("active"))
                .unwrap()
                .model_id,
            "active"
        );
        config["model_providers"]["setup"]["base_url"] =
            toml::Value::String("not a URL".to_owned());
        assert!(saved_format_target_from_toml(&config, Some("active")).is_none());
    }

    #[test]
    fn sequential_format_persistence_preserves_credentials_and_unrelated_settings() {
        for inline_headers in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            let config = format_target_config();
            let mut document = toml::to_string(&config)
                .unwrap()
                .parse::<toml_edit::DocumentMut>()
                .unwrap();
            document["model"]["saved"]["temperature"] = toml_edit::value(0.4);
            if inline_headers {
                let mut headers = toml_edit::InlineTable::new();
                headers.insert("X-Tenant", "tenant".into());
                headers.insert("Anthropic-Version", "old".into());
                document["model"]["saved"]["extra_headers"] = toml_edit::value(headers);
            } else {
                document["model"]["saved"]["extra_headers"]["X-Tenant"] =
                    toml_edit::value("tenant");
            }
            std::fs::write(&path, document.to_string()).unwrap();
            for format in [
                SetupWireFormat::Anthropic,
                SetupWireFormat::Responses,
                SetupWireFormat::Anthropic,
                SetupWireFormat::Openai,
            ] {
                let before: toml::Value =
                    toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
                let mut target = saved_format_target_from_toml(&before, Some("foreign")).unwrap();
                target.format = format;
                persist_provider_setup_at(&path, &target).unwrap();
                let after: toml::Value =
                    toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
                let restored = saved_format_target_from_toml(&after, Some("saved")).unwrap();
                assert_eq!(restored.format, format);
                assert_eq!(restored.api_key, "saved-key");
                assert_eq!(restored.model_id, "saved");
                assert_eq!(restored.model_name, "Saved Model");
                assert_eq!(after["model"]["foreign"], before["model"]["foreign"]);
                assert_eq!(after["model"]["saved"]["temperature"].as_float(), Some(0.4));
                assert_eq!(
                    after["model"]["saved"]["auth_scheme"].as_str(),
                    Some(format.auth_scheme())
                );
                assert_eq!(
                    after["model"]["saved"]["api_backend"].as_str(),
                    Some(format.api_backend())
                );
                let headers = after["model"]["saved"]["extra_headers"].as_table().unwrap();
                assert_eq!(headers["X-Tenant"].as_str(), Some("tenant"));
                assert_eq!(
                    headers
                        .keys()
                        .any(|name| name.eq_ignore_ascii_case("anthropic-version")),
                    format == SetupWireFormat::Anthropic
                );
            }
        }
    }

    #[test]
    fn persistence_round_trips_all_three_wire_formats() {
        for format in [
            SetupWireFormat::Openai,
            SetupWireFormat::Anthropic,
            SetupWireFormat::Responses,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            persist_provider_setup_at(
                &path,
                &ProviderSetup {
                    base_url: "https://api.example.com/v1".to_owned(),
                    api_key: "test-key".to_owned(),
                    model_id: "test-model".to_owned(),
                    model_name: "Test Model".to_owned(),
                    format,
                    provider_id: CUSTOM_PROVIDER_ID.to_owned(),
                },
            )
            .unwrap();
            let parsed: toml::Value =
                toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(
                parsed["model_providers"]["setup"]["api_backend"].as_str(),
                Some(format.api_backend())
            );
            assert_eq!(
                parsed["model"]["test-model"]["api_backend"].as_str(),
                Some(format.api_backend())
            );
            assert_eq!(
                parsed["model"]["test-model"]["auth_scheme"].as_str(),
                Some(format.auth_scheme())
            );
            assert_eq!(
                parsed["endpoints"]["models_list_url"].as_str(),
                Some("https://api.example.com/v1/models")
            );
            assert_eq!(setup_wire_format_from_config(&parsed), format);
            assert_eq!(first_model_provider_setup(&parsed).unwrap().format, format);
        }
    }

    #[test]
    fn saved_responses_backends_restore_without_downgrade() {
        let parsed: toml::Value = toml::from_str(
            r#"
            [endpoints]
            models_base_url = "https://api.example.com/v1"
            [model_providers.setup]
            base_url = "https://api.example.com/v1"
            api_backend = "responses"
            id = "custom"
            "#,
        )
        .unwrap();
        assert_eq!(
            setup_wire_format_from_config(&parsed),
            SetupWireFormat::Responses
        );
        assert_eq!(
            first_model_provider_setup(&parsed).unwrap().format,
            SetupWireFormat::Responses
        );

        let parsed: toml::Value = toml::from_str(
            r#"
            [model_providers.saved]
            base_url = "https://api.example.com/v1"
            api_backend = "responses"
            "#,
        )
        .unwrap();
        let restored = first_model_provider_setup(&parsed).unwrap();
        assert_eq!(restored.format, SetupWireFormat::Responses);
        assert_eq!(restored.base_url, "https://api.example.com/v1");
        assert_eq!(restored.provider_id, "saved");
        assert!(restored.api_key.is_empty());
    }

    #[test]
    fn only_local_server_profiles_are_key_optional() {
        let optional: Vec<&str> = SETUP_PROVIDERS
            .iter()
            .filter(|p| setup_provider_key_optional(p))
            .map(|p| p.id)
            .collect();
        assert_eq!(optional, vec!["ollama", "lmstudio"]);
        for p in SETUP_PROVIDERS
            .iter()
            .filter(|p| !setup_provider_key_optional(p))
        {
            assert!(p.base_url.starts_with("https://"), "{} is remote", p.id);
        }
    }

    #[test]
    fn key_optional_provider_lists_and_saves_without_key() {
        let (models, requests) = with_models_server(
            |_| ("200 OK", r#"{"data":[{"id":"local-model"}]}"#),
            |base_url| fetch_provider_models(base_url, "", SetupWireFormat::Openai, Some("ollama")),
        );
        assert_eq!(models.unwrap()[0].id, "local-model");
        assert_eq!(requests.len(), 1);
        assert!(
            !requests[0].contains("authorization:"),
            "no credential is sent"
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: "http://127.0.0.1:11434/v1".into(),
                api_key: String::new(),
                model_id: "local-model".into(),
                model_name: "local-model".into(),
                format: SetupWireFormat::Openai,
                provider_id: "ollama".into(),
            },
        )
        .unwrap();
        let saved = load_existing_provider_setup_details_at(&path).unwrap();
        assert_eq!(saved.provider_id, "ollama");
        assert_eq!(saved.base_url, "http://127.0.0.1:11434/v1");
        assert!(saved.api_key.is_empty());
    }

    #[test]
    fn live_models_use_saved_bearer_key_without_anonymous_union() {
        let (models, requests) = with_models_server(
            |request| {
                if request.contains("authorization: bearer saved-key\r\n") {
                    ("200 OK", r#"{"data":[{"id":"private-model"}]}"#)
                } else {
                    ("200 OK", r#"{"data":[{"id":"public-only-model"}]}"#)
                }
            },
            |base_url| fetch_saved_models(base_url, SetupWireFormat::Openai),
        );
        let models = models.unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "private-model");
        assert_eq!(requests.len(), 1, "must not probe anonymously first");
        assert!(requests[0].starts_with("get /v1/models http/1.1\r\n"));
        assert!(requests[0].contains("authorization: bearer saved-key\r\n"));
    }

    #[test]
    fn live_models_use_saved_anthropic_key_and_version() {
        let (models, requests) = with_models_server(
            |_| {
                (
                    "200 OK",
                    r#"{"data":[{"id":"claude-test","display_name":"Claude Test"}]}"#,
                )
            },
            |base_url| fetch_saved_models(base_url, SetupWireFormat::Anthropic),
        );
        assert_eq!(models.unwrap()[0].name, "Claude Test");
        assert_eq!(requests.len(), 1);
        assert!(requests[0].contains("x-api-key: saved-key\r\n"));
        assert!(requests[0].contains("anthropic-version: 2023-06-01\r\n"));
        assert!(!requests[0].contains("authorization:"));
    }

    #[test]
    fn live_models_allow_anonymous_requests_only_without_key() {
        let (models, requests) = with_models_server(
            |_| ("200 OK", r#"{"data":[{"id":"local-model"}]}"#),
            |base_url| {
                fetch_provider_models(base_url, "  ", SetupWireFormat::Openai, Some("ollama"))
            },
        );
        assert_eq!(models.unwrap()[0].id, "local-model");
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].contains("authorization:"));
        assert!(!requests[0].contains("x-api-key:"));
    }

    #[test]
    fn live_models_surface_http_errors_without_curated_fallback() {
        for key in ["saved-key", ""] {
            let (result, requests) = with_models_server(
                |request| {
                    if request.contains("authorization:") {
                        ("401 Unauthorized", r#"{"error":"invalid key"}"#)
                    } else {
                        ("403 Forbidden", r#"{"error":"key required"}"#)
                    }
                },
                |base_url| {
                    fetch_provider_models(base_url, key, SetupWireFormat::Openai, Some("openai"))
                },
            );
            let error = result.unwrap_err().to_string();
            assert!(error.contains(if key.is_empty() {
                "HTTP 403"
            } else {
                "HTTP 401"
            }));
            assert!(error.contains(if key.is_empty() {
                "key required"
            } else {
                "invalid key"
            }));
            assert_eq!(requests.len(), 1);
        }
    }

    #[test]
    fn live_models_surface_empty_catalog_without_curated_fallback() {
        for key in ["saved-key", ""] {
            let (result, requests) = with_models_server(
                |_| ("200 OK", r#"{"data":[]}"#),
                |base_url| {
                    fetch_provider_models(base_url, key, SetupWireFormat::Openai, Some("openai"))
                },
            );
            assert_eq!(
                result.unwrap_err(),
                ProviderSetupError::Fetch("provider returned no models".to_owned())
            );
            assert_eq!(requests.len(), 1);
        }
    }

    #[test]
    fn provider_models_to_catalog_uses_setup_auth_and_backend() {
        let models = vec![
            ProviderModel {
                id: "kimi-code".to_owned(),
                name: "Kimi Code".to_owned(),
                context_window: None,
                supports_thinking: false,
            },
            ProviderModel {
                id: "openai".to_owned(),
                name: "openai".to_owned(),
                context_window: None,
                supports_thinking: false,
            },
        ];
        let catalog = provider_models_to_catalog(
            models,
            "https://gen.pollinations.ai/v1",
            "test-key",
            SetupWireFormat::Openai,
        );
        assert_eq!(catalog.len(), 2);
        let entry = catalog.get("kimi-code").expect("kimi-code");
        assert_eq!(entry.name.as_deref(), Some("Kimi Code"));
        assert_eq!(entry.info.api_backend, ApiBackend::ChatCompletions);
        assert_eq!(entry.info.auth_scheme, AuthScheme::Bearer);
        assert_eq!(entry.api_key.as_deref(), Some("test-key"));
    }

    #[test]
    fn normalizes_https_and_strips_models_suffix() {
        assert_eq!(
            normalize_provider_base_url("https://api.openai.com/v1/models").unwrap(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            normalize_provider_base_url("api.openai.com/v1").unwrap(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            normalize_provider_base_url("http://127.0.0.1:11434/v1/").unwrap(),
            "http://127.0.0.1:11434/v1"
        );
    }

    #[test]
    fn rejects_insecure_remote_http() {
        assert_eq!(
            normalize_provider_base_url("http://example.com/v1").unwrap_err(),
            ProviderSetupError::InsecureHttp
        );
    }

    #[test]
    fn reasoning_effort_ids_by_family() {
        assert_eq!(
            reasoning_effort_ids_for_model("gpt-6-astra"),
            &["xhigh", "high", "medium", "low"]
        );
        assert_eq!(
            reasoning_effort_ids_for_model("gpt-5"),
            &["high", "medium", "low"]
        );
        assert_eq!(
            reasoning_effort_ids_for_model("o4-mini"),
            &["high", "medium", "low"]
        );
        assert!(reasoning_effort_ids_for_model("gpt-4o").is_empty());
    }

    #[test]
    fn infers_thinking_for_current_families() {
        for id in [
            "gpt-6-astra",
            "gpt-5.2",
            "openai/gpt-5-mini",
            "o1",
            "o3-pro",
            "o4-mini",
            "claude-3-7-sonnet-20250219",
            "claude-sonnet-4-5",
            "claude-opus-4-1",
            "gemini-2.5-pro",
            "gemini-3-flash",
            "deepseek-r1",
            "deepseek-reasoner",
            "qwq-32b",
            "qwen3-235b-a22b",
            "gpt-oss-120b",
            "my-thinking-model",
        ] {
            assert!(infer_thinking_from_id(id), "{id} should infer thinking");
        }
        for id in [
            "gpt-4o",
            "gpt-4.1-mini",
            "claude-3-5-sonnet",
            "gemini-2.0-flash",
            "deepseek-chat",
            "llama-3.3-70b",
            "text-embedding-3-large",
        ] {
            assert!(
                !infer_thinking_from_id(id),
                "{id} should not infer thinking"
            );
        }
    }

    #[test]
    fn metadata_thinking_wins_over_name() {
        use serde_json::json;
        assert_eq!(
            model_metadata_thinking(
                &json!({"supported_parameters":["tools","reasoning","include_reasoning"]})
            ),
            Some(true)
        );
        assert_eq!(
            model_metadata_thinking(&json!({"supported_parameters":["tools","temperature"]})),
            Some(false)
        );
        assert_eq!(
            model_metadata_thinking(&json!({"capabilities":{"reasoning":true}})),
            Some(true)
        );
        assert_eq!(
            model_metadata_thinking(&json!({"capabilities":{"thinking":false}})),
            Some(false)
        );
        assert_eq!(
            model_metadata_thinking(&json!({"thinking":{"supported":true}})),
            Some(true)
        );
        assert_eq!(
            model_metadata_thinking(&json!({"features":["vision","reasoning"]})),
            Some(true)
        );
        assert_eq!(model_metadata_thinking(&json!({"id":"x"})), None);
        assert!(model_entry_supports_thinking(
            &json!({"id":"gpt-6-astra"}),
            "gpt-6-astra",
            ""
        ));
        assert!(!model_entry_supports_thinking(
            &json!({"supported_parameters":["tools"]}),
            "o3",
            ""
        ));
    }

    #[test]
    fn skips_embedding_and_audio_models() {
        let body = json!({
            "data": [
                {"id": "gpt-4o"},
                {"id": "text-embedding-3-large"},
                {"id": "whisper-1"},
            ]
        });
        let models = parse_openai_models_list(&body);
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["gpt-4o"]
        );
    }

    #[test]
    fn parses_openai_model_list() {
        let body = json!({
            "object": "list",
            "data": [
                {"id": "gpt-4o", "object": "model"},
                {"id": "o3-mini", "name": "o3 mini"},
                {"object": "model"},
            ]
        });
        let models = parse_openai_models_list(&body);
        assert_eq!(
            models,
            vec![
                ProviderModel {
                    id: "gpt-4o".to_owned(),
                    name: "gpt-4o".to_owned(),
                    context_window: None,
                    supports_thinking: false,
                },
                ProviderModel {
                    id: "o3-mini".to_owned(),
                    name: "o3 mini".to_owned(),
                    context_window: None,
                    supports_thinking: true,
                },
            ]
        );
    }

    #[test]
    fn parses_title_as_display_name_fallback() {
        // parse_openai_models_list sorts by id, so assert by id → name map.
        let models = parse_openai_models_list(&json!({
            "data": [
                {"id": "pollinations/foo", "title": " Foo Title "},
                {"id": "pollinations/bar", "display_name": "Bar", "title": "Ignored"},
                {"id": "pollinations/baz", "title": " ", "name": "Baz Name"}
            ]
        }));
        let by_id: std::collections::BTreeMap<_, _> =
            models.into_iter().map(|m| (m.id, m.name)).collect();
        assert_eq!(
            by_id.get("pollinations/foo").map(String::as_str),
            Some("Foo Title")
        );
        assert_eq!(
            by_id.get("pollinations/bar").map(String::as_str),
            Some("Bar")
        );
        assert_eq!(
            by_id.get("pollinations/baz").map(String::as_str),
            Some("Baz Name")
        );
    }

    #[test]
    fn parses_anthropic_display_names_with_name_and_id_fallbacks() {
        let models = parse_openai_models_list(&json!({
            "data": [
                {"id": "a", "display_name": " Claude A ", "name": "legacy"},
                {"id": "b", "display_name": " ", "name": "Claude B"},
                {"id": "c", "display_name": null, "name": " "}
            ]
        }));
        assert_eq!(
            models
                .iter()
                .map(|model| model.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Claude A", "Claude B", "c"]
        );
    }

    #[test]
    fn load_existing_falls_back_to_model_entry_base_url() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
            [model.my-custom]
            model = "my-custom"
            base_url = "https://custom.example/v1"
            api_key = "sk-custom-key-1234567890"
            api_backend = "responses"
            "#,
        )
        .unwrap();
        let setup = load_existing_provider_setup_details_at(&path).expect("model entry setup");
        assert_eq!(setup.base_url, "https://custom.example/v1");
        assert_eq!(setup.api_key, "sk-custom-key-1234567890");
        assert_eq!(setup.format, SetupWireFormat::Responses);
        let for_model =
            load_existing_provider_setup_for_model_at(&path, "my-custom").expect("for model");
        assert_eq!(for_model.base_url, "https://custom.example/v1");
    }

    #[test]
    fn setup_key_fallback_ignores_unrelated_models() {
        let config: toml::Value = toml::from_str(
            r#"
            [endpoints]
            models_base_url = "https://api.example.com/v1"
            [model.a_unrelated]
            base_url = "https://other.example.com/v1"
            api_key = "wrong-key"
            [model.z_matching]
            base_url = "https://api.example.com/v1/"
            api_key = "right-key"
        "#,
        )
        .unwrap();
        assert_eq!(
            provider_setup_api_key_from_toml(&config).as_deref(),
            Some("right-key")
        );
        let mut config = config;
        config["model"].as_table_mut().unwrap().remove("z_matching");
        assert_eq!(provider_setup_api_key_from_toml(&config), None);
    }

    #[test]
    fn setup_key_fallback_accepts_setup_binding_without_endpoint() {
        let config: toml::Value = toml::from_str(
            r#"
            [model.a_unrelated]
            api_key = "wrong-key"
            [model.z_setup]
            model_provider = "setup"
            api_key = "setup-key"
        "#,
        )
        .unwrap();
        assert_eq!(
            provider_setup_api_key_from_toml(&config).as_deref(),
            Some("setup-key")
        );
    }

    #[test]
    fn setup_key_fallback_rejects_stale_setup_model_at_other_endpoint() {
        let config: toml::Value = toml::from_str(
            r#"
            [endpoints]
            models_base_url = "https://current.example.com/v1"
            [model.old_setup]
            model_provider = "setup"
            base_url = "https://old.example.com/v1"
            api_key = "old-key"
        "#,
        )
        .unwrap();
        assert_eq!(provider_setup_api_key_from_toml(&config), None);
    }

    #[test]
    fn setup_provider_key_takes_precedence_over_model_key() {
        let config: toml::Value = toml::from_str(
            r#"
            [model_providers.setup]
            api_key = "saved-provider-key"
            [model.setup_model]
            model_provider = "setup"
            api_key = "old-model-key"
        "#,
        )
        .unwrap();
        assert_eq!(
            provider_setup_api_key_from_toml(&config).as_deref(),
            Some("saved-provider-key")
        );
    }

    #[test]
    fn model_list_is_sorted_and_deduplicated() {
        let body = json!({
            "data": [
                {"id": "z-model"},
                {"id": "a-model", "name": "A model"},
                {"id": "z-model", "name": "Duplicate"},
            ]
        });
        let models = parse_openai_models_list(&body);
        assert_eq!(
            models,
            vec![
                ProviderModel {
                    id: "a-model".to_owned(),
                    name: "A model".to_owned(),
                    context_window: None,
                    supports_thinking: false,
                },
                ProviderModel {
                    id: "z-model".to_owned(),
                    name: "z-model".to_owned(),
                    context_window: None,
                    supports_thinking: false,
                },
            ]
        );
    }

    #[test]
    fn rejects_auth_error_text_as_api_key() {
        assert!(!is_plausible_provider_api_key(
            "Authentication required — your session has expired"
        ));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(
            persist_provider_setup_at(
                &path,
                &ProviderSetup {
                    base_url: "https://api.example.com/v1".to_owned(),
                    api_key: "Authentication required".to_owned(),
                    model_id: "test-model".to_owned(),
                    model_name: "Test model".to_owned(),
                    format: SetupWireFormat::Openai,
                    provider_id: CUSTOM_PROVIDER_ID.to_owned(),
                },
            )
            .unwrap_err(),
            ProviderSetupError::InvalidApiKey
        );
    }

    #[test]
    fn persist_writes_provider_and_model_tables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[ui]\ntheme = \"dark\"\n").unwrap();
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: "https://openrouter.ai/api/v1".to_owned(),
                api_key: "sk-test".to_owned(),
                model_id: "anthropic/claude-sonnet-4-6".to_owned(),
                model_name: "Claude Sonnet".to_owned(),
                format: SetupWireFormat::Openai,
                provider_id: "openrouter".to_owned(),
            },
        )
        .unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("theme = \"dark\""));
        assert!(body.contains("models_base_url = \"https://openrouter.ai/api/v1\""));
        assert!(body.contains("models_list_url = \"https://openrouter.ai/api/v1/models\""));
        assert!(body.contains("default = \"anthropic/claude-sonnet-4-6\""));
        assert!(body.contains("api_key = \"sk-test\""));
        assert!(body.contains("model_provider = \"setup\""));
        assert!(body.contains("id = \"openrouter\""));
        let parsed: toml::Value = toml::from_str(&body).unwrap();
        assert_eq!(
            provider_setup_api_key_from_toml(&parsed).as_deref(),
            Some("sk-test")
        );
    }

    #[test]
    fn persist_drops_setup_models_from_the_previous_provider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
            [model.old-setup]
            model = "old-setup"
            model_provider = "setup"
            base_url = "https://old.example/v1"
            api_key = "old-key"
            [model.hand-written]
            model = "hand-written"
            base_url = "https://mine.example/v1"
            api_key = "mine-key"
            "#,
        )
        .unwrap();
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: "https://api.example.com/v1".to_owned(),
                api_key: "new-key".to_owned(),
                model_id: "new-model".to_owned(),
                model_name: "New model".to_owned(),
                format: SetupWireFormat::Openai,
                provider_id: "custom".to_owned(),
            },
        )
        .unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(!body.contains("old-setup"), "{body}");
        assert!(body.contains("hand-written"), "{body}");
        assert!(body.contains("new-model"), "{body}");
    }

    #[cfg(unix)]
    #[test]
    fn persist_restricts_config_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: "https://api.example.com/v1".to_owned(),
                api_key: "test-key".to_owned(),
                model_id: "test-model".to_owned(),
                model_name: "Test model".to_owned(),
                format: SetupWireFormat::Openai,
                provider_id: CUSTOM_PROVIDER_ID.to_owned(),
            },
        )
        .unwrap();
        let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "provider credentials must be owner-only");
    }

    #[test]
    fn go_and_zen_profiles_are_separate_from_zenllm() {
        let go = find_setup_provider("opencode-go").expect("go");
        let zen = find_setup_provider("opencode-zen").expect("zen");
        let zenllm = find_setup_provider("zenllm").expect("zenllm");
        assert_eq!(go.name, "OpenCode Go");
        assert_eq!(zen.name, "OpenCode Zen");
        assert_eq!(
            go.base_url,
            supercharge_sampler::opencode_inference::GO_CHAT_BASE_URL
        );
        assert_eq!(
            zen.base_url,
            supercharge_sampler::opencode_inference::ZEN_CHAT_BASE_URL
        );
        assert_eq!(go.default_model, "glm-5.3-flash");
        assert_eq!(zen.default_model, "glm-5.3");
        assert_eq!(go.format, SetupWireFormat::Openai);
        assert_eq!(zen.format, SetupWireFormat::Openai);
        assert_eq!(zenllm.base_url, "https://api.zenllm.org/v1");
        assert_eq!(
            resolve_provider_models_list_url(go.base_url, Some(go.id)),
            supercharge_sampler::opencode_inference::GO_MODELS_URL
        );
        assert_eq!(
            resolve_provider_models_list_url(zen.base_url, Some(zen.id)),
            supercharge_sampler::opencode_inference::ZEN_MODELS_URL
        );
        assert_ne!(
            resolve_provider_models_list_url(go.base_url, Some(go.id)),
            provider_models_list_url(go.base_url)
        );
        assert_eq!(
            resolve_provider_models_list_url("http://127.0.0.1:9/v1", Some(go.id)),
            "http://127.0.0.1:9/v1/models"
        );
    }

    #[test]
    fn go_and_zen_keys_stay_isolated_from_each_other_and_setup_global() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: supercharge_sampler::opencode_inference::GO_CHAT_BASE_URL.to_owned(),
                api_key: "go-secret-key".to_owned(),
                model_id: "glm-5.3-flash".to_owned(),
                model_name: "GLM".to_owned(),
                format: SetupWireFormat::Openai,
                provider_id: "opencode-go".to_owned(),
            },
        )
        .unwrap();
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: supercharge_sampler::opencode_inference::ZEN_CHAT_BASE_URL.to_owned(),
                api_key: "zen-secret-key".to_owned(),
                model_id: "glm-5.3".to_owned(),
                model_name: "GLM 5.3".to_owned(),
                format: SetupWireFormat::Openai,
                provider_id: "opencode-zen".to_owned(),
            },
        )
        .unwrap();
        let parsed: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            isolated_provider_api_key(&parsed, "opencode-go").as_deref(),
            Some("go-secret-key")
        );
        assert_eq!(
            isolated_provider_api_key(&parsed, "opencode-zen").as_deref(),
            Some("zen-secret-key")
        );
        assert_eq!(
            active_setup_provider_id(&parsed).as_deref(),
            Some("opencode-zen")
        );
        assert_eq!(catalog_fetch_api_key(&parsed), "zen-secret-key");
        assert_ne!(catalog_fetch_api_key(&parsed), "go-secret-key");
        assert_eq!(
            parsed["endpoints"]["models_list_url"].as_str(),
            Some(supercharge_sampler::opencode_inference::ZEN_MODELS_URL)
        );
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("OPENCODE_API_KEY")
        );
        let mistral = isolated_provider_api_key(&parsed, "mistral");
        assert!(mistral.is_none() || mistral.as_deref() != Some("zen-secret-key"));
    }

    #[test]
    fn zen_eligibility_drops_free_metadata_and_keeps_paid_and_unknown() {
        let body = json!({
            "data": [
                {"id": "glm-5.3", "cost": {"input": 1.4, "output": 4.4}},
                {"id": "glm-5.3-flash-free", "cost": {"input": 0, "output": 0}},
                {"id": "mystery-model"},
                {"id": "beam-free", "free": true},
                {"id": "jev-1.13"}
            ]
        });
        let zen = parse_openai_models_list_for(
            &body,
            Some(supercharge_sampler::opencode_inference::ZEN_PROVIDER_ID),
        );
        let ids: Vec<_> = zen.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["glm-5.3", "mystery-model"]);
        let go = parse_openai_models_list_for(
            &body,
            Some(supercharge_sampler::opencode_inference::GO_PROVIDER_ID),
        );
        let go_ids: Vec<_> = go.iter().map(|m| m.id.as_str()).collect();
        assert!(go_ids.contains(&"glm-5.3-flash-free"));
        assert!(go_ids.contains(&"beam-free"));
        assert!(!go_ids.contains(&"jev-1.13"));
        assert!(zen_unsupported_model_message("glm-5.3-flash-free").contains("OpenCode Go"));
    }

    #[test]
    fn go_catalog_fetch_uses_explicit_list_path_and_saved_key() {
        let (models, requests) = with_models_server(
            |request| {
                if request.contains("get /inference/go/v1/models")
                    && request.contains("authorization: bearer go-secret-key")
                {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"glm-5.3-flash"},{"id":"beam-free"}]}"#,
                    )
                } else {
                    ("404 Not Found", r#"{"error":"wrong path or key"}"#)
                }
            },
            |base_url| {
                let list = format!(
                    "{}/inference/go/v1/models",
                    base_url.trim_end_matches("/v1")
                );
                fetch_provider_models_with_list_url(
                    base_url,
                    "go-secret-key",
                    SetupWireFormat::Openai,
                    Some("opencode-go"),
                    Some(&list),
                )
            },
        );
        let models = models.expect("catalog");
        let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
        assert!(ids.contains(&"glm-5.3-flash"));
        assert!(ids.contains(&"beam-free"));
        assert_eq!(requests.len(), 1);
        assert!(requests[0].contains("get /inference/go/v1/models"));
        assert!(requests[0].contains("authorization: bearer go-secret-key"));
        assert!(!requests[0].contains("zen-secret-key"));
    }

    #[test]
    fn zen_catalog_errors_redact_keys() {
        let (result, _) = with_models_server(
            |_| {
                (
                    "401 Unauthorized",
                    r#"{"error":"bad go-secret-key-not-in-body"}"#,
                )
            },
            |base_url| {
                fetch_provider_models(
                    base_url,
                    "super-secret-zen-key",
                    SetupWireFormat::Openai,
                    Some("opencode-zen"),
                )
            },
        );
        let error = result.unwrap_err().to_string();
        assert!(!error.contains("super-secret-zen-key"));
    }

    #[test]
    fn catalog_auth_on_canonical_inference_uses_supercharge_identity() {
        let client = crate::http::shared_startup_blocking_client();
        let endpoint = supercharge_sampler::opencode_inference::GO_MODELS_URL;
        let request = apply_catalog_auth(
            client.get(endpoint),
            endpoint,
            supercharge_sampler::opencode_inference::GO_CHAT_BASE_URL,
            "test-key",
            SetupWireFormat::Openai,
        )
        .build()
        .unwrap();
        let ua = supercharge_sampler::opencode_inference::user_agent();
        assert_eq!(
            request
                .headers()
                .get("user-agent")
                .and_then(|v| v.to_str().ok()),
            Some(ua.as_str())
        );
        assert!(
            request
                .headers()
                .contains_key(supercharge_sampler::opencode_inference::SESSION_HEADER)
        );
        assert!(!request.headers().contains_key("x-opencode-client"));
        let request = apply_catalog_auth(
            client.get("https://opencode.ai.example/inference/v1/models"),
            "https://opencode.ai.example/inference/v1/models",
            "https://opencode.ai.example/inference/openai/v1",
            "test-key",
            SetupWireFormat::Openai,
        )
        .build()
        .unwrap();
        assert!(
            !request
                .headers()
                .contains_key(supercharge_sampler::opencode_inference::SESSION_HEADER)
        );
    }
    #[test]
    fn setup_list_places_openscale_second_after_pollinations() {
        let ids: Vec<&str> = setup_provider_profiles()
            .map(|profile| profile.id)
            .collect();
        assert_eq!(ids.first().copied(), Some("supercharge"));
        assert_eq!(ids.get(1).copied(), Some("pollinations"));
        assert_eq!(ids.get(2).copied(), Some("openscale"));
        assert_eq!(
            ids,
            vec![
                "supercharge",
                "pollinations",
                "openscale",
                "openai",
                "anthropic",
                "openrouter",
                "deepseek",
                "google",
                "groq",
                "zai",
                "kimi-coding",
                "kimi",
                "qwen",
                "mistral-auth",
                "mistral-oidc",
                "mistral",
                "sarvam",
                "together",
                "fireworks",
                "grok",
                "routingrun",
                "zenllm",
                "wiro",
                "free-ai",
                "opencode-go",
                "opencode-zen",
                "agentrouter",
                "nous",
                "ollama",
                "codex",
                "lmstudio",
            ]
        );
        assert!(ids.contains(&"codex"));
        assert!(find_setup_provider("codex").is_some());
    }

    #[test]
    fn openscale_profile_uses_chat_completions_and_canonical_base() {
        let profile = find_setup_provider("openscale").expect("openscale profile");
        assert_eq!(profile.name, "OpenScale");
        assert_eq!(profile.base_url, "https://api.openscale.so/v1");
        assert_eq!(profile.format, SetupWireFormat::Openai);
        assert_eq!(profile.default_model, "deepseek/deepseek-v4.1-flash");
        assert!(profile.curated.contains(&"deepseek/deepseek-v4.1-flash"));
        assert!(profile.curated.contains(&"z-ai/glm-5.3-flash"));
        assert_eq!(
            provider_models_list_url(profile.base_url),
            "https://api.openscale.so/v1/models"
        );
        assert_eq!(
            resolve_provider_models_list_url(profile.base_url, Some(profile.id)),
            "https://api.openscale.so/v1/models"
        );
        assert!(setup_provider_profiles().any(|row| row.id == "openscale"));
    }

    #[test]
    fn openscale_normalizes_base_url_and_models_suffix() {
        assert_eq!(
            normalize_provider_base_url("https://api.openscale.so/v1").unwrap(),
            "https://api.openscale.so/v1"
        );
        assert_eq!(
            normalize_provider_base_url("https://api.openscale.so/v1/").unwrap(),
            "https://api.openscale.so/v1"
        );
        assert_eq!(
            normalize_provider_base_url("https://api.openscale.so/v1/models").unwrap(),
            "https://api.openscale.so/v1"
        );
        assert_eq!(
            normalize_provider_base_url("api.openscale.so/v1").unwrap(),
            "https://api.openscale.so/v1"
        );
    }

    #[test]
    fn openscale_catalog_fetch_is_public_without_authorization() {
        let (models, requests) = with_models_server(
            |_| {
                (
                    "200 OK",
                    r#"{"object":"list","data":[{"id":"deepseek/deepseek-v4.1-flash"},{"id":"z-ai/glm-5.3-flash"}]}"#,
                )
            },
            |base_url| {
                fetch_provider_models(base_url, "", SetupWireFormat::Openai, Some("openscale"))
            },
        );
        let models = models.expect("public catalog");
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert!(ids.contains(&"deepseek/deepseek-v4.1-flash"));
        assert!(ids.contains(&"z-ai/glm-5.3-flash"));
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("get /v1/models http/1.1\r\n"));
        assert!(!requests[0].contains("authorization:"));
        assert!(!requests[0].contains("x-api-key:"));
    }

    #[test]
    fn openscale_catalog_fetch_sends_bearer_when_key_is_present() {
        let (models, requests) = with_models_server(
            |_| {
                (
                    "200 OK",
                    r#"{"object":"list","data":[{"id":"deepseek/deepseek-v4.1-flash"}]}"#,
                )
            },
            |base_url| {
                fetch_provider_models(
                    base_url,
                    "openscale-test-key",
                    SetupWireFormat::Openai,
                    Some("openscale"),
                )
            },
        );
        assert_eq!(models.unwrap()[0].id, "deepseek/deepseek-v4.1-flash");
        assert_eq!(requests.len(), 1);
        assert!(requests[0].contains("authorization: bearer openscale-test-key\r\n"));
        assert!(!requests[0].contains("x-api-key:"));
    }

    #[test]
    fn openscale_parses_nested_catalog_context_and_reasoning() {
        let body = json!({
            "object": "list",
            "data": [
                {
                    "id": "deepseek/deepseek-v4.1-flash",
                    "name": "OpenScale catalog model",
                    "input_modalities": [{
                        "type": "text",
                        "supported_inputs": {
                            "max_context_length": { "value": 1048568, "unit": "token" }
                        }
                    }],
                    "output_modalities": [{
                        "type": "text",
                        "supported_parameters": {
                            "tools": { "type": "boolean" },
                            "reasoning": { "type": "boolean" },
                            "include_reasoning": { "type": "boolean" },
                            "reasoning_effort": {
                                "type": "enum",
                                "values": ["none", "low", "high", "max"]
                            }
                        }
                    }]
                },
                {
                    "id": "z-ai/glm-5.3-flash",
                    "name": "OpenScale catalog model 2",
                    "input_modalities": [{
                        "type": "text",
                        "supported_inputs": {
                            "max_context_length": { "value": 1048576, "unit": "token" }
                        }
                    }],
                    "output_modalities": [{
                        "type": "text",
                        "supported_parameters": {
                            "reasoning": { "type": "boolean", "default": true },
                            "include_reasoning": { "type": "boolean" }
                        }
                    }]
                }
            ]
        });
        let models = parse_openai_models_list(&body);
        let by_id: std::collections::BTreeMap<_, _> = models
            .into_iter()
            .map(|model| (model.id.clone(), model))
            .collect();
        let first = by_id.get("deepseek/deepseek-v4.1-flash").expect("first id");
        assert_eq!(first.name, "OpenScale catalog model");
        assert_eq!(first.context_window, Some(1_048_568));
        assert!(first.supports_thinking, "catalog marks reasoning support");
        let second = by_id.get("z-ai/glm-5.3-flash").expect("second id");
        assert_eq!(second.context_window, Some(1_048_576));
        assert!(second.supports_thinking);
    }

    #[test]
    fn openscale_persist_writes_chat_completions_bearer_and_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: "https://api.openscale.so/v1".to_owned(),
                api_key: "openscale-saved-key".to_owned(),
                model_id: "deepseek/deepseek-v4.1-flash".to_owned(),
                model_name: "OpenScale catalog model".to_owned(),
                format: SetupWireFormat::Openai,
                provider_id: "openscale".to_owned(),
            },
        )
        .unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("models_base_url = \"https://api.openscale.so/v1\""));
        assert!(body.contains("models_list_url = \"https://api.openscale.so/v1/models\""));
        assert!(body.contains("default = \"deepseek/deepseek-v4.1-flash\""));
        assert!(body.contains("api_key = \"openscale-saved-key\""));
        assert!(body.contains("id = \"openscale\""));
        assert!(body.contains("api_backend = \"chat_completions\""));
        assert!(body.contains("auth_scheme = \"bearer\""));
        let parsed: toml::Value = toml::from_str(&body).unwrap();
        assert_eq!(
            provider_setup_api_key_from_toml(&parsed).as_deref(),
            Some("openscale-saved-key")
        );
        assert_eq!(
            active_setup_provider_id(&parsed).as_deref(),
            Some("openscale")
        );
        assert_eq!(catalog_fetch_api_key(&parsed), "openscale-saved-key");
        let catalog = provider_models_to_catalog(
            vec![ProviderModel {
                id: "deepseek/deepseek-v4.1-flash".to_owned(),
                name: "OpenScale catalog model".to_owned(),
                context_window: Some(1_048_568),
                supports_thinking: true,
            }],
            "https://api.openscale.so/v1",
            "openscale-saved-key",
            SetupWireFormat::Openai,
        );
        let entry = catalog
            .get("deepseek/deepseek-v4.1-flash")
            .expect("catalog entry");
        assert_eq!(entry.info.api_backend, ApiBackend::ChatCompletions);
        assert_eq!(entry.info.auth_scheme, AuthScheme::Bearer);
        assert_eq!(entry.api_key.as_deref(), Some("openscale-saved-key"));
        assert_eq!(entry.info.context_window.get(), 1_048_568);
        assert!(entry.info.supports_reasoning_effort);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn openscale_setup_chat_request_uses_existing_completions_client() {
        let (url, seen) = recording_endpoint().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: url.clone(),
                api_key: "openscale-chat-key".to_owned(),
                model_id: "deepseek/deepseek-v4.1-flash".to_owned(),
                model_name: "OpenScale catalog model".to_owned(),
                format: SetupWireFormat::Openai,
                provider_id: "openscale".to_owned(),
            },
        )
        .unwrap();
        let raw: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let cfg = crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap();
        let default = cfg.models.default.clone().expect("default model");
        let catalog = crate::agent::config::resolve_model_list(&cfg, None);
        let entry = crate::agent::config::find_model_by_id(&catalog, &default).unwrap();
        let creds = crate::agent::config::resolve_credentials(entry, None);
        assert_eq!(creds.api_key.as_deref(), Some("openscale-chat-key"));
        assert_eq!(creds.base_url, url);
        let sampler =
            crate::agent::config::sampling_config_for_model(entry, creds, None, None, None, None);
        let client = supercharge_sampler::SamplingClient::new(sampler).unwrap();
        let request: supercharge_sampling_types::types::ChatCompletionRequest =
            serde_json::from_value(json!({"messages": [{"role": "user", "content": "hi"}]}))
                .unwrap();
        let _ = client.chat_completion_stream(request).await;
        let seen = seen.lock().unwrap();
        let (req_path, auth, body) = seen.first().expect("chat request recorded");
        assert!(
            req_path.contains("/chat/completions"),
            "unexpected path {req_path}"
        );
        assert_eq!(auth, "Bearer openscale-chat-key");
        assert_eq!(body["model"], "deepseek/deepseek-v4.1-flash");
        assert_eq!(body["stream"], true);
    }
    #[test]
    fn wiro_profile_uses_llm_gateway_chat_completions() {
        let profile = find_setup_provider("wiro").expect("wiro profile");
        assert_eq!(profile.name, "Wiro");
        assert_eq!(profile.base_url, "https://llm.wiro.ai/v1");
        assert!(!profile.base_url.contains("api.wiro.ai"));
        assert_eq!(profile.format, SetupWireFormat::Openai);
        assert_eq!(profile.default_model, "openai/gpt-5-6-sol");
        assert!(profile.curated.contains(&"openai/gpt-5-6-sol"));
        assert!(profile.description.contains("key:secret"));
        assert_eq!(
            provider_models_list_url(profile.base_url),
            "https://llm.wiro.ai/v1/models"
        );
        assert!(setup_provider_profiles().any(|row| row.id == "wiro"));
    }

    #[test]
    fn wiro_normalizes_base_url_and_models_suffix() {
        assert_eq!(
            normalize_provider_base_url("https://llm.wiro.ai/v1").unwrap(),
            "https://llm.wiro.ai/v1"
        );
        assert_eq!(
            normalize_provider_base_url("https://llm.wiro.ai/v1/models").unwrap(),
            "https://llm.wiro.ai/v1"
        );
        assert_eq!(
            normalize_provider_base_url("llm.wiro.ai/v1").unwrap(),
            "https://llm.wiro.ai/v1"
        );
    }

    #[test]
    fn wiro_catalog_fetch_sends_bearer_key() {
        let (models, requests) = with_models_server(
            |_| {
                (
                    "200 OK",
                    r#"{"object":"list","data":[{"id":"openai/gpt-5-6-sol","context_length":1050000,"supported_parameters":["tools","reasoning_effort"]}]}"#,
                )
            },
            |base_url| {
                fetch_provider_models(
                    base_url,
                    "wiro-test-key",
                    SetupWireFormat::Openai,
                    Some("wiro"),
                )
            },
        );
        let models = models.expect("authenticated catalog");
        assert_eq!(models[0].id, "openai/gpt-5-6-sol");
        assert_eq!(models[0].context_window, Some(1_050_000));
        assert!(models[0].supports_thinking);
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("get /v1/models http/1.1\r\n"));
        assert!(requests[0].contains("authorization: bearer wiro-test-key\r\n"));
    }

    #[test]
    fn wiro_catalog_fetch_sends_signature_key_secret_as_bearer() {
        let (models, requests) = with_models_server(
            |_| {
                (
                    "200 OK",
                    r#"{"object":"list","data":[{"id":"openai/gpt-5-6-sol"}]}"#,
                )
            },
            |base_url| {
                fetch_provider_models(
                    base_url,
                    "wiro-key:wiro-secret",
                    SetupWireFormat::Openai,
                    Some("wiro"),
                )
            },
        );
        assert_eq!(models.unwrap()[0].id, "openai/gpt-5-6-sol");
        assert_eq!(requests.len(), 1);
        assert!(requests[0].contains("authorization: bearer wiro-key:wiro-secret\r\n"));
        assert!(!requests[0].contains("x-api-key:"));
    }

    #[test]
    fn wiro_persist_writes_chat_completions_bearer_and_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: "https://llm.wiro.ai/v1".to_owned(),
                api_key: "wiro-key:wiro-secret".to_owned(),
                model_id: "openai/gpt-5-6-sol".to_owned(),
                model_name: "Wiro catalog model".to_owned(),
                format: SetupWireFormat::Openai,
                provider_id: "wiro".to_owned(),
            },
        )
        .unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("models_base_url = \"https://llm.wiro.ai/v1\""));
        assert!(body.contains("models_list_url = \"https://llm.wiro.ai/v1/models\""));
        assert!(body.contains("default = \"openai/gpt-5-6-sol\""));
        assert!(body.contains("api_key = \"wiro-key:wiro-secret\""));
        assert!(body.contains("id = \"wiro\""));
        assert!(body.contains("api_backend = \"chat_completions\""));
        assert!(body.contains("auth_scheme = \"bearer\""));
        let parsed: toml::Value = toml::from_str(&body).unwrap();
        assert_eq!(
            provider_setup_api_key_from_toml(&parsed).as_deref(),
            Some("wiro-key:wiro-secret")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wiro_setup_chat_request_uses_existing_completions_client() {
        let (url, seen) = recording_endpoint().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: url.clone(),
                api_key: "wiro-key:wiro-secret".to_owned(),
                model_id: "openai/gpt-5-6-sol".to_owned(),
                model_name: "Wiro catalog model".to_owned(),
                format: SetupWireFormat::Openai,
                provider_id: "wiro".to_owned(),
            },
        )
        .unwrap();
        let raw: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let cfg = crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap();
        let default = cfg.models.default.clone().expect("default model");
        let catalog = crate::agent::config::resolve_model_list(&cfg, None);
        let entry = crate::agent::config::find_model_by_id(&catalog, &default).unwrap();
        let creds = crate::agent::config::resolve_credentials(entry, None);
        assert_eq!(creds.api_key.as_deref(), Some("wiro-key:wiro-secret"));
        assert_eq!(creds.base_url, url);
        let sampler =
            crate::agent::config::sampling_config_for_model(entry, creds, None, None, None, None);
        let client = supercharge_sampler::SamplingClient::new(sampler).unwrap();
        let request: supercharge_sampling_types::types::ChatCompletionRequest =
            serde_json::from_value(json!({"messages": [{"role": "user", "content": "hi"}]}))
                .unwrap();
        let _ = client.chat_completion_stream(request).await;
        let seen = seen.lock().unwrap();
        let (req_path, auth, body) = seen.first().expect("chat request recorded");
        assert!(
            req_path.contains("/chat/completions"),
            "unexpected path {req_path}"
        );
        assert_eq!(auth, "Bearer wiro-key:wiro-secret");
        assert_eq!(body["model"], "openai/gpt-5-6-sol");
        assert_eq!(body["stream"], true);
    }

    #[test]
    fn freeai_profile_uses_self_hosted_default() {
        let profile = find_setup_provider("free-ai").expect("free-ai profile");
        assert_eq!(profile.name, "Free.ai");
        assert_eq!(profile.base_url, "https://api.free.ai/v1");
        assert_eq!(profile.format, SetupWireFormat::Openai);
        assert_eq!(profile.default_model, "qwen7b");
        assert!(profile.curated.contains(&"qwen7b"));
        assert!(profile.description.contains("self-hosted"));
        assert!(profile.description.contains("not the full public catalog"));
        assert_eq!(
            provider_models_list_url(profile.base_url),
            "https://api.free.ai/v1/models"
        );
        assert!(setup_provider_profiles().any(|row| row.id == "free-ai"));
    }

    #[test]
    fn freeai_catalog_fetch_is_public_without_authorization() {
        let (models, requests) = with_models_server(
            |_| {
                (
                    "200 OK",
                    r#"{"models":[{"id":"qwen7b","name":"Self-hosted chat","type":"chat","self_hosted":true},{"id":"external-chat","type":"chat","self_hosted":false}]}"#,
                )
            },
            |base_url| {
                fetch_provider_models(base_url, "", SetupWireFormat::Openai, Some("free-ai"))
            },
        );
        let models = models.expect("public catalog");
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, vec!["qwen7b"]);
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("get /v1/models http/1.1\r\n"));
        assert!(!requests[0].contains("authorization:"));
    }

    #[test]
    fn freeai_parse_keeps_only_self_hosted_chat_models() {
        let body = json!({
            "models": [
                {
                    "id": "qwen7b",
                    "name": "Self-hosted chat",
                    "type": "chat",
                    "self_hosted": true
                },
                {
                    "id": "qwen-coder",
                    "name": "Self-hosted code",
                    "type": "code",
                    "self_hosted": true
                },
                {
                    "id": "sdxl",
                    "name": "Self-hosted image",
                    "type": "image",
                    "self_hosted": true
                },
                {
                    "id": "premium-chat",
                    "name": "External chat",
                    "type": "chat",
                    "self_hosted": false
                }
            ]
        });
        let models = parse_openai_models_list_for(&body, Some("free-ai"));
        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["qwen7b"]
        );
        let unfiltered = parse_openai_models_list(&body);
        let unfiltered_ids: Vec<&str> = unfiltered.iter().map(|model| model.id.as_str()).collect();
        assert!(unfiltered_ids.contains(&"qwen7b"));
        assert!(unfiltered_ids.contains(&"premium-chat"));
        assert!(unfiltered_ids.contains(&"qwen-coder"));
    }

    #[test]
    fn freeai_persist_writes_chat_completions_and_self_hosted_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: "https://api.free.ai/v1".to_owned(),
                api_key: "sk-free-test-key".to_owned(),
                model_id: "qwen7b".to_owned(),
                model_name: "Self-hosted chat".to_owned(),
                format: SetupWireFormat::Openai,
                provider_id: "free-ai".to_owned(),
            },
        )
        .unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("models_base_url = \"https://api.free.ai/v1\""));
        assert!(body.contains("models_list_url = \"https://api.free.ai/v1/models\""));
        assert!(body.contains("default = \"qwen7b\""));
        assert!(body.contains("id = \"free-ai\""));
        assert!(body.contains("api_backend = \"chat_completions\""));
        assert!(body.contains("auth_scheme = \"bearer\""));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn freeai_setup_chat_request_uses_completions_alias() {
        let (url, seen) = recording_endpoint().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: url.clone(),
                api_key: "sk-free-test-key".to_owned(),
                model_id: "qwen7b".to_owned(),
                model_name: "Self-hosted chat".to_owned(),
                format: SetupWireFormat::Openai,
                provider_id: "free-ai".to_owned(),
            },
        )
        .unwrap();
        let raw: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let cfg = crate::agent::config::Config::new_from_toml_cfg(&raw).unwrap();
        let default = cfg.models.default.clone().expect("default model");
        let catalog = crate::agent::config::resolve_model_list(&cfg, None);
        let entry = crate::agent::config::find_model_by_id(&catalog, &default).unwrap();
        let creds = crate::agent::config::resolve_credentials(entry, None);
        assert_eq!(creds.api_key.as_deref(), Some("sk-free-test-key"));
        let sampler =
            crate::agent::config::sampling_config_for_model(entry, creds, None, None, None, None);
        let client = supercharge_sampler::SamplingClient::new(sampler).unwrap();
        let request: supercharge_sampling_types::types::ChatCompletionRequest =
            serde_json::from_value(json!({"messages": [{"role": "user", "content": "hi"}]}))
                .unwrap();
        let _ = client.chat_completion_stream(request).await;
        let seen = seen.lock().unwrap();
        let (req_path, auth, body) = seen.first().expect("chat request recorded");
        assert!(
            req_path.contains("/chat/completions"),
            "unexpected path {req_path}"
        );
        assert_eq!(auth, "Bearer sk-free-test-key");
        assert_eq!(body["model"], "qwen7b");
        assert_eq!(body["stream"], true);
    }
}

#[cfg(test)]
mod context_window_metadata_tests {
    use super::provider_model_context_window;
    use serde_json::json;

    #[test]
    fn reads_provider_context_metadata() {
        assert_eq!(
            provider_model_context_window(&json!({"id":"a","context_length":1_000_000})),
            Some(1_000_000)
        );
        assert_eq!(
            provider_model_context_window(&json!({"id":"a","context_window":"2000000"})),
            Some(2_000_000)
        );
        assert_eq!(
            provider_model_context_window(
                &json!({"id":"a","top_provider":{"context_length":400000}})
            ),
            Some(400_000)
        );
        assert_eq!(
            provider_model_context_window(&json!({"id":"a","inputTokenLimit":1048576})),
            Some(1_048_576)
        );
        assert_eq!(provider_model_context_window(&json!({"id":"a"})), None);
        assert_eq!(
            provider_model_context_window(&json!({"id":"a","context_length":0})),
            None
        );
        assert_eq!(
            provider_model_context_window(&json!({
                "id": "deepseek/deepseek-v4.1-flash",
                "input_modalities": [{
                    "type": "text",
                    "supported_inputs": {
                        "max_context_length": { "value": 1048568, "unit": "token" }
                    }
                }]
            })),
            Some(1_048_568)
        );
    }
}

#[cfg(test)]
mod provider_http_error_tests {
    use super::provider_http_error;

    #[test]
    fn rejected_key_error_has_status_code_and_a_masked_short_message() {
        let body = r#"{"error":{"message":"Incorrect API key provided: sk-bad-secret-123456789. You can find your key at https://example.test/keys","type":"invalid_request_error","code":"invalid_api_key"}}"#;
        let msg = provider_http_error(401, body, "sk-bad-secret-123456789");
        assert!(
            msg.starts_with("provider returned HTTP 401 (invalid_api_key): "),
            "{msg}"
        );
        assert!(!msg.contains("sk-bad-secret"), "{msg}");
        assert!(msg.contains("[redacted]"), "{msg}");
        // Key-like strings the client did not send are masked too.
        let msg = provider_http_error(
            403,
            r#"{"error":"token sk-live-abcdef1234567890 and eyJhbGciOi.eyJzdWIi.sig rejected"}"#,
            "",
        );
        assert!(!msg.contains("sk-live"), "{msg}");
        assert!(!msg.contains("eyJhbGciOi"), "{msg}");
        assert!(
            msg.starts_with("provider returned HTTP 403 (forbidden): "),
            "{msg}"
        );
    }

    #[test]
    fn non_json_bodies_are_dropped_and_long_messages_truncated() {
        let html = "<html><body>Unauthorized for key sk-abc1234567890 at /v1/models</body></html>";
        assert_eq!(
            provider_http_error(401, html, "sk-abc1234567890"),
            "provider returned HTTP 401 (unauthorized)"
        );
        assert_eq!(
            provider_http_error(418, "", ""),
            "provider returned HTTP 418"
        );
        let long = format!(r#"{{"message":"{}"}}"#, "word ".repeat(100));
        let msg = provider_http_error(500, &long, "");
        let tail = msg.split(": ").nth(1).unwrap();
        assert!(tail.chars().count() <= 120, "{msg}");
        assert!(tail.ends_with('…'), "{msg}");
        // A bare error code string is reported as the code.
        assert_eq!(
            provider_http_error(429, r#"{"error":"rate_limit_exceeded"}"#, ""),
            "provider returned HTTP 429 (rate_limit_exceeded)"
        );
        // A key-like `code` is not echoed.
        assert_eq!(
            provider_http_error(401, r#"{"error":{"code":"sk-abcdef1234567890"}}"#, ""),
            "provider returned HTTP 401 (unauthorized)"
        );
    }

    /// Mistral bills a request to the console's Vibe plan only when the body carries
    /// `metadata.call_source`; every other provider must not inherit that table.
    #[test]
    fn setup_writes_vibe_call_source_only_for_mistral_auth() {
        for (provider_id, expected) in [
            ("mistral-auth", true),
            ("mistral", true),
            ("openai", false),
        ] {
            let mut document = toml_edit::DocumentMut::new();
            super::apply_provider_setup_to_document(
                &mut document,
                "https://api.mistral.ai/v1",
                "sk-test",
                "mistral-vibe-cli-latest",
                "Mistral",
                super::SetupWireFormat::Openai,
                provider_id,
            )
            .unwrap();
            let asked = document
                .get("model_providers")
                .and_then(|m| m.get("setup"))
                .and_then(|p| p.get("extra_body"))
                .and_then(|b| b.get("metadata"))
                .and_then(|m| m.get("call_source"))
                .and_then(|v| v.as_str());
            assert_eq!(
                asked,
                expected.then_some("vibe_code"),
                "{provider_id}: {document}"
            );
        }
    }
}
