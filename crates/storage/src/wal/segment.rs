//! Segment files: naming, header, creation and listing.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::{Error, Result, SeqNo};

/// Identifies a segment file.
const MAGIC: [u8; 8] = *b"CDBWAL\0\0";

/// Format version, bumped whenever the layout changes.
const VERSION: u16 = 1;

/// Size of the segment header: magic, version and 6 reserved bytes.
pub(crate) const HEADER_LEN: usize = 16;

const EXTENSION: &str = ".wal";

/// Digits in a segment name: enough for any `u64`, so that alphabetical
/// order is numeric order.
const NAME_DIGITS: usize = 20;

fn header() -> [u8; HEADER_LEN] {
    let mut header = [0; HEADER_LEN];
    header[..8].copy_from_slice(&MAGIC);
    header[8..10].copy_from_slice(&VERSION.to_le_bytes());
    header
}

/// Checks that `data` starts with a valid header, explaining the problem if
/// not.
pub(crate) fn check_header(data: &[u8]) -> std::result::Result<(), String> {
    let header = data
        .get(..HEADER_LEN)
        .ok_or_else(|| format!("{} bytes is too short for a header", data.len()))?;
    if header[..8] != MAGIC {
        return Err("not a write-ahead log segment".into());
    }
    let version = u16::from_le_bytes([header[8], header[9]]);
    if version != VERSION {
        return Err(format!("unsupported format version {version}"));
    }
    Ok(())
}

/// The file name of the segment whose first record has sequence `first`.
pub(crate) fn file_name(first: SeqNo) -> String {
    format!("{:0width$}{EXTENSION}", first.get(), width = NAME_DIGITS)
}

fn parse_name(name: &str) -> Option<SeqNo> {
    let digits = name.strip_suffix(EXTENSION)?;
    if digits.len() != NAME_DIGITS || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().map(SeqNo::new)
}

/// The segments in `dir`, in log order. Other files are ignored, but a
/// `.wal` file with a malformed name is reported, since it may be a damaged
/// segment.
pub(crate) fn list(dir: &Path) -> Result<Vec<(SeqNo, PathBuf)>> {
    let mut segments = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.ends_with(EXTENSION) {
            continue;
        }
        let first = parse_name(name).ok_or_else(|| {
            Error::Corruption(format!("unexpected segment name {}", path.display()))
        })?;
        segments.push((first, path));
    }
    segments.sort();
    Ok(segments)
}

/// Creates the segment that starts at `first`, durably: the header is synced
/// and so is the directory, without which the new file could vanish in a
/// crash.
///
/// On failure the half-made file is removed and the error is
/// [`Error::Io`], safe to retry. If even the removal fails, the error is
/// [`Error::Failed`], because the directory is in a state we did not choose.
pub(crate) fn create(dir: &Path, first: SeqNo) -> Result<File> {
    let path = dir.join(file_name(first));
    let mut file = OpenOptions::new()
        .append(true)
        .create_new(true)
        .open(&path)?;
    let written = file
        .write_all(&header())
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

/// Makes changes to the directory's entries, such as a created or removed
/// file, durable.
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_sort_in_log_order() {
        assert_eq!(file_name(SeqNo::new(1)), "00000000000000000001.wal");
        assert!(file_name(SeqNo::new(9)) < file_name(SeqNo::new(10)));
        assert_eq!(
            parse_name(&file_name(SeqNo::new(u64::MAX))),
            Some(SeqNo::new(u64::MAX))
        );
        assert_eq!(parse_name("1.wal"), None);
        assert_eq!(parse_name("0000000000000000000x.wal"), None);
    }

    #[test]
    fn header_is_checked() {
        assert_eq!(check_header(&header()), Ok(()));
        assert!(check_header(&header()[..15]).is_err());
        assert!(check_header(&[0; HEADER_LEN]).is_err());
        let mut future = header();
        future[8] = 2;
        assert!(check_header(&future).is_err());
    }
}
