use super::*;
use std::{collections::HashSet, ffi::OsStr, sync::mpsc};

pub(crate) struct State {
    directory: PathBuf,
    side: ActivePanel,
    input: String,
    worker: Option<mpsc::Receiver<WorkResult>>,
    preview: Option<Result<Preview, String>>,
    result: Option<Result<Report, String>>,
}

enum WorkResult {
    Created(Result<Report, String>),
    Checked(Result<Preview, String>),
}

struct Preview {
    clear: usize,
    conflicts: Vec<Failure>,
}

struct Entry {
    name: String,
    folder: bool,
}

struct Report {
    created: Vec<PathBuf>,
    parent_folders_created: usize,
    failures: Vec<Failure>,
}

struct Failure {
    entry: Entry,
    error: std::io::Error,
}

impl Report {
    fn failed_paths(&self) -> String {
        self.failures
            .iter()
            .map(|failure| {
                let suffix = if failure.entry.folder { "/" } else { "" };
                format!("{}{suffix}", failure.entry.name)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn parse(text: &str) -> Result<Vec<Entry>, String> {
    if text.len() > 32 * 1024 {
        return Err("The list is limited to 32 KiB".into());
    }
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let folder = line.ends_with('/');
        let name = line.strip_suffix('/').unwrap_or(line);
        if name.split('/').count() > 16
            || name.split('/').any(|component| {
                component.is_empty()
                    || matches!(component, "." | "..")
                    || component.len() > 255
                    || component.contains(['\\', ':'])
                    || component.chars().any(char::is_control)
            })
        {
            return Err(format!(
                "Line {} needs a relative path with up to 16 named components",
                index + 1
            ));
        }
        if !seen.insert(name) {
            return Err(format!("Line {} repeats {name:?}", index + 1));
        }
        entries.push(Entry {
            name: name.into(),
            folder,
        });
        if entries.len() > 128 {
            return Err("The list is limited to 128 entries".into());
        }
    }
    let files: HashSet<_> = entries
        .iter()
        .filter(|entry| !entry.folder)
        .map(|entry| entry.name.as_str())
        .collect();
    for entry in &entries {
        for (index, _) in entry.name.match_indices('/') {
            let parent = &entry.name[..index];
            if files.contains(parent) {
                return Err(format!(
                    "{parent:?} is listed as a file and used as a parent folder"
                ));
            }
        }
    }
    Ok(entries)
}

fn check_entry(directory: &crate::fs_at::BoundDirectory, entry: &Entry) -> std::io::Result<()> {
    let mut components = entry.name.split('/').peekable();
    let mut child = None;
    while let Some(name) = components.next() {
        let name = OsStr::new(name);
        let parent = child.as_ref().unwrap_or(directory);
        if components.peek().is_none() {
            return parent.check_child_absent(name);
        }
        match parent.open_child_directory(name) {
            Ok(directory) => child = Some(directory),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
    }
    unreachable!("parsed entries contain at least one component")
}

fn preview(directory: &std::path::Path, entries: Vec<Entry>) -> Result<Preview, String> {
    let directory =
        crate::fs_at::BoundDirectory::open(directory).map_err(|error| error.to_string())?;
    let mut preview = Preview {
        clear: 0,
        conflicts: Vec::new(),
    };
    for entry in entries {
        match check_entry(&directory, &entry) {
            Ok(()) => preview.clear += 1,
            Err(error) => preview.conflicts.push(Failure { entry, error }),
        }
    }
    Ok(preview)
}

fn create_entry(
    directory: &crate::fs_at::BoundDirectory,
    entry: &Entry,
    parent_folders_created: &mut usize,
) -> std::io::Result<()> {
    let mut components = entry.name.split('/').peekable();
    let mut child = None;
    while let Some(name) = components.next() {
        let name = OsStr::new(name);
        let parent = child.as_ref().unwrap_or(directory);
        if components.peek().is_none() {
            return if entry.folder {
                parent.create_directory(name)
            } else {
                parent.create_empty_file(name)
            };
        }
        match parent.create_directory(name) {
            Ok(()) => *parent_folders_created += 1,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        child = Some(parent.open_child_directory(name)?);
    }
    unreachable!("parsed entries contain at least one component")
}

fn create(directory: &std::path::Path, mut entries: Vec<Entry>) -> Result<Report, String> {
    let directory =
        crate::fs_at::BoundDirectory::open(directory).map_err(|error| error.to_string())?;
    // Create explicit folders before descendants can create them implicitly.
    entries.sort_by_key(|entry| {
        (
            !entry.folder,
            entry.name.bytes().filter(|&byte| byte == b'/').count(),
        )
    });
    let mut report = Report {
        created: Vec::new(),
        parent_folders_created: 0,
        failures: Vec::new(),
    };
    for entry in entries {
        match create_entry(&directory, &entry, &mut report.parent_folders_created) {
            Ok(()) => report.created.push(directory.path().join(&entry.name)),
            Err(error) => report.failures.push(Failure { entry, error }),
        }
    }
    Ok(report)
}

impl App {
    pub(super) fn open_batch_create(&mut self, ctx: &egui::Context) {
        self.ui.modals.batch_create = Some(State {
            directory: self.ws.active_panel_ref().current_path.clone(),
            side: self.ws.active,
            input: String::new(),
            worker: None,
            preview: None,
            result: None,
        });
        Self::mark_modal_opened(ctx, UiModal::BatchCreate);
    }

    pub(super) fn show_batch_create_dialog(&mut self, ctx: &egui::Context) {
        let opened = Self::take_modal_opened(ctx, UiModal::BatchCreate);
        let escape = self.take_escape_request(crate::accessibility::EscapeRoute::Modal(
            crate::accessibility::ModalSurface::BatchCreate,
        ));
        let blocked = self.ws.mutation_block_reason("creating files and folders");
        let Some(state) = self.ui.modals.batch_create.as_mut() else {
            return;
        };
        if let Some(worker) = &state.worker {
            let result = match worker.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(WorkResult::Created(Err("The batch worker stopped".into())))
                }
            };
            if let Some(result) = result {
                state.worker = None;
                match result {
                    WorkResult::Checked(preview) => state.preview = Some(preview),
                    WorkResult::Created(result) => {
                        if result.as_ref().is_ok_and(|report| {
                            !report.created.is_empty() || report.parent_folders_created > 0
                        }) {
                            if self.ws.left.current_path == state.directory {
                                self.ws.left.refresh();
                            }
                            if self.ws.right.current_path == state.directory {
                                self.ws.right.refresh();
                            }
                        }
                        state.result = Some(result);
                    }
                }
            }
        }

        let mut start = None;
        let mut close = false;
        let mut edit_failed = None;
        let mut reveal = None;
        let free_tabs =
            crate::workspace::tabs::MAX_TABS.saturating_sub(self.ws.tab_count(state.side));
        let response = egui::Modal::new(egui::Id::new("batch-create")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Create files and folders");
            ui.label(state.directory.display().to_string());
            if state.worker.is_some() {
                ui.spinner();
                ui.label("Processing paths…");
                return;
            }
            if let Some(result) = &state.result {
                match result {
                    Ok(report) => {
                        ui.label(format!("Created {} listed entries", report.created.len()));
                        if report.parent_folders_created > 0 {
                            ui.label(format!("Created {} parent folders", report.parent_folders_created));
                        }
                        egui::ScrollArea::vertical()
                            .max_height(180.0)
                            .show(ui, |ui| {
                                for failure in &report.failures {
                                    ui.colored_label(
                                        ui.visuals().error_fg_color,
                                        format!("{}: {}", failure.entry.name, failure.error),
                                    );
                                }
                            });
                        if !report.created.is_empty() {
                            let folders = crate::workspace::tabs::grouped_reveal_tab_count(
                                report.created.iter().map(PathBuf::as_path),
                            );
                            if ui
                                .add_enabled(
                                    folders.is_some_and(|count| count <= free_tabs),
                                    egui::Button::new("Show created entries in background tabs"),
                                )
                                .on_disabled_hover_text("There are not enough free tabs to show all containing folders.")
                                .clicked()
                            {
                                reveal = Some(report.created.clone());
                            }
                        }
                        if !report.failures.is_empty() && ui.button("Edit failed paths").clicked() {
                            edit_failed = Some(report.failed_paths());
                        }
                    }
                    Err(error) => {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                }
                close = ui.button("Close").clicked();
                return;
            }

            ui.label("Enter one relative path per line. End folder paths with /. Missing parent folders are created.");
            let input = ui.add(
                egui::TextEdit::multiline(&mut state.input)
                    .desired_width(400.0)
                    .desired_rows(8)
                    .char_limit(32 * 1024),
            );
            if opened {
                input.request_focus();
            }
            if input.changed() {
                state.preview = None;
            }
            if let Some(preview) = &state.preview {
                match preview {
                    Ok(preview) => {
                        ui.label(format!("{} paths without observed conflicts", preview.clear));
                        egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                            for conflict in &preview.conflicts {
                                ui.colored_label(ui.visuals().error_fg_color,
                                    format!("{}: {}", conflict.entry.name, conflict.error));
                            }
                        });
                    }
                    Err(error) => { ui.colored_label(ui.visuals().error_fg_color, error); }
                }
            }
            let parsed = parse(&state.input);
            if let Err(error) = &parsed {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            if let Some(reason) = &blocked {
                ui.colored_label(ui.visuals().error_fg_color, reason);
            }
            ui.horizontal(|ui| {
                let count = parsed.as_ref().map_or(0, Vec::len);
                let check = ui.add_enabled(count > 0, egui::Button::new("Check paths"))
                    .on_hover_text("Look for existing entries and unusable parent paths without creating anything.")
                    .clicked();
                let create = ui.add_enabled(
                    blocked.is_none() && count > 0,
                    egui::Button::new(format!("Create {count}")),
                ).clicked();
                if (check || create) && let Ok(entries) = parsed {
                    start = Some((check, entries));
                }
                close = ui.button("Cancel").clicked();
            });
        });
        if state.worker.is_none() && (close || escape || response.should_close()) {
            self.ui.modals.batch_create = None;
            return;
        }
        if let Some(paths) = reveal
            && !self.ws.reveal_grouped_in_background_tabs(state.side, paths)
        {
            self.toast(
                ctx,
                crate::toasts::ToastKind::Error,
                "Could not open tabs for created entries",
                false,
            );
            return;
        }
        if let Some(input) = edit_failed {
            state.input = input;
            state.result = None;
            Self::mark_modal_opened(ctx, UiModal::BatchCreate);
            ctx.request_repaint();
        }
        if let Some((check, entries)) = start {
            state.preview = None;
            let directory = state.directory.clone();
            let (sender, receiver) = mpsc::sync_channel(1);
            let wake = ctx.clone();
            match std::thread::Builder::new()
                .name("batch-create".into())
                .spawn(move || {
                    let result = if check {
                        WorkResult::Checked(preview(&directory, entries))
                    } else {
                        WorkResult::Created(create(&directory, entries))
                    };
                    let _ = sender.send(result);
                    wake.request_repaint();
                }) {
                Ok(_) => state.worker = Some(receiver),
                Err(error) => state.result = Some(Err(error.to_string())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_create_preview_reports_conflicts_without_creating_parents() {
        let temp = crate::testutil::TempDir::new();
        temp.file("taken", "original");
        let report = preview(
            temp.path(),
            parse("taken/\ntaken/child\nnew/child").unwrap(),
        )
        .unwrap();
        assert_eq!(report.clear, 1);
        assert_eq!(report.conflicts.len(), 2);
        assert_eq!(
            report.conflicts[0].error.kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert!(!temp.path().join("new").exists());
    }

    #[test]
    fn batch_create_builds_nested_paths_and_counts_explicit_folders_once() {
        let temp = crate::testutil::TempDir::new();
        let entries = parse("project/src/main.rs\nproject/\nproject/docs/").unwrap();
        let report = create(temp.path(), entries).unwrap();
        assert_eq!(report.created.len(), 3);
        assert_eq!(report.parent_folders_created, 1);
        assert_eq!(
            report.created,
            ["project", "project/docs", "project/src/main.rs"].map(|path| temp.path().join(path)),
        );
        assert!(report.failures.is_empty());
        assert!(temp.path().join("project/src/main.rs").is_file());
        assert!(temp.path().join("project/docs").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn batch_create_does_not_descend_into_symlinked_parents() {
        let temp = crate::testutil::TempDir::new();
        let outside = crate::testutil::TempDir::new();
        std::os::unix::fs::symlink(outside.path(), temp.path().join("link")).unwrap();
        let report = create(temp.path(), parse("link/sub/file\nlocal/file").unwrap()).unwrap();
        assert_eq!(report.created.len(), 1);
        assert_eq!(report.failures.len(), 1);
        assert!(!outside.path().join("sub").exists());
        assert!(temp.path().join("local/file").is_file());
    }

    #[test]
    fn batch_create_retry_lists_only_failed_entries_and_preserves_folder_suffixes() {
        let temp = crate::testutil::TempDir::new();
        temp.dir("exists");
        temp.file("taken.txt", "original");
        let report = create(temp.path(), parse("exists/\ntaken.txt\nnew.txt").unwrap()).unwrap();
        assert_eq!(report.created.len(), 1);
        assert_eq!(report.created, [temp.path().join("new.txt")]);
        assert_eq!(report.failed_paths(), "exists/\ntaken.txt");
        let retry = report
            .failed_paths()
            .replace("exists/", "retry/")
            .replace("taken.txt", "retry.txt");
        let report = create(temp.path(), parse(&retry).unwrap()).unwrap();
        assert_eq!(report.created.len(), 2);
        assert!(report.failures.is_empty());
        assert_eq!(
            std::fs::read_to_string(temp.path().join("taken.txt")).unwrap(),
            "original"
        );
    }

    #[test]
    fn batch_create_checks_names_and_preserves_existing_entries() {
        for input in [
            "../outside",
            "/absolute",
            "a//b",
            "a/../b",
            "file\nfile/nested",
            "name\nname/",
            "C:folder",
            "./",
        ] {
            assert!(parse(input).is_err(), "{input}");
        }
        let temp = crate::testutil::TempDir::new();
        let existing = temp.file("existing", "keep me");
        let report = create(temp.path(), parse("existing\nempty\nfolder/").unwrap()).unwrap();
        assert_eq!(report.created.len(), 2);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(std::fs::read_to_string(existing).unwrap(), "keep me");
        assert_eq!(
            std::fs::metadata(temp.path().join("empty")).unwrap().len(),
            0
        );
        assert!(temp.path().join("folder").is_dir());
    }
}
