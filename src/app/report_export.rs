#[cfg(test)]
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

/// Resolve a bare name against the supplied directory.
pub(super) fn destination(input: &str, applied_root: Option<&Path>) -> Option<PathBuf> {
    let path = Path::new(input);
    if path.is_absolute() {
        return path.file_name().map(|_| path.to_path_buf());
    }
    let root = applied_root.filter(|root| root.is_absolute())?;
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(name)), None) if path.as_os_str() == name => Some(root.join(name)),
        _ => None,
    }
}

/// Publish a complete report without replacing a file or following a destination link.
pub(super) fn save_new(
    path: &Path,
    bytes: &[u8],
    number_on_collision: bool,
) -> io::Result<PathBuf> {
    crate::fs_util::write_new_file(path, number_on_collision, |file| file.write_all(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_export_name_uses_only_the_applied_root() {
        let directory = crate::testutil::TempDir::new();
        let root = directory.path();
        let expected = root.join("report.tsv");
        assert_eq!(
            destination("report.tsv", Some(root)),
            Some(expected.clone())
        );
        assert_eq!(
            destination(expected.to_str().unwrap(), None),
            Some(expected)
        );
        for input in [
            "",
            "..",
            "../report.tsv",
            "nested/report.tsv",
            "report.tsv/",
        ] {
            assert!(destination(input, Some(root)).is_none());
        }
        assert!(destination("report.tsv", None).is_none());
    }

    #[test]
    fn export_writes_exact_bytes_without_replacing_an_existing_report() {
        let directory = crate::testutil::TempDir::new();
        let path = directory.path().join("results.tsv");
        let report = b"name\tsize\na.txt\t20\n";
        save_new(&path, report, false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), report);
        assert_eq!(
            save_new(&path, b"replacement", false).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), report);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
        let numbered = save_new(&path, b"second report", true).unwrap();
        assert_eq!(numbered, directory.path().join("results 1.tsv"));
        assert_eq!(fs::read(numbered).unwrap(), b"second report");
        assert_eq!(fs::read(&path).unwrap(), report);
    }
}
