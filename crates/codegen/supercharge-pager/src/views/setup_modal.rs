//! `/setup` wizard: base URL, API key, fetched model list.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use supercharge_shell::agent::provider_setup::{
    CUSTOM_MODEL_ID, CUSTOM_PROVIDER_ID, ProviderModel, ProviderSetup, SetupProviderProfile,
    SetupWireFormat, find_setup_provider, normalize_provider_base_url, setup_provider_profiles,
};
use unicode_width::UnicodeWidthStr;

use crate::input::line_editor::{LineEditOutcome, LineEditor};
use crate::theme::Theme;
use crate::views::modal_window::{
    self as mw, ModalSizing, ModalWindowConfig, ModalWindowOutcome, ModalWindowState, Shortcut,
};

pub const MODAL_TITLE: &str = "Provider setup";
pub const IMAGE_MODAL_TITLE: &str = "Image provider setup";

fn next_generation() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static GENERATION: AtomicU64 = AtomicU64::new(1);
    GENERATION.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupKind {
    Chat,
    Image,
}

#[derive(Debug)]
pub enum SetupStep {
    PickProvider,
    BaseUrl,
    PickFormat,
    ApiKey,
    /// Mistral: browser sign-in or a pasted API key.
    MistralAuthChoice,
    /// Waiting on the Mistral console browser sign-in.
    BrowserSignIn,
    /// Nous Portal RFC 8628 device-code login (free-tier JWTs).
    DeviceAuth,
    /// Waiting on the Codex CLI browser sign-in (OAuth PKCE → ~/.codex/auth.json).
    CodexSignIn,
    Fetching,
    FetchError {
        message: String,
    },
    PickModel,
    /// Asking the provider which effort levels this model accepts.
    ProbingEffort,
    PickEffort,
    CustomModel,
    Saving,
}

#[derive(Debug)]
pub struct SetupModalState {
    pub window: ModalWindowState,
    pub step: SetupStep,
    pub(crate) base_url: LineEditor,
    pub(crate) api_key: LineEditor,
    /// Normalized base URL the pre-filled `api_key` was saved for. A key is never carried
    /// over to a different provider: entering the API-key step for another base URL clears it.
    pub(crate) api_key_owner: Option<String>,
    /// `api_key` still holds the saved key untouched; the first edit or paste replaces it.
    pub(crate) api_key_prefilled: bool,
    pub(crate) custom_model: LineEditor,
    pub(crate) reveal_api_key: bool,
    pub(crate) filter: LineEditor,
    pub(crate) models: Vec<ProviderModel>,
    pub(crate) selected: usize,
    pub(crate) generation: u64,
    pub(crate) provider_id: String,
    pub(crate) format: SetupWireFormat,
    pub kind: SetupKind,
    /// `/model` live picker: skip the URL/key wizard and close on Esc.
    pub(crate) picker_only: bool,
    /// `/format`: save only the protocol for a validated saved model.
    format_only: bool,
    pending_model: Option<ProviderModel>,
    models_from_api: bool,
    pub(crate) selected_effort: Option<String>,
    /// Per-model effort ids shown in `PickEffort` (xAI catalog).
    effort_levels: Vec<String>,
    device_user_code: String,
    device_verification_uri: String,
    device_status: String,
    pub(crate) browser_sign_in_url: String,
    browser_status: String,
    /// Fetch errors from browser sign-in return to the Mistral choice step.
    pub(crate) browser_return: bool,
    /// Live Codex sign-in session (verifier kept in process memory).
    codex_sign_in: Option<supercharge_shell::agent::codex_oauth::CodexSignInStarted>,
    codex_status: String,
    /// Typed model id waiting for a second Enter (not in the live/catalog list).
    pending_unknown: Option<String>,
    /// Live `/models` fetch is in flight while a seeded catalog is already shown.
    live_refreshing: bool,
    /// Provider + model whose effort menu is being discovered by
    /// [`SetupOutcome::ProbeEffort`]; the reply reopens `PickEffort`.
    probe_request: Option<EffortProbeRequest>,
}

/// What an effort probe needs to reach the provider without a saved setup.
#[derive(Debug, Clone)]
pub struct EffortProbeRequest {
    pub base_url: String,
    pub api_key: String,
    pub format: SetupWireFormat,
    pub model_id: String,
}

#[derive(Debug)]
pub enum SetupOutcome {
    Unchanged,
    Changed,
    Close,
    Fetch {
        base_url: String,
        api_key: String,
        format: SetupWireFormat,
        provider_id: String,
        generation: u64,
    },
    Save {
        setup: ProviderSetup,
        generation: u64,
    },
    /// Live `/model` picker: switch the session without rewriting provider setup.
    SwitchSession {
        model_id: String,
        effort: Option<String>,
    },
    /// Ask the provider which effort levels `model_id` accepts before
    /// [`SetupStep::PickEffort`] lists them.
    ProbeEffort(EffortProbeRequest),
    /// Start Mistral console browser sign-in (PKCE). The URL is kept off this value.
    StartMistralBrowser {
        generation: u64,
    },
    /// Poll and exchange off the UI thread. The issued key stays in the sign-in session.
    WaitMistralBrowser {
        generation: u64,
    },
    OpenMistralSignInUrl,
    CopyMistralSignInUrl,
    /// Start Nous Portal device-code OAuth.
    StartNousDeviceLogin {
        generation: u64,
    },
    /// Open the Nous login URL in the default browser.
    OpenNousLoginUrl,
    /// Copy the Nous login URL to the clipboard.
    CopyNousLoginUrl,
    /// Poll until the user approves the device code.
    PollNousDeviceLogin {
        device_code: String,
        user_code: String,
        verification_uri: String,
        verification_uri_complete: String,
        expires_in: u64,
        interval: u64,
        generation: u64,
    },
    /// Start Codex CLI browser sign-in (binds the localhost callback listener).
    StartCodexSignIn {
        generation: u64,
    },
    /// Open the Codex authorize URL in the default browser.
    OpenCodexSignInUrl,
    /// Copy the Codex authorize URL to the clipboard.
    CopyCodexSignInUrl,
    /// Wait for the localhost callback and exchange the code.
    WaitCodexSignIn {
        generation: u64,
    },
}

#[derive(Clone, Copy)]
enum ProviderRow {
    Builtin(&'static SetupProviderProfile),
    Custom,
}

impl Default for SetupModalState {
    fn default() -> Self {
        Self::new()
    }
}

impl SetupModalState {
    pub fn new() -> Self {
        Self::with_kind(SetupKind::Chat)
    }

    pub fn image() -> Self {
        Self::with_kind(SetupKind::Image)
    }

    fn with_kind(kind: SetupKind) -> Self {
        let mut base_url = LineEditor::default();
        let mut api_key = LineEditor::default();
        let mut custom_model = LineEditor::default();
        let mut format = SetupWireFormat::Openai;
        let mut provider_id = CUSTOM_PROVIDER_ID.to_owned();
        let mut api_key_owner = None;
        match kind {
            SetupKind::Chat => {
                if let Some(existing) =
                    supercharge_shell::agent::provider_setup::load_existing_provider_setup_details()
                {
                    api_key_owner = normalize_provider_base_url(&existing.base_url).ok();
                    base_url.set_text(existing.base_url);
                    api_key.set_text(existing.api_key);
                    format = existing.format;
                    provider_id = existing.provider_id;
                }
            }
            SetupKind::Image => {
                if let Some((existing_url, existing_key, model)) =
                    supercharge_shell::agent::image_provider::load_existing_image_provider_setup()
                {
                    api_key_owner = normalize_provider_base_url(&existing_url).ok();
                    base_url.set_text(existing_url);
                    api_key.set_text(existing_key);
                    custom_model.set_text(model);
                }
            }
        }
        Self {
            window: ModalWindowState::default(),
            step: SetupStep::PickProvider,
            base_url,
            api_key_prefilled: !api_key.text().is_empty(),
            api_key_owner,
            api_key,
            custom_model,
            reveal_api_key: false,
            filter: LineEditor::default(),
            models: Vec::new(),
            selected: 0,
            generation: 0,
            provider_id,
            format,
            kind,
            picker_only: false,
            format_only: false,
            pending_model: None,
            models_from_api: false,
            selected_effort: None,
            effort_levels: Vec::new(),
            device_user_code: String::new(),
            device_verification_uri: String::new(),
            device_status: String::new(),
            browser_sign_in_url: String::new(),
            browser_status: String::new(),
            browser_return: false,
            codex_sign_in: None,
            codex_status: String::new(),
            pending_unknown: None,
            live_refreshing: false,
            probe_request: None,
        }
    }

    /// `/format`: reuse saved credentials/model without fetching or re-entering them.
    pub fn format_picker(setup: ProviderSetup, effort: Option<String>) -> Self {
        let mut state = Self::with_kind(SetupKind::Chat);
        state.format_only = true;
        state.api_key_owner = normalize_provider_base_url(&setup.base_url).ok();
        state.api_key_prefilled = !setup.api_key.is_empty();
        state.base_url.set_text(setup.base_url);
        state.api_key.set_text(setup.api_key);
        state.provider_id = setup.provider_id;
        state.format = setup.format;
        state.pending_model = Some(ProviderModel {
            id: setup.model_id,
            name: setup.model_name,
            context_window: None,
            supports_thinking: false,
        });
        state.selected_effort = effort;
        pick_format_or_api_key(&mut state);
        state
    }

    /// `/effort` picker: skip URL/key/model and list this model's levels.
    pub fn effort_picker(model: ProviderModel, levels: Vec<String>) -> Self {
        let mut state = Self::with_kind(SetupKind::Chat);
        state.picker_only = true;
        state.pending_model = Some(model);
        state.effort_levels = levels;
        state.selected = 0;
        state.step = SetupStep::PickEffort;
        state
    }

    /// `/model` picker shell. Caller seeds the catalog, then calls [`Self::begin_live_fetch`].
    pub fn live_model_picker() -> Self {
        let mut state = Self::with_kind(SetupKind::Chat);
        state.picker_only = true;
        state
    }

    /// Apply saved provider credentials (e.g. the current model's endpoint).
    pub fn apply_provider_details(
        &mut self,
        details: supercharge_shell::agent::provider_setup::ExistingProviderSetup,
    ) {
        self.api_key_owner = normalize_provider_base_url(&details.base_url).ok();
        self.base_url.set_text(details.base_url);
        self.api_key.set_text(details.api_key);
        self.api_key_prefilled = !self.api_key.text().is_empty();
        self.format = details.format;
        self.provider_id = details.provider_id;
    }

    /// Prefill the filter with an unknown id and arm the one-shot confirm.
    pub fn prefill_unknown_confirm(&mut self, model_id: String) {
        let id = model_id.trim().to_owned();
        if id.is_empty() {
            return;
        }
        self.filter.set_text(id.clone());
        self.pending_unknown = Some(id);
        self.selected = 0;
        if !self.models.is_empty() || matches!(self.step, SetupStep::PickModel) {
            self.step = SetupStep::PickModel;
        }
    }

    pub fn seed_catalog_models(&mut self, models: &crate::acp::model_state::ModelState) {
        use supercharge_shell::sampling::types::supports_reasoning_effort_meta;
        if models.available.is_empty() {
            return;
        }
        self.models = models
            .available
            .iter()
            .map(|(id, info)| ProviderModel {
                id: id.0.to_string(),
                name: info.name.clone(),
                context_window: None,
                supports_thinking: supports_reasoning_effort_meta(info.meta.as_ref())
                    || supercharge_shell::agent::provider_setup::infer_thinking_from_id(&info.name)
                    || supercharge_shell::agent::provider_setup::infer_thinking_from_id(
                        id.0.as_ref(),
                    ),
            })
            .collect();
        if !self.models.is_empty() {
            self.step = SetupStep::PickModel;
            self.selected = 0;
        }
    }

    pub fn begin_live_fetch(&mut self) -> Option<SetupOutcome> {
        match normalize_provider_base_url(self.base_url.text()) {
            Ok(base_url) => {
                self.generation = next_generation();
                self.models_from_api = false;
                self.live_refreshing = true;
                self.models.clear();
                self.step = SetupStep::Fetching;
                Some(SetupOutcome::Fetch {
                    base_url,
                    api_key: self.api_key.text().trim().to_owned(),
                    format: self.format,
                    provider_id: self.provider_id.clone(),
                    generation: self.generation,
                })
            }
            Err(_) => {
                self.live_refreshing = false;
                None
            }
        }
    }

    fn provider_rows(&self) -> Vec<ProviderRow> {
        let query = self.filter.text().trim().to_ascii_lowercase();
        let mut rows: Vec<ProviderRow> = setup_provider_profiles()
            .filter(|profile| {
                if self.kind == SetupKind::Image
                    && profile.format
                        != supercharge_shell::agent::provider_setup::SetupWireFormat::Openai
                {
                    return false;
                }
                profile.id != "mistral-oidc"
                    && (query.is_empty()
                        || profile.id.contains(&query)
                        || profile.name.to_ascii_lowercase().contains(&query)
                        || profile.description.to_ascii_lowercase().contains(&query))
            })
            .map(ProviderRow::Builtin)
            .collect();
        if query.is_empty()
            || "custom".contains(&query)
            || "openai".contains(&query)
            || "base url".contains(&query)
        {
            rows.push(ProviderRow::Custom);
        }
        rows
    }

    fn filtered_models(&self) -> Vec<ProviderModel> {
        let raw_query = self.filter.text().trim();
        let query = raw_query.to_ascii_lowercase();
        let mut models: Vec<ProviderModel> = self
            .models
            .iter()
            .filter(|model| {
                query.is_empty()
                    || model.id.to_ascii_lowercase().contains(&query)
                    || model.name.to_ascii_lowercase().contains(&query)
            })
            .cloned()
            .collect();
        let exact_in_list = !raw_query.is_empty()
            && self.models.iter().any(|model| {
                model.id.eq_ignore_ascii_case(raw_query)
                    || model.name.eq_ignore_ascii_case(raw_query)
            });
        if !raw_query.is_empty() && !exact_in_list {
            let confirming = self.pending_unknown.as_deref() == Some(raw_query);
            models.push(ProviderModel {
                id: raw_query.to_owned(),
                name: if confirming {
                    format!("Press Enter again to use `{raw_query}`")
                } else {
                    format!("`{raw_query}` is not in the list — Enter to confirm")
                },
                context_window: None,
                supports_thinking: false,
            });
        } else if query.is_empty() || "custom".contains(&query) || "type".contains(&query) {
            models.push(ProviderModel {
                id: CUSTOM_MODEL_ID.to_owned(),
                name: "Type a custom model id…".to_owned(),
                context_window: None,
                supports_thinking: false,
            });
        }
        models
    }

    fn selected_model(&self) -> Option<ProviderModel> {
        self.filtered_models().get(self.selected).cloned()
    }

    pub fn apply_fetched_models(
        &mut self,
        generation: u64,
        result: Result<Vec<ProviderModel>, String>,
    ) {
        if generation != self.generation {
            return;
        }
        self.live_refreshing = false;
        match result {
            Ok(models) => {
                self.models = models;
                self.models_from_api = true;
                if self.models.is_empty() && self.kind == SetupKind::Chat {
                    self.step = SetupStep::FetchError {
                        message: "provider returned no models".to_owned(),
                    };
                    return;
                }
                // Keep a typed unknown confirm across a successful refresh.
                if self.pending_unknown.is_none() {
                    self.filter.reset();
                }
                self.selected = 0;
                self.step = SetupStep::PickModel;
            }
            Err(message) => {
                if self.kind == SetupKind::Image {
                    self.models.clear();
                    self.filter.reset();
                    self.selected = 0;
                    self.step = SetupStep::PickModel;
                    let _ = message;
                } else {
                    self.models.clear();
                    self.step = SetupStep::FetchError { message };
                }
            }
        }
    }

    pub fn apply_saved(&mut self, generation: u64, result: Result<(), String>) -> bool {
        if generation != self.generation {
            return false;
        }
        match result {
            Ok(()) => true,
            Err(message) => {
                self.step = SetupStep::FetchError { message };
                false
            }
        }
    }

    pub fn apply_nous_device_started(
        &mut self,
        generation: u64,
        pending: supercharge_shell::agent::nous_oauth::DeviceCodePending,
    ) -> Option<SetupOutcome> {
        if generation != self.generation {
            return None;
        }
        self.device_user_code = pending.user_code.clone();
        self.device_verification_uri = if pending.verification_uri_complete.is_empty() {
            pending.verification_uri.clone()
        } else {
            pending.verification_uri_complete.clone()
        };
        self.device_status = "Opened in your browser. Waiting for approval…".into();
        self.step = SetupStep::DeviceAuth;
        Some(SetupOutcome::PollNousDeviceLogin {
            device_code: pending.device_code,
            user_code: pending.user_code,
            verification_uri: pending.verification_uri,
            verification_uri_complete: pending.verification_uri_complete,
            expires_in: pending.expires_in,
            interval: pending.interval,
            generation,
        })
    }

    pub fn apply_nous_device_finished(
        &mut self,
        generation: u64,
        result: Result<String, String>,
    ) -> Option<SetupOutcome> {
        if generation != self.generation {
            return None;
        }
        match result {
            Ok(access_token) => {
                self.api_key.set_text(access_token);
                self.api_key_prefilled = false;
                self.api_key_owner = None;
                self.base_url
                    .set_text(supercharge_shell::agent::nous_oauth::INFERENCE_BASE);
                self.device_status = "Logged in. Fetching models…".into();
                match normalize_provider_base_url(self.base_url.text()) {
                    Ok(base_url) => {
                        self.generation = next_generation();
                        self.step = SetupStep::Fetching;
                        Some(SetupOutcome::Fetch {
                            base_url,
                            api_key: self.api_key.text().trim().to_owned(),
                            format: self.format,
                            provider_id: self.provider_id.clone(),
                            generation: self.generation,
                        })
                    }
                    Err(error) => {
                        self.step = SetupStep::FetchError {
                            message: error.to_string(),
                        };
                        None
                    }
                }
            }
            Err(message) => {
                self.step = SetupStep::FetchError { message };
                None
            }
        }
    }

    pub fn apply_mistral_browser_started(&mut self, generation: u64) -> Option<SetupOutcome> {
        if self.generation != generation {
            return None;
        }
        self.browser_sign_in_url = if self.provider_id == "mistral-oidc" {
            supercharge_shell::agent::mistral_oidc::sign_in_url(generation).unwrap_or_default()
        } else {
            supercharge_shell::agent::mistral_browser_sign_in::sign_in_url(generation)
                .unwrap_or_default()
        };
        self.browser_status = if self.browser_sign_in_url.is_empty() {
            "Waiting for browser sign-in. If the page did not open, cancel and try again.".into()
        } else {
            "Finish sign-in in the browser. If it did not open, use the link below.".into()
        };
        self.step = SetupStep::BrowserSignIn;
        Some(SetupOutcome::WaitMistralBrowser { generation })
    }

    pub fn apply_mistral_browser_finished(
        &mut self,
        generation: u64,
        result: Result<(), String>,
    ) -> Option<SetupOutcome> {
        if self.generation != generation {
            return None;
        }
        match result {
            Ok(()) if self.provider_id == "mistral-oidc" => {
                if let Err(error) = supercharge_shell::agent::mistral_oidc::persist_marker() {
                    self.browser_return = true;
                    self.step = SetupStep::FetchError {
                        message: error.to_string(),
                    };
                    return None;
                }
                self.api_key
                    .set_text(supercharge_shell::agent::mistral_oidc::API_KEY_MARKER);
                self.api_key_prefilled = false;
                self.api_key_owner = None;
                self.browser_status = "Signed in.".into();
                if let Some(profile) = supercharge_shell::agent::provider_setup::find_setup_provider(
                    "mistral-oidc",
                ) {
                    self.models = profile
                        .curated
                        .iter()
                        .map(|id| supercharge_shell::agent::provider_setup::ProviderModel {
                            id: (*id).to_owned(),
                            name: (*id).to_owned(),
                            context_window: None,
                            supports_thinking: false,
                        })
                        .collect();
                }
                self.selected = 0;
                self.step = SetupStep::PickModel;
                None
            }
            Ok(()) => {
                let Some(api_key) =
                    supercharge_shell::agent::mistral_browser_sign_in::take_api_key(generation)
                else {
                    self.browser_return = true;
                    self.step = SetupStep::FetchError {
                        message: "Browser sign-in finished without an API key.".into(),
                    };
                    return None;
                };
                self.api_key.set_text(api_key);
                self.api_key_prefilled = false;
                self.api_key_owner = None;
                self.browser_status = "Signed in. Fetching models…".into();
                self.generation = next_generation();
                self.step = SetupStep::Fetching;
                match normalize_provider_base_url(self.base_url.text()) {
                    Ok(base_url) => Some(SetupOutcome::Fetch {
                        base_url,
                        api_key: self.api_key.text().to_owned(),
                        format: self.format,
                        provider_id: self.provider_id.clone(),
                        generation: self.generation,
                    }),
                    Err(error) => {
                        self.browser_return = true;
                        self.step = SetupStep::FetchError {
                            message: error.to_string(),
                        };
                        None
                    }
                }
            }
            Err(message) => {
                self.browser_return = true;
                self.step = SetupStep::FetchError { message };
                None
            }
        }
    }

    pub fn device_login_url(&self) -> &str {
        if self.device_verification_uri.is_empty() {
            "https://portal.nousresearch.com/oauth/device"
        } else {
            self.device_verification_uri.as_str()
        }
    }

    pub fn codex_sign_in_url(&self) -> &str {
        self.codex_sign_in
            .as_ref()
            .map(|s| s.sign_in_url.as_str())
            .unwrap_or("")
    }

    /// Apply a started Codex sign-in (listener bound, URL built).
    pub fn apply_codex_sign_in_started(
        &mut self,
        generation: u64,
        started: Result<supercharge_shell::agent::codex_oauth::CodexSignInStarted, String>,
    ) -> Option<SetupOutcome> {
        if generation != self.generation {
            return None;
        }
        match started {
            Ok(started) => {
                self.codex_sign_in = Some(started);
                self.codex_status = "Opened in your browser. Finish sign-in to continue.".into();
                self.step = SetupStep::CodexSignIn;
                Some(SetupOutcome::WaitCodexSignIn { generation })
            }
            Err(message) => {
                self.step = SetupStep::FetchError { message };
                None
            }
        }
    }

    /// Apply a finished Codex sign-in. Tokens are already in `~/.codex/auth.json`;
    /// the setup key stays empty because auth comes from the credential source.
    pub fn apply_codex_sign_in_finished(
        &mut self,
        generation: u64,
        result: Result<(), String>,
    ) -> Option<SetupOutcome> {
        if generation != self.generation {
            return None;
        }
        match result {
            Ok(()) => {
                self.codex_sign_in = None;
                self.codex_status = "Signed in. Loading models…".into();
                self.generation = next_generation();
                self.step = SetupStep::Fetching;
                Some(SetupOutcome::Fetch {
                    base_url: supercharge_shell::agent::codex_oauth::CHATGPT_CODEX_BASE_URL
                        .to_owned(),
                    // The bearer comes from the Codex credential source, not config.toml.
                    api_key: String::new(),
                    format: self.format,
                    provider_id: self.provider_id.clone(),
                    generation: self.generation,
                })
            }
            Err(message) => {
                self.codex_sign_in = None;
                self.step = SetupStep::FetchError { message };
                None
            }
        }
    }
}

pub fn handle_setup_key(state: &mut SetupModalState, key: &KeyEvent) -> SetupOutcome {
    if key.kind == KeyEventKind::Release {
        return SetupOutcome::Unchanged;
    }
    if matches!(key.code, KeyCode::Esc)
        || matches!(key.code, KeyCode::F(2))
        || (matches!(key.code, KeyCode::Char(','))
            && (key.modifiers.contains(KeyModifiers::CONTROL)
                || key.modifiers.contains(KeyModifiers::SUPER)))
    {
        if state.format_only {
            return SetupOutcome::Close;
        }
        return match &state.step {
            SetupStep::PickProvider
            | SetupStep::Fetching
            | SetupStep::Saving
            | SetupStep::DeviceAuth => SetupOutcome::Close,
            SetupStep::MistralAuthChoice => {
                state.step = SetupStep::PickProvider;
                state.selected = 0;
                SetupOutcome::Changed
            }
            SetupStep::BrowserSignIn => {
                if state.provider_id == "mistral-oidc" {
                    supercharge_shell::agent::mistral_oidc::cancel_live(state.generation);
                } else {
                    supercharge_shell::agent::mistral_browser_sign_in::cancel_live(state.generation);
                }
                state.browser_status.clear();
                state.step = SetupStep::PickProvider;
                state.selected = 0;
                SetupOutcome::Changed
            }
            SetupStep::CodexSignIn => {
                supercharge_shell::agent::codex_oauth::cancel_live(state.generation);
                state.codex_sign_in = None;
                state.codex_status.clear();
                state.step = SetupStep::PickProvider;
                state.selected = 0;
                SetupOutcome::Changed
            }
            SetupStep::BaseUrl => {
                state.step = SetupStep::PickProvider;
                state.filter.reset();
                state.selected = 0;
                SetupOutcome::Changed
            }
            SetupStep::PickFormat => {
                state.step = if state.provider_id == CUSTOM_PROVIDER_ID {
                    SetupStep::BaseUrl
                } else {
                    SetupStep::PickProvider
                };
                state.selected = 0;
                SetupOutcome::Changed
            }
            SetupStep::ApiKey | SetupStep::FetchError { .. } => {
                if state.picker_only {
                    return SetupOutcome::Close;
                }
                if state.browser_return && state.provider_id == "mistral-auth" {
                    state.step = SetupStep::MistralAuthChoice;
                    state.selected = 0;
                    return SetupOutcome::Changed;
                }
                if state.kind == SetupKind::Chat {
                    pick_format_or_api_key(state);
                } else {
                    state.step = if state.provider_id == CUSTOM_PROVIDER_ID {
                        SetupStep::BaseUrl
                    } else {
                        SetupStep::PickProvider
                    };
                }
                SetupOutcome::Changed
            }
            SetupStep::PickModel => {
                if state.pending_unknown.take().is_some() {
                    return SetupOutcome::Changed;
                }
                if state.picker_only {
                    return SetupOutcome::Close;
                }
                state.step = SetupStep::ApiKey;
                SetupOutcome::Changed
            }
            SetupStep::ProbingEffort => {
                state.probe_request = None;
                state.step = SetupStep::PickModel;
                state.pending_model = None;
                state.selected = 0;
                SetupOutcome::Changed
            }
            SetupStep::PickEffort => {
                state.step = SetupStep::PickModel;
                state.pending_model = None;
                state.selected = 0;
                SetupOutcome::Changed
            }
            SetupStep::CustomModel => {
                state.step = SetupStep::PickModel;
                SetupOutcome::Changed
            }
        };
    }

    match &state.step {
        SetupStep::Fetching | SetupStep::Saving | SetupStep::ProbingEffort => {
            SetupOutcome::Unchanged
        }
        SetupStep::MistralAuthChoice => handle_mistral_auth_choice(state, key),
        SetupStep::BrowserSignIn => handle_browser_sign_in(state, key),
        SetupStep::CodexSignIn => handle_codex_sign_in(state, key),
        SetupStep::DeviceAuth => handle_device_auth(state, key),
        SetupStep::PickProvider => handle_pick_provider(state, key),
        SetupStep::BaseUrl => handle_base_url(state, key),
        SetupStep::PickFormat => handle_pick_format(state, key),
        SetupStep::ApiKey => handle_api_key(state, key),
        SetupStep::FetchError { .. } => {
            if matches!(key.code, KeyCode::Enter) {
                if state.browser_return && state.provider_id == "mistral-auth" {
                    state.step = SetupStep::MistralAuthChoice;
                    state.selected = 0;
                    return SetupOutcome::Changed;
                }
                if state.format_only {
                    pick_format_or_api_key(state);
                    return SetupOutcome::Changed;
                }
                if state.picker_only
                    && let Some(fetch) = state.begin_live_fetch()
                {
                    return fetch;
                }
                enter_api_key_step(state);
                SetupOutcome::Changed
            } else {
                SetupOutcome::Unchanged
            }
        }
        SetupStep::PickModel => handle_pick_model(state, key),
        SetupStep::PickEffort => handle_pick_effort(state, key),
        SetupStep::CustomModel => handle_custom_model(state, key),
    }
}

pub fn handle_setup_paste(state: &mut SetupModalState, text: &str) -> SetupOutcome {
    match state.step {
        SetupStep::PickProvider | SetupStep::PickModel => match state.filter.insert_paste(text) {
            LineEditOutcome::Unhandled => SetupOutcome::Unchanged,
            LineEditOutcome::TextChanged => {
                state.selected = 0;
                SetupOutcome::Changed
            }
            _ => SetupOutcome::Changed,
        },
        SetupStep::PickEffort
        | SetupStep::ProbingEffort
        | SetupStep::PickFormat
        | SetupStep::MistralAuthChoice
        | SetupStep::BrowserSignIn
        | SetupStep::CodexSignIn => SetupOutcome::Unchanged,
        SetupStep::BaseUrl => match state.base_url.insert_paste(text) {
            LineEditOutcome::Unhandled => SetupOutcome::Unchanged,
            _ => SetupOutcome::Changed,
        },
        SetupStep::ApiKey => match {
            take_prefilled_api_key(state);
            state.api_key.insert_paste(text)
        } {
            LineEditOutcome::Unhandled => SetupOutcome::Unchanged,
            _ => SetupOutcome::Changed,
        },
        SetupStep::CustomModel => match state.custom_model.insert_paste(text) {
            LineEditOutcome::Unhandled => SetupOutcome::Unchanged,
            _ => SetupOutcome::Changed,
        },
        SetupStep::Fetching
        | SetupStep::FetchError { .. }
        | SetupStep::Saving
        | SetupStep::DeviceAuth => SetupOutcome::Unchanged,
    }
}

const API_FORMATS: [(SetupWireFormat, &str); 3] = [
    (
        SetupWireFormat::Openai,
        "Chat Completions  ·  /chat/completions",
    ),
    (SetupWireFormat::Anthropic, "Messages  ·  /messages"),
    (SetupWireFormat::Responses, "Responses  ·  /responses"),
];

/// Drop a key that was saved for a different provider before asking for one.
/// Switching provider must never send the previous provider's key to the new endpoint.
pub(crate) fn enter_api_key_step(state: &mut SetupModalState) {
    let current = normalize_provider_base_url(state.base_url.text()).ok();
    if state.api_key_owner.is_some() && state.api_key_owner != current {
        state.api_key.set_text("");
        state.api_key_prefilled = false;
        state.api_key_owner = None;
    }
    state.step = SetupStep::ApiKey;
}

/// The first edit of an untouched saved key replaces it instead of appending to it.
fn take_prefilled_api_key(state: &mut SetupModalState) {
    if state.api_key_prefilled {
        state.api_key.set_text("");
        state.api_key_prefilled = false;
    }
}

fn pick_format_or_api_key(state: &mut SetupModalState) {
    if state.kind == SetupKind::Image {
        enter_api_key_step(state);
        return;
    }
    // Built-in providers already name their wire format. Only Custom and `/format` ask.
    if !state.format_only && state.provider_id != CUSTOM_PROVIDER_ID {
        state.selected = 0;
        enter_api_key_step(state);
        return;
    }
    state.selected = API_FORMATS
        .iter()
        .position(|(format, _)| *format == state.format)
        .unwrap_or(0);
    state.step = SetupStep::PickFormat;
}

fn handle_pick_format(state: &mut SetupModalState, key: &KeyEvent) -> SetupOutcome {
    match key.code {
        KeyCode::Up => state.selected = state.selected.saturating_sub(1),
        KeyCode::Down => state.selected = (state.selected + 1).min(API_FORMATS.len() - 1),
        KeyCode::Enter => {
            state.format = API_FORMATS
                .get(state.selected.min(API_FORMATS.len() - 1))
                .map(|(format, _)| *format)
                .unwrap_or_default();
            if state.format_only {
                let Some(model) = state.pending_model.clone() else {
                    return SetupOutcome::Close;
                };
                return save_selected_model(state, model.id, model.name);
            }
            state.selected = 0;
            enter_api_key_step(state);
        }
        _ => return SetupOutcome::Unchanged,
    }
    SetupOutcome::Changed
}

fn handle_mistral_auth_choice(state: &mut SetupModalState, key: &KeyEvent) -> SetupOutcome {
    match key.code {
        KeyCode::Up => {
            state.selected = state.selected.saturating_sub(1);
            SetupOutcome::Changed
        }
        KeyCode::Down => {
            state.selected = (state.selected + 1).min(1);
            SetupOutcome::Changed
        }
        KeyCode::Enter => {
            if state.selected == 0 {
                state.generation = next_generation();
                state.browser_return = true;
                state.browser_status = "Starting browser sign-in…".into();
                state.api_key.set_text("");
                state.api_key_prefilled = false;
                state.api_key_owner = None;
                state.step = SetupStep::BrowserSignIn;
                SetupOutcome::StartMistralBrowser {
                    generation: state.generation,
                }
            } else {
                // Vibe's own key page. The pasted key is a normal API key that
                // bills the Vibe plan. Model listing stays on the Vibe catalog
                // because the provider id is still mistral-auth.
                state.browser_return = true;
                state.browser_sign_in_url =
                    "https://chat.mistral.ai/code/extensions?focus=key".to_owned();
                state.api_key.set_text("");
                state.api_key_prefilled = false;
                state.api_key_owner = None;
                state.selected = 0;
                enter_api_key_step(state);
                SetupOutcome::OpenMistralSignInUrl
            }
        }
        _ => SetupOutcome::Unchanged,
    }
}

fn handle_browser_sign_in(state: &mut SetupModalState, key: &KeyEvent) -> SetupOutcome {
    match key.code {
        KeyCode::Enter | KeyCode::Char('o') | KeyCode::Char('O') => {
            SetupOutcome::OpenMistralSignInUrl
        }
        KeyCode::Char('c') | KeyCode::Char('C')
            if !key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            SetupOutcome::CopyMistralSignInUrl
        }
        _ => SetupOutcome::Unchanged,
    }
}

fn handle_device_auth(_state: &mut SetupModalState, key: &KeyEvent) -> SetupOutcome {
    match key.code {
        KeyCode::Enter | KeyCode::Char('o') | KeyCode::Char('O') => SetupOutcome::OpenNousLoginUrl,
        KeyCode::Char('c') | KeyCode::Char('C')
            if !key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            SetupOutcome::CopyNousLoginUrl
        }
        _ => SetupOutcome::Unchanged,
    }
}

fn handle_codex_sign_in(_state: &mut SetupModalState, key: &KeyEvent) -> SetupOutcome {
    match key.code {
        KeyCode::Enter | KeyCode::Char('o') | KeyCode::Char('O') => {
            SetupOutcome::OpenCodexSignInUrl
        }
        KeyCode::Char('c') | KeyCode::Char('C')
            if !key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            SetupOutcome::CopyCodexSignInUrl
        }
        _ => SetupOutcome::Unchanged,
    }
}

fn handle_pick_provider(state: &mut SetupModalState, key: &KeyEvent) -> SetupOutcome {
    let rows = state.provider_rows();
    match key.code {
        KeyCode::Up => {
            if state.selected > 0 {
                state.selected -= 1;
            }
            SetupOutcome::Changed
        }
        KeyCode::Down => {
            if !rows.is_empty() && state.selected + 1 < rows.len() {
                state.selected += 1;
            }
            SetupOutcome::Changed
        }
        KeyCode::Enter => match rows.get(state.selected).copied() {
            Some(ProviderRow::Builtin(profile)) => {
                state.provider_id = profile.id.to_owned();
                state.format = profile.format;
                state.base_url.set_text(profile.base_url);
                state.filter.reset();
                state.selected = 0;
                if profile.id == "mistral-oidc" {
                    state.browser_return = false;
                    state.browser_sign_in_url.clear();
                    state.browser_status = "Starting browser sign-in…".into();
                    state.api_key.set_text("");
                    state.api_key_prefilled = false;
                    state.api_key_owner = None;
                    state.generation = next_generation();
                    supercharge_shell::agent::mistral_oidc::claim_generation(state.generation);
                    state.step = SetupStep::BrowserSignIn;
                    return SetupOutcome::StartMistralBrowser {
                        generation: state.generation,
                    };
                }
                if profile.id == "mistral" {
                    state.browser_return = false;
                    state.browser_sign_in_url =
                        "https://chat.mistral.ai/code/extensions?focus=key".to_owned();
                    state.api_key.set_text("");
                    state.api_key_prefilled = false;
                    state.api_key_owner = None;
                    state.selected = 0;
                    enter_api_key_step(state);
                    return SetupOutcome::OpenMistralSignInUrl;
                }
                if profile.id == "mistral-auth" {
                    state.browser_return = false;
                    state.browser_sign_in_url.clear();
                    state.browser_status.clear();
                    state.api_key.set_text("");
                    state.api_key_prefilled = false;
                    state.api_key_owner = None;
                    state.selected = 0;
                    state.step = SetupStep::MistralAuthChoice;
                    return SetupOutcome::Changed;
                }
                if profile.id == "nous" {
                    if let Ok(token) = supercharge_shell::agent::nous_oauth::resolve_access_token() {
                        // Never save the previous provider's key against the Nous endpoint.
                        state.api_key.set_text(token);
                        state.api_key_prefilled = false;
                        state.api_key_owner = None;
                        state.generation = next_generation();
                        state.step = SetupStep::Fetching;
                        return match normalize_provider_base_url(state.base_url.text()) {
                            Ok(base_url) => SetupOutcome::Fetch {
                                base_url,
                                api_key: String::new(),
                                format: state.format,
                                provider_id: state.provider_id.clone(),
                                generation: state.generation,
                            },
                            Err(error) => {
                                state.step = SetupStep::FetchError {
                                    message: error.to_string(),
                                };
                                SetupOutcome::Changed
                            }
                        };
                    }
                    state.generation = next_generation();
                    state.device_status = "Starting Nous Portal login…".into();
                    state.step = SetupStep::DeviceAuth;
                    return SetupOutcome::StartNousDeviceLogin {
                        generation: state.generation,
                    };
                }
                if profile.id == "codex" {
                    // Always run the browser PKCE flow (like `codex login`), so a fresh
                    // sign-in replaces any tokens already in ~/.codex/auth.json.
                    state.api_key.set_text("");
                    state.api_key_prefilled = false;
                    state.api_key_owner = None;
                    state.generation = next_generation();
                    state.codex_status = "Starting browser sign-in…".into();
                    state.step = SetupStep::CodexSignIn;
                    return SetupOutcome::StartCodexSignIn {
                        generation: state.generation,
                    };
                }
                pick_format_or_api_key(state);
                SetupOutcome::Changed
            }
            Some(ProviderRow::Custom) => {
                state.provider_id = CUSTOM_PROVIDER_ID.to_owned();
                state.filter.reset();
                state.selected = 0;
                state.step = SetupStep::BaseUrl;
                SetupOutcome::Changed
            }
            None => SetupOutcome::Unchanged,
        },
        _ => match state.filter.handle_key(key) {
            LineEditOutcome::TextChanged => {
                state.selected = 0;
                SetupOutcome::Changed
            }
            LineEditOutcome::Unhandled => SetupOutcome::Unchanged,
            _ => SetupOutcome::Changed,
        },
    }
}

fn handle_base_url(state: &mut SetupModalState, key: &KeyEvent) -> SetupOutcome {
    if matches!(key.code, KeyCode::Enter) {
        match normalize_provider_base_url(state.base_url.text()) {
            Ok(url) => {
                state.base_url.set_text(url);
                pick_format_or_api_key(state);
                SetupOutcome::Changed
            }
            Err(error) => {
                state.step = SetupStep::FetchError {
                    message: error.to_string(),
                };
                SetupOutcome::Changed
            }
        }
    } else {
        match state.base_url.handle_key(key) {
            LineEditOutcome::Unhandled => SetupOutcome::Unchanged,
            _ => SetupOutcome::Changed,
        }
    }
}

fn handle_api_key(state: &mut SetupModalState, key: &KeyEvent) -> SetupOutcome {
    if key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('r') | KeyCode::Char('R'))
    {
        state.reveal_api_key = !state.reveal_api_key;
        return SetupOutcome::Changed;
    }
    if matches!(key.code, KeyCode::Enter) {
        match normalize_provider_base_url(state.base_url.text()) {
            Ok(base_url) => {
                state.generation = next_generation();
                state.step = SetupStep::Fetching;
                state.api_key_owner = Some(base_url.clone());
                SetupOutcome::Fetch {
                    base_url,
                    api_key: state.api_key.text().trim().to_owned(),
                    format: state.format,
                    provider_id: state.provider_id.clone(),
                    generation: state.generation,
                }
            }
            Err(error) => {
                state.step = SetupStep::FetchError {
                    message: error.to_string(),
                };
                SetupOutcome::Changed
            }
        }
    } else {
        let edits = matches!(key.code, KeyCode::Backspace | KeyCode::Delete)
            || (matches!(key.code, KeyCode::Char(_))
                && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT));
        if edits {
            take_prefilled_api_key(state);
        }
        match state.api_key.handle_key(key) {
            LineEditOutcome::Unhandled => SetupOutcome::Unchanged,
            _ => SetupOutcome::Changed,
        }
    }
}

fn handle_pick_model(state: &mut SetupModalState, key: &KeyEvent) -> SetupOutcome {
    let filtered_len = state.filtered_models().len();
    match key.code {
        KeyCode::Up => {
            if state.selected > 0 {
                state.selected -= 1;
            }
            SetupOutcome::Changed
        }
        KeyCode::Down => {
            if filtered_len > 0 && state.selected + 1 < filtered_len {
                state.selected += 1;
            }
            SetupOutcome::Changed
        }
        KeyCode::Enter => accept_pick_model_enter(state),
        _ => match state.filter.handle_key(key) {
            LineEditOutcome::TextChanged => {
                state.selected = 0;
                // Editing the filter cancels a pending unknown confirm.
                state.pending_unknown = None;
                SetupOutcome::Changed
            }
            LineEditOutcome::Unhandled => SetupOutcome::Unchanged,
            _ => SetupOutcome::Changed,
        },
    }
}

fn accept_pick_model_enter(state: &mut SetupModalState) -> SetupOutcome {
    let query = state.filter.text().trim().to_owned();
    // Typing an exact catalog id or name selects it without arrowing down.
    if !query.is_empty() {
        if let Some(model) = state.models.iter().find(|model| {
            model.id.eq_ignore_ascii_case(&query) || model.name.eq_ignore_ascii_case(&query)
        }) {
            let model = model.clone();
            state.pending_unknown = None;
            return accept_listed_model(state, model);
        }
    }

    // Otherwise Enter accepts the highlighted row; the filter text becomes a
    // model only through its own "not in the list" row below.
    let Some(model) = state.selected_model() else {
        state.step = SetupStep::FetchError {
            message: "no model selected".to_owned(),
        };
        return SetupOutcome::Changed;
    };
    if model.id == CUSTOM_MODEL_ID {
        if state.custom_model.text().trim().is_empty()
            && let Some(profile) = find_setup_provider(&state.provider_id)
        {
            state.custom_model.set_text(profile.default_model);
        }
        state.step = SetupStep::CustomModel;
        return SetupOutcome::Changed;
    }
    // Synthetic "not in the list" row: first Enter arms the confirm, second
    // Enter commits the typed id.
    if !state.models.iter().any(|m| m.id == model.id) {
        if state.pending_unknown.as_deref() == Some(model.id.as_str()) {
            state.pending_unknown = None;
            return save_selected_model(state, model.id.clone(), model.id);
        }
        state.pending_unknown = Some(model.id);
        return SetupOutcome::Changed;
    }
    accept_listed_model(state, model)
}

fn accept_listed_model(state: &mut SetupModalState, model: ProviderModel) -> SetupOutcome {
    if model.supports_thinking {
        // The catalog's guess is a fallback: ask the provider which levels it
        // really takes, then open the picker with the answer. `/setup` and
        // `/models` both use that reply.
        let levels: Vec<String> =
            supercharge_shell::agent::provider_setup::reasoning_effort_ids_for_model(&model.id)
                .iter()
                .map(|s| (*s).to_owned())
                .collect();
        state.effort_levels = levels;
        let request = EffortProbeRequest {
            base_url: state.base_url.text().trim().to_owned(),
            api_key: state.api_key.text().trim().to_owned(),
            format: state.format,
            model_id: model.id.clone(),
        };
        state.pending_model = Some(model);
        state.selected = 0;
        state.filter.reset();
        if request.base_url.is_empty() {
            return open_effort_step(state);
        }
        state.probe_request = Some(request.clone());
        state.step = SetupStep::ProbingEffort;
        return SetupOutcome::ProbeEffort(request);
    }
    if state.picker_only && !state.models_from_api {
        return SetupOutcome::SwitchSession {
            model_id: model.id,
            effort: None,
        };
    }
    save_selected_model(state, model.id, model.name)
}

/// Open `PickEffort` for the pending model, keeping its current menu.
fn open_effort_step(state: &mut SetupModalState) -> SetupOutcome {
    state.selected = 0;
    state.step = SetupStep::PickEffort;
    SetupOutcome::Changed
}

/// Apply a finished effort probe. `efforts` is the provider's own list, or
/// `None` when it said nothing usable.
pub(crate) fn apply_effort_probe(
    state: &mut SetupModalState,
    model_id: &str,
    efforts: Option<Vec<String>>,
) -> SetupOutcome {
    let is_current = state
        .pending_model
        .as_ref()
        .is_some_and(|model| model.id == model_id);
    if !is_current || !matches!(state.step, SetupStep::ProbingEffort) {
        return SetupOutcome::Unchanged;
    }
    state.probe_request = None;
    if let Some(efforts) = efforts.filter(|list| !list.is_empty()) {
        state.effort_levels = efforts;
    } else if state.effort_levels.is_empty() {
        state.effort_levels = ["high", "medium", "low"]
            .into_iter()
            .map(str::to_owned)
            .collect();
    }
    open_effort_step(state)
}

fn handle_pick_effort(state: &mut SetupModalState, key: &KeyEvent) -> SetupOutcome {
    let level_count = state.effort_levels.len();
    match key.code {
        KeyCode::Up => {
            if state.selected > 0 {
                state.selected -= 1;
            }
            SetupOutcome::Changed
        }
        KeyCode::Down => {
            if level_count > 0 && state.selected + 1 < level_count {
                state.selected += 1;
            }
            SetupOutcome::Changed
        }
        KeyCode::Enter => {
            let Some(model) = state.pending_model.take() else {
                state.step = SetupStep::PickModel;
                return SetupOutcome::Changed;
            };
            let effort = state.effort_levels.get(state.selected).cloned();
            if state.picker_only && !state.models_from_api {
                return SetupOutcome::SwitchSession {
                    model_id: model.id,
                    effort,
                };
            }
            state.selected_effort = effort;
            save_selected_model(state, model.id, model.name)
        }
        _ => SetupOutcome::Unchanged,
    }
}

fn handle_custom_model(state: &mut SetupModalState, key: &KeyEvent) -> SetupOutcome {
    if matches!(key.code, KeyCode::Enter) {
        let model_id = state.custom_model.text().trim().to_owned();
        if model_id.is_empty() {
            return SetupOutcome::Unchanged;
        }
        save_selected_model(state, model_id.clone(), model_id)
    } else {
        match state.custom_model.handle_key(key) {
            LineEditOutcome::Unhandled => SetupOutcome::Unchanged,
            _ => SetupOutcome::Changed,
        }
    }
}

fn save_selected_model(
    state: &mut SetupModalState,
    model_id: String,
    model_name: String,
) -> SetupOutcome {
    match normalize_provider_base_url(state.base_url.text()) {
        Ok(base_url) => {
            state.generation = next_generation();
            state.step = SetupStep::Saving;
            SetupOutcome::Save {
                setup: ProviderSetup {
                    base_url,
                    api_key: state.api_key.text().trim().to_owned(),
                    model_id,
                    model_name,
                    format: state.format,
                    provider_id: state.provider_id.clone(),
                },
                generation: state.generation,
            }
        }
        Err(error) => {
            state.step = SetupStep::FetchError {
                message: error.to_string(),
            };
            SetupOutcome::Changed
        }
    }
}

pub fn render_setup_modal(buf: &mut Buffer, area: Rect, state: &mut SetupModalState) {
    let theme = Theme::current();
    let mut shortcuts = shortcuts_for(&state.step);
    if state.format_only {
        for shortcut in &mut shortcuts {
            if shortcut.id == 2 {
                shortcut.label = "Esc close";
            } else if shortcut.id == 1 && matches!(state.step, SetupStep::PickFormat) {
                shortcut.label = "Enter save";
            }
        }
    }
    let prefix = if state.format_only {
        "Change format"
    } else if state.picker_only {
        "Switch model"
    } else {
        match state.kind {
            SetupKind::Chat => "Provider setup",
            SetupKind::Image => "Image provider setup",
        }
    };
    let title = match &state.step {
        SetupStep::PickProvider => format!("{prefix}  ·  choose provider"),
        SetupStep::BaseUrl => format!("{prefix}  ·  base URL"),
        SetupStep::PickFormat => format!("{prefix}  ·  API format"),
        SetupStep::ApiKey => format!("{prefix}  ·  API key"),
        SetupStep::MistralAuthChoice => format!("{prefix}  ·  Mistral sign-in"),
        SetupStep::BrowserSignIn => format!("{prefix}  ·  browser sign-in"),
        SetupStep::DeviceAuth => format!("{prefix}  ·  Nous Portal login"),
        SetupStep::CodexSignIn => format!("{prefix}  ·  ChatGPT sign-in"),
        SetupStep::Fetching => format!("{prefix}  ·  fetching models"),
        SetupStep::FetchError { .. } => format!("{prefix}  ·  error"),
        SetupStep::PickModel => format!("{prefix}  ·  choose model"),
        SetupStep::ProbingEffort => format!("{prefix}  ·  checking thinking effort"),
        SetupStep::PickEffort => format!("{prefix}  ·  thinking effort"),
        SetupStep::CustomModel => format!("{prefix}  ·  custom model id"),
        SetupStep::Saving => format!("{prefix}  ·  saving"),
    };
    let title = title.as_str();
    let config = ModalWindowConfig {
        title,
        tabs: None,
        shortcuts: &shortcuts,
        sizing: ModalSizing::medium().with_compact(false),
        fold_info: None,
    };
    let Some(content) = mw::render_modal_window(buf, area, &mut state.window, &config, &theme)
    else {
        return;
    };
    let inner = content.content;
    match &state.step {
        SetupStep::PickProvider => render_provider_list(buf, inner, &theme, state),
        SetupStep::PickFormat => render_format_list(buf, inner, &theme, state),
        SetupStep::BaseUrl => render_prompt(
            buf,
            inner,
            &theme,
            "Provider base URL (without the inference endpoint)",
            "Example: https://api.openai.com/v1  or  http://127.0.0.1:11434/v1",
            state.base_url.text(),
            true,
        ),
        SetupStep::CustomModel => render_prompt(
            buf,
            inner,
            &theme,
            "Model id sent to the API",
            "Example: gpt-4o  or  anthropic/claude-sonnet-4-6",
            state.custom_model.text(),
            true,
        ),
        SetupStep::MistralAuthChoice => {
            render_mistral_auth_choice(buf, inner, &theme, state);
        }
        SetupStep::BrowserSignIn => {
            let url = if state.browser_sign_in_url.is_empty() {
                "(link appears when sign-in starts)"
            } else {
                state.browser_sign_in_url.as_str()
            };
            render_status(
                buf,
                inner,
                &theme,
                &format!(
                    "{}\n\n{url}\n\nEnter/o opens the link  ·  c copies it  ·  Esc cancels",
                    state.browser_status
                ),
            );
        }
        SetupStep::DeviceAuth => {
            let uri = if state.device_verification_uri.is_empty() {
                "https://portal.nousresearch.com/oauth/device"
            } else {
                state.device_verification_uri.as_str()
            };
            let code = if state.device_user_code.is_empty() {
                "…"
            } else {
                state.device_user_code.as_str()
            };
            render_status(
                buf,
                inner,
                &theme,
                &format!(
                    "To continue:\n  1. Open: {uri}\n  2. If prompted, enter code: {code}\n\n{}\n\nEnter/o opens the link  ·  c copies it",
                    state.device_status
                ),
            );
        }
        SetupStep::CodexSignIn => {
            let url = state.codex_sign_in_url();
            let url = if url.is_empty() {
                "(link appears when sign-in starts)"
            } else {
                url
            };
            render_status(
                buf,
                inner,
                &theme,
                &format!(
                    "{}\n\n{url}\n\nEnter/o opens the link  ·  c copies it  ·  Esc cancels",
                    state.codex_status
                ),
            );
        }
        SetupStep::ApiKey => {
            let display = if state.reveal_api_key {
                state.api_key.text().to_owned()
            } else {
                "*".repeat(state.api_key.text().chars().count())
            };
            let vibe_key = state.browser_sign_in_url.contains("chat.mistral.ai/code/extensions");
            let title = if vibe_key {
                "Paste the Vibe API key from the page that opened"
            } else {
                "API key (leave blank for local endpoints)"
            };
            let hint = if vibe_key {
                "https://chat.mistral.ai/code/extensions?focus=key  ·  Ctrl+R reveals the key"
            } else {
                ""
            };
            let hint = if hint.is_empty() {
                format!("{} API  ·  Ctrl+R reveals the key", state.format.display_name())
            } else {
                hint.to_owned()
            };
            render_prompt(buf, inner, &theme, title, &hint, &display, true);
        }
        SetupStep::Fetching => {
            render_status(buf, inner, &theme, "Fetching models from the provider…")
        }
        SetupStep::Saving => render_status(buf, inner, &theme, "Saving provider configuration…"),
        SetupStep::FetchError { message } => {
            render_status(buf, inner, &theme, message);
        }
        SetupStep::PickModel => render_model_list(buf, inner, &theme, state),
        SetupStep::ProbingEffort => render_status(
            buf,
            inner,
            &theme,
            "Asking the provider which thinking levels it accepts…",
        ),
        SetupStep::PickEffort => render_effort_list(buf, inner, &theme, state),
    }
}

fn shortcuts_for(step: &SetupStep) -> Vec<Shortcut<'static>> {
    match step {
        SetupStep::PickProvider => vec![
            Shortcut {
                label: "Enter continue",
                clickable: false,
                id: 1,
            },
            Shortcut {
                label: "Esc close",
                clickable: false,
                id: 2,
            },
        ],
        SetupStep::PickFormat => vec![
            Shortcut {
                label: "↑/↓ choose",
                clickable: false,
                id: 3,
            },
            Shortcut {
                label: "Enter continue",
                clickable: false,
                id: 1,
            },
            Shortcut {
                label: "Esc back",
                clickable: false,
                id: 2,
            },
        ],
        SetupStep::BaseUrl | SetupStep::CustomModel => vec![
            Shortcut {
                label: "Enter continue",
                clickable: false,
                id: 1,
            },
            Shortcut {
                label: "Esc close",
                clickable: false,
                id: 2,
            },
        ],
        SetupStep::MistralAuthChoice => vec![
            Shortcut {
                label: "↑/↓ choose",
                clickable: false,
                id: 3,
            },
            Shortcut {
                label: "Enter continue",
                clickable: false,
                id: 1,
            },
            Shortcut {
                label: "Esc back",
                clickable: false,
                id: 2,
            },
        ],
        SetupStep::BrowserSignIn => vec![
            Shortcut {
                label: "o open",
                clickable: false,
                id: 1,
            },
            Shortcut {
                label: "c copy",
                clickable: false,
                id: 3,
            },
            Shortcut {
                label: "Esc cancel",
                clickable: false,
                id: 2,
            },
        ],
        SetupStep::DeviceAuth => vec![
            Shortcut {
                label: "o open",
                clickable: false,
                id: 1,
            },
            Shortcut {
                label: "c copy",
                clickable: false,
                id: 3,
            },
            Shortcut {
                label: "Esc cancel",
                clickable: false,
                id: 2,
            },
        ],
        SetupStep::CodexSignIn => vec![
            Shortcut {
                label: "o open",
                clickable: false,
                id: 1,
            },
            Shortcut {
                label: "c copy",
                clickable: false,
                id: 3,
            },
            Shortcut {
                label: "Esc cancel",
                clickable: false,
                id: 2,
            },
        ],
        SetupStep::ApiKey => vec![
            Shortcut {
                label: "Enter fetch models",
                clickable: false,
                id: 1,
            },
            Shortcut {
                label: "Esc back",
                clickable: false,
                id: 2,
            },
        ],
        SetupStep::PickModel => vec![
            Shortcut {
                label: "Enter save",
                clickable: false,
                id: 1,
            },
            Shortcut {
                label: "Esc back",
                clickable: false,
                id: 2,
            },
        ],
        SetupStep::ProbingEffort => vec![Shortcut {
            label: "Esc back",
            clickable: false,
            id: 1,
        }],
        SetupStep::PickEffort => vec![
            Shortcut {
                label: "Enter set effort",
                clickable: false,
                id: 1,
            },
            Shortcut {
                label: "Esc back",
                clickable: false,
                id: 2,
            },
        ],
        SetupStep::FetchError { .. } => vec![
            Shortcut {
                label: "Enter retry",
                clickable: false,
                id: 1,
            },
            Shortcut {
                label: "Esc back",
                clickable: false,
                id: 2,
            },
        ],
        SetupStep::Fetching | SetupStep::Saving => vec![Shortcut {
            label: "Esc cancel",
            clickable: false,
            id: 2,
        }],
    }
}

fn render_prompt(
    buf: &mut Buffer,
    area: Rect,
    theme: &Theme,
    label: &str,
    hint: &str,
    value: &str,
    show_cursor: bool,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    Line::from(Span::styled(
        label,
        Style::default()
            .fg(theme.text_primary)
            .add_modifier(Modifier::BOLD),
    ))
    .render(Rect::new(area.x, area.y, area.width, 1), buf);
    if area.height > 2 {
        Line::from(Span::styled(hint, Style::default().fg(theme.gray_dim)))
            .render(Rect::new(area.x, area.y + 1, area.width, 1), buf);
    }
    if area.height > 4 {
        let field_y = area.y + 3;
        let shown = if value.is_empty() { " " } else { value };
        let truncated = truncate_to_width(shown, area.width.saturating_sub(1) as usize);
        Line::from(Span::styled(
            format!(" {truncated}"),
            Style::default().fg(theme.text_primary).bg(theme.bg_hover),
        ))
        .render(Rect::new(area.x, field_y, area.width, 1), buf);
        if show_cursor {
            let cursor_x = area
                .x
                .saturating_add(1 + truncated.width() as u16)
                .min(area.x + area.width.saturating_sub(1));
            if let Some(cell) = buf.cell_mut((cursor_x, field_y)) {
                cell.set_style(cell.style().add_modifier(Modifier::REVERSED));
            }
        }
    }
}

fn render_status(buf: &mut Buffer, area: Rect, theme: &Theme, message: &str) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let wrapped = textwrap::wrap(message, area.width as usize);
    for (index, line) in wrapped.into_iter().take(area.height as usize).enumerate() {
        Line::from(Span::styled(
            line.to_string(),
            Style::default().fg(theme.text_primary),
        ))
        .render(Rect::new(area.x, area.y + index as u16, area.width, 1), buf);
    }
}

fn render_provider_list(buf: &mut Buffer, area: Rect, theme: &Theme, state: &SetupModalState) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let filter = if state.filter.text().is_empty() {
        "type to filter providers".to_owned()
    } else {
        format!("/{}", state.filter.text())
    };
    Line::from(Span::styled(filter, Style::default().fg(theme.gray_dim)))
        .render(Rect::new(area.x, area.y, area.width, 1), buf);
    let list_y = area.y.saturating_add(2);
    let list_height = area.height.saturating_sub(2);
    if list_height == 0 {
        return;
    }
    let rows = state.provider_rows();
    if rows.is_empty() {
        Line::from(Span::styled(
            "No providers match that filter",
            Style::default().fg(theme.gray_dim),
        ))
        .render(Rect::new(area.x, list_y, area.width, 1), buf);
        return;
    }
    let selected = state.selected.min(rows.len().saturating_sub(1));
    let start = selected.saturating_sub(list_height as usize / 2);
    for (row, item) in rows
        .iter()
        .skip(start)
        .take(list_height as usize)
        .enumerate()
    {
        let index = start + row;
        let label = match item {
            ProviderRow::Builtin(profile) => format!("{}  {}", profile.name, profile.description),
            ProviderRow::Custom => "Custom / paste a base URL".to_owned(),
        };
        let truncated = truncate_to_width(&label, area.width as usize);
        let style = if index == selected {
            Style::default()
                .fg(theme.fuzzy_accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text_primary)
        };
        Line::from(Span::styled(truncated, style))
            .render(Rect::new(area.x, list_y + row as u16, area.width, 1), buf);
    }
}

const MISTRAL_AUTH_CHOICES: [&str; 2] = [
    "Web auth  ·  console.mistral.ai",
    "Mistral API key  ·  chat.mistral.ai/code/extensions",
];

fn render_mistral_auth_choice(
    buf: &mut Buffer,
    area: Rect,
    theme: &Theme,
    state: &SetupModalState,
) {
    if area.is_empty() {
        return;
    }
    Line::from(Span::styled(
        "Mistral Auth uses the Vibe plan",
        Style::default().fg(theme.gray_dim),
    ))
    .render(Rect::new(area.x, area.y, area.width, 1), buf);
    for (index, label) in MISTRAL_AUTH_CHOICES.iter().enumerate() {
        let row = index as u16 + 2;
        if row >= area.height {
            break;
        }
        let style = if index == state.selected {
            Style::default()
                .fg(theme.fuzzy_accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text_primary)
        };
        let marker = if index == state.selected { "> " } else { "  " };
        Line::from(Span::styled(
            truncate_to_width(&format!("{marker}{label}"), area.width as usize),
            style,
        ))
        .render(Rect::new(area.x, area.y + row, area.width, 1), buf);
    }
}

fn render_format_list(buf: &mut Buffer, area: Rect, theme: &Theme, state: &SetupModalState) {
    if area.is_empty() {
        return;
    }
    Line::from(Span::styled(
        "Choose the API format supported by your provider",
        Style::default().fg(theme.gray_dim),
    ))
    .render(Rect::new(area.x, area.y, area.width, 1), buf);
    for (index, (_, label)) in API_FORMATS.iter().enumerate() {
        let row = index as u16 + 2;
        if row >= area.height {
            break;
        }
        let style = if index == state.selected {
            Style::default()
                .fg(theme.fuzzy_accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text_primary)
        };
        let marker = if index == state.selected { "> " } else { "  " };
        Line::from(Span::styled(
            truncate_to_width(&format!("{marker}{label}"), area.width as usize),
            style,
        ))
        .render(Rect::new(area.x, area.y + row, area.width, 1), buf);
    }
}

fn render_model_list(buf: &mut Buffer, area: Rect, theme: &Theme, state: &SetupModalState) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let filter = if state.filter.text().is_empty() {
        "type to filter models".to_owned()
    } else {
        format!("/{}", state.filter.text())
    };
    let status = if let Some(id) = state.pending_unknown.as_deref() {
        format!("`{id}` is not in the list — Enter again to use it, Esc if that was a mistake")
    } else if state.live_refreshing {
        "Refreshing live models from the provider…".to_owned()
    } else {
        filter
    };
    Line::from(Span::styled(status, Style::default().fg(theme.gray_dim)))
        .render(Rect::new(area.x, area.y, area.width, 1), buf);
    let list_y = area.y.saturating_add(2);
    let list_height = area.height.saturating_sub(2);
    if list_height == 0 {
        return;
    }
    let models = state.filtered_models();
    if models.is_empty() {
        Line::from(Span::styled(
            "No models match that filter",
            Style::default().fg(theme.gray_dim),
        ))
        .render(Rect::new(area.x, list_y, area.width, 1), buf);
        return;
    }
    let selected = state.selected.min(models.len().saturating_sub(1));
    let start = selected.saturating_sub(list_height as usize / 2);
    for (row, model) in models
        .iter()
        .skip(start)
        .take(list_height as usize)
        .enumerate()
    {
        let index = start + row;
        let mut label = if model.name == model.id {
            model.id.clone()
        } else {
            format!("{}  {}", model.id, model.name)
        };
        if model.supports_thinking {
            label.push_str("  · thinking");
        }
        let truncated = truncate_to_width(&label, area.width as usize);
        let style = if index == selected {
            Style::default()
                .fg(theme.fuzzy_accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text_primary)
        };
        Line::from(Span::styled(truncated, style))
            .render(Rect::new(area.x, list_y + row as u16, area.width, 1), buf);
    }
}

fn render_effort_list(buf: &mut Buffer, area: Rect, theme: &Theme, state: &SetupModalState) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let model_name = state
        .pending_model
        .as_ref()
        .map(|m| m.name.as_str())
        .unwrap_or("model");
    Line::from(Span::styled(
        format!("Thinking effort for {model_name}"),
        Style::default().fg(theme.gray_dim),
    ))
    .render(Rect::new(area.x, area.y, area.width, 1), buf);
    let list_y = area.y.saturating_add(2);
    let selected = state
        .selected
        .min(state.effort_levels.len().saturating_sub(1));
    for (index, level) in state.effort_levels.iter().enumerate() {
        let style = if index == selected {
            Style::default()
                .fg(theme.fuzzy_accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text_primary)
        };
        Line::from(Span::styled(level.as_str(), style))
            .render(Rect::new(area.x, list_y + index as u16, area.width, 1), buf);
    }
}

fn truncate_to_width(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let next = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
        if used + next + 1 > width {
            break;
        }
        out.push(ch);
        used += next;
    }
    out.push('…');
    out
}

pub fn chrome_close_requested(state: &mut SetupModalState, key: &KeyEvent) -> bool {
    let config = ModalWindowConfig {
        title: "",
        tabs: None,
        shortcuts: &[],
        sizing: ModalSizing::default(),
        fold_info: None,
    };
    matches!(
        mw::handle_modal_key(&mut state.window, key, &config),
        ModalWindowOutcome::CloseRequested
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventState;

    fn enter() -> KeyEvent {
        KeyEvent {
            code: KeyCode::Enter,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn char_key(ch: char) -> KeyEvent {
        KeyEvent {
            code: KeyCode::Char(ch),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn saved_format_picker(format: SetupWireFormat) -> SetupModalState {
        SetupModalState::format_picker(
            ProviderSetup {
                base_url: "https://api.example.com/v1".to_owned(),
                api_key: "saved-key".to_owned(),
                model_id: "saved-model".to_owned(),
                model_name: "Saved Model".to_owned(),
                provider_id: "custom".to_owned(),
                format,
            },
            Some("high".to_owned()),
        )
    }

    #[test]
    fn format_only_preselects_and_saves_every_format_directly() {
        for (index, (format, _)) in API_FORMATS.iter().enumerate() {
            let mut state = saved_format_picker(*format);
            assert!(matches!(state.step, SetupStep::PickFormat));
            assert_eq!(state.selected, index);
            assert!(state.models.is_empty());
            let SetupOutcome::Save { setup, generation } = handle_setup_key(&mut state, &enter())
            else {
                panic!("format picker must save without fetching or asking for credentials");
            };
            assert_eq!(setup.format, *format);
            assert_eq!(setup.base_url, "https://api.example.com/v1");
            assert_eq!(setup.api_key, "saved-key");
            assert_eq!(setup.model_id, "saved-model");
            assert_eq!(setup.model_name, "Saved Model");
            assert_eq!(setup.provider_id, "custom");
            assert_eq!(state.selected_effort.as_deref(), Some("high"));
            assert!(matches!(state.step, SetupStep::Saving));
            assert_eq!(generation, state.generation);
            assert_ne!(generation, 0);
        }
    }

    #[test]
    fn format_only_navigation_cancel_and_retry_never_enter_setup() {
        let mut state = saved_format_picker(SetupWireFormat::Anthropic);
        assert!(matches!(
            handle_setup_paste(&mut state, "secret"),
            SetupOutcome::Unchanged
        ));
        handle_setup_key(
            &mut state,
            &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        );
        assert_eq!(state.selected, 2);
        let SetupOutcome::Save { setup, generation } = handle_setup_key(&mut state, &enter())
        else {
            panic!()
        };
        assert_eq!(setup.format, SetupWireFormat::Responses);
        assert!(!state.apply_saved(generation, Err("cannot write config".to_owned())));
        assert!(matches!(
            handle_setup_key(&mut state, &enter()),
            SetupOutcome::Changed
        ));
        assert!(matches!(state.step, SetupStep::PickFormat));
        assert_eq!(state.selected, 2);
        handle_setup_key(&mut state, &KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(state.selected, 1);
        assert!(matches!(
            handle_setup_key(&mut state, &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            SetupOutcome::Close
        ));
        assert_eq!(state.selected_effort.as_deref(), Some("high"));
    }

    #[test]
    fn builtin_provider_skips_base_url() {
        let mut state = SetupModalState::new();
        assert!(matches!(state.step, SetupStep::PickProvider));
        assert!(matches!(
            handle_setup_key(&mut state, &enter()),
            SetupOutcome::Changed
        ));
        assert!(matches!(state.step, SetupStep::ApiKey));
        assert_eq!(state.format, SetupWireFormat::Openai);
        assert_eq!(state.provider_id, "supercharge");
        assert_eq!(state.base_url.text(), "https://api.superchargeai.in/v1");
    }

    #[test]
    fn wizard_fetches_after_url_and_key() {
        let mut state = SetupModalState::new();
        state.step = SetupStep::BaseUrl;
        state.provider_id = CUSTOM_PROVIDER_ID.to_owned();
        state.format = SetupWireFormat::Openai;
        state.base_url.set_text("");
        state.api_key.set_text("");
        for ch in "https://api.openai.com/v1".chars() {
            let _ = handle_setup_key(&mut state, &char_key(ch));
        }
        assert!(matches!(
            handle_setup_key(&mut state, &enter()),
            SetupOutcome::Changed
        ));
        assert!(matches!(state.step, SetupStep::PickFormat));
        assert!(matches!(
            handle_setup_key(&mut state, &enter()),
            SetupOutcome::Changed
        ));
        assert!(matches!(state.step, SetupStep::ApiKey));
        for ch in "sk-test".chars() {
            let _ = handle_setup_key(&mut state, &char_key(ch));
        }
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::Fetch {
                base_url,
                api_key,
                format,
                provider_id,
                ..
            } => {
                assert_eq!(base_url, "https://api.openai.com/v1");
                assert_eq!(api_key, "sk-test");
                assert_eq!(format, SetupWireFormat::Openai);
                assert_eq!(provider_id, CUSTOM_PROVIDER_ID);
            }
            other => panic!("expected fetch, got {other:?}"),
        }
    }

    #[test]
    fn each_api_format_is_used_for_fetch_and_save() {
        for (index, (format, _)) in API_FORMATS.iter().enumerate() {
            let mut state = SetupModalState::new();
            state.provider_id = CUSTOM_PROVIDER_ID.to_owned();
            state.base_url.set_text("https://provider.example/v1");
            state.api_key.set_text("test-key");
            state.step = SetupStep::PickFormat;
            state.selected = index;
            handle_setup_key(&mut state, &enter());
            assert_eq!(state.format, *format);
            assert!(matches!(state.step, SetupStep::ApiKey));
            match handle_setup_key(&mut state, &enter()) {
                SetupOutcome::Fetch {
                    format: fetched_format,
                    ..
                } => assert_eq!(fetched_format, *format),
                other => panic!("expected fetch, got {other:?}"),
            }
            state.apply_fetched_models(state.generation, Ok(vec![model("provider-model")]));
            match handle_setup_key(&mut state, &enter()) {
                SetupOutcome::Save { setup, .. } => assert_eq!(setup.format, *format),
                other => panic!("expected save, got {other:?}"),
            }
        }
    }

    #[test]
    fn format_picker_navigation_and_back_preserve_selection() {
        let mut state = SetupModalState::new();
        state.format = SetupWireFormat::Responses;
        pick_format_or_api_key(&mut state);
        assert_eq!(state.selected, 2);
        let mut key = enter();
        key.code = KeyCode::Up;
        handle_setup_key(&mut state, &key);
        assert_eq!(state.selected, 1);
        handle_setup_key(&mut state, &enter());
        assert_eq!(state.format, SetupWireFormat::Anthropic);
        key.code = KeyCode::Esc;
        handle_setup_key(&mut state, &key);
        assert!(matches!(state.step, SetupStep::PickFormat));
        assert_eq!(state.selected, 1);
    }

    #[test]
    fn image_setup_does_not_offer_chat_api_formats() {
        let mut state = SetupModalState::image();
        state.step = SetupStep::BaseUrl;
        state.base_url.set_text("https://provider.example/v1");
        handle_setup_key(&mut state, &enter());
        assert!(matches!(state.step, SetupStep::ApiKey));
    }

    #[test]
    fn format_list_renders_all_protocols() {
        let state = SetupModalState::new();
        let area = Rect::new(0, 0, 72, 10);
        let mut buffer = Buffer::empty(area);
        render_format_list(&mut buffer, area, &Theme::current(), &state);
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        for label in ["Chat Completions", "Messages", "Responses"] {
            assert!(text.contains(label), "missing {label}");
        }
    }

    fn model(id: &str) -> ProviderModel {
        ProviderModel {
            id: id.to_owned(),
            name: id.to_owned(),
            context_window: None,
            supports_thinking: false,
        }
    }

    #[test]
    fn live_fetch_uses_saved_endpoint_and_keeps_seeded_catalog() {
        let mut state = SetupModalState::new();
        state.picker_only = true;
        state.base_url.set_text("https://provider.example/v1");
        state.api_key.set_text("saved-key");
        state.models = vec![model("old-model")];
        let outcome = state.begin_live_fetch().expect("valid provider");
        assert!(matches!(state.step, SetupStep::PickModel));
        assert_eq!(state.models.len(), 1);
        assert!(state.live_refreshing);
        match outcome {
            SetupOutcome::Fetch {
                base_url, api_key, ..
            } => {
                assert_eq!(base_url, "https://provider.example/v1");
                assert_eq!(api_key, "saved-key");
            }
            other => panic!("expected fetch, got {other:?}"),
        }
    }

    #[test]
    fn live_fetch_without_seed_shows_fetching() {
        let mut state = SetupModalState::new();
        state.picker_only = true;
        state.base_url.set_text("https://provider.example/v1");
        state.api_key.set_text("saved-key");
        let outcome = state.begin_live_fetch().expect("valid provider");
        assert!(matches!(state.step, SetupStep::Fetching));
        assert!(state.models.is_empty());
        assert!(matches!(outcome, SetupOutcome::Fetch { .. }));
    }

    fn saved_provider_a() -> SetupModalState {
        let mut state = SetupModalState::new();
        state.provider_id = CUSTOM_PROVIDER_ID.to_owned();
        state.format = SetupWireFormat::Openai;
        state.base_url.set_text("https://provider-a.example/v1");
        state.api_key.set_text("key-a");
        state.api_key_owner = Some("https://provider-a.example/v1".to_owned());
        state.api_key_prefilled = true;
        state.step = SetupStep::PickProvider;
        state.selected = 0;
        state
    }

    #[test]
    fn switching_provider_drops_previous_key_and_saves_new_credentials() {
        let mut state = saved_provider_a();
        let rows = state.provider_rows();
        let (index, profile) = rows
            .iter()
            .enumerate()
            .find_map(|(i, row)| match row {
                ProviderRow::Builtin(p)
                    if p.id != "nous"
                        && normalize_provider_base_url(p.base_url).ok().as_deref()
                            != Some("https://provider-a.example/v1") =>
                {
                    Some((i, *p))
                }
                _ => None,
            })
            .expect("a built-in provider other than A");
        state.selected = index;
        handle_setup_key(&mut state, &enter());
        assert!(matches!(state.step, SetupStep::PickFormat));
        handle_setup_key(&mut state, &enter());
        assert!(matches!(state.step, SetupStep::ApiKey));
        assert_eq!(state.api_key.text(), "", "provider A's key must not carry over to B");
        for ch in "key-b".chars() {
            handle_setup_key(&mut state, &char_key(ch));
        }
        let expected_base = normalize_provider_base_url(profile.base_url).unwrap();
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::Fetch {
                base_url, api_key, ..
            } => {
                assert_eq!(base_url, expected_base);
                assert_eq!(api_key, "key-b");
            }
            other => panic!("expected fetch, got {other:?}"),
        }
        state.apply_fetched_models(state.generation, Ok(vec![model("model-b")]));
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::Save { setup, .. } => {
                assert_eq!(setup.api_key, "key-b");
                assert_eq!(setup.base_url, expected_base);
                assert_eq!(setup.model_id, "model-b");
                assert_eq!(setup.provider_id, profile.id);
            }
            SetupOutcome::Changed if matches!(state.step, SetupStep::PickEffort) => {}
            other => panic!("expected save, got {other:?}"),
        }
    }

    #[test]
    fn switching_to_custom_url_drops_previous_key() {
        let mut state = saved_provider_a();
        state.base_url.set_text("https://provider-b.example/v1");
        state.step = SetupStep::BaseUrl;
        handle_setup_key(&mut state, &enter());
        handle_setup_key(&mut state, &enter());
        assert!(matches!(state.step, SetupStep::ApiKey));
        assert_eq!(state.api_key.text(), "");
    }

    #[test]
    fn same_provider_keeps_saved_key_but_paste_replaces_it() {
        let mut state = saved_provider_a();
        state.step = SetupStep::BaseUrl;
        handle_setup_key(&mut state, &enter());
        handle_setup_key(&mut state, &enter());
        assert!(matches!(state.step, SetupStep::ApiKey));
        assert_eq!(state.api_key.text(), "key-a");
        handle_setup_paste(&mut state, "key-a2");
        assert_eq!(state.api_key.text(), "key-a2", "paste must replace, not append");
        handle_setup_paste(&mut state, "x");
        assert_eq!(state.api_key.text(), "key-a2x", "later edits append normally");
    }

    #[test]
    fn rerunning_custom_setup_replaces_saved_key_when_typing() {
        let mut state = saved_provider_a();
        state.step = SetupStep::BaseUrl;
        handle_setup_key(&mut state, &enter());
        handle_setup_key(&mut state, &enter());
        assert!(matches!(state.step, SetupStep::ApiKey));
        for ch in "key-new".chars() {
            handle_setup_key(&mut state, &char_key(ch));
        }
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::Fetch { api_key, .. } => assert_eq!(api_key, "key-new"),
            other => panic!("expected fetch, got {other:?}"),
        }
    }

    #[test]
    fn live_picker_persists_new_model_before_switching() {
        let mut state = SetupModalState::new();
        state.picker_only = true;
        state.base_url.set_text("https://provider.example/v1");
        state.api_key.set_text("saved-key");
        state.apply_fetched_models(state.generation, Ok(vec![model("new-live-model")]));
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::Save { setup, .. } => {
                assert_eq!(setup.model_id, "new-live-model");
                assert_eq!(setup.base_url, "https://provider.example/v1");
                assert_eq!(setup.api_key, "saved-key");
            }
            other => panic!("expected save before reload/switch, got {other:?}"),
        }
    }

    #[test]
    fn live_picker_preserves_effort_while_saving_model() {
        let mut state = SetupModalState::new();
        state.picker_only = true;
        state.base_url.set_text("https://provider.example/v1");
        let mut thinking_model = model("reasoning-model");
        thinking_model.supports_thinking = true;
        state.apply_fetched_models(state.generation, Ok(vec![thinking_model]));
        assert!(matches!(
            handle_setup_key(&mut state, &enter()),
            SetupOutcome::Changed
        ));
        assert!(matches!(state.step, SetupStep::PickEffort));
        assert!(matches!(
            handle_setup_key(&mut state, &enter()),
            SetupOutcome::Save { .. }
        ));
        assert_eq!(state.selected_effort.as_deref(), Some("high"));
    }

    #[test]
    fn effort_only_picker_still_switches_without_saving_provider() {
        let mut state = SetupModalState::effort_picker(model("current"), vec!["low".to_owned()]);
        assert!(matches!(
            handle_setup_key(&mut state, &enter()),
            SetupOutcome::SwitchSession { effort: Some(effort), .. } if effort == "low"
        ));
    }

    #[test]
    fn live_models_replace_cached_models() {
        let mut state = SetupModalState::new();
        state.models = vec![model("old-model")];
        state.apply_fetched_models(state.generation, Ok(vec![model("live-model")]));
        assert!(matches!(state.step, SetupStep::PickModel));
        assert_eq!(state.models.len(), 1);
        assert_eq!(state.models[0].id, "live-model");
    }

    #[test]
    fn empty_live_models_do_not_insert_builtin_default() {
        let mut state = SetupModalState::new();
        state.provider_id = "openai".to_owned();
        state.apply_fetched_models(state.generation, Ok(vec![]));
        assert!(matches!(state.step, SetupStep::FetchError { .. }));
        assert!(state.models.is_empty());
    }

    #[test]
    fn reopened_picker_rejects_previous_fetch() {
        let mut first = SetupModalState::new();
        first.base_url.set_text("https://provider.example/v1");
        first.begin_live_fetch().unwrap();
        let mut reopened = SetupModalState::new();
        reopened.base_url.set_text("https://provider.example/v1");
        reopened.begin_live_fetch().unwrap();
        assert_ne!(first.generation, reopened.generation);
        reopened.apply_fetched_models(first.generation, Ok(vec![model("stale")]));
        assert!(reopened.models.is_empty());
        assert!(matches!(reopened.step, SetupStep::Fetching));
    }

    #[test]
    fn failed_live_fetch_is_visible() {
        let mut state = SetupModalState::new();
        state.apply_fetched_models(state.generation, Err("HTTP 401".to_owned()));
        assert!(
            matches!(state.step, SetupStep::FetchError { ref message } if message == "HTTP 401")
        );
    }


    #[test]
    fn picker_only_does_not_keep_old_models_when_live_fetch_fails() {
        let mut state = SetupModalState::new();
        state.picker_only = true;
        state.models = vec![model("seeded")];
        state.step = SetupStep::PickModel;
        state.live_refreshing = true;
        state.apply_fetched_models(state.generation, Err("HTTP 401".to_owned()));
        assert!(
            matches!(state.step, SetupStep::FetchError { ref message } if message == "HTTP 401")
        );
        assert!(state.models.is_empty());
        assert!(!state.live_refreshing);
    }

    #[test]
    fn unknown_typed_id_requires_second_enter_then_saves() {
        let mut state = SetupModalState::new();
        state.picker_only = true;
        state.format = SetupWireFormat::Openai;
        state.base_url.set_text("https://provider.example/v1");
        state.api_key.set_text("saved-key");
        state.models = vec![model("listed-model")];
        state.step = SetupStep::PickModel;
        state.filter.set_text("brand-new-model");
        assert!(matches!(
            handle_setup_key(&mut state, &enter()),
            SetupOutcome::Changed
        ));
        assert_eq!(state.pending_unknown.as_deref(), Some("brand-new-model"));
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::Save { setup, .. } => {
                assert_eq!(setup.model_id, "brand-new-model");
                assert_eq!(setup.model_name, "brand-new-model");
                assert_eq!(setup.base_url, "https://provider.example/v1");
            }
            other => panic!("expected save on second Enter, got {other:?}"),
        }
        assert!(state.pending_unknown.is_none());
    }

    #[test]
    fn unknown_confirm_escapes_without_saving() {
        let mut state = SetupModalState::new();
        state.picker_only = true;
        state.models = vec![model("listed-model")];
        state.step = SetupStep::PickModel;
        state.filter.set_text("typo-model");
        handle_setup_key(&mut state, &enter());
        assert!(state.pending_unknown.is_some());
        assert!(matches!(
            handle_setup_key(&mut state, &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            SetupOutcome::Changed
        ));
        assert!(state.pending_unknown.is_none());
        assert!(matches!(state.step, SetupStep::PickModel));
    }

    #[test]
    fn exact_listed_id_skips_confirm() {
        let mut state = SetupModalState::new();
        state.picker_only = true;
        state.base_url.set_text("https://provider.example/v1");
        state.api_key.set_text("k");
        state.models_from_api = true;
        state.models = vec![model("listed-model")];
        state.step = SetupStep::PickModel;
        state.filter.set_text("listed-model");
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::Save { setup, .. } => assert_eq!(setup.model_id, "listed-model"),
            other => panic!("expected immediate save, got {other:?}"),
        }
        assert!(state.pending_unknown.is_none());
    }

    #[test]
    fn filter_search_enter_accepts_highlighted_row_not_raw_query() {
        let mut state = SetupModalState::new();
        state.picker_only = true;
        state.models = vec![model("claude-sonnet-4"), model("grok-3")];
        state.step = SetupStep::PickModel;
        state.filter.set_text("sonnet");
        // Searching must not turn the query into a custom model id.
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::SwitchSession { model_id, .. } => {
                assert_eq!(model_id, "claude-sonnet-4");
            }
            other => panic!("expected highlighted-row switch, got {other:?}"),
        }
        assert!(state.pending_unknown.is_none());
    }

    #[test]
    fn typed_unknown_row_still_confirms_raw_id_with_two_enters() {
        let mut state = SetupModalState::new();
        state.picker_only = true;
        state.models = vec![model("o3-mini")];
        state.step = SetupStep::PickModel;
        state.filter.set_text("o3");
        // Arrow past the match to the synthetic "not in the list" row first.
        handle_setup_key(
            &mut state,
            &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        );
        assert!(matches!(
            handle_setup_key(&mut state, &enter()),
            SetupOutcome::Changed
        ));
        assert_eq!(state.pending_unknown.as_deref(), Some("o3"));
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::Save { setup, .. } => assert_eq!(setup.model_id, "o3"),
            other => panic!("expected save on second Enter, got {other:?}"),
        }
    }

    #[test]
    fn pick_model_saves_selected_id() {
        let mut state = SetupModalState::new();
        // Do not inherit the developer's saved API format in this fixture.
        state.format = SetupWireFormat::Openai;
        state.base_url.set_text("https://api.openai.com/v1");
        state.api_key.set_text("sk-test");
        state.apply_fetched_models(
            0,
            Ok(vec![
                ProviderModel {
                    id: "gpt-4o".to_owned(),
                    name: "GPT-4o".to_owned(),
                    context_window: None,
                    supports_thinking: false,
                },
                ProviderModel {
                    id: "o3-mini".to_owned(),
                    name: "o3-mini".to_owned(),
                    context_window: None,
                    supports_thinking: true,
                },
            ]),
        );
        assert!(matches!(state.step, SetupStep::PickModel));
        let _ = handle_setup_key(
            &mut state,
            &KeyEvent {
                code: KeyCode::Down,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            },
        );
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::ProbeEffort(request) => {
                assert_eq!(request.model_id, "o3-mini");
                assert_eq!(request.base_url, "https://api.openai.com/v1");
            }
            other => panic!("expected effort probe, got {other:?}"),
        }
        apply_effort_probe(
            &mut state,
            "o3-mini",
            Some(vec!["high".into(), "low".into()]),
        );
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::Save { setup, .. } => {
                assert_eq!(setup.model_id, "o3-mini");
                assert_eq!(setup.base_url, "https://api.openai.com/v1");
                assert_eq!(setup.format, SetupWireFormat::Openai);
                assert_eq!(state.selected_effort.as_deref(), Some("high"));
            }
            other => panic!("expected save, got {other:?}"),
        }
    }

    fn select_provider(state: &mut SetupModalState, id: &str) {
        let index = state
            .provider_rows()
            .iter()
            .position(|row| matches!(row, ProviderRow::Builtin(p) if p.id == id))
            .expect(id);
        state.selected = index;
        handle_setup_key(state, &enter());
    }

    #[test]
    fn mistral_offers_browser_sign_in_and_keeps_paste_fallback() {
        let mut state = SetupModalState::new();
        let names: Vec<_> = state
            .provider_rows()
            .iter()
            .filter_map(|row| match row {
                ProviderRow::Builtin(profile) => Some(profile.name),
                _ => None,
            })
            .collect();
        assert!(names.contains(&"Mistral Auth"));
        assert!(names.contains(&"Mistral API Key"));
        assert!(!names.contains(&"Mistral CLI"));
        select_provider(&mut state, "mistral");
        assert_eq!(state.provider_id, "mistral");
        assert!(matches!(state.step, SetupStep::ApiKey));
        assert_eq!(
            state.browser_sign_in_url,
            "https://chat.mistral.ai/code/extensions?focus=key"
        );
        for ch in "pasted-key".chars() {
            handle_setup_key(&mut state, &char_key(ch));
        }
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::Fetch { api_key, provider_id, .. } => {
                assert_eq!(api_key, "pasted-key");
                assert_eq!(provider_id, "mistral");
            }
            other => panic!("expected fetch, got {other:?}"),
        }
    }

    #[test]
    fn mistral_browser_choice_starts_sign_in_without_a_pasted_key() {
        let mut state = SetupModalState::new();
        select_provider(&mut state, "mistral-auth");
        assert_eq!(state.provider_id, "mistral-auth");
        assert!(matches!(state.step, SetupStep::MistralAuthChoice));
        assert!(state.api_key.text().is_empty());
        handle_setup_key(&mut state, &enter());
        assert!(matches!(state.step, SetupStep::BrowserSignIn));
        handle_setup_key(
            &mut state,
            &KeyEvent {
                code: KeyCode::Esc,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            },
        );
        assert!(matches!(state.step, SetupStep::PickProvider));
        select_provider(&mut state, "mistral-auth");
        handle_setup_key(
            &mut state,
            &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        );
        match handle_setup_key(&mut state, &enter()) {
            SetupOutcome::OpenMistralSignInUrl => {}
            other => panic!("expected the Vibe key page, got {other:?}"),
        }
        assert!(matches!(state.step, SetupStep::ApiKey));
        assert_eq!(
            state.browser_sign_in_url,
            "https://chat.mistral.ai/code/extensions?focus=key"
        );
        assert_eq!(state.provider_id, "mistral-auth");
        handle_setup_key(
            &mut state,
            &KeyEvent {
                code: KeyCode::Esc,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            },
        );
        assert!(matches!(state.step, SetupStep::MistralAuthChoice));
    }

    #[test]
    fn setup_rows_include_opencode_go_and_zen_without_renaming_zenllm() {
        let state = SetupModalState::new();
        let names: Vec<_> = state
            .provider_rows()
            .iter()
            .filter_map(|row| match row {
                ProviderRow::Builtin(profile) => Some((profile.id, profile.name)),
                _ => None,
            })
            .collect();
        assert!(names.contains(&("opencode-go", "OpenCode Go")));
        assert!(names.contains(&("opencode-zen", "OpenCode Zen")));
        assert!(names.contains(&("zenllm", "ZenLLM")));
        assert!(names.contains(&("mistral", "Mistral API Key")));
        assert!(names.contains(&("mistral-auth", "Mistral Auth")));
        assert_eq!(
            names
                .iter()
                .filter(|(id, _)| *id == "opencode-go" || *id == "opencode-zen")
                .count(),
            2
        );
    }
}
