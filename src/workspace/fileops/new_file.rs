//! Create documents without replacing an existing directory entry.
use super::super::Workspace;
use crate::ui_request::UiRequest;
use std::io;
use std::path::{Path, PathBuf};

pub(crate) fn document_templates_dir() -> Option<PathBuf> {
    let home = dirs::home_dir();
    dirs::template_dir()
        .filter(|path| Some(path) != home.as_ref())
        .or_else(|| home.map(|path| path.join("Templates")))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DocumentTemplateEntry {
    pub path: PathBuf,
    pub is_folder: bool,
}

/// Read one level so unopened categories don't trigger filesystem scans.
pub(crate) fn document_templates(root: &Path) -> io::Result<Vec<DocumentTemplateEntry>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_file() || kind.is_dir() {
            entries.push(DocumentTemplateEntry {
                path: entry.path(),
                is_folder: kind.is_dir(),
            });
        }
    }
    entries.sort_unstable_by(|a, b| (!a.is_folder, &a.path).cmp(&(!b.is_folder, &b.path)));
    Ok(entries)
}

pub(crate) fn create_file_from_template(workspace: &mut Workspace, template: &Path) {
    create_file(workspace, |base| {
        let name = template
            .file_name()
            .ok_or_else(|| "Template has no file name".to_string())?;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let copy = || -> io::Result<PathBuf> {
            if !std::fs::symlink_metadata(template)?.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected a regular template file",
                ));
            }
            let mut source = options.open(template)?;
            if !source.metadata()?.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected a regular template file",
                ));
            }
            crate::fs_util::write_new_file(&base.join(name), true, |file| {
                io::copy(&mut source, file).map(|_| ())
            })
        };
        copy().map_err(|error| format!("Could not create from {}: {error}", template.display()))
    });
}

pub fn create_empty_file(workspace: &mut Workspace) {
    create_file(workspace, |base| {
        for index in 0..1024 {
            let path = base.join(if index == 0 {
                "New File.txt".into()
            } else {
                format!("New File {index}.txt")
            });
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => {
                    drop(file);
                    return Ok(path);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!("Could not create file {}: {error}", path.display()));
                }
            }
        }
        Err("Could not find an unused file name after 1024 attempts".into())
    });
}

fn create_file(workspace: &mut Workspace, create: impl FnOnce(&Path) -> Result<PathBuf, String>) {
    let refusal = workspace
        .mutation_block_reason("creating a file")
        .or_else(|| {
            (workspace.pending_op.is_some() || workspace.has_any_pending_ui_modal())
                .then(|| "Finish the pending dialog before creating a file".into())
        })
        .or_else(|| {
            let (left, right) = workspace.pane_read_only();
            (if workspace.active == super::super::ActivePanel::Left {
                left
            } else {
                right
            })
            .then(|| "The destination volume is read-only; could not create a file".into())
        });
    if let Some(message) = refusal {
        workspace.emit_ui_request(UiRequest::Notice {
            message,
            error: true,
        });
        return;
    }
    let base = workspace.active_panel_ref().current_path.clone();
    let path = match create(&base) {
        Ok(path) => path,
        Err(message) => {
            workspace.emit_ui_request(UiRequest::Notice {
                message,
                error: true,
            });
            return;
        }
    };
    if workspace.left.current_path == base {
        workspace.left.refresh();
    }
    if workspace.right.current_path == base {
        workspace.right.refresh();
    }
    workspace
        .active_panel()
        .focus_child(path.file_name().unwrap().to_string_lossy().into_owned());
    workspace.emit_ui_request(UiRequest::Rename(path));
}
