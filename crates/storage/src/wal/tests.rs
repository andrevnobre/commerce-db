use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;

fn batch(key: &str, value: &str) -> WriteBatch {
    let mut batch = WriteBatch::new();
    batch.put(key.to_owned(), value.to_owned()).unwrap();
    batch
}

fn open_sized(dir: &Path, segment_size: u64) -> Result<(Wal, Vec<RecoveredBatch>)> {
    let mut replayed = Vec::new();
    let wal = Wal::open_with(dir, segment_size, |batch| {
        replayed.push(batch);
        Ok(())
    })?;
    Ok((wal, replayed))
}

fn open(dir: &Path) -> Result<(Wal, Vec<RecoveredBatch>)> {
    open_sized(dir, SEGMENT_SIZE)
}

fn segment_path(dir: &Path, first: u64) -> PathBuf {
    dir.join(segment::file_name(SeqNo::new(first)))
}

fn segment_count(dir: &Path) -> usize {
    segment::list(dir).unwrap().len()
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
        assert!(segment_path(dir.path(), position.segment.get()).exists());
        assert!(position.segment <= *seq);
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
    assert_eq!(position.segment, SeqNo::new(2));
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
