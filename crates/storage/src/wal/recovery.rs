//! Reading the log back on open, and repairing a torn tail.
//!
//! A segment is closed only once it is entirely on disk, so an invalid
//! record in a closed segment is corruption. In the active segment, each
//! write waits for its sync before the next starts, so at most the last
//! record can be torn, and it was never acknowledged: dropping it loses
//! nothing promised. The difficulty is telling that torn record apart from
//! corruption, which must stop the storage instead (`docs/design.md` §13):
//!
//! - an invalid record followed by any valid one is corruption;
//! - an invalid stretch longer than one record cannot be a single torn
//!   write, so it is corruption too;
//! - otherwise it is a torn write, and the segment is truncated before it.
//!
//! The scan for a valid record after the invalid one is what catches a
//! flipped bit in a length field that makes a record seem to run past the
//! end of the file.
//!
//! One case cannot be told apart: a complete final record with a flipped bit
//! looks exactly like a torn one, and is dropped. It can only be the latest
//! write, and only if the disk damaged it after acknowledging it.

use std::fs::{self, OpenOptions};
use std::path::Path;

use super::record::{self, MAX_RECORD_LEN};
use super::segment::{self, HEADER_LEN};
use super::{Position, RecoveredBatch};
use crate::{Error, Result, SeqNo};

/// What recovery found.
pub(crate) struct Recovered {
    pub(crate) last_seq: SeqNo,
    /// The segment to keep appending to, if one survived: its first sequence
    /// number and its length after any repair.
    pub(crate) active: Option<(SeqNo, u64)>,
}

/// Replays every segment in `dir` into `apply`, in order, repairing a torn
/// tail in the last one.
pub(crate) fn recover(
    dir: &Path,
    apply: &mut impl FnMut(RecoveredBatch) -> Result<()>,
) -> Result<Recovered> {
    let segments = segment::list(dir)?;
    let count = segments.len();
    let mut last_seq = SeqNo::ZERO;
    let mut active = None;

    for (index, (first, path)) in segments.into_iter().enumerate() {
        let is_last = index + 1 == count;
        let corrupt = |offset: usize, problem: &str| corruption(&path, offset, problem);

        if first != last_seq.next() {
            return Err(corrupt(
                0,
                &format!("segment should start at sequence {}", last_seq.next()),
            ));
        }
        let data = fs::read(&path)?;
        if let Err(problem) = segment::check_header(&data) {
            // A crash while creating the newest segment leaves at most its
            // header, partly written. Nothing in it was acknowledged.
            if is_last && data.len() <= HEADER_LEN {
                fs::remove_file(&path)?;
                segment::sync_dir(dir)?;
                break;
            }
            return Err(corrupt(0, &problem));
        }

        let mut offset = HEADER_LEN;
        while offset < data.len() {
            match record::decode(&data[offset..]) {
                Some(record) if record.seq == last_seq.next() => {
                    apply(RecoveredBatch {
                        seq: record.seq,
                        ops: record.ops,
                        position: Position {
                            segment: first,
                            offset: offset as u64,
                        },
                    })?;
                    last_seq = record.seq;
                    offset += record.len;
                }
                Some(record) => {
                    return Err(corrupt(
                        offset,
                        &format!("sequence {} follows {last_seq}", record.seq),
                    ));
                }
                None if is_last && is_torn_tail(&data[offset..], last_seq) => {
                    let file = OpenOptions::new().write(true).open(&path)?;
                    file.set_len(offset as u64)?;
                    file.sync_data()?;
                    break;
                }
                None => return Err(corrupt(offset, "invalid record")),
            }
        }

        if is_last {
            active = Some((first, offset as u64));
        } else if offset == HEADER_LEN {
            return Err(corrupt(offset, "closed segment holds no records"));
        }
    }

    Ok(Recovered { last_seq, active })
}

/// Whether `tail`, which starts with an invalid record, can be a single
/// write that a crash interrupted.
fn is_torn_tail(tail: &[u8], last_seq: SeqNo) -> bool {
    if tail.len() > MAX_RECORD_LEN {
        return false;
    }
    // Only a record that could come next counts, so bytes inside the torn
    // record that happen to decode as an older record are not mistaken for
    // acknowledged data.
    !(1..tail.len()).any(|start| record::decode(&tail[start..]).is_some_and(|r| r.seq > last_seq))
}

fn corruption(path: &Path, offset: usize, problem: &str) -> Error {
    Error::Corruption(format!("{} at offset {offset}: {problem}", path.display()))
}
