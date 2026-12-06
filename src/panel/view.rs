use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

use super::{FacetSet, SortColumn, SortOrder};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BrowserMode {
    #[default]
    List,
    Icons,
    Miller,
}

const DEFAULT_VIEW_MEMORY_CAPACITY: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ViewConfig {
    sort_col: SortColumn,
    sort_order: SortOrder,
    random_order_seed: u64,
    show_hidden: bool,
    folders_first: bool,
    folders_by_name: bool,
    natural_name_sort: bool,
    case_sensitive_name_sort: bool,
    density: crate::density::Density,
    absolute_dates: bool,
    exact_sizes: bool,
    hide_name_extensions: bool,
    names_only: bool,
    pinned_metadata: Option<SortColumn>,
    pinned_size: Option<SortColumn>,
    mode: BrowserMode,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ListingColumnPreset {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(flatten)]
    pub view: ViewConfig,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ColumnPresetDocument {
    format: String,
    version: u32,
    preset: ListingColumnPreset,
}

impl ListingColumnPreset {
    pub(crate) fn export(&self) -> Result<String, String> {
        serde_json::to_string_pretty(&ColumnPresetDocument {
            format: "commander_column_preset".into(),
            version: 1,
            preset: self.clone(),
        })
        .map_err(|error| error.to_string())
    }

    pub(crate) fn import(text: &str) -> Result<Self, String> {
        if text.len() > 4096 {
            return Err("Column preset JSON is limited to 4 KiB".into());
        }
        let document: ColumnPresetDocument = serde_json::from_str(text)
            .map_err(|error| format!("Invalid column preset JSON: {error}"))?;
        if document.format != "commander_column_preset" || document.version != 1 {
            return Err("Unsupported column preset format or version".into());
        }
        let name = document.preset.name.trim();
        if name.chars().count() > 48 || name.chars().any(char::is_control) {
            return Err(
                "Preset names must be at most 48 characters without control characters".into(),
            );
        }
        Ok(Self {
            name: name.to_owned(),
            view: ViewConfig::default().with_listing_columns_from(document.preset.view),
        })
    }

    pub(crate) fn save(slot: &mut Option<Self>, source: ViewConfig) {
        let view = ViewConfig::default().with_listing_columns_from(source);
        match slot {
            Some(preset) => preset.view = view,
            None => {
                *slot = Some(Self {
                    name: String::new(),
                    view,
                })
            }
        }
    }
}

impl Default for ViewConfig {
    fn default() -> Self {
        Self {
            sort_col: SortColumn::Name,
            sort_order: SortOrder::Asc,
            random_order_seed: 0,
            show_hidden: false,
            folders_first: true,
            folders_by_name: false,
            natural_name_sort: true,
            case_sensitive_name_sort: false,
            density: crate::density::Density::default(),
            absolute_dates: false,
            exact_sizes: false,
            hide_name_extensions: false,
            names_only: false,
            pinned_metadata: None,
            pinned_size: None,
            mode: BrowserMode::List,
        }
    }
}

impl ViewConfig {
    pub(crate) const fn mode(self) -> BrowserMode {
        self.mode
    }
    pub(crate) const fn with_mode(mut self, mode: BrowserMode) -> Self {
        self.mode = mode;
        self
    }

    pub(crate) const fn sort_column(self) -> SortColumn {
        self.sort_col
    }

    pub(crate) const fn random_order_seed(self) -> u64 {
        self.random_order_seed
    }

    pub(crate) const fn with_random_order_seed(mut self, seed: u64) -> Self {
        self.random_order_seed = seed;
        self
    }

    pub(crate) const fn sort_order(self) -> SortOrder {
        self.sort_order
    }

    pub(crate) const fn show_hidden(self) -> bool {
        self.show_hidden
    }

    pub(crate) const fn folders_first(self) -> bool {
        self.folders_first
    }

    pub(crate) const fn folders_by_name(self) -> bool {
        self.folders_by_name
    }
    pub(crate) const fn with_folders_by_name(mut self, enabled: bool) -> Self {
        self.folders_by_name = enabled;
        if enabled {
            self.folders_first = true;
        }
        self
    }

    pub(crate) const fn natural_name_sort(self) -> bool {
        self.natural_name_sort
    }

    pub(crate) const fn case_sensitive_name_sort(self) -> bool {
        self.case_sensitive_name_sort
    }
    pub(crate) const fn with_case_sensitive_name_sort(mut self, enabled: bool) -> Self {
        self.case_sensitive_name_sort = enabled;
        self
    }

    pub(crate) fn with_listing_columns_from(self, source: Self) -> Self {
        self.with_pinned_size(Some(source.size_column()))
            .with_pinned_metadata(Some(source.metadata_column()))
            .with_hidden_name_extensions(source.hide_name_extensions())
            .with_names_only(source.names_only())
            .with_exact_sizes(source.exact_sizes())
            .with_absolute_dates(source.absolute_dates())
    }

    pub(crate) fn pinned_size(self) -> Option<SortColumn> {
        self.pinned_size
            .filter(|column| matches!(column, SortColumn::Size | SortColumn::Allocated))
    }

    pub(crate) fn with_pinned_size(mut self, column: Option<SortColumn>) -> Self {
        self.pinned_size = column;
        self.pinned_size = self.pinned_size();
        self
    }

    pub(crate) fn size_column(self) -> SortColumn {
        self.pinned_size()
            .unwrap_or(if self.sort_col == SortColumn::Allocated {
                SortColumn::Allocated
            } else {
                SortColumn::Size
            })
    }

    pub(crate) fn pinned_metadata(self) -> Option<SortColumn> {
        self.pinned_metadata
            .filter(|column| column.is_listing_metadata())
    }

    pub(crate) fn with_pinned_metadata(mut self, column: Option<SortColumn>) -> Self {
        self.pinned_metadata = column.filter(|column| column.is_listing_metadata());
        self
    }

    pub(crate) fn metadata_column(self) -> SortColumn {
        self.pinned_metadata().unwrap_or_else(|| {
            if self.sort_col.is_listing_metadata() {
                self.sort_col
            } else {
                SortColumn::Modified
            }
        })
    }

    pub(crate) const fn names_only(self) -> bool {
        self.names_only
    }

    pub(crate) const fn with_names_only(mut self, enabled: bool) -> Self {
        self.names_only = enabled;
        self
    }

    pub(crate) const fn hide_name_extensions(self) -> bool {
        self.hide_name_extensions
    }

    pub(crate) const fn with_hidden_name_extensions(mut self, hidden: bool) -> Self {
        self.hide_name_extensions = hidden;
        self
    }

    pub(crate) const fn exact_sizes(self) -> bool {
        self.exact_sizes
    }

    pub(crate) const fn with_exact_sizes(mut self, enabled: bool) -> Self {
        self.exact_sizes = enabled;
        self
    }

    pub(crate) const fn absolute_dates(self) -> bool {
        self.absolute_dates
    }

    pub(crate) const fn with_absolute_dates(mut self, enabled: bool) -> Self {
        self.absolute_dates = enabled;
        self
    }

    pub(crate) const fn density(self) -> crate::density::Density {
        self.density
    }

    pub(crate) const fn with_sort(mut self, column: SortColumn, order: SortOrder) -> Self {
        self.sort_col = column;
        self.sort_order = order;
        self
    }

    pub(crate) const fn with_show_hidden(mut self, show_hidden: bool) -> Self {
        self.show_hidden = show_hidden;
        self
    }

    pub(crate) const fn with_folders_first(mut self, folders_first: bool) -> Self {
        self.folders_first = folders_first;
        if !folders_first {
            self.folders_by_name = false;
        }
        self
    }

    pub(crate) const fn with_natural_name_sort(mut self, natural_name_sort: bool) -> Self {
        self.natural_name_sort = natural_name_sort;
        self
    }

    pub(crate) const fn with_density(mut self, density: crate::density::Density) -> Self {
        self.density = density;
        self
    }
}

/// A directory's complete remembered view, including transient filters and
/// scroll focus. Keeping this in one value avoids restoring a half-old view.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ViewSettings {
    pub(super) config: ViewConfig,
    pub(super) search_query: String,
    pub(super) facets: FacetSet,
    pub(super) filters_paused: bool,
    pub(super) cursor_path: Option<PathBuf>,
    pub(super) scroll_anchor: usize,
}

pub(super) struct ViewState {
    config: ViewConfig,
    search_query: String,
    facets: FacetSet,
    pub(super) filters_paused: bool,
    remembered: HashMap<PathBuf, ViewSettings>,
    recency: VecDeque<PathBuf>,
    capacity: usize,
}

impl Default for ViewState {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_VIEW_MEMORY_CAPACITY)
    }
}

impl ViewState {
    fn with_capacity(capacity: usize) -> Self {
        Self::with_config_and_capacity(ViewConfig::default(), capacity)
    }

    pub(super) fn with_config(config: ViewConfig) -> Self {
        Self::with_config_and_capacity(config, DEFAULT_VIEW_MEMORY_CAPACITY)
    }

    fn with_config_and_capacity(config: ViewConfig, capacity: usize) -> Self {
        Self {
            config,
            search_query: String::new(),
            facets: FacetSet::default(),
            filters_paused: false,
            remembered: HashMap::new(),
            recency: VecDeque::new(),
            capacity,
        }
    }

    pub(super) const fn config(&self) -> ViewConfig {
        self.config
    }

    pub(super) const fn commit_config(&mut self, config: ViewConfig) {
        self.config = config;
    }

    pub(super) const fn sort_col(&self) -> SortColumn {
        self.config.sort_col
    }

    pub(super) const fn sort_order(&self) -> SortOrder {
        self.config.sort_order
    }

    pub(super) fn toggle_sort(&mut self, column: SortColumn) {
        if self.config.sort_col == column {
            self.config.sort_order = match self.config.sort_order {
                SortOrder::Asc => SortOrder::Desc,
                SortOrder::Desc => SortOrder::Asc,
            };
        } else {
            self.config.sort_col = column;
            self.config.sort_order = SortOrder::Asc;
        }
    }

    pub(super) const fn reverse_sort(&mut self) {
        self.config.sort_order = match self.config.sort_order {
            SortOrder::Asc => SortOrder::Desc,
            SortOrder::Desc => SortOrder::Asc,
        };
    }

    pub(super) const fn show_hidden(&self) -> bool {
        self.config.show_hidden
    }

    pub(super) const fn toggle_folders_first(&mut self) {
        self.config = self.config.with_folders_first(!self.config.folders_first);
    }

    pub(super) fn reset_listing_columns(&mut self) {
        let defaults = ViewConfig::default();
        self.config = self
            .config
            .with_pinned_size(defaults.pinned_size())
            .with_pinned_metadata(defaults.pinned_metadata())
            .with_hidden_name_extensions(defaults.hide_name_extensions())
            .with_names_only(defaults.names_only())
            .with_exact_sizes(defaults.exact_sizes())
            .with_absolute_dates(defaults.absolute_dates());
    }

    pub(super) fn copy_listing_columns_from(&mut self, source: ViewConfig) {
        self.config = self.config.with_listing_columns_from(source);
    }

    pub(super) const fn toggle_names_only(&mut self) {
        self.config = self.config.with_names_only(!self.config.names_only());
    }

    pub(super) const fn toggle_name_extensions(&mut self) {
        self.config = self
            .config
            .with_hidden_name_extensions(!self.config.hide_name_extensions());
    }

    pub(super) fn set_pinned_size(&mut self, column: Option<SortColumn>) {
        self.config = self.config.with_pinned_size(column);
    }

    pub(super) fn set_pinned_metadata(&mut self, column: Option<SortColumn>) {
        self.config = self.config.with_pinned_metadata(column);
    }

    pub(super) const fn toggle_exact_sizes(&mut self) {
        self.config = self.config.with_exact_sizes(!self.config.exact_sizes());
    }

    pub(super) const fn toggle_absolute_dates(&mut self) {
        self.config = self
            .config
            .with_absolute_dates(!self.config.absolute_dates());
    }

    pub(super) const fn toggle_case_sensitive_name_sort(&mut self) {
        self.config.case_sensitive_name_sort = !self.config.case_sensitive_name_sort;
    }

    pub(super) const fn toggle_folders_by_name(&mut self) {
        self.config = self
            .config
            .with_folders_by_name(!self.config.folders_by_name);
    }

    pub(super) const fn toggle_natural_sort(&mut self) {
        self.config.natural_name_sort = !self.config.natural_name_sort;
    }

    pub(super) const fn density(&self) -> crate::density::Density {
        self.config.density
    }

    pub(super) const fn set_density(&mut self, density: crate::density::Density) {
        self.config.density = density;
    }

    pub(super) fn search_query(&self) -> &str {
        &self.search_query
    }

    pub(super) fn set_search_query(&mut self, query: impl Into<String>) {
        self.search_query = query.into();
        self.filters_paused = false;
    }

    pub(super) fn facets(&self) -> FacetSet {
        self.facets.clone()
    }

    pub(super) const fn facets_mut(&mut self) -> &mut FacetSet {
        self.filters_paused = false;
        &mut self.facets
    }

    pub(super) fn clear_filters(&mut self) {
        self.search_query.clear();
        self.filters_paused = false;
        self.facets = FacetSet::default();
    }

    pub(super) fn remember(&mut self, path: &Path, settings: ViewSettings) {
        if self.capacity == 0 {
            return;
        }
        self.recency.retain(|candidate| candidate != path);
        self.recency.push_back(path.to_path_buf());
        self.remembered.insert(path.to_path_buf(), settings);
        while self.remembered.len() > self.capacity {
            if let Some(oldest) = self.recency.pop_front() {
                self.remembered.remove(&oldest);
            }
        }
    }

    pub(super) fn restore(&mut self, path: &Path) -> Option<ViewSettings> {
        let settings = self.remembered.get(path)?.clone();
        self.recency.retain(|candidate| candidate != path);
        self.recency.push_back(path.to_path_buf());
        self.config = settings.config;
        self.search_query = settings.search_query.clone();
        self.facets = settings.facets.clone();
        self.filters_paused = settings.filters_paused;
        Some(settings)
    }

    #[cfg(test)]
    fn remembered_len(&self) -> usize {
        self.remembered.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(label: &str) -> ViewSettings {
        ViewSettings {
            config: ViewConfig::default(),
            search_query: label.to_string(),
            facets: FacetSet::default(),
            filters_paused: false,
            cursor_path: None,
            scroll_anchor: 0,
        }
    }

    #[test]
    fn memory_is_bounded_and_recent_reads_refresh_recency() {
        let mut state = ViewState::with_capacity(2);
        state.remember(Path::new("/a"), settings("a"));
        state.remember(Path::new("/b"), settings("b"));
        assert_eq!(state.restore(Path::new("/a")).unwrap().search_query, "a");
        state.remember(Path::new("/c"), settings("c"));

        assert_eq!(state.remembered_len(), 2);
        assert!(state.restore(Path::new("/b")).is_none());
        assert_eq!(state.restore(Path::new("/a")).unwrap().search_query, "a");
        assert_eq!(state.restore(Path::new("/c")).unwrap().search_query, "c");
    }

    #[test]
    fn remembered_filter_is_restored_with_config() {
        let mut state = ViewState::default();
        let mut remembered = settings("report");
        remembered.facets.kind = Some(super::super::KindFacet::Docs);
        remembered.config = remembered.config.with_show_hidden(true);
        state.remember(Path::new("/docs"), remembered);

        let restored = state.restore(Path::new("/docs")).unwrap();
        assert_eq!(state.search_query(), "report");
        assert_eq!(state.facets().kind, Some(super::super::KindFacet::Docs));
        assert!(state.show_hidden());
        assert_eq!(restored.scroll_anchor, 0);
    }

    #[test]
    fn switching_column_from_a_descending_sort_starts_ascending() {
        let mut state = ViewState::default();
        state.toggle_sort(SortColumn::Size);
        state.toggle_sort(SortColumn::Size);
        assert_eq!(
            (state.sort_col(), state.sort_order()),
            (SortColumn::Size, SortOrder::Desc)
        );

        state.toggle_sort(SortColumn::Name);
        assert_eq!(
            (state.sort_col(), state.sort_order()),
            (SortColumn::Name, SortOrder::Asc)
        );
        state.toggle_sort(SortColumn::Name);
        assert_eq!(state.sort_order(), SortOrder::Desc);
    }

    #[test]
    fn remembering_a_path_again_refreshes_its_recency_and_settings() {
        let mut state = ViewState::with_capacity(2);
        state.remember(Path::new("/a"), settings("a-old"));
        state.remember(Path::new("/b"), settings("b"));
        state.remember(Path::new("/a"), settings("a-new"));
        state.remember(Path::new("/c"), settings("c"));

        assert_eq!(state.remembered_len(), 2);
        assert!(state.restore(Path::new("/b")).is_none(), "b was oldest");
        assert_eq!(
            state.restore(Path::new("/a")).unwrap().search_query,
            "a-new"
        );
        assert_eq!(state.restore(Path::new("/c")).unwrap().search_query, "c");
    }
}

#[cfg(test)]
#[test]
fn listing_column_preset_exchange_normalizes_layout_and_rejects_invalid_documents() {
    let mut slot = None;
    ListingColumnPreset::save(
        &mut slot,
        ViewConfig::default()
            .with_sort(SortColumn::Owner, SortOrder::Desc)
            .with_exact_sizes(true),
    );
    let mut preset = slot.unwrap();
    preset.name = "Review".into();
    let text = preset.export().unwrap();
    assert_eq!(ListingColumnPreset::import(&text), Ok(preset));
    let mut future: serde_json::Value = serde_json::from_str(&text).unwrap();
    future["version"] = 2.into();
    assert!(ListingColumnPreset::import(&future.to_string()).is_err());
    assert!(ListingColumnPreset::import("{}").is_err());
    assert!(ListingColumnPreset::import(&" ".repeat(4097)).is_err());
}
