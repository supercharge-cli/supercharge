use std::{env, fs, path::Path};

use serde::{Deserialize, Serialize};
use std::time::Instant;
use thiserror::Error;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProviderFormat {
    #[default]
    Openai,
    Anthropic,
    Responses,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderProfile {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub model: String,
    pub format: ProviderFormat,
    pub api_key_env: String,
    pub configured: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProviderConfigRequest {
    pub provider: String,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub format: Option<ProviderFormat>,
    pub api_key_env: Option<String>,
}

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("provider identifier is invalid")]
    InvalidProvider,
    #[error("provider base URL must use http or https")]
    InvalidBaseUrl,
    #[error("provider model is empty or too long")]
    InvalidModel,
    #[error("provider API-key environment variable is invalid")]
    InvalidApiKeyEnv,
    #[error("provider format is not supported by the runtime")]
    UnsupportedFormat,
    #[error("provider configuration I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("provider configuration serialization failed: {0}")]
    Toml(#[from] toml::ser::Error),
}

#[derive(Debug, Clone)]
struct BuiltinProvider {
    id: &'static str,
    name: &'static str,
    base_url: &'static str,
    default_model: &'static str,
    format: ProviderFormat,
    api_key_env: &'static str,
}

const BUILTINS: &[BuiltinProvider] = &[
    BuiltinProvider {
        id: "pollinations",
        name: "Pollinations",
        base_url: "https://gen.pollinations.ai/v1",
        default_model: "openai",
        format: ProviderFormat::Openai,
        api_key_env: "POLLINATIONS_API_KEY",
    },
    BuiltinProvider {
        id: "openai",
        name: "OpenAI",
        base_url: "https://api.openai.com/v1",
        default_model: "gpt-5.4",
        format: ProviderFormat::Openai,
        api_key_env: "OPENAI_API_KEY",
    },
    BuiltinProvider {
        id: "anthropic",
        name: "Anthropic",
        base_url: "https://api.anthropic.com/v1",
        default_model: "claude-sonnet-4-6",
        format: ProviderFormat::Anthropic,
        api_key_env: "ANTHROPIC_API_KEY",
    },
    BuiltinProvider {
        id: "openrouter",
        name: "OpenRouter",
        base_url: "https://openrouter.ai/api/v1",
        default_model: "anthropic/claude-sonnet-4-6",
        format: ProviderFormat::Openai,
        api_key_env: "OPENROUTER_API_KEY",
    },
    BuiltinProvider {
        id: "deepseek",
        name: "DeepSeek",
        base_url: "https://api.deepseek.com/v1",
        default_model: "deepseek-chat",
        format: ProviderFormat::Openai,
        api_key_env: "DEEPSEEK_API_KEY",
    },
    BuiltinProvider {
        id: "google",
        name: "Google AI Studio",
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        default_model: "gemini-2.5-pro",
        format: ProviderFormat::Openai,
        api_key_env: "GOOGLE_API_KEY",
    },
    BuiltinProvider {
        id: "groq",
        name: "Groq",
        base_url: "https://api.groq.com/openai/v1",
        default_model: "llama-3.3-70b-versatile",
        format: ProviderFormat::Openai,
        api_key_env: "GROQ_API_KEY",
    },
    BuiltinProvider {
        id: "zai",
        name: "Z.AI",
        base_url: "https://api.z.ai/api/paas/v4",
        default_model: "glm-5.1",
        format: ProviderFormat::Openai,
        api_key_env: "ZAI_API_KEY",
    },
    BuiltinProvider {
        id: "kimi-coding",
        name: "Kimi Coding",
        base_url: "https://api.moonshot.ai/v1",
        default_model: "kimi-k2.6",
        format: ProviderFormat::Openai,
        api_key_env: "KIMI_API_KEY",
    },
    BuiltinProvider {
        id: "qwen",
        name: "Qwen Cloud",
        base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        default_model: "qwen3.6-plus",
        format: ProviderFormat::Openai,
        api_key_env: "DASHSCOPE_API_KEY",
    },
    BuiltinProvider {
        id: "routingrun",
        name: "Routing.run",
        base_url: "https://api.routing.run/v1",
        default_model: "route/glm-5.1",
        format: ProviderFormat::Openai,
        api_key_env: "ROUTINGRUN_API_KEY",
    },
    BuiltinProvider {
        id: "zenllm",
        name: "ZenLLM",
        base_url: "https://api.zenllm.org/v1",
        default_model: "zhipu/glm-5.1",
        format: ProviderFormat::Openai,
        api_key_env: "ZENLLM_API_KEY",
    },
    BuiltinProvider {
        id: "nous",
        name: "Nous Research",
        base_url: "https://inference-api.nousresearch.com/v1",
        default_model: "deepseek/deepseek-v4-flash",
        format: ProviderFormat::Openai,
        api_key_env: "NOUS_API_KEY",
    },
];

#[derive(Debug, Clone, Serialize)]
pub struct ProviderHealth {
    pub provider: String,
    pub base_url: String,
    pub ok: bool,
    pub status: Option<u16>,
    pub latency_ms: u128,
    pub error: Option<String>,
}

pub async fn health_check(profile: &ProviderProfile) -> ProviderHealth {
    let started = Instant::now();
    let endpoint = format!("{}/models", profile.base_url.trim_end_matches('/'));
    let result = async {
        let client =
            crate::http_client(|builder| builder.timeout(std::time::Duration::from_secs(8)))
                .map_err(|error| error.to_string())?;
        let mut request = client.get(endpoint);
        if let Ok(key) = std::env::var(&profile.api_key_env)
            && !key.trim().is_empty()
        {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(|error| error.to_string())?;
        let status = response.status();
        Ok::<(bool, Option<u16>, Option<String>), String>((
            status.is_success() || status == reqwest::StatusCode::UNAUTHORIZED,
            Some(status.as_u16()),
            None,
        ))
    }
    .await;
    match result {
        Ok((ok, status, error)) => ProviderHealth {
            provider: profile.id.clone(),
            base_url: profile.base_url.clone(),
            ok,
            status,
            latency_ms: started.elapsed().as_millis(),
            error,
        },
        Err(error) => ProviderHealth {
            provider: profile.id.clone(),
            base_url: profile.base_url.clone(),
            ok: false,
            status: None,
            latency_ms: started.elapsed().as_millis(),
            error: Some(error),
        },
    }
}

/// Fetch the active provider's model catalog without returning its credential.
pub async fn list_models(profile: &ProviderProfile) -> Result<Vec<String>, String> {
    let key = std::env::var(&profile.api_key_env).ok();
    list_models_with_key(profile, key.as_deref()).await
}

async fn list_models_with_key(
    profile: &ProviderProfile,
    key: Option<&str>,
) -> Result<Vec<String>, String> {
    let endpoint = match profile.id.as_str() {
        "opencode-go" => "https://opencode.ai/inference/go/v1/models".to_owned(),
        "opencode-zen" => "https://opencode.ai/inference/v1/models".to_owned(),
        _ => format!("{}/models", profile.base_url.trim_end_matches('/')),
    };
    let client = crate::http_client(|builder| {
        builder
            .timeout(std::time::Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
    })
    .map_err(|_| "Could not initialize the model list.".to_owned())?;
    let mut request = client.get(&endpoint);
    if let Some(key) = key.filter(|key| !key.trim().is_empty()) {
        request = if matches!(profile.format, ProviderFormat::Anthropic) {
            request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
        } else {
            request.bearer_auth(key)
        };
    }
    if reqwest::Url::parse(&endpoint)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| host.eq_ignore_ascii_case("agentrouter.org"))
    {
        request = request
            .header(
                "user-agent",
                "ZCode/3.16.2 ai-sdk/provider-utils/4.0.27 runtime/node.js/24",
            )
            .header("http-referer", "https://zcode.z.ai")
            .header("x-client-language", "en-US")
            .header("x-client-timezone", "Asia/Calcutta")
            .header("x-release-channel", "production")
            .header("x-title", "Z Code@electron")
            .header("x-zcode-agent", "glm")
            .header("x-zcode-app-version", "3.16.2")
            .header("x-zcode-query-source", "main_turn")
            .header("x-zcode-session-type", "main")
            .header(
                "x-session-id",
                format!("session_{}", uuid::Uuid::new_v4().simple()),
            );
    }
    let response = request
        .send()
        .await
        .map_err(|_| "Could not reach the model provider.".to_owned())?;
    if !response.status().is_success() {
        return Err(format!(
            "The model provider returned HTTP {}.",
            response.status().as_u16()
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > 2_000_000)
    {
        return Err("The model list is too large.".to_owned());
    }
    let body = response
        .bytes()
        .await
        .map_err(|_| "Could not read the model list.".to_owned())?;
    if body.len() > 2_000_000 {
        return Err("The model list is too large.".to_owned());
    }
    let data: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|_| "The model provider returned an invalid list.".to_owned())?;
    let rows = data
        .get("data")
        .or_else(|| data.get("models"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| "The model provider returned an invalid list.".to_owned())?;
    let mut models = Vec::new();
    for row in rows {
        let id = row
            .as_str()
            .or_else(|| row.get("id").and_then(|id| id.as_str()))
            .or_else(|| row.get("name").and_then(|name| name.as_str()));
        if let Some(id) = id.filter(|id| !id.trim().is_empty())
            && !models.iter().any(|existing| existing == id)
        {
            models.push(id.to_owned());
        }
    }
    Ok(models)
}

pub fn builtin_profiles() -> Vec<ProviderProfile> {
    BUILTINS.iter().map(profile_for_builtin).collect()
}

pub fn configured_profile() -> ProviderProfile {
    let provider = env::var("SUPERAGENT_PROVIDER").unwrap_or_else(|_| "pollinations".to_owned());
    let builtin = BUILTINS
        .iter()
        .find(|entry| entry.id.eq_ignore_ascii_case(provider.trim()));
    let base_url = env::var("SUPERAGENT_PROVIDER_BASE_URL")
        .or_else(|_| env::var("SUPERAGENT_BASE_URL"))
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| builtin.map(|entry| entry.base_url.to_owned()))
        .unwrap_or_else(|| "https://api.openai.com/v1".to_owned());
    let model = env::var("SUPERAGENT_MODEL")
        .or_else(|_| env::var("SUPERAGENT_DEFAULT_MODEL"))
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| builtin.map(|entry| entry.default_model.to_owned()))
        .unwrap_or_else(|| "gpt-4o-mini".to_owned());
    let format = env::var("SUPERAGENT_PROVIDER_FORMAT")
        .ok()
        .and_then(|value| parse_format(&value))
        .or_else(|| builtin.map(|entry| entry.format.clone()))
        .unwrap_or_default();
    let api_key_env = env::var("SUPERAGENT_PROVIDER_API_KEY_ENV")
        .or_else(|_| env::var("SUPERAGENT_API_KEY_ENV"))
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| builtin.map(|entry| entry.api_key_env.to_owned()))
        .unwrap_or_else(|| "OPENAI_API_KEY".to_owned());
    let id = provider.trim().to_ascii_lowercase();
    let name = builtin
        .map(|entry| entry.name.to_owned())
        .unwrap_or_else(|| "Custom provider".to_owned());
    ProviderProfile {
        id,
        name,
        base_url,
        model,
        format,
        api_key_env,
        configured: false,
    }
}

pub fn validate_request(request: ProviderConfigRequest) -> Result<ProviderProfile, ProviderError> {
    let provider = request.provider.trim().to_ascii_lowercase();
    if provider.is_empty()
        || provider.len() > 64
        || !provider
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':'))
    {
        return Err(ProviderError::InvalidProvider);
    }
    let builtin = BUILTINS.iter().find(|entry| entry.id == provider);
    let base_url = request
        .base_url
        .or_else(|| builtin.map(|entry| entry.base_url.to_owned()))
        .unwrap_or_default();
    let base_url = base_url.trim().trim_end_matches('/').to_owned();
    let parsed = reqwest::Url::parse(&base_url).map_err(|_| ProviderError::InvalidBaseUrl)?;
    let loopback = matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "::1"));
    if !matches!(parsed.scheme(), "http" | "https") || (parsed.scheme() == "http" && !loopback) {
        return Err(ProviderError::InvalidBaseUrl);
    }
    let model = request
        .model
        .or_else(|| builtin.map(|entry| entry.default_model.to_owned()))
        .unwrap_or_default();
    let model = model.trim().to_owned();
    if model.is_empty() || model.len() > 200 {
        return Err(ProviderError::InvalidModel);
    }
    let format = request
        .format
        .or_else(|| builtin.map(|entry| entry.format.clone()))
        .unwrap_or_default();
    let api_key_env = request
        .api_key_env
        .or_else(|| builtin.map(|entry| entry.api_key_env.to_owned()))
        .unwrap_or_else(|| "OPENAI_API_KEY".to_owned());
    if api_key_env.is_empty()
        || api_key_env.len() > 128
        || !api_key_env
            .chars()
            .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
    {
        return Err(ProviderError::InvalidApiKeyEnv);
    }
    let name = builtin
        .map(|entry| entry.name.to_owned())
        .unwrap_or_else(|| "Custom OpenAI provider".to_owned());
    Ok(ProviderProfile {
        id: provider,
        name,
        base_url,
        model,
        format,
        api_key_env: api_key_env.clone(),
        configured: env::var(&api_key_env).is_ok(),
    })
}

pub fn write_runtime_config(
    path: impl AsRef<Path>,
    profile: &ProviderProfile,
) -> Result<(), ProviderError> {
    write_runtime_config_with_models(path, profile, &[])
}

/// Register the provider's catalog as selectable models for the CLI session.
pub fn write_runtime_config_with_models(
    path: impl AsRef<Path>,
    profile: &ProviderProfile,
    models: &[String],
) -> Result<(), ProviderError> {
    let mut model = toml::map::Map::new();
    model.insert(
        "model".to_owned(),
        toml::Value::String(profile.model.clone()),
    );
    model.insert("name".to_owned(), toml::Value::String(profile.name.clone()));
    model.insert(
        "description".to_owned(),
        toml::Value::String(format!("{} provider profile", profile.name)),
    );
    model.insert(
        "base_url".to_owned(),
        toml::Value::String(profile.base_url.clone()),
    );
    model.insert(
        "api_base_url".to_owned(),
        toml::Value::String(profile.base_url.clone()),
    );
    model.insert(
        "env_key".to_owned(),
        toml::Value::String(profile.api_key_env.clone()),
    );
    model.insert(
        "api_backend".to_owned(),
        toml::Value::String(profile.format.api_backend().to_owned()),
    );
    let agent_type = if crate::browser::is_e2b_runtime() {
        "supercharge-e2b"
    } else {
        "supercharge-core"
    };
    model.insert(
        "agent_type".to_owned(),
        toml::Value::String(agent_type.to_owned()),
    );
    model.insert("context_window".to_owned(), toml::Value::Integer(128_000));
    let mut model_section = toml::map::Map::new();
    model_section.insert(profile.id.clone(), toml::Value::Table(model.clone()));
    for id in models {
        if id.is_empty()
            || id.len() > 200
            || id.chars().any(char::is_whitespace)
            || id == &profile.id
        {
            continue;
        }
        let mut selectable = model.clone();
        selectable.insert("model".to_owned(), toml::Value::String(id.clone()));
        selectable.insert("name".to_owned(), toml::Value::String(id.clone()));
        model_section.insert(id.clone(), toml::Value::Table(selectable));
    }
    let mut document = toml::map::Map::new();
    document.insert("model".to_owned(), toml::Value::Table(model_section));
    if agent_type == "supercharge-e2b" {
        let mut agent = toml::map::Map::new();
        agent.insert(
            "name".to_owned(),
            toml::Value::String(agent_type.to_owned()),
        );
        document.insert("agent".to_owned(), toml::Value::Table(agent));
    }
    let rendered = toml::to_string_pretty(&toml::Value::Table(document))?;
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("toml.tmp");
    fs::write(&temporary, rendered)?;
    fs::rename(temporary, path)?;
    Ok(())
}

fn profile_for_builtin(entry: &BuiltinProvider) -> ProviderProfile {
    ProviderProfile {
        id: entry.id.to_owned(),
        name: entry.name.to_owned(),
        base_url: entry.base_url.to_owned(),
        model: entry.default_model.to_owned(),
        format: entry.format.clone(),
        api_key_env: entry.api_key_env.to_owned(),
        configured: env::var(entry.api_key_env).is_ok(),
    }
}

impl ProviderFormat {
    pub fn api_backend(&self) -> &'static str {
        match self {
            Self::Openai => "chat_completions",
            Self::Anthropic => "messages",
            Self::Responses => "responses",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Openai => "Chat Completions",
            Self::Anthropic => "Messages",
            Self::Responses => "Responses",
        }
    }
}

pub fn parse_format(value: &str) -> Option<ProviderFormat> {
    match value.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "openai" | "openai_compatible" | "chat_completions" | "chat_completion"
        | "chatcompletions" => Some(ProviderFormat::Openai),
        "anthropic" | "messages" | "anthropic_messages" => Some(ProviderFormat::Anthropic),
        "responses" | "response" => Some(ProviderFormat::Responses),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::{
        ProviderConfigRequest, ProviderFormat, builtin_profiles, validate_request,
        write_runtime_config,
    };

    #[tokio::test]
    async fn lists_models_with_provider_credential_and_deduplicates_ids() {
        let server = httpmock::MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(httpmock::Method::GET)
                    .path("/v1/models")
                    .header("authorization", "Bearer fixture-secret");
                then.status(200).json_body_obj(&serde_json::json!({
                    "data": [{"id":"glm-5-2"}, {"id":"glm-5-2"}, {"id":"mistral-large-latest"}]
                }));
            })
            .await;
        let profile = super::ProviderProfile {
            id: "mistral".into(),
            name: "Mistral".into(),
            base_url: format!("{}/v1", server.base_url()),
            model: "glm-5-2".into(),
            format: ProviderFormat::Openai,
            api_key_env: "MISTRAL_API_KEY".into(),
            configured: true,
        };
        let models = super::list_models_with_key(&profile, Some("fixture-secret"))
            .await
            .unwrap();
        assert_eq!(models, ["glm-5-2", "mistral-large-latest"]);
        mock.assert_async().await;
    }

    #[test]
    fn registers_provider_models_with_the_selected_endpoint() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let profile = super::ProviderProfile {
            id: "mistral".into(),
            name: "Mistral".into(),
            base_url: "https://api.mistral.ai/v1".into(),
            model: "glm-5-2".into(),
            format: ProviderFormat::Openai,
            api_key_env: "MISTRAL_API_KEY".into(),
            configured: true,
        };
        super::write_runtime_config_with_models(
            &path,
            &profile,
            &["glm-5-2".into(), "mistral-small-latest".into()],
        )
        .unwrap();
        let config: toml::Value = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let selected = &config["model"]["mistral-small-latest"];
        assert_eq!(selected["model"].as_str(), Some("mistral-small-latest"));
        assert_eq!(
            selected["base_url"].as_str(),
            Some("https://api.mistral.ai/v1")
        );
        assert_eq!(selected["env_key"].as_str(), Some("MISTRAL_API_KEY"));
        assert_eq!(
            config["model"]["mistral"]["model"].as_str(),
            Some("glm-5-2")
        );
    }

    #[test]
    fn exposes_multiple_openai_compatible_builtins() {
        let profiles = builtin_profiles();
        assert!(profiles.iter().any(|profile| profile.id == "pollinations"));
        assert!(profiles.iter().any(|profile| profile.id == "openrouter"));
        assert!(profiles.iter().any(
            |profile| profile.id == "anthropic" && profile.format == ProviderFormat::Anthropic
        ));
        assert!(
            profiles
                .iter()
                .filter(|profile| profile.id != "anthropic")
                .all(|profile| profile.format == ProviderFormat::Openai)
        );
    }

    #[test]
    fn validates_custom_loopback_openai_endpoint_without_persisting_a_secret() {
        let profile = validate_request(ProviderConfigRequest {
            provider: "local-llm".to_owned(),
            base_url: Some("http://127.0.0.1:8000/v1".to_owned()),
            model: Some("local-model".to_owned()),
            format: Some(ProviderFormat::Openai),
            api_key_env: Some("LOCAL_LLM_API_KEY".to_owned()),
        })
        .unwrap();
        let directory = tempdir().unwrap();
        let path = directory.path().join("provider.toml");
        write_runtime_config(&path, &profile).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("[model.local-llm]"));
        assert!(text.contains("http://127.0.0.1:8000/v1"));
        assert!(!text.contains("secret"));
        assert!(text.contains("LOCAL_LLM_API_KEY"));
        assert!(text.contains("api_backend = \"chat_completions\""));
        assert!(text.contains("context_window = 128000"));
    }

    #[test]
    fn writes_responses_and_messages_backends() {
        for (format, backend) in [
            (ProviderFormat::Responses, "responses"),
            (ProviderFormat::Anthropic, "messages"),
        ] {
            let profile = validate_request(ProviderConfigRequest {
                provider: "custom".to_owned(),
                base_url: Some("https://api.example.com/v1".to_owned()),
                model: Some("m".to_owned()),
                format: Some(format),
                api_key_env: Some("CUSTOM_API_KEY".to_owned()),
            })
            .unwrap();
            let directory = tempdir().unwrap();
            let path = directory.path().join("provider.toml");
            write_runtime_config(&path, &profile).unwrap();
            let text = std::fs::read_to_string(path).unwrap();
            assert!(text.contains(&format!("api_backend = \"{backend}\"")));
        }
    }

    #[test]
    fn rejects_public_plain_http_custom_endpoints() {
        assert!(
            validate_request(ProviderConfigRequest {
                provider: "custom".to_owned(),
                base_url: Some("http://provider.example/v1".to_owned()),
                model: Some("model".to_owned()),
                format: Some(ProviderFormat::Openai),
                api_key_env: Some("CUSTOM_API_KEY".to_owned()),
            })
            .is_err()
        );
    }
}
