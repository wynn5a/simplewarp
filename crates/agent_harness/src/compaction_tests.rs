use super::*;

fn user(tokens: u64) -> Entry {
    Entry {
        kind: EntryKind::User,
        tokens,
    }
}

fn assistant(tokens: u64) -> Entry {
    Entry {
        kind: EntryKind::Assistant,
        tokens,
    }
}

fn results(tokens: u64) -> Entry {
    Entry {
        kind: EntryKind::ToolResults,
        tokens,
    }
}

#[test]
fn compaction_triggers_past_the_reserve() {
    let settings = CompactionSettings::default();
    assert!(!should_compact(183_616, 200_000, &settings, None));
    assert!(should_compact(183_617, 200_000, &settings, None));

    let disabled = CompactionSettings {
        enabled: false,
        ..settings
    };
    assert!(!should_compact(199_000, 200_000, &disabled, None));

    // A reserve that swallows the whole window never triggers.
    assert!(!should_compact(10_000, 16_000, &settings, None));
}

#[test]
fn a_compaction_that_stayed_above_the_threshold_waits_for_new_content() {
    let settings = CompactionSettings::default();
    // The last compaction got well below the threshold: no extra condition.
    assert!(should_compact(190_000, 200_000, &settings, Some(20_000)));
    // It did not: compacting again only helps after another keep_recent of new content.
    assert!(!should_compact(200_000, 200_000, &settings, Some(190_000)));
    assert!(!should_compact(209_999, 200_000, &settings, Some(190_000)));
    assert!(should_compact(210_000, 200_000, &settings, Some(190_000)));
}

#[test]
fn keep_recent_is_capped_in_a_small_window() {
    let settings = CompactionSettings::default();
    assert_eq!(settings.keep_recent_for(32_768), 6_552);
    assert_eq!(settings.keep_recent_for(200_000), 20_000);
    assert_eq!(settings.keep_recent_for(10_000), 0);
}

#[test]
fn the_cut_keeps_the_newest_turns_within_the_budget() {
    let entries = [
        user(100),
        assistant(5_000),
        user(100),
        assistant(5_000),
        user(100),
        assistant(3_000),
    ];
    // 3,000 + 100 + 5,000 reaches 8,000 at the second assistant entry, which is a cut point.
    assert_eq!(
        find_cut_point(&entries, 8_000),
        Some(CutPoint {
            first_kept: 3,
            turn_start: Some(2),
        })
    );
    // 3,000 + 100 reaches 3,100 at the third user entry.
    assert_eq!(
        find_cut_point(&entries, 3_100),
        Some(CutPoint {
            first_kept: 4,
            turn_start: None,
        })
    );
}

#[test]
fn the_cut_never_separates_a_tool_call_from_its_result() {
    let entries = [
        user(100),
        assistant(100),
        results(9_000),
        assistant(100),
        results(100),
        assistant(100),
    ];
    // The budget is reached on the big results, which cannot be a cut, so the cut moves on to the
    // reply after them, keeping the results together with their call on the summarized side.
    let cut = find_cut_point(&entries, 5_000).unwrap();
    assert_eq!(cut.first_kept, 3);
    assert_ne!(entries[cut.first_kept].kind, EntryKind::ToolResults);
}

#[test]
fn large_newest_results_are_kept_rather_than_almost_nothing() {
    let entries = [
        user(100),
        assistant(1_000),
        results(1_000),
        assistant(100),
        results(6_000),
        assistant(100),
    ];
    assert_eq!(find_cut_point(&entries, 5_000).unwrap().first_kept, 3);
    assert_eq!(find_cut_point(&entries, 3_000).unwrap().first_kept, 5);
}

#[test]
fn a_turn_longer_than_the_budget_is_split_at_an_assistant_entry() {
    let entries = [
        user(100),
        assistant(100),
        user(100),
        assistant(4_000),
        results(4_000),
        assistant(4_000),
        results(4_000),
        assistant(1_000),
    ];
    let cut = find_cut_point(&entries, 8_000).unwrap();
    assert_eq!(cut.first_kept, 5);
    assert_eq!(entries[cut.first_kept].kind, EntryKind::Assistant);
    assert_eq!(cut.turn_start, Some(2));
}

#[test]
fn a_conversation_within_the_budget_keeps_its_newer_half() {
    let entries = [user(100), assistant(100), results(100), assistant(100)];
    assert_eq!(
        find_cut_point(&entries, 20_000),
        Some(CutPoint {
            first_kept: 3,
            turn_start: Some(0),
        })
    );
}

#[test]
fn nothing_before_the_first_entry_is_nothing_to_compact() {
    assert_eq!(find_cut_point(&[user(100)], 20_000), None);
    assert_eq!(find_cut_point(&[user(50_000), results(10)], 100), None);
    assert_eq!(find_cut_point(&[results(100)], 10), None);
    assert_eq!(find_cut_point(&[], 10), None);
}

#[test]
fn a_first_entry_over_the_budget_is_summarized_alone() {
    let entries = [assistant(5_000), results(2_000), assistant(1_000)];
    assert_eq!(
        find_cut_point(&entries, 7_808),
        Some(CutPoint {
            first_kept: 2,
            turn_start: None,
        })
    );
    assert_eq!(
        find_cut_point(&[user(50_000), assistant(10)], 100),
        Some(CutPoint {
            first_kept: 1,
            turn_start: Some(0),
        })
    );
}

#[test]
fn files_read_then_modified_are_listed_as_modified() {
    let mut ops = FileOps::default();
    ops.read("src/b.rs");
    ops.read("src/a.rs");
    ops.read("src/a.rs");
    ops.modified("src/b.rs");
    ops.modified("README.md");
    assert_eq!(
        ops.lists(),
        (
            vec!["src/a.rs".to_string()],
            vec!["README.md".to_string(), "src/b.rs".to_string()],
        )
    );
}

#[test]
fn file_lists_are_formatted_as_tagged_blocks() {
    let read = vec!["a.rs".to_string()];
    let modified = vec!["b.rs".to_string(), "c.rs".to_string()];
    let blocks = format_file_lists(&read, &modified);
    assert_eq!(
        blocks,
        "\n\n<read-files>\na.rs\n</read-files>\n\n<modified-files>\nb.rs\nc.rs\n</modified-files>"
    );
    assert_eq!(format_file_lists(&[], &[]), "");
    assert_eq!(
        format_file_lists(&[], &modified),
        "\n\n<modified-files>\nb.rs\nc.rs\n</modified-files>"
    );

    let summary = format!("## Goal\nShip it.{blocks}");
    assert_eq!(strip_appendix(&summary), "## Goal\nShip it.");
    assert_eq!(strip_appendix("## Goal\nShip it."), "## Goal\nShip it.");
}

#[test]
fn the_transcript_is_labelled_and_tool_results_are_truncated() {
    let long_result = "x".repeat(2_500);
    let text = serialize(
        &[
            TranscriptItem::User("Fix the build"),
            TranscriptItem::Assistant {
                text: "Reading it.",
                reasoning: "Need the manifest.",
                tool_calls: vec![r#"read_files(files=[{"path":"Cargo.toml"}])"#.to_string()],
            },
            TranscriptItem::ToolResult(&long_result),
        ],
        &TRANSCRIPT_LIMITS[0],
    );
    let expected_result = format!(
        "[Tool result]: {}\n[... 500 characters cut ...]\n{}",
        "x".repeat(1_334),
        "x".repeat(666)
    );
    assert_eq!(
        text,
        format!(
            "[User]: Fix the build\n\n[Assistant thinking]: Need the manifest.\n\n\
             [Assistant]: Reading it.\n\n\
             [Assistant tool calls]: read_files(files=[{{\"path\":\"Cargo.toml\"}}])\n\n\
             {expected_result}"
        )
    );
}

#[test]
fn cutting_counts_characters_and_keeps_both_ends() {
    let text = format!("{}中{}", "日".repeat(6), "本".repeat(3));
    assert_eq!(
        cut_middle(&text, 9, "cut"),
        format!("{}\n[... 1 cut ...]\n{}", "日".repeat(6), "本".repeat(3))
    );
    assert_eq!(cut_middle(&text, 10, "cut"), text);
}

#[test]
fn failures_in_the_cut_part_of_an_output_are_picked_out() {
    let noise = "test storage::ok ... ok\n".repeat(200);
    let output = format!("{noise}  assertion failed: expected 41 rows\nno errors here\n{noise}");
    let cut = cut_output(&output, 2_000, "characters cut");
    assert!(
        cut.ends_with("[failures in the part that was cut:]\nassertion failed: expected 41 rows")
    );
    let many = "error: broken\n".repeat(2_000);
    assert!(cut_output(&many, 2_000, "characters cut").chars().count() < 3_300);
}

#[test]
fn every_part_of_a_transcript_has_a_limit_and_reasoning_goes_first() {
    let long = "word ".repeat(10_000);
    let items = [
        TranscriptItem::User(&long),
        TranscriptItem::Assistant {
            text: &long,
            reasoning: &long,
            tool_calls: vec![long.clone()],
        },
        TranscriptItem::ToolResult(&long),
    ];
    let sizes = TRANSCRIPT_LIMITS.map(|limits| serialize(&items, &limits).chars().count());
    assert!(sizes[0] < 22_000, "{sizes:?}");
    assert!(sizes[0] > sizes[1] && sizes[1] > sizes[2], "{sizes:?}");
    assert!(serialize(&items, &TRANSCRIPT_LIMITS[0]).contains("[Assistant thinking]"));
    assert!(!serialize(&items, &TRANSCRIPT_LIMITS[1]).contains("[Assistant thinking]"));
}

#[test]
fn user_messages_keep_the_first_and_the_newest_within_the_budget() {
    assert_eq!(format_user_messages(&[], 20_000), "");

    let middle = (0..40)
        .map(|index| format!("step {index} {}", "word ".repeat(200)))
        .collect::<Vec<_>>();
    let mut messages = vec!["build the parser"];
    messages.extend(middle.iter().map(String::as_str));
    messages.push("use port 8443");
    let block = format_user_messages(&messages, 8_000);
    assert!(block.contains("build the parser"));
    assert!(block.contains("use port 8443"));
    assert!(block.contains("step 39 "));
    assert!(!block.contains("step 0 "));
    assert!(block.contains("messages left out"));
    assert!(estimate_tokens(&block) < 2_200);

    let huge = "word ".repeat(50_000);
    let block = format_user_messages(&[&huge, "and then stop"], 8_000);
    assert!(block.contains("characters cut"));
    assert!(block.contains("and then stop"));
    assert!(estimate_tokens(&block) < 2_200);
}

#[test]
fn the_appendix_is_stripped_whole() {
    let appendix = format!(
        "{}{}",
        format_user_messages(&["look at this:\n\n<read-files>\nx\n</read-files>"], 20_000),
        format_file_lists(&["a.rs".to_string()], &[])
    );
    assert_eq!(
        strip_appendix(&format!("## Goal\nShip it.{appendix}")),
        "## Goal\nShip it."
    );
}

#[test]
fn the_request_text_wraps_the_conversation_and_asks_for_the_fixed_structure() {
    let text = summary_request_text("[User]: hi", None, None, None);
    assert!(text.starts_with("<conversation>\n[User]: hi\n</conversation>\n\n"));
    for heading in [
        "## Goal",
        "## Constraints & Preferences",
        "## Progress",
        "### Done",
        "### In Progress",
        "### Blocked",
        "## Key Decisions",
        "## Next Steps",
        "## Critical Context",
    ] {
        assert!(text.contains(heading), "missing {heading}");
    }
    assert!(text.contains("The messages above are a conversation to summarize"));
    assert!(!text.contains("<previous-summary>"));
    assert!(!text.contains("<turn-prefix>"));
}

#[test]
fn an_update_carries_the_previous_summary() {
    let text = summary_request_text("[User]: more", None, Some("## Goal\nOld goal"), None);
    assert!(text.contains("<previous-summary>\n## Goal\nOld goal\n</previous-summary>"));
    assert!(text.contains("NEW conversation messages to incorporate"));
}

#[test]
fn a_split_turn_asks_for_the_turn_context_too() {
    let text = summary_request_text("", Some("[User]: big task"), None, None);
    assert!(text.contains("<turn-prefix>\n[User]: big task\n</turn-prefix>"));
    assert!(text.contains("**Turn Context (split turn):**"));
    assert!(text.contains("## Original Request"));
}

#[test]
fn custom_instructions_are_added_as_a_focus() {
    let text = summary_request_text("[User]: hi", None, None, Some("  the tests  "));
    assert!(text.ends_with("\n\nAdditional focus: the tests"));
    assert!(!summary_request_text("[User]: hi", None, None, Some(" ")).contains("Additional"));
}

#[test]
fn token_settings_are_clamped_to_a_sane_range() {
    let settings = CompactionSettings {
        context_window: None,
        enabled: true,
        reserve_tokens: 0,
        keep_recent_tokens: u32::MAX,
    }
    .clamped();
    assert_eq!(settings.reserve_tokens, MIN_TOKEN_SETTING);
    assert_eq!(settings.keep_recent_tokens, MAX_TOKEN_SETTING);
    assert_eq!(
        CompactionSettings::default().clamped(),
        CompactionSettings::default()
    );
}

#[test]
fn the_summary_output_cap_fits_the_reserve_and_the_window() {
    let settings = CompactionSettings::default();
    assert_eq!(settings.summary_max_output_tokens(None), 13_104);
    assert_eq!(settings.summary_max_output_tokens(Some(200_000)), 13_104);
    assert_eq!(settings.summary_max_output_tokens(Some(32_768)), 8_192);
    assert_eq!(settings.summary_max_output_tokens(Some(2_000)), 1_024);
}

#[test]
fn a_summary_request_leaves_room_in_the_window_for_the_summary() {
    assert_eq!(summary_request_limit(200_000, 13_104), 149_516);
    assert_eq!(summary_request_limit(32_000, 8_000), 19_200);
    assert_eq!(summary_request_limit(4_000, 8_000), 0);
}

#[test]
fn a_share_of_a_text_keeps_both_its_ends() {
    let text = format!("start{}end", "x".repeat(1_000));
    let cut = cut_to_share(&text, 0.1);
    assert!(cut.starts_with("start") && cut.ends_with("end"));
    assert!(cut.len() < 200, "{}", cut.len());
    assert_eq!(cut_to_share(&text, 1.), text);
}

#[test]
fn the_configured_window_compacts_earlier_but_never_later() {
    let settings = CompactionSettings {
        context_window: Some(300_000),
        ..CompactionSettings::default()
    };
    assert_eq!(settings.threshold(1_000_000), 283_616);
    assert!(!should_compact(283_616, 1_000_000, &settings, None));
    assert!(should_compact(283_617, 1_000_000, &settings, None));
    assert_eq!(settings.threshold(200_000), 183_616);
}

#[test]
fn a_configured_window_within_the_reserve_does_not_turn_compaction_off() {
    let settings = CompactionSettings {
        context_window: Some(5_000),
        ..CompactionSettings::default()
    }
    .clamped();
    assert_eq!(settings.threshold(1_000_000), 1_000);
}
