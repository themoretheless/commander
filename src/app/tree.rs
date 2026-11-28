use super::*;

const TREE_CHILD_CACHE_LIMIT: usize = 2_048;

fn child_cache_key(path: &std::path::Path, show_hidden: bool) -> (PathBuf, bool) {
    (path.to_path_buf(), show_hidden)
}

fn cache_children(cache: &mut ChildCache, key: (PathBuf, bool), entry: ChildCacheEntry) {
    if !cache.contains_key(&key) && cache.len() >= TREE_CHILD_CACHE_LIMIT {
        cache.clear();
    }
    cache.insert(key, entry);
}

/// Shared child list: rows clone the `Arc`, not every child path, per frame.
pub(super) type TreeChildren = std::sync::Arc<[PathBuf]>;
#[derive(Clone)]
pub(super) enum ChildCacheEntry {
    Loading(u64),
    Ready(TreeChildren),
}

impl From<Vec<PathBuf>> for ChildCacheEntry {
    fn from(children: Vec<PathBuf>) -> Self {
        Self::Ready(TreeChildren::from(children))
    }
}

pub(super) type ChildCache = std::collections::HashMap<(PathBuf, bool), ChildCacheEntry>;

#[derive(Debug, PartialEq, Eq)]
enum FavoriteAction {
    Edit(crate::workspace::FavoriteEdit),
    Open(crate::workspace::FavoriteTarget),
    Sort(crate::bookmarks::FavoriteOrder),
    Reorder { target: PathBuf, after: bool },
    Copy(String, &'static str),
    Search,
    FindTabs,
    Transfer(TransferKind),
}

struct FavoriteDrag(PathBuf);

struct ChildLoadResult {
    key: (PathBuf, bool),
    ticket: u64,
    children: TreeChildren,
}

struct ChildLoadJob {
    key: (PathBuf, bool),
    ticket: u64,
    repaint: egui::Context,
}

pub(super) struct ChildLoader {
    jobs: std::sync::mpsc::Sender<ChildLoadJob>,
    receiver: std::sync::mpsc::Receiver<ChildLoadResult>,
    next_ticket: u64,
}

impl Default for ChildLoader {
    fn default() -> Self {
        let (jobs, job_receiver) = std::sync::mpsc::channel::<ChildLoadJob>();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(job) = job_receiver.recv() {
                let children = TreeChildren::from(PanelState::subdirs(&job.key.0, job.key.1));
                let _ = sender.send(ChildLoadResult {
                    key: job.key,
                    ticket: job.ticket,
                    children,
                });
                job.repaint.request_repaint();
            }
        });
        Self {
            jobs,
            receiver,
            next_ticket: 0,
        }
    }
}

impl ChildLoader {
    fn poll(&mut self, cache: &mut ChildCache) {
        while let Ok(result) = self.receiver.try_recv() {
            apply_child_load(cache, result);
        }
    }

    fn request(
        &mut self,
        cache: &mut ChildCache,
        path: &std::path::Path,
        show_hidden: bool,
        ctx: &egui::Context,
    ) {
        let key = child_cache_key(path, show_hidden);
        if cache.contains_key(&key) {
            return;
        }
        self.next_ticket = self.next_ticket.wrapping_add(1);
        let ticket = self.next_ticket;
        cache_children(cache, key.clone(), ChildCacheEntry::Loading(ticket));
        if self
            .jobs
            .send(ChildLoadJob {
                key: key.clone(),
                ticket,
                repaint: ctx.clone(),
            })
            .is_err()
        {
            cache.remove(&key);
        }
    }
}

fn apply_child_load(cache: &mut ChildCache, result: ChildLoadResult) {
    if matches!(cache.get(&result.key), Some(ChildCacheEntry::Loading(ticket)) if *ticket == result.ticket)
    {
        cache_children(cache, result.key, ChildCacheEntry::Ready(result.children));
    }
}

/// Child folders of `path`, read from disk only on a cache miss.
fn cached_children(
    cache: &mut ChildCache,
    loader: &mut ChildLoader,
    path: &std::path::Path,
    show_hidden: bool,
    ctx: &egui::Context,
) -> Option<TreeChildren> {
    let key = child_cache_key(path, show_hidden);
    if let Some(entry) = cache.get(&key) {
        return match entry {
            ChildCacheEntry::Loading(_) => None,
            ChildCacheEntry::Ready(children) => Some(children.clone()),
        };
    }
    loader.request(cache, path, show_hidden, ctx);
    None
}

/// A click on a tree row toggles its expansion and drops its cached child
/// list, so expanding re-reads the folder (the cache is otherwise cleared
/// only by pane listing changes, which never cover folders outside both
/// panes).
fn toggle_tree_node(
    expanded: &mut std::collections::HashSet<PathBuf>,
    cache: &mut ChildCache,
    path: &std::path::Path,
    show_hidden: bool,
    has_children: bool,
) {
    cache.remove(&child_cache_key(path, show_hidden));
    if has_children && !expanded.remove(path) {
        expanded.insert(path.to_path_buf());
    }
}

/// Expand every ancestor of `path` so its row is visible. `path` itself
/// keeps its state: a tree click has just toggled it, and re-expanding it
/// here would make collapsing impossible.
pub(super) fn expand_ancestors(
    expanded: &mut std::collections::HashSet<PathBuf>,
    path: &std::path::Path,
) {
    for ancestor in path.ancestors().skip(1) {
        expanded.insert(ancestor.to_path_buf());
    }
}

/// Reveal `path` and open it too: used when the tree is shown, so the
/// current folder's subfolders are visible as before.
pub(super) fn expand_through(
    expanded: &mut std::collections::HashSet<PathBuf>,
    path: &std::path::Path,
) {
    expand_ancestors(expanded, path);
    expanded.insert(path.to_path_buf());
}

/// Lay out `text` on one line, cut to `max_width` with a trailing "…".
fn elided_galley(
    ui: &egui::Ui,
    text: &str,
    font: egui::FontId,
    color: Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width.max(0.0));
    ui.painter().layout_job(job)
}

/// Paint a one-line label left-aligned at `left`, vertically centred in
/// `row`, elided at the row's right edge.
fn paint_row_label(
    ui: &egui::Ui,
    row: egui::Rect,
    left: f32,
    text: &str,
    size: f32,
    color: Color32,
) {
    let galley = elided_galley(
        ui,
        text,
        egui::FontId::proportional(size),
        color,
        row.right() - left - 4.0,
    );
    let pos = egui::pos2(left, row.center().y - galley.size().y / 2.0);
    ui.painter().galley(pos, galley, color);
}

/// The keyboard focus ring for a painter-drawn sidebar row.
fn paint_focus_ring(ui: &egui::Ui, response: &egui::Response) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect.shrink(1.0),
            CornerRadius::same(2),
            ui.visuals().selection.stroke,
            egui::StrokeKind::Inside,
        );
    }
}

/// A favorite's tooltip: its path, plus the Cmd+digit jump when it has a slot.
fn favorite_tooltip(path: &std::path::Path, slot: Option<u8>) -> String {
    match slot {
        Some(n) => format!("{}  (Cmd+{n})", path.display()),
        None => path.display().to_string(),
    }
}

/// The subfolder count drawn inside a tree folder icon; capped so it fits.
fn folder_count_label(count: usize) -> String {
    if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    }
}

/// Folder icon outline and count colours from the theme, so they follow the
/// light, dark and high-contrast palettes.
const fn tree_icon_colors(t: &ThemeColors, is_current: bool) -> (Color32, Color32) {
    if is_current {
        (t.accent, t.text_primary)
    } else {
        (t.accent_warning, t.text_secondary)
    }
}

/// Remember the folder the tree last showed as active; true when it changed
/// (or on first sight), so the tree should reveal and scroll to it.
fn note_active_path(last: &mut Option<PathBuf>, active: &std::path::Path) -> bool {
    if last.as_deref() == Some(active) {
        return false;
    }
    *last = Some(active.to_path_buf());
    true
}

/// Guide lines for a row whose ancestors' "has a later sibling" flags are
/// `continues` (outermost first, the row's own flag last): the columns that
/// run the full row height, and whether the row's own connector continues
/// below it to a later sibling.
fn guide_lines(continues: &[bool]) -> (Vec<usize>, bool) {
    let Some((own, ancestors)) = continues.split_last() else {
        return (Vec::new(), false);
    };
    let columns = ancestors
        .iter()
        .enumerate()
        .filter_map(|(column, more)| more.then_some(column))
        .collect();
    (columns, *own)
}

/// Pixels between tree levels.
const TREE_INDENT: f32 = 16.0;
/// Room for the disclosure triangle ahead of each folder icon.
const DISCLOSURE_WIDTH: f32 = 10.0;

/// State threaded through the tree's recursive walk.
pub(super) fn scroll_tree_during_drag(
    ui: &egui::Ui,
    output: &egui::scroll_area::ScrollAreaOutput<()>,
) {
    if egui::Popup::is_any_open(ui.ctx()) {
        return;
    }
    let Some((pointer, dt)) = ui.input(|input| {
        input
            .pointer
            .hover_pos()
            .filter(|_| input.pointer.primary_down())
            .map(|pointer| (pointer, input.stable_dt.clamp(1.0 / 120.0, 1.0 / 20.0)))
    }) else {
        return;
    };
    let viewport = output.inner_rect;
    if !viewport.contains(pointer) {
        return;
    }
    let velocity = crate::operation_view::edge_autoscroll_velocity(
        pointer.y,
        viewport.top(),
        viewport.bottom(),
        44.0,
        640.0,
    );
    let mut state = output.state;
    let bottom = (output.content_size.y - viewport.height()).max(0.0);
    let offset = (state.offset.y - velocity * dt).clamp(0.0, bottom);
    if velocity != 0.0 && offset != state.offset.y {
        state.offset.y = offset;
        state.store(ui.ctx(), output.id);
        ui.ctx().request_repaint();
    }
}

fn highlight_sidebar_drop(
    ui: &egui::Ui,
    response: &egui::Response,
    path: &std::path::Path,
    dragged: &[PathBuf],
    theme: &ThemeColors,
) -> bool {
    if dragged.is_empty()
        || !response.contains_pointer()
        || egui::Popup::is_any_open(ui.ctx())
        || !super::file_list::accepts_row_drop(path, dragged)
    {
        return false;
    }
    ui.painter().rect_stroke(
        response.rect,
        CornerRadius::same(2),
        Stroke::new(1.0, theme.accent),
        egui::StrokeKind::Inside,
    );
    true
}

fn copy_folder_menu(ui: &mut egui::Ui, path: &std::path::Path) -> Option<(String, &'static str)> {
    let text = path.to_str();
    if ui
        .add_enabled(text.is_some(), egui::Button::new("Copy folder path"))
        .on_disabled_hover_text("This path cannot be represented as UTF-8.")
        .clicked()
        && let Some(text) = text
    {
        ui.close();
        return Some((text.to_owned(), "folder path"));
    }
    if ui
        .add_enabled(
            path.is_absolute(),
            egui::Button::new("Copy folder file URL"),
        )
        .clicked()
    {
        ui.close();
        return Some((
            crate::clipboard::format(
                &[path.to_path_buf()],
                crate::clipboard::PathStyle::FileUrl,
                None,
            ),
            "folder file URL",
        ));
    }
    None
}

fn transfer_here_menu(ui: &mut egui::Ui) -> Option<TransferKind> {
    for (label, kind) in [
        ("Copy picked items here", TransferKind::Copy),
        ("Move picked items here", TransferKind::Move),
    ] {
        if ui.button(label).on_hover_text("Use the picked items from the active pane and review the transfer before it starts.").clicked() {
            ui.close();
            return Some(kind);
        }
    }
    None
}

struct TreeWalk<'a> {
    t: &'a ThemeColors,
    active_path: &'a std::path::Path,
    show_hidden: bool,
    expanded: &'a mut std::collections::HashSet<PathBuf>,
    cache: &'a mut ChildCache,
    loader: &'a mut ChildLoader,
    ctx: egui::Context,
    /// Per level below the root: whether that ancestor (and, last, the
    /// current row) has a later sibling, so its guide line continues.
    continues: Vec<bool>,
    /// Scroll the active folder's row into view this frame.
    reveal_active: bool,
    folder_open: Option<(PathBuf, crate::workspace::FavoriteTarget)>,
    favorites: &'a [crate::bookmarks::RailRow],
    bookmark_folder: Option<PathBuf>,
    copy_folder: Option<(String, &'static str)>,
    search_folder: Option<PathBuf>,
    find_folder_tabs: Option<PathBuf>,
    transfer_here: Option<(PathBuf, TransferKind)>,
    dragged: &'a [PathBuf],
    drop_target: Option<PathBuf>,
    drop_target_can_expand: bool,
}

impl App {
    /// Render the global tree sidebar. Returns Some(path) if user clicked a folder.
    pub(crate) fn render_global_tree(
        &mut self,
        ui: &mut egui::Ui,
        t: &ThemeColors,
        dragged: &[PathBuf],
    ) -> Option<PathBuf> {
        let active_path = self.ws.active_panel_ref().current_path.clone();
        let show_hidden = self.ws.active_panel_ref().show_hidden();

        // Follow navigation from the panes too: when the active folder
        // changes, open its ancestors and scroll its row into view.
        let last_id = egui::Id::new("tree_last_active_path");
        let mut last = ui
            .data(|d| d.get_temp::<Option<PathBuf>>(last_id))
            .flatten();
        let reveal_active = note_active_path(&mut last, &active_path);
        if reveal_active {
            ui.data_mut(|d| d.insert_temp(last_id, last));
            expand_ancestors(&mut self.tree_expanded, &active_path);
        }

        // Favorites rail: bookmarked directories with their quick-jump slots,
        // above the filesystem tree. Clicking one navigates the active panel.
        let rows = crate::bookmarks::rail_model(
            &self.ws.bookmarks,
            &self.ws.left.current_path,
            &self.ws.right.current_path,
        );
        let mut dragged = dragged;
        if !dragged.is_empty()
            && self.ws.drag_session().is_some()
            && !egui::Popup::is_any_open(ui.ctx())
        {
            let target = ui.add_sized(
                [ui.available_width(), 24.0],
                egui::Label::new("Drop folders to add to Favorites")
                    .truncate()
                    .sense(Sense::hover()),
            );
            if target.contains_pointer() {
                ui.painter().rect_stroke(
                    target.rect,
                    CornerRadius::same(2),
                    Stroke::new(1.0, t.accent),
                    egui::StrokeKind::Inside,
                );
                if ui.input(|input| input.pointer.primary_released()) {
                    self.ws.cancel_drag();
                    let result = if dragged.iter().all(|path| path.is_dir()) {
                        self.ws.bookmark_folders(dragged.iter().cloned())
                    } else {
                        Err("Only folders can be added to Favorites".into())
                    };
                    match result {
                        Ok(_) => ui.ctx().request_repaint(),
                        Err(message) => {
                            self.toast(ui.ctx(), crate::toasts::ToastKind::Error, message, false)
                        }
                    }
                    dragged = &[];
                }
            }
        }
        let mut favorite_drop = None;
        let (mut nav, edit) = Self::render_favorites(ui, t, &rows, dragged, &mut favorite_drop);
        if let Some((path, action)) = edit {
            match action {
                FavoriteAction::Reorder { target, after } => {
                    match self.ws.reorder_favorite(&path, &target, after) {
                        Ok(true) => ui.ctx().request_repaint(),
                        Ok(false) => {}
                        Err(message) => {
                            self.toast(ui.ctx(), crate::toasts::ToastKind::Error, message, false)
                        }
                    }
                }
                FavoriteAction::Transfer(kind) => self.ws.request_transfer_to_folder(kind, path),
                FavoriteAction::Search => self.open_find_at(ui.ctx(), path),
                FavoriteAction::FindTabs => self.show_tabs_for_folder(ui.ctx(), path),
                FavoriteAction::Copy(text, label) => self.write_clipboard(&text, label, ui.ctx()),
                FavoriteAction::Sort(order) => {
                    let _ = self.ws.sort_favorites(order);
                }
                FavoriteAction::Edit(edit) => self.ws.edit_favorite(&path, edit),
                FavoriteAction::Open(target) => {
                    let destination = match target {
                        crate::workspace::FavoriteTarget::OtherPanel => {
                            Some(self.ws.active.other())
                        }
                        crate::workspace::FavoriteTarget::CurrentPanel
                        | crate::workspace::FavoriteTarget::NewTab => Some(self.ws.active),
                        crate::workspace::FavoriteTarget::BackgroundTab => None,
                    };
                    if self.ws.open_favorite(&path, target) {
                        if destination.is_some_and(|side| {
                            super::update::pane_tool_covers(&self.ui.tools, side)
                        }) {
                            self.ui.tools = super::ui_state::PaneTools::default();
                        }
                        ui.ctx().request_repaint();
                    } else {
                        self.toast(
                            ui.ctx(),
                            crate::toasts::ToastKind::Info,
                            "Could not open favorite: finish pending operations or free a tab slot",
                            false,
                        );
                    }
                }
            }
        }

        let root = PathBuf::from("/");
        self.tree_child_loader.poll(&mut self.tree_children_cache);
        let mut walk = TreeWalk {
            t,
            active_path: &active_path,
            show_hidden,
            expanded: &mut self.tree_expanded,
            cache: &mut self.tree_children_cache,
            loader: &mut self.tree_child_loader,
            ctx: ui.ctx().clone(),
            continues: Vec::new(),
            reveal_active,
            folder_open: None,
            favorites: &rows,
            bookmark_folder: None,
            copy_folder: None,
            search_folder: None,
            find_folder_tabs: None,
            transfer_here: None,
            dragged,
            drop_target: favorite_drop,
            drop_target_can_expand: false,
        };
        let tree_nav = Self::render_tree_node_recursive(ui, &root, &mut walk);
        let TreeWalk {
            folder_open,
            bookmark_folder,
            copy_folder,
            search_folder,
            find_folder_tabs,
            transfer_here,
            drop_target,
            drop_target_can_expand,
            ..
        } = walk;
        if let Some((path, target)) = folder_open {
            use crate::workspace::FavoriteTarget;
            let side = self.ws.active;
            if self.ws.open_folder_at(side, &path, target) {
                let destination = match target {
                    FavoriteTarget::OtherPanel => Some(side.other()),
                    FavoriteTarget::CurrentPanel | FavoriteTarget::NewTab => Some(side),
                    FavoriteTarget::BackgroundTab => None,
                };
                if destination
                    .is_some_and(|side| super::update::pane_tool_covers(&self.ui.tools, side))
                {
                    self.ui.tools = super::ui_state::PaneTools::default();
                }
                ui.ctx().request_repaint();
            } else {
                self.toast(
                    ui.ctx(),
                    crate::toasts::ToastKind::Info,
                    "Could not open folder: finish pending operations or free a tab slot",
                    false,
                );
            }
        }
        if let Some(path) = bookmark_folder {
            match self.ws.bookmark_folder(path) {
                Ok(0) => {}
                Ok(_) => ui.ctx().request_repaint(),
                Err(message) => {
                    self.toast(ui.ctx(), crate::toasts::ToastKind::Error, message, false)
                }
            }
        }
        if let Some((text, label)) = copy_folder {
            self.write_clipboard(&text, label, ui.ctx());
        }
        if let Some(path) = find_folder_tabs {
            self.show_tabs_for_folder(ui.ctx(), path);
        }
        if let Some(path) = search_folder {
            self.open_find_at(ui.ctx(), path);
        }
        if let Some((path, kind)) = transfer_here {
            self.ws.request_transfer_to_folder(kind, path);
        }
        let hover_id = egui::Id::new("tree-drag-expand");
        let expanding = drop_target
            .as_ref()
            .filter(|_| drop_target_can_expand && ui.input(|input| input.pointer.primary_down()));
        if let Some(path) = expanding {
            const EXPAND_DELAY: f64 = 0.65;
            let now = ui.input(|input| input.time);
            let start = ui.ctx().data_mut(|data| {
                let start = data
                    .get_temp::<(PathBuf, f64)>(hover_id)
                    .filter(|(previous, _)| previous == path)
                    .map_or(now, |(_, start)| start);
                data.insert_temp(hover_id, (path.clone(), start));
                start
            });
            let remaining = EXPAND_DELAY - (now - start);
            if remaining > 0.0 {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs_f64(remaining));
            } else {
                self.tree_expanded.insert(path.clone());
                ui.ctx().request_repaint();
            }
        } else {
            ui.ctx()
                .data_mut(|data| data.remove::<(PathBuf, f64)>(hover_id));
        }

        if let Some(path) = drop_target
            && let Some(source) = self.ws.drag_session().map(|drag| drag.source)
        {
            if ui.input(|input| input.pointer.primary_released()) && !path.is_dir() {
                self.ws.cancel_drag();
                self.toast(
                    ui.ctx(),
                    crate::toasts::ToastKind::Info,
                    "The destination folder is unavailable",
                    false,
                );
            } else {
                let panel = match source {
                    ActivePanel::Left => &mut self.ws.left,
                    ActivePanel::Right => &mut self.ws.right,
                };
                panel.drag.set_drop_target(path);
            }
        }
        nav = nav.or(tree_nav);
        nav
    }

    /// Draw the Favorites rail from a pure [`rail_model`](crate::bookmarks::rail_model)
    /// row list. Returns the path of a clicked favorite and the edit chosen
    /// from a row's context menu, if any.
    fn render_favorites(
        ui: &mut egui::Ui,
        t: &ThemeColors,
        rows: &[crate::bookmarks::RailRow],
        dragged: &[PathBuf],
        drop_target: &mut Option<PathBuf>,
    ) -> (Option<PathBuf>, Option<(PathBuf, FavoriteAction)>) {
        if rows.is_empty() {
            return (None, None);
        }
        let mut nav = None;
        let mut edit = None;
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("FAVORITES")
                .size(9.0)
                .color(t.text_muted),
        );
        let full_w = ui.available_width();
        let last = rows.len() - 1;
        for (index, row) in rows.iter().enumerate() {
            let (rect, resp) =
                ui.allocate_exact_size(Vec2::new(full_w, 22.0), Sense::click_and_drag());
            if row.is_current {
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::same(2),
                    t.bg_selected.linear_multiply(0.25),
                );
            } else if resp.hovered() {
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::same(2),
                    t.bg_hover.linear_multiply(0.3),
                );
            }
            if rows.len() > 1 && dragged.is_empty() && !egui::Popup::is_any_open(ui.ctx()) {
                resp.dnd_set_drag_payload(FavoriteDrag(row.path.clone()));
                if let Some(source) = resp.dnd_hover_payload::<FavoriteDrag>()
                    && source.0 != row.path
                    && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
                {
                    let after = pos.y >= rect.center().y;
                    let y = if after { rect.bottom() } else { rect.top() };
                    ui.painter()
                        .hline(rect.x_range(), y, Stroke::new(2.0, t.accent));
                    if let Some(source) = resp.dnd_release_payload::<FavoriteDrag>() {
                        edit = Some((
                            source.0.clone(),
                            FavoriteAction::Reorder {
                                target: row.path.clone(),
                                after,
                            },
                        ));
                    }
                }
            }
            if highlight_sidebar_drop(ui, &resp, &row.path, dragged, t) {
                *drop_target = Some(row.path.clone());
            }
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| {
                data.insert_temp(egui::Id::new(("favorite-row", &row.path)), rect)
            });
            paint_focus_ring(ui, &resp);
            let mut x = rect.left() + 6.0;
            // Slot digit (fixed-width gutter so names align with/without a slot).
            let slot_text = row.slot.map(|n| n.to_string()).unwrap_or_default();
            ui.painter().text(
                egui::pos2(x, rect.center().y),
                egui::Align2::LEFT_CENTER,
                &slot_text,
                egui::FontId::proportional(11.0),
                t.accent,
            );
            x += 14.0;
            let name_color = if row.is_current {
                t.text_primary
            } else {
                t.text_secondary
            };
            paint_row_label(ui, rect, x, &row.name, 12.0, name_color);
            resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &row.name)
            });
            if super::background_tab_clicked(&resp) {
                edit = Some((
                    row.path.clone(),
                    FavoriteAction::Open(crate::workspace::FavoriteTarget::BackgroundTab),
                ));
            } else if resp.clicked() {
                nav = Some(row.path.clone());
            }
            let resp = resp.on_hover_text(favorite_tooltip(&row.path, row.slot));
            egui::Popup::context_menu(&resp)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    use crate::workspace::{FavoriteEdit, FavoriteTarget};
                    for (label, target) in [
                        ("Open in other panel", FavoriteTarget::OtherPanel),
                        ("Open in new tab", FavoriteTarget::NewTab),
                        ("Open in background tab", FavoriteTarget::BackgroundTab),
                    ] {
                        let response = ui.button(label);
                        #[cfg(any(test, feature = "visual-qa"))]
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(
                                egui::Id::new(("favorite-open", &row.path, label)),
                                response.rect,
                            )
                        });
                        if response.clicked() {
                            edit = Some((row.path.clone(), FavoriteAction::Open(target)));
                            ui.close();
                        }
                    }
                    ui.separator();
                    if ui.button("Search in this folder").clicked() {
                        edit = Some((row.path.clone(), FavoriteAction::Search));
                        ui.close();
                    }
                    if ui.button("Find tabs for this folder").clicked() {
                        edit = Some((row.path.clone(), FavoriteAction::FindTabs));
                        ui.close();
                    }
                    if let Some(kind) = transfer_here_menu(ui) {
                        edit = Some((row.path.clone(), FavoriteAction::Transfer(kind)));
                    }
                    if let Some((text, label)) = copy_folder_menu(ui, &row.path) {
                        edit = Some((row.path.clone(), FavoriteAction::Copy(text, label)));
                    }
                    ui.separator();
                    ui.label("Favorite name");
                    let draft_id = egui::Id::new(("favorite-name-draft", &row.path));
                    let frame = ui.ctx().cumulative_frame_nr();
                    let (last_frame, mut draft) = ui
                        .ctx()
                        .data_mut(|data| data.get_temp::<(u64, String)>(draft_id))
                        .unwrap_or((frame, row.name.clone()));
                    if frame > last_frame.saturating_add(1) {
                        draft.clone_from(&row.name);
                    }
                    let input = ui.add(
                        egui::TextEdit::singleline(&mut draft)
                            .char_limit(256)
                            .desired_width(220.0),
                    );
                    input.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::TextEdit,
                            input.enabled(),
                            "Favorite display name",
                        )
                    });
                    #[cfg(any(test, feature = "visual-qa"))]
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(
                            egui::Id::new(("favorite-name-input", &row.path)),
                            input.rect,
                        )
                    });
                    let valid = crate::bookmarks::valid_name(&draft);
                    let save = ui.add_enabled(
                        valid && draft.trim() != row.name,
                        egui::Button::new("Save favorite name"),
                    );
                    #[cfg(any(test, feature = "visual-qa"))]
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(
                            egui::Id::new(("favorite-name-save", &row.path)),
                            save.rect,
                        )
                    });
                    if !valid {
                        ui.small("Use 1–256 characters without control characters.");
                    }
                    ui.ctx()
                        .data_mut(|data| data.insert_temp(draft_id, (frame, draft.clone())));
                    if valid
                        && draft.trim() != row.name
                        && (save.clicked()
                            || (input.lost_focus()
                                && ui.input(|input| input.key_pressed(egui::Key::Enter))))
                    {
                        edit = Some((
                            row.path.clone(),
                            FavoriteAction::Edit(FavoriteEdit::Rename(draft)),
                        ));
                        ui.close();
                    }
                    ui.separator();
                    ui.label("Quick-jump slot (replaces its current assignment)");
                    ui.horizontal(|ui| {
                        for slot in 1..=crate::bookmarks::MAX_SLOT {
                            let response = ui
                                .selectable_label(row.slot == Some(slot), slot.to_string())
                                .on_hover_text(format!(
                                    "Assign Cmd+{slot} to {}",
                                    row.path.display()
                                ));
                            #[cfg(any(test, feature = "visual-qa"))]
                            ui.ctx().data_mut(|data| {
                                data.insert_temp(
                                    egui::Id::new(("favorite-slot", &row.path, slot)),
                                    response.rect,
                                )
                            });
                            if response.clicked() {
                                edit = Some((
                                    row.path.clone(),
                                    FavoriteAction::Edit(FavoriteEdit::AssignSlot(slot)),
                                ));
                                ui.close();
                            }
                        }
                    });
                    ui.separator();
                    let sort_menu = ui.menu_button("Sort all Favorites", |ui| {
                        use crate::bookmarks::FavoriteOrder;
                        for (label, order) in [
                            ("By name", FavoriteOrder::Name),
                            ("By path", FavoriteOrder::Path),
                            ("By quick-jump slot", FavoriteOrder::Slot),
                        ] {
                            let response = ui.button(label);
                            #[cfg(any(test, feature = "visual-qa"))]
                            ui.ctx().data_mut(|data| {
                                data.insert_temp(
                                    egui::Id::new(("favorite-sort", &row.path, order)),
                                    response.rect,
                                )
                            });
                            if response.clicked() {
                                edit = Some((row.path.clone(), FavoriteAction::Sort(order)));
                                ui.close();
                            }
                        }
                    });
                    #[cfg(any(test, feature = "visual-qa"))]
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(
                            egui::Id::new(("favorite-sort-menu", &row.path)),
                            sort_menu.response.rect,
                        )
                    });
                    #[cfg(not(any(test, feature = "visual-qa")))]
                    let _ = sort_menu;
                    let items = [
                        ("Move up", FavoriteEdit::MoveUp, index > 0),
                        ("Move down", FavoriteEdit::MoveDown, index < last),
                        (
                            "Clear quick-jump slot",
                            FavoriteEdit::ClearSlot,
                            row.slot.is_some(),
                        ),
                        ("Remove from Favorites", FavoriteEdit::Remove, true),
                    ];
                    for (label, choice, enabled) in items {
                        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                            edit = Some((row.path.clone(), FavoriteAction::Edit(choice)));
                            ui.close();
                        }
                    }
                });
        }
        ui.add_space(6.0);
        (nav, edit)
    }

    fn render_tree_node_recursive(
        ui: &mut egui::Ui,
        path: &std::path::Path,
        walk: &mut TreeWalk<'_>,
    ) -> Option<PathBuf> {
        let depth = walk.continues.len();
        let is_expanded = walk.expanded.contains(path);
        let is_current = walk.active_path == path;
        let row_h = 22.0;
        let full_w = ui.available_width();
        let (row_rect, row_resp) = ui.allocate_exact_size(Vec2::new(full_w, row_h), Sense::click());
        if is_current && walk.reveal_active {
            ui.scroll_to_rect(row_rect, None);
        }

        // A row scrolled out of view keeps its layout slot but is neither
        // painted nor clickable, and needs its children only to lay out
        // an expanded subtree: no folder read or count for it.
        if !ui.is_rect_visible(row_rect) {
            if !is_expanded {
                return None;
            }
            let subdirs =
                cached_children(walk.cache, walk.loader, path, walk.show_hidden, &walk.ctx)?;
            return Self::render_tree_children(ui, &subdirs, walk);
        }

        let mut nav = None;
        let t = walk.t;
        let subdirs = cached_children(walk.cache, walk.loader, path, walk.show_hidden, &walk.ctx);
        let loading = subdirs.is_none();
        let has_children = subdirs
            .as_ref()
            .is_some_and(|children| !children.is_empty());

        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "/".to_string());

        let indent = depth as f32 * TREE_INDENT;

        // Highlight current directory
        if is_current {
            ui.painter().rect_filled(
                row_rect,
                CornerRadius::same(2),
                t.bg_selected.linear_multiply(0.25),
            );
        }
        if row_resp.hovered() && !is_current {
            ui.painter().rect_filled(
                row_rect,
                CornerRadius::same(2),
                t.bg_hover.linear_multiply(0.3),
            );
        }
        if highlight_sidebar_drop(ui, &row_resp, path, walk.dragged, t) {
            walk.drop_target = Some(path.to_path_buf());
            walk.drop_target_can_expand = has_children && !is_expanded;
        }
        paint_focus_ring(ui, &row_resp);

        // Tree guide lines: an ancestor's column runs on only while that
        // ancestor has a later sibling, so lines stop at last children.
        if depth > 0 {
            let line_color = t.text_muted.linear_multiply(0.25);
            let stroke = Stroke::new(1.0_f32, line_color);
            let p = ui.painter();
            let column_x = |column: usize| row_rect.left() + column as f32 * TREE_INDENT + 9.0;
            let (full_columns, own_continues) = guide_lines(&walk.continues);
            for column in full_columns {
                let lx = column_x(column);
                p.line_segment(
                    [
                        egui::pos2(lx, row_rect.top()),
                        egui::pos2(lx, row_rect.bottom()),
                    ],
                    stroke,
                );
            }

            let lx = column_x(depth - 1);
            let cy = row_rect.center().y;
            let own_bottom = if own_continues { row_rect.bottom() } else { cy };
            p.line_segment(
                [egui::pos2(lx, row_rect.top()), egui::pos2(lx, own_bottom)],
                stroke,
            );
            // The branch meets the disclosure triangle, or the folder icon
            // of a row without one.
            let branch_end = if has_children {
                row_rect.left() + indent + 4.0 + 2.0
            } else {
                row_rect.left() + indent + 4.0 + DISCLOSURE_WIDTH - 2.0
            };
            p.line_segment([egui::pos2(lx, cy), egui::pos2(branch_end, cy)], stroke);
        }

        // Disclosure triangle: points right when collapsed, down when open.
        let disclosure_left = row_rect.left() + indent + 4.0;
        if has_children {
            let center = egui::pos2(disclosure_left + 4.0, row_rect.center().y);
            let points = if is_expanded {
                vec![
                    center + egui::vec2(-3.5, -2.0),
                    center + egui::vec2(3.5, -2.0),
                    center + egui::vec2(0.0, 2.5),
                ]
            } else {
                vec![
                    center + egui::vec2(-2.0, -3.5),
                    center + egui::vec2(2.5, 0.0),
                    center + egui::vec2(-2.0, 3.5),
                ]
            };
            ui.painter().add(egui::Shape::convex_polygon(
                points,
                t.text_muted,
                Stroke::NONE,
            ));
        }

        // Folder icon with subdir count
        let text_left = disclosure_left + DISCLOSURE_WIDTH;
        {
            let p = ui.painter();
            let (color, count_color) = tree_icon_colors(t, is_current);
            let s = Stroke::new(1.0_f32, color);
            let ix = text_left;
            let iy = row_rect.center().y - 7.0;
            let iw = 16.0;
            let ih = 13.0;
            let tw = iw * 0.35;
            let th = 3.0;

            let tab = [
                egui::pos2(ix + 0.5, iy + th),
                egui::pos2(ix + 0.5, iy + 0.5),
                egui::pos2(ix + tw, iy + 0.5),
                egui::pos2(ix + tw + 1.5, iy + th),
            ];
            for i in 0..tab.len() - 1 {
                p.line_segment([tab[i], tab[i + 1]], s);
            }

            let body = egui::Rect::from_min_size(
                egui::pos2(ix + 0.5, iy + th),
                egui::vec2(iw - 1.0, ih - th - 0.5),
            );
            p.rect_stroke(body, CornerRadius::ZERO, s, egui::StrokeKind::Outside);

            let child_count = subdirs.as_ref().map_or(0, |children| children.len());
            if loading || child_count > 0 {
                p.text(
                    body.center(),
                    egui::Align2::CENTER_CENTER,
                    if loading {
                        "…".to_string()
                    } else {
                        folder_count_label(child_count)
                    },
                    egui::FontId::proportional(7.0),
                    count_color,
                );
            }
        }

        let name_left = text_left + 19.0;
        let name_color = if is_current {
            t.accent
        } else {
            t.text_secondary
        };
        paint_row_label(ui, row_rect, name_left, &name, 12.0, name_color);

        row_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &name)
        });
        ui.ctx().accesskit_node_builder(row_resp.id, |node| {
            node.set_role(egui::accesskit::Role::TreeItem);
            node.set_selected(is_current);
            if has_children {
                node.set_expanded(is_expanded);
            }
        });

        if super::background_tab_clicked(&row_resp) {
            walk.folder_open = Some((
                path.to_path_buf(),
                crate::workspace::FavoriteTarget::BackgroundTab,
            ));
        } else if row_resp.clicked() {
            toggle_tree_node(
                walk.expanded,
                walk.cache,
                path,
                walk.show_hidden,
                has_children,
            );
            nav = Some(path.to_path_buf());
        }
        row_resp
            .on_hover_text(format!(
                "{}\nMiddle-click to open in a background tab",
                path.display()
            ))
            .context_menu(|ui| {
                use crate::workspace::FavoriteTarget;
                for (label, target) in [
                    ("Open in new tab", FavoriteTarget::NewTab),
                    ("Open in background tab", FavoriteTarget::BackgroundTab),
                    ("Open in other panel", FavoriteTarget::OtherPanel),
                ] {
                    if ui.button(label).clicked() {
                        walk.folder_open = Some((path.to_path_buf(), target));
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button("Search in this folder").clicked() {
                    walk.search_folder = Some(path.to_path_buf());
                    ui.close();
                }
                if ui.button("Find tabs for this folder").clicked() {
                    walk.find_folder_tabs = Some(path.to_path_buf());
                    ui.close();
                }
                if let Some(kind) = transfer_here_menu(ui) {
                    walk.transfer_here = Some((path.to_path_buf(), kind));
                }
                walk.copy_folder = copy_folder_menu(ui, path).or(walk.copy_folder.take());
                ui.separator();
                let bookmarked = walk.favorites.iter().any(|row| row.path == path);
                if ui
                    .add_enabled(!bookmarked, egui::Button::new("Add to Favorites"))
                    .on_disabled_hover_text("This folder is already in Favorites.")
                    .clicked()
                {
                    walk.bookmark_folder = Some(path.to_path_buf());
                    ui.close();
                }
            });

        // Render children if expanded
        if is_expanded && let Some(subdirs) = subdirs {
            nav = Self::render_tree_children(ui, &subdirs, walk).or(nav);
        }

        nav
    }

    /// Render `children` one level deeper, tracking which of them has a
    /// later sibling for the guide lines. Returns a clicked folder, if any.
    fn render_tree_children(
        ui: &mut egui::Ui,
        children: &[PathBuf],
        walk: &mut TreeWalk<'_>,
    ) -> Option<PathBuf> {
        let mut nav = None;
        for (index, child) in children.iter().enumerate() {
            walk.continues.push(index + 1 < children.len());
            if let Some(child_nav) = Self::render_tree_node_recursive(ui, child, walk) {
                nav = Some(child_nav);
            }
            walk.continues.pop();
        }
        nav
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favorite_name_field_keeps_its_menu_open_and_saves_only_the_bound_label() {
        let ctx = egui::Context::default();
        let path = PathBuf::from("/fixture/folder");
        let rows = vec![crate::bookmarks::RailRow {
            name: "Folder".into(),
            path: path.clone(),
            slot: Some(3),
            is_current: false,
        }];
        let edits = std::cell::RefCell::new(Vec::new());
        let navigations = std::cell::RefCell::new(Vec::new());
        let frame = |events| {
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let (nav, edit) =
                        App::render_favorites(ui, &ThemeColors::dark(), &rows, &[], &mut None);
                    if let Some(edit) = edit {
                        edits.borrow_mut().push(edit);
                    }
                    if let Some(nav) = nav {
                        navigations.borrow_mut().push(nav);
                    }
                },
            ));
        };
        let click = |id, button| {
            let rect = ctx.data(|data| data.get_temp::<egui::Rect>(id)).unwrap();
            for phase in 0..3 {
                let mut events = vec![egui::Event::PointerMoved(rect.center())];
                if phase > 0 {
                    events.push(egui::Event::PointerButton {
                        pos: rect.center(),
                        button,
                        pressed: phase == 1,
                        modifiers: Default::default(),
                    });
                }
                frame(events);
            }
        };
        frame(Vec::new());
        click(
            egui::Id::new(("favorite-row", &path)),
            egui::PointerButton::Secondary,
        );
        frame(Vec::new());
        frame(Vec::new());
        assert!(egui::Popup::is_any_open(&ctx));
        click(
            egui::Id::new(("favorite-name-input", &path)),
            egui::PointerButton::Primary,
        );
        assert!(
            egui::Popup::is_any_open(&ctx),
            "focusing the editor must not close its menu"
        );
        assert!(ctx.egui_wants_keyboard_input());
        frame(vec![egui::Event::Key {
            key: egui::Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers {
                command: true,
                mac_cmd: true,
                ctrl: true,
                ..Default::default()
            },
        }]);
        frame(vec![egui::Event::Text("Проект UI".into())]);
        assert!(edits.borrow().is_empty());
        click(
            egui::Id::new(("favorite-name-save", &path)),
            egui::PointerButton::Primary,
        );
        frame(Vec::new());
        assert_eq!(
            *edits.borrow(),
            vec![(
                path,
                FavoriteAction::Edit(crate::workspace::FavoriteEdit::Rename("Проект UI".into()))
            )]
        );
        assert!(navigations.borrow().is_empty());
        assert!(!egui::Popup::is_any_open(&ctx));
    }

    #[test]
    fn favorite_sort_submenu_dispatches_the_explicit_order_without_navigation() {
        let ctx = egui::Context::default();
        let path = PathBuf::from("/fixture/folder");
        let rows = vec![crate::bookmarks::RailRow {
            name: "Folder".into(),
            path: path.clone(),
            slot: Some(3),
            is_current: false,
        }];
        let edits = std::cell::RefCell::new(Vec::new());
        let navigations = std::cell::RefCell::new(Vec::new());
        let frame = |events| {
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let (nav, edit) =
                        App::render_favorites(ui, &ThemeColors::dark(), &rows, &[], &mut None);
                    if let Some(edit) = edit {
                        edits.borrow_mut().push(edit);
                    }
                    if let Some(nav) = nav {
                        navigations.borrow_mut().push(nav);
                    }
                },
            ));
        };
        let click = |id, button| {
            let rect = ctx.data(|data| data.get_temp::<egui::Rect>(id)).unwrap();
            for phase in 0..3 {
                let mut events = vec![egui::Event::PointerMoved(rect.center())];
                if phase > 0 {
                    events.push(egui::Event::PointerButton {
                        pos: rect.center(),
                        button,
                        pressed: phase == 1,
                        modifiers: Default::default(),
                    });
                }
                frame(events);
            }
        };
        frame(Vec::new());
        click(
            egui::Id::new(("favorite-row", &path)),
            egui::PointerButton::Secondary,
        );
        frame(Vec::new());
        frame(Vec::new());
        assert!(egui::Popup::is_any_open(&ctx));
        click(
            egui::Id::new(("favorite-sort-menu", &path)),
            egui::PointerButton::Primary,
        );
        frame(Vec::new());
        frame(Vec::new());
        click(
            egui::Id::new((
                "favorite-sort",
                &path,
                crate::bookmarks::FavoriteOrder::Name,
            )),
            egui::PointerButton::Primary,
        );
        frame(Vec::new());
        assert_eq!(
            *edits.borrow(),
            vec![(
                path,
                FavoriteAction::Sort(crate::bookmarks::FavoriteOrder::Name)
            )]
        );
        assert!(navigations.borrow().is_empty());
    }

    #[test]
    fn favorite_tab_gestures_preserve_active_navigation() {
        for (button, modifiers, opens_tab) in [
            (egui::PointerButton::Middle, egui::Modifiers::NONE, true),
            (egui::PointerButton::Primary, egui::Modifiers::COMMAND, true),
            (egui::PointerButton::Primary, egui::Modifiers::NONE, false),
        ] {
            check_favorite_tab_gesture(button, modifiers, opens_tab);
        }
    }

    fn check_favorite_tab_gesture(
        button: egui::PointerButton,
        modifiers: egui::Modifiers,
        opens_tab: bool,
    ) {
        let ctx = egui::Context::default();
        let path = PathBuf::from("/fixture/favorite");
        let rows = vec![crate::bookmarks::RailRow {
            name: "Pinned".into(),
            path: path.clone(),
            slot: Some(2),
            is_current: false,
        }];
        let actions = std::cell::RefCell::new(Vec::new());
        let navs = std::cell::RefCell::new(Vec::new());
        let frame = |events| {
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let (nav, action) = egui::ScrollArea::both()
                        .show(ui, |ui| {
                            App::render_favorites(ui, &ThemeColors::dark(), &rows, &[], &mut None)
                        })
                        .inner;
                    if let Some(nav) = nav {
                        navs.borrow_mut().push(nav);
                    }
                    if let Some(action) = action {
                        actions.borrow_mut().push(action);
                    }
                },
            ))
        };
        frame(Vec::new());
        let rect = ctx
            .data(|data| data.get_temp::<egui::Rect>(egui::Id::new(("favorite-row", &path))))
            .unwrap();
        for phase in 0..3 {
            let mut events = vec![
                egui::Event::ModifiersChanged(modifiers),
                egui::Event::PointerMoved(rect.center()),
            ];
            if phase > 0 {
                events.push(egui::Event::PointerButton {
                    pos: rect.center(),
                    button,
                    pressed: phase == 1,
                    modifiers,
                });
            }
            frame(events);
        }
        if opens_tab {
            assert!(navs.borrow().is_empty());
            assert_eq!(
                *actions.borrow(),
                vec![(
                    path,
                    FavoriteAction::Open(crate::workspace::FavoriteTarget::BackgroundTab)
                )]
            );
        } else {
            assert_eq!(*navs.borrow(), vec![path]);
            assert!(actions.borrow().is_empty());
        }
        assert!(!egui::Popup::is_any_open(&ctx));
    }

    #[test]
    fn clicking_an_expanded_node_collapses_it_and_it_stays_collapsed() {
        let path = PathBuf::from("/a/b");
        let mut expanded = std::collections::HashSet::from([
            PathBuf::from("/"),
            PathBuf::from("/a"),
            path.clone(),
        ]);
        let mut cache = ChildCache::new();
        toggle_tree_node(&mut expanded, &mut cache, &path, false, true);
        // The caller then reveals the navigated path.
        expand_ancestors(&mut expanded, &path);
        assert!(!expanded.contains(&path));
        assert!(expanded.contains(&PathBuf::from("/a")));

        toggle_tree_node(&mut expanded, &mut cache, &path, false, true);
        expand_ancestors(&mut expanded, &path);
        assert!(expanded.contains(&path));
    }

    #[test]
    fn showing_the_tree_opens_the_current_folder() {
        let path = PathBuf::from("/a/b");
        let mut expanded = std::collections::HashSet::new();
        expand_through(&mut expanded, &path);
        assert!(expanded.contains(&path));
        assert!(expanded.contains(&PathBuf::from("/a")));
        assert!(expanded.contains(&PathBuf::from("/")));
    }

    #[test]
    fn clicking_a_node_rereads_its_children() {
        let path = PathBuf::from("/outside/panes");
        let mut expanded = std::collections::HashSet::new();
        let mut cache = ChildCache::new();
        cache_children(
            &mut cache,
            child_cache_key(&path, false),
            ChildCacheEntry::Ready(TreeChildren::from(vec![PathBuf::from(
                "/outside/panes/stale",
            )])),
        );
        toggle_tree_node(&mut expanded, &mut cache, &path, false, false);
        assert!(!cache.contains_key(&child_cache_key(&path, false)));
        assert!(expanded.is_empty());
    }

    #[test]
    fn cached_children_are_shared_not_reread() {
        let temp = crate::testutil::TempDir::new();
        std::fs::create_dir(temp.path().join("sub")).expect("create sub");
        let mut cache = ChildCache::new();
        let mut loader = ChildLoader::default();
        let ctx = egui::Context::default();
        assert!(cached_children(&mut cache, &mut loader, temp.path(), false, &ctx).is_none());
        let first = loop {
            loader.poll(&mut cache);
            if let Some(children) =
                cached_children(&mut cache, &mut loader, temp.path(), false, &ctx)
            {
                break children;
            }
            std::thread::yield_now();
        };
        assert_eq!(first.len(), 1);
        std::fs::create_dir(temp.path().join("later")).expect("create later");
        let second = cached_children(&mut cache, &mut loader, temp.path(), false, &ctx).unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &second), "served from cache");
        cache.clear();
        assert!(cached_children(&mut cache, &mut loader, temp.path(), false, &ctx).is_none());
    }

    #[test]
    fn offscreen_collapsed_rows_do_not_read_their_folder() {
        let temp = crate::testutil::TempDir::new();
        let root = temp.path().to_path_buf();
        for index in 0..60 {
            std::fs::create_dir(root.join(format!("d{index:02}"))).expect("create dir");
        }
        let mut expanded = std::collections::HashSet::from([root.clone()]);
        let mut cache = ChildCache::new();
        cache_children(
            &mut cache,
            child_cache_key(&root, false),
            ChildCacheEntry::Ready(TreeChildren::from(PanelState::subdirs(&root, false))),
        );
        let mut loader = ChildLoader::default();
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(300.0, 200.0),
            )),
            ..Default::default()
        };
        let t = crate::theme::ThemeColors::for_preferences(
            crate::theme::ThemeMode::Dark,
            crate::accessibility::Preferences::default(),
        );
        crate::testutil::discard_egui_output(ctx.run_ui(input, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                let mut walk = TreeWalk {
                    t: &t,
                    active_path: &root,
                    show_hidden: false,
                    expanded: &mut expanded,
                    cache: &mut cache,
                    loader: &mut loader,
                    ctx: ui.ctx().clone(),
                    continues: Vec::new(),
                    reveal_active: false,
                    folder_open: None,
                    favorites: &[],
                    bookmark_folder: None,
                    copy_folder: None,
                    search_folder: None,
                    find_folder_tabs: None,
                    transfer_here: None,
                    dragged: &[],
                    drop_target: None,
                    drop_target_can_expand: false,
                };
                App::render_tree_node_recursive(ui, &root, &mut walk);
            });
        }));
        assert!(cache.contains_key(&child_cache_key(&root, false)));
        assert!(cache.contains_key(&child_cache_key(&root.join("d00"), false)));
        // 61 rows of 22 px cannot fit in 200 px: the tail is never read.
        assert!(!cache.contains_key(&child_cache_key(&root.join("d59"), false)));
    }

    #[test]
    fn hidden_policy_is_part_of_the_tree_child_cache_key() {
        let path = std::path::Path::new("/tmp/example");
        assert_ne!(child_cache_key(path, false), child_cache_key(path, true));
    }

    #[test]
    fn invalidated_tree_load_cannot_repopulate_the_cache() {
        let key = child_cache_key(std::path::Path::new("/stale"), false);
        let mut cache = ChildCache::from([(key.clone(), ChildCacheEntry::Loading(8))]);
        cache.remove(&key);
        apply_child_load(
            &mut cache,
            ChildLoadResult {
                key: key.clone(),
                ticket: 8,
                children: TreeChildren::from(vec![PathBuf::from("/stale/child")]),
            },
        );
        assert!(!cache.contains_key(&key));
    }

    #[test]
    fn tree_child_cache_is_bounded_under_path_and_policy_churn() {
        let mut cache = std::collections::HashMap::new();
        for index in 0..=TREE_CHILD_CACHE_LIMIT {
            cache_children(
                &mut cache,
                (PathBuf::from(format!("/tmp/{index}")), index % 2 == 0),
                ChildCacheEntry::Ready(TreeChildren::from(Vec::new())),
            );
        }

        assert!(cache.len() <= TREE_CHILD_CACHE_LIMIT);
        assert!(cache.contains_key(&(
            PathBuf::from(format!("/tmp/{TREE_CHILD_CACHE_LIMIT}")),
            TREE_CHILD_CACHE_LIMIT.is_multiple_of(2)
        )));
    }

    #[test]
    fn guide_lines_stop_below_last_children() {
        // Root-level row: only its own connector.
        assert_eq!(guide_lines(&[]), (Vec::new(), false));
        assert_eq!(guide_lines(&[true]), (Vec::new(), true));
        // Under a last child (level 1 has no later sibling) that column is
        // not drawn, while level 2's continues.
        assert_eq!(guide_lines(&[false, true, false]), (vec![1], false));
        assert_eq!(guide_lines(&[true, true, true]), (vec![0, 1], true));
    }

    #[test]
    fn large_subfolder_counts_are_capped_to_fit_the_icon() {
        assert_eq!(folder_count_label(7), "7");
        assert_eq!(folder_count_label(99), "99");
        assert_eq!(folder_count_label(100), "99+");
        assert_eq!(folder_count_label(4_812), "99+");
    }

    #[test]
    fn favorite_tooltips_mention_the_jump_shortcut() {
        let path = std::path::Path::new("/work");
        assert_eq!(favorite_tooltip(path, Some(3)), "/work  (Cmd+3)");
        assert_eq!(favorite_tooltip(path, None), "/work");
    }

    #[test]
    fn the_tree_follows_the_active_folder_once_per_change() {
        let mut last = None;
        assert!(note_active_path(&mut last, std::path::Path::new("/a")));
        assert!(!note_active_path(&mut last, std::path::Path::new("/a")));
        assert!(note_active_path(&mut last, std::path::Path::new("/a/b")));
        assert_eq!(last, Some(PathBuf::from("/a/b")));
    }

    fn contrast(left: Color32, right: Color32) -> f32 {
        let luminance = |color: Color32| {
            let linear = |channel: u8| {
                let value = f32::from(channel) / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(color.r()) + 0.7152 * linear(color.g()) + 0.0722 * linear(color.b())
        };
        let (a, b) = (luminance(left), luminance(right));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn tree_folder_icons_are_legible_in_every_theme() {
        use crate::theme::ThemeMode;
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            for high_contrast in [false, true] {
                let t = ThemeColors::for_preferences(
                    mode,
                    crate::accessibility::Preferences {
                        high_contrast,
                        ..Default::default()
                    },
                );
                for is_current in [false, true] {
                    let (outline, count) = tree_icon_colors(&t, is_current);
                    // The current row sits on a tinted highlight; the
                    // plain sidebar background is the worst case for both.
                    assert!(
                        contrast(outline, t.bg_deep) >= 3.0,
                        "high contrast {high_contrast}, current {is_current}"
                    );
                    assert!(
                        contrast(count, t.bg_deep) >= 4.5,
                        "high contrast {high_contrast}, current {is_current}"
                    );
                }
            }
        }
    }

    #[test]
    fn long_sidebar_names_are_elided_to_the_row() {
        let ctx = egui::Context::default();
        let mut elided = None;
        crate::testutil::discard_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
            let galley = elided_galley(
                ui,
                &"very long folder name ".repeat(20),
                egui::FontId::proportional(12.0),
                Color32::WHITE,
                120.0,
            );
            elided = Some((galley.elided, galley.size().x));
        }));
        let (was_elided, width) = elided.expect("ran");
        assert!(was_elided);
        assert!(width <= 120.0);
    }

    #[test]
    fn tree_rows_publish_name_and_expanded_state() {
        let temp = crate::testutil::TempDir::new();
        let root = temp.path().to_path_buf();
        std::fs::create_dir(root.join("child")).expect("create child");
        let mut expanded = std::collections::HashSet::from([root.clone()]);
        let mut cache = ChildCache::new();
        cache_children(
            &mut cache,
            child_cache_key(&root, false),
            ChildCacheEntry::Ready(TreeChildren::from(vec![root.join("child")])),
        );
        let mut loader = ChildLoader::default();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let t = ThemeColors::dark();
        let output =
            crate::testutil::take_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
                let mut walk = TreeWalk {
                    t: &t,
                    active_path: &root,
                    show_hidden: false,
                    expanded: &mut expanded,
                    cache: &mut cache,
                    loader: &mut loader,
                    ctx: ui.ctx().clone(),
                    continues: Vec::new(),
                    reveal_active: false,
                    folder_open: None,
                    favorites: &[],
                    bookmark_folder: None,
                    copy_folder: None,
                    search_folder: None,
                    find_folder_tabs: None,
                    transfer_here: None,
                    dragged: &[],
                    drop_target: None,
                    drop_target_can_expand: false,
                };
                App::render_tree_node_recursive(ui, &root, &mut walk);
            }));
        let nodes = output
            .platform_output
            .accesskit_update
            .expect("headless AccessKit output")
            .nodes;
        let item = |label: &str| {
            nodes
                .iter()
                .map(|(_, node)| node)
                .find(|node| node.label() == Some(label))
                .unwrap_or_else(|| panic!("no tree item {label:?}"))
        };
        let root_name = root.file_name().expect("named").to_string_lossy();
        let root_item = item(&root_name);
        assert_eq!(root_item.role(), egui::accesskit::Role::TreeItem);
        assert_eq!(root_item.is_expanded(), Some(true));
        assert_eq!(root_item.is_selected(), Some(true));
        assert_eq!(item("child").is_expanded(), None);
    }
}
