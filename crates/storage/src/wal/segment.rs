//! The log's files: naming, headers, creation and listing.
//!
//! The log holds two kinds of file. A segment is written by appends and
//! named after its first sequence number. A compacted file is written by a
//! log rewrite, holds the live records of a prefix of the log, and is named
//! after the last sequence number that prefix covered.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::fault::{self, Point};
use crate::{Error, Result, SeqNo};

/// One file of the log.
///
/// The derived order is log order: a compacted file holds older records
/// than any segment that sits beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SegmentId {
    /// A compacted file, holding the live records of every batch up to and
    /// including this sequence number.
    Compacted(SeqNo),
    /// A segment written by appends, named by its first sequence number.
    Log(SeqNo),
}

impl fmt::Display for SegmentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SegmentId::Compacted(through) => write!(f, "compacted file through {through}"),
            SegmentId::Log(first) => write!(f, "segment {first}"),
        }
    }
}

/// Identifies a segment.
const MAGIC: [u8; 8] = *b"CDBWAL\0\0";

/// Identifies a compacted file.
const COMPACTED_MAGIC: [u8; 8] = *b"CDBCMP\0\0";

/// Format version, bumped whenever the layout changes.
const VERSION: u16 = 1;

/// Size of a segment header: magic, version and 6 reserved bytes.
pub(crate) const HEADER_LEN: usize = 16;

/// Size of a compacted file's header: a segment's, then the last sequence
/// number it covers, which must match its name.
pub(crate) const COMPACTED_HEADER_LEN: usize = 24;

const EXTENSION: &str = ".wal";

const COMPACTED_PREFIX: &str = "compacted-";

/// Suffix of a compacted file still being written. It becomes part of the
/// log only when renamed without it.
const TEMPORARY_SUFFIX: &str = ".tmp";

/// Digits in a file name: enough for any `u64`, so that alphabetical order
/// is numeric order.
const NAME_DIGITS: usize = 20;

/// Where records start in the file `id`.
pub(crate) fn header_len(id: SegmentId) -> usize {
    match id {
        SegmentId::Compacted(_) => COMPACTED_HEADER_LEN,
        SegmentId::Log(_) => HEADER_LEN,
    }
}

pub(crate) fn header(id: SegmentId) -> Vec<u8> {
    let mut header = vec![0; header_len(id)];
    header[8..10].copy_from_slice(&VERSION.to_le_bytes());
    match id {
        SegmentId::Compacted(through) => {
            header[..8].copy_from_slice(&COMPACTED_MAGIC);
            header[16..24].copy_from_slice(&through.get().to_le_bytes());
        }
        SegmentId::Log(_) => header[..8].copy_from_slice(&MAGIC),
    }
    header
}

/// Checks that `data` starts with a valid header for the file `id`,
/// explaining the problem if not.
pub(crate) fn check_header(id: SegmentId, data: &[u8]) -> std::result::Result<(), String> {
    let header = data
        .get(..header_len(id))
        .ok_or_else(|| format!("{} bytes is too short for a header", data.len()))?;
    let expected = self::header(id);
    if header[..8] != expected[..8] {
        return Err(match id {
            SegmentId::Compacted(_) => "not a compacted log file".into(),
            SegmentId::Log(_) => "not a write-ahead log segment".into(),
        });
    }
    let version = u16::from_le_bytes([header[8], header[9]]);
    if version != VERSION {
        return Err(format!("unsupported format version {version}"));
    }
    if header[16..] != expected[16..] {
        return Err("header does not match the file name".into());
    }
    Ok(())
}

/// The file name of `id`.
pub(crate) fn file_name(id: SegmentId) -> String {
    match id {
        SegmentId::Compacted(through) => format!(
            "{COMPACTED_PREFIX}{:0width$}{EXTENSION}",
            through.get(),
            width = NAME_DIGITS
        ),
        SegmentId::Log(first) => {
            format!("{:0width$}{EXTENSION}", first.get(), width = NAME_DIGITS)
        }
    }
}

/// The name a compacted file has while it is being written.
pub(crate) fn temporary_name(id: SegmentId) -> String {
    format!("{}{TEMPORARY_SUFFIX}", file_name(id))
}

fn parse_name(name: &str) -> Option<SegmentId> {
    let stem = name.strip_suffix(EXTENSION)?;
    let (digits, make): (_, fn(SeqNo) -> SegmentId) = match stem.strip_prefix(COMPACTED_PREFIX) {
        Some(digits) => (digits, SegmentId::Compacted),
        None => (stem, SegmentId::Log),
    };
    if digits.len() != NAME_DIGITS || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().map(|seq| make(SeqNo::new(seq)))
}

/// The files of the log in `dir`, in log order. Other files are ignored, but
/// a `.wal` file with a malformed name is reported, since it may be a
/// damaged one.
pub(crate) fn list(dir: &Path) -> Result<Vec<(SegmentId, PathBuf)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.ends_with(EXTENSION) {
            continue;
        }
        let id = parse_name(name).ok_or_else(|| {
            Error::Corruption(format!("unexpected log file name {}", path.display()))
        })?;
        files.push((id, path));
    }
    files.sort();
    Ok(files)
}

/// Removes compacted files whose writing never finished, left by a crash
/// during a log rewrite. They never became part of the log.
pub(crate) fn remove_temporaries(dir: &Path) -> Result<()> {
    let mut removed = false;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let unfinished = name
            .strip_suffix(TEMPORARY_SUFFIX)
            .and_then(parse_name)
            .is_some_and(|id| matches!(id, SegmentId::Compacted(_)));
        if unfinished {
            fs::remove_file(&path)?;
            removed = true;
        }
    }
    if removed {
        sync_dir(dir)?;
    }
    Ok(())
}

/// Removes `paths` from `dir`, durably. A file already gone is not an error.
pub(crate) fn remove_all(dir: &Path, paths: &[PathBuf]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    for (index, path) in paths.iter().enumerate() {
        if index > 0 {
            fault::inject(Point::RemoveFile)?;
        }
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    sync_dir(dir)?;
    Ok(())
}

/// Creates the segment that starts at `first`, durably: the header is synced
/// and so is the directory, without which the new file could vanish in a
/// crash.
///
/// On failure the half-made file is removed and the error is
/// [`Error::Io`], safe to retry. If even the removal fails, the error is
/// [`Error::Failed`], because the directory is in a state we did not choose.
pub(crate) fn create(dir: &Path, first: SeqNo) -> Result<File> {
    let id = SegmentId::Log(first);
    let path = dir.join(file_name(id));
    let mut file = OpenOptions::new()
        .append(true)
        .create_new(true)
        .open(&path)?;
    let written = fault::write_all(Point::SegmentHeader, &mut file, &header(id))
        .and_then(|()| file.sync_data())
        .and_then(|()| sync_dir(dir));
    match written {
        Ok(()) => Ok(file),
        Err(error) => match fs::remove_file(&path) {
            Ok(()) => Err(Error::Io(error)),
            Err(removal) => Err(Error::Failed(format!(
                "creating {} failed ({error}) and it could not be removed: {removal}",
                path.display()
            ))),
        },
    }
}

/// Makes changes to the directory's entries, such as a created, renamed or
/// removed file, durable.
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(first: u64) -> SegmentId {
        SegmentId::Log(SeqNo::new(first))
    }

    fn compacted(through: u64) -> SegmentId {
        SegmentId::Compacted(SeqNo::new(through))
    }

    #[test]
    fn names_sort_in_log_order() {
        assert_eq!(file_name(log(1)), "00000000000000000001.wal");
        assert_eq!(
            file_name(compacted(3000)),
            "compacted-00000000000000003000.wal"
        );
        assert!(file_name(log(9)) < file_name(log(10)));
        for id in [log(u64::MAX), compacted(u64::MAX), compacted(0)] {
            assert_eq!(parse_name(&file_name(id)), Some(id));
        }
        assert_eq!(parse_name("1.wal"), None);
        assert_eq!(parse_name("0000000000000000000x.wal"), None);
        assert_eq!(parse_name("compacted-1.wal"), None);
        assert!(compacted(u64::MAX) < log(1));
    }

    #[test]
    fn header_is_checked() {
        assert_eq!(check_header(log(1), &header(log(1))), Ok(()));
        assert!(check_header(log(1), &header(log(1))[..15]).is_err());
        assert!(check_header(log(1), &[0; HEADER_LEN]).is_err());
        let mut future = header(log(1));
        future[8] = 2;
        assert!(check_header(log(1), &future).is_err());
    }

    #[test]
    fn compacted_header_must_match_its_name() {
        let id = compacted(42);
        assert_eq!(check_header(id, &header(id)), Ok(()));
        assert!(check_header(compacted(43), &header(id)).is_err());
        assert!(check_header(id, &header(log(42))).is_err());
        assert!(check_header(log(1), &header(id)).is_err());
    }

    #[test]
    fn only_unfinished_compacted_files_are_temporaries() {
        let dir = tempfile::TempDir::new().unwrap();
        let unfinished = dir.path().join(temporary_name(compacted(7)));
        let other = dir.path().join("notes.tmp");
        fs::write(&unfinished, b"partial").unwrap();
        fs::write(&other, b"not ours").unwrap();
        remove_temporaries(dir.path()).unwrap();
        assert!(!unfinished.exists());
        assert!(other.exists());
    }
}
