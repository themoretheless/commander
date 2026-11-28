//! Synchronise sheet: pick a policy, review the per-row plan (each row's
//! direction is editable), then apply. The diff and direction defaults live in
//! `crate::sync`; copies run through the workspace transfer engine.

use super::*;
use crate::sync::{SyncDirection, SyncPolicy, SyncStatus};

type PlanResult = Result<(Vec<crate::sync::SyncAction>, crate::sync_guard::PlanStamp), String>;

/// A synchronization plan being built on a worker thread. Reading both
/// folders (and every entry's metadata) can stall on slow or network
/// volumes, so the sheet shows "Scanning" instead of freezing the UI.
/// Dropping it abandons the result; the worker ends after its one scan.
///
/// At most one worker runs per sheet: a refresh requested while a scan is
/// still running only marks `rerun`, and the sheet starts one fresh scan (with
/// the then-current settings) when the running one finishes. Repeated Refresh
/// clicks or policy changes therefore never pile up concurrent full scans.
pub struct PlanScan {
    receiver: std::sync::mpsc::Receiver<PlanResult>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    rerun: bool,
    /// Policy the rows on screen were built with, so the user's per-row
    /// direction edits can be told from defaults and carried into the new
    /// plan. `None` when no plan was shown yet.
    shown_policy: Option<SyncPolicy>,
}

impl PlanScan {
    fn start(state: &SyncState) -> Self {
        let (sender, receiver) = std::sync::mpsc::channel();
        let left = state.left_dir.clone();
        let right = state.right_dir.clone();
        let (left_hidden, right_hidden) = (state.left_show_hidden, state.right_show_hidden);
        let policy = state.policy;
        let contents = state.compare_contents;
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = cancelled.clone();
        let build = move || {
            let cancel = || worker_cancel.load(std::sync::atomic::Ordering::Relaxed);
            if cancel() {
                return Err("Synchronization scan cancelled".into());
            }
            let result = if contents {
                crate::sync_guard::build_plan_with_contents(
                    &left,
                    &right,
                    left_hidden,
                    right_hidden,
                    policy,
                    true,
                    &cancel,
                )
            } else {
                crate::sync_guard::build_plan(&left, &right, left_hidden, right_hidden, policy)
            };
            if cancel() {
                Err("Synchronization scan cancelled".into())
            } else {
                result
            }
        };
        let worker_sender = sender.clone();
        let spawned = std::thread::Builder::new()
            .name("sync-plan".to_string())
            .spawn(move || {
                let _ = worker_sender.send(build());
            });
        if let Err(error) = spawned {
            let _ = sender.send(Err(format!("Could not start the folder scan: {error}")));
        }
        Self {
            receiver,
            cancelled,
            rerun: false,
            shown_policy: None,
        }
    }

    /// The finished plan, if the worker has delivered it.
    fn poll(&self) -> Option<PlanResult> {
        match self.receiver.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Some(Err("The folder scan stopped unexpectedly".to_string()))
            }
        }
    }
}

impl Drop for PlanScan {
    fn drop(&mut self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Rows whose direction the user changed from `policy`'s default.
fn edited_directions(
    actions: &[crate::sync::SyncAction],
    policy: SyncPolicy,
) -> std::collections::HashMap<String, SyncDirection> {
    actions
        .iter()
        .filter(|a| a.direction != a.default_direction(policy))
        .map(|a| (a.name.clone(), a.direction))
        .collect()
}

pub(super) fn compared_row<'a>(
    state: &'a SyncState,
    index: usize,
    paths: &(PathBuf, PathBuf),
) -> Option<&'a crate::sync::SyncAction> {
    if !crate::sync_report::ready(state) {
        return None;
    }
    let row = state.actions.get(index)?;
    let (left, right) = row.paired_file_paths()?;
    (left == paths.0 && right == paths.1).then_some(row)
}

pub(super) fn set_compared_direction(
    state: &mut SyncState,
    index: usize,
    paths: &(PathBuf, PathBuf),
    direction: SyncDirection,
) -> bool {
    if !compared_row(state, index, paths)
        .is_some_and(|row| row.allows_under(direction, state.policy))
    {
        return false;
    }
    state.actions[index].direction = direction;
    state.review.refresh(&state.actions);
    true
}

/// Re-apply edited directions by name where the new row still allows them.
/// Returns how many rows now differ from the new plan's default because of
/// a kept edit.
fn carry_edits(
    actions: &mut [crate::sync::SyncAction],
    edits: &std::collections::HashMap<String, SyncDirection>,
    policy: SyncPolicy,
) -> usize {
    let mut kept = 0;
    for action in actions {
        if let Some(&dir) = edits.get(&action.name)
            && action.allows_under(dir, policy)
        {
            if action.direction != dir {
                kept += 1;
            }
            action.direction = dir;
        }
    }
    kept
}

/// Note shown after a policy switch kept earlier per-row (or bulk) edits,
/// so a switch that seems to do nothing explains itself.
fn kept_edits_note(kept: usize) -> Option<String> {
    match kept {
        0 => None,
        1 => Some("1 edited row kept its direction from before the policy change".to_string()),
        n => Some(format!(
            "{n} edited rows kept their directions from before the policy change"
        )),
    }
}

/// Bulk direction: every row that can go `dir` does, except identical files
/// (copying those would only add work).
fn set_all_directions(
    actions: &mut [crate::sync::SyncAction],
    dir: SyncDirection,
    policy: SyncPolicy,
) {
    for action in actions {
        if !action.matching() && action.allows_under(dir, policy) {
            action.direction = dir;
        }
    }
}

/// Skip every row whose two sides disagree without a clear winner.
fn skip_conflicts(actions: &mut [crate::sync::SyncAction]) {
    for action in actions {
        if matches!(
            action.status,
            SyncStatus::Differing | SyncStatus::TypeConflict | SyncStatus::CaseConflict
        ) {
            action.direction = SyncDirection::Skip;
        }
    }
}

/// Install a finished plan (or its error) into the sheet. `shown_policy` is
/// the policy of the rows being replaced; their edits carry over.
fn apply_plan_result(state: &mut SyncState, result: PlanResult, shown_policy: Option<SyncPolicy>) {
    state.review.clear_filter_history();
    match result {
        Ok((mut actions, stamp)) => {
            let kept = shown_policy.map_or(0, |policy| {
                carry_edits(
                    &mut actions,
                    &edited_directions(&state.actions, policy),
                    state.policy,
                )
            });
            // Only a policy switch can make kept edits look like the switch
            // was ignored; a plain refresh stays quiet.
            state.kept_edits = if shown_policy.is_some_and(|policy| policy != state.policy) {
                kept
            } else {
                0
            };
            state.actions = actions;
            state.settings_fingerprint = crate::sync_guard::settings_fingerprint(
                state.policy,
                &state.guard,
                stamp.filter_key(),
            );
            state.stamp = Some(stamp);
            state.allow_large_plan = false;
            state.error = None;
        }
        Err(error) => {
            state.actions.clear();
            state.stamp = None;
            state.error = Some(error);
        }
    }
}

/// Take the worker's plan once it is ready. A result whose settings were
/// superseded while it ran is dropped and one fresh scan starts instead.
fn poll_plan(state: &mut SyncState) {
    let Some(scan) = state.scan.as_ref() else {
        return;
    };
    let Some(result) = scan.poll() else {
        return;
    };
    let shown_policy = scan.shown_policy;
    if scan.rerun {
        // The rows on screen are still the ones the first scan replaced.
        let mut rerun = PlanScan::start(state);
        rerun.shown_policy = shown_policy;
        state.scan = Some(rerun);
        return;
    }
    state.scan = None;
    apply_plan_result(state, result, shown_policy);
}

/// Ask for a new plan: start a scan now, or, when one is already running,
/// queue a single rerun for when it finishes. `shown_policy` is the policy
/// the rows currently on screen were built with.
fn request_plan(state: &mut SyncState, shown_policy: SyncPolicy) {
    match state.scan.as_mut() {
        Some(scan) => {
            scan.rerun = true;
            scan.cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        None => {
            let mut scan = PlanScan::start(state);
            scan.shown_policy = Some(shown_policy);
            state.scan = Some(scan);
        }
    }
}

/// "1 action", "2 additions": the sync assessment line, pluralized.
fn assessment_summary(
    actions: usize,
    additions: usize,
    replacements: usize,
    fraction: f32,
) -> String {
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    format!(
        "{}   {}   {}   {:.0}% changed",
        plural(actions, "action", "actions"),
        plural(additions, "addition", "additions"),
        plural(replacements, "replacement", "replacements"),
        fraction * 100.0
    )
}

/// Accessible name for a row's direction button, naming the file.
fn direction_label(dir: SyncDirection, name: &str) -> String {
    match dir {
        SyncDirection::ToLeft => format!("Copy {name} to left"),
        SyncDirection::Skip => format!("Skip {name}"),
        SyncDirection::ToRight => format!("Copy {name} to right"),
    }
}

/// Why `dir` is unavailable for a row (shown on the disabled button).
const fn unavailable_reason(status: SyncStatus, dir: SyncDirection) -> &'static str {
    match (status, dir) {
        (SyncStatus::DirectoryPair, _) => "Folders are synchronized by their contents",
        (SyncStatus::TypeConflict, _) => "A file and a folder share this name; resolve it by hand",
        (_, SyncDirection::ToLeft) => "Only exists on the left",
        (_, SyncDirection::ToRight) => "Only exists on the right",
        (_, SyncDirection::Skip) => "Cannot skip this row",
    }
}

fn capture_preset(state: &SyncState, name: String) -> crate::sync_profiles::Preset {
    crate::sync_profiles::Preset {
        name,
        left: state.left_dir.clone(),
        right: state.right_dir.clone(),
        policy: state.policy,
        left_hidden: state.left_show_hidden,
        right_hidden: state.right_show_hidden,
        compare_contents: state.compare_contents,
        dry_run: state.dry_run,
    }
}
fn swapped_comparison(state: &SyncState) -> crate::sync_profiles::Preset {
    let mut preset = capture_preset(state, "Swapped comparison".into());
    std::mem::swap(&mut preset.left, &mut preset.right);
    std::mem::swap(&mut preset.left_hidden, &mut preset.right_hidden);
    preset.policy = match preset.policy {
        SyncPolicy::TwoWay => SyncPolicy::TwoWay,
        SyncPolicy::MirrorLeftToRight => SyncPolicy::MirrorRightToLeft,
        SyncPolicy::MirrorRightToLeft => SyncPolicy::MirrorLeftToRight,
        SyncPolicy::ExistingLeftToRight => SyncPolicy::ExistingRightToLeft,
        SyncPolicy::ExistingRightToLeft => SyncPolicy::ExistingLeftToRight,
        SyncPolicy::MissingLeftToRight => SyncPolicy::MissingRightToLeft,
        SyncPolicy::MissingRightToLeft => SyncPolicy::MissingLeftToRight,
        SyncPolicy::NewerLeftToRight => SyncPolicy::NewerRightToLeft,
        SyncPolicy::NewerRightToLeft => SyncPolicy::NewerLeftToRight,
    };
    preset
}
fn load_preset(state: &mut SyncState, preset: &crate::sync_profiles::Preset) -> Result<(), String> {
    preset.validate()?;
    if state.scan.is_some() {
        return Err("Wait for the current comparison before loading a profile".into());
    }
    state.left_dir = preset.left.clone();
    state.right_dir = preset.right.clone();
    state.policy = preset.policy;
    state.left_show_hidden = preset.left_hidden;
    state.right_show_hidden = preset.right_hidden;
    state.compare_contents = preset.compare_contents;
    state.dry_run = preset.dry_run;
    state.actions.clear();
    state.stamp = None;
    state.settings_fingerprint = 0;
    state.allow_large_plan = false;
    state.kept_edits = 0;
    state.review = Default::default();
    state.error = None;
    state.scan = Some(PlanScan::start(state));
    Ok(())
}

impl App {
    pub(crate) fn open_sync(&mut self) {
        let policy = SyncPolicy::TwoWay;
        let left_dir = self.ws.left.current_path.clone();
        let right_dir = self.ws.right.current_path.clone();
        let left_show_hidden = self.ws.left.show_hidden();
        let right_show_hidden = self.ws.right.show_hidden();
        let guard = self.ws.sync_guard_policy.clone();
        let marker_input = guard
            .health_marker
            .as_deref()
            .map_or_else(String::new, |path| path.to_string_lossy().into_owned());
        let marker_enabled = guard.health_marker.is_some();
        let max_planned_bytes_input = guard
            .max_planned_bytes
            .map(|bytes| bytes.to_string())
            .unwrap_or_default();
        let mut state = SyncState {
            compare_contents: false,
            review: Default::default(),
            export_scope: Default::default(),
            policy,
            durability: self.ws.durability_profile,
            version_retention: self.ws.version_retention,
            actions: Vec::new(),
            left_dir,
            right_dir,
            left_show_hidden,
            right_show_hidden,
            guard,
            stamp: None,
            settings_fingerprint: 0,
            allow_large_plan: false,
            marker_enabled,
            marker_input,
            max_planned_bytes_input,
            budget_patterns_input: String::new(),
            error: None,
            dry_run: false,
            scan: None,
            kept_edits: 0,
        };
        state.scan = Some(PlanScan::start(&state));
        self.ui.tools.replace_on(self.ws.active.other());
        self.ui.tools.sync = Some(state);
    }

    pub(super) fn poll_sync_export(&mut self, ctx: &egui::Context) {
        use std::sync::mpsc::TryRecvError;

        let Some(receiver) = &self.sync_export_receiver else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => {
                Err("The synchronization report writer stopped".into())
            }
            Err(TryRecvError::Empty) => return,
        };
        self.sync_export_receiver = None;
        match result {
            Ok(path) => self.toast(
                ctx,
                crate::toasts::ToastKind::Info,
                format!("Saved synchronization export to {}", path.display()),
                false,
            ),
            Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
        }
    }

    fn save_sync_export(&mut self, ctx: &egui::Context, path: PathBuf, bytes: Vec<u8>) {
        if let Some(error) = self
            .ws
            .mutation_block_reason("saving a synchronization export")
        {
            self.toast(ctx, crate::toasts::ToastKind::Error, error, false);
            return;
        }
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let wake = ctx.clone();
        match std::thread::Builder::new()
            .name("sync-export".into())
            .spawn(move || {
                let result = super::report_export::save_new(&path, &bytes, false)
                    .map_err(|error| format!("Could not save {}: {error}", path.display()));
                let _ = sender.send(result);
                wake.request_repaint();
            }) {
            Ok(_) => self.sync_export_receiver = Some(receiver),
            Err(error) => self.toast(
                ctx,
                crate::toasts::ToastKind::Error,
                format!("Could not start synchronization report writer: {error}"),
                false,
            ),
        }
    }

    pub(crate) fn show_sync_tool(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        let escape_requested =
            self.take_escape_request(crate::accessibility::EscapeRoute::PaneTool);
        let escape_requested = super::ui_state::escape_closes_surface(ctx, escape_requested);
        if self.ui.tools.sync.is_none() {
            return;
        }
        let t = self.colors;

        let mut new_policy: Option<SyncPolicy> = None;
        let mut refresh_plan = false;
        let mut commit = false;
        let mut export_plan = None;
        let mut import_list = None;
        let saving_export = self.sync_export_receiver.is_some();
        let mut compare_pair = None;
        let mut reveal_entry = None;
        let mut load_profile = None;
        let mut shown_edit_result = None;
        let mut size_edit_result = None;
        let mut byte_fit_result = None;
        let mut byte_fit_error = None;
        let mut filter_undo_result = None;
        let mut filter_redo_result = None;
        let mut cancel = false;

        // Borrow the sync state only for the window body (no `self.ws` use here).
        {
            let state = self.ui.tools.sync.as_mut().unwrap();
            poll_plan(state);
            let scanning = state.scan.is_some();
            let mut to_right = 0usize;
            let mut to_left = 0usize;
            for a in &state.actions {
                match a.direction {
                    SyncDirection::ToRight => to_right += 1,
                    SyncDirection::ToLeft => to_left += 1,
                    SyncDirection::Skip => {}
                }
            }
            let pending = to_right + to_left;

            egui::ScrollArea::vertical().id_salt("sync-sheet-body").max_height(ui.available_height().max(1.0)).auto_shrink([false,false]).show(ui,|ui| {
                ui.label(
                    egui::RichText::new("Synchronize panels")
                        .size(13.0)
                        .strong()
                        .color(t.text_primary),
                );
                // The plan is bound to these folders, not to wherever the
                // panels have since navigated.
                for (side, dir) in [("Left", &state.left_dir), ("Right", &state.right_dir)] {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!("{side}: {}", dir.display()))
                                .size(10.0)
                                .color(t.text_muted),
                        )
                        .truncate(),
                    );
                }
                let swap = ui.add_enabled(!scanning, egui::Button::new("Swap comparison sides"))
                    .on_hover_text("Swap folders and hidden-file settings, preserving source and destination. Builds a fresh plan and clears row edits and large-plan approval.");
                #[cfg(any(test,feature="visual-qa"))]
                ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("sync-swap-comparison"),swap.rect));
                if swap.clicked() {
                    load_profile = Some(swapped_comparison(state));
                }
                ui.add_space(8.0);

                // ── Policy selector ─────────────────────────────────
                ui.horizontal_wrapped(|ui| {
                    for (p, text, name) in [
                        (SyncPolicy::TwoWay, "Two-way", "Two-way: copy newer and unique files both ways"),
                        (
                            SyncPolicy::MirrorLeftToRight,
                            "Mirror \u{00bb}",
                            "Mirror left to right: make the right folder match the left",
                        ),
                        (
                            SyncPolicy::MirrorRightToLeft,
                            "Mirror \u{00ab}",
                            "Mirror right to left: make the left folder match the right",
                        ),
                        (SyncPolicy::ExistingLeftToRight, "Existing only »", "Update existing files on the right from the left. Plan updates only for exact filenames present on both sides."),
                        (SyncPolicy::ExistingRightToLeft, "Existing only «", "Update existing files on the left from the right. Plan updates only for exact filenames present on both sides."),
                        (SyncPolicy::MissingLeftToRight, "Missing only »", "Copy entries from left to right only if the name is absent from the right folder."),
                        (SyncPolicy::MissingRightToLeft, "Missing only «", "Copy entries from right to left only if the name is absent from the left folder."),
                        (SyncPolicy::NewerLeftToRight, "Newer or missing »", "Copy left to right only for missing entries or older files with the same name."),
                        (SyncPolicy::NewerRightToLeft, "Newer or missing «", "Copy right to left only for missing entries or older files with the same name."),
                    ] {
                        let selected = state.policy == p;
                        let response = ui
                            .selectable_label(selected, egui::RichText::new(text).size(12.0))
                            .on_hover_text(name);
                        response.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::WidgetType::SelectableLabel,
                                true,
                                selected,
                                name,
                            )
                        });
                        if response.clicked() && !selected {
                            new_policy = Some(p);
                        }
                    }
                });
                let response=ui.checkbox(&mut state.compare_contents,"Compare file contents").on_hover_text("Fresh byte comparison of paired regular files, including equal metadata and different dates. Directory contents remain outside this shallow plan.");
                #[cfg(any(test,feature="visual-qa"))]
                ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("sync-compare-contents"),response.rect));
                if response.changed(){refresh_plan=true;
                    if !state.compare_contents && matches!(state.review.scope,crate::sync_review::Scope::SameContents|crate::sync_review::Scope::DifferentContents|crate::sync_review::Scope::UnverifiedContents){state.review.scope=crate::sync_review::Scope::All;}
                }
                if state.compare_contents {
                    let equal=state.actions.iter().filter(|a|a.content==crate::sync_content::Comparison::Equal).count();
                    let different=state.actions.iter().filter(|a|a.content==crate::sync_content::Comparison::Different).count();
                    let failed=state.actions.iter().filter(|a|a.content.error().is_some()).count();
                    ui.small(format!("Contents: {equal} equal, {different} different, {failed} unverified pairs"));
                    if failed>0 {ui.colored_label(t.accent_warning,"Unverified pairs stay skipped until a successful rescan; turn off content comparison to use metadata only.");}
                }
                if let Some(scan)=state.scan.as_ref() && ui.button("Cancel comparison").clicked(){scan.cancelled.store(true,std::sync::atomic::Ordering::Relaxed);}
                ui.horizontal(|ui| {
                    // Applying writes these back as the app-wide defaults
                    // (as the copy/move sheet does), so say so.
                    ui.label(
                        egui::RichText::new("Default durability")
                            .size(10.0)
                            .color(t.text_muted),
                    );
                    for profile in crate::operation::DurabilityProfile::ALL {
                        ui.selectable_value(&mut state.durability, profile, profile.label())
                            .on_hover_text(
                                "Used for this sync and kept as the default for later copies and moves",
                            );
                    }
                    if state.durability == crate::operation::DurabilityProfile::Versioned {
                        ui.add_space(8.0);
                        let retention_label = ui.label(
                            egui::RichText::new("Retention")
                                .size(10.0)
                                .color(t.text_muted),
                        );
                        egui::ComboBox::from_id_salt("sync_version_retention")
                            .selected_text(state.version_retention.label())
                            .show_ui(ui, |ui| {
                                for policy in crate::operation::VersionRetentionPolicy::ALL {
                                    ui.selectable_value(
                                        &mut state.version_retention,
                                        policy,
                                        policy.label(),
                                    )
                                    .on_hover_text(policy.consequence());
                                }
                            })
                            .response
                            .labelled_by(retention_label.id);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Refresh").clicked() {
                            refresh_plan = true;
                        }
                    });
                });

                if let Some(preset) = self.sync_profiles.editor(ui,capture_preset(state,String::new()),!scanning) { load_profile=Some(preset); }
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // ── Per-row plan ────────────────────────────────────
                if scanning {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            egui::RichText::new("Scanning both folders\u{2026}")
                                .size(12.0)
                                .color(t.text_muted),
                        );
                    });
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                } else if plan_shows_panels_match(
                    state.actions.is_empty(),
                    state.error.is_some(),
                    state.stamp.is_some(),
                ) {
                    ui.label(
                        egui::RichText::new("Both panels already match.")
                            .size(12.0)
                            .color(t.text_muted),
                    );
                }
                if !state.actions.is_empty() {
                    ui.horizontal(|ui| {
                        if ui
                            .small_button("All \u{00ab}")
                            .on_hover_text("Copy every row that can go left to the left")
                            .clicked()
                        {
                            set_all_directions(&mut state.actions, SyncDirection::ToLeft, state.policy);
                        }
                        if ui
                            .small_button("All \u{00bb}")
                            .on_hover_text("Copy every row that can go right to the right")
                            .clicked()
                        {
                            set_all_directions(&mut state.actions, SyncDirection::ToRight, state.policy);
                        }
                        if ui
                            .small_button("Skip conflicts")
                            .on_hover_text("Skip rows that differ without a newer side, and type or case conflicts")
                            .clicked()
                        {
                            skip_conflicts(&mut state.actions);
                        }
                    });
                }
                if !state.actions.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Minimum file size");
                        ui.add(egui::TextEdit::singleline(&mut state.review.min_copy_size)
                            .hint_text("e.g. 1 MiB").desired_width(105.0).char_limit(32));
                        ui.label("Maximum file size");
                        ui.add(egui::TextEdit::singleline(&mut state.review.max_copy_size)
                            .hint_text("e.g. 100 MiB").desired_width(105.0).char_limit(32));
                        let range = state.review.copy_size_range();
                        let ready = crate::sync_report::ready(state) && !refresh_plan && new_policy.is_none();
                        let skip = ui.add_enabled(ready && matches!(range, Ok(Some(_))), egui::Button::new("Skip copies outside range"))
                            .on_hover_text("Skip planned file copies outside the inclusive size range, including hidden rows. Uses the chosen source size. Leave either bound blank for no limit on that side.");
                        if skip.clicked() && let Ok(Some(range)) = &range {
                            size_edit_result = Some(state.review.skip_copies_outside_size(&mut state.actions, range.clone()));
                        }
                        if ui.add_enabled(ready && state.review.has_filter_undo(), egui::Button::new("Undo last plan filter"))
                            .on_hover_text("Restore still-skipped directions from the last size or list filter.")
                            .clicked()
                        {
                            filter_undo_result = Some(state.review.undo_filter(&mut state.actions, state.policy));
                        }
                        if ui.add_enabled(ready && state.review.has_filter_redo(), egui::Button::new("Redo plan filter"))
                            .on_hover_text("Reapply the undone filter to rows with the restored direction.")
                            .clicked()
                        {
                            filter_redo_result = Some(state.review.redo_filter(&mut state.actions));
                        }
                        if let Err(error) = range {
                            ui.colored_label(ui.visuals().error_fg_color, error);
                        }
                    });
                }
                state.review.show(ui,&state.actions);
                ui.horizontal_wrapped(|ui| {
                    let enabled=crate::sync_report::ready(state) && !state.review.indices.is_empty() && !refresh_plan && new_policy.is_none();
                    for edit in crate::sync_review::Edit::ALL {
                        let response=ui.add_enabled(enabled,egui::Button::new(edit.label())).on_hover_text(edit.hint());
                        #[cfg(any(test,feature="visual-qa"))]
                        ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new(("sync-shown-edit",edit.label())),response.rect));
                        if response.clicked() {
                            let targeted=state.review.indices.len();
                            let changed=state.review.edit_shown(&mut state.actions,state.policy,edit);
                            shown_edit_result=Some((edit,targeted,changed));
                        }
                    }
                });

                ui.horizontal_wrapped(|ui| {
                    ui.label("Export scope");
                    for scope in crate::sync_report::Scope::ALL {
                        let response=ui.selectable_value(&mut state.export_scope,scope,scope.label());
                        #[cfg(any(test,feature="visual-qa"))]
                        ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new(("sync-export",scope.key())),response.rect));
                        #[cfg(not(any(test,feature="visual-qa")))]
                        let _=response;
                    }
                    for format in crate::sync_report::Format::ALL {
                        let response=ui.add_enabled(crate::sync_report::ready(state),egui::Button::new(format.label()));
                        if response.clicked() {export_plan=Some((format, None, false));}
                        #[cfg(any(test,feature="visual-qa"))]
                        ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new(("sync-export",format.key())),response.rect));
                    }
                });

                ui.collapsing("Save plan to file", |ui| {
                    let id = ui.make_persistent_id("sync-export-destination");
                    let mut input = ui.ctx().data(|data| data.get_temp::<String>(id)).unwrap_or_default();
                    ui.add(egui::TextEdit::singleline(&mut input)
                        .hint_text("Absolute file path").desired_width(280.0));
                    let path = super::report_export::destination(&input, None);
                    ui.ctx().data_mut(|data| data.insert_temp(id, input));
                    let nul_id = id.with("nul-separated");
                    let mut nul = ui.ctx().data(|data| data.get_temp::<bool>(nul_id)).unwrap_or_default();
                    ui.checkbox(&mut nul, "NUL-separated rsync lists (--from0)");
                    ui.ctx().data_mut(|data| data.insert_temp(nul_id, nul));
                    let enabled = crate::sync_report::ready(state) && !saving_export && path.is_some();
                    ui.horizontal_wrapped(|ui| {
                        for format in crate::sync_report::Format::ALL {
                            if ui.add_enabled(enabled, egui::Button::new(format.save_label())).clicked() {
                                export_plan = Some((format, path.clone(), nul && format.is_rsync_list()));
                            }
                        }
                        if saving_export {
                            ui.spinner();
                        }
                    });
                });

                ui.collapsing("Filter plan from rsync list", |ui| {
                    use crate::sync_report::{FileListEdit, FileListInput};
                    let id = ui.make_persistent_id("sync-import-source");
                    let paste_id = id.with("paste");
                    let mut paste = ui.ctx().data(|data| data.get_temp::<bool>(paste_id)).unwrap_or_default();
                    let source_changed = ui.checkbox(&mut paste, "Paste list").changed();
                    ui.ctx().data_mut(|data| data.insert_temp(paste_id, paste));

                    let text_id = id.with("text");
                    let mut text = ui.ctx().data(|data| data.get_temp::<String>(text_id)).unwrap_or_default();
                    let mut path_text = ui.ctx().data(|data| data.get_temp::<String>(id)).unwrap_or_default();
                    let nul_id = id.with("nul");
                    let mut nul = ui.ctx().data(|data| data.get_temp::<bool>(nul_id)).unwrap_or_default();
                    let input_changed = if paste {
                        ui.add(egui::TextEdit::multiline(&mut text)
                            .hint_text("One name or mask per line").desired_rows(3).char_limit(32768)).changed()
                    } else {
                        let path_changed = ui.add(egui::TextEdit::singleline(&mut path_text)
                            .hint_text("Absolute path to list").desired_width(280.0)).changed();
                        ui.checkbox(&mut nul, "NUL-separated (--from0)").changed() || path_changed
                    };
                    let path = super::report_export::destination(&path_text, None);
                    let make_input = || {
                        if paste {
                            FileListInput::Text(text.clone())
                        } else {
                            FileListInput::File(path.clone().expect("file input enabled"), nul)
                        }
                    };
                    let edit_id = id.with("edit");
                    let mut edit = ui.ctx().data(|data| data.get_temp::<FileListEdit>(edit_id)).unwrap_or_default();
                    let previous_edit = edit;
                    ui.horizontal_wrapped(|ui| {
                        ui.selectable_value(&mut edit, FileListEdit::KeepListed, "Keep listed");
                        ui.selectable_value(&mut edit, FileListEdit::SkipListed, "Skip listed")
                            .on_hover_text("Match exact source names in the chosen direction.");
                        ui.selectable_value(&mut edit, FileListEdit::KeepMasks, "Keep matching masks");
                        ui.selectable_value(&mut edit, FileListEdit::SkipMasks, "Skip matching masks")
                            .on_hover_text("Case-sensitive filename masks, one per record. Supports *, ?, character classes, and a trailing / for folders.");
                        ui.selectable_value(&mut edit, FileListEdit::OrderedRules, "Ordered + / - rules")
                            .on_hover_text("First matching rule wins. Use + mask to keep and - mask to skip. A trailing / matches folders only. A line with ! clears earlier rules. Unmatched names stay in the plan.");
                    });
                    ui.ctx().data_mut(|data| data.insert_temp(edit_id, edit));
                    let enabled = crate::sync_report::ready(state) && !refresh_plan && new_policy.is_none();
                    let preview_id = id.with("preview");
                    let mut preview = ui.ctx().data(|data| data.get_temp::<Result<(usize, Vec<String>), String>>(preview_id));
                    if source_changed || input_changed || edit != previous_edit || !enabled {
                        preview = None;
                    }
                    ui.horizontal_wrapped(|ui| {
                        for (direction, arrow) in [(SyncDirection::ToRight, "L → R"), (SyncDirection::ToLeft, "R → L")] {
                            ui.add_enabled_ui(enabled && if paste { !text.is_empty() } else { path.is_some() }, |ui| {
                                if ui.button(format!("Preview {arrow}")).clicked() {
                                    preview = Some(crate::sync_report::preview_files_from(state, &make_input(), direction, edit));
                                }
                                if ui.button(format!("Apply {arrow}")).clicked() {
                                    preview = None;
                                    import_list = Some((make_input(), direction, edit));
                                }
                            });
                        }
                    });
                    match &preview {
                        Some(Ok((count, names))) => {
                            ui.small(format!("Last preview: {count} planned copies would be skipped"));
                            for name in names {
                                ui.small(name.escape_debug().to_string());
                            }
                        }
                        Some(Err(error)) => { ui.colored_label(ui.visuals().error_fg_color, error); }
                        None => {}
                    }
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(text_id, text);
                        data.insert_temp(id, path_text);
                        data.insert_temp(nul_id, nul);
                        if let Some(preview) = preview {
                            data.insert_temp(preview_id, preview);
                        } else {
                            data.remove::<Result<(usize, Vec<String>), String>>(preview_id);
                        }
                    });
                });

                // Fixed-height rows, so only the visible ones are laid out.
                const ROW_H: f32 = 22.0;
                let rows = state.review.indices.len();
                let can_compare = crate::sync_report::ready(state) && !refresh_plan && new_policy.is_none();
                egui::ScrollArea::vertical()
                    .max_height(280.0)
                    .auto_shrink([false, true])
                    .show_rows(ui, ROW_H, rows, |ui, range| {
                        for &index in &state.review.indices[range] {
                            let a=&mut state.actions[index];
                            ui.horizontal(|ui| {
                                ui.set_height(ROW_H);
                                // Direction control: ← skip → as selectable arrows.
                                for (dir, glyph) in [
                                    (SyncDirection::ToLeft, "\u{00ab}"),
                                    (SyncDirection::Skip, "\u{00b7}"),
                                    (SyncDirection::ToRight, "\u{00bb}"),
                                ] {
                                    let active = a.direction == dir;
                                    let available = a.allows_under(dir, state.policy);
                                    let hint = match dir {
                                        SyncDirection::ToLeft => "Copy to left",
                                        SyncDirection::Skip => "Skip",
                                        SyncDirection::ToRight => "Copy to right",
                                    };
                                    let color = if active { t.accent } else { t.text_muted };
                                    let response = ui
                                        .add_enabled(
                                            available,
                                            egui::Button::selectable(
                                                active,
                                                egui::RichText::new(glyph).size(13.0).color(color),
                                            ),
                                        )
                                        .on_hover_text(hint)
                                        .on_disabled_hover_text(unavailable_reason(a.status, dir));
                                    response.widget_info(|| {
                                        egui::WidgetInfo::selected(
                                            egui::WidgetType::Button,
                                            available,
                                            active,
                                            direction_label(dir, &a.name),
                                        )
                                    });
                                    #[cfg(any(test,feature="visual-qa"))]
                                    ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new(("sync-direction",index,format!("{dir:?}"))),response.rect));
                                    if response.clicked() {
                                        a.direction = dir;
                                    }
                                }
                                ui.add_space(6.0);
                                let status = ui.label(
                                    egui::RichText::new(match &a.content {crate::sync_content::Comparison::Equal=>"same contents",crate::sync_content::Comparison::Unavailable(_)=>"unverified contents",_=>status_label(a.status)})
                                        .size(10.0)
                                        .color(if a.content.error().is_some(){t.accent_warning}else if a.content==crate::sync_content::Comparison::Equal{t.text_muted}else{status_color(a.status,t)}),
                                );
                                let status=if let Some(error)=a.content.error(){status.on_hover_text(error)}else{status};
                                if can_compare && a.side_paths().iter().any(Option::is_some) {
                                    ui.menu_button("Reveal", |ui| {
                                        let choices = [
                                            (ActivePanel::Left, "Reveal in left background tab"),
                                            (ActivePanel::Right, "Reveal in right background tab"),
                                        ];
                                        for ((side, label), path) in choices.into_iter().zip(a.side_paths()) {
                                            if let Some(path) = path
                                                && ui.button(label).on_hover_text(path.display().to_string()).clicked()
                                            {
                                                reveal_entry = Some((side, path.to_path_buf()));
                                                ui.close();
                                            }
                                        }
                                    }).response.widget_info(|| egui::WidgetInfo::labeled(
                                        egui::WidgetType::Button, true, format!("Reveal {}", a.name)
                                    ));
                                }
                                ui.add_space(6.0);
                                let name = ui.label(
                                    egui::RichText::new(&a.name)
                                        .size(12.0)
                                        .color(t.text_secondary),
                                );
                                if state.review.sort == crate::sync_review::Sort::SourceSize
                                    && let Some(bytes) = a.planned_file_bytes()
                                {
                                    ui.label(egui::RichText::new(crate::panel::format_size(bytes))
                                        .size(10.0).color(t.text_muted))
                                        .on_hover_text(format!("{bytes} source bytes"));
                                }
                                if let Some((left, right)) = a.paired_file_paths() {
                                    let compare = ui.add_enabled(can_compare, egui::Button::new("Compare").small())
                                        .on_hover_text("Compare these two files and return to the plan when finished.");
                                    compare.widget_info(|| egui::WidgetInfo::labeled(
                                        egui::WidgetType::Button, compare.enabled(), format!("Compare {}", a.name)
                                    ));
                                    if compare.clicked() {
                                        compare_pair = Some((index, left.to_path_buf(), right.to_path_buf()));
                                    }
                                }
                                // Paired files show both sides' size and date,
                                // so a "differs" row can be decided.
                                if let Some(sides) = a.comparison_text() {
                                    let (size, modified) = a.metadata_changes();
                                    let size = if size == Some(true) { "differs" } else { "matches" };
                                    let modified = match modified {
                                        Some(true) => "differs",
                                        Some(false) => "matches within tolerance",
                                        None => "unavailable",
                                    };
                                    let details = format!("{sides}\nSize {size} · Modified time {modified} · Contents {}", a.content.key());
                                    status.on_hover_text(&details);
                                    name.on_hover_text(details);
                                }
                            });
                        }
                    });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                let mut marker_error = configure_marker(state);
                ui.horizontal(|ui| {
                    let changed = ui
                        .checkbox(&mut state.marker_enabled, "Require health marker")
                        .changed();
                    if state.marker_enabled {
                        let response = ui.add_sized(
                            [240.0, 22.0],
                            egui::TextEdit::singleline(&mut state.marker_input)
                                .hint_text(".commander-health"),
                        );
                        if changed || response.changed() {
                            marker_error = configure_marker(state);
                        }
                    } else if changed {
                        marker_error = configure_marker(state);
                    }
                });

                ui.horizontal_wrapped(|ui| {
                    ui.label("Maximum planned bytes");
                    ui.add(egui::TextEdit::singleline(&mut state.max_planned_bytes_input)
                        .hint_text("No limit").desired_width(115.0).char_limit(32))
                        .on_hover_text("Limit the total source file size in both directions, including hidden rows. Use a size such as 5 GiB.");
                });
                let size_input_error = state.guard.set_max_planned_bytes(&state.max_planned_bytes_input).err();
                let mut assessment = crate::sync_guard::assess(&state.actions, &state.guard);
                let mut byte_limit_violation = state.guard.byte_limit_violation(&assessment.copy_totals);
                let can_fit = size_input_error.is_none() && byte_limit_violation.is_some()
                    && crate::sync_report::ready(state) && !refresh_plan && new_policy.is_none();
                let fit_order = ui.horizontal_wrapped(|ui| {
                    use crate::sync_review::BudgetOrder;
                    let mut order = None;
                    for (mode, label, help) in [
                        (BudgetOrder::Plan, "Fit plan to byte limit",
                         "Keep copies that fit in original plan order, including hidden rows. Skip sources with unknown size."),
                        (BudgetOrder::Smallest, "Fit smallest first",
                         "Keep the smallest measured source files first across both directions. Equal sizes follow original plan order."),
                        (BudgetOrder::Largest, "Fit largest first",
                         "Keep the largest measured source files that fit across both directions. Equal sizes follow original plan order."),
                        (BudgetOrder::Oldest, "Fit oldest first",
                         "Keep measured files with the oldest source modification times first across both directions. Ties follow plan order, and unknown times go last."),
                        (BudgetOrder::Newest, "Fit newest first",
                         "Keep measured files with the newest source modification times first across both directions. Ties follow plan order, and unknown times go last."),
                    ] {
                        if ui.add_enabled(can_fit, egui::Button::new(label)).on_hover_text(help).clicked() {
                            order = Some(mode);
                        }
                    }
                    order
                }).inner;
                let mut fit_patterns = false;
                ui.horizontal_wrapped(|ui| {
                    ui.label("Priority patterns");
                    ui.add(egui::TextEdit::multiline(&mut state.budget_patterns_input)
                        .hint_text("*.pdf\n*.jpg").desired_rows(2).desired_width(150.0).char_limit(4096))
                        .on_hover_text("Enter one filename glob per line. The first matching pattern wins, ignoring case. Unmatched names go last.");
                    fit_patterns = ui.add_enabled(
                        can_fit && !state.budget_patterns_input.trim().is_empty(),
                        egui::Button::new("Fit by priority"),
                    ).clicked();
                });
                let patterns;
                let fit_order = if fit_patterns {
                    match crate::sync_review::compile_budget_patterns(&state.budget_patterns_input) {
                        Ok(compiled) => {
                            patterns = compiled;
                            Some(crate::sync_review::BudgetOrder::Patterns(&patterns))
                        }
                        Err(error) => {
                            byte_fit_error = Some(error);
                            None
                        }
                    }
                } else {
                    fit_order
                };
                if let Some(order) = fit_order && let Some(limit) = state.guard.max_planned_bytes {
                    byte_fit_result = Some(state.review.fit_copy_budget(&mut state.actions, limit, order));
                    assessment = crate::sync_guard::assess(&state.actions, &state.guard);
                    byte_limit_violation = state.guard.byte_limit_violation(&assessment.copy_totals);
                    ctx.request_repaint();
                }
                if let Some(error) = size_input_error.or(byte_limit_violation.as_deref()) {
                    ui.colored_label(t.accent_warning, error);
                }
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(assessment_summary(
                            assessment.planned_actions,
                            assessment.additions,
                            assessment.changed_existing,
                            assessment.change_fraction,
                        ))
                        .size(10.0)
                        .color(t.text_muted),
                    );
                });
                if assessment.planned_actions != 0 {
                    let summarize = |totals: &crate::sync::DirectionTotals| {
                        let bytes = u64::try_from(totals.known_file_bytes)
                            .map(crate::panel::format_size)
                            .unwrap_or_else(|_| format!("{} B", totals.known_file_bytes));
                        if totals.unmeasured_entries == 0 {
                            bytes
                        } else {
                            format!("{bytes} + {} unmeasured", totals.unmeasured_entries)
                        }
                    };
                    ui.small(format!(
                        "Source file sizes · to left: {} · to right: {}",
                        summarize(&assessment.copy_totals.to_left),
                        summarize(&assessment.copy_totals.to_right)
                    )).on_hover_text("Counts planned source file bytes, including hidden rows. Unmeasured entries can include folders and symbolic links.");
                }
                if let Some(note) = kept_edits_note(state.kept_edits) {
                    ui.label(egui::RichText::new(note).size(10.0).color(t.text_muted));
                }
                if let Some(reason) = &assessment.circuit_breaker {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(reason)
                                .size(11.0)
                                .color(t.accent_warning),
                        );
                        ui.checkbox(
                            &mut state.allow_large_plan,
                            "I reviewed this large change; allow sync",
                        );
                    });
                } else {
                    state.allow_large_plan = false;
                }
                if let Some(error) = marker_error.as_ref().or(state.error.as_ref()) {
                    ui.label(
                        egui::RichText::new(error)
                            .size(11.0)
                            .color(t.accent_warning),
                    );
                }
                if marker_error.is_none() && size_input_error.is_none()
                    && let Some(stamp) = &state.stamp
                {
                    state.settings_fingerprint = crate::sync_guard::settings_fingerprint(
                        state.policy,
                        &state.guard,
                        stamp.filter_key(),
                    );
                }

                let guard_ready = !scanning
                    && size_input_error.is_none()
                    && (state.dry_run || byte_limit_violation.is_none())
                    && marker_error.is_none()
                    && state.error.is_none()
                    && state.stamp.as_ref().is_some_and(|stamp|stamp.compare_contents==state.compare_contents)
                    && (assessment.circuit_breaker.is_none() || state.allow_large_plan);

                ui.add_space(6.0);
                ui.checkbox(
                    &mut state.dry_run,
                    "Dry run (preview only — do not copy or delete)",
                );

                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(format!(
                        "{to_right} \u{00bb}    {to_left} \u{00ab}    {} skip",
                        state.actions.len() - pending
                    ))
                    .size(11.0)
                    .color(t.text_muted),
                );
                // Primary first, left to right, so Tab order matches the
                // visual order and the other sheets.
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let apply_label = if state.dry_run {
                        format!("Preview {pending}")
                    } else {
                        format!("Sync {pending}")
                    };
                    if ui
                        .add_enabled(
                            pending > 0 && guard_ready,
                            super::dialog_button(
                                t,
                                super::ButtonRole::Primary,
                                egui::RichText::new(apply_label).size(13.0),
                            ),
                        )
                        .clicked()
                    {
                        commit = true;
                    }
                    ui.add_space(8.0);
                    if ui
                        .add(super::dialog_button(
                            t,
                            super::ButtonRole::Secondary,
                            egui::RichText::new("Cancel").size(13.0),
                        ))
                        .clicked()
                    {
                        cancel = true;
                    }
                });

                if escape_requested {
                    cancel = true;
                }
            });
        }

        if cancel {
            self.ui.tools.sync = None;
            return;
        }
        if let Some((side, path)) = reveal_entry {
            let opened = self.ws.reveal_in_background_tab(side, path);
            let (kind, message) = if opened {
                (
                    crate::toasts::ToastKind::Info,
                    "Opened the entry in a background tab",
                )
            } else {
                (
                    crate::toasts::ToastKind::Error,
                    "Could not open a background tab",
                )
            };
            self.toast(ctx, kind, message, false);
            return;
        }
        if let Some((index, left, right)) = compare_pair {
            self.ui.tools.sync_compare_row = Some(index);
            self.ui.tools.diff = Some(super::diff_dialog::compare_paths(left, right));
            ctx.request_repaint();
            return;
        }
        if let Some(preset) = load_profile {
            if let Some(state) = self.ui.tools.sync.as_mut()
                && let Err(error) = load_preset(state, &preset)
            {
                state.error = Some(error);
            }
            ctx.request_repaint();
            return;
        }
        if let Some(restored) = filter_undo_result {
            self.toast(
                ctx,
                crate::toasts::ToastKind::Info,
                format!("Restored {restored} planned copies"),
                false,
            );
        }
        if let Some(skipped) = filter_redo_result {
            self.toast(
                ctx,
                crate::toasts::ToastKind::Info,
                format!("Filter skipped {skipped} planned copies again"),
                false,
            );
        }
        if let Some(error) = byte_fit_error {
            self.toast(ctx, crate::toasts::ToastKind::Error, error, false);
        }
        if let Some(skipped) = byte_fit_result {
            self.toast(
                ctx,
                crate::toasts::ToastKind::Info,
                format!("Byte limit skipped {skipped} planned copies"),
                false,
            );
        }
        if let Some(skipped) = size_edit_result {
            self.toast(
                ctx,
                crate::toasts::ToastKind::Info,
                &format!("File size range skipped {skipped} planned copies"),
                false,
            );
        }
        if let Some((edit, targeted, changed)) = shown_edit_result {
            self.toast(
                ctx,
                crate::toasts::ToastKind::Info,
                format!(
                    "{}: {changed} of {targeted} shown rows changed",
                    edit.label()
                ),
                false,
            );
            return;
        }
        if let Some((input, direction, edit)) = import_list
            && let Some(state) = self.ui.tools.sync.as_mut()
        {
            match crate::sync_report::import_files_from(state, &input, direction, edit) {
                Ok(skipped) => self.toast(
                    ctx,
                    crate::toasts::ToastKind::Info,
                    format!("Rsync list skipped {skipped} planned copies"),
                    false,
                ),
                Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
            }
            return;
        }
        if let Some((format, destination, nul)) = export_plan {
            let result = if refresh_plan || new_policy.is_some() {
                Err("Wait for the refreshed plan before exporting".to_string())
            } else if let Some(state) = self.ui.tools.sync.as_mut() {
                state.review.refresh(&state.actions);
                if nul {
                    crate::sync_report::export_nul_list(state, state.export_scope, format)
                } else {
                    crate::sync_report::export(state, state.export_scope, format)
                        .map(String::into_bytes)
                }
            } else {
                return;
            };
            match result {
                Ok(bytes) => {
                    if let Some(path) = destination {
                        self.save_sync_export(ctx, path, bytes);
                    } else if let Ok(text) = String::from_utf8(bytes) {
                        self.write_clipboard(&text, "synchronization plan", ctx);
                    }
                }
                Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
            }
            return;
        }
        let mut shown_policy = None;
        if let Some(p) = new_policy
            && let Some(s) = self.ui.tools.sync.as_mut()
        {
            shown_policy = Some(s.policy);
            s.policy = p;
            refresh_plan = true;
        }
        if refresh_plan && let Some(state) = self.ui.tools.sync.as_mut() {
            // The previous rows stay visible (Apply disabled) until the new
            // plan arrives; a request made while a scan runs is coalesced
            // into one rerun after it. Per-row edits carry into the new plan.
            let shown = shown_policy.unwrap_or(state.policy);
            request_plan(state, shown);
        }
        if commit {
            let Some(mut state) = self.ui.tools.sync.take() else {
                return;
            };
            if let Some(error) = configure_marker(&mut state) {
                state.error = Some(error);
                self.ui.tools.sync = Some(state);
                return;
            }
            let Some(stamp) = state.stamp.clone() else {
                state.error = Some("Refresh the synchronization plan before applying".to_string());
                self.ui.tools.sync = Some(state);
                return;
            };
            if state.dry_run {
                let pending = state
                    .actions
                    .iter()
                    .filter(|action| action.direction != SyncDirection::Skip)
                    .count();
                self.toast(
                    ctx,
                    crate::toasts::ToastKind::Info,
                    format!("Dry run: {pending} planned action(s), nothing changed"),
                    false,
                );
                // A preview keeps the reviewed plan open so Sync can follow.
                self.ui.tools.sync = Some(state);
                return;
            }
            // No conflict rule is stored here: sync applies the reviewed
            // per-row directions, and silently saving a rule would change
            // later copy/move previews without the user asking.
            let c = ctx.clone();
            self.ws.durability_profile = state.durability;
            self.ws.version_retention = state.version_retention;
            let plan = crate::sync_guard::GuardedPlan {
                actions: &state.actions,
                stamp: &stamp,
                policy: state.policy,
                guard: &state.guard,
                expected_settings: state.settings_fingerprint,
                allow_large_plan: state.allow_large_plan,
            };
            match self
                .ws
                .apply_sync_guarded(plan, move || c.request_repaint())
            {
                Ok(_) => {}
                Err(error) => {
                    state.error = Some(error);
                    self.ui.tools.sync = Some(state);
                }
            }
        }
    }
}

/// An empty plan means "already in sync" only when a plan was actually
/// built; a failed build also leaves no actions but must show just its error.
const fn plan_shows_panels_match(no_actions: bool, has_error: bool, has_stamp: bool) -> bool {
    no_actions && !has_error && has_stamp
}

fn configure_marker(state: &mut SyncState) -> Option<String> {
    if !state.marker_enabled {
        state.guard.health_marker = None;
        return None;
    }
    if state.marker_input.trim().is_empty() {
        return Some("Enter a relative health-marker path".to_string());
    }
    state.guard.set_marker(&state.marker_input).err()
}

const fn status_label(status: SyncStatus) -> &'static str {
    match status {
        SyncStatus::LeftOnly => "left only",
        SyncStatus::RightOnly => "right only",
        SyncStatus::LeftNewer => "left newer",
        SyncStatus::RightNewer => "right newer",
        SyncStatus::Differing => "differs",
        SyncStatus::Identical => "matching metadata",
        SyncStatus::DirectoryPair => "folder pair",
        SyncStatus::TypeConflict => "type conflict",
        SyncStatus::CaseConflict => "case conflict",
    }
}

const fn status_color(status: SyncStatus, t: ThemeColors) -> Color32 {
    match status {
        SyncStatus::Identical | SyncStatus::DirectoryPair => t.text_muted,
        SyncStatus::TypeConflict => t.accent_red,
        SyncStatus::Differing | SyncStatus::CaseConflict => t.accent_warning,
        _ => t.accent,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PlanScan, assessment_summary, direction_label, kept_edits_note, plan_shows_panels_match,
        poll_plan, request_plan, set_all_directions, skip_conflicts, unavailable_reason,
    };
    use crate::sync::{SyncDirection, SyncPolicy, SyncStatus, test_action};

    #[test]
    fn compared_direction_is_bound_to_the_original_pair_and_policy() {
        let left = crate::testutil::TempDir::new();
        let right = crate::testutil::TempDir::new();
        let a = left.file("pair", "one");
        let b = right.file("pair", "two");
        let mut state = sync_state(left.path(), right.path());
        state.policy = SyncPolicy::ExistingLeftToRight;
        let (actions, stamp) =
            crate::sync_guard::build_plan(left.path(), right.path(), false, false, state.policy)
                .unwrap();
        state.actions = actions;
        state.stamp = Some(stamp);

        assert!(!super::set_compared_direction(
            &mut state,
            0,
            &(b.clone(), a.clone()),
            SyncDirection::Skip
        ));
        let pair = (a, b);
        assert!(!super::set_compared_direction(
            &mut state,
            0,
            &pair,
            SyncDirection::ToLeft
        ));
        assert!(super::set_compared_direction(
            &mut state,
            0,
            &pair,
            SyncDirection::ToRight
        ));
        assert!(super::set_compared_direction(
            &mut state,
            0,
            &pair,
            SyncDirection::Skip
        ));
        assert_eq!(state.actions[0].direction, SyncDirection::Skip);
    }

    fn sync_state(left: &std::path::Path, right: &std::path::Path) -> super::SyncState {
        super::SyncState {
            compare_contents: false,
            review: Default::default(),
            export_scope: Default::default(),
            policy: SyncPolicy::MirrorLeftToRight,
            durability: crate::operation::DurabilityProfile::Fast,
            version_retention: crate::operation::VersionRetentionPolicy::ALL[0],
            actions: Vec::new(),
            left_dir: left.to_path_buf(),
            right_dir: right.to_path_buf(),
            left_show_hidden: false,
            right_show_hidden: false,
            guard: crate::sync_guard::GuardPolicy::default(),
            stamp: None,
            settings_fingerprint: 0,
            allow_large_plan: false,
            marker_enabled: false,
            marker_input: String::new(),
            max_planned_bytes_input: String::new(),
            budget_patterns_input: String::new(),
            error: None,
            dry_run: false,
            scan: None,
            kept_edits: 0,
        }
    }

    fn wait_for_plan(state: &mut super::SyncState) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while state.scan.is_some() {
            assert!(std::time::Instant::now() < deadline, "plan never arrived");
            std::thread::yield_now();
            poll_plan(state);
        }
    }

    #[test]
    fn content_scan_rebuilds_directions_without_treating_verified_skips_as_manual_edits() {
        let dir = crate::testutil::TempDir::new();
        let left = dir.dir("left");
        let right = dir.dir("right");
        let a = dir.file("left/same", "same");
        let b = dir.file("right/same", "same");
        for (path, date) in [(&a, "2022-01-01"), (&b, "2020-01-01")] {
            std::fs::File::open(path)
                .unwrap()
                .set_times(
                    std::fs::FileTimes::new()
                        .set_modified(crate::query::parse_absolute_time(date).unwrap()),
                )
                .unwrap();
        }
        let mut state = sync_state(&left, &right);
        state.scan = Some(PlanScan::start(&state));
        wait_for_plan(&mut state);
        assert_eq!(state.actions[0].direction, SyncDirection::ToRight);
        state.compare_contents = true;
        request_plan(&mut state, SyncPolicy::MirrorLeftToRight);
        wait_for_plan(&mut state);
        assert!(state.stamp.as_ref().unwrap().compare_contents);
        assert_eq!(state.actions[0].direction, SyncDirection::Skip);
        assert!(super::edited_directions(&state.actions, state.policy).is_empty());
        let mut forced = state.actions.clone();
        super::set_all_directions(&mut forced, SyncDirection::ToRight, state.policy);
        assert_eq!(forced[0].direction, SyncDirection::Skip);
        state.compare_contents = false;
        assert!(!crate::sync_report::ready(&state));
        request_plan(&mut state, SyncPolicy::MirrorLeftToRight);
        wait_for_plan(&mut state);
        assert_eq!(state.actions[0].direction, SyncDirection::ToRight);
    }

    #[test]
    fn review_filters_preserve_complete_scan_assessment_stamp_and_hidden_bulk_actions() {
        let temp = crate::testutil::TempDir::new();
        let left = temp.path().join("left");
        let right = temp.path().join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("shown.txt"), "one").unwrap();
        std::fs::write(left.join("hidden.txt"), "two").unwrap();
        let mut state = sync_state(&left, &right);
        state.scan = Some(PlanScan::start(&state));
        assert!(!crate::sync_report::ready(&state));
        assert!(
            crate::sync_report::export(
                &state,
                crate::sync_report::Scope::Full,
                crate::sync_report::Format::Json
            )
            .is_err()
        );
        wait_for_plan(&mut state);
        let actions = state.actions.clone();
        let fingerprint = state.settings_fingerprint;
        let assessment = crate::sync_guard::assess(&state.actions, &state.guard);
        state.review.query = "shown".into();
        state.review.scope = crate::sync_review::Scope::Planned;
        state.review.refresh(&state.actions);
        assert_eq!(state.review.indices.len(), 1);
        assert_eq!(state.review.hidden_planned, 1);
        assert_eq!(state.actions, actions);
        assert_eq!(state.settings_fingerprint, fingerprint);
        assert!(state.stamp.is_some());
        assert_eq!(
            crate::sync_guard::assess(&state.actions, &state.guard),
            assessment
        );
        assert_eq!(assessment.planned_actions, 2);
        let index = state.review.indices[0];
        state.actions[index].direction = SyncDirection::Skip;
        state.review.refresh(&state.actions);
        assert!(state.review.indices.is_empty());
        assert_eq!(state.review.hidden_planned, 1);
        set_all_directions(&mut state.actions, SyncDirection::ToRight, state.policy);
        state.review.refresh(&state.actions);
        assert_eq!(state.actions, actions);
        assert_eq!(state.review.hidden_planned, 1);
        let shown = state.policy;
        request_plan(&mut state, shown);
        wait_for_plan(&mut state);
        state.review.refresh(&state.actions);
        assert_eq!(state.review.query, "shown");
        assert_eq!(state.review.indices.len(), 1);
        assert_eq!(state.review.hidden_planned, 1);
        assert!(!right.join("shown.txt").exists());
        assert!(!right.join("hidden.txt").exists());
    }

    #[test]
    fn swapping_comparison_preserves_physical_copy_direction_and_rebuilds_the_plan() {
        let temp = crate::testutil::TempDir::new();
        let left = temp.dir("left");
        let right = temp.dir("right");
        temp.file("left/only-left.txt", "source");
        let mut state = sync_state(&left, &right);
        state.left_show_hidden = true;
        state.right_show_hidden = false;
        state.compare_contents = true;
        state.dry_run = true;
        for policy in [
            SyncPolicy::TwoWay,
            SyncPolicy::MirrorLeftToRight,
            SyncPolicy::MirrorRightToLeft,
        ] {
            state.policy = policy;
            let before = super::capture_preset(&state, "Swapped comparison".into());
            let swapped = super::swapped_comparison(&state);
            assert_eq!(swapped.left, right);
            assert_eq!(swapped.right, left);
            assert!(!swapped.left_hidden && swapped.right_hidden);
            let expected_policy = match policy {
                SyncPolicy::TwoWay => SyncPolicy::TwoWay,
                SyncPolicy::MirrorLeftToRight => SyncPolicy::MirrorRightToLeft,
                SyncPolicy::MirrorRightToLeft => SyncPolicy::MirrorLeftToRight,
                SyncPolicy::ExistingLeftToRight => SyncPolicy::ExistingRightToLeft,
                SyncPolicy::ExistingRightToLeft => SyncPolicy::ExistingLeftToRight,
                SyncPolicy::MissingLeftToRight => SyncPolicy::MissingRightToLeft,
                SyncPolicy::MissingRightToLeft => SyncPolicy::MissingLeftToRight,
                SyncPolicy::NewerLeftToRight => SyncPolicy::NewerRightToLeft,
                SyncPolicy::NewerRightToLeft => SyncPolicy::NewerLeftToRight,
            };
            assert_eq!(swapped.policy, expected_policy);
            assert!(swapped.compare_contents && swapped.dry_run);
            super::load_preset(&mut state, &swapped).unwrap();
            wait_for_plan(&mut state);
            let restored = super::swapped_comparison(&state);
            assert_eq!(restored, before);
            super::load_preset(&mut state, &restored).unwrap();
            wait_for_plan(&mut state);
        }
        state.policy = SyncPolicy::MirrorLeftToRight;
        state.allow_large_plan = true;
        state.review.query = "old filter".into();
        let swapped = super::swapped_comparison(&state);
        super::load_preset(&mut state, &swapped).unwrap();
        assert!(state.actions.is_empty() && state.stamp.is_none());
        assert!(!state.allow_large_plan && state.review.query.is_empty());
        wait_for_plan(&mut state);
        assert!(state.error.is_none());
        assert_eq!(state.actions.len(), 1);
        assert_eq!(state.actions[0].direction, SyncDirection::ToLeft);
        assert_eq!(state.stamp.as_ref().unwrap().left_root, right);
        assert_eq!(state.stamp.as_ref().unwrap().right_root, left);
        assert!(!right.join("only-left.txt").exists());
        assert_eq!(
            std::fs::read(left.join("only-left.txt")).unwrap(),
            b"source"
        );
    }
    #[test]
    fn loading_sync_profile_invalidates_old_plan_and_compares_fresh_without_copying() {
        let temp = crate::testutil::TempDir::new();
        let a = temp.dir("a");
        let b = temp.dir("b");
        let c = temp.dir("c");
        let d = temp.dir("d");
        let file = temp.file("c/new.txt", "new bytes");
        let mut state = sync_state(&a, &b);
        state.actions = vec![test_action(
            "old",
            SyncStatus::LeftOnly,
            SyncDirection::ToRight,
        )];
        state.allow_large_plan = true;
        state.settings_fingerprint = 42;
        state.review.query = "old".into();
        state.guard.set_marker("health").unwrap();
        let guard = state.guard.clone();
        let preset = crate::sync_profiles::Preset {
            name: "Work".into(),
            left: c.clone(),
            right: d.clone(),
            policy: SyncPolicy::MirrorLeftToRight,
            left_hidden: true,
            right_hidden: false,
            compare_contents: true,
            dry_run: true,
        };
        super::load_preset(&mut state, &preset).unwrap();
        assert!(state.actions.is_empty() && state.stamp.is_none() && !state.allow_large_plan);
        assert_eq!(state.settings_fingerprint, 0);
        assert_eq!(state.guard, guard);
        assert!(state.review.query.is_empty());
        assert!(super::load_preset(&mut state, &preset).is_err());
        wait_for_plan(&mut state);
        assert!(state.error.is_none());
        let stamp = state.stamp.as_ref().unwrap();
        assert_eq!(stamp.left_root, c);
        assert_eq!(stamp.right_root, d);
        assert!(stamp.compare_contents);
        assert_eq!(state.actions.len(), 1);
        assert_eq!(state.actions[0].name, "new.txt");
        assert_eq!(state.guard, guard);
        assert!(state.dry_run);
        assert!(!state.allow_large_plan);
        assert!(!d.join("new.txt").exists());
        assert_eq!(std::fs::read(file).unwrap(), b"new bytes");
    }
    #[test]
    fn invalid_sync_profile_does_not_change_the_current_comparison() {
        let temp = crate::testutil::TempDir::new();
        let mut state = sync_state(temp.path(), temp.path());
        state.allow_large_plan = true;
        let before = super::capture_preset(&state, "Work".into());
        let mut invalid = before.clone();
        invalid.left = "relative".into();
        assert!(super::load_preset(&mut state, &invalid).is_err());
        assert_eq!(super::capture_preset(&state, "Work".into()), before);
        assert!(state.allow_large_plan);
        assert!(state.scan.is_none());
    }

    #[test]
    fn plan_is_built_off_the_ui_thread_and_installed_when_ready() {
        let temp = crate::testutil::TempDir::new();
        let left = temp.path().join("left");
        let right = temp.path().join("right");
        std::fs::create_dir_all(&left).expect("left");
        std::fs::create_dir_all(&right).expect("right");
        std::fs::write(left.join("only-left.txt"), "x").expect("file");
        let mut state = sync_state(&left, &right);
        state.scan = Some(PlanScan::start(&state));
        wait_for_plan(&mut state);
        assert!(state.error.is_none(), "{:?}", state.error);
        assert!(state.stamp.is_some());
        assert_eq!(state.actions.len(), 1);
        assert_eq!(state.actions[0].name, "only-left.txt");
    }

    #[test]
    fn failed_background_plan_reports_its_error() {
        let temp = crate::testutil::TempDir::new();
        let missing = temp.path().join("missing");
        let mut state = sync_state(&missing, temp.path());
        state.scan = Some(PlanScan::start(&state));
        wait_for_plan(&mut state);
        assert!(state.error.is_some());
        assert!(state.stamp.is_none());
        assert!(state.actions.is_empty());
    }

    #[test]
    fn refresh_during_a_scan_coalesces_into_one_rerun_with_new_settings() {
        let temp = crate::testutil::TempDir::new();
        let left = temp.path().join("left");
        let right = temp.path().join("right");
        std::fs::create_dir_all(&left).expect("left");
        std::fs::create_dir_all(&right).expect("right");
        std::fs::write(left.join("only-left.txt"), "x").expect("file");
        let mut state = sync_state(&left, &right);
        request_plan(&mut state, SyncPolicy::MirrorLeftToRight);
        assert!(state.scan.as_ref().is_some_and(|scan| !scan.rerun));
        // Further requests while the scan runs only mark one rerun; no
        // second worker is started.
        state.policy = SyncPolicy::MirrorRightToLeft;
        request_plan(&mut state, SyncPolicy::MirrorLeftToRight);
        request_plan(&mut state, SyncPolicy::MirrorLeftToRight);
        assert!(state.scan.as_ref().is_some_and(|scan| scan.rerun));
        wait_for_plan(&mut state);
        assert!(state.error.is_none(), "{:?}", state.error);
        // The installed plan comes from the rerun, built with the newer
        // policy: a right-to-left mirror skips the left-only file instead of
        // copying it right.
        assert_eq!(state.actions.len(), 1);
        assert_eq!(state.actions[0].name, "only-left.txt");
        assert_eq!(state.actions[0].direction, crate::sync::SyncDirection::Skip);
        let stamp = state.stamp.as_ref().expect("stamp");
        assert_eq!(
            state.settings_fingerprint,
            crate::sync_guard::settings_fingerprint(
                SyncPolicy::MirrorRightToLeft,
                &state.guard,
                stamp.filter_key(),
            )
        );
    }

    #[test]
    fn policy_switch_keeps_per_row_edits_the_new_plan_allows() {
        let temp = crate::testutil::TempDir::new();
        let left = temp.path().join("left");
        let right = temp.path().join("right");
        std::fs::create_dir_all(&left).expect("left");
        std::fs::create_dir_all(&right).expect("right");
        std::fs::write(left.join("keep-skipped.txt"), "x").expect("file");
        std::fs::write(left.join("default.txt"), "x").expect("file");
        let mut state = sync_state(&left, &right);
        state.scan = Some(PlanScan::start(&state));
        wait_for_plan(&mut state);
        // Mirror left->right copies both; the user skips one row.
        let edited = state
            .actions
            .iter_mut()
            .find(|a| a.name == "keep-skipped.txt")
            .expect("row");
        assert_eq!(edited.direction, SyncDirection::ToRight);
        edited.direction = SyncDirection::Skip;

        let shown = state.policy;
        state.policy = SyncPolicy::TwoWay;
        request_plan(&mut state, shown);
        wait_for_plan(&mut state);
        let direction = |name: &str| {
            state
                .actions
                .iter()
                .find(|a| a.name == name)
                .map(|a| a.direction)
        };
        assert_eq!(direction("keep-skipped.txt"), Some(SyncDirection::Skip));
        assert_eq!(direction("default.txt"), Some(SyncDirection::ToRight));
        // The switch says why the skipped row did not follow the new policy.
        assert_eq!(state.kept_edits, 1);
        assert!(kept_edits_note(state.kept_edits).is_some());

        // A plain refresh with the same policy does not repeat the note.
        let shown = state.policy;
        request_plan(&mut state, shown);
        wait_for_plan(&mut state);
        assert_eq!(state.kept_edits, 0);
        assert_eq!(kept_edits_note(0), None);
    }

    #[test]
    fn bulk_controls_respect_row_availability() {
        let mut actions = vec![
            test_action("same", SyncStatus::Identical, SyncDirection::Skip),
            test_action("dir", SyncStatus::DirectoryPair, SyncDirection::Skip),
            test_action("newer", SyncStatus::LeftNewer, SyncDirection::ToRight),
            test_action("diff", SyncStatus::Differing, SyncDirection::ToRight),
        ];
        set_all_directions(&mut actions, SyncDirection::ToLeft, SyncPolicy::TwoWay);
        let dirs: Vec<_> = actions.iter().map(|a| a.direction).collect();
        assert_eq!(
            dirs,
            [
                SyncDirection::Skip,
                SyncDirection::Skip,
                SyncDirection::ToLeft,
                SyncDirection::ToLeft
            ]
        );
        skip_conflicts(&mut actions);
        assert_eq!(actions[2].direction, SyncDirection::ToLeft);
        assert_eq!(actions[3].direction, SyncDirection::Skip);
    }

    #[test]
    fn assessment_line_is_pluralized() {
        assert_eq!(
            assessment_summary(1, 1, 0, 0.5),
            "1 action   1 addition   0 replacements   50% changed"
        );
        assert_eq!(
            assessment_summary(2, 0, 2, 1.0),
            "2 actions   0 additions   2 replacements   100% changed"
        );
    }

    #[test]
    fn direction_buttons_name_the_file_and_explain_unavailability() {
        assert_eq!(
            direction_label(SyncDirection::ToLeft, "a.txt"),
            "Copy a.txt to left"
        );
        assert_eq!(direction_label(SyncDirection::Skip, "a.txt"), "Skip a.txt");
        assert_eq!(
            unavailable_reason(SyncStatus::LeftOnly, SyncDirection::ToLeft),
            "Only exists on the left"
        );
        assert_eq!(
            unavailable_reason(SyncStatus::RightOnly, SyncDirection::ToRight),
            "Only exists on the right"
        );
    }

    #[test]
    fn failed_plan_is_not_reported_as_already_matching() {
        assert!(plan_shows_panels_match(true, false, true));
        assert!(!plan_shows_panels_match(true, true, false));
        assert!(!plan_shows_panels_match(true, false, false));
        assert!(!plan_shows_panels_match(false, false, true));
    }
}
