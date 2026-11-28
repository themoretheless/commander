//! Archive listing serialization from metadata alone.
use crate::archive::{ArchiveKind, ArchiveListing};
use std::path::Path;

const MAX_BYTES: usize = 4 * 1024 * 1024;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    Names,
    NamesWithoutExtension,
    ParentFolders,
    #[default]
    Paths,
    Csv,
    Json,
    Sfv,
}
impl Format {
    pub const ALL: [Self; 7] = [
        Self::Names,
        Self::NamesWithoutExtension,
        Self::Paths,
        Self::ParentFolders,
        Self::Csv,
        Self::Json,
        Self::Sfv,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Names => "Names",
            Self::NamesWithoutExtension => "Names without extension",
            Self::ParentFolders => "Parent folders",
            Self::Paths => "Member paths",
            Self::Csv => "CSV",
            Self::Json => "JSON",
            Self::Sfv => "SFV",
        }
    }

    pub fn listing_filename(self) -> &'static str {
        match self {
            Self::Csv => "archive-listing.csv",
            Self::Json => "archive-listing.json",
            Self::Sfv => "archive-checksums.sfv",
            _ => "archive-listing.txt",
        }
    }
}
fn append(out: &mut String, text: &str) -> Result<(), String> {
    if out.len().saturating_add(text.len()) > MAX_BYTES {
        return Err("Archive listing output exceeds 4 MiB; select fewer members.".into());
    }
    out.push_str(text);
    Ok(())
}
fn path_text(path: &Path) -> Result<&str, String> {
    let text = path
        .to_str()
        .ok_or("Archive listing output requires UTF-8 paths.")?;
    if text.len() > MAX_BYTES {
        return Err("Archive listing field exceeds 4 MiB.".into());
    }
    Ok(text)
}
/// IDs address real listing members, never synthetic navigation rows. Preserve
/// caller order, including distinct entries sharing the same path text.
/// Parent folders alone are deduplicated in first-occurrence order.
pub fn format(
    archive: &Path,
    listing: &ArchiveListing,
    rows: &[usize],
    format: Format,
) -> Result<String, String> {
    if rows.is_empty() {
        return Err("No archive members to export.".into());
    }
    if format == Format::Json {
        return json_listing(archive, listing, rows);
    }
    if format == Format::Sfv {
        return sfv_listing(listing, rows);
    }
    let mut out = String::new();
    let mut parents = std::collections::HashSet::new();
    let mut lines = 0;
    if format == Format::Csv {
        append(
            &mut out,
            "Archive,Index,Path,Kind,Size (bytes),Packed (bytes),Modified,Listing truncated,Compression method,Encrypted,Encryption method,CRC-32 (declared)\n",
        )?;
    }
    for &index in rows {
        let member = listing
            .members
            .get(index)
            .ok_or("Archive member selection changed; retry copying.")?;
        let path = path_text(&member.path)?;
        if format != Format::Csv {
            let value = match format {
                Format::Names => path_text(
                    member
                        .path
                        .file_name()
                        .map(Path::new)
                        .unwrap_or(&member.path),
                )?,
                Format::NamesWithoutExtension => path_text(
                    member
                        .path
                        .file_stem()
                        .map(Path::new)
                        .unwrap_or(&member.path),
                )?,
                Format::ParentFolders => {
                    let parent = member
                        .path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(Path::new("."));
                    let parent = path_text(parent)?;
                    if !parents.insert(parent) {
                        continue;
                    }
                    parent
                }
                _ => path,
            };
            if lines > 0 {
                append(&mut out, "\n")?;
            }
            append(&mut out, &crate::listing_export::escape_controls(value))?;
            lines += 1;
            continue;
        }
        let kind = member_kind(member);
        let fields = [
            path_text(archive)?.to_owned(),
            member.index.to_string(),
            path.to_owned(),
            kind.to_owned(),
            if member.is_dir {
                String::new()
            } else {
                member.size.to_string()
            },
            if listing.kind == ArchiveKind::Zip && !member.is_dir {
                member.compressed_size.to_string()
            } else {
                String::new()
            },
            member
                .modified
                .map(crate::listing_export::iso_8601_utc)
                .unwrap_or_default(),
            listing.truncated.to_string(),
            member
                .zip_info
                .as_ref()
                .map(|info| info.compression.clone())
                .unwrap_or_default(),
            member
                .zip_info
                .as_ref()
                .map(|info| info.encrypted.to_string())
                .unwrap_or_default(),
            member
                .zip_info
                .as_ref()
                .map(|info| info.encryption.clone())
                .unwrap_or_default(),
            member
                .zip_info
                .as_ref()
                .and_then(|info| info.crc32)
                .map(|crc| format!("{crc:08X}"))
                .unwrap_or_default(),
        ];
        for (column, field) in fields.iter().enumerate() {
            if column > 0 {
                append(&mut out, ",")?;
            }
            append(&mut out, &crate::listing_export::csv_escape(field))?;
        }
        append(&mut out, "\n")?;
    }
    Ok(out)
}

fn member_kind(member: &crate::archive::ArchiveMember) -> &'static str {
    if member.is_dir {
        "folder"
    } else if member.is_symlink {
        "symlink"
    } else if member.is_regular {
        "file"
    } else {
        "other"
    }
}

fn sfv_listing(listing: &ArchiveListing, rows: &[usize]) -> Result<String, String> {
    use std::fmt::Write;
    use std::path::Component;

    if listing.kind != ArchiveKind::Zip {
        return Err("Archive SFV export requires ZIP CRC-32 metadata.".into());
    }
    let mut out = String::new();
    let mut paths = std::collections::HashSet::new();
    for &row in rows {
        let member = listing
            .members
            .get(row)
            .ok_or("Archive member selection changed; retry exporting.")?;
        if member_kind(member) != "file" {
            continue;
        }
        let crc = member
            .zip_info
            .as_ref()
            .and_then(|info| info.crc32)
            .ok_or_else(|| format!("No declared CRC-32 for {}", member.path.display()))?;
        let mut path = String::from(".");
        for part in member.path.components() {
            let Component::Normal(name) = part else {
                return Err(
                    "SFV requires relative archive paths without parent components.".into(),
                );
            };
            let name = path_text(Path::new(name))?;
            if name.contains(['\0', '\r', '\n', '\\']) {
                return Err(
                    "SFV paths cannot contain NUL, line breaks or literal backslashes.".into(),
                );
            }
            path.push('/');
            path.push_str(name);
        }
        if path == "." {
            return Err("SFV requires a filename.".into());
        }
        if out.len().saturating_add(path.len()).saturating_add(10) > crate::checksum_list::MAX_BYTES
        {
            return Err("Archive SFV output exceeds 1 MiB; select fewer files.".into());
        }
        let _ = writeln!(out, "{path} {crc:08X}");
        if !paths.insert(path) {
            return Err("Duplicate file paths cannot be represented unambiguously in SFV.".into());
        }
    }
    if out.is_empty() {
        return Err("No regular ZIP files with declared CRC-32 to export.".into());
    }
    Ok(out)
}

fn json_listing(
    archive: &Path,
    listing: &ArchiveListing,
    rows: &[usize],
) -> Result<String, String> {
    use base64::Engine;
    use serde_json::json;

    let mut out = String::new();
    let archive_comment = (!listing.zip_comment.is_empty()).then(|| {
        match std::str::from_utf8(&listing.zip_comment) {
            Ok(text) => json!({ "encoding": "utf-8", "data": text }),
            Err(_) => json!({
                "encoding": "base64",
                "data": base64::engine::general_purpose::STANDARD.encode(&listing.zip_comment),
            }),
        }
    });
    let header = json!({
        "archive": path_text(archive)?,
        "archive_comment": archive_comment,
        "format": listing.kind.label(),
        "listing_truncated": listing.truncated,
        "declared_members": listing.declared_members,
        "exported_members": rows.len(),
    });
    let header = header.to_string();
    append(&mut out, header.strip_suffix('}').expect("JSON object"))?;
    append(&mut out, ",\"members\":[\n")?;
    for (position, &row) in rows.iter().enumerate() {
        let member = listing
            .members
            .get(row)
            .ok_or("Archive member selection changed; retry exporting.")?;
        if position != 0 {
            append(&mut out, ",\n")?;
        }
        let zip = member.zip_info.as_ref().map(|info| {
            json!({
                "compression": info.compression,
                "encrypted": info.encrypted,
                "encryption": info.encryption,
                "declared_crc32": info.crc32.map(|crc| format!("{crc:08X}")),
                "comment_preview": (!info.comment.is_empty()).then_some(info.comment.as_str()),
            })
        });
        let entry = json!({
            "index": member.index,
            "path": path_text(&member.path)?,
            "kind": member_kind(member),
            "size_bytes": (!member.is_dir).then_some(member.size),
            "packed_bytes": (listing.kind == ArchiveKind::Zip && !member.is_dir).then_some(member.compressed_size),
            "modified_utc": member.modified.map(crate::listing_export::iso_8601_utc),
            "zip": zip,
        });
        append(&mut out, &entry.to_string())?;
    }
    append(&mut out, "\n]}\n")?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn listing() -> ArchiveListing {
        let members = [
            "dir/file.txt",
            "dir/file.txt",
            "folder",
            "=formula,\"quoted\"\n.txt",
        ]
        .into_iter()
        .enumerate()
        .map(|(index, path)| crate::archive::ArchiveMember {
            index,
            path: path.into(),
            is_dir: index == 2,
            is_symlink: index == 1,
            is_regular: index != 1 && index != 2,
            unix_mode: None,
            owner_uid: None,
            owner_gid: None,
            file_type_bits: 0,
            is_executable: None,
            size: 12,
            compressed_size: 4,
            zip_info: None,
            tar_name: None,
            modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(37)),
        })
        .collect();
        ArchiveListing {
            zip_comment: Box::default(),
            tree: Err("not needed".into()),
            kind: ArchiveKind::Zip,
            members,
            declared_members: 4,
            declared_uncompressed_bytes: 48,
            unsafe_members: 0,
            unreadable_members: 0,
            truncated: true,
        }
    }
    #[test]
    fn sfv_uses_declared_checksums_and_rejects_ambiguous_regular_files() {
        let mut listing = listing();
        listing.members[0].zip_info = Some(crate::archive::ZipMemberInfo {
            comment: String::new(),
            compression: "Stored".into(),
            encrypted: false,
            encryption: "None".into(),
            crc32: Some(0x1234abcd),
        });
        let export = |listing: &ArchiveListing, rows: &[usize]| {
            format(Path::new("a.zip"), listing, rows, Format::Sfv)
        };
        assert_eq!(
            export(&listing, &[2, 1, 0]).unwrap(),
            "./dir/file.txt 1234ABCD\n"
        );
        assert!(export(&listing, &[0, 0]).is_err());
        assert!(export(&listing, &[0, 3]).is_err());
        listing.members[0].path = "line\nbreak".into();
        assert!(export(&listing, &[0]).is_err());
        listing.kind = ArchiveKind::Tar;
        assert!(export(&listing, &[0]).is_err());
    }

    #[test]
    fn json_exports_zip_comments_without_rewriting_raw_archive_bytes() {
        let mut listing = listing();
        listing.zip_comment = b"raw\xff".as_slice().into();
        listing.members[0].zip_info = Some(crate::archive::ZipMemberInfo {
            comment: "File notes\nПример".into(),
            compression: "Stored".into(),
            encrypted: false,
            encryption: "None".into(),
            crc32: None,
        });
        let export = |listing: &ArchiveListing| {
            let text = format(Path::new("a.zip"), listing, &[0, 1], Format::Json).unwrap();
            serde_json::from_str::<serde_json::Value>(&text).unwrap()
        };
        let report = export(&listing);
        assert_eq!(
            report["archive_comment"],
            serde_json::json!({"encoding":"base64","data":"cmF3/w=="})
        );
        assert_eq!(
            report["members"][0]["zip"]["comment_preview"],
            "File notes\nПример"
        );
        assert!(report["members"][1]["zip"].is_null());
        listing.zip_comment = "Архив\n".as_bytes().into();
        assert_eq!(
            export(&listing)["archive_comment"],
            serde_json::json!({"encoding":"utf-8","data":"Архив\n"})
        );
    }

    #[test]
    fn json_keeps_duplicate_paths_and_typed_metadata_in_caller_order() {
        let listing = listing();
        let output = format(Path::new("a.zip"), &listing, &[1, 0, 2, 3], Format::Json).unwrap();
        let report: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(report["listing_truncated"], true);
        assert_eq!(report["exported_members"], 4);
        assert_eq!(report["members"][0]["index"], 1);
        assert_eq!(report["members"][1]["index"], 0);
        assert_eq!(report["members"][0]["path"], report["members"][1]["path"]);
        assert_eq!(report["members"][0]["packed_bytes"], 4);
        assert!(report["members"][2]["size_bytes"].is_null());
        assert_eq!(report["members"][3]["path"], "=formula,\"quoted\"\n.txt");
        assert!(format(Path::new("a.zip"), &listing, &[0, 100], Format::Json).is_err());
    }

    #[test]
    fn names_and_paths_keep_order_duplicates_and_escape_controls() {
        let listing = listing();
        assert_eq!(
            format(Path::new("a.zip"), &listing, &[1, 0, 2, 3], Format::Names).unwrap(),
            "file.txt\nfile.txt\nfolder\n=formula,\"quoted\"\\n.txt"
        );
        assert_eq!(
            format(Path::new("a.zip"), &listing, &[1, 0], Format::Paths).unwrap(),
            "dir/file.txt\ndir/file.txt"
        );
        assert_eq!(
            listing.members[3].path.to_str().unwrap(),
            "=formula,\"quoted\"\n.txt"
        );
    }
    #[test]
    fn stems_remove_only_final_suffix_and_preserve_duplicate_member_identity() {
        let mut listing = listing();
        for (path, expected) in [
            ("dir/archive.tar.gz", "archive.tar"),
            ("dir/.env", ".env"),
            ("dir/.env.local", ".env"),
            ("dir/name.", "name"),
            ("dir/текст.txt", "текст"),
            ("dir/control\nname.txt", "control\\nname"),
        ] {
            listing.members[0].path = path.into();
            assert_eq!(
                format(
                    Path::new("a.zip"),
                    &listing,
                    &[0, 0],
                    Format::NamesWithoutExtension
                )
                .unwrap(),
                format!("{expected}\n{expected}")
            );
        }
        listing.members[2].path = "folder.with.suffix".into();
        assert_eq!(
            format(
                Path::new("a.zip"),
                &listing,
                &[2],
                Format::NamesWithoutExtension
            )
            .unwrap(),
            "folder.with"
        );
    }

    #[test]
    fn parent_folders_are_internal_distinct_ordered_and_root_is_explicit() {
        let mut listing = listing();
        listing.members[0].path = "src/deep/file.rs".into();
        listing.members[1].path = "src/deep/link.rs".into();
        listing.members[2].path = "folder".into();
        listing.members[3].path = "other\nfolder/file".into();
        assert_eq!(
            format(
                Path::new("/host/a.zip"),
                &listing,
                &[3, 0, 1, 2, 0],
                Format::ParentFolders
            )
            .unwrap(),
            "other\\nfolder\nsrc/deep\n."
        );
        // A late invalid ID must reject the whole result even after a duplicate.
        assert!(
            format(
                Path::new("a.zip"),
                &listing,
                &[0, 1, 99],
                Format::ParentFolders
            )
            .is_err()
        );
        for mode in [Format::NamesWithoutExtension, Format::ParentFolders] {
            listing.members[0].path = format!("{}/name.txt", "x".repeat(MAX_BYTES)).into();
            assert!(format(Path::new("a.zip"), &listing, &[0], mode).is_err());
        }
    }
    #[test]
    fn csv_keeps_identity_raw_fields_metadata_partial_state_and_neutralizes_formulas() {
        let mut listing = listing();
        let text = format(Path::new("a.zip"), &listing, &[1, 2, 3], Format::Csv).unwrap();
        assert_eq!(
            text,
            "Archive,Index,Path,Kind,Size (bytes),Packed (bytes),Modified,Listing truncated,Compression method,Encrypted,Encryption method,CRC-32 (declared)\na.zip,1,dir/file.txt,symlink,12,4,1970-01-01T00:00:37Z,true,,,,\na.zip,2,folder,folder,,,1970-01-01T00:00:37Z,true,,,,\na.zip,3,\"'=formula,\"\"quoted\"\"\n.txt\",file,12,4,1970-01-01T00:00:37Z,true,,,,\n"
        );
        listing.kind = ArchiveKind::TarXz;
        listing.members[0].modified = None;
        assert!(
            format(Path::new("a.txz"), &listing, &[0], Format::Csv)
                .unwrap()
                .ends_with("a.txz,0,dir/file.txt,file,12,,,true,,,,\n")
        );
    }
    #[test]
    fn csv_exports_zip_metadata_and_keeps_unavailable_distinct_from_false() {
        let mut listing = listing();
        listing.members[0].zip_info = Some(crate::archive::ZipMemberInfo {
            comment: String::new(),
            compression: "Deflated".into(),
            encrypted: true,
            encryption: "ZipCrypto".into(),
            crc32: Some(0x1234abcd),
        });
        listing.members[1].zip_info = Some(crate::archive::ZipMemberInfo {
            comment: String::new(),
            compression: "Stored".into(),
            encrypted: false,
            encryption: "None".into(),
            crc32: Some(0),
        });
        let text = format(Path::new("a.zip"), &listing, &[0, 1, 2], Format::Csv).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert!(lines[1].ends_with(",true,Deflated,true,ZipCrypto,1234ABCD"));
        assert!(lines[2].ends_with(",true,Stored,false,None,00000000"));
        assert!(lines[3].ends_with(",true,,,,"));
    }

    #[test]
    fn output_budget_empty_stale_ids_and_non_utf8_never_return_partial_output() {
        let mut listing = listing();
        assert!(format(Path::new("a.zip"), &listing, &[], Format::Paths).is_err());
        assert!(format(Path::new("a.zip"), &listing, &[0, 100], Format::Paths).is_err());
        listing.members[0].path = "x".repeat(MAX_BYTES).into();
        assert!(format(Path::new("a.zip"), &listing, &[0, 0], Format::Paths).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            listing.members[0].path = std::ffi::OsString::from_vec(vec![b'x', 255]).into();
            for mode in Format::ALL {
                assert!(format(Path::new("a.zip"), &listing, &[1, 0], mode).is_err());
            }
        }
    }
}
