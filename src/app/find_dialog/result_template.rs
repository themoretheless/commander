//! Literal template expansion for search-result exports.
use crate::search::{MatchPosition, SearchHit};
use std::path::Path;

const MAX_TEMPLATE_BYTES: usize = 4096;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

enum Part<'a> {
    Text(&'a str),
    Path,
    RelativePath,
    Url,
    MarkdownLink,
    Name,
    Parent,
    PathStem,
    NameStem,
    Coordinate(fn(MatchPosition) -> usize),
    MatchText,
    OccurrenceOffset(fn(&crate::search::MatchOccurrence) -> usize),
    UserId,
    GroupId,
}

#[derive(Clone, Copy)]
pub(super) struct Row<'a> {
    pub(super) path: &'a Path,
    pub(super) target: &'a Path,
    pub(super) is_dir: bool,
    pub(super) position: Option<MatchPosition>,
    pub(super) match_text: Option<&'a str>,
    pub(super) first_occurrence: Option<&'a crate::search::MatchOccurrence>,
    pub(super) owner_uid: Option<u64>,
    pub(super) owner_gid: Option<u64>,
}

impl<'a> From<&'a SearchHit> for Row<'a> {
    fn from(hit: &'a SearchHit) -> Self {
        Self {
            path: &hit.entry.path,
            target: hit.reveal_path(),
            is_dir: hit.entry.is_dir,
            owner_uid: hit.entry.owner_uid,
            owner_gid: hit.entry.owner_gid,
            match_text: hit.explanation.first_match_text.as_deref(),
            first_occurrence: hit
                .explanation
                .occurrences
                .as_deref()
                .and_then(|list| list.rows.first()),
            position: hit
                .explanation
                .components
                .iter()
                .find_map(|component| component.position),
        }
    }
}

pub(super) fn format<'a>(
    template: &str,
    rows: impl Iterator<Item = Row<'a>>,
    root: Option<&Path>,
    nul_terminated: bool,
) -> Result<Option<(String, usize)>, String> {
    let parts = parse(template)?;
    let mut output = String::new();
    let mut count = 0;
    for Row {
        path,
        target,
        is_dir,
        position,
        match_text,
        first_occurrence,
        owner_uid,
        owner_gid,
    } in rows
    {
        if count > 0 && !nul_terminated {
            append(&mut output, "\n")?;
        }
        let record_start = output.len();
        let invalid_path = || "A result path cannot be represented as UTF-8 text".to_string();
        for part in &parts {
            match part {
                Part::Coordinate(value) => {
                    let position = position.ok_or("A result has no content match location")?;
                    append(&mut output, &value(position).to_string())?;
                }
                Part::OccurrenceOffset(offset) => {
                    let occurrence = first_occurrence.ok_or(
                        "A result has no listed occurrence. Enable List literal and regex matches.",
                    )?;
                    append(&mut output, &offset(occurrence).to_string())?;
                }
                Part::MatchText => append(
                    &mut output,
                    match_text.ok_or("A result has no retained matched text")?,
                )?,
                Part::UserId | Part::GroupId => {
                    let id = if matches!(part, Part::UserId) {
                        owner_uid
                    } else {
                        owner_gid
                    };
                    if let Some(id) = id {
                        append(&mut output, &id.to_string())?;
                    }
                }
                Part::Text(text) => append(&mut output, text)?,
                Part::Path => append(&mut output, path.to_str().ok_or_else(invalid_path)?)?,
                Part::Url | Part::MarkdownLink => {
                    let link = match part {
                        Part::Url => super::state::result_file_url(target),
                        _ => super::state::result_markdown_link(path, target),
                    }
                    .ok_or("Could not resolve the result’s file URL")?;
                    append(&mut output, &link)?;
                }
                Part::RelativePath => {
                    let root =
                        root.ok_or("Relative paths need results bound to an applied search root")?;
                    let relative = super::state::relative_result_path(root, path)?;
                    append(&mut output, relative.to_str().ok_or_else(invalid_path)?)?;
                }
                Part::Name => append(
                    &mut output,
                    path.file_name()
                        .and_then(std::ffi::OsStr::to_str)
                        .ok_or_else(invalid_path)?,
                )?,
                Part::Parent => append(
                    &mut output,
                    path.parent()
                        .and_then(Path::to_str)
                        .ok_or_else(invalid_path)?,
                )?,
                Part::PathStem if !is_dir => append(
                    &mut output,
                    path.with_extension("").to_str().ok_or_else(invalid_path)?,
                )?,
                Part::PathStem => append(&mut output, path.to_str().ok_or_else(invalid_path)?)?,
                Part::NameStem => {
                    let name = if is_dir {
                        path.file_name()
                    } else {
                        path.file_stem()
                    };
                    append(
                        &mut output,
                        name.and_then(std::ffi::OsStr::to_str)
                            .ok_or_else(invalid_path)?,
                    )?;
                }
            }
        }
        if nul_terminated {
            if output.as_bytes()[record_start..].contains(&0) {
                return Err("A formatted result contains a NUL byte".into());
            }
            append(&mut output, "\0")?;
        }
        count += 1;
    }
    Ok((count > 0).then_some((output, count)))
}

fn parse(mut template: &str) -> Result<Vec<Part<'_>>, String> {
    if template.is_empty() || template.len() > MAX_TEMPLATE_BYTES {
        return Err("Enter a template between 1 byte and 4 KiB".into());
    }
    let mut parts = Vec::new();
    while let Some(index) = template.find(['{', '}']) {
        let (literal, rest) = template.split_at(index);
        if !literal.is_empty() {
            parts.push(Part::Text(literal));
        }
        if rest.starts_with("{{") || rest.starts_with("}}") {
            parts.push(Part::Text(&rest[..1]));
            template = &rest[2..];
            continue;
        }
        let Some(rest) = rest.strip_prefix('{') else {
            return Err("Use }} for a literal closing brace".into());
        };
        let Some((field, tail)) = rest.split_once('}') else {
            return Err("The template has an unclosed field".into());
        };
        parts.push(match field {
            "" => Part::Path,
            "/" => Part::Name,
            "relative" => Part::RelativePath,
            "url" => Part::Url,
            "markdown-link" => Part::MarkdownLink,
            "line" => Part::Coordinate(|position| position.line),
            "column" => Part::Coordinate(|position| position.column),
            "byte-column" => Part::Coordinate(|position| position.byte_column),
            "match" => Part::MatchText,
            "start-byte-offset" => Part::OccurrenceOffset(|row| row.start_byte_offset),
            "end-byte-offset" => Part::OccurrenceOffset(|row| row.end_byte_offset),
            "uid" => Part::UserId,
            "gid" => Part::GroupId,
            "end-line" => Part::Coordinate(|position| position.end_line),
            "end-byte-column" => Part::Coordinate(|position| position.end_byte_column),
            "//" => Part::Parent,
            "." => Part::PathStem,
            "/." => Part::NameStem,
            _ => return Err(format!("Unknown template field {{{field}}}")),
        });
        template = tail;
    }
    if !template.is_empty() {
        parts.push(Part::Text(template));
    }
    Ok(parts)
}

fn append(output: &mut String, text: &str) -> Result<(), String> {
    if output.len().saturating_add(text.len()) > MAX_OUTPUT_BYTES {
        return Err("Formatted results exceed 1 MiB".into());
    }
    output.push_str(text);
    Ok(())
}
