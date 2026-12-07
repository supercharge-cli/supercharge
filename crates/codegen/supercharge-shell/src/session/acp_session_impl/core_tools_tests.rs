//! The core tool list must keep the shell and the other everyday tools on every wire format.
//! A name that drifts from the registry silently drops the tool from each request.

use supercharge_sampling_types::{
    ConversationItem, ConversationRequest, ToolSpec, build_messages_request, rs,
    types::ChatCompletionRequest,
};

use crate::session::acp_session::support::test_agent_with_tools;
use crate::session::coding_loop::{CORE_TOOLS, ToolProfile, filter_core_tools, resolve_profile};

const REQUIRED: &[&str] = &[
    "run_terminal_command",
    "read_file",
    "grep",
    "list_dir",
    "search_replace",
    "get_command_or_subagent_output",
    "kill_command_or_subagent",
    "spawn_subagent",
];
/// Added to the registry by feature flags rather than by the default toolset.
const CONDITIONAL: &[&str] = &["ask_user_question", "enter_plan_mode", "exit_plan_mode"];

async fn default_registry_tools() -> Vec<supercharge_tool_types::definition::ToolDefinition> {
    let definition = supercharge_agent::AgentDefinition::default_supercharge_build();
    let agent = test_agent_with_tools(definition.tool_config.tools).await;
    let bridge = agent.tool_bridge().clone();
    bridge.tool_definitions_builtins_only().await
}

#[tokio::test(flavor = "current_thread")]
async fn core_tools_match_the_default_registry() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let all = default_registry_tools().await;
            let registered: Vec<&str> = all.iter().map(|d| d.function.name.as_str()).collect();
            for name in CORE_TOOLS.iter().filter(|n| !CONDITIONAL.contains(n)) {
                assert!(
                    registered.contains(name),
                    "core tool `{name}` is not registered by the default agent: {registered:?}"
                );
            }
            let core = filter_core_tools(all);
            let kept: Vec<&str> = core.iter().map(|d| d.function.name.as_str()).collect();
            for name in REQUIRED {
                assert!(kept.contains(name), "core list lost `{name}`: {kept:?}");
            }
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn every_wire_format_sends_the_shell_and_file_tools() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let all = default_registry_tools().await;
            let home = std::env::temp_dir().join(format!("sc-no-profile-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            // No profile file: the default must send every registered tool.
            let default_defs = match resolve_profile(&home, false) {
                ToolProfile::Core => filter_core_tools(all.clone()),
                ToolProfile::Full => all.clone(),
            };
            assert_eq!(
                default_defs.len(),
                all.len(),
                "default profile must be full"
            );
            for defs in [default_defs, filter_core_tools(all)] {
                let specs: Vec<ToolSpec> = defs.into_iter().map(ToolSpec::from).collect();
                let request = ConversationRequest::from_items(vec![ConversationItem::user(
                    "run ls in the terminal",
                )])
                .with_tools(specs);

                let chat: ChatCompletionRequest = request.clone().into();
                let chat_names: Vec<String> = chat
                    .tools
                    .expect("chat completions request carries tools")
                    .into_iter()
                    .map(|t| t.function.name)
                    .collect();

                let responses: rs::CreateResponse = (&request).into();
                let responses_names: Vec<String> = responses
                    .tools
                    .expect("responses request carries tools")
                    .into_iter()
                    .filter_map(|t| match t {
                        rs::Tool::Function(f) => Some(f.name),
                        _ => None,
                    })
                    .collect();

                let messages_names: Vec<String> = build_messages_request(&request)
                    .tools
                    .expect("messages request carries tools")
                    .into_iter()
                    .map(|t| t.name)
                    .collect();

                for (format, names) in [
                    ("chat_completions", chat_names),
                    ("responses", responses_names),
                    ("messages", messages_names),
                ] {
                    for required in REQUIRED {
                        assert!(
                            names.iter().any(|n| n == required),
                            "{format} request is missing `{required}`: {names:?}"
                        );
                    }
                }
            }
        })
        .await;
}
