use super::state::ResultPathListMode::{Full, Mixed, Relative};
use super::{FindCopyFormat, FindState};
use super::{
    add_smart_folder, explain_key, explained_hit, fail_find_search_start, history_row_label,
    index_build_refusal, index_skipped_summary, move_result_highlight, pivot_order,
    result_row_height, search_root_error,
};
use crate::app::MatchLocationCoordinates;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

#[test]
fn pasted_path_list_matches_visible_results_exactly() {
    let mut state = FindState {
        results: vec![
            hit("one/report.pdf", None),
            hit("two/report.pdf", None),
            hit("one/report.pdf.bak", None),
        ],
        last_query: Some(("".into(), crate::query::MatchMode::Exact, "/x".into())),
        ..FindState::default()
    };
    state.hide_result(state.results[1].location.clone());
    let expected = vec![state.results[0].location.clone()];
    let preview = state
        .preview_result_path_list(
            "/x/one/report.pdf\r\n/x/two/report.pdf\r\n/x/one/report.pdf",
            Full,
        )
        .unwrap();
    assert_eq!(preview.matches, expected);
    assert_eq!(preview.missing_paths.len(), 1);
    assert_eq!(preview.reveal_tab_count(), Some(1));
    assert!(preview.can_apply(false));
    assert!(!preview.can_apply(true));
    assert!(
        state
            .path_list_tab_targets(&preview, true, SystemTime::now())
            .is_empty()
    );
    assert_eq!(
        state.path_list_tab_targets(&preview, false, SystemTime::now()),
        [PathBuf::from("/x/one/report.pdf")]
    );
    assert!(
        state
            .preview_result_path_list("/x/one/report.pdf", Full)
            .unwrap()
            .can_apply(true)
    );
    assert!(
        !state
            .preview_result_path_list("", Full)
            .unwrap()
            .can_apply(true)
    );
    assert_eq!(preview.missing_paths, ["/x/two/report.pdf"]);
    assert_eq!(
        state
            .preview_result_path_list("one/report.pdf", Relative)
            .unwrap()
            .matches,
        expected
    );
    let fd_list = "./one/./report.pdf\n";
    assert!(super::name_import::result_path_list_mode(fd_list) == Relative);
    assert!(super::name_import::result_path_list_mode("/x/one/report.pdf\n") == Full);
    assert!(super::name_import::result_path_list_mode("file:///x/one/report.pdf\n") == Full);
    let mixed = "./one/report.pdf\n/x/one/report.pdf\n/x/one/report.pdf.bak";
    assert!(super::name_import::result_path_list_mode(mixed) == Mixed);
    let preview = state.preview_result_path_list(mixed, Mixed).unwrap();
    assert_eq!(preview.matches.len(), 2);
    assert!(preview.missing_paths.is_empty());
    assert_eq!(
        state
            .preview_result_path_list(fd_list, Relative)
            .unwrap()
            .matches,
        expected
    );
    #[cfg(unix)]
    {
        let imported = super::name_import::decode_result_nul_paths(
            b"./one/report.pdf\0",
            std::path::Path::new("/x"),
            &|| false,
        )
        .unwrap();
        assert_eq!(
            state
                .preview_result_path_list(&imported, Full)
                .unwrap()
                .matches,
            expected
        );
        let preview = state
            .preview_result_path_list("file:///x/two/report%2Epdf\n/x/two/report.pdf", Full)
            .unwrap();
        assert_eq!(preview.missing_paths, ["file:///x/two/report%2Epdf"]);
        assert_eq!(
            state
                .preview_result_path_list(
                    "file://localhost/x/one/report%2Epdf\n/x/one/report.pdf",
                    Full
                )
                .unwrap()
                .matches,
            vec![state.results[0].location.clone()]
        );
        assert!(
            state
                .preview_result_path_list("/x/one/report.pdf\nfile://remote/x/one/report.pdf", Full)
                .is_err()
        );
        assert!(
            state
                .preview_result_path_list("file:///x/one/report.pdf", Relative)
                .is_err()
        );
    }
    state.select_all_visible_results();
    let saved_selection = state.selected_results.clone();
    let preview = state
        .preview_result_path_list("/x/one/report.pdf", Full)
        .unwrap();
    assert!(state.jump_to_path_list_match(&preview, SystemTime::now(), true));
    let row = state.highlighted_result.unwrap();
    assert_eq!(state.visible_result_order(SystemTime::now())[row], 0);
    assert_eq!(state.selected_results, saved_selection);
    #[cfg(unix)]
    {
        let (urls, count) = state.selected_result_url_list(SystemTime::now()).unwrap();
        assert_eq!(count, 2);
        assert!(urls.lines().all(|line| line.starts_with("file:///")));
        let restored = state.preview_result_path_list(&urls, Full).unwrap().matches;
        assert_eq!(
            restored
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
            state.selected_results
        );
        let (bytes, count) = state
            .result_nul_paths(SystemTime::now(), true, true, false, false)
            .unwrap();
        assert_eq!(count, 2);
        let urls = super::name_import::decode_result_nul_paths(
            &bytes,
            std::path::Path::new("/x"),
            &|| false,
        )
        .unwrap();
        let restored = state.preview_result_path_list(&urls, Full).unwrap().matches;
        assert_eq!(
            restored
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
            state.selected_results
        );
    }
    for relative in [false, true] {
        let (text, count) = state
            .selected_result_path_list(SystemTime::now(), relative)
            .unwrap();
        let matches = state
            .preview_result_path_list(&text, if relative { Relative } else { Full })
            .unwrap()
            .matches;
        assert_eq!(count, 2);
        assert_eq!(
            matches
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
            state.selected_results
        );
    }
    assert!(
        state
            .preview_result_path_list(&"x".repeat(super::state::RESULT_PATH_LIST_LIMIT + 1), Full)
            .is_err()
    );
    use super::state::ResultSelectionSetEdit;
    let preview = state
        .preview_result_path_list("one/report.pdf", Relative)
        .unwrap();
    assert!(state.apply_path_list_selection(preview, true, ResultSelectionSetEdit::Subtract));
    assert_eq!(
        state.selected_results,
        [state.results[2].location.clone()].into()
    );
    let preview = state
        .preview_result_path_list("one/report.pdf\nmissing", Relative)
        .unwrap();
    assert!(!state.apply_path_list_selection(preview, true, ResultSelectionSetEdit::Replace));
    assert_eq!(state.visible_selected_result_count(), 1);
    let preview = state
        .preview_result_path_list("one/report.pdf", Relative)
        .unwrap();
    assert!(state.apply_path_list_selection(preview, true, ResultSelectionSetEdit::Add));
    let preview = state
        .preview_result_path_list("one/report.pdf", Relative)
        .unwrap();
    assert!(state.apply_path_list_selection(preview, true, ResultSelectionSetEdit::Intersect));
    assert_eq!(
        state.selected_results,
        [state.results[0].location.clone()].into()
    );
    let preview = state.preview_result_path_list("", Relative).unwrap();
    assert!(!state.apply_path_list_selection(preview, false, ResultSelectionSetEdit::Replace));
    assert_eq!(state.visible_selected_result_count(), 1);
}

#[test]
fn path_list_opens_only_matching_native_folders() {
    let mut folder = hit("folder", None);
    folder.entry.is_dir = true;
    let state = FindState {
        results: vec![folder, hit("file.pdf", None)],
        ..FindState::default()
    };
    let preview = state
        .preview_result_path_list("/x/folder\n/x/file.pdf", Full)
        .unwrap();
    assert_eq!(
        state.path_list_folder_targets(&preview, true, SystemTime::now()),
        [PathBuf::from("/x/folder")]
    );
    let partial = state
        .preview_result_path_list("/x/folder\n/x/missing", Full)
        .unwrap();
    assert!(
        state
            .path_list_folder_targets(&partial, true, SystemTime::now())
            .is_empty()
    );
}

#[test]
fn path_list_filter_respects_complete_matching_and_restores_selection() {
    let mut state = FindState {
        results: vec![
            hit("a.pdf", None),
            hit("b.pdf", None),
            hit("hidden.pdf", None),
        ],
        ..FindState::default()
    };
    let earlier = state.results[2].location.clone();
    state.hide_result(earlier.clone());
    state.select_all_visible_results();
    let partial = state
        .preview_result_path_list("/x/a.pdf\n/x/hidden.pdf", Full)
        .unwrap();
    assert_eq!(state.filter_results_from_path_list(partial, true, false), 0);
    for keep_matches in [false, true] {
        let preview = state.preview_result_path_list("/x/a.pdf", Full).unwrap();
        assert_eq!(
            state.filter_results_from_path_list(preview, true, keep_matches),
            1
        );
        assert!(
            state
                .hidden_results
                .contains(&state.results[usize::from(keep_matches)].location)
        );
        state.restore_last_hidden_results();
        assert_eq!(state.hidden_results, [earlier.clone()].into());
        assert_eq!(state.visible_selected_result_count(), 2);
    }
}

#[test]
fn applying_a_saved_mask_adds_matches_and_rejects_invalid_exclusions() {
    use super::results::GroupSelectionEdit;
    use super::state::ResultMaskPresetAction::{EditSelection, FilterResults};
    let mut state = FindState {
        results: vec![
            hit("keep.txt", None),
            hit("report.pdf", None),
            hit("draft.pdf", None),
        ],
        ..FindState::default()
    };
    state
        .selected_results
        .insert(state.results[0].location.clone());
    let mut preset = super::state::ResultMaskPreset {
        included: "*.pdf".into(),
        excluded: "[".into(),
        ..Default::default()
    };
    assert!(
        state
            .apply_result_mask_preset(&preset, EditSelection(GroupSelectionEdit::Add))
            .is_err()
    );
    assert_eq!(state.visible_selected_result_count(), 1);
    preset.excluded = "draft*".into();
    assert!(
        state
            .apply_result_mask_preset(&preset, EditSelection(GroupSelectionEdit::Add))
            .is_ok()
    );
    assert_eq!(
        state.selected_results,
        [
            state.results[0].location.clone(),
            state.results[1].location.clone()
        ]
        .into()
    );
    assert!(
        state
            .apply_result_mask_preset(&preset, EditSelection(GroupSelectionEdit::Remove))
            .is_ok()
    );
    assert_eq!(
        state.selected_results,
        [state.results[0].location.clone()].into()
    );
    assert!(
        state
            .apply_result_mask_preset(&preset, EditSelection(GroupSelectionEdit::Invert))
            .is_ok()
    );
    assert_eq!(
        state.selected_results,
        [
            state.results[0].location.clone(),
            state.results[1].location.clone()
        ]
        .into()
    );
    assert!(
        state
            .apply_result_mask_preset(
                &preset,
                FilterResults {
                    keep_matches: false
                }
            )
            .is_ok()
    );
    assert_eq!(state.visible_result_count(), 2);
    assert!(state.hidden_results.contains(&state.results[1].location));
    state.restore_last_hidden_results();
    assert_eq!(state.visible_selected_result_count(), 2);
    assert!(
        state
            .apply_result_mask_preset(&preset, FilterResults { keep_matches: true })
            .is_ok()
    );
    assert_eq!(state.visible_result_count(), 1);
    assert!(!state.hidden_results.contains(&state.results[1].location));
    state.restore_last_hidden_results();
    assert_eq!(state.visible_result_count(), 3);
}

#[test]
fn selected_names_seed_mask_without_duplicates_or_hidden_results() {
    use super::state::ResultMaskField;
    let clock = SystemTime::now();
    let mut state = FindState {
        results: vec![
            hit("a/Report[1].pdf", None),
            hit("b/Report[1].pdf", None),
            hit("hidden.pdf", None),
        ],
        ..FindState::default()
    };
    for hit in &mut state.results[..2] {
        hit.entry.name = "Report[1].pdf".into();
    }
    state.hide_result(state.results[2].location.clone());
    state.select_all_visible_results();
    assert_eq!(
        state.selected_result_mask_text(clock, ResultMaskField::Name),
        Ok("Report[1].pdf".into())
    );
    let paths = state
        .selected_result_mask_text(clock, ResultMaskField::FullPath)
        .unwrap();
    assert_eq!(
        paths.lines().collect::<std::collections::BTreeSet<_>>(),
        ["/x/a/Report[1].pdf", "/x/b/Report[1].pdf"].into()
    );
    state.last_query = Some(("".into(), crate::query::MatchMode::Exact, "/x".into()));
    let relative = state
        .selected_result_mask_text(clock, ResultMaskField::RelativePath)
        .unwrap();
    assert_eq!(
        relative.lines().collect::<std::collections::BTreeSet<_>>(),
        ["a/Report[1].pdf", "b/Report[1].pdf"].into()
    );
    state.results[0].entry.name = "bad\nname".into();
    assert!(
        state
            .selected_result_mask_text(clock, ResultMaskField::Name)
            .is_err()
    );
}

#[test]
fn mask_navigation_wraps_in_display_order_without_selecting() {
    use super::state::{ResultMask, ResultMaskField, ResultMaskMode};
    use crate::panel::SelectionTarget;
    let clock = SystemTime::now();
    let mut state = FindState {
        results: vec![
            hit("z.pdf", None),
            hit("hidden.pdf", None),
            hit("a.pdf", None),
            hit("other.txt", None),
        ],
        ..FindState::default()
    };
    state.hide_result(state.results[1].location.clone());
    let masks = [ResultMask::compile("*.pdf", false, ResultMaskMode::Glob).unwrap()];
    let order = state.visible_result_order(clock);
    let expected: Vec<_> = order
        .iter()
        .enumerate()
        .filter_map(|(row, &index)| (index != 3).then_some(row))
        .collect();
    for (forward, row) in [
        (true, expected[0]),
        (true, expected[1]),
        (true, expected[0]),
        (false, expected[1]),
    ] {
        assert!(state.jump_to_result_mask_match(
            &masks,
            &[],
            SelectionTarget::Both,
            ResultMaskField::Name,
            clock,
            forward
        ));
        assert_eq!(state.highlighted_result, Some(row));
        assert!(state.highlight_scroll_pending);
    }
    assert!(state.selected_results.is_empty());
}

#[test]
fn hiding_mask_results_is_reversible_and_preserves_earlier_hides() {
    use super::state::{ResultMask, ResultMaskField, ResultMaskMode};
    use crate::panel::SelectionTarget;
    let mut state = FindState {
        results: vec![
            hit("report.pdf", None),
            hit("notes.txt", None),
            hit("earlier.pdf", None),
        ],
        ..FindState::default()
    };
    let earlier = state.results[2].location.clone();
    state.hide_result(earlier.clone());
    state.select_all_visible_results();
    let masks = [ResultMask::compile("*.pdf", false, ResultMaskMode::Glob).unwrap()];
    for keep_matches in [false, true] {
        assert_eq!(
            state.hide_results_by_mask(
                &masks,
                &[],
                SelectionTarget::Both,
                ResultMaskField::Name,
                keep_matches
            ),
            1
        );
        assert_eq!(state.visible_selected_result_count(), 1);
        assert!(
            state
                .hidden_results
                .contains(&state.results[usize::from(keep_matches)].location)
        );
        state.restore_last_hidden_results();
        assert_eq!(state.visible_selected_result_count(), 2);
        assert_eq!(state.hidden_results, [earlier.clone()].into());
    }
}

#[test]
fn keeping_mask_matches_only_narrows_the_existing_selection() {
    use super::state::{ResultMask, ResultMaskField, ResultMaskMode};
    use crate::panel::SelectionTarget;
    let mut state = FindState {
        results: vec![
            hit("keep.pdf", None),
            hit("unselected.pdf", None),
            hit("remove.txt", None),
        ],
        ..FindState::default()
    };
    state.selected_results.extend([
        state.results[0].location.clone(),
        state.results[2].location.clone(),
    ]);
    let masks = [ResultMask::compile("*.pdf", false, ResultMaskMode::Glob).unwrap()];
    state.keep_selected_result_mask_matches(
        &masks,
        &[],
        SelectionTarget::Both,
        ResultMaskField::Name,
    );
    assert_eq!(
        state.selected_results,
        [state.results[0].location.clone()].into()
    );
}

#[test]
fn result_selection_mask_only_edits_visible_matching_names() {
    use super::results::GroupSelectionEdit;
    use super::state::{ResultMask, ResultMaskField, ResultMaskMode};
    use crate::panel::SelectionTarget;
    let mut state = FindState {
        results: vec![
            hit("REPORT.PDF", None),
            hit("hidden.pdf", None),
            hit("notes.txt", None),
        ],
        ..FindState::default()
    };
    state.hide_result(state.results[1].location.clone());
    let full_path_mask =
        [ResultMask::compile("**/REPORT.PDF", true, ResultMaskMode::Glob).unwrap()];
    assert_eq!(
        state
            .visible_result_mask_matches(
                &full_path_mask,
                &[],
                SelectionTarget::Both,
                ResultMaskField::FullPath
            )
            .collect::<Vec<_>>(),
        [&state.results[0].location]
    );
    state.last_query = Some(("".into(), crate::query::MatchMode::Exact, "/x".into()));
    let relative_mask = [ResultMask::compile("REPORT.PDF", true, ResultMaskMode::Glob).unwrap()];
    assert_eq!(
        state
            .visible_result_mask_matches(
                &relative_mask,
                &[],
                SelectionTarget::Both,
                ResultMaskField::RelativePath
            )
            .collect::<Vec<_>>(),
        [&state.results[0].location]
    );
    let pdf = [ResultMask::compile("*.pdf", false, ResultMaskMode::Glob).unwrap()];
    assert_eq!(
        state
            .visible_result_mask_matches(&pdf, &[], SelectionTarget::Both, ResultMaskField::Name)
            .collect::<Vec<_>>(),
        [&state.results[0].location]
    );
    state.edit_result_selection_by_mask(
        &pdf,
        &[],
        SelectionTarget::Both,
        ResultMaskField::Name,
        GroupSelectionEdit::Add,
    );
    assert_eq!(state.visible_selected_result_count(), 1);
    assert!(state.selected_results.contains(&state.results[0].location));
    state.select_all_visible_results();
    state.edit_result_selection_by_mask(
        &pdf,
        &[],
        SelectionTarget::Both,
        ResultMaskField::Name,
        GroupSelectionEdit::Invert,
    );
    assert_eq!(state.visible_selected_result_count(), 1);
    assert!(state.selected_results.contains(&state.results[2].location));
    let masks = ["*.pdf", "report.*", "*.txt"]
        .map(|pattern| ResultMask::compile(pattern, false, ResultMaskMode::Glob).unwrap());
    assert_eq!(
        state
            .visible_result_mask_matches(&masks, &[], SelectionTarget::Both, ResultMaskField::Name)
            .collect::<Vec<_>>(),
        [&state.results[0].location, &state.results[2].location]
    );
    assert_eq!(
        state
            .visible_result_mask_matches(&masks, &pdf, SelectionTarget::Both, ResultMaskField::Name)
            .collect::<Vec<_>>(),
        [&state.results[2].location]
    );
    assert_eq!(
        state
            .visible_result_mask_matches(&[], &pdf, SelectionTarget::Both, ResultMaskField::Name)
            .collect::<Vec<_>>(),
        [&state.results[2].location]
    );
    let regex = [ResultMask::compile(r"^report[.]pdf$", false, ResultMaskMode::Regex).unwrap()];
    assert_eq!(
        state
            .visible_result_mask_matches(&regex, &[], SelectionTarget::Both, ResultMaskField::Name)
            .collect::<Vec<_>>(),
        [&state.results[0].location]
    );
    assert!(ResultMask::compile("[", true, ResultMaskMode::Regex).is_err());
    state.results.push(hit("Report[1]*.pdf", None));
    let exact = [ResultMask::compile("report[1]*.pdf", false, ResultMaskMode::Exact).unwrap()];
    assert_eq!(
        state
            .visible_result_mask_matches(&exact, &[], SelectionTarget::Both, ResultMaskField::Name)
            .collect::<Vec<_>>(),
        [&state.results[3].location]
    );
    state.results.pop();
    let mut folder = hit("folder.pdf", None);
    folder.entry.is_dir = true;
    state.results.push(folder);
    let case_sensitive = [ResultMask::compile("*.pdf", true, ResultMaskMode::Glob).unwrap()];
    state.edit_result_selection_by_mask(
        &case_sensitive,
        &[],
        SelectionTarget::Files,
        ResultMaskField::Name,
        GroupSelectionEdit::Add,
    );
    assert_eq!(state.visible_selected_result_count(), 1);
    state.edit_result_selection_by_mask(
        &case_sensitive,
        &[],
        SelectionTarget::Folders,
        ResultMaskField::Name,
        GroupSelectionEdit::Add,
    );
    assert_eq!(state.visible_selected_result_count(), 2);
    assert!(state.selected_results.contains(&state.results[3].location));
}

#[test]
fn inverting_visible_results_by_type_preserves_the_other_type() {
    use crate::panel::SelectionTarget;
    let mut folder = hit("folder", None);
    folder.entry.is_dir = true;
    let mut state = FindState {
        results: vec![hit("file", None), folder, hit("hidden", None)],
        ..FindState::default()
    };
    state.hide_result(state.results[2].location.clone());
    state.select_all_visible_results();
    state.invert_visible_result_selection_for(SelectionTarget::Files);
    assert_eq!(state.visible_selected_result_count(), 1);
    assert!(state.selected_results.contains(&state.results[1].location));
    state.invert_visible_result_selection_for(SelectionTarget::Folders);
    assert_eq!(state.visible_selected_result_count(), 0);
    state.invert_visible_result_selection_for(SelectionTarget::Files);
    assert_eq!(state.visible_selected_result_count(), 1);
    assert!(state.selected_results.contains(&state.results[0].location));
    use super::results::GroupSelectionEdit;
    state.edit_visible_result_selection_for(SelectionTarget::Folders, GroupSelectionEdit::Add);
    assert_eq!(state.visible_selected_result_count(), 2);
    state.edit_visible_result_selection_for(SelectionTarget::Files, GroupSelectionEdit::Remove);
    assert_eq!(state.visible_selected_result_count(), 1);
    assert!(state.selected_results.contains(&state.results[1].location));
}

#[test]
fn containing_folder_column_respects_explicit_visibility_across_sort_changes() {
    let mut state = FindState::default();
    assert!(!state.result_folders_visible());
    state.result_sort.field = crate::search_order::Field::ParentFolder;
    assert!(state.result_folders_visible());
    state.show_result_folders = Some(false);
    assert!(!state.result_folders_visible());
    state.show_result_folders = Some(true);
    state.result_sort.field = crate::search_order::Field::Name;
    assert!(state.result_folders_visible());
}

fn json_state() -> FindState {
    let root = if cfg!(windows) {
        PathBuf::from(r"C:\x")
    } else {
        PathBuf::from("/x")
    };
    let mut state = FindState {
        root: root.clone(),
        expression: "name:report".into(),
        result_copy_format: FindCopyFormat::DetailsJson,
        result_complete: true,
        ran: true,
        scanned: 8,
        matched: 3,
        search_source: "Indexed snapshot".into(),
        results: vec![
            hit("report-a", None),
            hit("report-hidden", None),
            hit("bundle.zip!/report-a", None),
        ],
        ..Default::default()
    };
    for hit in &mut state.results {
        hit.entry.path = root.join(&hit.entry.name);
        hit.location = crate::search::SearchLocation::Native(hit.entry.path.clone());
    }
    state.results[2].location = crate::search::SearchLocation::ArchiveMember {
        archive: root.join("bundle.zip"),
        member: "report-a".into(),
        index: 7,
    };
    state.results[0].explanation = crate::search::MatchExplanation {
        first_match_text: None,
        total_score: 42,
        occurrences: None,
        components: vec![crate::search::MatchComponent {
            position: None,
            line_context: None,
            field: "name",
            detail: "пример\n".into(),
            score: 42,
            matched_ranges: vec![(0, 3)],
        }],
    };
    state.last_query = Some(("name:report".into(), state.mode, state.root.clone()));
    state
}
#[test]
fn created_report_preserves_exact_native_times_without_archive_fallback() {
    let mut state = json_state();
    for (value, expected) in [
        (None, None),
        (Some(SystemTime::UNIX_EPOCH), Some("1970-01-01T00:00:00Z")),
        (
            Some(SystemTime::UNIX_EPOCH - std::time::Duration::from_millis(500)),
            Some("1969-12-31T23:59:59.500Z"),
        ),
    ] {
        state.results[0].entry.created = value;
        state.results[2].entry.created = value;
        let (text, _) = state
            .result_json(SystemTime::now(), false)
            .unwrap()
            .unwrap();
        let r: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(r["rows"][0]["created_utc"].as_str(), expected);
        assert!(r["rows"][2]["created_utc"].is_null());
    }
}

#[test]
fn changed_report_preserves_exact_native_times_without_archive_fallback() {
    let mut state = json_state();
    for (value, expected) in [
        (None, None),
        (Some(SystemTime::UNIX_EPOCH), Some("1970-01-01T00:00:00Z")),
        (
            Some(SystemTime::UNIX_EPOCH - std::time::Duration::from_millis(500)),
            Some("1969-12-31T23:59:59.500Z"),
        ),
    ] {
        state.results[0].entry.changed = value;
        state.results[2].entry.changed = value;
        let (text, _) = state
            .result_json(SystemTime::now(), false)
            .unwrap()
            .unwrap();
        let r: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(r["rows"][0]["changed_utc"].as_str(), expected);
        assert!(r["rows"][2]["changed_utc"].is_null());
    }
}

#[test]
fn metric_query_report_preserves_zero_full_width_and_unknown_values() {
    let mut state = json_state();
    for value in [Some(0), Some(u64::MAX), None] {
        state.result_copy_format = FindCopyFormat::DetailsJson;
        state.results[0].entry.allocated_size = value;
        state.results[0].entry.hard_links = value;
        state.results[0].entry.owner_uid = value;
        state.results[0].entry.owner_gid = value;
        let (text, _) = state
            .result_json(SystemTime::now(), false)
            .unwrap()
            .unwrap();
        let report: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(report["rows"][0]["allocated_bytes"].as_u64(), value);
        assert_eq!(report["rows"][0]["hard_links"].as_u64(), value);
        assert_eq!(report["rows"][0]["owner_uid"].as_u64(), value);
        assert_eq!(report["rows"][0]["owner_gid"].as_u64(), value);

        state.result_copy_format = FindCopyFormat::DetailsJsonLines;
        let (lines, _) = state.prepare_result_copy(SystemTime::now(), false).unwrap();
        let row: serde_json::Value = serde_json::from_str(lines.lines().nth(1).unwrap()).unwrap();
        assert_eq!(row["owner_uid"].as_u64(), value);
        assert_eq!(row["owner_gid"].as_u64(), value);
    }
}

#[test]
fn search_json_uses_applied_context_and_distinct_locations_in_visible_selected_order() {
    let now = SystemTime::now();
    let mut state = json_state();
    state.hide_result(state.results[1].location.clone());
    state.select_result(state.results[2].location.clone(), false, now);
    state.results[0].entry.modified =
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(1 << 43));
    state.expression = "type:invalid".into();
    state.root = "/another".into();
    state.mode = crate::query::MatchMode::Regex;
    state.pending_rerun = true;
    let (text, count) = state.result_json(now, false).unwrap().unwrap();
    let full: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(count, 2);
    assert_eq!(full["context"]["expression"], "name:report");
    assert_eq!(full["context"]["mode"], "Exact");
    assert_eq!(
        full["root"]["text"],
        state.last_query.as_ref().unwrap().2.to_str().unwrap()
    );
    assert_eq!(full["context"]["source"], "Indexed snapshot");
    assert_eq!(full["context"]["received_rows"], 3);
    assert_eq!(full["context"]["visible_rows"], 2);
    assert_eq!(full["context"]["visible_selected_rows"], 1);
    assert_eq!(full["context"]["draft_differs"], true);
    assert_eq!(full["context"]["pending_rerun"], true);
    assert_eq!(full["partial"], false);
    assert_eq!(full["rows"][0]["location"]["kind"], "native");
    assert!(full["rows"][0]["modified_utc"].is_null());
    assert_eq!(full["rows"][0]["score"], 42);
    assert_eq!(full["rows"][0]["explanation"][0]["detail"], "пример\n");
    assert_eq!(
        full["rows"][0]["explanation"][0]["matched_character_ranges"],
        serde_json::json!([[0, 3]])
    );
    assert_eq!(full["rows"][1]["location"]["kind"], "archive_member");
    assert_eq!(full["rows"][1]["location"]["member"]["text"], "report-a");
    assert_eq!(full["rows"][1]["location"]["index"], 7);
    assert!(full["rows"][1]["native_id"].is_null());
    let (text, count) = state.result_json(now, true).unwrap().unwrap();
    let selected: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(count, 1);
    assert_eq!(selected["scope"], "visible_selected_results");
    assert_eq!(selected["rows"][0]["location"], full["rows"][1]["location"]);
}
#[test]
fn search_json_marks_partial_and_can_export_an_empty_completed_query() {
    let now = SystemTime::now();
    let mut state = json_state();
    state.results.clear();
    state.matched = 0;
    let (text, count) = state.prepare_result_copy(now, false).unwrap();
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(count, 0);
    assert_eq!(report["rows"], serde_json::json!([]));
    assert_eq!(report["partial"], false);
    assert!(state.result_json(now, true).unwrap().is_none());
    for reason in 0..4 {
        state.result_complete = reason != 0;
        state.truncated = reason == 1;
        state.content_skipped = usize::from(reason == 2);
        state.archive_error = (reason == 3).then(|| "bad archive".into());
        let (text, _) = state.result_json(now, false).unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text).unwrap()["partial"],
            true
        );
    }
    state.last_query = None;
    assert!(state.prepare_result_copy(now, false).is_none());
    assert!(
        state
            .result_action_error
            .as_ref()
            .unwrap()
            .contains("applied query")
    );
}
#[test]
fn search_json_is_bounded_and_reports_refusal_before_a_clipboard_value_exists() {
    let now = SystemTime::now();
    let mut state = json_state();
    state.results[0].entry.name = "x".repeat(1024 * 1024 + 1);
    assert!(state.prepare_result_copy(now, false).is_none());
    assert!(
        state
            .result_action_error
            .as_ref()
            .unwrap()
            .contains("1 MiB")
    );
    state.results[0].entry.name = "=formula,\"\n\t".into();
    let (text, count) = state.prepare_result_copy(now, false).unwrap();
    assert_eq!(count, 3);
    assert!(state.result_action_error.is_none());
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&text).unwrap()["rows"][0]["display_name"],
        state.results[0].entry.name
    );
    state.results[2].location = crate::search::SearchLocation::ArchiveMember {
        archive: "/x/bundle.zip".into(),
        member: "../escape".into(),
        index: 7,
    };
    assert!(state.prepare_result_copy(now, false).is_none());
    assert!(
        state
            .result_action_error
            .as_ref()
            .unwrap()
            .contains("traversal")
    );
    state.results[2].location = crate::search::SearchLocation::Native("/different".into());
    assert!(state.prepare_result_copy(now, false).is_none());
}
#[cfg(unix)]
#[test]
fn search_json_preserves_non_utf8_path_bytes_without_replacement_and_ties_by_location() {
    use std::os::unix::ffi::OsStringExt;
    let mut state = json_state();
    let raw = PathBuf::from(std::ffi::OsString::from_vec(b"/x/raw\xff\n.txt".to_vec()));
    state.results[0].entry.path = raw.clone();
    state.results[0].location = crate::search::SearchLocation::Native(raw);
    state.results[0].identity = crate::search::FileIdentity::Native {
        volume: u64::MAX,
        file: u64::MAX - 1,
    };
    state.results[1].identity = state.results[0].identity.clone();
    let (text, _) = state
        .result_json(SystemTime::now(), false)
        .unwrap()
        .unwrap();
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        report["rows"][0]["native_id"]["device_id"].as_u64(),
        Some(u64::MAX)
    );
    assert_eq!(
        report["rows"][0]["native_id"]["file_id"].as_u64(),
        Some(u64::MAX - 1)
    );
    assert_eq!(
        report["rows"][0]["location"]["path"],
        serde_json::json!({"encoding":"unix_bytes_hex","hex":"2f782f726177ff0a2e747874"})
    );
    state.select_result(state.results[0].location.clone(), false, SystemTime::now());
    state.select_result(state.results[1].location.clone(), false, SystemTime::now());
    let (text, count) = state.result_json(SystemTime::now(), true).unwrap().unwrap();
    assert_eq!(count, 2);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&text).unwrap()["exported_rows"],
        2
    );
}

#[test]
fn exclusion_editor_lines_become_trimmed_paths() {
    let state = FindState {
        index_exclusions: "  /a/node_modules \n\n/b\n   ".to_string(),
        ..FindState::default()
    };
    assert_eq!(
        state.exclusion_paths(),
        [PathBuf::from("/a/node_modules"), PathBuf::from("/b")]
    );
}

#[test]
fn replay_and_root_change_reset_the_index_rerun() {
    let mut state = FindState {
        history_open: true,
        index_rerun_after_build: true,
        ..FindState::default()
    };
    state.replay(
        crate::search::QueryHistoryEntry {
            expression: "report".to_string(),
            mode: crate::query::MatchMode::default(),
            root: PathBuf::from("/docs"),
            result_limit: Some(25),
            result_count: 3,
            scanned: 10,
            duration_ms: 5,
            last_run: 1,
        },
        "/docs/tmp".to_string(),
    );
    assert_eq!(state.expression, "report");
    assert_eq!(state.result_limit, 25);
    assert_eq!(state.root, PathBuf::from("/docs"));
    assert_eq!(state.index_exclusions, "/docs/tmp");
    assert!(!state.history_open && !state.index_rerun_after_build);

    state.index_rerun_after_build = true;
    state.change_root(PathBuf::from("/other"), String::new());
    assert_eq!(state.root, PathBuf::from("/other"));
    assert!(!state.index_rerun_after_build);
}

#[test]
fn failed_restart_retires_the_previous_search_run() {
    let root = crate::testutil::TempDir::new();
    let engine = crate::search::SearchEngine::default();
    let run = engine
        .start(
            root.path().to_path_buf(),
            crate::query::Query::default(),
            10,
            std::sync::Arc::new(|| {}),
        )
        .unwrap();
    let mut state = FindState {
        run: Some(run),
        pending_rerun: true,
        ..FindState::default()
    };

    fail_find_search_start(&mut state, "provider refused".to_string());

    assert!(!state.searching());
    assert!(!state.pending_rerun);
    assert_eq!(state.error.as_deref(), Some("provider refused"));
    engine.cancel();
}

#[test]
fn removing_a_predicate_rewrites_the_expression() {
    let mut state = FindState::default();
    assert!(!state.remove_predicate(0), "an empty query has no chips");
    state.expression = "name:report path:docs".to_string();
    assert!(!state.remove_predicate(2));
    assert!(state.remove_predicate(0));
    let query = state.build_query().unwrap();
    assert_eq!(
        query.predicates,
        [crate::query::Predicate::PathContains("docs".to_string())]
    );
}

fn hit(name: &str, modified: Option<SystemTime>) -> crate::search::SearchHit {
    let path = PathBuf::from(format!("/x/{name}"));
    crate::search::SearchHit {
        entry: crate::panel::FileEntry {
            symlink: None,
            permissions: None,
            allocated_size: None,
            hard_links: None,
            owner_uid: None,
            owner_gid: None,
            accessed: None,
            created: None,
            accessed_str: "Unavailable".into(),
            created_str: "Unavailable".into(),
            changed: None,
            changed_str: "Unavailable".into(),
            name: name.to_string(),
            name_lower: name.to_lowercase(),
            sort_key: crate::panel::diacritic_sort_key(&name.to_lowercase()),
            path: path.clone(),
            identity: crate::panel::ListingIdentity::Unavailable,
            is_dir: false,
            size: 1,
            extension: String::new(),
            modified,
            modified_str: String::new(),
            size_str: String::new(),
        },
        identity: crate::search::FileIdentity::Native { volume: 1, file: 1 },
        accessed: None,
        explanation: crate::search::MatchExplanation::default(),
        location: crate::search::SearchLocation::Native(path),
    }
}

#[test]
fn highlighted_background_tab_target_uses_visible_order_and_archive_container() {
    let now = SystemTime::now();
    let mut archived = hit("member.txt", Some(now));
    let archive = PathBuf::from("/bundle.zip");
    archived.location = crate::search::SearchLocation::ArchiveMember {
        archive: archive.clone(),
        member: PathBuf::from("member.txt"),
        index: 0,
    };
    let mut state = FindState {
        results: vec![hit("hidden", None), archived],
        ..FindState::default()
    };
    assert!(state.highlighted_result_target(now).is_none());
    state.hide_result(state.results[0].location.clone());
    for pivot in crate::search::TimePivot::ALL {
        state.time_pivot = pivot;
        state.highlighted_result = Some(0);
        assert_eq!(state.highlighted_result_target(now), Some(archive.clone()));
    }
    state.highlighted_result = Some(1);
    assert!(state.highlighted_result_target(now).is_none());
    state.hide_result(state.results[1].location.clone());
    state.highlighted_result = Some(0);
    assert!(state.highlighted_result_target(now).is_none());
}

#[test]
fn context_selection_tracks_visible_locations_and_ignores_hidden_targets() {
    let now = SystemTime::now();
    let mut state = FindState {
        results: vec![
            hit("one.txt", None),
            hit("hard.txt", None),
            hit("hidden.txt", None),
        ],
        ..FindState::default()
    };
    let one = state.results[0].location.clone();
    let other = state.results[1].location.clone();
    let hidden = state.results[2].location.clone();
    state.select_all_visible_results();
    state.hide_result(hidden.clone());
    assert!(state.select_only_result(other.clone(), now));
    assert_eq!(
        state.selected_results,
        std::collections::HashSet::from([other.clone()])
    );
    assert_eq!(state.highlighted_result, Some(1));
    assert_eq!(state.result_selection_anchor, Some(other.clone()));
    assert!(!state.select_only_result(hidden, now));
    assert!(!state.select_only_result(
        crate::search::SearchLocation::Native(PathBuf::from("/missing")),
        now
    ));
    assert_eq!(
        state.selected_results,
        std::collections::HashSet::from([other])
    );
    state.results.swap(0, 1);
    assert!(state.select_only_result(one.clone(), now));
    assert_eq!(
        state.selected_results,
        std::collections::HashSet::from([one])
    );
    assert_eq!(state.highlighted_result, Some(1));
}

#[test]
fn find_relative_paths_bind_applied_root_and_preserve_members_view_and_selection() {
    let now = SystemTime::now();
    let mut state = FindState {
        root: "/draft/elsewhere".into(),
        last_query: Some(("".into(), crate::query::MatchMode::Exact, "/x".into())),
        result_copy_format: FindCopyFormat::RelativePaths,
        results: vec![
            hit("nested/файл.txt", None),
            hit("bundle.zip!/ignored", None),
            hit("hidden.txt", None),
        ],
        ..Default::default()
    };
    state.results[1].location = crate::search::SearchLocation::ArchiveMember {
        archive: "/x/packs/bundle.zip".into(),
        member: "deep/member.txt".into(),
        index: 7,
    };
    state
        .hidden_results
        .insert(state.results[2].location.clone());
    state
        .selected_results
        .insert(state.results[1].location.clone());
    state.result_sort = crate::search_order::Sort {
        field: crate::search_order::Field::Rank,
        descending: true,
    };
    assert_eq!(
        state.prepare_result_copy(now, false),
        Some((
            "packs/bundle.zip!/deep/member.txt\nnested/файл.txt".into(),
            2
        ))
    );
    assert_eq!(
        state.prepare_result_copy(now, true),
        Some(("packs/bundle.zip!/deep/member.txt".into(), 1))
    );
    assert_eq!(state.root, PathBuf::from("/draft/elsewhere"));
    assert_eq!(state.selected_results.len(), 1);
    state.results[0].location = crate::search::SearchLocation::Native("/x".into());
    assert_eq!(
        state.prepare_result_copy(now, false),
        Some(("packs/bundle.zip!/deep/member.txt\n.".into(), 2))
    );
    state.selected_results.clear();
    assert!(state.prepare_result_copy(now, true).is_none());
    state.results[0].location = crate::search::SearchLocation::Native("/x/line\nbreak.txt".into());
    assert_eq!(
        state.prepare_result_copy(now, false),
        Some((
            "packs/bundle.zip!/deep/member.txt\nline\\nbreak.txt".into(),
            2
        ))
    );
}
#[test]
fn find_relative_paths_refuse_unbound_outside_and_traversing_rows_atomically() {
    let now = SystemTime::now();
    let mut state = FindState {
        result_copy_format: FindCopyFormat::RelativePaths,
        results: vec![hit("good.txt", None), hit("second.txt", None)],
        ..Default::default()
    };
    assert!(state.prepare_result_copy(now, false).is_none());
    assert!(
        state
            .result_action_error
            .as_ref()
            .unwrap()
            .contains("applied search root")
    );
    state.last_query = Some(("".into(), crate::query::MatchMode::Exact, "/x".into()));
    for path in ["/xy/other", "/x/../outside"] {
        state.results[1].location = crate::search::SearchLocation::Native(path.into());
        assert!(state.prepare_result_copy(now, false).is_none());
        assert!(state.result_action_error.is_some());
    }
    state.results[1].location = crate::search::SearchLocation::ArchiveMember {
        archive: "/x/a.zip".into(),
        member: "../bad".into(),
        index: 0,
    };
    assert!(state.prepare_result_copy(now, false).is_none());
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        state.results[1].location = crate::search::SearchLocation::Native(PathBuf::from(
            std::ffi::OsString::from_vec(b"/x/\xff".to_vec()),
        ));
        assert!(state.prepare_result_copy(now, false).is_none());
        assert!(
            state
                .result_action_error
                .as_ref()
                .unwrap()
                .contains("UTF-8")
        );
    }
    state.results[1].location = crate::search::SearchLocation::Native("/x/second.txt".into());
    assert_eq!(
        state.prepare_result_copy(now, false),
        Some(("good.txt\nsecond.txt".into(), 2))
    );
    assert!(state.result_action_error.is_none());
}

#[test]
fn find_parent_folders_deduplicate_real_targets_in_visible_order() {
    let now = SystemTime::now();
    let mut state = FindState {
        result_copy_format: FindCopyFormat::ParentFolders,
        results: vec![
            hit("first/a", None),
            hit("first/b", None),
            hit("second/c", None),
            hit("hidden/d", None),
            hit("bundle.zip!/one", None),
            hit("bundle.zip!/two", None),
            hit("folder", None),
        ],
        ..Default::default()
    };
    for index in [4, 5] {
        state.results[index].location = crate::search::SearchLocation::ArchiveMember {
            archive: PathBuf::from("/packs/bundle.zip"),
            member: PathBuf::from(index.to_string()),
            index,
        };
    }
    state.results[6].entry.is_dir = true;
    state.hide_result(state.results[3].location.clone());
    assert_eq!(
        state.visible_result_paths_clipboard(now),
        Some(("/x/first\n/x/second\n/packs\n/x".into(), 4))
    );
    state.selected_results.extend([
        state.results[1].location.clone(),
        state.results[4].location.clone(),
    ]);
    assert_eq!(
        state.selected_result_paths_clipboard(now),
        Some(("/x/first\n/packs".into(), 2))
    );
    state.selected_results.clear();
    assert!(state.selected_result_paths_clipboard(now).is_none());
    state.results = vec![hit("root", None)];
    state.results[0].location = crate::search::SearchLocation::Native(PathBuf::from("/"));
    assert!(state.visible_result_paths_clipboard(now).is_none());
}

#[test]
fn find_names_without_extensions_preserve_members_dotfiles_order_and_selection() {
    let now = SystemTime::now();
    let mut state = FindState {
        result_copy_format: FindCopyFormat::NamesWithoutExtension,
        results: vec![
            hit(".env", None),
            hit("archive.tar.gz", None),
            hit("hidden.txt", None),
            hit("folder.with.dots", None),
            hit("bundle.zip!/name.txt", None),
            hit("name.md", None),
            hit("line\nname.txt", None),
            hit("ёж.文.txt", None),
        ],
        ..Default::default()
    };
    state.results[3].entry.is_dir = true;
    state.results[4].location = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/bundles/container.zip"),
        member: PathBuf::from("name.txt"),
        index: 0,
    };
    state.hide_result(state.results[2].location.clone());
    assert_eq!(
        state.visible_result_paths_clipboard(now),
        Some((
            ".env\narchive.tar\nfolder.with\nname\nname\nline\\nname\nёж.文".into(),
            7
        ))
    );
    state.selected_results.extend([
        state.results[4].location.clone(),
        state.results[5].location.clone(),
    ]);
    assert_eq!(
        state.selected_result_paths_clipboard(now),
        Some(("name\nname".into(), 2))
    );
    state.selected_results.clear();
    assert!(state.selected_result_paths_clipboard(now).is_none());
    state.results.clear();
    assert!(state.visible_result_paths_clipboard(now).is_none());
}

#[test]
fn find_file_urls_preserve_visible_selection_order_and_real_archive_containers() {
    let now = SystemTime::now();
    let mut state = FindState {
        result_copy_format: FindCopyFormat::FileUrls,
        results: vec![
            hit("a b#?%.txt", None),
            hit("hidden.txt", None),
            hit("bundle.zip!/one.txt", None),
            hit("bundle.zip!/two.txt", None),
        ],
        ..Default::default()
    };
    for (index, member) in [(2, "one.txt"), (3, "two.txt")] {
        state.results[index].location = crate::search::SearchLocation::ArchiveMember {
            archive: PathBuf::from("/x/a b.zip"),
            member: PathBuf::from(member),
            index,
        };
    }
    let hidden = state.results[1].location.clone();
    state.hide_result(hidden);
    let is_archive_member = |hit: &crate::search::SearchHit| {
        matches!(
            hit.location,
            crate::search::SearchLocation::ArchiveMember { .. }
        )
    };
    assert_eq!(
        state.group_paths_clipboard(now, false, is_archive_member),
        Some(("/x/bundle.zip!/one.txt\n/x/bundle.zip!/two.txt".into(), 2))
    );
    assert_eq!(
        state.group_paths_clipboard(now, true, is_archive_member),
        Some(("file:///x/a%20b.zip\nfile:///x/a%20b.zip".into(), 2))
    );
    assert!(state.selected_results.is_empty());
    assert_eq!(
        state.visible_result_paths_clipboard(now),
        Some((
            "file:///x/a%20b%23%3F%25.txt\nfile:///x/a%20b.zip\nfile:///x/a%20b.zip".into(),
            3
        ))
    );
    state
        .selected_results
        .insert(state.results[3].location.clone());
    assert_eq!(
        state.selected_result_paths_clipboard(now),
        Some(("file:///x/a%20b.zip".into(), 1))
    );
    state.selected_results.clear();
    assert!(state.selected_result_paths_clipboard(now).is_none());
    state.results.clear();
    assert!(state.visible_result_paths_clipboard(now).is_none());
}

#[cfg(unix)]
#[test]
fn find_file_urls_preserve_raw_name_bytes_controls_and_relative_targets() {
    use std::os::unix::ffi::OsStringExt;
    let now = SystemTime::now();
    let mut raw = hit("raw", None);
    let path = PathBuf::from(std::ffi::OsString::from_vec(b"/x/raw\xff\n\t.txt".to_vec()));
    raw.entry.path = path.clone();
    raw.location = crate::search::SearchLocation::Native(path);
    let mut state = FindState {
        result_copy_format: FindCopyFormat::FileUrls,
        results: vec![raw],
        ..Default::default()
    };
    assert_eq!(
        state.visible_result_paths_clipboard(now),
        Some(("file:///x/raw%FF%0A%09.txt".into(), 1))
    );
    let relative = PathBuf::from("relative file.txt");
    state.results[0].entry.path = relative.clone();
    state.results[0].location = crate::search::SearchLocation::Native(relative);
    let (text, count) = state.visible_result_paths_clipboard(now).unwrap();
    assert!(text.starts_with("file:///"));
    assert!(text.ends_with("/relative%20file.txt"));
    assert_eq!(count, 1);
}

#[test]
fn find_details_csv_copies_visible_or_selected_metadata_in_display_order() {
    let now = SystemTime::now();
    let mut state = FindState {
        result_copy_format: FindCopyFormat::DetailsCsv,
        results: vec![
            hit("same.txt", None),
            hit("hidden.txt", None),
            hit("bundle.zip!/same.txt", None),
        ],
        ..FindState::default()
    };
    state.results[2].entry.name = "same.txt".into();
    state.results[2].entry.name_lower = "same.txt".into();
    state.results[2].entry.sort_key = "same.txt".into();
    state.results[2].location = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/x/bundle.zip"),
        member: PathBuf::from("same.txt"),
        index: 0,
    };
    state.hide_result(state.results[1].location.clone());
    let (text, count) = state.visible_result_paths_clipboard(now).unwrap();
    assert_eq!(count, 2);
    assert_eq!(
        text,
        "Path,Name,Kind,Size (bytes),Modified\n/x/same.txt,same.txt,file,1,\n/x/bundle.zip!/same.txt,same.txt,file,1,\n"
    );
    state.select_result(state.results[2].location.clone(), false, now);
    assert_eq!(
        state.selected_result_paths_clipboard(now),
        Some((
            "Path,Name,Kind,Size (bytes),Modified\n/x/bundle.zip!/same.txt,same.txt,file,1,\n"
                .into(),
            1
        ))
    );
    state.results.swap(0, 2);
    assert!(
        state
            .visible_result_paths_clipboard(now)
            .unwrap()
            .0
            .starts_with("Path,Name,Kind,Size (bytes),Modified\n/x/bundle.zip!/same.txt,")
    );
    state.clear_result_selection();
    assert!(state.selected_result_paths_clipboard(now).is_none());
}

#[test]
fn find_copy_formats_preserve_names_and_parse_as_literal_shell_arguments() {
    let now = SystemTime::now();
    let mut state = FindState {
        results: vec![
            hit("it's $(printf HACK)\nfile.txt", None),
            hit("hidden.txt", None),
            hit("bundle.zip!/a.txt", None),
        ],
        ..FindState::default()
    };
    state.results[2].location = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/x/archive space.zip"),
        member: PathBuf::from("a.txt"),
        index: 0,
    };
    state.select_all_visible_results();
    state.hide_result(state.results[1].location.clone());
    state.result_copy_format = FindCopyFormat::Names;
    assert_eq!(
        state.selected_result_paths_clipboard(now),
        Some(("it's $(printf HACK)\\nfile.txt\na.txt".into(), 2))
    );
    state.result_copy_format = FindCopyFormat::ShellArguments;
    let (text, count) = state.selected_result_paths_clipboard(now).unwrap();
    assert_eq!(count, 2);
    assert_eq!(
        text,
        "'/x/it'\\''s $(printf HACK)\nfile.txt' '/x/archive space.zip'"
    );
    #[cfg(unix)]
    {
        let script = format!("set -- {text}; printf '%s\\0' \"$@\"");
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            output.stdout,
            b"/x/it's $(printf HACK)\nfile.txt\0/x/archive space.zip\0"
        );
    }
    state.result_copy_format = FindCopyFormat::Paths;
    assert!(
        state
            .selected_result_paths_clipboard(now)
            .unwrap()
            .0
            .ends_with("/x/bundle.zip!/a.txt")
    );
    state.clear_result_selection();
    assert!(state.selected_result_paths_clipboard(now).is_none());
    assert_eq!(state.visible_result_paths_clipboard(now).unwrap().1, 2);
}

#[test]
fn remembered_find_selection_is_root_bound_and_restores_only_current_visible_locations() {
    let now = SystemTime::now();
    let mut state = FindState {
        root: PathBuf::from("/x"),
        results: vec![
            hit("a.txt", None),
            hit("hard.txt", None),
            hit("hidden.txt", None),
            hit("bundle.zip!/a.txt", None),
        ],
        ..FindState::default()
    };
    state.last_query = Some((String::new(), state.mode, state.root.clone()));
    let a = state.results[0].location.clone();
    let hard = state.results[1].location.clone();
    let archive = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/x/bundle.zip"),
        member: PathBuf::from("a.txt"),
        index: 0,
    };
    state.results[3].location = archive.clone();
    let mut duplicate = state.results[3].clone();
    duplicate.location = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/x/bundle.zip"),
        member: PathBuf::from("a.txt"),
        index: 1,
    };
    state.results.push(duplicate);
    assert!(!state.remember_result_selection());
    assert!(!state.restore_result_selection());
    state.select_result(a.clone(), false, now);
    state.select_result(archive.clone(), false, now);
    assert!(state.remember_result_selection());
    assert_eq!(state.restorable_result_selection_count(), 2);
    state.hide_result(archive.clone());
    state.clear_result_selection();
    state.select_result(hard.clone(), false, now);
    use super::state::ResultSelectionSetEdit;
    assert!(state.apply_remembered_result_selection(ResultSelectionSetEdit::Add));
    assert_eq!(state.selected_results, [a.clone(), hard.clone()].into());
    assert!(state.apply_remembered_result_selection(ResultSelectionSetEdit::Subtract));
    assert_eq!(state.selected_results, [hard.clone()].into());
    assert!(state.apply_remembered_result_selection(ResultSelectionSetEdit::Add));
    assert!(state.apply_remembered_result_selection(ResultSelectionSetEdit::Intersect));
    assert_eq!(state.selected_results, [a.clone()].into());
    assert!(state.restore_result_selection());
    assert_eq!(
        state.selected_results,
        std::collections::HashSet::from([a.clone()])
    );
    assert!(state.result_selection_anchor.is_none());
    state.restore_hidden_results();
    assert_eq!(state.restorable_result_selection_count(), 2);
    assert!(state.restore_result_selection());
    assert_eq!(state.selected_results.len(), 2);
    // A refined query no longer returns the native remembered path.
    state.results.retain(|hit| hit.location != a);
    state.clear_result_selection();
    assert!(state.restore_result_selection());
    assert_eq!(
        state.selected_results,
        std::collections::HashSet::from([archive.clone()])
    );
    state.results.push(hit("a.txt", None));
    assert_eq!(
        state.selected_results.len(),
        1,
        "later hits are not auto-selected"
    );
    assert!(state.restore_result_selection());
    assert_eq!(state.selected_results.len(), 2);
    state.root = PathBuf::from("/other");
    assert_eq!(state.restorable_result_selection_count(), 0);
    let before = state.selected_results.clone();
    assert!(!state.restore_result_selection());
    assert_eq!(state.selected_results, before);
    // Remembering again replaces the one snapshot, including its root.
    state.clear_result_selection();
    state.select_result(hard, false, now);
    assert!(
        !state.remember_result_selection(),
        "old results cannot be rebound before the new-root search starts"
    );
    state.last_query = Some((String::new(), state.mode, state.root.clone()));
    assert!(state.remember_result_selection());
    state.root = PathBuf::from("/x");
    assert_eq!(state.restorable_result_selection_count(), 0);
    state.clear_result_selection();
    assert!(!state.remember_result_selection());
    assert_eq!(
        state.remembered_result_selection.as_ref().unwrap().root,
        PathBuf::from("/other")
    );
}

#[test]
fn bulk_visible_result_selection_excludes_hidden_and_tracks_streamed_locations() {
    let now = SystemTime::now();
    let mut state = FindState {
        results: vec![
            hit("a.txt", None),
            hit("hard.txt", None),
            hit("hidden.txt", None),
            hit("bundle.zip!/a.txt", None),
        ],
        ..FindState::default()
    };
    let hidden = state.results[2].location.clone();
    state.hide_result(hidden.clone());
    state.results[3].location = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/x/bundle.zip"),
        member: PathBuf::from("a.txt"),
        index: 0,
    };
    let mut duplicate = state.results[3].clone();
    duplicate.location = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/x/bundle.zip"),
        member: PathBuf::from("a.txt"),
        index: 1,
    };
    state.results.push(duplicate);
    state.select_result(state.results[0].location.clone(), false, now);
    state.highlighted_result = Some(1);
    state.invert_visible_result_selection_for(crate::panel::SelectionTarget::Both);
    assert_eq!(state.visible_selected_result_count(), 3);
    assert!(!state.selected_results.contains(&state.results[0].location));
    assert!(!state.selected_results.contains(&hidden));
    assert!(state.result_selection_anchor.is_none());
    assert_eq!(state.highlighted_result, Some(1));
    state.invert_visible_result_selection_for(crate::panel::SelectionTarget::Both);
    assert_eq!(state.visible_selected_result_count(), 1);
    state.select_all_visible_results();
    assert_eq!(state.visible_selected_result_count(), 4);
    assert_eq!(state.selected_results.len(), 4);
    assert_eq!(state.selected_result_paths_clipboard(now).unwrap().1, 4);
    state.results.swap(0, 4);
    state.results.push(hit("streamed.txt", None));
    assert_eq!(
        state.visible_selected_result_count(),
        4,
        "selection is a snapshot, not a sticky mode"
    );
    state.invert_visible_result_selection_for(crate::panel::SelectionTarget::Both);
    assert_eq!(
        state.selected_result_paths_clipboard(now),
        Some(("/x/streamed.txt".into(), 1))
    );
    state.restore_hidden_results();
    assert!(!state.selected_results.contains(&hidden));
    state.select_all_visible_results();
    assert_eq!(state.visible_selected_result_count(), 6);
    for hit in &state.results {
        state.hidden_results.insert(hit.location.clone());
    }
    state.select_all_visible_results();
    assert!(state.selected_results.is_empty());
    state.invert_visible_result_selection_for(crate::panel::SelectionTarget::Both);
    assert!(state.selected_results.is_empty());
    state.results.clear();
    state.invert_visible_result_selection_for(crate::panel::SelectionTarget::Both);
    assert!(state.selected_results.is_empty());
}

#[test]
fn selected_search_tab_targets_preserve_visible_order_and_archive_containers() {
    let now = SystemTime::now();
    let mut state = FindState {
        results: vec![
            hit("a.txt", None),
            hit("bundle.zip!/a.txt", None),
            hit("bundle.zip!/b.txt", None),
            hit("hidden.txt", None),
        ],
        ..FindState::default()
    };
    let archive = PathBuf::from("/x/bundle.zip");
    for (index, name) in [(1, "a.txt"), (2, "b.txt")] {
        state.results[index].location = crate::search::SearchLocation::ArchiveMember {
            archive: archive.clone(),
            member: PathBuf::from(name),
            index,
        };
    }
    state
        .selected_results
        .extend(state.results.iter().map(|hit| hit.location.clone()));
    state.hide_result(state.results[3].location.clone());
    assert_eq!(
        state.selected_result_tab_targets(now),
        [PathBuf::from("/x/a.txt"), archive.clone(), archive.clone()]
    );
    state.results.swap(0, 2);
    assert_eq!(
        state.selected_result_tab_targets(now),
        [archive.clone(), archive, PathBuf::from("/x/a.txt")]
    );
    state.clear_result_selection();
    assert!(state.selected_result_tab_targets(now).is_empty());
}

#[test]
fn hide_selected_search_results_is_atomic_by_location_and_restorable() {
    let now = SystemTime::now();
    let mut state = FindState {
        results: vec![
            hit("a.txt", None),
            hit("hard.txt", None),
            hit("bundle.zip!/a.txt", None),
        ],
        matched: 3,
        scanned: 5,
        ..FindState::default()
    };
    let a = state.results[0].location.clone();
    let unselected_hard_link = state.results[1].location.clone();
    let archive = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/x/bundle.zip"),
        member: PathBuf::from("a.txt"),
        index: 0,
    };
    state.results[2].location = archive.clone();
    let mut duplicate = state.results[2].clone();
    let duplicate_location = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/x/bundle.zip"),
        member: PathBuf::from("a.txt"),
        index: 1,
    };
    duplicate.location = duplicate_location.clone();
    state.results.push(duplicate);
    state.select_result(a.clone(), false, now);
    state.select_result(archive.clone(), false, now);
    state.explanation_open = Some(explain_key(&state.results[2]));
    state.highlighted_result = Some(2);
    state.highlight_scroll_pending = true;
    assert_eq!(state.hide_selected_results(), 2);
    assert_eq!(state.visible_result_order(now), [1, 3]);
    assert!(!state.hidden_results.contains(&unselected_hard_link));
    assert!(!state.hidden_results.contains(&duplicate_location));
    assert!(state.selected_results.is_empty());
    assert!(state.result_selection_anchor.is_none());
    assert!(state.explanation_open.is_none());
    assert!(state.highlighted_result.is_none());
    assert!(!state.highlight_scroll_pending);
    assert_eq!(
        (state.results.len(), state.matched, state.scanned),
        (4, 3, 5)
    );
    assert_eq!(state.hide_selected_results(), 0);
    state.results.swap(0, 3);
    state.results.push(hit("streamed.txt", None));
    assert_eq!(state.visible_result_count(), 3);
    state.restore_hidden_results();
    assert_eq!(state.visible_result_count(), 5);
    assert_eq!(state.visible_selected_result_count(), 0);
    assert_eq!(state.hide_selected_results(), 0);
}

#[test]
fn search_result_selection_survives_streaming_sorting_ranges_and_hiding() {
    let now = SystemTime::now();
    let mut state = FindState {
        results: vec![
            hit("a.txt", None),
            hit("hidden.txt", None),
            hit("b.txt", Some(now)),
            hit("bundle.zip!/a.txt", None),
        ],
        ..FindState::default()
    };
    let a = state.results[0].location.clone();
    let b = state.results[2].location.clone();
    let hidden = state.results[1].location.clone();
    let archived = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/x/bundle.zip"),
        member: PathBuf::from("a.txt"),
        index: 0,
    };
    state.results[3].location = archived.clone();
    let mut duplicate = state.results[3].clone();
    let duplicate_location = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/x/bundle.zip"),
        member: PathBuf::from("a.txt"),
        index: 1,
    };
    duplicate.location = duplicate_location.clone();
    state.results.push(duplicate);
    state.hidden_results.insert(hidden.clone());
    state.select_result(a.clone(), false, now);
    state.select_result(b.clone(), true, now);
    assert_eq!(state.visible_selected_result_count(), 2);
    assert!(!state.selected_results.contains(&hidden));
    assert_eq!(
        state.selected_result_paths_clipboard(now),
        Some(("/x/a.txt\n/x/b.txt".into(), 2))
    );
    state.results.swap(0, 2);
    state.results.push(hit("streamed.txt", None));
    assert_eq!(
        state.selected_result_paths_clipboard(now),
        Some(("/x/b.txt\n/x/a.txt".into(), 2))
    );
    state.time_pivot = crate::search::TimePivot::Modified;
    state.select_result(archived.clone(), true, now);
    assert_eq!(state.visible_selected_result_count(), 3);
    assert!(!state.selected_results.contains(&duplicate_location));
    state.hide_result(a.clone());
    assert!(!state.selected_results.contains(&a));
    assert!(state.result_selection_anchor.is_none());
    state.restore_hidden_results();
    assert_eq!(state.visible_selected_result_count(), 2);
    state.select_result(duplicate_location.clone(), false, now);
    assert_eq!(state.visible_selected_result_count(), 3);
    let (text, count) = state.selected_result_paths_clipboard(now).unwrap();
    assert_eq!(count, 3);
    assert_eq!(text.matches("/x/bundle.zip!/a.txt").count(), 2);
    state.select_result(b.clone(), false, now);
    assert!(!state.selected_results.contains(&b));
    state.clear_result_selection();
    assert!(state.selected_result_paths_clipboard(now).is_none());
    assert!(state.result_selection_anchor.is_none());
    state.select_result(
        crate::search::SearchLocation::Native(PathBuf::from("/missing")),
        true,
        now,
    );
    assert!(state.selected_results.is_empty());
}

#[test]
fn copied_search_paths_follow_visible_order_preserve_members_and_escape_controls() {
    let now = SystemTime::now();
    let mut state = FindState::default();
    assert!(state.visible_result_paths_clipboard(now).is_none());
    state.results = vec![
        hit("one\nline\t.txt", None),
        hit("hidden.txt", None),
        hit("bundle.zip!/a.txt", None),
        hit("hard.txt", None),
    ];
    state.results[2].location = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/x/bundle.zip"),
        member: PathBuf::from("a.txt"),
        index: 0,
    };
    state
        .hidden_results
        .insert(state.results[1].location.clone());
    let (text, count) = state.visible_result_paths_clipboard(now).unwrap();
    assert_eq!(count, 3);
    assert_eq!(
        text,
        "/x/one\\nline\\t.txt\n/x/bundle.zip!/a.txt\n/x/hard.txt"
    );
    assert_eq!(text.lines().count(), count);
    assert_eq!(state.results.len(), 4);
    state.results.swap(0, 3);
    assert_eq!(
        state.visible_result_paths_clipboard(now).unwrap().0,
        "/x/hard.txt\n/x/bundle.zip!/a.txt\n/x/one\\nline\\t.txt"
    );
    state.time_pivot = crate::search::TimePivot::Modified;
    state.results[3].entry.modified = Some(now);
    state.results[0].entry.modified = now.checked_sub(std::time::Duration::from_secs(400 * 86400));
    assert_eq!(
        state.visible_result_paths_clipboard(now).unwrap().0,
        "/x/one\\nline\\t.txt\n/x/hard.txt\n/x/bundle.zip!/a.txt"
    );
    for hit in &state.results {
        state.hidden_results.insert(hit.location.clone());
    }
    assert!(state.visible_result_paths_clipboard(now).is_none());
    state.restore_hidden_results();
    assert_eq!(state.visible_result_paths_clipboard(now).unwrap().1, 4);
}

#[test]
fn hidden_search_results_follow_locations_across_sorting_streaming_and_restore() {
    let now = SystemTime::now();
    let mut state = FindState {
        results: vec![hit("a", None), hit("b", Some(now)), hit("c", None)],
        matched: 3,
        highlighted_result: Some(1),
        highlight_scroll_pending: true,
        ..FindState::default()
    };
    let hidden = state.results[1].location.clone();
    state.explanation_open = Some(explain_key(&state.results[1]));
    state.hide_result(hidden.clone());
    assert_eq!(state.visible_result_order(now), [0, 2]);
    assert_eq!(state.visible_result_count(), 2);
    assert_eq!(state.results.len(), 3);
    assert_eq!(state.matched, 3);
    assert!(state.explanation_open.is_none());
    assert!(state.highlighted_result.is_none() && !state.highlight_scroll_pending);
    // Hard links share the helper's native identity; only the chosen path is hidden.
    assert_eq!(state.results[0].identity, state.results[1].identity);
    state.results.reverse();
    state.results.push(hit("new", Some(now)));
    for pivot in crate::search::TimePivot::ALL {
        state.time_pivot = pivot;
        let visible = state.visible_result_order(now);
        assert_eq!(visible.len(), 3);
        assert!(
            visible
                .iter()
                .all(|&index| state.results[index].location != hidden)
        );
        let selected = move_result_highlight(None, state.visible_result_count(), true).unwrap();
        assert_ne!(state.results[visible[selected]].location, hidden);
    }
    state.restore_hidden_results();
    assert_eq!(
        state.visible_result_order(now),
        pivot_order(&state.results, state.time_pivot, now)
    );
    assert_eq!(state.visible_result_count(), 4);
    assert!(state.hidden_results.is_empty());
    for location in state
        .results
        .iter()
        .map(|hit| hit.location.clone())
        .collect::<Vec<_>>()
    {
        state.hide_result(location);
    }
    assert_eq!(state.visible_result_count(), 0);
    assert!(state.visible_result_order(now).is_empty());
    state.restore_hidden_results();
    assert_eq!(state.visible_result_count(), 4);
}

#[test]
fn hidden_search_results_distinguish_duplicate_archive_member_positions() {
    let mut first = hit("same", None);
    first.location = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/bundle.zip"),
        member: PathBuf::from("same"),
        index: 0,
    };
    let mut second = first.clone();
    if let crate::search::SearchLocation::ArchiveMember { index, .. } = &mut second.location {
        *index = 1;
    }
    let mut state = FindState {
        results: vec![first, second],
        ..FindState::default()
    };
    state.hide_result(state.results[0].location.clone());
    assert_eq!(state.visible_result_order(SystemTime::now()), [1]);
    state.restore_hidden_results();
    assert_eq!(state.visible_result_count(), 2);
}

#[test]
fn hard_links_keep_separate_explanations() {
    // Both helper hits share one native identity, like two hard links.
    let results = [hit("a", None), hit("b", None)];
    assert_eq!(results[0].identity, results[1].identity);
    let key = explain_key(&results[1]);
    let shown = explained_hit(&results, &key).expect("hit is listed");
    assert_eq!(shown.entry.name, "b");
    assert_ne!(explain_key(&results[0]), key);
}

#[test]
fn extension_groups_keep_folders_and_extensionless_files_separate() {
    let now = SystemTime::UNIX_EPOCH;
    let mut state = FindState {
        results: vec![
            hit("first.TXT", None),
            hit("README", None),
            hit("folder.txt", None),
            hit("second.txt", None),
            hit("image.png", None),
        ],
        ..Default::default()
    };
    for hit in &mut state.results {
        hit.entry.extension = hit
            .entry
            .path
            .extension()
            .map_or_else(String::new, |ext| ext.to_string_lossy().to_lowercase());
    }
    state.results[2].entry.is_dir = true;
    state.set_result_grouping(
        crate::search::TimePivot::None,
        crate::search_order::Group::Extension,
        now,
    );
    assert_eq!(state.visible_result_order(now), [2, 4, 0, 3, 1]);
}

#[test]
fn folder_groups_keep_sort_order_and_highlight() {
    let now = SystemTime::UNIX_EPOCH;
    let mut state = json_state();
    for (index, path) in ["/x/z/a", "/x/a/b", "/x/a/c"].into_iter().enumerate() {
        state.results[index].location = crate::search::SearchLocation::Native(path.into());
    }
    state.highlighted_result = Some(0);
    state.set_result_grouping(
        crate::search::TimePivot::None,
        crate::search_order::Group::Folder,
        now,
    );
    assert_eq!(state.visible_result_order(now), [1, 2, 0]);
    assert_eq!(state.highlighted_result, Some(2));

    state.set_result_sort(
        crate::search_order::Sort {
            field: crate::search_order::Field::Rank,
            descending: true,
        },
        now,
    );
    assert_eq!(state.visible_result_order(now), [2, 1, 0]);
    state.set_time_pivot(crate::search::TimePivot::None, now);
    assert_eq!(state.visible_result_order(now), [2, 1, 0]);
    assert_eq!(state.result_group, crate::search_order::Group::None);
}

#[test]
fn result_sort_preserves_locations_hidden_selection_and_copied_view_context() {
    let now = SystemTime::now();
    let mut state = json_state();
    state.results[0].entry.size = 5;
    state.results[1].entry.size = 1;
    state.results[2].entry.size = 9;
    let original = state
        .results
        .iter()
        .map(|h| h.location.clone())
        .collect::<Vec<_>>();
    state.highlighted_result = Some(0);
    state
        .selected_results
        .insert(state.results[1].location.clone());
    state.set_result_sort(
        crate::search_order::Sort {
            field: crate::search_order::Field::Size,
            descending: false,
        },
        now,
    );
    assert_eq!(state.visible_result_order(now), [1, 0, 2]);
    assert_eq!(state.highlighted_result, Some(1));
    state
        .hidden_results
        .insert(state.results[1].location.clone());
    // The currently highlighted source row is now visible at index zero.
    state.highlighted_result = Some(0);
    let selected = state.selected_results.clone();
    state.set_result_sort(
        crate::search_order::Sort {
            field: crate::search_order::Field::Size,
            descending: true,
        },
        now,
    );
    assert_eq!(state.visible_result_order(now), [2, 0]);
    assert_eq!(state.highlighted_result, Some(1));
    assert_eq!(state.selected_results, selected);
    let (text, count) = state.result_json(now, false).unwrap().unwrap();
    let r: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(count, 2);
    assert_eq!(
        r["context"]["result_sort"],
        serde_json::json!({"field":"size","descending":true})
    );
    assert_eq!(r["rows"][0]["display_name"], state.results[2].entry.name);
    assert!(state.result_json(now, true).unwrap().is_none());
    state.results[0].entry.created = Some(now - std::time::Duration::from_secs(400 * 86400));
    state.set_time_pivot(crate::search::TimePivot::Created, now);
    assert_eq!(state.visible_result_order(now), [0, 2]);
    assert_eq!(state.highlighted_result, Some(0));
    assert_eq!(
        state
            .results
            .iter()
            .map(|h| h.location.clone())
            .collect::<Vec<_>>(),
        original
    );
}

#[test]
fn new_time_pivots_preserve_location_highlight_hidden_selection_and_report_order() {
    let now = SystemTime::now();
    let old = now - std::time::Duration::from_secs(400 * 86400);
    let mut state = json_state();
    state.results[0].entry.created = Some(old);
    state.results[0].entry.changed = Some(now);
    state.results[1].entry.created = Some(now);
    state.results[1].entry.changed = Some(old);
    state.results[2].entry.created = Some(now);
    state.results[2].entry.changed = Some(now);
    state.highlighted_result = Some(0);
    state
        .selected_results
        .insert(state.results[1].location.clone());
    state.set_time_pivot(crate::search::TimePivot::Created, now);
    assert_eq!(state.visible_result_order(now), [1, 0, 2]);
    assert_eq!(state.highlighted_result, Some(1));
    assert!(state.highlight_scroll_pending);
    state.set_time_pivot(crate::search::TimePivot::Changed, now);
    assert_eq!(state.visible_result_order(now), [0, 1, 2]);
    assert_eq!(state.highlighted_result, Some(0));
    let selected = state.selected_results.clone();
    state
        .hidden_results
        .insert(state.results[1].location.clone());
    state.set_time_pivot(crate::search::TimePivot::Created, now);
    assert_eq!(state.visible_result_order(now), [0, 2]);
    assert_eq!(state.selected_results, selected);
    assert_eq!(state.highlighted_result, Some(0));
    let (text, count) = state.result_json(now, false).unwrap().unwrap();
    let r: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(count, 2);
    assert_eq!(r["context"]["pivot"], "Created");
    assert_eq!(r["rows"][0]["display_name"], state.results[0].entry.name);
    state.set_time_pivot(crate::search::TimePivot::None, now);
    assert_eq!(state.highlighted_result, Some(0));
}

#[test]
fn pivot_groups_results_by_bucket_and_keeps_rank_within_one() {
    let now = SystemTime::now();
    let old = now - Duration::from_secs(400 * 86_400);
    let results = [
        hit("old-a", Some(old)),
        hit("new-a", Some(now)),
        hit("unknown", None),
        hit("old-b", Some(old)),
        hit("new-b", Some(now)),
    ];
    assert_eq!(
        pivot_order(&results, crate::search::TimePivot::None, now),
        [0, 1, 2, 3, 4]
    );
    let order = pivot_order(&results, crate::search::TimePivot::Modified, now);
    let names: Vec<_> = order
        .iter()
        .map(|&index| results[index].entry.name.as_str())
        .collect();
    let bucket = |name: &str| {
        let index = results.iter().position(|h| h.entry.name == name).unwrap();
        crate::search::time_bucket(&results[index], crate::search::TimePivot::Modified, now)
    };
    // Sorted by bucket, original rank breaking ties.
    assert!(
        names
            .windows(2)
            .all(|pair| bucket(pair[0]) <= bucket(pair[1]))
    );
    let new_a = names.iter().position(|n| *n == "new-a").unwrap();
    let new_b = names.iter().position(|n| *n == "new-b").unwrap();
    let old_a = names.iter().position(|n| *n == "old-a").unwrap();
    let old_b = names.iter().position(|n| *n == "old-b").unwrap();
    assert_eq!(new_b, new_a + 1);
    assert_eq!(old_b, old_a + 1);
}

#[test]
fn result_rows_are_allocated_at_the_show_rows_stride() {
    // Header line (or 12px gap) + 22px row fits the pivot height; a
    // 4px gap + 22px row is exactly the plain height.
    assert!(result_row_height(true) >= 12.0 + 22.0);
    assert_eq!(result_row_height(false), 4.0 + 22.0);
}

#[test]
fn result_highlight_starts_at_an_edge_and_stays_in_bounds() {
    assert_eq!(move_result_highlight(None, 0, true), None);
    assert_eq!(move_result_highlight(None, 3, true), Some(0));
    assert_eq!(move_result_highlight(None, 3, false), Some(2));
    assert_eq!(move_result_highlight(Some(2), 3, true), Some(2));
    assert_eq!(move_result_highlight(Some(0), 3, false), Some(0));
    assert_eq!(move_result_highlight(Some(1), 3, true), Some(2));
}

#[test]
fn vanished_search_root_is_an_error_not_an_empty_result() {
    let temp = crate::testutil::TempDir::new();
    assert_eq!(search_root_error(temp.path()), None);
    let gone = temp.path().join("gone");
    let error = search_root_error(&gone).unwrap();
    assert!(error.starts_with("Search folder not found: "), "{error}");
    assert!(error.contains("gone"), "{error}");
    let file = temp.path().join("file.txt");
    std::fs::write(&file, b"x").unwrap();
    assert!(
        search_root_error(&file)
            .unwrap()
            .contains("is not a folder")
    );
}

#[test]
fn index_build_refusal_reports_the_index_reason() {
    assert_eq!(
        index_build_refusal(true, Some("deferred under pressure".into())),
        "deferred under pressure"
    );
    assert!(index_build_refusal(true, None).contains("did not start"));
    assert_eq!(
        index_build_refusal(false, Some("ignored".into())),
        "Enable the content index before rebuilding"
    );
}

#[test]
fn index_skipped_summary_lists_only_nonzero_counts() {
    assert_eq!(index_skipped_summary(0, 0, 0, 0), None);
    assert_eq!(
        index_skipped_summary(2, 0, 0, 1).as_deref(),
        Some("Skipped: 2 binary, 1 over the index size limit")
    );
}

#[test]
fn history_rows_name_mode_and_folder() {
    let entry = crate::search::QueryHistoryEntry {
        expression: String::new(),
        mode: crate::query::MatchMode::Fuzzy,
        root: PathBuf::from("/home/me/projects"),
        result_limit: None,
        result_count: 3,
        scanned: 10,
        duration_ms: 7,
        last_run: 0,
    };
    assert_eq!(
        history_row_label(&entry),
        "All files  |  Fuzzy  |  in projects  |  3 results  |  7 ms"
    );
}

#[test]
fn failed_smart_folder_save_rolls_back_the_store() {
    let definition = |name: &str| crate::smart_folder::Definition {
        pinned: false,
        result_limit: None,
        name: name.to_string(),
        root: PathBuf::from("/x"),
        query: crate::query::Query {
            predicates: vec![crate::query::Predicate::NameContains("a".into())],
            mode: crate::query::MatchMode::Exact,
        },
    };
    let mut store = crate::smart_folder::SmartFolders::default();
    assert!(add_smart_folder(&mut store, definition("kept"), |_| true));
    let before = store.clone();
    assert!(!add_smart_folder(&mut store, definition("lost"), |_| false));
    assert_eq!(store, before);
}

#[test]
fn select_results_with_extension_skips_hidden_rows_and_directories() {
    let mut state = FindState {
        results: vec![
            hit("a.txt", None),
            hit("sub/b.txt", None),
            hit("hidden.txt", None),
            hit("folder.txt", None),
            hit("c.csv", None),
        ],
        ..Default::default()
    };
    for result in &mut state.results[..4] {
        result.entry.extension = "txt".into();
    }
    state.results[3].entry.is_dir = true;
    state.results[4].entry.extension = "csv".into();
    state
        .hidden_results
        .insert(state.results[2].location.clone());
    state
        .selected_results
        .insert(state.results[4].location.clone());

    state.select_extension_results("txt", SystemTime::now());

    assert_eq!(
        state.selected_results,
        [
            state.results[0].location.clone(),
            state.results[1].location.clone()
        ]
        .into_iter()
        .collect()
    );
}

#[test]
fn select_results_with_same_stem_ignores_the_last_extension() {
    let mut state = FindState {
        results: vec![
            hit("report.pdf", None),
            hit("sub/report.txt", None),
            hit("report", None),
            hit("report.tar.gz", None),
            hit("report.csv", None),
            hit("report.json", None),
        ],
        ..Default::default()
    };
    state.results[4].entry.is_dir = true;
    state
        .hidden_results
        .insert(state.results[5].location.clone());

    state.select_stem_results(std::ffi::OsStr::new("report"), SystemTime::now());

    assert_eq!(
        state.selected_results,
        state.results[..3]
            .iter()
            .map(|hit| hit.location.clone())
            .collect()
    );
}

#[test]
fn select_results_with_exact_name_matches_across_folders() {
    let mut state = FindState {
        results: vec![
            hit("report.pdf", None),
            hit("sub/report.pdf", None),
            hit("report.txt", None),
            hit("other/report.pdf", None),
            hit("hidden/report.pdf", None),
        ],
        ..Default::default()
    };
    state.results[3].entry.is_dir = true;
    state
        .hidden_results
        .insert(state.results[4].location.clone());

    state.select_name_results(std::ffi::OsStr::new("report.pdf"), SystemTime::now());

    assert_eq!(
        state.selected_results,
        state.results[..2]
            .iter()
            .map(|hit| hit.location.clone())
            .collect()
    );
}

#[test]
fn deselect_results_with_exact_name_preserves_other_selections() {
    let mut state = FindState {
        results: vec![
            hit("report.pdf", None),
            hit("sub/report.pdf", None),
            hit("report.txt", None),
            hit("other/report.pdf", None),
        ],
        ..Default::default()
    };
    state.results[3].entry.is_dir = true;
    state.select_all_visible_results();
    state.result_selection_anchor = Some(state.results[0].location.clone());

    state.deselect_matching_results(&super::results::DeselectResults::Name("report.pdf".into()));

    assert_eq!(
        state.selected_results,
        state.results[2..]
            .iter()
            .map(|hit| hit.location.clone())
            .collect()
    );
    assert!(state.result_selection_anchor.is_none());
}

#[test]
fn deselect_results_by_stem_or_extension_preserves_the_other_group() {
    use super::results::DeselectResults;

    let mut state = FindState {
        results: vec![
            hit("report.txt", None),
            hit("report.pdf", None),
            hit("other.txt", None),
        ],
        ..Default::default()
    };
    state.results[0].entry.extension = "txt".into();
    state.results[1].entry.extension = "pdf".into();
    state.results[2].entry.extension = "txt".into();

    for (group, retained) in [
        (DeselectResults::Stem("report".into()), 2),
        (DeselectResults::Extension("txt".into()), 1),
    ] {
        state.select_all_visible_results();
        state.deselect_matching_results(&group);
        assert_eq!(
            state.selected_results,
            [state.results[retained].location.clone()].into()
        );
    }
}

#[test]
fn deselect_results_in_folder_keeps_results_from_other_folders() {
    let mut state = FindState {
        results: vec![
            hit("sub/a.txt", None),
            hit("sub/child", None),
            hit("sub/child/b.txt", None),
            hit("peer/c.txt", None),
        ],
        ..Default::default()
    };
    state.results[1].entry.is_dir = true;
    state.select_all_visible_results();
    let folder = state.results[0]
        .reveal_path()
        .parent()
        .unwrap()
        .to_path_buf();

    state.deselect_matching_results(&super::results::DeselectResults::Folder(folder));

    assert_eq!(
        state.selected_results,
        state.results[2..]
            .iter()
            .map(|hit| hit.location.clone())
            .collect()
    );
}

#[test]
fn add_folder_results_keeps_previous_selection_and_skips_hidden_results() {
    let mut state = FindState {
        results: vec![
            hit("a.txt", None),
            hit("sub/b.txt", None),
            hit("sub/hidden.txt", None),
        ],
        ..Default::default()
    };
    let existing = state.results[0].location.clone();
    state.selected_results.insert(existing.clone());
    state.result_selection_anchor = Some(existing.clone());
    state
        .hidden_results
        .insert(state.results[2].location.clone());
    let folder = state.results[1]
        .reveal_path()
        .parent()
        .unwrap()
        .to_path_buf();

    state.add_folder_results(&folder);

    assert_eq!(
        state.selected_results,
        [existing.clone(), state.results[1].location.clone()].into()
    );
    assert_eq!(state.result_selection_anchor, Some(existing));
}

#[test]
fn hide_folder_results_preserves_other_selection_and_can_be_reversed() {
    let mut state = FindState {
        results: vec![
            hit("sub/a", None),
            hit("sub/b", None),
            hit("sub/child/c", None),
        ],
        ..Default::default()
    };
    state.select_all_visible_results();
    let folder = state.results[0]
        .reveal_path()
        .parent()
        .unwrap()
        .to_path_buf();

    assert_eq!(state.hide_folder_results(&folder), 2);
    assert_eq!(state.hide_folder_results(&folder), 0);
    assert_eq!(
        state.selected_results,
        [state.results[2].location.clone()].into()
    );
    assert_eq!(state.visible_result_count(), 1);
    state.restore_hidden_results();
    assert_eq!(state.visible_result_count(), 3);
}

#[test]
fn selected_result_folders_are_unique_and_skip_hidden_hits() {
    let mut state = FindState {
        results: vec![
            hit("z/a", None),
            hit("a/b", None),
            hit("z/c", None),
            hit("hidden/d", None),
        ],
        ..Default::default()
    };
    state.select_all_visible_results();
    state
        .hidden_results
        .insert(state.results[3].location.clone());
    assert_eq!(
        state.selected_result_folders(SystemTime::now()),
        [PathBuf::from("/x/z"), PathBuf::from("/x/a")]
    );
    state
        .hidden_results
        .insert(state.results[0].location.clone());
    assert_eq!(
        state.visible_result_group_targets(
            crate::search_order::Group::Folder,
            &crate::search_order::GroupKey::Folder(
                std::ffi::OsStr::new("z"),
                std::path::Path::new("/x/z")
            ),
            SystemTime::now()
        ),
        [PathBuf::from("/x/z/c")]
    );
}

#[test]
fn reveal_extension_group_uses_visible_hits_across_folders() {
    use crate::search_order::{Group, GroupKey};
    let mut state = FindState {
        results: vec![
            hit("a/one.pdf", None),
            hit("b/two.pdf", None),
            hit("b/hidden.pdf", None),
            hit("a/README", None),
        ],
        ..Default::default()
    };
    for result in &mut state.results[..3] {
        result.entry.extension = "pdf".into();
    }
    state
        .hidden_results
        .insert(state.results[2].location.clone());
    assert_eq!(
        state.visible_result_group_targets(
            Group::Extension,
            &GroupKey::Extension("pdf"),
            SystemTime::now()
        ),
        [PathBuf::from("/x/a/one.pdf"), PathBuf::from("/x/b/two.pdf")]
    );
    assert_eq!(
        state.visible_result_group_targets(
            Group::Extension,
            &GroupKey::NoExtension,
            SystemTime::now()
        ),
        [PathBuf::from("/x/a/README")]
    );
}

#[test]
fn reveal_date_group_uses_visible_hits_in_the_same_bucket() {
    use crate::search::{TimeBucket, TimePivot, time_bucket};
    let clock = SystemTime::now();
    let mut state = FindState {
        results: vec![
            hit("a/today", Some(clock)),
            hit("b/unknown", None),
            hit("c/hidden", Some(clock)),
            hit("d/today", Some(clock)),
        ],
        ..Default::default()
    };
    state
        .hidden_results
        .insert(state.results[2].location.clone());
    assert_eq!(
        state.visible_result_targets_where(clock, |hit| {
            time_bucket(hit, TimePivot::Modified, clock) == TimeBucket::Today
        }),
        [PathBuf::from("/x/a/today"), PathBuf::from("/x/d/today")]
    );
}

#[test]
fn editing_group_selection_preserves_hidden_and_unrelated_choices() {
    use super::results::GroupSelectionEdit;
    let mut state = FindState {
        results: vec![
            hit("group-a", None),
            hit("group-hidden", None),
            hit("unrelated", None),
        ],
        ..Default::default()
    };
    let visible = state.results[0].location.clone();
    let hidden = state.results[1].location.clone();
    let unrelated = state.results[2].location.clone();
    state.hidden_results.insert(hidden.clone());
    state
        .selected_results
        .extend([hidden.clone(), unrelated.clone()]);
    state.edit_result_group_selection(
        vec![visible.clone(), hidden.clone()],
        GroupSelectionEdit::Add,
    );
    assert_eq!(state.visible_selected_result_count(), 2);
    state.result_selection_anchor = Some(visible.clone());
    state.edit_result_group_selection(
        vec![visible.clone(), visible.clone(), hidden.clone()],
        GroupSelectionEdit::Invert,
    );
    assert_eq!(state.visible_selected_result_count(), 1);
    assert!(state.selected_results.contains(&hidden));
    assert!(state.selected_results.contains(&unrelated));
    assert!(state.result_selection_anchor.is_none());
    state.edit_result_group_selection(vec![visible.clone()], GroupSelectionEdit::Invert);
    assert!(state.selected_results.contains(&visible));
    state.edit_result_group_selection(vec![visible.clone()], GroupSelectionEdit::Remove);
    assert!(!state.selected_results.contains(&visible));
}

#[test]
fn hiding_a_group_undoes_as_one_edit_with_its_original_selection() {
    let mut state = FindState {
        results: vec![hit("a", None), hit("b", None), hit("other", None)],
        ..Default::default()
    };
    let a = state.results[0].location.clone();
    let b = state.results[1].location.clone();
    state.selected_results.insert(a.clone());
    assert_eq!(
        state.hide_result_group(vec![a.clone(), b.clone(), a.clone()]),
        2
    );
    assert_eq!(state.visible_result_count(), 1);
    state.restore_last_hidden_results();
    assert_eq!(state.visible_result_count(), 3);
    assert!(state.selected_results.contains(&a));
    assert!(!state.selected_results.contains(&b));
}

#[test]
fn keeping_only_a_group_can_restore_previously_visible_rows_without_unhiding_others() {
    use crate::search_order::Group;
    let mut state = FindState {
        results: vec![
            hit("keep/a", None),
            hit("other/b", None),
            hit("other/hidden", None),
        ],
        ..Default::default()
    };
    let prior_hidden = state.results[2].location.clone();
    state.hide_result(prior_hidden.clone());
    let key = Group::Folder.key(&state.results[0]);
    let others = state.visible_result_locations_where(|hit| Group::Folder.key(hit) != key);
    assert_eq!(state.hide_result_group(others), 1);
    assert_eq!(state.visible_result_count(), 1);
    state.restore_last_hidden_results();
    assert_eq!(state.visible_result_count(), 2);
    assert!(state.hidden_results.contains(&prior_hidden));
}

#[test]
fn group_summary_counts_visible_files_and_folders_without_overflow() {
    use crate::search_order::Group;
    let mut state = FindState {
        results: vec![
            hit("group/one", None),
            hit("group/two", None),
            hit("group/directory", None),
            hit("group/hidden", None),
            hit("other/file", None),
        ],
        ..Default::default()
    };
    state.results[0].entry.size = u64::MAX;
    state.results[0].entry.allocated_size = Some(4096);
    state.results[1].entry.size = 10;
    state.results[2].entry.is_dir = true;
    state.results[2].entry.size = 999;
    state
        .hidden_results
        .insert(state.results[3].location.clone());
    let key = Group::Folder.key(&state.results[0]);
    let summary = state.visible_result_group_summary(|hit| Group::Folder.key(hit) == key);
    assert_eq!(summary.files, 2);
    assert_eq!(summary.folders, 1);
    assert_eq!(summary.file_bytes, u128::from(u64::MAX) + 10);
    assert_eq!(summary.allocated_bytes, 4096);
    assert_eq!(summary.unknown_allocation, 1);
    let clock = SystemTime::now();
    state.set_result_grouping(crate::search::TimePivot::None, Group::Folder, clock);
    assert_eq!(
        state
            .result_group_summary(clock, super::state::GroupSummaryFormat::Tsv, false)
            .unwrap(),
        (
            format!(
                "Group\tFiles\tFolders\tFile bytes\tKnown allocated bytes\tFiles with unknown allocation\n/x/group\t2\t1\t{}\t4096\t1\n/x/other\t1\t0\t1\t\t1\n",
                u128::from(u64::MAX) + 10
            ),
            2,
        )
    );
    state.last_query = Some((
        "applied".into(),
        crate::query::MatchMode::Exact,
        PathBuf::from("/x"),
    ));
    state.root = PathBuf::from("/draft");
    state.truncated = true;
    let (json, count) = state
        .result_group_summary(clock, super::state::GroupSummaryFormat::Json, false)
        .unwrap();
    let report: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(count, 2);
    assert_eq!(report["version"], 1);
    let context = &report["context"];
    assert_eq!(context["applied_query"]["expression"], "applied");
    assert_eq!(context["applied_query"]["root"]["text"], "/x");
    assert_eq!(context["draft_differs"], true);
    assert_eq!(context["completed"], false);
    assert_eq!(context["truncated"], true);
    assert_eq!(context["received_rows"], 5);
    assert_eq!(context["visible_rows"], 4);
    assert_eq!(context["group"], "folder");
    assert_eq!(report["groups"][0]["group"], "/x/group");
    assert_eq!(
        report["groups"][0]["file_bytes"],
        (u128::from(u64::MAX) + 10).to_string()
    );
    assert_eq!(report["groups"][0]["known_allocated_bytes"], "4096");
    assert!(report["groups"][1]["known_allocated_bytes"].is_null());
    assert!(
        state
            .result_group_summary(clock, super::state::GroupSummaryFormat::Json, true)
            .is_err()
    );
    state.selected_results.extend([
        state.results[1].location.clone(),
        state.results[3].location.clone(),
    ]);
    let (json, count) = state
        .result_group_summary(clock, super::state::GroupSummaryFormat::Json, true)
        .unwrap();
    let selected: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(count, 1);
    assert_eq!(selected["context"]["visible_rows"], 4);
    assert_eq!(selected["context"]["included_rows"], 1);
    assert_eq!(selected["context"]["selected_only"], true);
    assert_eq!(selected["groups"][0]["file_bytes"], "10");
}

#[test]
fn group_jump_uses_rendered_rows_after_hiding_and_regrouping() {
    use crate::{search::TimePivot, search_order::Group};
    let clock = SystemTime::now();
    let mut state = FindState {
        results: vec![
            hit("b/today", Some(clock)),
            hit("a/unknown", None),
            hit("a/today", Some(clock)),
            hit("c/hidden", None),
        ],
        ..Default::default()
    };
    state.hide_result(state.results[3].location.clone());
    state.set_result_grouping(TimePivot::None, Group::Folder, clock);
    assert_eq!(
        state.result_group_starts(clock),
        [(0, "/x/a".into()), (2, "/x/b".into())]
    );
    assert!(state.jump_to_adjacent_result_group(clock, true));
    assert_eq!(state.highlighted_result, Some(0));
    assert!(!state.jump_to_adjacent_result_group(clock, false));
    state.highlighted_result = Some(1);
    assert!(state.jump_to_adjacent_result_group(clock, true));
    assert_eq!(state.highlighted_result, Some(2));
    assert!(!state.jump_to_adjacent_result_group(clock, true));
    assert!(state.jump_to_adjacent_result_group(clock, false));
    assert_eq!(state.highlighted_result, Some(0));
    state.set_result_grouping(TimePivot::Modified, Group::None, clock);
    assert_eq!(
        state.result_group_starts(clock),
        [(0, "Today".into()), (2, "Unknown".into())]
    );
    state.set_result_grouping(TimePivot::None, Group::None, clock);
    assert!(state.result_group_starts(clock).is_empty());
}

#[test]
fn largest_groups_first_uses_visible_file_totals_and_keeps_highlight() {
    use crate::{search::TimePivot, search_order::Group};
    let clock = SystemTime::now();
    let mut state = FindState {
        results: vec![
            hit("a/one", None),
            hit("a/hidden", None),
            hit("b/one", None),
            hit("b/two", None),
            hit("c/one", None),
        ],
        ..Default::default()
    };
    for (result, size) in state.results.iter_mut().zip([2, 100, 3, 4, 2]) {
        result.entry.size = size;
    }
    state.hide_result(state.results[1].location.clone());
    state.set_result_grouping(TimePivot::None, Group::Folder, clock);
    assert_eq!(state.visible_result_order(clock), [0, 2, 3, 4]);
    state.highlighted_result = Some(0);
    state.set_result_group_sort(crate::search_order::GroupSort::FileBytes, clock);
    assert_eq!(state.visible_result_order(clock), [2, 3, 0, 4]);
    assert_eq!(state.highlighted_result, Some(2));
    state.results[0].entry.allocated_size = Some(100);
    state.results[4].entry.allocated_size = Some(0);
    state.set_result_group_sort(crate::search_order::GroupSort::AllocatedBytes, clock);
    assert_eq!(state.visible_result_order(clock), [0, 4, 2, 3]);
    assert_eq!(state.highlighted_result, Some(0));
    state.set_result_group_sort(crate::search_order::GroupSort::ResultCount, clock);
    assert_eq!(state.visible_result_order(clock), [2, 3, 0, 4]);
    assert_eq!(state.highlighted_result, Some(2));
    state.set_result_group_sort(crate::search_order::GroupSort::FileBytesAscending, clock);
    assert_eq!(state.visible_result_order(clock), [0, 4, 2, 3]);
    state.set_result_group_sort(
        crate::search_order::GroupSort::AllocatedBytesAscending,
        clock,
    );
    assert_eq!(state.visible_result_order(clock), [4, 0, 2, 3]);
    state.set_result_group_sort(crate::search_order::GroupSort::ResultCountAscending, clock);
    assert_eq!(state.visible_result_order(clock), [0, 4, 2, 3]);
    state.set_result_group_sort(crate::search_order::GroupSort::Default, clock);
    assert_eq!(state.highlighted_result, Some(0));
}

#[test]
fn keeping_archive_results_is_undoable_and_preserves_prior_hides() {
    let mut state = FindState {
        results: vec![
            hit("native", None),
            hit("hidden", None),
            hit("archive!/member", None),
        ],
        ..Default::default()
    };
    state.results[2].location = crate::search::SearchLocation::ArchiveMember {
        archive: PathBuf::from("/x/archive.zip"),
        member: PathBuf::from("member"),
        index: 0,
    };
    let native = state.results[0].location.clone();
    let hidden = state.results[1].location.clone();
    state.hide_result(hidden.clone());
    state.selected_results.insert(native.clone());
    assert_eq!(state.keep_result_source(true), 1);
    assert_eq!(state.visible_result_count(), 1);
    assert_eq!(state.keep_result_source(false), 0);
    state.restore_last_hidden_results();
    assert_eq!(state.visible_result_count(), 2);
    assert!(state.hidden_results.contains(&hidden));
    assert!(state.selected_results.contains(&native));
}

#[test]
fn archive_grouping_separates_same_named_archives_and_native_results() {
    use crate::{
        search::{SearchLocation, TimePivot},
        search_order::Group,
    };
    let clock = SystemTime::now();
    let mut state = FindState {
        results: vec![
            hit("first", None),
            hit("native", None),
            hit("second", None),
            hit("third", None),
        ],
        ..Default::default()
    };
    for (index, archive) in [
        (0, "/x/b/items.zip"),
        (2, "/x/a/items.zip"),
        (3, "/x/b/items.zip"),
    ] {
        state.results[index].location = SearchLocation::ArchiveMember {
            archive: archive.into(),
            member: format!("member-{index}").into(),
            index,
        };
    }
    state.set_result_grouping(TimePivot::None, Group::Archive, clock);
    assert_eq!(state.visible_result_order(clock), [1, 2, 0, 3]);
    assert_eq!(
        state.matching_archive_paths(clock),
        [
            PathBuf::from("/x/a/items.zip"),
            PathBuf::from("/x/b/items.zip")
        ]
    );
    assert_eq!(
        state.result_group_starts(clock),
        [
            (0, "Filesystem results".into()),
            (1, "/x/a/items.zip".into()),
            (2, "/x/b/items.zip".into())
        ]
    );
    if let SearchLocation::ArchiveMember { member, .. } = &mut state.results[0].location {
        *member = "docs/member-0".into();
    }
    state.set_result_grouping(TimePivot::None, Group::ArchiveFolder, clock);
    assert_eq!(
        state.result_group_starts(clock),
        [
            (0, "Filesystem results".into()),
            (1, "/x/a/items.zip → /".into()),
            (2, "/x/b/items.zip → /".into()),
            (3, "/x/b/items.zip → /docs".into()),
        ]
    );
    if let SearchLocation::ArchiveMember { member, .. } = &mut state.results[0].location {
        *member = "member-0".into();
    }
    state.set_result_grouping(TimePivot::None, Group::Archive, clock);
    state.hide_result(state.results[2].location.clone());
    assert_eq!(
        state.matching_archive_paths(clock),
        [PathBuf::from("/x/b/items.zip")]
    );
    assert_eq!(
        state.matching_archive_members(std::path::Path::new("/x/b/items.zip")),
        [
            (0, PathBuf::from("member-0")),
            (3, PathBuf::from("member-3"))
        ]
    );
    assert!(
        state
            .matching_archive_members(std::path::Path::new("/x/a/items.zip"))
            .is_empty()
    );
    assert_eq!(
        state.result_group_starts(clock),
        [
            (0, "Filesystem results".into()),
            (1, "/x/b/items.zip".into())
        ]
    );
}

#[test]
fn matching_archive_picker_filters_paths_without_renumbering_them() {
    let find = crate::app::FindArchiveReturn {
        find: Box::new(FindState::default()),
        archives: ["/a/items.zip", "/Project/items.zip", "/b/other.tar"]
            .map(PathBuf::from)
            .into(),
        current: 1,
        opened: [1].into_iter().collect(),
    };
    assert_eq!(
        find.filtered_archives(" project ", false)
            .map(|(index, _)| index)
            .collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(
        find.filtered_archives("ITEMS.ZIP", false)
            .map(|(index, _)| index)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    assert!(find.filtered_archives("missing", false).next().is_none());
    assert_eq!(
        find.filtered_archives("ITEMS.ZIP", true)
            .map(|(index, _)| index)
            .collect::<Vec<_>>(),
        [0]
    );
    assert_eq!(find.adjacent(true), Some(2));
    assert_eq!(find.adjacent(false), Some(0));
}

#[test]
fn suspending_find_for_archive_preserves_rows_and_disarms_automatic_reruns() {
    let mut state = FindState {
        expression: "retained query".into(),
        results: vec![hit("member", None)],
        result_group: crate::search_order::Group::Archive,
        result_complete: true,
        pending_rerun: true,
        index_rerun_after_build: true,
        ..Default::default()
    };
    state
        .selected_results
        .insert(state.results[0].location.clone());
    state.suspend_for_archive();
    assert_eq!(state.expression, "retained query");
    assert_eq!(state.result_group, crate::search_order::Group::Archive);
    assert_eq!(state.visible_selected_result_count(), 1);
    assert!(state.result_complete);
    assert!(!state.searching() && !state.pending_rerun && !state.index_rerun_after_build);
}

#[test]
fn keep_only_selected_results_preserves_selection_and_requires_a_visible_choice() {
    let mut state = FindState {
        results: vec![hit("a", None), hit("b", None), hit("c", None)],
        ..Default::default()
    };
    assert_eq!(state.keep_only_selected_results(), 0);
    let chosen = state.results[1].location.clone();
    state.selected_results.insert(chosen.clone());
    state.result_selection_anchor = Some(chosen.clone());

    assert_eq!(state.keep_only_selected_results(), 2);
    assert_eq!(state.keep_only_selected_results(), 0);
    assert_eq!(state.visible_result_count(), 1);
    assert_eq!(state.selected_results, [chosen.clone()].into());
    assert_eq!(state.result_selection_anchor, Some(chosen));

    state.restore_hidden_results();
    assert_eq!(state.visible_result_count(), 3);
}

#[test]
fn undo_last_hide_preserves_earlier_hidden_results() {
    let mut state = FindState {
        results: vec![hit("a", None), hit("sub/b", None), hit("sub/c", None)],
        ..Default::default()
    };
    let earlier = state.results[0].location.clone();
    state.hide_result(earlier.clone());
    let folder = state.results[1]
        .reveal_path()
        .parent()
        .unwrap()
        .to_path_buf();
    assert_eq!(state.hide_folder_results(&folder), 2);
    assert_eq!(state.hide_folder_results(&folder), 0);

    state.restore_last_hidden_results();
    assert_eq!(state.hidden_results, [earlier].into());
    assert_eq!(state.hidden_result_history.len(), 1);
    state.restore_last_hidden_results();
    assert_eq!(state.visible_result_count(), 3);
    assert!(state.hidden_result_history.is_empty());

    state.hide_result(state.results[1].location.clone());
    state.restore_hidden_results();
    assert!(state.hidden_result_history.is_empty());
    assert_eq!(state.visible_result_count(), 3);
}

#[test]
fn undo_hide_restores_only_the_selection_removed_by_that_hide() {
    let mut state = FindState {
        results: vec![hit("sub/a", None), hit("sub/b", None), hit("other/c", None)],
        ..Default::default()
    };
    let restored = state.results[0].location.clone();
    let retained = state.results[2].location.clone();
    state.selected_results.insert(restored.clone());
    let folder = state.results[0]
        .reveal_path()
        .parent()
        .unwrap()
        .to_path_buf();

    state.hide_folder_results(&folder);
    state.selected_results.insert(retained.clone());
    state.restore_last_hidden_results();

    assert_eq!(state.selected_results, [restored, retained].into());
    assert_eq!(state.visible_result_count(), 3);
}

#[test]
fn search_tsv_copies_selected_rows_with_safe_cell_boundaries() {
    let mut state = FindState {
        result_copy_format: FindCopyFormat::DetailsTsv,
        results: vec![hit("=formula\tline\nend", None), hit("other", None)],
        ..Default::default()
    };
    state
        .selected_results
        .insert(state.results[0].location.clone());
    let (text, count) = state.prepare_result_copy(SystemTime::now(), true).unwrap();

    assert_eq!(count, 1);
    assert_eq!(text.lines().count(), 2);
    let fields: Vec<_> = text.lines().nth(1).unwrap().split('\t').collect();
    assert_eq!(fields.len(), 5);
    assert_eq!(fields[1], "'=formula\\tline\\nend");
}

#[test]
fn search_markdown_escapes_table_delimiters_in_selected_results() {
    let mut state = FindState {
        result_copy_format: FindCopyFormat::DetailsMarkdown,
        results: vec![hit("a|b\nc", None), hit("other", None)],
        ..Default::default()
    };
    state
        .selected_results
        .insert(state.results[0].location.clone());
    let (text, count) = state.prepare_result_copy(SystemTime::now(), true).unwrap();

    assert_eq!(count, 1);
    assert_eq!(text.lines().count(), 3);
    assert!(text.contains(r"| /x/a\|b\nc | a\|b\nc | file | 1 |"));
    assert!(!text.contains("other"));
}

#[test]
fn search_json_lines_has_a_snapshot_header_and_one_object_per_result() {
    let mut state = json_state();
    state.result_copy_format = FindCopyFormat::DetailsJsonLines;
    let (text, count) = state.prepare_result_copy(SystemTime::now(), false).unwrap();
    let records: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), count + 1);
    assert_eq!(records[0]["format"], "commander.search-report.jsonl");
    assert_eq!(records[0]["exported_rows"], count);
    assert!(records[0].get("rows").is_none());
    for (index, row) in records[1..].iter().enumerate() {
        assert_eq!(row["row"], index + 1);
    }
}

#[test]
fn nul_path_export_preserves_line_breaks_and_refuses_archive_members() {
    let mut state = json_state();
    let root = state.root.clone();
    let path = root.join("line\nbreak");
    let native = crate::search::SearchLocation::Native(path.clone());
    state.results[0].location = native.clone();
    state.selected_results.insert(native);

    let (bytes, count) = state
        .result_nul_paths(SystemTime::now(), true, false, false, false)
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(bytes.last(), Some(&0));
    assert_eq!(&bytes[..bytes.len() - 1], path.to_str().unwrap().as_bytes());
    assert!(
        state
            .result_nul_paths(SystemTime::now(), false, false, false, false)
            .is_err()
    );
}

#[test]
fn relative_nul_export_is_bound_to_the_applied_search_folder() {
    let mut state = json_state();
    state
        .selected_results
        .insert(state.results[0].location.clone());
    state.root.push("edited");
    assert_eq!(
        state
            .result_nul_paths(SystemTime::now(), true, true, false, false)
            .unwrap(),
        (b"report-a\0".to_vec(), 1)
    );
    let prefix = if cfg!(windows) { ".\\" } else { "./" };
    let expected = format!("{prefix}report-a\0").into_bytes();
    assert_eq!(
        state
            .result_nul_paths(SystemTime::now(), true, true, false, true)
            .unwrap(),
        (expected, 1),
    );
    assert_eq!(
        state
            .result_nul_paths(SystemTime::now(), true, false, false, true)
            .unwrap(),
        state
            .result_nul_paths(SystemTime::now(), true, false, false, false)
            .unwrap(),
    );
    state.last_query.as_mut().unwrap().2.push("other");
    assert!(
        state
            .result_nul_paths(SystemTime::now(), true, true, false, false)
            .is_err()
    );
}

#[test]
fn nul_export_deduplicates_archive_members_and_native_container_rows() {
    use crate::search::SearchLocation;

    let mut state = json_state();
    let archive = state.root.join("bundle.zip");
    state.results[0].location = SearchLocation::Native(archive.clone());
    state.results[1].location = SearchLocation::ArchiveMember {
        archive,
        member: "another".into(),
        index: 8,
    };

    assert_eq!(
        state
            .result_nul_paths(SystemTime::now(), false, true, true, false)
            .unwrap(),
        (b"bundle.zip\0".to_vec(), 1)
    );
}

#[test]
fn add_results_with_selected_extensions_uses_visible_file_seeds() {
    let mut state = FindState {
        results: vec![
            hit("a.pdf", None),
            hit("README", None),
            hit("sub/b.pdf", None),
            hit("sub/Makefile", None),
            hit("hidden.txt", None),
            hit("other.txt", None),
            hit("dir.pdf", None),
        ],
        ..Default::default()
    };
    for index in [0, 2, 6] {
        state.results[index].entry.extension = "pdf".into();
    }
    for index in [4, 5] {
        state.results[index].entry.extension = "txt".into();
    }
    state.results[6].entry.is_dir = true;
    state
        .hidden_results
        .insert(state.results[4].location.clone());
    state
        .selected_results
        .extend([0, 1, 4].map(|index| state.results[index].location.clone()));

    state.add_results_with_selected_extensions();

    assert_eq!(
        state.selected_results,
        state.results[..5]
            .iter()
            .map(|hit| hit.location.clone())
            .collect()
    );
}

#[test]
fn add_results_with_selected_stems_matches_multiple_names_across_folders() {
    let mut state = FindState {
        results: vec![
            hit("report.pdf", None),
            hit("notes", None),
            hit("sub/report.txt", None),
            hit("sub/notes.md", None),
            hit("report.tar.gz", None),
            hit("Report.txt", None),
        ],
        ..Default::default()
    };
    state
        .selected_results
        .extend(state.results[..2].iter().map(|hit| hit.location.clone()));

    state.add_results_with_selected_stems();

    assert_eq!(
        state.selected_results,
        state.results[..4]
            .iter()
            .map(|hit| hit.location.clone())
            .collect()
    );
}

#[test]
fn add_results_with_selected_names_keeps_suffix_and_case() {
    let mut state = FindState {
        results: vec![
            hit("report.pdf", None),
            hit("notes", None),
            hit("sub/report.pdf", None),
            hit("sub/notes", None),
            hit("report.txt", None),
            hit("Report.pdf", None),
            hit("dir/notes", None),
        ],
        ..Default::default()
    };
    state.results[6].entry.is_dir = true;
    state
        .selected_results
        .extend(state.results[..2].iter().map(|hit| hit.location.clone()));

    state.add_results_with_selected_names();

    assert_eq!(
        state.selected_results,
        state.results[..4]
            .iter()
            .map(|hit| hit.location.clone())
            .collect()
    );
}

#[test]
fn add_results_from_selected_folders_uses_direct_parents_and_visible_seeds() {
    let mut state = FindState {
        results: vec![
            hit("one/a", None),
            hit("two/b", None),
            hit("one/c", None),
            hit("two/d", None),
            hit("one/nested/e", None),
            hit("hidden/f", None),
            hit("hidden/g", None),
            hit("two/hidden", None),
        ],
        ..Default::default()
    };
    state
        .hidden_results
        .extend([5, 7].map(|index| state.results[index].location.clone()));
    state
        .selected_results
        .extend([0, 1, 5].map(|index| state.results[index].location.clone()));

    state.add_results_from_selected_folders();

    assert_eq!(
        state.selected_results,
        [0, 1, 2, 3, 5]
            .into_iter()
            .map(|index| state.results[index].location.clone())
            .collect()
    );
}

#[test]
fn structured_reports_record_the_applied_limit_instead_of_the_draft_limit() {
    let mut state = json_state();
    state.applied_result_limit = Some(3);
    state.result_limit = 20;
    state.truncated = true;
    for format in [
        FindCopyFormat::DetailsJson,
        FindCopyFormat::DetailsJsonLines,
    ] {
        state.result_copy_format = format;
        let (text, _) = state
            .result_json(SystemTime::now(), false)
            .unwrap()
            .unwrap();
        let document = if format == FindCopyFormat::DetailsJsonLines {
            text.lines().next().unwrap()
        } else {
            &text
        };
        let report: serde_json::Value = serde_json::from_str(document).unwrap();
        assert_eq!(report["context"]["result_limit"], 3);
        assert_eq!(report["context"]["draft_differs"], true);
        assert_eq!(report["partial"], true);
    }
}

#[test]
fn saved_search_restores_its_limit_and_legacy_searches_use_the_default() {
    let mut definition = crate::smart_folder::Definition {
        pinned: false,
        name: "Reports".into(),
        root: PathBuf::from("/docs"),
        query: crate::query::Query::default(),
        result_limit: Some(25),
    };
    let encoded = serde_json::to_string(&definition).unwrap();
    let decoded = serde_json::from_str(&encoded).unwrap();
    assert_eq!(FindState::from_definition(&decoded).result_limit, 25);

    definition.result_limit = None;
    let encoded = serde_json::to_string(&definition).unwrap();
    assert!(!encoded.contains("result_limit"));
    let decoded = serde_json::from_str(&encoded).unwrap();
    assert_eq!(
        FindState::from_definition(&decoded).result_limit,
        crate::search::DEFAULT_RESULT_CAP
    );
}

#[test]
fn search_depth_presets_replace_depth_bounds_and_preserve_other_conditions() {
    use crate::query::Predicate;

    let mut state = FindState {
        expression: "name:report depth:2..5 archives:off".into(),
        ..Default::default()
    };
    let mut expected = state.build_query().unwrap();
    expected
        .predicates
        .retain(|predicate| !matches!(predicate, Predicate::MinDepth(_) | Predicate::MaxDepth(_)));
    assert!(state.set_search_depth(Some(Predicate::MaxDepth(1))));
    expected.predicates.push(Predicate::MaxDepth(1));
    assert_eq!(state.build_query().unwrap(), expected);
    assert!(!state.set_search_depth(Some(Predicate::MaxDepth(1))));

    let bounds = crate::query::parse_depth("2..4").unwrap();
    assert!(state.set_search_depth(bounds.clone()));
    assert!(state.build_query().unwrap().predicates.ends_with(&bounds));
    assert!(crate::query::parse_depth("4..2").is_err());
    assert!(state.set_search_depth(None));
    expected.predicates.pop();
    assert_eq!(state.build_query().unwrap(), expected);
}

#[test]
fn archive_search_menu_updates_the_query_without_losing_depth() {
    use crate::query::Predicate;
    let mut state = FindState {
        expression: "depth:<=2 archives:off name:report".into(),
        ..Default::default()
    };

    assert!(state.set_search_archives(true));
    assert_eq!(
        state.build_query().unwrap().predicates,
        [
            Predicate::MaxDepth(2),
            Predicate::NameContains("report".into()),
            Predicate::SearchArchives(true)
        ]
    );
    assert!(!state.set_search_archives(true));
    assert!(state.set_search_archives(false));
    assert!(
        state
            .build_query()
            .unwrap()
            .predicates
            .contains(&Predicate::SearchArchives(false))
    );
}

#[test]
fn hidden_file_menu_replaces_the_hidden_condition_without_changing_archive_scope() {
    use crate::query::{HiddenMode, Predicate};
    let mut state = FindState {
        expression: "hidden:include archives:off".into(),
        ..Default::default()
    };
    for mode in [HiddenMode::Exclude, HiddenMode::Only, HiddenMode::Include] {
        assert!(state.set_search_hidden(mode));
        assert_eq!(
            state.build_query().unwrap().predicates,
            [Predicate::SearchArchives(false), Predicate::Hidden(mode)]
        );
    }
}

#[test]
fn case_menu_replaces_previous_case_mode_and_preserves_search_terms() {
    use crate::query::Predicate;
    let mut state = FindState {
        expression: "case:smart name:Report archives:off".into(),
        ..Default::default()
    };
    for (setting, predicate) in [
        (Some(true), Predicate::CaseSensitive(true)),
        (Some(false), Predicate::CaseSensitive(false)),
        (None, Predicate::SmartCase),
    ] {
        assert!(state.set_search_case(setting));
        assert_eq!(
            state.build_query().unwrap().predicates,
            [
                Predicate::NameContains("Report".into()),
                Predicate::SearchArchives(false),
                predicate
            ]
        );
    }
}

#[test]
fn search_type_choices_round_trip_single_types_and_mixed_special_types() {
    use crate::query::{Predicate, SpecialFileType, TypeCondition};
    let mut state = FindState {
        expression: "depth:<=2".into(),
        ..Default::default()
    };
    for &(_, kind) in super::ENTRY_TYPE_CHOICES {
        assert!(state.set_search_types(vec![kind]));
        assert_eq!(
            state.build_query().unwrap().predicates,
            [Predicate::MaxDepth(2), kind.predicate()],
        );
    }

    let group = vec![
        TypeCondition::Special(SpecialFileType::Fifo),
        TypeCondition::Special(SpecialFileType::Socket),
        TypeCondition::Executable,
    ];
    assert!(state.set_search_types(group.clone()));
    assert_eq!(
        state.build_query().unwrap().predicates,
        [Predicate::MaxDepth(2), Predicate::TypesAny(group)],
    );
}

#[test]
fn search_type_menu_replaces_type_conditions_and_preserves_other_terms() {
    use crate::query::{Predicate, TypeCondition};
    let mut state = FindState {
        expression: "types:file,folder type:regular depth:<=2".into(),
        ..Default::default()
    };

    assert!(state.set_search_types(vec![TypeCondition::BrokenSymlink]));
    assert_eq!(
        state.build_query().unwrap().predicates,
        [Predicate::MaxDepth(2), Predicate::BrokenSymlinks]
    );
    let types = vec![TypeCondition::File, TypeCondition::Symlink];
    assert!(state.set_search_types(types.clone()));
    assert_eq!(
        state.build_query().unwrap().predicates,
        [Predicate::MaxDepth(2), Predicate::TypesAny(types)]
    );
    assert!(state.set_search_types(Vec::new()));
    assert_eq!(
        state.build_query().unwrap().predicates,
        [Predicate::MaxDepth(2)]
    );
}

#[test]
fn search_size_presets_replace_logical_size_but_preserve_allocation_and_type() {
    use crate::query::Predicate;
    let mut state = FindState {
        expression: "size:>=10B size:<=20B type:file allocated:>=4KiB".into(),
        ..Default::default()
    };

    assert!(state.set_search_size(Some(Predicate::MaxSize(0))));
    assert_eq!(
        state.build_query().unwrap().predicates,
        [
            Predicate::FilesOnly,
            Predicate::MinAllocated(4096),
            Predicate::MaxSize(0)
        ]
    );
    let bounds = crate::query::parse_size("10MiB..200MiB").unwrap();
    assert!(state.set_search_size(bounds.clone()));
    assert!(state.build_query().unwrap().predicates.ends_with(&bounds));
    assert!(crate::query::parse_size("200MiB..10MiB").is_err());
    assert!(state.set_search_size(None));
    assert_eq!(
        state.build_query().unwrap().predicates,
        [Predicate::FilesOnly, Predicate::MinAllocated(4096)]
    );
}

#[test]
fn disk_usage_filter_replaces_allocation_bounds_without_changing_logical_size() {
    use crate::query::Predicate;
    let mut state = FindState {
        expression: "size:>=10MiB allocated:>=4KiB".into(),
        ..Default::default()
    };
    let bounds = crate::query::parse_allocated("0B..1MiB").unwrap();
    assert!(state.set_search_allocated(bounds));
    assert_eq!(
        state.build_query().unwrap().predicates,
        [
            Predicate::MinSize(10 << 20),
            Predicate::MinAllocated(0),
            Predicate::MaxAllocated(1 << 20)
        ]
    );
    assert!(state.set_search_allocated(None));
    assert_eq!(
        state.build_query().unwrap().predicates,
        [Predicate::MinSize(10 << 20)]
    );
}

#[test]
fn modification_period_presets_replace_only_modification_conditions() {
    use crate::query::{AgeComparison, Predicate};
    let mut state = FindState {
        expression: "after:2026-01-01 created-before:2026-02-01 date:>=5d".into(),
        ..Default::default()
    };
    assert!(state.set_modified_within(Some(3_600)));
    assert_eq!(
        state.build_query().unwrap().predicates,
        [
            Predicate::CreatedBefore("2026-02-01".into()),
            Predicate::AgeSeconds {
                comparison: AgeComparison::AtMost,
                seconds: 3_600
            },
        ],
    );
    assert!(state.set_modified_within(None));
    assert_eq!(
        state.build_query().unwrap().predicates,
        [Predicate::CreatedBefore("2026-02-01".into())]
    );
}

#[test]
fn modification_date_range_validates_order_and_keeps_other_timestamps() {
    use crate::query::Predicate;
    let bounds =
        super::date_bounds(super::SearchDate::Modified, "2026-01-01", "2026-02-01").unwrap();
    assert!(super::date_bounds(super::SearchDate::Modified, "2026-02-01", "2026-01-01").is_err());
    assert!(super::date_bounds(super::SearchDate::Modified, "2026-02-30", "").is_err());
    assert!(super::date_bounds(super::SearchDate::Modified, "@0", "@0").is_err());
    assert_eq!(
        super::date_bounds(super::SearchDate::Modified, "@-1", "@1").unwrap(),
        vec![
            crate::query::Predicate::ModifiedAfter("@-1".into()),
            crate::query::Predicate::ModifiedBefore("@1".into()),
        ],
    );
    assert_eq!(
        super::date_bounds(super::SearchDate::Modified, "", "2026-02-01")
            .unwrap()
            .len(),
        1
    );
    let mut state = FindState {
        expression: "age:<=1h created-after:2025-01-01".into(),
        ..Default::default()
    };
    assert!(state.set_date_bounds(super::SearchDate::Modified, bounds.clone()));
    let query = state.build_query().unwrap();
    assert_eq!(
        query.predicates[0],
        Predicate::CreatedAfter("2025-01-01".into())
    );
    assert_eq!(query.predicates[1..], bounds);
}

#[test]
fn date_filters_for_creation_access_and_metadata_change_are_independent() {
    use super::{SearchDate, date_bounds};
    use crate::query::Predicate;

    let mut state = FindState {
        expression: "age:<=1h".into(),
        ..Default::default()
    };
    for field in [
        SearchDate::Created,
        SearchDate::Accessed,
        SearchDate::Changed,
    ] {
        assert!(state.set_date_bounds(field, date_bounds(field, "2026-01-01", "").unwrap()));
    }
    assert!(state.set_date_bounds(SearchDate::Accessed, None));
    let predicates = state.build_query().unwrap().predicates;
    assert_eq!(predicates.len(), 3);
    assert!(matches!(predicates[0], Predicate::AgeSeconds { .. }));
    assert_eq!(predicates[1], Predicate::CreatedAfter("2026-01-01".into()));
    assert_eq!(predicates[2], Predicate::ChangedAfter("2026-01-01".into()));
}

#[test]
fn name_mask_controls_preserve_content_and_directory_exclusions() {
    use crate::query::Predicate;
    let mut state = FindState {
        expression: "content:revenue excludedir:cache glob:*.txt excludefile:old-*".into(),
        ..Default::default()
    };
    let mut masks = super::name_masks("*.pdf", "draft-*").unwrap();
    masks.extend(super::directory_masks("cache").unwrap());
    assert!(super::name_masks("", "folder/file").is_err());
    assert!(state.set_search_name_masks(masks.clone()));
    assert_eq!(
        state.build_query().unwrap().predicates,
        [vec![Predicate::ContentContains("revenue".into())], masks].concat()
    );
}

#[test]
fn date_controls_show_the_effective_bounds_for_their_own_timestamp() {
    let query = crate::query::Query::parse(
        "after:2026-01-01 after:2026-01-10 before:2026-03-01 before:2026-02-01 created-after:2025-01-01",
        crate::query::MatchMode::Exact,
    ).unwrap();
    assert_eq!(
        super::SearchDate::Modified.fields(&query),
        ("2026-01-10".into(), "2026-02-01".into())
    );
    assert_eq!(
        super::SearchDate::Created.fields(&query),
        ("2025-01-01".into(), String::new())
    );
}

#[test]
fn name_mask_fields_round_trip_multiple_conditions_and_preserve_spaces() {
    let mut state = FindState {
        expression: "glob:*.pdf glob:report* excludefile:draft-* excludefile:old-*".into(),
        ..Default::default()
    };
    let fields = state.name_mask_fields().unwrap();
    assert_eq!(
        fields,
        (
            "*.pdf\nreport*".into(),
            "draft-*\nold-*".into(),
            String::new()
        )
    );
    assert!(!state.set_search_name_masks(super::name_masks(&fields.0, &fields.1).unwrap()));
    assert_eq!(
        super::name_masks(" report* ", "").unwrap(),
        [crate::query::Predicate::NameGlob(" report* ".into())]
    );
}

#[test]
fn restoring_applied_search_reverts_draft_without_replacing_results() {
    let mut state = json_state();
    state.applied_result_limit = Some(3);
    state.result_limit = 20;
    state.root.push("elsewhere");
    state.expression = "draft".into();
    state.mode = crate::query::MatchMode::Regex;
    state.pending_rerun = true;
    let expected = state.last_query.clone().unwrap();

    assert!(state.search_draft_differs());
    state.restore_applied_search("cache".into());

    assert_eq!(
        (state.expression.clone(), state.mode, state.root.clone()),
        expected
    );
    assert_eq!(state.result_limit, 3);
    assert_eq!(state.results.len(), 3);
    assert!(!state.pending_rerun);
    assert!(!state.search_draft_differs());
}

#[test]
fn retained_result_labels_use_the_applied_folder_after_editing_the_root() {
    let mut state = json_state();
    state.root.push("different");
    assert_eq!(
        state.results[0].relative_to(state.result_root()),
        PathBuf::from("report-a")
    );
}

#[test]
fn excluding_a_result_folder_adds_one_root_relative_mask_to_the_draft() {
    use crate::query::Predicate;

    let mut state = json_state();
    let root = state.root.clone();
    let folder = root.join("nested").join("draft reports");
    let before = state.build_query().unwrap().predicates;

    assert!(state.exclude_result_folder(&folder));
    let mut expected = before;
    expected.push(Predicate::ExcludeDirGlob("./nested/draft reports".into()));
    assert_eq!(state.build_query().unwrap().predicates, expected);
    assert!(!state.exclude_result_folder(&folder));
    assert!(!state.exclude_result_folder(&root));
    assert!(!state.exclude_result_folder(&root.join("../outside")));
    assert!(!state.exclude_result_folder(&root.join("wild*card")));
    assert!(!state.exclude_result_folder(&root.join("wild?card")));

    state.root.push("different");
    assert!(!state.exclude_result_folder(&folder));
    assert_eq!(state.build_query().unwrap().predicates, expected);
}

#[test]
fn exact_result_paths_keep_archive_scope_and_refuse_a_changed_root() {
    use crate::query::Predicate;
    use crate::search::SearchLocation;

    let mut state = json_state();
    let root = state.root.clone();
    let path = SearchLocation::Native(root.join("Team notes/[draft].txt"));
    let member = SearchLocation::ArchiveMember {
        archive: root.join("bundles/June.zip"),
        member: PathBuf::from("Team notes/[draft].txt"),
        index: 3,
    };
    let native = state.result_exact_path(&path).unwrap();
    let archived = state.result_exact_path(&member).unwrap();
    assert_eq!(native, "Team notes/[draft].txt");
    assert_eq!(archived, "bundles/June.zip!/Team notes/[draft].txt");
    let condition = Predicate::PathExact {
        path: archived,
        exclude: true,
    };
    assert!(state.add_result_condition(condition.clone()));
    assert!(!state.add_result_condition(condition.clone()));
    assert!(state.build_query().unwrap().predicates.contains(&condition));

    assert!(
        state
            .result_exact_path(&SearchLocation::Native(root.join("../outside")))
            .is_none()
    );
    state.root.push("different");
    assert!(state.result_exact_path(&path).is_none());
    assert!(state.result_exact_path(&member).is_none());
}

#[test]
fn excluding_a_result_file_name_adds_one_literal_mask_to_the_draft() {
    use crate::query::Predicate;

    let mut state = json_state();
    let mut expected = state.build_query().unwrap().predicates;
    let mut entry = hit("quarterly [draft].txt", None).entry;
    let exclusion = FindState::result_file_name_exclusion(&entry).unwrap();
    assert_eq!(
        exclusion,
        Predicate::ExcludeFileGlob("quarterly [draft].txt".into())
    );
    assert!(state.add_result_condition(exclusion.clone()));
    assert!(!state.add_result_condition(exclusion.clone()));
    expected.push(exclusion);
    assert_eq!(state.build_query().unwrap().predicates, expected);

    entry.is_dir = true;
    assert!(FindState::result_file_name_exclusion(&entry).is_none());
    assert!(FindState::result_file_name_exclusion(&hit("wild*.txt", None).entry).is_none());
}

#[test]
fn excluding_an_extension_group_uses_the_same_extension_as_grouping() {
    use crate::query::{MatchMode, Predicate, Query};

    let mut state = json_state();
    let mut entry = hit("report.TXT", None).entry;
    entry.extension = "txt".into();
    let exclusion = FindState::result_extension_exclusion(&entry).unwrap();
    assert_eq!(exclusion, Predicate::ExcludeExtension("txt".into()));
    assert!(state.add_result_condition(exclusion.clone()));
    assert!(!state.add_result_condition(exclusion));

    let query = state.build_query().unwrap();
    query.validate().unwrap();
    assert_eq!(
        Query::parse(&query.to_expression(), query.mode).unwrap(),
        query
    );
    assert_eq!(
        Query::parse("excludeext:.TXT", MatchMode::Exact)
            .unwrap()
            .predicates,
        [Predicate::ExcludeExtension("txt".into())]
    );
    assert!(!query.matches_metadata(&entry, SystemTime::UNIX_EPOCH));

    entry.is_dir = true;
    assert!(FindState::result_extension_exclusion(&entry).is_none());
    assert!(query.matches_metadata(&entry, SystemTime::UNIX_EPOCH));

    let no_extension = hit("report", None).entry;
    assert!(query.matches_metadata(&no_extension, SystemTime::UNIX_EPOCH));
    let exclusion = FindState::result_extension_exclusion(&no_extension).unwrap();
    assert_eq!(exclusion, Predicate::ExcludeNoExtension);
    assert!(state.add_result_condition(exclusion));
    assert!(
        !state
            .build_query()
            .unwrap()
            .matches_metadata(&no_extension, SystemTime::UNIX_EPOCH)
    );
}

#[test]
fn keeping_an_extension_group_replaces_the_positive_extension_condition() {
    use crate::query::{Predicate, Query};

    let mut state = json_state();
    state.expression = "name:report exts:txt,pdf excludedir:./cache case:sensitive".into();
    assert!(state.keep_result_extension("pdf".into()));
    assert!(!state.keep_result_extension("pdf".into()));

    let query = state.build_query().unwrap();
    assert_eq!(
        query.predicates,
        [
            Predicate::NameContains("report".into()),
            Predicate::ExcludeDirGlob("./cache".into()),
            Predicate::CaseSensitive(true),
            Predicate::OnlyExtension("pdf".into()),
        ]
    );
    query.validate().unwrap();
    assert_eq!(
        Query::parse(&query.to_expression(), query.mode).unwrap(),
        query
    );
    let mut entry = hit("report.PDF", None).entry;
    entry.extension = "pdf".into();
    assert!(query.matches_metadata(&entry, SystemTime::UNIX_EPOCH));
    entry.is_dir = true;
    assert!(!query.matches_metadata(&entry, SystemTime::UNIX_EPOCH));

    assert!(state.keep_result_extension(String::new()));
    let query = state.build_query().unwrap();
    assert!(query.matches_metadata(&hit("report", None).entry, SystemTime::UNIX_EPOCH));
    entry.is_dir = false;
    assert!(!query.matches_metadata(&entry, SystemTime::UNIX_EPOCH));
}

#[test]
fn searching_for_an_exact_result_name_preserves_the_other_conditions() {
    use crate::query::Predicate;

    let mut state = json_state();
    state.expression = "name:report type:file excludedir:./cache".into();
    let mut expected = state.build_query().unwrap().predicates;
    let name = "report [draft] \"a\".txt";
    let condition = Predicate::NameExact(name.into());
    assert!(state.add_result_condition(condition.clone()));
    assert!(!state.add_result_condition(condition.clone()));
    expected.push(condition);

    let query = state.build_query().unwrap();
    assert_eq!(query.predicates, expected);
    assert!(query.matches_metadata(&hit(name, None).entry, SystemTime::UNIX_EPOCH));
    assert!(!query.matches_metadata(&hit("report draft.txt", None).entry, SystemTime::UNIX_EPOCH));
}

#[test]
fn searching_selected_names_matches_either_exact_name_and_keeps_other_conditions() {
    let mut state = json_state();
    state.mode = crate::query::MatchMode::Regex;
    state.expression = "name:report nameexact:old type:file".into();
    state.results = vec![
        hit("report [one].txt", None),
        hit("report (two).txt", None),
        hit("report hidden.txt", None),
    ];
    state.selected_results = state
        .results
        .iter()
        .map(|hit| hit.location.clone())
        .collect();
    state
        .hidden_results
        .insert(state.results[2].location.clone());

    assert!(state.search_selected_names(false).unwrap());
    assert!(!state.search_selected_names(false).unwrap());
    let query = state.build_query().unwrap();
    for (name, expected) in [
        ("report [one].txt", true),
        ("report (two).txt", true),
        ("report hidden.txt", false),
        ("report one.txt", false),
    ] {
        assert_eq!(
            query.matches_metadata(&hit(name, None).entry, SystemTime::UNIX_EPOCH),
            expected
        );
    }
    let mut folder = hit("report (two).txt", None).entry;
    folder.is_dir = true;
    assert!(!query.matches_metadata(&folder, SystemTime::UNIX_EPOCH));
}

#[test]
fn pasted_exact_search_names_preserve_literals_and_clear_only_the_name_list() {
    let mut state = json_state();
    state.expression = "type:file nameexact:old".into();
    let pasted = "report [one].txt\r\n report * \\two.txt \r\nreport [one].txt\r\n";
    let names = super::parse_exact_search_names(pasted).unwrap();
    assert_eq!(names, [" report * \\two.txt ", "report [one].txt"]);
    assert!(state.set_exact_search_names(names, false).unwrap());
    assert_eq!(
        state.exact_search_names_text(false).unwrap(),
        " report * \\two.txt \nreport [one].txt"
    );

    assert!(super::parse_exact_search_names("one.txt\n../bad.txt").is_err());
    let oversized = (0..65).map(|n| format!("{n}\n")).collect::<String>();
    assert!(super::parse_exact_search_names(&oversized).is_err());
    assert!(state.set_exact_search_names(Vec::new(), false).unwrap());
    assert_eq!(state.expression, "type:file");
}

#[test]
fn excluding_pasted_exact_names_preserves_the_inclusion_list_and_other_filters() {
    let mut state = json_state();
    state.expression = "type:file anynameexact:keep.txt anynameexact:\"report [old].txt\"".into();
    let original = state.build_query().unwrap();
    let names = super::parse_exact_search_names("report [old].txt\r\nother?.txt\r\n").unwrap();

    assert!(state.set_exact_search_names(names, true).unwrap());
    assert_eq!(
        state.exact_search_names_text(true).unwrap(),
        "other?.txt\nreport [old].txt"
    );
    let query = state.build_query().unwrap();
    for (name, expected) in [("keep.txt", true), ("report [old].txt", false)] {
        assert_eq!(
            query.matches_metadata(&hit(name, None).entry, SystemTime::UNIX_EPOCH),
            expected
        );
    }
    assert!(state.set_exact_search_names(Vec::new(), true).unwrap());
    assert_eq!(state.build_query().unwrap(), original);
}

#[test]
fn excluding_selected_exact_names_extends_the_current_exclusions() {
    let mut state = json_state();
    state.expression = "type:file notnameexact:older.txt".into();
    state.results = vec![hit("report [old].txt", None), hit("hidden.txt", None)];
    state.selected_results = state
        .results
        .iter()
        .map(|hit| hit.location.clone())
        .collect();
    state
        .hidden_results
        .insert(state.results[1].location.clone());

    assert!(state.search_selected_names(true).unwrap());
    assert!(!state.search_selected_names(true).unwrap());
    assert_eq!(
        state.exact_search_names_text(true).unwrap(),
        "older.txt\nreport [old].txt"
    );
    let query = state.build_query().unwrap();
    for (name, expected) in [
        ("older.txt", false),
        ("report [old].txt", false),
        ("report old.txt", true),
        ("hidden.txt", true),
    ] {
        assert_eq!(
            query.matches_metadata(&hit(name, None).entry, SystemTime::UNIX_EPOCH),
            expected
        );
    }
}

#[test]
fn copied_exact_name_list_round_trips_and_refuses_line_breaks() {
    let mut state = json_state();
    state.result_copy_format = FindCopyFormat::ExactNameList;
    state.results = vec![
        hit("dir/ report?.txt ", None),
        hit("other/ report?.txt ", None),
        hit("tab\tname.txt", None),
        hit("broken\nname.txt", None),
    ];
    state.selected_results = state.results[..3]
        .iter()
        .map(|hit| hit.location.clone())
        .collect();

    let (text, count) = state
        .prepare_result_copy(SystemTime::UNIX_EPOCH, true)
        .unwrap();
    assert_eq!(count, 2);
    assert_eq!(text, " report?.txt \ntab\tname.txt");
    assert_eq!(
        super::parse_exact_search_names(&text).unwrap(),
        [" report?.txt ", "tab\tname.txt"]
    );
    assert!(
        state
            .prepare_result_copy(SystemTime::UNIX_EPOCH, false)
            .is_none()
    );
    assert!(
        state
            .result_action_error
            .as_deref()
            .unwrap()
            .contains("line break")
    );
}

#[test]
fn content_condition_menu_composes_with_existing_query_and_preserves_it_on_error() {
    use super::{ContentBoundary, ContentConditionDraft};
    use crate::query::Predicate;

    let mut state = FindState {
        expression: "ext:log case:smart".into(),
        ..Default::default()
    };
    let mut draft = ContentConditionDraft {
        boundary: ContentBoundary::Line,
        pattern: "ready [0-9]+".into(),
        regex: true,
        exclude: false,
        ..Default::default()
    };
    assert!(state.add_content_condition(draft.predicate()).unwrap());
    assert!(!state.add_content_condition(draft.predicate()).unwrap());
    draft.boundary = ContentBoundary::Word;
    draft.exclude = true;
    draft.pattern = "[".into();
    let before = state.expression.clone();
    assert!(state.add_content_condition(draft.predicate()).is_err());
    assert_eq!(state.expression, before);
    draft.pattern = "ERR[0-9]+".into();
    assert!(state.add_content_condition(draft.predicate()).unwrap());
    let parsed = state.build_query().unwrap();
    assert!(parsed.predicates.contains(&Predicate::SmartCase));
    assert!(
        parsed
            .predicates
            .contains(&Predicate::Extension("log".into()))
    );
    assert!(
        parsed
            .predicates
            .contains(&Predicate::ContentLineRegex("ready [0-9]+".into()))
    );
    assert!(
        parsed
            .predicates
            .contains(&Predicate::ContentWordRegexExcludes("ERR[0-9]+".into()))
    );
}

#[test]
fn path_mask_editor_keeps_other_filters_and_rejects_invalid_drafts() {
    let mut state = FindState {
        expression:
            r#"pathglob:"Team files/**/*.txt" notpathglob:**/old* excludedir:cache ext:txt"#.into(),
        ..Default::default()
    };
    let (include, exclude) = state.path_mask_fields(false, false).unwrap();
    assert_eq!(include, "Team files/**/*.txt");
    assert_eq!(exclude, "**/old*");
    assert!(
        !state
            .set_search_path_masks(&include, &exclude, false, false)
            .unwrap()
    );

    let previous = state.expression.clone();
    assert!(
        state
            .set_search_path_masks("../*", "", false, false)
            .is_err()
    );
    assert_eq!(state.expression, previous);
    assert!(
        state
            .set_search_path_masks("Work/**/*.txt\n**/Notes?.txt", "**/draft*", false, false)
            .unwrap()
    );
    assert_eq!(
        state.path_mask_fields(false, false).unwrap(),
        ("Work/**/*.txt\n**/Notes?.txt".into(), "**/draft*".into()),
    );
    assert!(
        state
            .set_search_path_masks("**/REPORT.TXT", "", true, false)
            .unwrap()
    );
    assert!(state.set_search_path_masks("", "", false, false).unwrap());
    assert_eq!(
        state.path_mask_fields(true, false).unwrap().0,
        "**/REPORT.TXT"
    );
    assert!(state.set_search_path_masks("", "", true, false).unwrap());
    assert_eq!(state.expression, "excludedir:cache ext:txt");

    assert!(
        state
            .set_search_path_masks("src/**", "", false, false)
            .unwrap()
    );
    assert!(
        state
            .set_search_path_masks("**/Projects/**", "**/tmp/**", false, true)
            .unwrap()
    );
    assert!(
        state
            .set_search_path_masks("**/REPORT.TXT", "", true, true)
            .unwrap()
    );
    assert_eq!(
        state.path_mask_fields(false, true).unwrap(),
        ("**/Projects/**".into(), "**/tmp/**".into()),
    );
    assert!(state.set_search_path_masks("", "", false, true).unwrap());
    assert_eq!(state.path_mask_fields(false, false).unwrap().0, "src/**");
    assert_eq!(
        state.path_mask_fields(true, true).unwrap().0,
        "**/REPORT.TXT"
    );
    assert_eq!(
        state.path_mask_fields(false, true).unwrap(),
        (String::new(), String::new())
    );
}

#[test]
fn folder_marker_editor_loads_and_replaces_only_markers() {
    let mut state = FindState {
        expression:
            r#"ext:rs ignore-contain:.nosearch ignore-contain:"skip marker" excludedir:cache"#
                .into(),
        ..Default::default()
    };
    assert_eq!(
        state.folder_marker_text().unwrap(),
        ".nosearch\nskip marker"
    );
    let before = state.expression.clone();
    assert!(
        !state
            .set_folder_markers(".nosearch\nskip marker\n.nosearch")
            .unwrap()
    );
    assert!(state.set_folder_markers("sub/marker").is_err());
    assert_eq!(state.expression, before);
    assert!(state.set_folder_markers(".skip\n leave spaces ").unwrap());
    assert_eq!(state.folder_marker_text().unwrap(), ".skip\n leave spaces ");
    assert!(state.set_folder_markers("").unwrap());
    assert_eq!(state.expression, "ext:rs excludedir:cache");
}

#[test]
fn search_selected_exact_paths_preserves_namesakes_and_rejects_stale_root() {
    use crate::query::Predicate;

    let mut state = json_state();
    state
        .selected_results
        .extend(state.results.iter().map(|hit| hit.location.clone()));
    state
        .hidden_results
        .insert(state.results[1].location.clone());
    assert!(state.search_selected_paths(false).unwrap());
    let query = state.build_query().unwrap();
    assert!(query.predicates.contains(&Predicate::PathExactAny(vec![
        "bundle.zip!/report-a".into(),
        "report-a".into(),
    ])));
    assert!(!state.search_selected_paths(false).unwrap());
    assert!(state.search_selected_paths(true).unwrap());
    assert!(!state.search_selected_paths(true).unwrap());

    let before = state.expression.clone();
    state.root.push("different");
    assert!(state.search_selected_paths(false).is_err());
    assert_eq!(state.expression, before);
}

#[test]
fn exact_path_editor_replaces_only_its_list_and_preserves_literal_paths() {
    let mut state = FindState {
        expression: r#"pathexact:"team notes/report.txt" ext:txt notpathexact:archive/report.txt"#
            .into(),
        ..Default::default()
    };
    assert_eq!(
        state.exact_search_paths_text(false).unwrap(),
        "team notes/report.txt"
    );
    let original = state.expression.clone();
    assert!(
        !state
            .set_exact_search_paths_text("team notes/report.txt", false)
            .unwrap()
    );
    assert!(
        state
            .set_exact_search_paths_text("../report.txt", false)
            .is_err()
    );
    assert_eq!(state.expression, original);
    assert!(
        state
            .set_exact_search_paths_text(
                "bundles/june.zip!/report.txt\r\nteam notes/[draft].txt\nteam notes/[draft].txt",
                false,
            )
            .unwrap()
    );
    assert_eq!(
        state.exact_search_paths_text(false).unwrap(),
        "bundles/june.zip!/report.txt\nteam notes/[draft].txt",
    );
    assert_eq!(
        state.exact_search_paths_text(true).unwrap(),
        "archive/report.txt"
    );
    assert!(state.set_exact_search_paths_text("", true).unwrap());
    assert!(state.set_exact_search_paths_text("", false).unwrap());
    assert_eq!(state.expression, "ext:txt");
}

#[test]
fn custom_result_template_uses_selected_visible_rows_and_refuses_invalid_output() {
    let mut state = json_state();
    state.result_copy_format = FindCopyFormat::CustomTemplate;
    state.result_template = "{{{/}}} | {/.}".into();
    state.selected_results.clear();
    state
        .selected_results
        .insert(state.results[2].location.clone());
    let (text, count) = state
        .prepare_result_copy(SystemTime::UNIX_EPOCH, true)
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(text, "{report-a} | report-a");
    assert!(state.result_action_error.is_none());

    state.result_template = "{unknown}".into();
    assert!(
        state
            .prepare_result_copy(SystemTime::UNIX_EPOCH, true)
            .is_none()
    );
    assert!(
        state
            .result_action_error
            .as_deref()
            .unwrap()
            .contains("Unknown template field")
    );
}

#[test]
fn custom_result_template_keeps_directory_suffixes_and_caps_output() {
    use std::path::Path;

    let path = Path::new("scope").join("backup.tar.gz");
    let directory = Path::new("scope").join("v1.2");
    use super::result_template::Row;
    let rows = [
        Row {
            path: path.as_path(),
            target: path.as_path(),
            is_dir: false,
            position: None,
            match_text: None,
            first_occurrence: None,
            owner_uid: None,
            owner_gid: None,
        },
        Row {
            path: directory.as_path(),
            target: directory.as_path(),
            is_dir: true,
            position: None,
            match_text: None,
            first_occurrence: None,
            owner_uid: None,
            owner_gid: None,
        },
    ];
    let (text, count) = super::result_template::format("{/.}", rows.into_iter(), None, false)
        .unwrap()
        .unwrap();
    assert_eq!(count, 2);
    assert_eq!(text, "backup.tar\nv1.2");
    assert!(
        super::result_template::format("{//}", rows.into_iter(), None, false)
            .unwrap()
            .is_some()
    );
    let repeated = std::iter::repeat_n(rows[0], 300);
    assert!(super::result_template::format(&"x".repeat(4096), repeated, None, false).is_err());
}

#[test]
fn relative_template_example_and_export_keep_the_applied_root() {
    let mut state = json_state();
    state.result_copy_format = FindCopyFormat::CustomTemplate;
    state.result_template = "{relative}".into();
    state.root.push("new draft");
    state
        .hidden_results
        .extend(state.results[..2].iter().map(|hit| hit.location.clone()));
    let example = state.result_template_example().unwrap().unwrap();
    let (export, count) = state
        .prepare_result_copy(SystemTime::UNIX_EPOCH, false)
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(example, export);
    assert!(export.contains("bundle.zip!"));
    assert!(export.ends_with("report-a"));
    assert!(!export.contains("new draft"));
    state.last_query = None;
    assert!(state.result_template_example().is_err());
    assert!(
        state
            .prepare_result_copy(SystemTime::UNIX_EPOCH, false)
            .is_none()
    );
}

#[test]
fn result_templates_and_json_export_content_match_coordinates() {
    let mut state = json_state();
    state.result_copy_format = FindCopyFormat::CustomTemplate;
    state.result_template = "{relative}:{line}:{column}".into();
    state.selected_results.clear();
    state
        .selected_results
        .insert(state.results[0].location.clone());
    assert!(
        state
            .prepare_result_copy(SystemTime::UNIX_EPOCH, true)
            .is_none()
    );
    assert!(
        state
            .result_action_error
            .as_deref()
            .unwrap()
            .contains("no content match location")
    );

    state.results[0].explanation.components[0].position = Some(crate::search::MatchPosition {
        line: 12,
        column: 4,
        byte_column: 5,
        end_line: 15,
        end_byte_column: 9,
    });
    assert_eq!(
        state.prepare_result_copy(SystemTime::UNIX_EPOCH, true),
        Some(("report-a:12:4".into(), 1)),
    );
    state.result_template = "{relative}:{line}:{byte-column}-{end-line}:{end-byte-column}".into();
    assert_eq!(
        state.prepare_result_copy(SystemTime::UNIX_EPOCH, true),
        Some(("report-a:12:5-15:9".into(), 1)),
    );
    state.result_template = "{match}".into();
    assert!(
        state
            .prepare_result_copy(SystemTime::UNIX_EPOCH, true)
            .is_none()
    );
    assert!(
        state
            .result_action_error
            .as_deref()
            .unwrap()
            .contains("no retained matched text")
    );
    state.results[0].explanation.first_match_text = Some("éBEGIN\r\nEND".into());
    assert_eq!(
        state.prepare_result_copy(SystemTime::UNIX_EPOCH, true),
        Some(("éBEGIN\r\nEND".into(), 1)),
    );
    state.result_copy_format = FindCopyFormat::DetailsJson;
    let (json, _) = state
        .prepare_result_copy(SystemTime::UNIX_EPOCH, true)
        .unwrap();
    let report: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(report["rows"][0]["explanation"][0]["line_number"], 12);
    assert_eq!(report["rows"][0]["explanation"][0]["column_number"], 4);
    assert_eq!(report["rows"][0]["first_match_text"], "éBEGIN\r\nEND");
    let coordinates = &report["rows"][0]["explanation"][0];
    assert_eq!(coordinates["byte_column_number"], 5);
    assert_eq!(coordinates["end_line_number"], 15);
    assert_eq!(coordinates["end_byte_column_number"], 9);
}

#[test]
fn match_locations_follow_visible_selection_and_omit_unrepresentable_rows() {
    use crate::search::{MatchComponent, MatchPosition, SearchLocation};

    let positioned = |name, line, column| {
        let mut row = hit(name, None);
        row.explanation.components.push(MatchComponent {
            field: "content",
            detail: String::new(),
            score: 0,
            matched_ranges: Vec::new(),
            position: Some(MatchPosition {
                line,
                column,
                byte_column: column + 1,
                end_line: line + 2,
                end_byte_column: 7,
            }),
            line_context: None,
        });
        row
    };
    let first = positioned("a.txt", 12, 3);
    let second = positioned("b.txt", 8, 2);
    let hidden = positioned("c.txt", 1, 1);
    let mut archived = positioned("member.txt", 4, 5);
    archived.location = SearchLocation::ArchiveMember {
        archive: PathBuf::from("/bundle.zip"),
        member: PathBuf::from("member.txt"),
        index: 0,
    };
    let mut state = FindState {
        result_copy_format: FindCopyFormat::MatchLocations,
        result_sort: crate::search_order::Sort {
            field: crate::search_order::Field::Name,
            descending: false,
        },
        ..FindState::default()
    };
    state.hidden_results.insert(hidden.location.clone());
    state.selected_results.insert(second.location.clone());
    state.selected_results.insert(archived.location.clone());
    state.results = vec![
        second,
        archived,
        hidden,
        positioned("with\nnewline.txt", 1, 1),
        hit("metadata-only.txt", None),
        first,
    ];
    let clock = SystemTime::now();
    assert_eq!(
        state.prepare_result_copy(clock, false),
        Some(("/x/a.txt:12:3\n/x/b.txt:8:2".into(), 2))
    );
    assert_eq!(
        state.prepare_result_copy(clock, true),
        Some(("/x/b.txt:8:2".into(), 1))
    );
    assert_eq!(
        state.nul_match_locations(clock, false).unwrap(),
        (
            b"/x/a.txt\x0012:3\n/x/b.txt\x008:2\n/x/with\nnewline.txt\x001:1\n".to_vec(),
            3
        ),
    );
    assert_eq!(
        state.nul_match_locations(clock, true).unwrap(),
        (b"/x/b.txt\x008:2\n".to_vec(), 1),
    );
    state.match_location_coordinates = MatchLocationCoordinates::ByteColumn;
    assert_eq!(
        state.prepare_result_copy(clock, false),
        Some(("/x/a.txt:12:4\n/x/b.txt:8:3".into(), 2)),
    );
    assert_eq!(
        state.nul_match_locations(clock, true).unwrap(),
        (b"/x/b.txt\x008:3\n".to_vec(), 1),
    );
    state.match_location_coordinates = MatchLocationCoordinates::LineOnly;
    assert_eq!(
        state.prepare_result_copy(clock, false),
        Some(("/x/a.txt:12\n/x/b.txt:8".into(), 2)),
    );
    assert_eq!(
        state.nul_match_locations(clock, true).unwrap(),
        (b"/x/b.txt\x008\n".to_vec(), 1),
    );
    #[cfg(unix)]
    {
        state.match_locations_relative_paths = true;
        assert!(state.nul_match_locations(clock, true).is_err());
        state.last_query = Some((
            "content:needle".into(),
            crate::query::MatchMode::Exact,
            PathBuf::from("/x"),
        ));
        state.root = PathBuf::from("/different-draft-root");
        assert_eq!(
            state.prepare_result_copy(clock, true),
            Some(("b.txt:8".into(), 1)),
        );
        assert_eq!(
            state.nul_match_locations(clock, true).unwrap(),
            (b"b.txt\x008\n".to_vec(), 1),
        );
    }
    state.result_copy_format = FindCopyFormat::VimQuickfix;
    let (json, count) = state.prepare_result_copy(clock, true).unwrap();
    assert_eq!(count, 1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).unwrap(),
        serde_json::json!([
            {"filename": "/x/b.txt", "lnum": 8, "col": 3, "end_lnum": 10, "end_col": 7, "text": "Search match"}
        ])
    );
    state.results[0].explanation.first_match_text = Some("BEGIN\r\nошибка\tEND".into());
    let (json, _) = state.prepare_result_copy(clock, true).unwrap();
    let entries: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(entries[0]["text"], "BEGIN␍␊ошибка␉END");
    state.results[0].explanation.first_match_text = None;
    let (json, count) = state.prepare_result_copy(clock, false).unwrap();
    assert_eq!(count, 3);
    let entries: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(entries[2]["filename"], "/x/with\nnewline.txt");
    state.results[1].explanation.first_match_text = Some("first\r\nsecond".into());
    state.result_copy_format = FindCopyFormat::MatchDetailsCsv;
    let (csv, count) = state.prepare_result_copy(clock, true).unwrap();
    assert_eq!(count, 2);
    let rows: Vec<_> = csv::Reader::from_reader(csv.as_bytes())
        .records()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(&rows[0], &vec!["/x/b.txt", "", "8", "3", "10", "7", ""]);
    assert_eq!(
        &rows[1],
        &vec![
            "/bundle.zip",
            "member.txt",
            "4",
            "6",
            "6",
            "7",
            "first\r\nsecond"
        ]
    );
    state.selected_results.clear();
    assert!(state.prepare_result_copy(clock, true).is_none());
    assert!(state.result_action_error.is_some());
}

#[test]
fn match_excerpt_export_reuses_numbered_context_for_visible_and_selected_hits() {
    use crate::search::{MatchComponent, SearchLocation};

    let with_context = |name, excerpt: &str| {
        let mut row = hit(name, None);
        row.explanation.components.push(MatchComponent {
            field: "content",
            detail: String::new(),
            score: 0,
            matched_ranges: Vec::new(),
            position: None,
            line_context: Some(excerpt.into()),
        });
        row
    };
    let native = with_context("a\nfile.txt", "1  before\n2  match…");
    let mut member = with_context("b.txt", "4  match");
    member.location = SearchLocation::ArchiveMember {
        archive: "/bundle.zip".into(),
        member: "dir/b.txt".into(),
        index: 0,
    };
    let hidden = with_context("hidden.txt", "5  hidden");
    let mut state = FindState {
        result_copy_format: FindCopyFormat::MatchExcerpts,
        results: vec![native, member, hidden, hit("metadata.txt", None)],
        ..FindState::default()
    };
    state
        .hidden_results
        .insert(state.results[2].location.clone());
    state
        .selected_results
        .insert(state.results[1].location.clone());
    let now = SystemTime::now();
    assert_eq!(
        state.prepare_result_copy(now, false),
        Some((
            "/x/a␊file.txt\n1  before\n2  match…\n\n/bundle.zip!/dir/b.txt\n4  match".into(),
            2
        ))
    );
    assert_eq!(
        state.prepare_result_copy(now, true),
        Some(("/bundle.zip!/dir/b.txt\n4  match".into(), 1))
    );
    state.results[1].explanation.first_match_text = Some("first\r\nsecond".into());
    state.result_copy_format = FindCopyFormat::MatchText;
    assert_eq!(
        state.prepare_result_copy(now, true),
        Some(("first\r\nsecond".into(), 1))
    );
    state.selected_results.clear();
    assert!(state.prepare_result_copy(now, true).is_none());
    assert!(state.result_action_error.is_some());
}

#[test]
fn unique_match_text_keeps_first_visible_occurrence_and_preserves_exact_text() {
    let results = [
        ("a", "alpha\r\nbeta"),
        ("b", "alpha\nbeta"),
        ("c", "alpha\r\nbeta"),
        ("d", "ALPHA\r\nbeta"),
    ]
    .map(|(name, text)| {
        let mut row = hit(name, None);
        row.explanation.first_match_text = Some(text.into());
        row
    });
    let mut state = FindState {
        result_copy_format: FindCopyFormat::UniqueMatchText,
        results: results.to_vec(),
        ..Default::default()
    };
    state.selected_results.insert(results[0].location.clone());
    state.selected_results.insert(results[2].location.clone());
    let now = SystemTime::UNIX_EPOCH;
    assert_eq!(
        state.prepare_result_copy(now, false),
        Some(("alpha\r\nbeta\nalpha\nbeta\nALPHA\r\nbeta".into(), 3)),
    );
    assert_eq!(
        state.prepare_result_copy(now, true),
        Some(("alpha\r\nbeta".into(), 1)),
    );
    state.hidden_results.insert(results[0].location.clone());
    assert_eq!(
        state.prepare_result_copy(now, false),
        Some(("alpha\nbeta\nalpha\r\nbeta\nALPHA\r\nbeta".into(), 3)),
    );
}

#[test]
fn matched_text_counts_rank_groups_and_quote_multiline_values() {
    let mut state = FindState {
        result_copy_format: FindCopyFormat::MatchTextCounts,
        results: [
            ("a", "later"),
            ("b", "line\r\nwith,\"quote\""),
            ("c", "same count"),
            ("d", "line\r\nwith,\"quote\""),
        ]
        .into_iter()
        .map(|(name, text)| {
            let mut row = hit(name, None);
            row.explanation.first_match_text = Some(text.into());
            row
        })
        .collect(),
        ..Default::default()
    };
    let now = SystemTime::UNIX_EPOCH;
    let (csv, count) = state.prepare_result_copy(now, false).unwrap();
    assert_eq!(count, 3);
    let mut reader = csv::Reader::from_reader(csv.as_bytes());
    assert_eq!(
        reader.headers().unwrap(),
        &vec!["matched_text", "result_count"]
    );
    let rows: Vec<_> = reader.records().map(|record| record.unwrap()).collect();
    assert_eq!(&rows[0], &vec!["line\r\nwith,\"quote\"", "2"]);
    assert_eq!(&rows[1], &vec!["later", "1"]);
    assert_eq!(&rows[2], &vec!["same count", "1"]);

    state
        .selected_results
        .insert(state.results[1].location.clone());
    let (csv, count) = state.prepare_result_copy(now, true).unwrap();
    assert_eq!(count, 1);
    let row = csv::Reader::from_reader(csv.as_bytes())
        .records()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(&row, &vec!["line\r\nwith,\"quote\"", "1"]);
}

#[test]
fn grouping_by_matched_text_keeps_exact_values_and_separates_missing_text() {
    use crate::search_order::{Group, GroupKey};

    let mut state = FindState {
        result_group: Group::MatchedText,
        results: [
            ("a", Some("A\nB")),
            ("b", None),
            ("c", Some("A\r\nB")),
            ("d", Some("A\nB")),
        ]
        .into_iter()
        .map(|(name, text)| {
            let mut row = hit(name, None);
            row.explanation.first_match_text = text.map(str::to_owned);
            row
        })
        .collect(),
        ..Default::default()
    };
    let clock = SystemTime::UNIX_EPOCH;
    assert_eq!(state.visible_result_order(clock), [0, 3, 2, 1]);
    assert_eq!(
        state.result_group_starts(clock),
        [
            (0, "Match: A\nB".into()),
            (2, "Match: A\r\nB".into()),
            (3, "No retained matched text".into()),
        ]
    );
    state
        .hidden_results
        .insert(state.results[0].location.clone());
    assert_eq!(
        state.visible_result_locations_where(
            |hit| Group::MatchedText.key(hit) == GroupKey::MatchedText("A\nB")
        ),
        [state.results[3].location.clone()]
    );
}

#[test]
fn matched_text_refinement_preserves_query_mode_and_treats_punctuation_literally() {
    use crate::query::{MatchMode, Predicate};

    let mut state = FindState {
        expression: "ext:log".into(),
        mode: MatchMode::Fuzzy,
        ..Default::default()
    };
    let text = "Error [a].* \"quoted\" \\n\r\nNext";
    assert!(state.add_result_condition(super::state::matched_text_condition(text, false)));
    assert!(!state.expression.contains(['\r', '\n']));
    let query = state.build_query().unwrap();
    assert_eq!(query.mode, MatchMode::Fuzzy);
    assert_eq!(query.predicates[0], Predicate::Extension("log".into()));
    let Predicate::ContentRegex(pattern) = &query.predicates[1] else {
        panic!("expected literal content regex");
    };
    let regex = regex::RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .unwrap();
    assert!(regex.is_match(text));
    assert!(!regex.is_match(&text.to_lowercase()));
    assert!(!regex.is_match(&text.replace("\r\n", "\n")));
    assert!(!state.add_result_condition(super::state::matched_text_condition(text, false)));

    assert!(state.add_result_condition(super::state::matched_text_condition(text, true)));
    assert_eq!(
        state.build_query().unwrap().predicates[2],
        Predicate::ContentRegexExcludes(pattern.clone())
    );
}

#[test]
fn result_mask_matched_text_uses_retained_content_and_skips_missing_rows() {
    use super::state::{ResultMask, ResultMaskField, ResultMaskMode};
    use crate::panel::SelectionTarget;

    let mut state = FindState {
        results: vec![hit("a", None), hit("b", None), hit("c", None)],
        ..Default::default()
    };
    state.results[0].explanation.first_match_text = Some("ERR[42]\r\nretry".into());
    state.results[1].explanation.first_match_text = Some("OK".into());
    let masks =
        [ResultMask::compile(r"^ERR\[42\]\r\nretry$", true, ResultMaskMode::Regex).unwrap()];
    assert_eq!(
        state
            .visible_result_mask_matches(
                &masks,
                &[],
                SelectionTarget::Both,
                ResultMaskField::MatchedText
            )
            .collect::<Vec<_>>(),
        [&state.results[0].location]
    );
    state
        .selected_results
        .insert(state.results[1].location.clone());
    assert_eq!(
        state.selected_result_mask_text(SystemTime::UNIX_EPOCH, ResultMaskField::MatchedText),
        Ok(r"\AOK\z".into())
    );
    state
        .selected_results
        .insert(state.results[0].location.clone());
    let pattern = state
        .selected_result_mask_text(SystemTime::UNIX_EPOCH, ResultMaskField::MatchedText)
        .unwrap();
    let rows: Vec<_> = pattern.lines().collect();
    assert_eq!(rows, [r"\AERR\[42\]\r\nretry\z", r"\AOK\z"]);
    let seeded = regex::Regex::new(rows[0]).unwrap();
    assert!(seeded.is_match("ERR[42]\r\nretry"));
    assert!(!seeded.is_match("ERR[42]\nretry"));
    assert!(!seeded.is_match("ERR[42]\r\nretry\n"));
}

#[test]
fn preview_encoding_comes_from_the_applied_search() {
    let state = FindState {
        expression: "content:new encoding:windows-1252".into(),
        last_query: Some((
            "content:old encoding:sjis".into(),
            crate::query::MatchMode::Exact,
            PathBuf::from("/applied"),
        )),
        ..FindState::default()
    };
    assert_eq!(
        state
            .applied_preview_read_options()
            .unwrap()
            .encoding
            .label(),
        "Shift_JIS"
    );
}

#[test]
fn occurrence_csv_exports_visible_and_selected_rows_with_archive_identity() {
    use crate::search::{MatchOccurrence, MatchOccurrences, SearchLocation};

    let mut native = hit("a.txt", None);
    native.explanation.occurrences = Some(Box::new(MatchOccurrences {
        rows: vec![
            MatchOccurrence {
                start_byte_offset: 12,
                end_byte_offset: 32,
                line: 2,
                byte_column: 4,
                end_line: 2,
                end_byte_column: 5,
                column: 3,
                text: "first, \"quoted\"\r\nстрока".into(),
                text_clipped: false,
            },
            MatchOccurrence {
                start_byte_offset: 12,
                end_byte_offset: 32,
                line: 2,
                byte_column: 7,
                end_line: 2,
                end_byte_column: 8,
                column: 7,
                text: "second".into(),
                text_clipped: true,
            },
        ],
        incomplete: true,
    }));
    let mut member = hit("b.txt", None);
    member.location = SearchLocation::ArchiveMember {
        archive: "/bundle.zip".into(),
        member: "inner/b.txt".into(),
        index: 7,
    };
    member.explanation.occurrences = Some(Box::new(MatchOccurrences {
        rows: vec![MatchOccurrence {
            start_byte_offset: 12,
            end_byte_offset: 32,
            line: 4,
            byte_column: 5,
            end_line: 4,
            end_byte_column: 6,
            column: 5,
            text: "archive text".into(),
            text_clipped: false,
        }],
        incomplete: false,
    }));
    let mut state = FindState {
        selected_results: [member.location.clone()].into(),
        results: vec![native, member],
        result_copy_format: FindCopyFormat::MatchOccurrencesCsv,
        ..FindState::default()
    };
    let clock = SystemTime::UNIX_EPOCH;
    let (csv, count) = state.prepare_result_copy(clock, false).unwrap();
    assert_eq!(count, 3);
    let records = |text: &str| {
        csv::Reader::from_reader(text.as_bytes())
            .records()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert!(
        csv.lines()
            .next()
            .unwrap()
            .ends_with(",byte_column,end_line,end_byte_column,start_byte_offset,end_byte_offset")
    );
    let rows = records(&csv);
    assert!(rows.iter().any(|row| row.iter().eq([
        "/x/a.txt",
        "",
        "",
        "2",
        "3",
        "first, \"quoted\"\r\nстрока",
        "false",
        "true",
        "4",
        "2",
        "5",
        "12",
        "32",
    ])));
    assert!(rows.iter().any(|row| row.iter().eq([
        "/x/a.txt", "", "", "2", "7", "second", "true", "true", "7", "2", "8", "12", "32",
    ])));
    let (csv, count) = state.prepare_result_copy(clock, true).unwrap();
    assert_eq!(count, 1);
    assert_eq!(
        &records(&csv)[0],
        &vec![
            "/bundle.zip",
            "inner/b.txt",
            "7",
            "4",
            "5",
            "archive text",
            "false",
            "false",
            "5",
            "4",
            "6",
            "12",
            "32",
        ]
    );
    state
        .hidden_results
        .insert(state.results[1].location.clone());
    assert!(state.prepare_result_copy(clock, true).is_none());
}

#[test]
fn markdown_result_links_escape_labels_and_link_archive_containers() {
    let mut native = hit("a [b](c)#.txt", None);
    native.entry.path = "/x/a [b](c)#.txt".into();
    let mut member = hit("bundle.zip!/inner/a.txt", None);
    member.location = crate::search::SearchLocation::ArchiveMember {
        archive: "/x/bundle (1).zip".into(),
        member: "inner/a.txt".into(),
        index: 2,
    };
    let mut state = FindState {
        results: vec![native, member],
        result_copy_format: FindCopyFormat::MarkdownLinks,
        ..Default::default()
    };
    let clock = SystemTime::UNIX_EPOCH;
    let (text, count) = state.prepare_result_copy(clock, false).unwrap();
    assert_eq!(count, 2);
    assert!(
        text.lines()
            .any(|line| line == r"- [/x/a \[b\](c)#.txt](<file:///x/a%20%5Bb%5D%28c%29%23.txt>)")
    );
    state
        .selected_results
        .insert(state.results[1].location.clone());
    assert_eq!(
        state.prepare_result_copy(clock, true),
        Some((
            "- [/x/bundle.zip!/inner/a.txt](<file:///x/bundle%20%281%29.zip>)".into(),
            1
        )),
    );
    state.result_copy_format = FindCopyFormat::CustomTemplate;
    state.result_template = "{url} | {markdown-link}".into();
    assert_eq!(
        state.prepare_result_copy(clock, true),
        Some((
            "file:///x/bundle%20%281%29.zip | [/x/bundle.zip!/inner/a.txt](<file:///x/bundle%20%281%29.zip>)".into(),
            1,
        )),
    );
}

#[test]
fn nul_template_export_keeps_embedded_newlines_and_terminates_each_visible_record() {
    let mut state = FindState {
        results: vec![
            hit("a\nline.txt", None),
            hit("b.txt", None),
            hit("hidden.txt", None),
        ],
        result_template: "{/}".into(),
        ..Default::default()
    };
    state.hide_result(state.results[2].location.clone());
    let clock = SystemTime::UNIX_EPOCH;
    assert_eq!(
        state.formatted_results(clock, false, true).unwrap(),
        Some(("a\nline.txt\0b.txt\0".into(), 2)),
    );
    state
        .selected_results
        .insert(state.results[1].location.clone());
    assert_eq!(
        state.formatted_results(clock, true, true).unwrap(),
        Some(("b.txt\0".into(), 1)),
    );
    state.results[1].explanation.first_match_text = Some("before\0after".into());
    state.result_template = "{match}".into();
    assert!(state.formatted_results(clock, true, true).is_err());
    assert_eq!(
        state.formatted_results(clock, true, false).unwrap(),
        Some(("before\0after".into(), 1)),
    );
}

#[test]
fn ownership_editor_adds_filters_without_duplicates_or_draft_loss() {
    let mut state = FindState {
        expression: "ext:txt uid:501".into(),
        ..Default::default()
    };
    assert!(state.add_owner_filter("501:!20").unwrap());
    assert_eq!(state.expression, "ext:txt uid:501 gid:!20");
    assert!(!state.add_owner_filter("501:!20").unwrap());
    assert!(state.add_owner_filter("501:20:40").is_err());
    assert_eq!(state.expression, "ext:txt uid:501 gid:!20");
}

#[test]
fn select_ownership_results_matches_observed_ids_in_visible_rows() {
    use super::results::ResultOwnership;
    let mut state = FindState {
        results: ["owner", "group", "hidden", "unknown"]
            .into_iter()
            .map(|name| hit(name, None))
            .collect(),
        ..Default::default()
    };
    state.results[0].entry.owner_uid = Some(0);
    state.results[1].entry.owner_gid = Some(0);
    state.results[2].entry.owner_uid = Some(0);
    state.hide_result(state.results[2].location.clone());
    let clock = SystemTime::UNIX_EPOCH;
    for (ownership, index) in [
        (ResultOwnership::Owner(0), 0),
        (ResultOwnership::Group(0), 1),
    ] {
        state.select_ownership_results(ownership, clock);
        assert_eq!(state.selected_results.len(), 1);
        assert!(
            state
                .selected_results
                .contains(&state.results[index].location)
        );
    }
}

#[test]
fn template_exports_observed_ownership_and_leaves_unknown_ids_blank() {
    let mut state = FindState {
        results: vec![hit("a.txt", None), hit("b.txt", None)],
        result_copy_format: FindCopyFormat::CustomTemplate,
        result_template: "{/} | {uid} | {gid}".into(),
        ..Default::default()
    };
    state.results[0].entry.owner_uid = Some(0);
    state.results[0].entry.owner_gid = Some(20);
    let clock = SystemTime::UNIX_EPOCH;
    assert_eq!(
        state.prepare_result_copy(clock, false),
        Some(("a.txt | 0 | 20\nb.txt |  | ".into(), 2)),
    );
    assert_eq!(
        state.formatted_results(clock, false, true).unwrap(),
        Some(("a.txt | 0 | 20\0b.txt |  | \0".into(), 2)),
    );
}

#[test]
fn structured_search_reports_include_retained_match_occurrences() {
    use crate::search::{MatchOccurrence, MatchOccurrences};
    let mut state = json_state();
    state.results[0].explanation.occurrences = Some(Box::new(MatchOccurrences {
        rows: vec![MatchOccurrence {
            start_byte_offset: 12,
            end_byte_offset: 32,
            line: 2,
            byte_column: 4,
            end_line: 2,
            end_byte_column: 5,
            column: 3,
            text: "first\r\nsecond".into(),
            text_clipped: true,
        }],
        incomplete: true,
    }));
    state.result_copy_format = FindCopyFormat::CustomTemplate;
    state.result_template = "{start-byte-offset}-{end-byte-offset}".into();
    state
        .selected_results
        .insert(state.results[0].location.clone());
    assert_eq!(
        state.prepare_result_copy(SystemTime::UNIX_EPOCH, true),
        Some(("12-32".into(), 1)),
    );
    assert!(
        state
            .prepare_result_copy(SystemTime::UNIX_EPOCH, false)
            .is_none()
    );
    assert!(state.result_action_error.is_some());

    state.result_copy_format = FindCopyFormat::VimQuickfix;
    let (quickfix, count) = state
        .prepare_result_copy(SystemTime::UNIX_EPOCH, false)
        .unwrap();
    let entries: serde_json::Value = serde_json::from_str(&quickfix).unwrap();
    assert_eq!(count, 1);
    assert_eq!(entries[0]["lnum"], 2);
    assert_eq!(entries[0]["col"], 4);

    let expected = serde_json::json!({
        "rows": [{"line": 2, "column": 3, "byte_column": 4, "end_line": 2, "end_byte_column": 5, "start_byte_offset": 12, "end_byte_offset": 32, "text": "first\r\nsecond", "text_clipped": true}],
        "incomplete": true,
    });
    let clock = SystemTime::UNIX_EPOCH;
    state.result_copy_format = FindCopyFormat::DetailsJson;
    let (text, _) = state.prepare_result_copy(clock, false).unwrap();
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    let rows = report["rows"].as_array().unwrap();
    assert_eq!(rows[0]["match_occurrences"], expected);
    assert!(rows[1].get("match_occurrences").is_none());

    state.result_copy_format = FindCopyFormat::DetailsJsonLines;
    let (text, count) = state.prepare_result_copy(clock, false).unwrap();
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), count + 1);
    assert_eq!(lines[1]["match_occurrences"], expected);
    assert!(lines[2].get("match_occurrences").is_none());
}

#[test]
fn completion_keeps_the_highlighted_file_instead_of_the_row_number() {
    let clock = SystemTime::now();
    let mut state = FindState {
        // Stream order: the user highlighted the second row while results
        // were still arriving.
        results: vec![hit("b", None), hit("a", None)],
        ..Default::default()
    };
    state.results[0].identity = crate::search::FileIdentity::Native { volume: 1, file: 1 };
    state.results[1].identity = crate::search::FileIdentity::Native { volume: 1, file: 2 };
    state.highlighted_result = Some(1);
    assert_eq!(
        state.highlighted_result_target(clock),
        Some(PathBuf::from("/x/a"))
    );

    // Completion sorts by score, then path: the streamed order is reversed.
    let highlighted = state.capture_highlight(clock);
    crate::search::stabilize_hits(&state.stable_order, &mut state.results);
    state.restore_highlight(highlighted, clock);

    assert_eq!(
        state.results[0].entry.name, "a",
        "the completion order changed"
    );
    assert_eq!(
        state.highlighted_result_target(clock),
        Some(PathBuf::from("/x/a")),
        "the same file must stay highlighted"
    );
}
