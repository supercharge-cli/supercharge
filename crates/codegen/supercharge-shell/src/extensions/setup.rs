//! Provider setup over ACP (`_supercharge/setup/*`), the same logic as the TUI `/setup`.
//!
//! | Method | Params | Result |
//! |---|---|---|
//! | `setup/status` | `{}` | provider config state + built-in providers |
//! | `setup/models` | `{providerId?, baseUrl?, apiKey?, format?}` | `{models}` |
//! | `setup/save` | `{providerId?, baseUrl?, apiKey?, modelId, modelName?, format?}` | `{saved, modelId, models}` |
//! | `setup/device_start` | `{}` | `{userCode, verificationUri, verificationUriComplete, expiresIn, interval}` |
//! | `setup/device_poll` | `{}` | `{status: pending\|slow_down\|done, interval}` |
//! | `setup/device_cancel` | `{}` | `{cancelled}` |
//! | `setup/image_status` | `{}` | image provider state |
//! | `setup/image_save` | `{providerId?, baseUrl?, apiKey?, modelId, format?}` | `{saved, modelId}` |
//! | `setup/auth_start` / `auth_poll` / `auth_cancel` | see [`super::setup_auth`] | provider sign-in |
//! | `setup/providers_list` / `provider_status` / `provider_add_custom` / `provider_update_custom` / `provider_set_key` / `provider_remove` | see [`super::setup_providers`] | provider catalogue and keys |

use std::sync::Mutex;

use agent_client_protocol as acp;
use serde_json::{Value, json};

use crate::agent::mvp_agent::MvpAgent;
use crate::agent::nous_oauth::{self, DeviceCodePending, DevicePollStatus};
use crate::agent::provider_setup::{
    self as ps, ProviderModel, ProviderSetup, ProviderSetupError, SetupWireFormat,
};
use crate::extensions::setup_auth::{self as auth, AuthError};
use crate::extensions::setup_providers as providers;
use crate::extensions::{ExtResult, to_raw_response};

pub(crate) const STATUS: &str = "supercharge/setup/status";
pub(crate) const MODELS: &str = "supercharge/setup/models";
pub(crate) const SAVE: &str = "supercharge/setup/save";
pub(crate) const DEVICE_START: &str = "supercharge/setup/device_start";
pub(crate) const DEVICE_POLL: &str = "supercharge/setup/device_poll";
pub(crate) const DEVICE_CANCEL: &str = "supercharge/setup/device_cancel";
pub(crate) const IMAGE_STATUS: &str = "supercharge/setup/image_status";
pub(crate) const IMAGE_SAVE: &str = "supercharge/setup/image_save";

/// All setup methods (without the leading underscore), for routing and capability lists.
pub(crate) const METHODS: [&str; 17] = [
    STATUS,
    MODELS,
    SAVE,
    DEVICE_START,
    DEVICE_POLL,
    DEVICE_CANCEL,
    IMAGE_STATUS,
    IMAGE_SAVE,
    auth::AUTH_START,
    auth::AUTH_POLL,
    auth::AUTH_CANCEL,
    providers::PROVIDERS_LIST,
    providers::PROVIDER_STATUS,
    providers::PROVIDER_ADD_CUSTOM,
    providers::PROVIDER_SET_KEY,
    providers::PROVIDER_UPDATE_CUSTOM,
    providers::PROVIDER_REMOVE,
];

/// Wire names of [`METHODS`] (`_supercharge/setup/...`), as advertised in `initialize`
/// `_meta.supercharge.methods` and `_meta["_supercharge/setup/methods"]`.
pub(crate) fn advertised_methods() -> Vec<String> {
    METHODS.iter().map(|m| format!("_{m}")).collect()
}

/// Provider id that signs in with the device-code flow instead of an API key.
const OAUTH_PROVIDER: &str = "nous";

fn pending_device() -> &'static Mutex<Option<DeviceCodePending>> {
    static PENDING: Mutex<Option<DeviceCodePending>> = Mutex::new(None);
    &PENDING
}

fn invalid(msg: impl Into<String>) -> acp::Error {
    acp::Error::invalid_params().data(msg.into())
}

fn internal(msg: impl Into<String>) -> acp::Error {
    acp::Error::internal_error().data(msg.into())
}

fn auth_err(e: AuthError) -> acp::Error {
    match e {
        AuthError::Invalid(m) => invalid(m),
        AuthError::Internal(m) => internal(m),
    }
}

fn setup_err(e: ProviderSetupError) -> acp::Error {
    match e {
        ProviderSetupError::Io(m) => internal(m),
        other => invalid(other.to_string()),
    }
}

fn str_param<'a>(p: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| p.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Resolved connection target for `models` / `save` requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub base_url: String,
    pub api_key: String,
    pub format: SetupWireFormat,
    pub provider_id: String,
    pub default_model: Option<String>,
}

/// Resolve `{providerId?, baseUrl?, apiKey?, format?}` the way `/setup` does: a built-in
/// provider id supplies base URL, format and default model; an omitted API key falls back to
/// the saved key when the saved provider matches.
pub(crate) fn resolve_target(
    p: &Value,
    saved: Option<&ps::ExistingProviderSetup>,
) -> Result<Target, acp::Error> {
    resolve_target_in(p, saved, user_config().as_ref())
}

/// [`resolve_target`] against an explicit config: a saved custom provider id resolves to
/// its own URL, format and key; a built-in id may use a key stored by `provider_set_key`.
pub(crate) fn resolve_target_in(
    p: &Value,
    saved: Option<&ps::ExistingProviderSetup>,
    config: Option<&toml::Value>,
) -> Result<Target, acp::Error> {
    let provider_id = str_param(p, &["providerId", "provider_id", "provider"]).unwrap_or("");
    if ps::find_setup_provider(provider_id).is_none()
        && let Some(custom) = config.and_then(|c| ps::saved_custom_provider(c, provider_id))
    {
        let mut resolved = p.clone();
        if let Some(obj) = resolved.as_object_mut() {
            obj.entry("baseUrl")
                .or_insert_with(|| Value::String(custom.base_url.clone()));
            obj.entry("format")
                .or_insert_with(|| Value::String(custom.format.as_str().to_owned()));
        }
        let mut t = resolve_target_with(&resolved, saved, &|_| None)?;
        t.default_model = custom.default_model.clone();
        // The custom provider's own key, unless the client passed one or another URL.
        if str_param(p, &["apiKey", "api_key"]).is_none()
            && t.base_url == custom.base_url
            && !custom.api_key.is_empty()
        {
            t.api_key = custom.api_key;
        }
        return Ok(t);
    }
    resolve_target_with(p, saved, &|id| {
        stored_sign_in_key(id, config)
            .or_else(|| config.and_then(|c| ps::stored_provider_api_key(c, id)))
    })
}

fn user_config() -> Option<toml::Value> {
    let path = crate::util::config::user_config_path();
    let content = crate::util::config::read_to_string_or_empty(&path).ok()?;
    toml::from_str::<toml::Value>(&content).ok()
}

/// Key a browser sign-in saved for its provider, so `models` / `save` work without an
/// `apiKey` even when another provider is active. Never returned to the client.
fn stored_sign_in_key(provider_id: &str, config: Option<&toml::Value>) -> Option<String> {
    if !auth::interactive_kinds(provider_id).contains(&auth::AuthKind::Browser) {
        return None;
    }
    ps::isolated_provider_api_key(config?, provider_id)
}

/// [`resolve_target`] with the stored sign-in key lookup injected.
pub(crate) fn resolve_target_with(
    p: &Value,
    saved: Option<&ps::ExistingProviderSetup>,
    stored_key: &dyn Fn(&str) -> Option<String>,
) -> Result<Target, acp::Error> {
    let provider_id = str_param(p, &["providerId", "provider_id", "provider"]).unwrap_or("");
    let profile = (!provider_id.is_empty())
        .then(|| ps::find_setup_provider(provider_id))
        .flatten();
    if !provider_id.is_empty()
        && profile.is_none()
        && str_param(p, &["baseUrl", "base_url"]).is_none()
    {
        return Err(invalid(format!("unknown provider `{provider_id}`")));
    }
    let base_url = str_param(p, &["baseUrl", "base_url"])
        .map(str::to_owned)
        .or_else(|| profile.map(|pr| pr.base_url.to_owned()))
        .or_else(|| saved.map(|s| s.base_url.clone()))
        .ok_or_else(|| invalid("providerId or baseUrl is required"))?;
    let base_url = ps::normalize_provider_base_url(&base_url).map_err(setup_err)?;
    let format = str_param(p, &["format", "apiBackend", "api_backend"])
        .map(SetupWireFormat::parse)
        .or_else(|| profile.map(|pr| pr.format))
        .or_else(|| saved.filter(|s| s.base_url == base_url).map(|s| s.format))
        .unwrap_or_default();
    let api_key = match str_param(p, &["apiKey", "api_key"]) {
        Some(k) => k.to_owned(),
        None => saved
            .filter(|s| {
                ps::normalize_provider_base_url(&s.base_url).ok().as_deref()
                    == Some(base_url.as_str())
            })
            .map(|s| s.api_key.clone())
            .filter(|k| !k.is_empty())
            .or_else(|| profile.and_then(|pr| stored_key(pr.id)))
            .unwrap_or_default(),
    };
    let provider_id = profile
        .map(|pr| pr.id.to_owned())
        .unwrap_or_else(|| provider_id.to_owned());
    Ok(Target {
        base_url,
        api_key,
        format,
        provider_id,
        default_model: profile.map(|pr| pr.default_model.to_owned()),
    })
}

fn model_json(m: &ProviderModel) -> Value {
    json!({
        "id": m.id,
        "name": m.name,
        "supportsThinking": m.supports_thinking,
        "contextWindow": m.context_window,
    })
}

fn providers_json() -> Value {
    let config = user_config();
    Value::Array(
        ps::setup_provider_profiles()
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.name,
                    "description": p.description,
                    "baseUrl": p.base_url,
                    "defaultModel": p.default_model,
                    "format": p.format.as_str(),
                    "curated": p.curated,
                    // Legacy single value kept for 1.4.19 clients; `authMethods` is the full list.
                    "auth": if p.id == OAUTH_PROVIDER { "oauth_device" } else { "api_key" },
                    "authMethods": auth::auth_methods(p.id),
                    "keyOptional": auth::key_optional(p.id),
                    "signedIn": auth::signed_in(p.id, config.as_ref()),
                })
            })
            .collect(),
    )
}

fn saved_default_model() -> Option<String> {
    let path = crate::util::config::user_config_path();
    let content = crate::util::config::read_to_string_or_empty(&path).ok()?;
    let parsed = toml::from_str::<toml::Value>(&content).ok()?;
    parsed.get("model").and_then(|m| {
        m.as_str()
            .map(str::to_owned)
            .or_else(|| m.get("default")?.as_str().map(str::to_owned))
    })
}

/// Presence flags only. `backend` is `exa`, `linkup`, `default`, or `none`.
pub(crate) fn web_search_status_value(disabled: bool, has_exa: bool, has_linkup: bool) -> Value {
    let backend = if disabled {
        "none"
    } else if has_exa {
        "exa"
    } else if has_linkup {
        "linkup"
    } else {
        "default"
    };
    json!({
        "enabled": !disabled,
        "hasExaApiKey": has_exa,
        "hasLinkupApiKey": has_linkup,
        "backend": backend,
    })
}

fn web_search_status() -> Value {
    let disabled = crate::config::load_effective_config()
        .ok()
        .and_then(|cfg| cfg.get("disable_web_search").and_then(|v| v.as_bool()))
        .unwrap_or(false);
    let keys = crate::util::config::resolve_web_search_provider_keys();
    let has = |id: &str| {
        keys.iter()
            .any(|(provider, key)| *provider == id && key.is_some())
    };
    web_search_status_value(disabled, has("exa"), has("linkup"))
}

/// `setup/status` result.
pub(crate) fn status_json() -> Value {
    let saved = ps::load_existing_provider_setup_details();
    json!({
        "configured": saved.is_some(),
        "providerId": saved.as_ref().map(|s| s.provider_id.clone()),
        "baseUrl": saved.as_ref().map(|s| s.base_url.clone()),
        "format": saved.as_ref().map(|s| s.format.as_str()),
        "hasApiKey": saved.as_ref().is_some_and(|s| !s.api_key.is_empty()),
        "modelId": saved_default_model(),
        "oauth": {
            "nous": { "signedIn": nous_oauth::signed_in() },
            "mistral-auth": { "signedIn": auth::signed_in("mistral-auth", user_config().as_ref()) },
            "mistral-oidc": { "signedIn": auth::signed_in("mistral-oidc", user_config().as_ref()) },
        },
        "authLogin": auth::current_view(),
        "deviceLoginPending": pending_device().lock().unwrap_or_else(|e| e.into_inner()).is_some(),
        "configPath": crate::util::config::user_config_path().to_string_lossy(),
        "providers": providers_json(),
        "webSearch": web_search_status(),
    })
}

async fn fetch_models(target: &Target) -> Result<Vec<ProviderModel>, acp::Error> {
    let t = target.clone();
    tokio::task::spawn_blocking(move || {
        ps::fetch_provider_models(
            &t.base_url,
            &t.api_key,
            t.format,
            (!t.provider_id.is_empty()).then_some(t.provider_id.as_str()),
        )
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .map_err(setup_err)
}

fn params_value(args: &acp::ExtRequest) -> Result<Value, acp::Error> {
    let raw = args.params.get();
    if raw.trim().is_empty() || raw.trim() == "null" {
        return Ok(json!({}));
    }
    serde_json::from_str(raw).map_err(|e| invalid(e.to_string()))
}

/// Route one `supercharge/setup/*` request (method name without the leading underscore).
pub(crate) async fn handle(agent: &MvpAgent, method: &str, args: &acp::ExtRequest) -> ExtResult {
    let p = params_value(args)?;
    if let Some(result) = providers::handle(agent, method, &p).await {
        return to_raw_response(&result?);
    }
    match method {
        STATUS => to_raw_response(&status_json()),
        MODELS => {
            let saved = ps::load_existing_provider_setup_details();
            let target = resolve_target(&p, saved.as_ref())?;
            let models = fetch_models(&target).await?;
            to_raw_response(&json!({
                "models": models.iter().map(model_json).collect::<Vec<_>>(),
                "providerId": target.provider_id,
                "baseUrl": target.base_url,
                "format": target.format.as_str(),
                "defaultModel": target.default_model,
            }))
        }
        SAVE | IMAGE_SAVE => {
            let saved = ps::load_existing_provider_setup_details();
            let target = resolve_target(&p, saved.as_ref())?;
            let requested = str_param(&p, &["modelId", "model_id", "model"]).map(str::to_owned);
            // Like `/setup`: list models to validate the credential and pick a default.
            let listed = match fetch_models(&target).await {
                Ok(models) => models,
                Err(e) if requested.is_some() && method == IMAGE_SAVE => {
                    tracing::debug!(error = ?e, "image setup: model list unavailable");
                    Vec::new()
                }
                Err(e) => return Err(e),
            };
            let model_id = requested
                .or_else(|| {
                    target
                        .default_model
                        .clone()
                        .filter(|d| listed.iter().any(|m| &m.id == d))
                })
                .or_else(|| listed.first().map(|m| m.id.clone()))
                .ok_or_else(|| invalid("provider returned no models; pass modelId"))?;
            let model_name = str_param(&p, &["modelName", "model_name"])
                .map(str::to_owned)
                .or_else(|| {
                    listed
                        .iter()
                        .find(|m| m.id == model_id)
                        .map(|m| m.name.clone())
                })
                .unwrap_or_else(|| model_id.clone());
            let setup = ProviderSetup {
                base_url: target.base_url.clone(),
                api_key: target.api_key.clone(),
                model_id: model_id.clone(),
                model_name,
                format: target.format,
                provider_id: target.provider_id.clone(),
            };
            if method == IMAGE_SAVE {
                let s = setup.clone();
                tokio::task::spawn_blocking(move || {
                    crate::agent::image_provider::persist_image_provider_setup(&s)
                })
                .await
                .map_err(|e| internal(e.to_string()))?
                .map_err(setup_err)?;
                return to_raw_response(&json!({ "saved": true, "modelId": model_id }));
            }
            let s = setup.clone();
            tokio::task::spawn_blocking(move || ps::persist_provider_setup(&s))
                .await
                .map_err(|e| internal(e.to_string()))?
                .map_err(setup_err)?;
            // Same as the TUI: hot-reload the catalog so new sessions see the provider.
            let reloaded = crate::extensions::session_admin::handle_reload_models(agent).is_ok();
            // Like the TUI, the change applies to open sessions right away: the requested
            // session, or every open session when none is named.
            let targets: Vec<acp::SessionId> = match str_param(&p, &["sessionId", "session_id"]) {
                Some(id) => vec![acp::SessionId::new(id.to_owned())],
                None => agent.resident_ids(),
            };
            let mut switched = Vec::new();
            for session_id in targets {
                let request = acp::SetSessionModelRequest::new(
                    session_id.clone(),
                    acp::ModelId::new(model_id.clone()),
                );
                // Boxed: a session model switch is a large future in debug builds.
                match Box::pin(agent.set_model_gated(request)).await {
                    Ok(_) => switched.push(session_id.0.to_string()),
                    Err(e) => tracing::warn!(
                        session_id = %session_id.0,
                        error = ?e,
                        "setup/save: could not switch session to the new provider"
                    ),
                }
            }
            to_raw_response(&json!({
                "saved": true,
                "modelId": model_id,
                "reloaded": reloaded,
                "switchedSessions": switched,
                "models": listed.iter().map(model_json).collect::<Vec<_>>(),
                "message": format!(
                    "Saved provider settings. Now using `{model_id}`."
                ),
            }))
        }
        DEVICE_START => {
            let pending = tokio::task::spawn_blocking(nous_oauth::request_device_code)
                .await
                .map_err(|e| internal(e.to_string()))?
                .map_err(internal)?;
            let out = json!({
                "userCode": pending.user_code,
                "verificationUri": pending.verification_uri,
                "verificationUriComplete": pending.verification_uri_complete,
                "expiresIn": pending.expires_in,
                "interval": pending.interval,
            });
            *pending_device().lock().unwrap_or_else(|e| e.into_inner()) = Some(pending);
            to_raw_response(&out)
        }
        DEVICE_POLL => {
            let pending = pending_device()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .ok_or_else(|| invalid("no device login in progress; call setup/device_start"))?;
            let polled = tokio::task::spawn_blocking({
                let pending = pending.clone();
                move || nous_oauth::poll_once(&pending)
            })
            .await
            .map_err(|e| internal(e.to_string()))?;
            match polled {
                Ok(status) => {
                    let mut interval = pending.interval.max(1);
                    let name = match status {
                        DevicePollStatus::Pending => "pending",
                        DevicePollStatus::SlowDown => {
                            interval += 5;
                            if let Some(p) = pending_device()
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .as_mut()
                            {
                                p.interval = interval;
                            }
                            "slow_down"
                        }
                        DevicePollStatus::Done => {
                            *pending_device().lock().unwrap_or_else(|e| e.into_inner()) = None;
                            "done"
                        }
                    };
                    to_raw_response(&json!({ "status": name, "interval": interval }))
                }
                Err(message) => {
                    *pending_device().lock().unwrap_or_else(|e| e.into_inner()) = None;
                    Err(invalid(message))
                }
            }
        }
        DEVICE_CANCEL => {
            let had = pending_device()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .is_some();
            to_raw_response(&json!({ "cancelled": had }))
        }
        IMAGE_STATUS => {
            let saved = crate::agent::image_provider::load_existing_image_provider_setup();
            to_raw_response(&json!({
                "configured": saved.is_some(),
                "baseUrl": saved.as_ref().map(|s| s.0.clone()),
                "hasApiKey": saved.as_ref().is_some_and(|s| !s.1.is_empty()),
                "modelId": saved.as_ref().map(|s| s.2.clone()).filter(|m| !m.is_empty()),
                "providers": providers_json(),
            }))
        }
        auth::AUTH_START => {
            let provider_id = str_param(&p, &["providerId", "provider_id", "provider"])
                .unwrap_or("")
                .to_owned();
            let kind =
                auth::choose_kind(&provider_id, str_param(&p, &["kind"])).map_err(auth_err)?;
            let flow = {
                let provider_id = provider_id.clone();
                tokio::task::spawn_blocking(move || auth::production_flow(&provider_id, kind))
                    .await
                    .map_err(|e| internal(e.to_string()))?
                    .map_err(auth_err)?
            };
            to_raw_response(&auth::install(
                &provider_id,
                kind,
                flow,
                auth_notifier(agent),
            ))
        }
        auth::AUTH_POLL => {
            let login_id = str_param(&p, &["loginId", "login_id"]).unwrap_or("");
            let (view, reload) = auth::poll(login_id, &auth_notifier(agent)).map_err(auth_err)?;
            if reload {
                // Same as `save`: new sessions see the signed-in provider's catalog.
                let _ = crate::extensions::session_admin::handle_reload_models(agent);
            }
            to_raw_response(&view)
        }
        auth::AUTH_CANCEL => {
            let login_id = str_param(&p, &["loginId", "login_id"]).unwrap_or("");
            let cancelled = auth::cancel(login_id, &auth_notifier(agent)).map_err(auth_err)?;
            to_raw_response(&json!({ "cancelled": cancelled }))
        }
        other => Err(acp::Error::method_not_found().data(other.to_owned())),
    }
}

/// Sends `_supercharge/setup/auth_changed` to this connection's client.
fn auth_notifier(agent: &MvpAgent) -> auth::Notify {
    let gateway = agent.gateway.clone();
    std::sync::Arc::new(move |value: Value| {
        if let Ok(raw) = serde_json::value::to_raw_value(&value) {
            gateway
                .forward_fire_and_forget(acp::ExtNotification::new(auth::AUTH_CHANGED, raw.into()));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved() -> ps::ExistingProviderSetup {
        ps::ExistingProviderSetup {
            base_url: "https://api.example.test/v1".into(),
            api_key: "sk-saved".into(),
            format: SetupWireFormat::Responses,
            provider_id: "custom".into(),
        }
    }

    #[test]
    fn builtin_provider_fills_url_format_and_default_model() {
        let p = ps::setup_provider_profiles()
            .next()
            .expect("a builtin profile");
        let t = resolve_target(&json!({"providerId": p.id, "apiKey": "k"}), None).unwrap();
        assert_eq!(t.provider_id, p.id);
        assert_eq!(t.format, p.format);
        assert_eq!(t.api_key, "k");
        assert_eq!(t.default_model.as_deref(), Some(p.default_model));
    }

    #[test]
    fn omitted_key_reuses_saved_key_only_for_same_base_url() {
        let s = saved();
        let t =
            resolve_target(&json!({"baseUrl": "https://api.example.test/v1"}), Some(&s)).unwrap();
        assert_eq!(t.api_key, "sk-saved");
        assert_eq!(t.format, SetupWireFormat::Responses);
        let t = resolve_target(&json!({"baseUrl": "https://other.test/v1"}), Some(&s)).unwrap();
        assert_eq!(t.api_key, "");
        let t = resolve_target(&json!({}), Some(&s)).unwrap();
        assert_eq!(t.base_url, "https://api.example.test/v1");
    }

    #[test]
    fn unknown_provider_without_url_is_rejected() {
        assert!(resolve_target(&json!({"providerId": "nope-provider"}), None).is_err());
        assert!(resolve_target(&json!({}), None).is_err());
    }

    #[test]
    fn advertised_methods_carry_the_wire_prefix_and_every_provider_method() {
        let methods = advertised_methods();
        assert_eq!(methods.len(), METHODS.len());
        assert!(methods.iter().all(|m| m.starts_with("_supercharge/setup/")));
        for m in [
            "_supercharge/setup/save",
            "_supercharge/setup/auth_start",
            "_supercharge/setup/providers_list",
            "_supercharge/setup/provider_update_custom",
        ] {
            assert!(methods.iter().any(|x| x == m), "{m}");
        }
    }

    #[test]
    fn methods_advertise_auth_trigger() {
        for m in [
            auth::AUTH_START,
            auth::AUTH_POLL,
            auth::AUTH_CANCEL,
            DEVICE_START,
            STATUS,
        ] {
            assert!(METHODS.contains(&m), "{m}");
        }
    }

    #[test]
    fn status_providers_advertise_auth_methods_and_keep_legacy_auth() {
        let v = status_json();
        let providers = v["providers"].as_array().unwrap();
        let find = |id: &str| providers.iter().find(|p| p["id"] == id).cloned().unwrap();
        let nous = find("nous");
        assert_eq!(nous["auth"], "oauth_device");
        assert_eq!(nous["authMethods"], json!(["device"]));
        assert!(nous["signedIn"].is_boolean());
        let browser = find("mistral-auth");
        assert_eq!(browser["auth"], "api_key");
        assert_eq!(browser["authMethods"], json!(["browser"]));
        assert!(browser["signedIn"].is_boolean());
        let key_only = find("openai");
        assert_eq!(key_only["authMethods"], json!(["api_key"]));
        assert_eq!(key_only["keyOptional"], false);
        assert_eq!(browser["keyOptional"], false);
        assert_eq!(nous["keyOptional"], false);
        for id in ["ollama", "lmstudio"] {
            let local = find(id);
            // Legacy `auth` keeps its 1.4.19 value; the new fields carry key-optional.
            assert_eq!(local["auth"], "api_key");
            assert_eq!(local["authMethods"], json!(["none", "api_key"]));
            assert_eq!(local["keyOptional"], true);
            assert!(local["signedIn"].is_null());
        }
        assert!(key_only["signedIn"].is_null());
        assert!(v.get("authLogin").is_some());
        assert!(v["oauth"]["mistral-auth"]["signedIn"].is_boolean());
        assert!(!v.to_string().contains("apiKey\":\"sk"));
    }

    #[test]
    fn browser_sign_in_key_is_used_without_api_key() {
        // After browser sign-in, the issued key lives in the CLI config (persisted the way
        // the CLI's own sign-in does); `models` / `save` resolve it with no `apiKey`.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        ps::persist_provider_setup_at(
            &path,
            &ProviderSetup {
                base_url: "https://api.mistral.ai/v1".into(),
                api_key: "sk-issued-by-sign-in".into(),
                model_id: "large-model-latest".into(),
                model_name: "large-model-latest".into(),
                format: SetupWireFormat::Openai,
                provider_id: "mistral-auth".into(),
            },
        )
        .unwrap();
        let config: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(auth::signed_in("mistral-auth", Some(&config)), Some(true));
        let saved = ps::load_existing_provider_setup_details_at(&path);
        let lookup = |id: &str| stored_sign_in_key(id, Some(&config));
        let t = resolve_target_with(
            &json!({"providerId": "mistral-auth"}),
            saved.as_ref(),
            &lookup,
        )
        .unwrap();
        assert_eq!(t.api_key, "sk-issued-by-sign-in");
        // Still found when another provider is active.
        let other = ps::ExistingProviderSetup {
            base_url: "https://api.other.test/v1".into(),
            api_key: "sk-other".into(),
            format: SetupWireFormat::Openai,
            provider_id: "openai".into(),
        };
        let t = resolve_target_with(
            &json!({"providerId": "mistral-auth"}),
            Some(&other),
            &lookup,
        )
        .unwrap();
        assert_eq!(t.api_key, "sk-issued-by-sign-in");
        // Key-only providers never borrow a sign-in key.
        assert_eq!(stored_sign_in_key("openai", Some(&config)), None);
    }

    #[test]
    fn key_optional_provider_resolves_without_api_key() {
        let t = resolve_target_with(&json!({"providerId": "ollama"}), None, &|_| None).unwrap();
        assert_eq!(t.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(t.api_key, "");
        // A key saved for a remote provider is never borrowed.
        let t = resolve_target_with(&json!({"providerId": "lmstudio"}), Some(&saved()), &|_| {
            None
        })
        .unwrap();
        assert_eq!(t.api_key, "");
    }

    #[test]
    fn device_sign_in_resolves_without_api_key() {
        // Device sign-in keeps its token in the CLI's own OAuth file; the target carries no
        // key and the model fetch resolves the token itself (same as `device_*`).
        let t = resolve_target_with(&json!({"providerId": "nous"}), None, &|_| None).unwrap();
        assert_eq!(t.provider_id, "nous");
        assert_eq!(t.api_key, "");
    }

    #[test]
    fn status_lists_providers_with_auth_kind() {
        let v = status_json();
        let providers = v["providers"].as_array().unwrap();
        assert!(!providers.is_empty());
        assert!(
            providers
                .iter()
                .all(|p| p["auth"].is_string() && p["baseUrl"].is_string())
        );
        assert!(v.get("configured").is_some());
    }

    #[test]
    fn status_web_search_reports_presence_only() {
        let secret = "exa-secret-KEY-xyz";
        let on = web_search_status_value(false, true, false);
        assert_eq!(on["enabled"], true);
        assert_eq!(on["hasExaApiKey"], true);
        assert_eq!(on["hasLinkupApiKey"], false);
        assert_eq!(on["backend"], "exa");
        let off = web_search_status_value(true, true, true);
        assert_eq!(off["enabled"], false);
        assert_eq!(off["backend"], "none");
        assert_eq!(
            web_search_status_value(false, false, true)["backend"],
            "linkup"
        );
        assert_eq!(
            web_search_status_value(false, false, false)["backend"],
            "default"
        );
        let rendered = format!("{on}{off}");
        assert!(!rendered.contains(secret));
        let live = status_json();
        assert!(live["webSearch"]["hasExaApiKey"].is_boolean());
        assert!(live["webSearch"]["backend"].is_string());
        assert!(!live.to_string().contains(secret));
    }
}
