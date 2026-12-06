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
//!
//! # After a log rewrite
//!
//! A rewrite replaces a prefix of the log with one compacted file, and the
//! rename that names it is the moment it takes effect. A crash can leave
//! three kinds of leftover, each cleared here:
//!
//! - a compacted file still being written (`.tmp`), which never took effect;
//! - segments the compacted file covers, not yet removed;
//! - an older compacted file that a newer one covers.
//!
//! A compacted file is complete and synced before it is renamed, so any
//! invalid record in it is corruption. Its sequence numbers have gaps, where
//! the rewrite dropped batches with nothing live in them; they must only
//! increase and stay within what the file covers. The first segment after it
//! must start right after what it covers, so the segments that keep
//! receiving appends are still checked for gaps.

use std::path::{Path, PathBuf};

use super::record::{self, MAX_RECORD_LEN};
use super::segment::{self, HEADER_LEN, SegmentId};
use super::{Position, RecoveredBatch};
use crate::vfs::Dir;
use crate::{Error, Result, SeqNo};

/// What recovery found.
pub(crate) struct Recovered {
    pub(crate) last_seq: SeqNo,
    /// The segment to keep appending to, if one survived: its first sequence
    /// number and its length after any repair.
    pub(crate) active: Option<(SeqNo, u64)>,
}

/// Replays every file of the log in `dir` into `apply`, in order, repairing
/// a torn tail in the last segment and clearing what an interrupted rewrite
/// left behind.
///
/// `after` is the last batch already kept elsewhere — in the LSM, in table
/// files — or [`SeqNo::ZERO`]. Segments holding only batches up to it are
/// removed unread; the batches up to it in the first segment left are read
/// and checked but not applied; and the log must reach at least `after`.
pub(crate) fn recover(
    dir: &Dir,
    after: SeqNo,
    apply: &mut impl FnMut(RecoveredBatch) -> Result<()>,
) -> Result<Recovered> {
    segment::remove_temporaries(dir)?;
    let mut compacted = Vec::new();
    let mut segments = Vec::new();
    for (id, path) in segment::list(dir)? {
        match id {
            SegmentId::Compacted(through) => compacted.push((through, path)),
            SegmentId::Log(first) => segments.push((first, path)),
        }
    }

    let mut last_seq = SeqNo::ZERO;
    let mut covered = Vec::new();
    if let Some((through, path)) = compacted.pop() {
        // Only the newest compacted file counts: each one covers everything
        // an older one did.
        covered.extend(compacted.into_iter().map(|(_, path)| path));
        let next = through.next();
        if !segments.iter().any(|(first, _)| *first == next) {
            return Err(corruption(
                &path,
                0,
                &format!("no segment starts at sequence {next}, right after it"),
            ));
        }
        for batch in read_compacted(dir, &path, through)? {
            apply(batch)?;
        }
        last_seq = through;
        let (old, live): (Vec<_>, Vec<_>) = segments
            .into_iter()
            .partition(|(first, _)| *first <= through);
        covered.extend(old.into_iter().map(|(_, path)| path));
        segments = live;
    }

    if after > last_seq {
        // A segment ends where the next one starts, so one is entirely at or
        // before `after` when its successor starts by `after + 1`. The
        // segments are removed oldest first, but a crash keeps any subset of
        // the removals, so any of them may still be here.
        let next = after.next();
        let firsts: Vec<SeqNo> = segments.iter().map(|(first, _)| *first).collect();
        let mut live = Vec::new();
        for (index, segment) in segments.into_iter().enumerate() {
            if firsts
                .get(index + 1)
                .is_some_and(|following| *following <= next)
            {
                covered.push(segment.1);
            } else {
                live.push(segment);
            }
        }
        segments = live;
        // The first segment left may still hold batches up to `after`: the
        // storage does not start a segment where its flushes end. Replay
        // checks them, in order, but does not apply them.
        last_seq = match segments.first() {
            Some((first, _)) if *first <= after => SeqNo::new(first.get() - 1),
            _ => after,
        };
    }

    let mut recovered = replay_segments(dir, segments, last_seq, after, apply)?;
    recovered.last_seq = recovered.last_seq.max(after);
    // Only once everything replayed: a log that refuses to open is left as
    // it was found.
    segment::remove_all(dir, &covered)?;
    Ok(recovered)
}

/// Replays `segments`, which must continue right after `last_seq`, into
/// `apply` — all but the batches up to `skip_through`, which are checked
/// and passed over.
fn replay_segments(
    dir: &Dir,
    segments: Vec<(SeqNo, PathBuf)>,
    mut last_seq: SeqNo,
    skip_through: SeqNo,
    apply: &mut impl FnMut(RecoveredBatch) -> Result<()>,
) -> Result<Recovered> {
    let count = segments.len();
    let mut active = None;

    for (index, (first, path)) in segments.into_iter().enumerate() {
        let id = SegmentId::Log(first);
        let is_last = index + 1 == count;
        let corrupt = |offset: usize, problem: &str| corruption(&path, offset, problem);

        if first != last_seq.next() {
            return Err(corrupt(
                0,
                &format!("segment should start at sequence {}", last_seq.next()),
            ));
        }
        let data = dir.fs().read(&path)?;
        if let Err(problem) = segment::check_header(id, &data) {
            // A crash while creating the newest segment leaves at most its
            // header, partly written. Nothing in it was acknowledged.
            if is_last && data.len() <= HEADER_LEN {
                dir.fs().remove_file(&path)?;
                dir.sync()?;
                break;
            }
            return Err(corrupt(0, &problem));
        }

        let mut offset = HEADER_LEN;
        while offset < data.len() {
            match record::decode(&data[offset..]) {
                Some(record) if record.seq == last_seq.next() => {
                    if record.seq > skip_through {
                        apply(RecoveredBatch {
                            seq: record.seq,
                            ops: record.ops,
                            position: Position {
                                segment: id,
                                offset: offset as u64,
                            },
                        })?;
                    }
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
                    let file = dir.fs().open(&path)?;
                    file.set_len(offset as u64)?;
                    file.sync()?;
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

/// Reads every batch in the compacted file at `path`, which covers the log
/// up to `through`.
fn read_compacted(dir: &Dir, path: &Path, through: SeqNo) -> Result<Vec<RecoveredBatch>> {
    let batches = read_strict(dir, path, SegmentId::Compacted(through))?;
    let mut last_seq = SeqNo::ZERO;
    for batch in &batches {
        if batch.seq <= last_seq || batch.seq > through {
            return Err(corruption(
                path,
                batch.position.offset as usize,
                &format!(
                    "sequence {} follows {last_seq} in a file through {through}",
                    batch.seq
                ),
            ));
        }
        last_seq = batch.seq;
    }
    Ok(batches)
}

/// Reads every batch in a file of the log that no longer changes: a closed
/// segment or a compacted file. Every byte must be a valid record, since
/// nothing in such a file can be a torn write.
pub(crate) fn read_strict(dir: &Dir, path: &Path, id: SegmentId) -> Result<Vec<RecoveredBatch>> {
    let data = dir.fs().read(path)?;
    segment::check_header(id, &data).map_err(|problem| corruption(path, 0, &problem))?;
    let mut offset = segment::header_len(id);
    let mut batches = Vec::new();
    while offset < data.len() {
        let record = record::decode(&data[offset..])
            .ok_or_else(|| corruption(path, offset, "invalid record"))?;
        batches.push(RecoveredBatch {
            seq: record.seq,
            ops: record.ops,
            position: Position {
                segment: id,
                offset: offset as u64,
            },
        });
        offset += record.len;
    }
    Ok(batches)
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
