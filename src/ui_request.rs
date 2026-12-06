//! Typed requests crossing from the UI-independent workspace into the app
//! shell. The queue deliberately contains no egui types: it records intent,
//! while the app decides how that intent is presented in a frame.

use std::collections::VecDeque;
use std::path::PathBuf;

use crate::clipboard::PathStyle;
use crate::transfer::TransferKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UiModal {
    KeyboardHelp,
    CustomTheme,
    WorkspaceProfiles,
    Permissions,
    History,
    Rename,
    BatchRename,
    BatchCreate,
    Find,
    SavedSearch,
    Collections,
    Mask,
    RunCommand,
    Palette,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiRequest {
    KeyboardHelp,
    WorkspaceProfiles,
    Permissions(Vec<crate::permissions::Target>),
    Timestamps(Vec<crate::permissions::Target>),
    Rename(PathBuf),
    RenameKeepExtension(PathBuf),
    NameNewFolder(PathBuf),
    SelectMask,
    RunCommand,
    GatherIntoFolder,
    TransferIntoCursorFolder(TransferKind),
    GoToPath,
    Recent,
    Undo,
    Palette,
    BatchRename,
    BatchCreate,
    Sync,
    FindDuplicates,
    DiffFiles,
    DiskTreemap,
    Find,
    FindWithPaneFilter {
        recursive: bool,
    },
    FindIdentity {
        root: PathBuf,
        device: u64,
        inode: u64,
    },
    /// Put keyboard focus in the active pane's filter box.
    FocusFilter,
    Archive(PathBuf),
    SavedSearch,
    ProjectCollections,
    ToggleQueuePanel,
    /// App-wide view toggles the toolbar also offers.
    ToggleCompare,
    ToggleTheme,
    ToggleSizeBars,
    ToggleFolderSidebar,
    OperationHistory,
    OpenRecoveryCenter,
    ReviewRecovery(crate::operation::OperationId),
    OpenExternal(crate::ports::OpenRequest),
    CopyPaths(PathStyle),
    CopyText {
        text: String,
        label: String,
    },
    Notice {
        message: String,
        error: bool,
    },
    VerifyChecksum(Vec<PathBuf>),
    VerifyChecksumList(PathBuf),
    OpenFavorites,
    OpenTabs,
    OpenClosedTabs,
    ImportFavoritesGtk,
    HexPreview(PathBuf),
    FolderViewOutcome(crate::panel::ViewApplyOutcome),
    Redo,
}

impl UiRequest {
    pub(crate) const fn modal(&self) -> Option<UiModal> {
        match self {
            Self::WorkspaceProfiles => Some(UiModal::WorkspaceProfiles),
            Self::KeyboardHelp => Some(UiModal::KeyboardHelp),
            Self::Permissions(_) | Self::Timestamps(_) => Some(UiModal::Permissions),
            Self::Undo | Self::Redo => Some(UiModal::History),
            Self::Rename(_) | Self::RenameKeepExtension(_) | Self::NameNewFolder(_) => {
                Some(UiModal::Rename)
            }
            Self::BatchCreate => Some(UiModal::BatchCreate),
            Self::BatchRename => Some(UiModal::BatchRename),
            Self::Find | Self::FindWithPaneFilter { .. } | Self::FindIdentity { .. } => {
                Some(UiModal::Find)
            }
            Self::SavedSearch => Some(UiModal::SavedSearch),
            Self::ProjectCollections => Some(UiModal::Collections),
            Self::SelectMask => Some(UiModal::Mask),
            Self::GoToPath | Self::Recent | Self::OpenFavorites | Self::OpenTabs => {
                Some(UiModal::Palette)
            }
            Self::RunCommand => Some(UiModal::RunCommand),
            Self::Palette => Some(UiModal::Palette),
            Self::GatherIntoFolder
            | Self::TransferIntoCursorFolder(_)
            | Self::ToggleQueuePanel
            | Self::ToggleCompare
            | Self::ToggleTheme
            | Self::ToggleSizeBars
            | Self::ToggleFolderSidebar
            | Self::OperationHistory
            | Self::OpenRecoveryCenter
            | Self::Sync
            | Self::FindDuplicates
            | Self::DiffFiles
            | Self::DiskTreemap
            | Self::Archive(_)
            | Self::ReviewRecovery(_)
            | Self::OpenExternal(_)
            | Self::CopyPaths(_)
            | Self::CopyText { .. }
            | Self::Notice { .. }
            | Self::VerifyChecksum(_)
            | Self::ImportFavoritesGtk
            | Self::VerifyChecksumList(_)
            | Self::HexPreview(_)
            | Self::FolderViewOutcome(_)
            | Self::FocusFilter
            | Self::OpenClosedTabs => None,
        }
    }

    pub(crate) const fn coalesces_when_open(&self) -> bool {
        matches!(
            self,
            Self::WorkspaceProfiles
                | Self::KeyboardHelp
                | Self::Permissions(_)
                | Self::Timestamps(_)
                | Self::SelectMask
                | Self::RunCommand
                | Self::GoToPath
                | Self::Recent
                | Self::OpenFavorites
                | Self::OpenTabs
                | Self::Palette
                | Self::BatchRename
                | Self::Find
                | Self::FindWithPaneFilter { .. }
                | Self::FindIdentity { .. }
                | Self::SavedSearch
                | Self::ProjectCollections
        )
    }
}

#[derive(Default)]
pub struct UiRequestQueue {
    pending: VecDeque<UiRequest>,
}

impl UiRequestQueue {
    pub(crate) fn emit(&mut self, request: UiRequest) {
        self.pending.push_back(request);
    }

    /// Drain only the requests that existed at the frame boundary. Requests
    /// emitted while this snapshot is being dispatched remain queued.
    pub(crate) fn drain_snapshot(&mut self) -> Vec<UiRequest> {
        self.pending.drain(..).collect()
    }

    pub(crate) fn prepend_deferred(&mut self, requests: Vec<UiRequest>) {
        for request in requests.into_iter().rev() {
            self.pending.push_front(request);
        }
    }

    #[cfg(test)]
    pub(crate) fn has_modal(&self, modal: UiModal) -> bool {
        self.pending
            .iter()
            .any(|request| request.modal() == Some(modal))
    }

    pub(crate) fn has_any_modal(&self) -> bool {
        self.pending.iter().any(|request| request.modal().is_some())
    }

    pub(crate) fn first_pending_modal(&self) -> Option<UiModal> {
        self.pending.iter().find_map(UiRequest::modal)
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Vec<UiRequest> {
        self.pending.iter().cloned().collect()
    }
}

pub trait UiRequestSink {
    fn any_modal_open(&self) -> bool;
    fn is_modal_open(&self, modal: UiModal) -> bool;
    fn apply(&mut self, request: UiRequest);
}

/// Apply one drained frame snapshot and return requests that must retain FIFO
/// ownership until the currently open modal closes.
pub fn dispatch_snapshot(
    requests: Vec<UiRequest>,
    sink: &mut impl UiRequestSink,
) -> Vec<UiRequest> {
    let mut deferred = Vec::new();
    for request in requests {
        if let Some(modal) = request.modal() {
            if sink.is_modal_open(modal) && request.coalesces_when_open() {
                continue;
            }
            if sink.any_modal_open() {
                // Repeated emits while a dialog is open (menu or mouse) would
                // otherwise replay one identical dialog after another.
                if !deferred.contains(&request) {
                    deferred.push(request);
                }
                continue;
            }
        }
        sink.apply(request);
    }
    deferred
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeSink {
        open_modal: Option<UiModal>,
        applied: Vec<UiRequest>,
        emitted: Vec<UiRequest>,
        emit_after: Option<(UiRequest, UiRequest)>,
        toggles: usize,
    }

    impl UiRequestSink for FakeSink {
        fn any_modal_open(&self) -> bool {
            self.open_modal.is_some()
        }

        fn is_modal_open(&self, modal: UiModal) -> bool {
            self.open_modal == Some(modal)
        }

        fn apply(&mut self, request: UiRequest) {
            if request == UiRequest::ToggleQueuePanel {
                self.toggles += 1;
            }
            if let Some((trigger, emitted)) = &self.emit_after
                && &request == trigger
            {
                self.emitted.push(emitted.clone());
            }
            if let Some(modal) = request.modal() {
                self.open_modal = Some(modal);
            }
            self.applied.push(request);
        }
    }

    fn dispatch_frame(queue: &mut UiRequestQueue, sink: &mut FakeSink) {
        let deferred = dispatch_snapshot(queue.drain_snapshot(), sink);
        for request in std::mem::take(&mut sink.emitted) {
            queue.emit(request);
        }
        queue.prepend_deferred(deferred);
    }

    #[test]
    fn keyboard_help_is_modal_coalesced_and_defers_other_dialogs() {
        let mut sink = FakeSink::default();
        let deferred = dispatch_snapshot(
            vec![
                UiRequest::KeyboardHelp,
                UiRequest::KeyboardHelp,
                UiRequest::RunCommand,
            ],
            &mut sink,
        );
        assert_eq!(sink.open_modal, Some(UiModal::KeyboardHelp));
        assert_eq!(sink.applied, vec![UiRequest::KeyboardHelp]);
        assert_eq!(deferred, vec![UiRequest::RunCommand]);
    }

    #[test]
    fn request_for_the_open_modal_is_dropped_not_deferred() {
        let mut sink = FakeSink {
            open_modal: Some(UiModal::Find),
            ..FakeSink::default()
        };
        let deferred = dispatch_snapshot(
            vec![
                UiRequest::Find,
                UiRequest::FindIdentity {
                    root: PathBuf::from("/origin"),
                    device: 0,
                    inode: u64::MAX,
                },
                UiRequest::SelectMask,
                UiRequest::ToggleQueuePanel,
            ],
            &mut sink,
        );
        assert_eq!(deferred, vec![UiRequest::SelectMask]);
        assert_eq!(sink.applied, vec![UiRequest::ToggleQueuePanel]);
        // A non-coalescing request for the open modal still waits its turn.
        let mut sink = FakeSink {
            open_modal: Some(UiModal::History),
            ..FakeSink::default()
        };
        assert_eq!(
            dispatch_snapshot(vec![UiRequest::Undo], &mut sink),
            vec![UiRequest::Undo]
        );
    }

    #[test]
    fn fifo_payload_order_and_exactly_once_drain() {
        let first = PathBuf::from("/tmp/first.zip");
        let second = PathBuf::from("/tmp/second.txt");
        let mut queue = UiRequestQueue::default();
        queue.emit(UiRequest::Archive(first.clone()));
        queue.emit(UiRequest::Rename(second.clone()));
        queue.emit(UiRequest::CopyText {
            text: "body".into(),
            label: "listing".into(),
        });

        assert_eq!(
            queue.drain_snapshot(),
            vec![
                UiRequest::Archive(first),
                UiRequest::Rename(second),
                UiRequest::CopyText {
                    text: "body".into(),
                    label: "listing".into(),
                },
            ]
        );
        assert!(queue.drain_snapshot().is_empty());
    }

    #[test]
    fn snapshot_drain_leaves_requests_emitted_during_dispatch_for_next_frame() {
        let mut queue = UiRequestQueue::default();
        queue.emit(UiRequest::Palette);

        let frame = queue.drain_snapshot();
        queue.emit(UiRequest::RunCommand);

        assert_eq!(frame, vec![UiRequest::Palette]);
        assert_eq!(queue.snapshot(), vec![UiRequest::RunCommand]);
    }

    #[test]
    fn deferred_snapshot_items_stay_ahead_of_new_dispatch_emissions() {
        let mut queue = UiRequestQueue::default();
        queue.emit(UiRequest::Palette);
        queue.emit(UiRequest::RunCommand);

        let frame = queue.drain_snapshot();
        queue.emit(UiRequest::CopyPaths(PathStyle::NameOnly));
        queue.prepend_deferred(vec![frame[1].clone()]);

        assert_eq!(
            queue.snapshot(),
            vec![
                UiRequest::RunCommand,
                UiRequest::CopyPaths(PathStyle::NameOnly),
            ]
        );
    }

    #[test]
    fn modal_inspection_distinguishes_surfaces_and_effects() {
        let mut queue = UiRequestQueue::default();
        queue.emit(UiRequest::CopyPaths(PathStyle::FullPath));
        queue.emit(UiRequest::BatchRename);

        assert!(queue.has_any_modal());
        assert!(queue.has_modal(UiModal::BatchRename));
        assert!(!queue.has_modal(UiModal::Palette));

        queue.drain_snapshot();
        assert!(!queue.has_any_modal());
    }

    #[test]
    fn first_pending_modal_uses_fifo_instead_of_modal_registry_priority() {
        let mut queue = UiRequestQueue::default();
        queue.emit(UiRequest::CopyPaths(PathStyle::FullPath));
        queue.emit(UiRequest::RunCommand);
        queue.emit(UiRequest::Palette);

        assert_eq!(queue.first_pending_modal(), Some(UiModal::RunCommand));
    }

    #[test]
    fn duplicate_requests_are_retained_for_the_dispatcher_policy() {
        let mut queue = UiRequestQueue::default();
        queue.emit(UiRequest::ToggleQueuePanel);
        queue.emit(UiRequest::ToggleQueuePanel);
        queue.emit(UiRequest::Palette);
        queue.emit(UiRequest::Palette);

        assert_eq!(
            queue.drain_snapshot(),
            vec![
                UiRequest::ToggleQueuePanel,
                UiRequest::ToggleQueuePanel,
                UiRequest::Palette,
                UiRequest::Palette,
            ]
        );
    }

    #[test]
    fn dispatcher_defers_then_opens_modals_across_frames() {
        let mut queue = UiRequestQueue::default();
        let mut sink = FakeSink::default();
        queue.emit(UiRequest::RunCommand);
        queue.emit(UiRequest::Palette);

        dispatch_frame(&mut queue, &mut sink);
        assert_eq!(sink.applied, vec![UiRequest::RunCommand]);
        assert_eq!(queue.snapshot(), vec![UiRequest::Palette]);

        sink.open_modal = None;
        dispatch_frame(&mut queue, &mut sink);
        assert_eq!(
            sink.applied,
            vec![UiRequest::RunCommand, UiRequest::Palette]
        );
    }

    #[test]
    fn dispatcher_applies_both_toggle_requests() {
        let mut queue = UiRequestQueue::default();
        let mut sink = FakeSink::default();
        queue.emit(UiRequest::ToggleQueuePanel);
        queue.emit(UiRequest::ToggleQueuePanel);

        dispatch_frame(&mut queue, &mut sink);

        assert_eq!(sink.toggles, 2);
        assert!(queue.snapshot().is_empty());
    }

    #[test]
    fn hidden_view_feedback_is_non_modal_and_does_not_disturb_modal_fifo() {
        let mut queue = UiRequestQueue::default();
        let mut sink = FakeSink {
            open_modal: Some(UiModal::Palette),
            ..Default::default()
        };
        let feedback = UiRequest::FolderViewOutcome(crate::panel::ViewApplyOutcome::ReadRejected(
            crate::panel::DirStatus::Gone,
        ));
        queue.emit(feedback.clone());
        queue.emit(UiRequest::RunCommand);

        dispatch_frame(&mut queue, &mut sink);

        assert_eq!(sink.applied, vec![feedback]);
        assert_eq!(queue.snapshot(), vec![UiRequest::RunCommand]);
        assert_eq!(sink.open_modal, Some(UiModal::Palette));
    }

    #[test]
    fn dispatcher_serializes_undo_then_redo() {
        let mut queue = UiRequestQueue::default();
        let mut sink = FakeSink::default();
        queue.emit(UiRequest::Undo);
        queue.emit(UiRequest::Redo);

        dispatch_frame(&mut queue, &mut sink);
        assert_eq!(sink.applied, vec![UiRequest::Undo]);
        assert_eq!(queue.snapshot(), vec![UiRequest::Redo]);

        sink.open_modal = None;
        dispatch_frame(&mut queue, &mut sink);
        assert_eq!(sink.applied, vec![UiRequest::Undo, UiRequest::Redo]);
    }

    #[test]
    fn dispatcher_preserves_all_rename_and_archive_payloads_in_order() {
        let requests = [
            UiRequest::Rename(PathBuf::from("/tmp/rename-a")),
            UiRequest::Rename(PathBuf::from("/tmp/rename-b")),
            UiRequest::Archive(PathBuf::from("/tmp/archive-a.zip")),
            UiRequest::Archive(PathBuf::from("/tmp/archive-b.zip")),
        ];
        let mut queue = UiRequestQueue::default();
        let mut sink = FakeSink::default();
        for request in requests.iter().cloned() {
            queue.emit(request);
        }

        for _ in 0..requests.len() {
            dispatch_frame(&mut queue, &mut sink);
            sink.open_modal = None;
        }

        // Renames are modal and keep FIFO order behind each other; archives
        // open a pane tool and never wait behind a dialog.
        assert_eq!(
            sink.applied,
            vec![
                requests[0].clone(),
                requests[2].clone(),
                requests[3].clone(),
                requests[1].clone(),
            ]
        );
        assert!(queue.snapshot().is_empty());
    }

    #[test]
    fn emissions_during_dispatch_stay_behind_deferred_requests() {
        let emitted = UiRequest::Archive(PathBuf::from("/tmp/emitted.zip"));
        let mut queue = UiRequestQueue::default();
        let mut sink = FakeSink {
            emit_after: Some((UiRequest::RunCommand, emitted.clone())),
            ..Default::default()
        };
        queue.emit(UiRequest::RunCommand);
        queue.emit(UiRequest::Palette);

        dispatch_frame(&mut queue, &mut sink);

        assert_eq!(queue.snapshot(), vec![UiRequest::Palette, emitted]);
    }

    #[test]
    fn recovery_requests_open_a_panel_not_a_modal() {
        let operation_id = crate::operation::OperationId("safe-op".to_string());
        let mut queue = UiRequestQueue::default();
        let mut sink = FakeSink {
            open_modal: Some(UiModal::Palette),
            ..Default::default()
        };
        queue.emit(UiRequest::OpenRecoveryCenter);
        queue.emit(UiRequest::ReviewRecovery(operation_id.clone()));

        dispatch_frame(&mut queue, &mut sink);

        // Neither waits behind the open palette: they target the Operations
        // panel, which coexists with modals.
        assert_eq!(
            sink.applied,
            vec![
                UiRequest::OpenRecoveryCenter,
                UiRequest::ReviewRecovery(operation_id),
            ]
        );
        assert_eq!(sink.open_modal, Some(UiModal::Palette));
    }

    #[test]
    fn identical_requests_deferred_behind_a_modal_replay_once() {
        let rename = UiRequest::Rename(PathBuf::from("/tmp/rename-twice"));
        let mut queue = UiRequestQueue::default();
        let mut sink = FakeSink {
            open_modal: Some(UiModal::Palette),
            ..Default::default()
        };
        queue.emit(UiRequest::Undo);
        queue.emit(rename.clone());
        dispatch_frame(&mut queue, &mut sink);
        queue.emit(UiRequest::Undo);
        queue.emit(rename.clone());
        dispatch_frame(&mut queue, &mut sink);

        assert!(sink.applied.is_empty());
        assert_eq!(queue.snapshot(), vec![UiRequest::Undo, rename]);
    }
}
