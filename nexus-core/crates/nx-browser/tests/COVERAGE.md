# Python browser tests and where they are covered

Rust tests are in `tests/it/<module>.rs`. Python names are without `test_`. "server", "runtime" and "config" name the
crate that must take what nx-browser does not own.

## test_browser.py

| Python | Rust test, or why not |
| --- | --- |
| browser_harness_names_are_isolated_by_home_and_connection_generation | process::processes_start_on_the_first_call_and_their_names_are_isolated (the phone daemon's name is not compared) |
| user_can_open_a_session_owned_browser_tab | process::a_tab_opened_for_the_user_belongs_to_the_session; route: server |
| user_browser_tab_rejects_bad_inputs_and_reports_startup_failure | server (URL checks, 400/404/503) |
| the_two_tools_are_offered_directly_and_start_the_process_lazily | process::processes_start_on_the_first_call…, every_session_shares_one_process…; offering, fencing, artifacts: runtime |
| show_and_hide_browser_helpers_restore_the_window_on_the_current_page, show_browser_is_a_clear_no_op_when_headless | process::show_and_hide_helpers_work_on_the_current_page_and_are_clear_no_ops_when_headless |
| a_new_page_on_a_minimized_window_hints_show_browser_once, a_show_browser_helper_call_publishes_the_real_window_state | process::a_new_page_on_a_minimized_window_hints_once_and_the_helper_publishes_the_window_state |
| the_unowned_blank_startup_tab_closes_after_a_session_page_exists | process::the_unowned_blank_startup_tab_closes_once_a_session_page_exists |
| closing_the_last_tab_leaves_a_usable_blank_browser, closing_a_tab_drops_it_and_unowned_tabs_are_404 | process::closing_a_tab_drops_it_and_closing_the_last_leaves_a_usable_blank_browser |
| login_and_feedback_are_not_offered_even_though_upstream_has_them, definitions_are_nexus_own_and_name_only_the_two_tools, definitions_are_fixed_and_declare_browser_and_reason | process::definitions_and_fixed_texts_name_only_the_two_tools; unchanged session snapshot and calling an unknown tool: runtime |
| the_legacy_setting_migrates_to_always_allow_and_is_not_settable | config |
| every_session_shares_one_browser_process | process::every_session_shares_one_process_whose_namespace_persists |
| an_agent_with_a_tools_list_gets_them_only_by_name | runtime (also FORK_REFUSED) |
| a_dead_process_restarts_on_the_next_call_and_says_the_state_is_gone | process::a_dead_process_restarts_on_the_next_call_and_says_the_state_is_gone; the model-facing error text: runtime |
| after_a_daemon_restart_the_first_call_says_the_browser_restarted | process::after_a_daemon_restart…; reading history for `used_before`: runtime |
| requirements_name_each_gap_and_its_fix, missing_browser_guidance_never_downloads_or_mentions_playwright | process::requirements_name_each_gap_and_its_fix |
| requirements_name_the_packaged_browser_nexus_browser | launch::an_explicit_engine_resolves… (engine name); process::requirements_name_each_gap… |
| requirements_find_chrome_and_a_playwright_chromium | launch::a_system_chrome_comes_before_the_newest_playwright_chromium… |
| a_call_says_what_is_missing_instead_of_a_failed_start | process::a_call_says_what_is_missing_instead_of_failing_to_start |
| api_and_doctor_report_the_requirements | server and doctor |
| screenshots_never_exceed_the_image_size_limit | process::screenshots_never_exceed_the_image_size_limit |
| default_is_own_chromium_headless_and_show_window_is_headed | process::showing_the_window_restarts_headed_and_says_so; setting defaults: config |
| a_session_owns_only_the_tabs_it_opened_and_they_close_when_it_is_deleted | process::a_session_owns_only_what_it_opened…; session deletion calling `release`: runtime |
| idle_session_tabs_close_after_ten_minutes_and_the_process_quits_then_relaunches | process::idle_tabs_close_after_ten_minutes… |
| concurrent_sessions_get_their_own_tabs | process::concurrent_sessions_get_their_own_tabs |
| closing_the_service_closes_the_agents_tabs_but_not_the_users | process::closing_the_service_closes_the_agents_tabs_but_not_the_users |
| launcher_defaults_headless_and_blocks_the_playwright_download | process::the_real_command_runs_the_written_out_launcher_under_uvx… |
| launched_show_restores_the_window_on_a_live_page_when_the_startup_page_is_gone | process::show_restores_on_a_live_page_when_the_startup_page_is_gone |
| upstream_install_suggestions_are_scrubbed_from_what_the_model_reads | process::definitions_and_fixed_texts… |
| tab_list_never_starts…, tab_events_fire_on_open_navigate_close_and_quit | process::processes_start_on_the_first_call…, the_tab_list_has_title_url_and_mode_and_events_follow_the_tabs |
| front_needs_a_visible_browser | process::front_needs_a_visible_browser_and_an_owned_tab; statuses: server |
| front_works_for_the_users_chrome | process::the_users_browser_is_listed_as_chrome_and_can_be_fronted |
| show_drops_a_tab_closed_outside_nexus…, show_after_a_browser_restart… | process::show_drops_a_tab_closed_outside_nexus…, show_after_a_browser_restart… |
| front_on_a_tab_closed_outside_nexus…, front_after_a_browser_restart… | process::front_on_a_lost_tab_says_it_is_closed_and_drops_it; 410: server |
| a_stale_window_target_never_makes_show_or_front_a_500 | process::a_stale_window_target_is_unavailable_not_an_internal_error; 503: server |
| screenshot_captures_that_tab_without_activating… | process::a_tab_preview_activates_nothing_and_does_not_count_as_activity |
| a_slow_screenshot_is_a_503_not_a_wait | process::a_slow_tab_preview_is_unavailable_not_a_wait; 503: server |
| the_agents_namespace_and_results_are_unchanged_by_nexus_snippets | process::the_agents_namespace_is_unchanged_by_nexus_snippets |
| chrome_needs_a_reason_and_a_known_browser | known browser: process::a_call_says_what_is_missing…; the reason: runtime (approval) |
| chrome_always_asks…, a_denied_chrome_call…, allow_for_session_grants_chrome…, always_allow_skips_the_question, a_deny_rule_beats_the_chrome_grant | runtime (approvals) |
| session_browser_state_revoke_and_events | `uses`: process::calls_route_to_their_own_browser…; grant, revoke, events, routes: runtime and server |
| calls_route_to_their_own_browser_and_keep_separate_namespaces | process::calls_route_to_their_own_browser… |
| both_browsers_run_at_the_same_time_without_cross_talk | process::both_browsers_run_at_the_same_time_without_cross_talk |
| tabs_are_owned_per_session_and_browser_and_listed_with_both | process::tabs_are_owned_per_session_and_browser_and_listed_together |
| takeover_moves_an_idle_sessions_tab_and_tells_it | process::takeover_moves_an_idle_sessions_tab_and_tells_it |
| takeover_is_refused_while_the_owner_has_a_turn_running, takeover_guard_works_for_an_id_found_at_run_time | process::takeover_is_refused_while_the_owner_is_busy… |
| an_unowned_tab_is_adopted_and_stays_open_when_the_session_ends | process::an_adopted_tab_stays_open_when_the_session_ends |
| chrome_never_falls_back…, chrome_fallback_reports_the_actual_connection_reason | process::the_users_browser_never_falls_back_to_browser_uses_own_chromium |
| both_processes_turn_the_tab_marker_off | process::processes_start_on_the_first_call… |
| the_hidden_phone_browser_starts_lazily…, …closes_on_session_release_and_idle | process::the_hidden_phone_browser_starts_lazily_and_ends_with_the_turn_the_session_or_idleness |
| device_emulation_on_the_visible_browser_is_cleared_after_the_call | process::device_emulation_on_the_visible_browser_is_cleared_after_the_call |

## test_browser_ext.py

| Python | Rust test, or why not |
| --- | --- |
| comment_parts_are_ordered…, no_image_is_fine_when_the_capture_failed | ext::comment_parts_are_ordered_visible_text_and_element_chips; snippets::snippets_and_comments_are_what_python_makes |
| page_text_is_one_short_line…, element_html_is_untrusted…, chip_labels_stay_short | ext::page_text_is_one_short_line_and_element_html_is_clipped |
| malformed_comments_are_refused | ext::malformed_comments_are_refused |
| extension_routes_take_the_extension_token_only, extension_routes_are_loopback_only_and_dead_without_a_token | `authorized`: ext::the_socket_needs_loopback_and_a_hello…; routes and statuses: server |
| the_extension_token_does_not_open_the_main_api | server |
| the_socket_needs_a_hello_with_the_token, each_launch_gets_a_fresh_token… | ext::the_socket_needs_loopback_and_a_hello_with_this_launchs_token; ext::the_extension_token_stops_working_when_the_browser_stops |
| a_connected_socket_gets_state_pongs_and_pushes_changes | ext::a_connected_socket_gets_state_pushes_only_changes_and_is_closed_on_revoke (pong in the hello test) |
| config_json_is_private_and_replaced, the_packaged_extension_has_no_secrets…, voice_start_is_acknowledged…, stack_saves_the_comment… | install::the_packaged_extension_is_loadable_and_holds_no_secrets |
| a_comment_is_one_user_message…, a_comment_on_a_sub_agents_tab_lands_on_the_root…, a_comment_is_queued_while_a_turn_runs… | runtime and server (delivery); the owner wording: ext::comment_parts_are_ordered… |
| a_tab_no_session_owns_is_refused_and_mapping_follows_ownership | mapping: ext::extension_state_lists…; refusal route: server |
| extension_state_lists_owned_targets_with_session_title_and_working | ext::extension_state_lists_the_nexus_browsers_owned_tabs… |
| show_and_hide_status_codes_and_window_events, show_without_a_tab_brings_forward… | ext::show_and_hide_move_the_window_and_publish_it; statuses and body checks: server |
| agent_actions_signal_the_overlay… | ext::agent_actions_signal_the_overlay_and_publish_their_point_without_leaving_globals |
| the_agent_overlay_wraps_nexus_pages_even_without_the_extension | ext::without_the_extension_nexus_pages_are_wrapped… |
| one_exec_is_still_exactly_three_browser_use_calls, screenshots_hide_the_overlay… | ext::one_exec_is_three_browser_use_calls_and_a_screenshot_one… |
| a_blank_page_the_agent_navigates_becomes_its_tab | process::a_blank_page_the_agent_navigates_becomes_its_tab |
| the_copied_extension_version_follows_its_contents | install::the_packaged_extension_is_copied_refreshed_and_versioned_by_its_contents |

## test_browser_install.py

| Python | Rust test, or why not |
| --- | --- |
| install_downloads_verifies…, a_ready_install_is_reused_without_a_download | install::install_downloads_verifies_renames_atomically_and_is_then_reused |
| an_md5_mismatch…, a_size_mismatch_is_also_verified | install::a_checksum_or_size_mismatch_is_broken_and_cleans_its_temporary_files |
| (new: traversal, interrupted install, replaced install) | install::an_archive_cannot_write_or_link_outside_its_folder, an_interrupted_install_leaves_no_files… |
| launch_arguments_are_the_spike_recipe, launch_args_load_the_theme_next_to_the_extension | install::launch_arguments_are_the_spike_recipe |
| display_detection_decides_headed_or_headless | install::display_detection_decides_headed_or_headless |
| the_packaged_extension_is_copied_and_refreshed, theme_is_copied_and_refreshed | install::the_packaged_extension_is_copied_refreshed_and_versioned… |
| the_packaged_skeleton_is_a_loadable_mv3_extension | install::the_packaged_extension_is_loadable_and_holds_no_secrets |
| api_reports_install_window_profile_and_extension | parts (disk_status, engine_status) in install and launch; route shape: server |
| install_endpoint_publishes_browser_install_events, …is_409_while_already_installing | progress events and Busy: install::a_second_start_is_busy…, install_downloads…; routes: server |
| clear_stops_and_deletes_the_profile_but_not_while_a_call_runs | process::clearing_the_profile_stops_the_browser_and_deletes_it, a_call_that_is_given_up… |
| prepare_app_is_a_noop_without_a_mac_app | install::prepare_app_is_a_noop_without_a_mac_app |
| engine_discovery_handles…, installed_engine_discovery_and_pin_match | install::engine_discovery_handles_binary_app_bundle_installed_release_and_missing |
| install_engine_and_browser_init_from_file_base | install::the_engine_installs_from_a_mirror…, init_with_an_explicit_engine_installs_only_that_engine |
| wait_gateway_follows_throwaway_profile, engine_launch_connects…, engine_launch_sets_socket_viewer_token… | launch::an_engine_launch_connects_with_a_token_socket_and_viewer_secret_and_closes |
| parse_gateway_port_and_cdp_url | install::the_gateway_file_and_cdp_url |
| engine_launch_reports_exit_101_as_profile_in_use | launch::an_engine_that_exits_is_reported… |
| gateway_refuses_missing_or_wrong_token_and_browser_viewer_route | viewer data: launch::a_shown_engine_tab_opens…; loopback and 404: server; the token check is the engine's own (the Python test checks a stand-in) |
| engine_window_rule_and_crash_restart_notice | launch::a_shown_engine_tab_opens_the_rune_app_or_one_window… |
| browser_client_route_needs_its_live_event_stream | server |
| rune_browser_window_probe_and_search_order, browser_window_receives_the_tab_core_fronts | launch::the_rune_window_is_probed_searched_in_order_and_told_the_tab |
| front_event_names_the_tab_and_whether_to_activate | process::front_needs_a_visible_browser…; `activate: false` has no caller and is not ported |

## test_browser_engines.py

| Python | Rust test, or why not |
| --- | --- |
| auto_keeps…precedence, each_explicit_engine_resolves…, an_explicit_missing_engine_errors…, engine_status_reports… | launch::an_explicit_engine_resolves_to_itself_or_fails_without_falling_back |
| the_engine_env_keeps_working_for_cef | partly: install::engine_discovery… checks the value's handling; reading `NEXUS_BROWSER_ENGINE` itself is untested (a test cannot set it) |
| config_validates_the_engine_choices | config |
| init_with_an_explicit_engine…, init_with_an_explicit_cef_does_not_fall_back | install::init_with_an_explicit_engine_installs_only_that_engine |

## test_browser_hittest.py, test_browser_pause.py, test_browser_picker.py

| Python | Rust test, or why not |
| --- | --- |
| group_and_text_pins_render_as_chips, …validate_shape | ext::group_and_text_pins_render_as_chips…, malformed_comments_are_refused |
| hit_test_routes | server; the command itself: page::hit_testing_retries…, a_picker_and_hit_tester_belong_to_owned_tabs… |
| comment_route_accepts_group_and_text_pins, picker_routes, comment_route_stores_exact_parts… | body: page::a_comment_from_the_viewer…; routes, storing, queueing: server and runtime |
| pause_freezes…, resume_restores…, state_of_an_unpaused_page…, unknown_action_is_rejected | page::pause_freezes_by_playback_rate_and_the_page_shim_and_resume_restores |
| main_frame_navigation_ends_the_pause, state_drops_a_pause… | page::a_main_frame_navigation_or_a_new_document_ends_the_pause |
| a_failed_pause_is_an_error_not_a_fake_pause | page::a_failed_pause_is_an_error_not_a_fake_pause |
| cdp_overlapping_responses_keep_their_own_futures | page::overlapping_cdp_commands_keep_their_own_replies… |
| gateway_marker_never_becomes_tab_metadata | page::the_engines_gateway_marker_never_becomes_tab_metadata |

## test_browser_shared.py, test_browser_mic_preferences.py

| Python | Rust test, or why not |
| --- | --- |
| tab_entries_have_no_controller_state | ext::user_input_marks_the_sessions_tab_active… |
| the_input_route_is_loopback_main_token_only | server |
| an_agent_action_waits…, no_wait_without_recent_user_input, the_yield_cap_fails…, screenshots_do_not_soft_yield | the waiting loop is runtime's; its inputs (`user_active`, `note_input`, `publish_yield`, `yields`): ext::user_input_marks… |
| an_agent_action_publishes_its_click_point | ext::agent_actions_signal_the_overlay… |
| inspect_socket_clears_the_agents_page_size_override, the_extension_socket_reports_input | ext::the_extension_socket_reports_input_and_inspect_clears_the_agents_page_size |
| microphone_grant_merges_only_extension_origin, manifest_key_and_locked_profile | launch::the_microphone_grant_merges_only_the_extension_origin_and_respects_a_locked_profile |
