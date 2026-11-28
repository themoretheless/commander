//! Named, validated rename rules. Loading never executes a filesystem operation.
use crate::rename::RenameRule;
use serde::{Deserialize, Deserializer, Serialize};
use unicode_normalization::UnicodeNormalization;

pub const MAX_PRESETS: usize = 32;
const MAX_FIELD: usize = 4096;
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub rule: RenameRule,
    #[serde(default, skip_serializing_if = "crate::persistence::is_false")]
    pub at_launch: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Presets(Vec<Preset>);
fn key(name: &str) -> String {
    name.trim().to_lowercase().nfc().collect()
}
fn name(name: &str) -> Result<String, String> {
    let name: String = name.trim().nfc().collect();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err("Preset names need 1–64 characters without control characters".into());
    }
    Ok(name)
}
fn validate(rule: &RenameRule) -> Result<(), String> {
    if let Some(error) = rule.parent_affix.as_ref().and_then(|affix| affix.error()) {
        return Err(error.into());
    }
    if let Some(error) = rule
        .date_stamp
        .as_ref()
        .and_then(|stamp| stamp.format_error())
    {
        return Err(error.into());
    }
    if [
        &rule.find,
        &rule.replace,
        &rule.prefix,
        &rule.suffix,
        &rule.remove_prefix,
        &rule.remove_suffix,
    ]
    .into_iter()
    .chain(
        rule.extra_replacements
            .iter()
            .flat_map(|pair| [&pair.find, &pair.replace]),
    )
    .any(|field| field.len() > MAX_FIELD)
    {
        return Err("Preset fields are limited to 4096 UTF-8 bytes each".into());
    }
    if rule
        .insert_text
        .as_ref()
        .is_some_and(|insert| insert.offset > 255 || insert.text.len() > MAX_FIELD)
    {
        return Err(
            "Preset insertion needs an offset of 0–255 and at most 4096 UTF-8 bytes".into(),
        );
    }
    if rule
        .remove_range
        .is_some_and(|range| range.offset > 255 || !(1..=255).contains(&range.count))
    {
        return Err("Preset removal needs an offset of 0–255 and a count of 1–255".into());
    }
    if rule
        .stem_limit
        .is_some_and(|limit| !(1..=255).contains(&limit))
    {
        return Err("Preset stem limit must be between 1 and 255".into());
    }
    if rule.numbering.is_some_and(|numbering| {
        numbering.pad > 6
            || !(-1000..=1000).contains(&numbering.step)
            || !(-100_000..=100_000).contains(&numbering.start)
    }) {
        return Err("Preset numbering is outside the editor's supported range".into());
    }
    if let Some(error) = crate::rename::regex_error(rule) {
        return Err(format!("Invalid preset regex: {error}"));
    }
    Ok(())
}
impl Presets {
    pub fn launch_preset(&self) -> Option<&Preset> {
        self.0.iter().find(|preset| preset.at_launch)
    }
    pub fn set_launch(&mut self, label: Option<&str>) -> Result<(), String> {
        let selected = match label {
            Some(label) => Some(
                self.0
                    .iter()
                    .position(|preset| key(&preset.name) == key(label))
                    .ok_or("Select a saved preset first")?,
            ),
            None => None,
        };
        for (index, preset) in self.0.iter_mut().enumerate() {
            preset.at_launch = selected == Some(index);
        }
        Ok(())
    }
    pub fn items(&self) -> &[Preset] {
        &self.0
    }
    pub fn get(&self, label: &str) -> Option<&Preset> {
        let wanted = key(label);
        self.0.iter().find(|preset| key(&preset.name) == wanted)
    }
    pub fn add(&mut self, label: &str, rule: RenameRule) -> Result<String, String> {
        let label = name(label)?;
        validate(&rule)?;
        if self.get(&label).is_some() {
            return Err("A preset with this name exists; use Update selected".into());
        }
        if self.0.len() == MAX_PRESETS {
            return Err("At most 32 rename presets can be saved".into());
        }
        self.0.push(Preset {
            name: label.clone(),
            rule,
            at_launch: false,
        });
        Ok(label)
    }
    pub fn update(&mut self, label: &str, rule: RenameRule) -> Result<(), String> {
        validate(&rule)?;
        let wanted = key(label);
        let preset = self
            .0
            .iter_mut()
            .find(|preset| key(&preset.name) == wanted)
            .ok_or("Select a saved preset first")?;
        preset.rule = rule;
        Ok(())
    }
    /// Rename only the saved label, preserving its rule and list position.
    pub fn rename(&mut self, source: &str, destination: &str) -> Result<String, String> {
        let destination = name(destination)?;
        let source_key = key(source);
        let index = self
            .0
            .iter()
            .position(|preset| key(&preset.name) == source_key)
            .ok_or("Select a saved preset first")?;
        if self
            .0
            .iter()
            .enumerate()
            .any(|(other, preset)| other != index && key(&preset.name) == key(&destination))
        {
            return Err("A preset with this name exists".into());
        }
        self.0[index].name = destination.clone();
        Ok(destination)
    }
    /// Copy the saved rule, never the editor's potentially unsaved changes.
    pub fn duplicate(&mut self, source: &str, destination: &str) -> Result<String, String> {
        let rule = self
            .get(source)
            .ok_or("Select a saved preset first")?
            .rule
            .clone();
        self.add(destination, rule)
    }
    /// Explicit sorting changes persisted order without modifying saved rules.
    pub fn sort_names(&mut self, descending: bool) -> bool {
        let before: Vec<String> = self.0.iter().map(|preset| preset.name.clone()).collect();
        self.0.sort_by_cached_key(|preset| key(&preset.name));
        if descending {
            self.0.reverse();
        }
        self.0.iter().map(|preset| &preset.name).ne(before.iter())
    }
    pub fn position(&self, label: &str) -> Option<usize> {
        let wanted = key(label);
        self.0.iter().position(|preset| key(&preset.name) == wanted)
    }
    pub fn move_selected(&mut self, label: &str, down: bool) -> bool {
        let Some(index) = self.position(label) else {
            return false;
        };
        let target = if down {
            index.checked_add(1).filter(|&next| next < self.0.len())
        } else {
            index.checked_sub(1)
        };
        let Some(target) = target else {
            return false;
        };
        self.0.swap(index, target);
        true
    }
    pub fn remove(&mut self, label: &str) -> bool {
        let wanted = key(label);
        let before = self.0.len();
        self.0.retain(|preset| key(&preset.name) != wanted);
        self.0.len() != before
    }
}
impl<'de> Deserialize<'de> for Presets {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let entries = Vec::<Preset>::deserialize(deserializer)?;
        if entries.len() > MAX_PRESETS {
            return Err(serde::de::Error::custom("too many rename presets"));
        }
        let mut presets = Self::default();
        for entry in entries {
            if entry.at_launch && presets.launch_preset().is_some() {
                return Err(serde::de::Error::custom("multiple rename launch presets"));
            }
            let label = presets
                .add(&entry.name, entry.rule)
                .map_err(serde::de::Error::custom)?;
            if entry.at_launch {
                presets
                    .set_launch(Some(&label))
                    .map_err(serde::de::Error::custom)?;
            }
        }
        Ok(presets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parent_folder_policy_round_trips_and_rejects_invalid_parameters() {
        let mut presets = Presets::default();
        let mut rule = RenameRule {
            parent_affix: Some(crate::rename::ParentAffix {
                depth: 2,
                separator: " - ".into(),
                suffix: true,
            }),
            ..Default::default()
        };
        presets.add("Folder", rule.clone()).unwrap();
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
        for (depth, separator) in [
            (0, "_".into()),
            (33, "_".into()),
            (1, "/".into()),
            (1, "x".repeat(33)),
        ] {
            rule.parent_affix = Some(crate::rename::ParentAffix {
                depth,
                separator,
                suffix: false,
            });
            assert!(presets.add("bad", rule.clone()).is_err());
        }
        assert_eq!(presets, restored);
    }

    #[test]
    fn ordering_keeps_rule_identity_launch_choice_and_serialized_order() {
        let mut presets = Presets::default();
        for label in ["Zulu", "éclair", "alpha", "Бета"] {
            presets
                .add(
                    label,
                    RenameRule {
                        prefix: label.into(),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        presets.set_launch(Some("éclair")).unwrap();
        assert!(presets.sort_names(false));
        assert_eq!(
            presets
                .items()
                .iter()
                .map(|preset| preset.name.as_str())
                .collect::<Vec<_>>(),
            ["alpha", "Zulu", "éclair", "Бета"]
        );
        assert!(!presets.sort_names(false));
        assert!(presets.move_selected("E\u{301}CLAIR", false));
        assert_eq!(presets.position("éclair"), Some(1));
        assert!(presets.move_selected("éclair", true));
        assert!(presets.sort_names(true));
        assert!(!presets.sort_names(true));
        let before = presets.clone();
        assert!(!presets.move_selected("Бета", false));
        assert!(!presets.move_selected("alpha", true));
        assert!(!presets.move_selected("missing", true));
        assert_eq!(presets, before);
        for preset in presets.items() {
            assert_eq!(preset.rule.prefix, preset.name);
        }
        assert_eq!(presets.launch_preset().unwrap().name, "éclair");
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
        assert!(!Presets::default().sort_names(false));
    }

    #[test]
    fn launch_selection_survives_rename_update_and_roundtrip_but_not_copy_or_removal() {
        let mut presets = Presets::default();
        presets.add("First", RenameRule::default()).unwrap();
        presets.add("Second", RenameRule::default()).unwrap();
        assert!(presets.launch_preset().is_none());
        assert!(
            !serde_json::to_string(&presets)
                .unwrap()
                .contains("at_launch")
        );
        presets.set_launch(Some("FIRST")).unwrap();
        presets.rename("First", "Renamed").unwrap();
        presets
            .update(
                "Renamed",
                RenameRule {
                    prefix: "new_".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        presets.duplicate("Renamed", "Copy").unwrap();
        assert!(!presets.get("Copy").unwrap().at_launch);
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
        assert_eq!(restored.launch_preset().unwrap().rule.prefix, "new_");
        let before = presets.clone();
        assert!(presets.set_launch(Some("missing")).is_err());
        assert_eq!(presets, before);
        presets.set_launch(Some("Second")).unwrap();
        assert!(!presets.get("Renamed").unwrap().at_launch);
        presets.remove("Second");
        assert!(presets.launch_preset().is_none());
        presets.set_launch(Some("Copy")).unwrap();
        presets.set_launch(None).unwrap();
        assert!(presets.launch_preset().is_none());
    }

    #[test]
    fn launch_deserialization_accepts_legacy_and_rejects_ambiguous_defaults() {
        let legacy: Presets = serde_json::from_str(r#"[{"name":"Old","rule":{}}]"#).unwrap();
        assert!(legacy.launch_preset().is_none());
        assert!(serde_json::from_str::<Presets>(r#"[{"name":"A","rule":{},"at_launch":true},{"name":"B","rule":{},"at_launch":true}]"#).is_err());
    }

    #[test]
    fn rename_and_duplicate_preserve_saved_rules_and_reject_collisions_atomically() {
        let mut presets = Presets::default();
        let rule = RenameRule {
            prefix: "saved_".into(),
            date_stamp: Some(crate::rename::DateStamp::default()),
            ..Default::default()
        };
        presets.add("Photos", rule.clone()).unwrap();
        presets.add("Other", RenameRule::default()).unwrap();
        assert_eq!(presets.rename("PHOTOS", "  ФОТО  ").unwrap(), "ФОТО");
        assert_eq!(presets.items()[0].name, "ФОТО");
        assert_eq!(presets.get("фото").unwrap().rule, rule);
        // Own case-only rename is allowed, another canonical name is not.
        presets.rename("фото", "Фото").unwrap();
        for (source, target) in [
            ("Фото", "OTHER"),
            ("Фото", ""),
            ("missing", "new"),
            ("Фото", "bad\nname"),
        ] {
            let before = presets.clone();
            assert!(presets.rename(source, target).is_err());
            assert_eq!(presets, before);
        }
        presets.duplicate("фото", "Copy").unwrap();
        presets
            .update(
                "Copy",
                RenameRule {
                    suffix: "_edited".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(presets.get("Фото").unwrap().rule, rule);
        for (source, target) in [("Фото", "copy"), ("missing", "new"), ("Фото", "")] {
            let before = presets.clone();
            assert!(presets.duplicate(source, target).is_err());
            assert_eq!(presets, before);
        }
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
    }

    #[test]
    fn duplicate_respects_capacity_but_rename_works_at_capacity() {
        let mut presets = Presets::default();
        for index in 0..MAX_PRESETS {
            presets
                .add(&format!("Rule {index}"), RenameRule::default())
                .unwrap();
        }
        let before = presets.clone();
        assert!(presets.duplicate("Rule 0", "Extra").is_err());
        assert_eq!(presets, before);
        presets.rename("Rule 0", "Renamed").unwrap();
        assert_eq!(presets.items().len(), MAX_PRESETS);
        assert_eq!(presets.items()[0].name, "Renamed");
    }

    #[test]
    fn captured_date_policy_round_trips_without_saving_file_timestamps() {
        let mut presets = Presets::default();
        for (name, position) in [
            ("prefix", crate::rename::DatePosition::Prefix),
            ("suffix", crate::rename::DatePosition::Suffix),
        ] {
            presets
                .add(
                    name,
                    RenameRule {
                        date_stamp: Some(crate::rename::DateStamp {
                            format: "%Y-%m-%d_".into(),
                            source: crate::rename::DateSource::Modified,
                            position,
                        }),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let json = serde_json::to_string(&presets).unwrap();
        let restored: Presets = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, presets);
        let mut invalid = RenameRule {
            date_stamp: Some(crate::rename::DateStamp::default()),
            ..Default::default()
        };
        invalid.date_stamp.as_mut().unwrap().format = "%#z".into();
        assert!(presets.add("bad", invalid).is_err());
        assert!(!json.contains("modified"));
    }

    #[test]
    fn keep_and_remove_range_actions_round_trip_in_presets() {
        let mut presets = Presets::default();
        for action in [
            crate::rename::RangeAction::Remove,
            crate::rename::RangeAction::Keep,
        ] {
            let rule = RenameRule {
                range_action: action,
                remove_range: Some(crate::rename::RemoveRange {
                    offset: 4,
                    count: 8,
                    from_end: true,
                }),
                ..Default::default()
            };
            presets.add(action.label(), rule).unwrap();
        }
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
    }

    #[test]
    fn letter_counter_formats_round_trip_with_signed_numbering() {
        let mut presets = Presets::default();
        for format in [
            crate::rename::NumberFormat::Decimal,
            crate::rename::NumberFormat::LowerLetters,
            crate::rename::NumberFormat::UpperLetters,
        ] {
            let rule = RenameRule {
                number_format: format,
                numbering: Some(crate::rename::Numbering {
                    start: -27,
                    step: -1,
                    pad: 6,
                }),
                ..Default::default()
            };
            let label = match format {
                crate::rename::NumberFormat::Decimal => "decimal",
                crate::rename::NumberFormat::LowerLetters => "lowercase",
                crate::rename::NumberFormat::UpperLetters => "uppercase",
            };
            presets.add(label, rule).unwrap();
        }
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
    }

    #[test]
    fn character_targets_round_trip_in_presets() {
        let mut presets = Presets::default();
        for target in [
            crate::rename::CharacterTarget::Stem,
            crate::rename::CharacterTarget::Extension,
            crate::rename::CharacterTarget::WholeName,
        ] {
            let rule = RenameRule {
                character_target: target,
                ..Default::default()
            };
            presets.add(target.label(), rule).unwrap();
        }
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
    }

    #[test]
    fn insertion_presets_round_trip_and_reject_unsupported_text_or_offset() {
        use crate::rename::InsertText;
        let mut presets = Presets::default();
        let rule = RenameRule {
            insert_text: Some(InsertText {
                text: "文".into(),
                offset: 255,
                from_end: true,
                overwrite: true,
            }),
            ..Default::default()
        };
        presets.add("insert", rule.clone()).unwrap();
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored.get("insert").unwrap().rule, rule);
        for (offset, text) in [(256, "ok".to_owned()), (0, "文".repeat(1366))] {
            let invalid = RenameRule {
                insert_text: Some(InsertText {
                    offset,
                    text,
                    from_end: false,
                    overwrite: false,
                }),
                ..Default::default()
            };
            assert!(presets.update("insert", invalid).is_err());
            assert_eq!(presets.get("insert").unwrap().rule, rule);
        }
    }

    #[test]
    fn removal_range_presets_round_trip_and_reject_editor_overflow() {
        use crate::rename::RemoveRange;
        let mut presets = Presets::default();
        let rule = RenameRule {
            remove_range: Some(RemoveRange {
                offset: 255,
                count: 255,
                from_end: true,
            }),
            ..Default::default()
        };
        presets.add("range", rule.clone()).unwrap();
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored.get("range").unwrap().rule, rule);
        for (offset, count) in [(256, 1), (0, 0), (0, 256)] {
            let invalid = RenameRule {
                remove_range: Some(RemoveRange {
                    offset,
                    count,
                    from_end: false,
                }),
                ..Default::default()
            };
            assert!(presets.update("range", invalid).is_err());
            assert_eq!(presets.get("range").unwrap().rule, rule);
        }
    }

    #[test]
    fn replacement_chain_presets_validate_bounds_and_round_trip() {
        let rule = RenameRule {
            extra_replacements: vec![crate::rename::ReplacementPair {
                find: "old".into(),
                replace: "new".into(),
            }],
            ..Default::default()
        };
        let mut presets = Presets::default();
        presets.add("Chain", rule.clone()).unwrap();
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored.items()[0].rule, rule);
        let mut invalid = rule;
        invalid.extra_replacements[0].replace = "x".repeat(4097);
        assert!(presets.add("Too long", invalid).is_err());
        assert!(
            presets
                .add(
                    "Blank",
                    RenameRule {
                        extra_replacements: vec![crate::rename::ReplacementPair::default()],
                        ..Default::default()
                    }
                )
                .is_err()
        );
    }

    #[test]
    fn number_position_round_trips_in_named_presets() {
        let mut presets = Presets::default();
        for number_position in [
            crate::rename::NumberPosition::BeforeName,
            crate::rename::NumberPosition::AfterName,
            crate::rename::NumberPosition::CounterOnly,
        ] {
            presets
                .add(
                    number_position.label(),
                    RenameRule {
                        number_position,
                        numbering: Some(crate::rename::Numbering {
                            start: -3,
                            step: -1,
                            pad: 2,
                        }),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
    }

    #[test]
    fn signed_numbering_round_trips_in_presets() {
        let mut presets = Presets::default();
        for (name, start, step) in [
            ("descending", 10, -2),
            ("negative", -10, -1),
            ("constant", -1, 0),
        ] {
            presets
                .add(
                    name,
                    RenameRule {
                        numbering: Some(crate::rename::Numbering {
                            start,
                            step,
                            pad: 3,
                        }),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
    }

    #[test]
    fn independent_extension_case_round_trips_in_named_presets() {
        let mut presets = Presets::default();
        for (name, extension_case) in [
            ("keep", crate::rename::ExtensionCase::Keep),
            ("lower", crate::rename::ExtensionCase::Lower),
            ("upper", crate::rename::ExtensionCase::Upper),
        ] {
            presets
                .add(
                    name,
                    RenameRule {
                        case: crate::rename::CaseMode::Capitalize,
                        extension_case,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
    }

    #[test]
    fn stem_limit_presets_round_trip_and_reject_unsupported_bounds() {
        let mut presets = Presets::default();
        for limit in [1, 32, 255] {
            presets
                .add(
                    &format!("limit-{limit}"),
                    RenameRule {
                        stem_limit: Some(limit),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
        for limit in [0, 256, usize::MAX] {
            assert!(
                presets
                    .add(
                        "bad",
                        RenameRule {
                            stem_limit: Some(limit),
                            ..Default::default()
                        }
                    )
                    .is_err()
            );
        }
    }

    #[test]
    fn removal_affixes_round_trip_and_enforce_field_bounds() {
        let mut presets = Presets::default();
        let rule = RenameRule {
            remove_prefix: "backup_".into(),
            remove_suffix: ".old".into(),
            ..Default::default()
        };
        presets.add("cleanup", rule.clone()).unwrap();
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
        for prefix in [true, false] {
            let mut oversized = rule.clone();
            if prefix {
                oversized.remove_prefix = "x".repeat(MAX_FIELD + 1);
            } else {
                oversized.remove_suffix = "x".repeat(MAX_FIELD + 1);
            }
            assert!(presets.add("oversized", oversized).is_err());
        }
    }

    #[test]
    fn normalization_presets_round_trip_all_forms() {
        use crate::rename::NameNormalization;
        let mut presets = Presets::default();
        for normalization in [
            NameNormalization::Keep,
            NameNormalization::Nfc,
            NameNormalization::Nfd,
            NameNormalization::Nfkc,
            NameNormalization::Nfkd,
        ] {
            presets
                .add(
                    normalization.label(),
                    RenameRule {
                        normalization,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
    }

    #[test]
    fn capitalization_presets_round_trip() {
        let mut presets = Presets::default();
        for (name, case) in [
            ("first", crate::rename::CaseMode::Capitalize),
            ("words", crate::rename::CaseMode::TitleWords),
        ] {
            presets
                .add(
                    name,
                    RenameRule {
                        case,
                        trim_spaces: true,
                        collapse_repeats: true,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored, presets);
    }

    #[test]
    fn first_only_and_ignore_case_are_persisted_with_component_scope() {
        let mut presets = Presets::default();
        let rule = RenameRule {
            find: "txt".into(),
            replace: "$1".into(),
            ignore_case: true,
            first_only: true,
            literal_replacement: true,
            invalid_char_replacement: Some("_".into()),
            name_list: Some("one.txt\ntwo.txt".into()),
            replace_target: crate::rename::ReplaceTarget::Stem,
            ..Default::default()
        };
        presets.add("targeted", rule.clone()).unwrap();
        let encoded = serde_json::to_string(&presets).unwrap();
        let restored: Presets = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored.get("targeted").unwrap().rule, rule);
        assert!(
            serde_json::from_str::<Presets>(r#"[{"name":"bad","rule":{"first_only":"true"}}]"#)
                .is_err()
        );
    }

    #[test]
    fn replacement_target_round_trips_in_presets_and_old_rules_keep_whole_name() {
        let mut presets = Presets::default();
        for target in [
            crate::rename::ReplaceTarget::WholeName,
            crate::rename::ReplaceTarget::Stem,
            crate::rename::ReplaceTarget::Extension,
        ] {
            presets
                .add(
                    target.label(),
                    RenameRule {
                        find: "txt".into(),
                        replace: "log".into(),
                        replace_target: target,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let encoded = serde_json::to_string(&presets).unwrap();
        let restored: Presets = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored, presets);
        let legacy: Presets =
            serde_json::from_str(r#"[{"name":"old","rule":{"find":"txt"}}]"#).unwrap();
        assert_eq!(
            legacy.get("old").unwrap().rule.replace_target,
            crate::rename::ReplaceTarget::WholeName
        );
        assert!(
            serde_json::from_str::<Presets>(
                r#"[{"name":"bad","rule":{"replace_target":"Unknown"}}]"#
            )
            .is_err()
        );
    }

    #[test]
    fn presets_round_trip_and_update_only_when_explicitly_requested() {
        let mut presets = Presets::default();
        let rule = RenameRule {
            prefix: "Photo_".into(),
            numbering: Some(crate::rename::Numbering {
                start: 1,
                step: 2,
                pad: 3,
            }),
            ..Default::default()
        };
        presets.add(" Photos ", rule.clone()).unwrap();
        assert!(presets.add("PHOTOS", RenameRule::default()).is_err());
        assert_eq!(presets.get("photos").unwrap().rule, rule);
        let replacement = RenameRule {
            suffix: "_done".into(),
            ..Default::default()
        };
        presets.update("PHOTOS", replacement.clone()).unwrap();
        let restored: Presets =
            serde_json::from_str(&serde_json::to_string(&presets).unwrap()).unwrap();
        assert_eq!(restored.get("Photos").unwrap().rule, replacement);
        assert!(presets.remove("photos"));
        assert!(presets.items().is_empty());
    }
    #[test]
    fn imported_rules_cannot_request_unbounded_padding_or_invalid_patterns() {
        for rule in [
            RenameRule {
                numbering: Some(crate::rename::Numbering {
                    start: 1,
                    step: 1,
                    pad: usize::MAX,
                }),
                ..Default::default()
            },
            RenameRule {
                find: "[".into(),
                regex: true,
                ..Default::default()
            },
            RenameRule {
                prefix: "x".repeat(MAX_FIELD + 1),
                ..Default::default()
            },
        ] {
            let encoded = serde_json::to_string(&vec![Preset {
                name: "unsafe".into(),
                at_launch: false,
                rule,
            }])
            .unwrap();
            assert!(serde_json::from_str::<Presets>(&encoded).is_err());
        }
        let mut presets = Presets::default();
        presets.add("é", RenameRule::default()).unwrap();
        assert!(presets.add("e\u{301}", RenameRule::default()).is_err());
        for i in 1..MAX_PRESETS {
            presets.add(&i.to_string(), RenameRule::default()).unwrap();
        }
        assert!(presets.add("overflow", RenameRule::default()).is_err());
    }
}
