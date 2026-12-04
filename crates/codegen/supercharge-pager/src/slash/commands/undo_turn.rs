use crate::app::actions::Action;
use crate::slash::command::{CommandExecCtx, CommandResult, SlashCommand, slash_meta};

pub struct UndoTurnCommand;

impl SlashCommand for UndoTurnCommand {
    slash_meta! {
        name: "undo",
        description: "Restore the files from the last turn",
        usage: "/undo",
        session_scoped: true,
    }

    fn run(&self, _ctx: &mut CommandExecCtx, _args: &str) -> CommandResult {
        CommandResult::Action(Action::UndoLastTurn)
    }
}
