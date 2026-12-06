use super::*;
use crate::testutil::TempDir;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex, mpsc};

struct ScriptedTrashPort {
    outcomes: Mutex<VecDeque<crate::ports::TrashItemOutcome>>,
    calls: Mutex<Vec<PathBuf>>,
}

/// Trashes one item at a time, each only after the test releases it, so the
/// worker's progress is deterministic while the test inspects it.
struct GatedTrashPort {
    release: Mutex<mpsc::Receiver<()>>,
}

impl crate::ports::TrashPort for GatedTrashPort {
    fn move_to_trash(&self, target: &crate::ports::TrashTarget) -> crate::ports::TrashItemOutcome {
        self.release
            .lock()
            .unwrap()
            .recv()
            .expect("test releases the Trash call");
        let _ = std::fs::remove_file(&target.path);
        crate::ports::TrashItemOutcome::Trashed
    }
}

struct FixedFreeSpacePort {
    outcome: crate::ports::SpaceProbeOutcome,
    relation: crate::ports::VolumeRelation,
}

struct InjectedPersistence {
    bytes: Mutex<Vec<u8>>,
    commits: AtomicUsize,
}

impl crate::persistence::Persist for InjectedPersistence {
    fn read(
        &self,
        _path: &Path,
        max_bytes: usize,
    ) -> Result<crate::persistence::ReadOutcome, crate::persistence::ReadFailure> {
        let bytes = self.bytes.lock().unwrap().clone();
        assert!(bytes.len() <= max_bytes);
        let revision = crate::persistence::Revision::from_bytes(&bytes);
        Ok(crate::persistence::ReadOutcome::Present { bytes, revision })
    }

    fn commit(
        &self,
        _path: &Path,
        bytes: &[u8],
        _expected: crate::persistence::ExpectedRevision,
    ) -> Result<crate::persistence::AtomicWriteOutcome, crate::persistence::PreCommitError> {
        self.commits.fetch_add(1, Ordering::Relaxed);
        *self.bytes.lock().unwrap() = bytes.to_vec();
        Ok(crate::persistence::AtomicWriteOutcome::Durable)
    }
}

impl crate::ports::FreeSpacePort for FixedFreeSpacePort {
    fn probe(&self, _path: &Path) -> crate::ports::SpaceProbeOutcome {
        self.outcome.clone()
    }

    fn volume_relation(&self, _source: &Path, _target: &Path) -> crate::ports::VolumeRelation {
        self.relation.clone()
    }
}

impl ScriptedTrashPort {
    fn new(outcomes: impl IntoIterator<Item = crate::ports::TrashItemOutcome>) -> Self {
        Self {
            outcomes: Mutex::new(outcomes.into_iter().collect()),
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl crate::ports::TrashPort for ScriptedTrashPort {
    fn move_to_trash(&self, target: &crate::ports::TrashTarget) -> crate::ports::TrashItemOutcome {
        self.calls.lock().unwrap().push(target.path.clone());
        let outcome = self
            .outcomes
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted Trash outcome");
        if outcome == crate::ports::TrashItemOutcome::Trashed {
            let _ = if target.path.is_dir() {
                std::fs::remove_dir_all(&target.path)
            } else {
                std::fs::remove_file(&target.path)
            };
        }
        outcome
    }
}

fn ready_trash_item(path: &Path) -> crate::ports::TrashBatchItem {
    crate::ports::TrashBatchItem::Ready(crate::ports::TrashTarget {
        path: path.to_path_buf(),
        expected: crate::path_identity::PathIdentity::observe(path).unwrap(),
    })
}

fn workspace_with_trash(
    left: &TempDir,
    right: &TempDir,
    trash: Arc<impl crate::ports::TrashPort + 'static>,
) -> Workspace {
    let mut workspace = Workspace::with_ports(
        left.path().to_path_buf(),
        right.path().to_path_buf(),
        trash,
        Arc::new(TestFreeSpacePort),
    );
    workspace.left.refresh();
    workspace.right.refresh();
    workspace
}

fn workspace(left: &TempDir, right: &TempDir) -> Workspace {
    let mut ws = Workspace::new(left.path().to_path_buf(), right.path().to_path_buf());
    ws.left.refresh();
    ws.right.refresh();
    ws
}

#[test]
fn context_duplicate_stages_keep_both_in_the_same_folder() {
    let left = TempDir::new();
    let right = TempDir::new();
    let file = left.file("note.txt", "original");
    let mut ws = workspace(&left, &right);
    let entry = ws
        .left
        .entries()
        .iter()
        .find(|entry| entry.path == file)
        .cloned()
        .expect("listed file");
    let crate::panel::ListingIdentity::Captured(expected) = entry.identity else {
        panic!("listing captured the identity");
    };

    ws.request_context_duplicate(
        ActivePanel::Left,
        &crate::ports::ContextMenuTarget {
            path: file,
            expected,
        },
    );

    let Some(PendingOp::Transfer(transfer)) = &ws.pending_op else {
        panic!("duplicate transfer staged");
    };
    assert_eq!(transfer.kind, TransferKind::Copy);
    assert_eq!(transfer.policy, OverwritePolicy::KeepBoth);
    assert_eq!(transfer.target, left.path());
    assert!(transfer.start_when_ready);
    assert_eq!(transfer.entries.len(), 1);
}

#[test]
fn duplicate_selection_copies_visible_files_and_folders_beside_their_originals() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let file = right.file("project.txt", "source bytes");
    let folder = right.dir("project.assets");
    std::fs::write(folder.join("nested.dat"), b"nested bytes").unwrap();
    let existing = right.file("project copy.txt", "existing copy");
    let hidden = right.file("hidden.txt", "outside filter");
    let mut ws = workspace(&left, &right);
    ws.active = ActivePanel::Right;
    ws.right.extend_selection([file.clone(), folder, hidden]);
    ws.right.set_filter("project".into(), Default::default());
    let opposite = ws.tab_snapshot(ActivePanel::Left);
    ws.name_policy.collision = crate::filesystem_policy::CollisionPolicy::Skip;

    ws.execute(Command::DuplicateSelection);
    let Some(PendingOp::Transfer(transfer)) = &ws.pending_op else {
        panic!("duplicate transfer staged");
    };
    assert_eq!(transfer.target, right.path());
    assert_eq!(transfer.policy, OverwritePolicy::KeepBoth);
    assert_eq!(transfer.entries.len(), 2);
    assert!(transfer.start_when_ready);
    ws.finish_space_probe();
    assert!(
        ws.active_transfer().is_some(),
        "duplicate starts after preflight"
    );
    wait_transfer(&mut ws);

    assert_eq!(std::fs::read(file).unwrap(), b"source bytes");
    assert_eq!(std::fs::read(existing).unwrap(), b"existing copy");
    assert_eq!(
        std::fs::read(right.path().join("project copy 2.txt")).unwrap(),
        b"source bytes",
    );
    assert_eq!(
        std::fs::read(right.path().join("project.assets copy/nested.dat")).unwrap(),
        b"nested bytes",
    );
    assert!(!right.path().join("hidden copy.txt").exists());
    assert_eq!(ws.tab_snapshot(ActivePanel::Left), opposite);
}

#[test]
fn duplicate_selection_does_not_fall_back_to_cursor_for_a_filtered_selection() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let hidden = left.file("hidden.txt", "selected");
    let cursor = left.file("visible.txt", "cursor");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(hidden);
    ws.left.set_filter("visible".into(), Default::default());
    ws.left.focus_child("visible.txt".into());
    assert_eq!(ws.left.cursor_entry().unwrap().path, cursor);
    let command = Command::DuplicateSelection;
    assert!(!crate::command::availability(command, &ws.command_context()).enabled);
    ws.execute(command);
    assert!(ws.pending_op.is_none());

    ws.left.clear_selection();
    assert!(crate::command::availability(command, &ws.command_context()).enabled);
    ws.execute(command);
    let Some(PendingOp::Transfer(transfer)) = &ws.pending_op else {
        panic!("highlighted file staged");
    };
    assert_eq!(transfer.entries.len(), 1);
    assert_eq!(transfer.entries[0].path, cursor);
}

#[test]
fn workspace_uses_the_injected_persistence_for_bookmark_load_and_save() {
    let left = TempDir::new();
    let right = TempDir::new();
    let persistence = Arc::new(InjectedPersistence {
        bytes: Mutex::new(
            br#"{"items":[{"name":"Injected","path":"/injected","slot":3}]}"#.to_vec(),
        ),
        commits: AtomicUsize::new(0),
    });
    let mut workspace = Workspace::with_ports_and_views(
        left.path().to_path_buf(),
        right.path().to_path_buf(),
        [crate::panel::ViewConfig::default(); 2],
        Arc::new(TestTrashPort),
        Arc::new(TestFreeSpacePort),
        persistence.clone(),
    );

    assert_eq!(workspace.bookmarks.items[0].name, "Injected");
    workspace.bookmarks.add("Saved", "/saved");
    workspace.save_bookmarks();

    assert_eq!(persistence.commits.load(Ordering::Relaxed), 1);
    let written: serde_json::Value =
        serde_json::from_slice(&persistence.bytes.lock().unwrap()).unwrap();
    assert_eq!(written["store"], "commander.bookmarks");
    assert_eq!(written["payload"]["items"].as_array().unwrap().len(), 2);
}

#[test]
fn favorite_edits_reorder_clear_slot_remove_and_persist() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let persistence = Arc::new(InjectedPersistence {
        bytes: Mutex::new(
            br#"{"items":[{"name":"a","path":"/a","slot":1},{"name":"b","path":"/b"},{"name":"c","path":"/c"}]}"#
                .to_vec(),
        ),
        commits: AtomicUsize::new(0),
    });
    let mut ws = Workspace::with_ports_and_views(
        left.path().to_path_buf(),
        right.path().to_path_buf(),
        [crate::panel::ViewConfig::default(); 2],
        Arc::new(TestTrashPort),
        Arc::new(TestFreeSpacePort),
        persistence.clone(),
    );
    let names = |ws: &Workspace| -> Vec<String> {
        ws.bookmarks.items.iter().map(|b| b.name.clone()).collect()
    };
    let commits = || persistence.commits.load(Ordering::Relaxed);

    // No-op edits change and save nothing.
    ws.edit_favorite(Path::new("/a"), FavoriteEdit::MoveUp);
    ws.edit_favorite(Path::new("/c"), FavoriteEdit::MoveDown);
    ws.edit_favorite(Path::new("/b"), FavoriteEdit::ClearSlot);
    ws.edit_favorite(Path::new("/missing"), FavoriteEdit::Remove);
    assert_eq!(commits(), 0);

    ws.edit_favorite(Path::new("/c"), FavoriteEdit::MoveUp);
    assert_eq!(names(&ws), ["a", "c", "b"]);
    ws.edit_favorite(Path::new("/a"), FavoriteEdit::MoveDown);
    assert_eq!(names(&ws), ["c", "a", "b"]);
    ws.edit_favorite(Path::new("/a"), FavoriteEdit::ClearSlot);
    assert_eq!(ws.bookmarks.by_slot(1), None);
    ws.edit_favorite(Path::new("/b"), FavoriteEdit::Remove);
    assert_eq!(names(&ws), ["c", "a"]);
    assert_eq!(commits(), 4);

    let written: serde_json::Value =
        serde_json::from_slice(&persistence.bytes.lock().unwrap()).unwrap();
    let saved: Vec<&str> = written["payload"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert_eq!(saved, ["c", "a"]);
}

#[test]
fn favorite_label_and_slot_edits_save_only_real_changes_and_reload_with_same_identity() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let persistence = Arc::new(InjectedPersistence {
        bytes: Mutex::new(
            br#"{"items":[{"name":"a","path":"/a","slot":1},{"name":"b","path":"/b"}]}"#.to_vec(),
        ),
        commits: AtomicUsize::new(0),
    });
    let mut ws = Workspace::with_ports_and_views(
        left.path().into(),
        right.path().into(),
        [crate::panel::ViewConfig::default(); 2],
        Arc::new(TestTrashPort),
        Arc::new(TestFreeSpacePort),
        persistence.clone(),
    );
    let root = ws.left.current_path.clone();
    for edit in [
        FavoriteEdit::Rename("b".into()),
        FavoriteEdit::Rename("\n".into()),
        FavoriteEdit::AssignSlot(0),
        FavoriteEdit::AssignSlot(10),
    ] {
        ws.edit_favorite(Path::new("/b"), edit);
    }
    ws.edit_favorite(Path::new("/missing"), FavoriteEdit::Rename("Other".into()));
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 0);
    ws.edit_favorite(Path::new("/b"), FavoriteEdit::Rename(" Проект UI ".into()));
    ws.edit_favorite(Path::new("/b"), FavoriteEdit::AssignSlot(1));
    ws.edit_favorite(Path::new("/b"), FavoriteEdit::AssignSlot(1));
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 2);
    assert_eq!(ws.left.current_path, root);
    assert_eq!(ws.bookmarks.items[0].slot, None);
    assert_eq!(ws.bookmarks.items[1].name, "Проект UI");
    assert_eq!(ws.bookmarks.by_slot(1).unwrap().path, Path::new("/b"));
    let loaded = crate::bookmarks::load_with(persistence.as_ref());
    assert_eq!(loaded.store, ws.bookmarks);
}

#[test]
fn reviewed_favorite_import_is_append_only_persistent_idempotent_and_fail_closed() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let persistence = Arc::new(InjectedPersistence {
        bytes: Mutex::new(br#"{"items":[{"name":"Old","path":"/old","slot":3}]}"#.to_vec()),
        commits: AtomicUsize::new(0),
    });
    let mut ws = Workspace::with_ports_and_views(
        left.path().into(),
        right.path().into(),
        [crate::panel::ViewConfig::default(); 2],
        Arc::new(TestTrashPort),
        Arc::new(TestFreeSpacePort),
        persistence.clone(),
    );
    let source = "file:///old Replacement
file:///new New
file:///unchecked Unchecked
";
    let mut preview = crate::bookmark_exchange::parse(source, &ws.bookmarks).unwrap();
    preview.rows[2].selected = false;
    let original = ws.bookmarks.items[0].clone();
    let paths = (ws.left.current_path.clone(), ws.right.current_path.clone());
    assert!(ws.import_favorites("changed", &preview).is_err());
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 0);
    assert_eq!(ws.import_favorites(source, &preview).unwrap(), 1);
    assert_eq!(ws.bookmarks.items[0], original);
    assert_eq!(ws.bookmarks.items[1].path, Path::new("/new"));
    assert_eq!(ws.bookmarks.items[1].slot, None);
    assert!(!ws.bookmarks.contains(Path::new("/unchecked")));
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 1);
    assert_eq!(ws.import_favorites(source, &preview).unwrap(), 0);
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 1);
    assert_eq!(
        crate::bookmarks::load_with(persistence.as_ref()).store,
        ws.bookmarks
    );
    assert_eq!(
        (ws.left.current_path.clone(), ws.right.current_path.clone()),
        paths
    );
    let new_source = "file:///blocked Blocked";
    let preview = crate::bookmark_exchange::parse(new_source, &ws.bookmarks).unwrap();
    let before = ws.bookmarks.clone();
    let bytes = persistence.bytes.lock().unwrap().clone();
    ws.bookmark_gate
        .block(crate::persistence::LoadStatus::FutureVersion);
    assert!(ws.import_favorites(new_source, &preview).is_err());
    assert_eq!(ws.bookmarks, before);
    assert_eq!(*persistence.bytes.lock().unwrap(), bytes);
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 1);
}

#[test]
fn xbel_favorites_merge_persists_only_reviewed_new_paths_and_exports_live_store() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let persistence = Arc::new(InjectedPersistence {
        bytes: Mutex::new(br#"{"items":[{"name":"Old","path":"/old","slot":3}]}"#.to_vec()),
        commits: AtomicUsize::new(0),
    });
    let mut ws = Workspace::with_ports_and_views(
        left.path().into(),
        right.path().into(),
        [crate::panel::ViewConfig::default(); 2],
        Arc::new(TestTrashPort),
        Arc::new(TestFreeSpacePort),
        persistence.clone(),
    );
    let source = "<xbel><bookmark href='file:///old'><title>Replacement</title></bookmark><folder><bookmark href='file:///missing/new'><title>New &amp; XML</title></bookmark><bookmark href='file:///missing/skipped'/></folder></xbel>";
    let mut preview = crate::bookmark_exchange::parse(source, &ws.bookmarks).unwrap();
    preview.rows[2].selected = false;
    let panes = (ws.left.current_path.clone(), ws.right.current_path.clone());
    assert_eq!(ws.import_favorites(source, &preview).unwrap(), 1);
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 1);
    assert_eq!(ws.bookmarks.items[0].name, "Old");
    assert_eq!(ws.bookmarks.items[0].slot, Some(3));
    assert_eq!(ws.bookmarks.items[1].name, "New & XML");
    assert!(ws.bookmarks.items[1].slot.is_none());
    assert_eq!(
        crate::bookmarks::load_with(persistence.as_ref()).store,
        ws.bookmarks
    );
    assert_eq!(ws.import_favorites(source, &preview).unwrap(), 0);
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 1);
    ws.execute(Command::ExportFavoritesXbel);
    let requests = ws.drain_ui_requests();
    let Some(UiRequest::CopyText { text, label }) = requests.last() else {
        panic!("missing XBEL export")
    };
    assert_eq!(label, "XBEL bookmarks");
    let parsed =
        crate::bookmark_exchange::parse(text, &crate::bookmarks::Bookmarks::default()).unwrap();
    assert_eq!(parsed.rows.len(), 2);
    assert_eq!(
        (ws.left.current_path.clone(), ws.right.current_path.clone()),
        panes
    );
    ws.bookmarks.items.clear();
    ws.execute(Command::ExportFavoritesXbel);
    assert!(matches!(
        &ws.drain_ui_requests()[..],
        [UiRequest::Notice { error: true, .. }]
    ));
}

#[test]
fn favorite_exchange_commands_use_text_requests_without_cursor_or_selection() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&left, &right);
    ws.bookmarks.items.clear();
    ws.bookmarks.add("Pinned", "/missing/a b");
    ws.execute(Command::ImportFavoritesGtk);
    assert_eq!(ws.drain_ui_requests(), vec![UiRequest::ImportFavoritesGtk]);
    ws.execute(Command::ExportFavoritesGtk);
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::CopyText {
            text: "file:///missing/a%20b Pinned\n".into(),
            label: "GTK bookmarks".into()
        }]
    );
    ws.bookmarks.items.clear();
    ws.execute(Command::ExportFavoritesGtk);
    assert!(matches!(
        &ws.drain_ui_requests()[..],
        [UiRequest::Notice { error: true, .. }]
    ));
}

#[test]
fn favorite_import_commit_failure_keeps_the_prior_live_and_persisted_model() {
    struct RejectSave(InjectedPersistence);
    impl crate::persistence::Persist for RejectSave {
        fn read(
            &self,
            path: &Path,
            max_bytes: usize,
        ) -> Result<crate::persistence::ReadOutcome, crate::persistence::ReadFailure> {
            crate::persistence::Persist::read(&self.0, path, max_bytes)
        }
        fn commit(
            &self,
            _path: &Path,
            _bytes: &[u8],
            _expected: crate::persistence::ExpectedRevision,
        ) -> Result<crate::persistence::AtomicWriteOutcome, crate::persistence::PreCommitError>
        {
            self.0.commits.fetch_add(1, Ordering::Relaxed);
            Err(crate::persistence::PreCommitError::Conflict)
        }
    }
    let (left, right) = (TempDir::new(), TempDir::new());
    let persistence = Arc::new(RejectSave(InjectedPersistence {
        bytes: Mutex::new(br#"{"items":[{"name":"Old","path":"/old","slot":3}]}"#.to_vec()),
        commits: AtomicUsize::new(0),
    }));
    let mut ws = Workspace::with_ports_and_views(
        left.path().into(),
        right.path().into(),
        [crate::panel::ViewConfig::default(); 2],
        Arc::new(TestTrashPort),
        Arc::new(TestFreeSpacePort),
        persistence.clone(),
    );
    let old = ws.bookmarks.clone();
    let source = "file:///new New";
    let preview = crate::bookmark_exchange::parse(source, &ws.bookmarks).unwrap();
    assert!(ws.import_favorites(source, &preview).is_err());
    assert_eq!(persistence.0.commits.load(Ordering::Relaxed), 1);
    assert_eq!(ws.bookmarks, old);
    assert_eq!(crate::bookmarks::load_with(persistence.as_ref()).store, old);
    ws.bookmarks.add("A first", "/aaa");
    let before_sort = ws.bookmarks.clone();
    assert!(
        ws.sort_favorites(crate::bookmarks::FavoriteOrder::Name)
            .is_err()
    );
    assert_eq!(ws.bookmarks, before_sort);
    assert_eq!(crate::bookmarks::load_with(persistence.as_ref()).store, old);
    assert_eq!(persistence.0.commits.load(Ordering::Relaxed), 2);
}

fn test_transfer_spec(operation_id: &str, target: &Path) -> TransferSpec {
    TransferSpec {
        operation_id: crate::operation::OperationId(operation_id.to_string()),
        group_id: None,
        kind: TransferKind::Move,
        entries: Vec::new(),
        expectations: Vec::new(),
        target: target.to_path_buf(),
        policy: OverwritePolicy::Ask,
        method: CopyMethod::Native,
        durability: crate::operation::DurabilityProfile::default(),
        version_retention: crate::operation::VersionRetentionPolicy::default(),
        name_policy: crate::filesystem_policy::NamePolicy::default(),
        symlink_policy: crate::filesystem_policy::SymlinkPolicy::default(),
        preflight_bytes: None,
        post_success: None,
        rollback_cleanup: None,
        rollback_cleanup_identity: None,
        mount_wait_override: None,
        before_commit: None,
        before_post_success: None,
        before_terminal_publish: None,
        journal_enabled: false,
    }
}

fn interrupt_history_replay(
    workspace: &mut Workspace,
    operation_id: &crate::operation::OperationId,
    target: &Path,
    placements: Vec<(PathBuf, PathBuf)>,
) {
    workspace.record_history_for_test(crate::undo::Action::Rename {
        from: target.join("history-old"),
        to: target.join("history-new"),
    });
    let replay = workspace.begin_history_replay_for_test(crate::undo::ReplayDirection::Undo);
    let progress = workspace.launch_test_transfer(
        test_transfer_spec(&operation_id.0, target),
        transfer_queue::HistoryIntent::replay(replay.reservation),
    );
    {
        let mut progress = crate::lock_util::recover(&progress);
        progress.finished = true;
        progress.errors.push("interrupted replay".to_string());
        progress.placements = placements;
    }
    assert!(workspace.poll_transfer(|| {}).terminal.is_none());
    workspace.dismiss_transfer(|| {});
}

fn assert_mount_wait_interruption(label: &str, cancel: bool, reconnect_wins: bool) {
    let journal = TempDir::new();
    let _journal = crate::operation_journal::use_test_journal(journal.path().join("journal.json"));
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("mount-race.txt", "payload");
    let entry =
        FileEntry::from_meta(source.clone(), &std::fs::symlink_metadata(&source).unwrap()).unwrap();
    let operation_id = crate::operation::OperationId::new();
    let mut spec = test_transfer_spec(&operation_id.0, right.path());
    spec.kind = TransferKind::Copy;
    spec.entries = vec![entry.clone()];
    spec.expectations = transfer::capture_expectations(std::slice::from_ref(&entry), right.path());
    spec.journal_enabled = true;

    let calls = Arc::new(AtomicUsize::new(0));
    let wait_calls = Arc::clone(&calls);
    let barrier = Arc::new(Barrier::new(2));
    let wait_barrier = Arc::clone(&barrier);
    let (waiting_tx, waiting_rx) = mpsc::sync_channel(1);
    spec.mount_wait_override = Some(Arc::new(move || {
        match wait_calls.fetch_add(1, Ordering::SeqCst) {
            0 => Ok(()), // initial operation-level mount check
            1 => {
                let _ = waiting_tx.send(());
                wait_barrier.wait();
                if reconnect_wins {
                    Ok(())
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "user interrupted deterministic mount wait",
                    ))
                }
            }
            call => panic!("unexpected mount wait call {call}"),
        }
    }));

    let workload =
        crate::workload::DeterministicWorkload::new(crate::workload::SchedulerLimits::default());
    let mut ws = workspace(&left, &right);
    ws.enqueue_with_history(spec, transfer_queue::HistoryIntent::None);
    ws.pump_queue_with_workload(workload.handle(), || {});
    let progress = ws
        .active_transfer_view()
        .expect("mount-wait transfer is active")
        .progress;
    let runner = workload.clone();
    let worker = std::thread::spawn(move || {
        assert!(runner.run_next());
    });
    waiting_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("worker reached per-entry mount wait");

    if cancel {
        ws.cancel_transfer();
    } else {
        ws.stop_transfer_after_current();
    }
    barrier.wait();
    worker.join().expect("deterministic worker");

    let state = crate::lock_util::recover(&progress);
    assert!(state.finished, "{label}");
    assert_eq!(state.cancelled, cancel, "{label}");
    assert_eq!(state.stopped, !cancel, "{label}");
    assert_eq!(state.files_done, 0, "{label}");
    assert_eq!(state.copied_bytes, 0, "{label}");
    assert!(state.errors.is_empty(), "{label}: {:?}", state.errors);
    assert!(state.failures.is_empty(), "{label}: {:?}", state.failures);
    drop(state);

    assert!(source.is_file(), "{label}: source was mutated");
    assert!(
        !right.path().join("mount-race.txt").exists(),
        "{label}: destination was mutated"
    );
    let operation =
        crate::operation_journal::operation(&operation_id).expect("interrupted journal");
    assert_eq!(
        operation.status,
        crate::operation_journal::OperationStatus::Stopped,
        "{label}"
    );
    assert_eq!(operation.steps.len(), 1, "{label}");
    assert_eq!(
        operation.steps[0].status,
        crate::operation_journal::StepStatus::Planned,
        "{label}"
    );
    assert_eq!(operation.steps[0].attempts, 0, "{label}");
    assert!(operation.steps[0].failure.is_none(), "{label}");

    let report = ws
        .poll_transfer(|| {})
        .terminal
        .expect("interrupted terminal report");
    assert_eq!(
        report.terminal,
        if cancel {
            TransferTerminalState::Cancelled
        } else {
            TransferTerminalState::Stopped
        },
        "{label}"
    );
    assert!(
        ws.poll_transfer(|| {}).terminal.is_none(),
        "{label}: terminal report repeated"
    );
}

#[test]
fn mount_reconnect_does_not_beat_cancel_or_stop() {
    assert_mount_wait_interruption("cancel after reconnect", true, true);
    assert_mount_wait_interruption("stop after reconnect", false, true);
}

#[test]
fn user_interrupted_mount_wait_does_not_complete_or_fail_step() {
    assert_mount_wait_interruption("cancelled Interrupted", true, false);
    assert_mount_wait_interruption("stopped Interrupted", false, false);
}

#[test]
fn command_context_counts_only_actionable_filtered_selection() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let file = left.file("report.txt", "data");
    let folder = left.dir("Archive");
    let mut ws = workspace(&left, &right);

    ws.left.select_path(file.clone());
    let cursor = ws
        .left
        .filtered_entries()
        .iter()
        .position(|entry| entry.path == folder)
        .unwrap()
        + 1;
    ws.left.set_cursor(cursor);
    let context = ws.command_context();
    let action_bar = ws.action_bar_command_context();
    assert_eq!(context.visible_entries, 2);
    assert_eq!(context.selected_entries, 1);
    assert_eq!(context.picked_entries, 1);
    assert!(context.cursor_is_dir);
    assert!(context.can_transfer_into_cursor_folder);
    assert_eq!(action_bar.selected_entries, 1);
    assert!(action_bar.can_transfer_into_cursor_folder);

    ws.left.set_search_query("does-not-match");
    let filtered = ws.command_context();
    assert_eq!(filtered.visible_entries, 0);
    assert_eq!(filtered.selected_entries, 0);
    assert_eq!(filtered.picked_entries, 0);
    assert_eq!(filtered.listing_entries, 0);
    assert_eq!(ws.action_bar_command_context().picked_entries, 0);
}

fn apply_batch_rename(
    ws: &mut Workspace,
    rule: &crate::rename::RenameRule,
) -> Result<usize, String> {
    let context = ws
        .batch_rename_context()
        .ok_or("Nothing selected to rename")?;
    ws.apply_batch_rename_in(&context, rule)
}

fn apply_sync(ws: &mut Workspace, actions: &[crate::sync::SyncAction]) {
    let left_dir = ws.left.current_path.clone();
    let right_dir = ws.right.current_path.clone();
    ws.apply_sync_between(actions, &left_dir, &right_dir, || {});
}

/// A followed-metadata listing row for `path`, as a transfer source.
fn entry_for(path: &Path) -> FileEntry {
    let meta = std::fs::metadata(path).unwrap();
    FileEntry::from_meta(path.to_path_buf(), &meta).unwrap()
}

fn wait_transfer(ws: &mut Workspace) {
    if ws.active_transfer().is_none() && matches!(ws.pending_op, Some(PendingOp::Transfer(_))) {
        ws.finish_space_probe();
        if ws.active_transfer().is_none() {
            ws.start_transfer(|| {});
        }
    }
    let state = ws
        .active_transfer()
        .cloned()
        .expect("transfer should be running");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !state.lock().unwrap().finished {
        assert!(std::time::Instant::now() < deadline, "transfer timed out");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    ws.poll_transfer(|| {});
}

/// Drive the queue to completion: wait out the active transfer and any jobs
/// queued behind it, polling between each.
fn drain_transfers(ws: &mut Workspace) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while ws.active_transfer().is_some() || matches!(ws.pending_op, Some(PendingOp::Transfer(_))) {
        wait_transfer(ws);
        assert!(
            std::time::Instant::now() < deadline,
            "queue drain timed out"
        );
    }
}

#[test]
fn terminal_publication_waits_for_journal_finalization() {
    let journal = TempDir::new();
    let _journal = crate::operation_journal::use_test_journal(journal.path().join("journal.json"));
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("boundary.txt", "boundary");
    let entry =
        FileEntry::from_meta(source.clone(), &std::fs::symlink_metadata(&source).unwrap()).unwrap();
    let operation_id = crate::operation::OperationId::new();
    let mut spec = test_transfer_spec(&operation_id.0, right.path());
    spec.kind = TransferKind::Copy;
    spec.expectations = transfer::capture_expectations(std::slice::from_ref(&entry), right.path());
    spec.entries = vec![entry];
    spec.journal_enabled = true;

    let barrier = Arc::new(Barrier::new(2));
    let worker_barrier = Arc::clone(&barrier);
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    spec.before_terminal_publish = Some(Arc::new(move || {
        let _ = entered_tx.send(());
        worker_barrier.wait();
    }));

    let workload =
        crate::workload::DeterministicWorkload::new(crate::workload::SchedulerLimits::default());
    let mut ws = workspace(&left, &right);
    ws.enqueue_with_history(spec, transfer_queue::HistoryIntent::None);
    ws.pump_queue_with_workload(workload.handle(), || {});
    let progress = ws
        .active_transfer_view()
        .expect("boundary transfer active")
        .progress;
    let runner = workload.clone();
    let worker = std::thread::spawn(move || {
        assert!(runner.run_next());
    });
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("worker reached terminal publication barrier");

    let before = ws.poll_transfer(|| {});
    let journal_is_terminal = crate::operation_journal::operation(&operation_id)
        .map(|operation| operation.status.is_terminal())
        .unwrap_or(false);
    let progress_is_terminal = crate::lock_util::recover(&progress).finished;
    ws.cancel_transfer();
    let late_cancelled = crate::lock_util::recover(&progress).cancelled;
    barrier.wait();
    worker.join().expect("deterministic worker");

    assert!(journal_is_terminal, "journal finalized before the barrier");
    assert!(!progress_is_terminal, "finished leaked before finalization");
    assert!(
        !late_cancelled,
        "completed finalization rejects a late cancellation"
    );
    assert!(before.terminal.is_none(), "poll detached a live worker");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !crate::lock_util::recover(&progress).finished {
        assert!(std::time::Instant::now() < deadline, "transfer timed out");
        std::thread::yield_now();
    }
    assert_eq!(
        ws.poll_transfer(|| {})
            .terminal
            .expect("clean terminal report")
            .terminal,
        TransferTerminalState::Done
    );
}

#[test]
fn zero_entry_recovery_stop_before_worker_keeps_required_cleanup_unfinished() {
    let journal = TempDir::new();
    let _journal = crate::operation_journal::use_test_journal(journal.path().join("journal.json"));
    let (left, right) = (TempDir::new(), TempDir::new());
    let cleanup = left.dir("recovery-cleanup");
    let operation_id = crate::operation::OperationId::new();
    let mut spec = test_transfer_spec(&operation_id.0, right.path());
    spec.post_success = Some(PostTransferAction::RemoveEmptyDir(cleanup.clone()));
    spec.journal_enabled = true;
    let workload =
        crate::workload::DeterministicWorkload::new(crate::workload::SchedulerLimits::default());
    let mut ws = workspace(&left, &right);
    ws.enqueue_with_history(spec, transfer_queue::HistoryIntent::None);
    ws.pump_queue_with_workload(workload.handle(), || {});
    let progress = ws
        .active_transfer_view()
        .expect("zero-entry recovery is active")
        .progress;

    ws.stop_transfer_after_current();
    assert!(workload.run_next());

    let state = crate::lock_util::recover(&progress);
    assert!(state.finished);
    assert!(state.stopped);
    assert!(state.stop_requested);
    drop(state);
    assert!(
        cleanup.exists(),
        "a stopped recovery must not pretend required cleanup completed"
    );
    assert_eq!(
        crate::operation_journal::operation(&operation_id)
            .expect("recovery journal")
            .status,
        crate::operation_journal::OperationStatus::Stopped
    );
    let report = ws
        .poll_transfer(|| {})
        .terminal
        .expect("stopped recovery report");
    assert_eq!(report.terminal, TransferTerminalState::Stopped);
    assert!(ws.poll_transfer(|| {}).terminal.is_none());
}

#[test]
fn cancellation_after_dequeue_finishes_once_before_worker_body_runs() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let workload =
        crate::workload::DeterministicWorkload::new(crate::workload::SchedulerLimits::default());
    let mut ws = workspace(&left, &right);
    ws.enqueue_with_history(
        test_transfer_spec("cancel-after-dequeue", right.path()),
        transfer_queue::HistoryIntent::None,
    );
    ws.pump_queue_with_workload(workload.handle(), || {});
    let progress = ws
        .active_transfer_view()
        .expect("dequeued transfer is active")
        .progress;
    let barrier = Arc::new(Barrier::new(2));
    let worker_barrier = Arc::clone(&barrier);
    let (dequeued_tx, dequeued_rx) = mpsc::sync_channel(1);
    let runner = workload.clone();
    let worker = std::thread::spawn(move || {
        assert!(runner.run_next_after_dequeue(|| {
            let _ = dequeued_tx.send(());
            worker_barrier.wait();
        }));
    });
    dequeued_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("workload dequeued transfer");

    ws.cancel_transfer();
    assert!(
        !crate::lock_util::recover(&progress).finished,
        "running cancellation waits for the worker terminal path"
    );
    barrier.wait();
    worker.join().expect("deterministic worker");

    let state = crate::lock_util::recover(&progress);
    assert!(state.finished);
    assert!(state.cancelled);
    assert!(state.errors.is_empty());
    drop(state);
    let report = ws
        .poll_transfer(|| {})
        .terminal
        .expect("cancelled terminal report");
    assert_eq!(report.terminal, TransferTerminalState::Cancelled);
    assert!(ws.active_transfer_view().is_none());
    assert!(
        ws.poll_transfer(|| {}).terminal.is_none(),
        "dequeued cancellation publishes exactly once"
    );
}

#[test]
fn interruption_before_required_post_success_is_not_normalized_to_completion() {
    let journal = TempDir::new();
    let _journal = crate::operation_journal::use_test_journal(journal.path().join("journal.json"));
    for (label, cancel, expected_terminal) in [
        (
            "cancel",
            true,
            crate::workspace::TransferTerminalState::Cancelled,
        ),
        (
            "stop",
            false,
            crate::workspace::TransferTerminalState::Stopped,
        ),
    ] {
        let (left, right) = (TempDir::new(), TempDir::new());
        let source_folder_name = format!("{label}-source");
        let source_folder = left.dir(&source_folder_name);
        let source_path = format!("{source_folder_name}/file.txt");
        let source = left.file(&source_path, "payload");
        let entry =
            FileEntry::from_meta(source.clone(), &std::fs::symlink_metadata(&source).unwrap())
                .unwrap();
        let operation_id = crate::operation::OperationId::new();
        let mut spec = test_transfer_spec(&operation_id.0, right.path());
        spec.entries = vec![entry.clone()];
        spec.expectations =
            transfer::capture_expectations(std::slice::from_ref(&entry), right.path());
        spec.post_success = Some(PostTransferAction::RemoveEmptyDir(source_folder.clone()));
        spec.journal_enabled = true;
        let barrier = Arc::new(Barrier::new(2));
        let worker_barrier = Arc::clone(&barrier);
        let (finalizing_tx, finalizing_rx) = mpsc::sync_channel(1);
        spec.before_post_success = Some(Arc::new(move || {
            let _ = finalizing_tx.send(());
            worker_barrier.wait();
        }));
        let workload = crate::workload::DeterministicWorkload::new(
            crate::workload::SchedulerLimits::default(),
        );
        let mut ws = workspace(&left, &right);
        ws.enqueue_with_history(spec, transfer_queue::HistoryIntent::None);
        ws.pump_queue_with_workload(workload.handle(), || {});
        let progress = ws
            .active_transfer_view()
            .expect("boundary transfer is active")
            .progress;
        let runner = workload.clone();
        let worker = std::thread::spawn(move || {
            assert!(runner.run_next());
        });
        finalizing_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("worker reached required post-success boundary");
        assert_eq!(crate::lock_util::recover(&progress).files_done, 1);
        assert!(right.path().join("file.txt").is_file());
        assert!(source_folder.exists());

        if cancel {
            ws.cancel_transfer();
        } else {
            ws.stop_transfer_after_current();
        }
        barrier.wait();
        worker.join().expect("deterministic worker");

        let state = crate::lock_util::recover(&progress);
        assert!(state.finished);
        assert_eq!(state.cancelled, cancel);
        assert_eq!(state.stopped, !cancel);
        drop(state);
        assert!(
            source_folder.exists(),
            "{label} skipped mandatory directory cleanup"
        );
        assert_eq!(
            crate::operation_journal::operation(&operation_id)
                .expect("boundary operation journal")
                .status,
            crate::operation_journal::OperationStatus::Stopped
        );
        let report = ws
            .poll_transfer(|| {})
            .terminal
            .expect("interrupted terminal report");
        assert_eq!(report.terminal, expected_terminal);
        assert!(ws.poll_transfer(|| {}).terminal.is_none());
    }
}

#[test]
fn cancelled_and_stopped_errors_emit_one_canonical_terminal_report() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&left, &right);

    for (operation, stopped, expected) in [
        ("cancelled-report", false, TransferTerminalState::Cancelled),
        ("stopped-report", true, TransferTerminalState::Stopped),
    ] {
        let progress = ws.launch_test_transfer(
            test_transfer_spec(operation, right.path()),
            transfer_queue::HistoryIntent::None,
        );
        {
            let mut progress = crate::lock_util::recover(&progress);
            progress.finished = true;
            progress.cancelled = !stopped;
            progress.stopped = stopped;
            progress.errors.push("terminal error".to_string());
            progress
                .failures
                .push(crate::operation::ClassifiedFailure::message(
                    crate::operation::FailureClass::Blocked,
                    None,
                    "terminal error",
                ));
        }

        let outcome = ws.poll_transfer(|| {});
        let report = outcome.terminal.expect("terminal report");
        assert_eq!(report.operation_id.0, operation);
        assert_eq!(report.terminal, expected);
        assert_eq!(report.errors, ["terminal error"]);
        assert_eq!(report.failures.len(), 1);
        assert!(ws.active_transfer_view().is_none());
        assert!(
            ws.poll_transfer(|| {}).terminal.is_none(),
            "terminal report must be exactly once"
        );
    }
}

#[test]
fn cancelling_an_admitted_queued_transfer_reports_once_without_running_work() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let workload =
        crate::workload::DeterministicWorkload::new(crate::workload::SchedulerLimits::default());
    let mut ws = workspace(&left, &right);
    ws.enqueue_with_history(
        test_transfer_spec("queued-cancel", right.path()),
        transfer_queue::HistoryIntent::None,
    );
    ws.pump_queue_with_workload(workload.handle(), || {});
    let progress = ws
        .active_transfer_view()
        .expect("queued transfer is controller-active")
        .progress;

    ws.cancel_transfer();

    let state = crate::lock_util::recover(&progress);
    assert!(state.finished);
    assert!(state.cancelled);
    assert!(state.errors.is_empty());
    drop(state);
    assert!(!workload.run_next(), "cancelled queued work never executes");
    assert_eq!(workload.stats().queued, 0);

    let report = ws
        .poll_transfer(|| {})
        .terminal
        .expect("cancelled terminal report");
    assert_eq!(report.operation_id.0, "queued-cancel");
    assert_eq!(report.terminal, TransferTerminalState::Cancelled);
    assert!(report.errors.is_empty());
    assert!(ws.active_transfer_view().is_none());
    assert!(
        ws.poll_transfer(|| {}).terminal.is_none(),
        "cancelled report is emitted exactly once"
    );
}

#[test]
fn panicking_transfer_finishes_in_needs_review_without_wedging_workspace() {
    let journal = TempDir::new();
    let _journal = crate::operation_journal::use_test_journal(journal.path().join("journal.json"));
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("panic.txt", "panic boundary");
    let entry =
        FileEntry::from_meta(source.clone(), &std::fs::symlink_metadata(&source).unwrap()).unwrap();
    let operation_id = crate::operation::OperationId::new();
    let mut spec = test_transfer_spec(&operation_id.0, right.path());
    spec.kind = TransferKind::Copy;
    spec.expectations = transfer::capture_expectations(std::slice::from_ref(&entry), right.path());
    spec.entries = vec![entry];
    spec.journal_enabled = true;
    spec.before_commit = Some(Arc::new(|_, _| panic!("injected worker panic")));

    let notifications = Arc::new(AtomicUsize::new(0));
    let notify_count = Arc::clone(&notifications);
    let workload =
        crate::workload::DeterministicWorkload::new(crate::workload::SchedulerLimits::default());
    let mut ws = workspace(&left, &right);
    ws.enqueue_with_history(spec, transfer_queue::HistoryIntent::None);
    ws.pump_queue_with_workload(workload.handle(), move || {
        notify_count.fetch_add(1, Ordering::SeqCst);
    });
    let progress = ws
        .active_transfer_view()
        .expect("panic transfer active")
        .progress;
    assert!(workload.run_next(), "panic worker was admitted");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !crate::lock_util::recover(&progress).finished {
        assert!(std::time::Instant::now() < deadline, "panic path wedged");
        std::thread::yield_now();
    }

    let state = crate::lock_util::recover(&progress);
    assert!(state.failures.iter().any(|failure| {
        failure.class == crate::operation::FailureClass::IntegrityUncertain
            && failure.message.contains("panicked")
    }));
    drop(state);
    assert!(notifications.load(Ordering::SeqCst) > 0);
    assert_eq!(
        crate::operation_journal::operation(&operation_id)
            .expect("panic journal")
            .status,
        crate::operation_journal::OperationStatus::NeedsReview
    );

    let outcome = ws.poll_transfer(|| {});
    assert!(outcome.terminal.is_none(), "panic error remains reviewable");
    assert_eq!(
        ws.safe_state.as_ref().map(|state| &state.operation_id),
        Some(&operation_id)
    );
    ws.acknowledge_safe_state();
    let report = ws
        .try_dismiss_transfer(|| {})
        .expect("reviewed panic can be dismissed");
    assert_eq!(report.operation_id, operation_id);
    assert!(
        report
            .failures
            .iter()
            .any(|failure| failure.class == crate::operation::FailureClass::IntegrityUncertain)
    );
    assert!(ws.active_transfer_view().is_none());
}

#[test]
fn pane_pairs_put_the_active_side_first() {
    assert_eq!(ActivePanel::Left.order("l", "r"), ("l", "r"));
    assert_eq!(ActivePanel::Right.order("l", "r"), ("r", "l"));
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    ws.execute(Command::SwitchPanel);

    let (active, inactive) = ws.panes();
    assert_eq!(active.current_path, r.path());
    assert_eq!(inactive.current_path, l.path());
}

#[test]
fn switch_panel_toggles_active() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    assert!(ws.active == ActivePanel::Left);
    ws.execute(Command::SwitchPanel);
    assert!(ws.active == ActivePanel::Right);
    ws.execute(Command::SwitchPanel);
    assert!(ws.active == ActivePanel::Left);
}

#[test]
fn every_fixed_ui_command_emits_the_expected_typed_request() {
    use crate::clipboard::PathStyle;

    let cases = [
        (
            Command::MoveIntoCursorFolder,
            UiRequest::TransferIntoCursorFolder(TransferKind::Move),
        ),
        (
            Command::CopyIntoCursorFolder,
            UiRequest::TransferIntoCursorFolder(TransferKind::Copy),
        ),
        (Command::BeginBatchRename, UiRequest::BatchRename),
        (Command::BeginSync, UiRequest::Sync),
        (Command::FindDuplicates, UiRequest::FindDuplicates),
        (Command::DiffFiles, UiRequest::DiffFiles),
        (Command::DiskTreemap, UiRequest::DiskTreemap),
        (Command::BeginFind, UiRequest::Find),
        (Command::FocusFilter, UiRequest::FocusFilter),
        (Command::OpenSavedSearch, UiRequest::SavedSearch),
        (
            Command::OpenProjectCollections,
            UiRequest::ProjectCollections,
        ),
        (Command::CopyPath, UiRequest::CopyPaths(PathStyle::FullPath)),
        (
            Command::CopyPathForwardSlash,
            UiRequest::CopyPaths(PathStyle::FullPathForwardSlash),
        ),
        (
            Command::CopyPathBackslash,
            UiRequest::CopyPaths(PathStyle::FullPathBackslash),
        ),
        (Command::CopyName, UiRequest::CopyPaths(PathStyle::NameOnly)),
        (
            Command::CopyNameWithoutExtension,
            UiRequest::CopyPaths(PathStyle::NameWithoutExtension),
        ),
        (
            Command::CopyParentPathWithSeparator,
            UiRequest::CopyPaths(PathStyle::ParentPathWithSeparator),
        ),
        (
            Command::CopyParentPath,
            UiRequest::CopyPaths(PathStyle::ParentPath),
        ),
        (
            Command::CopyFileUrl,
            UiRequest::CopyPaths(PathStyle::FileUrl),
        ),
        (
            Command::CopyParentFileUrl,
            UiRequest::CopyPaths(PathStyle::ParentFileUrl),
        ),
        (
            Command::CopyShellPath,
            UiRequest::CopyPaths(PathStyle::ShellEscaped),
        ),
        (
            Command::CopyRelativePath,
            UiRequest::CopyPaths(PathStyle::RelativeToOther),
        ),
        (Command::BeginSelectMask, UiRequest::SelectMask),
        (Command::BeginRunBar, UiRequest::RunCommand),
        (Command::GatherIntoFolder, UiRequest::GatherIntoFolder),
        (Command::BeginGoToPath, UiRequest::GoToPath),
        (Command::BeginRecent, UiRequest::Recent),
        (Command::BeginPalette, UiRequest::Palette),
        (Command::Undo, UiRequest::Undo),
        (Command::Redo, UiRequest::Redo),
        (Command::ToggleQueuePanel, UiRequest::ToggleQueuePanel),
        (Command::ToggleCompare, UiRequest::ToggleCompare),
        (Command::ToggleTheme, UiRequest::ToggleTheme),
        (Command::ToggleSizeBars, UiRequest::ToggleSizeBars),
        (Command::ToggleFolderSidebar, UiRequest::ToggleFolderSidebar),
        (Command::OpenReceipts, UiRequest::OperationHistory),
        (Command::OpenRecoveryCenter, UiRequest::OpenRecoveryCenter),
    ];
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&left, &right);

    for (command, expected) in cases {
        ws.execute(command);
        assert_eq!(ws.drain_ui_requests(), vec![expected], "{command:?}");
    }
}

#[test]
fn same_frame_ui_commands_preserve_fifo_and_duplicates() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&left, &right);

    ws.execute(Command::ToggleQueuePanel);
    ws.execute(Command::ToggleQueuePanel);
    ws.execute(Command::BeginPalette);
    ws.execute(Command::BeginRecent);

    assert_eq!(
        ws.drain_ui_requests(),
        vec![
            UiRequest::ToggleQueuePanel,
            UiRequest::ToggleQueuePanel,
            UiRequest::Palette,
            UiRequest::Recent,
        ]
    );
}

#[test]
fn reset_folder_view_applies_defaults_to_the_active_panel() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file(".hidden.txt", "hidden");
    left.file("visible.txt", "visible");
    let mut ws = workspace(&left, &right);
    ws.execute(Command::ToggleHidden);
    ws.execute(Command::ShowIconsView);
    ws.execute(Command::SortBySize);
    ws.left.set_search_query("visible");
    ws.right.set_browser_mode(crate::panel::BrowserMode::Miller);
    let right_config = ws.right.view_config();

    ws.execute(Command::ResetFolderView);

    assert_eq!(ws.left.view_config(), crate::panel::ViewConfig::default());
    assert_eq!(ws.left.search_query(), "visible");
    assert_eq!(ws.right.view_config(), right_config);
    assert!(
        ws.left
            .entries()
            .iter()
            .all(|entry| entry.name != ".hidden.txt")
    );
}

#[test]
fn toggle_hidden_command_emits_typed_success_feedback() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file(".hidden.txt", "hidden");
    let mut ws = workspace(&left, &right);

    ws.execute(Command::ToggleHidden);

    assert!(ws.left.show_hidden());
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::FolderViewOutcome(
            crate::panel::ViewApplyOutcome::Applied
        )]
    );
}

#[test]
fn toggle_hidden_command_reports_rejection_without_changing_the_view() {
    let root = TempDir::new();
    let left = root.dir("left");
    root.file("left/visible.txt", "visible");
    let right = TempDir::new();
    let mut ws = Workspace::new(left.clone(), right.path().to_path_buf());
    ws.left.refresh();
    ws.right.refresh();
    let config = ws.left.view_config();
    let revision = ws.left.entries_gen();
    let status = ws.left.dir_status();
    std::fs::remove_dir_all(&left).unwrap();

    ws.execute(Command::ToggleHidden);

    assert_eq!(ws.left.view_config(), config);
    assert_eq!(ws.left.entries_gen(), revision);
    assert_eq!(ws.left.dir_status(), status);
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::FolderViewOutcome(
            crate::panel::ViewApplyOutcome::ReadRejected(crate::panel::DirStatus::Gone)
        )]
    );
}

#[test]
fn conditional_and_listing_commands_emit_payload_requests() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("listed.txt", "x");
    let mut ws = workspace(&left, &right);

    for (command, format_label) in [
        (Command::CopyListingText, "text"),
        (Command::CopyListingCsv, "CSV"),
        (Command::CopyListingMarkdown, "Markdown"),
    ] {
        ws.execute(command);
        let requests = ws.drain_ui_requests();
        let [UiRequest::CopyText { text, label }] = requests.as_slice() else {
            panic!("{command:?} did not emit one CopyText request: {requests:?}");
        };
        assert!(text.contains("listed.txt"));
        assert!(label.contains(format_label));
    }
}

#[test]
fn equalize_points_inactive_panel_at_active_dir() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    assert_ne!(ws.left.current_path, ws.right.current_path);

    // Active is Left; equalize sends Right to Left's directory.
    ws.execute(Command::EqualizePanels);
    assert_eq!(ws.right.current_path, l.path());
    assert_eq!(ws.left.current_path, l.path());
}

#[test]
fn swap_exchanges_panels_and_keeps_focus_on_content() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "x");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(1);

    ws.execute(Command::SwapPanels);

    // Left's content (and cursor) is now on the right, and focus follows.
    assert_eq!(ws.right.current_path, l.path());
    assert_eq!(ws.left.current_path, r.path());
    assert_eq!(ws.right.cursor(), 1);
    assert!(ws.active == ActivePanel::Right);
}

#[test]
fn cursor_moves_are_clamped() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "x");
    l.file("b.txt", "x");
    let mut ws = workspace(&l, &r);

    ws.execute(Command::CursorUp);
    assert_eq!(ws.left.cursor(), 0, "cursor must not go below 0");

    for _ in 0..10 {
        ws.execute(Command::CursorDown);
    }
    assert_eq!(ws.left.cursor(), 2, "cursor must stop at the last entry");
}

#[test]
fn parent_focus_never_targets_the_first_entry() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("first.txt", "x");
    let mut ws = workspace(&left, &right);
    ws.left.set_cursor(0);

    assert!(ws.left.cursor_entry().is_none());
    assert!(ws.left.selected_or_cursor().unwrap().is_empty());
    assert!(!ws.command_context().cursor_entry);

    ws.execute(Command::TogglePreview);
    ws.execute(Command::BeginRename);
    assert!(ws.right.preview.is_none());
    assert!(ws.pending_ui_requests().is_empty());
}

#[test]
fn cursor_move_jumps_by_a_signed_count_and_clamps() {
    let (l, r) = (TempDir::new(), TempDir::new());
    for n in 0..10 {
        l.file(&format!("f{n:02}.txt"), "x");
    }
    let mut ws = workspace(&l, &r);

    ws.execute(Command::CursorMove(5));
    assert_eq!(ws.left.cursor(), 5, "5j-style jump moves 5 rows down");

    ws.execute(Command::CursorMove(-2));
    assert_eq!(ws.left.cursor(), 3, "negative delta moves up");

    ws.execute(Command::CursorMove(100));
    assert_eq!(ws.left.cursor(), 10, "clamped to the last entry");

    ws.execute(Command::CursorMove(-100));
    assert_eq!(ws.left.cursor(), 0, "clamped to the first row");

    // A ten-digit vim count must not overflow (debug panic, release wrap).
    ws.execute(Command::CursorMove(3));
    ws.execute(Command::CursorMove(i32::MAX));
    assert_eq!(ws.left.cursor(), 10, "a huge count lands on the last entry");
    ws.execute(Command::CursorMove(i32::MIN));
    assert_eq!(ws.left.cursor(), 0, "a huge negative count lands on top");
}

#[test]
fn home_end_and_page_navigation() {
    let (l, r) = (TempDir::new(), TempDir::new());
    for n in 0..20 {
        l.file(&format!("f{n:02}.txt"), "x");
    }
    let mut ws = workspace(&l, &r);
    ws.left.set_page_rows(5);

    ws.execute(Command::CursorEnd);
    assert_eq!(ws.left.cursor(), 20, "End jumps to the last row");

    ws.execute(Command::CursorHome);
    assert_eq!(ws.left.cursor(), 0, "Home jumps to the top");

    ws.execute(Command::CursorPageDown);
    assert_eq!(ws.left.cursor(), 5, "PageDown moves by one page");

    ws.execute(Command::CursorPageUp);
    assert_eq!(ws.left.cursor(), 0, "PageUp moves back, clamped at 0");
    ws.execute(Command::CursorHalfPageDown);
    assert_eq!(ws.left.cursor(), 3);
    ws.execute(Command::CursorHalfPageUp);
    assert_eq!(ws.left.cursor(), 0);
    ws.left.set_page_rows(1);
    ws.left.set_cursor(19);
    ws.execute(Command::CursorHalfPageDown);
    ws.execute(Command::CursorHalfPageDown);
    assert_eq!(ws.left.cursor(), 20);
}

#[test]
fn shift_arrows_build_a_contiguous_selection() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "x");
    l.file("b.txt", "x");
    l.file("c.txt", "x");
    let mut ws = workspace(&l, &r);

    ws.left.set_cursor(1); // a.txt
    ws.execute(Command::ExtendSelectDown); // select a, move to b, select b
    ws.execute(Command::ExtendSelectDown); // select b, move to c, select c

    assert_eq!(ws.left.cursor(), 3);
    assert_eq!(ws.left.selected_count(), 3, "a, b and c are selected");
}

#[test]
fn shift_home_and_end_select_through_the_listing_edges() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "x");
    let b = l.file("b.txt", "x");
    let c = l.file("c.txt", "x");
    let d = l.file("d.txt", "x");
    let mut ws = workspace(&l, &r);

    ws.left.set_cursor(2); // b.txt
    ws.execute(Command::ExtendSelectEnd);
    assert_eq!(ws.left.cursor(), 4);
    assert_eq!(
        ws.left.selected_paths().clone(),
        [b.clone(), c.clone(), d.clone()].into_iter().collect()
    );

    ws.left.clear_selection();
    ws.left.set_cursor(3); // c.txt
    ws.execute(Command::ExtendSelectHome);
    assert_eq!(ws.left.cursor(), 1, "Home stops on the first entry, not ..");
    assert_eq!(
        ws.left.selected_paths().clone(),
        [a, b, c].into_iter().collect()
    );
}

#[test]
fn shift_page_keys_select_a_page_of_rows() {
    let (l, r) = (TempDir::new(), TempDir::new());
    for i in 0..20 {
        l.file(&format!("f{i:02}.txt"), "x");
    }
    let mut ws = workspace(&l, &r);
    ws.left.set_page_rows(5);

    ws.left.set_cursor(1);
    ws.execute(Command::ExtendSelectPageDown);
    assert_eq!(ws.left.cursor(), 6);
    assert_eq!(ws.left.selected_count(), 6, "rows 1 through 6");

    ws.execute(Command::ExtendSelectPageUp);
    ws.execute(Command::ExtendSelectPageUp);
    assert_eq!(ws.left.cursor(), 1, "PageUp clamps at the first entry");
    assert_eq!(ws.left.selected_count(), 6);
}

#[test]
fn activate_dir_navigates_into_it() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let sub = l.dir("sub");
    l.file("sub/inner.txt", "x");
    let mut ws = workspace(&l, &r);

    ws.left.set_cursor(1); // dirs sort first, so "sub" is the first row
    ws.execute(Command::Activate);
    assert_eq!(ws.left.current_path, sub);
    assert_eq!(ws.left.entries().len(), 1);
}

#[test]
fn activate_file_emits_typed_open_intent() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let path = l.file("a.txt", "x");
    let mut ws = Workspace::new(l.path().to_path_buf(), r.path().to_path_buf());
    ws.left.refresh();

    ws.left.set_cursor(1);
    ws.execute(Command::Activate);
    assert_eq!(
        ws.pending_ui_requests(),
        vec![UiRequest::OpenExternal(
            crate::ports::OpenRequest::OpenPath(path)
        )]
    );
}

#[test]
fn activate_supported_archives_request_the_read_only_archive_browser() {
    for name in ["bundle.zip", "bundle.tar", "bundle.tgz"] {
        let (left, right) = (TempDir::new(), TempDir::new());
        let archive = left.file(name, "placeholder");
        let mut workspace = Workspace::new(left.path().to_path_buf(), right.path().to_path_buf());
        workspace.left.refresh();
        workspace.left.set_cursor(1);
        workspace.execute(Command::Activate);
        assert_eq!(
            workspace.pending_ui_requests(),
            vec![UiRequest::Archive(archive)]
        );
    }
}

#[test]
fn copy_flow_end_to_end() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "hello");
    let mut ws = workspace(&l, &r);

    ws.left.set_cursor(1);
    ws.execute(Command::RequestCopy);
    assert!(matches!(ws.pending_op, Some(PendingOp::Transfer(_))));

    ws.finish_space_probe();
    ws.confirm_pending_op(|| {});
    wait_transfer(&mut ws);

    assert!(ws.active_transfer().is_none(), "clean transfer auto-closes");
    let copied = std::fs::read_to_string(r.path().join("a.txt")).unwrap();
    assert_eq!(copied, "hello");
    assert!(l.path().join("a.txt").exists(), "copy must keep the source");
}

#[test]
fn move_flow_removes_source() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "hello");
    let mut ws = workspace(&l, &r);

    ws.left.set_cursor(1);
    ws.execute(Command::RequestMove);
    ws.finish_space_probe();
    ws.confirm_pending_op(|| {});
    wait_transfer(&mut ws);

    assert!(r.path().join("a.txt").exists());
    assert!(
        !l.path().join("a.txt").exists(),
        "move must delete the source"
    );
}

#[test]
fn request_delete_builds_pending_op() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "x");
    let mut ws = workspace(&l, &r);

    ws.left.set_cursor(1);
    ws.execute(Command::RequestDelete);
    match &ws.pending_op {
        Some(PendingOp::Delete { entries, .. }) => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].name, "a.txt");
        }
        _ => panic!("expected a pending delete"),
    }
}

#[test]
fn context_menu_trash_on_a_selected_row_takes_the_selection_from_every_folder() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let sub = left.dir("sub");
    let inner = left.file("sub/inner.txt", "i");
    let here = left.file("here.txt", "h");
    let mut ws = workspace(&left, &right);
    ws.left.navigate_to(sub);
    ws.left.select_path(inner.clone());
    ws.left.navigate_to(left.path().to_path_buf());
    ws.left.select_path(here.clone());

    ws.request_context_delete(ActivePanel::Left, &here);

    match &ws.pending_op {
        Some(PendingOp::Delete { entries, .. }) => {
            let mut paths: Vec<_> = entries.iter().map(|e| e.path.clone()).collect();
            paths.sort();
            // The same items the Delete key would trash.
            let mut expected = vec![here, inner];
            expected.sort();
            assert_eq!(paths, expected);
        }
        _ => panic!("expected a pending delete"),
    }
}

#[test]
fn context_menu_trash_routes_through_confirmation_and_background_port() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let path = left.file("a.txt", "x");
    let trash = Arc::new(ScriptedTrashPort::new([
        crate::ports::TrashItemOutcome::Trashed,
    ]));
    let mut workspace = workspace_with_trash(&left, &right, Arc::clone(&trash));

    workspace.request_context_delete(ActivePanel::Left, &path);
    assert!(matches!(
        workspace.pending_op,
        Some(PendingOp::Delete { .. })
    ));
    assert!(trash.calls.lock().unwrap().is_empty());

    assert!(workspace.confirm_pending_op(|| {}));
    let outcome = workspace.finish_delete().expect("delete outcome");
    assert_eq!(outcome.trashed, 1);
    assert_eq!(*trash.calls.lock().unwrap(), [path]);
}

#[test]
fn versioned_trash_delete_records_undo_and_restores_through_version_store() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let path = left.file("keep-me.txt", "payload");
    let versions = TempDir::new();
    let _guard = crate::version_store::use_test_versions_dir(versions.path().to_path_buf());
    let trash = Arc::new(ScriptedTrashPort::new([
        crate::ports::TrashItemOutcome::Trashed,
        crate::ports::TrashItemOutcome::Trashed, // redo
    ]));
    let mut workspace = Workspace::with_versioned_delete_ports(
        left.path().to_path_buf(),
        right.path().to_path_buf(),
        trash.clone(),
        Arc::new(TestFreeSpacePort),
    );
    workspace.left.refresh();
    workspace.right.refresh();
    workspace.left.set_cursor(1);
    workspace.request_delete();
    assert!(workspace.confirm_pending_op(|| {}));
    let outcome = workspace.finish_delete().expect("delete outcome");
    assert_eq!(outcome.trashed, 1);
    assert!(!path.exists(), "scripted trash removes the live file");
    assert!(
        matches!(
            workspace.top_undo_action(),
            Some(crate::undo::Action::Trash { .. })
        ),
        "Versioned trash must land on the undo stack"
    );

    workspace
        .perform_undo(|| {})
        .expect("restore from version store");
    workspace.finish_trash_replay();
    assert!(path.is_file(), "undo restores the original path");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "payload");

    workspace.perform_redo(|| {}).expect("re-trash");
    workspace.finish_trash_replay();
    assert!(!path.exists(), "redo trashes the restored file again");
    assert_eq!(trash.calls.lock().unwrap().len(), 2);
}

#[test]
fn delete_uses_visible_listing_identity_and_rejects_a_replacement() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let path = left.file("a.txt", "old");
    let trash = Arc::new(ScriptedTrashPort::new([
        crate::ports::TrashItemOutcome::Trashed,
    ]));
    let mut workspace = workspace_with_trash(&left, &right, Arc::clone(&trash));
    workspace.left.set_cursor(1);

    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "replacement object").unwrap();
    workspace.request_delete();
    assert!(workspace.confirm_pending_op(|| {}));
    let outcome = workspace.finish_delete().expect("delete outcome");

    assert_eq!(
        outcome.items[0].outcome,
        crate::ports::TrashItemOutcome::StaleBinding
    );
    assert!(trash.calls.lock().unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "replacement object");
}

#[test]
fn safe_state_and_busy_queue_never_call_the_trash_port() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let path = left.file("a.txt", "x");
    let trash = Arc::new(ScriptedTrashPort::new([
        crate::ports::TrashItemOutcome::Trashed,
    ]));
    let mut workspace = workspace_with_trash(&left, &right, Arc::clone(&trash));
    workspace.safe_state = Some(crate::operation::SafeState {
        operation_id: crate::operation::OperationId("blocked-delete".to_string()),
        reason: "review required".to_string(),
        paths: vec![path.clone()],
        failures: Vec::new(),
    });
    assert!(!workspace.trash_entries(vec![ready_trash_item(&path)], || {}));

    workspace.safe_state = None;
    workspace.launch_test_transfer(
        test_transfer_spec("busy-delete", right.path()),
        transfer_queue::HistoryIntent::None,
    );
    assert!(!workspace.trash_entries(vec![ready_trash_item(&path)], || {}));
    assert!(trash.calls.lock().unwrap().is_empty());
}

#[test]
fn failed_delete_batch_does_not_request_panel_refresh() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let path = left.file("a.txt", "x");
    let trash = Arc::new(ScriptedTrashPort::new([
        crate::ports::TrashItemOutcome::Failed(crate::ports::NativeFailure {
            kind: crate::ports::NativeFailureKind::Denied,
            message: "denied".to_string(),
        }),
    ]));
    let mut workspace = workspace_with_trash(&left, &right, trash);

    assert!(workspace.trash_entries(vec![ready_trash_item(&path)], || {}));
    let outcome = workspace.finish_delete().expect("delete outcome");
    assert_eq!(outcome.trashed, 0);
    assert_eq!(outcome.failed, 1);
    assert!(!outcome.refresh_required());
}

#[test]
fn active_delete_blocks_other_mutation_commits_until_retirement() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let path = left.file("a.txt", "x");
    let (release, gate) = mpsc::channel();
    let trash = Arc::new(GatedTrashPort {
        release: Mutex::new(gate),
    });
    let mut workspace = workspace_with_trash(&left, &right, trash);
    workspace.left.set_cursor(1);
    workspace.request_delete();
    assert!(workspace.confirm_pending_op(|| {}));

    assert!(workspace.delete_active());
    assert!(workspace.mutations_blocked());
    assert_eq!(
        workspace.delete_activity(),
        Some(DeleteActivity {
            completed: 0,
            total: 1,
            cancel_requested: false,
        })
    );
    let context = workspace.command_context();
    assert!(context.active_mutation);
    assert!(!context.safe_state);
    workspace.create_dir();
    assert!(!left.path().join("New Folder").exists());
    let rename = workspace.commit_rename(&path, "renamed.txt");
    assert!(rename.unwrap_err().contains("Trash operation"));

    release.send(()).unwrap();
    workspace.finish_delete().expect("delete retirement");
    assert!(!workspace.delete_active());
}

#[test]
fn disk_usage_results_navigate_only_the_requested_pane() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let item = left.file("nested/.hidden.txt", "data");
    let folder = item.parent().unwrap();
    let keep = left.file("keep.txt", "keep");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(keep.clone());
    ws.right.set_filter("other".into(), Default::default());

    assert!(!ws.show_disk_usage_result(ActivePanel::Right, &item, true));
    assert!(!ws.show_disk_usage_result(ActivePanel::Right, folder, false));
    assert_eq!(ws.right.current_path, right.path());
    assert!(ws.show_disk_usage_result(ActivePanel::Right, folder, true));
    assert!(ws.show_disk_usage_result(ActivePanel::Right, &item, false));
    assert_eq!(ws.right.current_path, folder);
    assert_eq!(
        ws.right.cursor_entry().map(|entry| &entry.path),
        Some(&item)
    );
    assert_eq!(ws.tab_count(ActivePanel::Right), 1);
    assert_eq!(ws.active, ActivePanel::Left);
    assert_eq!(ws.left.current_path, left.path());
    assert!(ws.left.is_selected(&keep));

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let raw = folder.join(std::ffi::OsStr::from_bytes(b".raw-\xff.txt"));
        std::fs::write(&raw, b"raw").unwrap();
        ws.right.refresh();
        assert!(ws.show_disk_usage_result(ActivePanel::Right, &raw, false));
        assert_eq!(ws.right.cursor_entry().map(|entry| &entry.path), Some(&raw));
    }
}

#[test]
fn reveal_typed_file_focuses_hidden_item_in_the_requested_pane() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let keep = left.file("keep.txt", "keep");
    let item = right.file("sub/.hidden.txt", "data");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(keep.clone());
    ws.right.set_filter("other".into(), Default::default());

    ws.request_copy();
    assert!(ws.pending_op.is_some());
    assert!(!ws.reveal_typed_path(ActivePanel::Right, &item));
    assert_eq!(ws.right.current_path, right.path());
    ws.dismiss_pending_op();

    assert!(ws.reveal_typed_path(ActivePanel::Right, &item));
    assert_eq!(
        ws.right.cursor_entry().map(|entry| &entry.path),
        Some(&item)
    );
    assert_eq!(ws.active, ActivePanel::Left);
    assert_eq!(ws.left.current_path, left.path());
    assert!(ws.left.is_selected(&keep));
    assert!(!ws.reveal_typed_path(ActivePanel::Left, &right.path().join("missing")));
    assert_eq!(ws.left.current_path, left.path());
}

#[test]
fn staged_row_marker_tracks_the_captured_file_and_current_transfer_kind() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("source.txt", "original");
    let replacement = left.file("replacement.txt", "replacement");
    let mut ws = workspace(&left, &right);
    ws.left.replace_selection([source.clone()]);
    let listed = |ws: &Workspace| {
        ws.left
            .entries()
            .iter()
            .find(|entry| entry.path == source)
            .unwrap()
            .clone()
    };

    ws.execute(Command::StageFilesForCopy);
    assert_eq!(
        ws.staged_files.as_ref().unwrap().kind_for(&listed(&ws)),
        Some(TransferKind::Copy)
    );
    ws.execute(Command::StageFilesForMove);
    assert_eq!(
        ws.staged_files.as_ref().unwrap().kind_for(&listed(&ws)),
        Some(TransferKind::Move)
    );

    std::fs::rename(replacement, &source).unwrap();
    ws.left.refresh();
    assert_eq!(
        ws.staged_files.as_ref().unwrap().kind_for(&listed(&ws)),
        None
    );
    ws.execute(Command::ClearStagedFiles);
    assert!(ws.staged_files.is_none());
}

#[test]
fn staged_copy_uses_captured_files_and_pastes_into_the_active_folder() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("source.txt", "source");
    let other = left.file("other.txt", "other");
    let mut ws = workspace(&left, &right);
    ws.left.replace_selection([source.clone()]);
    ws.execute(Command::StageFilesForCopy);
    ws.left.replace_selection([other]);

    ws.left.navigate_to(right.path().to_path_buf());
    ws.execute(Command::PasteStagedFiles);
    ws.finish_space_probe();
    assert!(ws.confirm_pending_op(|| {}));
    wait_transfer(&mut ws);

    assert_eq!(
        std::fs::read_to_string(right.path().join("source.txt")).unwrap(),
        "source"
    );
    assert!(source.exists());
    assert!(!right.path().join("other.txt").exists());
    assert!(ws.command_context().has_staged_files);
    ws.execute(Command::ClearStagedFiles);
    assert!(!ws.command_context().has_staged_files);
}

#[test]
fn staged_overwrite_requires_confirmation_and_keeps_the_default_collision_policy() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("source.txt", "replacement");
    let destination = right.file("source.txt", "original");
    let mut ws = workspace(&left, &right);
    let default_collision = ws.name_policy.collision;
    ws.left.replace_selection([source.clone()]);
    ws.execute(Command::StageFilesForCopy);

    ws.execute(Command::PasteStagedFilesOverwrite);
    assert!(
        ws.pending_op.is_none(),
        "cannot overwrite the source itself"
    );

    ws.active = ActivePanel::Right;
    ws.execute(Command::PasteStagedFilesOverwrite);
    ws.finish_space_probe();
    let Some(PendingOp::Transfer(transfer)) = &ws.pending_op else {
        panic!("overwrite must wait for confirmation");
    };
    assert_eq!(transfer.policy, OverwritePolicy::OverwriteAll);
    assert!(!transfer.start_when_ready);
    assert_eq!(std::fs::read_to_string(&destination).unwrap(), "original");

    ws.dismiss_pending_op();
    assert!(ws.command_context().has_staged_files);
    assert_eq!(std::fs::read_to_string(&destination).unwrap(), "original");

    ws.execute(Command::PasteStagedFilesOverwrite);
    ws.finish_space_probe();
    assert!(ws.confirm_pending_op(|| {}));
    wait_transfer(&mut ws);
    assert_eq!(
        std::fs::read_to_string(&destination).unwrap(),
        "replacement"
    );
    assert_eq!(std::fs::read_to_string(source).unwrap(), "replacement");

    ws.execute(Command::PasteStagedFiles);
    assert!(matches!(
        ws.pending_op,
        Some(PendingOp::Transfer(ref transfer))
            if transfer.policy == OverwritePolicy::from(default_collision)
    ));
}

#[cfg(unix)]
#[test]
fn staged_copy_link_targets_uses_one_shot_policy_for_preflight_and_transfer() {
    use crate::filesystem_policy::SymlinkPolicy;

    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("target/value.bin", "1234567");
    let link = left.path().join("linked");
    std::os::unix::fs::symlink("target", &link).unwrap();
    let mut ws = workspace(&left, &right);
    ws.symlink_policy = SymlinkPolicy::Preserve;
    ws.left.replace_selection([link.clone()]);
    ws.execute(Command::StageFilesForMove);
    ws.active = ActivePanel::Right;
    let command = Command::PasteStagedFilesFollowLinks;
    assert!(!crate::command::availability(command, &ws.command_context()).enabled);
    ws.execute(command);
    assert!(ws.pending_op.is_none());

    ws.active = ActivePanel::Left;
    ws.execute(Command::StageFilesForCopy);
    ws.active = ActivePanel::Right;
    assert!(crate::command::availability(command, &ws.command_context()).enabled);
    ws.execute(command);
    ws.finish_space_probe();

    let Some(PendingOp::Transfer(transfer)) = &ws.pending_op else {
        panic!("the copy must wait for confirmation");
    };
    assert_eq!(transfer.symlink_policy, SymlinkPolicy::Follow);
    assert_eq!(transfer.need_bytes(), Some(7));
    assert!(ws.confirm_pending_op(|| {}));
    wait_transfer(&mut ws);

    let destination = right.path().join("linked");
    assert!(
        !std::fs::symlink_metadata(&destination)
            .unwrap()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_to_string(destination.join("value.bin")).unwrap(),
        "1234567"
    );
    assert!(std::fs::symlink_metadata(link).unwrap().is_symlink());
    assert_eq!(ws.symlink_policy, SymlinkPolicy::Preserve);

    ws.execute(Command::PasteStagedFiles);
    assert!(matches!(
        ws.pending_op,
        Some(PendingOp::Transfer(ref transfer)) if transfer.symlink_policy == SymlinkPolicy::Preserve
    ));
}

#[test]
fn staged_move_survives_cancel_and_is_consumed_on_confirmation() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("source.txt", "source");
    let mut ws = workspace(&left, &right);
    ws.left.set_cursor(1);
    ws.execute(Command::StageFilesForMove);

    ws.execute(Command::PasteStagedFiles);
    assert!(ws.pending_op.is_none(), "move within the source folder");
    ws.active = ActivePanel::Right;
    ws.execute(Command::PasteStagedFiles);
    assert!(matches!(ws.pending_op, Some(PendingOp::Transfer(_))));
    ws.dismiss_pending_op();
    assert!(ws.command_context().has_staged_files);
    assert!(source.exists());

    ws.execute(Command::PasteStagedFiles);
    ws.finish_space_probe();
    assert!(ws.confirm_pending_op(|| {}));
    wait_transfer(&mut ws);
    assert!(!ws.command_context().has_staged_files);
    assert!(!source.exists());
    assert_eq!(
        std::fs::read_to_string(right.path().join("source.txt")).unwrap(),
        "source"
    );
}

#[test]
fn staged_paste_rejects_a_replaced_source() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("source.txt", "original");
    let replacement = left.file("replacement.txt", "replacement");
    let mut ws = workspace(&left, &right);
    ws.left.replace_selection([source.clone()]);
    ws.execute(Command::StageFilesForCopy);
    std::fs::rename(replacement, source).unwrap();

    ws.active = ActivePanel::Right;
    ws.execute(Command::PasteStagedFiles);
    ws.finish_space_probe();

    assert!(matches!(
        &ws.pending_op,
        Some(PendingOp::Transfer(transfer))
            if matches!(&transfer.space, TransferSpaceState::Failed { failure, .. }
                if failure.kind == crate::ports::NativeFailureKind::Stale)
    ));
    assert!(!ws.confirm_pending_op(|| {}));
    assert!(!right.path().join("source.txt").exists());
}

#[cfg(unix)]
#[test]
fn staged_links_follow_navigation_and_keep_existing_destination_files() {
    use std::os::unix::fs::MetadataExt;

    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("source.txt", "source");
    let other = left.file("other.txt", "other");
    right.file("source.txt", "occupied");
    let mut ws = workspace(&left, &right);
    ws.left.replace_selection([source.clone()]);
    ws.execute(Command::StageFilesForCopy);
    ws.left.replace_selection([other]);
    ws.left.navigate_to(right.path().to_path_buf());

    ws.execute(Command::LinkStagedFiles);
    let absolute = right.path().join("source link 2.txt");
    assert_eq!(std::fs::read_link(absolute).unwrap(), source);

    ws.execute(Command::RelativeLinkStagedFiles);
    let relative = right.path().join("source link 3.txt");
    assert!(std::fs::read_link(&relative).unwrap().is_relative());
    assert_eq!(std::fs::read_to_string(relative).unwrap(), "source");

    ws.execute(Command::HardLinkStagedFiles);
    let hard = std::fs::metadata(right.path().join("source link 4.txt")).unwrap();
    let original = std::fs::metadata(source).unwrap();
    assert_eq!((hard.dev(), hard.ino()), (original.dev(), original.ino()));
    assert_eq!(
        std::fs::read_to_string(right.path().join("source.txt")).unwrap(),
        "occupied"
    );
    assert!(!right.path().join("other.txt").exists());
    assert!(ws.command_context().has_staged_files);
}

#[test]
fn staged_hard_links_refuse_the_batch_if_a_source_was_replaced() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("source.txt", "original");
    let other = left.file("other.txt", "other");
    let replacement = left.file("replacement.txt", "replacement");
    let mut ws = workspace(&left, &right);
    ws.left.replace_selection([other, source.clone()]);
    ws.execute(Command::StageFilesForCopy);
    std::fs::rename(replacement, source).unwrap();
    ws.active = ActivePanel::Right;

    ws.execute(Command::HardLinkStagedFiles);
    assert_eq!(std::fs::read_dir(right.path()).unwrap().count(), 0);
    assert!(ws.command_context().has_staged_files);
}

#[test]
fn file_op_requests_do_not_replace_an_existing_confirmation() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "a");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(1);

    ws.request_copy();
    assert!(matches!(
        ws.pending_op,
        Some(PendingOp::Transfer(PendingTransfer {
            kind: TransferKind::Copy,
            ..
        }))
    ));

    ws.request_move();
    ws.request_delete();
    assert!(matches!(
        ws.pending_op,
        Some(PendingOp::Transfer(PendingTransfer {
            kind: TransferKind::Copy,
            ..
        }))
    ));

    ws.pending_op = None;
    ws.launch_test_transfer(
        test_transfer_spec("request-guard", r.path()),
        transfer_queue::HistoryIntent::None,
    );
    assert!(
        ws.can_request_transfer(),
        "Copy/Move may queue while active"
    );
    ws.request_delete();
    assert!(ws.pending_op.is_none(), "Delete is blocked while active");
}

#[test]
fn create_dir_picks_first_free_name() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);

    ws.create_dir();
    assert!(l.path().join("New Folder").is_dir());
    ws.create_dir();
    assert!(l.path().join("New Folder 1").is_dir());
}

#[cfg(unix)]
#[test]
fn create_symlinks_links_the_selection_into_the_inactive_panel() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let source = l.file("notes", "x");
    r.file("notes", "occupied");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(source.clone());

    let report = fileops::create_symlinks(&mut ws);

    assert_eq!(report.created, 1);
    assert!(report.errors.is_empty());
    let link = r.path().join("notes link 2");
    assert_eq!(std::fs::read_link(&link).unwrap(), source);
    assert_eq!(
        std::fs::read_to_string(r.path().join("notes")).unwrap(),
        "occupied"
    );
}

#[test]
fn create_hardlinks_numbers_a_collision_before_the_extension() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("photo.jpg", "pixels");
    r.file("photo.jpg", "other");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(file);

    let report = fileops::create_hardlinks(&mut ws);

    assert_eq!(report.created, 1);
    assert_eq!(
        std::fs::read_to_string(r.path().join("photo link 2.jpg")).unwrap(),
        "pixels"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn create_hardlinks_keeps_a_non_utf8_name() {
    use std::os::unix::ffi::OsStrExt;
    let (l, r) = (TempDir::new(), TempDir::new());
    let name = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
    let source = l.path().join(name);
    std::fs::write(&source, "bytes").unwrap();
    let mut ws = workspace(&l, &r);
    ws.left.select_path(source);

    let report = fileops::create_hardlinks(&mut ws);

    assert_eq!(report.created, 1, "{:?}", report.errors);
    assert_eq!(
        std::fs::read_to_string(r.path().join(name)).unwrap(),
        "bytes"
    );
}

#[test]
fn create_hardlinks_refuses_folders_and_counts_partial_failure() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("data.bin", "payload");
    let folder = l.dir("folder");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(file);
    ws.left.select_path(folder);

    let report = fileops::create_hardlinks(&mut ws);

    assert_eq!(report.created, 1);
    assert_eq!(report.errors.len(), 1);
    assert!(
        report.errors[0].contains("regular file"),
        "{:?}",
        report.errors
    );
    assert_eq!(
        std::fs::read_to_string(r.path().join("data.bin")).unwrap(),
        "payload"
    );
    assert!(!r.path().join("folder").exists());
}

#[test]
fn create_links_is_refused_while_mutations_are_blocked() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("data.bin", "payload");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(file.clone());
    ws.safe_state = Some(crate::operation::SafeState {
        operation_id: crate::operation::OperationId("blocked-link".to_string()),
        reason: "review required".to_string(),
        paths: vec![file],
        failures: Vec::new(),
    });

    let report = fileops::create_hardlinks(&mut ws);

    assert_eq!(report.created, 0);
    assert_eq!(report.errors.len(), 1);
    assert!(
        report.errors[0].contains("integrity review"),
        "{:?}",
        report.errors
    );
    assert!(!r.path().join("data.bin").exists());
}

#[test]
fn create_dir_focuses_the_new_folder_and_opens_rename() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "a");
    let mut ws = workspace(&l, &r);

    ws.create_dir();

    let folder = l.path().join("New Folder");
    assert!(folder.is_dir());
    assert_eq!(
        ws.left.cursor_entry().map(|entry| entry.path.clone()),
        Some(folder.clone())
    );
    assert!(
        ws.drain_ui_requests()
            .contains(&UiRequest::NameNewFolder(folder))
    );
}

#[test]
fn create_dir_other_preserves_source_owner_and_renames_the_captured_destination() {
    for source in [ActivePanel::Left, ActivePanel::Right] {
        let (l, r) = (TempDir::new(), TempDir::new());
        let mut ws = workspace(&l, &r);
        ws.active = source;
        let (source_root, target_root) = if source == ActivePanel::Left {
            (l.path(), r.path())
        } else {
            (r.path(), l.path())
        };
        let pick = source_root.join("picked.txt");
        std::fs::write(&pick, b"source").unwrap();
        let source_panel = ws.active_panel();
        source_panel.refresh();
        source_panel.focus_child("picked.txt".into());
        source_panel.select_path(pick.clone());
        let generation = source_panel.entries_gen();
        std::fs::create_dir(target_root.join("New Folder")).unwrap();
        std::fs::write(target_root.join("New Folder 1"), b"collision").unwrap();
        let tabs = ws.tab_snapshot(source);
        ws.execute(Command::CreateDirOther);
        let created = target_root.join("New Folder 2");
        assert!(created.is_dir());
        assert_eq!(ws.active, source);
        assert_eq!(ws.active_panel_ref().current_path, source_root);
        assert_eq!(ws.active_panel_ref().entries_gen(), generation);
        assert_eq!(ws.active_panel_ref().cursor_entry().unwrap().path, pick);
        assert!(ws.active_panel_ref().is_selected(&pick));
        assert_eq!(ws.tab_snapshot(source), tabs);
        assert_eq!(ws.inactive_panel().cursor_entry().unwrap().path, created);
        assert!(
            ws.drain_ui_requests()
                .contains(&UiRequest::NameNewFolder(created.clone()))
        );
        // Subsequent focus/navigation changes cannot retarget the captured rename.
        ws.active_panel().navigate_to(source_root.join("missing"));
        ws.commit_rename(&created, "Prepared").unwrap();
        assert!(target_root.join("Prepared").is_dir());
        assert!(!created.exists());
        assert!(!source_root.join("Prepared").exists());
        assert_eq!(std::fs::read(pick).unwrap(), b"source");
        assert_eq!(
            std::fs::read(target_root.join("New Folder 1")).unwrap(),
            b"collision"
        );
    }
}

#[test]
fn create_dir_other_checks_destination_policy_and_updates_both_views_of_one_folder() {
    use crate::command::availability;
    let tmp = TempDir::new();
    let mut same = workspace(&tmp, &tmp);
    same.create_dir_in_other();
    let created = tmp.path().join("New Folder");
    assert!(same.left.entries().iter().any(|e| e.path == created));
    assert!(same.right.entries().iter().any(|e| e.path == created));
    assert_eq!(same.active, ActivePanel::Left);
    for source in [ActivePanel::Left, ActivePanel::Right] {
        let (l, r) = (TempDir::new(), TempDir::new());
        let mut ws = workspace(&l, &r);
        ws.active = source;
        ws.command_context();
        {
            let mut c = ws.command_capabilities.borrow_mut();
            let c = c.as_mut().unwrap();
            c.left_read_only = source == ActivePanel::Left;
            c.right_read_only = source == ActivePanel::Right;
        }
        assert!(availability(Command::CreateDirOther, &ws.command_context()).enabled);
        assert!(!availability(Command::CreateDir, &ws.command_context()).enabled);
        ws.create_dir_in_other();
        let target = ws.inactive_panel().current_path.clone();
        assert!(target.join("New Folder").is_dir());
        ws.drain_ui_requests();
        {
            let mut c = ws.command_capabilities.borrow_mut();
            let c = c.as_mut().unwrap();
            c.left_read_only = true;
            c.right_read_only = true;
        }
        assert!(!availability(Command::CreateDirOther, &ws.command_context()).enabled);
        ws.create_dir_in_other();
        assert!(!target.join("New Folder 1").exists());
        assert!(
            ws.drain_ui_requests()
                .iter()
                .any(|r| matches!(r, UiRequest::Notice { error: true, .. }))
        );
    }
}

#[test]
fn create_dir_other_refuses_integrity_stop_and_missing_destination_without_source_writes() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    ws.safe_state = Some(crate::operation::SafeState::integrity(
        crate::operation::OperationId::new(),
        "stop".into(),
        Vec::new(),
    ));
    ws.create_dir_in_other();
    assert!(!r.path().join("New Folder").exists());
    assert!(
        ws.drain_ui_requests()
            .iter()
            .any(|r| matches!(r, UiRequest::Notice { error: true, .. }))
    );
    ws.safe_state = None;
    let missing = r.dir("gone");
    std::fs::remove_dir(&missing).unwrap();
    ws.right.navigate_to(missing.clone());
    ws.create_dir_in_other();
    assert!(!missing.exists());
    assert!(!l.path().join("New Folder").exists());
    assert!(
        ws.drain_ui_requests()
            .iter()
            .any(|r| matches!(r, UiRequest::Notice { error: true, .. }))
    );
}

#[test]
fn create_dir_reports_a_failure() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let gone = l.dir("gone");
    let mut ws = Workspace::new(gone.clone(), r.path().to_path_buf());
    std::fs::remove_dir(&gone).unwrap();

    ws.create_dir();

    assert!(!gone.exists());
    assert!(
        ws.drain_ui_requests()
            .iter()
            .any(|request| matches!(request, UiRequest::Notice { error: true, .. }))
    );
}

#[test]
fn create_dir_says_why_it_is_blocked() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    ws.safe_state = Some(crate::operation::SafeState::integrity(
        crate::operation::OperationId::new(),
        "test stop".to_string(),
        Vec::new(),
    ));

    ws.create_dir();

    assert!(!l.path().join("New Folder").exists());
    assert!(ws.drain_ui_requests().iter().any(|request| matches!(
        request,
        UiRequest::Notice { message, error: true } if message.contains("creating a folder")
    )));
}

#[test]
fn select_same_named_adds_common_names_keeping_prior_picks() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let shared = l.file("report.txt", "x");
    let only_here = l.file("draft.txt", "y");
    r.file("Report.TXT", "z"); // same name, different case -> still a match
    let mut ws = workspace(&l, &r);

    // A pre-existing manual pick must survive the union.
    ws.left.select_path(only_here.clone());
    ws.select_same_named();

    assert!(ws.left.is_selected(&shared), "common name selected");
    assert!(ws.left.is_selected(&only_here), "prior pick kept");
    assert_eq!(ws.left.selected_count(), 2, "no spurious selections");
}

#[test]
fn parent_folder_batch_rename_applies_captured_context_and_refuses_unknown_ancestor() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let original = l.file("photo.jpg", "photo bytes");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(original.clone());
    let context = ws.batch_rename_context().unwrap();
    let mut rule = crate::rename::RenameRule {
        parent_affix: Some(crate::rename::ParentAffix {
            depth: 32,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(ws.apply_batch_rename_in(&context, &rule).is_err());
    assert!(original.exists());
    rule.parent_affix.as_mut().unwrap().depth = 1;
    assert_eq!(ws.apply_batch_rename_in(&context, &rule).unwrap(), 1);
    let expected = l.path().join(format!(
        "{}_photo.jpg",
        context.dir.file_name().unwrap().to_str().unwrap()
    ));
    assert_eq!(std::fs::read_to_string(expected).unwrap(), "photo bytes");
    assert!(!original.exists());
}

#[test]
fn dated_batch_rename_uses_the_reviewed_snapshot_and_refuses_partial_unknown_dates() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "first");
    let b = l.file("b.txt", "second");
    std::fs::File::options()
        .write(true)
        .open(&a)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
        .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&b)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(86400)),
        )
        .unwrap();
    let mut ws = workspace(&l, &r);
    ws.left.select_path(a.clone());
    ws.left.select_path(b.clone());
    let mut context = ws.batch_rename_context().unwrap();
    let known = context.modified.remove("a.txt").unwrap();
    let rule = crate::rename::RenameRule {
        date_stamp: Some(crate::rename::DateStamp::default()),
        ..Default::default()
    };
    assert!(ws.apply_batch_rename_in(&context, &rule).is_err());
    assert!(a.exists() && b.exists());
    context.modified.insert("a.txt".into(), known);
    std::fs::File::options()
        .write(true)
        .open(&a)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(172800)),
        )
        .unwrap();
    assert_eq!(ws.apply_batch_rename_in(&context, &rule).unwrap(), 2);
    assert_eq!(
        std::fs::read_to_string(l.path().join("1970-01-01_a.txt")).unwrap(),
        "first"
    );
    assert_eq!(
        std::fs::read_to_string(l.path().join("1970-01-02_b.txt")).unwrap(),
        "second"
    );
    assert!(!l.path().join("1970-01-03_a.txt").exists());
}

#[test]
fn apply_batch_rename_renames_only_the_selection() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "1");
    l.file("b.txt", "2");
    l.file("keep.log", "3"); // not selected
    let mut ws = workspace(&l, &r);
    ws.left.select_path(l.path().join("a.txt"));
    ws.left.select_path(l.path().join("b.txt"));

    let rule = crate::rename::RenameRule {
        prefix: "x_".into(),
        ..Default::default()
    };
    let n = apply_batch_rename(&mut ws, &rule).unwrap();
    assert_eq!(n, 2);
    assert!(l.path().join("x_a.txt").is_file());
    assert!(l.path().join("x_b.txt").is_file());
    assert!(!l.path().join("a.txt").exists());
    assert!(
        l.path().join("keep.log").is_file(),
        "non-selected untouched"
    );
    assert!(
        ws.left.selection_is_empty(),
        "selection cleared after rename"
    );
}

#[test]
fn apply_batch_rename_refreshes_the_other_panel_showing_the_folder() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "1");
    let mut ws = workspace(&l, &r);
    ws.right.navigate_to(l.path().to_path_buf());
    ws.right.refresh();
    ws.left.select_path(file);

    let rule = crate::rename::RenameRule {
        prefix: "x_".into(),
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);

    let names = ws
        .right
        .entries()
        .iter()
        .map(|entry| entry.name.clone())
        .collect::<Vec<_>>();
    assert!(names.contains(&"x_a.txt".to_string()), "{names:?}");
    assert!(!names.contains(&"a.txt".to_string()), "{names:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn apply_batch_rename_refuses_a_non_utf8_name_instead_of_touching_its_lossy_twin() {
    use std::os::unix::ffi::OsStrExt;
    let (l, r) = (TempDir::new(), TempDir::new());
    let raw = l.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
    std::fs::write(&raw, "raw").unwrap();
    let twin = l.file("caf\u{fffd}.txt", "twin");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(raw.clone());

    let rule = crate::rename::RenameRule {
        prefix: "x_".into(),
        ..Default::default()
    };
    let error = apply_batch_rename(&mut ws, &rule).unwrap_err();

    assert!(error.contains("UTF-8"), "{error}");
    assert_eq!(std::fs::read_to_string(&raw).unwrap(), "raw");
    assert_eq!(std::fs::read_to_string(&twin).unwrap(), "twin");
    assert!(!ws.can_undo());
}

#[test]
fn batch_rename_commit_uses_the_selected_creation_timestamp() {
    use crate::rename::{DateSource, DateStamp, RenameRule};
    let (left, right) = (TempDir::new(), TempDir::new());
    let path = left.file("file.txt", "content");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(path);
    let mut context = ws.batch_rename_context().unwrap();
    context
        .modified
        .insert("file.txt".into(), std::time::UNIX_EPOCH);
    context.created.insert(
        "file.txt".into(),
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(86400),
    );
    let rule = RenameRule {
        date_stamp: Some(DateStamp {
            source: DateSource::Created,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(ws.apply_batch_rename_in(&context, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read_to_string(left.path().join("1970-01-02_file.txt")).unwrap(),
        "content"
    );
}

#[test]
fn batch_rename_captures_creation_time_from_the_selected_listing() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let file = left.file("file.txt", "data");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(file.clone());
    let listed = ws
        .left
        .entries()
        .iter()
        .find(|entry| entry.path == file)
        .unwrap();
    let context = ws.batch_rename_context().unwrap();
    assert_eq!(context.created.get("file.txt").copied(), listed.created);
}

#[test]
fn batch_rename_context_captures_file_sizes_including_zero() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let empty = left.file("empty.txt", "");
    let regular = left.file("file.txt", "four");
    let mut ws = workspace(&left, &right);
    ws.left.replace_selection([empty, regular]);

    let context = ws.batch_rename_context().unwrap();
    assert_eq!(context.sizes.get("empty.txt"), Some(&0));
    assert_eq!(context.sizes.get("file.txt"), Some(&4));
}

#[test]
fn batch_rename_context_does_not_follow_a_later_panel_switch() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let left_file = l.file("left.txt", "left");
    let right_file = r.file("right.txt", "right");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(left_file);
    let context = ws.batch_rename_context().unwrap();

    ws.active = ActivePanel::Right;
    ws.right.select_path(right_file);
    let rule = crate::rename::RenameRule {
        prefix: "renamed_".into(),
        ..Default::default()
    };
    assert_eq!(ws.apply_batch_rename_in(&context, &rule).unwrap(), 1);

    assert!(l.path().join("renamed_left.txt").is_file());
    assert!(r.path().join("right.txt").is_file());
    assert!(!r.path().join("renamed_right.txt").exists());
}

#[test]
fn treemap_snapshot_keeps_its_opening_directory() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("left.txt", "left");
    r.file("right.txt", "right");
    let mut ws = workspace(&l, &r);

    let snapshot = ws.treemap_snapshot();
    ws.active = ActivePanel::Right;

    assert_eq!(snapshot.dir, l.path());
    assert_eq!(snapshot.items.len(), 1);
    assert_eq!(snapshot.items[0].0.name, "left.txt");
}

#[test]
fn apply_batch_rename_refuses_a_colliding_plan() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("report_v1.txt", "a");
    l.file("report_v2.txt", "b");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(l.path().join("report_v1.txt"));
    ws.left.select_path(l.path().join("report_v2.txt"));

    // "v1" -> "v2" maps report_v1 onto report_v2's name while report_v2
    // stays put: a duplicate/sibling collision, so the plan is rejected.
    let dup = crate::rename::RenameRule {
        find: "v1".into(),
        replace: "v2".into(),
        ..Default::default()
    };
    let err = apply_batch_rename(&mut ws, &dup);
    assert!(err.is_err(), "colliding plan rejected: {err:?}");
    // Both files are left untouched on refusal.
    assert!(l.path().join("report_v1.txt").is_file());
    assert!(l.path().join("report_v2.txt").is_file());
}

#[test]
fn apply_batch_rename_rejects_invalid_regex_before_mutation() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let original = l.file("report.txt", "content");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(original.clone());
    let invalid = crate::rename::RenameRule {
        find: "(".to_string(),
        replace: "renamed".to_string(),
        regex: true,
        ..Default::default()
    };

    let error = apply_batch_rename(&mut ws, &invalid).unwrap_err();

    assert!(error.starts_with("Invalid regex:"), "{error}");
    assert!(original.is_file());
    assert!(!l.path().join("renamed").exists());
    assert!(!ws.can_undo());
}

#[test]
fn apply_sync_mirror_copies_left_only_file_right() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("new.txt", "hello");
    let mut ws = workspace(&l, &r);
    let actions = ws.build_sync_actions(crate::sync::SyncPolicy::MirrorLeftToRight);
    apply_sync(&mut ws, &actions);
    wait_transfer(&mut ws);
    assert!(r.path().join("new.txt").is_file(), "left -> right copied");
}

#[test]
fn sync_snapshot_does_not_follow_later_panel_navigation() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let elsewhere = TempDir::new();
    l.file("a.txt", "left");
    let mut ws = workspace(&l, &r);
    let actions = ws.build_sync_actions(crate::sync::SyncPolicy::MirrorLeftToRight);
    let left_dir = ws.left.current_path.clone();
    let right_dir = ws.right.current_path.clone();

    ws.right.navigate_to(elsewhere.path().to_path_buf());
    ws.apply_sync_between(&actions, &left_dir, &right_dir, || {});
    wait_transfer(&mut ws);

    assert!(r.path().join("a.txt").is_file());
    assert!(!elsewhere.path().join("a.txt").exists());
}

#[test]
fn two_way_sync_runs_both_passes() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("left.txt", "L");
    r.file("right.txt", "R");
    let mut ws = workspace(&l, &r);
    let actions = ws.build_sync_actions(crate::sync::SyncPolicy::TwoWay);
    apply_sync(&mut ws, &actions);

    // Both passes are enqueued; the first runs now, the second waits behind
    // it on the queue (no more ad-hoc follow-up handling).
    assert!(ws.active_transfer().is_some(), "first pass running");
    assert_eq!(ws.queued_count(), 1, "second pass queued behind the first");
    let groups = ws.transfer_group_ids();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0], groups[1], "both passes share one intent id");

    // Drive the queue to completion; poll_transfer drains the second pass.
    drain_transfers(&mut ws);
    assert!(r.path().join("left.txt").is_file(), "left -> right");
    assert!(l.path().join("right.txt").is_file(), "right -> left");
    assert_eq!(ws.queued_count(), 0, "queue fully drained");
}

#[test]
fn guarded_content_sync_copies_same_stat_differences_and_preserves_equal_file_timestamps() {
    let (left, right) = (TempDir::new(), TempDir::new());
    for (dir, changed) in [(&left, "left"), (&right, "DIFF")] {
        dir.file("changed.txt", changed);
        dir.file("same.txt", "same");
    }
    let old = crate::query::parse_absolute_time("2020-01-01").unwrap();
    let newer = crate::query::parse_absolute_time("2022-01-01").unwrap();
    for (path, time) in [
        (left.path().join("changed.txt"), old),
        (right.path().join("changed.txt"), old),
        (left.path().join("same.txt"), newer),
        (right.path().join("same.txt"), old),
    ] {
        std::fs::File::open(path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(time))
            .unwrap();
    }
    let mut ws = workspace(&left, &right);
    let policy = crate::sync::SyncPolicy::MirrorLeftToRight;
    let (actions, stamp) = crate::sync_guard::build_plan_with_contents(
        left.path(),
        right.path(),
        false,
        false,
        policy,
        true,
        &|| false,
    )
    .unwrap();
    assert_eq!(
        actions
            .iter()
            .filter(|a| a.direction != crate::sync::SyncDirection::Skip)
            .count(),
        1
    );
    let guard = crate::sync_guard::GuardPolicy::default();
    let settings = crate::sync_guard::settings_fingerprint(policy, &guard, stamp.filter_key());
    let assessment = ws
        .apply_sync_guarded(
            crate::sync_guard::GuardedPlan {
                actions: &actions,
                stamp: &stamp,
                policy,
                guard: &guard,
                expected_settings: settings,
                allow_large_plan: false,
            },
            || {},
        )
        .unwrap();
    assert_eq!(assessment.planned_actions, 1);
    drain_transfers(&mut ws);
    assert_eq!(
        std::fs::read_to_string(right.path().join("changed.txt")).unwrap(),
        "left"
    );
    assert_eq!(
        std::fs::metadata(right.path().join("same.txt"))
            .unwrap()
            .modified()
            .unwrap(),
        old
    );
}

#[test]
fn newer_sync_preserves_newer_and_equal_time_destinations() {
    use crate::sync::{SyncDirection, SyncPolicy};
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("missing.txt", "source");
    let old = crate::query::parse_absolute_time("2020-01-01").unwrap();
    let new = crate::query::parse_absolute_time("2024-01-01").unwrap();
    for (name, left_time, right_time) in [
        ("update.txt", new, old),
        ("keep.txt", old, new),
        ("same-time.txt", old, old),
    ] {
        for (path, time) in [
            (left.file(name, "source"), left_time),
            (right.file(name, "destination"), right_time),
        ] {
            std::fs::File::open(path)
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(time))
                .unwrap();
        }
    }
    let policy = SyncPolicy::NewerLeftToRight;
    let (actions, stamp) =
        crate::sync_guard::build_plan(left.path(), right.path(), false, false, policy).unwrap();
    assert_eq!(
        actions
            .iter()
            .filter(|row| row.direction == SyncDirection::ToRight)
            .count(),
        2
    );
    let guard = crate::sync_guard::GuardPolicy::default();
    let expected_settings =
        crate::sync_guard::settings_fingerprint(policy, &guard, stamp.filter_key());
    let mut ws = workspace(&left, &right);
    ws.apply_sync_guarded(
        crate::sync_guard::GuardedPlan {
            actions: &actions,
            stamp: &stamp,
            policy,
            guard: &guard,
            expected_settings,
            allow_large_plan: false,
        },
        || {},
    )
    .unwrap();
    drain_transfers(&mut ws);
    for (name, expected) in [
        ("update.txt", "source"),
        ("missing.txt", "source"),
        ("keep.txt", "destination"),
        ("same-time.txt", "destination"),
    ] {
        assert_eq!(
            std::fs::read_to_string(right.path().join(name)).unwrap(),
            expected,
            "{name}"
        );
    }
}

#[test]
fn missing_only_sync_keeps_existing_and_late_destinations() {
    use crate::sync::{SyncDirection, SyncPolicy};
    let (left, right, unrelated, unrelated_target) = (
        TempDir::new(),
        TempDir::new(),
        TempDir::new(),
        TempDir::new(),
    );
    left.file("new.txt", "source");
    left.file("late.txt", "source");
    left.file("shared.txt", "source");
    let shared = right.file("shared.txt", "existing");
    let mut ws = workspace(&left, &right);
    let first = unrelated.file("first.txt", "first");
    ws.start_copy(
        vec![entry_for(&first)],
        unrelated_target.path().into(),
        OverwritePolicy::OverwriteAll,
        || {},
    );
    let policy = SyncPolicy::MissingLeftToRight;
    let (actions, stamp) =
        crate::sync_guard::build_plan(left.path(), right.path(), false, false, policy).unwrap();
    let guard = crate::sync_guard::GuardPolicy::default();
    let expected_settings =
        crate::sync_guard::settings_fingerprint(policy, &guard, stamp.filter_key());
    let shared_row = actions
        .iter()
        .position(|row| row.name == "shared.txt")
        .unwrap();
    assert_eq!(actions[shared_row].direction, SyncDirection::Skip);
    let make_plan = |actions| crate::sync_guard::GuardedPlan {
        actions,
        stamp: &stamp,
        policy,
        guard: &guard,
        expected_settings,
        allow_large_plan: false,
    };
    let mut invalid = actions.clone();
    invalid[shared_row].direction = SyncDirection::ToRight;
    assert!(ws.apply_sync_guarded(make_plan(&invalid), || {}).is_err());
    assert_eq!(
        ws.apply_sync_guarded(make_plan(&actions), || {})
            .unwrap()
            .planned_actions,
        2
    );
    assert_eq!(ws.queued_count(), 1);
    let late = right.file("late.txt", "arrived later");
    drain_transfers(&mut ws);
    assert_eq!(std::fs::read_to_string(late).unwrap(), "arrived later");
    assert_eq!(std::fs::read_to_string(shared).unwrap(), "existing");
    assert_eq!(
        std::fs::read_to_string(right.path().join("new.txt")).unwrap(),
        "source"
    );
}

#[test]
fn existing_only_sync_does_not_recreate_a_destination_removed_after_queueing() {
    use crate::sync::SyncPolicy;
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("gone.txt", "new contents");
    left.file("kept.txt", "new contents");
    let gone = right.file("gone.txt", "old");
    let kept = right.file("kept.txt", "old");
    let mut ws = workspace(&left, &right);
    let unrelated = TempDir::new();
    let unrelated_target = TempDir::new();
    let queued_first = unrelated.file("first.txt", "first");
    ws.start_copy(
        vec![entry_for(&queued_first)],
        unrelated_target.path().to_path_buf(),
        OverwritePolicy::OverwriteAll,
        || {},
    );
    let policy = SyncPolicy::ExistingLeftToRight;
    let (actions, stamp) =
        crate::sync_guard::build_plan(left.path(), right.path(), false, false, policy).unwrap();
    let guard = crate::sync_guard::GuardPolicy::default();
    let expected_settings =
        crate::sync_guard::settings_fingerprint(policy, &guard, stamp.filter_key());
    let assessment = ws
        .apply_sync_guarded(
            crate::sync_guard::GuardedPlan {
                actions: &actions,
                stamp: &stamp,
                policy,
                guard: &guard,
                expected_settings,
                allow_large_plan: false,
            },
            || {},
        )
        .unwrap();
    assert_eq!(assessment.planned_actions, 2);
    assert_eq!(ws.queued_count(), 1);

    std::fs::remove_file(&gone).unwrap();
    wait_transfer(&mut ws);
    wait_transfer(&mut ws);
    let failed = ws.active_transfer().expect("failed sync awaits dismissal");
    assert!(failed.lock().unwrap().errors.iter().any(|error| {
        error.contains("existing-only sync requires an existing destination file")
    }));
    ws.dismiss_transfer(|| {});
    assert!(ws.active_transfer().is_none());
    assert!(!gone.exists());
    assert_eq!(std::fs::read_to_string(kept).unwrap(), "new contents");
}

#[test]
fn guarded_sync_rejects_a_stale_baseline_before_enqueue() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("report.txt", "first");
    let mut ws = workspace(&l, &r);
    let policy = crate::sync::SyncPolicy::MirrorLeftToRight;
    let (actions, stamp) = ws.build_guarded_sync_plan(policy).unwrap();
    l.file("report.txt", "changed after review");
    let guard = crate::sync_guard::GuardPolicy::default();
    let settings = crate::sync_guard::settings_fingerprint(policy, &guard, stamp.filter_key());

    let error = ws
        .apply_sync_guarded(
            crate::sync_guard::GuardedPlan {
                actions: &actions,
                stamp: &stamp,
                policy,
                guard: &guard,
                expected_settings: settings,
                allow_large_plan: false,
            },
            || {},
        )
        .unwrap_err();

    assert!(error.contains("stale"), "unexpected error: {error}");
    assert!(ws.active_transfer().is_none());
    assert_eq!(ws.queued_count(), 0);
    assert!(!r.path().join("report.txt").exists());
}

#[test]
fn guarded_sync_requires_the_marker_on_the_receiving_root() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("report.txt", "ready");
    let mut ws = workspace(&l, &r);
    let policy = crate::sync::SyncPolicy::MirrorLeftToRight;
    let (actions, stamp) = ws.build_guarded_sync_plan(policy).unwrap();
    let mut guard = crate::sync_guard::GuardPolicy::default();
    guard.set_marker(".sync-root").unwrap();
    let settings = crate::sync_guard::settings_fingerprint(policy, &guard, stamp.filter_key());

    let error = ws
        .apply_sync_guarded(
            crate::sync_guard::GuardedPlan {
                actions: &actions,
                stamp: &stamp,
                policy,
                guard: &guard,
                expected_settings: settings,
                allow_large_plan: false,
            },
            || {},
        )
        .unwrap_err();

    assert!(error.contains("Health marker"), "unexpected error: {error}");
    assert!(ws.active_transfer().is_none());
    assert_eq!(ws.queued_count(), 0);
}

#[test]
fn guarded_sync_needs_explicit_review_for_an_excessive_plan() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("report.txt", "left version");
    r.file("report.txt", "x");
    let mut ws = workspace(&l, &r);
    let policy = crate::sync::SyncPolicy::MirrorLeftToRight;
    let (actions, stamp) = ws.build_guarded_sync_plan(policy).unwrap();
    let guard = crate::sync_guard::GuardPolicy {
        max_change_fraction: 0.0,
        minimum_changed: 1,
        ..Default::default()
    };
    let settings = crate::sync_guard::settings_fingerprint(policy, &guard, stamp.filter_key());

    let error = ws
        .apply_sync_guarded(
            crate::sync_guard::GuardedPlan {
                actions: &actions,
                stamp: &stamp,
                policy,
                guard: &guard,
                expected_settings: settings,
                allow_large_plan: false,
            },
            || {},
        )
        .unwrap_err();
    assert!(error.contains("changes"), "unexpected error: {error}");
    assert!(ws.active_transfer().is_none());
    assert_eq!(ws.queued_count(), 0);

    ws.apply_sync_guarded(
        crate::sync_guard::GuardedPlan {
            actions: &actions,
            stamp: &stamp,
            policy,
            guard: &guard,
            expected_settings: settings,
            allow_large_plan: true,
        },
        || {},
    )
    .unwrap();
    drain_transfers(&mut ws);
    assert_eq!(
        std::fs::read_to_string(r.path().join("report.txt")).unwrap(),
        "left version"
    );
}

#[test]
fn gather_into_folder_moves_selection_and_undoes() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("IMG_1.jpg", "a");
    l.file("IMG_2.jpg", "b");
    l.file("keep.txt", "c"); // not selected
    let mut ws = workspace(&l, &r);
    ws.left.select_path(l.path().join("IMG_1.jpg"));
    ws.left.select_path(l.path().join("IMG_2.jpg"));

    ws.gather_into_folder(|| {});
    drain_transfers(&mut ws);

    // The selection moved into a new "IMG" subfolder; the rest stays put.
    let folder = l.path().join("IMG");
    assert!(folder.is_dir(), "gather folder created");
    assert!(folder.join("IMG_1.jpg").is_file());
    assert!(folder.join("IMG_2.jpg").is_file());
    assert!(!l.path().join("IMG_1.jpg").exists(), "originals moved out");
    assert!(l.path().join("keep.txt").is_file(), "unselected untouched");

    // Cmd+Z moves them back out and removes the now-empty folder.
    ws.perform_undo(|| {}).unwrap();
    drain_transfers(&mut ws);
    assert!(l.path().join("IMG_1.jpg").is_file(), "undo restored IMG_1");
    assert!(l.path().join("IMG_2.jpg").is_file(), "undo restored IMG_2");
    assert!(!folder.exists(), "undo removes the empty gather folder");

    // Cmd+Shift+Z recreates the exact folder and gathers the same files.
    ws.perform_redo(|| {}).unwrap();
    drain_transfers(&mut ws);
    assert!(folder.join("IMG_1.jpg").is_file());
    assert!(folder.join("IMG_2.jpg").is_file());
    assert!(!l.path().join("IMG_1.jpg").exists());
}

#[test]
fn gather_redo_reuses_but_never_owns_a_surviving_folder() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("IMG_1.jpg", "a");
    let mut workspace = workspace(&left, &right);
    workspace.left.select_path(left.path().join("IMG_1.jpg"));

    workspace.gather_into_folder(|| {});
    drain_transfers(&mut workspace);
    let folder = left.path().join("IMG");
    std::fs::write(folder.join("foreign.txt"), "keep").unwrap();

    workspace.perform_undo(|| {}).unwrap();
    drain_transfers(&mut workspace);
    assert!(left.path().join("IMG_1.jpg").is_file());
    assert_eq!(
        std::fs::read_to_string(folder.join("foreign.txt")).unwrap(),
        "keep"
    );

    workspace.perform_redo(|| {}).unwrap();
    drain_transfers(&mut workspace);

    assert!(folder.join("IMG_1.jpg").is_file());
    assert_eq!(
        std::fs::read_to_string(folder.join("foreign.txt")).unwrap(),
        "keep"
    );
}

#[test]
fn second_transfer_queues_and_runs_after_the_first() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "AAA");
    let b = l.file("b.txt", "BBBB");
    let mut ws = workspace(&l, &r);

    // Fire two copies into the right dir. The first starts; the second is
    // queued behind it instead of being dropped (active_transfer stays set
    // until poll_transfer closes it).
    ws.start_copy(
        vec![entry_for(&a)],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    );
    ws.start_copy(
        vec![entry_for(&b)],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    );
    assert!(ws.active_transfer().is_some(), "first transfer running");
    assert_eq!(ws.queued_count(), 1, "second transfer queued, not dropped");

    drain_transfers(&mut ws);
    assert!(ws.active_transfer().is_none());
    assert_eq!(ws.queued_count(), 0);
    assert!(r.path().join("a.txt").is_file(), "first copy landed");
    assert!(r.path().join("b.txt").is_file(), "queued copy ran after");
}

#[test]
fn queue_snapshot_reports_running_and_pending_jobs() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "AAA");
    let b = l.file("b.txt", "BBBB");
    let mut ws = workspace(&l, &r);

    ws.start_copy(
        vec![entry_for(&a)],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    );
    ws.start_copy(
        vec![entry_for(&b)],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    );

    let rows = ws.queue_snapshot();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].state, crate::opqueue::JobState::Running);
    assert_eq!(rows[1].state, crate::opqueue::JobState::Pending);
    assert!(rows[0].label.contains("Copy 1 item"));

    drain_transfers(&mut ws);
}

#[test]
fn queue_pause_resume_and_reorder_only_touch_pending_jobs() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "A");
    let b = l.file("b.txt", "B");
    let c = l.file("c.txt", "C");
    let mut ws = workspace(&l, &r);
    ws.start_copy(
        vec![entry_for(&a)],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    ); // running
    ws.start_copy(
        vec![entry_for(&b)],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    ); // pending
    ws.start_copy(
        vec![entry_for(&c)],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    ); // pending

    let rows = ws.queue_snapshot();
    let (running_id, pending1, pending2) = (rows[0].id, rows[1].id, rows[2].id);

    // Workspace only supports pausing work that has not started; attempting
    // to pause the live row must not desynchronise it from active_transfer.
    ws.queue_pause(running_id);
    assert_eq!(
        ws.queue_snapshot()[0].state,
        crate::opqueue::JobState::Running
    );

    // Pause the first pending job; the running one remains untouched.
    ws.queue_pause(pending1);
    let rows = ws.queue_snapshot();
    assert_eq!(rows[0].state, crate::opqueue::JobState::Running);
    assert_eq!(rows[1].state, crate::opqueue::JobState::Paused);

    // Move the second pending job ahead of the paused one.
    ws.queue_move(pending2, -1);
    let ids_after_move: Vec<_> = ws.queue_snapshot().iter().map(|row| row.id).collect();
    assert_eq!(ids_after_move, vec![running_id, pending2, pending1]);

    // Resume the paused job.
    ws.queue_resume(pending1, || {}).unwrap();
    let resumed = ws
        .queue_snapshot()
        .into_iter()
        .find(|row| row.id == pending1)
        .unwrap();
    assert_eq!(resumed.state, crate::opqueue::JobState::Pending);

    drain_transfers(&mut ws);
    assert!(r.path().join("a.txt").is_file());
    assert!(r.path().join("b.txt").is_file());
    assert!(r.path().join("c.txt").is_file());
}

#[test]
fn resume_blocked_by_safe_state_keeps_the_job_paused_and_says_why() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let source = l.file("paused.txt", "content");
    let meta = std::fs::metadata(&source).unwrap();
    let entry = FileEntry::from_meta(source.clone(), &meta).unwrap();
    let mut ws = workspace(&l, &r);
    ws.enqueue_copy(
        vec![entry],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
    );
    let id = ws.queue_snapshot()[0].id;
    ws.queue_pause(id);
    ws.safe_state = Some(crate::operation::SafeState {
        operation_id: crate::operation::OperationId("blocked-resume".to_string()),
        reason: "review required".to_string(),
        paths: vec![source],
        failures: Vec::new(),
    });

    let reason = ws.queue_resume(id, || {}).unwrap_err();

    assert!(reason.contains("integrity review"), "{reason}");
    assert!(ws.active_transfer().is_none());
    assert_eq!(
        ws.queue_snapshot()[0].state,
        crate::opqueue::JobState::Paused
    );
}

#[test]
fn resuming_the_only_paused_job_starts_it_when_idle() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let source = l.file("paused.txt", "content");
    let meta = std::fs::metadata(&source).unwrap();
    let entry = FileEntry::from_meta(source, &meta).unwrap();
    let mut ws = workspace(&l, &r);
    ws.enqueue_copy(
        vec![entry],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
    );
    let id = ws.queue_snapshot()[0].id;
    ws.queue_pause(id);

    assert!(ws.active_transfer().is_none());
    assert_eq!(ws.queued_count(), 0, "paused work is not runnable");
    assert_eq!(ws.unfinished_queue_count(), 1);

    let notifications = Arc::new(AtomicUsize::new(0));
    let notify_count = Arc::clone(&notifications);
    ws.queue_resume(id, move || {
        notify_count.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();

    assert!(ws.active_transfer().is_some(), "resume fills the idle slot");
    assert_eq!(
        ws.queue_snapshot()[0].state,
        crate::opqueue::JobState::Running
    );
    drain_transfers(&mut ws);
    assert!(r.path().join("paused.txt").is_file());
    assert!(
        notifications.load(Ordering::SeqCst) > 0,
        "resumed worker forwards repaint notifications"
    );
}

#[test]
fn paused_queue_blocks_recovery_history_and_synchronous_mutations() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let source = l.file("held.txt", "content");
    let meta = std::fs::metadata(&source).unwrap();
    let entry = FileEntry::from_meta(source, &meta).unwrap();
    let mut ws = workspace(&l, &r);
    ws.enqueue_copy(
        vec![entry],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
    );
    let id = ws.queue_snapshot()[0].id;
    ws.queue_pause(id);

    assert!(ws.active_transfer().is_none());
    assert_eq!(ws.queued_count(), 0);
    assert_eq!(ws.unfinished_queue_count(), 1);
    assert!(ws.has_unfinished_transfer_work());
    assert!(!ws.can_request_delete());
    let command_context = ws.command_context();
    assert!(command_context.transfer_queue_busy);
    assert!(!crate::command::availability(Command::RequestDelete, &command_context).enabled);

    let operation_id = crate::operation::OperationId("paused-guard".to_string());
    let resume_error = ws.resume_recovery(&operation_id, || {}).unwrap_err();
    assert!(resume_error.contains("Wait for the transfer queue"));
    let rollback_error = ws.rollback_recovery(&operation_id).unwrap_err();
    assert!(rollback_error.contains("Wait for the transfer queue"));
    let undo_error = ws.perform_undo(|| {}).unwrap_err();
    assert!(undo_error.contains("Wait for the transfer queue"));
}

#[test]
fn queue_cancel_on_the_running_job_reports_a_truthful_outcome() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "A");
    let mut ws = workspace(&l, &r);
    ws.start_copy(
        vec![entry_for(&a)],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    );
    let running_id = ws.queue_snapshot()[0].id;
    let progress = ws.active_transfer().cloned().unwrap();

    ws.queue_cancel(running_id);
    // Cancelling the running job routes through `cancel_transfer`: the
    // queue bookkeeping only catches up once the live worker actually
    // stops and `poll_transfer` retires it (same as the transfer
    // dialog's own Cancel button).
    assert_eq!(
        ws.queue_snapshot()[0].state,
        crate::opqueue::JobState::Running
    );

    drain_transfers(&mut ws);
    assert!(ws.active_transfer().is_none());
    let state = progress.lock().unwrap();
    assert!(state.finished);
    if state.cancelled {
        assert!(
            !r.path().join("a.txt").is_file(),
            "a cancelled copy must clean its partial destination"
        );
    } else {
        assert_eq!(
            std::fs::read_to_string(r.path().join("a.txt")).unwrap(),
            "A",
            "a copy that beat cancellation must finish cleanly"
        );
    }
}

#[test]
fn queue_cancel_on_a_pending_job_drops_it_without_touching_the_running_one() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "A");
    let b = l.file("b.txt", "B");
    let mut ws = workspace(&l, &r);
    ws.start_copy(
        vec![entry_for(&a)],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    );
    ws.start_copy(
        vec![entry_for(&b)],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    );
    let pending_id = ws.queue_snapshot()[1].id;

    ws.queue_cancel(pending_id);
    assert_eq!(
        ws.queue_snapshot().len(),
        1,
        "cancelled pending job is dropped immediately"
    );
    assert_eq!(
        ws.queue_snapshot()[0].state,
        crate::opqueue::JobState::Running
    );

    drain_transfers(&mut ws);
    assert!(r.path().join("a.txt").is_file());
    assert!(!r.path().join("b.txt").is_file(), "cancelled job never ran");
}

#[test]
fn dismissing_an_errored_transfer_retires_the_job_and_drains_the_queue() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("x.txt", "X");
    r.file("x.txt", "old"); // conflict: first copy errors under Ask
    l.file("y.txt", "Y");
    let mut ws = workspace(&l, &r);
    // First copy refuses x.txt (dest exists, policy Ask) -> finishes with an
    // error and is NOT cancelled. Second copy is queued behind it.
    ws.start_copy(
        vec![entry_for(&l.path().join("x.txt"))],
        r.path().to_path_buf(),
        OverwritePolicy::Ask,
        || {},
    );
    ws.start_copy(
        vec![entry_for(&l.path().join("y.txt"))],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    );
    assert_eq!(ws.queued_count(), 1);

    // Wait for the first to finish; an errored run stays open (poll does not
    // retire it), so the queue must not advance yet.
    let st = ws.active_transfer().cloned().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !st.lock().unwrap().finished {
        assert!(std::time::Instant::now() < deadline, "timed out");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    ws.poll_transfer(|| {});
    assert!(
        ws.active_transfer().is_some(),
        "errored transfer stays open for OK"
    );
    assert_eq!(ws.queued_count(), 1, "queue waits while the error is shown");

    // Clicking OK must retire the job and start the queued copy (before the
    // fix this left the job Running forever and wedged the whole queue).
    ws.dismiss_transfer(|| {});
    drain_transfers(&mut ws);
    assert!(ws.active_transfer().is_none());
    assert!(
        r.path().join("y.txt").is_file(),
        "queued copy ran after dismiss"
    );
    assert_eq!(
        std::fs::read_to_string(r.path().join("x.txt")).unwrap(),
        "old",
        "the refused copy left the existing file intact"
    );
}

#[test]
fn integrity_uncertain_failure_enters_safe_state_until_reviewed() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let affected = l.file("affected.txt", "data");
    let mut ws = workspace(&l, &r);
    let progress = ws.launch_test_transfer(
        test_transfer_spec("uncertain-op", r.path()),
        transfer_queue::HistoryIntent::None,
    );
    {
        let mut state = crate::lock_util::recover(&progress);
        state.finished = true;
        state.errors.push("placement uncertain".to_string());
        state
            .failures
            .push(crate::operation::ClassifiedFailure::message(
                crate::operation::FailureClass::IntegrityUncertain,
                Some(affected.clone()),
                "placement uncertain",
            ));
    }

    assert!(
        ws.poll_transfer(|| {}).terminal.is_none(),
        "errored transfer stays visible"
    );
    let safe = ws.safe_state.as_ref().expect("safe state raised");
    assert_eq!(safe.operation_id.0, "uncertain-op");
    assert_eq!(safe.paths, vec![affected]);
    ws.execute(Command::CreateDir);
    assert!(!l.path().join("New Folder").exists());
    assert!(ws.perform_undo(|| {}).is_err());

    ws.acknowledge_safe_state();
    assert!(
        ws.poll_transfer(|| {}).terminal.is_none(),
        "review token prevents a reopen loop"
    );
    assert!(ws.safe_state.is_none());
    ws.execute(Command::CreateDir);
    assert!(l.path().join("New Folder").is_dir());
}

#[test]
fn integrity_safe_state_cancels_a_paused_tail() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let source = l.file("held.txt", "content");
    let meta = std::fs::metadata(&source).unwrap();
    let entry = FileEntry::from_meta(source.clone(), &meta).unwrap();
    let mut ws = workspace(&l, &r);
    ws.enqueue_copy(
        vec![entry],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
    );
    let paused_id = ws.queue_snapshot()[0].id;
    ws.queue_pause(paused_id);

    let progress = ws.launch_test_transfer(
        test_transfer_spec("uncertain-with-paused-tail", r.path()),
        transfer_queue::HistoryIntent::None,
    );
    {
        let mut state = crate::lock_util::recover(&progress);
        state.finished = true;
        state.errors.push("placement uncertain".to_string());
        state
            .failures
            .push(crate::operation::ClassifiedFailure::message(
                crate::operation::FailureClass::IntegrityUncertain,
                Some(source),
                "placement uncertain",
            ));
    }

    assert!(ws.poll_transfer(|| {}).terminal.is_none());
    assert!(ws.safe_state.is_some());
    assert_eq!(
        ws.unfinished_queue_count(),
        1,
        "the retained active error remains unfinished until dismiss"
    );
    let paused_tail = ws
        .queue_snapshot()
        .into_iter()
        .find(|row| row.id == paused_id)
        .unwrap();
    assert_eq!(paused_tail.state, crate::opqueue::JobState::Cancelled);
}

#[test]
fn direct_dismiss_requires_review_and_cancels_waiting_tail_before_poll() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&left, &right);
    let progress = ws.launch_test_transfer(
        test_transfer_spec("dismiss-review-active", right.path()),
        transfer_queue::HistoryIntent::None,
    );
    ws.enqueue_with_history(
        test_transfer_spec("dismiss-review-pending", right.path()),
        transfer_queue::HistoryIntent::None,
    );
    let pending_id = ws.queue_snapshot().last().expect("pending tail").id;
    ws.enqueue_with_history(
        test_transfer_spec("dismiss-review-paused", right.path()),
        transfer_queue::HistoryIntent::None,
    );
    let paused_id = ws.queue_snapshot().last().expect("paused tail").id;
    ws.queue_pause(paused_id);
    {
        let mut state = crate::lock_util::recover(&progress);
        state.operation_id = Some(crate::operation::OperationId(
            "foreign-progress-identity".to_string(),
        ));
        state.finished = true;
        state.errors.push("retained error".to_string());
    }
    let notifications = Arc::new(AtomicUsize::new(0));
    let rejected_notifications = Arc::clone(&notifications);

    let rejection = ws
        .try_dismiss_transfer(move || {
            rejected_notifications.fetch_add(1, Ordering::SeqCst);
        })
        .expect_err("unreviewed integrity failure cannot be dismissed");
    let transfer_queue::DismissRejection::ReviewRequired(safe_state) = rejection else {
        panic!("expected review-required rejection");
    };

    assert_eq!(safe_state.operation_id.0, "dismiss-review-active");
    assert!(safe_state.reason.contains("foreign-progress-identity"));
    assert_eq!(
        ws.safe_state.as_ref().map(|state| &state.operation_id),
        Some(&safe_state.operation_id)
    );
    assert!(ws.active_transfer_view().is_some());
    assert_eq!(
        notifications.load(Ordering::SeqCst),
        0,
        "dismiss did not pump"
    );
    for tail_id in [pending_id, paused_id] {
        assert_eq!(
            ws.queue_snapshot()
                .into_iter()
                .find(|row| row.id == tail_id)
                .map(|row| row.state),
            Some(crate::opqueue::JobState::Cancelled)
        );
    }

    ws.acknowledge_safe_state();
    let report = ws
        .try_dismiss_transfer(|| {})
        .expect("exact review allows the repeated dismiss");
    assert_eq!(report.operation_id.0, "dismiss-review-active");
    assert!(ws.active_transfer_view().is_none());
    assert!(ws.queue_snapshot().is_empty());
}

#[test]
fn faithfully_undoable_drops_keep_both_renames() {
    let pairs = vec![
        // A clean move kept its name and is reversible.
        (PathBuf::from("/src/a.txt"), PathBuf::from("/dst/a.txt")),
        // A Keep Both conflict landed at "b copy.txt" and is dropped.
        (
            PathBuf::from("/src/b.txt"),
            PathBuf::from("/dst/b copy.txt"),
        ),
    ];
    let kept = faithfully_undoable(pairs);
    assert_eq!(
        kept,
        vec![(PathBuf::from("/src/a.txt"), PathBuf::from("/dst/a.txt"))]
    );
}

#[test]
fn keep_both_move_undo_does_not_relocate_the_existing_file() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("dup.txt", "moved"); // source to move
    r.file("dup.txt", "existing"); // name conflict in the destination
    let mut ws = workspace(&l, &r);
    // Select the source and move it into the right (inactive) panel.
    ws.left.select_path(l.path().join("dup.txt"));
    ws.request_move();
    // Resolve the conflict as Keep Both: the moved file lands at "dup copy.txt".
    assert!(ws.resolve_pending_conflicts(crate::conflict::RelationPolicy::KeepBoth));
    ws.start_transfer(|| {});
    drain_transfers(&mut ws);

    assert_eq!(
        std::fs::read_to_string(r.path().join("dup.txt")).unwrap(),
        "existing",
        "the pre-existing destination is left intact"
    );
    assert_eq!(
        std::fs::read_to_string(r.path().join("dup copy.txt")).unwrap(),
        "moved",
        "the moved file landed under a Keep Both name"
    );
    assert!(!l.path().join("dup.txt").exists(), "source moved out");

    // A Keep Both rename is not faithfully reversible, so no undo is recorded
    // and Cmd+Z must not relocate the pre-existing file (the old bug did).
    assert!(
        ws.top_undo_action().is_none(),
        "no bogus undo recorded for an all-KeepBoth move"
    );
    let _ = ws.perform_undo(|| {});
    drain_transfers(&mut ws);
    assert_eq!(
        std::fs::read_to_string(r.path().join("dup.txt")).unwrap(),
        "existing",
        "undo left the existing file in place"
    );
}

#[test]
fn cancelling_a_pipeline_drops_its_paused_tail() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "AAA");
    let b = l.file("b.txt", "BBBB");
    let mut ws = workspace(&l, &r);
    ws.start_copy(
        vec![entry_for(&a)],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    );
    ws.start_copy(
        vec![entry_for(&b)],
        r.path().to_path_buf(),
        OverwritePolicy::KeepBoth,
        || {},
    );
    let tail_id = ws.queue_snapshot()[1].id;
    ws.queue_pause(tail_id);
    assert_eq!(ws.queued_count(), 0, "paused tail is not runnable");
    assert_eq!(ws.unfinished_queue_count(), 2);

    // Simulate the user cancelling the active transfer and the worker
    // stopping: flag it cancelled+finished, then poll.
    {
        let st = ws.active_transfer().cloned().unwrap();
        let mut s = st.lock().unwrap();
        s.cancelled = true;
        s.finished = true;
    }
    ws.poll_transfer(|| {});

    assert!(ws.active_transfer().is_none(), "cancelled transfer closed");
    assert_eq!(ws.unfinished_queue_count(), 0);
    assert!(ws.queue_snapshot().is_empty());
    assert!(
        !r.path().join("b.txt").exists(),
        "the queued copy never started"
    );
}

#[test]
fn find_duplicates_groups_identical_files_in_active_dir() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "same content");
    l.file("b.txt", "same content"); // byte-identical dup of a
    l.file("c.txt", "unique bytes"); // same length, different bytes
    l.file("d.txt", "x"); // unique size
    let ws = workspace(&l, &r);

    let groups = ws.find_duplicates();
    assert_eq!(groups.len(), 1, "only a.txt/b.txt are byte-identical");
    assert_eq!(groups[0].files.len(), 2);
    let names: Vec<String> = groups[0]
        .files
        .iter()
        .filter_map(|f| f.path.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect();
    assert!(names.contains(&"a.txt".to_string()));
    assert!(names.contains(&"b.txt".to_string()));
}

#[test]
fn find_duplicates_skips_empty_files() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("__init__.py", "");
    l.file(".gitkeep", "");
    let mut ws = workspace(&l, &r);
    if !ws.left.show_hidden() {
        let _ = ws.left.toggle_hidden();
    }

    // Empty markers are not clutter.
    assert!(ws.find_duplicates().is_empty());
}

// Listings capture (volume, file id) only on unix, so hard links are
// recognised there only.
#[cfg(unix)]
#[test]
fn find_duplicates_skips_hard_links() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let original = l.file("original.bin", "shared bytes");
    std::fs::hard_link(&original, l.path().join("link.bin")).unwrap();
    let mut ws = workspace(&l, &r);

    // One inode frees nothing when one of its names is trashed.
    assert!(ws.find_duplicates().is_empty());

    l.file("copy.bin", "shared bytes");
    ws.left.refresh();
    let groups = ws.find_duplicates();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].files.len(), 2, "{:?}", groups[0].files);
}

#[test]
fn duplicate_groups_are_confirmed_by_the_full_digest() {
    let key = |name: &str| crate::dedup::FileKey {
        path: PathBuf::from(format!("/dups/{name}")),
        identity: crate::panel::ListingIdentity::Unavailable,
        size: 4,
        // Every key shares one 64-bit prefix, as in a prefix collision.
        hash: 7,
        modified: None,
    };
    let group = crate::dedup::DupGroup {
        size: 4,
        files: vec![key("a"), key("b"), key("c"), key("d")],
    };
    let digests: std::collections::HashMap<PathBuf, crate::verified_hash::VerifiedHash> = [
        ("a", [1_u8; 32]),
        ("b", [2_u8; 32]),
        ("c", [1_u8; 32]),
        // "d" could not be hashed and must never be offered.
    ]
    .into_iter()
    .map(|(name, digest)| (PathBuf::from(format!("/dups/{name}")), digest))
    .collect();

    let confirmed = crate::dedup_scan::confirm_group(group, &digests);

    assert_eq!(confirmed.len(), 1);
    let paths: Vec<&Path> = confirmed[0]
        .files
        .iter()
        .map(|f| f.path.as_path())
        .collect();
    assert_eq!(paths, [Path::new("/dups/a"), Path::new("/dups/c")]);
}

#[test]
fn diff_targets_picks_two_selected_or_same_named() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "1");
    let b = l.file("b.txt", "2");
    r.file("a.txt", "9"); // same name on the other side
    let mut ws = workspace(&l, &r);

    // Two selected in the active panel -> that pair.
    ws.left.select_path(a.clone());
    ws.left.select_path(b.clone());
    let (x, y) = ws.diff_targets().unwrap();
    let names: Vec<String> = [&x, &y]
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect();
    assert!(names.contains(&"a.txt".to_string()) && names.contains(&"b.txt".to_string()));

    // One selected -> pair with the same-named file in the other panel.
    ws.left.clear_selection();
    ws.left.select_path(a.clone());
    let (x, y) = ws.diff_targets().unwrap();
    assert_eq!(y, a, "active file is the second target");
    assert_eq!(x, r.path().join("a.txt"), "other-panel same name is first");
}

#[test]
fn diff_uses_opposite_cursor_after_same_name_and_explicit_selection() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let active = left.file("active.txt", "left");
    let matched = left.file("matched.txt", "left");
    let opposite = right.file("cursor.txt", "right");
    let same_name = right.file("matched.txt", "right");
    let mut ws = workspace(&left, &right);
    ws.left.set_cursor(1);
    ws.right.set_cursor(1);
    assert_eq!(ws.diff_targets(), Some((opposite.clone(), active.clone())));
    assert!(ws.command_context().can_diff);

    ws.left.select_path(active.clone());
    ws.right.set_cursor(0);
    assert_eq!(ws.diff_targets(), None);
    assert!(!ws.command_context().can_diff);
    ws.right.set_cursor(1);
    assert_eq!(ws.diff_targets(), Some((opposite.clone(), active)));
    assert!(ws.command_context().can_diff);

    ws.left.clear_selection();
    ws.left.select_path(matched.clone());
    assert_eq!(ws.diff_targets(), Some((same_name, matched.clone())));
    ws.right.select_path(opposite.clone());
    assert_eq!(ws.diff_targets(), Some((opposite, matched)));
}

#[test]
fn diff_pairs_one_selected_file_per_pane_and_refuses_three() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "1");
    let b = l.file("b.txt", "2");
    let c = l.file("c.txt", "3");
    let other = r.file("other.txt", "9");
    let mut ws = workspace(&l, &r);

    // One selected file in each pane, names differ: that pair.
    ws.left.select_path(a.clone());
    ws.right.select_path(other.clone());
    assert_eq!(ws.diff_targets(), Some((other, a.clone())));
    assert!(ws.command_context().can_diff);

    // Three selected: no pair, and the command says so.
    ws.left.select_path(b);
    ws.left.select_path(c);
    assert_eq!(ws.diff_targets(), None);
    assert!(!ws.command_context().can_diff);
}

#[test]
fn select_same_named_matches_rows_the_other_filter_hides() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let shared = l.file("shared.txt", "l");
    r.file("shared.txt", "r");
    r.file("visible.txt", "r");
    let mut ws = workspace(&l, &r);
    ws.right.set_search_query("visible");

    ws.execute(Command::SelectSameNamed);

    assert!(ws.left.is_selected(&shared));
}

#[test]
fn move_within_one_folder_explains_instead_of_listing_conflicts() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "x");
    let mut ws = workspace(&l, &r);
    ws.right.navigate_to(l.path().to_path_buf());
    ws.left.set_cursor(1);
    ws.drain_ui_requests();

    ws.execute(Command::RequestMove);

    assert!(ws.pending_op.is_none());
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::Notice {
            message: "Both panes show this folder: open the destination in the other pane first"
                .to_string(),
            error: false,
        }]
    );
    // Copy still offers its conflict sheet (Keep Both duplicates).
    ws.execute(Command::RequestCopy);
    assert!(ws.pending_op.is_some());
}

#[test]
fn get_info_fills_in_a_folder_size_once_it_is_measured() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let folder = l.dir("box");
    l.file("box/a.bin", "12345");
    let mut ws = workspace(&l, &r);
    let entry = ws
        .left
        .entries()
        .iter()
        .find(|entry| entry.name == "box")
        .cloned()
        .unwrap();
    // As built while the size was still being measured.
    let card = crate::panel::make_info(&entry, None, None);
    assert_eq!(card.size, crate::panel::MEASURING);
    ws.right.preview = Some(PreviewContent::Info(Box::new(card)));

    ws.left.seed_folder_measurement(folder, 5, 1);
    ws.sync_preview();

    let Some(PreviewContent::Info(card)) = &ws.right.preview else {
        panic!("info card stays open");
    };
    assert_eq!(card.size, "5 B");
    assert_eq!(card.children, Some(1));
    assert_eq!(card.pending, None);
}

#[test]
fn select_by_relation_picks_only_here_and_differing() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("only.txt", "x"); // only in the active (left) panel
    l.file("both.txt", "AAA"); // present both sides, different size -> differing
    r.file("both.txt", "BBBBB");
    let mut ws = workspace(&l, &r);
    ws.left.refresh();
    ws.right.refresh();

    ws.execute(Command::SelectOnlyHere);
    assert_eq!(
        ws.left.selected_paths().clone(),
        [l.path().join("only.txt")].into_iter().collect()
    );

    ws.execute(Command::SelectDiffering);
    assert_eq!(
        ws.left.selected_paths().clone(),
        [l.path().join("both.txt")].into_iter().collect()
    );
}

#[test]
fn select_by_relation_respects_the_active_filter() {
    let (l, r) = (TempDir::new(), TempDir::new());
    // Both differ from the other side; only "alpha" will be visible.
    l.file("alpha.txt", "A");
    r.file("alpha.txt", "AA");
    l.file("beta.txt", "B");
    r.file("beta.txt", "BB");
    let mut ws = workspace(&l, &r);
    ws.left.refresh();
    ws.right.refresh();
    // Narrow the active view to just "alpha".
    ws.left.set_search_query("alpha");

    ws.execute(Command::SelectDiffering);
    // Only the visible differing entry is selected; the filtered-out
    // "beta.txt" is not, even though it also differs.
    assert_eq!(
        ws.left.selected_paths().clone(),
        [l.path().join("alpha.txt")].into_iter().collect()
    );
}

#[test]
fn jump_slot_navigates_active_panel_to_the_bookmarked_dir() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let project = l.dir("project");
    let mut ws = workspace(&l, &r);
    // Bookmark `project` in slot 1 (set the store directly; the execute
    // path for AssignSlot persists to the real config, so it is not used
    // in tests).
    ws.bookmarks.add("project", project.clone());
    assert!(ws.bookmarks.assign_slot(&project, 1));

    // Active panel elsewhere, then Cmd+1 jumps it to the bookmark.
    ws.left.navigate_to(l.path().to_path_buf());
    assert_eq!(ws.active_panel_ref().current_path, l.path());
    ws.execute(Command::JumpSlot(1));
    assert_eq!(ws.active_panel_ref().current_path, project);

    // An empty slot is a no-op (no panic, no navigation).
    let before = ws.active_panel_ref().current_path.clone();
    ws.execute(Command::JumpSlot(7));
    assert_eq!(ws.active_panel_ref().current_path, before);
}

#[test]
fn jump_slot_reports_a_bookmark_whose_directory_disappeared() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let missing = left.dir("removed-project");
    let mut workspace = workspace(&left, &right);
    workspace.bookmarks.add("removed", missing.clone());
    assert!(workspace.bookmarks.assign_slot(&missing, 2));
    std::fs::remove_dir(&missing).unwrap();

    let before = workspace.active_panel_ref().current_path.clone();
    workspace.execute(Command::JumpSlot(2));

    assert_eq!(workspace.active_panel_ref().current_path, before);
    assert_eq!(
        workspace.drain_ui_requests(),
        vec![UiRequest::Notice {
            message: format!("Quick jump 2 is unavailable: {}", missing.display()),
            error: true,
        }]
    );
}

#[test]
fn move_pairs_maps_source_to_dest() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "x");
    let b = l.file("b.txt", "y");
    let meta_a = std::fs::metadata(&a).unwrap();
    let meta_b = std::fs::metadata(&b).unwrap();
    let entries = vec![
        FileEntry::from_meta(a.clone(), &meta_a).unwrap(),
        FileEntry::from_meta(b.clone(), &meta_b).unwrap(),
    ];
    let pairs = move_pairs(&entries, r.path());
    // (from, to): from the entry's current path to target/name.
    assert_eq!(pairs[0], (a, r.path().join("a.txt")));
    assert_eq!(pairs[1], (b, r.path().join("b.txt")));
}

#[test]
fn move_then_undo_restores_the_source() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let f = l.file("doc.txt", "data");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(1);

    ws.execute(Command::RequestMove);
    ws.finish_space_probe();
    ws.confirm_pending_op(|| {});
    wait_transfer(&mut ws);
    assert!(!f.exists(), "move removed the source");
    assert!(r.path().join("doc.txt").exists());
    assert!(ws.can_undo(), "a clean move is undoable");

    let _ = ws.perform_undo(|| {});
    wait_transfer(&mut ws);
    assert!(f.exists(), "undo restored the source");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "data");
    assert!(
        !r.path().join("doc.txt").exists(),
        "undo emptied the target"
    );

    // Redo re-applies the move.
    assert!(ws.can_redo(), "the undone move is redoable");
    let _ = ws.perform_redo(|| {});
    wait_transfer(&mut ws);
    assert!(!f.exists(), "redo re-moved the source away");
    assert!(
        r.path().join("doc.txt").exists(),
        "redo restored the target"
    );
}

#[test]
fn partially_failed_move_keeps_a_truthful_undo_for_completed_placements() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.path().join("moved.txt");
    let destination = right.file("moved.txt", "completed move");
    let mut ws = workspace(&left, &right);
    let operation = crate::operation::OperationId("partial-move-history".to_string());
    let progress = ws.launch_test_transfer(
        test_transfer_spec(&operation.0, right.path()),
        transfer_queue::HistoryIntent::Record(crate::undo::Action::Move { pairs: Vec::new() }),
    );
    {
        let mut progress = crate::lock_util::recover(&progress);
        progress.finished = true;
        progress.errors.push("second item failed".to_string());
        progress
            .placements
            .push((source.clone(), destination.clone()));
    }

    assert!(ws.poll_transfer(|| {}).terminal.is_none());
    ws.dismiss_transfer(|| {});
    assert!(ws.can_undo(), "the completed subset must remain undoable");

    let _ = ws.perform_undo(|| {});
    wait_transfer(&mut ws);
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "completed move");
    assert!(!destination.exists());
}

#[test]
fn batch_rename_is_undoable_and_redoable() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "1");
    l.file("b.txt", "2");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(l.path().join("a.txt"));
    ws.left.select_path(l.path().join("b.txt"));

    let rule = crate::rename::RenameRule {
        prefix: "x_".into(),
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 2);
    assert!(l.path().join("x_a.txt").is_file());
    assert!(ws.can_undo());

    let _ = ws.perform_undo(|| {});
    assert!(l.path().join("a.txt").is_file(), "undo restored names");
    assert!(!l.path().join("x_a.txt").exists());

    let _ = ws.perform_redo(|| {});
    assert!(l.path().join("x_a.txt").is_file(), "redo re-applied names");
    assert!(!l.path().join("a.txt").exists());
}

#[test]
fn pending_transfer_overflow_logic() {
    let mk = |kind: TransferKind, method: CopyMethod, need: u64, free: Option<u64>, same: bool| {
        PendingTransfer {
            kind,
            entries: vec![],
            expectations: vec![],
            target: PathBuf::from("/t"),
            conflicts: vec![],
            policy: OverwritePolicy::Ask,
            method,
            durability: crate::operation::DurabilityProfile::Fast,
            version_retention: crate::operation::VersionRetentionPolicy::default(),
            name_policy: crate::filesystem_policy::NamePolicy::default(),
            symlink_policy: crate::filesystem_policy::SymlinkPolicy::default(),
            filesystem: filesystem_preflight(&[], Path::new("/"), Default::default()),
            flat: scan::pending_flat_list(),
            space: TransferSpaceState::Ready {
                generation: 1,
                need_bytes: need,
                free: free.map_or_else(
                    || {
                        crate::ports::SpaceProbeOutcome::Unknown(
                            crate::ports::NativeFailure::unsupported("probe unavailable"),
                        )
                    },
                    |bytes| crate::ports::SpaceProbeOutcome::Known {
                        bytes,
                        precision: crate::ports::SpacePrecision::Exact,
                    },
                ),
                relation: if same {
                    crate::ports::VolumeRelation::Same
                } else {
                    crate::ports::VolumeRelation::Different
                },
            },
            start_when_ready: false,
            choose_kind: false,
            consumes_staged_move: false,
            remember_symlink_policy: true,
        }
    };
    use CopyMethod::{Buffered, Native};
    // Cross-volume copy needing more than free overflows.
    assert!(mk(TransferKind::Copy, Native, 100, Some(50), false).overflows());
    // Cross-volume copy that fits does not.
    assert!(!mk(TransferKind::Copy, Native, 40, Some(50), false).overflows());
    // Same-volume move never overflows (instant rename).
    assert!(!mk(TransferKind::Move, Native, 100, Some(50), true).overflows());
    // Cross-volume move behaves like copy.
    assert!(mk(TransferKind::Move, Native, 100, Some(50), false).overflows());
    // Unknown free space is non-blocking but explicitly indeterminate.
    assert!(!mk(TransferKind::Copy, Native, 100, None, false).overflows());
    assert_eq!(
        mk(TransferKind::Copy, Native, 100, None, false).space_verdict(),
        crate::fs_util::SpaceVerdict::Indeterminate
    );

    // Native copy budgets its full logical size because clonefile may fall
    // back to a byte copy.
    let clone = mk(TransferKind::Copy, Native, 1_000, Some(10), true);
    assert!(clone.overflows());
    assert!(!clone.needs_no_space());
    // A same-volume BUFFERED copy writes every byte, so it can overflow.
    assert!(mk(TransferKind::Copy, Buffered, 1_000, Some(10), true).overflows());
    assert!(!mk(TransferKind::Copy, Buffered, 1_000, Some(10), true).needs_no_space());
    // A normal same-volume move can rename without allocating data.
    assert!(mk(TransferKind::Move, Native, 1_000, Some(10), true).needs_no_space());
    let mut followed_move = mk(TransferKind::Move, Native, 1_000, Some(10), true);
    followed_move.symlink_policy = crate::filesystem_policy::SymlinkPolicy::Follow;
    assert!(!followed_move.needs_no_space());
    assert!(matches!(
        followed_move.space_verdict(),
        crate::fs_util::SpaceVerdict::WontFit { .. }
    ));
    assert_eq!(
        mk(TransferKind::Move, Native, 1_000, None, true).space_verdict(),
        crate::fs_util::SpaceVerdict::Indeterminate
    );
    let mut same_volume_move = mk(TransferKind::Move, Native, 1_000, None, true);
    same_volume_move.start_when_ready = true;
    assert!(should_auto_start_after_preflight(&same_volume_move));

    let mut unknown_copy = mk(TransferKind::Copy, Native, 1_000, None, false);
    unknown_copy.start_when_ready = true;
    assert!(!should_auto_start_after_preflight(&unknown_copy));
}

#[test]
fn conflict_resolution_recomputes_the_space_budget() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let conflict = l.file("conflict.txt", &"x".repeat(100));
    let fresh = l.file("fresh.txt", &"y".repeat(10));
    r.file("conflict.txt", "existing");
    let mut ws = workspace(&l, &r);
    ws.left.extend_selection([conflict, fresh.clone()]);
    ws.request_copy();

    let Some(PendingOp::Transfer(tr)) = &mut ws.pending_op else {
        panic!("copy should be pending");
    };
    tr.method = CopyMethod::Buffered;
    tr.space = TransferSpaceState::Ready {
        generation: 1,
        need_bytes: 110,
        free: crate::ports::SpaceProbeOutcome::Known {
            bytes: 10,
            precision: crate::ports::SpacePrecision::Exact,
        },
        relation: crate::ports::VolumeRelation::Different,
    };
    assert_eq!(tr.need_bytes(), Some(110));
    assert!(tr.overflows());

    assert!(ws.resolve_pending_conflicts(crate::conflict::RelationPolicy::SkipAll));
    let Some(PendingOp::Transfer(tr)) = &ws.pending_op else {
        panic!("non-conflicting copy should remain pending");
    };
    assert_eq!(tr.entries.len(), 1);
    assert_eq!(tr.entries[0].path, fresh);
    assert!(matches!(tr.space, TransferSpaceState::Pending { .. }));
    assert!(tr.conflicts.is_empty());
}

#[test]
fn transfer_confirmation_waits_for_one_complete_background_resource_snapshot() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let directory = left.dir("folder");
    left.file("folder/nested.bin", "1234567");
    let file = left.file("plain.bin", "12345");
    let mut workspace = workspace(&left, &right);
    workspace
        .left
        .extend_selection([directory.clone(), file.clone()]);
    workspace.request_copy();

    let generation = match &workspace.pending_op {
        Some(PendingOp::Transfer(transfer)) => {
            assert!(!transfer.space_ready());
            assert!(transfer.expectations.is_empty());
            match transfer.space {
                TransferSpaceState::Pending { generation } => generation,
                TransferSpaceState::Ready { .. } | TransferSpaceState::Failed { .. } => {
                    unreachable!()
                }
            }
        }
        _ => panic!("copy should be pending"),
    };
    assert!(!workspace.confirm_pending_op(|| {}));
    assert!(matches!(workspace.pending_op, Some(PendingOp::Transfer(_))));

    workspace.finish_space_probe();
    let Some(PendingOp::Transfer(transfer)) = &workspace.pending_op else {
        panic!("copy should remain pending after preflight");
    };
    assert!(transfer.space_ready());
    assert_eq!(transfer.need_bytes(), Some(12));
    assert_eq!(transfer.expectations.len(), transfer.entries.len());
    assert!(matches!(
        transfer.space,
        TransferSpaceState::Ready {
            generation: ready_generation,
            ..
        } if ready_generation == generation
    ));
}

#[test]
fn replacement_before_worker_scan_fails_stale_without_starting_transfer_backend() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("source.txt", "original");
    let replacement = left.file("replacement.txt", "replacement");
    let mut workspace = workspace(&left, &right);
    workspace.left.extend_selection([source.clone()]);
    let hook_source = source.clone();
    workspace.set_space_probe_before_scan(Arc::new(move || {
        std::fs::rename(&replacement, &hook_source).unwrap();
    }));

    workspace.request_copy();
    workspace.finish_space_probe();

    let Some(PendingOp::Transfer(transfer)) = &workspace.pending_op else {
        panic!("stale transfer should remain pending for review");
    };
    assert!(matches!(
        &transfer.space,
        TransferSpaceState::Failed { failure, .. }
            if failure.kind == crate::ports::NativeFailureKind::Stale
    ));
    assert!(transfer.expectations.is_empty());
    assert!(!workspace.confirm_pending_op(|| {}));
    assert!(workspace.active_transfer_view().is_none());
    assert!(!right.path().join("source.txt").exists());
    assert_eq!(std::fs::read_to_string(source).unwrap(), "replacement");
}

#[test]
fn changing_transfer_destination_rebinds_conflicts_and_preflight() {
    let (left, right, destination) = (TempDir::new(), TempDir::new(), TempDir::new());
    let source = left.file("picked.txt", "payload");
    right.file("picked.txt", "existing");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(source.clone());
    ws.request_copy();
    ws.finish_space_probe();
    let Some(PendingOp::Transfer(before)) = &ws.pending_op else {
        panic!("expected staged copy");
    };
    assert_eq!(before.conflicts, ["picked.txt"]);
    let TransferSpaceState::Ready {
        generation: previous,
        ..
    } = before.space
    else {
        panic!("expected initial preflight");
    };

    assert_eq!(
        ws.set_pending_transfer_destination(destination.path().into(), || {}),
        Ok(true)
    );
    let Some(PendingOp::Transfer(after)) = &ws.pending_op else {
        panic!("the copy must remain staged");
    };
    assert_eq!(after.target, destination.path());
    assert_eq!(after.entries[0].path, source);
    assert!(after.conflicts.is_empty());
    assert!(!after.start_when_ready);
    assert!(
        matches!(after.space, TransferSpaceState::Pending { generation } if generation != previous)
    );
    assert!(!destination.path().join("picked.txt").exists());
}

#[cfg(unix)]
#[test]
fn changing_symlink_policy_restarts_the_bound_size_snapshot() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("target/value.bin", "1234567");
    let link = left.path().join("linked");
    std::os::unix::fs::symlink("target", &link).unwrap();
    let mut workspace = Workspace::with_ports(
        left.path().to_path_buf(),
        right.path().to_path_buf(),
        Arc::new(TestTrashPort),
        Arc::new(FixedFreeSpacePort {
            outcome: crate::ports::SpaceProbeOutcome::Known {
                bytes: u64::MAX,
                precision: crate::ports::SpacePrecision::Exact,
            },
            relation: crate::ports::VolumeRelation::Different,
        }),
    );
    workspace.left.refresh();
    workspace.right.refresh();
    workspace.left.select_path(link);
    workspace.request_copy();
    workspace.finish_space_probe();

    let previous_generation = match &workspace.pending_op {
        Some(PendingOp::Transfer(PendingTransfer {
            space: TransferSpaceState::Ready { generation, .. },
            ..
        })) => *generation,
        _ => panic!("initial preflight should be ready"),
    };
    assert!(
        workspace
            .set_pending_symlink_policy(crate::filesystem_policy::SymlinkPolicy::Follow, || {},)
    );
    assert!(matches!(
        &workspace.pending_op,
        Some(PendingOp::Transfer(PendingTransfer {
            space: TransferSpaceState::Pending { generation },
            ..
        })) if *generation != previous_generation
    ));

    workspace.finish_space_probe();
    let Some(PendingOp::Transfer(transfer)) = &workspace.pending_op else {
        panic!("updated preflight should remain pending confirmation");
    };
    assert_eq!(transfer.need_bytes(), Some(7));
}

#[test]
fn stale_space_report_cannot_bind_to_a_newer_pending_plan() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("value.txt", "123");
    let mut workspace = workspace(&left, &right);
    workspace.left.set_cursor(1);
    workspace.request_copy();
    let (generation, target) = match &workspace.pending_op {
        Some(PendingOp::Transfer(transfer)) => match transfer.space {
            TransferSpaceState::Pending { generation } => (generation, transfer.target.clone()),
            TransferSpaceState::Ready { .. } | TransferSpaceState::Failed { .. } => {
                unreachable!()
            }
        },
        _ => panic!("copy should be pending"),
    };

    workspace.apply_space_probe(
        space_probe::SpaceProbeReport {
            generation: generation.saturating_add(1),
            target,
            need_bytes: Ok(0),
            expectations: Ok(Vec::new()),
            free: crate::ports::SpaceProbeOutcome::Known {
                bytes: u64::MAX,
                precision: crate::ports::SpacePrecision::Exact,
            },
            relation: crate::ports::VolumeRelation::Same,
        },
        || {},
    );

    assert!(matches!(
        &workspace.pending_op,
        Some(PendingOp::Transfer(PendingTransfer {
            space: TransferSpaceState::Pending {
                generation: retained
            },
            ..
        })) if *retained == generation
    ));
    workspace.finish_space_probe();
}

#[test]
fn unknown_free_space_is_ready_but_never_fits() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("value.txt", "123");
    let mut workspace = Workspace::with_ports(
        left.path().to_path_buf(),
        right.path().to_path_buf(),
        Arc::new(TestTrashPort),
        Arc::new(FixedFreeSpacePort {
            outcome: crate::ports::SpaceProbeOutcome::Unknown(
                crate::ports::NativeFailure::unsupported("probe unavailable"),
            ),
            relation: crate::ports::VolumeRelation::Different,
        }),
    );
    workspace.left.refresh();
    workspace.right.refresh();
    workspace.left.set_cursor(1);
    workspace.request_copy();
    workspace.finish_space_probe();

    let Some(PendingOp::Transfer(transfer)) = &workspace.pending_op else {
        panic!("copy should be pending");
    };
    assert!(transfer.space_ready());
    assert_eq!(
        transfer.space_verdict(),
        crate::fs_util::SpaceVerdict::Indeterminate
    );
    assert!(!transfer.overflows());
}

#[test]
fn conflict_free_drag_does_not_auto_start_with_unknown_space() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let file = left.file("value.txt", "123");
    let mut workspace = Workspace::with_ports(
        left.path().to_path_buf(),
        right.path().to_path_buf(),
        Arc::new(TestTrashPort),
        Arc::new(FixedFreeSpacePort {
            outcome: crate::ports::SpaceProbeOutcome::Unknown(
                crate::ports::NativeFailure::unsupported("probe unavailable"),
            ),
            relation: crate::ports::VolumeRelation::Different,
        }),
    );
    workspace.left.refresh();
    workspace.right.refresh();
    workspace.left.drag.set(vec![file]);
    workspace
        .right
        .drag
        .set_drop_target(right.path().to_path_buf());

    workspace.drop_dragged(|| {});
    workspace.finish_space_probe();

    assert!(workspace.active_transfer().is_none());
    let Some(PendingOp::Transfer(transfer)) = &workspace.pending_op else {
        panic!("indeterminate drag should remain pending");
    };
    assert_eq!(
        transfer.space_verdict(),
        crate::fs_util::SpaceVerdict::Indeterminate
    );
}

#[test]
fn rename_keep_extension_admits_only_cursor_files_with_a_suffix() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let file = left.file("archive.tar.GZ", "data");
    let no_extension = left.file("README", "data");
    let folder = left.dir("folder.txt");
    let mut ws = workspace(&left, &right);
    let command = Command::BeginRenameKeepExtension;
    for (path, enabled) in [(&no_extension, false), (&folder, false), (&file, true)] {
        let row = ws
            .left
            .filtered_entries()
            .iter()
            .position(|entry| &entry.path == path)
            .unwrap();
        ws.left.set_cursor(row + 1);
        assert_eq!(
            crate::command::availability(command, &ws.command_context()).enabled,
            enabled
        );
        ws.execute(command);
    }
    assert_eq!(
        ws.pending_ui_requests(),
        vec![UiRequest::RenameKeepExtension(file)]
    );
}

#[test]
fn begin_rename_targets_the_cursor_entry() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let f = l.file("a.txt", "x");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(1);

    ws.execute(Command::BeginRename);
    assert_eq!(ws.pending_ui_requests(), vec![UiRequest::Rename(f)]);
}

#[test]
fn commit_rename_moves_the_file_and_follows_cursor() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let f = l.file("old.txt", "data");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(1);

    ws.commit_rename(&f, "new.txt").unwrap();

    assert!(!f.exists());
    let renamed = l.path().join("new.txt");
    assert_eq!(std::fs::read_to_string(&renamed).unwrap(), "data");
    // Cursor follows the renamed file by path.
    assert_eq!(
        ws.left.filtered_get(ws.left.cursor() - 1).unwrap().name,
        "new.txt"
    );
}

#[test]
fn commit_rename_is_undoable_and_redoable() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let old = l.file("old.txt", "data");
    let new = l.path().join("new.txt");
    let mut ws = workspace(&l, &r);

    ws.commit_rename(&old, "new.txt").unwrap();
    assert!(ws.can_undo());
    ws.perform_undo(|| {}).unwrap();
    assert!(old.is_file());
    assert!(!new.exists());

    ws.perform_redo(|| {}).unwrap();
    assert!(new.is_file());
    assert!(!old.exists());
}

#[test]
fn commit_rename_does_not_follow_the_active_panel() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let left = l.file("left.txt", "left");
    r.file("right.txt", "right");
    let mut ws = workspace(&l, &r);
    ws.active = ActivePanel::Right;

    ws.commit_rename(&left, "renamed.txt").unwrap();

    assert!(l.path().join("renamed.txt").is_file());
    assert!(r.path().join("right.txt").is_file());
    assert!(!r.path().join("renamed.txt").exists());
}

#[test]
fn commit_rename_rejects_a_collision_without_touching_disk() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let f = l.file("a.txt", "A");
    l.file("b.txt", "B");
    let mut ws = workspace(&l, &r);

    let err = ws.commit_rename(&f, "b.txt");
    assert!(err.is_err());
    assert!(f.exists(), "source untouched on collision");
    assert_eq!(
        std::fs::read_to_string(l.path().join("b.txt")).unwrap(),
        "B"
    );
}

#[test]
fn commit_rename_refuses_to_clobber_a_file_only_on_disk() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "1");
    let mut ws = workspace(&l, &r);
    // Create the destination on disk AFTER the panel was loaded, so it is
    // not in the in-memory sibling list, exercising the disk probe.
    l.file("b.txt", "2");
    let err = ws.commit_rename(&a, "b.txt");
    assert!(err.is_err(), "must refuse to overwrite an existing file");
    assert_eq!(
        std::fs::read_to_string(l.path().join("b.txt")).unwrap(),
        "2"
    );
    assert!(a.exists(), "source untouched on refusal");
}

#[test]
fn commit_rename_rejects_nul_before_touching_disk_or_history() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let original = left.file("original.txt", "content");
    let mut workspace = workspace(&left, &right);

    let error = workspace
        .commit_rename(&original, "bad\0name.txt")
        .unwrap_err();

    assert_eq!(error, "Name cannot contain NUL");
    assert!(original.is_file());
    assert!(!workspace.can_undo());
}

#[test]
fn commit_rename_uses_the_same_trimmed_basename_as_live_validation() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let original = left.file("original.txt", "content");
    let mut workspace = workspace(&left, &right);

    workspace
        .commit_rename(&original, "  renamed.txt  ")
        .unwrap();

    assert!(left.path().join("renamed.txt").is_file());
    assert!(!left.path().join("  renamed.txt  ").exists());
}

#[test]
fn commit_rename_reports_a_whitespace_only_edit_instead_of_succeeding_silently() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let original = left.file("notes.txt", "content");
    let mut workspace = workspace(&left, &right);

    let error = workspace
        .commit_rename(&original, " notes.txt")
        .unwrap_err();

    assert!(error.contains("unchanged"), "{error}");
    assert!(original.is_file());
    assert!(!workspace.can_undo());
}

#[test]
fn apply_rename_order_refuses_to_clobber_unrelated_target() {
    let tmp = TempDir::new();
    tmp.file("a.txt", "1");
    tmp.file("b.txt", "2"); // not part of the batch
    let map = vec![("a.txt".to_string(), "b.txt".to_string())];
    let existing = fileops::dir_names(tmp.path());
    let r = fileops::apply_rename_order(tmp.path(), &map, &existing);
    assert!(r.is_err(), "renaming onto an untouched sibling is refused");
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("a.txt")).unwrap(),
        "1"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("b.txt")).unwrap(),
        "2"
    );
}

#[test]
fn batch_rename_undo_surfaces_a_failed_rename() {
    // A rename whose target clobbers an unrelated sibling is refused by
    // apply_rename_order; the undo/redo path (execute_action) must surface
    // that error instead of swallowing it via `let _ =` (audit #20).
    let (l, r) = (TempDir::new(), TempDir::new());
    let dir = l.path().to_path_buf();
    l.file("a.txt", "1");
    l.file("b.txt", "2"); // unrelated existing target the rename would clobber
    let mut ws = workspace(&l, &r);
    let action = crate::undo::Action::BatchRename {
        dir: dir.clone(),
        pairs: vec![("a.txt".to_string(), "b.txt".to_string())],
        folding: crate::rename_order::NameFolding::CaseFolded,
    };
    ws.record_history_for_test(crate::undo::invert(&action).unwrap());
    let plan = ws.begin_history_replay_for_test(crate::undo::ReplayDirection::Undo);
    assert_eq!(plan.action, action);
    let result = ws.execute_action(plan.action, plan.reservation, || {});
    assert!(
        result.is_err(),
        "a clobbering rename during undo must surface an error, not be swallowed"
    );
    // The refusal leaves both files untouched.
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "1");
    assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "2");
}

#[test]
fn failed_batch_rename_rollback_enters_safe_state_without_advancing_history() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut names = ["a", "b"]
        .into_iter()
        .map(str::to_string)
        .collect::<std::collections::HashSet<_>>();
    let map = vec![
        ("a".to_string(), "x".to_string()),
        ("b".to_string(), "y".to_string()),
    ];
    let existing = names.clone();
    let error = fileops::apply_rename_order_using(left.path(), &map, &existing, |from, to| {
        if (from, to) == ("b", "y") {
            return Err("forward failure");
        }
        if (from, to) == ("x", "a") {
            return Err("rollback failure");
        }
        assert!(names.remove(from));
        names.insert(to.to_string());
        Ok(())
    })
    .unwrap_err();
    assert!(error.integrity_uncertain);
    assert_eq!(
        names,
        ["x", "b"]
            .into_iter()
            .map(str::to_string)
            .collect::<std::collections::HashSet<_>>()
    );

    let mut workspace = workspace(&left, &right);
    workspace.record_history_for_test(crate::undo::Action::BatchRename {
        dir: left.path().to_path_buf(),
        pairs: map,
        folding: crate::rename_order::NameFolding::CaseFolded,
    });
    let replay = workspace.begin_history_replay_for_test(crate::undo::ReplayDirection::Undo);
    fileops::latch_rename_execution_error(&mut workspace, &error);
    workspace.undo.abort_immediate(replay.reservation).unwrap();

    assert!(workspace.can_undo());
    assert!(!workspace.can_redo());
    assert!(workspace.safe_state.is_some());
    assert!(workspace.mutations_blocked());
}

#[test]
fn blocked_undo_keeps_the_history_pointer_unchanged() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let original = l.path().join("old.txt");
    let renamed = l.file("new.txt", "completed rename");
    std::fs::write(&original, "foreign replacement").unwrap();
    let mut ws = workspace(&l, &r);
    ws.record_history_for_test(crate::undo::Action::Rename {
        from: original,
        to: renamed,
    });

    let error = ws.perform_undo(|| {}).unwrap_err();
    assert!(error.contains("occupied"), "{error}");
    assert!(ws.can_undo());
    assert!(!ws.can_redo());
}

#[test]
fn async_history_transition_commits_only_for_a_clean_worker() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    ws.record_history_for_test(crate::undo::Action::Rename {
        from: l.path().join("a.txt"),
        to: l.path().join("b.txt"),
    });
    let undo = ws.begin_history_replay_for_test(crate::undo::ReplayDirection::Undo);
    let clean = ws.launch_test_transfer(
        test_transfer_spec("clean-undo", r.path()),
        transfer_queue::HistoryIntent::replay(undo.reservation),
    );
    crate::lock_util::recover(&clean).finished = true;

    ws.poll_transfer(|| {});
    assert!(!ws.can_undo());
    assert!(ws.can_redo());

    let replay_folder = l.path().join("gathered");
    std::fs::create_dir(&replay_folder).unwrap();
    let redo = ws.begin_history_replay_for_test(crate::undo::ReplayDirection::Redo);
    let failed = ws.launch_test_transfer(
        test_transfer_spec("failed-redo", r.path()),
        transfer_queue::HistoryIntent::replay(redo.reservation),
    );
    {
        let mut progress = crate::lock_util::recover(&failed);
        progress.finished = true;
        progress.errors.push("worker failed".to_string());
    }
    ws.poll_transfer(|| {});
    ws.dismiss_transfer(|| {});
    assert!(!ws.can_undo(), "failed redo was not committed");
    assert!(ws.can_redo());
    assert!(
        replay_folder.exists(),
        "history settlement must not remove a folder by path without executor ownership proof"
    );
}

#[test]
fn partial_async_replay_enters_recovery_state_without_advancing_or_unlocking_history() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let operation_id = crate::operation::OperationId("partial-history-replay".to_string());
    let source = left.path().join("source.txt");
    let landing = right.path().join("source.txt");
    let mut workspace = workspace(&left, &right);

    interrupt_history_replay(
        &mut workspace,
        &operation_id,
        right.path(),
        vec![(source, landing)],
    );

    assert!(workspace.can_undo());
    assert!(!workspace.can_redo());
    assert!(workspace.mutations_blocked());
    let safe_state = workspace
        .safe_state
        .as_ref()
        .expect("partial replay must require recovery");
    assert_eq!(safe_state.operation_id, operation_id);
    assert!(safe_state.reason.contains("resume or roll back"));

    workspace.acknowledge_safe_state();
    assert!(
        workspace.mutations_blocked(),
        "review acknowledgement must not discard an interrupted replay"
    );
}

#[test]
fn cancelling_a_waiting_replay_aborts_only_its_bound_reservation() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut workspace = workspace(&left, &right);
    workspace.record_history_for_test(crate::undo::Action::Rename {
        from: left.path().join("old.txt"),
        to: left.path().join("new.txt"),
    });
    let replay = workspace.begin_history_replay_for_test(crate::undo::ReplayDirection::Undo);
    workspace
        .enqueue_bound_replay(
            test_transfer_spec("waiting-history-replay", right.path()),
            transfer_queue::HistoryIntent::replay(replay.reservation),
        )
        .unwrap();
    let job_id = workspace.queue_snapshot()[0].id;
    workspace.queue_pause(job_id);

    workspace.queue_cancel(job_id);

    assert!(workspace.can_undo());
    assert!(!workspace.can_redo());
    assert!(!workspace.mutations_blocked());
    assert!(workspace.queue_snapshot().is_empty());
}

#[test]
fn matching_paused_replay_can_resume_while_ordinary_mutations_remain_blocked() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut workspace = workspace(&left, &right);
    workspace.record_history_for_test(crate::undo::Action::Rename {
        from: left.path().join("old.txt"),
        to: left.path().join("new.txt"),
    });
    let replay = workspace.begin_history_replay_for_test(crate::undo::ReplayDirection::Undo);
    workspace
        .enqueue_bound_replay(
            test_transfer_spec("paused-history-replay", right.path()),
            transfer_queue::HistoryIntent::replay(replay.reservation),
        )
        .unwrap();
    let job_id = workspace.queue_snapshot()[0].id;
    workspace.queue_pause(job_id);

    workspace.queue_resume(job_id, || {}).unwrap();

    assert_eq!(
        workspace
            .active_transfer_view()
            .map(|view| view.operation_id),
        Some(crate::operation::OperationId(
            "paused-history-replay".to_string()
        ))
    );
}

#[test]
fn journal_resume_keeps_the_original_replay_reservation_until_clean_completion() {
    let journal = TempDir::new();
    let _journal = crate::operation_journal::use_test_journal(journal.path().join("journal.json"));
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("resume.txt", "payload");
    let destination = right.path().join("resume.txt");
    let entry =
        FileEntry::from_meta(source.clone(), &std::fs::symlink_metadata(&source).unwrap()).unwrap();
    let operation_id = crate::operation::OperationId("history-resume".to_string());
    let mut spec = test_transfer_spec(&operation_id.0, right.path());
    spec.entries = vec![entry.clone()];
    spec.expectations = transfer::capture_expectations(std::slice::from_ref(&entry), right.path());
    crate::operation_journal::begin(&spec).unwrap();
    crate::operation_journal::finish(
        &operation_id,
        crate::operation_journal::OperationStatus::Stopped,
    )
    .unwrap();
    let mut workspace = workspace(&left, &right);
    interrupt_history_replay(
        &mut workspace,
        &operation_id,
        right.path(),
        vec![(source.clone(), destination.clone())],
    );

    assert_eq!(workspace.resume_recovery(&operation_id, || {}), Ok(1));
    let progress = workspace
        .active_transfer_view()
        .expect("recovery replay should start")
        .progress;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !crate::lock_util::recover(&progress).finished {
        assert!(
            std::time::Instant::now() < deadline,
            "recovery replay did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    workspace.poll_transfer(|| {});

    assert!(!workspace.can_undo());
    assert!(workspace.can_redo());
    assert!(!workspace.mutations_blocked());
    assert!(!source.exists());
    assert!(destination.exists());
}

#[test]
fn background_recovery_preparation_blocks_mutations_and_releases_on_error() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut workspace = workspace(&left, &right);
    let operation_id = crate::operation::OperationId("background-resume".to_string());

    workspace.begin_resume_recovery(&operation_id).unwrap();
    assert!(workspace.mutations_blocked());
    assert!(!workspace.can_request_delete());
    assert_eq!(
        workspace.mutation_block_reason("copying files").as_deref(),
        Some("Wait for recovery preparation before copying files")
    );
    assert!(
        workspace
            .rollback_recovery(&operation_id)
            .unwrap_err()
            .contains("already being prepared")
    );

    let error = workspace
        .finish_resume_recovery(&operation_id, Err("reconcile failed".to_string()), || {})
        .unwrap_err();
    assert_eq!(error, "reconcile failed");
    assert!(!workspace.mutations_blocked());

    workspace.begin_rollback_recovery(&operation_id).unwrap();
    assert!(workspace.mutations_blocked());
    let error = workspace
        .finish_rollback_recovery(&operation_id, Err("rollback failed".to_string()))
        .unwrap_err();
    assert_eq!(error, "rollback failed");
    assert!(!workspace.mutations_blocked());
}

#[test]
fn journal_rollback_aborts_interrupted_replay_without_advancing_the_cursor() {
    let journal = TempDir::new();
    let _journal = crate::operation_journal::use_test_journal(journal.path().join("journal.json"));
    let (left, right) = (TempDir::new(), TempDir::new());
    let source = left.file("rollback.txt", "payload");
    let destination = right.path().join("rollback.txt");
    let entry =
        FileEntry::from_meta(source.clone(), &std::fs::symlink_metadata(&source).unwrap()).unwrap();
    let operation_id = crate::operation::OperationId("history-rollback".to_string());
    let mut spec = test_transfer_spec(&operation_id.0, right.path());
    spec.entries = vec![entry.clone()];
    spec.expectations = transfer::capture_expectations(std::slice::from_ref(&entry), right.path());
    crate::operation_journal::begin(&spec).unwrap();
    let key = crate::operation_journal::operation(&operation_id)
        .unwrap()
        .steps[0]
        .key
        .clone();
    crate::operation_journal::mark_running(
        &operation_id,
        &key,
        &right.path().join(".rollback-staging"),
        &destination,
        crate::path_identity::PathIdentity::missing(&destination),
    )
    .unwrap();
    crate::fs_at::rename_noreplace(&source, &destination).unwrap();
    crate::operation_journal::mark_completed(
        &operation_id,
        &key,
        &destination,
        crate::transfer_tuning::FastPath::Rename,
    )
    .unwrap();
    crate::operation_journal::finish(
        &operation_id,
        crate::operation_journal::OperationStatus::Failed,
    )
    .unwrap();
    let mut workspace = workspace(&left, &right);
    interrupt_history_replay(
        &mut workspace,
        &operation_id,
        right.path(),
        vec![(source.clone(), destination.clone())],
    );

    let plan = workspace.rollback_recovery(&operation_id).unwrap();

    assert!(plan.remaining.is_empty());
    assert!(workspace.can_undo());
    assert!(!workspace.can_redo());
    assert!(!workspace.mutations_blocked());
    assert!(source.exists());
    assert!(!destination.exists());
}

#[test]
fn filesystem_mutation_is_blocked_before_disk_while_async_replay_is_reserved() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let original = left.file("untouched.txt", "content");
    let renamed = left.path().join("changed.txt");
    let mut workspace = workspace(&left, &right);
    workspace.record_history_for_test(crate::undo::Action::Rename {
        from: left.path().join("old.txt"),
        to: left.path().join("new.txt"),
    });
    let replay = workspace.begin_history_replay_for_test(crate::undo::ReplayDirection::Undo);
    let _active = workspace.launch_test_transfer(
        test_transfer_spec("pending-history-replay", right.path()),
        transfer_queue::HistoryIntent::replay(replay.reservation),
    );

    let error = workspace
        .commit_rename(&original, "changed.txt")
        .expect_err("rename must be rejected before touching disk");

    assert!(error.contains("history replay"), "{error}");
    assert_eq!(std::fs::read_to_string(&original).unwrap(), "content");
    assert!(!renamed.exists());
    assert!(workspace.can_undo());
    assert!(!workspace.can_redo());
}

#[test]
fn foreign_async_replay_completion_enters_safe_state_without_advancing_history() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut workspace = workspace(&left, &right);
    workspace.record_history_for_test(crate::undo::Action::Rename {
        from: left.path().join("old.txt"),
        to: left.path().join("new.txt"),
    });
    let _current = workspace.begin_history_replay_for_test(crate::undo::ReplayDirection::Undo);

    let mut foreign = crate::undo::UndoCenter::default();
    foreign
        .record(crate::undo::Action::Rename {
            from: right.path().join("foreign-old.txt"),
            to: right.path().join("foreign-new.txt"),
        })
        .unwrap();
    let foreign_replay = foreign
        .begin(crate::undo::ReplayDirection::Undo)
        .unwrap()
        .unwrap();
    let active = workspace.launch_unbound_test_transfer(
        test_transfer_spec("foreign-history-outcome", right.path()),
        transfer_queue::HistoryIntent::replay(foreign_replay.reservation),
    );
    crate::lock_util::recover(&active).finished = true;

    workspace.poll_transfer(|| {});

    let safe_state = workspace
        .safe_state
        .as_ref()
        .expect("foreign settlement must fail closed");
    assert!(safe_state.reason.contains("reservation does not match"));
    assert!(workspace.can_undo());
    assert!(!workspace.can_redo());
    assert!(workspace.mutations_blocked());
}

#[test]
fn redo_invalidation_names_the_later_action() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    ws.record_history_for_test(crate::undo::Action::Rename {
        from: l.path().join("old.txt"),
        to: l.path().join("new.txt"),
    });
    let undo = ws.begin_history_replay_for_test(crate::undo::ReplayDirection::Undo);
    ws.commit_history_replay_for_test(undo.reservation);
    ws.record_history_for_test(crate::undo::Action::Move {
        pairs: vec![(l.path().join("a.txt"), r.path().join("a.txt"))],
    });

    let reason = ws.redo_unavailable_reason().unwrap();
    assert!(reason.contains("Moved (1 item)"), "{reason}");
    assert!(reason.contains("1 undone action"), "{reason}");
    assert_eq!(ws.perform_redo(|| {}).unwrap_err(), reason);
}

#[test]
fn move_replay_refuses_all_sources_before_starting_a_partial_undo() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let existing = l.file("existing.txt", "data");
    let missing = l.path().join("missing.txt");
    let mut ws = workspace(&l, &r);
    let action = crate::undo::Action::Move {
        pairs: vec![
            (existing.clone(), r.path().join("existing.txt")),
            (missing, r.path().join("missing.txt")),
        ],
    };

    ws.record_history_for_test(crate::undo::invert(&action).unwrap());
    let plan = ws.begin_history_replay_for_test(crate::undo::ReplayDirection::Undo);
    assert_eq!(plan.action, action);
    let result = ws.execute_action(plan.action, plan.reservation, || {});

    assert!(result.is_err());
    assert!(existing.is_file());
    assert!(!r.path().join("existing.txt").exists());
    assert!(ws.active_transfer().is_none());
}

#[test]
fn apply_rename_order_swaps_two_files() {
    let tmp = TempDir::new();
    tmp.file("a.txt", "A");
    tmp.file("b.txt", "B");
    let map = vec![
        ("a.txt".to_string(), "b.txt".to_string()),
        ("b.txt".to_string(), "a.txt".to_string()),
    ];
    let existing = fileops::dir_names(tmp.path());
    let n = fileops::apply_rename_order(tmp.path(), &map, &existing).unwrap();
    assert_eq!(n, 2);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("a.txt")).unwrap(),
        "B"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("b.txt")).unwrap(),
        "A"
    );
}

#[test]
fn apply_batch_rename_allows_case_only_rename() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("readme.md", "x");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(l.path().join("readme.md"));
    // Upper-case the stem: readme.md -> README.md (a case-only change the
    // old studio refused on a case-insensitive volume).
    let rule = crate::rename::RenameRule {
        case: crate::rename::CaseMode::Upper,
        ..Default::default()
    };
    let n = apply_batch_rename(&mut ws, &rule).unwrap();
    assert_eq!(n, 1);
    // The on-disk name now reads with the upper-cased stem.
    let names = fileops::dir_names(l.path());
    assert!(names.contains("README.md"), "names: {names:?}");
}

#[test]
fn apply_batch_rename_undo_restores_a_case_only_rename() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("readme.md", "x");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(l.path().join("readme.md"));
    let rule = crate::rename::RenameRule {
        case: crate::rename::CaseMode::Upper,
        ..Default::default()
    };
    apply_batch_rename(&mut ws, &rule).unwrap();
    assert!(fileops::dir_names(l.path()).contains("README.md"));
    // Undo puts the lower-case name back (itself a case-only rename).
    let _ = ws.perform_undo(|| {});
    let names = fileops::dir_names(l.path());
    assert!(names.contains("readme.md"), "after undo: {names:?}");
    assert!(!names.contains("README.md"));
}

#[test]
fn commit_rename_noop_on_unchanged_name() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let f = l.file("a.txt", "A");
    let mut ws = workspace(&l, &r);
    assert!(ws.commit_rename(&f, "a.txt").is_ok());
    assert!(f.exists());
    assert!(!ws.can_undo());
}

#[test]
fn commit_rename_keeps_an_unchanged_name_with_surrounding_spaces() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let f = l.file("  spaced.txt", "A");
    let mut ws = workspace(&l, &r);

    assert!(ws.commit_rename(&f, "  spaced.txt").is_ok());

    assert!(f.is_file());
    assert!(!l.path().join("spaced.txt").exists());
    assert!(!ws.can_undo());
}

#[test]
fn commit_rename_names_a_collision() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let f = l.file("a.txt", "A");
    l.file("b.txt", "B");
    let mut ws = workspace(&l, &r);

    assert_eq!(
        ws.commit_rename(&f, " b.txt").unwrap_err(),
        "Name already in use"
    );
    assert!(f.is_file());
    assert!(!ws.can_undo());
}

#[test]
fn commit_rename_allows_a_case_only_change() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let f = l.file("readme.md", "x");
    let mut ws = workspace(&l, &r);
    // On a case-insensitive volume "README.md" resolves to "readme.md"; the
    // inline rename used to refuse this legitimate change as "Name already in
    // use". Staging through a temp makes the case actually flip.
    ws.commit_rename(&f, "README.md").unwrap();
    let names = fileops::dir_names(l.path());
    assert!(names.contains("README.md"), "names: {names:?}");
    assert!(!names.contains("readme.md"), "old case gone: {names:?}");

    ws.perform_undo(|| {}).unwrap();
    let names = fileops::dir_names(l.path());
    assert!(names.contains("readme.md"), "after undo: {names:?}");
    assert!(!names.contains("README.md"));
}

/// Two hard links whose names differ only in case look like a case-only
/// rename of one file, but the second staging step finds the target name
/// occupied. The rollback must put the file back and report it unchanged.
#[cfg(target_os = "linux")]
#[test]
fn case_only_rename_rolls_back_when_the_target_name_is_still_occupied() {
    let tmp = TempDir::new();
    let from = tmp.file("readme.md", "x");
    let to = tmp.path().join("README.md");
    std::fs::hard_link(&from, &to).unwrap();

    let error = fileops::rename_path_no_clobber(&from, &to).unwrap_err();

    assert!(!error.integrity_uncertain, "{}", error.message);
    assert_eq!(error.message, "Name already in use");
    assert!(error.paths.is_empty());
    assert_eq!(std::fs::read_to_string(&from).unwrap(), "x");
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "x");
    let mut names = fileops::dir_names(tmp.path())
        .into_iter()
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        vec!["README.md".to_string(), "readme.md".to_string()]
    );
}

#[test]
fn rename_onto_a_hard_link_of_the_same_file_is_a_collision() {
    let tmp = TempDir::new();
    let from = tmp.file("first.txt", "x");
    let to = tmp.path().join("second.txt");
    std::fs::hard_link(&from, &to).unwrap();

    let error = fileops::rename_path_no_clobber(&from, &to).unwrap_err();

    assert_eq!(error.message, "Name already in use");
    assert!(!error.integrity_uncertain);
    assert!(from.is_file());
    assert!(to.is_file());
    assert_eq!(fileops::dir_names(tmp.path()).len(), 2);
}

#[test]
fn reviewed_drop_can_switch_to_move_and_waits_for_confirmation() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let file = left.file("item.txt", "payload");
    let mut ws = workspace(&left, &right);
    ws.left.drag.set(vec![file.clone()]);
    ws.right.drag.set_drop_target(right.path().into());

    ws.review_dragged_transfer(|| {});
    assert!(ws.drag_session().is_none());
    ws.finish_space_probe();
    assert!(file.is_file());
    assert!(!right.path().join("item.txt").exists());
    assert_eq!(ws.set_reviewed_drop_kind(TransferKind::Move), Ok(true));
    let Some(PendingOp::Transfer(transfer)) = &ws.pending_op else {
        panic!("expected a transfer awaiting confirmation");
    };
    assert_eq!(transfer.kind, TransferKind::Move);
    assert_eq!(transfer.target, right.path());
    assert!(transfer.choose_kind && !transfer.start_when_ready);
}

#[cfg(unix)]
#[test]
fn reviewed_drop_creates_links_to_captured_paths_in_the_drop_folder() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let file = left.file("item.txt", "payload");
    let folder = right.dir("destination");
    let mut ws = workspace(&left, &right);
    ws.left.drag.set(vec![file.clone()]);
    ws.right.drag.set_drop_target(folder.clone());
    ws.review_dragged_transfer(|| {});

    assert_eq!(
        ws.create_reviewed_drop_links(LinkKind::Symbolic, false),
        Ok(())
    );
    assert!(ws.pending_op.is_none());
    assert_eq!(std::fs::read_link(folder.join("item.txt")).unwrap(), file);
    let relative_folder = right.dir("relative");
    ws.left.drag.set(vec![file.clone()]);
    ws.right.drag.set_drop_target(relative_folder.clone());
    ws.review_dragged_transfer(|| {});
    assert_eq!(
        ws.create_reviewed_drop_links(LinkKind::Relative, false),
        Ok(())
    );
    let link = relative_folder.join("item.txt");
    assert!(std::fs::read_link(&link).unwrap().is_relative());
    assert_eq!(link.canonicalize().unwrap(), file.canonicalize().unwrap());
    assert!(file.is_file());
}

#[test]
fn reviewed_drop_hard_links_reject_directories_before_creating_any_links() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let file = left.file("item.txt", "payload");
    let directory = left.dir("folder");
    let mut ws = workspace(&left, &right);
    ws.left.drag.set(vec![file.clone(), directory]);
    ws.right.drag.set_drop_target(right.path().into());
    ws.review_dragged_transfer(|| {});
    assert!(
        ws.create_reviewed_drop_links(LinkKind::Hard, false)
            .is_err()
    );
    assert!(!right.path().join("item.txt").exists());

    ws.dismiss_pending_op();
    ws.left.drag.set(vec![file.clone()]);
    ws.right.drag.set_drop_target(right.path().into());
    ws.review_dragged_transfer(|| {});
    assert_eq!(ws.create_reviewed_drop_links(LinkKind::Hard, false), Ok(()));
    ws.left.drag.set(vec![file.clone()]);
    ws.right.drag.set_drop_target(right.path().into());
    ws.review_dragged_transfer(|| {});
    assert_eq!(ws.create_reviewed_drop_links(LinkKind::Hard, true), Ok(()));
    assert!(!right.path().join("item link 2.txt").exists());

    std::fs::write(&file, "updated").unwrap();
    assert_eq!(
        std::fs::read_to_string(right.path().join("item.txt")).unwrap(),
        "updated"
    );
}

#[test]
fn drop_prefers_source_panel_target() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "x");
    let sub = l.dir("sub");
    let mut ws = workspace(&l, &r);

    // Dragging within the left panel onto its own subdirectory:
    // the right panel must not steal the drop.
    ws.left.drag.set(vec![file.clone()]);
    ws.left.drag.set_drop_target(sub.clone());
    ws.drop_dragged(|| {});
    wait_transfer(&mut ws);

    assert!(
        sub.join("a.txt").exists(),
        "file lands in the hovered subdir"
    );
    assert!(!r.path().join("a.txt").exists());
    assert!(ws.left.drag.is_empty());
}

#[cfg(unix)]
#[test]
fn drop_moves_a_dragged_symlink_itself_not_its_target() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let target = l.file("target.txt", "keep");
    let link = l.path().join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let mut ws = workspace(&l, &r);

    ws.left.drag.set(vec![link.clone()]);
    ws.left.drag.set_drop_target(r.path().to_path_buf());
    ws.drop_dragged(|| {});
    drain_transfers(&mut ws);

    assert_eq!(
        std::fs::read_link(r.path().join("link.txt")).unwrap(),
        target
    );
    assert!(std::fs::symlink_metadata(&link).is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
}

#[test]
fn drop_refused_while_the_queue_is_busy_explains_itself() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "x");
    let mut ws = workspace(&l, &r);
    ws.launch_test_transfer(
        test_transfer_spec("busy-drop", r.path()),
        transfer_queue::HistoryIntent::None,
    );
    let _ = ws.drain_ui_requests();

    // A drag released over nothing is a plain cancel: no notice.
    ws.left.drag.set(vec![file.clone()]);
    ws.drop_dragged(|| {});
    assert!(ws.drain_ui_requests().is_empty());

    ws.left.drag.set(vec![file.clone()]);
    ws.left.drag.set_drop_target(r.path().to_path_buf());
    ws.drop_dragged(|| {});

    assert!(ws.left.drag.is_empty());
    assert!(!ws.left.drag.has_drop_target());
    assert!(ws.pending_op.is_none());
    assert!(file.exists());
    assert!(ws.drain_ui_requests().iter().any(|request| matches!(
        request,
        UiRequest::Notice { message, error: false } if message.contains("queue")
    )));
}

#[test]
fn drop_of_vanished_items_says_so() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);

    ws.left.drag.set(vec![l.path().join("gone.txt")]);
    ws.left.drag.set_drop_target(r.path().to_path_buf());
    ws.drop_dragged(|| {});

    assert!(ws.pending_op.is_none());
    assert!(
        ws.drain_ui_requests()
            .iter()
            .any(|request| matches!(request, UiRequest::Notice { error: true, .. }))
    );
}

#[test]
fn cancel_drag_clears_both_sources_and_targets() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    ws.left.drag.set(vec![l.path().join("left.txt")]);
    ws.right.drag.set(vec![r.path().join("right.txt")]);
    ws.left.drag.set_drop_target(l.path().join("left-target"));
    ws.right.drag.set_drop_target(r.path().join("right-target"));

    ws.cancel_drag();

    assert!(ws.left.drag.is_empty());
    assert!(ws.right.drag.is_empty());
    assert!(!ws.left.drag.has_drop_target());
    assert!(!ws.right.drag.has_drop_target());
}

#[test]
fn typed_preview_keeps_both_folders_and_does_not_follow_the_cursor() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let first = left.file("a.txt", "a");
    left.file("b.txt", "b");
    let typed = right.file("nested/typed.txt", "typed");
    let mut ws = workspace(&left, &right);
    ws.left.set_cursor(1);
    ws.left.select_path(first.clone());
    ws.preview_typed_file(ActivePanel::Left, typed.clone())
        .unwrap();
    ws.left.set_cursor(2);
    ws.sync_preview();

    assert_eq!(ws.left.current_path, left.path());
    assert_eq!(ws.right.current_path, right.path());
    assert!(ws.left.is_selected(&first));
    assert!(matches!(
        &ws.right.preview,
        Some(PreviewContent::Pending(identity)) if identity.path == typed
    ));
    assert!(
        ws.preview_typed_file(ActivePanel::Left, right.path().to_path_buf())
            .is_err()
    );
    assert!(ws.right.preview_pinned);

    ws.toggle_preview_pane();
    assert!(ws.right.preview.is_none());
    ws.toggle_preview_pane();
    ws.left.set_cursor(1);
    ws.sync_preview();
    assert!(matches!(
        &ws.right.preview,
        Some(PreviewContent::Pending(identity)) if identity.path == first
    ));
    assert!(!ws.right.preview_pinned);
}

#[test]
fn preview_follows_cursor_without_reading_text_on_the_workspace_thread() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "alpha");
    l.file("b.txt", "beta");
    let mut ws = workspace(&l, &r);

    ws.left.set_cursor(1); // a.txt
    ws.execute(Command::TogglePreview);
    match &ws.right.preview {
        Some(PreviewContent::Pending(identity)) => {
            assert_eq!(identity.path, l.path().join("a.txt"));
        }
        other => panic!("expected pending text preview, got {other:?}"),
    }

    // Preview follows the cursor by replacing only the pending identity.
    ws.left.set_cursor(2); // b.txt
    ws.sync_preview();
    let identity = match &ws.right.preview {
        Some(PreviewContent::Pending(identity)) => {
            assert_eq!(identity.path, l.path().join("b.txt"));
            identity.clone()
        }
        other => panic!("expected pending text preview, got {other:?}"),
    };
    ws.right.preview = Some(PreviewContent::Text {
        identity,
        content: std::sync::Arc::from("beta"),
    });

    // A ready preview survives while the cached listing identity is stable;
    // sync_preview performs no filesystem read of its own.
    std::fs::remove_file(l.path().join("b.txt")).unwrap();
    ws.sync_preview();
    match &ws.right.preview {
        Some(PreviewContent::Text { content, .. }) => assert_eq!(content.as_ref(), "beta"),
        _ => panic!("preview must survive while the cursor is unchanged"),
    }
}

#[test]
fn drop_to_explicit_other_panel_target_moves_the_file() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "x");
    let mut ws = workspace(&l, &r);

    ws.left.drag.set(vec![file]);
    ws.right.drag.set_drop_target(r.path().to_path_buf());
    ws.drop_dragged(|| {});
    wait_transfer(&mut ws);

    assert!(r.path().join("a.txt").exists());
    assert!(!l.path().join("a.txt").exists(), "drop is a move");
}

#[test]
fn option_drop_copy_effect_keeps_the_source() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "x");
    let mut ws = workspace(&l, &r);

    ws.left.drag.set(vec![file.clone()]);
    ws.right.drag.set_drop_target(r.path().to_path_buf());
    ws.drop_dragged_as(TransferKind::Copy, || {});
    wait_transfer(&mut ws);

    assert!(r.path().join("a.txt").exists());
    assert!(file.exists(), "copy effect keeps the source");
}

#[test]
fn keyboard_drop_moves_selection_into_cursor_folder() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "x");
    let sub = l.dir("sub");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(file.clone());
    let cursor = ws
        .left
        .filtered_entries()
        .iter()
        .position(|entry| entry.path == sub)
        .expect("subfolder is visible")
        + 1;
    ws.left.set_cursor(cursor);

    ws.execute(Command::MoveIntoCursorFolder);
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::TransferIntoCursorFolder(TransferKind::Move)]
    );
    ws.transfer_selection_into_cursor_folder(TransferKind::Move, || {});
    wait_transfer(&mut ws);

    assert!(sub.join("a.txt").is_file());
    assert!(!file.exists());
}

#[test]
fn keyboard_copy_into_cursor_folder_keeps_the_source() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "x");
    let sub = l.dir("sub");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(file.clone());
    let cursor = ws
        .left
        .filtered_entries()
        .iter()
        .position(|entry| entry.path == sub)
        .expect("subfolder is visible")
        + 1;
    ws.left.set_cursor(cursor);

    ws.execute(Command::CopyIntoCursorFolder);
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::TransferIntoCursorFolder(TransferKind::Copy)]
    );
    ws.transfer_selection_into_cursor_folder(TransferKind::Copy, || {});
    wait_transfer(&mut ws);

    assert!(sub.join("a.txt").is_file());
    assert!(file.exists());
}

#[test]
fn keyboard_drop_uses_a_pick_from_another_visited_folder() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let first = l.dir("first");
    let second = l.dir("second");
    let source = l.file("first/a.txt", "x");
    let target = l.dir("second/target");
    let mut ws = workspace(&l, &r);
    ws.left.navigate_to(first);
    ws.left.refresh();
    ws.left.toggle_select(source.clone());
    ws.left.navigate_to(second);
    ws.left.refresh();
    let cursor = ws
        .left
        .filtered_entries()
        .iter()
        .position(|entry| entry.path == target)
        .unwrap()
        + 1;
    ws.left.set_cursor(cursor);

    let context = ws.command_context();
    assert_eq!(context.selected_entries, 0);
    assert_eq!(context.picked_entries, 1);
    assert!(context.can_transfer_into_cursor_folder);
    assert!(crate::command::availability(Command::MoveIntoCursorFolder, &context).enabled);

    ws.transfer_selection_into_cursor_folder(TransferKind::Move, || {});
    wait_transfer(&mut ws);

    assert!(target.join("a.txt").is_file());
    assert!(!source.exists());
}

#[test]
fn drop_without_an_explicit_target_is_cancelled() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "x");
    let mut ws = workspace(&l, &r);

    ws.left.drag.set(vec![file.clone()]);
    ws.drop_dragged(|| {});

    assert!(file.exists());
    assert!(ws.active_transfer().is_none());
    assert!(ws.pending_op.is_none());
    assert!(ws.left.drag.is_empty());
}

#[test]
fn drop_with_conflict_opens_dialog_instead_of_moving() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "new");
    r.file("a.txt", "old");
    let mut ws = workspace(&l, &r);

    ws.left.drag.set(vec![file]);
    ws.right.drag.set_drop_target(r.path().to_path_buf());
    ws.drop_dragged(|| {});

    // A conflicting drop must NOT move immediately; it stages a
    // confirmation instead, leaving both sides intact.
    assert!(ws.active_transfer().is_none());
    assert!(matches!(ws.pending_op, Some(PendingOp::Transfer(_))));
    assert!(l.path().join("a.txt").exists());
    assert_eq!(
        std::fs::read_to_string(r.path().join("a.txt")).unwrap(),
        "old"
    );
}

#[cfg(unix)]
#[test]
fn skip_conflict_in_unopened_subfolder_handles_a_broken_symlink() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "new");
    let sub = r.dir("sub");
    std::os::unix::fs::symlink("missing-target", sub.join("a.txt")).unwrap();
    let mut ws = workspace(&l, &r);

    ws.left.drag.set(vec![file.clone()]);
    ws.right.drag.set_drop_target(sub);
    ws.drop_dragged(|| {});

    assert_eq!(ws.pending_conflicts().len(), 1);
    assert!(!ws.resolve_pending_conflicts(crate::conflict::RelationPolicy::SkipAll));
    assert!(file.is_file());
    assert!(
        ws.pending_op.is_none(),
        "an empty conflict resolution must retire the old plan"
    );
}

#[test]
fn drag_session_resolves_source_side_and_prefers_its_own_target() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    assert!(ws.drag_session().is_none());

    let dragged = r.path().join("b.txt");
    ws.right.drag.set(vec![dragged.clone()]);
    ws.left.drag.set_drop_target(l.path().to_path_buf());
    let session = ws.drag_session().expect("right pane is dragging");
    assert_eq!(session.source, ActivePanel::Right);
    assert_eq!(session.entries, [dragged]);
    assert_eq!(session.target, Some(&l.path().to_path_buf()));

    let own = r.path().join("sub");
    ws.right.drag.set_drop_target(own.clone());
    assert_eq!(ws.drag_session().unwrap().target, Some(&own));
}

#[test]
fn selection_gathered_across_folders_feeds_one_transfer() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let first = l.dir("first");
    let second = l.dir("second");
    std::fs::write(first.join("a.txt"), "a").unwrap();
    std::fs::write(second.join("b.txt"), "b").unwrap();
    let mut ws = workspace(&l, &r);

    ws.left.navigate_to(first.clone());
    ws.left.refresh();
    ws.left.toggle_select(first.join("a.txt"));
    ws.left.navigate_to(second.clone());
    ws.left.refresh();
    ws.left.toggle_select(second.join("b.txt"));

    assert_eq!(ws.left.selected_elsewhere_count(), 1);
    assert_eq!(ws.left.selection_folder_count(), 2);
    assert_eq!(ws.command_context().picked_entries, 2);

    ws.request_copy();
    let Some(PendingOp::Transfer(pending)) = &ws.pending_op else {
        panic!("copy should stage a transfer");
    };
    let mut names: Vec<_> = pending
        .entries
        .iter()
        .map(|entry| entry.name.clone())
        .collect();
    names.sort();
    assert_eq!(names, ["a.txt", "b.txt"]);

    ws.pending_op = None;
    ws.execute(Command::ClearSelection);
    assert_eq!(ws.left.selected_elsewhere_count(), 0);
    assert!(ws.left.selection_is_empty());
}

#[test]
fn repeat_last_is_gated_like_the_command_it_replays() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("a.txt", "x");
    let mut ws = workspace(&left, &right);
    ws.execute(Command::BeginSync);
    assert!(matches!(
        ws.drain_ui_requests().as_slice(),
        [UiRequest::Sync]
    ));

    // Blocked mutations stay blocked when replayed with `.`.
    ws.safe_state = Some(crate::operation::SafeState {
        operation_id: crate::operation::OperationId("review".to_string()),
        reason: "review required".to_string(),
        paths: Vec::new(),
        failures: Vec::new(),
    });
    ws.execute(Command::RepeatLast);
    assert!(ws.drain_ui_requests().is_empty());
    ws.safe_state = None;

    // So do commands whose context no longer applies.
    ws.left.set_cursor(1);
    ws.execute(Command::CopyPath);
    assert_eq!(ws.drain_ui_requests().len(), 1);
    ws.left.set_cursor(0);
    let context = ws.command_context();
    assert!(!crate::command::availability(Command::CopyPath, &context).enabled);
    ws.execute(Command::RepeatLast);
    assert!(ws.drain_ui_requests().is_empty());
}

#[test]
fn preview_stays_open_while_the_cursor_passes_over_a_folder() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "alpha");
    l.dir("folder");
    l.file("z.txt", "zulu");
    let mut ws = workspace(&l, &r);
    let row = |ws: &Workspace, name: &str| {
        ws.left
            .filtered_entries()
            .iter()
            .position(|entry| entry.name == name)
            .unwrap()
            + 1
    };

    ws.left.set_cursor(row(&ws, "a.txt"));
    ws.execute(Command::TogglePreview);
    assert!(ws.right.preview.is_some());

    ws.left.set_cursor(row(&ws, "folder"));
    ws.sync_preview();
    assert!(
        ws.right.preview.is_some(),
        "preview mode survives a folder row"
    );
    // The declined row is remembered, so later frames do not retry it.
    assert!(
        ws.preview_declined
            .as_ref()
            .is_some_and(|declined| declined.path == l.path().join("folder"))
    );
    ws.sync_preview();

    ws.left.set_cursor(row(&ws, "z.txt"));
    ws.sync_preview();
    match &ws.right.preview {
        Some(PreviewContent::Pending(identity)) => {
            assert_eq!(identity.path, l.path().join("z.txt"));
        }
        other => panic!("expected the preview to follow again, got {other:?}"),
    }
    assert!(ws.preview_declined.is_none());
}

#[test]
fn opening_a_preview_from_the_preview_side_moves_it_instead_of_doubling() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "alpha");
    r.file("b.txt", "beta");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(1);
    ws.execute(Command::TogglePreview);
    assert!(ws.right.preview.is_some());

    // Tab into the pane showing the preview, then preview from there.
    ws.execute(Command::SwitchPanel);
    ws.right.set_cursor(1);
    ws.execute(Command::TogglePreview);
    assert!(ws.left.preview.is_some());
    assert!(ws.right.preview.is_none(), "only one side previews");

    // Same for the Get-Info card.
    ws.execute(Command::SwitchPanel);
    ws.left.set_cursor(1);
    ws.execute(Command::ToggleInfo);
    assert!(matches!(ws.right.preview, Some(PreviewContent::Info(_))));
    assert!(ws.left.preview.is_none(), "only one side shows info");
}

#[test]
fn reveal_lands_on_the_file_when_the_listing_is_asynchronous() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.dir("deep");
    for n in 0..50 {
        l.file(&format!("deep/f{n:02}.txt"), "x");
    }
    let target = l.path().join("deep/f42.txt");
    let mut ws = workspace(&l, &r);
    let runtime =
        crate::workload::WorkloadRuntime::new(crate::workload::SchedulerLimits::default());
    ws.left
        .set_workload(crate::workload::WorkloadHandle::from_runtime(runtime));
    ws.left.set_notify(Arc::new(|| {}));

    ws.reveal(&target);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while ws.left.filtered_count() == 0 {
        assert!(std::time::Instant::now() < deadline, "listing never landed");
        ws.left.poll_listing();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        ws.left.cursor_entry().map(|entry| entry.path.clone()),
        Some(target)
    );
}

#[cfg(unix)]
#[test]
fn sync_sources_keep_symlinks_lexical() {
    let l = TempDir::new();
    l.dir("folder");
    let link = l.path().join("link");
    std::os::unix::fs::symlink("folder", &link).unwrap();

    let entry = Workspace::sync_source_entry(&link).unwrap();
    assert!(!entry.is_dir, "the link is synced as a link, not a folder");
    assert!(entry.is_symlink());
}

#[test]
fn undo_of_a_cross_folder_gather_is_refused_instead_of_misplacing_items() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let sub = l.dir("sub");
    let top = l.file("top.txt", "t");
    let inner = l.file("sub/inner.txt", "i");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(top);
    ws.left.navigate_to(sub.clone());
    ws.left.select_path(inner);

    ws.gather_into_folder(|| {});
    drain_transfers(&mut ws);
    let folder = std::fs::read_dir(&sub)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_dir())
        .expect("gather folder");
    assert!(folder.join("top.txt").is_file());
    assert!(folder.join("inner.txt").is_file());

    // One undo transfer cannot return items to two different folders.
    assert!(ws.perform_undo(|| {}).is_err());
    drain_transfers(&mut ws);
    assert!(!sub.join("top.txt").exists(), "top.txt is not misplaced");
    assert!(folder.join("top.txt").is_file());
    assert!(folder.join("inner.txt").is_file());
}

fn versioned_workspace_with_two_trashed(
    left: &TempDir,
    right: &TempDir,
    trash: Arc<ScriptedTrashPort>,
) -> (Workspace, PathBuf, PathBuf) {
    let first = left.file("first.txt", "one");
    let second = left.file("second.txt", "two");
    let mut ws = Workspace::with_versioned_delete_ports(
        left.path().to_path_buf(),
        right.path().to_path_buf(),
        trash,
        Arc::new(TestFreeSpacePort),
    );
    ws.left.refresh();
    ws.right.refresh();
    ws.left.select_all();
    ws.request_delete();
    assert!(ws.confirm_pending_op(|| {}));
    assert_eq!(ws.finish_delete().expect("delete outcome").trashed, 2);
    (ws, first, second)
}

#[test]
fn partially_failed_trash_redo_refreshes_and_latches_safe_state() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let versions = TempDir::new();
    let _guard = crate::version_store::use_test_versions_dir(versions.path().to_path_buf());
    let trash = Arc::new(ScriptedTrashPort::new([
        crate::ports::TrashItemOutcome::Trashed,
        crate::ports::TrashItemOutcome::Trashed,
        crate::ports::TrashItemOutcome::Trashed, // redo: first
        crate::ports::TrashItemOutcome::Failed(crate::ports::NativeFailure {
            kind: crate::ports::NativeFailureKind::Denied,
            message: "scripted".to_string(),
        }),
    ]));
    let (mut ws, first, second) = versioned_workspace_with_two_trashed(&left, &right, trash);
    ws.perform_undo(|| {}).expect("restore both");
    ws.finish_trash_replay();
    assert!(first.is_file() && second.is_file());

    ws.perform_redo(|| {}).expect("start redo");
    ws.finish_trash_replay();
    assert!(!first.exists(), "the first item was trashed again");
    assert!(
        !ws.left.entries().iter().any(|entry| entry.path == first),
        "listing reflects the partial redo"
    );
    assert!(ws.safe_state.is_some(), "partial replay needs review");
}

#[test]
fn indeterminate_first_trash_redo_item_latches_safe_state() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let versions = TempDir::new();
    let _guard = crate::version_store::use_test_versions_dir(versions.path().to_path_buf());
    let trash = Arc::new(ScriptedTrashPort::new([
        crate::ports::TrashItemOutcome::Trashed,
        crate::ports::TrashItemOutcome::Trashed,
        // redo: the very first item may or may not have been trashed
        crate::ports::TrashItemOutcome::Indeterminate(crate::ports::NativeFailure {
            kind: crate::ports::NativeFailureKind::Denied,
            message: "scripted".to_string(),
        }),
    ]));
    let (mut ws, first, second) = versioned_workspace_with_two_trashed(&left, &right, trash);
    ws.perform_undo(|| {}).expect("restore both");
    ws.finish_trash_replay();
    assert!(first.is_file() && second.is_file());

    ws.perform_redo(|| {}).expect("start redo");
    ws.finish_trash_replay();
    let safe = ws
        .safe_state
        .as_ref()
        .expect("an indeterminate item needs review, not a plain abort");
    assert!(safe.reason.contains("Trash redo"));
    assert_eq!(safe.paths, vec![first]);
}

#[test]
fn relation_policy_sees_dotfile_conflicts_the_destination_panel_hides() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let source = l.file(".env", "small");
    let existing = r.file(".env", "the larger existing destination");
    r.file("visible.txt", "listed");
    let mut ws = workspace(&l, &r);
    assert_eq!(ws.left.toggle_hidden(), panel::ViewApplyOutcome::Applied);
    assert!(!ws.right.show_hidden(), "destination hides dotfiles");
    ws.left.select_path(source.clone());
    ws.request_copy();

    assert_eq!(ws.pending_conflicts().len(), 1);
    // Keep Larger keeps the larger destination: nothing is left to copy.
    assert!(!ws.resolve_pending_conflicts(crate::conflict::RelationPolicy::KeepLarger));
    assert_eq!(
        std::fs::read_to_string(existing).unwrap(),
        "the larger existing destination"
    );
}

#[test]
fn conflict_detail_and_resolution_read_the_destination_fresh() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let source = l.file("a.txt", "a medium source");
    let existing = r.file("a.txt", "tiny");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(source);
    ws.request_copy();

    let shown = ws.pending_conflicts();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].dst_size, 4);
    // The destination grows while the dialog is open: the next read sees it
    // (the dialog throttles these reads itself)...
    std::fs::write(&existing, "a much larger destination than the source").unwrap();
    assert_eq!(ws.pending_conflicts()[0].dst_size, 41);
    // ...and Keep Larger decides on the destination as it is now.
    assert!(!ws.resolve_pending_conflicts(crate::conflict::RelationPolicy::KeepLarger));
    assert_eq!(
        std::fs::read_to_string(existing).unwrap(),
        "a much larger destination than the source"
    );
}

#[test]
fn resolving_conflicts_recomputes_the_filesystem_preflight() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("CON.txt", "reserved on Windows");
    l.file("ok.txt", "fine");
    r.file("CON.txt", "existing");
    let mut ws = workspace(&l, &r);
    ws.left.select_all();
    ws.request_copy();
    let portable = |ws: &Workspace| match &ws.pending_op {
        Some(PendingOp::Transfer(tr)) => tr
            .filesystem
            .portability
            .iter()
            .any(|issue| issue.name == "CON.txt"),
        _ => panic!("pending copy"),
    };
    assert!(portable(&ws), "audit covers the reserved name");

    assert!(ws.resolve_pending_conflicts(crate::conflict::RelationPolicy::SkipAll));
    assert!(!portable(&ws), "skipped entries leave the audit");
}

#[test]
fn browse_archive_on_the_parent_row_explains_what_to_highlight() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("notes.txt", "x");
    let mut ws = workspace(&left, &right);
    ws.left.set_cursor(0); // the `..` row has no entry
    ws.drain_ui_requests();

    ws.execute(Command::BrowseArchive);

    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::Notice {
            message: "Highlight a ZIP or supported TAR archive first".to_string(),
            error: true,
        }]
    );
}

#[test]
fn gather_into_folder_reports_when_the_folder_cannot_be_created() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let base = l.dir("work");
    std::fs::write(base.join("IMG_1.jpg"), "a").unwrap();
    let mut ws = Workspace::new(base.clone(), r.path().to_path_buf());
    ws.left.refresh();
    ws.left.select_path(base.join("IMG_1.jpg"));
    ws.drain_ui_requests();
    // The folder vanished under the listing: the new subfolder cannot be made.
    std::fs::remove_dir_all(&base).unwrap();

    ws.gather_into_folder(|| {});

    let requests = ws.drain_ui_requests();
    assert!(
        matches!(
            requests.as_slice(),
            [UiRequest::Notice { message, error: true }]
                if message.starts_with("Could not create folder")
                    && message.contains(&base.display().to_string())
        ),
        "{requests:?}"
    );
}

#[test]
fn link_report_message_shows_the_first_failure() {
    let symlinks = ("symlink", "symlinks");
    assert_eq!(link_report_message(symlinks, 2, &[]), "Created 2 symlinks");
    assert_eq!(link_report_message(symlinks, 1, &[]), "Created 1 symlink");
    let one = vec!["Could not symlink /d/a -> /s/a: File exists (os error 17)".to_string()];
    assert_eq!(
        link_report_message(symlinks, 0, &one),
        "Created 0 symlinks; Could not symlink /d/a -> /s/a: File exists (os error 17)"
    );
    let three = vec![one[0].clone(), "b".to_string(), "c".to_string()];
    let message = link_report_message(("hard link", "hard links"), 1, &three);
    assert!(message.starts_with("Created 1 hard link;"), "{message}");
    assert!(message.ends_with("(os error 17) (+2 more)"));
}

#[test]
fn feedback_text_uses_singular_and_plural_nouns() {
    assert_eq!(count_noun(1, "row", "rows"), "1 row");
    assert_eq!(count_noun(0, "row", "rows"), "0 rows");
    assert_eq!(
        smart_select_message(1, ("empty file", "empty files"), "none"),
        "Selected 1 empty file"
    );
    assert_eq!(
        smart_select_message(4, ("clutter file", "clutter files"), "none"),
        "Selected 4 clutter files"
    );
    assert_eq!(
        smart_select_message(0, ("a", "b"), "No empty files"),
        "No empty files"
    );
    assert_eq!(
        sort_notice("kind", crate::panel::SortOrder::Desc),
        "Sorted by kind, descending"
    );
    assert_eq!(toggle_notice("Folders first", false), "Folders first: off");
    assert_eq!(
        assign_slot_message(3, "src", None),
        "Quick jump 3 \u{2192} src"
    );
    assert_eq!(
        assign_slot_message(3, "src", Some("docs")),
        "Quick jump 3 \u{2192} src (was docs)"
    );
    let root = Path::new("/x/y");
    assert_eq!(
        trust_notice(root, crate::trust::TrustLabel::Restricted),
        "Marked /x/y as Restricted: external providers and automatic archive inspection are blocked"
    );
    assert_eq!(
        trust_notice(root, crate::trust::TrustLabel::Untrusted),
        "Marked /x/y as Untrusted: Run command, external providers and automatic archive inspection are blocked"
    );
    assert_eq!(
        trust_notice(root, crate::trust::TrustLabel::Trusted),
        "Marked /x/y as Trusted: everything is allowed"
    );
}

#[test]
fn unsaved_trust_change_is_reported_as_an_error() {
    let root = Path::new("/x/y");
    let label = crate::trust::TrustLabel::Untrusted;
    assert_eq!(
        trust_change_notice(root, label, true),
        (trust_notice(root, label), false)
    );
    let (message, error) = trust_change_notice(root, label, false);
    assert!(error);
    assert!(message.starts_with(&trust_notice(root, label)), "{message}");
    assert!(message.contains("not saved"), "{message}");
}

#[test]
fn listing_copy_label_counts_a_single_row() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("only.txt", "x");
    let mut ws = workspace(&l, &r);
    ws.drain_ui_requests();

    ws.execute(Command::CopyListingCsv);

    let requests = ws.drain_ui_requests();
    assert!(
        matches!(
            requests.as_slice(),
            [UiRequest::CopyText { label, .. }] if label == "listing (1 row as CSV)"
        ),
        "{requests:?}"
    );
}

#[test]
fn smart_select_reports_what_it_selected() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "x");
    l.file("empty.txt", "");
    let mut ws = workspace(&l, &r);
    ws.drain_ui_requests();

    ws.execute(Command::SelectEmptyFiles);
    ws.execute(Command::SelectJunk);
    ws.left.set_cursor(0);
    ws.execute(Command::SelectLikeCursor);

    let messages: Vec<String> = ws
        .drain_ui_requests()
        .into_iter()
        .filter_map(|request| match request {
            UiRequest::Notice {
                message,
                error: false,
            } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(
        messages,
        [
            "Selected 1 empty file",
            "No clutter files to select here",
            "Highlight a file first",
        ]
    );
}

#[test]
fn listing_column_preset_applies_to_background_tabs_in_one_pane() {
    use crate::panel::SortColumn;
    let (left, right) = (TempDir::new(), TempDir::new());
    let background = left.dir("background");
    let mut ws = workspace(&left, &right);
    assert!(ws.new_background_tab(ActivePanel::Left, background.clone()));
    ws.left.set_sort(SortColumn::Owner);
    ws.left.toggle_exact_sizes();
    ws.execute(Command::SaveListingColumns(0));
    ws.left.toggle_exact_sizes();

    ws.execute(Command::ApplyListingColumnsToPaneTabs(0));
    assert!(ws.left.view_config().exact_sizes());
    assert_eq!(ws.left.current_path, left.path());
    assert!(!ws.right.view_config().exact_sizes());
    assert!(ws.select_tab(ActivePanel::Left, 1));
    assert_eq!(ws.left.current_path, background);
    assert!(ws.left.view_config().exact_sizes());
    assert_eq!(ws.left.view_config().metadata_column(), SortColumn::Owner);
    assert_eq!(ws.left.view_config().sort_column(), SortColumn::Name);
}

#[test]
fn listing_column_presets_apply_to_current_pane_without_moving_or_sorting() {
    use crate::panel::SortColumn;
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&left, &right);
    ws.left.set_sort(SortColumn::Owner);
    ws.left.toggle_exact_sizes();
    ws.execute(Command::SaveListingColumns(1));
    ws.left.toggle_exact_sizes();
    ws.execute(Command::SaveListingColumns(2));
    ws.active = ActivePanel::Right;

    ws.execute(Command::ApplyListingColumns(0));
    assert!(ws.right.view_config().pinned_metadata().is_none());
    ws.execute(Command::ApplyListingColumns(1));
    assert_eq!(ws.right.view_config().metadata_column(), SortColumn::Owner);
    assert!(ws.right.view_config().exact_sizes());
    assert_eq!(ws.right.view_config().sort_column(), SortColumn::Name);
    assert_eq!(ws.right.current_path, right.path());
    ws.execute(Command::ApplyListingColumns(2));
    assert!(!ws.right.view_config().exact_sizes());
    ws.execute(Command::ApplyListingColumnsToBoth(1));
    assert!(ws.left.view_config().exact_sizes());
    assert!(ws.right.view_config().exact_sizes());
    assert_eq!(ws.left.view_config().sort_column(), SortColumn::Owner);
    assert_eq!(ws.right.view_config().sort_column(), SortColumn::Name);
    assert_eq!(ws.left.current_path, left.path());
    assert_eq!(ws.right.current_path, right.path());
    assert_eq!(ws.active, ActivePanel::Right);
}

#[test]
fn resetting_listing_columns_only_resets_the_active_panes_formats() {
    use crate::panel::SortColumn;
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&left, &right);
    ws.left.set_sort(SortColumn::Owner);
    ws.left.set_pinned_metadata(Some(SortColumn::Extension));
    ws.left.set_pinned_size(Some(SortColumn::Allocated));
    ws.left.toggle_name_extensions();
    ws.left.toggle_exact_sizes();
    ws.left.toggle_absolute_dates();
    ws.right.toggle_exact_sizes();
    let order = ws.left.view_config().sort_order();

    ws.execute(Command::ResetListingColumns);

    let view = ws.left.view_config();
    assert_eq!(view.sort_column(), SortColumn::Owner);
    assert_eq!(view.sort_order(), order);
    assert_eq!(view.metadata_column(), SortColumn::Owner);
    assert_eq!(view.size_column(), SortColumn::Size);
    assert_eq!(view.pinned_metadata(), None);
    assert_eq!(view.pinned_size(), None);
    assert!(!view.hide_name_extensions());
    assert!(!view.exact_sizes());
    assert!(!view.absolute_dates());
    assert!(ws.right.view_config().exact_sizes());
    assert_eq!(ws.left.current_path, left.path());
}

#[test]
fn copying_listing_columns_preserves_destination_sort_and_pane() {
    use crate::panel::{SortColumn, SortOrder};

    let left = TempDir::new();
    let right = TempDir::new();
    let mut ws = workspace(&left, &right);
    ws.left.set_sort(SortColumn::Extension);
    ws.left.set_pinned_size(Some(SortColumn::Allocated));
    ws.left.toggle_name_extensions();
    ws.left.toggle_exact_sizes();
    ws.left.toggle_absolute_dates();
    ws.right.set_sort(SortColumn::Size);
    let order: SortOrder = ws.right.view_config().sort_order();

    ws.execute(Command::CopyListingColumnsToOtherPane);

    let copied = ws.right.view_config();
    assert_eq!(copied.metadata_column(), SortColumn::Extension);
    assert_eq!(copied.size_column(), SortColumn::Allocated);
    assert!(copied.hide_name_extensions());
    assert!(copied.exact_sizes());
    assert!(copied.absolute_dates());
    assert_eq!(copied.sort_column(), SortColumn::Size);
    assert_eq!(copied.sort_order(), order);
    assert_eq!(ws.right.current_path, right.path());
    assert_eq!(ws.active, ActivePanel::Left);
    assert!(ws.left.view_config().pinned_metadata().is_none());
}

#[test]
fn sort_and_view_toggles_say_what_changed() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    ws.drain_ui_requests();

    ws.execute(Command::SortByExtension);
    ws.execute(Command::SortByExtension);
    ws.execute(Command::ToggleNaturalSort);

    let messages: Vec<String> = ws
        .drain_ui_requests()
        .into_iter()
        .filter_map(|request| match request {
            UiRequest::Notice { message, .. } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(
        messages,
        [
            "Sorted by extension, ascending",
            "Sorted by extension, descending",
            "Natural name sort: off",
        ]
    );
}

#[test]
fn sort_by_name_size_modified_commands_set_the_column() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    ws.drain_ui_requests();

    ws.execute(Command::SortBySize);
    assert_eq!(
        ws.left.view_config().sort_column(),
        crate::panel::SortColumn::Size
    );
    ws.execute(Command::SortByModified);
    assert_eq!(
        ws.left.view_config().sort_column(),
        crate::panel::SortColumn::Modified
    );
    ws.execute(Command::SortByModified);
    ws.execute(Command::SortByName);
    assert_eq!(
        ws.left.view_config().sort_column(),
        crate::panel::SortColumn::Name
    );

    let messages: Vec<String> = ws
        .drain_ui_requests()
        .into_iter()
        .filter_map(|request| match request {
            UiRequest::Notice { message, .. } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(
        messages,
        [
            "Sorted by size, ascending",
            "Sorted by modified, ascending",
            "Sorted by modified, descending",
            "Sorted by name, ascending",
        ]
    );
}

#[test]
fn bookmark_and_quick_jump_commands_confirm_what_they_did() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let docs = l.dir("docs");
    let mut ws = workspace(&l, &r);
    ws.left.navigate_to(docs.clone());
    ws.drain_ui_requests();

    ws.execute(Command::JumpSlot(4));
    ws.execute(Command::BookmarkCurrentDir);
    ws.execute(Command::BookmarkCurrentDir);
    ws.execute(Command::AssignSlot(4));
    ws.left.navigate_to(l.path().to_path_buf());
    ws.execute(Command::AssignSlot(4));

    let messages: Vec<String> = ws
        .drain_ui_requests()
        .into_iter()
        .filter_map(|request| match request {
            UiRequest::Notice {
                message,
                error: false,
            } => Some(message),
            _ => None,
        })
        .collect();
    let root_name = l.path().file_name().unwrap().to_string_lossy().to_string();
    assert_eq!(
        messages,
        [
            "Quick jump 4 is empty: Cmd+Shift+4 assigns the current folder".to_string(),
            "Added to Favorites".to_string(),
            "Removed from Favorites".to_string(),
            "Quick jump 4 \u{2192} docs".to_string(),
            format!("Quick jump 4 \u{2192} {root_name} (was docs)"),
        ]
    );
}

#[test]
fn nav_lock_says_when_the_other_pane_cannot_follow() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.dir("only-left");
    let mut ws = workspace(&l, &r);
    ws.execute(Command::ToggleNavLock);
    ws.left.refresh();
    ws.drain_ui_requests();
    let row = ws
        .left
        .filtered_entries()
        .iter()
        .position(|entry| entry.name == "only-left")
        .unwrap();
    ws.left.set_cursor(row + 1);

    ws.execute(Command::Activate);

    assert_eq!(ws.right.current_path, r.path());
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::Notice {
            message: "Navigation lock: no folder \u{201c}only-left\u{201d} in the other pane"
                .to_string(),
            error: false,
        }]
    );
}

#[test]
fn profile_applied_message_names_missing_folders() {
    assert_eq!(
        profile_applied_message("default", &[]),
        "Applied workspace profile \"default\""
    );
    let gone = PathBuf::from("/gone/left");
    let message = profile_applied_message("default", &[&gone]);
    assert!(message.contains("/gone/left"), "{message}");
    assert!(message.contains("missing"), "{message}");
}

#[test]
fn applying_a_profile_with_a_missing_root_leaves_that_side_alone() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let saved_right = r.dir("saved");
    let mut ws = workspace(&l, &r);
    ws.left.set_search_query("keep");
    let left_before = ws.left.current_path.clone();
    let gone = l.path().join("removed");
    let mut profile = crate::workspace_profile::WorkspaceProfile::new(
        "default",
        gone.clone(),
        saved_right.clone(),
    );
    profile.left_filter = "from-profile".to_string();
    profile.right_filter = "right-filter".to_string();
    ws.drain_ui_requests();

    ws.apply_profile(&profile);

    assert_eq!(ws.left.current_path, left_before);
    assert_eq!(ws.left.search_query(), "keep");
    assert_eq!(ws.right.current_path, saved_right);
    assert_eq!(ws.right.search_query(), "right-filter");
    let requests = ws.drain_ui_requests();
    assert!(
        requests.iter().any(|request| matches!(
            request,
            UiRequest::Notice { message, error: true }
                if message.contains(&gone.display().to_string())
        )),
        "{requests:?}"
    );
}

#[test]
fn recovery_on_a_history_only_stop_names_the_stop_not_an_operation() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    ws.latch_history_failure(None, crate::undo::HistoryError::TimelineRejected);

    let operation_id = crate::operation::OperationId("op-real".to_string());
    let error = ws.resume_recovery(&operation_id, || {}).unwrap_err();
    assert!(error.contains("History settlement failed"), "{error}");
    assert!(!error.contains("belongs to operation"), "{error}");
}

#[test]
fn sync_reports_sources_that_vanished_after_the_plan() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let gone = l.file("gone.txt", "L");
    let mut ws = workspace(&l, &r);
    let actions = ws.build_sync_actions(crate::sync::SyncPolicy::MirrorLeftToRight);
    assert!(!actions.is_empty());
    std::fs::remove_file(&gone).unwrap();
    ws.drain_ui_requests();

    apply_sync(&mut ws, &actions);

    let requests = ws.drain_ui_requests();
    assert!(
        requests.iter().any(|request| matches!(
            request,
            UiRequest::Notice { message, error: true }
                if message.starts_with("Sync skipped")
                    && message.contains(&gone.display().to_string())
                    && message.contains("no longer exists")
        )),
        "{requests:?}"
    );
}

/// The 1-based row (after "..") of the entry named `name` in `panel`.
fn row_of(panel: &PanelState, name: &str) -> usize {
    panel
        .filtered_entries()
        .iter()
        .position(|entry| entry.name == name)
        .expect("listed entry")
        + 1
}

#[test]
fn shift_up_stops_on_the_first_entry_without_reaching_the_parent_row() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "x");
    let b = l.file("b.txt", "x");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(2); // b.txt

    ws.execute(Command::ExtendSelectUp); // select b, move to a, select a
    ws.execute(Command::ExtendSelectUp); // a again: the cursor stays on row 1

    assert_eq!(ws.left.cursor(), 1);
    assert_eq!(
        ws.left.selected_paths().clone(),
        [a, b].into_iter().collect()
    );
}

#[test]
fn toggle_select_advances_and_stays_on_the_last_row() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "x");
    let b = l.file("b.txt", "x");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(1);

    ws.execute(Command::ToggleSelect);
    assert_eq!(ws.left.cursor(), 2, "Insert moves to the next row");
    ws.execute(Command::ToggleSelect);
    assert_eq!(ws.left.cursor(), 2, "the last row keeps the cursor");
    assert!(ws.left.is_selected(&a) && ws.left.is_selected(&b));

    ws.execute(Command::ToggleSelect);
    assert!(!ws.left.is_selected(&b), "a second toggle unselects");
    assert!(ws.left.is_selected(&a));
}

#[test]
fn repeat_last_skips_cursor_commands_and_is_a_no_op_without_history() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let a = l.file("a.txt", "x");
    let b = l.file("b.txt", "x");
    let c = l.file("c.txt", "x");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(1);

    ws.execute(Command::RepeatLast);
    assert!(ws.left.selection_is_empty());
    assert!(ws.drain_ui_requests().is_empty());
    assert_eq!(ws.left.cursor(), 1);

    ws.execute(Command::InvertSelection); // a, b, c
    ws.execute(Command::CursorDown); // onto b
    ws.execute(Command::ToggleSelect); // b off, cursor onto c
    ws.execute(Command::RepeatLast); // inverts again, not another toggle

    assert_eq!(ws.left.selected_paths().clone(), [b].into_iter().collect());
    assert!(!ws.left.is_selected(&a) && !ws.left.is_selected(&c));
    assert_eq!(ws.left.cursor(), 3);
}

#[test]
fn nav_lock_mirrors_enter_and_go_up_only_while_on() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let left_sub = l.dir("sub");
    let right_sub = r.dir("sub");
    let mut ws = workspace(&l, &r);

    ws.execute(Command::ToggleNavLock);
    assert!(ws.nav_lock);
    ws.left.set_cursor(row_of(&ws.left, "sub"));
    ws.execute(Command::Activate);
    assert_eq!(ws.left.current_path, left_sub);
    assert_eq!(ws.right.current_path, right_sub, "Enter is mirrored");

    ws.execute(Command::GoUp);
    assert_eq!(ws.left.current_path, l.path());
    assert_eq!(ws.right.current_path, r.path(), "Go Up is mirrored");

    ws.execute(Command::ToggleNavLock);
    assert!(!ws.nav_lock);
    ws.left.set_cursor(row_of(&ws.left, "sub"));
    ws.execute(Command::Activate);
    assert_eq!(ws.left.current_path, left_sub);
    assert_eq!(ws.right.current_path, r.path(), "unlocked panes move alone");

    let notices = ws
        .drain_ui_requests()
        .into_iter()
        .filter_map(|request| match request {
            UiRequest::Notice { message, .. } => Some(message),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        notices,
        vec![
            "Navigation lock on: the other pane follows Enter and Go Up".to_string(),
            "Navigation lock off".to_string(),
        ]
    );
}

#[test]
fn nav_lock_go_up_leaves_an_other_pane_at_the_root_in_place() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let left_sub = l.dir("sub");
    let root = r.path().ancestors().last().unwrap().to_path_buf();
    let mut ws = workspace(&l, &r);
    ws.left.navigate_to(left_sub);
    ws.right.navigate_to(root.clone());
    ws.execute(Command::ToggleNavLock);

    ws.execute(Command::GoUp);

    assert_eq!(ws.left.current_path, l.path(), "the active pane moves up");
    assert_eq!(
        ws.right.current_path, root,
        "the root has no parent to follow"
    );
}

#[test]
fn activating_the_parent_row_goes_up_onto_the_folder_left() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let sub = l.dir("sub");
    l.file("a.txt", "x");
    let mut ws = workspace(&l, &r);
    ws.left.navigate_to(sub.clone());
    ws.left.set_cursor(0);

    ws.execute(Command::Activate);

    assert_eq!(ws.left.current_path, l.path());
    assert_eq!(
        ws.left.cursor_entry().map(|entry| entry.path.clone()),
        Some(sub)
    );
    assert!(
        ws.drain_ui_requests().is_empty(),
        "the '..' row opens nothing"
    );
}

#[test]
fn reveal_lands_on_the_file_when_the_listing_is_synchronous() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.dir("deep");
    for n in 0..5 {
        l.file(&format!("deep/f{n}.txt"), "x");
    }
    let target = l.path().join("deep/f3.txt");
    let mut ws = workspace(&l, &r);

    ws.reveal(&target);

    assert_eq!(ws.left.current_path, l.path().join("deep"));
    assert_eq!(
        ws.left.cursor_entry().map(|entry| entry.path.clone()),
        Some(target)
    );
}

#[test]
fn toggle_info_shows_the_cursor_entry_and_closes_on_the_second_toggle() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("notes.txt", "12345");
    let mut ws = workspace(&l, &r);

    ws.left.set_cursor(0);
    ws.execute(Command::ToggleInfo);
    assert!(ws.right.preview.is_none(), "the '..' row has no info card");

    ws.left.set_cursor(row_of(&ws.left, "notes.txt"));
    ws.execute(Command::ToggleInfo);
    let Some(PreviewContent::Info(card)) = &ws.right.preview else {
        panic!("expected an info card, got {:?}", ws.right.preview);
    };
    assert_eq!(card.name, "notes.txt");
    assert_eq!(card.path, file.display().to_string());
    assert_eq!(card.size, "5 B");
    assert_eq!(card.children, None);
    assert_eq!(card.pending, None);

    ws.execute(Command::ToggleInfo);
    assert!(ws.right.preview.is_none(), "a second toggle closes it");
}

#[test]
fn toggle_info_on_a_folder_uses_its_measured_size() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let folder = l.dir("box");
    l.file("box/a.bin", "1234567");
    let mut ws = workspace(&l, &r);
    ws.left.seed_folder_measurement(folder, 7, 1);

    ws.left.set_cursor(row_of(&ws.left, "box"));

    ws.execute(Command::ToggleInfo);

    let Some(PreviewContent::Info(card)) = &ws.right.preview else {
        panic!("expected an info card, got {:?}", ws.right.preview);
    };
    assert_eq!(card.kind, "Folder");
    assert_eq!(card.size, "7 B");
    assert_eq!(card.children, Some(1));
    assert_eq!(card.pending, None, "nothing left to fill in");
}

fn version_for(path: &Path) -> crate::version_store::VersionRecord {
    crate::version_store::VersionRecord {
        operation_id: crate::operation::OperationId("delete".to_string()),
        key: crate::operation::IdempotencyKey(path.display().to_string()),
        original: path.to_path_buf(),
        stored: PathBuf::from("/versions").join(path.file_name().unwrap()),
        created_at_secs: 0,
    }
}

/// A finished delete batch with the given per-item results; `trashed` and
/// `failed` are counted from them like the delete worker does.
fn delete_outcome(
    items: Vec<(
        &Path,
        crate::ports::TrashItemOutcome,
        Option<crate::version_store::VersionRecord>,
    )>,
    indeterminate: bool,
) -> DeleteOutcome {
    let items = items
        .into_iter()
        .map(|(path, outcome, version)| DeleteItemResult {
            path: path.to_path_buf(),
            outcome,
            version,
        })
        .collect::<Vec<_>>();
    let trashed = items
        .iter()
        .filter(|item| item.outcome == crate::ports::TrashItemOutcome::Trashed)
        .count();
    DeleteOutcome {
        attempt_id: crate::operation::TransferAttemptId(1),
        operation_id: crate::operation::OperationId("delete".to_string()),
        submitted: crate::operation_view::SubmittedSummary {
            verb: "Trash".to_string(),
            item_count: items.len(),
            item_names: Vec::new(),
            source_roots: Vec::new(),
            destination: PathBuf::new(),
        },
        origin: DeleteOrigin::Confirmation,
        failed: items.len() - trashed,
        items,
        trashed,
        failures: Vec::new(),
        indeterminate,
        cancelled: false,
    }
}

#[test]
fn trash_undo_records_only_trashed_items_and_only_when_every_one_has_a_version() {
    use crate::ports::TrashItemOutcome::{Failed, Trashed};
    let (a, b, c) = (Path::new("/d/a"), Path::new("/d/b"), Path::new("/d/c"));
    let denied = || {
        Failed(crate::ports::NativeFailure {
            kind: crate::ports::NativeFailureKind::Denied,
            message: "denied".to_string(),
        })
    };

    // A failed item is left out; the trashed ones keep their order.
    let mixed = delete_outcome(
        vec![
            (a, Trashed, Some(version_for(a))),
            (b, denied(), Some(version_for(b))),
            (c, Trashed, Some(version_for(c))),
        ],
        false,
    );
    match trash_undo_action(&mixed) {
        Some(crate::undo::Action::Trash { items }) => {
            let paths = items
                .iter()
                .map(|item| item.path.as_path())
                .collect::<Vec<_>>();
            assert_eq!(paths, vec![a, c]);
            assert_eq!(items[1].version, version_for(c));
        }
        other => panic!("expected a Trash action, got {other:?}"),
    }

    // One trashed item without a preserved version: undo would be partial.
    let unversioned = delete_outcome(
        vec![(a, Trashed, Some(version_for(a))), (b, Trashed, None)],
        false,
    );
    assert_eq!(trash_undo_action(&unversioned), None);

    // A worker that died mid-batch may have trashed more than it reported.
    let indeterminate = delete_outcome(vec![(a, Trashed, Some(version_for(a)))], true);
    assert_eq!(trash_undo_action(&indeterminate), None);

    // Nothing trashed: nothing to undo.
    let none = delete_outcome(vec![(a, denied(), Some(version_for(a)))], false);
    assert_eq!(trash_undo_action(&none), None);
}

#[test]
fn trash_targets_without_a_listing_identity_fail_closed() {
    let dir = TempDir::new();
    let path = dir.file("a.txt", "x");
    let failure = crate::ports::NativeFailure {
        kind: crate::ports::NativeFailureKind::Denied,
        message: "lstat denied".to_string(),
    };

    match trash_batch_item_from_listing(path.clone(), &crate::panel::ListingIdentity::Unavailable) {
        crate::ports::TrashBatchItem::CaptureFailed { path: got, failure } => {
            assert_eq!(got, path);
            assert_eq!(failure.kind, crate::ports::NativeFailureKind::Unsupported);
        }
        other => panic!("expected a capture failure, got {other:?}"),
    }
    assert_eq!(
        trash_batch_item_from_listing(
            path.clone(),
            &crate::panel::ListingIdentity::CaptureFailed(failure.clone())
        ),
        crate::ports::TrashBatchItem::CaptureFailed {
            path: path.clone(),
            failure,
        }
    );
    let expected = crate::path_identity::PathIdentity::observe(&path).unwrap();
    assert_eq!(
        trash_batch_item_from_listing(
            path.clone(),
            &crate::panel::ListingIdentity::Captured(expected.clone())
        ),
        crate::ports::TrashBatchItem::Ready(crate::ports::TrashTarget { path, expected })
    );
}

#[test]
fn partially_failed_trash_undo_restores_the_first_item_and_latches_safe_state() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let versions = TempDir::new();
    let _guard = crate::version_store::use_test_versions_dir(versions.path().to_path_buf());
    let one_dir = left.dir("one");
    let two_dir = left.dir("two");
    left.file("one/one.txt", "1");
    left.file("two/two.txt", "2");
    let trash = Arc::new(ScriptedTrashPort::new([
        crate::ports::TrashItemOutcome::Trashed,
        crate::ports::TrashItemOutcome::Trashed,
    ]));
    let mut ws = Workspace::with_versioned_delete_ports(
        left.path().to_path_buf(),
        right.path().to_path_buf(),
        trash,
        Arc::new(TestFreeSpacePort),
    );
    ws.right.refresh();
    ws.left.navigate_to(one_dir);
    ws.left.select_path(left.path().join("one/one.txt"));
    ws.left.navigate_to(two_dir);
    ws.left.select_path(left.path().join("two/two.txt"));
    ws.request_delete();
    assert!(ws.confirm_pending_op(|| {}));
    assert_eq!(ws.finish_delete().expect("delete outcome").trashed, 2);
    let Some(crate::undo::Action::Trash { items }) = ws.top_undo_action().cloned() else {
        panic!("a versioned Trash is undoable");
    };
    let (first, second) = (items[0].path.clone(), items[1].path.clone());
    // The second item's folder vanishes: undo passes its preflight (the
    // destination is free) but cannot put that item back.
    std::fs::remove_dir(second.parent().unwrap()).unwrap();

    ws.perform_undo(|| {}).expect("start undo");
    ws.finish_trash_replay();
    let error = ws
        .drain_ui_requests()
        .into_iter()
        .find_map(|request| match request {
            UiRequest::Notice {
                message,
                error: true,
            } => Some(message),
            _ => None,
        })
        .expect("failed replay notice");

    assert!(error.contains(&second.display().to_string()), "{error}");
    assert!(first.is_file(), "the first item was restored");
    assert!(!second.exists());
    let state = ws.safe_state.as_ref().expect("partial undo needs review");
    assert!(
        state
            .reason
            .starts_with("Trash undo stopped after 1 of its items"),
        "{}",
        state.reason
    );
    assert_eq!(state.paths, vec![first]);
    assert!(
        matches!(
            ws.top_undo_action(),
            Some(crate::undo::Action::Trash { .. })
        ),
        "the failed undo stays on the history stack"
    );
}

fn review_state(id: &str) -> crate::operation::SafeState {
    crate::operation::SafeState {
        operation_id: crate::operation::OperationId(id.to_string()),
        reason: "review required".to_string(),
        paths: Vec::new(),
        failures: Vec::new(),
    }
}

fn orphan_at(path: &Path) -> crate::operation_journal::OrphanStaging {
    crate::operation_journal::OrphanStaging {
        path: path.to_path_buf(),
        identity: crate::path_identity::PathIdentity::observe_deep(path).unwrap(),
    }
}

#[test]
fn cleaning_orphan_staging_waits_for_review_and_queued_transfers() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let staged = l.file(".a.txt.cmdr-tmp.0", "staged");
    let mut ws = workspace(&l, &r);

    ws.safe_state = Some(review_state("review"));
    assert_eq!(
        ws.clean_recovery_orphan(&orphan_at(&staged)),
        Err("Finish the integrity review before cleaning staging".to_string())
    );
    ws.safe_state = None;
    ws.launch_test_transfer(
        test_transfer_spec("busy-clean", r.path()),
        transfer_queue::HistoryIntent::None,
    );
    assert_eq!(
        ws.clean_recovery_orphan(&orphan_at(&staged)),
        Err("Wait for the transfer queue before cleaning staging".to_string())
    );
    assert!(staged.is_file(), "a refused clean leaves the staging file");
}

#[test]
fn cleaning_orphan_staging_waits_for_an_active_trash() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "x");
    let staged = l.file(".a.txt.cmdr-tmp.0", "staged");
    let (release, gate) = mpsc::channel();
    let trash = Arc::new(GatedTrashPort {
        release: Mutex::new(gate),
    });
    let mut ws = workspace_with_trash(&l, &r, trash);
    ws.left.set_cursor(row_of(&ws.left, "a.txt"));
    ws.request_delete();
    assert!(ws.confirm_pending_op(|| {}));

    assert_eq!(
        ws.clean_recovery_orphan(&orphan_at(&staged)),
        Err("Wait for the current Trash operation before cleaning staging".to_string())
    );
    assert!(staged.is_file());

    release.send(()).unwrap();
    ws.finish_delete().expect("delete retirement");
}

#[test]
fn cleaning_orphan_staging_removes_it_and_refreshes_the_panes() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let staged = l.file(".a.txt.cmdr-tmp.0", "staged");
    let mut ws = workspace(&l, &r);
    assert_eq!(ws.left.toggle_hidden(), panel::ViewApplyOutcome::Applied);
    assert!(ws.left.entries().iter().any(|entry| entry.path == staged));

    ws.clean_recovery_orphan(&orphan_at(&staged)).unwrap();

    assert!(!staged.exists());
    assert!(
        !ws.left.entries().iter().any(|entry| entry.path == staged),
        "the listing no longer shows the cleaned file"
    );
}

#[test]
fn drop_while_another_operation_is_open_clears_the_drag_and_stages_nothing() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "x");
    let sub = l.dir("sub");
    let mut ws = workspace(&l, &r);
    let drag_onto_sub = |ws: &mut Workspace| {
        ws.left.drag.set(vec![file.clone()]);
        ws.left.drag.set_drop_target(sub.clone());
        ws.drop_dragged(|| {});
        assert!(ws.left.drag.is_empty() && !ws.left.drag.has_drop_target());
    };

    // A confirmation is open: the drop must not replace it.
    ws.left.set_cursor(row_of(&ws.left, "a.txt"));
    ws.request_copy();
    drag_onto_sub(&mut ws);
    match &ws.pending_op {
        Some(PendingOp::Transfer(transfer)) => {
            assert_eq!(transfer.kind, TransferKind::Copy);
            assert_eq!(transfer.target, r.path());
        }
        _ => panic!("the open confirmation survives the drop"),
    }
    ws.dismiss_pending_op();

    // A transfer is running: the drop is not staged behind it.
    ws.launch_test_transfer(
        test_transfer_spec("busy-drop", r.path()),
        transfer_queue::HistoryIntent::None,
    );
    drag_onto_sub(&mut ws);
    assert!(ws.pending_op.is_none());
    assert!(file.is_file() && !sub.join("a.txt").exists());
}

#[cfg(unix)]
#[test]
fn symlinks_land_in_the_other_pane_and_report_their_count() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "x");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(row_of(&ws.left, "a.txt"));
    ws.drain_ui_requests();

    ws.execute(Command::CreateSymlink);

    let link = r.path().join("a.txt");
    assert_eq!(std::fs::read_link(&link).unwrap(), file);
    assert!(ws.right.entries().iter().any(|entry| entry.path == link));
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::Notice {
            message: "Created 1 symlink".to_string(),
            error: false,
        }]
    );
}

#[cfg(unix)]
#[test]
fn symlinks_take_a_numbered_name_beside_an_existing_one() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "linked");
    r.file("a.txt", "already here");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(row_of(&ws.left, "a.txt"));
    ws.drain_ui_requests();

    ws.execute(Command::CreateSymlink);

    assert_eq!(
        std::fs::read_link(r.path().join("a link 2.txt")).unwrap(),
        file
    );
    assert_eq!(
        std::fs::read_to_string(r.path().join("a.txt")).unwrap(),
        "already here"
    );
}

#[test]
fn hard_links_take_a_numbered_name_beside_an_existing_one() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("a.txt", "linked");
    r.file("a.txt", "already here");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(row_of(&ws.left, "a.txt"));
    ws.drain_ui_requests();

    ws.execute(Command::CreateHardlink);

    let link = r.path().join("a link 2.txt");
    assert_eq!(std::fs::read_to_string(&link).unwrap(), "linked");
    std::fs::write(&file, "changed").unwrap();
    assert_eq!(
        std::fs::read_to_string(&link).unwrap(),
        "changed",
        "a hard link shares the original's content"
    );
    assert_eq!(
        std::fs::read_to_string(r.path().join("a.txt")).unwrap(),
        "already here"
    );
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::Notice {
            message: "Created 1 hard link".to_string(),
            error: false,
        }]
    );
}

#[test]
fn hard_linking_a_folder_is_refused_with_an_error_toast() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.dir("sub");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(row_of(&ws.left, "sub"));
    ws.drain_ui_requests();

    ws.execute(Command::CreateHardlink);

    assert!(!r.path().join("sub").exists());
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::Notice {
            message:
                "Created 0 hard links; Could not hard-link sub: hard links require a regular file"
                    .to_string(),
            error: true,
        }]
    );
}

#[test]
fn treemap_orders_by_size_using_measured_folder_sizes() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("one.bin", "1");
    l.file("five.bin", "12345");
    l.file("three.bin", "123");
    let folder = l.dir("box");
    l.file("box/ten.bin", "1234567890");
    let ws = workspace(&l, &r);
    ws.left.seed_folder_measurement(folder, 10, 1);

    let snapshot = ws.treemap_snapshot();

    let items = snapshot
        .items
        .iter()
        .map(|(entry, bytes)| (entry.name.as_str(), *bytes))
        .collect::<Vec<_>>();
    assert_eq!(
        items,
        vec![
            ("box", 10),
            ("five.bin", 5),
            ("three.bin", 3),
            ("one.bin", 1)
        ]
    );
}

#[test]
fn applying_a_profile_restores_both_folders_filters_and_policies() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let left_saved = l.dir("photos");
    let right_saved = r.dir("backup");
    let mut ws = workspace(&l, &r);
    let mut profile = crate::workspace_profile::WorkspaceProfile::new(
        "default",
        left_saved.clone(),
        right_saved.clone(),
    );
    profile.left_filter = "jpg".to_string();
    profile.right_filter = "raw".to_string();
    profile.durability = crate::operation::DurabilityProfile::Versioned;
    profile.name_policy.collision = crate::filesystem_policy::CollisionPolicy::KeepBoth;
    profile.symlink_policy = crate::filesystem_policy::SymlinkPolicy::Follow;
    ws.drain_ui_requests();

    ws.apply_profile(&profile);

    assert_eq!(ws.left.current_path, left_saved);
    assert_eq!(ws.right.current_path, right_saved);
    assert_eq!(ws.left.search_query(), "jpg");
    assert_eq!(ws.right.search_query(), "raw");
    assert_eq!(
        ws.durability_profile,
        crate::operation::DurabilityProfile::Versioned
    );
    assert_eq!(ws.name_policy, profile.name_policy);
    assert_eq!(
        ws.symlink_policy,
        crate::filesystem_policy::SymlinkPolicy::Follow
    );
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::Notice {
            message: "Applied workspace profile \"default\"".to_string(),
            error: false,
        }]
    );

    // Policies are not tied to a folder: a missing root still applies them.
    let mut gone = profile.clone();
    gone.left_root = l.path().join("removed");
    gone.right_root = r.path().join("removed");
    gone.symlink_policy = crate::filesystem_policy::SymlinkPolicy::Skip;
    gone.left_filter = "other".to_string();
    gone.right_filter = "other".to_string();
    ws.apply_profile(&gone);
    assert_eq!(ws.left.current_path, left_saved);
    assert_eq!(ws.right.current_path, right_saved);
    assert_eq!(
        ws.left.search_query(),
        "jpg",
        "a missing side keeps its filter"
    );
    assert_eq!(
        ws.right.search_query(),
        "raw",
        "a missing side keeps its filter"
    );
    assert_eq!(
        ws.symlink_policy,
        crate::filesystem_policy::SymlinkPolicy::Skip
    );
    let requests = ws.drain_ui_requests();
    assert!(
        matches!(
            requests.as_slice(),
            [UiRequest::Notice { message, error: true }]
                if message.contains(&gone.left_root.display().to_string())
                    && message.contains(&gone.right_root.display().to_string())
        ),
        "{requests:?}"
    );
}

#[cfg(unix)]
#[test]
fn find_duplicates_does_not_pair_a_symlink_with_its_target() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let original = l.file("original.bin", "same bytes");
    let copy = l.file("copy.bin", "same bytes");
    std::os::unix::fs::symlink(&original, l.path().join("alias.bin")).unwrap();
    let ws = workspace(&l, &r);

    let groups = ws.find_duplicates();

    assert_eq!(groups.len(), 1, "{groups:?}");
    let mut paths = groups[0]
        .files
        .iter()
        .map(|file| file.path.clone())
        .collect::<Vec<_>>();
    paths.sort();
    assert_eq!(paths, vec![copy, original], "the link is not a duplicate");
}

#[test]
fn undo_of_a_cross_folder_move_is_refused_instead_of_misplacing_items() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let one = l.dir("one");
    let two = l.dir("two");
    l.file("one/x.txt", "x");
    l.file("two/y.txt", "y");
    let mut ws = workspace(&l, &r);
    ws.left.navigate_to(one.clone());
    ws.left.select_path(one.join("x.txt"));
    ws.left.navigate_to(two.clone());
    ws.left.select_path(two.join("y.txt"));

    ws.request_move();
    wait_transfer(&mut ws);
    assert!(r.path().join("x.txt").is_file() && r.path().join("y.txt").is_file());
    assert!(matches!(
        ws.top_undo_action(),
        Some(crate::undo::Action::Move { .. })
    ));

    // One undo transfer cannot return items to two different folders.
    let error = ws.perform_undo(|| {}).unwrap_err();
    assert!(
        error.contains("Items came from different folders"),
        "{error}"
    );
    drain_transfers(&mut ws);
    assert!(r.path().join("x.txt").is_file() && r.path().join("y.txt").is_file());
    assert!(!one.join("x.txt").exists() && !two.join("y.txt").exists());
    assert!(ws.safe_state.is_none(), "a refused undo changes nothing");
}

#[test]
fn command_context_reports_whether_the_cursor_row_is_selected() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("a.txt", "x");
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(1);
    assert!(!ws.command_context().cursor_selected);
    ws.execute(Command::ToggleSelect);
    ws.left.set_cursor(1);
    assert!(ws.command_context().cursor_selected);
    assert!(ws.action_bar_command_context().cursor_selected);
}

#[cfg(target_os = "linux")]
#[test]
fn case_variant_without_an_on_disk_clash_is_not_a_conflict() {
    // Case-sensitive destination: `a.txt` does not clash with an existing
    // `A.txt`, so SkipAll must still copy it.
    let (l, r) = (TempDir::new(), TempDir::new());
    let lower = l.file("a.txt", "lower");
    l.file("A.txt", "upper");
    r.file("A.txt", "existing");
    let mut ws = workspace(&l, &r);
    ws.left.select_all();
    ws.request_copy();

    let names: Vec<String> = ws.pending_conflicts().into_iter().map(|c| c.name).collect();
    assert_eq!(names, vec!["A.txt".to_string()]);
    assert!(ws.resolve_pending_conflicts(crate::conflict::RelationPolicy::SkipAll));
    let Some(PendingOp::Transfer(tr)) = &ws.pending_op else {
        panic!("pending copy");
    };
    let kept: Vec<&PathBuf> = tr.entries.iter().map(|e| &e.path).collect();
    assert_eq!(kept, vec![&lower]);
}

#[cfg(unix)]
#[test]
fn permission_request_keeps_the_selected_listing_identity() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let path = left.file("selected.txt", "bytes");
    let mut ws = workspace(&left, &right);
    ws.left.set_cursor(1);
    ws.execute(Command::EditPermissions);
    let requests = ws.drain_ui_requests();
    assert!(
        matches!(requests.as_slice(), [UiRequest::Permissions(targets)] if targets.len() == 1 && targets[0].path == path && matches!(targets[0].identity, crate::panel::ListingIdentity::Captured(_)))
    );
}

#[cfg(unix)]
#[test]
fn timestamp_request_captures_selection_and_empty_other_pane_cannot_retarget_it() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let path = left.file("selected.txt", "bytes");
    let mut ws = workspace(&left, &right);
    ws.left.set_cursor(1);
    ws.execute(Command::EditTimestamps);
    let requests = ws.drain_ui_requests();
    ws.active = ActivePanel::Right;
    assert!(
        matches!(requests.as_slice(),[UiRequest::Timestamps(targets)] if targets.len()==1 && targets[0].path==path && matches!(targets[0].identity,crate::panel::ListingIdentity::Captured(_)))
    );
    ws.execute(Command::EditTimestamps);
    assert!(
        !ws.drain_ui_requests()
            .iter()
            .any(|r| matches!(r, UiRequest::Timestamps(_)))
    );
}

#[test]
fn hex_preview_uses_the_cursor_and_preserves_the_selection_and_file() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let bytes = left.file("bytes.bin", "abc");
    let other = left.file("other.txt", "other");
    let mut ws = workspace(&left, &right);
    ws.left.toggle_select(other.clone());
    ws.left.focus_child("bytes.bin".into());
    ws.execute(Command::ViewHex);
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::HexPreview(bytes.clone())]
    );
    assert!(ws.left.is_selected(&other));
    assert_eq!(std::fs::read(bytes).unwrap(), b"abc");
}

#[test]
fn excluded_batch_target_is_untouched_and_still_blocks_destination_collisions() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("a.txt", "excluded payload");
    left.file("b.txt", "included payload");
    let mut ws = workspace(&left, &right);
    ws.left.select_all();
    let mut context = ws.batch_rename_context().unwrap();
    context.targets.retain(|name| name == "b.txt");
    let collision = crate::rename::RenameRule {
        find: "b".into(),
        replace: "a".into(),
        ..Default::default()
    };
    assert!(ws.apply_batch_rename_in(&context, &collision).is_err());
    assert_eq!(
        std::fs::read(left.path().join("a.txt")).unwrap(),
        b"excluded payload"
    );
    let rule = crate::rename::RenameRule {
        prefix: "new-".into(),
        ..Default::default()
    };
    assert_eq!(ws.apply_batch_rename_in(&context, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read(left.path().join("new-b.txt")).unwrap(),
        b"included payload"
    );
    assert_eq!(
        std::fs::read(left.path().join("a.txt")).unwrap(),
        b"excluded payload"
    );
    let _ = ws.perform_undo(|| {});
    assert_eq!(
        std::fs::read(left.path().join("b.txt")).unwrap(),
        b"included payload"
    );
    assert!(left.path().join("a.txt").exists());
}

#[test]
fn camera_counter_batch_rename_rejects_stale_metadata_and_applies_grouped_plan() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let a = left.file("a.jpg", "camera A first");
    left.file("b.jpg", "camera B first");
    left.file("c.jpg", "camera A second");
    let mut ws = workspace(&left, &right);
    ws.left.select_all();
    let mut context = ws.batch_rename_context().unwrap();
    context.targets = ["a.jpg", "b.jpg", "c.jpg"].map(String::from).to_vec();
    for (name, model) in [("a.jpg", "A"), ("b.jpg", "B"), ("c.jpg", "a")] {
        let entry = ws
            .left
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .unwrap();
        context.camera_models.insert(name.into(), model.into());
        context.photo_bindings.insert(
            name.into(),
            crate::image_metadata::Identity::from_entry(entry).unwrap(),
        );
    }
    let rule = crate::rename::RenameRule {
        numbering: Some(crate::rename::Numbering {
            start: 1,
            step: 1,
            pad: 0,
        }),
        number_by_camera: true,
        ..Default::default()
    };
    let original_binding = context.photo_bindings.remove("a.jpg").unwrap();
    let error = ws.apply_batch_rename_in(&context, &rule).unwrap_err();
    assert!(error.contains("Camera models are stale"));
    assert!(a.exists());

    context
        .photo_bindings
        .insert("a.jpg".into(), original_binding);
    assert_eq!(ws.apply_batch_rename_in(&context, &rule).unwrap(), 3);
    for (name, payload) in [
        ("a1.jpg", "camera A first"),
        ("b1.jpg", "camera B first"),
        ("c2.jpg", "camera A second"),
    ] {
        assert_eq!(
            std::fs::read_to_string(left.path().join(name)).unwrap(),
            payload
        );
    }
}

#[test]
fn reordered_batch_targets_apply_counter_mapping_and_preserve_undo_redo() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("photo.txt", "photo payload");
    left.file("notes.md", "notes payload");
    let mut ws = workspace(&left, &right);
    ws.left.select_all();
    let mut context = ws.batch_rename_context().unwrap();
    context.targets = vec!["notes.md".into(), "photo.txt".into()];
    let rule = crate::rename::RenameRule {
        numbering: Some(crate::rename::Numbering {
            start: 1,
            step: 1,
            pad: 2,
        }),
        number_position: crate::rename::NumberPosition::CounterOnly,
        ..Default::default()
    };
    assert_eq!(ws.apply_batch_rename_in(&context, &rule).unwrap(), 2);
    assert_eq!(
        std::fs::read(left.path().join("01.md")).unwrap(),
        b"notes payload"
    );
    assert_eq!(
        std::fs::read(left.path().join("02.txt")).unwrap(),
        b"photo payload"
    );
    let _ = ws.perform_undo(|| {});
    assert_eq!(
        std::fs::read(left.path().join("notes.md")).unwrap(),
        b"notes payload"
    );
    assert!(left.path().join("photo.txt").exists());
    let _ = ws.perform_redo(|| {});
    assert!(left.path().join("01.md").exists());
    assert!(left.path().join("02.txt").exists());
}

#[test]
fn replacement_chain_rename_preserves_bytes_undo_redo_and_blocks_partial_expansion() {
    use crate::rename::{RenameRule, ReplacementPair};
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("old-old.txt", "original payload");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(left.path().join("old-old.txt"));
    let rule = RenameRule {
        find: "old".into(),
        replace: "tmp".into(),
        extra_replacements: vec![ReplacementPair {
            find: "tmp".into(),
            replace: "final".into(),
        }],
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read(left.path().join("final-final.txt")).unwrap(),
        b"original payload"
    );
    let _ = ws.perform_undo(|| {});
    assert!(left.path().join("old-old.txt").is_file());
    let _ = ws.perform_redo(|| {});
    assert!(left.path().join("final-final.txt").is_file());
    let _ = ws.perform_undo(|| {});
    left.file("final-final.txt", "collision payload");
    ws.left.refresh();
    ws.left.select_path(left.path().join("old-old.txt"));
    assert!(apply_batch_rename(&mut ws, &rule).is_err());
    assert_eq!(
        std::fs::read(left.path().join("final-final.txt")).unwrap(),
        b"collision payload"
    );
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("a.txt", "a payload");
    left.file("keep.txt", "keep payload");
    let mut ws = workspace(&left, &right);
    ws.left.select_all();
    let rule = RenameRule {
        prefix: "P-".into(),
        extra_replacements: vec![
            ReplacementPair {
                find: "a".into(),
                replace: "a".repeat(1024),
            },
            ReplacementPair {
                find: "a".into(),
                replace: "a".repeat(1024),
            },
        ],
        ..Default::default()
    };
    assert!(
        apply_batch_rename(&mut ws, &rule)
            .unwrap_err()
            .contains("64 KiB")
    );
    assert_eq!(
        std::fs::read(left.path().join("keep.txt")).unwrap(),
        b"keep payload"
    );
    assert!(!left.path().join("P-keep.txt").exists());
    assert!(left.path().join("a.txt").is_file());
}

#[test]
fn targeted_batch_rename_preserves_bytes_and_undo_redo_and_refuses_collisions() {
    use crate::rename::{RenameRule, ReplaceTarget};
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("txt-item.txt", "unchanged file bytes");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(left.path().join("txt-item.txt"));
    let rule = RenameRule {
        find: "txt".into(),
        replace: "log".into(),
        replace_target: ReplaceTarget::Extension,
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read(left.path().join("txt-item.log")).unwrap(),
        b"unchanged file bytes"
    );
    assert!(!left.path().join("log-item.log").exists());
    let _ = ws.perform_undo(|| {});
    assert!(left.path().join("txt-item.txt").is_file());
    let _ = ws.perform_redo(|| {});
    assert!(left.path().join("txt-item.log").is_file());
    let _ = ws.perform_undo(|| {});
    left.file("txt-item.log", "must survive collision");
    ws.left.refresh();
    ws.left.select_path(left.path().join("txt-item.txt"));
    assert!(apply_batch_rename(&mut ws, &rule).is_err());
    assert_eq!(
        std::fs::read(left.path().join("txt-item.log")).unwrap(),
        b"must survive collision"
    );
    assert!(left.path().join("txt-item.txt").is_file());
}

#[test]
fn matching_options_batch_rename_changes_only_first_casefolded_match_and_is_undoable() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("TXT-TXT.txt", "payload");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(left.path().join("TXT-TXT.txt"));
    let rule = crate::rename::RenameRule {
        find: "txt".into(),
        replace: "doc".into(),
        ignore_case: true,
        first_only: true,
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read(left.path().join("doc-TXT.txt")).unwrap(),
        b"payload"
    );
    assert!(!left.path().join("doc-doc.doc").exists());
    let _ = ws.perform_undo(|| {});
    assert!(left.path().join("TXT-TXT.txt").is_file());
    let _ = ws.perform_redo(|| {});
    assert!(left.path().join("doc-TXT.txt").is_file());
}

#[test]
fn capitalization_batch_rename_preserves_content_and_undo_redo() {
    for (case, target) in [
        (crate::rename::CaseMode::Capitalize, "Hello world.TXT"),
        (crate::rename::CaseMode::TitleWords, "Hello World.TXT"),
    ] {
        let (left, right) = (TempDir::new(), TempDir::new());
        left.file("hELLO wORLD.TXT", "payload");
        let mut ws = workspace(&left, &right);
        ws.left.select_path(left.path().join("hELLO wORLD.TXT"));
        let rule = crate::rename::RenameRule {
            case,
            ..Default::default()
        };
        assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);
        assert_eq!(std::fs::read(left.path().join(target)).unwrap(), b"payload");
        let _ = ws.perform_undo(|| {});
        assert!(left.path().join("hELLO wORLD.TXT").is_file());
        let _ = ws.perform_redo(|| {});
        assert!(left.path().join(target).is_file());
    }
}

#[test]
fn selection_group_commands_compose_without_changing_the_other_pane() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("a.txt", "a");
    left.file("b.TXT", "b");
    left.file("c.bin", "c");
    let folder = left.dir("folder.txt");
    right.file("untouched.txt", "right");
    let mut ws = workspace(&left, &right);
    ws.right.toggle_select(right.path().join("untouched.txt"));
    ws.left.focus_child("a.txt".into());
    let cursor = ws.left.cursor_entry().unwrap().path.clone();
    ws.execute(Command::SelectVisibleFiles);
    assert_eq!(ws.left.selected_count(), 3);
    assert!(!ws.left.is_selected(&folder));
    ws.execute(Command::DeselectLikeCursor);
    assert_eq!(ws.left.selected_count(), 1);
    assert!(ws.left.is_selected(&left.path().join("c.bin")));
    ws.execute(Command::SelectVisibleFolders);
    assert_eq!(ws.left.selected_count(), 2);
    assert!(ws.left.is_selected(&folder));
    assert_eq!(ws.left.cursor_entry().unwrap().path, cursor);
    assert_eq!(ws.right.selected_count(), 1);
    assert!(ws.right.is_selected(&right.path().join("untouched.txt")));
    ws.left.focus_child("folder.txt".into());
    assert!(
        !crate::command::availability(Command::DeselectLikeCursor, &ws.command_context()).enabled
    );
    ws.execute(Command::DeselectLikeCursor);
    assert_eq!(ws.left.selected_count(), 2);
}

#[test]
fn extension_case_only_rename_is_undoable_and_keeps_payload() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("Photo.JPG", "payload");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(left.path().join("Photo.JPG"));
    let rule = crate::rename::RenameRule {
        extension_case: crate::rename::ExtensionCase::Lower,
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read(left.path().join("Photo.jpg")).unwrap(),
        b"payload"
    );
    ws.left.refresh();
    assert!(
        ws.left
            .entries()
            .iter()
            .any(|entry| entry.name == "Photo.jpg")
    );
    let _ = ws.perform_undo(|| {});
    ws.left.refresh();
    assert!(
        ws.left
            .entries()
            .iter()
            .any(|entry| entry.name == "Photo.JPG")
    );
    let _ = ws.perform_redo(|| {});
    ws.left.refresh();
    assert!(
        ws.left
            .entries()
            .iter()
            .any(|entry| entry.name == "Photo.jpg")
    );
    assert_eq!(
        std::fs::read(left.path().join("Photo.jpg")).unwrap(),
        b"payload"
    );
}

#[test]
fn signed_numbering_renames_a_sequence_and_undo_redo_preserve_bytes() {
    let (left, right) = (TempDir::new(), TempDir::new());
    for name in ["a.txt", "b.txt", "c.txt"] {
        left.file(name, name);
    }
    let mut ws = workspace(&left, &right);
    for name in ["a.txt", "b.txt", "c.txt"] {
        ws.left.select_path(left.path().join(name));
    }
    let rule = crate::rename::RenameRule {
        numbering: Some(crate::rename::Numbering {
            start: 1,
            step: -1,
            pad: 2,
        }),
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 3);
    for (old, new) in [
        ("a.txt", "a01.txt"),
        ("b.txt", "b00.txt"),
        ("c.txt", "c-1.txt"),
    ] {
        assert!(!left.path().join(old).exists());
        assert_eq!(
            std::fs::read(left.path().join(new)).unwrap(),
            old.as_bytes()
        );
    }
    let _ = ws.perform_undo(|| {});
    for name in ["a.txt", "b.txt", "c.txt"] {
        assert_eq!(
            std::fs::read(left.path().join(name)).unwrap(),
            name.as_bytes()
        );
    }
    let _ = ws.perform_redo(|| {});
    assert_eq!(
        std::fs::read(left.path().join("c-1.txt")).unwrap(),
        b"c.txt"
    );
}

#[test]
fn open_folder_other_pane_preserves_source_and_destination_back_history() {
    for side in [ActivePanel::Left, ActivePanel::Right] {
        let (left, right) = (TempDir::new(), TempDir::new());
        left.dir("child");
        right.dir("child");
        left.file("selected.txt", "left");
        right.file("selected.txt", "right");
        let mut ws = workspace(&left, &right);
        ws.active = side;
        ws.nav_lock = true;
        let original_source = ws.active_panel_ref().current_path.clone();
        let original_target = ws.inactive_panel().current_path.clone();
        ws.active_panel().focus_child("selected.txt".into());
        ws.execute(Command::TogglePreview);
        assert!(ws.inactive_panel().preview.is_some());
        ws.active_panel()
            .select_path(original_source.join("selected.txt"));
        ws.active_panel().set_search_query("child");
        ws.active_panel().focus_child("child".into());
        let source_cursor = ws.active_panel_ref().cursor_entry().unwrap().path.clone();
        ws.execute(Command::OpenFolderOtherPane);
        assert_eq!(ws.active, side);
        assert_eq!(ws.active_panel_ref().current_path, original_source);
        assert_eq!(ws.active_panel_ref().search_query(), "child");
        assert_eq!(
            ws.active_panel_ref().cursor_entry().unwrap().path,
            source_cursor
        );
        assert!(
            ws.active_panel_ref()
                .is_selected(&original_source.join("selected.txt"))
        );
        assert_eq!(
            ws.inactive_panel().current_path,
            original_source.join("child")
        );
        assert!(ws.inactive_panel().preview.is_none());
        assert!(ws.nav_lock);
        ws.active = side.other();
        ws.execute(Command::JumpBack);
        assert_eq!(ws.active_panel_ref().current_path, original_target);
        ws.execute(Command::JumpForward);
        assert_eq!(
            ws.active_panel_ref().current_path,
            original_source.join("child")
        );
    }
}

#[test]
fn open_folder_other_pane_requires_a_directory_and_closed_confirmation() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.dir("child");
    left.file("file.txt", "untouched");
    let mut ws = workspace(&left, &right);
    let target = ws.right.current_path.clone();
    ws.left.focus_child("file.txt".into());
    assert!(
        !crate::command::availability(Command::OpenFolderOtherPane, &ws.command_context()).enabled
    );
    ws.execute(Command::OpenFolderOtherPane);
    assert_eq!(ws.right.current_path, target);
    ws.left.set_cursor(0);
    ws.execute(Command::OpenFolderOtherPane);
    assert_eq!(ws.right.current_path, target);
    ws.left.focus_child("child".into());
    assert!(
        crate::command::availability(Command::OpenFolderOtherPane, &ws.command_context()).enabled
    );
    ws.execute(Command::RequestDelete);
    assert!(ws.pending_op.is_some());
    assert!(
        !crate::command::availability(Command::OpenFolderOtherPane, &ws.command_context()).enabled
    );
    ws.execute(Command::OpenFolderOtherPane);
    assert_eq!(ws.right.current_path, target);
    assert!(left.path().join("child").is_dir());
}

#[test]
fn open_folder_other_pane_works_at_tab_capacity_and_preserves_inactive_tabs() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.dir("child");
    let mut ws = workspace(&left, &right);
    for side in [ActivePanel::Left, ActivePanel::Right] {
        for _ in 1..crate::workspace::tabs::MAX_TABS {
            assert!(ws.new_background_tab(side, right.path().to_path_buf()));
        }
    }
    ws.left.focus_child("child".into());
    let before = ws.tab_snapshot(ActivePanel::Right);
    let source = ws.tab_snapshot(ActivePanel::Left);
    assert!(
        crate::command::availability(Command::OpenFolderOtherPane, &ws.command_context()).enabled
    );
    ws.execute(Command::OpenFolderOtherPane);
    let after = ws.tab_snapshot(ActivePanel::Right);
    assert_eq!(after.active, before.active);
    assert_eq!(after.entries.len(), before.entries.len());
    for index in 0..before.entries.len() {
        if index != before.active {
            assert_eq!(after.entries[index], before.entries[index]);
        }
    }
    assert_eq!(after.entries[after.active].path, left.path().join("child"));
    assert_eq!(ws.tab_snapshot(ActivePanel::Left), source);
}

#[test]
fn home_and_root_commands_keep_other_pane_and_restore_back_history() {
    for side in [ActivePanel::Left, ActivePanel::Right] {
        for command in [Command::GoHome, Command::GoRoot] {
            let (left, right) = (TempDir::new(), TempDir::new());
            left.file("keep.txt", "left");
            right.file("keep.txt", "right");
            let mut ws = workspace(&left, &right);
            ws.active = side;
            ws.nav_lock = true;
            let original = ws.active_panel_ref().current_path.clone();
            let opposite = ws.inactive_panel().current_path.clone();
            ws.active_panel().set_search_query("keep");
            ws.active_panel().focus_child("keep.txt".into());
            ws.active_panel().select_path(original.join("keep.txt"));
            let target = if command == Command::GoHome {
                dirs::home_dir().unwrap()
            } else {
                original.ancestors().last().unwrap().to_path_buf()
            };
            ws.execute(command);
            assert_eq!(ws.active, side);
            assert_eq!(ws.active_panel_ref().current_path, target);
            assert_eq!(ws.inactive_panel().current_path, opposite);
            assert!(ws.nav_lock);
            ws.execute(Command::JumpBack);
            assert_eq!(ws.active_panel_ref().current_path, original);
            assert_eq!(ws.active_panel_ref().search_query(), "keep");
            assert_eq!(
                ws.active_panel_ref().cursor_entry().unwrap().name,
                "keep.txt"
            );
            assert!(
                ws.active_panel_ref()
                    .is_selected(&original.join("keep.txt"))
            );
        }
    }
}

#[test]
fn home_and_root_commands_respect_confirmation_and_leave_tabs_intact() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("keep.txt", "payload");
    let mut ws = workspace(&left, &right);
    for side in [ActivePanel::Left, ActivePanel::Right] {
        for _ in 1..crate::workspace::tabs::MAX_TABS {
            assert!(ws.new_background_tab(side, right.path().to_path_buf()));
        }
    }
    ws.left.focus_child("keep.txt".into());
    ws.execute(Command::RequestDelete);
    assert!(ws.pending_op.is_some());
    let before = ws.tab_snapshot(ActivePanel::Left);
    let other = ws.tab_snapshot(ActivePanel::Right);
    for command in [Command::GoHome, Command::GoRoot] {
        assert!(!crate::command::availability(command, &ws.command_context()).enabled);
        ws.execute(command);
        assert_eq!(ws.tab_snapshot(ActivePanel::Left), before);
        assert_eq!(ws.tab_snapshot(ActivePanel::Right), other);
    }
    ws.dismiss_pending_op();
    for command in [Command::GoHome, Command::GoRoot] {
        assert!(crate::command::availability(command, &ws.command_context()).enabled);
        ws.execute(command);
        let after = ws.tab_snapshot(ActivePanel::Left);
        assert_eq!(after.active, before.active);
        assert_eq!(after.entries.len(), before.entries.len());
        for i in 0..before.entries.len() {
            if i != before.active {
                assert_eq!(after.entries[i], before.entries[i]);
            }
        }
        assert_eq!(ws.tab_snapshot(ActivePanel::Right), other);
        ws.execute(Command::JumpBack);
    }
    assert_eq!(
        std::fs::read(left.path().join("keep.txt")).unwrap(),
        b"payload"
    );
}

#[test]
fn number_position_before_name_preserves_payloads_and_undo_redo() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("a.txt", "first");
    left.file("b.txt", "second");
    let mut ws = workspace(&left, &right);
    for name in ["a.txt", "b.txt"] {
        ws.left.select_path(left.path().join(name));
    }
    let rule = crate::rename::RenameRule {
        prefix: "_".into(),
        suffix: "_x".into(),
        number_position: crate::rename::NumberPosition::BeforeName,
        numbering: Some(crate::rename::Numbering {
            start: 2,
            step: -1,
            pad: 2,
        }),
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 2);
    assert_eq!(
        std::fs::read(left.path().join("02_a_x.txt")).unwrap(),
        b"first"
    );
    assert_eq!(
        std::fs::read(left.path().join("01_b_x.txt")).unwrap(),
        b"second"
    );
    let _ = ws.perform_undo(|| {});
    assert_eq!(std::fs::read(left.path().join("a.txt")).unwrap(), b"first");
    assert_eq!(std::fs::read(left.path().join("b.txt")).unwrap(), b"second");
    let _ = ws.perform_redo(|| {});
    assert_eq!(
        std::fs::read(left.path().join("02_a_x.txt")).unwrap(),
        b"first"
    );
    assert_eq!(
        std::fs::read(left.path().join("01_b_x.txt")).unwrap(),
        b"second"
    );
}

#[test]
fn copy_name_without_extension_uses_selected_paths_and_cursor_fallback_without_mutation() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("archive.tar.gz", "archive");
    left.file("Photo.JPG", "photo");
    let mut ws = workspace(&left, &right);
    ws.left.focus_child("archive.tar.gz".into());
    assert!(
        crate::command::availability(Command::CopyNameWithoutExtension, &ws.command_context())
            .enabled
    );
    ws.execute(Command::CopyNameWithoutExtension);
    assert!(ws.drain_ui_requests().into_iter().any(|request| matches!(
        request,
        UiRequest::CopyPaths(crate::clipboard::PathStyle::NameWithoutExtension)
    )));
    let entries = ws.left.selected_or_cursor().unwrap();
    assert_eq!(
        crate::clipboard::format(
            &entries
                .into_iter()
                .map(|entry| entry.path)
                .collect::<Vec<_>>(),
            crate::clipboard::PathStyle::NameWithoutExtension,
            None
        ),
        "archive.tar"
    );
    ws.left.select_path(left.path().join("Photo.JPG"));
    ws.execute(Command::CopyNameWithoutExtension);
    assert!(ws.drain_ui_requests().into_iter().any(|request| matches!(
        request,
        UiRequest::CopyPaths(crate::clipboard::PathStyle::NameWithoutExtension)
    )));
    let entries = ws.left.selected_or_cursor().unwrap();
    assert_eq!(
        crate::clipboard::format(
            &entries
                .into_iter()
                .map(|entry| entry.path)
                .collect::<Vec<_>>(),
            crate::clipboard::PathStyle::NameWithoutExtension,
            None
        ),
        "Photo"
    );
    assert_eq!(ws.left.cursor_entry().unwrap().name, "archive.tar.gz");
    assert!(ws.left.is_selected(&left.path().join("Photo.JPG")));
    assert_eq!(
        std::fs::read(left.path().join("Photo.JPG")).unwrap(),
        b"photo"
    );
    ws.left.clear_selection();
    ws.left.set_cursor(0);
    assert!(
        !crate::command::availability(Command::CopyNameWithoutExtension, &ws.command_context())
            .enabled
    );
    ws.execute(Command::CopyNameWithoutExtension);
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::CopyPaths(
            crate::clipboard::PathStyle::NameWithoutExtension
        )]
    );
    assert!(ws.left.selected_or_cursor().unwrap().is_empty());
}

#[test]
fn same_stem_commands_use_cursor_file_and_leave_other_pane_unchanged() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let pdf = left.file("report.pdf", "pdf");
    let doc = left.file("report.docx", "doc");
    let unrelated = left.file("notes.txt", "notes");
    let other = right.file("report.txt", "other");
    let mut ws = workspace(&left, &right);
    ws.right.toggle_select(other.clone());
    ws.left.toggle_select(unrelated.clone());
    ws.left.focus_child("report.pdf".into());
    for command in [Command::SelectSameStem, Command::DeselectSameStem] {
        assert!(crate::command::availability(command, &ws.command_context()).enabled);
    }
    ws.execute(Command::SelectSameStem);
    assert!(
        ws.left.is_selected(&pdf) && ws.left.is_selected(&doc) && ws.left.is_selected(&unrelated)
    );
    ws.execute(Command::DeselectSameStem);
    assert!(!ws.left.is_selected(&pdf) && !ws.left.is_selected(&doc));
    assert!(ws.left.is_selected(&unrelated) && ws.right.is_selected(&other));
    assert_eq!(ws.active, ActivePanel::Left);
    ws.left.set_cursor(0);
    for command in [Command::SelectSameStem, Command::DeselectSameStem] {
        assert!(!crate::command::availability(command, &ws.command_context()).enabled);
    }
}

#[test]
fn file_edge_commands_keep_selection_other_pane_and_repeat_target() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let a = left.file("a.txt", "a");
    let z = left.file("z.txt", "z");
    left.dir("folder");
    right.file("other.txt", "other");
    let mut ws = workspace(&left, &right);
    let other_cursor = ws.right.cursor();
    ws.execute(Command::SelectVisibleFiles);
    for command in [Command::CursorFirstFile, Command::CursorLastFile] {
        assert!(crate::command::availability(command, &ws.command_context()).enabled);
        ws.execute(command);
        assert_eq!(ws.last_command, Some(Command::SelectVisibleFiles));
    }
    assert_eq!(ws.left.cursor_entry().unwrap().path, z);
    ws.execute(Command::CursorFirstFile);
    assert_eq!(ws.left.cursor_entry().unwrap().path, a);
    assert!(ws.left.is_selected(&a) && ws.left.is_selected(&z));
    assert_eq!(ws.right.cursor(), other_cursor);
    assert_eq!(ws.active, ActivePanel::Left);
    ws.left.set_search_query("folder");
    assert!(!crate::command::availability(Command::CursorFirstFile, &ws.command_context()).enabled);
    assert!(!crate::command::availability(Command::CursorLastFile, &ws.command_context()).enabled);
}

#[test]
fn kind_inversion_commands_preserve_the_other_panel_and_gate_missing_kinds() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let file = left.file("a.txt", "a");
    let folder = left.dir("folder");
    let other = right.file("other.txt", "other");
    let mut ws = workspace(&left, &right);
    ws.right.toggle_select(other.clone());
    ws.left.toggle_select(folder.clone());
    ws.execute(Command::InvertVisibleFiles);
    assert!(ws.left.is_selected(&file) && ws.left.is_selected(&folder));
    ws.execute(Command::InvertVisibleFolders);
    assert!(ws.left.is_selected(&file) && !ws.left.is_selected(&folder));
    assert!(ws.right.is_selected(&other));
    assert_eq!(ws.active, ActivePanel::Left);
    ws.left.set_search_query("a.txt");
    assert!(
        crate::command::availability(Command::InvertVisibleFiles, &ws.command_context()).enabled
    );
    assert!(
        !crate::command::availability(Command::InvertVisibleFolders, &ws.command_context()).enabled
    );
    ws.left.set_search_query("folder");
    assert!(
        !crate::command::availability(Command::InvertVisibleFiles, &ws.command_context()).enabled
    );
    assert!(
        crate::command::availability(Command::InvertVisibleFolders, &ws.command_context()).enabled
    );
}

#[test]
fn folder_location_copy_works_without_rows_and_captures_the_dispatch_owner() {
    use crate::clipboard::PathStyle;
    for side in [ActivePanel::Left, ActivePanel::Right] {
        let temp = TempDir::new();
        let left = temp.dir("left space%#");
        let right = temp.dir("right folder");
        let mut ws = Workspace::new(left, right);
        ws.active = side;
        ws.active_panel().refresh();
        assert_eq!(ws.active_panel_ref().filtered_count(), 0);
        let path = ws.active_panel_ref().current_path.clone();
        for (command, style, label) in [
            (
                Command::CopyFolderPath,
                PathStyle::FullPath,
                "current folder path",
            ),
            (
                Command::CopyFolderUrl,
                PathStyle::FileUrl,
                "current folder URL",
            ),
        ] {
            assert!(crate::command::availability(command, &ws.command_context()).enabled);
            let revision = ws.tab_revision();
            ws.execute(command);
            ws.execute(Command::SwitchPanel);
            assert_eq!(
                ws.drain_ui_requests(),
                [UiRequest::CopyText {
                    text: crate::clipboard::format(std::slice::from_ref(&path), style, None),
                    label: label.into()
                }]
            );
            ws.execute(Command::SwitchPanel);
            assert_eq!(ws.tab_revision(), revision);
            assert!(ws.active_panel_ref().selection_is_empty());
        }
    }
}

#[test]
fn folder_location_copy_ignores_selected_file_and_filter() {
    let temp = TempDir::new();
    let selected = temp.file("file.txt", "x");
    let mut ws = Workspace::new(temp.path().into(), temp.path().into());
    ws.left.refresh();
    ws.left.replace_selection([selected.clone()]);
    ws.left.set_search_query("no matching row");
    ws.execute(Command::CopyFolderPath);
    assert_eq!(
        ws.drain_ui_requests(),
        [UiRequest::CopyText {
            text: crate::clipboard::format(
                &[temp.path().into()],
                crate::clipboard::PathStyle::FullPath,
                None
            ),
            label: "current folder path".into()
        }]
    );
    assert!(ws.left.is_selected(&selected));
    assert_eq!(ws.left.search_query(), "no matching row");
}

#[test]
fn kind_deselection_commands_have_per_kind_filtered_capabilities() {
    for side in [ActivePanel::Left, ActivePanel::Right] {
        let temp = TempDir::new();
        let file = temp.file("keep.txt", "x");
        let hidden = temp.file("hidden.txt", "x");
        let folder = temp.dir("keep-dir");
        let mut ws = Workspace::new(temp.path().into(), temp.path().into());
        ws.active = side;
        ws.active_panel().refresh();
        ws.active_panel()
            .replace_selection([file, hidden.clone(), folder.clone()]);
        ws.active_panel().set_search_query("keep");
        ws.active_panel().set_cursor(0);
        assert!(
            crate::command::availability(Command::DeselectVisibleFiles, &ws.command_context())
                .enabled
        );
        assert!(
            crate::command::availability(Command::DeselectVisibleFolders, &ws.command_context())
                .enabled
        );
        ws.execute(Command::DeselectVisibleFiles);
        assert!(
            !crate::command::availability(Command::DeselectVisibleFiles, &ws.command_context())
                .enabled
        );
        assert!(
            crate::command::availability(Command::DeselectVisibleFolders, &ws.command_context())
                .enabled
        );
        assert!(ws.active_panel_ref().is_selected(&folder));
        ws.execute(Command::DeselectVisibleFolders);
        assert!(
            !crate::command::availability(Command::DeselectVisibleFolders, &ws.command_context())
                .enabled
        );
        assert_eq!(
            ws.active_panel_ref().selected_paths(),
            &std::collections::HashSet::from([hidden])
        );
        assert_eq!(ws.active_panel_ref().cursor(), 0);
        assert_eq!(ws.active_panel_ref().search_query(), "keep");
        let other = if side == ActivePanel::Left {
            &ws.right
        } else {
            &ws.left
        };
        assert!(other.selection_is_empty());
        assert_eq!(ws.active, side);
    }
}

#[test]
fn explicit_pane_focus_is_idempotent_retains_state_and_blocks_modal_retargeting() {
    let temp = TempDir::new();
    let left_file = temp.file("left.txt", "x");
    let right = temp.dir("right");
    let right_file = temp.file("right/right.txt", "x");
    let mut ws = Workspace::new(temp.path().into(), right);
    ws.left.refresh();
    ws.right.refresh();
    ws.left.replace_selection([left_file.clone()]);
    ws.right.replace_selection([right_file]);
    ws.left.set_search_query("left");
    ws.right.set_search_query("right");
    let left_tabs = ws.tab_snapshot(ActivePanel::Left);
    let right_tabs = ws.tab_snapshot(ActivePanel::Right);
    let revision = ws.tab_revision();
    ws.last_command = Some(Command::SortByName);
    for (command, target) in [
        (Command::FocusRightPanel, ActivePanel::Right),
        (Command::FocusLeftPanel, ActivePanel::Left),
    ] {
        assert!(crate::command::availability(command, &ws.command_context()).enabled);
        ws.execute(command);
        assert_eq!(ws.active, target);
        assert!(!crate::command::availability(command, &ws.command_context()).enabled);
        ws.execute(command);
        assert_eq!(ws.active, target);
        assert_eq!(ws.last_command, Some(Command::SortByName));
    }
    assert_eq!(ws.tab_snapshot(ActivePanel::Left), left_tabs);
    assert_eq!(ws.tab_snapshot(ActivePanel::Right), right_tabs);
    assert_eq!(ws.tab_revision(), revision);
    assert!(ws.left.is_selected(&left_file));
    assert_eq!(ws.right.selected_count(), 1);
    assert_eq!(ws.left.search_query(), "left");
    assert_eq!(ws.right.search_query(), "right");
    for start in [ActivePanel::Left, ActivePanel::Right] {
        ws.active = start;
        ws.emit_ui_request(UiRequest::Rename(left_file.clone()));
        ws.execute(Command::FocusLeftPanel);
        ws.execute(Command::FocusRightPanel);
        assert_eq!(ws.active, start);
        ws.drain_ui_requests();
    }
}

#[test]
fn equalizing_panes_both_directions_keeps_source_and_destination_back_state() {
    for side in [ActivePanel::Left, ActivePanel::Right] {
        for command in [Command::EqualizePanels, Command::MatchOtherPane] {
            let left = TempDir::new();
            let right = TempDir::new();
            left.file("keep.txt", "left");
            right.file("keep.txt", "right");
            let mut ws = workspace(&left, &right);
            ws.active = side;
            ws.left.replace_selection([left.path().join("keep.txt")]);
            ws.right.replace_selection([right.path().join("keep.txt")]);
            ws.left.set_search_query("keep");
            ws.right.set_search_query("keep");
            let destination = if command == Command::MatchOtherPane {
                side
            } else {
                side.other()
            };
            let source = destination.other();
            let source_before = ws.tab_snapshot(source);
            let old_destination = ws.tab_snapshot(destination).entries[0].path.clone();
            let expected = source_before.entries[0].path.clone();
            assert!(crate::command::availability(command, &ws.command_context()).enabled);
            ws.execute(command);
            assert_eq!(ws.active, side);
            assert_eq!(ws.tab_snapshot(source), source_before);
            assert_eq!(ws.tab_snapshot(destination).entries[0].path, expected);
            assert!(!crate::command::availability(command, &ws.command_context()).enabled);
            ws.execute(command);
            let destination_panel = if destination == ActivePanel::Left {
                &mut ws.left
            } else {
                &mut ws.right
            };
            destination_panel.refresh();
            destination_panel.go_back();
            destination_panel.refresh();
            assert_eq!(destination_panel.current_path, old_destination);
            assert_eq!(destination_panel.search_query(), "keep");
            assert!(destination_panel.is_selected(&old_destination.join("keep.txt")));
            destination_panel.go_forward();
            assert_eq!(destination_panel.current_path, expected);
        }
    }
}

#[test]
fn equalizing_either_direction_cannot_retarget_an_open_modal() {
    let left = TempDir::new();
    let right = TempDir::new();
    let file = left.file("keep.txt", "x");
    let mut ws = workspace(&left, &right);
    for side in [ActivePanel::Left, ActivePanel::Right] {
        ws.active = side;
        let before_left = ws.tab_snapshot(ActivePanel::Left);
        let before_right = ws.tab_snapshot(ActivePanel::Right);
        ws.emit_ui_request(UiRequest::Rename(file.clone()));
        for command in [Command::EqualizePanels, Command::MatchOtherPane] {
            ws.execute(command);
            assert_eq!(ws.tab_snapshot(ActivePanel::Left), before_left);
            assert_eq!(ws.tab_snapshot(ActivePanel::Right), before_right);
            assert_eq!(ws.active, side);
        }
        ws.drain_ui_requests();
    }
}

#[test]
fn selected_navigation_commands_gate_each_direction_and_preserve_repeat_and_other_pane() {
    for side in [ActivePanel::Left, ActivePanel::Right] {
        let temp = TempDir::new();
        let a = temp.file("a.txt", "x");
        temp.file("b.txt", "x");
        let c = temp.file("c.txt", "x");
        let mut ws = Workspace::new(temp.path().into(), temp.path().into());
        ws.active = side;
        ws.active_panel().refresh();
        ws.active_panel().replace_selection([a.clone(), c.clone()]);
        ws.active_panel().set_cursor(0);
        ws.last_command = Some(Command::ReverseSort);
        let other_cursor = ws.inactive_panel().cursor();
        let other_tabs = ws.tab_snapshot(side.other());
        assert!(
            crate::command::availability(Command::CursorNextSelected, &ws.command_context())
                .enabled
        );
        assert!(
            !crate::command::availability(Command::CursorPreviousSelected, &ws.command_context())
                .enabled
        );
        ws.execute(Command::CursorNextSelected);
        assert_eq!(ws.active_panel_ref().cursor_entry().unwrap().path, a);
        ws.execute(Command::CursorNextSelected);
        assert_eq!(ws.active_panel_ref().cursor_entry().unwrap().path, c);
        assert!(
            !crate::command::availability(Command::CursorNextSelected, &ws.command_context())
                .enabled
        );
        assert!(
            crate::command::availability(Command::CursorPreviousSelected, &ws.command_context())
                .enabled
        );
        ws.execute(Command::CursorPreviousSelected);
        assert_eq!(ws.active_panel_ref().cursor_entry().unwrap().path, a);
        assert_eq!(ws.active_panel_ref().selected_count(), 2);
        assert_eq!(ws.last_command, Some(Command::ReverseSort));
        assert_eq!(ws.inactive_panel().cursor(), other_cursor);
        assert_eq!(ws.tab_snapshot(side.other()), other_tabs);
        assert_eq!(ws.active, side);
        ws.emit_ui_request(UiRequest::Rename(a));
        ws.execute(Command::CursorNextSelected);
        assert_eq!(ws.active_panel_ref().cursor(), 1);
        ws.drain_ui_requests();
        ws.active_panel().set_search_query("b.txt");
        assert!(
            !crate::command::availability(Command::CursorNextSelected, &ws.command_context())
                .enabled
        );
        assert!(
            !crate::command::availability(Command::CursorPreviousSelected, &ws.command_context())
                .enabled
        );
    }
}

#[test]
fn filtered_clear_and_stationary_toggle_commands_preserve_cursor_and_other_pane() {
    for side in [ActivePanel::Left, ActivePanel::Right] {
        let temp = TempDir::new();
        let visible = temp.file("keep.txt", "x");
        let hidden = temp.file("hidden.txt", "x");
        temp.dir("keep-dir");
        let mut ws = Workspace::new(temp.path().into(), temp.path().into());
        ws.active = side;
        ws.active_panel().refresh();
        ws.active_panel().replace_selection([hidden.clone()]);
        ws.active_panel().set_search_query("keep");
        assert!(
            !crate::command::availability(Command::ClearVisibleSelection, &ws.command_context())
                .enabled
        );
        ws.active_panel().focus_child("keep.txt".into());
        let cursor = ws.active_panel_ref().cursor();
        ws.last_command = Some(Command::ReverseSort);
        ws.execute(Command::ToggleSelectHere);
        assert!(ws.active_panel_ref().is_selected(&visible));
        assert_eq!(ws.active_panel_ref().cursor(), cursor);
        assert_eq!(ws.last_command, Some(Command::ReverseSort));
        ws.execute(Command::ToggleSelectHere);
        assert!(!ws.active_panel_ref().is_selected(&visible));
        assert_eq!(ws.active_panel_ref().cursor(), cursor);
        ws.execute(Command::ToggleSelectHere);
        assert!(
            crate::command::availability(Command::ClearVisibleSelection, &ws.command_context())
                .enabled
        );
        ws.execute(Command::ClearVisibleSelection);
        assert_eq!(
            ws.active_panel_ref().selected_paths(),
            &std::collections::HashSet::from([hidden])
        );
        assert_eq!(ws.active_panel_ref().cursor(), cursor);
        assert_eq!(ws.active_panel_ref().search_query(), "keep");
        ws.active_panel().set_cursor(0);
        assert!(
            !crate::command::availability(Command::ToggleSelectHere, &ws.command_context()).enabled
        );
        let picks = ws.active_panel_ref().selected_paths().clone();
        ws.execute(Command::ToggleSelectHere);
        assert_eq!(ws.active_panel_ref().cursor(), 0);
        assert_eq!(ws.active_panel_ref().selected_paths(), &picks);
        assert!(ws.inactive_panel().selection_is_empty());
        assert_eq!(ws.active, side);
    }
}

#[test]
fn folder_selection_clear_keeps_elsewhere_saved_memory_and_other_pane() {
    for side in [ActivePanel::Left, ActivePanel::Right] {
        let temp = TempDir::new();
        let local = temp.file("hidden.txt", "x");
        let elsewhere = temp.file("other/elsewhere.txt", "x");
        let mut ws = Workspace::new(temp.path().into(), temp.path().into());
        ws.active = side;
        ws.active_panel().navigate_to(temp.path().join("other"));
        ws.active_panel().refresh();
        ws.active_panel().replace_selection([elsewhere]);
        ws.active_panel().navigate_to(temp.path().into());
        ws.active_panel().refresh();
        ws.active_panel().replace_selection([local.clone()]);
        ws.active_panel().save_selection();
        ws.active_panel().set_search_query("no match");
        let cursor = ws.active_panel_ref().cursor();
        assert!(
            !crate::command::availability(Command::ClearVisibleSelection, &ws.command_context())
                .enabled
        );
        assert!(
            crate::command::availability(Command::ClearFolderSelection, &ws.command_context())
                .enabled
        );
        ws.execute(Command::ClearFolderSelection);
        assert!(ws.active_panel_ref().selection_is_empty());
        assert_eq!(ws.active_panel_ref().selected_elsewhere_count(), 1);
        assert!(
            !crate::command::availability(Command::ClearFolderSelection, &ws.command_context())
                .enabled
        );
        assert_eq!(ws.active_panel_ref().cursor(), cursor);
        assert_eq!(ws.active_panel_ref().search_query(), "no match");
        assert!(ws.inactive_panel().selection_is_empty());
        assert_eq!(ws.active, side);
        ws.execute(Command::RestoreSelection);
        assert!(ws.active_panel_ref().is_selected(&local));
        assert_eq!(ws.active_panel_ref().selected_elsewhere_count(), 1);
    }
}

#[test]
fn removal_range_rename_preserves_payload_undo_redo_and_blocks_sibling_collision() {
    use crate::rename::{RemoveRange, RenameRule};
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("prefix-report.txt", "retained payload");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(left.path().join("prefix-report.txt"));
    let rule = RenameRule {
        remove_range: Some(RemoveRange {
            offset: 0,
            count: 7,
            from_end: false,
        }),
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read(left.path().join("report.txt")).unwrap(),
        b"retained payload"
    );
    let _ = ws.perform_undo(|| {});
    assert!(left.path().join("prefix-report.txt").is_file());
    let _ = ws.perform_redo(|| {});
    assert!(left.path().join("report.txt").is_file());
    let _ = ws.perform_undo(|| {});
    left.file("report.txt", "sibling payload");
    ws.left.refresh();
    ws.left.select_path(left.path().join("prefix-report.txt"));
    assert!(apply_batch_rename(&mut ws, &rule).is_err());
    assert_eq!(
        std::fs::read(left.path().join("prefix-report.txt")).unwrap(),
        b"retained payload"
    );
    assert_eq!(
        std::fs::read(left.path().join("report.txt")).unwrap(),
        b"sibling payload"
    );
}

#[test]
fn positional_insertion_preserves_payload_undo_redo_and_refuses_sibling_collision() {
    use crate::rename::{InsertText, RenameRule};
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("prefix-report.txt", "retained payload");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(left.path().join("prefix-report.txt"));
    let rule = RenameRule {
        insert_text: Some(InsertText {
            text: "2026-".into(),
            offset: 7,
            from_end: false,
            overwrite: false,
        }),
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read(left.path().join("prefix-2026-report.txt")).unwrap(),
        b"retained payload"
    );
    let _ = ws.perform_undo(|| {});
    assert!(left.path().join("prefix-report.txt").is_file());
    let _ = ws.perform_redo(|| {});
    assert!(left.path().join("prefix-2026-report.txt").is_file());
    let _ = ws.perform_undo(|| {});
    left.file("prefix-2026-report.txt", "sibling payload");
    ws.left.refresh();
    ws.left.select_path(left.path().join("prefix-report.txt"));
    assert!(apply_batch_rename(&mut ws, &rule).is_err());
    assert_eq!(
        std::fs::read(left.path().join("prefix-report.txt")).unwrap(),
        b"retained payload"
    );
    assert_eq!(
        std::fs::read(left.path().join("prefix-2026-report.txt")).unwrap(),
        b"sibling payload"
    );
}

#[test]
fn extension_character_edit_preserves_payload_undo_redo_and_refuses_collision() {
    use crate::rename::{CharacterTarget, InsertText, RenameRule};
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("report.txt", "retained payload");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(left.path().join("report.txt"));
    let rule = RenameRule {
        character_target: CharacterTarget::Extension,
        insert_text: Some(InsertText {
            text: "pre_".into(),
            offset: 0,
            from_end: false,
            overwrite: false,
        }),
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read(left.path().join("report.pre_txt")).unwrap(),
        b"retained payload"
    );
    let _ = ws.perform_undo(|| {});
    assert!(left.path().join("report.txt").is_file());
    let _ = ws.perform_redo(|| {});
    assert!(left.path().join("report.pre_txt").is_file());
    let _ = ws.perform_undo(|| {});
    left.file("report.pre_txt", "sibling payload");
    ws.left.refresh();
    ws.left.select_path(left.path().join("report.txt"));
    assert!(apply_batch_rename(&mut ws, &rule).is_err());
    assert_eq!(
        std::fs::read(left.path().join("report.txt")).unwrap(),
        b"retained payload"
    );
    assert_eq!(
        std::fs::read(left.path().join("report.pre_txt")).unwrap(),
        b"sibling payload"
    );
}

#[test]
fn letter_counter_rename_preserves_payload_undo_redo_and_refuses_collision() {
    use crate::rename::{NumberFormat, NumberPosition, Numbering, RenameRule};
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("photo.txt", "retained payload");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(left.path().join("photo.txt"));
    let rule = RenameRule {
        number_format: NumberFormat::LowerLetters,
        numbering: Some(Numbering {
            start: 27,
            step: 1,
            pad: 6,
        }),
        number_position: NumberPosition::CounterOnly,
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read(left.path().join("aa.txt")).unwrap(),
        b"retained payload"
    );
    let _ = ws.perform_undo(|| {});
    assert!(left.path().join("photo.txt").is_file());
    let _ = ws.perform_redo(|| {});
    assert!(left.path().join("aa.txt").is_file());
    let _ = ws.perform_undo(|| {});
    left.file("aa.txt", "sibling payload");
    ws.left.refresh();
    ws.left.select_path(left.path().join("photo.txt"));
    assert!(apply_batch_rename(&mut ws, &rule).is_err());
    assert_eq!(
        std::fs::read(left.path().join("photo.txt")).unwrap(),
        b"retained payload"
    );
    assert_eq!(
        std::fs::read(left.path().join("aa.txt")).unwrap(),
        b"sibling payload"
    );
}

#[test]
fn keep_range_rename_preserves_payload_undo_redo_and_refuses_collision() {
    use crate::rename::{RangeAction, RemoveRange, RenameRule};
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("IMG_20261030_raw.jpg", "retained payload");
    let mut ws = workspace(&left, &right);
    ws.left
        .select_path(left.path().join("IMG_20261030_raw.jpg"));
    let rule = RenameRule {
        range_action: RangeAction::Keep,
        remove_range: Some(RemoveRange {
            offset: 4,
            count: 8,
            from_end: false,
        }),
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read(left.path().join("20261030.jpg")).unwrap(),
        b"retained payload"
    );
    let _ = ws.perform_undo(|| {});
    assert!(left.path().join("IMG_20261030_raw.jpg").is_file());
    let _ = ws.perform_redo(|| {});
    assert!(left.path().join("20261030.jpg").is_file());
    let _ = ws.perform_undo(|| {});
    left.file("20261030.jpg", "sibling payload");
    ws.left.refresh();
    ws.left
        .select_path(left.path().join("IMG_20261030_raw.jpg"));
    assert!(apply_batch_rename(&mut ws, &rule).is_err());
    assert_eq!(
        std::fs::read(left.path().join("IMG_20261030_raw.jpg")).unwrap(),
        b"retained payload"
    );
    assert_eq!(
        std::fs::read(left.path().join("20261030.jpg")).unwrap(),
        b"sibling payload"
    );
}

#[test]
fn checksum_list_command_captures_cursor_file_and_gates_parent_row() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let manifest = left.file("list.sha256", "manifest");
    let other = left.file("other", "other");
    let mut ws = workspace(&left, &right);
    ws.left.toggle_select(other.clone());
    ws.left.focus_child("list.sha256".into());
    assert!(
        crate::command::availability(Command::VerifyChecksumList, &ws.command_context()).enabled
    );
    ws.execute(Command::VerifyChecksumList);
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::VerifyChecksumList(manifest)]
    );
    assert!(ws.left.is_selected(&other));
    ws.left.set_cursor(0);
    assert!(
        !crate::command::availability(Command::VerifyChecksumList, &ws.command_context()).enabled
    );
    ws.execute(Command::VerifyChecksumList);
    assert!(ws.drain_ui_requests().is_empty());
}

#[test]
fn favorite_sort_commands_commit_only_changes_and_keep_live_order_on_blocked_save() {
    use crate::bookmarks::FavoriteOrder;
    let (left, right) = (TempDir::new(), TempDir::new());
    let persistence = Arc::new(InjectedPersistence {
        bytes: Mutex::new(br#"{"items":[{"name":"Folder 10","path":"/p10","slot":3},{"name":"Folder 2","path":"/p2"}]}"#.to_vec()),
        commits: AtomicUsize::new(0),
    });
    let mut ws = Workspace::with_ports_and_views(
        left.path().into(),
        right.path().into(),
        [crate::panel::ViewConfig::default(); 2],
        Arc::new(TestTrashPort),
        Arc::new(TestFreeSpacePort),
        persistence.clone(),
    );
    let paths = (ws.left.current_path.clone(), ws.right.current_path.clone());
    ws.execute(Command::SortFavorites(FavoriteOrder::Name));
    assert_eq!(ws.bookmarks.items[0].path, Path::new("/p2"));
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 1);
    assert_eq!(
        crate::bookmarks::load_with(persistence.as_ref()).store,
        ws.bookmarks
    );
    ws.execute(Command::SortFavorites(FavoriteOrder::Path));
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 1);
    let before = ws.bookmarks.clone();
    let bytes = persistence.bytes.lock().unwrap().clone();
    ws.bookmark_gate
        .block(crate::persistence::LoadStatus::FutureVersion);
    assert!(ws.sort_favorites(FavoriteOrder::Slot).is_err());
    assert_eq!(ws.bookmarks, before);
    assert_eq!(*persistence.bytes.lock().unwrap(), bytes);
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 1);
    assert_eq!(
        (ws.left.current_path.clone(), ws.right.current_path.clone()),
        paths
    );
    assert_eq!(ws.bookmarks.by_slot(3).unwrap().path, Path::new("/p10"));
}

#[test]
fn bulk_favorites_append_only_visible_selected_folders_in_one_guarded_commit() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let a = left.path().join("Folder 2");
    let b = left.path().join("Folder 10");
    let first = left.path().join("Folder 1");
    let hidden = left.path().join(".hidden");
    for path in [&a, &b, &hidden, &first] {
        std::fs::create_dir(path).unwrap();
    }
    let file = left.file("plain.txt", "keep");
    let persistence = Arc::new(InjectedPersistence {
        bytes: Mutex::new(br#"{"items":[]}"#.to_vec()),
        commits: AtomicUsize::new(0),
    });
    let mut ws = Workspace::with_ports_and_views(
        left.path().into(),
        right.path().into(),
        [crate::panel::ViewConfig::default(); 2],
        Arc::new(TestTrashPort),
        Arc::new(TestFreeSpacePort),
        persistence.clone(),
    );
    ws.left.refresh();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while ws.left.entries().len() < 4 {
        assert!(std::time::Instant::now() < deadline);
        ws.left.poll_listing();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    ws.bookmarks.add("Custom label", &b);
    ws.bookmarks.assign_slot(&b, 7);
    ws.left.replace_selection([
        b.clone(),
        file.clone(),
        hidden.clone(),
        a.clone(),
        first.clone(),
    ]);
    let before = ws.bookmarks.items[0].clone();
    let selection = ws.left.selected_count();
    ws.execute(Command::BookmarkSelectedFolders);
    assert_eq!(ws.bookmarks.items.len(), 3);
    assert_eq!(ws.bookmarks.items[0], before);
    assert_eq!(ws.bookmarks.items[1].path, first);
    assert_eq!(ws.bookmarks.items[2].path, a);
    assert_eq!(ws.bookmarks.items[1].slot, None);
    assert!(!ws.bookmarks.contains(&file));
    assert!(!ws.bookmarks.contains(&hidden));
    assert_eq!(ws.left.selected_count(), selection);
    assert_eq!(ws.left.current_path, left.path());
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 1);
    assert_eq!(
        crate::bookmarks::load_with(persistence.as_ref()).store,
        ws.bookmarks
    );
    assert_eq!(ws.bookmark_selected_folders().unwrap(), 0);
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 1);
    ws.bookmarks.remove(&a);
    let prior = ws.bookmarks.clone();
    let saved = persistence.bytes.lock().unwrap().clone();
    ws.bookmark_gate
        .block(crate::persistence::LoadStatus::FutureVersion);
    assert!(ws.bookmark_selected_folders().is_err());
    assert_eq!(ws.bookmarks, prior);
    assert_eq!(*persistence.bytes.lock().unwrap(), saved);
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 1);
}

#[test]
fn bulk_favorites_invalid_label_rejects_the_entire_candidate_without_save() {
    let (left, right) = (TempDir::new(), TempDir::new());
    for name in ["A valid", "Z\ninvalid"] {
        std::fs::create_dir(left.path().join(name)).unwrap();
    }
    let persistence = Arc::new(InjectedPersistence {
        bytes: Mutex::new(br#"{"items":[]}"#.to_vec()),
        commits: AtomicUsize::new(0),
    });
    let mut ws = Workspace::with_ports_and_views(
        left.path().into(),
        right.path().into(),
        [crate::panel::ViewConfig::default(); 2],
        Arc::new(TestTrashPort),
        Arc::new(TestFreeSpacePort),
        persistence.clone(),
    );
    ws.left.refresh();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while ws.left.entries().len() < 2 {
        assert!(std::time::Instant::now() < deadline);
        ws.left.poll_listing();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    ws.left.select_all();
    assert!(ws.bookmark_selected_folders().is_err());
    assert!(ws.bookmarks.items.is_empty());
    assert_eq!(persistence.commits.load(Ordering::Relaxed), 0);
    ws.left.clear_selection();
    assert_eq!(
        ws.bookmark_selected_folders().unwrap(),
        0,
        "never use the cursor as an implicit selection"
    );
}

#[cfg(unix)]
#[test]
fn relative_symlink_command_preserves_collision_and_survives_common_root_move() {
    let root = TempDir::new();
    let left = root.path().join("left");
    let right = root.path().join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    std::fs::write(left.join("a.txt"), "source").unwrap();
    std::fs::write(right.join("a.txt"), "occupied").unwrap();
    std::fs::create_dir(left.join("folder")).unwrap();
    std::fs::write(left.join("folder/item"), "nested").unwrap();
    let mut ws = Workspace::new(left.clone(), right.clone());
    ws.left.refresh();
    ws.right.refresh();
    ws.left.select_path(left.join("a.txt"));
    ws.left.select_path(left.join("folder"));
    ws.drain_ui_requests();
    ws.execute(Command::CreateRelativeSymlink);
    assert_eq!(
        std::fs::read_link(right.join("a link 2.txt")).unwrap(),
        PathBuf::from("../left/a.txt")
    );
    assert_eq!(
        std::fs::read_link(right.join("folder")).unwrap(),
        PathBuf::from("../left/folder")
    );
    assert_eq!(
        std::fs::read_to_string(right.join("a.txt")).unwrap(),
        "occupied"
    );
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::Notice {
            message: "Created 2 relative symlinks".into(),
            error: false
        }]
    );
    // Rename the shared tree while the sources and link locations move together.
    let moved = root.path().with_extension("relative-link-moved");
    drop(ws);
    std::fs::rename(root.path(), &moved).unwrap();
    assert_eq!(
        std::fs::read_to_string(moved.join("right/a link 2.txt")).unwrap(),
        "source"
    );
    assert_eq!(
        std::fs::read_to_string(moved.join("right/folder/item")).unwrap(),
        "nested"
    );
    std::fs::rename(&moved, root.path()).unwrap();
}

#[cfg(unix)]
#[test]
fn relative_links_use_physical_parents_and_preserve_dangling_source_entry() {
    let root = TempDir::new();
    let physical = root.path().join("physical");
    let target = physical.join("nested");
    let source = root.path().join("source");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir(&source).unwrap();
    let alias = root.path().join("alias");
    std::os::unix::fs::symlink(&target, &alias).unwrap();
    std::os::unix::fs::symlink("missing", source.join("dangling")).unwrap();
    std::fs::write(source.join("file"), "x").unwrap();
    let mut ws = Workspace::new(source.clone(), alias.clone());
    ws.left.refresh();
    ws.right.refresh();
    ws.left.select_path(source.join("file"));
    ws.left.select_path(source.join("dangling"));
    let report = fileops::create_relative_symlinks(&mut ws);
    assert_eq!(report.created, 2, "{:?}", report.errors);
    assert_eq!(
        std::fs::read_link(alias.join("file")).unwrap(),
        PathBuf::from("../../source/file")
    );
    assert_eq!(std::fs::read_to_string(alias.join("file")).unwrap(), "x");
    assert_eq!(
        std::fs::read_link(alias.join("dangling")).unwrap(),
        PathBuf::from("../../source/dangling")
    );
    assert!(
        std::fs::symlink_metadata(alias.join("dangling"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(!alias.join("dangling").exists());
}

#[cfg(unix)]
#[test]
fn relative_link_command_respects_existing_mutation_block_and_capability_policy() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("item", "x");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(file.clone());
    ws.safe_state = Some(crate::operation::SafeState {
        operation_id: crate::operation::OperationId("relative-block".into()),
        reason: "review required".into(),
        paths: vec![file],
        failures: vec![],
    });
    let report = fileops::create_relative_symlinks(&mut ws);
    assert_eq!(report.created, 0);
    assert_eq!(report.errors.len(), 1);
    assert!(!r.path().join("item").exists());
}

#[cfg(unix)]
#[test]
fn follow_symlink_reveals_resolved_file_chain_and_keeps_other_pane_and_history() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let target = r.file("file.txt", "payload");
    let middle = l.path().join("middle");
    std::os::unix::fs::symlink(&target, &middle).unwrap();
    std::os::unix::fs::symlink("middle", l.path().join("entry")).unwrap();
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(row_of(&ws.left, "entry"));
    ws.left.select_path(middle);
    let right = ws.right.current_path.clone();
    assert!(crate::command::availability(Command::FollowSymlink, &ws.command_context()).enabled);
    ws.execute(Command::FollowSymlink);
    assert_eq!(
        ws.left.current_path,
        std::fs::canonicalize(r.path()).unwrap()
    );
    assert_eq!(ws.left.cursor_entry().unwrap().name, "file.txt");
    assert_eq!(ws.right.current_path, right);
    assert_eq!(std::fs::read_to_string(target).unwrap(), "payload");
    ws.execute(Command::JumpBack);
    assert_eq!(ws.left.current_path, l.path());
}

#[cfg(unix)]
#[test]
fn follow_directory_symlink_reveals_folder_and_hidden_target_clears_filters() {
    let (l, r) = (TempDir::new(), TempDir::new());
    std::fs::create_dir(r.path().join("folder")).unwrap();
    let hidden = r.file(".hidden", "secret");
    std::os::unix::fs::symlink(r.path().join("folder"), l.path().join("dirlink")).unwrap();
    std::os::unix::fs::symlink(&hidden, l.path().join("hiddenlink")).unwrap();
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(row_of(&ws.left, "dirlink"));
    ws.execute(Command::FollowSymlink);
    assert_eq!(ws.left.cursor_entry().unwrap().name, "folder");
    assert_eq!(
        ws.left.current_path,
        std::fs::canonicalize(r.path()).unwrap()
    );
    ws.left.set_search_query("does-not-match");
    ws.execute(Command::JumpBack);
    ws.left.set_cursor(row_of(&ws.left, "hiddenlink"));
    ws.execute(Command::FollowSymlink);
    assert!(ws.left.show_hidden());
    assert!(ws.left.search_query().is_empty());
    assert_eq!(ws.left.cursor_entry().unwrap().name, ".hidden");
}

#[cfg(unix)]
#[test]
fn follow_broken_loop_or_regular_entry_does_not_navigate_or_open_files() {
    let (l, r) = (TempDir::new(), TempDir::new());
    l.file("regular", "x");
    std::os::unix::fs::symlink("missing", l.path().join("broken")).unwrap();
    std::os::unix::fs::symlink("loop", l.path().join("loop")).unwrap();
    let mut ws = workspace(&l, &r);
    for name in ["broken", "loop"] {
        ws.left.set_cursor(row_of(&ws.left, name));
        ws.drain_ui_requests();
        ws.execute(Command::FollowSymlink);
        assert_eq!(ws.left.current_path, l.path());
        let notices = ws.drain_ui_requests();
        assert!(
            matches!(notices.as_slice(),[UiRequest::Notice{error:true,message}] if message.contains("Could not follow symbolic link"))
        );
    }
    ws.left.set_cursor(row_of(&ws.left, "regular"));
    assert!(!crate::command::availability(Command::FollowSymlink, &ws.command_context()).enabled);
    assert!(!Command::FollowSymlink.mutates_filesystem());
}

#[cfg(unix)]
#[test]
fn follow_hidden_symlink_restores_cursor_after_async_hidden_listing() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let target = r.file(".target", "x");
    std::os::unix::fs::symlink(target, l.path().join("entry")).unwrap();
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(row_of(&ws.left, "entry"));
    let workload =
        crate::workload::DeterministicWorkload::new(crate::workload::SchedulerLimits::default());
    ws.left.set_workload(workload.handle());
    ws.execute(Command::FollowSymlink);
    for _ in 0..16 {
        if !workload.run_next() {
            break;
        }
        ws.left.poll_listing();
    }
    assert_eq!(
        ws.left.current_path,
        std::fs::canonicalize(r.path()).unwrap()
    );
    assert!(ws.left.show_hidden());
    assert_eq!(ws.left.cursor_entry().unwrap().name, ".target");
}

#[cfg(unix)]
#[test]
fn copy_symlink_target_distinguishes_recorded_and_resolved_chain_without_navigation() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let target = r.file("target space.txt", "payload");
    std::os::unix::fs::symlink(&target, l.path().join("middle")).unwrap();
    std::os::unix::fs::symlink("middle", l.path().join("entry")).unwrap();
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(row_of(&ws.left, "entry"));
    ws.left.select_path(l.path().join("middle"));
    ws.drain_ui_requests();
    ws.execute(Command::CopySymlinkTarget);
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::CopyText {
            text: "middle".into(),
            label: "symbolic-link target".into()
        }]
    );
    ws.execute(Command::CopyResolvedSymlinkTarget);
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::CopyText {
            text: std::fs::canonicalize(&target)
                .unwrap()
                .to_str()
                .unwrap()
                .into(),
            label: "resolved symbolic-link target".into()
        }]
    );
    assert_eq!(ws.left.current_path, l.path());
    assert_eq!(ws.right.current_path, r.path());
    assert_eq!(ws.left.cursor_entry().unwrap().name, "entry");
    assert_eq!(std::fs::read_to_string(target).unwrap(), "payload");
    assert!(!Command::CopySymlinkTarget.mutates_filesystem());
    assert!(!Command::CopyResolvedSymlinkTarget.mutates_filesystem());
}

#[cfg(unix)]
#[test]
fn copy_broken_symlink_raw_target_escapes_line_controls_and_resolved_failure_never_stages_copy() {
    let (l, r) = (TempDir::new(), TempDir::new());
    std::os::unix::fs::symlink("missing\nwith\ttab", l.path().join("broken")).unwrap();
    std::os::unix::fs::symlink("loop", l.path().join("loop")).unwrap();
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(row_of(&ws.left, "broken"));
    ws.drain_ui_requests();
    ws.execute(Command::CopySymlinkTarget);
    let copied = ws.drain_ui_requests();
    assert!(
        matches!(copied.as_slice(),[UiRequest::CopyText{text,..}] if text=="missing\\nwith\\ttab")
    );
    for name in ["broken", "loop"] {
        ws.left.set_cursor(row_of(&ws.left, name));
        ws.execute(Command::CopyResolvedSymlinkTarget);
        let requests = ws.drain_ui_requests();
        assert!(matches!(
            requests.as_slice(),
            [UiRequest::Notice { error: true, .. }]
        ));
        assert_eq!(ws.left.current_path, l.path());
    }
}

#[cfg(unix)]
#[test]
fn target_copy_rechecks_live_type_and_regular_rows_are_unavailable() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let path = l.path().join("entry");
    std::os::unix::fs::symlink("missing", &path).unwrap();
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(row_of(&ws.left, "entry"));
    assert!(
        crate::command::availability(Command::CopySymlinkTarget, &ws.command_context()).enabled
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "replacement").unwrap();
    ws.drain_ui_requests();
    ws.execute(Command::CopySymlinkTarget);
    let requests = ws.drain_ui_requests();
    assert!(
        matches!(requests.as_slice(),[UiRequest::Notice{error:true,message}] if message.contains("no longer a symbolic link"))
    );
    ws.left.refresh();
    ws.left.set_cursor(row_of(&ws.left, "entry"));
    for cmd in [
        Command::CopySymlinkTarget,
        Command::CopyResolvedSymlinkTarget,
    ] {
        assert!(!crate::command::availability(cmd, &ws.command_context()).enabled);
    }
}

#[cfg(unix)]
#[test]
fn copying_non_utf8_symlink_target_refuses_lossy_clipboard_text() {
    use std::os::unix::ffi::OsStrExt;
    let (l, r) = (TempDir::new(), TempDir::new());
    std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(&[0xff]), l.path().join("link"))
        .unwrap();
    let mut ws = workspace(&l, &r);
    ws.left.set_cursor(row_of(&ws.left, "link"));
    ws.drain_ui_requests();
    ws.execute(Command::CopySymlinkTarget);
    let requests = ws.drain_ui_requests();
    assert!(
        matches!(requests.as_slice(),[UiRequest::Notice{error:true,message}] if message.contains("not UTF-8") && message.contains("lossy clipboard"))
    );
    assert_eq!(
        std::fs::read_link(l.path().join("link"))
            .unwrap()
            .as_os_str()
            .as_bytes(),
        [0xff]
    );
}

#[cfg(unix)]
#[test]
fn symlink_selection_changes_only_visible_lexical_links_and_preserves_hidden_picks() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let source = l.file("source", "x");
    std::fs::create_dir(l.path().join("directory")).unwrap();
    let regular = l.file("show-regular", "x");
    let hard = l.path().join("show-hard");
    std::fs::hard_link(&source, &hard).unwrap();
    for (name, target) in [
        ("show-file", source.clone()),
        ("show-dir", l.path().join("directory")),
        ("show-broken", l.path().join("missing")),
        ("hide-link", source),
    ] {
        std::os::unix::fs::symlink(target, l.path().join(name)).unwrap();
    }
    let hidden = l.path().join("hide-link");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(hidden.clone());
    ws.left.select_path(regular.clone());
    ws.left.set_search_query("show-");
    ws.left.set_cursor(row_of(&ws.left, "show-regular"));
    ws.drain_ui_requests();
    ws.execute(Command::SelectVisibleSymlinks);
    assert_eq!(ws.left.selected_count(), 5);
    for name in ["show-file", "show-dir", "show-broken"] {
        assert!(ws.left.is_selected(&l.path().join(name)));
    }
    assert!(!ws.left.is_selected(&hard));
    assert_eq!(ws.left.cursor_entry().unwrap().path, regular);
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::Notice {
            message: "Added 3 visible symbolic links to selection".into(),
            error: false
        }]
    );
    ws.execute(Command::DeselectVisibleSymlinks);
    assert_eq!(ws.left.selected_count(), 2);
    assert!(ws.left.is_selected(&hidden));
    assert!(ws.left.is_selected(&regular));
    ws.execute(Command::InvertVisibleSymlinks);
    assert_eq!(ws.left.selected_count(), 5);
    ws.execute(Command::InvertVisibleSymlinks);
    assert_eq!(ws.left.selected_count(), 2);
    assert!(ws.left.is_selected(&hidden));
    assert!(ws.left.is_selected(&regular));
    for command in [
        Command::SelectVisibleSymlinks,
        Command::DeselectVisibleSymlinks,
        Command::InvertVisibleSymlinks,
    ] {
        assert!(!command.mutates_filesystem());
    }
}

#[cfg(unix)]
#[test]
fn symlink_selection_uses_listing_identity_without_restat_and_refresh_changes_membership() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let link = l.path().join("link");
    std::os::unix::fs::symlink("missing", &link).unwrap();
    let mut ws = workspace(&l, &r);
    std::fs::remove_file(&link).unwrap();
    std::fs::write(&link, "now regular").unwrap();
    ws.execute(Command::SelectVisibleSymlinks);
    assert!(ws.left.is_selected(&link));
    ws.execute(Command::DeselectVisibleSymlinks);
    ws.left.refresh();
    ws.execute(Command::SelectVisibleSymlinks);
    assert!(!ws.left.is_selected(&link));
    assert_eq!(std::fs::read_to_string(link).unwrap(), "now regular");
}

#[test]
fn symlink_selection_with_no_links_or_empty_view_is_a_read_only_noop() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let regular = l.file("regular", "x");
    let mut ws = workspace(&l, &r);
    ws.left.select_path(regular.clone());
    ws.execute(Command::SelectVisibleSymlinks);
    ws.execute(Command::InvertVisibleSymlinks);
    ws.execute(Command::DeselectVisibleSymlinks);
    assert_eq!(ws.left.selected_count(), 1);
    assert!(ws.left.is_selected(&regular));
    ws.left.set_search_query("nothing-matches");
    for command in [
        Command::SelectVisibleSymlinks,
        Command::DeselectVisibleSymlinks,
        Command::InvertVisibleSymlinks,
    ] {
        assert!(!crate::command::availability(command, &ws.command_context()).enabled);
    }
    assert!(ws.left.is_selected(&regular));
}

#[test]
fn allocated_sort_command_preserves_cursor_selection_and_view_serialization() {
    let dir = crate::testutil::TempDir::new();
    let a = dir.file("a", "small");
    let b = dir.file("b", "larger content");
    let right = TempDir::new();
    let mut ws = workspace(&dir, &right);
    ws.left.focus_child("a".into());
    ws.left.replace_selection([a.clone()]);
    ws.execute(Command::SortByAllocated);
    assert_eq!(
        ws.left.view_config().sort_column(),
        crate::panel::SortColumn::Allocated
    );
    assert_eq!(ws.left.cursor_entry().unwrap().path, a);
    ws.execute(Command::SortByAllocated);
    assert_eq!(
        ws.left.view_config().sort_order(),
        crate::panel::SortOrder::Desc
    );
    assert!(ws.left.is_selected(&a));
    let config = ws.left.view_config();
    let encoded = serde_json::to_string(&config).unwrap();
    assert_eq!(
        serde_json::from_str::<crate::panel::ViewConfig>(&encoded).unwrap(),
        config
    );
    ws.execute(Command::SortBySize);
    assert_eq!(
        ws.left.view_config().sort_column(),
        crate::panel::SortColumn::Size
    );
    assert!(b.exists());
}

#[test]
fn listing_json_command_emits_only_complete_payload_and_keeps_projection() {
    let left = TempDir::new();
    let right = TempDir::new();
    let a = left.file("a.bin", "abc");
    left.file("b.txt", "x");
    let mut ws = workspace(&left, &right);
    ws.left.replace_selection([a]);
    ws.left.set_search_query(".bin");
    ws.execute(Command::CopyListingJson);
    let requests = ws.drain_ui_requests();
    let [UiRequest::CopyText { text, label }] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert!(label.contains("JSON"));
    let report: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(report["exported_rows"], 1);
    assert_eq!(report["scope"], "visible_selected_rows");
    assert_eq!(ws.left.search_query(), ".bin");
    assert_eq!(ws.left.selected_count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        ws.left.clear_selection();
        ws.left.set_search_query("");
        ws.left.current_path = left.path().join(std::ffi::OsString::from_vec(vec![255]));
        ws.execute(Command::CopyListingJson);
        let requests = ws.drain_ui_requests();
        assert!(
            requests
                .iter()
                .all(|r| !matches!(r, UiRequest::CopyText { .. }))
        );
        assert!(
            requests
                .iter()
                .any(|r| matches!(r,UiRequest::Notice{message,..} if message.contains("UTF-8")))
        );
    }
}

#[cfg(unix)]
#[test]
fn allocated_selection_command_uses_observed_sizes_and_skips_link_targets() {
    let left = TempDir::new();
    let right = TempDir::new();
    let sparse = left.path().join("sparse.bin");
    std::fs::File::create(&sparse)
        .unwrap()
        .set_len(8 * 1024 * 1024)
        .unwrap();
    let dense = left.file("dense.bin", &"x".repeat(8192));
    let link = left.path().join("link.bin");
    std::os::unix::fs::symlink(&dense, &link).unwrap();
    let mut ws = workspace(&left, &right);
    assert!(
        crate::command::availability(Command::SelectLargestAllocated, &ws.command_context())
            .enabled
    );
    ws.execute(Command::SelectLargestAllocated);
    assert!(ws.left.is_selected(&dense) && ws.left.is_selected(&sparse));
    assert!(!ws.left.is_selected(&link));
    ws.left.set_search_query("link.bin");
    let context = ws.command_context();
    assert_eq!(context.visible_files, 1);
    assert_eq!(context.visible_allocated_files, 0);
    let availability = crate::command::availability(Command::SelectLargestAllocated, &context);
    assert!(!availability.enabled);
    assert!(availability.reason.unwrap().contains("allocated"));
}

#[test]
fn alternate_dates_commands_preserve_cursor_and_selection_and_toggle_direction() {
    use crate::panel::{SortColumn, SortOrder};
    let (l, r) = (TempDir::new(), TempDir::new());
    let file = l.file("cursor", "x");
    let picked = l.file("picked", "x");
    let mut ws = workspace(&l, &r);
    ws.left.focus_child("cursor".into());
    ws.left.replace_selection([picked.clone()]);
    ws.drain_ui_requests();
    for (command, column) in [
        (Command::SortByAccessed, SortColumn::Accessed),
        (Command::SortByCreated, SortColumn::Created),
    ] {
        ws.execute(command);
        assert_eq!(ws.left.view_config().sort_column(), column);
        assert_eq!(ws.left.view_config().sort_order(), SortOrder::Asc);
        ws.execute(command);
        assert_eq!(ws.left.view_config().sort_order(), SortOrder::Desc);
        assert_eq!(ws.left.cursor_entry().unwrap().path, file);
        assert!(ws.left.is_selected(&picked));
        assert_eq!(ws.left.selected_count(), 1);
    }
    ws.execute(Command::SortByModified);
    assert_eq!(ws.left.view_config().sort_column(), SortColumn::Modified);
    let notices: Vec<_> = ws
        .drain_ui_requests()
        .into_iter()
        .filter_map(|r| {
            if let UiRequest::Notice { message, .. } = r {
                Some(message)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        notices,
        [
            "Sorted by accessed, ascending",
            "Sorted by accessed, descending",
            "Sorted by created, ascending",
            "Sorted by created, descending",
            "Sorted by modified, ascending"
        ]
    );
}

#[cfg(unix)]
#[test]
fn hardlink_selection_command_context_tracks_visible_cursor_peers() {
    let left = TempDir::new();
    let right = TempDir::new();
    let original = left.file("hard-original.txt", "same");
    std::fs::hard_link(original, left.path().join("hard-alias.txt")).unwrap();
    left.file("copy.txt", "same");
    let mut ws = workspace(&left, &right);
    ws.active = ActivePanel::Left;
    ws.left.focus_child("hard-original.txt".into());
    assert!(
        crate::command::availability(Command::SelectCursorHardlinks, &ws.command_context()).enabled
    );
    ws.execute(Command::SelectCursorHardlinks);
    assert_eq!(ws.left.selected_count(), 2);
    ws.left.set_search_query("hard-original");
    assert!(
        !crate::command::availability(Command::SelectCursorHardlinks, &ws.command_context())
            .enabled
    );
    ws.left.set_search_query("");
    ws.left.focus_child("copy.txt".into());
    assert!(!ws.command_context().cursor_has_visible_hardlink);
}

#[cfg(unix)]
#[test]
fn find_cursor_hardlinks_binds_identity_and_origin_root_without_a_visible_peer() {
    let left = TempDir::new();
    let right = TempDir::new();
    left.file("original.txt", "same");
    let mut ws = workspace(&left, &right);
    ws.active = ActivePanel::Left;
    ws.left.focus_child("original.txt".into());
    let (device, inode) = ws.left.cursor_entry().unwrap().regular_file_id().unwrap();
    assert!(
        crate::command::availability(Command::FindCursorHardlinks, &ws.command_context()).enabled
    );
    assert!(!ws.command_context().cursor_has_visible_hardlink);
    ws.execute(Command::FindCursorHardlinks);
    ws.active = ActivePanel::Right;
    let requests = ws.drain_ui_requests();
    assert_eq!(
        requests,
        vec![UiRequest::FindIdentity {
            root: left.path().to_path_buf(),
            device,
            inode
        }]
    );
    assert_eq!(requests[0].modal(), Some(crate::ui_request::UiModal::Find));
    ws.active = ActivePanel::Left;
    ws.left.set_cursor(0);
    assert!(
        !crate::command::availability(Command::FindCursorHardlinks, &ws.command_context()).enabled
    );
}

#[test]
fn miller_keyboard_commands_keep_columns_over_remembered_list_folders() {
    let root = crate::testutil::TempDir::new();
    let child = root.dir("child");
    let mut ws = Workspace::new(root.path().into(), root.path().into());
    ws.left.refresh();
    ws.left.navigate_to(child.clone());
    ws.left.navigate_to(root.path().into());
    ws.left.set_browser_mode(crate::panel::BrowserMode::Miller);
    ws.left.focus_child("child".into());
    ws.execute(Command::Activate);
    assert_eq!(ws.left.current_path, child);
    assert_eq!(ws.left.browser_mode(), crate::panel::BrowserMode::Miller);
    ws.execute(Command::GoUp);
    assert_eq!(ws.left.current_path, root.path());
    assert_eq!(ws.left.browser_mode(), crate::panel::BrowserMode::Miller);
    assert_eq!(ws.left.cursor_entry().unwrap().path, child);
    assert_eq!(ws.right.current_path, root.path());
    assert!(ws.drain_ui_requests().is_empty());
}

#[test]
fn named_profile_capture_and_apply_keep_background_tabs_and_missing_side_filter() {
    let temp = crate::testutil::TempDir::new();
    let a = temp.dir("a");
    let b = temp.dir("b");
    let c = temp.dir("c");
    let mut ws = Workspace::new(a.clone(), b.clone());
    ws.left.set_search_query("old");
    assert!(ws.new_background_tab(ActivePanel::Left, c.clone()));
    let profile = ws.capture_named_profile("Work".into()).unwrap();
    assert_eq!(profile.left_filter, "old");
    ws.left.navigate_to(c.clone());
    ws.left.set_search_query("new");
    assert!(ws.apply_named_profile(&profile));
    assert_eq!(ws.left.current_path, a);
    assert_eq!(ws.left.search_query(), "old");
    assert_eq!(ws.tab_count(ActivePanel::Left), 2);
    let mut missing = profile;
    missing.tab_layout = serde_json::Value::Null;
    missing.left_root = temp.path().join("gone");
    missing.left_filter = "wrong".into();
    assert!(ws.apply_named_profile(&missing));
    assert_eq!(ws.left.search_query(), "old");
    ws.execute(crate::command::Command::BeginSelectMask);
    assert!(!ws.apply_named_profile(&ws.capture_named_profile("guarded".into()).unwrap()));
}

#[test]
fn named_profile_restores_all_tabs_active_panel_and_view_metadata_without_selections() {
    let temp = crate::testutil::TempDir::new();
    let a = temp.dir("a");
    let b = temp.dir("b");
    let c = temp.dir("c");
    let file = temp.file("a/selected.txt", "x");
    let mut ws = Workspace::new(a.clone(), b.clone());
    ws.left.refresh();
    ws.left.select_path(file);
    ws.left.save_tab_selection().unwrap();
    assert!(ws.new_background_tab(ActivePanel::Left, c.clone()));
    assert!(ws.select_tab(ActivePanel::Left, 1));
    ws.left.set_browser_mode(crate::panel::BrowserMode::Icons);
    assert!(ws.set_tab_title(ActivePanel::Left, 1, "Project"));
    ws.left.set_search_query("needle");
    assert!(ws.new_background_tab(ActivePanel::Right, a.clone()));
    assert!(ws.select_tab(ActivePanel::Right, 1));
    ws.active = ActivePanel::Right;
    let profile = ws.capture_named_profile("Full".into()).unwrap();
    assert_eq!(profile.tab_layout["active"], 1);
    assert!(
        profile.tab_layout["left"]["entries"][0]
            .get("selection_snapshot")
            .is_none()
    );
    let mut fresh = Workspace::new(b.clone(), c.clone());
    assert!(fresh.apply_named_profile(&profile));
    assert_eq!(fresh.active, ActivePanel::Right);
    assert_eq!(fresh.active_tab_index(ActivePanel::Left), 1);
    assert_eq!(fresh.active_tab_index(ActivePanel::Right), 1);
    assert_eq!(fresh.left.current_path, c);
    assert_eq!(fresh.right.current_path, a);
    assert_eq!(fresh.left.search_query(), "needle");
    assert_eq!(fresh.left.browser_mode(), crate::panel::BrowserMode::Icons);
    assert_eq!(fresh.left.tab_title.as_deref(), Some("Project"));
    assert_eq!(fresh.left.selected_count(), 0);
    assert!(fresh.select_tab(ActivePanel::Left, 0));
    assert!(fresh.left.tab_selection.is_none());
    assert_eq!(fresh.tab_count(ActivePanel::Left), 2);
    assert_eq!(fresh.tab_count(ActivePanel::Right), 2);
}

#[test]
fn named_profile_refuses_corrupt_layout_and_protected_tabs_before_any_change() {
    let temp = crate::testutil::TempDir::new();
    let a = temp.dir("a");
    let b = temp.dir("b");
    let mut ws = Workspace::new(a.clone(), b.clone());
    let good = ws.capture_named_profile("Full".into()).unwrap();
    let before = ws.tab_snapshot(ActivePanel::Left);
    for layout in [
        serde_json::json!({"version":99}),
        serde_json::json!({"version":1,"left":{"entries":[],"active":0},"right":{},"active":0}),
    ] {
        let mut corrupt = good.clone();
        corrupt.tab_layout = layout;
        assert!(!ws.apply_named_profile(&corrupt));
        assert_eq!(ws.tab_snapshot(ActivePanel::Left), before);
    }
    assert!(ws.set_tab_close_protection(ActivePanel::Left, 0, true));
    let protected = ws.tab_snapshot(ActivePanel::Left);
    assert!(!ws.apply_named_profile(&good));
    assert_eq!(ws.tab_snapshot(ActivePanel::Left), protected);
    assert_eq!(ws.right.current_path, b);
}

#[test]
fn literal_regex_batch_rename_preserves_content_and_undo_redo() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("old.txt", "payload");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(left.path().join("old.txt"));
    let rule = crate::rename::RenameRule {
        find: "(old)".into(),
        replace: "$1".into(),
        regex: true,
        literal_replacement: true,
        ..Default::default()
    };
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read(left.path().join("$1.txt")).unwrap(),
        b"payload"
    );
    let _ = ws.perform_undo(|| {});
    assert!(left.path().join("old.txt").is_file());
    let _ = ws.perform_redo(|| {});
    assert_eq!(
        std::fs::read(left.path().join("$1.txt")).unwrap(),
        b"payload"
    );
}

#[test]
fn copy_file_details_uses_captured_selection_and_cursor_without_restat_or_mutation() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let original = left.file("a\tb.txt", "old bytes");
    left.file("other.txt", "other");
    let mut ws = workspace(&left, &right);
    ws.left.focus_child("other.txt".into());
    ws.left.select_path(original.clone());
    let entries = ws.left.selected_or_cursor().unwrap();
    let expected = crate::clipboard::file_details(entries.iter().map(|e| {
        [
            e.name.as_str(),
            e.size_str.as_str(),
            e.modified_str.as_str(),
        ]
    }))
    .unwrap();
    std::fs::remove_file(&original).unwrap();
    assert!(crate::command::availability(Command::CopyFileDetails, &ws.command_context()).enabled);
    ws.execute(Command::CopyFileDetails);
    assert_eq!(
        ws.drain_ui_requests(),
        vec![UiRequest::CopyText {
            text: expected,
            label: "file details for 1 item(s)".into()
        }]
    );
    assert!(ws.left.is_selected(&original));
    assert_eq!(ws.left.cursor_entry().unwrap().name, "other.txt");
    ws.left.clear_selection();
    ws.execute(Command::CopyFileDetails);
    let requests = ws.drain_ui_requests();
    let UiRequest::CopyText { text, .. } = &requests[0] else {
        panic!("expected clipboard text")
    };
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(b'\t')
        .from_reader(text.as_bytes());
    assert_eq!(
        reader.records().next().unwrap().unwrap().get(0),
        Some("other.txt")
    );
    ws.left.set_cursor(0);
    assert!(!crate::command::availability(Command::CopyFileDetails, &ws.command_context()).enabled);
    ws.execute(Command::CopyFileDetails);
    assert!(ws.drain_ui_requests().is_empty());
}

#[test]
fn invalid_character_rule_uses_same_target_on_disk_and_undo_redo() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("old.txt", "payload");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(left.path().join("old.txt"));
    let mut rule = crate::rename::RenameRule {
        prefix: "folder/".into(),
        ..Default::default()
    };
    assert!(apply_batch_rename(&mut ws, &rule).is_err());
    assert!(left.path().join("old.txt").is_file());
    rule.invalid_char_replacement = Some("_".into());
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 1);
    assert_eq!(
        std::fs::read(left.path().join("folder_old.txt")).unwrap(),
        b"payload"
    );
    let _ = ws.perform_undo(|| {});
    assert!(left.path().join("old.txt").is_file());
    let _ = ws.perform_redo(|| {});
    assert_eq!(
        std::fs::read(left.path().join("folder_old.txt")).unwrap(),
        b"payload"
    );
}

#[test]
fn ordered_name_list_refuses_partial_count_and_swaps_original_files_with_undo_redo() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("a.txt", "A");
    left.file("b.txt", "B");
    let mut ws = workspace(&left, &right);
    ws.left.select_path(left.path().join("a.txt"));
    ws.left.select_path(left.path().join("b.txt"));
    let mut rule = crate::rename::RenameRule {
        name_list: Some("only.txt".into()),
        ..Default::default()
    };
    assert!(
        apply_batch_rename(&mut ws, &rule)
            .unwrap_err()
            .contains("needs 2")
    );
    assert_eq!(std::fs::read(left.path().join("a.txt")).unwrap(), b"A");
    assert_eq!(std::fs::read(left.path().join("b.txt")).unwrap(), b"B");
    rule.name_list = Some("b.txt\na.txt".into());
    assert_eq!(apply_batch_rename(&mut ws, &rule).unwrap(), 2);
    assert_eq!(std::fs::read(left.path().join("a.txt")).unwrap(), b"B");
    assert_eq!(std::fs::read(left.path().join("b.txt")).unwrap(), b"A");
    let _ = ws.perform_undo(|| {});
    assert_eq!(std::fs::read(left.path().join("a.txt")).unwrap(), b"A");
    assert_eq!(std::fs::read(left.path().join("b.txt")).unwrap(), b"B");
    let _ = ws.perform_redo(|| {});
    assert_eq!(std::fs::read(left.path().join("a.txt")).unwrap(), b"B");
    assert_eq!(std::fs::read(left.path().join("b.txt")).unwrap(), b"A");
}

#[test]
fn empty_file_creation_is_exclusive_and_preserves_the_opposite_owner() {
    for side in [ActivePanel::Left, ActivePanel::Right] {
        let (l, r) = (TempDir::new(), TempDir::new());
        let mut ws = workspace(&l, &r);
        ws.active = side;
        let base = ws.active_panel_ref().current_path.clone();
        std::fs::write(base.join("New File.txt"), b"preserve payload").unwrap();
        std::fs::create_dir(base.join("New File 1.txt")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(base.join("absent-target"), base.join("New File 2.txt"))
            .unwrap();
        let opposite = ws.tab_snapshot(side.other());
        let generation = ws.inactive_panel().entries_gen();
        ws.execute(Command::CreateEmptyFile);
        let path = base.join(if cfg!(unix) {
            "New File 3.txt"
        } else {
            "New File 2.txt"
        });
        assert!(std::fs::metadata(&path).unwrap().is_file());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        assert_eq!(
            std::fs::read(base.join("New File.txt")).unwrap(),
            b"preserve payload"
        );
        assert!(!base.join("absent-target").exists());
        assert_eq!(ws.tab_snapshot(side.other()), opposite);
        assert_eq!(ws.inactive_panel().entries_gen(), generation);
        assert_eq!(ws.active, side);
        assert_eq!(ws.active_panel_ref().cursor_entry().unwrap().path, path);
        assert!(ws.drain_ui_requests().contains(&UiRequest::Rename(path)));
    }
}

#[test]
fn document_template_creation_copies_bytes_into_the_active_pane_and_keeps_collisions() {
    let (left, right, templates) = (TempDir::new(), TempDir::new(), TempDir::new());
    let template = templates.file("Notes.md", "# Meeting\n");
    templates.file(".hidden", "excluded");
    let category = templates.dir("Work");
    let nested = templates.dir("Work/Meetings");
    let nested_template = templates.file("Work/Meetings/Minutes.md", "nested payload");
    let occupied = right.file("Notes.md", "existing");
    right.dir("Notes 1.md");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&template, templates.path().join("Alias.md")).unwrap();
        std::os::unix::fs::symlink(&category, templates.path().join("Alias category")).unwrap();
        std::os::unix::fs::symlink(
            right.path().join("missing"),
            right.path().join("Notes 2.md"),
        )
        .unwrap();
    }
    let entries = super::document_templates(templates.path()).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].path, category);
    assert!(entries[0].is_folder);
    assert_eq!(entries[1].path, template);
    assert!(!entries[1].is_folder);
    let entries = super::document_templates(&category).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, nested);
    assert!(entries[0].is_folder);
    let entries = super::document_templates(&nested).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, nested_template);
    assert!(!entries[0].is_folder);

    let mut ws = workspace(&left, &right);
    ws.active = ActivePanel::Right;
    let opposite = ws.tab_snapshot(ActivePanel::Left);
    ws.create_file_from_template(&template);
    let expected = right.path().join(if cfg!(unix) {
        "Notes 3.md"
    } else {
        "Notes 2.md"
    });
    assert_eq!(std::fs::read(&expected).unwrap(), b"# Meeting\n");
    assert_eq!(std::fs::read(&template).unwrap(), b"# Meeting\n");
    assert_eq!(std::fs::read(occupied).unwrap(), b"existing");
    assert!(!right.path().join("missing").exists());
    assert_eq!(ws.tab_snapshot(ActivePanel::Left), opposite);
    assert_eq!(ws.right.cursor_entry().unwrap().path, expected);
    assert!(
        ws.drain_ui_requests()
            .contains(&UiRequest::Rename(expected))
    );

    ws.create_file_from_template(&nested_template);
    let nested_copy = right.path().join("Minutes.md");
    assert_eq!(std::fs::read(&nested_copy).unwrap(), b"nested payload");
    assert!(
        ws.drain_ui_requests()
            .contains(&UiRequest::Rename(nested_copy))
    );

    #[cfg(unix)]
    {
        ws.create_file_from_template(&templates.path().join("Alias.md"));
        assert!(!right.path().join("Alias.md").exists());
        assert!(
            ws.drain_ui_requests()
                .iter()
                .any(|request| { matches!(request, UiRequest::Notice { error: true, .. }) })
        );
    }
}

#[test]
fn empty_file_creation_refreshes_shared_views_and_rename_keeps_the_captured_path() {
    let l = TempDir::new();
    let mut ws = Workspace::new(l.path().into(), l.path().into());
    ws.create_empty_file();
    let path = l.path().join("New File.txt");
    assert!(ws.left.entries().iter().any(|e| e.path == path));
    assert!(ws.right.entries().iter().any(|e| e.path == path));
    assert!(
        ws.drain_ui_requests()
            .contains(&UiRequest::Rename(path.clone()))
    );
    let elsewhere = l.dir("elsewhere");
    ws.left.navigate_to(elsewhere.clone());
    ws.commit_rename(&path, "Renamed.txt").unwrap();
    assert!(!path.exists());
    assert_eq!(std::fs::read(l.path().join("Renamed.txt")).unwrap(), b"");
    assert!(!elsewhere.join("Renamed.txt").exists());
}

#[test]
fn empty_file_creation_refuses_read_only_pending_integrity_missing_and_exhausted_names() {
    let (l, r) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&l, &r);
    ws.command_context();
    ws.command_capabilities
        .borrow_mut()
        .as_mut()
        .unwrap()
        .left_read_only = true;
    assert!(!crate::command::availability(Command::CreateEmptyFile, &ws.command_context()).enabled);
    ws.create_empty_file();
    assert!(!l.path().join("New File.txt").exists());
    ws.drain_ui_requests();
    ws.command_capabilities
        .borrow_mut()
        .as_mut()
        .unwrap()
        .left_read_only = false;
    ws.emit_ui_request(UiRequest::SelectMask);
    ws.create_empty_file();
    assert!(!l.path().join("New File.txt").exists());
    ws.drain_ui_requests();
    ws.safe_state = Some(crate::operation::SafeState::integrity(
        crate::operation::OperationId::new(),
        "stop".into(),
        Vec::new(),
    ));
    ws.create_empty_file();
    assert!(!l.path().join("New File.txt").exists());
    ws.drain_ui_requests();
    ws.safe_state = None;
    let missing = l.path().join("missing");
    ws.left.navigate_to(missing.clone());
    ws.create_empty_file();
    assert!(!missing.exists());
    ws.drain_ui_requests();
    ws.left.navigate_to(l.path().into());
    for i in 0..1024 {
        std::fs::write(
            l.path().join(if i == 0 {
                "New File.txt".into()
            } else {
                format!("New File {i}.txt")
            }),
            b"keep",
        )
        .unwrap();
    }
    ws.create_empty_file();
    assert!(!l.path().join("New File 1024.txt").exists());
    assert!(
        ws.drain_ui_requests()
            .iter()
            .any(|r| matches!(r, UiRequest::Notice { error: true, .. }))
    );
    assert_eq!(
        std::fs::read(l.path().join("New File 1023.txt")).unwrap(),
        b"keep"
    );
}

#[test]
fn compare_both_selects_visible_newer_and_unique_files() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let left_unique = left.file("left-only.txt", "left");
    let right_unique = right.file("right-only.txt", "right");
    let newer = right.file("shared.txt", "new");
    let older = left.file("shared.txt", "old");
    for (path, seconds) in [(&older, 100), (&newer, 200)] {
        std::fs::File::open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .unwrap();
    }
    let left_folder = left.dir("left-folder.txt");
    let right_folder = right.dir("right-folder.txt");
    left.dir("paired.txt");
    right.dir("paired.txt");
    right.file("filtered-out.bin", "hidden by search");
    let mut ws = workspace(&left, &right);
    ws.left.refresh();
    ws.right.refresh();
    ws.right.set_search_query(".txt");

    ws.execute(Command::SelectNewerOrUniqueBoth(
        crate::panel::SelectionTarget::Files,
    ));

    assert_eq!(
        ws.left.selected_paths(),
        &[left_unique.clone()].into_iter().collect()
    );
    assert_eq!(
        ws.right.selected_paths(),
        &[right_unique.clone(), newer.clone()].into_iter().collect()
    );
    ws.execute(Command::SelectNewerOrUniqueBoth(
        crate::panel::SelectionTarget::Folders,
    ));
    assert_eq!(
        ws.left.selected_paths(),
        &[left_folder.clone()].into_iter().collect()
    );
    assert_eq!(
        ws.right.selected_paths(),
        &[right_folder.clone()].into_iter().collect()
    );

    ws.execute(Command::SelectNewerOrUniqueBoth(
        crate::panel::SelectionTarget::Both,
    ));
    assert_eq!(
        ws.left.selected_paths(),
        &[left_unique, left_folder].into_iter().collect()
    );
    assert_eq!(
        ws.right.selected_paths(),
        &[right_unique, newer, right_folder].into_iter().collect()
    );
}

#[test]
fn open_folder_in_named_pane_uses_active_cursor_and_keeps_focus() {
    for source in [ActivePanel::Left, ActivePanel::Right] {
        for destination in [ActivePanel::Left, ActivePanel::Right] {
            let (left, right) = (TempDir::new(), TempDir::new());
            let left_child = left.dir("child");
            let right_child = right.dir("child");
            let mut ws = workspace(&left, &right);
            ws.active = source;
            ws.active_panel().focus_child("child".into());
            let target = match source {
                ActivePanel::Left => left_child,
                ActivePanel::Right => right_child,
            };

            ws.execute(Command::OpenFolderInPane(destination));

            assert_eq!(ws.active, source);
            match destination {
                ActivePanel::Left => {
                    assert_eq!(ws.left.current_path, target);
                    assert_eq!(ws.right.current_path, right.path());
                }
                ActivePanel::Right => {
                    assert_eq!(ws.right.current_path, target);
                    assert_eq!(ws.left.current_path, left.path());
                }
            }
        }
    }
}

#[test]
fn match_named_pane_to_opposite_is_independent_of_focus() {
    for active in [ActivePanel::Left, ActivePanel::Right] {
        for destination in [ActivePanel::Left, ActivePanel::Right] {
            let (left, right) = (TempDir::new(), TempDir::new());
            let mut ws = workspace(&left, &right);
            ws.active = active;
            let target = match destination {
                ActivePanel::Left => right.path(),
                ActivePanel::Right => left.path(),
            };

            ws.execute(Command::MatchPaneToOpposite(destination));

            assert_eq!(ws.active, active);
            assert_eq!(ws.left.current_path, target);
            assert_eq!(ws.right.current_path, target);
        }
    }
}

#[test]
fn copy_active_folder_tab_keeps_both_visible_tabs_and_copies_only_one() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&left, &right);
    ws.active = ActivePanel::Right;
    assert!(ws.new_background_tab(ActivePanel::Right, right.dir("inactive")));
    let source = ws.tab_snapshot(ActivePanel::Right);
    let destination = ws.tab_snapshot(ActivePanel::Left);

    ws.execute(Command::CopyActiveTabToOther);

    assert_eq!(ws.active, ActivePanel::Right);
    assert_eq!(ws.tab_snapshot(ActivePanel::Right), source);
    let copied = ws.tab_snapshot(ActivePanel::Left);
    assert_eq!(copied.active, destination.active);
    assert_eq!(copied.entries.len(), destination.entries.len() + 1);
    assert_eq!(copied.entries[0], destination.entries[0]);
    assert_eq!(copied.entries[1], source.entries[source.active]);

    assert!(ws.copy_tab_to_other_at(ActivePanel::Right, 1));
    assert_eq!(ws.active, ActivePanel::Right);
    assert_eq!(ws.tab_snapshot(ActivePanel::Right), source);
    let with_inactive = ws.tab_snapshot(ActivePanel::Left);
    assert_eq!(with_inactive.active, destination.active);
    assert_eq!(with_inactive.entries.len(), destination.entries.len() + 2);
    assert_eq!(with_inactive.entries[1], source.entries[1]);
    assert_eq!(with_inactive.entries[2], copied.entries[1]);
}

#[test]
fn move_active_folder_tab_command_moves_only_when_source_has_another_tab() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&left, &right);
    let command = Command::MoveActiveTabToOther;
    assert!(!crate::command::availability(command, &ws.command_context()).enabled);
    ws.execute(command);
    assert_eq!(ws.tab_count(ActivePanel::Right), 1);

    let replacement = left.dir("replacement");
    assert!(ws.new_background_tab(ActivePanel::Left, replacement.clone()));
    assert!(crate::command::availability(command, &ws.command_context()).enabled);
    ws.execute(command);

    assert_eq!(ws.active, ActivePanel::Left);
    assert_eq!(ws.left.current_path, replacement);
    assert_eq!(ws.right.current_path, right.path());
    assert_eq!(ws.tab_count(ActivePanel::Left), 1);
    assert_eq!(
        ws.tab_snapshot(ActivePanel::Right).entries[1].path,
        left.path()
    );
}

#[test]
fn reopen_other_pane_closed_tab_uses_its_history_without_taking_focus() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&left, &right);
    let command = Command::ReopenOtherPaneClosedTab;
    assert!(!crate::command::availability(command, &ws.command_context()).enabled);

    let folder = right.dir("closed");
    assert!(ws.new_tab(ActivePanel::Right, Some(folder.clone())));
    assert!(ws.close_tab(ActivePanel::Right));
    assert!(crate::command::availability(command, &ws.command_context()).enabled);

    ws.execute(command);

    assert_eq!(ws.active, ActivePanel::Left);
    assert_eq!(ws.left.current_path, left.path());
    assert_eq!(ws.right.current_path, folder);
    assert_eq!(ws.closed_tab_count(ActivePanel::Right), 0);
}

#[test]
fn exclude_selected_names_keeps_selection_and_ignores_hidden_rows() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let file = left.file("cache.txt", "cache");
    let folder = left.dir("cache-dir");
    let hidden = left.file("other.txt", "other");
    let mut ws = workspace(&left, &right);
    for path in [file, folder, hidden] {
        ws.left.toggle_select(path);
    }
    ws.left.set_search_query("glob:cache*");

    ws.execute(Command::ExcludeSelectedNames);

    let facets = ws.left.facets();
    assert_eq!(&*facets.excluded_names, ["cache.txt"]);
    assert_eq!(&*facets.excluded_directories, ["cache-dir"]);
    assert_eq!(ws.left.filtered_count(), 0);
    assert_eq!(ws.left.selected_count(), 3);
    assert!(ws.right.facets().is_empty());
}

#[test]
fn exclude_selected_names_rejects_invalid_batch_atomically() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let good = left.file("a.txt", "");
    let invalid = left.file("z,other.txt", "");
    let mut ws = workspace(&left, &right);
    ws.left.toggle_select(good);
    ws.left.toggle_select(invalid);
    let before = ws.left.facets();

    ws.execute(Command::ExcludeSelectedNames);

    assert_eq!(ws.left.facets(), before);
    assert_eq!(ws.left.filtered_count(), 2);
    assert_eq!(ws.left.selected_count(), 2);
}

#[cfg(unix)]
#[test]
fn cursor_ownership_commands_keep_other_filters_and_export_observed_ids() {
    use std::os::unix::fs::MetadataExt;

    let (left, right) = (TempDir::new(), TempDir::new());
    let path = left.file("note.txt", "text");
    left.file("ignored.bin", "binary");
    let metadata = std::fs::symlink_metadata(&path).unwrap();
    let mut ws = workspace(&left, &right);
    ws.left.set_search_query("glob:*.txt");
    ws.left.set_cursor(1);
    ws.left.toggle_select(path);

    ws.execute(Command::FilterByCursorOwner);
    ws.execute(Command::FilterByCursorGroup);

    let facets = ws.left.facets();
    let uid = u64::from(metadata.uid());
    let gid = u64::from(metadata.gid());
    assert_eq!(facets.owner_uid, Some((uid, false)));
    assert_eq!(facets.group_gid, Some((gid, false)));
    assert_eq!(ws.left.search_query(), "glob:*.txt");
    assert_eq!(ws.left.cursor_entry().unwrap().name, "note.txt");
    assert_eq!(ws.left.selected_count(), 1);
    assert!(ws.right.facets().is_empty());
    let query = crate::query::from_panel_filter(ws.left.search_query(), &facets);
    assert_eq!(
        query.to_expression(),
        format!("filter:glob:*.txt uid:{uid} gid:{gid}")
    );
    assert_eq!(
        crate::query::Query::parse(&query.to_expression(), query.mode).unwrap(),
        query
    );
}

#[cfg(unix)]
#[test]
fn cursor_permission_filter_requires_an_exact_mode() {
    use std::os::unix::fs::PermissionsExt;
    let (left, right) = (TempDir::new(), TempDir::new());
    for (name, mode) in [("a.txt", 0o640), ("b.txt", 0o644), ("c.txt", 0o640)] {
        let path = left.file(name, "content");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    let mut ws = workspace(&left, &right);
    ws.left.set_cursor(1);
    ws.execute(Command::FilterByCursorPermissions);
    let names: Vec<_> = ws
        .left
        .filtered_entries()
        .into_iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names, ["a.txt", "c.txt"]);
    let query = crate::query::from_panel_filter("", &ws.left.facets());
    assert_eq!(query.to_expression(), "perm:0640+7137-");
}

#[test]
fn find_with_pane_filter_requests_the_chosen_scope() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let mut ws = workspace(&left, &right);
    ws.drain_ui_requests();
    for (command, recursive) in [
        (Command::FindInFolderWithPaneFilter, false),
        (Command::FindWithPaneFilter, true),
    ] {
        ws.left.set_search_query("");
        ws.execute(command);
        assert!(ws.drain_ui_requests().is_empty());
        ws.left.set_search_query("report");
        ws.execute(command);
        assert_eq!(
            ws.drain_ui_requests(),
            vec![UiRequest::FindWithPaneFilter { recursive }]
        );
    }
}

#[test]
fn open_background_folders_in_opposite_pane_preserves_both_active_tabs() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let first = left.dir("first");
    let second = left.dir("second");
    let mut ws = workspace(&left, &right);
    let source = ws.active;
    let target = source.other();

    assert!(!ws.open_background_folders(target, vec![first.clone(), PathBuf::from("relative")]));
    assert_eq!(ws.tab_count(target), 1);
    assert!(ws.open_background_folders(target, vec![first.clone(), second.clone()]));

    assert_eq!(ws.active, source);
    assert_eq!(ws.tab_count(source), 1);
    assert_eq!(ws.active_tab_index(target), 0);
    assert_eq!(ws.tab_count(target), 3);
    assert_eq!(
        ws.tab_path_for_copy(target, 1),
        Some(first.display().to_string())
    );
    assert_eq!(
        ws.tab_path_for_copy(target, 2),
        Some(second.display().to_string())
    );
}

#[test]
fn filter_by_cursor_stem_matches_only_literal_base_name() {
    let (left, right) = (TempDir::new(), TempDir::new());
    for name in ["a+b.pdf", "a+b.txt", "A+B", "a+b.tar.gz", "ab.txt"] {
        left.file(name, "");
    }
    let mut ws = workspace(&left, &right);
    ws.left.set_cursor(row_of(&ws.left, "a+b.pdf"));

    ws.execute(Command::FilterByCursorStem);

    let shown: std::collections::HashSet<_> = ws
        .left
        .filtered_indices()
        .iter()
        .filter_map(|&index| ws.left.entries().get(index))
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(shown, ["a+b.pdf", "a+b.txt", "A+B"].into());
    assert!(ws.right.search_query().is_empty());
}

#[test]
fn exclude_cursor_extension_keeps_other_types_and_the_text_filter() {
    let (left, right) = (TempDir::new(), TempDir::new());
    for name in ["report.pdf", "report2.PDF", "report.txt", "other.txt"] {
        left.file(name, "");
    }
    let mut ws = workspace(&left, &right);
    ws.left.set_search_query("'report");
    ws.left.set_cursor(row_of(&ws.left, "report.pdf"));

    ws.execute(Command::ExcludeCursorExtension);

    let shown: Vec<_> = ws
        .left
        .filtered_indices()
        .iter()
        .map(|&index| ws.left.entries()[index].name.as_str())
        .collect();
    assert_eq!(shown, ["report.txt"]);
    assert_eq!(ws.left.search_query(), "'report");
    assert!(ws.right.facets().excluded_extensions.is_empty());
}

#[test]
fn filter_by_cursor_extension_supports_files_without_a_suffix() {
    let (left, right) = (TempDir::new(), TempDir::new());
    for name in ["README", ".gitignore", "report.txt"] {
        left.file(name, "");
    }
    left.dir("docs");
    let mut ws = workspace(&left, &right);
    if !ws.left.show_hidden() {
        let _ = ws.left.toggle_hidden();
    }
    ws.left.set_cursor(row_of(&ws.left, "README"));
    ws.execute(Command::FilterByCursorExtension);

    let shown: std::collections::HashSet<_> = ws
        .left
        .filtered_indices()
        .iter()
        .map(|&index| ws.left.entries()[index].name.as_str())
        .collect();
    assert_eq!(shown, ["README", ".gitignore"].into());
    let query = crate::query::from_panel_filter(ws.left.search_query(), &ws.left.facets());
    let parsed = crate::query::Query::parse(&query.to_expression(), query.mode).unwrap();
    assert_eq!(parsed.predicates, query.predicates);
}

#[test]
fn filter_by_selected_extensions_includes_suffixless_files_in_a_mixed_group() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let readme = left.file("README", "");
    let pdf = left.file("report.pdf", "");
    left.file("guide.PDF", "");
    left.file("Makefile", "");
    left.file("notes.txt", "");
    left.dir("folder");
    let mut ws = workspace(&left, &right);
    ws.left.toggle_select(readme);
    ws.left.toggle_select(pdf);

    ws.execute(Command::FilterBySelectedExtensions);

    let shown: std::collections::HashSet<_> = ws
        .left
        .filtered_indices()
        .iter()
        .map(|&index| ws.left.entries()[index].name.as_str())
        .collect();
    assert_eq!(
        shown,
        ["README", "Makefile", "report.pdf", "guide.PDF"].into()
    );
    let query = crate::query::from_panel_filter(ws.left.search_query(), &ws.left.facets());
    let parsed = crate::query::Query::parse(&query.to_expression(), query.mode).unwrap();
    assert_eq!(parsed.predicates, query.predicates);
}

#[test]
fn exclude_cursor_extension_hides_suffixless_files_but_keeps_folders() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("README", "");
    left.file("report.pdf", "");
    left.dir("docs");
    let mut ws = workspace(&left, &right);
    ws.left.set_cursor(row_of(&ws.left, "README"));

    ws.execute(Command::ExcludeCursorExtension);

    let shown: std::collections::HashSet<_> = ws
        .left
        .filtered_indices()
        .iter()
        .map(|&index| ws.left.entries()[index].name.as_str())
        .collect();
    assert_eq!(shown, ["docs", "report.pdf"].into());
    let query = crate::query::from_panel_filter(ws.left.search_query(), &ws.left.facets());
    let parsed = crate::query::Query::parse(&query.to_expression(), query.mode).unwrap();
    assert_eq!(
        parsed.predicates,
        vec![crate::query::Predicate::ExcludeNoExtension]
    );
}

#[test]
fn add_cursor_extension_to_filter_keeps_previous_extensions_without_duplicates() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("report.pdf", "");
    left.file("README", "");
    left.file("notes.txt", "");
    let mut ws = workspace(&left, &right);
    ws.left.set_cursor(row_of(&ws.left, "report.pdf"));
    ws.execute(Command::FilterByCursorExtension);
    ws.left.toggle_filter_pause();
    ws.left.set_cursor(row_of(&ws.left, "README"));

    ws.execute(Command::AddCursorExtensionToFilter);
    ws.execute(Command::AddCursorExtensionToFilter);

    let facets = ws.left.facets();
    assert_eq!(&*facets.extensions, ["pdf", crate::query::NO_EXTENSION]);
    assert!(ws.right.facets().extensions.is_empty());
}

#[test]
fn add_cursor_extension_to_exclusions_keeps_previous_exclusions() {
    let (left, right) = (TempDir::new(), TempDir::new());
    left.file("report.pdf", "");
    left.file("README", "");
    left.file("notes.txt", "");
    let mut ws = workspace(&left, &right);
    ws.left.set_cursor(row_of(&ws.left, "report.pdf"));
    ws.execute(Command::ExcludeCursorExtension);
    ws.left.focus_child("README".into());

    ws.execute(Command::AddCursorExtensionToExclusions);

    assert_eq!(
        &*ws.left.facets().excluded_extensions,
        ["pdf", crate::query::NO_EXTENSION]
    );
    let shown: Vec<_> = ws
        .left
        .filtered_indices()
        .iter()
        .map(|&index| ws.left.entries()[index].name.as_str())
        .collect();
    assert_eq!(shown, ["notes.txt"]);
}

#[test]
fn select_more_with_selected_extensions_uses_only_visible_file_seeds() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let pdf = left.file("show-a.pdf", "");
    let no_suffix = left.file("show-readme", "");
    let hidden_seed = left.file("outside.txt", "");
    let other_pdf = left.file("show-b.PDF", "");
    let other_no_suffix = left.file("show-makefile", "");
    let txt = left.file("show-notes.txt", "");
    let folder = left.dir("show-folder.pdf");
    let mut ws = workspace(&left, &right);
    for seed in [&pdf, &no_suffix, &hidden_seed] {
        ws.left.toggle_select(seed.clone());
    }
    ws.left.set_search_query("'show");

    ws.execute(Command::SelectLikeSelectedExtensions);

    for picked in [&pdf, &no_suffix, &hidden_seed, &other_pdf, &other_no_suffix] {
        assert!(ws.left.is_selected(picked));
    }
    assert!(!ws.left.is_selected(&txt));
    assert!(!ws.left.is_selected(&folder));
}

#[test]
fn select_more_with_selected_stems_matches_multiple_names_and_skips_folders() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let report = left.file("report.pdf", "");
    let notes = left.file("notes", "");
    let report_text = left.file("Report.txt", "");
    let notes_markdown = left.file("notes.md", "");
    let nested_suffix = left.file("report.tar.gz", "");
    let folder = left.dir("notes.pdf");
    let mut ws = workspace(&left, &right);
    ws.left.toggle_select(report.clone());
    ws.left.toggle_select(notes.clone());

    ws.execute(Command::SelectLikeSelectedStems);

    for path in [&report, &notes, &report_text, &notes_markdown] {
        assert!(ws.left.is_selected(path));
    }
    assert!(!ws.left.is_selected(&nested_suffix));
    assert!(!ws.left.is_selected(&folder));
}

#[test]
fn search_match_preview_pins_text_and_refuses_a_changed_file() {
    let (left, right) = (TempDir::new(), TempDir::new());
    let path = left.file("notes.md", "first\nmatch\n");
    let mut ws = workspace(&left, &right);
    let expected = crate::panel::PreviewIdentity::from_entry(&entry_for(&path));
    ws.preview_search_match(ActivePanel::Left, expected.clone())
        .unwrap();
    assert_eq!(
        ws.right.preview,
        Some(PreviewContent::Pending(expected.clone()))
    );
    assert!(ws.right.preview_pinned);
    std::fs::write(path, b"changed").unwrap();
    assert!(
        ws.preview_search_match(ActivePanel::Left, expected)
            .is_err()
    );
}
