use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;
use crate::vfs::Dir;

fn batch(key: &str, value: &str) -> WriteBatch {
    let mut batch = WriteBatch::new();
    batch.put(key.to_owned(), value.to_owned()).unwrap();
    batch
}

fn open_sized(dir: &Path, segment_size: u64) -> Result<(Wal, Vec<RecoveredBatch>)> {
    let mut replayed = Vec::new();
    let wal = Wal::open_with(&Dir::real(dir), segment_size, |batch| {
        replayed.push(batch);
        Ok(())
    })?;
    Ok((wal, replayed))
}

fn open(dir: &Path) -> Result<(Wal, Vec<RecoveredBatch>)> {
    open_sized(dir, SEGMENT_SIZE)
}

fn segment_path(dir: &Path, first: u64) -> PathBuf {
    dir.join(segment::file_name(SegmentId::Log(SeqNo::new(first))))
}

fn segment_count(dir: &Path) -> usize {
    segment::list(&Dir::real(dir)).unwrap().len()
}

fn flip(path: &Path, offset: u64) {
    let mut data = fs::read(path).unwrap();
    data[offset as usize] ^= 0x01;
    fs::write(path, data).unwrap();
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).unwrap().len()
}

/// A log with two single-put batches in one segment. Returns the directory,
/// the segment's path and the two records' positions.
fn two_batches() -> (TempDir, PathBuf, Position, Position) {
    let dir = TempDir::new().unwrap();
    let (mut wal, _) = open(dir.path()).unwrap();
    let (_, first) = wal.append(&batch("price/1", "100")).unwrap();
    let (_, second) = wal.append(&batch("price/2", "200")).unwrap();
    let path = segment_path(dir.path(), 1);
    (dir, path, first, second)
}

#[test]
fn opens_an_empty_log() {
    let dir = TempDir::new().unwrap();
    let (wal, replayed) = open(dir.path()).unwrap();
    assert_eq!(wal.last_seq(), SeqNo::ZERO);
    assert!(replayed.is_empty());
    assert_eq!(
        file_len(&segment_path(dir.path(), 1)),
        segment::HEADER_LEN as u64
    );
}

#[test]
fn replays_what_was_appended() {
    let dir = TempDir::new().unwrap();
    let mut appended = Vec::new();
    {
        let (mut wal, _) = open(dir.path()).unwrap();
        for i in 0..3 {
            let batch = batch(&format!("k{i}"), &format!("v{i}"));
            let (seq, position) = wal.append(&batch).unwrap();
            appended.push(RecoveredBatch {
                seq,
                ops: batch.ops().to_vec(),
                position,
            });
        }
    }
    let (mut wal, replayed) = open(dir.path()).unwrap();
    assert_eq!(replayed, appended);
    assert_eq!(wal.last_seq(), SeqNo::new(3));
    assert_eq!(wal.append(&batch("k3", "v3")).unwrap().0, SeqNo::new(4));
}

#[test]
fn rejects_an_empty_batch() {
    let dir = TempDir::new().unwrap();
    let (mut wal, _) = open(dir.path()).unwrap();
    assert!(matches!(
        wal.append(&WriteBatch::new()),
        Err(Error::InvalidInput(_))
    ));
    assert_eq!(wal.last_seq(), SeqNo::ZERO);
}

#[test]
fn drops_a_final_record_torn_at_any_byte() {
    let (_dir, path, _, second) = two_batches();
    let full = file_len(&path);
    for cut in second.offset..full {
        let (dir, path, _, second) = two_batches();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(cut)
            .unwrap();

        let (mut wal, replayed) = open(dir.path()).unwrap();
        assert_eq!(replayed.len(), 1, "cut at {cut}");
        assert_eq!(file_len(&path), second.offset, "cut at {cut}");
        assert_eq!(wal.append(&batch("again", "x")).unwrap().0, SeqNo::new(2));
        drop(wal);
        assert_eq!(open(dir.path()).unwrap().1.len(), 2, "cut at {cut}");
    }
}

#[test]
fn drops_garbage_left_after_the_last_record() {
    for garbage in [vec![0u8; 4096], vec![0xAB; 100]] {
        let (dir, path, _, second) = two_batches();
        let end = file_len(&path);
        let mut data = fs::read(&path).unwrap();
        data.extend_from_slice(&garbage);
        fs::write(&path, data).unwrap();

        let (_, replayed) = open(dir.path()).unwrap();
        assert_eq!(replayed.len(), 2);
        assert_eq!(file_len(&path), end);
        assert!(second.offset < end);
    }
}

#[test]
fn refuses_to_open_when_a_valid_record_follows_damage() {
    // Every byte of the first record, the length field included: a flipped
    // length can make the record seem to run past the end of the file, and
    // only the scan for the valid record after it tells that from a torn
    // write.
    let (dir, path, first, second) = two_batches();
    for offset in first.offset..second.offset {
        flip(&path, offset);
        let result = open(dir.path());
        assert!(
            matches!(result, Err(Error::Corruption(_))),
            "offset {offset}: {result:?}"
        );
        flip(&path, offset);
    }
    assert_eq!(open(dir.path()).unwrap().1.len(), 2);
}

#[test]
fn closed_segments_are_strict() {
    // A segment size of 1 puts every record in a segment of its own.
    let dir = TempDir::new().unwrap();
    {
        let (mut wal, _) = open_sized(dir.path(), 1).unwrap();
        wal.append(&batch("a", "1")).unwrap();
        wal.append(&batch("b", "2")).unwrap();
    }
    let closed = segment_path(dir.path(), 1);
    let len = file_len(&closed);

    // Damage at the end of a closed segment is not a torn write.
    flip(&closed, len - 1);
    assert!(matches!(
        open_sized(dir.path(), 1),
        Err(Error::Corruption(_))
    ));
    flip(&closed, len - 1);

    let data = fs::read(&closed).unwrap();
    fs::write(&closed, &data[..data.len() - 1]).unwrap();
    assert!(matches!(
        open_sized(dir.path(), 1),
        Err(Error::Corruption(_))
    ));
}

#[test]
fn rolls_over_to_new_segments() {
    let dir = TempDir::new().unwrap();
    let mut positions = Vec::new();
    {
        let (mut wal, _) = open_sized(dir.path(), 100).unwrap();
        for i in 0..10 {
            positions.push(wal.append(&batch(&format!("k{i}"), "v")).unwrap());
        }
    }
    assert!(segment_count(dir.path()) > 1);
    for (seq, position) in &positions {
        let SegmentId::Log(first) = position.segment else {
            panic!("appended into {}", position.segment);
        };
        assert!(segment_path(dir.path(), first.get()).exists());
        assert!(first <= *seq);
        assert!(position.offset + 30 <= 100 || position.offset == 16);
    }

    let (_, replayed) = open_sized(dir.path(), 100).unwrap();
    let replayed: Vec<_> = replayed.iter().map(|b| (b.seq, b.position)).collect();
    assert_eq!(replayed, positions);
}

#[test]
fn a_missing_segment_is_corruption() {
    let dir = TempDir::new().unwrap();
    {
        let (mut wal, _) = open_sized(dir.path(), 1).unwrap();
        for key in ["a", "b", "c"] {
            wal.append(&batch(key, "v")).unwrap();
        }
    }
    fs::remove_file(segment_path(dir.path(), 2)).unwrap();
    assert!(matches!(
        open_sized(dir.path(), 1),
        Err(Error::Corruption(_))
    ));
}

#[test]
fn discards_a_segment_whose_creation_was_interrupted() {
    let dir = TempDir::new().unwrap();
    {
        let (mut wal, _) = open(dir.path()).unwrap();
        wal.append(&batch("a", "1")).unwrap();
    }
    fs::write(segment_path(dir.path(), 2), b"CDBWA").unwrap();

    let (mut wal, replayed) = open(dir.path()).unwrap();
    assert_eq!(replayed.len(), 1);
    let (seq, position) = wal.append(&batch("b", "2")).unwrap();
    assert_eq!(seq, SeqNo::new(2));
    assert_eq!(position.segment, SegmentId::Log(SeqNo::new(2)));
    assert_eq!(position.offset, segment::HEADER_LEN as u64);
}

#[test]
fn a_damaged_header_is_corruption() {
    let (dir, path, _, _) = two_batches();
    flip(&path, 0);
    assert!(matches!(open(dir.path()), Err(Error::Corruption(_))));
}

#[test]
fn only_one_wal_opens_a_directory() {
    let dir = TempDir::new().unwrap();
    let first = open(dir.path()).unwrap();
    match open(dir.path()) {
        Err(Error::Io(error)) => assert_eq!(error.kind(), io::ErrorKind::WouldBlock),
        other => panic!("expected the lock to be refused, got {other:?}"),
    }
    drop(first);
    assert!(open(dir.path()).is_ok());
}

/// A log of `count` single-put batches, one per segment, with a compacted
/// file through `through` holding a batch at each of `seqs`. Written by hand,
/// so that it can break the rules a `CompactedWriter` keeps.
fn with_compacted(count: u64, through: u64, seqs: &[u64]) -> TempDir {
    let dir = TempDir::new().unwrap();
    {
        let (mut wal, _) = open_sized(dir.path(), 1).unwrap();
        for i in 0..count {
            wal.append(&batch(&format!("k{i}"), "v")).unwrap();
        }
    }
    let id = SegmentId::Compacted(SeqNo::new(through));
    let mut data = segment::header(id);
    let mut record = Vec::new();
    for seq in seqs {
        let ops = batch(&format!("c{seq}"), "v").ops().to_vec();
        record::encode(SeqNo::new(*seq), &ops, &mut record);
        data.extend_from_slice(&record);
    }
    fs::write(dir.path().join(segment::file_name(id)), data).unwrap();
    dir
}

#[test]
fn a_compacted_file_replaces_the_segments_it_covers() {
    let dir = with_compacted(4, 2, &[1, 2]);
    let (mut wal, replayed) = open_sized(dir.path(), 1).unwrap();
    let replayed: Vec<_> = replayed
        .iter()
        .map(|b| (b.seq.get(), b.position.segment))
        .collect();
    let compacted = SegmentId::Compacted(SeqNo::new(2));
    assert_eq!(
        replayed,
        vec![
            (1, compacted),
            (2, compacted),
            (3, SegmentId::Log(SeqNo::new(3))),
            (4, SegmentId::Log(SeqNo::new(4))),
        ]
    );
    // The segments it covers are gone.
    assert_eq!(segment_count(dir.path()), 3);
    assert_eq!(wal.append(&batch("next", "v")).unwrap().0, SeqNo::new(5));
}

#[test]
fn a_compacted_file_may_skip_sequence_numbers_but_nothing_else() {
    // Gaps where whole batches were dropped are expected.
    assert!(open_sized(with_compacted(4, 3, &[2]).path(), 1).is_ok());
    assert!(open_sized(with_compacted(4, 3, &[]).path(), 1).is_ok());
    // Out of order, repeated, or beyond what it covers is corruption.
    for seqs in [&[2, 1][..], &[2, 2], &[4]] {
        let dir = with_compacted(5, 3, seqs);
        assert!(
            matches!(open_sized(dir.path(), 1), Err(Error::Corruption(_))),
            "{seqs:?}"
        );
    }
}
