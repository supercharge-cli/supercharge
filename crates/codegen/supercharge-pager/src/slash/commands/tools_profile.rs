//! `/tools core` and `/tools full` choose which tools the model sees.

use supercharge_dirs::supercharge_home;
use supercharge_shell::session::coding_loop::{self, ToolProfile};

use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand, slash_meta};

pub struct ToolsCommand;

impl SlashCommand for ToolsCommand {
    slash_meta! {
        name: "tools",
        description: "Choose the core coding tools or the full tool list",
        usage: "/tools [core|full]",
        takes_args: true,
        args_required: false,
        session_scoped: true,
    }

    fn run(&self, _ctx: &mut CommandExecCtx, args: &str) -> CommandResult {
        let home = supercharge_home();
        let arg = args.split_whitespace().next().unwrap_or("");
        let profile = match arg {
            "" => coding_loop::read_profile(&home),
            "core" => {
                if let Err(err) = coding_loop::write_profile(&home, ToolProfile::Core) {
                    return CommandResult::Error(err.to_string());
                }
                Some(ToolProfile::Core)
            }
            "full" => {
                if let Err(err) = coding_loop::write_profile(&home, ToolProfile::Full) {
                    return CommandResult::Error(err.to_string());
                }
                Some(ToolProfile::Full)
            }
            other => {
                return CommandResult::Error(format!(
                    "Unknown tool list `{other}`. Use /tools core or /tools full."
                ));
            }
        };
        let line = match profile {
            Some(ToolProfile::Core) => {
                "Tool list: core (read, search, edit, shell). /tools full restores every tool."
            }
            Some(ToolProfile::Full) | None => {
                "Tool list: full. /tools core keeps read, search, edit, and shell."
            }
        };
        CommandResult::Message(line.to_string())
    }
}
