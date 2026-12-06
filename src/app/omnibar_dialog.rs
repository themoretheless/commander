//! Omnibar (Cmd+K / Cmd+L / Cmd+P): one input for jumping to folders, typing
//! a path, running a command, starting a search, or a shell line. The input
//! grammar lives in `crate::omnibar`; command ranking in `crate::command`.

use super::*;
use crate::omnibar::OmnibarMode;

/// Open omnibar state. The path probe exists only while the input is a path,
/// so folder validation stays off the UI thread exactly as before.
pub struct OmnibarState {
    pub(crate) input: String,
    pub(crate) opening_panel: ActivePanel,
    opening_tab_revision: u64,
    recent_base: PathBuf,
    recent_scoped: bool,
    pub(crate) selected: usize,
    pub(crate) probe: Option<crate::path_probe::PathProbeController>,
    /// Path input submitted with Enter before the probe finished; it goes
    /// once the probe validates that same input.
    pending_go: Option<(String, PathDestination)>,
    pub(crate) assigning_slot: bool,
    pub(crate) favorites: crate::bookmarks::Bookmarks,
    pub(crate) favorite_cache: crate::favorite_search::Cache,
    pub(crate) favorite_scope: crate::favorite_search::Scope,
    pub(crate) favorite_mode: crate::favorite_search::SearchMode,
    pub(crate) favorite_case: crate::favorite_search::CaseMode,
    pub(crate) favorite_target: crate::workspace::FavoriteTarget,
    list_submit: Option<String>,
    saved_search_pane: Option<ActivePanel>,
    edit_saved_search: bool,
    tabs: Vec<crate::tab_search::Entry>,
    tab_search: crate::tab_search::Search,
    tab_options: crate::tab_search::Options,
    tab_folder: Option<std::path::PathBuf>,
    last_tab_close: Option<(crate::tab_search::Entry, u64)>,
    last_tab_group_close: Option<([usize; 2], u64)>,
    closed_tab_query: String,
    tab_import: String,
    tab_import_pane: ActivePanel,
    tab_import_skip_open: bool,
    tab_import_reveal: bool,
    tab_import_grouped: bool,
}

#[cfg(feature = "visual-qa")]
impl OmnibarState {
    pub(crate) fn tab_picker_snapshot(&self) -> serde_json::Value {
        let entry = |e: &crate::tab_search::Entry| serde_json::json!({"side":e.side_label(),"index":e.index,"revision":e.revision,"path":e.path.to_string_lossy(),"name":e.name,"current":e.current,"focused":e.focused,"protected":e.protected,"pin":e.pin.as_ref().map(|p|p.to_string_lossy())});
        serde_json::json!({"input":self.input,"scope":self.tab_options.scope.label(),"selected":self.selected,"entries":self.tabs.iter().map(entry).collect::<Vec<_>>(),"matches":self.tab_search.rows.iter().map(|&i|entry(&self.tabs[i])).collect::<Vec<_>>(),"too_long":self.tab_search.too_long})
    }
    pub(crate) fn recent_scope_snapshot(&self) -> serde_json::Value {
        serde_json::json!({"base":self.recent_base,"enabled":self.recent_scoped,"query":self.input,"selected":self.selected})
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OmniRow {
    Tab(crate::tab_search::Entry),
    Folder {
        path: std::path::PathBuf,
        pinned: bool,
    },
    Favorite {
        path: std::path::PathBuf,
        name: String,
        slot: Option<u8>,
    },
    Command(usize),
    SavedSearch {
        name: String,
        root: PathBuf,
        pinned: bool,
    },
    QuickSlot {
        slot: u8,
        name: String,
        path: std::path::PathBuf,
    },
    AssignSlotPrompt,
    AssignSlot(u8),
}

fn tab_scope_controls(
    ui: &mut egui::Ui,
    scope: &mut crate::tab_search::Scope,
    opening_panel: ActivePanel,
) -> bool {
    let before = *scope;
    ui.horizontal_wrapped(|ui| {
        ui.label("Show tabs in:");
        for value in crate::tab_search::Scope::choices(opening_panel) {
            let response=ui.selectable_value(scope,value,value.label()).on_hover_text("Search only the chosen pane's tabs. This changes the list without changing pane focus or loading folders. Resets on reopen.");
            #[cfg(any(test,feature="visual-qa"))]
            ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new(("tab-picker-scope",value.label())),response.rect));
            #[cfg(not(any(test,feature="visual-qa")))]
            let _=response;
        }
    });
    *scope != before
}

fn search_field_controls(
    ui: &mut egui::Ui,
    scope: &mut crate::favorite_search::Scope,
    _picker_id: &str,
) -> bool {
    let before = *scope;
    ui.horizontal_wrapped(|ui| {
        ui.small("Search in:");
        for value in crate::favorite_search::Scope::ALL {
            let response = ui.selectable_value(scope, value, value.label()).on_hover_text("Name searches the item label. Full path searches the complete folder path. Name + path ranks name matches first. Resets when the switcher closes.");
            #[cfg(any(test, feature="visual-qa"))]
            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new((_picker_id,value.label())),response.rect));
            #[cfg(not(any(test, feature="visual-qa")))]
            let _ = response;
        }
    });
    *scope != before
}

fn search_mode_controls(
    ui: &mut egui::Ui,
    mode: &mut crate::favorite_search::SearchMode,
    _picker_id: &str,
) -> bool {
    let before = *mode;
    ui.horizontal_wrapped(|ui| {
        ui.small("Matching:");
        for value in crate::favorite_search::SearchMode::ALL {
            let response = ui.selectable_value(mode, value, value.label()).on_hover_text("Match the selected fields. Literal searches a substring; Exact and Glob match the whole field. Glob * stays within a path component; ** can cross folders; ? matches one UTF-8 byte. Regex uses Rust regex syntax. Invalid patterns show no results. Resets on close.");
            #[cfg(any(test, feature="visual-qa"))]
            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new((_picker_id, value.label())), response.rect));
            #[cfg(not(any(test, feature="visual-qa")))]
            let _ = response;
        }
    });
    *mode != before
}

fn search_case_controls(
    ui: &mut egui::Ui,
    mode: &mut crate::favorite_search::CaseMode,
    _picker_id: &str,
) -> bool {
    let before = *mode;
    ui.horizontal_wrapped(|ui| {
        ui.small("Letter case:");
        for (value, label) in [
            (crate::favorite_search::CaseMode::Ignore, "Ignore case"),
            (crate::favorite_search::CaseMode::Smart, "Smart case"),
            (crate::favorite_search::CaseMode::Match, "Match case"),
        ] {
            let response = ui.selectable_value(mode, value, label)
                .on_hover_text("Applies to names and paths. Smart case is case-sensitive when the query contains uppercase letters. Resets when the switcher closes.");
            #[cfg(any(test, feature="visual-qa"))]
            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new((_picker_id,label)),response.rect));
            #[cfg(not(any(test, feature="visual-qa")))]
            let _ = response;
        }
    });
    *mode != before
}

fn recent_order_controls(
    ui: &mut egui::Ui,
    current: crate::panel::RecentOrder,
) -> (bool, Option<crate::panel::RecentOrder>) {
    let mut interaction = false;
    let mut requested = None;
    ui.horizontal_wrapped(|ui| {
        ui.small("Recent folders:");
        for (order, label) in [
            (crate::panel::RecentOrder::Frecency, "Frequent + recent"),
            (crate::panel::RecentOrder::Chronological, "Recent first"),
            (crate::panel::RecentOrder::Frequency, "Most visited"),
        ] {
            let response = ui.selectable_label(current == order, label);
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| {
                data.insert_temp(egui::Id::new(("recent-order", label)), response.rect);
                data.insert_temp(egui::Id::new(("recent-order-id", label)), response.id);
            });
            interaction |= response.has_focus() || response.lost_focus() || response.clicked();
            if response.clicked() && current != order {
                requested = Some(order);
            }
        }
    });
    (interaction, requested)
}

fn recent_match_control(
    ui: &mut egui::Ui,
    current: crate::panel::RecentMatchMode,
) -> (bool, Option<crate::panel::RecentMatchMode>) {
    let mut ordered = current == crate::panel::RecentMatchMode::OrderedTerms;
    let response=ui.checkbox(&mut ordered,"Ordered path terms").on_hover_text("Match space-separated path fragments in order, ignoring case. The last positive fragment must occur in the final folder name. Use ^text for the start of a path and text$ for its end. After a positive term, !text, !^text and !text$ exclude matching paths. Use a separate | between alternatives (work src$ | tests$). Escape literal operators with \\. Use backslash before a space to keep it inside one fragment (project\\ alpha). Recent folders only; disable for fuzzy matching.");
    #[cfg(any(test, feature = "visual-qa"))]
    ui.ctx().data_mut(|data| {
        data.insert_temp(egui::Id::new("recent-match-mode"), response.rect);
        data.insert_temp(egui::Id::new("recent-match-mode-id"), response.id);
    });
    (
        response.has_focus() || response.lost_focus() || response.changed(),
        response.changed().then_some(if ordered {
            crate::panel::RecentMatchMode::OrderedTerms
        } else {
            crate::panel::RecentMatchMode::Fuzzy
        }),
    )
}

fn recent_scope_control(
    ui: &mut egui::Ui,
    current: bool,
    base: &std::path::Path,
) -> (bool, Option<bool>) {
    let mut scoped = current;
    let response=ui.checkbox(&mut scoped,"Recent folders under current folder")
        .on_hover_text("Limit recent destinations to the folder captured when this switcher opened and its descendants. Applies only to recent folders and resets when the switcher closes.");
    #[cfg(any(test, feature = "visual-qa"))]
    ui.ctx().data_mut(|data| {
        data.insert_temp(egui::Id::new("recent-base-scope"), response.rect);
        data.insert_temp(egui::Id::new("recent-base-scope-id"), response.id);
    });
    if scoped {
        let text = base.to_string_lossy().escape_debug().to_string();
        ui.add(egui::Label::new(format!("Within: {text}")).truncate())
            .on_hover_text(text);
    }
    (
        response.has_focus() || response.lost_focus() || response.changed(),
        response.changed().then_some(scoped),
    )
}

fn recent_forget_control(ui: &mut egui::Ui, row: Option<&OmniRow>) -> (bool, Option<PathBuf>) {
    let path = match row {
        Some(OmniRow::Folder {
            path,
            pinned: false,
        }) => Some(path),
        _ => None,
    };
    let response = ui.add_enabled(path.is_some(), egui::Button::new("Forget recent folder"))
        .on_hover_text("Remove the selected recent folder and its usage rank from the quick switcher. Revisiting remembers it again.");
    #[cfg(any(test, feature = "visual-qa"))]
    ui.ctx().data_mut(|data| {
        data.insert_temp(egui::Id::new("omnibar-forget-recent-id"), response.id);
        data.insert_temp(egui::Id::new("omnibar-forget-recent"), response.rect);
    });
    let interaction = response.has_focus() || response.lost_focus() || response.clicked();
    (
        interaction,
        if response.clicked() {
            path.cloned()
        } else {
            None
        },
    )
}

enum TabEdit {
    CloseProtection,
    PinnedFolder,
    FullPathLabel,
    Title(String),
    Duplicate,
    OpenReturnPointInBackground,
    CopyToOtherPane,
    MoveToOtherPane,
    Reorder(usize),
}

enum TabImportMode {
    Folders,
    Reveal,
    Grouped,
}

enum OmniAction {
    Tab(crate::tab_search::Entry),
    CopyTabPath(crate::tab_search::Entry),
    ShowTabsForFolder(crate::tab_search::Entry),
    CopyTabReturnPoint(crate::tab_search::Entry),
    CopyShownTabPaths(Vec<crate::tab_search::Entry>, bool),
    CopyShownTabsToOtherPane(Vec<crate::tab_search::Entry>),
    CloseTabs(Vec<crate::tab_search::Entry>),
    EditTabs(
        Vec<crate::tab_search::Entry>,
        crate::workspace::tabs::TabBatchEdit,
    ),
    CloseTab(crate::tab_search::Entry),
    EditTab(crate::tab_search::Entry, TabEdit),
    UndoTabClose,
    UndoTabGroupClose,
    ReopenRecentTabs(ActivePanel, ActivePanel, Vec<usize>, u64),
    ForgetRecentTabs(ActivePanel, Vec<usize>, u64),
    CopyRecentTabPaths(Vec<PathBuf>, bool, u64),
    ImportTabPaths(ActivePanel, Vec<PathBuf>, TabImportMode, u64),
    SortTabs(ActivePanel, crate::workspace::tabs::TabSort, u64),
    Go(std::path::PathBuf),
    RevealPath {
        path: PathBuf,
        side: ActivePanel,
    },
    RevealPathInTab {
        path: PathBuf,
        activate: bool,
    },
    OpenFolderInOtherPane(PathBuf),
    CopyFolderLocation(PathBuf, bool),
    CopyEntryLocation(PathBuf, crate::clipboard::PathStyle),
    OpenTypedFile(PathBuf),
    PreviewTypedFile(PathBuf),
    BookmarkFolderLocation(PathBuf),
    SetFolderReturnPoint(PathBuf),
    FindAt(PathBuf),
    OpenFolderTab {
        path: PathBuf,
        side: ActivePanel,
        activate: bool,
        favorite: bool,
    },
    Favorite(std::path::PathBuf),
    Run(String, crate::command::Command),
    SavedSearch(String),
    ChooseSlot,
    Search(String),
    Shell(String),
}

fn row_action(row: &OmniRow, matches: &[crate::command::CommandMatch]) -> OmniAction {
    match row {
        OmniRow::Tab(entry) => OmniAction::Tab(entry.clone()),
        OmniRow::Folder { path, .. } => OmniAction::Go(path.clone()),
        OmniRow::Favorite { path, .. } => OmniAction::Favorite(path.clone()),
        OmniRow::SavedSearch { name, .. } => OmniAction::SavedSearch(name.clone()),
        OmniRow::Command(index) => {
            OmniAction::Run(matches[*index].label.to_string(), matches[*index].command)
        }
        OmniRow::QuickSlot { slot, .. } => OmniAction::Run(
            format!("Jump to slot {slot}"),
            crate::command::Command::JumpSlot(*slot),
        ),
        OmniRow::AssignSlotPrompt => OmniAction::ChooseSlot,
        OmniRow::AssignSlot(slot) => OmniAction::Run(
            format!("Assign quick-jump slot {slot}"),
            crate::command::Command::AssignSlot(*slot),
        ),
    }
}

fn list_submit_ready(enter: bool, pending: &mut Option<String>, input: &str) -> bool {
    let deferred = pending.take().is_some_and(|submitted| submitted == input);
    enter || deferred
}

/// Modes whose Enter action is built from the input snapshot taken before the
/// text edit was drawn. When the edit changes the input in the same frame, the
/// ranked rows/matches no longer describe it and must not be submitted.
fn enter_uses_ranked_input(mode: &OmnibarMode<'_>) -> bool {
    matches!(
        mode,
        OmnibarMode::Jump(_)
            | OmnibarMode::Command(_)
            | OmnibarMode::Search(_)
            | OmnibarMode::Shell(_)
    )
}

fn enter_target(selected: usize, focused: Option<usize>, enabled: &[bool]) -> Option<usize> {
    let index = focused.unwrap_or(selected);
    enabled
        .get(index)
        .copied()
        .unwrap_or(false)
        .then_some(index)
}

fn consume_folder_tab_shortcut(ctx: &egui::Context, mode: &OmnibarMode<'_>) -> Option<bool> {
    if !matches!(
        mode,
        OmnibarMode::Jump(_) | OmnibarMode::Favorites(_) | OmnibarMode::Path(_)
    ) {
        return None;
    }
    ctx.input_mut(|input| {
        let mut activate = None;
        input.events.retain(|event| {
            let egui::Event::Key {
                key: egui::Key::Enter,
                pressed: true,
                repeat,
                modifiers,
                ..
            } = event
            else {
                return true;
            };
            if !modifiers.command {
                return true;
            }
            if !repeat && !modifiers.alt && activate.is_none() {
                activate = Some(modifiers.shift);
            }
            false
        });
        activate
    })
}

fn folder_tab_action(row: &OmniRow, side: ActivePanel, activate: bool) -> Option<OmniAction> {
    let (path, favorite) = match row {
        OmniRow::Folder { path, pinned } => (path, *pinned),
        OmniRow::Favorite { path, .. } => (path, true),
        _ => return None,
    };
    Some(OmniAction::OpenFolderTab {
        path: path.clone(),
        side,
        activate,
        favorite,
    })
}

/// Show `path` with the home folder abbreviated to `~`. Component-aware, so
/// a sibling such as `/home/user2` is never turned into `~2`.
fn home_relative_display(path: &std::path::Path, home: Option<&std::path::Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
    }
}

/// Jump-mode rows: pinned folders, then visited folders not already listed,
/// then `commands` ranked command rows.
fn jump_rows(
    pinned: impl IntoIterator<Item = std::path::PathBuf>,
    visited: impl IntoIterator<Item = std::path::PathBuf>,
    commands: usize,
) -> Vec<OmniRow> {
    let mut rows: Vec<OmniRow> = pinned
        .into_iter()
        .map(|path| OmniRow::Folder { path, pinned: true })
        .collect();
    for path in visited {
        if !rows
            .iter()
            .any(|row| matches!(row, OmniRow::Folder { path: listed, .. } if *listed == path))
        {
            rows.push(OmniRow::Folder {
                path,
                pinned: false,
            });
        }
    }
    rows.extend((0..commands).map(OmniRow::Command));
    rows
}

/// Move the selection one step, skipping rows that cannot run, and never
/// rest on a disabled row. `enabled` has one flag per row.
fn step_selection(enabled: &[bool], selected: usize, up: bool, down: bool) -> usize {
    let Some(last) = enabled.len().checked_sub(1) else {
        return 0;
    };
    let mut selected = selected.min(last);
    if down && let Some(next) = (selected + 1..=last).find(|&row| enabled[row]) {
        selected = next;
    }
    if up && let Some(previous) = (0..selected).rev().find(|&row| enabled[row]) {
        selected = previous;
    }
    if !enabled[selected]
        && let Some(first) = enabled.iter().position(|&row| row)
    {
        selected = first;
    }
    selected
}

/// Enter in path mode. Goes when the probe has validated this exact input;
/// while the probe is still waiting or checking, the submit is remembered
/// and fires once it turns valid. Editing the input or a probe error drops
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathDestination {
    Current,
    OtherPane,
    Tab { activate: bool },
}

fn path_submit(
    destination: Option<PathDestination>,
    pending: &mut Option<(String, PathDestination)>,
    input: &str,
    status: Option<&crate::path_probe::ProbeStatus>,
    validated: Option<&std::path::Path>,
) -> Option<(PathBuf, PathDestination)> {
    use crate::path_probe::ProbeStatus;
    if pending
        .as_ref()
        .is_some_and(|(pending, _)| pending != input)
    {
        *pending = None;
    }
    let destination =
        destination.or_else(|| pending.as_ref().map(|(_, destination)| *destination))?;
    if let Some(path) = validated {
        *pending = None;
        return Some((path.to_path_buf(), destination));
    }
    *pending = matches!(
        status,
        Some(ProbeStatus::Waiting | ProbeStatus::Busy | ProbeStatus::Checking)
    )
    .then(|| (input.to_string(), destination));
    None
}

fn typed_path_action(
    path: PathBuf,
    destination: PathDestination,
    source: ActivePanel,
    is_entry: bool,
) -> OmniAction {
    match (destination, is_entry) {
        (PathDestination::Current, true) => OmniAction::RevealPath { path, side: source },
        (PathDestination::OtherPane, true) => OmniAction::RevealPath {
            path,
            side: source.other(),
        },
        (PathDestination::Tab { activate }, true) => OmniAction::RevealPathInTab { path, activate },
        (PathDestination::Current, false) => OmniAction::Go(path),
        (PathDestination::OtherPane, false) => OmniAction::OpenFolderInOtherPane(path),
        (PathDestination::Tab { activate }, false) => OmniAction::OpenFolderTab {
            path,
            side: source,
            activate,
            favorite: false,
        },
    }
}

fn typed_file_open_request(path: PathBuf) -> Option<crate::ports::OpenRequest> {
    (path.is_absolute() && path.is_file()).then_some(crate::ports::OpenRequest::OpenPath(path))
}

fn format_entry_location(
    path: &std::path::Path,
    style: crate::clipboard::PathStyle,
) -> Result<String, &'static str> {
    use crate::clipboard::PathStyle;

    let text = match style {
        PathStyle::FullPath => path.to_str(),
        PathStyle::NameOnly => path.file_name().and_then(std::ffi::OsStr::to_str),
        PathStyle::NameWithoutExtension => path.file_stem().and_then(std::ffi::OsStr::to_str),
        PathStyle::ParentPath => path.parent().and_then(std::path::Path::to_str),
        PathStyle::ParentFileUrl => {
            let parent = path.parent().ok_or("The file has no containing folder")?;
            return format_entry_location(parent, PathStyle::FileUrl);
        }
        PathStyle::FileUrl => {
            if !path.is_absolute() {
                return Err("A file link requires an absolute path");
            }
            #[cfg(windows)]
            return crate::clipboard::windows_drive_file_url(path)
                .ok_or("A file link requires a local drive path representable as UTF-8");
            #[cfg(not(windows))]
            return Ok(crate::clipboard::format(&[path.to_path_buf()], style, None));
        }
        _ => return Err("Unsupported file location format"),
    };
    text.map(str::to_owned)
        .ok_or("The file location cannot be represented as UTF-8 text")
}

/// "1 saved search", "N saved searches".
fn saved_searches_label(count: usize) -> String {
    if count == 1 {
        "1 saved search".to_string()
    } else {
        format!("{count} saved searches")
    }
}

/// The clipboard style each copy-path command uses.
const fn copy_style(command: crate::command::Command) -> Option<crate::clipboard::PathStyle> {
    use crate::clipboard::PathStyle;
    use crate::command::Command;
    match command {
        Command::CopyPathForwardSlash => Some(PathStyle::FullPathForwardSlash),
        Command::CopyPathBackslash => Some(PathStyle::FullPathBackslash),
        Command::CopyPath => Some(PathStyle::FullPath),
        Command::CopyName => Some(PathStyle::NameOnly),
        Command::CopyNameWithoutExtension => Some(PathStyle::NameWithoutExtension),
        Command::CopyParentPathWithSeparator => Some(PathStyle::ParentPathWithSeparator),
        Command::CopyParentPath => Some(PathStyle::ParentPath),
        Command::CopyParentFileUrl => Some(PathStyle::ParentFileUrl),
        Command::CopyFileUrl => Some(PathStyle::FileUrl),
        Command::CopyShellPath => Some(PathStyle::ShellEscaped),
        Command::CopyRelativePath => Some(PathStyle::RelativeToOther),
        _ => None,
    }
}

/// Preview for a copy-path command: the exact text it would copy when one
/// item is picked (the six rows differ only there), else the item count.
fn copy_preview(
    style: crate::clipboard::PathStyle,
    paths: &[std::path::PathBuf],
    other_root: &std::path::Path,
    picked: usize,
) -> String {
    if picked == 1 && paths.len() == 1 {
        crate::clipboard::format(paths, style, Some(other_root))
    } else {
        format!("{picked} item(s)")
    }
}

/// Accessible name of the omnibar input: includes the mode, which is shown
/// only as a separate badge and changes as a prefix is typed.
fn input_accessible_label(mode: &OmnibarMode<'_>) -> String {
    format!("Omnibar, {} mode", mode.label())
}

fn dynamic_row_matches(label: &str, query: &str) -> bool {
    let label = label.to_lowercase();
    query
        .split_whitespace()
        .all(|word| label.contains(&word.to_lowercase()))
}

/// Omnibar result navigation owns unmodified vertical arrows. Consume them
/// before the `TextEdit` is added so it cannot also move its caret.
fn consume_selection_arrows(ctx: &egui::Context) -> (bool, bool) {
    ctx.input_mut(|input| {
        (
            input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
            input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
        )
    })
}

const fn selection_reveal_requested(up: bool, down: bool, input_changed: bool) -> bool {
    up || down || input_changed
}

impl App {
    pub(super) fn bookmark_folder_location(&mut self, path: PathBuf, ctx: &egui::Context) {
        use crate::toasts::ToastKind;

        let (message, kind) = match self.ws.bookmark_folder(path) {
            Ok(0) => (
                "This folder is already in Favorites".into(),
                ToastKind::Info,
            ),
            Ok(_) => ("Folder added to Favorites".into(), ToastKind::Success),
            Err(message) => (message, ToastKind::Error),
        };
        self.toast(ctx, kind, message, false);
    }

    pub(super) fn open_folder_in_other_pane(
        &mut self,
        source: ActivePanel,
        path: &std::path::Path,
        ctx: &egui::Context,
    ) -> bool {
        if !self
            .ws
            .open_folder_at(source, path, crate::workspace::FavoriteTarget::OtherPanel)
        {
            self.toast(
                ctx,
                crate::toasts::ToastKind::Info,
                "Could not open the folder in the other pane",
                false,
            );
            return false;
        }
        if super::update::pane_tool_covers(&self.ui.tools, source.other()) {
            self.ui.tools = super::ui_state::PaneTools::default();
        }
        ctx.request_repaint();
        true
    }

    pub(super) fn copy_folder_location(&mut self, path: PathBuf, url: bool, ctx: &egui::Context) {
        let text = if url {
            super::tabs::format_folder_tab_urls(std::slice::from_ref(&path))
        } else {
            path.into_os_string()
                .into_string()
                .map_err(|_| "The folder path cannot be represented as UTF-8 text")
        };
        match text {
            Ok(text) => {
                let label = if url { "folder link" } else { "folder path" };
                self.write_clipboard(&text, label, ctx);
            }
            Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
        }
    }

    fn persist_recent_change(&mut self, ctx: &egui::Context, success: &str, failure: &str) {
        let snapshot = self.to_session();
        let saved = crate::persistence::report_save(
            "Session",
            crate::session::save_with(self.persistence.as_ref(), &snapshot, &mut self.session_gate),
        )
        .is_some();
        self.toast(
            ctx,
            if saved {
                crate::toasts::ToastKind::Info
            } else {
                crate::toasts::ToastKind::Error
            },
            if saved { success } else { failure },
            false,
        );
    }

    pub(crate) fn open_palette(&mut self, ctx: &egui::Context) {
        self.open_omnibar(ctx, String::new());
    }

    pub(crate) fn open_omnibar(&mut self, ctx: &egui::Context, input: String) {
        let tabs = self.ws.tab_choices();
        let selected = if matches!(OmnibarMode::parse(&input), OmnibarMode::Tabs("")) {
            tabs.iter().position(|entry| entry.focused).unwrap_or(0)
        } else {
            0
        };
        self.ui.modals.palette_input = Some(OmnibarState {
            input,
            opening_panel: self.ws.active,
            opening_tab_revision: self.ws.tab_revision(),
            recent_base: self.ws.active_panel_ref().current_path.clone(),
            recent_scoped: false,
            selected,
            probe: None,
            pending_go: None,
            assigning_slot: false,
            favorites: self.ws.bookmarks.clone(),
            favorite_cache: Default::default(),
            favorite_case: Default::default(),
            favorite_mode: Default::default(),
            favorite_scope: Default::default(),
            favorite_target: crate::workspace::FavoriteTarget::CurrentPanel,
            list_submit: None,
            saved_search_pane: None,
            edit_saved_search: false,
            tabs,
            tab_search: Default::default(),
            tab_options: Default::default(),
            tab_folder: None,
            last_tab_close: None,
            last_tab_group_close: None,
            closed_tab_query: String::new(),
            tab_import: String::new(),
            tab_import_pane: self.ws.active,
            tab_import_skip_open: false,
            tab_import_reveal: false,
            tab_import_grouped: false,
        });
        Self::mark_modal_opened(ctx, UiModal::Palette);
    }

    pub(super) fn show_tabs_for_folder(&mut self, ctx: &egui::Context, path: std::path::PathBuf) {
        self.open_omnibar(ctx, "#".into());
        if let Some(state) = &mut self.ui.modals.palette_input {
            state.tab_folder = Some(path);
            state.selected = 0;
        }
    }

    /// Cmd+L: the omnibar pre-filled with the active folder as a path.
    pub(crate) fn open_path(&mut self, ctx: &egui::Context) {
        let mut current = home_relative_display(
            &self.ws.active_panel_ref().current_path,
            dirs::home_dir().as_deref(),
        );
        if !current.ends_with('/') {
            current.push('/');
        }
        self.open_omnibar(ctx, current);
    }

    /// Cmd+P: the omnibar empty, which lists recent folders first.
    pub(crate) fn open_recent(&mut self, ctx: &egui::Context) {
        self.open_omnibar(ctx, String::new());
    }

    pub(crate) fn show_palette_dialog(&mut self, ctx: &egui::Context) {
        let just_opened = Self::take_modal_opened(ctx, UiModal::Palette);
        let escape_requested = self.take_modal_escape(crate::accessibility::ModalSurface::Palette);
        let Some(state) = self.ui.modals.palette_input.as_ref() else {
            return;
        };
        let t = self.colors;
        let now = ctx.input(|input| input.time);
        let input = state.input.clone();
        let assigning_slot = state.assigning_slot;
        let mode = OmnibarMode::parse(&input);

        // Keep a path probe alive only in path mode, fed from the shared input.
        let state = self.ui.modals.palette_input.as_mut().unwrap();
        match mode {
            OmnibarMode::Path(typed) => {
                // Keep raw input as the async binding; relative resolution uses
                // the native folder captured when this dialog opened.
                let path = typed;
                let state = self.ui.modals.palette_input.as_mut().unwrap();
                if state.probe.is_none() {
                    let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/"));
                    let id = self.issue_transient_nonce();
                    let state = self.ui.modals.palette_input.as_mut().unwrap();
                    state.probe = Some(crate::path_probe::PathProbeController::new_at(
                        id,
                        path.to_string(),
                        home,
                        state.recent_base.clone(),
                        now,
                    ));
                }
                let state = self.ui.modals.palette_input.as_mut().unwrap();
                let probe = state.probe.as_mut().unwrap();
                if probe.input() != path {
                    probe.replace_input(path, now);
                }
                let repaint = ctx.clone();
                let notify: std::sync::Arc<dyn Fn() + Send + Sync> =
                    std::sync::Arc::new(move || repaint.request_repaint());
                probe.drive(
                    now,
                    &self.workload,
                    std::sync::Arc::clone(&self.directory_probe),
                    notify,
                );
                if let Some(delay) = probe.repaint_after(now) {
                    ctx.request_repaint_after(delay);
                }
            }
            _ => {
                // Leaving Path mode drops a deferred Enter, so retyping the
                // same path later needs a fresh Enter to navigate.
                state.probe = None;
                state.pending_go = None;
            }
        }

        // Rows for the current mode.
        let command_query = match mode {
            OmnibarMode::Jump(q) | OmnibarMode::Command(q) => Some(q),
            _ => None,
        };
        // Only commands that get a row are ranked, checked and previewed.
        let shown_commands = command_rows_shown(&mode);
        let mut matches = command_query
            .filter(|_| shown_commands > 0)
            .map(|q| {
                let names = self.ws.listing_column_presets.each_ref().map(|preset| {
                    preset
                        .as_ref()
                        .map(|preset| preset.name.trim())
                        .filter(|name| !name.is_empty())
                });
                if names.iter().any(Option::is_some) {
                    crate::command::rank_with_preset_names(
                        q,
                        &self.palette_usage,
                        self.palette_tick,
                        &names,
                        |command, default| self.custom_shortcuts.hints(command, default),
                    )
                } else if self.custom_shortcuts.is_empty() {
                    crate::command::rank(q, &self.palette_usage, self.palette_tick)
                } else {
                    crate::command::rank_with_shortcuts(
                        q,
                        &self.palette_usage,
                        self.palette_tick,
                        |command, default| self.custom_shortcuts.hints(command, default),
                    )
                }
            })
            .unwrap_or_default();
        matches.truncate(shown_commands);
        #[cfg(feature = "visual-qa")]
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::new("palette-visible-command-labels"),
                Vec::<String>::new(),
            )
        });
        let shortcut_hints: Vec<String> = matches
            .iter()
            .map(|m| {
                let shortcut = if self.open_folder_shortcut_in_foreground {
                    match m.command {
                        crate::command::Command::OpenFolderTab => "Cmd+Up",
                        crate::command::Command::OpenFolderBackgroundTab => "",
                        _ => m.shortcut,
                    }
                } else {
                    m.shortcut
                };
                self.custom_shortcuts.hints(m.command, shortcut).join(" / ")
            })
            .collect();
        let command_context = self.ws.command_context();
        let availabilities: Vec<crate::command::CommandAvailability> = matches
            .iter()
            .map(|m| crate::command::availability(m.command, &command_context))
            .collect();
        let picked = picked_count(self.ws.active_panel_ref());
        let previews: Vec<String> = matches
            .iter()
            .map(|m| self.palette_command_preview(m.command, picked))
            .collect();

        let mut rows: Vec<OmniRow> = Vec::new();
        match mode {
            OmnibarMode::Jump(q) => {
                let (visited, stats) = crate::panel::visit_snapshot();
                let visited = if let Some(state) = self
                    .ui
                    .modals
                    .palette_input
                    .as_ref()
                    .filter(|state| state.recent_scoped)
                {
                    crate::panel::recent_paths_within(&visited, &state.recent_base)
                } else {
                    visited
                };
                let recent_matches = match self.recent_match_mode {
                    crate::panel::RecentMatchMode::Fuzzy => {
                        crate::panel::rank_visited(&visited, q, self.recent_order, &stats)
                    }
                    crate::panel::RecentMatchMode::OrderedTerms => {
                        crate::panel::rank_visited_with_mode(
                            &visited,
                            q,
                            self.recent_order,
                            &stats,
                            self.recent_match_mode,
                        )
                    }
                };
                rows = jump_rows(
                    self.palette_bookmark_matches(q)
                        .into_iter()
                        .take(5)
                        .map(|(_, path)| path),
                    recent_matches
                        .into_iter()
                        .take(if q.is_empty() { 8 } else { 6 })
                        .map(|item| item.path),
                    matches.len(),
                );
            }
            OmnibarMode::Tabs(query) => {
                let state = self.ui.modals.palette_input.as_mut().unwrap();
                state.tab_search.refresh_folder(
                    &state.tabs,
                    query,
                    state.tab_options,
                    state.tab_folder.as_deref(),
                );
                rows = state
                    .tab_search
                    .rows
                    .iter()
                    .map(|&i| OmniRow::Tab(state.tabs[i].clone()))
                    .collect();
            }
            OmnibarMode::Favorites(query) => {
                let state = self.ui.modals.palette_input.as_mut().unwrap();
                state.favorite_cache.refresh_scope(
                    &state.favorites,
                    query,
                    state.favorite_case,
                    state.favorite_mode,
                    state.favorite_scope,
                );
                rows = state
                    .favorite_cache
                    .matches
                    .indices
                    .iter()
                    .map(|&index| {
                        let bookmark = &state.favorites.items[index];
                        OmniRow::Favorite {
                            path: bookmark.path.clone(),
                            name: bookmark.name.clone(),
                            slot: bookmark.slot,
                        }
                    })
                    .collect();
            }
            OmnibarMode::SavedSearches(query) => {
                let needle = query.to_lowercase();
                rows.extend(
                    self.smart_folders_mut()
                        .ordered()
                        .filter(|definition| {
                            super::saved_search_dialog::matches_saved_search(definition, &needle)
                        })
                        .map(|definition| OmniRow::SavedSearch {
                            name: definition.name.clone(),
                            root: definition.root.clone(),
                            pinned: definition.pinned,
                        }),
                );
            }
            OmnibarMode::Command(_) => rows.extend((0..matches.len()).map(OmniRow::Command)),
            OmnibarMode::Path(_) | OmnibarMode::Search(_) | OmnibarMode::Shell(_) => {}
        }
        if assigning_slot {
            rows = (1..=crate::bookmarks::MAX_SLOT)
                .map(OmniRow::AssignSlot)
                .collect();
        } else if let Some(query) = command_query {
            for bookmark in self
                .ws
                .bookmarks
                .items
                .iter()
                .filter(|bookmark| bookmark.slot.is_some())
            {
                let slot = bookmark.slot.unwrap_or_default();
                let label = format!("Jump to slot {slot}: {}", bookmark.name);
                if dynamic_row_matches(&label, query) {
                    rows.push(OmniRow::QuickSlot {
                        slot,
                        name: bookmark.name.clone(),
                        path: bookmark.path.clone(),
                    });
                }
            }
            if matches!(mode, OmnibarMode::Command(_)) && !query.trim().is_empty() {
                let saved = self.smart_folders_mut();
                rows.extend(
                    saved
                        .ordered()
                        .filter(|definition| {
                            dynamic_row_matches(
                                &format!("Run saved search: {}", definition.name),
                                query,
                            )
                        })
                        .take(12)
                        .map(|definition| OmniRow::SavedSearch {
                            name: definition.name.clone(),
                            root: definition.root.clone(),
                            pinned: definition.pinned,
                        }),
                );
            }
            let label = "Assign quick-jump slot";
            if dynamic_row_matches(label, query) {
                rows.push(OmniRow::AssignSlotPrompt);
            }
        }
        #[cfg(feature = "visual-qa")]
        ctx.data_mut(|data| {
            data.insert_temp(
                egui::Id::new("omnibar-visible-recents"),
                rows.iter()
                    .filter_map(|row| match row {
                        OmniRow::Folder {
                            path,
                            pinned: false,
                        } => Some(path.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            )
        });
        let row_enabled = |row: &OmniRow| match row {
            OmniRow::Folder { .. }
            | OmniRow::Favorite { .. }
            | OmniRow::Tab(_)
            | OmniRow::SavedSearch { .. } => true,
            OmniRow::Command(i) => availabilities[*i].enabled,
            OmniRow::QuickSlot { .. } | OmniRow::AssignSlotPrompt | OmniRow::AssignSlot(_) => true,
        };

        let tab_revision = self.ws.tab_revision();
        let has_closed_tabs = [ActivePanel::Left, ActivePanel::Right]
            .into_iter()
            .any(|side| self.ws.closed_tab_count(side) != 0);
        let state = self.ui.modals.palette_input.as_mut().unwrap();
        let (up, down) = consume_selection_arrows(ctx);
        let mut folder_tab_activation = consume_folder_tab_shortcut(ctx, &mode);
        let key_enter = ctx.input(|input| input.key_pressed(egui::Key::Enter));
        let mut enter = if matches!(
            mode,
            OmnibarMode::Favorites(_) | OmnibarMode::Tabs(_) | OmnibarMode::SavedSearches(_)
        ) {
            list_submit_ready(key_enter, &mut state.list_submit, &state.input)
        } else {
            state.list_submit = None;
            key_enter
        };
        let enabled: Vec<bool> = rows.iter().map(row_enabled).collect();
        state.selected = step_selection(&enabled, state.selected, up, down);
        let mut selected = state.selected;
        let validated_path = state.probe.as_ref().and_then(|p| {
            let exact = p.input().to_string();
            p.validated_path(&exact).map(std::path::Path::to_path_buf)
        });
        let validated_entry = state
            .probe
            .as_ref()
            .and_then(|probe| probe.validated_entry(probe.input()))
            .map(std::path::Path::to_path_buf);
        let probe_status = state
            .probe
            .as_ref()
            .map(|p| (p.status().message(), p.status().clone()));
        let probe_input = state.probe.as_ref().map(|p| p.input().to_string());
        let opening_panel = state.opening_panel;
        let recent_base = state.recent_base.clone();
        let recent_scoped = state.recent_scoped;

        let mut requested_recent_scope = None;
        let mut requested_recent_match = None;
        let mut requested_recent_order = None;
        let mut forget_recent = None;
        let mut recent_interaction = false;
        let mut action: Option<OmniAction> = None;
        let mut saved_search_root = None;
        let mut edit_saved_search = false;
        let cancel = escape_requested;
        let width = (ctx.content_rect().width() - 32.0).clamp(280.0, 640.0);
        let mut input_id = None;
        let mut selected_row_id = None;
        let mut focused_row = None;
        let mut reveal_selected = selection_reveal_requested(up, down, false)
            || (just_opened && matches!(mode, OmnibarMode::Tabs(_)));

        let dialog_response=egui::Window::new("Omnibar")
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 56.0])
            .frame(
                Frame::NONE
                    .fill(t.bg_panel)
                    .corner_radius(crate::theme::ROUNDING_MD)
                    .inner_margin(Margin::same(10))
                    .stroke(Stroke::new(1.0_f32, t.border))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 0,
                        color: Color32::from_black_alpha(60),
                    }),
            )
            .show(ctx, |ui| {
                ui.set_width(width);
                let state = self.ui.modals.palette_input.as_mut().unwrap();
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(mode.label())
                            .size(11.0)
                            .strong()
                            .color(t.accent),
                    );
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut state.input)
                            .desired_width(f32::INFINITY)
                            .frame(egui::Frame::NONE)
                            .hint_text("Go to folder, run a command, search\u{2026}")
                            .font(egui::FontId::proportional(15.0))
                            .margin(egui::vec2(6.0, 6.0)),
                    );
                    let label = input_accessible_label(&mode);
                    ui.ctx().accesskit_node_builder(resp.id, |node| {
                        node.set_label(label);
                    });
                    #[cfg(any(test,feature="visual-qa"))]
                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("omnibar-input"),resp.rect));
                    input_id = Some(resp.id);
                    if just_opened {
                        resp.request_focus();
                        if let Some(mut text_state) = egui::TextEdit::load_state(ui.ctx(), resp.id)
                        {
                            let end = egui::text::CCursor::new(state.input.chars().count());
                            text_state
                                .cursor
                                .set_char_range(Some(egui::text::CCursorRange::one(end)));
                            text_state.store(ui.ctx(), resp.id);
                        }
                    }
                    if resp.changed() {
                        folder_tab_activation = None;
                        if matches!(mode, OmnibarMode::Path(_)) {
                            state.pending_go = None;
                            enter = false;
                        }
                        let next_mode = OmnibarMode::parse(&state.input);
                        if matches!(next_mode, OmnibarMode::Tabs(_) | OmnibarMode::SavedSearches(_))
                            || matches!(mode, OmnibarMode::Tabs(_) | OmnibarMode::SavedSearches(_))
                        {
                            rows.clear();
                        }
                        let next_list = matches!(next_mode, OmnibarMode::Favorites(_) | OmnibarMode::Tabs(_) | OmnibarMode::SavedSearches(_));
                        if next_list || matches!(mode, OmnibarMode::Favorites(_) | OmnibarMode::Tabs(_) | OmnibarMode::SavedSearches(_)) {
                            state.list_submit = (next_list && enter).then(|| state.input.clone());
                            enter = false;
                        }
                        if enter_uses_ranked_input(&next_mode) {
                            // The rows and matches above were ranked from the
                            // pre-edit input; never run them for the new text.
                            enter = false;
                        }
                        state.selected = 0;
                        selected = 0;
                        reveal_selected = selection_reveal_requested(up, down, true);
                    }
                });
                if matches!(mode, OmnibarMode::SavedSearches(_)) {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Search in");
                        ui.selectable_value(&mut state.saved_search_pane, None, "Saved folder");
                        for (side, label, root) in [
                            (ActivePanel::Left, "Left pane", &self.ws.left.current_path),
                            (ActivePanel::Right, "Right pane", &self.ws.right.current_path),
                        ] {
                            ui.selectable_value(&mut state.saved_search_pane, Some(side), label)
                                .on_hover_text(root.display().to_string());
                        }
                    });
                    let edit = ui.checkbox(&mut state.edit_saved_search, "Edit query before searching");
                    if edit.changed() {
                        enter = false;
                        state.list_submit = None;
                    }
                    edit_saved_search = state.edit_saved_search;
                    saved_search_root = state.saved_search_pane.map(|side| match side {
                        ActivePanel::Left => self.ws.left.current_path.clone(),
                        ActivePanel::Right => self.ws.right.current_path.clone(),
                    });
                }
                if let OmnibarMode::Favorites(query)=mode {
                    let mode_changed = search_mode_controls(ui, &mut state.favorite_mode, "favorite-picker-mode");
                    let case_changed = search_case_controls(ui, &mut state.favorite_case, "favorite-picker-case");
                    let scope_changed = search_field_controls(ui, &mut state.favorite_scope, "favorite-picker-scope");
                    if mode_changed || case_changed || scope_changed {
                        // Rows were ranked before drawing controls. Retire them until
                        // the next frame; Enter must never open an old-mode match.
                        rows.clear();
                        state.selected=0;
                        selected=0;
                        state.list_submit=None;
                        enter=false;
                        ui.ctx().request_repaint();
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Open in");
                        for (target,label) in [(crate::workspace::FavoriteTarget::CurrentPanel,"Here"),
                            (crate::workspace::FavoriteTarget::OtherPanel,"Other panel"),
                            (crate::workspace::FavoriteTarget::NewTab,"New tab"),
                            (crate::workspace::FavoriteTarget::BackgroundTab,"Background")] {
                            let response=ui.selectable_value(&mut state.favorite_target,target,label);
                            #[cfg(any(test,feature="visual-qa"))]
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("favorite-picker-target",label)),response.rect));
                            #[cfg(not(any(test,feature="visual-qa")))]
                            let _=response;
                        }
                    });
                    ui.small(format!("{} · {} · {} of {} matches · {} Favorites in the opening snapshot",state.favorite_mode.label(),state.favorite_scope.label(),rows.len(),state.favorite_cache.matches.total,state.favorites.items.len()));
                    if let Some(error)=&state.favorite_cache.matches.error { ui.colored_label(t.accent_red,error); }
                    if state.favorite_cache.matches.total>rows.len() {ui.small("Showing the first 100 results; type a name or path to narrow the full list.");}
                    if query.chars().take(129).count()>128 {ui.small("Favorites search is limited to 128 characters.");}
                }
                if let OmnibarMode::Tabs(query) = mode {
                    let previous_options = state.tab_options;
                    ui.horizontal_wrapped(|ui| {
                        ui.small("Tab status:");
                        for status in crate::tab_search::Status::ALL {
                            let response = ui.selectable_value(&mut state.tab_options.status, status, status.label());
                            if status == crate::tab_search::Status::DuplicateFolder {
                                response.on_hover_text("Show tabs sharing the same folder path in one pane, even if the other tab is filtered out.");
                            }
                        }
                    });
                    tab_scope_controls(ui, &mut state.tab_options.scope, opening_panel);
                    ui.horizontal_wrapped(|ui| {
                        for activity in crate::tab_search::Activity::ALL {
                            ui.selectable_value(&mut state.tab_options.activity, activity, activity.label());
                        }
                    });
                    search_case_controls(ui, &mut state.tab_options.case, "tab-picker-case");
                    search_field_controls(ui, &mut state.tab_options.field, "tab-picker-field");
                    search_mode_controls(ui, &mut state.tab_options.mode, "tab-picker-mode");
                    ui.horizontal_wrapped(|ui| {
                        ui.add_enabled(
                            !query.is_empty(),
                            egui::Checkbox::new(&mut state.tab_options.exclude_matches, "Exclude matches"),
                        ).on_hover_text("Keep tabs whose names or paths do not match the query. Pane and status filters still apply.");
                        ui.checkbox(&mut state.tab_options.keep_pane_order, "Keep pane order")
                            .on_hover_text("Show matches in tab order, left pane first, without changing the tab bars.");
                        ui.checkbox(&mut state.tab_options.include_pinned_paths, "Also search pinned paths")
                            .on_hover_text("Include the folder a pinned tab returns to when activated.");
                        ui.checkbox(&mut state.tab_options.include_return_points, "Also search return points");
                        ui.add_enabled(
                            crate::tab_search::supports_word_matching(state.tab_options.mode),
                            egui::Checkbox::new(&mut state.tab_options.match_all_words, "Match all words"),
                        ).on_hover_text("In Fuzzy or Literal mode, require every word in the same name or path, in any order.");
                    });
                    let mut clear_folder = false;
                    if let Some(folder) = &state.tab_folder {
                        clear_folder = ui.button("Clear folder filter")
                            .on_hover_text(folder.display().to_string())
                            .clicked();
                        if clear_folder {
                            state.tab_folder = None;
                        }
                    }
                    if state.tab_options != previous_options || clear_folder {
                        // Current rows and any queued Enter belong to the old search options.
                        rows.clear(); state.selected=0; selected=0; state.list_submit=None; enter=false;
                        ui.ctx().request_repaint();
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.small(format!("{} of {} open tabs",rows.len(),state.tabs.len()));
                        ui.add_enabled_ui(!rows.is_empty(), |ui| {
                            ui.menu_button("Copy shown paths", |ui| {
                                enter = false;
                                state.list_submit = None;
                                for (label, urls) in [("Folder paths", false), ("File URLs", true)] {
                                    if ui.button(label).clicked() {
                                        action = Some(OmniAction::CopyShownTabPaths(rows.iter().filter_map(|row| {
                                            if let OmniRow::Tab(entry) = row { Some(entry.clone()) } else { None }
                                        }).collect(), urls));
                                        ui.close();
                                    }
                                }
                            }).response.on_hover_text("Copy one folder path or link per line in the order shown.");
                        });
                        let has_room = [ActivePanel::Left, ActivePanel::Right].into_iter().all(|side| {
                            let incoming = rows.iter().filter(|row| matches!(row, OmniRow::Tab(entry) if entry.side == side.other())).count();
                            let open = state.tabs.iter().filter(|tab| tab.side == side).count();
                            incoming + open <= crate::workspace::tabs::MAX_TABS
                        });
                        if ui.add_enabled(!rows.is_empty() && has_room, egui::Button::new("Copy shown tabs to other pane"))
                            .on_hover_text("Copy each result to the opposite pane in the background, in the order shown.")
                            .on_disabled_hover_text("Both panes need room for all incoming tabs.")
                            .clicked()
                        {
                            action = Some(OmniAction::CopyShownTabsToOtherPane(rows.iter().filter_map(|row| {
                                if let OmniRow::Tab(entry) = row { Some(entry.clone()) } else { None }
                            }).collect()));
                        }
                        let can_close = rows.iter().any(|row| {
                            matches!(row, OmniRow::Tab(entry) if !entry.protected
                                && state.tabs.iter().any(|tab| tab.side == entry.side && tab.index != entry.index))
                        });
                        use crate::workspace::tabs::TabBatchEdit;
                        ui.menu_button("Edit shown tabs", |ui| {
                            enter = false;
                            state.list_submit = None;
                            for (label, edit) in [
                                ("Pin current folders of shown tabs", TabBatchEdit::PinCurrentFolder),
                                ("Unpin shown tabs", TabBatchEdit::Unpin),
                                ("Protect shown tabs from closing", TabBatchEdit::SetCloseProtection(true)),
                                ("Remove close protection from shown tabs", TabBatchEdit::SetCloseProtection(false)),
                            ] {
                                let targets = || rows.iter().filter_map(|row| match row {
                                    OmniRow::Tab(entry) if edit.applies_to(entry) => Some(entry),
                                    _ => None,
                                });
                                if ui.add_enabled(targets().next().is_some(), egui::Button::new(label)).clicked() {
                                    action = Some(OmniAction::EditTabs(targets().cloned().collect(), edit));
                                    ui.close();
                                }
                            }
                        });
                        if state.tab_options.status == crate::tab_search::Status::DuplicateFolder {
                            let removals = [ActivePanel::Left, ActivePanel::Right]
                                .map(|side| self.ws.duplicate_tab_indices(side));
                            let targets = || rows.iter().filter_map(|row| {
                                let OmniRow::Tab(entry) = row else { return None };
                                let pane = usize::from(entry.side == ActivePanel::Right);
                                (entry.revision == tab_revision && removals[pane].contains(&entry.index))
                                    .then_some(entry)
                            });
                            let count = targets().count();
                            if ui.add_enabled(count > 0, egui::Button::new(format!("Close shown duplicates ({count})")))
                                .on_hover_text("Close only matching tabs that the duplicate cleanup would remove. Protected tabs and the preferred copy stay open.")
                                .clicked()
                            {
                                action = Some(OmniAction::CloseTabs(targets().cloned().collect()));
                            }
                        } else if ui.add_enabled(can_close, egui::Button::new("Close shown tabs"))
                            .on_hover_text("Close matching tabs. Protected tabs and at least one tab per pane stay open.")
                            .clicked()
                        {
                            action = Some(OmniAction::CloseTabs(rows.iter().filter_map(|row| {
                                if let OmniRow::Tab(entry) = row { Some(entry.clone()) } else { None }
                            }).collect()));
                        }
                        use crate::workspace::tabs::TabSort;
                        for (side, label) in [
                            (ActivePanel::Left, "Sort left pane tabs"),
                            (ActivePanel::Right, "Sort right pane tabs"),
                        ] {
                            let mut pane_tabs = state.tabs.iter().filter(|tab| tab.side == side);
                            let first = pane_tabs.next();
                            ui.add_enabled_ui(pane_tabs.next().is_some(), |ui| {
                                ui.menu_button(label, |ui| {
                                    enter = false;
                                    state.list_submit = None;
                                    for (label, sort) in [
                                        ("By title", TabSort::Title),
                                        ("By full path", TabSort::Path),
                                        ("Protected first", TabSort::ProtectedFirst),
                                    ] {
                                        if ui.button(label).clicked() && let Some(first) = first {
                                            action = Some(OmniAction::SortTabs(side, sort, first.revision));
                                            ui.close();
                                        }
                                    }
                                }).response.on_hover_text("Reorder all tabs in this pane, including tabs hidden by the search.");
                            });
                        }
                        let import = ui.button("Open path list");
                        egui::Popup::menu(&import)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                            .show(|ui| {
                                enter = false;
                                state.list_submit = None;
                                egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                                    ui.add(egui::TextEdit::multiline(&mut state.tab_import)
                                        .desired_rows(4).desired_width(300.0)
                                        .hint_text("One absolute path or local file URL per line"));
                                });
                                ui.horizontal(|ui| {
                                    ui.selectable_value(&mut state.tab_import_pane, ActivePanel::Left, "Left pane");
                                    ui.selectable_value(&mut state.tab_import_pane, ActivePanel::Right, "Right pane");
                                });
                                ui.checkbox(&mut state.tab_import_reveal, "Reveal each item in its parent folder");
                                if state.tab_import_reveal {
                                    ui.checkbox(&mut state.tab_import_grouped, "Group items by parent folder");
                                }
                                ui.add_enabled(!state.tab_import_reveal, egui::Checkbox::new(
                                    &mut state.tab_import_skip_open, "Skip already open folders and repeats",
                                ));
                                let side = state.tab_import_pane;
                                let snapshot = self.ws.tab_snapshot(side);
                                let free = crate::workspace::tabs::MAX_TABS.saturating_sub(snapshot.entries.len());
                                let skip_open = state.tab_import_skip_open && !state.tab_import_reveal;
                                let open = skip_open.then(|| snapshot.entries.iter().map(|tab| tab.path.clone()));
                                let grouped = state.tab_import_reveal && state.tab_import_grouped;
                                let paths = super::tabs::folder_tab_paths(&state.tab_import, if grouped { usize::MAX } else { free }, open)
                                    .and_then(|paths| {
                                        if grouped {
                                            let parents = paths.iter().map(|path| path.parent().filter(|_| path.file_name().is_some()))
                                                .collect::<Option<std::collections::HashSet<_>>>()
                                                .ok_or("Every item to reveal needs a parent folder")?;
                                            if parents.len() > free {
                                                return Err("Free enough tab slots for all parent folders");
                                            }
                                        } else if state.tab_import_reveal && paths.iter().any(|path| path.file_name().and_then(|name| name.to_str()).is_none()) {
                                            return Err("Every item to reveal needs a UTF-8 name and a parent folder");
                                        }
                                        Ok(paths)
                                    });
                                if let Err(error) = &paths {
                                    ui.colored_label(t.accent_red, *error);
                                } else if skip_open && state.tab_import.lines().any(|line| !line.is_empty())
                                    && paths.as_ref().is_ok_and(Vec::is_empty)
                                {
                                    ui.weak("All listed folders are already open");
                                }
                                if ui.add_enabled(paths.as_ref().is_ok_and(|paths| !paths.is_empty()), egui::Button::new("Open in background"))
                                    .clicked() && let Ok(paths) = paths
                                {
                                    let mode = if grouped { TabImportMode::Grouped }
                                        else if state.tab_import_reveal { TabImportMode::Reveal }
                                        else { TabImportMode::Folders };
                                    action = Some(OmniAction::ImportTabPaths(side, paths, mode, tab_revision));
                                    ui.close();
                                }
                            });
                        if has_closed_tabs {
                            let history_label = if state.tab_folder.is_some() {
                                "Recently closed for this folder"
                            } else {
                                "Recently closed tabs"
                            };
                            let response = ui.button(history_label)
                                .on_hover_text("Reopen a closed tab in the background at its saved position.");
                            egui::Popup::menu(&response)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                enter = false;
                                state.list_submit = None;
                                ui.set_width(300.0);
                                ui.add(egui::TextEdit::singleline(&mut state.closed_tab_query)
                                    .hint_text("Filter by title or path").char_limit(128));
                                let query = state.closed_tab_query.trim().to_lowercase();
                                egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                                    let mut any_match = false;
                                    for (side, label) in [
                                        (ActivePanel::Left, "Left pane"),
                                        (ActivePanel::Right, "Right pane"),
                                    ] {
                                        if self.ws.closed_tab_count(side) == 0 {
                                            continue;
                                        }
                                        let snapshot = self.ws.tab_snapshot(side);
                                        let matches: Vec<_> = super::tabs::matching_closed_tabs(
                                            &snapshot, &query, state.tab_folder.as_deref(),
                                        ).collect();
                                        if matches.is_empty() {
                                            continue;
                                        }
                                        any_match = true;
                                        ui.strong(label);
                                        ui.horizontal_wrapped(|ui| {
                                            for (label, urls) in [("Copy paths", false), ("Copy links", true)] {
                                                if ui.button(label).on_hover_text("Copy the matching history entries from this pane, newest first.").clicked() {
                                                    action = Some(OmniAction::CopyRecentTabPaths(
                                                        matches.iter().map(|(_, closed)| closed.tab.path.clone()).collect(),
                                                        urls,
                                                        tab_revision,
                                                    ));
                                                }
                                            }
                                        });
                                        let has_room = snapshot.entries.len() < crate::workspace::tabs::MAX_TABS;
                                        let other_has_room = self.ws.tab_count(side.other()) < crate::workspace::tabs::MAX_TABS;
                                        if matches.len() > 1 {
                                            ui.horizontal_wrapped(|ui| {
                                                for (destination, label) in [
                                                    (side, format!("Reopen all {}", matches.len())),
                                                    (side.other(), "Reopen all in other pane".to_owned()),
                                                ] {
                                                    let free = crate::workspace::tabs::MAX_TABS - self.ws.tab_count(destination);
                                                    if ui.add_enabled(matches.len() <= free, egui::Button::new(label))
                                                        .on_disabled_hover_text("The destination pane needs room for every matching tab.")
                                                        .clicked()
                                                    {
                                                        action = Some(OmniAction::ReopenRecentTabs(
                                                            side, destination, matches.iter().map(|(index, _)| *index).collect(), tab_revision,
                                                        ));
                                                        ui.close();
                                                    }
                                                }
                                                if ui.button(format!("Forget {} shown", matches.len()))
                                                    .on_hover_text("Remove matching records from this pane's closed tab history.")
                                                    .clicked()
                                                {
                                                    action = Some(OmniAction::ForgetRecentTabs(
                                                        side, matches.iter().map(|(index, _)| *index).collect(), tab_revision,
                                                    ));
                                                }
                                            });
                                        }
                                        for (index, closed) in matches {
                                            ui.push_id((label, index), |ui| ui.horizontal(|ui| {
                                                let title = closed.tab.display_title().escape_debug().to_string();
                                                if ui.add_enabled_ui(has_room, |ui| {
                                                    ui.add_sized([150.0, 0.0], egui::Button::new(&title).truncate())
                                                }).inner
                                                    .on_hover_text(closed.tab.path.to_string_lossy().escape_debug().to_string())
                                                    .on_disabled_hover_text("This pane has no free tab slots.")
                                                    .clicked()
                                                {
                                                    action = Some(OmniAction::ReopenRecentTabs(side, side, vec![index], tab_revision));
                                                    ui.close();
                                                }
                                                if ui.add_enabled(other_has_room, egui::Button::new("Other pane"))
                                                    .on_hover_text(format!("Reopen {title} in the other pane"))
                                                    .on_disabled_hover_text("The other pane has no free tab slots.")
                                                    .clicked()
                                                {
                                                    action = Some(OmniAction::ReopenRecentTabs(side, side.other(), vec![index], tab_revision));
                                                    ui.close();
                                                }
                                                if ui.button("Forget")
                                                    .on_hover_text(format!("Remove {title} from the closed tab history"))
                                                    .clicked()
                                                {
                                                    action = Some(OmniAction::ForgetRecentTabs(side, vec![index], tab_revision));
                                                }
                                            }));
                                        }
                                    }
                                    if !any_match {
                                        ui.weak("No matching closed tabs");
                                    }
                                });
                            });
                        }
                        if let Some((entry, revision)) = &state.last_tab_close
                            && *revision == tab_revision
                            && ui.button("Undo close")
                                .on_hover_text(format!("Reopen {} in the {} pane",entry.name.escape_debug(),entry.side_label()))
                                .clicked()
                        {
                            action = Some(OmniAction::UndoTabClose);
                        }
                        if let Some((counts, revision)) = state.last_tab_group_close
                            && revision == tab_revision
                            && ui.button(format!("Reopen {} closed tabs", counts.iter().sum::<usize>()))
                                .on_hover_text("Restore the last group in its original order, in the background.")
                                .clicked()
                        {
                            action = Some(OmniAction::UndoTabGroupClose);
                        }
                    });
                    if let Some(error) = &state.tab_search.error { ui.colored_label(t.accent_red,error); }
                    if state.tab_search.too_long {ui.colored_label(t.accent_red,"Tab search is limited to 128 characters");}
                    ui.small("Choose a tab to activate it. Right-click for tab actions.");
                }
                ui.add_space(4.0);
                ui.separator();

                match mode {
                    OmnibarMode::Path(_) => {
                        if let Some((message, status)) = &probe_status {
                            let color = match status {
                                crate::path_probe::ProbeStatus::Valid
                                | crate::path_probe::ProbeStatus::ValidEntry => t.accent,
                                crate::path_probe::ProbeStatus::Error(_)
                                | crate::path_probe::ProbeStatus::WorkerFailed(_) => t.accent_red,
                                _ => t.text_muted,
                            };
                            let r = ui.add(
                                egui::Label::new(
                                    egui::RichText::new(message).size(11.0).color(color),
                                )
                                .truncate(),
                            );
                            ui.ctx().accesskit_node_builder(r.id, |node| {
                                node.set_role(egui::accesskit::Role::Status);
                                node.set_live(egui::accesskit::Live::Polite);
                            });
                        }
                        let mut destination = folder_tab_activation
                            .map(|activate| PathDestination::Tab { activate })
                            .or(enter.then_some(PathDestination::Current));
                        let input_matches = OmnibarMode::parse(&state.input) == mode;
                        let ready = validated_path.is_some() && input_matches;
                        let entry_ready = validated_entry.is_some() && input_matches;
                        let has_room = self.ws.tab_count(opening_panel) < crate::workspace::tabs::MAX_TABS;
                        let mut location_interaction = false;
                        ui.horizontal_wrapped(|ui| {
                            for (open_label, reveal_label, shortcut, activate) in [
                                ("Open in new tab", "Show in new tab", "Cmd+Shift+Enter", true),
                                ("Open in background", "Show in background tab", "Cmd+Enter", false),
                            ] {
                                let label = if entry_ready { reveal_label } else { open_label };
                                if ui
                                    .add_enabled(
                                        (ready || entry_ready) && has_room,
                                        egui::Button::new(label)
                                            .shortcut_text(super::toolbar::platform_shortcut(shortcut)),
                                    )
                                    .on_disabled_hover_text(if ready || entry_ready {
                                        "This pane has no free tab slots."
                                    } else {
                                        "Enter a valid folder or file path first."
                                    })
                                    .clicked()
                                {
                                    destination = Some(PathDestination::Tab { activate });
                                }
                            }
                            if ui
                                .add_enabled(
                                    ready || entry_ready,
                                    egui::Button::new(if entry_ready {
                                        "Show in other pane"
                                    } else {
                                        "Open in other pane"
                                    }),
                                )
                                .on_disabled_hover_text("Enter a valid folder or file path first.")
                                .clicked()
                            {
                                destination = Some(PathDestination::OtherPane);
                            }
                            if let Some(path) = validated_entry.as_ref().filter(|_| entry_ready) {
                                use crate::clipboard::PathStyle;

                                let open = ui.button("Open file");
                                location_interaction = open.has_focus()
                                    || open.lost_focus()
                                    || open.clicked();
                                if open.clicked() {
                                    action = Some(OmniAction::OpenTypedFile(path.clone()));
                                }

                                let preview = ui.button("Preview file");
                                location_interaction |= preview.has_focus()
                                    || preview.lost_focus()
                                    || preview.clicked();
                                if preview.clicked() {
                                    action = Some(OmniAction::PreviewTypedFile(path.clone()));
                                }

                                let menu = ui.menu_button("Copy location", |ui| {
                                    for (label, style) in [
                                        ("Copy file path", PathStyle::FullPath),
                                        ("Copy file name", PathStyle::NameOnly),
                                        ("Copy name without extension", PathStyle::NameWithoutExtension),
                                        ("Copy containing folder path", PathStyle::ParentPath),
                                        ("Copy file link", PathStyle::FileUrl),
                                        ("Copy containing folder link", PathStyle::ParentFileUrl),
                                    ] {
                                        if ui.button(label).clicked() {
                                            action = Some(OmniAction::CopyEntryLocation(path.clone(), style));
                                            ui.close();
                                        }
                                    }
                                });
                                location_interaction |= menu.inner.is_some()
                                    || menu.response.has_focus()
                                    || menu.response.lost_focus()
                                    || menu.response.clicked();
                            }
                            if let Some(path) = validated_path.as_ref().filter(|_| ready) {
                                let menu = ui.menu_button("Copy location", |ui| {
                                    for (label, url) in [("Copy folder path", false), ("Copy folder link", true)] {
                                        if ui.button(label).clicked() {
                                            action = Some(OmniAction::CopyFolderLocation(path.clone(), url));
                                            ui.close();
                                        }
                                    }
                                });
                                location_interaction = menu.inner.is_some()
                                    || menu.response.has_focus()
                                    || menu.response.lost_focus()
                                    || menu.response.clicked();
                                let bookmarked = self.ws.bookmarks.contains(path);
                                let bookmark = ui.add_enabled(
                                    !bookmarked,
                                    egui::Button::new(if bookmarked { "In Favorites" } else { "Add to Favorites" }),
                                );
                                location_interaction |= bookmark.has_focus()
                                    || bookmark.lost_focus()
                                    || bookmark.clicked();
                                if bookmark.clicked() {
                                    action = Some(OmniAction::BookmarkFolderLocation(path.clone()));
                                }
                                let find = ui.button("Search in this folder");
                                location_interaction |= find.has_focus()
                                    || find.lost_focus()
                                    || find.clicked();
                                if find.clicked() {
                                    action = Some(OmniAction::FindAt(path.clone()));
                                }
                                let return_point = ui.button("Set as return point");
                                location_interaction |= return_point.has_focus()
                                    || return_point.lost_focus()
                                    || return_point.clicked();
                                if return_point.clicked() {
                                    action = Some(OmniAction::SetFolderReturnPoint(path.clone()));
                                }
                            }
                        });
                        if location_interaction {
                            state.pending_go = None;
                        }
                        let ready_entry = validated_entry.as_deref().filter(|_| entry_ready);
                        if !cancel && !location_interaction && let Some((path, destination)) = path_submit(
                            destination,
                            &mut state.pending_go,
                            probe_input.as_deref().unwrap_or_default(),
                            probe_status.as_ref().map(|(_, status)| status),
                            validated_path.as_deref().filter(|_| ready).or(ready_entry),
                        ) {
                            action = Some(typed_path_action(path, destination, opening_panel, ready_entry.is_some()));
                        }
                    }
                    OmnibarMode::Search(q) => {
                        Self::omnibar_hint(
                            ui,
                            t,
                            &format!(
                                "Enter searches {} recursively",
                                Self::palette_path_label(&self.ws.active_panel_ref().current_path)
                            ),
                        );
                        if enter && !q.is_empty() {
                            action = Some(OmniAction::Search(q.to_string()));
                        }
                    }
                    OmnibarMode::Shell(line) => {
                        Self::omnibar_hint(
                            ui,
                            t,
                            &format!(
                                "Enter runs in {}",
                                Self::palette_path_label(&self.ws.active_panel_ref().current_path)
                            ),
                        );
                        if enter && !line.is_empty() {
                            action = Some(OmniAction::Shell(line.to_string()));
                        }
                    }
                    OmnibarMode::Jump(_) | OmnibarMode::Command(_) | OmnibarMode::Favorites(_) | OmnibarMode::Tabs(_) | OmnibarMode::SavedSearches(_) => {
                        if let OmnibarMode::Jump(query) = mode {
                            let (scope_interaction, scope) = recent_scope_control(ui,recent_scoped,&recent_base);
                            requested_recent_scope = scope;
                            let (match_interaction, match_mode) = recent_match_control(ui, self.recent_match_mode);
                            requested_recent_match = match_mode;
                            if let Some(error)=crate::panel::recent_match_error(query,self.recent_match_mode) { ui.colored_label(t.accent_red,error); }
                            let (order_interaction, requested) = recent_order_controls(ui, self.recent_order);
                            requested_recent_order = requested;
                            let (forget_interaction, forgotten) = recent_forget_control(ui, rows.get(selected));
                            forget_recent = forgotten.map(|path| (path, selected));
                            recent_interaction = scope_interaction || match_interaction || order_interaction || forget_interaction;
                        }
                        if matches!(mode, OmnibarMode::Jump(_) | OmnibarMode::Favorites(_)) {
                            Self::omnibar_hint(ui, t, &format!(
                                "{} opens in background · {} opens in a new tab",
                                super::toolbar::platform_shortcut("Cmd+Enter"),
                                super::toolbar::platform_shortcut("Cmd+Shift+Enter"),
                            ));
                        }
                        if rows.is_empty() {
                            Self::omnibar_hint(ui, t, "No matches");
                        }
                        egui::ScrollArea::vertical()
                            .max_height(360.0)
                            .show(ui, |ui| {
                                let mut last_folder = None;
                                for (index, row) in rows.iter().enumerate() {
                                    let is_folder = matches!(row, OmniRow::Folder { .. });
                                    if last_folder != Some(is_folder)
                                        && matches!(mode, OmnibarMode::Jump(_))
                                    {
                                        ui.add_space(4.0);
                                        ui.label(
                                            egui::RichText::new(if is_folder {
                                                "FOLDERS"
                                            } else {
                                                "COMMANDS"
                                            })
                                            .size(9.5)
                                            .color(t.text_muted),
                                        );
                                        last_folder = Some(is_folder);
                                    }
                                    let is_selected = index == selected;
                                    let enabled = row_enabled(row);
                                    let response = Frame::NONE
                                        .fill(if is_selected {
                                            t.accent.linear_multiply(0.14)
                                        } else {
                                            Color32::TRANSPARENT
                                        })
                                        .corner_radius(crate::theme::ROUNDING_SM)
                                        .inner_margin(Margin::symmetric(8, 5))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            match row {
                                                OmniRow::Tab(entry) => {
                                                    ui.horizontal_wrapped(|ui| {
                                                        ui.strong(format!("{} {}",entry.side_label(),entry.index+1));
                                                        ui.label(entry.name.escape_debug().to_string());
                                                        if entry.focused {ui.small("Focused");}else if entry.current {ui.small("Current");}
                                                        if entry.protected {ui.small("Protected");}
                                                        if entry.pin.is_some() {ui.small("Pinned");}
                                                    });
                                                    let path=entry.path.to_string_lossy().escape_debug().to_string();
                                                    ui.add(egui::Label::new(egui::RichText::new(&path).small().color(t.text_muted)).truncate()).on_hover_text(&path);
                                                    if let Some(pin)=entry.pin.as_ref().filter(|pin|**pin!=entry.path) {
                                                        let target=format!("Returns to {} on activation",pin.to_string_lossy().escape_debug());
                                                        ui.add(egui::Label::new(egui::RichText::new(&target).small()).truncate()).on_hover_text(target);
                                                    }
                                                    if state.tab_options.include_return_points
                                                        && let Some(point) = &entry.return_point
                                                    {
                                                        let target = format!("Return point: {}", point.to_string_lossy().escape_debug());
                                                        ui.add(egui::Label::new(egui::RichText::new(&target).small()).truncate()).on_hover_text(target);
                                                    }
                                                }
                                                OmniRow::SavedSearch { name, root, pinned } => {
                                                    let verb = if edit_saved_search { "Edit" } else { "Run" };
                                                    let pin = if *pinned { "Pinned · " } else { "" };
                                                    ui.label(format!("{pin}{verb} saved search: {name}"));
                                                    let root = saved_search_root.as_ref().unwrap_or(root);
                                                    ui.add(egui::Label::new(Self::palette_path_label(root)).truncate());
                                                }
                                                OmniRow::Favorite {path,name,slot} => {
                                                    ui.horizontal(|ui| {
                                                        ui.label(name);
                                                        if let Some(slot)=slot {ui.small(format!("Cmd+{slot}"));}
                                                        ui.add(egui::Label::new(egui::RichText::new(Self::palette_path_label(path)).size(11.0).color(t.text_muted)).truncate());
                                                    });
                                                }
                                                OmniRow::Folder { path, pinned } => {
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            egui::RichText::new(
                                                                Self::palette_path_label(path),
                                                            )
                                                            .size(13.0)
                                                            .color(t.text_primary),
                                                        );
                                                        ui.add(
                                                            egui::Label::new(
                                                                egui::RichText::new(
                                                                    path.parent()
                                                                        .map(|p| {
                                                                            p.display().to_string()
                                                                        })
                                                                        .unwrap_or_default(),
                                                                )
                                                                .size(11.0)
                                                                .color(t.text_muted),
                                                            )
                                                            .truncate(),
                                                        );
                                                        if *pinned {
                                                            ui.with_layout(
                                                                Layout::right_to_left(
                                                                    Align::Center,
                                                                ),
                                                                |ui| {
                                                                    ui.label(
                                                                        egui::RichText::new(
                                                                            "\u{2605}",
                                                                        )
                                                                        .size(11.0)
                                                                        .color(t.text_muted),
                                                                    );
                                                                },
                                                            );
                                                        }
                                                    });
                                                }
                                                OmniRow::Command(i) => {
                                                    let m = &matches[*i];
                                                    let availability = availabilities[*i];
                                                    #[cfg(feature="visual-qa")]ui.ctx().data_mut(|d|{let id=egui::Id::new("palette-visible-command-labels");let mut rows=d.get_temp::<Vec<String>>(id).unwrap_or_default();rows.push(m.display_label().into());d.insert_temp(id,rows);});
                                                    #[cfg(feature="visual-qa")]ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("palette-effective-shortcut",m.label)),shortcut_hints[*i].clone()));
                                                    ui.horizontal(|ui| {
                                                        ui.add(egui::Label::new(
                                                            Self::palette_row_job(
                                                                "", m, enabled, t,
                                                            ),
                                                        ));
                                                        let detail = availability
                                                            .reason
                                                            .map(str::to_string)
                                                            .unwrap_or_else(|| {
                                                                previews[*i].clone()
                                                            });
                                                        if !detail.is_empty() {
                                                            ui.add(
                                                                egui::Label::new(
                                                                    egui::RichText::new(detail)
                                                                        .size(11.0)
                                                                        .color(t.text_muted),
                                                                )
                                                                .truncate(),
                                                            );
                                                        }
                                                        ui.with_layout(
                                                            Layout::right_to_left(Align::Center),
                                                            |ui| {
                                                                if !shortcut_hints[*i].is_empty() {
                                                                    ui.add(egui::Label::new(egui::RichText::new(&shortcut_hints[*i]).size(10.5).color(t.text_muted)).truncate()).on_hover_text(&shortcut_hints[*i]);
                                                                }
                                                            },
                                                        );
                                                    });
                                                }
                                                OmniRow::QuickSlot { slot, name, path } => {
                                                    ui.horizontal(|ui| {
                                                        ui.label(format!(
                                                            "Jump to slot {slot}: {name}"
                                                        ));
                                                        ui.add(
                                                            egui::Label::new(
                                                                egui::RichText::new(
                                                                    Self::palette_path_label(path),
                                                                )
                                                                .size(11.0)
                                                                .color(t.text_muted),
                                                            )
                                                            .truncate(),
                                                        );
                                                        ui.with_layout(
                                                            Layout::right_to_left(Align::Center),
                                                            |ui| {
                                                                ui.label(
                                                                    egui::RichText::new(format!(
                                                                        "Cmd+{slot}"
                                                                    ))
                                                                    .size(10.5)
                                                                    .color(t.text_muted),
                                                                );
                                                            },
                                                        );
                                                    });
                                                }
                                                OmniRow::AssignSlotPrompt => {
                                                    ui.label("Assign quick-jump slot…");
                                                }
                                                OmniRow::AssignSlot(slot) => {
                                                    let held = self
                                                        .ws
                                                        .bookmarks
                                                        .by_slot(*slot)
                                                        .map(|bookmark| bookmark.name.as_str())
                                                        .unwrap_or("empty");
                                                    ui.horizontal(|ui| {
                                                        ui.label(format!(
                                                            "Assign current folder to slot {slot}"
                                                        ));
                                                        ui.label(
                                                            egui::RichText::new(held)
                                                                .size(11.0)
                                                                .color(t.text_muted),
                                                        );
                                                    });
                                                }
                                            }
                                        })
                                        .response;
                                    if is_selected && reveal_selected {
                                        response.scroll_to_me(None);
                                    }
                                    let sense = if enabled { Sense::click() } else { Sense::hover() };
                                    let response = match row {
                                        OmniRow::Folder { path, .. } | OmniRow::Favorite { path, .. } => ui.interact(
                                            response.rect,
                                            ui.make_persistent_id(("omnibar-folder", path)),
                                            sense,
                                        ),
                                        OmniRow::Tab(entry) => ui.interact(
                                            response.rect,
                                            ui.make_persistent_id(("omnibar-tab", entry.side_label(), entry.index, entry.revision, &entry.path)),
                                            sense,
                                        ),
                                        _ => response.interact(sense),
                                    };
                                    // The arrow-selected row gets the file
                                    // list's cursor outline, a Tab-focused
                                    // row its double focus ring.
                                    if is_selected {
                                        ui.painter().rect_stroke(
                                            response.rect.shrink(1.0),
                                            crate::theme::ROUNDING_SM,
                                            Stroke::new(1.0, t.accent),
                                            egui::StrokeKind::Inside,
                                        );
                                        selected_row_id = Some(response.id);
                                    }
                                    if response.has_focus() {
                                        focused_row = Some(index);
                                        ui.painter().rect_stroke(
                                            response.rect.shrink(2.0),
                                            crate::theme::ROUNDING_SM,
                                            Stroke::new(2.0, t.text_primary),
                                            egui::StrokeKind::Inside,
                                        );
                                        ui.painter().rect_stroke(
                                            response.rect.shrink(4.0),
                                            crate::theme::ROUNDING_SM,
                                            Stroke::new(1.0, t.bg_panel),
                                            egui::StrokeKind::Inside,
                                        );
                                    }
                                    #[cfg(any(test,feature="visual-qa"))]
                                    if let OmniRow::Favorite {path,..}=row {ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("favorite-picker-row",path)),response.rect));}
                                    let row_label = match row {
                                        OmniRow::Tab(entry)=>entry.accessible_label(),
                                        OmniRow::Favorite {path,name,..}=>format!("{name}, {}",path.display()),
                                        OmniRow::SavedSearch { name, root, pinned } => {
                                            let root = saved_search_root.as_ref().unwrap_or(root);
                                            let verb = if edit_saved_search { "Edit" } else { "Run" };
                                            let pin = if *pinned { "Pinned. " } else { "" };
                                            format!("{pin}{verb} saved search {name}, {}", root.display())
                                        }
                                        OmniRow::Folder { path, .. } => {
                                            Self::palette_path_label(path)
                                        }
                                        OmniRow::Command(i) => matches[*i].display_label().to_string(),
                                        OmniRow::QuickSlot { slot, name, .. } => {
                                            format!("Jump to slot {slot}: {name}")
                                        }
                                        OmniRow::AssignSlotPrompt => {
                                            "Assign quick-jump slot".to_string()
                                        }
                                        OmniRow::AssignSlot(slot) => {
                                            format!("Assign current folder to slot {slot}")
                                        }
                                    };
                                    response.widget_info(|| {
                                        egui::WidgetInfo::selected(
                                            egui::WidgetType::SelectableLabel,
                                            enabled,
                                            is_selected,
                                            &row_label,
                                        )
                                    });
                                    if enabled && !response.context_menu_opened() {
                                        if super::background_tab_clicked(&response)
                                            && let Some(background) = folder_tab_action(row, opening_panel, false)
                                        {
                                            action = Some(background);
                                        } else if response.clicked() {
                                            action = Some(row_action(row, &matches));
                                        }
                                    }
                                    if let OmniRow::Tab(entry) = row && enabled {
                                        let title_id = response.id.with("title-draft");
                                        if response.secondary_clicked() {
                                            ui.ctx().data_mut(|data| data.remove::<String>(title_id));
                                        }
                                        if response.context_menu(|ui| {
                                            let mut title = ui.ctx().data(|data| data.get_temp::<String>(title_id))
                                                .unwrap_or_else(|| if entry.custom_title { entry.name.clone() } else { String::new() });
                                            ui.label("Tab title");
                                            let title_edit = ui.add(egui::TextEdit::singleline(&mut title).char_limit(64)
                                                .hint_text("Use folder name").desired_width(200.0));
                                            if title_edit.changed() {
                                                ui.ctx().data_mut(|data| data.insert_temp(title_id, title.clone()));
                                            }
                                            ui.horizontal(|ui| {
                                                let valid = crate::workspace::tabs::valid_tab_title(&title)
                                                    && title.trim() != if entry.custom_title { entry.name.as_str() } else { "" };
                                                let save = ui.add_enabled(valid, egui::Button::new("Save title"));
                                                let reset = ui.add_enabled(entry.custom_title, egui::Button::new("Use folder name"));
                                                if reset.clicked() || save.clicked()
                                                    || (valid && title_edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                                                {
                                                    if reset.clicked() {
                                                        title.clear();
                                                    }
                                                    action = Some(OmniAction::EditTab(entry.clone(), TabEdit::Title(title)));
                                                    ui.ctx().data_mut(|data| data.remove::<String>(title_id));
                                                    ui.close();
                                                }
                                            });
                                            ui.separator();
                                            if ui.button("Find tabs for this folder").clicked() {
                                                action = Some(OmniAction::ShowTabsForFolder(entry.clone()));
                                                ui.close();
                                            }
                                            if ui.button("Copy folder path").clicked() {
                                                action = Some(OmniAction::CopyTabPath(entry.clone()));
                                                ui.close();
                                            }
                                            if let Some(point) = &entry.return_point {
                                                if ui.button("Copy return point path").clicked() {
                                                    action = Some(OmniAction::CopyTabReturnPoint(entry.clone()));
                                                    ui.close();
                                                }
                                                let has_room = self.ws.tab_count(entry.side)
                                                    < crate::workspace::tabs::MAX_TABS;
                                                if ui
                                                    .add_enabled(has_room, egui::Button::new("Open return point in background"))
                                                    .on_hover_text(point.display().to_string())
                                                    .on_disabled_hover_text("This pane has no free tab slots.")
                                                    .clicked()
                                                {
                                                    action = Some(OmniAction::EditTab(
                                                        entry.clone(),
                                                        TabEdit::OpenReturnPointInBackground,
                                                    ));
                                                    ui.close();
                                                }
                                            }
                                            let protection_label = if entry.protected {
                                                "Remove close protection"
                                            } else {
                                                "Protect from closing"
                                            };
                                            if ui.button(protection_label).clicked() {
                                                action = Some(OmniAction::EditTab(entry.clone(), TabEdit::CloseProtection));
                                                ui.close();
                                            }
                                            let pin_label = if entry.pin.is_some() {
                                                "Unpin folder"
                                            } else {
                                                "Pin current folder"
                                            };
                                            if ui.button(pin_label).on_hover_text("A pinned tab returns to this folder when activated.").clicked() {
                                                action = Some(OmniAction::EditTab(entry.clone(), TabEdit::PinnedFolder));
                                                ui.close();
                                            }
                                            let path_label = if entry.full_path_label {
                                                "Show tab name"
                                            } else {
                                                "Show full path on tab"
                                            };
                                            if ui.button(path_label).clicked() {
                                                action = Some(OmniAction::EditTab(entry.clone(), TabEdit::FullPathLabel));
                                                ui.close();
                                            }
                                            for (side, label, edit) in [
                                                (entry.side, "Duplicate tab", TabEdit::Duplicate),
                                                (entry.side.other(), "Copy tab to other pane", TabEdit::CopyToOtherPane),
                                            ] {
                                                let has_room = state.tabs.iter().filter(|tab| tab.side == side).count() < crate::workspace::tabs::MAX_TABS;
                                                if ui.add_enabled(has_room, egui::Button::new(label))
                                                    .on_disabled_hover_text("The destination pane has no free tab slots.")
                                                    .clicked()
                                                {
                                                    action = Some(OmniAction::EditTab(entry.clone(), edit));
                                                    ui.close();
                                                }
                                            }
                                            let has_other_tab = state.tabs.iter().any(|tab| tab.side == entry.side && tab.index != entry.index);
                                            ui.horizontal(|ui| {
                                                let has_next = state.tabs.iter().any(|tab| tab.side == entry.side && tab.index == entry.index + 1);
                                                for (available, target, label) in [
                                                    (entry.index > 0, entry.index.saturating_sub(1), "Move left"),
                                                    (has_next, entry.index + 1, "Move right"),
                                                ] {
                                                    if ui.add_enabled(available, egui::Button::new(label)).clicked() {
                                                        action = Some(OmniAction::EditTab(entry.clone(), TabEdit::Reorder(target)));
                                                        ui.close();
                                                    }
                                                }
                                            });
                                            let destination_has_room = state.tabs.iter().filter(|tab| tab.side == entry.side.other()).count() < crate::workspace::tabs::MAX_TABS;
                                            if ui.add_enabled(has_other_tab && destination_has_room, egui::Button::new("Move tab to other pane"))
                                                .on_disabled_hover_text("The source must keep one tab and the destination must have a free slot.")
                                                .clicked()
                                            {
                                                action = Some(OmniAction::EditTab(entry.clone(), TabEdit::MoveToOtherPane));
                                                ui.close();
                                            }
                                            let close = ui.add_enabled(
                                                !entry.protected && has_other_tab,
                                                egui::Button::new("Close tab"),
                                            ).on_disabled_hover_text("Protected tabs and the last tab in a pane stay open.");
                                            if close.clicked() {
                                                action = Some(OmniAction::CloseTab(entry.clone()));
                                                ui.close();
                                            }
                                            ui.separator();
                                            let duplicates = || state.tabs.iter().filter(|tab| {
                                                tab.side == entry.side
                                                    && tab.index != entry.index
                                                    && tab.path == entry.path
                                                    && !tab.protected
                                            });
                                            let count = duplicates().count();
                                            if ui.add_enabled(count > 0, egui::Button::new(format!("Close other copies of this folder ({count})")))
                                                .on_hover_text("Keep this tab and every protected tab. Includes copies hidden by the search.")
                                                .clicked()
                                            {
                                                action = Some(OmniAction::CloseTabs(duplicates().cloned().collect()));
                                                ui.close();
                                            }
                                            for (label, direction) in [
                                                ("Close other tabs in this pane", None),
                                                ("Close tabs to the left", Some(std::cmp::Ordering::Less)),
                                                ("Close tabs to the right", Some(std::cmp::Ordering::Greater)),
                                            ] {
                                                let targets = || state.tabs.iter().filter(|tab| {
                                                    tab.side == entry.side
                                                        && tab.index != entry.index
                                                        && !tab.protected
                                                        && direction.is_none_or(|direction| tab.index.cmp(&entry.index) == direction)
                                                });
                                                if ui.add_enabled(targets().next().is_some(), egui::Button::new(label))
                                                    .on_disabled_hover_text("No unprotected tabs to close.")
                                                    .clicked()
                                                {
                                                    action = Some(OmniAction::CloseTabs(targets().cloned().collect()));
                                                    ui.close();
                                                }
                                            }
                                        }).is_some() {
                                            enter = false;
                                            state.list_submit = None;
                                        }
                                    }
                                    if enabled
                                        && let OmniRow::Folder { path, .. } | OmniRow::Favorite { path, .. } = row
                                    {
                                        let recent_path = match row {
                                            OmniRow::Folder { path, pinned: false } => Some(path),
                                            _ => None,
                                        };
                                        let response = response.on_hover_text(if recent_path.is_some() {
                                            "Middle-click for a background tab. Shift+Delete forgets this recent folder when the row has keyboard focus."
                                        } else {
                                            "Middle-click for a background tab. Right-click for tab actions."
                                        });
                                        if response.context_menu(|ui| {
                                            for (label, url) in [("Copy folder path", false), ("Copy folder link", true)] {
                                                if ui.button(label).clicked() {
                                                    action = Some(OmniAction::CopyFolderLocation(path.clone(), url));
                                                    ui.close();
                                                }
                                            }
                                            ui.separator();
                                            for (label, side, activate) in [
                                                ("Open in new tab", opening_panel, true),
                                                ("Open in background tab", opening_panel, false),
                                                ("Open in new tab in other pane", opening_panel.other(), true),
                                                ("Open in background tab in other pane", opening_panel.other(), false),
                                            ] {
                                                let has_room = self.ws.tab_count(side) < crate::workspace::tabs::MAX_TABS;
                                                if ui
                                                    .add_enabled(has_room, egui::Button::new(label))
                                                    .on_disabled_hover_text("This pane has no free tab slots.")
                                                    .clicked()
                                                {
                                                    action = folder_tab_action(row, side, activate);
                                                    ui.close();
                                                }
                                            }
                                            if let Some(path) = recent_path
                                                && ui.button("Forget recent folder").clicked()
                                            {
                                                forget_recent = Some((path.clone(), index));
                                                ui.close();
                                            }
                                        }).is_some() {
                                            folder_tab_activation = None;
                                        } else if let Some(path) = recent_path
                                            && response.has_focus()
                                            && ui.input_mut(|input| input.consume_key(
                                                egui::Modifiers::SHIFT, egui::Key::Delete,
                                            ))
                                        {
                                            forget_recent = Some((path.clone(), index));
                                        }
                                    }
                                }
                            });
                        if action.is_none()
                            && !recent_interaction
                            && (enter || folder_tab_activation.is_some())
                            && let Some(index) = enter_target(selected, focused_row, &enabled)
                            && let Some(row) = rows.get(index)
                        {
                            if let Some(activate) = folder_tab_activation {
                                if focused_row.is_some() || ctx.memory(|memory| memory.focused()) == input_id {
                                    action = folder_tab_action(row, opening_panel, activate);
                                }
                            } else {
                                action = Some(row_action(row, &matches));
                            }
                        }
                        if input.trim().is_empty() {
                            ui.add_space(4.0);
                            Self::omnibar_hint(ui, t, crate::omnibar::GRAMMAR_HINT);
                        }
                    }
                }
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

        if let Some(input_id) = input_id {
            // Expose the arrow-selected row as the input's active
            // descendant, so AT announces what Enter would run.
            ctx.accesskit_node_builder(input_id, |node| match selected_row_id {
                Some(row) => node.set_active_descendant(row.accesskit_id()),
                None => node.clear_active_descendant(),
            });
            // A singleline TextEdit gives up focus on Enter; when Enter ran
            // nothing (no match, empty query, path still being checked),
            // keep typing in the input.
            if enter && action.is_none() && !cancel {
                ctx.memory_mut(|memory| memory.request_focus(input_id));
            }
        }
        if requested_recent_order.is_some()
            || requested_recent_match.is_some()
            || requested_recent_scope.is_some()
        {
            let persistent_change =
                requested_recent_order.is_some() || requested_recent_match.is_some();
            let matching_changed = requested_recent_match.is_some();
            if let Some(order) = requested_recent_order {
                self.recent_order = order;
            }
            if let Some(mode) = requested_recent_match {
                self.recent_match_mode = mode;
            }
            action = None;
            forget_recent = None;
            if let Some(state) = self.ui.modals.palette_input.as_mut() {
                state.selected = 0;
                if let Some(scoped) = requested_recent_scope {
                    state.recent_scoped = scoped;
                }
            }
            if persistent_change {
                self.persist_recent_change(
                    ctx,
                    if matching_changed {
                        "Recent folder matching saved"
                    } else {
                        "Recent folder order saved"
                    },
                    "Recent folder options changed for this session; could not save settings",
                );
            }
            if let Some(input_id) = input_id {
                ctx.memory_mut(|memory| memory.request_focus(input_id));
            }
            ctx.request_repaint();
        }
        if let Some((path, index)) = forget_recent
            && !cancel
        {
            action = None;
            if crate::panel::forget_visit(&path) {
                if let Some(state) = self.ui.modals.palette_input.as_mut() {
                    // The next projection clamps the cursor if this was the last row.
                    state.selected = index;
                }
                self.persist_recent_change(
                    ctx,
                    "Recent folder forgotten; revisiting will remember it again",
                    "Recent folder forgotten for this session; could not save settings",
                );
                if let Some(input_id) = input_id {
                    ctx.memory_mut(|memory| memory.request_focus(input_id));
                }
                ctx.request_repaint();
            }
        }
        let favorite_target = self
            .ui
            .modals
            .palette_input
            .as_ref()
            .map(|state| state.favorite_target)
            .unwrap_or(crate::workspace::FavoriteTarget::CurrentPanel);
        if cancel
            || action.as_ref().is_some_and(|action| {
                !matches!(
                    action,
                    OmniAction::ChooseSlot
                        | OmniAction::CloseTab(_)
                        | OmniAction::UndoTabClose
                        | OmniAction::UndoTabGroupClose
                        | OmniAction::ReopenRecentTabs(..)
                        | OmniAction::ForgetRecentTabs(..)
                        | OmniAction::CopyRecentTabPaths(..)
                        | OmniAction::ImportTabPaths(..)
                        | OmniAction::SortTabs(..)
                        | OmniAction::EditTab(..)
                        | OmniAction::CopyShownTabPaths(..)
                        | OmniAction::CopyTabReturnPoint(_)
                        | OmniAction::ShowTabsForFolder(_)
                        | OmniAction::CopyShownTabsToOtherPane(_)
                        | OmniAction::CloseTabs(_)
                        | OmniAction::EditTabs(..)
                        | OmniAction::OpenFolderTab { .. }
                        | OmniAction::RevealPathInTab { .. }
                        | OmniAction::RevealPath { .. }
                        | OmniAction::OpenFolderInOtherPane(_)
                        | OmniAction::CopyFolderLocation(..)
                        | OmniAction::CopyEntryLocation(..)
                        | OmniAction::OpenTypedFile(_)
                        | OmniAction::PreviewTypedFile(_)
                        | OmniAction::BookmarkFolderLocation(_)
                        | OmniAction::SetFolderReturnPoint(_)
                )
            })
        {
            self.ui.modals.palette_input = None;
        }
        match action {
            None => {}
            Some(OmniAction::ChooseSlot) => {
                if let Some(state) = self.ui.modals.palette_input.as_mut() {
                    state.assigning_slot = true;
                    state.input.clear();
                    state.selected = 0;
                }
                if let Some(input_id) = input_id {
                    ctx.memory_mut(|memory| memory.request_focus(input_id));
                }
            }
            Some(OmniAction::EditTab(entry, edit)) if !cancel => {
                let changed = match edit {
                    TabEdit::CloseProtection => self.ws.toggle_captured_tab_protection(&entry),
                    TabEdit::PinnedFolder => self.ws.toggle_captured_tab_pin(&entry),
                    TabEdit::FullPathLabel => self.ws.toggle_captured_tab_path_label(&entry),
                    TabEdit::Title(ref title) => self.ws.set_captured_tab_title(&entry, title),
                    TabEdit::Duplicate => self.ws.copy_tab_captured(&entry, false),
                    TabEdit::OpenReturnPointInBackground => {
                        entry.return_point.as_ref().is_some_and(|point| {
                            self.ws.open_tab_return_point_in_background(
                                entry.side,
                                entry.index,
                                entry.revision,
                                &entry.path,
                                point.clone(),
                            )
                        })
                    }
                    TabEdit::CopyToOtherPane => self.ws.copy_tab_captured(&entry, true),
                    TabEdit::MoveToOtherPane => self.ws.transfer_tab_captured(
                        entry.side,
                        entry.index,
                        self.ws.active_tab_index(entry.side.other()) + 1,
                        entry.revision,
                        &entry.path,
                    ),
                    TabEdit::Reorder(target) => self.ws.move_tab_captured(
                        entry.side,
                        entry.index,
                        target,
                        entry.revision,
                        &entry.path,
                    ),
                };
                if changed {
                    if matches!(edit, TabEdit::MoveToOtherPane) && entry.current {
                        if super::update::pane_tool_covers(&self.ui.tools, entry.side) {
                            self.ui.tools = super::ui_state::PaneTools::default();
                        }
                        if self.ws.active == entry.side {
                            self.ui.type_ahead = None;
                            self.ui.chord = None;
                        }
                        self.ui.cancel_context_menu();
                        self.compare_cache = None;
                    }
                    if let Some(state) = self.ui.modals.palette_input.as_mut() {
                        state.tabs = self.ws.tab_choices();
                        state.tab_search = Default::default();
                        state.list_submit = None;
                        if let Some((_, revision)) = &mut state.last_tab_close
                            && *revision == entry.revision
                            && matches!(
                                edit,
                                TabEdit::CloseProtection
                                    | TabEdit::PinnedFolder
                                    | TabEdit::FullPathLabel
                                    | TabEdit::Title(_)
                            )
                        {
                            *revision = self.ws.tab_revision();
                        }
                    }
                    ctx.request_repaint();
                } else {
                    self.toast(
                        ctx,
                        crate::toasts::ToastKind::Info,
                        "Tab changed or the action is blocked",
                        false,
                    );
                }
                if let Some(input_id) = input_id {
                    ctx.memory_mut(|memory| memory.request_focus(input_id));
                }
            }
            Some(OmniAction::EditTab(..)) => {}
            Some(OmniAction::CloseTab(entry)) => {
                if !cancel && self.ws.close_tab_captured(&entry) {
                    if entry.current && super::update::pane_tool_covers(&self.ui.tools, entry.side)
                    {
                        self.ui.tools = super::ui_state::PaneTools::default();
                    }
                    if entry.current && self.ws.active == entry.side {
                        self.ui.type_ahead = None;
                        self.ui.chord = None;
                    }
                    self.ui.cancel_context_menu();
                    self.compare_cache = None;
                    if let Some(state) = self.ui.modals.palette_input.as_mut() {
                        state.tabs = self.ws.tab_choices();
                        state.tab_search = Default::default();
                        state.list_submit = None;
                        state.last_tab_close = Some((entry, self.ws.tab_revision()));
                    }
                    ctx.request_repaint();
                } else if !cancel {
                    self.toast(
                        ctx,
                        crate::toasts::ToastKind::Info,
                        "Tab changed or closing is blocked",
                        false,
                    );
                }
                if !cancel && let Some(input_id) = input_id {
                    ctx.memory_mut(|memory| memory.request_focus(input_id));
                }
            }
            Some(OmniAction::SortTabs(side, sort, revision)) => {
                if !cancel {
                    if self.ws.tab_revision() != revision {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            "Tabs changed; reopen the tab list",
                            false,
                        );
                    } else if self.ws.sort_tabs(side, sort)
                        && let Some(state) = self.ui.modals.palette_input.as_mut()
                    {
                        state.tabs = self.ws.tab_choices();
                        state.tab_search = Default::default();
                        state.list_submit = None;
                        state.selected = 0;
                        ctx.request_repaint();
                    }
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::ImportTabPaths(side, paths, mode, revision)) => {
                if !cancel {
                    let opened = self.ws.tab_revision() == revision
                        && match mode {
                            TabImportMode::Folders => self.ws.open_background_folders(side, paths),
                            TabImportMode::Reveal => self.ws.reveal_in_background_tabs(side, paths),
                            TabImportMode::Grouped => {
                                self.ws.reveal_grouped_in_background_tabs(side, paths)
                            }
                        };
                    if opened {
                        if let Some(state) = self.ui.modals.palette_input.as_mut() {
                            state.tabs = self.ws.tab_choices();
                            state.tab_search = Default::default();
                            state.list_submit = None;
                            state.tab_import.clear();
                        }
                        ctx.request_repaint();
                    } else {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            "The path list could not be opened",
                            false,
                        );
                    }
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::CopyRecentTabPaths(paths, urls, revision)) => {
                if !cancel {
                    if self.ws.tab_revision() == revision {
                        self.copy_folder_tab_path_list(&paths, urls, ctx);
                    } else {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            "Closed tab history changed",
                            false,
                        );
                    }
                }
            }
            Some(OmniAction::ForgetRecentTabs(side, indices, revision)) => {
                if !cancel {
                    if self.ws.tab_revision() == revision
                        && self.ws.forget_closed_tabs_at(side, &indices)
                    {
                        if let Some(state) = self.ui.modals.palette_input.as_mut() {
                            state.tabs = self.ws.tab_choices();
                            state.tab_search = Default::default();
                            state.list_submit = None;
                            state.last_tab_close = None;
                        }
                        ctx.request_repaint();
                    } else {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            "The selected history entries could not be removed",
                            false,
                        );
                    }
                }
            }
            Some(OmniAction::ReopenRecentTabs(source, destination, indices, revision)) => {
                if !cancel {
                    if self.ws.tab_revision() == revision
                        && self
                            .ws
                            .reopen_closed_tabs_in_background(source, destination, indices)
                    {
                        if let Some(state) = self.ui.modals.palette_input.as_mut() {
                            state.tabs = self.ws.tab_choices();
                            state.tab_search = Default::default();
                            state.list_submit = None;
                            state.last_tab_close = None;
                        }
                        ctx.request_repaint();
                    } else {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            "The selected tabs could not be reopened",
                            false,
                        );
                    }
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::UndoTabClose) => {
                if let Some(state) = self.ui.modals.palette_input.as_mut()
                    && let Some((entry, revision)) = &state.last_tab_close
                {
                    if self.ws.undo_captured_tab_close(entry, *revision) {
                        state.tabs = self.ws.tab_choices();
                        state.tab_search = Default::default();
                        state.list_submit = None;
                        state.last_tab_close = None;
                        self.compare_cache = None;
                        ctx.request_repaint();
                    } else {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            "The tab could not be reopened",
                            false,
                        );
                    }
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::UndoTabGroupClose) => {
                if !cancel && let Some(state) = self.ui.modals.palette_input.as_mut() {
                    if let Some((counts, revision)) = state.last_tab_group_close
                        && self.ws.reopen_last_closed_tab_group(counts, revision)
                    {
                        state.tabs = self.ws.tab_choices();
                        state.tab_search = Default::default();
                        state.list_submit = None;
                        state.last_tab_group_close = None;
                        ctx.request_repaint();
                    }
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::EditTabs(entries, edit)) => {
                if !cancel {
                    if self.ws.edit_captured_tabs(&entries, edit) {
                        if let Some(state) = self.ui.modals.palette_input.as_mut() {
                            state.tabs = self.ws.tab_choices();
                            state.tab_search = Default::default();
                            state.list_submit = None;
                        }
                        ctx.request_repaint();
                    } else {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            "Tabs changed or editing is blocked",
                            false,
                        );
                    }
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::CloseTabs(entries)) => {
                if !cancel {
                    if let Some((counts, changed)) = self.ws.close_captured_tabs(&entries) {
                        for (side, changed) in [ActivePanel::Left, ActivePanel::Right]
                            .into_iter()
                            .zip(changed)
                        {
                            if changed && super::update::pane_tool_covers(&self.ui.tools, side) {
                                self.ui.tools = super::ui_state::PaneTools::default();
                            }
                            if changed && self.ws.active == side {
                                self.ui.type_ahead = None;
                                self.ui.chord = None;
                            }
                        }
                        self.compare_cache = None;
                        if let Some(state) = self.ui.modals.palette_input.as_mut() {
                            state.tabs = self.ws.tab_choices();
                            state.tab_search = Default::default();
                            state.list_submit = None;
                            if counts != [0; 2] {
                                state.last_tab_group_close = Some((counts, self.ws.tab_revision()));
                            }
                        }
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            format!("Closed {} tabs", counts.iter().sum::<usize>()),
                            false,
                        );
                        ctx.request_repaint();
                    } else {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            "Tabs changed or closing is blocked",
                            false,
                        );
                    }
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::CopyShownTabsToOtherPane(entries)) => {
                if !cancel {
                    if self.ws.copy_captured_tabs_to_other(&entries) {
                        if let Some(state) = self.ui.modals.palette_input.as_mut() {
                            state.tabs = self.ws.tab_choices();
                            state.tab_search = Default::default();
                            state.list_submit = None;
                        }
                        ctx.request_repaint();
                    } else {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            "Tabs changed or the copies cannot fit",
                            false,
                        );
                    }
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::CopyShownTabPaths(entries, urls)) => {
                if !cancel {
                    if entries.iter().any(|entry| {
                        !self.ws.tab_capture_matches(
                            entry.side,
                            entry.index,
                            entry.revision,
                            &entry.path,
                        )
                    }) {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            "Tabs changed; reopen the tab list",
                            false,
                        );
                    } else {
                        let paths: Vec<_> = entries.into_iter().map(|entry| entry.path).collect();
                        self.copy_folder_tab_path_list(&paths, urls, ctx);
                    }
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::CopyTabReturnPoint(entry)) if !cancel => {
                if let Some(point) = entry.return_point {
                    if self.ws.tab_return_point_capture_matches(
                        entry.side,
                        entry.index,
                        entry.revision,
                        &entry.path,
                        &point,
                    ) {
                        self.copy_folder_location(point, false, ctx);
                    } else {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            "Tab changed; reopen the tab list",
                            false,
                        );
                    }
                }
                if let Some(input_id) = input_id {
                    ctx.memory_mut(|memory| memory.request_focus(input_id));
                }
            }
            Some(OmniAction::CopyTabReturnPoint(_)) => {}
            Some(OmniAction::ShowTabsForFolder(entry)) => {
                if !cancel
                    && self.ws.tab_capture_matches(
                        entry.side,
                        entry.index,
                        entry.revision,
                        &entry.path,
                    )
                {
                    if let Some(state) = self.ui.modals.palette_input.as_mut() {
                        state.input = "#".into();
                        state.tab_options = Default::default();
                        state.tab_folder = Some(entry.path);
                        state.tab_search = Default::default();
                        state.selected = 0;
                        state.list_submit = None;
                        ctx.request_repaint();
                    }
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::CopyTabPath(entry)) => {
                if !self.ws.tab_capture_matches(
                    entry.side,
                    entry.index,
                    entry.revision,
                    &entry.path,
                ) {
                    self.toast(
                        ctx,
                        crate::toasts::ToastKind::Info,
                        "Tab changed; reopen the tab list",
                        false,
                    );
                } else if let Some(path) = entry.path.to_str() {
                    self.write_clipboard(path, "folder path", ctx);
                } else {
                    self.toast(
                        ctx,
                        crate::toasts::ToastKind::Error,
                        "The folder path cannot be represented as UTF-8 text",
                        false,
                    );
                }
            }
            Some(OmniAction::Tab(entry)) => {
                if self.ws.activate_tab_captured(
                    entry.side,
                    entry.index,
                    entry.revision,
                    &entry.path,
                ) {
                    if super::update::pane_tool_covers(&self.ui.tools, entry.side) {
                        self.ui.tools = super::ui_state::PaneTools::default();
                    }
                    self.ui.cancel_context_menu();
                    self.ui.type_ahead = None;
                    self.ui.chord = None;
                    self.compare_cache = None;
                    ctx.request_repaint();
                } else {
                    self.toast(
                        ctx,
                        crate::toasts::ToastKind::Info,
                        "Tab changed or switching is blocked; reopen the tab list",
                        false,
                    );
                }
            }
            Some(OmniAction::SetFolderReturnPoint(path)) => {
                if !cancel {
                    let current = match opening_panel {
                        ActivePanel::Left => &self.ws.left.current_path,
                        ActivePanel::Right => &self.ws.right.current_path,
                    };
                    let bound = self.ui.modals.palette_input.as_ref().is_some_and(|state| {
                        state.opening_tab_revision == self.ws.tab_revision()
                            && &state.recent_base == current
                    });
                    if !bound || !self.ws.set_folder_return_point(opening_panel, path) {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Info,
                            "Could not set the return point for this tab",
                            false,
                        );
                    }
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::BookmarkFolderLocation(path)) => {
                if !cancel {
                    self.bookmark_folder_location(path, ctx);
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::PreviewTypedFile(path)) => {
                if !cancel {
                    match self.ws.preview_typed_file(opening_panel, path) {
                        Ok(()) => {
                            self.ui.modals.palette_input = None;
                            if super::update::pane_tool_covers(
                                &self.ui.tools,
                                opening_panel.other(),
                            ) {
                                self.ui.tools = super::ui_state::PaneTools::default();
                            }
                            ctx.request_repaint();
                        }
                        Err(error) => {
                            self.toast(ctx, crate::toasts::ToastKind::Error, error, false);
                            if let Some(input_id) = input_id {
                                ctx.memory_mut(|memory| memory.request_focus(input_id));
                            }
                        }
                    }
                }
            }
            Some(OmniAction::OpenTypedFile(path)) => {
                if !cancel {
                    let description = path.display().to_string();
                    if let Some(request) = typed_file_open_request(path) {
                        self.ui.modals.palette_input = None;
                        self.open_external(request, ctx);
                    } else {
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Error,
                            format!("File is no longer available: {description}"),
                            false,
                        );
                        if let Some(input_id) = input_id {
                            ctx.memory_mut(|memory| memory.request_focus(input_id));
                        }
                    }
                }
            }
            Some(OmniAction::CopyEntryLocation(path, style)) => {
                if !cancel {
                    match format_entry_location(&path, style) {
                        Ok(text) => {
                            self.write_clipboard(&text, crate::clipboard::style_label(style), ctx)
                        }
                        Err(error) => {
                            self.toast(ctx, crate::toasts::ToastKind::Error, error, false)
                        }
                    }
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::CopyFolderLocation(path, url)) => {
                if !cancel {
                    self.copy_folder_location(path, url, ctx);
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::OpenFolderTab {
                path,
                side,
                activate,
                favorite,
            }) if !cancel => {
                let full = self.ws.tab_count(side) >= crate::workspace::tabs::MAX_TABS;
                let opened = if favorite {
                    let target = if activate {
                        crate::workspace::FavoriteTarget::NewTab
                    } else {
                        crate::workspace::FavoriteTarget::BackgroundTab
                    };
                    self.ws.open_favorite_at(side, &path, target)
                } else if activate {
                    self.ws.new_tab(side, Some(path))
                } else {
                    self.ws.new_background_tab(side, path)
                };
                if opened {
                    self.ui.modals.palette_input = None;
                    if activate && super::update::pane_tool_covers(&self.ui.tools, side) {
                        self.ui.tools = super::ui_state::PaneTools::default();
                    }
                    ctx.request_repaint();
                } else {
                    self.toast(
                        ctx,
                        crate::toasts::ToastKind::Info,
                        if full {
                            "This pane has no free tab slots"
                        } else {
                            "Could not open folder tab"
                        },
                        false,
                    );
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::OpenFolderTab { .. }) => {}
            Some(OmniAction::SavedSearch(name)) => {
                let definition = self
                    .smart_folders_mut()
                    .items
                    .iter()
                    .find(|definition| definition.name == name)
                    .cloned();
                if let Some(mut definition) = definition {
                    if let Some(root) = saved_search_root {
                        definition.root = root;
                    }
                    self.open_saved_search_definition(ctx, &definition, !edit_saved_search);
                }
            }
            Some(OmniAction::Favorite(path)) => {
                let destination = match favorite_target {
                    crate::workspace::FavoriteTarget::CurrentPanel
                    | crate::workspace::FavoriteTarget::NewTab => Some(opening_panel),
                    crate::workspace::FavoriteTarget::OtherPanel => Some(opening_panel.other()),
                    crate::workspace::FavoriteTarget::BackgroundTab => None,
                };
                if self
                    .ws
                    .open_favorite_at(opening_panel, &path, favorite_target)
                {
                    if destination
                        .is_some_and(|side| super::update::pane_tool_covers(&self.ui.tools, side))
                    {
                        self.ui.tools = super::ui_state::PaneTools::default();
                    }
                } else {
                    self.toast(ctx,crate::toasts::ToastKind::Info,"Favorite is no longer available, navigation is blocked, or the tab group is full",false);
                }
            }
            Some(OmniAction::OpenFolderInOtherPane(path)) => {
                if !cancel {
                    if self.open_folder_in_other_pane(opening_panel, &path, ctx) {
                        self.ui.modals.palette_input = None;
                    } else if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::RevealPathInTab { path, activate }) => {
                if self
                    .ws
                    .reveal_typed_path_in_tab(opening_panel, path, activate)
                {
                    self.ui.modals.palette_input = None;
                    if activate && super::update::pane_tool_covers(&self.ui.tools, opening_panel) {
                        self.ui.tools = super::ui_state::PaneTools::default();
                    }
                    ctx.request_repaint();
                } else {
                    let message =
                        if self.ws.tab_count(opening_panel) >= crate::workspace::tabs::MAX_TABS {
                            "This pane has no free tab slots"
                        } else {
                            "Could not show the item in a tab"
                        };
                    self.toast(ctx, crate::toasts::ToastKind::Info, message, false);
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::RevealPath { path, side }) => {
                if self.ws.reveal_typed_path(side, &path) {
                    self.ui.modals.palette_input = None;
                    if super::update::pane_tool_covers(&self.ui.tools, side) {
                        self.ui.tools = super::ui_state::PaneTools::default();
                    }
                    ctx.request_repaint();
                } else {
                    self.toast(
                        ctx,
                        crate::toasts::ToastKind::Error,
                        format!("Could not show item: {}", path.display()),
                        false,
                    );
                    if let Some(input_id) = input_id {
                        ctx.memory_mut(|memory| memory.request_focus(input_id));
                    }
                }
            }
            Some(OmniAction::Go(path)) if !path.is_dir() => {
                // A recent/pinned folder may have been deleted since it was
                // recorded; navigating would land in a Gone state and
                // re-record the dead path as a fresh visit.
                let (mut recent, stats) = crate::panel::visit_snapshot();
                recent.retain(|visited| *visited != path);
                crate::panel::restore_visit_snapshot(&recent, &stats);
                self.toast(
                    ctx,
                    crate::toasts::ToastKind::Error,
                    format!("Folder no longer exists: {}", path.display()),
                    false,
                );
            }
            Some(OmniAction::Go(path)) => match opening_panel {
                ActivePanel::Left => self.ws.left.navigate_to(path),
                ActivePanel::Right => self.ws.right.navigate_to(path),
            },
            Some(OmniAction::Run(label, cmd)) => {
                self.palette_tick += 1;
                self.palette_usage.record(&label, self.palette_tick);
                if super::update::switch_into_covered_pane(&self.ui.tools, self.ws.active, cmd) {
                    self.toast(
                        ctx,
                        crate::toasts::ToastKind::Info,
                        super::update::SWITCH_INTO_COVERED_PANE,
                        false,
                    );
                } else {
                    self.ws.execute(cmd);
                }
            }
            Some(OmniAction::FindAt(root)) => {
                if !cancel {
                    self.open_find_at(ctx, root);
                }
            }
            Some(OmniAction::Search(query)) => {
                self.open_find(ctx);
                if let Some(find) = self.ui.modals.find.as_mut() {
                    find.expression = query;
                    find.pending_rerun = true;
                    find.last_edit_at = 0.0;
                }
            }
            Some(OmniAction::Shell(line)) => {
                self.open_run_command(ctx);
                if let Some(run) = self.ui.modals.run_command.as_mut() {
                    run.line = line;
                }
            }
        }
    }

    fn omnibar_hint(ui: &mut egui::Ui, t: ThemeColors, text: &str) {
        ui.add(egui::Label::new(egui::RichText::new(text).size(11.0).color(t.text_muted)).wrap());
    }

    fn palette_bookmark_matches(&self, query: &str) -> Vec<(String, std::path::PathBuf)> {
        let needle = query.trim().to_lowercase();
        self.ws
            .bookmarks
            .items
            .iter()
            .filter(|bookmark| {
                needle.is_empty()
                    || bookmark.name.to_lowercase().contains(&needle)
                    || bookmark
                        .path
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&needle)
            })
            .map(|bookmark| (bookmark.name.clone(), bookmark.path.clone()))
            .take(12)
            .collect()
    }

    /// Preview text for a palette command; `picked` is the active pane's
    /// selection-or-cursor count, computed once per frame by the caller.
    fn palette_command_preview(&self, command: crate::command::Command, picked: usize) -> String {
        use crate::command::Command;
        let active = self.ws.active_panel_ref();
        let inactive = self.ws.inactive_panel();
        let active_path = Self::palette_path_label(&active.current_path);
        let inactive_path = Self::palette_path_label(&inactive.current_path);
        match command {
            Command::RequestCopy => format!("{picked} item(s) -> {inactive_path}"),
            Command::RequestMove => format!("{picked} item(s) -> {inactive_path}"),
            Command::DuplicateSelection => format!("Copies beside originals in {active_path}"),
            Command::PasteStagedFiles
            | Command::PasteStagedFilesOverwrite
            | Command::PasteStagedFilesFollowLinks
            | Command::LinkStagedFiles
            | Command::RelativeLinkStagedFiles
            | Command::HardLinkStagedFiles => self
                .ws
                .staged_file_entries()
                .map(|(_, entries)| format!("{} staged item(s) -> {active_path}", entries.len()))
                .unwrap_or_default(),
            Command::MoveIntoCursorFolder | Command::CopyIntoCursorFolder => active
                .cursor_entry()
                .filter(|entry| entry.is_dir)
                .map(|entry| {
                    format!(
                        "{} {picked} selected item(s) -> {}",
                        if command == Command::CopyIntoCursorFolder {
                            "Copy"
                        } else {
                            "Move"
                        },
                        entry.name
                    )
                })
                .unwrap_or_else(|| "highlight a destination folder".to_string()),
            Command::RequestDelete => format!("{picked} item(s) to Trash"),
            Command::CreateDir | Command::CreateEmptyFile => format!("in {active_path}"),
            Command::CreateDirOther => format!("in {inactive_path} · keep focus here"),
            Command::BeginRename | Command::BeginRenameKeepExtension => active
                .cursor_entry()
                .map(|e| e.name.clone())
                .unwrap_or_else(|| "cursor item".to_string()),
            Command::BeginBatchRename => format!("{picked} item(s)"),
            Command::BeginSync => format!("{active_path} <-> {inactive_path}"),
            Command::FindDuplicates | Command::DiskTreemap | Command::BeginFind => active_path,
            Command::OpenSavedSearch => match self.smart_folders.as_ref() {
                Some(store) => saved_searches_label(store.items.len()),
                None => "saved searches".to_string(),
            },
            Command::OpenProjectCollections => "multi-root project views".to_string(),
            Command::OpenRecoveryCenter => format!(
                "{} interrupted, {} staging",
                self.recovery.operations.len(),
                self.recovery.orphans.len()
            ),
            Command::CopyFileDetails => {
                format!("{picked} item(s) · Name / Size / Modified · spreadsheet TSV")
            }
            Command::CopyPath
            | Command::CopyPathForwardSlash
            | Command::CopyPathBackslash
            | Command::CopyName
            | Command::CopyParentPath
            | Command::CopyParentFileUrl
            | Command::CopyNameWithoutExtension
            | Command::CopyParentPathWithSeparator
            | Command::CopyFileUrl
            | Command::CopyShellPath
            | Command::CopyRelativePath => {
                let Some(style) = copy_style(command) else {
                    return format!("{picked} item(s)");
                };
                // Clone the one picked entry only; larger selections show
                // just their count.
                let paths: Vec<std::path::PathBuf> = if picked == 1 {
                    active
                        .selected_or_cursor()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|entry| entry.path)
                        .collect()
                } else {
                    Vec::new()
                };
                copy_preview(style, &paths, &inactive.current_path, picked)
            }
            Command::ToggleInfo => "opposite panel inspector".to_string(),
            Command::BeginGoToPath => "jump to folder".to_string(),
            Command::BeginRecent => "recent folders".to_string(),
            Command::SelectAll | Command::InvertSelection => {
                format!("{} visible item(s)", active.filtered_count())
            }
            Command::SelectSameNamed => format!("against {inactive_path}"),
            Command::SelectNewerOrUniqueBoth(_) => "replace selection in both panels".to_string(),
            Command::BeginSelectMask => "glob selection".to_string(),
            Command::ToggleHidden => {
                if active.show_hidden() {
                    "currently on".to_string()
                } else {
                    "currently off".to_string()
                }
            }
            Command::CycleDensity => {
                let next = crate::density::cycle(active.density());
                format!("next: {}", crate::density::label(next))
            }
            Command::TogglePreview => "opposite panel preview".to_string(),
            Command::EqualizePanels => format!("{inactive_path} -> {active_path}"),
            Command::SwapPanels => "exchange left and right".to_string(),
            Command::Undo => "last reversible operation".to_string(),
            Command::Redo => "last undone operation".to_string(),
            _ => String::new(),
        }
    }

    fn palette_path_label(path: &std::path::Path) -> String {
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| path.display().to_string())
    }

    /// Build a palette row as a [`LayoutJob`], tinting fuzzy-matched characters
    /// in the accent colour so the user sees why the row matched.
    fn palette_row_job(
        lead: &str,
        m: &crate::command::CommandMatch,
        enabled: bool,
        t: ThemeColors,
    ) -> egui::text::LayoutJob {
        use egui::text::{LayoutJob, TextFormat};
        let font = egui::FontId::proportional(12.0);
        let mut job = LayoutJob::default();
        let fmt = |color| TextFormat {
            font_id: font.clone(),
            color,
            ..Default::default()
        };
        job.append(lead, 0.0, fmt(t.text_muted));
        let (plain, hit) = if enabled {
            (t.text_primary, t.accent)
        } else {
            (t.text_muted, t.text_muted)
        };
        super::file_list::append_highlighted(
            &mut job,
            m.display_label(),
            &m.matched,
            &fmt(plain),
            &fmt(hit),
        );
        job
    }
}

/// Command rows the omnibar shows: all of them after `>`, at most eight
/// under a typed Jump query, and none for an empty Jump query or the
/// path/search/shell modes.
fn command_rows_shown(mode: &OmnibarMode<'_>) -> usize {
    match mode {
        OmnibarMode::Jump("") => 0,
        OmnibarMode::Jump(_) => 8,
        OmnibarMode::Command(_) => usize::MAX,
        OmnibarMode::Path(_)
        | OmnibarMode::Search(_)
        | OmnibarMode::Shell(_)
        | OmnibarMode::Favorites(_)
        | OmnibarMode::Tabs(_)
        | OmnibarMode::SavedSearches(_) => 0,
    }
}

/// How many entries a selection command would act on: the selection, or the
/// cursor entry when nothing is selected. Equals
/// `selected_or_cursor().map_or(0, len)` without cloning any entry.
fn picked_count(panel: &PanelState) -> usize {
    if panel.selected_count() == 0 {
        usize::from(panel.cursor_entry().is_some())
    } else {
        panel.visible_selected_count()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        OmniAction, OmniRow, OmnibarMode, command_rows_shown, consume_selection_arrows,
        copy_preview, copy_style, dynamic_row_matches, enter_target, enter_uses_ranked_input,
        home_relative_display, input_accessible_label, jump_rows, list_submit_ready, path_submit,
        picked_count, row_action, saved_searches_label, selection_reveal_requested, step_selection,
    };

    #[test]
    fn typed_open_only_routes_existing_regular_files() {
        use super::typed_file_open_request;
        use crate::ports::OpenRequest;

        let temp = crate::testutil::TempDir::new();
        let file = temp.file("document.txt", "text");
        assert_eq!(
            typed_file_open_request(file.clone()),
            Some(OpenRequest::OpenPath(file.clone()))
        );
        assert!(typed_file_open_request(temp.path().to_path_buf()).is_none());
        std::fs::remove_file(&file).unwrap();
        assert!(typed_file_open_request(file).is_none());
    }

    #[test]
    fn copy_typed_file_location_preserves_native_text_and_encodes_file_links() {
        use super::format_entry_location;
        use crate::clipboard::PathStyle;
        use std::path::Path;

        #[cfg(windows)]
        let (path, parent, url) = (
            Path::new(r"C:\project\file #.txt"),
            r"C:\project",
            "file:///C:/project/file%20%23.txt",
        );
        #[cfg(not(windows))]
        let (path, parent, url) = (
            Path::new("/project/file #.txt"),
            "/project",
            "file:///project/file%20%23.txt",
        );
        assert_eq!(
            format_entry_location(path, PathStyle::FullPath).as_deref(),
            Ok(path.to_str().unwrap())
        );
        assert_eq!(
            format_entry_location(path, PathStyle::NameOnly).as_deref(),
            Ok("file #.txt")
        );
        assert_eq!(
            format_entry_location(path, PathStyle::NameWithoutExtension).as_deref(),
            Ok("file #")
        );
        assert_eq!(
            format_entry_location(path, PathStyle::ParentFileUrl).as_deref(),
            Ok(url.rsplit_once('/').unwrap().0)
        );
        assert_eq!(
            format_entry_location(path, PathStyle::ParentPath).as_deref(),
            Ok(parent)
        );
        assert_eq!(
            format_entry_location(path, PathStyle::FileUrl).as_deref(),
            Ok(url)
        );
        assert!(format_entry_location(Path::new("relative.txt"), PathStyle::FileUrl).is_err());
    }

    #[test]
    fn typed_file_other_pane_routes_to_the_opposite_side() {
        use super::{ActivePanel, OmniAction, PathDestination, typed_path_action};

        let path = std::path::PathBuf::from("/typed/file.txt");
        for (source, opposite) in [
            (ActivePanel::Left, ActivePanel::Right),
            (ActivePanel::Right, ActivePanel::Left),
        ] {
            assert!(matches!(
                typed_path_action(path.clone(), PathDestination::OtherPane, source, true),
                OmniAction::RevealPath { path: target, side }
                    if target == path && side == opposite
            ));
            assert!(matches!(
                typed_path_action(path.clone(), PathDestination::OtherPane, source, false),
                OmniAction::OpenFolderInOtherPane(target) if target == path
            ));
        }
    }

    #[test]
    fn folder_tab_shortcuts_consume_command_enter_only_in_folder_lists() {
        use egui::Modifiers;
        for (mode, modifiers, expected, ordinary_enter) in [
            (
                OmnibarMode::Jump(""),
                Modifiers::COMMAND,
                Some(false),
                false,
            ),
            (
                OmnibarMode::Jump(""),
                Modifiers::COMMAND | Modifiers::SHIFT,
                Some(true),
                false,
            ),
            (
                OmnibarMode::Jump(""),
                Modifiers::COMMAND | Modifiers::ALT,
                None,
                false,
            ),
            (OmnibarMode::Jump(""), Modifiers::NONE, None, true),
            (
                OmnibarMode::Favorites(""),
                Modifiers::COMMAND,
                Some(false),
                false,
            ),
            (OmnibarMode::Shell("echo"), Modifiers::COMMAND, None, true),
        ] {
            let ctx = egui::Context::default();
            let mut observed = None;
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events: vec![egui::Event::Key {
                        key: egui::Key::Enter,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    }],
                    ..Default::default()
                },
                |ui| {
                    let ctx = ui.ctx();
                    let activate = super::consume_folder_tab_shortcut(ctx, &mode);
                    let enter = ctx.input(|input| input.key_pressed(egui::Key::Enter));
                    observed = Some((activate, enter));
                },
            ));
            assert_eq!(observed, Some((expected, ordinary_enter)));
        }

        let side = super::ActivePanel::Right;
        let path = std::path::PathBuf::from("/fixture/recent");
        let row = OmniRow::Folder {
            path: path.clone(),
            pinned: false,
        };
        for activate in [false, true] {
            assert!(matches!(
                super::folder_tab_action(&row, side, activate),
                Some(OmniAction::OpenFolderTab { path: target, side: target_side, activate: actual, favorite: false })
                    if target == path && target_side == side && actual == activate
            ));
        }
        let favorite = OmniRow::Favorite {
            path,
            name: "Favorite".into(),
            slot: None,
        };
        assert!(matches!(
            super::folder_tab_action(&favorite, side, true),
            Some(OmniAction::OpenFolderTab {
                favorite: true,
                activate: true,
                ..
            })
        ));
        assert!(super::folder_tab_action(&OmniRow::Command(0), side, false).is_none());
    }

    #[test]
    fn recent_base_scope_pointer_and_keyboard_keep_form_ownership() {
        let ctx = egui::Context::default();
        let frame = |scoped, events| {
            let mut result = (false, None);
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    result =
                        super::recent_scope_control(ui, scoped, std::path::Path::new("/project"))
                },
            ));
            result
        };
        frame(false, vec![]);
        let rect = ctx.data(|data| {
            data.get_temp::<egui::Rect>(egui::Id::new("recent-base-scope"))
                .unwrap()
        });
        let click = |pressed| egui::Event::PointerButton {
            pos: rect.center(),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            false,
            vec![egui::Event::PointerMoved(rect.center()), click(true)],
        );
        let (interaction, requested) = frame(false, vec![click(false)]);
        assert!(interaction);
        assert_eq!(requested, Some(true));
        frame(true, vec![]);
        let id = ctx.data(|data| {
            data.get_temp::<egui::Id>(egui::Id::new("recent-base-scope-id"))
                .unwrap()
        });
        ctx.memory_mut(|memory| memory.request_focus(id));
        let (interaction, requested) = frame(
            true,
            vec![egui::Event::Key {
                key: egui::Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(interaction);
        assert_eq!(requested, Some(false));
    }

    #[test]
    fn ordered_term_toggle_pointer_and_keyboard_keep_form_ownership() {
        let ctx = egui::Context::default();
        let frame = |mode, events| {
            let mut result = (false, None);
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| result = super::recent_match_control(ui, mode),
            ));
            result
        };
        let fuzzy = crate::panel::RecentMatchMode::Fuzzy;
        let ordered = crate::panel::RecentMatchMode::OrderedTerms;
        frame(fuzzy, vec![]);
        let rect = ctx.data(|data| {
            data.get_temp::<egui::Rect>(egui::Id::new("recent-match-mode"))
                .unwrap()
        });
        let click = |pressed| egui::Event::PointerButton {
            pos: rect.center(),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            fuzzy,
            vec![egui::Event::PointerMoved(rect.center()), click(true)],
        );
        let (interaction, requested) = frame(fuzzy, vec![click(false)]);
        assert!(interaction);
        assert_eq!(requested, Some(ordered));
        frame(ordered, vec![]);
        let id = ctx.data(|data| {
            data.get_temp::<egui::Id>(egui::Id::new("recent-match-mode-id"))
                .unwrap()
        });
        ctx.memory_mut(|memory| memory.request_focus(id));
        let (interaction, requested) = frame(
            ordered,
            vec![egui::Event::Key {
                key: egui::Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(interaction);
        assert_eq!(requested, Some(fuzzy));
    }

    #[test]
    fn recent_order_pointer_and_focused_enter_preserve_interaction_ownership() {
        let ctx = egui::Context::default();
        let frame = |current, events| {
            let mut result = (false, None);
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| result = super::recent_order_controls(ui, current),
            ));
            result
        };
        let frequent = crate::panel::RecentOrder::Frecency;
        let recent = crate::panel::RecentOrder::Chronological;
        let most_visited = crate::panel::RecentOrder::Frequency;
        for (current, label, expected) in [
            (frequent, "Recent first", recent),
            (recent, "Most visited", most_visited),
        ] {
            frame(current, vec![]);
            let rect = ctx.data(|data| {
                data.get_temp::<egui::Rect>(egui::Id::new(("recent-order", label)))
                    .unwrap()
            });
            let click = |pressed| egui::Event::PointerButton {
                pos: rect.center(),
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(
                current,
                vec![egui::Event::PointerMoved(rect.center()), click(true)],
            );
            let (interaction, requested) = frame(current, vec![click(false)]);
            assert!(interaction);
            assert_eq!(requested, Some(expected));
        }
        frame(most_visited, vec![]);
        let id = ctx.data(|data| {
            data.get_temp::<egui::Id>(egui::Id::new(("recent-order-id", "Most visited")))
                .unwrap()
        });
        ctx.memory_mut(|memory| memory.request_focus(id));
        let (interaction, requested) = frame(
            most_visited,
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(interaction);
        assert_eq!(requested, None);
    }

    #[test]
    fn forget_recent_control_requires_recent_row_and_reports_focus_ownership() {
        let ctx = egui::Context::default();
        let path = std::path::PathBuf::from("/fixture/recent");
        let pinned = OmniRow::Folder {
            path: path.clone(),
            pinned: true,
        };
        let recent = OmniRow::Folder {
            path: path.clone(),
            pinned: false,
        };
        let frame = |row: &OmniRow, events| {
            let mut result = (false, None);
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    result = super::recent_forget_control(ui, Some(row));
                },
            ));
            result
        };
        assert_eq!(frame(&pinned, vec![]).1, None);
        let rect = ctx.data(|data| {
            data.get_temp::<egui::Rect>(egui::Id::new("omnibar-forget-recent"))
                .unwrap()
        });
        let click = |pressed| egui::Event::PointerButton {
            pos: rect.center(),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            &pinned,
            vec![egui::Event::PointerMoved(rect.center()), click(true)],
        );
        assert_eq!(frame(&pinned, vec![click(false)]).1, None);
        frame(&recent, vec![]);
        frame(&recent, vec![click(true)]);
        let (interaction, forgotten) = frame(&recent, vec![click(false)]);
        assert!(interaction);
        assert_eq!(forgotten, Some(path.clone()));
        let button_id = ctx.data(|data| {
            data.get_temp::<egui::Id>(egui::Id::new("omnibar-forget-recent-id"))
                .unwrap()
        });
        ctx.memory_mut(|memory| memory.request_focus(button_id));
        let (interaction, forgotten) = frame(
            &recent,
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(interaction);
        assert_eq!(forgotten, Some(path));
        assert_eq!(frame(&OmniRow::Command(0), vec![]).1, None);
    }

    #[test]
    fn favorite_actions_keep_original_identity_and_same_frame_enter_waits_for_fresh_rows() {
        let path = std::path::PathBuf::from("/fixture/original");
        let action = row_action(
            &OmniRow::Favorite {
                path: path.clone(),
                name: "Different label".into(),
                slot: None,
            },
            &[],
        );
        assert!(matches!(action,OmniAction::Favorite(target) if target==path));
        let mut pending = Some("@prkt".into());
        assert!(list_submit_ready(false, &mut pending, "@prkt"));
        assert!(pending.is_none());
        pending = Some("@old".into());
        assert!(!list_submit_ready(false, &mut pending, "@new"));
        assert!(list_submit_ready(true, &mut pending, "@new"));
        assert_eq!(command_rows_shown(&OmnibarMode::Favorites("copy")), 0);
    }

    #[test]
    fn saved_search_count_agrees_with_its_noun() {
        assert_eq!(saved_searches_label(0), "0 saved searches");
        assert_eq!(saved_searches_label(1), "1 saved search");
        assert_eq!(saved_searches_label(2), "2 saved searches");
    }

    #[test]
    fn quick_slot_rows_match_name_slot_and_assignment_terms() {
        assert!(dynamic_row_matches("Jump to slot 3: Projects", "slot 3"));
        assert!(dynamic_row_matches("Jump to slot 3: Projects", "projects"));
        assert!(dynamic_row_matches("Assign quick-jump slot", "assign slot"));
        assert!(!dynamic_row_matches("Jump to slot 3: Projects", "photos"));
    }

    #[test]
    fn only_commands_that_get_rows_are_ranked() {
        assert_eq!(command_rows_shown(&OmnibarMode::Jump("")), 0);
        assert_eq!(command_rows_shown(&OmnibarMode::Jump("co")), 8);
        assert_eq!(command_rows_shown(&OmnibarMode::Command("")), usize::MAX);
        assert_eq!(command_rows_shown(&OmnibarMode::Path("/tmp")), 0);
        assert_eq!(command_rows_shown(&OmnibarMode::Search("x")), 0);
        assert_eq!(command_rows_shown(&OmnibarMode::Shell("ls")), 0);
    }

    #[test]
    fn enter_prefers_the_focused_row_over_the_arrow_selection() {
        let enabled = [true, true, false];
        assert_eq!(enter_target(0, Some(1), &enabled), Some(1));
        assert_eq!(enter_target(0, None, &enabled), Some(0));
        assert_eq!(enter_target(0, Some(2), &enabled), None);
    }

    #[test]
    fn selection_arrows_are_consumed_before_the_text_input() {
        for (key, expected) in [
            (egui::Key::ArrowUp, (true, false)),
            (egui::Key::ArrowDown, (false, true)),
        ] {
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                events: vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            };
            let output = ctx.run_ui(input, |_ui| {
                assert_eq!(consume_selection_arrows(&ctx), expected);
                assert!(!ctx.input(|input| input.key_pressed(key)));
            });
            crate::testutil::discard_egui_output(output);
        }
    }

    #[test]
    fn changed_input_reveals_the_reset_selection() {
        assert!(selection_reveal_requested(false, false, true));
        assert!(selection_reveal_requested(true, false, false));
        assert!(selection_reveal_requested(false, true, false));
        assert!(!selection_reveal_requested(false, false, false));
    }

    #[test]
    fn picked_count_matches_selected_or_cursor() {
        let temp = crate::testutil::TempDir::new();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(temp.path().join(name), "x").expect("write");
        }
        let mut panel = crate::panel::PanelState::new(temp.path().to_path_buf());
        panel.refresh();
        let expected = |panel: &crate::panel::PanelState| {
            panel
                .selected_or_cursor()
                .map_or(0, |entries| entries.len())
        };
        // Cursor on "..": nothing picked.
        panel.set_cursor(0);
        assert_eq!(picked_count(&panel), expected(&panel));
        panel.set_cursor(1);
        assert_eq!(picked_count(&panel), 1);
        assert_eq!(picked_count(&panel), expected(&panel));
        panel.toggle_select(temp.path().join("a.txt"));
        panel.toggle_select(temp.path().join("c.txt"));
        assert_eq!(picked_count(&panel), 2);
        assert_eq!(picked_count(&panel), expected(&panel));
    }
    use std::path::{MAIN_SEPARATOR, Path};

    #[test]
    fn home_abbreviation_is_component_aware() {
        let home = Path::new("/home/user");
        assert_eq!(
            home_relative_display(Path::new("/home/user2"), Some(home)),
            "/home/user2"
        );
        assert_eq!(home_relative_display(home, Some(home)), "~");
        assert_eq!(
            home_relative_display(&home.join("docs"), Some(home)),
            format!("~{MAIN_SEPARATOR}docs")
        );
        assert_eq!(
            home_relative_display(Path::new("/srv"), None),
            Path::new("/srv").display().to_string()
        );
    }

    #[test]
    fn jump_rows_list_pinned_then_unpinned_visits_then_commands() {
        use std::path::PathBuf;
        let folder = |path: &str, pinned| OmniRow::Folder {
            path: PathBuf::from(path),
            pinned,
        };
        let rows = jump_rows(
            [PathBuf::from("/work")],
            ["/work", "/music", "/music"].map(PathBuf::from),
            2,
        );
        assert_eq!(
            rows,
            vec![
                folder("/work", true),
                folder("/music", false),
                OmniRow::Command(0),
                OmniRow::Command(1),
            ]
        );
        assert_eq!(jump_rows([], [], 0), Vec::new());
    }

    #[test]
    fn arrows_skip_disabled_rows_in_the_direction_of_travel() {
        let enabled = [true, false, true, false];
        assert_eq!(step_selection(&enabled, 0, false, true), 2);
        assert_eq!(step_selection(&enabled, 2, true, false), 0);
        // Nothing enabled below: stay put.
        assert_eq!(step_selection(&enabled, 2, false, true), 2);
        // Resting on a disabled row falls back to the first enabled one.
        assert_eq!(step_selection(&enabled, 3, false, false), 0);
        assert_eq!(step_selection(&[], 3, true, true), 0);
    }

    #[test]
    fn enter_before_the_probe_finishes_goes_once_it_validates() {
        use crate::path_probe::ProbeStatus;
        let mut pending = None;
        let checking = Some(&ProbeStatus::Checking);
        let valid = Some(Path::new("/tmp"));
        assert_eq!(
            path_submit(
                Some(super::PathDestination::Current),
                &mut pending,
                "/tmp",
                checking,
                None
            ),
            None
        );
        assert_eq!(
            pending,
            Some(("/tmp".into(), super::PathDestination::Current))
        );
        // Next frames: no Enter, still checking, then valid.
        assert_eq!(
            path_submit(None, &mut pending, "/tmp", checking, None),
            None
        );
        assert_eq!(
            path_submit(None, &mut pending, "/tmp", Some(&ProbeStatus::Valid), valid),
            Some((
                Path::new("/tmp").to_path_buf(),
                super::PathDestination::Current
            ))
        );
        assert_eq!(pending, None);
        // Without a pending submit, a valid probe alone does nothing.
        assert_eq!(
            path_submit(None, &mut pending, "/tmp", Some(&ProbeStatus::Valid), valid),
            None
        );
    }

    #[test]
    fn deferred_path_submit_keeps_the_requested_tab_destination() {
        use super::PathDestination;
        use crate::path_probe::ProbeStatus;

        let mut pending = None;
        let destination = PathDestination::Tab { activate: false };
        let url = "file:///tmp";
        assert_eq!(
            path_submit(
                Some(destination),
                &mut pending,
                url,
                Some(&ProbeStatus::Checking),
                None
            ),
            None
        );
        assert_eq!(
            path_submit(
                None,
                &mut pending,
                url,
                Some(&ProbeStatus::Valid),
                Some(Path::new("/tmp"))
            ),
            Some((Path::new("/tmp").to_path_buf(), destination))
        );
        assert_eq!(pending, None);
    }

    #[test]
    fn pending_path_submit_is_dropped_by_edits_and_errors() {
        use crate::path_probe::ProbeStatus;
        let mut pending = Some((
            "/tm".to_string(),
            super::PathDestination::Tab { activate: false },
        ));
        assert_eq!(
            path_submit(
                None,
                &mut pending,
                "/tmp",
                Some(&ProbeStatus::Valid),
                Some(Path::new("/tmp"))
            ),
            None,
            "an edited input never goes on the old Enter"
        );
        assert_eq!(pending, None);
        let mut pending = Some(("/nope".to_string(), super::PathDestination::Current));
        let error = ProbeStatus::WorkerFailed("gone".to_string());
        assert_eq!(
            path_submit(None, &mut pending, "/nope", Some(&error), None),
            None
        );
        assert_eq!(pending, None);
    }

    #[test]
    fn copy_commands_preview_the_text_they_would_copy() {
        use crate::clipboard::PathStyle;
        use crate::command::Command;
        assert_eq!(copy_style(Command::CopyName), Some(PathStyle::NameOnly));
        assert_eq!(copy_style(Command::SwapPanels), None);
        let path = Path::new("/home/user/docs/a.txt").to_path_buf();
        let other = Path::new("/home/user");
        assert_eq!(
            copy_preview(PathStyle::NameOnly, std::slice::from_ref(&path), other, 1),
            "a.txt"
        );
        assert_eq!(
            copy_preview(PathStyle::FullPath, std::slice::from_ref(&path), other, 1),
            crate::clipboard::format(
                std::slice::from_ref(&path),
                PathStyle::FullPath,
                Some(other)
            )
        );
        assert_eq!(
            copy_preview(PathStyle::NameOnly, &[], other, 3),
            "3 item(s)"
        );
    }

    #[test]
    fn input_label_names_the_mode() {
        assert_eq!(
            input_accessible_label(&OmnibarMode::parse(">copy")),
            "Omnibar, Command mode"
        );
        assert_eq!(
            input_accessible_label(&OmnibarMode::parse("")),
            "Omnibar, Go mode"
        );
    }

    #[test]
    fn input_ranked_modes_do_not_submit_rows_ranked_before_the_edit() {
        use OmnibarMode::*;
        for mode in [Jump("x"), Command("x"), Search("x"), Shell("x")] {
            assert!(enter_uses_ranked_input(&mode), "{mode:?}");
        }
        for mode in [Path("x"), Favorites("x"), Tabs("x"), SavedSearches("x")] {
            assert!(!enter_uses_ranked_input(&mode), "{mode:?}");
        }
    }
}
