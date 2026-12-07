# Tool-calling regression (fixed 2026-12-07)

## Symptom
Since v1.4.71 the agent stopped using the terminal and several other tools. It answered as if it had no shell.

## Root cause
v1.4.71 added a core tool profile (`CORE_TOOLS` in `crates/codegen/supercharge-shell/src/session/coding_loop.rs`) that trims the tool list sent to the model.
It named the shell tool `bash`, but the registry registers it as `run_terminal_command`. A name with no match is silently dropped.
With no `~/.supercharge/tool-profile` file the default profile was Core, so out of the box the model never received the terminal, `list_dir`, todos, subagents and other tools.

## Fix
- The default profile (no tool-profile file) is now Full again, so every registered tool is sent as before v1.4.71.
- The `CORE_TOOLS` names now match the registry (`run_terminal_command`, `read_file`, `grep`, `list_dir`, `search_replace`, ...).
- `/tools` reports Full as the default.
- New regression test `session/acp_session_impl/core_tools_tests.rs`: every core tool name must be registered by the default agent, and the shell and everyday tools must be present in Chat Completions, Responses and Messages requests.

## Verification
Tests ran on a dedicated Ubuntu sandbox (the shared build machine ran out of RAM on full workspace runs).
- `core_tools` and `coding_loop` tests: 10 passed, 0 failed with the fix.
- `settings_e2e` (4 tests) fail on both baseline `f62db677` and this fix: pre-existing.
- The full-workspace run is not yet clean. The baseline comparison for the remaining pager lib failures was not finished when this was pushed.

## Open: tests failing in the sandbox run with this fix
Most look environmental (clipboard or file-URL paste, setup modal live fetch) or pre-existing. Each still needs a baseline check before the next release:

- `settings_e2e::defaults_round_trip_through_registry`
- `settings_e2e::every_registered_setting_is_exercised`
- `settings_e2e::registry_kind_membership_through_pr_14`
- `settings_e2e::settings_value_payload_matches_kind`
- `supercharge_pager::app::agent_view::input::scrollback_paste_focus_forward_tests::dragging_image_while_scrollback_focused_attaches_to_composer`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::agent_completion_inserts_unreadable_file_url_as_path_text`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::event_paste_non_image_file_url_inserts_decoded_path_not_chip`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::event_paste_permission_followup_non_image_file_url_decoded_into_prompt`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::event_paste_plan_approval_non_image_file_url_decoded_into_prompt`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::event_paste_plan_feedback_non_image_file_url_decoded_into_prompt`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::event_paste_question_view_input_mode_non_image_file_url_decoded_into_prompt`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::paste_key_cap_reached_does_not_block_non_image_insert`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::paste_key_file_urls_probe_handles_multi_file_payload`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::paste_key_file_urls_probe_not_double_inserted_when_text_classifies`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::paste_key_file_urls_probe_recovers_when_text_is_empty_string`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::paste_key_file_urls_probe_recovers_when_text_is_none`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::paste_key_image_path_detected_as_image`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::paste_key_image_path_with_trailing_newline_still_attaches`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::paste_key_multi_file_drop_image_plus_non_image_handles_both`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::paste_key_non_image_file_url_percent_encoded_space_round_trips`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::paste_key_non_image_file_url_with_clipboard_icon_uses_path_not_icon`
- `supercharge_pager::app::agent_view::paste::paste_key_tests::paste_key_tiny_image_path_cannot_insert_or_send_immediately`
- `supercharge_pager::app::dispatch::tests::modes::published_modes_drop_the_permission_the_pre_session_ring_staged`
- `supercharge_pager::app::dispatch::tests::prompt::published_cycle_leave_abandons_and_blocks_approve`
- `supercharge_pager::settings::registry::tests::every_setting_has_dispatch_arm`
- `supercharge_pager::views::agents_modal::tests::scope_form_paste_is_consumed_without_hidden_search_fallthrough`
- `supercharge_pager::views::settings_modal::tests::every_setting_has_action_for_bool_arm`
- `supercharge_pager::views::settings_modal::tests::row_rects_shift_down_for_blank_lines_above_headers`
- `supercharge_pager::views::setup_modal::tests::live_fetch_uses_saved_endpoint_and_keeps_seeded_catalog`
- `supercharge_pager::views::setup_modal::tests::live_picker_preserves_effort_while_saving_model`
- `supercharge_pager::views::setup_modal::tests::typed_unknown_row_still_confirms_raw_id_with_two_enters`
- `supercharge_shell::agent::provider_setup::tests::setup_list_places_openscale_second_after_pollinations`
- `supercharge_shell::session::agent_rebuild::legacy_tests::lean_definition_builds_in_rebuild_spec`

Notes:
- `supercharge-shell` lib tests need `RUST_MIN_STACK=64M`; otherwise the pre-existing test `mvp_agent::...a_cancelled_installer...` overflows the stack and aborts the whole lib run.
- clippy and `cargo fmt --check` also failed in that run and need a pass before release.
- No release or tag has been cut for this fix.
