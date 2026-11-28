//! Pure aggregation of a selection: counts, total bytes, and a kind histogram.
//! No egui types, so the bucketing is unit-tested directly. Reuses the
//! image/video predicates on [`FileEntry`] and extension idioms.

use crate::panel::FileEntry;
use serde::{Deserialize, Serialize};
use std::time::SystemTime;

/// Coarse kind of an entry, for the selection breakdown. The declaration order
/// (folders, then media, documents, code, archives, other) is also the order
/// used when sorting a listing by kind, so the derived `Ord` is deliberate.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub enum Kind {
    Folder,
    Image,
    Video,
    Audio,
    Document,
    Code,
    Archive,
    Other,
}

impl Kind {
    pub const fn item_label(self) -> &'static str {
        match self {
            Self::Folder => "Folder",
            Self::Image => "Image",
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Document => "Document",
            Self::Code => "Code",
            Self::Archive => "Archive",
            Self::Other => "Other",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Folder => "folders",
            Self::Image => "images",
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Document => "docs",
            Self::Code => "code",
            Self::Archive => "archives",
            Self::Other => "other",
        }
    }
}

/// Classify an entry into a coarse [`Kind`] by type/extension.
pub fn kind_of(entry: &FileEntry) -> Kind {
    if entry.is_dir {
        return Kind::Folder;
    }
    if entry.is_static_image() {
        return Kind::Image;
    }
    if entry.is_video() {
        return Kind::Video;
    }
    match entry.extension.as_str() {
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "aiff" | "alac" => Kind::Audio,
        "pdf" | "txt" | "md" | "rtf" | "doc" | "docx" | "pages" | "odt" | "tex" | "key" | "ppt"
        | "pptx" | "odp" | "xls" | "xlsx" | "ods" | "csv" | "epub" | "fb2" => Kind::Document,
        "zip" | "zipx" | "tar" | "gz" | "tgz" | "7z" | "rar" | "bz2" | "tbz" | "tbz2" | "xz"
        | "txz" | "zst" | "zstd" | "tzst" | "dmg" => Kind::Archive,
        "rs" | "py" | "js" | "ts" | "jsx" | "tsx" | "go" | "c" | "cpp" | "cc" | "h" | "hpp"
        | "java" | "rb" | "swift" | "kt" | "sh" | "toml" | "json" | "yaml" | "yml" | "html"
        | "css" | "sql" | "lua" | "php" => Kind::Code,
        _ => Kind::Other,
    }
}

/// Compressed-tarball suffixes stripped whole, so `backup.tar.gz` stems to
/// `backup` rather than `backup.tar`.
const COMPOUND_SUFFIXES: [&str; 4] = [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"];

/// The stem of a file name (everything before the last interior dot, or
/// before a compound tarball suffix), so a common-prefix guess ignores the
/// extension. A leading dot (dotfile) stays.
fn stem(name: &str) -> &str {
    for suffix in COMPOUND_SUFFIXES {
        let cut = name.len().saturating_sub(suffix.len());
        if cut > 0 && name.is_char_boundary(cut) && name[cut..].eq_ignore_ascii_case(suffix) {
            return &name[..cut];
        }
    }
    match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    }
}

/// Byte length (in `a`) of the shared leading run of `a` and `b`, ignoring
/// case so `IMG_001` and `img_002` share `IMG_`; on a char boundary of `a`.
fn common_prefix_len(a: &str, b: &str) -> usize {
    a.char_indices()
        .zip(b.chars())
        .take_while(|((_, ca), cb)| ca.to_lowercase().eq(cb.to_lowercase()))
        .map(|((i, ca), _)| i + ca.len_utf8())
        .last()
        .unwrap_or(0)
}

/// Whether a prefix ending in `last` stops in the middle of a word when the
/// name continues with `next`: letter after letter, unless the next letter
/// starts a camelCase word (`photoAlbum`).
fn continues_word(last: char, next: Option<char>) -> bool {
    next.is_some_and(|next| {
        last.is_alphabetic()
            && next.is_alphabetic()
            && !(last.is_lowercase() && next.is_uppercase())
    })
}

/// A shared filename prefix across `entries` (case-insensitive, keeping the
/// first entry's casing), trimmed of leading dots (so the folder is never
/// hidden) and trailing separators, digits and spaces, if it is at least two
/// characters. A prefix that stops mid-word backs off to the last whole word
/// (`Holiday photos` + `Holiday pics` give `Holiday`); with no whole word
/// left (`cat` + `car`) there is no prefix. A single entry yields its own
/// (trimmed) stem.
fn common_stem_prefix(entries: &[FileEntry]) -> Option<String> {
    let stems: Vec<&str> = entries.iter().map(|e| stem(&e.name)).collect();
    let first = *stems.first()?;
    let mut end = first.len();
    for s in &stems[1..] {
        end = end.min(common_prefix_len(first, s));
    }
    loop {
        let raw = &first[..end];
        let undotted = raw.trim_start_matches('.');
        let prefix = undotted.trim_end_matches(|c: char| {
            c.is_ascii_digit()
                || matches!(c, '_' | '-' | ' ' | '.' | '(' | '[' | '{' | ',' | '+' | '#')
        });
        if prefix.chars().count() < 2 {
            return None;
        }
        let last = prefix.chars().last()?;
        let prefix_end = raw.len() - undotted.len() + prefix.len();
        let taken = first[..prefix_end].chars().count();
        let mid_word = stems
            .iter()
            .all(|s| continues_word(last, s.chars().nth(taken)));
        if !mid_word {
            return Some(prefix.to_string());
        }
        let backed = word_start(&first[..prefix_end]);
        if backed >= end {
            return None;
        }
        end = backed;
    }
}

/// Byte index where the trailing word of `text` starts: the run of letters
/// at its end, or the camelCase word (`photoAlbum` -> `Album`) within it.
fn word_start(text: &str) -> usize {
    let mut start = text.len();
    let mut chars = text.char_indices().rev().peekable();
    while let Some((i, c)) = chars.next() {
        if !c.is_alphabetic() {
            break;
        }
        start = i;
        let previous = chars.peek().map(|&(_, p)| p);
        if c.is_uppercase() && previous.is_some_and(char::is_lowercase) {
            break;
        }
    }
    start
}

/// A folder-friendly label for a dominant kind, or `None` for kinds that make
/// no useful folder name (folders themselves, or the catch-all "other").
const fn kind_folder_label(kind: Kind) -> Option<&'static str> {
    Some(match kind {
        Kind::Image => "Images",
        Kind::Video => "Videos",
        Kind::Audio => "Audio",
        Kind::Document => "Documents",
        Kind::Code => "Code",
        Kind::Archive => "Archives",
        Kind::Folder | Kind::Other => return None,
    })
}

/// Suggest a folder name for gathering `entries` into a new subfolder: a shared
/// filename prefix if there is one, else the dominant kind's label when one
/// kind is a strict majority, else "New Folder". Pure.
pub fn suggest_folder_name(entries: &[FileEntry]) -> String {
    if entries.is_empty() {
        return "New Folder".to_string();
    }
    if let Some(prefix) = common_stem_prefix(entries) {
        return prefix;
    }
    // Dominant kind: a strict majority (> half) that maps to a useful label.
    let summary = summarize(entries);
    if let Some(&(kind, n)) = summary.kinds.first()
        && n * 2 > entries.len()
        && let Some(label) = kind_folder_label(kind)
    {
        return label.to_string();
    }
    "New Folder".to_string()
}

/// What a selection contains: total count, how many are folders, the summed
/// byte size (folders report 0 here), and a per-kind histogram sorted by count.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct SelectionSummary {
    pub count: usize,
    pub dir_count: usize,
    pub total_bytes: u64,
    /// (kind, count) sorted by count descending; ties keep first-seen order.
    pub kinds: Vec<(Kind, usize)>,
    /// The single largest entry by byte size (name, bytes); first-seen on ties.
    pub largest: Option<(String, u64)>,
    /// The single oldest entry by modified time (name, mtime); entries with an
    /// unknown mtime are ignored, and ties keep the first-seen entry.
    pub oldest: Option<(String, SystemTime)>,
}

/// Aggregate `entries` into a [`SelectionSummary`].
pub fn summarize(entries: &[FileEntry]) -> SelectionSummary {
    let mut kinds: Vec<(Kind, usize)> = Vec::new();
    let mut dir_count = 0;
    let mut total_bytes = 0u64;
    let mut largest: Option<(String, u64)> = None;
    let mut oldest: Option<(String, SystemTime)> = None;
    for e in entries {
        if e.is_dir {
            dir_count += 1;
        }
        // Logical sizes of sparse files can approach i64::MAX each, so two of
        // them overflow a plain sum; pin the total at u64::MAX instead.
        total_bytes = total_bytes.saturating_add(e.size);
        // Strictly-greater keeps the first-seen entry on a size tie.
        if largest.as_ref().is_none_or(|(_, sz)| e.size > *sz) {
            largest = Some((e.name.clone(), e.size));
        }
        // Strictly-older (smaller mtime) keeps the first-seen entry on a tie.
        if let Some(m) = e.modified
            && oldest.as_ref().is_none_or(|(_, om)| m < *om)
        {
            oldest = Some((e.name.clone(), m));
        }
        let k = kind_of(e);
        if let Some(slot) = kinds.iter_mut().find(|(kk, _)| *kk == k) {
            slot.1 += 1;
        } else {
            kinds.push((k, 1));
        }
    }
    // Stable sort by count descending; ties keep first-seen order.
    kinds.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    SelectionSummary {
        count: entries.len(),
        dir_count,
        total_bytes,
        kinds,
        largest,
        oldest,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(name: &str, is_dir: bool, size: u64) -> FileEntry {
        let ext = PathBuf::from(name)
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        FileEntry {
            symlink: None,
            permissions: None,
            allocated_size: None,
            hard_links: None,
            owner_uid: None,
            owner_gid: None,
            accessed: None,
            created: None,
            accessed_str: "Unavailable".into(),
            created_str: "Unavailable".into(),
            changed: None,
            changed_str: "Unavailable".into(),
            name: name.to_string(),
            name_lower: name.to_lowercase(),
            sort_key: crate::panel::diacritic_sort_key(&name.to_lowercase()),
            path: PathBuf::from(format!("/x/{name}")),
            identity: crate::panel::ListingIdentity::Unavailable,
            is_dir,
            size,
            extension: ext,
            modified: None,
            modified_str: "-".to_string(),
            size_str: crate::panel::format_size(size),
        }
    }

    #[test]
    fn kind_of_buckets_by_extension_and_type() {
        assert_eq!(kind_of(&entry("Pics", true, 0)), Kind::Folder);
        assert_eq!(kind_of(&entry("a.png", false, 1)), Kind::Image);
        assert_eq!(kind_of(&entry("a.mp4", false, 1)), Kind::Video);
        assert_eq!(kind_of(&entry("a.mp3", false, 1)), Kind::Audio);
        assert_eq!(kind_of(&entry("a.pdf", false, 1)), Kind::Document);
        for name in [
            "slides.pptx",
            "slides.odp",
            "book.xlsx",
            "book.ods",
            "book.epub",
            "book.fb2",
        ] {
            assert_eq!(kind_of(&entry(name, false, 1)), Kind::Document);
        }
        assert_eq!(kind_of(&entry("a.rs", false, 1)), Kind::Code);
        assert_eq!(kind_of(&entry("a.zip", false, 1)), Kind::Archive);
        assert_eq!(kind_of(&entry("a.zipx", false, 1)), Kind::Archive);
        assert_eq!(kind_of(&entry("a.xyz", false, 1)), Kind::Other);
        assert_eq!(kind_of(&entry("noext", false, 1)), Kind::Other);
    }

    #[test]
    fn summarize_saturates_total_bytes() {
        let huge = i64::MAX as u64;
        let s = summarize(&[
            entry("a.img", false, huge),
            entry("b.img", false, huge),
            entry("c.img", false, huge),
        ]);
        assert_eq!(s.total_bytes, u64::MAX);
        assert_eq!(s.count, 3);
    }

    #[test]
    fn summarize_counts_dirs_bytes_and_kinds() {
        let entries = vec![
            entry("a.png", false, 100),
            entry("b.png", false, 200),
            entry("c.rs", false, 50),
            entry("Folder", true, 0),
        ];
        let s = summarize(&entries);
        assert_eq!(s.count, 4);
        assert_eq!(s.dir_count, 1);
        assert_eq!(s.total_bytes, 350);
        // Images (2) lead, then code/folder (1 each) in first-seen order.
        assert_eq!(s.kinds[0], (Kind::Image, 2));
        assert!(s.kinds.contains(&(Kind::Code, 1)));
        assert!(s.kinds.contains(&(Kind::Folder, 1)));
    }

    #[test]
    fn empty_selection_is_zeroed() {
        let s = summarize(&[]);
        assert_eq!(s.count, 0);
        assert_eq!(s.dir_count, 0);
        assert_eq!(s.total_bytes, 0);
        assert!(s.kinds.is_empty());
    }

    #[test]
    fn suggest_folder_name_uses_common_prefix() {
        let e = vec![
            entry("IMG_001.jpg", false, 1),
            entry("IMG_002.jpg", false, 1),
        ];
        assert_eq!(suggest_folder_name(&e), "IMG");
        let e = vec![
            entry("report-jan.pdf", false, 1),
            entry("report-feb.pdf", false, 1),
        ];
        assert_eq!(suggest_folder_name(&e), "report");
    }

    #[test]
    fn suggest_folder_name_trims_opening_brackets_and_punctuation() {
        for (left, right) in [
            ("Photo (1).jpg", "Photo (2).jpg"),
            ("Photo [draft].jpg", "Photo [final].jpg"),
            ("Photo {a}.jpg", "Photo {b}.jpg"),
            ("Photo, a.jpg", "Photo, b.jpg"),
            ("Photo+one.jpg", "Photo+two.jpg"),
            ("Photo#one.jpg", "Photo#two.jpg"),
        ] {
            assert_eq!(
                suggest_folder_name(&[entry(left, false, 1), entry(right, false, 1)]),
                "Photo",
                "{left} + {right}"
            );
        }
    }

    #[test]
    fn suggest_folder_name_ignores_case_and_keeps_the_first_casing() {
        let e = vec![
            entry("IMG_001.jpg", false, 1),
            entry("img_002.jpg", false, 1),
        ];
        assert_eq!(suggest_folder_name(&e), "IMG");
    }

    #[test]
    fn suggest_folder_name_rejects_word_fragments() {
        let e = vec![entry("cat.jpg", false, 1), entry("car.jpg", false, 1)];
        assert_eq!(suggest_folder_name(&e), "Images");
        // A whole stem, or a camelCase word, is still a fine prefix.
        let e = vec![
            entry("notes.txt", false, 1),
            entry("notesDraft.txt", false, 1),
        ];
        assert_eq!(suggest_folder_name(&e), "notes");
        let e = vec![
            entry("tripAlpha.txt", false, 1),
            entry("tripBeta.txt", false, 1),
        ];
        assert_eq!(suggest_folder_name(&e), "trip");
    }

    #[test]
    fn suggest_folder_name_backs_off_to_the_last_whole_word() {
        let e = vec![
            entry("Holiday photos.jpg", false, 1),
            entry("Holiday pics.jpg", false, 1),
        ];
        assert_eq!(suggest_folder_name(&e), "Holiday");
        let e = vec![
            entry("tripAlphaOne.txt", false, 1),
            entry("tripAlphaTwo.txt", false, 1),
            entry("tripAlpine.txt", false, 1),
        ];
        assert_eq!(suggest_folder_name(&e), "trip");
        assert_eq!(word_start("photoAlb"), 5);
        assert_eq!(word_start("ab cd"), 3);
    }

    #[test]
    fn suggest_folder_name_is_never_hidden() {
        let e = vec![entry(".env.local", false, 1), entry(".env.prod", false, 1)];
        assert_eq!(suggest_folder_name(&e), "env");
    }

    #[test]
    fn suggest_folder_name_falls_back_to_dominant_kind() {
        // No shared prefix, but a clear image majority.
        let e = vec![
            entry("cat.jpg", false, 1),
            entry("dog.png", false, 1),
            entry("bird.jpeg", false, 1),
        ];
        assert_eq!(suggest_folder_name(&e), "Images");
    }

    #[test]
    fn suggest_folder_name_mixed_is_new_folder() {
        // No prefix and no majority kind (one each, plus a lone 'other').
        let e = vec![
            entry("a.jpg", false, 1),
            entry("b.pdf", false, 1),
            entry("c.rs", false, 1),
            entry("d.xyz", false, 1),
        ];
        assert_eq!(suggest_folder_name(&e), "New Folder");
    }

    #[test]
    fn suggest_folder_name_needs_a_strict_majority_of_a_labelled_kind() {
        let half = vec![
            entry("cat.jpg", false, 1),
            entry("dog.png", false, 1),
            entry("memo.pdf", false, 1),
            entry("plan.pdf", false, 1),
        ];
        assert_eq!(suggest_folder_name(&half), "New Folder");
        let mut majority = half;
        majority.push(entry("bird.gif", false, 1));
        assert_eq!(suggest_folder_name(&majority), "Images");
        // Folders dominate but make no useful label.
        let folders = vec![
            entry("alpha", true, 0),
            entry("beta", true, 0),
            entry("gamma", true, 0),
        ];
        assert_eq!(suggest_folder_name(&folders), "New Folder");
    }

    #[test]
    fn suggest_folder_name_handles_multibyte_prefixes() {
        assert_eq!(
            suggest_folder_name(&[
                entry("Отпуск 1.jpg", false, 1),
                entry("Отпуск 2.jpg", false, 1),
            ]),
            "Отпуск"
        );
        // Case-insensitive across Cyrillic, keeping the first entry's casing.
        assert_eq!(
            suggest_folder_name(&[
                entry("ОТПУСК море.jpg", false, 1),
                entry("отпуск горы.jpg", false, 1),
            ]),
            "ОТПУСК"
        );
        assert_eq!(common_prefix_len("Отпуск 1", "Отпуск 2"), "Отпуск ".len());
    }

    #[test]
    fn suggest_folder_name_single_and_empty() {
        assert_eq!(suggest_folder_name(&[]), "New Folder");
        // A single file trims trailing digits off its stem.
        assert_eq!(
            suggest_folder_name(&[entry("Vacation2024.jpg", false, 1)]),
            "Vacation"
        );
    }

    #[test]
    fn suggest_folder_name_strips_compound_tarball_suffixes() {
        assert_eq!(
            suggest_folder_name(&[entry("backup.tar.gz", false, 1)]),
            "backup"
        );
        assert_eq!(
            suggest_folder_name(&[entry("site.TAR.ZST", false, 1)]),
            "site"
        );
        assert_eq!(stem(".tar.gz"), ".tar");
    }

    #[test]
    fn summarize_tracks_largest_and_oldest() {
        use std::time::{Duration, UNIX_EPOCH};
        let mut a = entry("a.txt", false, 100);
        a.modified = Some(UNIX_EPOCH + Duration::from_secs(300));
        let mut big = entry("big.bin", false, 900);
        big.modified = Some(UNIX_EPOCH + Duration::from_secs(200));
        let mut old = entry("old.log", false, 50);
        old.modified = Some(UNIX_EPOCH + Duration::from_secs(100));
        let s = summarize(&[a, big, old]);
        assert_eq!(s.largest, Some(("big.bin".to_string(), 900)));
        assert_eq!(
            s.oldest,
            Some(("old.log".to_string(), UNIX_EPOCH + Duration::from_secs(100)))
        );
    }

    #[test]
    fn oldest_ignores_unknown_mtime_and_empty_is_none() {
        // The default helper leaves modified = None, so no entry is "oldest".
        let s = summarize(&[entry("x.txt", false, 1)]);
        assert_eq!(s.oldest, None);
        assert_eq!(s.largest, Some(("x.txt".to_string(), 1)));
        let empty = summarize(&[]);
        assert_eq!(empty.largest, None);
        assert_eq!(empty.oldest, None);
    }

    #[test]
    fn kinds_sorted_by_count_descending() {
        let entries = vec![
            entry("a.rs", false, 1),
            entry("b.rs", false, 1),
            entry("c.rs", false, 1),
            entry("d.png", false, 1),
        ];
        let s = summarize(&entries);
        assert_eq!(s.kinds[0], (Kind::Code, 3));
        assert_eq!(s.kinds[1], (Kind::Image, 1));
    }
}
