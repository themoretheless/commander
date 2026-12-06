use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};

#[derive(Default)]
pub(in crate::app) struct NameImport {
    root: PathBuf,
    path: String,
    task: Option<Load>,
    error: Option<String>,
}

struct Load {
    receiver: Receiver<Result<String, String>>,
    handle: crate::workload::TaskHandle,
}

#[derive(Clone, Copy)]
enum ListKind {
    Names,
    ResultPaths,
    FolderPatterns { gitignore: bool },
    DiskUsageReport,
}

impl Drop for Load {
    fn drop(&mut self) {
        self.handle.cancel();
    }
}

impl NameImport {
    pub(super) fn controls(
        &mut self,
        ui: &mut egui::Ui,
        workload: &crate::workload::WorkloadHandle,
        root: &Path,
    ) -> Option<String> {
        self.controls_for(ui, workload, root, ListKind::Names)
    }

    pub(super) fn path_controls(
        &mut self,
        ui: &mut egui::Ui,
        workload: &crate::workload::WorkloadHandle,
        root: &Path,
    ) -> Option<String> {
        self.controls_for(ui, workload, root, ListKind::ResultPaths)
    }

    pub(in crate::app) fn folder_pattern_controls(
        &mut self,
        ui: &mut egui::Ui,
        workload: &crate::workload::WorkloadHandle,
        root: &Path,
        gitignore: bool,
    ) -> Option<String> {
        self.controls_for(ui, workload, root, ListKind::FolderPatterns { gitignore })
    }

    pub(in crate::app) fn disk_usage_report_controls(
        &mut self,
        ui: &mut egui::Ui,
        workload: &crate::workload::WorkloadHandle,
        root: &Path,
    ) -> Option<String> {
        self.controls_for(ui, workload, root, ListKind::DiskUsageReport)
    }

    pub(in crate::app) fn is_loading(&self) -> bool {
        self.task.is_some()
    }

    fn controls_for(
        &mut self,
        ui: &mut egui::Ui,
        workload: &crate::workload::WorkloadHandle,
        root: &Path,
        kind: ListKind,
    ) -> Option<String> {
        if self.root != root {
            self.root = root.to_path_buf();
            self.task = None;
            self.error = None;
        }
        let mut loaded = None;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add(
                    egui::TextEdit::singleline(&mut self.path)
                        .desired_width(180.0)
                        .char_limit(4096)
                        .hint_text(match kind {
                            ListKind::FolderPatterns { .. } => "Pattern file path",
                            ListKind::DiskUsageReport => "JSON report path",
                            _ => "UTF-8 list file path",
                        }),
                )
                .changed()
            {
                self.task = None;
                self.error = None;
            }
            if ui
                .add_enabled(
                    self.task.is_none() && root.is_absolute() && !self.path.is_empty(),
                    egui::Button::new(match kind {
                        ListKind::FolderPatterns { .. } => "Load patterns from file",
                        ListKind::DiskUsageReport => "Load report",
                        _ => "Load list from file",
                    }),
                )
                .clicked()
            {
                self.start(ui.ctx(), workload, kind);
            }
            if self.task.is_some() && ui.button("Cancel loading").clicked() {
                self.task = None;
            }
            if let Some(task) = &self.task {
                let result = match task.receiver.try_recv() {
                    Ok(result) => result,
                    Err(TryRecvError::Disconnected) => Err("List loader stopped".into()),
                    Err(TryRecvError::Empty) => {
                        ui.spinner();
                        return;
                    }
                };
                self.task = None;
                match result {
                    Ok(text) => loaded = Some(text),
                    Err(error) => self.error = Some(error),
                }
            }
        });
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        loaded
    }

    pub(super) fn save_destination(&self, exclude: bool) -> Option<(PathBuf, bool)> {
        self.destination_with_default(if exclude {
            "excluded-names.txt"
        } else {
            "exact-names.txt"
        })
    }

    pub(super) fn result_paths_destination(&self, nul: bool) -> Option<(PathBuf, bool)> {
        self.destination_with_default(if nul {
            "selected-search-paths.nul"
        } else {
            "selected-search-paths.txt"
        })
    }

    fn destination_with_default(&self, filename: &str) -> Option<(PathBuf, bool)> {
        let default = self.path.is_empty();
        let name = if default { filename } else { &self.path };
        super::export::destination(name, Some(&self.root)).map(|path| (path, default))
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        workload: &crate::workload::WorkloadHandle,
        kind: ListKind,
    ) {
        self.error = None;
        let path = self.root.join(&self.path);
        let root = self.root.clone();
        let (sender, receiver) = sync_channel(1);
        let wake = ctx.clone();
        match workload.submit(
            crate::workload::TaskSpec::new(
                crate::workload::TaskKind::Preview,
                self.root.clone(),
                0,
            )
            .priority(crate::workload::Priority::Interactive),
            move |cancelled| {
                let cancelled = || cancelled.is_cancelled();
                let result = match kind {
                    ListKind::Names => read_names(&path, &cancelled),
                    ListKind::DiskUsageReport => crate::name_list_file::read_text(
                        &path,
                        crate::disk_usage_export::LIMIT,
                        &cancelled,
                    ),
                    ListKind::ResultPaths => read_result_paths(&path, &root, &cancelled),
                    ListKind::FolderPatterns { gitignore } => {
                        read_folder_patterns(&path, gitignore.then_some(root.as_path()), &cancelled)
                    }
                };
                let _ = sender.send(result);
                wake.request_repaint();
            },
        ) {
            Ok(handle) => self.task = Some(Load { receiver, handle }),
            Err(error) => self.error = Some(format!("Could not load list: {error}")),
        }
    }
}

fn read_folder_patterns(
    path: &Path,
    gitignore_root: Option<&Path>,
    cancelled: &impl Fn() -> bool,
) -> Result<String, String> {
    let text = crate::name_list_file::read_text(
        path,
        crate::tree_overview::EXCLUSION_PATTERN_BYTE_LIMIT,
        cancelled,
    )?;
    if let Some(root) = gitignore_root {
        crate::tree_overview::DirectoryPatterns::compile_gitignore(root, &text)?;
    } else {
        crate::tree_overview::DirectoryPatterns::compile(&text)?;
    }
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

#[cfg(test)]
#[test]
fn folder_pattern_import_validates_before_replacing_the_draft() {
    let temp = crate::testutil::TempDir::new();
    let path = temp.file("folders.txt", "\u{feff}node_modules\r\nbuild/**/cache\r\n");
    assert_eq!(
        read_folder_patterns(&path, None, &|| false).unwrap(),
        "node_modules\r\nbuild/**/cache\r\n"
    );
    assert!(read_folder_patterns(&path, None, &|| true).is_err());
    std::fs::write(&path, "# notes\n/build/\n!build/keep/\n").unwrap();
    assert_eq!(
        read_folder_patterns(&path, Some(temp.path()), &|| false).unwrap(),
        "# notes\n/build/\n!build/keep/\n"
    );
    std::fs::write(&path, "bad/[glob").unwrap();
    assert!(read_folder_patterns(&path, None, &|| false).is_err());
    std::fs::write(
        &path,
        vec![b'x'; crate::tree_overview::EXCLUSION_PATTERN_BYTE_LIMIT + 1],
    )
    .unwrap();
    assert!(read_folder_patterns(&path, None, &|| false).is_err());
}

fn read_result_paths(
    path: &Path,
    root: &Path,
    cancelled: &impl Fn() -> bool,
) -> Result<String, String> {
    let limit = super::state::RESULT_PATH_LIST_LIMIT;
    let bytes = crate::name_list_file::read_bytes(path, limit, cancelled)?;
    if bytes.contains(&0) {
        return decode_result_nul_paths(&bytes, root, cancelled);
    }
    let text = String::from_utf8(bytes).map_err(|_| "A line-based path list must be UTF-8")?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if !text.lines().any(|line| !line.is_empty()) {
        return Err("The file contains no paths".into());
    }
    Ok(text.to_owned())
}

pub(super) fn decode_result_nul_paths(
    bytes: &[u8],
    root: &Path,
    cancelled: &impl Fn() -> bool,
) -> Result<String, String> {
    let limit = super::state::RESULT_PATH_LIST_LIMIT;
    if bytes.len() > limit {
        return Err("The path list exceeds 256 KiB".into());
    }
    let entries = bytes
        .strip_suffix(&[0])
        .ok_or("A NUL-separated list must end with NUL")?;
    let mut urls = String::new();
    for entry in entries.split(|&byte| byte == 0) {
        if cancelled() {
            return Err("Path-list loading cancelled".into());
        }
        if entry.is_empty() {
            return Err("The NUL-separated list contains an empty path".into());
        }
        #[cfg(unix)]
        let entry = {
            use std::os::unix::ffi::OsStrExt;
            Path::new(std::ffi::OsStr::from_bytes(entry))
        };
        #[cfg(not(unix))]
        let entry = Path::new(
            std::str::from_utf8(entry)
                .map_err(|_| "The path list must be UTF-8 on this platform")?,
        );
        // Match the spelling emitted by the search walker, including for
        // producers that prefix relative paths with "./". Keep ".." because
        // collapsing it across a symlink could change the target.
        let path: PathBuf = root.join(entry).components().collect();
        let url = super::super::tabs::format_folder_tab_urls(std::slice::from_ref(&path))?;
        if !crate::pathname::parse_local_file_url(&url)
            .is_ok_and(|decoded| decoded.as_os_str() == path.as_os_str())
        {
            return Err("A path cannot be represented as a local file URL".into());
        }
        if urls.len() + usize::from(!urls.is_empty()) + url.len() > limit {
            return Err("The decoded path list exceeds 256 KiB".into());
        }
        if !urls.is_empty() {
            urls.push('\n');
        }
        urls.push_str(&url);
    }
    Ok(urls)
}

pub(super) fn is_relative_list_path(line: &str) -> bool {
    !crate::pathname::is_file_url(line)
        && !Path::new(line).has_root()
        && !matches!(
            Path::new(line).components().next(),
            Some(std::path::Component::Prefix(_))
        )
}

pub(super) fn result_path_list_mode(text: &str) -> super::state::ResultPathListMode {
    use super::state::ResultPathListMode;
    let mut relative = false;
    let mut full = false;
    for line in text.lines().filter(|line| !line.is_empty()) {
        if is_relative_list_path(line) {
            relative = true;
        } else {
            full = true;
        }
    }
    match (relative, full) {
        (true, true) => ResultPathListMode::Mixed,
        (true, false) => ResultPathListMode::Relative,
        _ => ResultPathListMode::Full,
    }
}

fn read_names(path: &Path, cancelled: &impl Fn() -> bool) -> Result<String, String> {
    let text = crate::name_list_file::read_text(path, crate::name_list::MAX_BYTES, cancelled)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if super::parse_exact_search_names(text)?.is_empty() {
        return Err("The file contains no names".into());
    }
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_path_import_keeps_full_paths_spaces_and_line_endings() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file(
            "paths.txt",
            "\u{feff}/one/report.pdf\r\n two/report.pdf \r\n",
        );
        assert_eq!(
            read_result_paths(&path, dir.path(), &|| false).unwrap(),
            "/one/report.pdf\r\n two/report.pdf \r\n"
        );
        assert!(read_result_paths(&path, dir.path(), &|| true).is_err());
        assert!(read_result_paths(&dir.file("empty.txt", "\n"), dir.path(), &|| false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn result_path_import_decodes_nul_lists_without_splitting_native_names() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("paths.nul", "");
        std::fs::write(&path, b"/one/a\n\xff\0./two/./b\0").unwrap();
        let urls = read_result_paths(&path, Path::new("/base"), &|| false).unwrap();
        assert_eq!(urls, "file:///one/a%0A%FF\nfile:///base/two/b");
        std::fs::write(&path, b"/one/a\0two/b").unwrap();
        assert!(read_result_paths(&path, Path::new("/base"), &|| false).is_err());
    }

    #[test]
    fn import_accepts_utf8_bom_and_rejects_oversize_or_invalid_lists() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("names.txt", "\u{feff}first.txt\r\n\r\n second?.txt \r\n");
        assert_eq!(
            read_names(&path, &|| false).unwrap(),
            "first.txt\r\n\r\n second?.txt \r\n"
        );
        assert!(read_names(&path, &|| true).is_err());
        assert!(read_names(&dir.file("empty.txt", "\n"), &|| false).is_err());
        assert!(read_names(&dir.file("invalid.txt", "one.txt\n../other"), &|| false).is_err());
        let oversized = "x".repeat(crate::name_list::MAX_BYTES + 1);
        assert!(read_names(&dir.file("large.txt", &oversized), &|| false).is_err());
    }
}

#[cfg(test)]
mod save_tests {
    use super::*;

    #[test]
    fn saved_names_reload_without_overwriting_the_destination() {
        let dir = crate::testutil::TempDir::new();
        let mut import = NameImport {
            root: dir.path().to_path_buf(),
            ..Default::default()
        };
        let (path, numbered) = import.save_destination(true).unwrap();
        assert_eq!(path, dir.path().join("excluded-names.txt"));
        let names = super::super::parse_exact_search_names(" z?.txt \r\na.txt\r\na.txt").unwrap();
        let payload = names.join("\n");
        let saved = super::super::export::save_new(&path, payload.as_bytes(), numbered).unwrap();
        assert_eq!(read_names(&saved, &|| false).unwrap(), payload);

        import.path = "excluded-names.txt".into();
        let (path, numbered) = import.save_destination(true).unwrap();
        assert!(super::super::export::save_new(&path, b"replacement", numbered).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), payload);
    }
}
