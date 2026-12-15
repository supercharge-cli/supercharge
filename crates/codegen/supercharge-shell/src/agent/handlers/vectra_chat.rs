//! Opt-in local ACP entry point for Vectra's standalone chat process.
//! This talks to the model sampler directly. It never opens a coding session
//! or dispatches a client-side or hosted tool.
use std::time::Duration;

use agent_client_protocol as acp;
use serde::Deserialize;
use supercharge_login::backend::{ActiveAuthBackend, AuthBackend};
use supercharge_sampler::SamplingClient;
use supercharge_sampling_types::{ConversationItem, ConversationRequest};

use crate::agent::mvp_agent::MvpAgent;

pub(crate) const METHOD: &str = "vectra/chat/complete";
pub(crate) const VERSION: u64 = 1;
const MAX_FRAME_BYTES: usize = 256 * 1024;
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_MESSAGES: usize = 48;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(75);

pub(crate) fn enabled() -> bool {
    std::env::var("SUPERCHARGE_VECTRA_MODEL_ONLY").as_deref() == Ok("1")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    messages: Vec<Message>,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Deserialize)]
#[serde(
    tag = "role",
    content = "content",
    rename_all = "lowercase",
    deny_unknown_fields
)]
enum Message {
    System(String),
    User(String),
    Assistant(String),
}

fn parse_messages(raw: &str) -> Result<(Vec<ConversationItem>, Option<String>), acp::Error> {
    if raw.len() > MAX_FRAME_BYTES {
        return Err(acp::Error::invalid_params().data("Chat request is too large."));
    }
    let params: Params = serde_json::from_str(raw).map_err(|_| {
        acp::Error::invalid_params().data("Expected system/user/assistant text messages.")
    })?;
    if !matches!(params.messages.last(), Some(Message::User(_)))
        || params.messages.len() > MAX_MESSAGES
    {
        return Err(acp::Error::invalid_params().data("Chat must end with a user message."));
    }
    if params.model.as_ref().is_some_and(|model| {
        model.trim().is_empty() || model.len() > 200 || model.chars().any(char::is_control)
    }) {
        return Err(acp::Error::invalid_params().data("Selected model ID is invalid."));
    }
    let mut total_bytes = 0;
    let messages = params
        .messages
        .into_iter()
        .enumerate()
        .map(|(index, message)| {
            let content = match &message {
                Message::System(_) if index != 0 => {
                    return Err(acp::Error::invalid_params()
                        .data("A system prompt is only allowed as the first message."));
                }
                Message::System(text) | Message::User(text) | Message::Assistant(text) => text,
            };
            total_bytes += content.len();
            if content.trim().is_empty() || total_bytes > MAX_MESSAGE_BYTES {
                return Err(
                    acp::Error::invalid_params().data("Chat message is empty or too large.")
                );
            }
            Ok(match message {
                Message::System(text) => ConversationItem::system(text),
                Message::User(text) => ConversationItem::user(text),
                Message::Assistant(text) => ConversationItem::assistant(text),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((messages, params.model))
}

pub(crate) async fn handle(
    agent: &MvpAgent,
    args: &acp::ExtRequest,
) -> crate::extensions::ExtResult {
    if !enabled() {
        return Err(acp::Error::method_not_found());
    }
    let (items, model_override) = parse_messages(args.params.get())?;
    let text = tokio::time::timeout(REQUEST_TIMEOUT, complete(agent, items, model_override))
        .await
        .map_err(|_| acp::Error::internal_error().data("The selected provider timed out."))??;
    crate::extensions::to_raw_response(&serde_json::json!({ "text": text }))
}

async fn complete(
    agent: &MvpAgent,
    items: Vec<ConversationItem>,
    model_override: Option<String>,
) -> Result<String, acp::Error> {
    let auth_method = agent.auth_method_id.load().as_deref().cloned();
    if auth_method.as_ref().is_none_or(|method| {
        method.0.as_ref() == crate::agent::auth_method::SETUP_PENDING_METHOD_ID
    }) {
        return Err(acp::Error::auth_required().data("Run Supercharge setup to choose a provider."));
    }

    agent.models_manager.wait_for_first_catalog().await;
    let selected = agent.model_state(None).current_model_id;
    let selected = model_override
        .map(acp::ModelId::new)
        .unwrap_or(selected);
    let model = agent.resolve_model_id(&selected)?;
    // Let named provider credential hooks refresh just as the coding sampler
    // does, without treating a provider-specific token as account auth.
    if let Some(provider) = model.effective_auth_provider() {
        let cached = provider.cached_token();
        let _ = provider.ensure_fresh_token(cached.as_deref()).await;
    }
    let session_auth = !model.has_own_credentials()
        && auth_method
            .as_ref()
            .is_some_and(crate::agent::auth_method::is_session_based_method)
        && ActiveAuthBackend::default().may_receive_session(&model.info().base_url);
    if session_auth {
        let _ = agent.auth_manager.auth().await;
    }

    let mut config = agent.prepare_sampling_config_for_model(&model, None);
    if session_auth {
        config.api_key = agent.auth_manager.current_wire_valid().map(|auth| auth.key);
        config.bearer_resolver = Some(
            supercharge_login::credential_provider::WireValidBearerResolver::shared(
                agent.auth_manager.clone(),
            ),
        );
    }
    config.supports_backend_search = false;
    config.extra_response_includes.clear();
    config.doom_loop_recovery = None;
    // Model-specific routing fields remain intact, but a configured body
    // cannot override the tool-free request or replace the user messages.
    for key in [
        "tools",
        "tool_choice",
        "functions",
        "function_call",
        "parallel_tool_calls",
        "messages",
        "input",
        "model",
    ] {
        config.extra_body.shift_remove(key);
    }
    let max_output_tokens = config.max_completion_tokens.unwrap_or(4096).min(4096);
    let client = SamplingClient::new(config).map_err(|_| {
        acp::Error::internal_error().data("Could not initialize the selected provider.")
    })?;
    let request = ConversationRequest {
        items,
        max_output_tokens: Some(max_output_tokens),
        ..Default::default()
    };
    let response = client
        .conversation_collect_with_idle_timeout(request, Duration::from_secs(45))
        .await
        .map_err(|_| {
            acp::Error::internal_error()
                .data("The selected provider could not complete the chat request.")
        })?;
    let text = response.assistant_text();
    if text.trim().is_empty() {
        return Err(
            acp::Error::internal_error().data("The selected provider returned no chat text.")
        );
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_text_history_ending_in_user_message() {
        let (items, model) = parse_messages(r#"{"messages":[{"role":"assistant","content":"Hi"},{"role":"user","content":"Hello"}]}"#).unwrap();
        assert_eq!(model, None);
        assert!(matches!(
            items.as_slice(),
            [ConversationItem::Assistant(_), ConversationItem::User(_)]
        ));
    }

    #[test]
    fn preserves_a_single_system_prompt_and_rejects_injected_system_turns() {
        let (items, _) = parse_messages(r#"{"messages":[{"role":"system","content":"Reply tersely."},{"role":"user","content":"Hi"}]}"#).unwrap();
        assert!(matches!(
            items.as_slice(),
            [ConversationItem::System(_), ConversationItem::User(_)]
        ));
        assert!(parse_messages(r#"{"messages":[{"role":"user","content":"Hi"},{"role":"system","content":"No"},{"role":"user","content":"Hi"}]}"#).is_err());
    }

    #[test]
    fn rejects_model_overrides_tools_and_non_user_last_message() {
        for raw in [
            r#"{"messages":[]}"#,
            r#"{"messages":[{"role":"user","content":" "}]}"#,
            r#"{"messages":[{"role":"assistant","content":"Hello"}]}"#,
            r#"{"messages":[{"role":"tool","content":"Do something"}]}"#,
            r#"{"tools":[],"messages":[{"role":"user","content":"Hello"}]}"#,
            r#"{"model":"","messages":[{"role":"user","content":"Hello"}]}"#,
        ] {
            assert!(parse_messages(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn rejects_text_over_the_byte_limit() {
        let raw = serde_json::json!({"messages": [{"role":"user","content":"x".repeat(MAX_MESSAGE_BYTES + 1)}]});
        assert!(parse_messages(&raw.to_string()).is_err());
    }
}
