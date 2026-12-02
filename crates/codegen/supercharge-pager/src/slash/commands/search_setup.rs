//! `/search_setup` -- web-search provider wizard.
//!
//! Collects the Exa and Linkup keys plus the domain policy and writes them to
//! `[toolset.web_search]`. See `supercharge_shell::agent::search_setup`.

use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand};

pub struct SearchSetupCommand;

impl SlashCommand for SearchSetupCommand {
    fn name(&self) -> &str {
        "search_setup"
    }

    fn aliases(&self) -> &[&str] {
        &["web-search-setup", "searchsetup"]
    }

    fn description(&self) -> &str {
        "Configure web search: Exa and Linkup keys, domain allowlist or blocklist"
    }

    fn usage(&self) -> &str {
        "/search_setup"
    }

    fn run(&self, _ctx: &mut CommandExecCtx, _args: &str) -> CommandResult {
        CommandResult::Action(Action::OpenSearchSetup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::model_state::ModelState;

    #[test]
    fn opens_search_setup() {
        let models = ModelState::default();
        let mut ctx = super::super::tests::make_ctx(&models);
        assert!(matches!(
            SearchSetupCommand.run(&mut ctx, ""),
            CommandResult::Action(Action::OpenSearchSetup)
        ));
    }
}