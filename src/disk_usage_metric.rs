//! Explicit measurement policy and loss-aware aggregation for recursive usage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SizeUnits {
    #[default]
    Binary,
    Decimal,
    Bytes,
    Kibibytes,
    Kilobytes,
}

impl SizeUnits {
    pub const ALL: [Self; 5] = [
        Self::Binary,
        Self::Decimal,
        Self::Bytes,
        Self::Kibibytes,
        Self::Kilobytes,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Binary => "Binary (KiB, MiB)",
            Self::Decimal => "Decimal (kB, MB)",
            Self::Bytes => "Exact bytes",
            Self::Kibibytes => "Fixed KiB",
            Self::Kilobytes => "Fixed kB",
        }
    }

    fn format(self, bytes: u64) -> String {
        let bytes = u128::from(bytes);
        let (base, labels) = match self {
            Self::Binary => (1024u128, ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"]),
            Self::Decimal => (1000u128, ["kB", "MB", "GB", "TB", "PB", "EB"]),
            Self::Bytes => return format!("{bytes} B"),
            Self::Kibibytes => {
                let rounded = (bytes * 10 + 512) / 1024;
                return if rounded == 0 && bytes > 0 {
                    "<0.1 KiB".to_string()
                } else {
                    format_scaled(rounded, 10, 1, "KiB")
                };
            }
            Self::Kilobytes => {
                let rounded = (bytes * 10 + 500) / 1000;
                return if rounded == 0 && bytes > 0 {
                    "<0.1 kB".to_string()
                } else {
                    format_scaled(rounded, 10, 1, "kB")
                };
            }
        };
        if bytes < base {
            return format!("{bytes} B");
        }
        let mut divisor = base;
        for (index, unit) in labels.into_iter().enumerate() {
            let decimals = if index < 2 { 1 } else { 2 };
            let scale = 10u128.pow(decimals);
            let rounded = (bytes * scale + divisor / 2) / divisor;
            if rounded < base * scale || index + 1 == labels.len() {
                return format_scaled(rounded, scale, decimals as usize, unit);
            }
            divisor *= base;
        }
        unreachable!("the final unit covers every byte value")
    }
}

fn format_scaled(rounded: u128, scale: u128, width: usize, unit: &str) -> String {
    format!("{}.{:0width$} {unit}", rounded / scale, rounded % scale)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    #[default]
    Logical,
    FileAllocation,
    FileCount,
}
impl Metric {
    pub fn label(self) -> &'static str {
        match self {
            Self::Logical => "Logical size",
            Self::FileAllocation => "File allocation",
            Self::FileCount => "File count",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Logical => "logical",
            Self::FileAllocation => "file_allocation",
            Self::FileCount => "file_count",
        }
    }
    pub fn unit(self) -> &'static str {
        if self == Self::FileCount {
            "entries"
        } else {
            "bytes"
        }
    }
    pub fn text(self, value: u64, status: Measurement, units: SizeUnits) -> String {
        if self == Self::FileCount {
            format!(
                "{}{value} entries",
                if status.complete() { "" } else { "≥" }
            )
        } else {
            format!(
                "{}{}",
                if status.complete() { "" } else { "≥" },
                units.format(value)
            )
        }
    }
    /// Directories are aggregate containers, never measured here. Allocation
    /// counts regular-file data blocks; links/special entries contribute zero.
    pub fn observe(self, metadata: &std::fs::Metadata) -> Option<u64> {
        match self {
            Self::Logical => Some(metadata.len()),
            Self::FileCount => Some(1),
            Self::FileAllocation if metadata.is_file() => crate::panel::allocated_size(metadata),
            Self::FileAllocation => Some(0),
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Measurement {
    pub unknown: usize,
    pub overflowed: bool,
}
impl Measurement {
    pub fn unknown() -> Self {
        Self {
            unknown: 1,
            overflowed: false,
        }
    }
    pub fn complete(self) -> bool {
        self.unknown == 0 && !self.overflowed
    }
    pub fn add(&mut self, bytes: &mut u64, more: u64, status: Self) {
        *bytes = bytes.checked_add(more).unwrap_or_else(|| {
            self.overflowed = true;
            u64::MAX
        });
        self.unknown = self.unknown.checked_add(status.unknown).unwrap_or_else(|| {
            self.overflowed = true;
            usize::MAX
        });
        self.overflowed |= status.overflowed;
    }
    pub fn value(self, bytes: u64) -> Option<u64> {
        self.complete().then_some(bytes)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn byte_units_use_distinct_bases_and_preserve_incomplete_measurements() {
        let complete = Measurement::default();
        assert_eq!(
            Metric::Logical.text(1000, complete, SizeUnits::Binary),
            "1000 B"
        );
        assert_eq!(
            Metric::Logical.text(1000, complete, SizeUnits::Decimal),
            "1.0 kB"
        );
        assert_eq!(
            Metric::Logical.text(999_999, complete, SizeUnits::Decimal),
            "1.0 MB"
        );
        assert_eq!(
            Metric::FileAllocation.text(1024, Measurement::unknown(), SizeUnits::Binary),
            "≥1.0 KiB"
        );
        assert_eq!(
            Metric::FileCount.text(1024, complete, SizeUnits::Decimal),
            "1024 entries"
        );
        assert_eq!(
            Metric::Logical.text(u64::MAX, complete, SizeUnits::Binary),
            "16.00 EiB"
        );
    }

    #[test]
    fn exact_and_fixed_units_never_promote_large_values() {
        let complete = Measurement::default();
        assert_eq!(
            Metric::Logical.text(u64::MAX, complete, SizeUnits::Bytes),
            "18446744073709551615 B"
        );
        assert_eq!(
            Metric::Logical.text(1_048_576, complete, SizeUnits::Kibibytes),
            "1024.0 KiB"
        );
        // A non-zero size must not round down to "0.0" in fixed units.
        assert_eq!(
            Metric::Logical.text(51, complete, SizeUnits::Kibibytes),
            "<0.1 KiB"
        );
        assert_eq!(
            Metric::Logical.text(52, complete, SizeUnits::Kibibytes),
            "0.1 KiB"
        );
        assert_eq!(
            Metric::Logical.text(1, complete, SizeUnits::Kilobytes),
            "<0.1 kB"
        );
        assert_eq!(
            Metric::Logical.text(1_000_000, complete, SizeUnits::Kilobytes),
            "1000.0 kB"
        );
        assert_eq!(
            Metric::FileAllocation.text(1024, Measurement::unknown(), SizeUnits::Bytes),
            "≥1024 B"
        );
        assert_eq!(
            Metric::FileCount.text(1024, complete, SizeUnits::Kilobytes),
            "1024 entries"
        );
    }

    #[test]
    fn unavailable_and_overflowed_measurements_never_become_complete_zero() {
        let mut state = Measurement::default();
        let mut bytes = 0;
        state.add(&mut bytes, 0, Measurement::default());
        assert_eq!(state.value(bytes), Some(0));
        state.add(&mut bytes, 8, Measurement::unknown());
        assert_eq!(bytes, 8);
        assert_eq!(state.unknown, 1);
        assert_eq!(state.value(bytes), None);
        state.add(&mut bytes, u64::MAX, Measurement::default());
        assert_eq!(bytes, u64::MAX);
        assert!(state.overflowed);
        assert_eq!(state.value(bytes), None);
        let mut count = Measurement {
            unknown: usize::MAX,
            overflowed: false,
        };
        count.add(&mut bytes, 0, Measurement::unknown());
        assert!(count.overflowed);
        assert_eq!(count.unknown, usize::MAX);
    }
}
