//! `/search_setup` wizard: Exa and Linkup keys plus the domain policy.
//!
//! Saved keys are never shown back; a blank field keeps the saved key, and turning a provider
//! off in the first step clears it.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use supercharge_shell::agent::search_setup::{WebSearchSetup, load_existing_web_search_setup};

use crate::input::line_editor::{LineEditOutcome, LineEditor};
use crate::theme::Theme;
use crate::views::modal_window::{
    self as mw, ModalSizing, ModalWindowConfig, ModalWindowOutcome, ModalWindowState, Shortcut,
};

pub const MODAL_TITLE: &str = "Web search setup";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchSetupStep {
    PickProviders,
    ExaKey,
    LinkupKey,
    PickDomainPolicy,
    Domains,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainPolicy {
    None,
    Allow,
    Block,
}

const POLICY_ROWS: [(DomainPolicy, &str, &str); 3] = [
    (DomainPolicy::None, "No domain filter", "search anywhere"),
    (
        DomainPolicy::Allow,
        "Allowlist",
        "only these domains are searched",
    ),
    (
        DomainPolicy::Block,
        "Blocklist",
        "these domains are never searched",
    ),
];

#[derive(Debug)]
pub struct SearchSetupState {
    pub window: ModalWindowState,
    pub step: SearchSetupStep,
    pub exa_enabled: bool,
    pub linkup_enabled: bool,
    /// Keys already on disk, kept unless the field is replaced.
    exa_saved: Option<String>,
    linkup_saved: Option<String>,
    pub exa_key: LineEditor,
    pub linkup_key: LineEditor,
    pub policy: DomainPolicy,
    pub domains: LineEditor,
    pub selected: usize,
    /// Enter on the first step with nothing configured still saves a cleared setup.
    pub error: Option<String>,
}

impl SearchSetupState {
    pub fn from_saved() -> Self {
        Self::from_setup(load_existing_web_search_setup())
    }

    /// State for an already-read setup; split from [`Self::from_saved`] so tests stay
    /// independent of the developer's real config.
    pub fn from_setup(saved: WebSearchSetup) -> Self {
        let policy = if saved.allowed_domains.is_some() {
            DomainPolicy::Allow
        } else if saved.excluded_domains.is_some() {
            DomainPolicy::Block
        } else {
            DomainPolicy::None
        };
        let mut domains = LineEditor::default();
        let listed = saved
            .allowed_domains
            .clone()
            .or_else(|| saved.excluded_domains.clone())
            .unwrap_or_default();
        domains.set_text(listed.join(", "));
        Self {
            window: ModalWindowState::default(),
            step: SearchSetupStep::PickProviders,
            exa_enabled: saved.exa_api_key.is_some(),
            linkup_enabled: saved.linkup_api_key.is_some(),
            exa_saved: saved.exa_api_key,
            linkup_saved: saved.linkup_api_key,
            exa_key: LineEditor::default(),
            linkup_key: LineEditor::default(),
            policy,
            domains,
            selected: 0,
            error: None,
        }
    }

    fn has_any_saved_key(&self) -> bool {
        self.exa_saved.is_some() || self.linkup_saved.is_some()
    }

    fn masked(key: &Option<String>) -> String {
        match key {
            Some(key) => {
                let tail: String = key
                    .chars()
                    .rev()
                    .take(4)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                format!("••••{tail} saved")
            }
            None => "not set".to_owned(),
        }
    }

    /// The setup described by the current form state.
    fn to_setup(&self) -> WebSearchSetup {
        let key = |enabled: bool, typed: &LineEditor, saved: &Option<String>| {
            if !enabled {
                return None;
            }
            let typed = typed.text().trim();
            if !typed.is_empty() {
                Some(typed.to_owned())
            } else {
                saved.clone()
            }
        };
        let listed = supercharge_shell::agent::search_setup::parse_domains(self.domains.text());
        WebSearchSetup {
            exa_api_key: key(self.exa_enabled, &self.exa_key, &self.exa_saved),
            linkup_api_key: key(self.linkup_enabled, &self.linkup_key, &self.linkup_saved),
            allowed_domains: (self.policy == DomainPolicy::Allow).then_some(listed.clone()),
            excluded_domains: (self.policy == DomainPolicy::Block).then_some(listed),
        }
    }

    fn next_step(&mut self) {
        self.error = None;
        self.selected = 0;
        self.step = match self.step {
            SearchSetupStep::PickProviders if self.exa_enabled => SearchSetupStep::ExaKey,
            SearchSetupStep::PickProviders if self.linkup_enabled => SearchSetupStep::LinkupKey,
            SearchSetupStep::PickProviders => SearchSetupStep::PickDomainPolicy,
            SearchSetupStep::ExaKey if self.linkup_enabled => SearchSetupStep::LinkupKey,
            SearchSetupStep::ExaKey | SearchSetupStep::LinkupKey => {
                SearchSetupStep::PickDomainPolicy
            }
            SearchSetupStep::PickDomainPolicy | SearchSetupStep::Domains => {
                SearchSetupStep::Domains
            }
        };
    }

    fn back_step(&mut self) -> bool {
        self.error = None;
        self.selected = 0;
        self.step = match self.step {
            SearchSetupStep::PickProviders => return false,
            SearchSetupStep::ExaKey => SearchSetupStep::PickProviders,
            SearchSetupStep::LinkupKey if self.exa_enabled => SearchSetupStep::ExaKey,
            SearchSetupStep::LinkupKey => SearchSetupStep::PickProviders,
            SearchSetupStep::PickDomainPolicy if self.linkup_enabled => SearchSetupStep::LinkupKey,
            SearchSetupStep::PickDomainPolicy if self.exa_enabled => SearchSetupStep::ExaKey,
            SearchSetupStep::PickDomainPolicy => SearchSetupStep::PickProviders,
            SearchSetupStep::Domains => SearchSetupStep::PickDomainPolicy,
        };
        true
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SearchSetupOutcome {
    Changed,
    Unchanged,
    Close,
    Save { setup: WebSearchSetup },
}

pub fn handle_search_setup_key(state: &mut SearchSetupState, key: &KeyEvent) -> SearchSetupOutcome {
    if key.kind == KeyEventKind::Release {
        return SearchSetupOutcome::Unchanged;
    }
    match state.step {
        SearchSetupStep::PickProviders => handle_pick_providers(state, key),
        SearchSetupStep::PickDomainPolicy => handle_pick_policy(state, key),
        SearchSetupStep::ExaKey => handle_key_step(state, key, SearchSetupStep::ExaKey),
        SearchSetupStep::LinkupKey => handle_key_step(state, key, SearchSetupStep::LinkupKey),
        SearchSetupStep::Domains => handle_domains(state, key),
    }
}

pub fn handle_search_setup_paste(state: &mut SearchSetupState, text: &str) -> SearchSetupOutcome {
    let editor = match state.step {
        SearchSetupStep::ExaKey => &mut state.exa_key,
        SearchSetupStep::LinkupKey => &mut state.linkup_key,
        SearchSetupStep::Domains => &mut state.domains,
        SearchSetupStep::PickProviders | SearchSetupStep::PickDomainPolicy => {
            return SearchSetupOutcome::Unchanged;
        }
    };
    match editor.insert_paste(text) {
        LineEditOutcome::Unhandled => SearchSetupOutcome::Unchanged,
        _ => SearchSetupOutcome::Changed,
    }
}

fn handle_pick_providers(state: &mut SearchSetupState, key: &KeyEvent) -> SearchSetupOutcome {
    match key.code {
        KeyCode::Esc => SearchSetupOutcome::Close,
        KeyCode::Up => {
            state.selected = state.selected.saturating_sub(1);
            SearchSetupOutcome::Changed
        }
        KeyCode::Down => {
            state.selected = (state.selected + 1).min(1);
            SearchSetupOutcome::Changed
        }
        KeyCode::Char(' ') => {
            if state.selected == 0 {
                state.exa_enabled = !state.exa_enabled;
            } else {
                state.linkup_enabled = !state.linkup_enabled;
            }
            SearchSetupOutcome::Changed
        }
        KeyCode::Enter => {
            if !state.exa_enabled && !state.linkup_enabled && !state.has_any_saved_key() {
                state.error = Some(
                    "Select at least one provider, or Esc to leave search on the model backend."
                        .to_owned(),
                );
                return SearchSetupOutcome::Changed;
            }
            state.next_step();
            SearchSetupOutcome::Changed
        }
        _ => SearchSetupOutcome::Unchanged,
    }
}

fn handle_pick_policy(state: &mut SearchSetupState, key: &KeyEvent) -> SearchSetupOutcome {
    match key.code {
        KeyCode::Esc => {
            state.back_step();
            SearchSetupOutcome::Changed
        }
        KeyCode::Up => {
            state.selected = state.selected.saturating_sub(1);
            SearchSetupOutcome::Changed
        }
        KeyCode::Down => {
            state.selected = (state.selected + 1).min(POLICY_ROWS.len() - 1);
            SearchSetupOutcome::Changed
        }
        KeyCode::Enter => {
            state.policy = POLICY_ROWS
                .get(state.selected.min(POLICY_ROWS.len() - 1))
                .map(|(policy, _, _)| *policy)
                .unwrap_or(DomainPolicy::None);
            match state.policy {
                DomainPolicy::None => {
                    state.domains.reset();
                    return SearchSetupOutcome::Save {
                        setup: state.to_setup(),
                    };
                }
                DomainPolicy::Allow | DomainPolicy::Block => {
                    state.step = SearchSetupStep::Domains;
                }
            }
            SearchSetupOutcome::Changed
        }
        _ => SearchSetupOutcome::Unchanged,
    }
}

fn handle_key_step(
    state: &mut SearchSetupState,
    key: &KeyEvent,
    step: SearchSetupStep,
) -> SearchSetupOutcome {
    match key.code {
        KeyCode::Esc => {
            state.back_step();
            return SearchSetupOutcome::Changed;
        }
        KeyCode::Enter => {
            state.next_step();
            return SearchSetupOutcome::Changed;
        }
        _ => {}
    }
    let editor = if step == SearchSetupStep::ExaKey {
        &mut state.exa_key
    } else {
        &mut state.linkup_key
    };
    match editor.handle_key(key) {
        LineEditOutcome::Unhandled => SearchSetupOutcome::Unchanged,
        _ => SearchSetupOutcome::Changed,
    }
}

fn handle_domains(state: &mut SearchSetupState, key: &KeyEvent) -> SearchSetupOutcome {
    match key.code {
        KeyCode::Esc => {
            state.back_step();
            return SearchSetupOutcome::Changed;
        }
        KeyCode::Enter => {
            let listed =
                supercharge_shell::agent::search_setup::parse_domains(state.domains.text());
            if listed.is_empty() {
                state.error = Some("Enter at least one domain, or Esc to choose no filter.".into());
                return SearchSetupOutcome::Changed;
            }
            return SearchSetupOutcome::Save {
                setup: state.to_setup(),
            };
        }
        _ => {}
    }
    match state.domains.handle_key(key) {
        LineEditOutcome::Unhandled => SearchSetupOutcome::Unchanged,
        _ => SearchSetupOutcome::Changed,
    }
}

pub fn render_search_setup_modal(buf: &mut Buffer, area: Rect, state: &mut SearchSetupState) {
    let theme = Theme::current();
    let shortcuts = shortcuts_for(&state.step);
    let title = match state.step {
        SearchSetupStep::PickProviders => format!("{MODAL_TITLE}  ·  providers"),
        SearchSetupStep::ExaKey => format!("{MODAL_TITLE}  ·  Exa key"),
        SearchSetupStep::LinkupKey => format!("{MODAL_TITLE}  ·  Linkup key"),
        SearchSetupStep::PickDomainPolicy => format!("{MODAL_TITLE}  ·  domain policy"),
        SearchSetupStep::Domains => format!("{MODAL_TITLE}  ·  domains"),
    };
    let config = ModalWindowConfig {
        title: title.as_str(),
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
    match state.step {
        SearchSetupStep::PickProviders => {
            render_rows(
                buf,
                inner,
                &theme,
                state.selected,
                &[
                    (
                        state.exa_enabled,
                        "Exa",
                        "primary search provider; also fetches full page text",
                    ),
                    (
                        state.linkup_enabled,
                        "Linkup",
                        "fallback when Exa is unset or fails",
                    ),
                ],
                state.error.as_deref(),
                "Space toggles · Enter continues",
            );
        }
        SearchSetupStep::PickDomainPolicy => {
            let rows: Vec<(bool, &str, &str)> = POLICY_ROWS
                .iter()
                .map(|(policy, label, hint)| (*policy == state.policy, *label, *hint))
                .collect();
            render_rows(
                buf,
                inner,
                &theme,
                state.selected,
                &rows,
                state.error.as_deref(),
                "Enter selects",
            );
        }
        SearchSetupStep::ExaKey => render_key_step(
            buf,
            inner,
            &theme,
            "Paste the Exa API key from dashboard.exa.ai",
            &SearchSetupState::masked(&state.exa_saved),
            state.exa_key.text(),
        ),
        SearchSetupStep::LinkupKey => render_key_step(
            buf,
            inner,
            &theme,
            "Paste the Linkup API key from app.linkup.so",
            &SearchSetupState::masked(&state.linkup_saved),
            state.linkup_key.text(),
        ),
        SearchSetupStep::Domains => {
            let verb = if state.policy == DomainPolicy::Block {
                "never search"
            } else {
                "only search"
            };
            render_key_step(
                buf,
                inner,
                &theme,
                &format!("Comma-separated domains to {verb} (up to 5)"),
                "Blank leaves the filter off",
                state.domains.text(),
            );
            if let Some(error) = &state.error {
                render_line(
                    buf,
                    inner,
                    5,
                    error,
                    Style::default().fg(theme.accent_error),
                );
            }
        }
    }
}

fn shortcuts_for(step: &SearchSetupStep) -> Vec<Shortcut<'static>> {
    let (primary, secondary) = match step {
        SearchSetupStep::PickProviders => ("Enter continue", "Esc close"),
        SearchSetupStep::ExaKey | SearchSetupStep::LinkupKey => ("Enter continue", "Esc back"),
        SearchSetupStep::PickDomainPolicy => ("Enter select", "Esc back"),
        SearchSetupStep::Domains => ("Enter save", "Esc back"),
    };
    vec![
        Shortcut {
            label: primary,
            clickable: false,
            id: 1,
        },
        Shortcut {
            label: secondary,
            clickable: false,
            id: 2,
        },
    ]
}

fn render_rows(
    buf: &mut Buffer,
    area: Rect,
    theme: &Theme,
    selected: usize,
    rows: &[(bool, &str, &str)],
    error: Option<&str>,
    hint: &str,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    for (index, (checked, label, description)) in rows.iter().enumerate() {
        let y = area.y + index as u16;
        if y >= area.y + area.height {
            return;
        }
        let marker = if *checked { "[x] " } else { "[ ] " };
        let style = if index == selected {
            Style::default()
                .fg(theme.fuzzy_accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text_primary)
        };
        let text = truncate_to_width(
            &format!("{marker}{label}  {description}"),
            area.width as usize,
        );
        Line::from(Span::styled(text, style)).render(Rect::new(area.x, y, area.width, 1), buf);
    }
    let footer_y = area.y + rows.len() as u16 + 1;
    if let Some(error) = error {
        render_line(
            buf,
            area,
            rows.len() as u16 + 1,
            error,
            Style::default().fg(theme.accent_error),
        );
        render_line(
            buf,
            area,
            rows.len() as u16 + 2,
            hint,
            Style::default().fg(theme.gray_dim),
        );
    } else if footer_y < area.y + area.height {
        render_line(
            buf,
            area,
            rows.len() as u16 + 1,
            hint,
            Style::default().fg(theme.gray_dim),
        );
    }
}

fn render_key_step(
    buf: &mut Buffer,
    area: Rect,
    theme: &Theme,
    label: &str,
    hint: &str,
    value: &str,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    render_line(
        buf,
        area,
        0,
        label,
        Style::default()
            .fg(theme.text_primary)
            .add_modifier(Modifier::BOLD),
    );
    render_line(buf, area, 1, hint, Style::default().fg(theme.gray_dim));
    if area.height <= 3 {
        return;
    }
    let field_y = area.y + 3;
    let shown = if value.is_empty() { " " } else { value };
    let truncated = truncate_to_width(shown, area.width.saturating_sub(1) as usize);
    Line::from(Span::styled(
        format!(" {truncated}"),
        Style::default().fg(theme.text_primary).bg(theme.bg_hover),
    ))
    .render(Rect::new(area.x, field_y, area.width, 1), buf);
    let cursor_x = area
        .x
        .saturating_add(1 + truncated.width() as u16)
        .min(area.x + area.width.saturating_sub(1));
    if let Some(cell) = buf.cell_mut((cursor_x, field_y)) {
        cell.set_style(cell.style().add_modifier(Modifier::REVERSED));
    }
}

fn render_line(buf: &mut Buffer, area: Rect, offset: u16, text: &str, style: Style) {
    let y = area.y + offset;
    if y >= area.y + area.height || area.width == 0 {
        return;
    }
    Line::from(Span::styled(
        truncate_to_width(text, area.width as usize),
        style,
    ))
    .render(Rect::new(area.x, y, area.width, 1), buf);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn fresh() -> SearchSetupState {
        SearchSetupState::from_setup(WebSearchSetup {
            exa_api_key: None,
            linkup_api_key: None,
            allowed_domains: None,
            excluded_domains: None,
        })
    }

    #[test]
    fn walking_the_wizard_writes_exa_key_and_allowlist() {
        let mut state = fresh();
        assert_eq!(state.step, SearchSetupStep::PickProviders);
        // Enable Exa.
        handle_search_setup_key(&mut state, &press(KeyCode::Char(' ')));
        assert!(state.exa_enabled);
        assert_eq!(
            handle_search_setup_key(&mut state, &press(KeyCode::Enter)),
            SearchSetupOutcome::Changed
        );
        assert_eq!(state.step, SearchSetupStep::ExaKey);
        for ch in "exa-key".chars() {
            handle_search_setup_key(&mut state, &press(KeyCode::Char(ch)));
        }
        assert_eq!(state.exa_key.text(), "exa-key");
        handle_search_setup_key(&mut state, &press(KeyCode::Enter));
        assert_eq!(state.step, SearchSetupStep::PickDomainPolicy);
        // Allowlist is the second row.
        handle_search_setup_key(&mut state, &press(KeyCode::Down));
        handle_search_setup_key(&mut state, &press(KeyCode::Enter));
        assert_eq!(state.step, SearchSetupStep::Domains);
        state.domains.set_text("docs.rs, arxiv.org");
        assert_eq!(
            handle_search_setup_key(&mut state, &press(KeyCode::Enter)),
            SearchSetupOutcome::Save {
                setup: WebSearchSetup {
                    exa_api_key: Some("exa-key".into()),
                    linkup_api_key: None,
                    allowed_domains: Some(vec!["docs.rs".into(), "arxiv.org".into()]),
                    excluded_domains: None,
                }
            }
        );
    }

    #[test]
    fn blank_key_field_keeps_the_saved_key() {
        let mut state = fresh();
        state.exa_saved = Some("saved-key".into());
        state.exa_enabled = true;
        state.step = SearchSetupStep::ExaKey;
        handle_search_setup_key(&mut state, &press(KeyCode::Enter));
        assert_eq!(state.step, SearchSetupStep::PickDomainPolicy);
        assert_eq!(state.to_setup().exa_api_key.as_deref(), Some("saved-key"));
    }

    #[test]
    fn disabling_a_provider_clears_its_saved_key() {
        let mut state = fresh();
        state.exa_saved = Some("saved-key".into());
        state.exa_enabled = true;
        state.linkup_enabled = true;
        // Toggle Exa off on the first row.
        handle_search_setup_key(&mut state, &press(KeyCode::Char(' ')));
        assert!(!state.exa_enabled);
        assert_eq!(state.to_setup().exa_api_key, None);
    }

    #[test]
    fn no_provider_and_no_saved_key_is_rejected() {
        let mut state = fresh();
        handle_search_setup_key(&mut state, &press(KeyCode::Enter));
        assert_eq!(state.step, SearchSetupStep::PickProviders);
        assert!(state.error.is_some());
    }

    #[test]
    fn no_domain_filter_saves_immediately() {
        let mut state = fresh();
        state.exa_saved = Some("saved-key".into());
        state.exa_enabled = true;
        state.exa_key.set_text("saved-key");
        state.step = SearchSetupStep::PickDomainPolicy;
        assert_eq!(
            handle_search_setup_key(&mut state, &press(KeyCode::Enter)),
            SearchSetupOutcome::Save {
                setup: WebSearchSetup {
                    exa_api_key: Some("saved-key".into()),
                    linkup_api_key: None,
                    allowed_domains: None,
                    excluded_domains: None,
                }
            }
        );
    }

    #[test]
    fn empty_domain_list_is_rejected() {
        let mut state = fresh();
        state.policy = DomainPolicy::Block;
        state.step = SearchSetupStep::Domains;
        handle_search_setup_key(&mut state, &press(KeyCode::Enter));
        assert!(state.error.is_some());
    }

    #[test]
    fn esc_walks_back_and_closes_from_the_first_step() {
        let mut state = fresh();
        assert_eq!(
            handle_search_setup_key(&mut state, &press(KeyCode::Esc)),
            SearchSetupOutcome::Close
        );
        state.step = SearchSetupStep::Domains;
        assert_eq!(
            handle_search_setup_key(&mut state, &press(KeyCode::Esc)),
            SearchSetupOutcome::Changed
        );
        assert_eq!(state.step, SearchSetupStep::PickDomainPolicy);
    }
}
