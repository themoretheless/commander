//! Batch-rename studio: a modal sheet that edits a rename rule and shows a
//! live old -> new preview with collisions flagged. All planning lives in
//! `crate::rename`; this file is only the egui shell.

use super::*;
use crate::rename::{PlanStatus, RenamePlan, RenameRule, plan_is_applicable};
use crate::rename_order::{RenameOrder, safe_rename_order_with};
use crate::workspace::BatchRenameContext;

const PREVIEW_SCROLL_ID: &str = "batch_rename_preview";

/// Tooltip for a flagged preview row, so the glyph says why it is flagged.
/// Return persistence and interaction changes separately so Enter on a focused
/// ordering button cannot submit the rename operation underneath it.
fn preset_order_controls(
    ui: &mut egui::Ui,
    presets: &mut crate::rename_presets::Presets,
    selected: Option<&str>,
) -> (bool, bool) {
    let mut changed = false;
    let mut interaction = false;
    ui.horizontal_wrapped(|ui| {
        let position = selected.and_then(|name| presets.position(name));
        for (id, label, enabled) in [
            (
                "rename-preset-up",
                "Preset up",
                position.is_some_and(|index| index > 0),
            ),
            (
                "rename-preset-down",
                "Preset down",
                position.is_some_and(|index| index + 1 < presets.items().len()),
            ),
            (
                "rename-preset-sort-asc",
                "Sort A–Z",
                presets.items().len() > 1,
            ),
            (
                "rename-preset-sort-desc",
                "Sort Z–A",
                presets.items().len() > 1,
            ),
        ] {
            let response = ui.add_enabled(enabled, egui::Button::new(label));
            #[cfg(feature = "visual-qa")]
            ui.ctx()
                .data_mut(|data| data.insert_temp(egui::Id::new(id), response.rect));
            interaction |= response.has_focus() || response.lost_focus() || response.clicked();
            if response.clicked() {
                changed |= match id {
                    "rename-preset-up" => {
                        selected.is_some_and(|name| presets.move_selected(name, false))
                    }
                    "rename-preset-down" => {
                        selected.is_some_and(|name| presets.move_selected(name, true))
                    }
                    "rename-preset-sort-asc" => presets.sort_names(false),
                    _ => presets.sort_names(true),
                };
            }
        }
    });
    (changed, interaction)
}

fn literal_replacement_control(
    ui: &mut egui::Ui,
    regex: bool,
    literal: &mut bool,
) -> egui::Response {
    let response = ui.add_enabled(regex, egui::Checkbox::new(literal, "Literal replacement"))
        .on_hover_text("With regex search, insert replacement text exactly: $1, ${name} and $$ stay literal. Applies to every replacement pair. Disable to expand capture groups.");
    #[cfg(feature = "visual-qa")]
    ui.ctx().data_mut(|data| {
        data.insert_temp(egui::Id::new("rename-literal-replacement"), response.rect)
    });
    response
}

fn invalid_character_controls(
    ui: &mut egui::Ui,
    enabled: &mut bool,
    text: &mut String,
) -> (egui::Response, egui::Response) {
    let toggle = ui.checkbox(enabled, "Replace invalid characters")
        .on_hover_text("Replace slash and NUL in the final target name after other edits. Empty replacement strips them. Preview and collision validation still apply; other platform filename policies are unchanged.");
    let replacement = ui
        .add_enabled_ui(*enabled, |ui| {
            ui.label("with");
            ui.add(
                egui::TextEdit::singleline(text)
                    .desired_width(90.0)
                    .char_limit(32)
                    .hint_text("empty = strip"),
            )
        })
        .inner;
    #[cfg(any(test, feature = "visual-qa"))]
    ui.ctx().data_mut(|data| {
        data.insert_temp(egui::Id::new("rename-invalid-characters"), toggle.rect);
        data.insert_temp(egui::Id::new("rename-invalid-clip"), ui.clip_rect());
        data.insert_temp(
            egui::Id::new("rename-invalid-replacement"),
            replacement.rect,
        );
    });
    (toggle, replacement)
}

type PhotoResults = Vec<(
    String,
    crate::image_metadata::Identity,
    crate::image_metadata::PhotoMetadata,
)>;

#[derive(Default)]
pub struct PhotoDateLoad {
    task: Option<PhotoDateTask>,
    checked_targets: std::collections::HashSet<String>,
    show_camera_models: bool,
    notice: Option<String>,
}

struct PhotoDateTask {
    targets: Vec<String>,
    receiver: std::sync::mpsc::Receiver<PhotoResults>,
    handle: crate::workload::TaskHandle,
}

impl Drop for PhotoDateTask {
    fn drop(&mut self) {
        self.handle.cancel();
    }
}

fn photo_date_preview_text(
    timestamp: Option<std::time::SystemTime>,
    checked: bool,
) -> std::borrow::Cow<'static, str> {
    if let Some(date) = timestamp.and_then(|t| jiff::Timestamp::try_from(t).ok()) {
        return crate::clock::precise_utc(date)
            .trim_end_matches('Z')
            .replace('T', " ")
            .into();
    }
    if checked {
        "No photo date".into()
    } else {
        "Photo date not read".into()
    }
}

impl PhotoDateLoad {
    fn poll(&mut self, context: &mut BatchRenameContext) -> bool {
        let Some(task) = &self.task else {
            return false;
        };
        let dates = match task.receiver.try_recv() {
            Ok(dates) => dates,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.task = None;
                self.notice = Some("Photo date reader stopped. Try again.".into());
                return false;
            }
        };
        let same_items = task.targets.len() == context.targets.len() && {
            let captured: std::collections::HashSet<_> = task.targets.iter().collect();
            context.targets.iter().all(|name| captured.contains(name))
        };
        let completed = self.task.take().expect("photo task was just polled");
        if !same_items {
            self.notice = Some("Batch changed. Read photo dates again.".into());
            return false;
        }
        self.checked_targets = completed.targets.iter().cloned().collect();
        for (name, binding, metadata) in dates {
            if metadata.camera_model.is_some() || metadata.date.is_some() {
                context.photo_bindings.insert(name.clone(), binding);
            }
            if let Some(model) = metadata.camera_model {
                context.camera_models.insert(name.clone(), model);
            }
            if let Some(time) = metadata.date {
                context.photo_dates.insert(name, time);
            }
        }
        self.notice = Some(format!(
            "EXIF dates: {} of {} · Camera models: {}",
            context.photo_dates.len(),
            context.targets.len(),
            context.camera_models.len()
        ));
        true
    }

    fn missing_targets(&self, context: &BatchRenameContext) -> Option<Vec<bool>> {
        if self.task.is_some()
            || !context
                .targets
                .iter()
                .all(|name| self.checked_targets.contains(name))
        {
            return None;
        }
        Some(
            context
                .targets
                .iter()
                .map(|name| !context.photo_dates.contains_key(name))
                .collect(),
        )
    }

    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        workload: &crate::workload::WorkloadHandle,
        context: &mut BatchRenameContext,
        panel: Option<&PanelState>,
        nonce: u64,
    ) -> (bool, bool) {
        let mut changed = false;
        let panel =
            panel.filter(|panel| panel.current_path == context.dir && panel.can_save_selection());
        let read = ui.add_enabled(
            self.task.is_none() && panel.is_some() && !context.targets.is_empty(),
            egui::Button::new("Read photo metadata"),
        ).on_hover_text("Reads EXIF capture time, or digitization time if capture time is unavailable. With no EXIF offset, the camera's clock value is kept as written.");
        let mut interaction = read.has_focus() || read.lost_focus() || read.clicked();
        if read.clicked()
            && let Some(panel) = panel
        {
            self.checked_targets.clear();
            context.photo_dates.clear();
            context.camera_models.clear();
            context.photo_bindings.clear();
            changed = true;
            self.notice = None;
            let targets: std::collections::HashSet<_> =
                context.targets.iter().map(String::as_str).collect();
            let images: Vec<_> = panel
                .entries()
                .iter()
                .filter(|entry| {
                    targets.contains(entry.name.as_str())
                        && entry.path.file_name().and_then(std::ffi::OsStr::to_str)
                            == Some(entry.name.as_str())
                })
                .filter_map(|entry| {
                    crate::image_metadata::Identity::from_entry(entry)
                        .map(|binding| (entry.name.clone(), binding))
                })
                .collect();
            let (sender, receiver) = std::sync::mpsc::sync_channel(1);
            let repaint = ui.ctx().clone();
            match workload.submit(
                crate::workload::TaskSpec::new(
                    crate::workload::TaskKind::Preview,
                    context.dir.clone(),
                    nonce,
                )
                .priority(crate::workload::Priority::Interactive),
                move |token| {
                    let dates = images
                        .into_iter()
                        .take_while(|_| !token.is_cancelled())
                        .filter_map(|(name, binding)| {
                            let metadata = crate::image_metadata::photo_metadata(&binding, || {
                                token.is_cancelled()
                            })
                            .ok()?;
                            Some((name, binding, metadata))
                        })
                        .collect();
                    let _ = sender.send(dates);
                    repaint.request_repaint();
                },
            ) {
                Ok(handle) => {
                    self.task = Some(PhotoDateTask {
                        targets: context.targets.clone(),
                        receiver,
                        handle,
                    })
                }
                Err(error) => self.notice = Some(format!("Could not read photo dates: {error}")),
            }
        }
        if self.task.is_some() {
            ui.spinner();
            let cancel = ui.button("Cancel photo dates");
            interaction |= cancel.has_focus() || cancel.lost_focus() || cancel.clicked();
            if cancel.clicked() {
                self.task = None;
            }
        }
        if let Some(notice) = &self.notice {
            ui.small(notice);
        }
        (interaction, changed)
    }
}

#[derive(Default)]
pub struct NameListImport {
    path: String,
    task: Option<NameListTask>,
    ready: Option<String>,
    error: Option<String>,
}
struct NameListTask {
    receiver: std::sync::mpsc::Receiver<Result<String, String>>,
    handle: crate::workload::TaskHandle,
}
impl Drop for NameListTask {
    fn drop(&mut self) {
        self.handle.cancel();
    }
}
impl NameListImport {
    #[cfg(feature = "visual-qa")]
    pub fn metadata_snapshot(&self) -> serde_json::Value {
        serde_json::json!({"path":self.path,"busy":self.task.is_some(),"ready":self.ready,"error":self.error})
    }
    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        workload: &crate::workload::WorkloadHandle,
        context: &BatchRenameContext,
        nonce: u64,
    ) -> (bool, Option<String>) {
        if let Some(task) = &self.task {
            let result = match task.receiver.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Name-list loader stopped".into()))
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.task = None;
                match result {
                    Ok(text) => {
                        self.ready = Some(text);
                        self.error = None;
                    }
                    Err(error) => self.error = Some(error),
                }
            }
        }
        let mut interaction = false;
        let mut apply = None;
        ui.horizontal_wrapped(|ui| {
            let path = ui.add(
                egui::TextEdit::singleline(&mut self.path)
                    .desired_width(230.0)
                    .char_limit(4096)
                    .hint_text("UTF-8 list file path"),
            );
            #[cfg(feature = "visual-qa")]
            ui.ctx().data_mut(|data| {
                data.insert_temp(egui::Id::new("rename-list-file-path"), path.rect)
            });
            interaction |= path.has_focus() || path.lost_focus() || path.changed();
            if path.changed() {
                self.ready = None;
                self.error = None;
                self.task = None;
            }
            let load = ui.add_enabled(
                self.task.is_none() && !self.path.is_empty(),
                egui::Button::new("Load names from file"),
            );
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| {
                data.insert_temp(egui::Id::new("rename-load-list-file"), load.rect)
            });
            interaction |= load.has_focus() || load.lost_focus() || load.clicked();
            if load.clicked() {
                self.ready = None;
                self.error = None;
                let path = context.dir.join(&self.path);
                let (sender, receiver) = std::sync::mpsc::sync_channel(1);
                let repaint = ui.ctx().clone();
                match workload.submit(
                    crate::workload::TaskSpec::new(
                        crate::workload::TaskKind::Preview,
                        context.dir.clone(),
                        nonce,
                    )
                    .priority(crate::workload::Priority::Interactive),
                    move |cancelled| {
                        let result =
                            crate::name_list_file::read(&path, &|| cancelled.is_cancelled());
                        let _ = sender.send(result);
                        repaint.request_repaint();
                    },
                ) {
                    Ok(handle) => self.task = Some(NameListTask { receiver, handle }),
                    Err(error) => self.error = Some(format!("Could not load name list: {error}")),
                }
            }
            if self.task.is_some() {
                ui.spinner();
                let cancel = ui.button("Cancel loading");
                interaction |= cancel.has_focus() || cancel.lost_focus() || cancel.clicked();
                if cancel.clicked() {
                    self.task = None;
                }
            }
        });
        if let Some(text) = &self.ready {
            let count = crate::rename::parse_name_list(text).map_or(0, |rows| rows.len());
            ui.small(format!("Loaded {count} names; current batch needs {}. Existing transforms will still apply.", context.targets.len()));
            let use_list = ui.add_enabled(
                count == context.targets.len(),
                egui::Button::new("Use loaded names"),
            );
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| {
                data.insert_temp(egui::Id::new("rename-use-loaded-list"), use_list.rect)
            });
            interaction |= use_list.has_focus() || use_list.lost_focus() || use_list.clicked();
            if use_list.clicked() {
                apply = self.ready.take();
            }
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        (interaction, apply)
    }
}

fn name_list_editor(ui: &mut egui::Ui, text: &mut String) -> egui::Response {
    // Keep an over-limit sentinel: a truncated oversized paste must not become
    // a valid MAX-byte list. UTF-8 byte validation remains in the shared parser.
    let response = ui.add(
        egui::TextEdit::multiline(text)
            .desired_rows(4)
            .desired_width(f32::INFINITY)
            .char_limit(crate::rename::MAX_NAME_LIST_BYTES + 1)
            .hint_text("first-name.ext\nsecond-name.ext"),
    );
    #[cfg(any(test, feature = "visual-qa"))]
    ui.ctx()
        .data_mut(|data| data.insert_temp(egui::Id::new("rename-name-list"), response.rect));
    response
}

fn preview_name_list(
    context: &BatchRenameContext,
    rule: &RenameRule,
) -> Result<RenameRule, String> {
    let validation = ValidatedBatchRename::build(context, rule.clone());
    if validation.regex_error.is_some()
        || (!validation.applicable && validation.will_change > 0)
        || validation
            .plans
            .iter()
            .any(|plan| !matches!(plan.status, PlanStatus::Ok | PlanStatus::Unchanged))
    {
        return Err("Fix invalid or colliding preview names before editing them as a list".into());
    }
    let names = validation
        .plans
        .iter()
        .map(|plan| plan.to.clone())
        .collect::<Vec<_>>();
    let text = crate::rename::name_list_text(&names)?;
    // The seeds already contain every reviewed transform; resetting the other
    // modifiers preserves that preview instead of applying them a second time.
    Ok(RenameRule {
        name_list: Some(text),
        ..Default::default()
    })
}

fn uuid_v4_text(mut random: [u8; 16]) -> String {
    random[6] = (random[6] & 0x0f) | 0x40;
    random[8] = (random[8] & 0x3f) | 0x80;
    let hex = format!("{:032x}", u128::from_be_bytes(random));
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn generate_uuid_names(context: &BatchRenameContext) -> Result<RenameRule, String> {
    let mut occupied: std::collections::HashSet<_> = context
        .existing
        .iter()
        .map(|name| context.folding.key(name))
        .collect();
    let mut names = Vec::with_capacity(context.targets.len());
    for source in &context.targets {
        let extension = if context.dirs.contains(source) {
            None
        } else {
            std::path::Path::new(source)
                .extension()
                .and_then(std::ffi::OsStr::to_str)
        };
        let name = loop {
            let mut name = uuid_v4_text(rand::random());
            if let Some(extension) = extension {
                name.push('.');
                name.push_str(extension);
            }
            if occupied.insert(context.folding.key(&name)) {
                break name;
            }
        };
        names.push(name);
    }
    Ok(RenameRule {
        name_list: Some(crate::rename::name_list_text(&names)?),
        ..Default::default()
    })
}

fn prefix_camera_models(
    context: &BatchRenameContext,
    validation: &ValidatedBatchRename,
) -> Result<RenameRule, String> {
    if validation.regex_error.is_some()
        || validation.plans.iter().any(|plan| {
            !matches!(
                plan.status,
                PlanStatus::Ok | PlanStatus::Unchanged | PlanStatus::Collision
            )
        })
    {
        return Err("Fix invalid proposed names before adding camera models".into());
    }
    let names: Vec<_> = validation
        .plans
        .iter()
        .map(|plan| {
            let Some(model) = context.camera_models.get(&plan.from) else {
                return plan.to.clone();
            };
            let safe: String = model
                .chars()
                .map(|ch| {
                    if ch.is_control() || "/\\:*?\"<>|".contains(ch) {
                        '_'
                    } else {
                        ch
                    }
                })
                .collect();
            format!("{safe}_{}", plan.to)
        })
        .collect();
    Ok(RenameRule {
        name_list: Some(crate::rename::name_list_text(&names)?),
        ..Default::default()
    })
}

fn edit_preview_name(
    validation: &ValidatedBatchRename,
    source: &str,
    replacement: &str,
) -> Result<RenameRule, String> {
    if validation.regex_error.is_some() {
        return Err("Fix the rename rule before editing a proposed name".into());
    }
    crate::pathname::validate_new_name(replacement, &[]).map_err(|error| error.to_string())?;
    let Some(index) = validation.plans.iter().position(|plan| plan.from == source) else {
        return Err("The file is no longer in the rename batch".into());
    };
    let mut names: Vec<_> = validation
        .plans
        .iter()
        .map(|plan| plan.to.clone())
        .collect();
    names[index] = replacement.to_owned();
    Ok(RenameRule {
        name_list: Some(crate::rename::name_list_text(&names)?),
        ..Default::default()
    })
}

fn number_conflicting_names(
    context: &BatchRenameContext,
    validation: &ValidatedBatchRename,
) -> Result<RenameRule, String> {
    use std::collections::{HashMap, HashSet};
    use std::ffi::OsStr;
    use std::path::Path;

    if validation.regex_error.is_some()
        || validation.plans.iter().any(|plan| {
            !matches!(
                plan.status,
                PlanStatus::Ok | PlanStatus::Unchanged | PlanStatus::Collision
            )
        })
    {
        return Err("Fix invalid names before numbering conflicts".into());
    }
    let key = |name: &str| context.folding.key(name);
    let moving: HashSet<_> = validation
        .plans
        .iter()
        .filter(|plan| plan.from != plan.to)
        .map(|plan| key(&plan.from))
        .collect();
    let mut assigned: HashSet<_> = context
        .existing
        .iter()
        .map(|name| key(name))
        .filter(|name| !moving.contains(name))
        .collect();
    assigned.extend(
        validation
            .plans
            .iter()
            .filter(|plan| plan.status != PlanStatus::Collision)
            .map(|plan| key(&plan.to)),
    );
    // Numbered alternatives may not take any existing or explicitly proposed name.
    let mut reserved: HashSet<_> = context.existing.iter().map(|name| key(name)).collect();
    reserved.extend(validation.plans.iter().map(|plan| key(&plan.to)));
    let mut counters = HashMap::new();
    let mut names = Vec::with_capacity(validation.plans.len());
    for plan in &validation.plans {
        if plan.status != PlanStatus::Collision || assigned.insert(key(&plan.to)) {
            names.push(plan.to.clone());
            continue;
        }
        let is_dir = context.dirs.contains(&plan.from);
        let path = Path::new(&plan.to);
        let (stem, ext) = if is_dir {
            (OsStr::new(&plan.to), None)
        } else {
            (
                path.file_stem().unwrap_or_else(|| OsStr::new(&plan.to)),
                path.extension(),
            )
        };
        let counter = counters.entry((key(&plan.to), is_dir)).or_insert(1usize);
        loop {
            let suffix = format!(" ({counter})");
            *counter += 1;
            let candidate = crate::fs_util::suffixed_leaf_name(stem, ext, &suffix)
                .into_string()
                .map_err(|_| "A numbered name could not be represented as text")?;
            if reserved.insert(key(&candidate)) {
                names.push(candidate);
                break;
            }
        }
    }
    let rule = RenameRule {
        name_list: Some(crate::rename::name_list_text(&names)?),
        ..Default::default()
    };
    if !ValidatedBatchRename::build(context, rule.clone()).applicable {
        return Err("Numbered names could not make the batch conflict-free".into());
    }
    Ok(rule)
}

fn skip_conflicting_names(
    context: &BatchRenameContext,
    validation: &ValidatedBatchRename,
) -> Result<RenameRule, String> {
    if validation.regex_error.is_some()
        || validation.plans.iter().any(|plan| {
            !matches!(
                plan.status,
                PlanStatus::Ok | PlanStatus::Unchanged | PlanStatus::Collision
            )
        })
    {
        return Err("Fix invalid names before skipping conflicts".into());
    }

    let mut dependents = std::collections::HashMap::new();
    let mut blocked = Vec::new();
    let mut skipped = vec![false; validation.plans.len()];
    for (index, plan) in validation.plans.iter().enumerate() {
        match plan.status {
            PlanStatus::Ok => {
                dependents.insert(context.folding.key(&plan.to), index);
            }
            PlanStatus::Collision => {
                skipped[index] = true;
                blocked.push(index);
            }
            _ => {}
        }
    }
    // A skipped source remains occupied, so its incoming rename must also stay put.
    while let Some(index) = blocked.pop() {
        let source = context.folding.key(&validation.plans[index].from);
        if let Some(dependent) = dependents.remove(&source) {
            skipped[dependent] = true;
            blocked.push(dependent);
        }
    }
    let names: Vec<_> = validation
        .plans
        .iter()
        .zip(skipped)
        .map(|(plan, skip)| {
            if skip {
                plan.from.clone()
            } else {
                plan.to.clone()
            }
        })
        .collect();
    let rule = RenameRule {
        name_list: Some(crate::rename::name_list_text(&names)?),
        ..Default::default()
    };
    if !ValidatedBatchRename::build(context, rule.clone()).applicable {
        return Err("No conflict-free changes remain to rename".into());
    }
    Ok(rule)
}

fn modified_saved_preset(
    presets: &crate::rename_presets::Presets,
    selected: Option<&str>,
    rule: &RenameRule,
) -> bool {
    selected
        .and_then(|name| presets.get(name))
        .is_some_and(|preset| preset.rule != *rule)
}

fn status_hint(status: PlanStatus) -> Option<&'static str> {
    match status {
        PlanStatus::Ok | PlanStatus::Unchanged => None,
        PlanStatus::ExpansionLimit => Some("Replacement output exceeds 64 KiB"),
        PlanStatus::Invalid => Some("Name is not valid"),
        PlanStatus::FolderUnavailable => {
            Some("Folder level is unavailable or separator is invalid")
        }
        PlanStatus::DateUnavailable => {
            Some("The selected timestamp is missing or the UTC date format is invalid")
        }
        PlanStatus::Collision => Some("Name already exists or repeats another row"),
    }
}

pub(super) struct RenameLogWriter {
    queue: Option<std::sync::mpsc::Sender<RenameLog>>,
    results: std::sync::mpsc::Receiver<Result<PathBuf, String>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl RenameLogWriter {
    fn start(ctx: &egui::Context) -> Result<Self, String> {
        let (queue, jobs) = std::sync::mpsc::channel::<RenameLog>();
        let (sender, results) = std::sync::mpsc::channel();
        let wake = ctx.clone();
        let worker = std::thread::Builder::new()
            .name("rename-log".into())
            .spawn(move || {
                for log in jobs {
                    if sender.send(log.save()).is_err() {
                        break;
                    }
                    wake.request_repaint();
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            queue: Some(queue),
            results,
            worker: Some(worker),
        })
    }

    fn submit(&self, log: RenameLog) -> Result<(), String> {
        self.queue
            .as_ref()
            .expect("writer is live")
            .send(log)
            .map_err(|_| "Rename log worker stopped".to_string())
    }
}

impl Drop for RenameLogWriter {
    fn drop(&mut self) {
        // Closing the queue lets the worker finish accepted writes on normal exit.
        self.queue.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct RenameLog {
    path: PathBuf,
    pairs: Vec<(String, String)>,
    completed: std::time::SystemTime,
}

fn committed_rename_log(
    workspace: &crate::workspace::Workspace,
    directory: &std::path::Path,
    count: usize,
) -> Result<RenameLog, String> {
    let Some(crate::undo::Action::BatchRename { dir, pairs, .. }) = workspace.top_undo_action()
    else {
        return Err("The committed rename mapping is unavailable".into());
    };
    if dir != directory || pairs.len() != count || count == 0 {
        return Err("The committed rename mapping is unavailable".into());
    }

    Ok(RenameLog {
        path: dir.join("Rename log.json"),
        pairs: pairs.clone(),
        completed: std::time::SystemTime::now(),
    })
}

impl RenameLog {
    fn save(self) -> Result<PathBuf, String> {
        let Self {
            path,
            pairs,
            completed,
        } = self;
        #[derive(serde::Serialize)]
        struct Change<'a> {
            old_name: &'a str,
            new_name: &'a str,
        }

        let changes: Vec<_> = pairs
            .iter()
            .map(|(old_name, new_name)| Change { old_name, new_name })
            .collect();
        let log = serde_json::json!({
            "version": 1,
            "completed_at_utc": crate::listing_export::iso_8601_utc(completed),
            "changes": changes,
        });
        let mut bytes = serde_json::to_vec_pretty(&log).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        super::report_export::save_new(&path, &bytes, true).map_err(|error| error.to_string())
    }
}

fn renamed_toast(n: usize) -> String {
    format!("Renamed {n} item{}", if n == 1 { "" } else { "s" })
}

/// Whether a global Enter should submit: only when the caret is in one of
/// the rule's text fields (or nothing is focused). A focused checkbox or
/// case toggle consumes Enter itself, and applying in the same frame would
/// skip the preview of the rule it just changed.
fn enter_submits(focused: Option<egui::Id>, text_fields: &[egui::Id]) -> bool {
    focused.is_none_or(|id| text_fields.contains(&id))
}

fn clear_error_after_rule_change(
    error: &mut Option<String>,
    previous: &RenameRule,
    current: &RenameRule,
) {
    if previous != current {
        *error = None;
    }
}

fn refresh_existing_names(
    context: &mut BatchRenameContext,
    cached_generation: &mut u64,
    current_dir: &std::path::Path,
    current_generation: u64,
    existing: std::collections::HashSet<String>,
    dirs: std::collections::HashSet<String>,
) -> bool {
    if context.dir != current_dir || *cached_generation == current_generation {
        return false;
    }
    // Reclassify targets from the live listing: a file replaced by a folder
    // (or the reverse) must use that kind's naming rule, not the kind it had
    // when the sheet opened.
    context.dirs = context
        .targets
        .iter()
        .filter(|name| dirs.contains(*name))
        .cloned()
        .collect();
    context.existing = existing;
    *cached_generation = current_generation;
    true
}

pub struct ValidatedBatchRename {
    rule: RenameRule,
    plans: Vec<RenamePlan>,
    will_change: usize,
    applicable: bool,
    block_reason: Option<String>,
    regex_error: Option<String>,
}

impl ValidatedBatchRename {
    #[cfg(feature = "visual-qa")]
    pub fn metadata_snapshot(&self) -> serde_json::Value {
        serde_json::json!({"rule":self.rule,"applicable":self.applicable,"rule_error":self.regex_error,"block_reason":self.block_reason,"plans":self.plans.iter().map(|plan|serde_json::json!({"from":plan.from,"to":plan.to,"status":format!("{:?}",plan.status)})).collect::<Vec<_>>()})
    }

    #[cfg(feature = "visual-qa")]
    pub fn extension_case_preview(
        &self,
        mode: crate::rename::ExtensionCase,
        expected: &str,
    ) -> bool {
        self.rule.extension_case == mode
            && self.plans.len() == 1
            && self.plans[0].to == expected
            && self.regex_error.is_none()
    }
    #[cfg(feature = "visual-qa")]
    pub fn targets_preview(&self, expected: &[(&str, &str)]) -> bool {
        self.applicable
            && self.regex_error.is_none()
            && self.plans.len() == expected.len()
            && self
                .plans
                .iter()
                .zip(expected)
                .all(|(plan, (from, to))| plan.from == *from && plan.to == *to)
    }
    #[cfg(feature = "visual-qa")]
    pub fn options_preview(&self, ignore_case: bool, first_only: bool, expected: &str) -> bool {
        self.rule.ignore_case == ignore_case
            && self.rule.first_only == first_only
            && self.plans.len() == 1
            && self.plans[0].to == expected
            && self.regex_error.is_none()
    }
    #[cfg(feature = "visual-qa")]
    pub fn target_preview(&self, target: crate::rename::ReplaceTarget, expected: &str) -> bool {
        self.rule.replace_target == target
            && self.plans.len() == 1
            && self.plans[0].to == expected
            && self.regex_error.is_none()
    }

    #[cfg(feature = "visual-qa")]
    pub fn reset_preview(&self, expected: &str) -> bool {
        self.rule == RenameRule::default()
            && self.plans.len() == 1
            && self.plans[0].from == expected
            && self.plans[0].to == expected
            && !self.applicable
            && self.regex_error.is_none()
    }

    fn build(context: &BatchRenameContext, rule: RenameRule) -> Self {
        let regex_err = crate::rename::name_list_error(&rule, context.targets.len())
            .or_else(|| crate::rename::regex_error(&rule));
        let plans = context.plan(&context.existing, &rule);
        let changes: Vec<(String, String)> = plans
            .iter()
            .filter(|plan| plan.to != plan.from)
            .map(|plan| (plan.from.clone(), plan.to.clone()))
            .collect();
        let will_change = changes.len();
        // The regex error itself is shown under the Find field; the summary
        // only points there instead of repeating it.
        let (applicable, block_reason) = if regex_err.is_some() {
            (false, Some("Fix the rename rule to continue".to_string()))
        } else if let Some(error) = rule
            .batch_label
            .as_ref()
            .and_then(crate::rename::BatchLabel::error)
        {
            (false, Some(error.into()))
        } else if context.camera_counter_needs_metadata(&rule) {
            (
                false,
                Some("Read photo metadata to count by camera model".into()),
            )
        } else if plan_is_applicable(&plans) {
            (true, None)
        } else if plans
            .iter()
            .any(|plan| plan.status == PlanStatus::ExpansionLimit)
        {
            (
                false,
                Some("Reduce the replacement expansion (64 KiB per stage)".into()),
            )
        } else if plans
            .iter()
            .any(|plan| plan.status == PlanStatus::FolderUnavailable)
        {
            (
                false,
                Some("Fix the folder level or separator to continue".into()),
            )
        } else if plans
            .iter()
            .any(|plan| plan.status == PlanStatus::DateUnavailable)
        {
            (
                false,
                Some("Fix the date format or choose an available timestamp".into()),
            )
        } else if plans.iter().any(|plan| plan.status == PlanStatus::Invalid) {
            (false, Some("Fix the invalid names to continue".to_string()))
        } else if changes.is_empty() {
            (false, None)
        } else {
            match safe_rename_order_with(&changes, &context.existing, context.folding) {
                RenameOrder::Steps(steps) => (!steps.is_empty(), None),
                RenameOrder::Conflict(reason) => (false, Some(reason)),
            }
        };

        let error_kind = if rule.name_list.is_some() {
            "name list or rule"
        } else if rule.regex {
            "regex"
        } else {
            "find pattern"
        };
        Self {
            rule,
            plans,
            will_change,
            applicable,
            block_reason,
            regex_error: regex_err.map(|error| format!("Invalid {error_kind}: {error}")),
        }
    }

    fn rule_for_submit(&self, submit_requested: bool) -> Option<RenameRule> {
        (submit_requested && self.applicable).then(|| self.rule.clone())
    }

    /// The validation for `rule`, reusing `slot` while the rule is unchanged:
    /// planning compiles the regex and checks every target, too much to redo
    /// on every repaint of a large selection.
    fn cached<'a>(
        slot: &'a mut Option<Self>,
        context: &BatchRenameContext,
        rule: RenameRule,
    ) -> &'a Self {
        match slot {
            Some(validation) if validation.rule == rule => validation,
            slot => slot.insert(Self::build(context, rule)),
        }
    }
}

#[derive(Clone)]
struct RenameTargetDrag {
    dialog: u64,
    index: usize,
    name: String,
}

fn rename_drop_index(from: usize, over: usize, after: bool) -> usize {
    let boundary = over + usize::from(after);
    boundary - usize::from(from < boundary)
}

fn rename_drag_matches(drag: &RenameTargetDrag, dialog: u64, targets: &[String]) -> bool {
    drag.dialog == dialog && targets.get(drag.index) == Some(&drag.name)
}

fn scroll_rename_drag(
    ui: &egui::Ui,
    output: &egui::scroll_area::ScrollAreaOutput<()>,
    dialog: u64,
    targets: &[String],
) {
    let active = egui::DragAndDrop::payload::<RenameTargetDrag>(ui.ctx())
        .is_some_and(|drag| rename_drag_matches(&drag, dialog, targets));
    if !active {
        return;
    }
    let Some(pointer) = ui.input(|input| {
        input
            .pointer
            .primary_down()
            .then(|| input.pointer.interact_pos())
            .flatten()
    }) else {
        return;
    };
    let rect = output.inner_rect;
    if !rect.contains(pointer) {
        return;
    }
    let edge = 24.0_f32.min(rect.height() / 2.0);
    if edge <= 0.0 {
        return;
    }
    let direction = if pointer.y < rect.top() + edge {
        (pointer.y - rect.top() - edge) / edge
    } else if pointer.y > rect.bottom() - edge {
        (pointer.y - rect.bottom() + edge) / edge
    } else {
        return;
    };
    let mut state = output.state;
    let step = direction * 480.0 * ui.input(|input| input.stable_dt).min(0.05);
    let offset =
        (state.offset.y + step).clamp(0.0, (output.content_size.y - rect.height()).max(0.0));
    if offset != state.offset.y {
        state.offset.y = offset;
        state.store(ui.ctx(), output.id);
        ui.ctx().request_repaint();
    }
}

#[derive(Clone, Copy)]
enum BatchTargetOrder {
    NameAscending,
    NameDescending,
    ExtensionAscending,
    ExtensionDescending,
    OldestFirst,
    NewestFirst,
    OldestCreatedFirst,
    NewestCreatedFirst,
    OldestAccessedFirst,
    NewestAccessedFirst,
    OldestPhotoFirst,
    NewestPhotoFirst,
    CameraModelAscending,
    CameraModelDescending,
    SmallestFirst,
    LargestFirst,
    Reverse,
    Shuffle,
}

fn batch_extension(name: &str, dirs: &std::collections::HashSet<String>) -> Option<String> {
    if dirs.contains(name) {
        return None;
    }
    std::path::Path::new(name)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .filter(|extension| !extension.is_empty())
        .map(str::to_lowercase)
}

fn order_by_measurement<T: Ord>(
    targets: &mut [String],
    measured: &std::collections::HashMap<String, T>,
    descending: bool,
) {
    use std::cmp::Ordering;
    targets.sort_by(|a, b| match (measured.get(a), measured.get(b)) {
        (Some(a), Some(b)) if descending => b.cmp(a),
        (Some(a), Some(b)) => a.cmp(b),
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (None, None) => Ordering::Equal,
    });
}

fn order_batch_targets(
    context: &mut BatchRenameContext,
    validation: &mut Option<ValidatedBatchRename>,
    error: &mut Option<String>,
    order: BatchTargetOrder,
) {
    match order {
        BatchTargetOrder::NameAscending => context
            .targets
            .sort_by(|a, b| crate::natural_sort::compare(a, b)),
        BatchTargetOrder::NameDescending => context
            .targets
            .sort_by(|a, b| crate::natural_sort::compare(b, a)),
        BatchTargetOrder::ExtensionAscending => {
            let dirs = &context.dirs;
            context.targets.sort_by_cached_key(|name| {
                let extension = batch_extension(name, dirs);
                (extension.is_none(), extension)
            });
        }
        BatchTargetOrder::ExtensionDescending => {
            let dirs = &context.dirs;
            context.targets.sort_by_cached_key(|name| {
                let extension = batch_extension(name, dirs);
                (extension.is_none(), std::cmp::Reverse(extension))
            });
        }
        BatchTargetOrder::OldestFirst => {
            order_by_measurement(&mut context.targets, &context.modified, false);
        }
        BatchTargetOrder::NewestFirst => {
            order_by_measurement(&mut context.targets, &context.modified, true);
        }
        BatchTargetOrder::OldestCreatedFirst => {
            order_by_measurement(&mut context.targets, &context.created, false);
        }
        BatchTargetOrder::NewestCreatedFirst => {
            order_by_measurement(&mut context.targets, &context.created, true);
        }
        BatchTargetOrder::OldestAccessedFirst => {
            order_by_measurement(&mut context.targets, &context.accessed, false);
        }
        BatchTargetOrder::NewestAccessedFirst => {
            order_by_measurement(&mut context.targets, &context.accessed, true);
        }
        BatchTargetOrder::OldestPhotoFirst => {
            order_by_measurement(&mut context.targets, &context.photo_dates, false);
        }
        BatchTargetOrder::NewestPhotoFirst => {
            order_by_measurement(&mut context.targets, &context.photo_dates, true);
        }
        BatchTargetOrder::CameraModelAscending | BatchTargetOrder::CameraModelDescending => {
            let folded = context
                .camera_models
                .iter()
                .map(|(name, model)| (name.clone(), model.to_lowercase()))
                .collect();
            order_by_measurement(
                &mut context.targets,
                &folded,
                matches!(order, BatchTargetOrder::CameraModelDescending),
            );
        }
        BatchTargetOrder::SmallestFirst => {
            order_by_measurement(&mut context.targets, &context.sizes, false);
        }
        BatchTargetOrder::LargestFirst => {
            order_by_measurement(&mut context.targets, &context.sizes, true);
        }
        BatchTargetOrder::Reverse => context.targets.reverse(),
        BatchTargetOrder::Shuffle => {
            use rand::seq::SliceRandom;
            context.targets.shuffle(&mut rand::thread_rng());
        }
    }
    *validation = None;
    *error = None;
}

fn reorder_targets(
    context: &mut BatchRenameContext,
    validation: &mut Option<ValidatedBatchRename>,
    error: &mut Option<String>,
    from: usize,
    to: usize,
) -> bool {
    if from == to || from >= context.targets.len() || to >= context.targets.len() {
        return false;
    }
    let target = context.targets.remove(from);
    context.targets.insert(to, target);
    *validation = None;
    *error = None;
    true
}

fn batch_name_filter(query: &str) -> Result<impl Fn(&str, &str) -> bool + use<>, String> {
    let mask = query.strip_prefix(crate::name_filter::GLOB_PREFIX);
    if mask == Some("") {
        return Err("Enter a mask after glob:".into());
    }
    let glob = mask
        .map(|pattern| crate::name_filter::compile_extended_glob(pattern, false))
        .transpose()
        .map_err(|error| format!("Invalid filename mask: {error}"))?;
    let needle = query.to_lowercase();
    Ok(move |name: &str, folded: &str| {
        glob.as_ref()
            .map_or_else(|| folded.contains(&needle), |glob| glob.is_match(name))
    })
}

fn batch_add_candidates<'a>(
    entries: &'a [crate::panel::FileEntry],
    targets: &[String],
    query: &str,
) -> Result<Vec<&'a crate::panel::FileEntry>, String> {
    let matches = batch_name_filter(query)?;
    let included: std::collections::HashSet<_> = targets.iter().map(String::as_str).collect();
    Ok(entries
        .iter()
        .filter(|entry| {
            !included.contains(entry.name.as_str())
                && entry.path.file_name().and_then(std::ffi::OsStr::to_str)
                    == Some(entry.name.as_str())
                && matches(&entry.name, &entry.name_lower)
        })
        .collect())
}

fn append_batch_targets(
    context: &mut BatchRenameContext,
    panel: &PanelState,
    names: &[&str],
) -> usize {
    if names.is_empty() || panel.current_path != context.dir || !panel.can_save_selection() {
        return 0;
    }
    let mut requested: std::collections::HashSet<_> = names.iter().copied().collect();
    for name in &context.targets {
        requested.remove(name.as_str());
    }
    let snapshot = panel.size_snapshot();
    let mut added = 0;
    for entry in panel.entries() {
        if entry.path.file_name().and_then(std::ffi::OsStr::to_str) != Some(entry.name.as_str())
            || !requested.remove(entry.name.as_str())
        {
            continue;
        }
        if entry.is_dir {
            context.dirs.insert(entry.name.clone());
        }
        if let Some(time) = entry.modified {
            context.modified.insert(entry.name.clone(), time);
        }
        if let Some(time) = entry.created {
            context.created.insert(entry.name.clone(), time);
        }
        if let Some(time) = entry.accessed {
            context.accessed.insert(entry.name.clone(), time);
        }
        let size = if entry.is_dir {
            snapshot.size_of(&entry.path)
        } else {
            Some(entry.size)
        };
        if let Some(size) = size {
            context.sizes.insert(entry.name.clone(), size);
        }
        context.existing.insert(entry.name.clone());
        context.targets.push(entry.name.clone());
        added += 1;
        if requested.is_empty() {
            break;
        }
    }
    added
}

fn exclude_matching_targets(
    context: &mut BatchRenameContext,
    name_list: Option<&str>,
    matching: &[bool],
) -> Result<Option<String>, String> {
    let remaining_names = if let Some(text) = name_list {
        let rows = crate::rename::parse_name_list(text)?;
        if rows.len() != context.targets.len() {
            return Err("Match the name list to the current batch before excluding items".into());
        }
        let remaining: Vec<_> = rows
            .iter()
            .zip(matching)
            .filter(|(_, remove)| !**remove)
            .map(|(name, _)| (*name).to_owned())
            .collect();
        if remaining.is_empty() {
            Some(String::new())
        } else {
            Some(crate::rename::name_list_text(&remaining)?)
        }
    } else {
        None
    };
    let mut flags = matching.iter();
    context.targets.retain(|name| {
        if flags.next() != Some(&true) {
            return true;
        }
        context.dirs.remove(name);
        context.modified.remove(name);
        context.created.remove(name);
        context.accessed.remove(name);
        context.photo_dates.remove(name);
        context.camera_models.remove(name);
        context.photo_bindings.remove(name);
        context.sizes.remove(name);
        false
    });
    Ok(remaining_names)
}

fn apply_batch_exclusion(state: &mut BatchRenameState, matching: &[bool]) -> Result<(), String> {
    let names = state.name_list_on.then_some(state.name_list_text.as_str());
    if let Some(text) = exclude_matching_targets(&mut state.context, names, matching)? {
        state.name_list_text = text;
    }
    if state
        .preview_name_edit
        .as_ref()
        .is_some_and(|(name, _)| !state.context.targets.contains(name))
    {
        state.preview_name_edit = None;
    }
    state.validation = None;
    state.error = None;
    Ok(())
}

fn show_photo_date_controls(
    ui: &mut egui::Ui,
    state: &mut BatchRenameState,
    workload: &crate::workload::WorkloadHandle,
    panel: Option<&PanelState>,
) -> bool {
    let (mut interaction, changed) =
        state
            .photo_date_load
            .controls(ui, workload, &mut state.context, panel, state.scroll_nonce);
    if changed {
        state.validation = None;
    }
    if let Some(matching) = state.photo_date_load.missing_targets(&state.context) {
        let count = matching.iter().filter(|missing| **missing).count();
        if count > 0 {
            let button = ui
                .add_enabled(
                    count < matching.len(),
                    egui::Button::new(format!("Exclude items without photo dates ({count})")),
                )
                .on_disabled_hover_text("No items with photo dates would remain.")
                .on_hover_text(
                    "Exclude rows without a readable photo date. Their files stay on disk.",
                );
            interaction |= button.has_focus() || button.lost_focus() || button.clicked();
            if button.clicked() {
                match apply_batch_exclusion(state, &matching) {
                    Ok(()) => {
                        state.photo_date_load.notice =
                            Some(format!("Excluded {count} items without photo dates"))
                    }
                    Err(error) => state.error = Some(error),
                }
            }
        }
    }
    interaction
}

fn exclude_target(
    context: &mut BatchRenameContext,
    name_list: Option<&mut String>,
    validation: &mut Option<ValidatedBatchRename>,
    error: &mut Option<String>,
    index: usize,
) -> bool {
    if index >= context.targets.len() {
        return false;
    }
    // A positional name list is assigned to rows in order: dropping a row
    // without dropping its name would reassign every later name to a
    // different file.
    if let Some(text) = name_list {
        match crate::rename::parse_name_list(text) {
            Ok(rows) if rows.len() == context.targets.len() => {
                let remaining: Vec<String> = rows
                    .iter()
                    .enumerate()
                    .filter(|(row, _)| *row != index)
                    .map(|(_, name)| (*name).to_owned())
                    .collect();
                if remaining.is_empty() {
                    text.clear();
                } else {
                    match crate::rename::name_list_text(&remaining) {
                        Ok(updated) => *text = updated,
                        Err(message) => {
                            *error = Some(message);
                            return false;
                        }
                    }
                }
            }
            Ok(_) => {
                *error =
                    Some("Match the name list to the current batch before excluding items".into());
                return false;
            }
            Err(message) => {
                *error = Some(message);
                return false;
            }
        }
    }
    let name = context.targets.remove(index);
    context.dirs.remove(&name);
    context.modified.remove(&name);
    context.created.remove(&name);
    context.accessed.remove(&name);
    context.photo_dates.remove(&name);
    context.camera_models.remove(&name);
    context.photo_bindings.remove(&name);
    context.sizes.remove(&name);
    // This sibling stays on disk: retain it in existing to detect collisions
    // with a target that previously could have relied on its vacated name.
    *validation = None;
    *error = None;
    true
}

impl App {
    pub(crate) fn open_batch_rename(&mut self, ctx: &egui::Context) {
        let Some(context) = self.ws.batch_rename_context() else {
            return;
        };
        let listing_generation = self.ws.active_panel_ref().entries_gen();
        let scroll_nonce = self.issue_transient_nonce();
        self.ui.modals.batch_rename = Some(BatchRenameState {
            name_list_import: NameListImport::default(),
            name_list_on: false,
            name_list_text: String::new(),
            confirm_preset_discard: false,
            parent_on: false,
            parent_depth: 1,
            parent_separator: "_".into(),
            parent_suffix: false,
            date_on: false,
            date_format: crate::rename::DateStamp::default().format,
            date_source: crate::rename::DateSource::Modified,
            photo_date_load: Default::default(),
            date_position: crate::rename::DatePosition::Prefix,
            context,
            listing_generation,
            remove_prefix: String::new(),
            remove_suffix: String::new(),
            find: String::new(),
            replace: String::new(),
            extra_replacements: Vec::new(),
            regex_mode: false,
            ignore_case: false,
            first_only: false,
            literal_replacement: false,
            trim_spaces: false,
            invalid_chars_on: false,
            invalid_chars_text: "_".into(),
            collapse_repeats: false,
            normalization: crate::rename::NameNormalization::Keep,
            character_target: crate::rename::CharacterTarget::Stem,
            insert_text_on: false,
            insert_text: String::new(),
            insert_offset: 0,
            insert_from_end: false,
            insert_overwrite: false,
            range_action: crate::rename::RangeAction::Remove,
            remove_range_on: false,
            remove_offset: 0,
            remove_count: 1,
            remove_from_end: false,
            stem_limit_on: false,
            stem_limit: 32,
            replace_target: crate::rename::ReplaceTarget::WholeName,
            prefix: String::new(),
            suffix: String::new(),
            case: crate::rename::CaseMode::Keep,
            extension_case: crate::rename::ExtensionCase::Keep,
            save_rename_log: false,
            batch_label_on: false,
            batch_label_suffix: false,
            batch_label_value: String::new(),
            numbering_on: false,
            number_by_camera: false,
            number_format: crate::rename::NumberFormat::Decimal,
            number_position: crate::rename::NumberPosition::default(),
            num_start: 1,
            num_step: 1,
            num_pad: 2,
            preset_name: String::new(),
            preset_selected: None,
            preset_status: None,
            error: None,
            preview_name_edit: None,
            add_target_query: String::new(),
            exclude_target_query: String::new(),
            scroll_nonce,
            validation: None,
        });
        if let (Some(state), Some(preset)) = (
            self.ui.modals.batch_rename.as_mut(),
            self.rename_presets.launch_preset(),
        ) {
            state.load_launch_preset(preset);
        }
        Self::mark_modal_opened(ctx, UiModal::BatchRename);
    }

    pub(crate) fn show_batch_rename_dialog(&mut self, ctx: &egui::Context) {
        let finished: Vec<_> = self
            .rename_log_writer
            .iter()
            .flat_map(|writer| writer.results.try_iter())
            .collect();
        for result in finished {
            match result {
                Ok(path) => self.toast(
                    ctx,
                    crate::toasts::ToastKind::Success,
                    format!("Saved {}", path.display()),
                    false,
                ),
                Err(error) => self.toast(
                    ctx,
                    crate::toasts::ToastKind::Error,
                    format!("Could not save rename log: {error}"),
                    false,
                ),
            }
        }

        let escape_requested = self.take_escape_request(crate::accessibility::EscapeRoute::Modal(
            crate::accessibility::ModalSurface::BatchRename,
        ));
        let listing_update = self.ui.modals.batch_rename.as_ref().map(|state| {
            let panel = match state.context.panel {
                crate::workspace::ActivePanel::Left => &self.ws.left,
                crate::workspace::ActivePanel::Right => &self.ws.right,
            };
            let entries = panel.entries();
            (
                panel.current_path.clone(),
                panel.entries_gen(),
                entries
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect::<std::collections::HashSet<_>>(),
                entries
                    .iter()
                    .filter(|entry| entry.is_dir)
                    .map(|entry| entry.name.clone())
                    .collect::<std::collections::HashSet<_>>(),
            )
        });
        let source_panel =
            self.ui
                .modals
                .batch_rename
                .as_ref()
                .map(|state| match state.context.panel {
                    ActivePanel::Left => &self.ws.left,
                    ActivePanel::Right => &self.ws.right,
                });
        let workload = &self.workload;
        let Some(state) = &mut self.ui.modals.batch_rename else {
            return;
        };
        if let Some((current_dir, current_generation, existing, dirs)) = listing_update
            && refresh_existing_names(
                &mut state.context,
                &mut state.listing_generation,
                &current_dir,
                current_generation,
                existing,
                dirs,
            )
        {
            state.validation = None;
        }
        if state.photo_date_load.poll(&mut state.context) {
            state.validation = None;
        }
        let t = self.colors;

        let target_count = state.context.targets.len();
        let rule_before_controls = state.preview_rule();

        let mut commit: Option<(RenameRule, BatchRenameContext, bool)> = None;
        let mut cancel = false;
        let mut discard_confirmed = false;
        let mut move_target = None;
        let mut remove_target = None;
        let mut preview_change = None;
        let mut edit_target = None;
        let mut copy_format = None;
        let mut clipboard_payload = None;
        let mut presets_changed = false;
        let presets = &mut self.rename_presets;
        let preset_name_id = egui::Id::new("batch-rename-preset-name");
        let editing_preset_name = ctx.memory(|memory| memory.has_focus(preset_name_id));
        let mut preset_interaction = false;

        let dialog_response = super::sheet_window("Batch rename", t, 16)
            .default_height((ctx.input(|input| input.viewport_rect().height()) - 96.0).max(160.0))
            .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("batch-rename-sheet")
                .max_height((ctx.input(|input| input.viewport_rect().height()) - 64.0).max(100.0))
                .show(ui, |ui| {
                    ui.set_width(560.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "Batch rename {target_count} item{}",
                            if target_count == 1 { "" } else { "s" }
                        ))
                        .size(13.0)
                        .strong()
                        .color(t.text_primary),
                    );
                    ui.label(
                        egui::RichText::new(state.context.dir.display().to_string())
                            .size(10.0)
                            .color(t.text_muted),
                    );
                    ui.add_space(10.0);

                    ui.horizontal_wrapped(|ui| {
                        let mut chosen = None;
                        let combo = egui::ComboBox::from_id_salt("batch-rename-presets")
                            .width(180.0)
                            .truncate()
                            .selected_text(
                                state.preset_selected.as_deref().unwrap_or("Load preset"),
                            )
                            .show_ui(ui, |ui| {
                                for preset in presets.items() {
                                    let response = ui.selectable_label(
                                        state.preset_selected.as_deref()
                                            == Some(preset.name.as_str()),
                                        &preset.name,
                                    );
                                    #[cfg(feature = "visual-qa")]
                                    ui.ctx().data_mut(|data| {
                                        data.insert_temp(
                                            egui::Id::new((
                                                "rename-preset-row",
                                                preset.name.as_str(),
                                            )),
                                            response.rect,
                                        )
                                    });
                                    if response.clicked() {
                                        chosen = Some(preset.clone());
                                    }
                                }
                            });
                        preset_interaction |= combo.response.has_focus()
                            || combo.response.lost_focus()
                            || combo.inner.is_some();
                        #[cfg(not(feature = "visual-qa"))]
                        let _ = combo;
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(
                                egui::Id::new("rename-preset-combo"),
                                combo.response.rect,
                            )
                        });
                        if let Some(preset) = chosen {
                            preset_interaction = true;
                            state.load_rule(&preset.rule);
                            state.preset_name = preset.name.clone();
                            state.preset_selected = Some(preset.name);
                            state.preset_status = Some(Ok(
                                "Preset loaded; review the preview before applying".into(),
                            ));
                        }
                        if ui
                            .add_enabled(
                                state.preset_selected.is_some(),
                                egui::Button::new("Update selected"),
                            )
                            .on_hover_text(
                                "Replace the selected preset's rule; its name stays the same",
                            )
                            .clicked()
                        {
                            preset_interaction = true;
                            let result = presets
                                .update(state.preset_selected.as_deref().unwrap(), state.rule());
                            presets_changed |= result.is_ok();
                            state.preset_status = Some(result.map(|()| "Preset updated".into()));
                        }
                        if ui
                            .add_enabled(
                                state.preset_selected.is_some(),
                                egui::Button::new("Delete preset"),
                            )
                            .clicked()
                        {
                            preset_interaction = true;
                            presets_changed |=
                                presets.remove(state.preset_selected.as_deref().unwrap());
                            state.preset_selected = None;
                            state.preset_status = Some(Ok("Preset removed".into()));
                        }
                        let reset = ui.button("Reset rule")
                            .on_hover_text("Start a new rename rule; keep saved presets");
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("rename-reset-rule"), reset.rect));
                        preset_interaction |= reset.has_focus() || reset.lost_focus();
                        if reset.clicked() { state.reset_rule(); preset_interaction = true; }
                    });
                    ui.horizontal(|ui| {
                        let field = ui.add(
                            egui::TextEdit::singleline(&mut state.preset_name)
                                .id(preset_name_id)
                                .char_limit(64)
                                .hint_text("New preset name")
                                .desired_width(210.0),
                        );
                        preset_interaction |= (field.has_focus() || field.lost_focus())
                            && ui.input(|input| input.key_pressed(egui::Key::Enter));
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(egui::Id::new("rename-preset-name"), field.rect)
                        });
                        field.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::TextEdit,
                                field.enabled(),
                                "New rename preset name",
                            )
                        });
                        if ui.button("Save new preset").clicked() {
                            preset_interaction = true;
                            let result = presets.add(&state.preset_name, state.rule());
                            if let Ok(name) = &result {
                                state.preset_selected = Some(name.clone());
                            }
                            presets_changed |= result.is_ok();
                            state.preset_status = Some(result.map(|_| "Preset saved".into()));
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        for (duplicate, label, hint) in [
                            (false, "Rename selected", "Use the name above; preserve the saved rule and current editor changes"),
                            (true, "Duplicate saved", "Copy the selected saved rule under the name above; unsaved editor changes are not copied"),
                        ] {
                            let response = ui.add_enabled(state.preset_selected.is_some(), egui::Button::new(label)).on_hover_text(hint);
                            preset_interaction |= response.has_focus() || response.lost_focus() || response.clicked();
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(if duplicate { "rename-preset-duplicate" } else { "rename-preset-rename" }), response.rect));
                            if response.clicked() {
                                let source = state.preset_selected.as_deref().unwrap();
                                let result = if duplicate { presets.duplicate(source, &state.preset_name) } else { presets.rename(source, &state.preset_name) };
                                if let Ok(name) = &result {
                                    // Keep selection on the source for duplication: the editor may
                                    // contain unsaved changes belonging to that source.
                                    if !duplicate { state.preset_selected = Some(name.clone()); }
                                    state.preset_name = name.clone();
                                    presets_changed = true;
                                }
                                state.preset_status = Some(result.map(|_| if duplicate { "Saved rule duplicated; current editor retained".into() } else { "Preset renamed; current editor retained".into() }));
                            }
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("At launch: {}", presets.launch_preset().map(|preset| preset.name.as_str()).unwrap_or("Empty rule")));
                        let set = ui.add_enabled(state.preset_selected.is_some(), egui::Button::new("Use selected at launch"));
                        let clear = ui.add_enabled(presets.launch_preset().is_some(), egui::Button::new("Start empty"));
                        preset_interaction |= set.has_focus() || set.lost_focus() || set.clicked() || clear.has_focus() || clear.lost_focus() || clear.clicked();
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(egui::Id::new("rename-preset-launch"), set.rect);
                            data.insert_temp(egui::Id::new("rename-preset-launch-clear"), clear.rect);
                        });
                        if set.clicked() || clear.clicked() {
                            let result = presets.set_launch(if clear.clicked() { None } else { state.preset_selected.as_deref() });
                            presets_changed |= result.is_ok();
                            state.preset_status = Some(result.map(|()| "Launch preference saved; current editor retained".into()));
                        }
                    });
                    if state.confirm_preset_discard {
                        if modified_saved_preset(presets, state.preset_selected.as_deref(), &state.rule()) {
                            ui.colored_label(t.accent_warning, "The selected saved rule has unsaved changes.");
                            ui.horizontal_wrapped(|ui| {
                                let keep = ui.button("Keep editing");
                                let discard = ui.button("Discard edits and close");
                                #[cfg(feature="visual-qa")]
                                ui.ctx().data_mut(|data| { data.insert_temp(egui::Id::new("rename-preset-keep"),keep.rect); data.insert_temp(egui::Id::new("rename-preset-discard"),discard.rect); });
                                if keep.clicked() { state.confirm_preset_discard = false; }
                                if discard.clicked() { discard_confirmed = true; cancel = true; }
                            });
                            ui.small("Use Update selected to save the edited rule before closing.");
                            preset_interaction = true;
                        } else { state.confirm_preset_discard = false; }
                    }
                    let (order_changed, order_interaction) = preset_order_controls(ui, presets, state.preset_selected.as_deref());
                    preset_interaction |= order_interaction;
                    if order_changed {
                        presets_changed = true;
                        state.preset_status = Some(Ok("Preset order saved; current editor retained".into()));
                    }
                    if let Some(status) = &state.preset_status {
                        match status {
                            Ok(message) => {
                                ui.small(message);
                            }
                            Err(error) => {
                                ui.colored_label(t.accent_red, error);
                            }
                        }
                    }
                    ui.separator();

                    // ── Rule fields ─────────────────────────────────────────
                    let field = |ui: &mut egui::Ui, label: &str, buf: &mut String, hint: &str| {
                        let label =
                            ui.label(egui::RichText::new(label).size(11.0).color(t.text_muted));
                        let edit = egui::TextEdit::singleline(buf)
                            .desired_width(180.0)
                            .min_size(egui::vec2(180.0, 0.0))
                            .hint_text(hint)
                            .margin(egui::vec2(6.0, 4.0));
                        ui.add(edit).labelled_by(label.id)
                    };

                    ui.horizontal_wrapped(|ui| {
                        let enabled=ui.checkbox(&mut state.name_list_on,"Use name list").on_hover_text("One complete filename per row, assigned in the current batch order before the other transforms. Saved in presets. Reordering changes assignments; excluding requires updating the count.");
                        preset_interaction |= enabled.has_focus() || enabled.lost_focus() || enabled.changed();
                        let original=ui.button("Start from original names");
                        #[cfg(feature="visual-qa")]
                        ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("rename-original-list"),original.rect));
                        preset_interaction |= original.has_focus() || original.lost_focus() || original.clicked();
                        if original.clicked() {
                            match crate::rename::name_list_text(&state.context.targets) {
                                Ok(text)=>{state.name_list_on=true;state.name_list_text=text;state.error=None;},
                                Err(error)=>state.error=Some(error),
                            }
                        }
                        let preview=ui.button("Edit preview names").on_hover_text("Turn the current valid proposed names into an editable list and reset other transforms to avoid applying them twice. No files are renamed.");
                        #[cfg(feature="visual-qa")]
                        ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("rename-preview-list"),preview.rect));
                        preset_interaction |= preview.has_focus() || preview.lost_focus() || preview.clicked();
                        if preview.clicked() {
                            match preview_name_list(&state.context,&state.preview_rule()) {
                                Ok(rule)=>{state.load_rule(&rule);state.error=None;state.preset_status=Some(Ok("Editing preview names; other transforms reset".into()));},
                                Err(error)=>state.error=Some(error),
                            }
                        }
                        let uuid = ui.button("Generate UUID names")
                            .on_hover_text("Generate one UUID per file, keep original extensions, and replace the current rule with an editable list.");
                        preset_interaction |= uuid.has_focus() || uuid.lost_focus() || uuid.clicked();
                        if uuid.clicked() {
                            match generate_uuid_names(&state.context) {
                                Ok(rule) => {
                                    state.load_rule(&rule);
                                    state.error = None;
                                    state.preset_status = Some(Ok("UUID names are ready for review".into()));
                                }
                                Err(error) => state.error = Some(error),
                            }
                        }
                    });
                    let (interaction, imported) = state.name_list_import.controls(ui, workload, &state.context, state.scroll_nonce);
                    preset_interaction |= interaction;
                    if let Some(text) = imported {
                        state.name_list_on = true;
                        state.name_list_text = text;
                        state.error = None;
                        state.preset_status = Some(Ok("File names loaded; review the preview before renaming".into()));
                    }
                    if state.name_list_on {
                        ui.small(format!("Exactly {} rows in the current file order · other transforms apply afterward",state.context.targets.len()));
                        let list=name_list_editor(ui,&mut state.name_list_text);
                        preset_interaction |= list.has_focus() || list.lost_focus() || list.changed();
                    }
                    let mut text_fields = egui::Grid::new("batch_rename_fields")
                        .num_columns(4)
                        .spacing([10.0, 8.0])
                        .show(ui, |ui| {
                            let find_hint = if state.regex_mode {
                                "regex pattern"
                            } else {
                                "text or empty"
                            };
                            let first = field(ui, "Find", &mut state.find, find_hint);
                            if Self::take_modal_opened(ui.ctx(), UiModal::BatchRename) {
                                first.request_focus();
                            }
                            let replace_hint = if state.regex_mode { "$1 groups ok" } else { "" };
                            let replace = field(ui, "Replace", &mut state.replace, replace_hint);
                            ui.end_row();

                            let prefix = field(ui, "Prefix", &mut state.prefix, "before name");
                            #[cfg(feature="visual-qa")]
                            ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("rename-prefix"),prefix.rect));
                            let suffix = field(ui, "Suffix", &mut state.suffix, "after name");
                            ui.end_row();
                            let remove_prefix = field(ui, "Remove prefix", &mut state.remove_prefix, "exact original start");
                            let remove_suffix = field(ui, "Remove suffix", &mut state.remove_suffix, "exact original end");
                            ui.end_row();
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("rename-remove-prefix"), remove_prefix.rect));
                            [first.id, replace.id, prefix.id, suffix.id, remove_prefix.id, remove_suffix.id]
                        })
                        .inner.to_vec();

                    ui.horizontal_wrapped(|ui| {
                        let enabled = ui.checkbox(&mut state.batch_label_on, "Batch label")
                            .on_hover_text("Save the placement in a preset and enter a fresh label for each batch.");
                        preset_interaction |= enabled.changed();
                        if state.batch_label_on {
                            let prefix = ui.selectable_value(&mut state.batch_label_suffix, false, "Prefix");
                            let suffix = ui.selectable_value(&mut state.batch_label_suffix, true, "Suffix");
                            preset_interaction |= prefix.changed() || suffix.changed();
                            let input = ui.add(egui::TextEdit::singleline(&mut state.batch_label_value)
                                .hint_text("Project or shoot name")
                                .desired_width(160.0))
                                .labelled_by(enabled.id);
                            text_fields.push(input.id);
                        }
                    });

                    let add = ui.add_enabled(state.extra_replacements.len() < crate::rename::MAX_EXTRA_REPLACEMENTS, egui::Button::new("Add replacement").small())
                        .on_hover_text("Run another Find/Replace after the previous pair, before case/numbering. All pairs share the matching options and target below; at most 16 additional pairs.");
                    #[cfg(feature = "visual-qa")]
                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("rename-add-replacement"), add.rect));
                    let added = add.clicked();
                    if added { state.extra_replacements.push(crate::rename::ReplacementPair::default()); preset_interaction = true; }
                    let pair_count = state.extra_replacements.len();
                    let mut remove = None;
                    let mut move_pair = None;
                    for (index, pair) in state.extra_replacements.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            let label = ui.small(format!("Then {}", index + 1));
                            let find = ui.add(egui::TextEdit::singleline(&mut pair.find).id(egui::Id::new(("rename-extra-find", index))).desired_width(140.0).hint_text("Find (required)")).labelled_by(label.id);
                            let arrow = ui.label("to");
                            let replace = ui.add(egui::TextEdit::singleline(&mut pair.replace).id(egui::Id::new(("rename-extra-replace", index))).desired_width(140.0).hint_text("Replace")).labelled_by(arrow.id);
                            text_fields.extend([find.id, replace.id]);
                            if added && index + 1 == pair_count { find.request_focus(); }
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| { data.insert_temp(egui::Id::new(("rename-extra-find", index)), find.rect); data.insert_temp(egui::Id::new(("rename-extra-replace", index)), replace.rect); });
                            let up = ui.add_enabled(index > 0, egui::Button::new("Up").small()).on_hover_text("Run this replacement before the previous pair");
                            let down = ui.add_enabled(index + 1 < pair_count, egui::Button::new("Down").small()).on_hover_text("Run this replacement after the next pair");
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| { data.insert_temp(egui::Id::new(("rename-extra-up", index)), up.rect); data.insert_temp(egui::Id::new(("rename-extra-down", index)), down.rect); });
                            if up.clicked() { move_pair = Some((index, index - 1)); preset_interaction = true; }
                            if down.clicked() { move_pair = Some((index, index + 1)); preset_interaction = true; }
                            let delete = ui.small_button("Remove");
                            if delete.clicked() { remove = Some(index); preset_interaction = true; }
                        });
                    }
                    if let Some(index) = remove { state.extra_replacements.remove(index); }
                    else if let Some((from, to)) = move_pair { state.extra_replacements.swap(from, to); }
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        let regex = ui.checkbox(&mut state.regex_mode, "Find is a regex");
                        let case = ui.checkbox(&mut state.ignore_case, "Ignore case");
                        let first = ui.checkbox(&mut state.first_only, "First match only");
                        let literal = literal_replacement_control(ui, state.regex_mode, &mut state.literal_replacement);
                        preset_interaction |= regex.changed() || case.changed() || first.changed() || literal.changed();
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(egui::Id::new("rename-ignore-case"), case.rect);
                            data.insert_temp(egui::Id::new("rename-first-only"), first.rect);
                        });
                    });
                    // Report a bad pattern next to the field it came from. The regex
                    // does not depend on the case/numbering controls below, so this
                    // validation already holds this frame's error.
                    let rule = state.preview_rule();
                    let regex_error =
                        ValidatedBatchRename::cached(&mut state.validation, &state.context, rule)
                            .regex_error
                            .clone();
                    if let Some(error) = regex_error {
                        ui.label(egui::RichText::new(error).size(11.0).color(t.accent_red));
                    }

                    ui.add_space(8.0);

                    ui.horizontal_wrapped(|ui| {
                        use crate::rename::ReplaceTarget;
                        ui.label("Apply find/replace to");
                        let combo = egui::ComboBox::from_id_salt("rename-replace-target")
                            .selected_text(state.replace_target.label())
                            .show_ui(ui, |ui| {
                                for target in [ReplaceTarget::WholeName, ReplaceTarget::Stem, ReplaceTarget::Extension] {
                                    let response = ui.selectable_value(&mut state.replace_target, target, target.label());
                                    #[cfg(feature = "visual-qa")]
                                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("rename-replace-target-option", target.label())), response.rect));
                                    if response.clicked() { preset_interaction = true; }
                                }
                            });
                        preset_interaction |= combo.response.has_focus() || combo.response.lost_focus() || combo.inner.is_some();
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("rename-replace-target-combo"), combo.response.rect));
                    });
                    ui.small(match state.replace_target {
                        crate::rename::ReplaceTarget::WholeName => "Find/replace can change the extension. Stem edits and extension case apply afterward.",
                        crate::rename::ReplaceTarget::Stem => "Find/replace preserves the original extension before optional extension case. Folder names are whole stems.",
                        crate::rename::ReplaceTarget::Extension => "The extension excludes its dot; folders skip find/replace. Case and stem edits apply afterward.",
                    });
                    ui.add_space(8.0);

                    ui.horizontal_wrapped(|ui| {
                        use crate::rename::CharacterTarget;
                        ui.label("Character edits").on_hover_text("Scope of range edits and Insert text; independent of find/replace. Extension excludes its dot and skips folders.");
                        for target in [CharacterTarget::Stem, CharacterTarget::Extension, CharacterTarget::WholeName] {
                            let response = ui.selectable_value(&mut state.character_target, target, target.label());
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("rename-character-target", target.label())), response.rect));
                            preset_interaction |= response.has_focus() || response.clicked();
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        let enabled = ui.checkbox(&mut state.remove_range_on, "Range")
                            .on_hover_text("Remove a range of whole Unicode graphemes, or keep only that range; applies to the chosen character-edit scope before insertion, case and decoration");
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("rename-remove-range"), enabled.rect));
                        preset_interaction |= enabled.has_focus() || enabled.clicked();
                        ui.add_enabled_ui(state.remove_range_on, |ui| {
                            for action in [crate::rename::RangeAction::Remove, crate::rename::RangeAction::Keep] {
                                let response = ui.selectable_value(&mut state.range_action, action, action.label());
                                #[cfg(feature = "visual-qa")]
                                ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("rename-range-action", action.label())), response.rect));
                                preset_interaction |= response.has_focus() || response.clicked();
                            }
                            ui.label("skip");
                            ui.add(egui::DragValue::new(&mut state.remove_offset).range(0..=255));
                            ui.label("count");
                            ui.add(egui::DragValue::new(&mut state.remove_count).range(1..=255));
                            let edge = ui.checkbox(&mut state.remove_from_end, "from end").on_hover_text("Skip from the end of the chosen component, then count backwards; shorter names clamp and an out-of-range selection is empty");
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("rename-remove-range-end"), edge.rect));
                            preset_interaction |= edge.has_focus() || edge.clicked();
                        });
                    });
                    ui.horizontal_wrapped(|ui| {
                        let enabled = ui.checkbox(&mut state.insert_text_on, "Insert text")
                            .on_hover_text("Insert into the chosen character-edit scope after range removal, before case and decoration");
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("rename-insert-enabled"), enabled.rect));
                        preset_interaction |= enabled.has_focus() || enabled.clicked();
                        ui.add_enabled_ui(state.insert_text_on, |ui| {
                            let edit = ui.add(egui::TextEdit::singleline(&mut state.insert_text).desired_width(110.0).hint_text("literal text"));
                            text_fields.push(edit.id);
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("rename-insert-text"), edit.rect));
                            ui.label("at");
                            ui.add(egui::DragValue::new(&mut state.insert_offset).range(0..=255));
                            let edge = ui.checkbox(&mut state.insert_from_end, "from end");
                            let overwrite = ui.checkbox(&mut state.insert_overwrite, "Overwrite").on_hover_text("Replace following whole graphemes equal to the inserted text length; reaching the end appends the rest");
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| { data.insert_temp(egui::Id::new("rename-insert-end"), edge.rect); data.insert_temp(egui::Id::new("rename-insert-overwrite"), overwrite.rect); });
                            preset_interaction |= edge.has_focus() || edge.clicked() || overwrite.has_focus() || overwrite.clicked();
                        });
                    });
                    ui.horizontal_wrapped(|ui| {
                    let (sanitize,replacement) = invalid_character_controls(ui,&mut state.invalid_chars_on,&mut state.invalid_chars_text);
                    preset_interaction |= sanitize.has_focus() || sanitize.lost_focus() || sanitize.clicked() || replacement.has_focus() || replacement.lost_focus() || replacement.changed();
                    let trim = ui.checkbox(&mut state.trim_spaces, "Trim spaces")
                        .on_hover_text("Remove whitespace at the beginning and end of the final name");
                    preset_interaction |= trim.has_focus() || trim.lost_focus() || trim.clicked();
                    #[cfg(feature = "visual-qa")]
                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("rename-trim-spaces"), trim.rect));

                    let collapse = ui.checkbox(&mut state.collapse_repeats, "Collapse repeats")
                        .on_hover_text("Reduce identical consecutive punctuation, whitespace or symbols to one; keep letters and digits");
                    preset_interaction |= collapse.has_focus() || collapse.lost_focus() || collapse.clicked();
                    #[cfg(feature = "visual-qa")]
                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("rename-collapse-repeats"), collapse.rect));

                    });
                    ui.horizontal_wrapped(|ui| {
                        use crate::rename::NameNormalization;
                        ui.label("Unicode").on_hover_text("Normalize the complete final name after all other transforms. Some filesystems enforce their own form.");
                        for mode in [NameNormalization::Keep, NameNormalization::Nfc, NameNormalization::Nfd, NameNormalization::Nfkc, NameNormalization::Nfkd] {
                            let response = ui.selectable_value(&mut state.normalization, mode, mode.label())
                                .on_hover_text("NFC/NFD preserve canonical meaning; NFKC/NFKD also replace compatibility characters (for example ① becomes 1)");
                            preset_interaction |= response.has_focus() || response.lost_focus() || response.clicked();
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("rename-normalization", mode.label())), response.rect));
                        }
                    });

                    ui.horizontal_wrapped(|ui| {
                        let limit = ui.checkbox(&mut state.stem_limit_on, "Limit stem")
                            .on_hover_text("Keep at most this many complete Unicode characters in the final stem; retain the last extension. Folders have no extension.");
                        preset_interaction |= limit.has_focus() || limit.lost_focus() || limit.clicked();
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("rename-stem-limit"), limit.rect));
                        ui.add_enabled_ui(state.stem_limit_on, |ui| {
                            ui.add(egui::DragValue::new(&mut state.stem_limit).range(1..=255));
                            ui.label("characters (extension kept)");
                        });
                    });

                    ui.horizontal_wrapped(|ui| {
                        let enabled=ui.checkbox(&mut state.date_on,"Date stamp (UTC)");
                        #[cfg(feature="visual-qa")]
                        ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("rename-date-on"),enabled.rect));
                        preset_interaction|=enabled.changed();
                        ui.add_enabled_ui(state.date_on,|ui| {
                            for (source, label) in [
                                (crate::rename::DateSource::Modified, "Modified"),
                                (crate::rename::DateSource::Created, "Created"),
                                (crate::rename::DateSource::Accessed, "Accessed"),
                                (crate::rename::DateSource::BatchStart, "Batch start"),
                                (crate::rename::DateSource::Photographed, "Photo taken"),
                            ] {
                                let response = ui.selectable_value(&mut state.date_source, source, label);
                                preset_interaction |= response.has_focus() || response.lost_focus() || response.changed();
                            }
                            let input=ui.add(egui::TextEdit::singleline(&mut state.date_format).char_limit(64).desired_width(180.0)).on_hover_text("strftime: %Y-%m-%d_, %H-%M-%S or %H-%M-%S%.3f. Uses the chosen timestamp in UTC. Batch start is captured when the dialog opens.");
                            text_fields.push(input.id);
                            #[cfg(feature="visual-qa")]
                            ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("rename-date-format"),input.rect));
                            preset_interaction|=input.changed();
                            use crate::rename::DatePosition;
                            for (position, label) in [(DatePosition::Prefix, "Date prefix"), (DatePosition::Suffix, "Date suffix")] {
                                preset_interaction |= ui.selectable_value(&mut state.date_position, position, label).changed();
                            }
                            let inserting = matches!(state.date_position, DatePosition::Insert { .. });
                            let insert = ui.selectable_label(inserting, "Insert date");
                            preset_interaction |= insert.has_focus() || insert.lost_focus() || insert.clicked();
                            if insert.clicked() && !inserting {
                                state.date_position = DatePosition::Insert { offset: 1, from_end: false };
                            }
                            if let DatePosition::Insert { offset, from_end } = &mut state.date_position {
                                let position = ui.add(egui::DragValue::new(offset).range(0..=255).prefix("Offset "))
                                    .on_hover_text("Position in the name before its extension, counted in visible characters.");
                                let end = ui.checkbox(from_end, "From end");
                                preset_interaction |= position.has_focus() || position.lost_focus() || position.changed()
                                    || end.has_focus() || end.lost_focus() || end.changed();
                            }
                        });
                    });
                    if state.date_on && state.date_source == crate::rename::DateSource::Photographed {
                        ui.horizontal_wrapped(|ui| {
                            preset_interaction |= show_photo_date_controls(ui, state, workload, source_panel);
                        });
                    }
                    ui.horizontal_wrapped(|ui| {
                        let enabled = ui.checkbox(&mut state.parent_on, "Folder name").on_hover_text("Level 1 is the containing folder; level 2 is its parent. Uses the captured folder path without resolving links.");
                        #[cfg(feature="visual-qa")]
                        ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("rename-parent-on"),enabled.rect));
                        preset_interaction |= enabled.changed();
                        ui.add_enabled_ui(state.parent_on, |ui| {
                            ui.label("level");
                            preset_interaction |= ui.add(egui::DragValue::new(&mut state.parent_depth).range(1..=32)).changed();
                            ui.label("separator");
                            let input = ui.add(egui::TextEdit::singleline(&mut state.parent_separator).char_limit(32).desired_width(70.0));
                            text_fields.push(input.id);
                            #[cfg(feature="visual-qa")]
                            ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("rename-parent-separator"),input.rect));
                            preset_interaction |= input.changed();
                            preset_interaction |= ui.selectable_value(&mut state.parent_suffix, false, "Folder prefix").changed();
                            let suffix=ui.selectable_value(&mut state.parent_suffix, true, "Folder suffix");
                            #[cfg(feature="visual-qa")]
                            ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("rename-parent-suffix"),suffix.rect));
                            preset_interaction |= suffix.changed();
                        });
                    });
                    // ── Case + numbering ────────────────────────────────────
                    ui.horizontal_wrapped(|ui| {
                        use crate::rename::CaseMode;
                        ui.label(egui::RichText::new("Case").size(11.0).color(t.text_muted));
                        for (mode, text) in [
                            (CaseMode::Keep, "Keep"),
                            (CaseMode::Lower, "lower"),
                            (CaseMode::Upper, "UPPER"),
                            (CaseMode::Capitalize, "First capital"),
                            (CaseMode::TitleWords, "Title Words"),
                        ] {
                            if ui
                                .selectable_label(
                                    state.case == mode,
                                    egui::RichText::new(text).size(12.0),
                                )
                                .clicked()
                            {
                                state.case = mode;
                                preset_interaction = true;
                            }
                        }

                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label(egui::RichText::new("Extension case").size(11.0).color(t.text_muted));
                        for mode in [crate::rename::ExtensionCase::Keep, crate::rename::ExtensionCase::Lower, crate::rename::ExtensionCase::Upper] {
                            let response = ui.selectable_label(state.extension_case == mode, mode.label());
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("rename-extension-case", mode.label())), response.rect));
                            preset_interaction |= response.has_focus() || response.lost_focus();
                            if response.clicked() { state.extension_case = mode; preset_interaction = true; }
                        }
                    });
                    ui.horizontal(|ui| {
                        let numbering = ui.checkbox(&mut state.numbering_on, "Number");
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("rename-numbering"), numbering.rect));
                        preset_interaction |= numbering.has_focus() || numbering.lost_focus();
                        ui.add_enabled_ui(state.numbering_on, |ui| {
                            let label = ui
                                .label(egui::RichText::new("start").size(10.0).color(t.text_muted));
                            ui.add(egui::DragValue::new(&mut state.num_start).range(-100_000..=100_000))
                                .labelled_by(label.id);
                            let label = ui
                                .label(egui::RichText::new("step").size(10.0).color(t.text_muted));
                            ui.add(egui::DragValue::new(&mut state.num_step).range(-1000..=1000))
                                .labelled_by(label.id);
                            let label =
                                ui.label(egui::RichText::new("pad").size(10.0).color(t.text_muted));
                            ui.add_enabled(state.number_format == crate::rename::NumberFormat::Decimal, egui::DragValue::new(&mut state.num_pad).range(0..=6))
                                .labelled_by(label.id);
                        });
                    });

                    ui.add_enabled_ui(state.numbering_on, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            use crate::rename::NumberFormat;
                            ui.label("Counter format").on_hover_text("Letters use 1=a, 26=z, 27=aa; zero stays 0 and negatives get a minus sign. Padding applies only to Decimal.");
                            for format in [NumberFormat::Decimal, NumberFormat::LowerLetters, NumberFormat::UpperLetters] {
                                let response = ui.selectable_value(&mut state.number_format, format, format.label());
                                #[cfg(feature = "visual-qa")]
                                ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("rename-number-format", format.label())), response.rect));
                                preset_interaction |= response.has_focus() || response.clicked();
                            }
                        });
                    });
                    ui.add_enabled_ui(state.numbering_on, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let grouping = ui.checkbox(&mut state.number_by_camera, "Restart per camera model")
                                .on_hover_text("Read photo metadata first. Entries without a camera model share a counter.");
                            preset_interaction |= grouping.has_focus() || grouping.lost_focus() || grouping.changed();
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Counter position");
                            for position in [crate::rename::NumberPosition::BeforeName, crate::rename::NumberPosition::AfterName, crate::rename::NumberPosition::CounterOnly] {
                                let response = ui.selectable_value(&mut state.number_position, position, position.label());
                                let response = if position == crate::rename::NumberPosition::CounterOnly {
                                    response.on_hover_text("Replace the name, prefix and suffix with the counter; keep the extension")
                                } else { response };
                                #[cfg(feature = "visual-qa")]
                                ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("rename-number-position", position.label())), response.rect));
                                preset_interaction |= response.has_focus() || response.lost_focus() || response.clicked();
                            }
                        });
                    });

                    ui.add_space(12.0);
                    ui.separator();
                    ui.add_space(6.0);

                    if let Some(panel) = source_panel.filter(|panel| {
                        panel.current_path == state.context.dir && panel.can_save_selection()
                    }) {
                        let mut add_targets = Vec::new();
                        let picker = ui.collapsing("Add items from this folder", |ui| {
                            let search = ui.add(egui::TextEdit::singleline(&mut state.add_target_query)
                                .hint_text("Filter items or glob:*.jpg"));
                            preset_interaction |= search.has_focus() || search.lost_focus() || search.changed();
                            let candidates = match batch_add_candidates(
                                panel.entries(), &state.context.targets, &state.add_target_query,
                            ) {
                                Ok(candidates) => candidates,
                                Err(error) => {
                                    ui.colored_label(t.accent_red, error);
                                    return;
                                }
                            };
                            if candidates.is_empty() {
                                ui.small("No matching items to add");
                            } else {
                                let all = ui.button(format!("Add all matching ({})", candidates.len()));
                                preset_interaction |= all.has_focus() || all.lost_focus() || all.clicked();
                                if all.clicked() {
                                    add_targets.extend(candidates.iter().map(|entry| entry.name.as_str()));
                                }
                                egui::ScrollArea::vertical()
                                    .id_salt(("rename-add-targets", state.scroll_nonce))
                                    .max_height(120.0)
                                    .show_rows(ui, 24.0, candidates.len(), |ui, rows| {
                                        for entry in &candidates[rows] {
                                            let response = ui.add_sized([ui.available_width(), 24.0],
                                                egui::Button::new(&entry.name).truncate());
                                            preset_interaction |= response.has_focus() || response.lost_focus() || response.clicked();
                                            if response.clicked() {
                                                add_targets.push(entry.name.as_str());
                                            }
                                        }
                                    });
                            }
                        });
                        preset_interaction |= picker.header_response.has_focus()
                            || picker.header_response.lost_focus()
                            || picker.header_response.clicked();
                        if append_batch_targets(&mut state.context, panel, &add_targets) > 0 {
                            for name in add_targets {
                                state.photo_date_load.checked_targets.remove(name);
                            }
                            state.validation = None;
                            state.error = None;
                            preset_interaction = true;
                        }
                    }

                    let exclude = ui.collapsing("Exclude matching items", |ui| {
                        let search = ui.add(egui::TextEdit::singleline(&mut state.exclude_target_query)
                            .hint_text("Filter items or glob:*.jpg"));
                        preset_interaction |= search.has_focus() || search.lost_focus() || search.changed();
                        let query = &state.exclude_target_query;
                        if query.is_empty() {
                            return;
                        }
                        let matches = match batch_name_filter(query) {
                            Ok(matches) => matches,
                            Err(error) => {
                                ui.colored_label(t.accent_red, error);
                                return;
                            }
                        };
                        let matching: Vec<_> = state.context.targets.iter()
                            .map(|name| matches(name, &name.to_lowercase()))
                            .collect();
                        let count = matching.iter().filter(|matched| **matched).count();
                        let remove = ui.add_enabled(count > 0, egui::Button::new(format!("Exclude all matching ({count})")))
                            .on_hover_text("Remove matching rows from this batch. Their files stay on disk.");
                        preset_interaction |= remove.has_focus() || remove.lost_focus() || remove.clicked();
                        if remove.clicked() {
                            match apply_batch_exclusion(state, &matching) {
                                Ok(()) => cancel |= state.context.targets.is_empty(),
                                Err(error) => state.error = Some(error),
                            }
                        }
                    });
                    preset_interaction |= exclude.header_response.has_focus()
                        || exclude.header_response.lost_focus()
                        || exclude.header_response.clicked();

                    if !state.date_on || state.date_source != crate::rename::DateSource::Photographed {
                        let metadata = ui.collapsing("Photo capture dates", |ui| {
                            preset_interaction |= show_photo_date_controls(ui, state, workload, source_panel);
                        });
                        preset_interaction |= metadata.header_response.has_focus()
                            || metadata.header_response.lost_focus()
                            || metadata.header_response.clicked();
                    }

                    let mut target_order = None;
                    let order_menu = ui.add_enabled_ui(state.context.targets.len() > 1, |ui| {
                        ui.menu_button("Order rename batch", |ui| {
                            for (label, order) in [
                                ("Name A–Z", BatchTargetOrder::NameAscending),
                                ("Name Z–A", BatchTargetOrder::NameDescending),
                                ("Extension A–Z", BatchTargetOrder::ExtensionAscending),
                                ("Extension Z–A", BatchTargetOrder::ExtensionDescending),
                                ("Oldest modified first", BatchTargetOrder::OldestFirst),
                                ("Newest modified first", BatchTargetOrder::NewestFirst),
                                ("Oldest created first", BatchTargetOrder::OldestCreatedFirst),
                                ("Newest created first", BatchTargetOrder::NewestCreatedFirst),
                                ("Oldest accessed first", BatchTargetOrder::OldestAccessedFirst),
                                ("Newest accessed first", BatchTargetOrder::NewestAccessedFirst),
                                ("Oldest photo first", BatchTargetOrder::OldestPhotoFirst),
                                ("Newest photo first", BatchTargetOrder::NewestPhotoFirst),
                                ("Camera model A–Z", BatchTargetOrder::CameraModelAscending),
                                ("Camera model Z–A", BatchTargetOrder::CameraModelDescending),
                                ("Smallest first", BatchTargetOrder::SmallestFirst),
                                ("Largest first", BatchTargetOrder::LargestFirst),
                                ("Reverse current order", BatchTargetOrder::Reverse),
                                ("Shuffle order", BatchTargetOrder::Shuffle),
                            ] {
                                let disabled_reason = match order {
                                    BatchTargetOrder::OldestPhotoFirst | BatchTargetOrder::NewestPhotoFirst
                                        if state.context.photo_dates.is_empty() => Some("Read photo metadata before sorting by date."),
                                    BatchTargetOrder::CameraModelAscending | BatchTargetOrder::CameraModelDescending
                                        if state.context.camera_models.is_empty() => Some("Read photo metadata before sorting by camera model."),
                                    _ => None,
                                };
                                let button = ui.add_enabled(disabled_reason.is_none(), egui::Button::new(label));
                                let button = if let Some(reason) = disabled_reason {
                                    button.on_disabled_hover_text(reason)
                                } else {
                                    button
                                };
                                if button.clicked() {
                                    target_order = Some(order);
                                    ui.close();
                                }
                            }
                        })
                    }).inner;
                    preset_interaction |= order_menu.inner.is_some()
                        || order_menu.response.has_focus()
                        || order_menu.response.lost_focus()
                        || order_menu.response.clicked();
                    if let Some(order) = target_order {
                        match order {
                            BatchTargetOrder::CameraModelAscending | BatchTargetOrder::CameraModelDescending => {
                                state.photo_date_load.show_camera_models = true;
                            }
                            BatchTargetOrder::OldestPhotoFirst | BatchTargetOrder::NewestPhotoFirst => {
                                state.photo_date_load.show_camera_models = false;
                            }
                            _ => {}
                        }
                        order_batch_targets(&mut state.context, &mut state.validation, &mut state.error, order);
                        preset_interaction = true;
                    }

                    let rule = state.preview_rule();
                    let validation =
                        ValidatedBatchRename::cached(&mut state.validation, &state.context, rule);
                    clear_error_after_rule_change(
                        &mut state.error,
                        &rule_before_controls,
                        &validation.rule,
                    );

                    // ── Preview ─────────────────────────────────────────────
                    // Fixed-height rows, so only the visible ones are laid out.
                    const ROW_H: f32 = 24.0;
                    let show_photo_metadata = !state.photo_date_load.checked_targets.is_empty();
                    if show_photo_metadata {
                        ui.horizontal(|ui| {
                            ui.small("EXIF");
                            for (camera, label) in [(false, "Photo date"), (true, "Camera model")] {
                                let column = ui.selectable_value(&mut state.photo_date_load.show_camera_models, camera, label);
                                preset_interaction |= column.has_focus() || column.lost_focus() || column.changed();
                            }
                        });
                    }
                    let show_camera = state.photo_date_load.show_camera_models;
                    let preview_scroll = egui::ScrollArea::vertical()
                        .id_salt((PREVIEW_SCROLL_ID, state.scroll_nonce))
                        .max_height(240.0)
                        .auto_shrink([false, true])
                        .show_rows(ui, ROW_H, validation.plans.len(), |ui, range| {
                            for index in range {
                                let p = &validation.plans[index];
                                let (color, mark) = match p.status {
                                    PlanStatus::Ok => (t.accent, "->"),
                                    PlanStatus::Unchanged => (t.text_muted, "="),
                                    PlanStatus::ExpansionLimit => (t.accent_red, "x"),
                                    PlanStatus::Invalid | PlanStatus::DateUnavailable | PlanStatus::FolderUnavailable => (t.accent_red, "x"),
                                    PlanStatus::Collision => (t.accent_warning, "!"),
                                };
                                let row = ui.horizontal(|ui| {
                                    ui.set_height(ROW_H);
                                    let handle = ui.push_id(("rename-target-handle", &p.from), |ui| {
                                        ui.add(egui::Button::new("↕").small().sense(egui::Sense::click_and_drag()))
                                    }).inner.on_hover_text("Drag to reorder. Shift+↑/↓ moves the focused row. Delete excludes it.");
                                    handle.widget_info(|| egui::WidgetInfo::labeled(
                                        egui::WidgetType::Button,
                                        true,
                                        format!("Reorder or exclude {}", p.from),
                                    ));
                                    if handle.drag_started() {
                                        handle.dnd_set_drag_payload(RenameTargetDrag {
                                            dialog: state.scroll_nonce,
                                            index,
                                            name: p.from.clone(),
                                        });
                                    }
                                    if handle.has_focus() {
                                        let (up, down, delete) = ui.input_mut(|input| (
                                            input.consume_key(egui::Modifiers::SHIFT, egui::Key::ArrowUp),
                                            input.consume_key(egui::Modifiers::SHIFT, egui::Key::ArrowDown),
                                            input.consume_key(egui::Modifiers::NONE, egui::Key::Delete),
                                        ));
                                        preset_interaction |= up || down || delete;
                                        if delete {
                                            remove_target = Some(index);
                                        } else if up && index > 0 {
                                            move_target = Some((index, index - 1));
                                        } else if down && index + 1 < validation.plans.len() {
                                            move_target = Some((index, index + 1));
                                        }
                                    }
                                    if validation.plans.len() > 1 {
                                        let up = ui.add_enabled(index > 0, egui::Button::new("Up").small()).on_hover_text("Move this file earlier in the batch; recalculate numbering");
                                        let down = ui.add_enabled(index + 1 < validation.plans.len(), egui::Button::new("Down").small()).on_hover_text("Move this file later in the batch; recalculate numbering");
                                        #[cfg(feature = "visual-qa")]
                                        ui.ctx().data_mut(|data| { data.insert_temp(egui::Id::new(("rename-target-up", index)), up.rect); data.insert_temp(egui::Id::new(("rename-target-down", index)), down.rect); });
                                        if up.clicked() { move_target = Some((index, index - 1)); preset_interaction = true; }
                                        if down.clicked() { move_target = Some((index, index + 1)); preset_interaction = true; }
                                    }
                                    let exclude = ui.small_button("Exclude").on_hover_text("Remove this file from the rename batch; leave it untouched on disk");
                                    #[cfg(feature = "visual-qa")]
                                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("rename-target-exclude", index)), exclude.rect));
                                    if exclude.clicked() { remove_target = Some(index); preset_interaction = true; }
                                    let edit_name = ui.small_button("Edit name")
                                        .on_hover_text("Change this proposed name. Other proposed names are kept as an editable list.");
                                    if edit_name.clicked() {
                                        edit_target = Some((p.from.clone(), p.to.clone()));
                                        preset_interaction = true;
                                    }
                                    // Split the row so a long name truncates (full
                                    // name on hover) instead of widening the sheet.
                                    let available = ui.available_width();
                                    let date_w = if show_photo_metadata { (available * 0.42).min(168.0) } else { 0.0 };
                                    let name_w = ((available - date_w - 24.0) / 2.0).max(if show_photo_metadata { 24.0 } else { 60.0 });
                                    let name_cell = |ui: &mut egui::Ui, text: &str, color| {
                                        ui.allocate_ui_with_layout(
                                            egui::vec2(name_w, ROW_H),
                                            Layout::left_to_right(Align::Center),
                                            |ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(text)
                                                            .size(12.0)
                                                            .color(color),
                                                    )
                                                    .truncate(),
                                                )
                                            },
                                        );
                                    };
                                    name_cell(ui, &p.from, t.text_secondary);
                                    let mark =
                                        ui.label(egui::RichText::new(mark).size(12.0).color(color));
                                    if let Some(hint) = status_hint(p.status) {
                                        mark.on_hover_text(hint);
                                    }
                                    name_cell(ui, &p.to, color);
                                    if show_photo_metadata {
                                        let checked = state.photo_date_load.checked_targets.contains(&p.from);
                                        let timestamp = state.context.photo_dates.get(&p.from).copied();
                                        let text = if show_camera {
                                            state.context.camera_models.get(&p.from).map_or_else(
                                                || if checked { "No camera model".into() } else { "Camera model not read".into() },
                                                |model| std::borrow::Cow::Borrowed(model.as_str()),
                                            )
                                        } else {
                                            photo_date_preview_text(timestamp, checked)
                                        };
                                        ui.add_sized(
                                            [date_w, ROW_H],
                                            egui::Label::new(egui::RichText::new(text.as_ref()).size(11.0).color(t.text_muted))
                                                .truncate(),
                                        )
                                        .on_hover_text(if !show_camera && timestamp.is_some() {
                                            format!("Photo date: {text}. EXIF offsets are converted to UTC; times without an offset keep the camera clock.")
                                        } else {
                                            text.into_owned()
                                        });
                                    }
                                });
                                if let Some(drag) = row.response.dnd_hover_payload::<RenameTargetDrag>()
                                    && rename_drag_matches(&drag, state.scroll_nonce, &state.context.targets)
                                {
                                    let rect = row.response.rect;
                                    let after = ui.input(|input| input.pointer.interact_pos())
                                        .is_some_and(|pos| pos.y > rect.center().y);
                                    let to = rename_drop_index(drag.index, index, after);
                                    if to != drag.index {
                                        ui.painter().hline(
                                            rect.x_range(),
                                            if after { rect.bottom() } else { rect.top() },
                                            egui::Stroke::new(2.0, t.accent),
                                        );
                                    }
                                    if row.response.dnd_release_payload::<RenameTargetDrag>().is_some() {
                                        move_target = Some((drag.index, to));
                                        preset_interaction = true;
                                    }
                                }
                            }
                        });

                    scroll_rename_drag(ui, &preview_scroll, state.scroll_nonce, &state.context.targets);

                    let opened_name_edit = edit_target.is_some();
                    if let Some((source, proposed)) = edit_target.take() {
                        state.preview_name_edit = Some((source, proposed));
                        state.error = None;
                    }
                    let mut cancel_name_edit = false;
                    if let Some((source, proposed)) = &mut state.preview_name_edit {
                        preset_interaction = true;
                        ui.horizontal_wrapped(|ui| {
                            let label = ui.label(format!("New name for {source}"));
                            let editor = ui.add(egui::TextEdit::singleline(proposed))
                                .labelled_by(label.id);
                            if opened_name_edit {
                                editor.request_focus();
                            }
                            let apply = ui.button("Apply name");
                            cancel_name_edit = ui.button("Cancel edit").clicked() || escape_requested;
                            let enter = editor.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                            if !cancel_name_edit && (apply.clicked() || enter) {
                                preview_change = Some(edit_preview_name(validation, source, proposed)
                                    .map(|rule| (rule, "Proposed name updated")));
                            }
                        });
                    }
                    if cancel_name_edit {
                        state.preview_name_edit = None;
                        state.error = None;
                    }

                    if validation.plans.iter().any(|plan| plan.status == PlanStatus::Collision) {
                        ui.horizontal_wrapped(|ui| {
                            let number = ui.button("Number conflicting names")
                                .on_hover_text("Add numbers to colliding names and review the result before renaming.");
                            let skip = ui.button("Skip conflicting names")
                                .on_hover_text("Keep conflicting files at their original names and review the remaining changes.");
                            preset_interaction |= number.has_focus() || number.lost_focus() || number.clicked()
                                || skip.has_focus() || skip.lost_focus() || skip.clicked();
                            if number.clicked() {
                                preview_change = Some(number_conflicting_names(&state.context, validation)
                                    .map(|rule| (rule, "Numbered names are ready for review")));
                            } else if skip.clicked() {
                                preview_change = Some(skip_conflicting_names(&state.context, validation)
                                    .map(|rule| (rule, "Remaining names are ready for review")));
                            }
                        });
                    }

                    if !state.context.camera_models.is_empty() {
                        let models = ui.button(format!("Prefix camera model ({})", state.context.camera_models.len()))
                            .on_hover_text("Add the EXIF camera model to proposed names where available. The result becomes an editable list.");
                        preset_interaction |= models.has_focus() || models.lost_focus() || models.clicked();
                        if models.clicked() {
                            preview_change = Some(prefix_camera_models(&state.context, validation)
                                .map(|rule| (rule, "Camera model prefixes are ready for review")));
                        }
                    }

                    ui.horizontal_wrapped(|ui| {
                        use crate::listing_export::RenamePlanFormat;
                        for (format, label) in [(RenamePlanFormat::OriginalNames, "Copy original names"), (RenamePlanFormat::ProposedNames, "Copy proposed names"), (RenamePlanFormat::MappingCsv, "Copy mapping (CSV)")] {
                            let enabled = crate::listing_export::can_copy_rename_plan(&validation.plans, format, validation.regex_error.as_deref());
                            let response = ui.add_enabled(enabled, egui::Button::new(label).small()).on_hover_text(if format == RenamePlanFormat::MappingCsv { "Copy every current row with raw CSV-quoted names, status and any rule error; does not apply the plan" } else { "Copy every current row in displayed order, with line controls escaped; proposed names require a valid conflict-free plan" });
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("rename-copy-plan", label)), response.rect));
                            if response.clicked() { copy_format = Some(format); preset_interaction = true; }
                        }
                    });
                    ui.add_space(10.0);
                    let mut submit_requested = false;
                    {
                        let summary = if validation.applicable {
                            format!(
                                "{} of {} will change",
                                validation.will_change,
                                validation.plans.len()
                            )
                        } else if let Some(reason) = &validation.block_reason {
                            reason.clone()
                        } else if validation.will_change == 0 {
                            "Nothing to change".to_string()
                        } else {
                            "Fix the flagged rows to continue".to_string()
                        };
                        let summary_color = if validation.applicable {
                            t.accent
                        } else {
                            t.text_muted
                        };
                        ui.label(egui::RichText::new(summary).size(11.0).color(summary_color));
                    }

                    let log_option = ui.checkbox(&mut state.save_rename_log, "Save rename log (JSON)")
                        .on_hover_text("Save the old and new names after a successful rename in this folder.");
                    preset_interaction |= log_option.has_focus() || log_option.lost_focus() || log_option.changed();

                    // Primary first, left to right, so Tab order matches the visual
                    // order and the mask/rename sheets.
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let rename = ui
                            .add_enabled(
                                validation.applicable && !state.confirm_preset_discard && state.preview_name_edit.is_none(),
                                super::dialog_button(
                                    t,
                                    super::ButtonRole::Primary,
                                    egui::RichText::new("Rename").size(13.0),
                                ),
                            );
                        #[cfg(feature="visual-qa")]
                        ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("rename-apply"),rename.rect));
                        if rename.clicked() { submit_requested = true; }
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

                    if let Some(err) = &state.error {
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(err).size(11.0).color(t.accent_red));
                    }

                    if !preset_interaction
                        && !editing_preset_name
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        && enter_submits(ui.memory(|m| m.focused()), &text_fields)
                    {
                        submit_requested = true;
                    }
                    if let Some(rule) = validation.rule_for_submit(submit_requested && !state.confirm_preset_discard && state.preview_name_edit.is_none() && move_target.is_none() && remove_target.is_none() && copy_format.is_none() && preview_change.is_none()) {
                        commit = Some((rule, state.context.clone(), state.save_rename_log));
                    }
                    if move_target.is_none() && remove_target.is_none()
                        && let Some(format) = copy_format
                        && let Some(text) = crate::listing_export::rename_plan(&validation.plans, format, validation.regex_error.as_deref()) {
                        clipboard_payload = Some((text, format!("{} {}", validation.plans.len(), format.label())));
                    }
                    if escape_requested && !cancel_name_edit {
                        cancel = true;
                    }
                    if let Some(resolved) = preview_change.take() {
                        match resolved {
                            Ok((rule, message)) => {
                                state.load_rule(&rule);
                                state.preset_status = Some(Ok(message.into()));
                                ctx.request_repaint();
                            }
                            Err(error) => state.error = Some(error),
                        }
                    } else if let Some(index) = remove_target {
                        if state.preview_name_edit.as_ref().is_some_and(|(source, _)| state.context.targets.get(index) == Some(source)) {
                            state.preview_name_edit = None;
                        }
                        if exclude_target(
                            &mut state.context,
                            state.name_list_on.then_some(&mut state.name_list_text),
                            &mut state.validation,
                            &mut state.error,
                            index,
                        ) {
                            cancel |= state.context.targets.is_empty();
                            ctx.request_repaint();
                        }
                    } else if let Some((from, to)) = move_target
                        && reorder_targets(&mut state.context, &mut state.validation, &mut state.error, from, to) {
                        ctx.request_repaint();
                    }
                });
        });
        #[cfg(not(feature = "visual-qa"))]
        let _ = dialog_response;
        #[cfg(feature = "visual-qa")]
        if let Some(response) = dialog_response {
            crate::visual_qa::record_response(
                ctx,
                crate::visual_qa::ProbeId::Confirmation,
                &response.response,
            );
        }

        if let Some((text, label)) = clipboard_payload {
            self.write_clipboard(&text, &label, ctx);
        }

        if presets_changed {
            let snapshot = self.to_session();
            let outcome = crate::persistence::report_save(
                "Session",
                crate::session::save_with(
                    self.persistence.as_ref(),
                    &snapshot,
                    &mut self.session_gate,
                ),
            );
            if let Some(state) = &mut self.ui.modals.batch_rename {
                state.preset_status = Some(match outcome {
                    Some(crate::persistence::Committed::Durable) => {
                        Ok("Preset changes saved".into())
                    }
                    Some(crate::persistence::Committed::NotDurable) => Err(
                        "Preset changes saved, but storage reported a durability warning".into(),
                    ),
                    None => Err(
                        "Settings could not be saved; preset changes remain in this session".into(),
                    ),
                });
            }
        }

        if cancel
            && !discard_confirmed
            && let Some(state) = &mut self.ui.modals.batch_rename
            && modified_saved_preset(
                &self.rename_presets,
                state.preset_selected.as_deref(),
                &state.rule(),
            )
        {
            state.confirm_preset_discard = true;
            ctx.request_repaint();
            return;
        }
        if cancel {
            self.ui.modals.batch_rename = None;
            return;
        }
        if let Some((rule, context, save_log)) = commit {
            match self.ws.apply_batch_rename_in(&context, &rule) {
                Ok(n) => {
                    self.ui.modals.batch_rename = None;
                    if n > 0 {
                        let now = ctx.input(|i| i.time);
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Success,
                            renamed_toast(n),
                            true,
                        );
                        if save_log {
                            let result =
                                committed_rename_log(&self.ws, &context.dir, n).and_then(|write| {
                                    if self.rename_log_writer.is_none() {
                                        self.rename_log_writer = Some(RenameLogWriter::start(ctx)?);
                                    }
                                    self.rename_log_writer
                                        .as_ref()
                                        .expect("initialized")
                                        .submit(write)
                                });
                            if let Err(error) = result {
                                self.toast(
                                    ctx,
                                    crate::toasts::ToastKind::Error,
                                    format!("Could not save rename log: {error}"),
                                    false,
                                );
                            }
                        }
                        // apply_batch_rename just pushed this run onto the
                        // undo stack.
                        self.push_receipt_for_top_undo(now);
                    }
                }
                Err(msg) => {
                    // Surface the failure both inline and as an error toast.
                    self.toast(
                        ctx,
                        crate::toasts::ToastKind::Error,
                        format!("Rename failed: {msg}"),
                        false,
                    );
                    if let Some(s) = &mut self.ui.modals.batch_rename {
                        s.error = Some(msg);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imported_name_list_requires_explicit_click_and_current_count() {
        let ctx = egui::Context::default();
        let workload = crate::workload::global_handle();
        let mut context = context(&["old.txt"], &[]);
        let dir = crate::testutil::TempDir::new();
        dir.file("names.txt", "new.txt");
        context.dir = dir.path().to_path_buf();
        let mut import = NameListImport {
            path: "names.txt".into(),
            ..Default::default()
        };
        let mut applied = None;
        let frame = |import: &mut NameListImport, context: &BatchRenameContext, events| {
            let mut result = None;
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    result = import.controls(ui, &workload, context, 1).1;
                },
            ));
            result
        };
        assert_eq!(frame(&mut import, &context, vec![]), None);
        let load_rect = ctx.data(|data| {
            data.get_temp::<egui::Rect>(egui::Id::new("rename-load-list-file"))
                .unwrap()
        });
        let load_click = |pressed| egui::Event::PointerButton {
            pos: load_rect.center(),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            &mut import,
            &context,
            vec![
                egui::Event::PointerMoved(load_rect.center()),
                load_click(true),
            ],
        );
        assert_eq!(frame(&mut import, &context, vec![load_click(false)]), None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while import.ready.is_none() {
            assert!(import.error.is_none(), "{:?}", import.error);
            assert!(
                std::time::Instant::now() < deadline,
                "loader did not finish"
            );
            assert_eq!(frame(&mut import, &context, vec![]), None);
            std::thread::yield_now();
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("names.txt")).unwrap(),
            "new.txt"
        );
        frame(&mut import, &context, vec![]);
        let rect = ctx.data(|data| {
            data.get_temp::<egui::Rect>(egui::Id::new("rename-use-loaded-list"))
                .unwrap()
        });
        let click = |pressed| egui::Event::PointerButton {
            pos: rect.center(),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        context.targets.push("second.txt".into());
        frame(
            &mut import,
            &context,
            vec![egui::Event::PointerMoved(rect.center()), click(true)],
        );
        assert_eq!(frame(&mut import, &context, vec![click(false)]), None);
        assert_eq!(import.ready.as_deref(), Some("new.txt"));
        context.targets.pop();
        frame(&mut import, &context, vec![]);
        frame(
            &mut import,
            &context,
            vec![egui::Event::PointerMoved(rect.center()), click(true)],
        );
        applied = applied.or(frame(&mut import, &context, vec![click(false)]));
        assert_eq!(applied.as_deref(), Some("new.txt"));
        assert!(import.ready.is_none());
        let validation = ValidatedBatchRename::build(
            &context,
            RenameRule {
                name_list: applied,
                prefix: "P_".into(),
                ..Default::default()
            },
        );
        assert_eq!(validation.plans[0].from, "old.txt");
        assert_eq!(validation.plans[0].to, "P_new.txt");
        assert!(validation.applicable);
    }

    #[test]
    fn camera_model_prefixes_use_safe_components_and_preserve_other_proposals() {
        use super::prefix_camera_models;

        let mut context = context(&["shot.jpg", "other.jpg"], &[]);
        context
            .camera_models
            .insert("shot.jpg".into(), "Model/One:Pro".into());
        let rule = RenameRule {
            prefix: "draft-".into(),
            ..Default::default()
        };
        let before = ValidatedBatchRename::build(&context, rule);
        let prefixed = prefix_camera_models(&context, &before).unwrap();
        let after = ValidatedBatchRename::build(&context, prefixed);
        assert!(after.applicable);
        assert_eq!(after.plans[0].to, "Model_One_Pro_draft-shot.jpg");
        assert_eq!(after.plans[1].to, "draft-other.jpg");
    }

    #[test]
    fn generated_uuid_names_are_fixed_in_preview_and_preserve_file_extensions() {
        use super::{generate_uuid_names, uuid_v4_text};

        assert_eq!(
            uuid_v4_text([0xff; 16]),
            "ffffffff-ffff-4fff-bfff-ffffffffffff"
        );
        let mut context = context(
            &["photo.JPG", "archive.tar.gz", "folder.txt", ".profile"],
            &[],
        );
        context.dirs.insert("folder.txt".into());
        let rule = generate_uuid_names(&context).unwrap();
        let preview = ValidatedBatchRename::build(&context, rule.clone());
        assert!(preview.applicable);
        let repeated = ValidatedBatchRename::build(&context, rule);
        assert_eq!(preview.plans, repeated.plans);

        for (plan, suffix) in preview.plans.iter().zip([".JPG", ".gz", "", ""]) {
            let uuid = plan.to.strip_suffix(suffix).unwrap();
            assert_eq!(uuid.len(), 36);
            assert_eq!(&uuid[14..15], "4");
            assert!(matches!(uuid.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
        }
    }

    #[test]
    fn editing_one_proposed_name_keeps_other_names_and_rechecks_conflicts() {
        use super::edit_preview_name;

        let context = context(&["a.txt", "b.txt"], &["occupied.txt"]);
        let rule = RenameRule {
            prefix: "draft-".into(),
            ..Default::default()
        };
        let preview = ValidatedBatchRename::build(&context, rule);
        assert!(edit_preview_name(&preview, "a.txt", "../bad").is_err());
        assert!(edit_preview_name(&preview, "removed.txt", "final.txt").is_err());

        let edited = edit_preview_name(&preview, "a.txt", "final.txt").unwrap();
        let result = ValidatedBatchRename::build(&context, edited);
        assert!(result.applicable);
        assert_eq!(result.plans[0].to, "final.txt");
        assert_eq!(result.plans[1].to, "draft-b.txt");

        let conflicting = edit_preview_name(&preview, "a.txt", "occupied.txt").unwrap();
        assert!(!ValidatedBatchRename::build(&context, conflicting).applicable);
    }

    #[test]
    fn skipping_conflicts_blocks_dependent_renames_but_preserves_independent_ones() {
        use super::skip_conflicting_names;

        let context = context(&["a.txt", "b.txt", "c.txt", "d.txt"], &["occupied.txt"]);
        let rule = RenameRule {
            name_list: Some("occupied.txt\nA.TXT\nb.txt\nfree.txt".into()),
            ..Default::default()
        };
        let before = ValidatedBatchRename::build(&context, rule);
        let skipped = skip_conflicting_names(&context, &before).unwrap();
        let after = ValidatedBatchRename::build(&context, skipped);
        assert!(after.applicable);
        assert_eq!(
            after
                .plans
                .iter()
                .map(|plan| plan.to.as_str())
                .collect::<Vec<_>>(),
            ["a.txt", "b.txt", "c.txt", "free.txt"]
        );
    }

    #[test]
    fn numbering_conflicts_reserves_existing_and_explicit_names() {
        use super::number_conflicting_names;

        let context = context(
            &["a.txt", "b.txt", "c.txt"],
            &["report.txt", "REPORT (1).txt"],
        );
        let rule = RenameRule {
            name_list: Some("report.txt\nreport.txt\nreport (2).txt".into()),
            ..Default::default()
        };
        let before = ValidatedBatchRename::build(&context, rule);
        let numbered = number_conflicting_names(&context, &before).unwrap();
        let after = ValidatedBatchRename::build(&context, numbered);
        assert!(after.applicable);
        assert_eq!(
            after
                .plans
                .iter()
                .map(|plan| plan.to.as_str())
                .collect::<Vec<_>>(),
            ["report (3).txt", "report (4).txt", "report (2).txt"]
        );
    }

    #[test]
    fn preview_name_list_preserves_reviewed_targets_without_double_transforms() {
        let context = context(&["alpha.txt", "beta.txt"], &[]);
        let mut rule = RenameRule {
            prefix: "P_".into(),
            suffix: "_S".into(),
            case: crate::rename::CaseMode::Upper,
            numbering: Some(crate::rename::Numbering {
                start: 1,
                step: 1,
                pad: 2,
            }),
            ..Default::default()
        };
        let before = ValidatedBatchRename::build(&context, rule.clone());
        let prepared = preview_name_list(&context, &rule).unwrap();
        assert_eq!(
            prepared.name_list.as_deref(),
            Some("P_ALPHA_S01.txt\nP_BETA_S02.txt")
        );
        assert_eq!(
            prepared,
            RenameRule {
                name_list: prepared.name_list.clone(),
                ..Default::default()
            }
        );
        let after = ValidatedBatchRename::build(&context, prepared.clone());
        assert_eq!(before.plans, after.plans);
        assert_eq!(after.rule_for_submit(true), Some(prepared));
        rule.name_list = Some("wrong-count.txt".into());
        assert!(preview_name_list(&context, &rule).is_err());
        rule = RenameRule {
            name_list: Some("same.txt\nsame.txt".into()),
            ..Default::default()
        };
        assert!(preview_name_list(&context, &rule).is_err());
        rule = RenameRule {
            prefix: "\n".into(),
            ..Default::default()
        };
        assert!(preview_name_list(&context, &rule).is_err());
        rule = RenameRule {
            prefix: "\u{feff}".into(),
            ..Default::default()
        };
        assert!(preview_name_list(&context, &rule).is_err());
        let unchanged = preview_name_list(&context, &RenameRule::default()).unwrap();
        assert_eq!(unchanged.name_list.as_deref(), Some("alpha.txt\nbeta.txt"));
    }

    #[test]
    fn oversized_name_list_paste_remains_invalid_in_the_real_editor() {
        let ctx = egui::Context::default();
        let mut text = String::new();
        crate::testutil::discard_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
            name_list_editor(ui, &mut text).request_focus();
        }));
        crate::testutil::discard_egui_output(ctx.run_ui(
            egui::RawInput {
                events: vec![egui::Event::Paste(
                    "x".repeat(crate::rename::MAX_NAME_LIST_BYTES + 500),
                )],
                ..Default::default()
            },
            |ui| {
                name_list_editor(ui, &mut text);
            },
        ));
        assert_eq!(text.len(), crate::rename::MAX_NAME_LIST_BYTES + 1);
        let context = context(&["old.txt"], &[]);
        let validation = ValidatedBatchRename::build(
            &context,
            RenameRule {
                name_list: Some(text),
                ..Default::default()
            },
        );
        assert!(validation.regex_error.as_ref().unwrap().contains("256 KiB"));
        assert!(validation.rule_for_submit(true).is_none());
    }

    #[test]
    fn name_list_changes_rebuild_preview_and_block_wrong_counts_before_submit() {
        let context = context(&["old.txt", "two.txt"], &[]);
        let mut cache = None;
        let mut rule = RenameRule {
            name_list: Some("new.txt\nother.txt".into()),
            ..Default::default()
        };
        let validation = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
        assert_eq!(validation.plans[0].to, "new.txt");
        assert_eq!(validation.rule_for_submit(true), Some(rule.clone()));
        rule.name_list = Some("only.txt".into());
        let validation = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
        assert!(validation.regex_error.as_ref().unwrap().contains("needs 2"));
        assert!(validation.rule_for_submit(true).is_none());
        rule.name_list = None;
        let validation = ValidatedBatchRename::cached(&mut cache, &context, rule);
        assert_eq!(validation.plans[0].to, "old.txt");
    }

    #[test]
    fn invalid_character_controls_pointer_and_text_update_same_frame_submission() {
        let ctx = egui::Context::default();
        let context = context(&["a.txt"], &[]);
        let mut cache = None;
        let (mut enabled, mut text) = (false, "_".to_owned());
        let mut frame = |events: Vec<egui::Event>| {
            let mut result = None;
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 300.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    ui.horizontal(|ui| {
                        let (toggle, replacement) =
                            invalid_character_controls(ui, &mut enabled, &mut text);
                        let interaction = toggle.has_focus()
                            || toggle.lost_focus()
                            || toggle.clicked()
                            || replacement.has_focus()
                            || replacement.lost_focus()
                            || replacement.changed();
                        let rule = RenameRule {
                            prefix: "dir/".into(),
                            invalid_char_replacement: enabled.then(|| text.clone()),
                            ..Default::default()
                        };
                        let validation = ValidatedBatchRename::cached(&mut cache, &context, rule);
                        result = Some((
                            validation.plans[0].to.clone(),
                            validation.rule_for_submit(true),
                            interaction,
                            enabled,
                            text.clone(),
                        ));
                    });
                },
            ));
            result.unwrap()
        };
        frame(vec![]);
        let toggle = ctx
            .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("rename-invalid-characters")))
            .unwrap()
            .center();
        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(vec![egui::Event::PointerMoved(toggle)]);
        frame(vec![click(toggle, true)]);
        let result = frame(vec![click(toggle, false)]);
        assert_eq!(result.0, "dir_a.txt");
        assert!(result.2 && result.3);
        assert_eq!(result.1.unwrap().invalid_char_replacement, Some("_".into()));
        let field = ctx
            .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("rename-invalid-replacement")))
            .unwrap()
            .center();
        frame(vec![egui::Event::PointerMoved(field)]);
        frame(vec![click(field, true)]);
        frame(vec![click(field, false)]);
        let select_all = || egui::Event::Key {
            key: egui::Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        let result = frame(vec![select_all(), egui::Event::Text("-".into())]);
        assert_eq!(result.0, "dir-a.txt");
        assert!(result.2);
        assert_eq!(result.1.unwrap().invalid_char_replacement, Some("-".into()));
        let result = frame(vec![select_all(), egui::Event::Text("/".into())]);
        assert!(result.1.is_none() && result.2);
        let result = frame(vec![
            select_all(),
            egui::Event::Key {
                key: egui::Key::Backspace,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            },
        ]);
        assert_eq!(result.0, "dira.txt");
        assert_eq!(
            result.1.unwrap().invalid_char_replacement,
            Some(String::new())
        );
        frame(vec![egui::Event::PointerMoved(toggle)]);
        frame(vec![click(toggle, true)]);
        let result = frame(vec![click(toggle, false)]);
        assert!(!result.3 && result.2 && result.1.is_none());
        frame(vec![egui::Event::PointerMoved(field)]);
        frame(vec![click(field, true)]);
        frame(vec![click(field, false)]);
        let result = frame(vec![egui::Event::Text("ignored".into())]);
        assert_eq!(result.4, "");
        assert!(!result.3);
    }

    #[test]
    fn invalid_character_option_rebuilds_cached_preview_before_submit() {
        let context = context(&["a.txt"], &[]);
        let mut slot = None;
        let mut rule = RenameRule {
            prefix: "dir/".into(),
            ..Default::default()
        };
        assert!(
            ValidatedBatchRename::cached(&mut slot, &context, rule.clone())
                .rule_for_submit(true)
                .is_none()
        );
        rule.invalid_char_replacement = Some("_".into());
        let validation = ValidatedBatchRename::cached(&mut slot, &context, rule.clone());
        assert_eq!(validation.plans[0].to, "dir_a.txt");
        assert_eq!(validation.rule_for_submit(true), Some(rule.clone()));
        rule.invalid_char_replacement = Some("/".into());
        let validation = ValidatedBatchRename::cached(&mut slot, &context, rule);
        assert!(validation.regex_error.is_some() && validation.rule_for_submit(true).is_none());
    }

    #[test]
    fn literal_replacement_pointer_input_updates_same_frame_plan_and_retains_disabled_choice() {
        let ctx = egui::Context::default();
        let context = context(&["old.txt"], &[]);
        let mut cache = None;
        let mut rule = RenameRule {
            find: "(old)".into(),
            replace: "$1".into(),
            regex: true,
            ..Default::default()
        };
        let mut frame = |regex: bool, events: Vec<egui::Event>| {
            rule.regex = regex;
            let mut rect = egui::Rect::NOTHING;
            let mut changed = false;
            let mut target = String::new();
            let mut submitted = None;
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 300.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let response =
                        literal_replacement_control(ui, rule.regex, &mut rule.literal_replacement);
                    rect = response.rect;
                    changed = response.changed();
                    let validation =
                        ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
                    target = validation.plans[0].to.clone();
                    submitted = validation.rule_for_submit(true);
                },
            ));
            (rect, changed, target, submitted, rule.literal_replacement)
        };
        let pos = frame(true, vec![]).0.center();
        for (regex, expected_changed, expected_literal, expected_target) in [
            (true, true, true, "$1.txt"),
            (false, false, true, "old.txt"),
            (true, true, false, "old.txt"),
        ] {
            frame(regex, vec![egui::Event::PointerMoved(pos)]);
            frame(
                regex,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                }],
            );
            let result = frame(
                regex,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                }],
            );
            assert_eq!(
                (result.1, result.4, result.2.as_str()),
                (expected_changed, expected_literal, expected_target)
            );
            assert_eq!(result.3.is_some(), expected_changed && expected_literal);
            if let Some(rule) = result.3 {
                assert!(rule.literal_replacement && rule.regex);
            }
        }
    }

    #[test]
    fn literal_replacement_rebuilds_preview_and_submission() {
        let context = context(&["old.txt"], &[]);
        let mut cache = None;
        let mut rule = RenameRule {
            find: "(old)".into(),
            replace: "$1".into(),
            regex: true,
            ..Default::default()
        };
        assert_eq!(
            ValidatedBatchRename::cached(&mut cache, &context, rule.clone()).plans[0].to,
            "old.txt"
        );
        rule.literal_replacement = true;
        let plan = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
        assert_eq!(plan.plans[0].to, "$1.txt");
        assert_eq!(plan.rule_for_submit(true), Some(rule));
    }

    #[cfg(feature = "visual-qa")]
    #[test]
    fn preset_order_buttons_use_pointer_input_and_retain_launch_identity() {
        let ctx = egui::Context::default();
        let mut presets = crate::rename_presets::Presets::default();
        for name in ["Zulu", "Alpha", "Middle"] {
            presets.add(name, RenameRule::default()).unwrap();
        }
        presets.set_launch(Some("Middle")).unwrap();
        {
            let mut frame = |events: Vec<egui::Event>| {
                let mut changed = false;
                crate::testutil::discard_egui_output(ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(900.0, 300.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        changed = preset_order_controls(ui, &mut presets, Some("Middle")).0;
                    },
                ));
                changed
            };
            frame(vec![]);
            for id in [
                "rename-preset-up",
                "rename-preset-sort-asc",
                "rename-preset-sort-desc",
                "rename-preset-down",
            ] {
                let pos = ctx
                    .data(|data| data.get_temp::<egui::Rect>(egui::Id::new(id)))
                    .unwrap()
                    .center();
                frame(vec![egui::Event::PointerMoved(pos)]);
                frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                }]);
                assert!(frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default()
                }]));
            }
        }
        assert_eq!(
            presets
                .items()
                .iter()
                .map(|preset| preset.name.as_str())
                .collect::<Vec<_>>(),
            ["Zulu", "Alpha", "Middle"]
        );
        assert_eq!(presets.launch_preset().unwrap().name, "Middle");
    }

    #[test]
    fn parent_folder_preview_uses_captured_folder_and_blocks_unavailable_levels() {
        let mut context = context(&["photo.jpg"], &[]);
        context.dir = PathBuf::from("/Trips/Album");
        let mut rule = RenameRule {
            parent_affix: Some(crate::rename::ParentAffix::default()),
            ..Default::default()
        };
        let mut cached = None;
        let preview = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
        assert_eq!(preview.plans[0].to, "Album_photo.jpg");
        assert!(preview.rule_for_submit(true).is_some());
        rule.parent_affix.as_mut().unwrap().depth = 32;
        let preview = ValidatedBatchRename::cached(&mut cached, &context, rule);
        assert_eq!(preview.plans[0].status, PlanStatus::FolderUnavailable);
        assert!(preview.rule_for_submit(true).is_none());
    }

    #[test]
    fn date_preview_is_source_bound_and_blocks_missing_dates_before_submission() {
        let mut context = context(&["a.txt", "b.txt"], &[]);
        context
            .modified
            .insert("a.txt".into(), std::time::UNIX_EPOCH);
        context.modified.insert(
            "b.txt".into(),
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(86400),
        );
        let rule = RenameRule {
            date_stamp: Some(crate::rename::DateStamp::default()),
            ..Default::default()
        };
        let mut cached = None;
        let mut error = None;
        assert_eq!(
            ValidatedBatchRename::cached(&mut cached, &context, rule.clone()).plans[0].to,
            "1970-01-01_a.txt"
        );
        assert!(reorder_targets(&mut context, &mut cached, &mut error, 0, 1));
        assert_eq!(
            ValidatedBatchRename::cached(&mut cached, &context, rule.clone()).plans[0].to,
            "1970-01-02_b.txt"
        );
        context.modified.remove("a.txt");
        cached = None;
        let validation = ValidatedBatchRename::cached(&mut cached, &context, rule);
        assert!(validation.rule_for_submit(true).is_none());
        assert!(
            validation
                .block_reason
                .as_ref()
                .unwrap()
                .contains("date format")
        );
    }

    #[test]
    fn reset_rule_clears_edits_and_stale_validation_but_keeps_context_identity() {
        let mut state = BatchRenameState {
            name_list_import: NameListImport::default(),
            name_list_on: true,
            name_list_text: "Other.JPG".into(),
            confirm_preset_discard: false,
            parent_on: false,
            parent_depth: 1,
            parent_separator: "_".into(),
            parent_suffix: false,
            date_on: false,
            date_format: crate::rename::DateStamp::default().format,
            date_source: crate::rename::DateSource::Modified,
            photo_date_load: Default::default(),
            date_position: crate::rename::DatePosition::Prefix,
            context: context(&["Photo.JPG"], &[]),
            listing_generation: 42,
            remove_prefix: "backup_".into(),
            remove_suffix: ".old".into(),
            find: "(".into(),
            replace: "replacement".into(),
            extra_replacements: vec![crate::rename::ReplacementPair {
                find: "old".into(),
                replace: "new".into(),
            }],
            regex_mode: true,
            ignore_case: true,
            first_only: true,
            literal_replacement: true,
            trim_spaces: true,
            invalid_chars_on: true,
            invalid_chars_text: "_".into(),
            collapse_repeats: true,
            normalization: crate::rename::NameNormalization::Nfkd,
            character_target: crate::rename::CharacterTarget::WholeName,
            insert_text_on: true,
            insert_text: "draft".into(),
            insert_offset: 2,
            insert_from_end: true,
            insert_overwrite: true,
            range_action: crate::rename::RangeAction::Keep,
            remove_range_on: true,
            remove_offset: 2,
            remove_count: 3,
            remove_from_end: true,
            stem_limit_on: true,
            stem_limit: 2,
            replace_target: crate::rename::ReplaceTarget::Extension,
            prefix: "prefix".into(),
            suffix: "suffix".into(),
            case: crate::rename::CaseMode::Upper,
            extension_case: crate::rename::ExtensionCase::Lower,
            save_rename_log: false,
            batch_label_on: false,
            batch_label_suffix: false,
            batch_label_value: String::new(),
            numbering_on: true,
            number_by_camera: false,
            number_format: crate::rename::NumberFormat::UpperLetters,
            number_position: crate::rename::NumberPosition::BeforeName,
            num_start: -9,
            num_step: -2,
            num_pad: 6,
            preset_name: "draft".into(),
            preset_selected: Some("Saved preset".into()),
            preset_status: Some(Err("old status".into())),
            error: Some("old apply error".into()),
            preview_name_edit: None,
            add_target_query: String::new(),
            exclude_target_query: String::new(),
            scroll_nonce: 17,
            validation: None,
        };
        state.validation = Some(ValidatedBatchRename::build(&state.context, state.rule()));
        assert!(state.validation.as_ref().unwrap().regex_error.is_some());
        let range_rule = RenameRule {
            range_action: crate::rename::RangeAction::Keep,
            number_format: crate::rename::NumberFormat::LowerLetters,
            character_target: crate::rename::CharacterTarget::Extension,
            insert_text: Some(crate::rename::InsertText {
                text: "文".into(),
                offset: 3,
                from_end: true,
                overwrite: true,
            }),
            remove_range: Some(crate::rename::RemoveRange {
                offset: 4,
                count: 5,
                from_end: false,
            }),
            ..Default::default()
        };
        state.load_rule(&range_rule);
        assert_eq!(state.rule(), range_rule);
        assert_eq!(
            (
                state.remove_offset,
                state.remove_count,
                state.remove_from_end
            ),
            (4, 5, false)
        );
        state.reset_rule();
        assert_eq!(state.rule(), RenameRule::default());
        assert_eq!((state.num_start, state.num_step, state.num_pad), (1, 1, 2));
        assert_eq!(state.listing_generation, 42);
        assert_eq!(state.scroll_nonce, 17);
        assert_eq!(state.context.targets, vec!["Photo.JPG"]);
        assert!(state.preset_name.is_empty() && state.preset_selected.is_none());
        assert!(state.validation.is_none() && state.error.is_none());
        assert_eq!(state.preset_status, Some(Ok("Rule reset".into())));
        let rule = state.rule();
        let validation = ValidatedBatchRename::cached(&mut state.validation, &state.context, rule);
        assert_eq!(validation.plans[0].to, "Photo.JPG");
        assert!(validation.rule_for_submit(true).is_none());
        let preset = crate::rename_presets::Preset {
            name: "Opening".into(),
            rule: RenameRule {
                parent_affix: Some(crate::rename::ParentAffix::default()),
                prefix: "auto_".into(),
                ..Default::default()
            },
            at_launch: true,
        };
        state.error = Some("stale".into());
        state.load_launch_preset(&preset);
        assert_eq!(state.rule(), preset.rule);
        assert_eq!(state.context.targets, vec!["Photo.JPG"]);
        assert_eq!(state.preset_selected.as_deref(), Some("Opening"));
        assert!(state.validation.is_none() && state.error.is_none());
        let rule = state.rule();
        let validation = ValidatedBatchRename::cached(&mut state.validation, &state.context, rule);
        assert_eq!(validation.plans[0].to, "fixture_auto_Photo.JPG");
        state.reset_rule();
        assert_eq!(state.rule(), RenameRule::default());
    }

    #[test]
    fn range_action_changes_refresh_cached_proposals_and_submit_rules() {
        let context = context(&["abcdef.txt"], &[]);
        let mut cached = None;
        for (action, expected) in [
            (crate::rename::RangeAction::Remove, "adef.txt"),
            (crate::rename::RangeAction::Keep, "bc.txt"),
        ] {
            let rule = RenameRule {
                range_action: action,
                remove_range: Some(crate::rename::RemoveRange {
                    offset: 1,
                    count: 2,
                    from_end: false,
                }),
                ..Default::default()
            };
            let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
            assert_eq!(validation.plans[0].to, expected);
            assert_eq!(validation.rule_for_submit(true), Some(rule));
        }
    }

    #[test]
    fn counter_format_changes_refresh_cached_proposals_and_submit_rules() {
        let context = context(&["photo.txt"], &[]);
        let mut cached = None;
        for (format, expected) in [
            (crate::rename::NumberFormat::Decimal, "27.txt"),
            (crate::rename::NumberFormat::LowerLetters, "aa.txt"),
            (crate::rename::NumberFormat::UpperLetters, "AA.txt"),
        ] {
            let rule = RenameRule {
                number_format: format,
                numbering: Some(crate::rename::Numbering {
                    start: 27,
                    step: 1,
                    pad: 2,
                }),
                number_position: crate::rename::NumberPosition::CounterOnly,
                ..Default::default()
            };
            let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
            assert_eq!(validation.plans[0].to, expected);
            assert_eq!(validation.rule_for_submit(true), Some(rule));
        }
    }

    #[test]
    fn character_target_changes_refresh_cached_proposals_and_submit_rules() {
        let context = context(&["report.txt"], &[]);
        let mut cached = None;
        for (target, expected) in [
            (crate::rename::CharacterTarget::Stem, "report_.txt"),
            (crate::rename::CharacterTarget::Extension, "report.txt_"),
            (crate::rename::CharacterTarget::WholeName, "report_.txt"),
        ] {
            let rule = RenameRule {
                character_target: target,
                insert_text: Some(crate::rename::InsertText {
                    text: "_".into(),
                    offset: 6,
                    from_end: false,
                    overwrite: false,
                }),
                ..Default::default()
            };
            let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
            assert_eq!(validation.plans[0].to, expected);
            assert_eq!(validation.rule_for_submit(true), Some(rule));
        }
    }

    #[test]
    fn insertion_rebuilds_cached_proposal_and_submission_for_each_mode() {
        let context = context(&["abcdef.txt"], &[]);
        let mut cached = None;
        for (from_end, overwrite, text, expected) in [
            (false, false, "X", "aXbcdef.txt"),
            (false, true, "Y", "aYcdef.txt"),
            (true, true, "X", "abcdeX.txt"),
        ] {
            let rule = RenameRule {
                insert_text: Some(crate::rename::InsertText {
                    text: text.into(),
                    offset: 1,
                    from_end,
                    overwrite,
                }),
                ..Default::default()
            };
            let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
            assert_eq!(validation.plans[0].to, expected);
            assert_eq!(validation.rule_for_submit(true), Some(rule));
        }
        let validation = ValidatedBatchRename::cached(&mut cached, &context, RenameRule::default());
        assert_eq!(validation.plans[0].to, "abcdef.txt");
        assert!(validation.rule_for_submit(true).is_none());
    }

    #[test]
    fn removal_range_rebuilds_preview_and_submission_after_edge_changes() {
        let context = context(&["abcdef.txt"], &[]);
        let mut cached = None;
        for (from_end, expected) in [(false, "adef.txt"), (true, "abcf.txt")] {
            let rule = RenameRule {
                remove_range: Some(crate::rename::RemoveRange {
                    offset: 1,
                    count: 2,
                    from_end,
                }),
                ..Default::default()
            };
            let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
            assert_eq!(validation.plans[0].to, expected);
            assert_eq!(validation.rule_for_submit(true), Some(rule));
        }
        let validation = ValidatedBatchRename::cached(&mut cached, &context, RenameRule::default());
        assert_eq!(validation.plans[0].to, "abcdef.txt");
        assert!(validation.rule_for_submit(true).is_none());
    }

    #[test]
    fn stem_limit_rebuilds_cached_submission_preview() {
        let context = context(&["abcdef.txt"], &[]);
        let mut cached = None;
        let rule = RenameRule {
            stem_limit: Some(2),
            ..Default::default()
        };
        let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
        assert_eq!(validation.plans[0].to, "ab.txt");
        assert_eq!(validation.rule_for_submit(true), Some(rule));
        let validation = ValidatedBatchRename::cached(&mut cached, &context, RenameRule::default());
        assert_eq!(validation.plans[0].to, "abcdef.txt");
        assert!(validation.rule_for_submit(true).is_none());
    }

    #[test]
    fn removing_affixes_rebuilds_cached_submission_preview() {
        let context = context(&["backup_photo.jpg.old"], &[]);
        let mut cached = None;
        let rule = RenameRule {
            remove_prefix: "backup_".into(),
            remove_suffix: ".old".into(),
            ..Default::default()
        };
        let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
        assert_eq!(validation.plans[0].to, "photo.jpg");
        assert_eq!(validation.rule_for_submit(true), Some(rule));
        let validation = ValidatedBatchRename::cached(&mut cached, &context, RenameRule::default());
        assert_eq!(validation.plans[0].to, "backup_photo.jpg.old");
        assert!(validation.rule_for_submit(true).is_none());
    }

    #[test]
    fn normalization_rebuilds_cached_submission_preview() {
        let context = context(&["cafe\u{301}.txt"], &[]);
        let mut cached = None;
        let rule = RenameRule {
            normalization: crate::rename::NameNormalization::Nfc,
            ..Default::default()
        };
        let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
        assert_eq!(validation.plans[0].to, "café.txt");
        assert_eq!(validation.rule_for_submit(true), Some(rule));
        let validation = ValidatedBatchRename::cached(&mut cached, &context, RenameRule::default());
        assert_eq!(validation.plans[0].to, "cafe\u{301}.txt");
        assert!(validation.rule_for_submit(true).is_none());
    }

    #[test]
    fn collapse_repeats_rebuilds_cached_submission_preview() {
        let context = context(&["report___final--v22.txt"], &[]);
        let mut cached = None;
        let rule = RenameRule {
            collapse_repeats: true,
            ..Default::default()
        };
        let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
        assert_eq!(validation.plans[0].to, "report_final-v22.txt");
        assert_eq!(validation.rule_for_submit(true), Some(rule));
        let validation = ValidatedBatchRename::cached(&mut cached, &context, RenameRule::default());
        assert_eq!(validation.plans[0].to, "report___final--v22.txt");
        assert!(validation.rule_for_submit(true).is_none());
    }

    #[test]
    fn trim_spaces_rebuilds_preview_and_round_trips_state() {
        let context = context(&[" Photo.JPG "], &[]);
        let mut cached = None;
        let rule = RenameRule {
            trim_spaces: true,
            ..Default::default()
        };
        let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
        assert_eq!(validation.plans[0].to, "Photo.JPG");
        assert_eq!(validation.rule_for_submit(true), Some(rule));
        let validation = ValidatedBatchRename::cached(&mut cached, &context, RenameRule::default());
        assert_eq!(validation.plans[0].to, " Photo.JPG ");
        assert!(validation.rule_for_submit(true).is_none());
    }

    #[test]
    fn number_position_rebuilds_cached_plan_before_submission() {
        let context = context(&["Photo.JPG"], &[]);
        let mut cached = None;
        for (number_position, expected) in [
            (crate::rename::NumberPosition::BeforeName, "03Photo.JPG"),
            (crate::rename::NumberPosition::AfterName, "Photo03.JPG"),
            (crate::rename::NumberPosition::CounterOnly, "03.JPG"),
        ] {
            let rule = RenameRule {
                number_position,
                numbering: Some(crate::rename::Numbering {
                    start: 3,
                    step: 1,
                    pad: 2,
                }),
                ..Default::default()
            };
            let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
            assert_eq!(validation.plans[0].to, expected);
            assert_eq!(validation.rule_for_submit(true), Some(rule));
        }
    }

    #[test]
    fn signed_numbering_rebuilds_cached_preview_and_preserves_step_in_state() {
        let context = context(&["item.txt"], &[]);
        let mut cached = None;
        for (start, step, expected) in [
            (3, -2, "item03.txt"),
            (-1, -2, "item-1.txt"),
            (-1, 0, "item-1.txt"),
        ] {
            let rule = RenameRule {
                numbering: Some(crate::rename::Numbering {
                    start,
                    step,
                    pad: 2,
                }),
                ..Default::default()
            };
            let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
            assert_eq!(validation.plans[0].to, expected);
            assert_eq!(validation.rule_for_submit(true), Some(rule));
        }
    }

    #[test]
    fn batch_add_filters_support_literal_names_and_explicit_masks() {
        use super::batch_add_candidates;

        let temp = crate::testutil::TempDir::new();
        for name in [
            "photo.JPG",
            "photo.jpg.bak",
            "literal[1].jpg",
            "already.jpg",
        ] {
            temp.file(name, "fixture");
        }
        let mut panel = crate::panel::PanelState::new(temp.path().to_path_buf());
        panel.refresh();
        let included = ["already.jpg".to_owned()];
        let names = |query| {
            batch_add_candidates(panel.entries(), &included, query).map(|matches| {
                matches
                    .into_iter()
                    .map(|entry| entry.name.as_str())
                    .collect::<Vec<_>>()
            })
        };
        let mut matches = names("glob:*.jpg").unwrap();
        matches.sort_unstable();
        assert_eq!(matches, ["literal[1].jpg", "photo.JPG"]);
        assert_eq!(names("[1]").unwrap(), ["literal[1].jpg"]);
        assert!(names("glob:[").is_err());
        assert!(names("glob:").is_err());
    }

    #[test]
    fn appending_listed_items_uses_listing_order_and_captures_metadata_once() {
        use super::append_batch_targets;

        let temp = crate::testutil::TempDir::new();
        temp.file("first.txt", "first");
        temp.file("extra-b.txt", "four");
        temp.file("extra-a.txt", "a");
        let mut panel = crate::panel::PanelState::new(temp.path().to_path_buf());
        panel.refresh();
        let mut context = context(&["first.txt"], &["extra-a.txt", "extra-b.txt"]);
        assert_eq!(
            append_batch_targets(&mut context, &panel, &["extra-a.txt"]),
            0
        );
        context.dir = temp.path().to_path_buf();
        let expected: Vec<_> = panel
            .entries()
            .iter()
            .filter(|entry| entry.name.starts_with("extra-"))
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(
            append_batch_targets(
                &mut context,
                &panel,
                &[
                    "extra-b.txt",
                    "first.txt",
                    "missing.txt",
                    "extra-a.txt",
                    "extra-a.txt"
                ]
            ),
            2
        );
        assert_eq!(&context.targets[1..], expected);
        assert_eq!(
            append_batch_targets(&mut context, &panel, &["extra-a.txt"]),
            0
        );
        assert_eq!(context.sizes.get("extra-b.txt"), Some(&4));
        assert!(context.existing.contains("extra-a.txt"));
    }

    #[test]
    fn excluding_matches_preserves_manual_names_and_sibling_collisions() {
        use super::{batch_name_filter, exclude_matching_targets};

        let mut context = context(&["a.JPG", "b.txt", "c.jpg", "d.txt"], &[]);
        let filter = batch_name_filter("glob:*.jpg").unwrap();
        let matching: Vec<_> = context
            .targets
            .iter()
            .map(|name| filter(name, &name.to_lowercase()))
            .collect();
        assert!(exclude_matching_targets(&mut context, Some("too-short"), &matching).is_err());
        assert_eq!(context.targets.len(), 4);
        let names = exclude_matching_targets(
            &mut context,
            Some("new-a.jpg\nnew-b.txt\nnew-c.jpg\nnew-d.txt"),
            &matching,
        )
        .unwrap();
        assert_eq!(context.targets, ["b.txt", "d.txt"]);
        assert_eq!(names.as_deref(), Some("new-b.txt\nnew-d.txt"));
        assert!(context.existing.contains("a.JPG") && context.existing.contains("c.jpg"));
    }

    #[test]
    fn excluded_target_remains_a_sibling_and_last_exclusion_empties_the_batch() {
        let mut context = context(&["a.txt", "b.txt", "folder"], &["folder"]);
        let rule = RenameRule {
            extra_replacements: vec![
                crate::rename::ReplacementPair {
                    find: "a".into(),
                    replace: "tmp".into(),
                },
                crate::rename::ReplacementPair {
                    find: "b".into(),
                    replace: "a".into(),
                },
                crate::rename::ReplacementPair {
                    find: "tmp".into(),
                    replace: "b".into(),
                },
            ],
            ..Default::default()
        };
        let mut cache = Some(ValidatedBatchRename::build(&context, rule.clone()));
        let mut error = Some("stale".into());
        assert!(cache.as_ref().unwrap().applicable);
        assert!(!exclude_target(
            &mut context,
            None,
            &mut cache,
            &mut error,
            3
        ));
        assert!(cache.is_some());
        assert!(error.is_some());
        assert!(exclude_target(
            &mut context,
            None,
            &mut cache,
            &mut error,
            0
        ));
        assert!(cache.is_none());
        assert!(error.is_none());
        assert!(context.existing.contains("a.txt"));
        let validation = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
        assert_eq!(validation.plans[0].from, "b.txt");
        assert_eq!(validation.plans[0].to, "a.txt");
        assert_eq!(validation.plans[0].status, PlanStatus::Collision);
        assert!(validation.rule_for_submit(true).is_none());
        assert!(exclude_target(
            &mut context,
            None,
            &mut cache,
            &mut error,
            1
        ));
        assert!(!context.dirs.contains("folder"));
        assert!(context.existing.contains("folder"));
        assert!(exclude_target(
            &mut context,
            None,
            &mut cache,
            &mut error,
            0
        ));
        assert!(context.targets.is_empty());
        assert!(!ValidatedBatchRename::cached(&mut cache, &context, rule).applicable);
    }

    #[test]
    fn refreshing_the_listing_reclassifies_a_target_that_became_a_folder() {
        let mut context = context(&["a.txt", "b.txt"], &[]);
        context.dirs = ["a.txt".to_string()].into_iter().collect();
        let mut generation = 1;

        let changed = refresh_existing_names(
            &mut context,
            &mut generation,
            &PathBuf::from("/fixture"),
            2,
            ["a.txt".to_string(), "b.txt".to_string()]
                .into_iter()
                .collect(),
            ["b.txt".to_string()].into_iter().collect(),
        );

        assert!(changed);
        assert_eq!(generation, 2);
        assert_eq!(
            context.dirs,
            ["b.txt".to_string()].into_iter().collect(),
            "a folder replaced by a file must lose the folder rule"
        );

        let changed = refresh_existing_names(
            &mut context,
            &mut generation,
            &PathBuf::from("/fixture"),
            3,
            ["a.txt".to_string(), "b.txt".to_string()]
                .into_iter()
                .collect(),
            ["a.txt".to_string()].into_iter().collect(),
        );
        assert!(changed);
        assert_eq!(
            context.dirs,
            ["a.txt".to_string()].into_iter().collect(),
            "a file replaced by a folder must gain the folder rule"
        );
    }

    #[test]
    fn excluding_one_row_keeps_the_name_list_aligned_with_the_remaining_targets() {
        let mut context = context(&["a.txt", "b.txt", "c.txt"], &[]);
        let mut cache = None;
        let mut error = None;
        let mut name_list = Some("first\nsecond\nthird".to_string());

        assert!(exclude_target(
            &mut context,
            name_list.as_mut(),
            &mut cache,
            &mut error,
            1
        ));

        assert_eq!(context.targets, ["a.txt", "c.txt"]);
        assert_eq!(name_list.as_deref(), Some("first\nthird"));
        assert!(error.is_none());
    }

    #[test]
    fn excluding_a_row_with_a_desynced_name_list_reports_instead_of_reassigning_names() {
        let mut context = context(&["a.txt", "b.txt"], &[]);
        let mut cache = None;
        let mut error = None;
        let mut name_list = Some("only-one".to_string());

        assert!(!exclude_target(
            &mut context,
            name_list.as_mut(),
            &mut cache,
            &mut error,
            0
        ));

        assert_eq!(context.targets, ["a.txt", "b.txt"]);
        assert_eq!(name_list.as_deref(), Some("only-one"));
        assert!(
            error.unwrap().contains("Match the name list"),
            "the batch must not silently reassign names"
        );
    }

    #[test]
    fn excluding_a_target_compacts_numbering_and_preserves_remaining_order() {
        let mut context = context(&["a.txt", "b.md", "c.txt"], &[]);
        let rule = RenameRule {
            numbering: Some(crate::rename::Numbering {
                start: 10,
                step: 2,
                pad: 2,
            }),
            number_position: crate::rename::NumberPosition::CounterOnly,
            ..Default::default()
        };
        let mut cache = Some(ValidatedBatchRename::build(&context, rule.clone()));
        let mut error = None;
        assert_eq!(cache.as_ref().unwrap().plans[2].to, "14.txt");
        assert!(exclude_target(
            &mut context,
            None,
            &mut cache,
            &mut error,
            1
        ));
        let rebuilt = ValidatedBatchRename::cached(&mut cache, &context, rule);
        assert_eq!(
            rebuilt
                .plans
                .iter()
                .map(|plan| (plan.from.as_str(), plan.to.as_str()))
                .collect::<Vec<_>>(),
            vec![("a.txt", "10.txt"), ("c.txt", "12.txt")]
        );
        assert!(context.existing.contains("b.md"));
        assert!(rebuilt.applicable);
    }

    #[test]
    fn dragging_at_preview_edge_scrolls_only_for_the_current_batch() {
        use super::{RenameTargetDrag, scroll_rename_drag};

        let ctx = egui::Context::default();
        let targets = vec!["first.txt".to_string()];
        let mut pointer = egui::Pos2::ZERO;
        let mut offset = 0.0;
        let mut draw = |events, dialog| {
            let output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    let area = egui::ScrollArea::vertical()
                        .max_height(100.0)
                        .show(ui, |ui| {
                            ui.allocate_space(egui::vec2(160.0, 500.0));
                        });
                    pointer =
                        egui::pos2(area.inner_rect.center().x, area.inner_rect.bottom() - 2.0);
                    scroll_rename_drag(ui, &area, dialog, &targets);
                    offset = egui::scroll_area::State::load(ui.ctx(), area.id)
                        .unwrap()
                        .offset
                        .y;
                },
            );
            crate::testutil::discard_egui_output(output);
            (pointer, offset)
        };
        let (edge, initial) = draw(vec![], 7);
        assert_eq!(initial, 0.0);
        egui::DragAndDrop::set_payload(
            &ctx,
            RenameTargetDrag {
                dialog: 7,
                index: 0,
                name: targets[0].clone(),
            },
        );
        let (_, stale) = draw(
            vec![
                egui::Event::PointerMoved(edge),
                egui::Event::PointerButton {
                    pos: edge,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            8,
        );
        assert_eq!(stale, 0.0);
        let (_, moved) = draw(vec![egui::Event::PointerMoved(edge)], 7);
        assert!(moved > 0.0);
    }

    #[test]
    fn drag_reorder_inserts_at_the_boundary_and_preserves_intermediate_order() {
        use super::rename_drop_index;

        let mut context = context(&["a.txt", "b.txt", "c.txt", "d.txt"], &[]);
        let mut cache = None;
        let mut error = None;
        let after_last = rename_drop_index(0, 3, true);
        assert!(reorder_targets(
            &mut context,
            &mut cache,
            &mut error,
            0,
            after_last
        ));
        assert_eq!(context.targets, ["b.txt", "c.txt", "d.txt", "a.txt"]);
        let before_first = rename_drop_index(3, 0, false);
        assert!(reorder_targets(
            &mut context,
            &mut cache,
            &mut error,
            3,
            before_first
        ));
        assert_eq!(context.targets, ["a.txt", "b.txt", "c.txt", "d.txt"]);
        assert_eq!(rename_drop_index(1, 2, false), 1);
    }

    #[test]
    fn batch_extension_order_groups_case_variants_and_keeps_unsuffixed_rows_last() {
        use super::{BatchTargetOrder, order_batch_targets};

        let mut context = context(
            &[
                "folder.mp3",
                "z.TXT",
                ".profile",
                "music.mp3",
                "a.txt",
                "trailing.",
            ],
            &[],
        );
        context.dirs.insert("folder.mp3".to_owned());
        let mut cache = None;
        let mut error = None;
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::ExtensionAscending,
        );
        assert_eq!(
            context.targets,
            [
                "music.mp3",
                "z.TXT",
                "a.txt",
                "folder.mp3",
                ".profile",
                "trailing."
            ]
        );
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::ExtensionDescending,
        );
        assert_eq!(
            context.targets,
            [
                "z.TXT",
                "a.txt",
                "music.mp3",
                "folder.mp3",
                ".profile",
                "trailing."
            ]
        );

        let rule = RenameRule {
            numbering: Some(crate::rename::Numbering {
                start: 1,
                step: 1,
                pad: 2,
            }),
            number_position: crate::rename::NumberPosition::CounterOnly,
            ..Default::default()
        };
        let preview = ValidatedBatchRename::cached(&mut cache, &context, rule);
        assert_eq!(preview.plans[0].to, "01.TXT");
        assert_eq!(preview.plans[2].to, "03.mp3");
    }

    #[test]
    fn batch_shuffle_keeps_target_membership_and_numbers_in_preview_order() {
        use super::{BatchTargetOrder, order_batch_targets};

        let names = ["alpha.txt", "beta.txt", "gamma.txt", "delta.txt"];
        let mut context = context(&names, &["other.txt"]);
        let existing = context.existing.clone();
        let rule = RenameRule {
            numbering: Some(crate::rename::Numbering {
                start: 1,
                step: 1,
                pad: 2,
            }),
            number_position: crate::rename::NumberPosition::CounterOnly,
            ..Default::default()
        };
        let mut cache = Some(ValidatedBatchRename::build(&context, rule.clone()));
        let mut error = Some("old error".to_owned());

        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::Shuffle,
        );
        assert!(cache.is_none() && error.is_none());
        let mut actual = context.targets.clone();
        actual.sort();
        let mut expected = names;
        expected.sort();
        assert_eq!(actual, expected);
        assert_eq!(context.existing, existing);

        let preview = ValidatedBatchRename::cached(&mut cache, &context, rule);
        assert!(preview.applicable);
        for (index, (plan, name)) in preview.plans.iter().zip(&context.targets).enumerate() {
            assert_eq!(&plan.from, name);
            assert_eq!(plan.to, format!("{:02}.txt", index + 1));
        }
    }

    #[test]
    fn batch_size_order_preserves_ties_and_distinguishes_zero_from_unknown() {
        use super::{BatchTargetOrder, order_batch_targets};

        let mut context = context(
            &["unknown", "big.txt", "tie.txt", "zero.txt", "small.txt"],
            &[],
        );
        context.sizes.extend([
            ("big.txt".into(), 200),
            ("tie.txt".into(), 1),
            ("zero.txt".into(), 0),
            ("small.txt".into(), 1),
        ]);
        let mut cache = None;
        let mut error = None;
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::SmallestFirst,
        );
        assert_eq!(
            context.targets,
            ["zero.txt", "tie.txt", "small.txt", "big.txt", "unknown"]
        );
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::LargestFirst,
        );
        assert_eq!(
            context.targets,
            ["big.txt", "tie.txt", "small.txt", "zero.txt", "unknown"]
        );
    }

    #[test]
    fn batch_start_stamp_is_shared_and_independent_of_file_metadata() {
        use crate::rename::{DateSource, DateStamp};

        let mut context = context(&["first.txt", "second.txt"], &[]);
        context.opened_at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(86400);
        context
            .modified
            .insert("first.txt".into(), std::time::UNIX_EPOCH);
        let rule = RenameRule {
            date_stamp: Some(DateStamp {
                source: DateSource::BatchStart,
                ..Default::default()
            }),
            ..Default::default()
        };
        let preview = ValidatedBatchRename::build(&context, rule.clone());
        let rebuilt = ValidatedBatchRename::build(&context, rule);
        assert_eq!(preview.plans, rebuilt.plans);
        assert_eq!(preview.plans[0].to, "1970-01-02_first.txt");
        assert_eq!(preview.plans[1].to, "1970-01-02_second.txt");
    }

    #[test]
    fn missing_photo_dates_are_excludable_only_after_current_items_were_checked() {
        use super::{PhotoDateLoad, exclude_matching_targets};

        let mut context = context(&["without.jpg", "with.jpg"], &[]);
        let mut loader = PhotoDateLoad::default();
        assert!(loader.missing_targets(&context).is_none());
        loader
            .checked_targets
            .extend(context.targets.iter().cloned());
        context
            .photo_dates
            .insert("with.jpg".into(), std::time::UNIX_EPOCH);
        let matching = loader.missing_targets(&context).unwrap();
        assert_eq!(matching, [true, false]);
        let names =
            exclude_matching_targets(&mut context, Some("one.jpg\ntwo.jpg"), &matching).unwrap();
        assert_eq!(names.as_deref(), Some("two.jpg"));
        assert_eq!(context.targets, ["with.jpg"]);
        assert!(context.existing.contains("without.jpg"));
        context.targets.push("new.jpg".into());
        assert!(loader.missing_targets(&context).is_none());
    }

    #[test]
    fn photo_date_preview_shows_fractions_and_distinguishes_unread_items() {
        use super::photo_date_preview_text;
        use std::time::{Duration, UNIX_EPOCH};

        assert_eq!(
            photo_date_preview_text(Some(UNIX_EPOCH + Duration::from_millis(1_025)), true),
            "1970-01-01 00:00:01.025"
        );
        assert_eq!(photo_date_preview_text(None, true), "No photo date");
        assert_eq!(photo_date_preview_text(None, false), "Photo date not read");
    }

    #[test]
    fn camera_model_order_groups_case_variants_and_preserves_shot_order() {
        use super::{BatchTargetOrder, order_batch_targets};

        let mut context = context(&["unknown.jpg", "a2.jpg", "b1.jpg", "a1.jpg"], &[]);
        context.camera_models.extend([
            ("a2.jpg".into(), "camera a".into()),
            ("b1.jpg".into(), "Camera B".into()),
            ("a1.jpg".into(), "Camera A".into()),
        ]);
        let mut cache = None;
        let mut error = None;
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::CameraModelAscending,
        );
        assert_eq!(
            context.targets,
            ["a2.jpg", "a1.jpg", "b1.jpg", "unknown.jpg"]
        );
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::CameraModelDescending,
        );
        assert_eq!(
            context.targets,
            ["b1.jpg", "a2.jpg", "a1.jpg", "unknown.jpg"]
        );
    }

    #[test]
    fn camera_counter_groups_interleaved_models_without_reordering_name_seeds() {
        let mut context = context(
            &["a1.jpg", "b1.jpg", "unknown.jpg", "a2.jpg", "other.jpg"],
            &[],
        );
        let mut rule = RenameRule {
            name_list: Some("first.jpg\nsecond.jpg\nthird.jpg\nfourth.jpg\nfifth.jpg".into()),
            numbering: Some(crate::rename::Numbering {
                start: 7,
                step: 2,
                pad: 2,
            }),
            number_by_camera: true,
            ..Default::default()
        };
        assert!(!ValidatedBatchRename::build(&context, rule.clone()).applicable);
        context.camera_models.extend([
            ("a1.jpg".into(), "Camera A".into()),
            ("b1.jpg".into(), "Camera B".into()),
            ("a2.jpg".into(), "camera a".into()),
        ]);

        let preview = ValidatedBatchRename::build(&context, rule.clone());
        assert!(preview.applicable);
        let names: Vec<_> = preview.plans.iter().map(|plan| plan.to.as_str()).collect();
        assert_eq!(
            names,
            [
                "first07.jpg",
                "second07.jpg",
                "third07.jpg",
                "fourth09.jpg",
                "fifth09.jpg"
            ]
        );

        let saved = serde_json::to_string(&rule).unwrap();
        assert_eq!(serde_json::from_str::<RenameRule>(&saved).unwrap(), rule);
        rule.number_by_camera = false;
        let preview = ValidatedBatchRename::build(&context, rule);
        assert_eq!(preview.plans[3].to, "fourth13.jpg");
    }

    #[test]
    fn photo_order_uses_exif_snapshot_without_enabling_a_date_stamp() {
        use super::{BatchTargetOrder, order_batch_targets};
        use std::time::{Duration, UNIX_EPOCH};

        let mut context = context(&["no-exif.jpg", "later.jpg", "early.jpg"], &[]);
        context.photo_dates.extend([
            ("later.jpg".into(), UNIX_EPOCH + Duration::from_millis(1250)),
            ("early.jpg".into(), UNIX_EPOCH + Duration::from_millis(1025)),
        ]);
        let mut cache = None;
        let mut error = None;
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::OldestPhotoFirst,
        );
        assert_eq!(context.targets, ["early.jpg", "later.jpg", "no-exif.jpg"]);
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::NewestPhotoFirst,
        );
        assert_eq!(context.targets, ["later.jpg", "early.jpg", "no-exif.jpg"]);

        let rule = RenameRule {
            numbering: Some(crate::rename::Numbering {
                start: 1,
                step: 1,
                pad: 2,
            }),
            number_position: crate::rename::NumberPosition::CounterOnly,
            ..Default::default()
        };
        let preview = ValidatedBatchRename::cached(&mut cache, &context, rule);
        assert!(preview.applicable);
        assert_eq!(preview.plans[0].to, "01.jpg");
        assert_eq!(preview.plans[2].to, "03.jpg");
    }

    #[test]
    fn access_time_controls_both_batch_order_and_date_preview() {
        use super::{BatchTargetOrder, order_batch_targets};
        use crate::rename::{DateSource, DateStamp};
        use std::time::{Duration, UNIX_EPOCH};

        let mut context = context(&["missing.txt", "first.txt", "second.txt"], &[]);
        context.modified.insert("missing.txt".into(), UNIX_EPOCH);
        context.accessed.extend([
            ("first.txt".into(), UNIX_EPOCH + Duration::from_secs(86400)),
            (
                "second.txt".into(),
                UNIX_EPOCH + Duration::from_secs(172800),
            ),
        ]);
        let mut cache = None;
        let mut error = None;
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::NewestAccessedFirst,
        );
        assert_eq!(context.targets, ["second.txt", "first.txt", "missing.txt"]);
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::OldestAccessedFirst,
        );
        assert_eq!(context.targets, ["first.txt", "second.txt", "missing.txt"]);
        let rule = RenameRule {
            date_stamp: Some(DateStamp {
                source: DateSource::Accessed,
                ..Default::default()
            }),
            ..Default::default()
        };
        let preview = ValidatedBatchRename::build(&context, rule);
        assert_eq!(preview.plans[0].to, "1970-01-02_first.txt");
        assert_eq!(preview.plans[1].to, "1970-01-03_second.txt");
        assert_eq!(preview.plans[2].status, PlanStatus::DateUnavailable);
    }

    #[test]
    fn creation_stamp_preview_does_not_fall_back_to_modification_time() {
        use crate::rename::{DateSource, DateStamp};

        let mut context = context(&["first.txt", "second.txt"], &[]);
        let epoch = std::time::UNIX_EPOCH;
        context
            .modified
            .extend([("first.txt".into(), epoch), ("second.txt".into(), epoch)]);
        context.created.insert(
            "first.txt".into(),
            epoch + std::time::Duration::from_secs(86400),
        );
        let rule = RenameRule {
            date_stamp: Some(DateStamp {
                format: "%Y-%m-%d_".into(),
                source: DateSource::Created,
                ..Default::default()
            }),
            ..Default::default()
        };
        let preview = ValidatedBatchRename::build(&context, rule);
        assert_eq!(preview.plans[0].to, "1970-01-02_first.txt");
        assert_eq!(preview.plans[1].status, PlanStatus::DateUnavailable);
        assert!(!preview.applicable);
    }

    #[test]
    fn batch_creation_order_uses_creation_times_and_preserves_missing_and_tied_rows() {
        use super::{BatchTargetOrder, order_batch_targets};
        use std::time::{Duration, UNIX_EPOCH};

        let early = UNIX_EPOCH + Duration::from_secs(10);
        let late = UNIX_EPOCH + Duration::from_secs(20);
        let mut context = context(&["unknown", "new.txt", "old-b.txt", "old-a.txt"], &[]);
        context.created.extend([
            ("new.txt".into(), late),
            ("old-b.txt".into(), early),
            ("old-a.txt".into(), early),
        ]);
        context
            .modified
            .extend([("unknown".into(), early), ("new.txt".into(), early)]);
        let mut cache = None;
        let mut error = None;
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::OldestCreatedFirst,
        );
        assert_eq!(
            context.targets,
            ["old-b.txt", "old-a.txt", "new.txt", "unknown"]
        );
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::NewestCreatedFirst,
        );
        assert_eq!(
            context.targets,
            ["new.txt", "old-b.txt", "old-a.txt", "unknown"]
        );

        let rule = RenameRule {
            numbering: Some(crate::rename::Numbering {
                start: 1,
                step: 1,
                pad: 2,
            }),
            number_position: crate::rename::NumberPosition::CounterOnly,
            ..Default::default()
        };
        let preview = ValidatedBatchRename::cached(&mut cache, &context, rule);
        assert_eq!(
            (preview.plans[0].from.as_str(), preview.plans[0].to.as_str()),
            ("new.txt", "01.txt")
        );
        assert_eq!(preview.plans[3].from, "unknown");
    }

    #[test]
    fn batch_modified_order_preserves_ties_and_places_missing_dates_last() {
        use super::{BatchTargetOrder, order_batch_targets};
        use std::time::{Duration, UNIX_EPOCH};

        let mut context = context(&["unknown", "new.txt", "old-b.txt", "old-a.txt"], &[]);
        context.modified.extend([
            ("new.txt".into(), UNIX_EPOCH + Duration::from_secs(20)),
            ("old-b.txt".into(), UNIX_EPOCH + Duration::from_secs(10)),
            ("old-a.txt".into(), UNIX_EPOCH + Duration::from_secs(10)),
        ]);
        let mut cache = None;
        let mut error = None;
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::OldestFirst,
        );
        assert_eq!(
            context.targets,
            ["old-b.txt", "old-a.txt", "new.txt", "unknown"]
        );
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::NewestFirst,
        );
        assert_eq!(
            context.targets,
            ["new.txt", "old-b.txt", "old-a.txt", "unknown"]
        );

        let rule = RenameRule {
            numbering: Some(crate::rename::Numbering {
                start: 1,
                step: 1,
                pad: 2,
            }),
            number_position: crate::rename::NumberPosition::CounterOnly,
            ..Default::default()
        };
        let preview = ValidatedBatchRename::cached(&mut cache, &context, rule);
        assert_eq!(preview.plans[0].to, "01.txt");
        assert_eq!(preview.plans[3].to, "04");
    }

    #[test]
    fn batch_order_uses_natural_names_and_rebuilds_numbering() {
        use super::{BatchTargetOrder, order_batch_targets};

        let mut context = context(&["file10.txt", "file2.txt", "file1.txt"], &[]);
        let existing = context.existing.clone();
        let rule = RenameRule {
            numbering: Some(crate::rename::Numbering {
                start: 1,
                step: 1,
                pad: 2,
            }),
            number_position: crate::rename::NumberPosition::CounterOnly,
            ..Default::default()
        };
        let mut cache = Some(ValidatedBatchRename::build(&context, rule.clone()));
        let mut error = Some("stale".to_owned());
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::NameAscending,
        );
        assert!(cache.is_none() && error.is_none());
        let preview = ValidatedBatchRename::cached(&mut cache, &context, rule);
        assert_eq!(preview.plans[0].from, "file1.txt");
        assert_eq!(preview.plans[1].from, "file2.txt");
        assert_eq!(preview.plans[1].to, "02.txt");
        assert_eq!(preview.plans[2].from, "file10.txt");

        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::NameDescending,
        );
        assert_eq!(context.targets, ["file10.txt", "file2.txt", "file1.txt"]);
        order_batch_targets(
            &mut context,
            &mut cache,
            &mut error,
            BatchTargetOrder::Reverse,
        );
        assert_eq!(context.targets, ["file1.txt", "file2.txt", "file10.txt"]);
        assert_eq!(context.existing, existing);
    }

    #[test]
    fn reordered_targets_invalidate_cached_numbering_without_changing_membership() {
        let mut context = context(&["photo.txt", "notes.md", "folder"], &["folder"]);
        let original_existing = context.existing.clone();
        let original_dirs = context.dirs.clone();
        let rule = RenameRule {
            numbering: Some(crate::rename::Numbering {
                start: 1,
                step: 1,
                pad: 2,
            }),
            number_position: crate::rename::NumberPosition::CounterOnly,
            ..Default::default()
        };
        let mut cache = Some(ValidatedBatchRename::build(&context, rule.clone()));
        let mut error = Some("stale".into());
        assert_eq!(cache.as_ref().unwrap().plans[0].to, "01.txt");
        assert!(!reorder_targets(&mut context, &mut cache, &mut error, 0, 0));
        assert!(!reorder_targets(&mut context, &mut cache, &mut error, 3, 0));
        assert!(cache.is_some());
        assert!(error.is_some());
        assert!(reorder_targets(&mut context, &mut cache, &mut error, 0, 1));
        assert!(cache.is_none());
        assert!(error.is_none());
        let reordered = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
        assert_eq!(
            reordered
                .plans
                .iter()
                .map(|plan| (plan.from.as_str(), plan.to.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("notes.md", "01.md"),
                ("photo.txt", "02.txt"),
                ("folder", "03")
            ]
        );
        assert_eq!(reordered.rule_for_submit(true), Some(rule.clone()));
        assert_eq!(context.existing, original_existing);
        assert_eq!(context.dirs, original_dirs);
        assert!(reorder_targets(&mut context, &mut cache, &mut error, 1, 0));
        assert_eq!(
            ValidatedBatchRename::cached(&mut cache, &context, rule).plans[0].to,
            "01.txt"
        );
    }

    #[test]
    fn reordered_replacement_chain_revalidates_preview_and_submitted_order() {
        let context = context(&["TXT.txt"], &[]);
        let mut cache = None;
        let mut rule = RenameRule {
            extra_replacements: vec![
                crate::rename::ReplacementPair {
                    find: "TXT".into(),
                    replace: "Doc".into(),
                },
                crate::rename::ReplacementPair {
                    find: "Doc".into(),
                    replace: "Final".into(),
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            ValidatedBatchRename::cached(&mut cache, &context, rule.clone()).plans[0].to,
            "Final.txt"
        );
        rule.extra_replacements.swap(0, 1);
        let reversed = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
        assert_eq!(reversed.plans[0].to, "Doc.txt");
        assert_eq!(reversed.rule_for_submit(true), Some(rule.clone()));
        assert_eq!(
            serde_json::from_str::<RenameRule>(&serde_json::to_string(&rule).unwrap()).unwrap(),
            rule
        );
        rule.extra_replacements.swap(1, 0);
        let restored = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
        assert_eq!(restored.plans[0].to, "Final.txt");
        assert_eq!(restored.rule_for_submit(true), Some(rule));
    }

    #[test]
    fn replacement_chain_edits_rebuild_preview_and_block_invalid_submission() {
        let context = context(&["old-old.TXT"], &[]);
        let mut cached = None;
        let mut rule = RenameRule {
            find: "old".into(),
            replace: "tmp".into(),
            extra_replacements: vec![crate::rename::ReplacementPair {
                find: "tmp".into(),
                replace: "new".into(),
            }],
            ..Default::default()
        };
        assert_eq!(
            ValidatedBatchRename::cached(&mut cached, &context, rule.clone()).plans[0].to,
            "new-new.TXT"
        );
        rule.extra_replacements[0].replace = "final".into();
        let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
        assert_eq!(validation.plans[0].to, "final-final.TXT");
        assert_eq!(validation.rule_for_submit(true), Some(rule.clone()));
        rule.extra_replacements[0].find.clear();
        let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
        assert!(validation.regex_error.is_some());
        assert!(validation.rule_for_submit(true).is_none());
        rule.extra_replacements.clear();
        assert_eq!(
            ValidatedBatchRename::cached(&mut cached, &context, rule).plans[0].to,
            "tmp-tmp.TXT"
        );
    }

    #[test]
    fn extension_case_rebuilds_cached_plan_before_submit() {
        let context = context(&["Photo.JPG"], &[]);
        let mut cached = None;
        for (extension_case, expected) in [
            (crate::rename::ExtensionCase::Keep, "Photo.JPG"),
            (crate::rename::ExtensionCase::Lower, "Photo.jpg"),
            (crate::rename::ExtensionCase::Upper, "Photo.JPG"),
        ] {
            let rule = RenameRule {
                extension_case,
                ..Default::default()
            };
            let validation = ValidatedBatchRename::cached(&mut cached, &context, rule.clone());
            assert_eq!(validation.plans[0].to, expected);
            assert_eq!(
                validation.rule_for_submit(true),
                if extension_case == crate::rename::ExtensionCase::Lower {
                    Some(rule)
                } else {
                    None
                }
            );
        }
    }

    #[test]
    fn capitalization_changes_rebuild_cached_preview_before_submission() {
        let context = context(&["hELLO wORLD.TXT"], &[]);
        let mut cache = None;
        for (case, expected) in [
            (crate::rename::CaseMode::Capitalize, "Hello world.TXT"),
            (crate::rename::CaseMode::TitleWords, "Hello World.TXT"),
            (crate::rename::CaseMode::Keep, "hELLO wORLD.TXT"),
        ] {
            let rule = RenameRule {
                case,
                ..Default::default()
            };
            let plan = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
            assert_eq!(plan.plans[0].to, expected);
            assert_eq!(
                plan.rule_for_submit(true),
                if case == crate::rename::CaseMode::Keep {
                    None
                } else {
                    Some(rule)
                }
            );
        }
    }

    #[test]
    fn replacement_options_rebuild_the_cached_plan_before_submit() {
        let context = context(&["TXT-TXT.txt"], &[]);
        let mut rule = RenameRule {
            find: "txt".into(),
            replace: "doc".into(),
            ..Default::default()
        };
        let mut slot = None;
        assert_eq!(
            ValidatedBatchRename::cached(&mut slot, &context, rule.clone()).plans[0].to,
            "TXT-TXT.doc"
        );
        rule.ignore_case = true;
        assert_eq!(
            ValidatedBatchRename::cached(&mut slot, &context, rule.clone()).plans[0].to,
            "doc-doc.doc"
        );
        rule.first_only = true;
        let plan = ValidatedBatchRename::cached(&mut slot, &context, rule.clone());
        assert_eq!(plan.plans[0].to, "doc-TXT.txt");
        assert_eq!(plan.rule_for_submit(true), Some(rule));
    }

    #[test]
    fn replacement_target_rebuilds_preview_and_prevents_submitting_the_previous_scope() {
        let context = context(&["item.txt"], &[]);
        let mut rule = RenameRule {
            find: "txt".into(),
            replace: "log".into(),
            ..Default::default()
        };
        let mut cache = None;
        let whole = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
        assert_eq!(whole.plans[0].to, "item.log");
        assert!(whole.rule_for_submit(true).is_some());
        rule.replace_target = crate::rename::ReplaceTarget::Stem;
        let stem = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
        assert_eq!(stem.plans[0].to, "item.txt");
        assert!(stem.rule_for_submit(true).is_none());
        rule.replace_target = crate::rename::ReplaceTarget::Extension;
        let extension = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
        assert_eq!(extension.plans[0].to, "item.log");
        assert_eq!(extension.rule_for_submit(true), Some(rule));
    }

    #[test]
    fn flagged_rows_explain_their_glyph() {
        assert_eq!(status_hint(PlanStatus::Ok), None);
        assert_eq!(status_hint(PlanStatus::Unchanged), None);
        assert_eq!(status_hint(PlanStatus::Invalid), Some("Name is not valid"));
        assert!(status_hint(PlanStatus::Collision).is_some_and(|hint| hint.contains("exists")));
    }

    #[test]
    fn batch_rename_label_is_required_for_each_run_and_matches_the_preview() {
        let dir = crate::testutil::TempDir::new();
        let original = dir.file("shot.jpg", "photo");
        let mut workspace =
            crate::workspace::Workspace::new(dir.path().to_path_buf(), dir.path().to_path_buf());
        workspace.left.refresh();
        workspace.left.select_path(original.clone());
        let context = workspace.batch_rename_context().unwrap();
        let mut rule = RenameRule {
            batch_label: Some(crate::rename::BatchLabel {
                suffix: true,
                value: "Prior session".into(),
            }),
            numbering: Some(crate::rename::Numbering {
                start: 1,
                step: 1,
                pad: 2,
            }),
            number_position: crate::rename::NumberPosition::CounterOnly,
            ..Default::default()
        };
        let saved = serde_json::to_string(&rule).unwrap();
        assert!(!saved.contains("Prior session"));
        rule = serde_json::from_str(&saved).unwrap();
        assert!(rule.batch_label.as_ref().unwrap().suffix);
        let mut cache = None;
        let missing = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
        assert_eq!(
            missing.block_reason.as_deref(),
            Some("Enter a batch label to continue")
        );
        assert!(workspace.apply_batch_rename_in(&context, &rule).is_err());
        rule.batch_label.as_mut().unwrap().value = "path/segment".into();
        assert!(workspace.apply_batch_rename_in(&context, &rule).is_err());
        assert!(original.exists());

        rule.batch_label.as_mut().unwrap().value = "Studio".into();
        let preview = ValidatedBatchRename::cached(&mut cache, &context, rule.clone());
        assert_eq!(preview.plans[0].to, "01_Studio.jpg");
        rule.batch_label.as_mut().unwrap().value = "Outdoors".into();
        let preview = ValidatedBatchRename::cached(&mut cache, &context, rule);
        assert_eq!(preview.plans[0].to, "01_Outdoors.jpg");
        let submitted = preview.rule_for_submit(true).unwrap();
        assert_eq!(
            workspace
                .apply_batch_rename_in(&context, &submitted)
                .unwrap(),
            1
        );
        assert_eq!(
            std::fs::read(dir.path().join("01_Outdoors.jpg")).unwrap(),
            b"photo"
        );
    }

    #[test]
    fn committed_rename_log_records_exact_names_and_preserves_existing_logs() {
        let dir = crate::testutil::TempDir::new();
        let original = dir.file("=old, café.txt", "payload");
        let existing = dir.file("Rename log.json", "previous log");
        let mut workspace =
            crate::workspace::Workspace::new(dir.path().to_path_buf(), dir.path().to_path_buf());
        workspace.left.refresh();
        workspace.left.select_path(original.clone());
        let context = workspace.batch_rename_context().unwrap();
        let rule = RenameRule {
            prefix: "new ".into(),
            ..Default::default()
        };

        assert!(committed_rename_log(&workspace, dir.path(), 1).is_err());
        let count = workspace.apply_batch_rename_in(&context, &rule).unwrap();
        let write_log = committed_rename_log(&workspace, dir.path(), count).unwrap();
        let writer = RenameLogWriter::start(&egui::Context::default()).unwrap();
        writer.submit(write_log).unwrap();
        workspace.perform_undo(|| {}).unwrap();
        let log_path = writer
            .results
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert_eq!(log_path, dir.path().join("Rename log 1.json"));
        assert_eq!(std::fs::read_to_string(existing).unwrap(), "previous log");
        let log: serde_json::Value =
            serde_json::from_slice(&std::fs::read(log_path).unwrap()).unwrap();
        assert_eq!(
            log["changes"],
            serde_json::json!([{
                "old_name": "=old, café.txt",
                "new_name": "new =old, café.txt",
            }])
        );
        assert_eq!(std::fs::read_to_string(original).unwrap(), "payload");
    }

    #[test]
    fn renamed_toast_pluralizes() {
        assert_eq!(renamed_toast(1), "Renamed 1 item");
        assert_eq!(renamed_toast(3), "Renamed 3 items");
    }

    #[test]
    fn enter_submits_only_from_text_fields_or_no_focus() {
        let find = egui::Id::new("find");
        let checkbox = egui::Id::new("regex checkbox");
        assert!(enter_submits(None, &[find]));
        assert!(enter_submits(Some(find), &[find]));
        assert!(!enter_submits(Some(checkbox), &[find]));
    }

    #[test]
    fn regex_error_is_reported_separately_from_the_summary() {
        let context = BatchRenameContext {
            opened_at: std::time::UNIX_EPOCH,
            photo_dates: Default::default(),
            camera_models: Default::default(),
            photo_bindings: Default::default(),
            modified: Default::default(),
            created: Default::default(),
            accessed: Default::default(),
            sizes: Default::default(),
            panel: ActivePanel::Left,
            dir: PathBuf::from("/fixture"),
            folding: crate::rename_order::NameFolding::CaseFolded,
            targets: vec!["a.txt".to_string()],
            dirs: std::collections::HashSet::new(),
            existing: std::collections::HashSet::from(["a.txt".to_string()]),
        };
        let bad = RenameRule {
            find: "(".to_string(),
            regex: true,
            ..RenameRule::default()
        };
        let validation = ValidatedBatchRename::build(&context, bad);
        assert!(
            validation
                .regex_error
                .as_deref()
                .is_some_and(|error| error.starts_with("Invalid regex:"))
        );
        let good = ValidatedBatchRename::build(&context, RenameRule::default());
        assert_eq!(good.regex_error, None);
    }

    fn context(targets: &[&str], siblings: &[&str]) -> BatchRenameContext {
        BatchRenameContext {
            opened_at: std::time::UNIX_EPOCH,
            photo_dates: Default::default(),
            camera_models: Default::default(),
            photo_bindings: Default::default(),
            modified: Default::default(),
            created: Default::default(),
            accessed: Default::default(),
            sizes: Default::default(),
            panel: ActivePanel::Left,
            dir: PathBuf::from("/fixture"),
            folding: crate::rename_order::NameFolding::CaseFolded,
            targets: targets.iter().map(ToString::to_string).collect(),
            dirs: std::collections::HashSet::new(),
            existing: targets
                .iter()
                .chain(siblings)
                .map(ToString::to_string)
                .collect(),
        }
    }

    #[test]
    fn chained_rename_onto_a_name_being_vacated_is_applicable() {
        // "f" -> "f1" lands on a name that "f1" -> "f12" vacates.
        let rule = RenameRule {
            numbering: Some(crate::rename::Numbering {
                start: 1,
                step: 1,
                pad: 0,
            }),
            ..RenameRule::default()
        };
        let validation = ValidatedBatchRename::build(&context(&["f", "f1"], &[]), rule);
        assert_eq!(validation.will_change, 2);
        assert!(validation.applicable);
        assert_eq!(validation.block_reason, None);
    }

    #[test]
    fn no_op_rule_is_not_applicable_and_gives_no_reason() {
        let validation =
            ValidatedBatchRename::build(&context(&["a.txt", "b.txt"], &[]), RenameRule::default());
        assert_eq!(validation.will_change, 0);
        assert!(!validation.applicable);
        assert_eq!(validation.block_reason, None);
        assert_eq!(validation.rule_for_submit(true), None);
    }

    #[test]
    fn collisions_block_with_the_conflicting_name() {
        let to_b = RenameRule {
            find: "a".to_string(),
            replace: "b".to_string(),
            ..RenameRule::default()
        };
        // Onto a batch member that keeps its name.
        let batch = ValidatedBatchRename::build(&context(&["a.md", "b.md"], &[]), to_b.clone());
        assert!(!batch.applicable);
        assert!(
            batch
                .block_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("b.md")),
            "{:?}",
            batch.block_reason
        );
        // Onto an untouched sibling, compared case-insensitively.
        let sibling = ValidatedBatchRename::build(&context(&["a.md"], &["B.MD"]), to_b);
        assert!(!sibling.applicable);
        assert!(sibling.block_reason.is_some());
    }

    #[test]
    fn invalid_target_names_block_before_ordering() {
        let rule = RenameRule {
            find: "a".to_string(),
            replace: "/".to_string(),
            ..RenameRule::default()
        };
        let validation = ValidatedBatchRename::build(&context(&["a.txt"], &[]), rule);
        assert!(!validation.applicable);
        assert_eq!(
            validation.block_reason.as_deref(),
            Some("Fix the invalid names to continue")
        );
    }

    #[test]
    fn changing_rule_clears_previous_apply_error() {
        let previous = RenameRule::default();
        let mut current = previous.clone();
        current.prefix = "archive-".to_string();
        let mut error = Some("target already exists".to_string());

        clear_error_after_rule_change(&mut error, &previous, &current);

        assert_eq!(error, None);
    }

    #[test]
    fn unchanged_rule_keeps_apply_error() {
        let rule = RenameRule::default();
        let mut error = Some("permission denied".to_string());

        clear_error_after_rule_change(&mut error, &rule, &rule);

        assert_eq!(error.as_deref(), Some("permission denied"));
    }

    #[test]
    fn validation_is_rebuilt_only_when_the_rule_changes() {
        let context = BatchRenameContext {
            opened_at: std::time::UNIX_EPOCH,
            photo_dates: Default::default(),
            camera_models: Default::default(),
            photo_bindings: Default::default(),
            modified: Default::default(),
            created: Default::default(),
            accessed: Default::default(),
            sizes: Default::default(),
            panel: ActivePanel::Left,
            dir: PathBuf::from("/fixture"),
            folding: crate::rename_order::NameFolding::CaseFolded,
            targets: vec!["a.txt".to_string(), "b.txt".to_string()],
            dirs: std::collections::HashSet::new(),
            existing: std::collections::HashSet::from(["a.txt".to_string(), "b.txt".to_string()]),
        };
        let rule = RenameRule {
            prefix: "x-".to_string(),
            ..RenameRule::default()
        };
        let mut slot = None;
        let first = ValidatedBatchRename::cached(&mut slot, &context, rule.clone());
        assert_eq!(first.will_change, 2);
        // Mark the cached plan: an unchanged rule must hand it back as is.
        if let Some(validation) = slot.as_mut() {
            validation.will_change = usize::MAX;
        }
        let again = ValidatedBatchRename::cached(&mut slot, &context, rule);
        assert_eq!(again.will_change, usize::MAX);

        let edited = RenameRule {
            find: "(".to_string(),
            regex: true,
            ..RenameRule::default()
        };
        let current = ValidatedBatchRename::cached(&mut slot, &context, edited.clone());
        assert_eq!(current.rule, edited);
        assert!(!current.applicable);
    }

    #[test]
    fn listing_refresh_adds_new_sibling_collision_to_preview() {
        let mut context = context(&["a.md"], &[]);
        let rule = RenameRule {
            find: "a".to_string(),
            replace: "b".to_string(),
            ..RenameRule::default()
        };
        assert!(ValidatedBatchRename::build(&context, rule.clone()).applicable);

        let mut generation = 4;
        assert!(refresh_existing_names(
            &mut context,
            &mut generation,
            std::path::Path::new("/fixture"),
            5,
            std::collections::HashSet::from(["a.md".to_string(), "b.md".to_string()]),
            std::collections::HashSet::new(),
        ));
        let refreshed = ValidatedBatchRename::build(&context, rule);
        assert!(!refreshed.applicable);
        assert_eq!(generation, 5);
        assert_eq!(refreshed.plans[0].status, PlanStatus::Collision);
    }

    #[test]
    fn listing_refresh_never_retargets_a_different_directory() {
        let mut context = context(&["a.md"], &[]);
        let original = context.existing.clone();
        let mut generation = 4;

        assert!(!refresh_existing_names(
            &mut context,
            &mut generation,
            std::path::Path::new("/elsewhere"),
            5,
            std::collections::HashSet::from(["b.md".to_string()]),
            std::collections::HashSet::new(),
        ));
        assert_eq!(context.existing, original);
        assert_eq!(generation, 4);
    }

    #[test]
    fn same_frame_invalid_edit_cannot_submit_under_previous_validation() {
        let context = BatchRenameContext {
            opened_at: std::time::UNIX_EPOCH,
            photo_dates: Default::default(),
            camera_models: Default::default(),
            photo_bindings: Default::default(),
            modified: Default::default(),
            created: Default::default(),
            accessed: Default::default(),
            sizes: Default::default(),
            panel: ActivePanel::Left,
            dir: PathBuf::from("/fixture"),
            folding: crate::rename_order::NameFolding::CaseFolded,
            targets: vec!["report.txt".to_string()],
            dirs: std::collections::HashSet::new(),
            existing: std::collections::HashSet::from(["report.txt".to_string()]),
        };
        let previously_valid = RenameRule {
            prefix: "archived-".to_string(),
            ..RenameRule::default()
        };
        let previous = ValidatedBatchRename::build(&context, previously_valid.clone());
        assert_eq!(previous.rule_for_submit(true), Some(previously_valid));

        let edited_rule = RenameRule {
            find: "(".to_string(),
            regex: true,
            ..RenameRule::default()
        };
        let current = ValidatedBatchRename::build(&context, edited_rule);

        assert!(!current.applicable);
        assert_eq!(
            current.block_reason.as_deref(),
            Some("Fix the rename rule to continue")
        );
        assert!(
            current
                .regex_error
                .as_deref()
                .is_some_and(|error| error.starts_with("Invalid regex:"))
        );
        assert_eq!(current.rule_for_submit(true), None);
    }
}
