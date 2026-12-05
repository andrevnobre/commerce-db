use std::collections::BTreeSet;
use std::path::Path;

use proptest::prelude::*;

use super::*;
use crate::vfs::{FileSystem, SimFs};
use crate::{Error, Result};

/// Small blocks, so a few dozen versions span many of them.
const SMALL: TableOptions = TableOptions {
    block_size: 64,
    restart_interval: 3,
    bloom_bits_per_key: 10,
};

/// Versions in table order, from (key index, sequence number, put value or
/// deletion), duplicates dropped.
fn versions(raw: Vec<(u8, u16, Option<u8>)>) -> Vec<Entry> {
    let mut seen = BTreeSet::new();
    let mut entries: Vec<Entry> = raw
        .into_iter()
        .filter(|(k, seq, _)| seen.insert((*k, *seq)))
        .map(|(k, seq, value)| Entry {
            // Shared prefixes, as real keys have.
            key: Bytes::from(format!("t1/Product/p{k:03}")),
            seq: SeqNo::new(u64::from(seq)),
            kind: if value.is_some() {
                Kind::Put
            } else {
                Kind::Delete
            },
            value: value.map_or_else(Bytes::new, |len| Bytes::from("v".repeat(len as usize))),
        })
        .collect();
    entries.sort_by(|a, b| a.cmp_version(&b.key, b.seq));
    entries
}

fn write(fs: &SimFs, name: &str, entries: &[Entry], options: TableOptions) -> TableInfo {
    let file = fs.create_new(Path::new(name)).unwrap();
    let mut writer = TableWriter::new(file, options);
    for entry in entries {
        writer
            .add(&entry.key, entry.seq, entry.kind, &entry.value)
            .unwrap();
    }
    writer.finish().unwrap()
}

fn open(fs: &SimFs, name: &str) -> Result<Table> {
    Table::open(fs.open(Path::new(name))?)
}

fn sim() -> SimFs {
    let fs = SimFs::new();
    fs.create_dir_all(Path::new("/")).unwrap();
    fs
}

/// Every version, walking forward from the first.
fn forward(table: &Table) -> Result<Vec<Entry>> {
    let mut cursor = table.cursor();
    cursor.seek_to_first()?;
    let mut found = Vec::new();
    while let Some(entry) = cursor.entry() {
        found.push(entry.clone());
        cursor.move_next()?;
    }
    Ok(found)
}

fn backward(table: &Table) -> Result<Vec<Entry>> {
    let mut cursor = table.cursor();
    cursor.seek_to_last()?;
    let mut found = Vec::new();
    while let Some(entry) = cursor.entry() {
        found.push(entry.clone());
        cursor.move_prev()?;
    }
    Ok(found)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn tables_read_back_what_was_written(
        raw in prop::collection::vec((0..40u8, 0..30u16, prop::option::weighted(0.8, 0..40u8)), 0..120),
        probes in prop::collection::vec((0..42u8, 0..32u16), 0..40),
    ) {
        let entries = versions(raw);
        let fs = sim();
        let info = write(&fs, "/t", &entries, SMALL);
        let table = open(&fs, "/t").unwrap();

        prop_assert_eq!(info.entries, entries.len() as u64);
        prop_assert_eq!(table.entries(), entries.len() as u64);
        prop_assert_eq!(
            info.first.clone(),
            entries.first().map(|e| (e.key.clone(), e.seq))
        );
        prop_assert_eq!(
            info.last.clone(),
            entries.last().map(|e| (e.key.clone(), e.seq))
        );
        prop_assert_eq!(forward(&table).unwrap(), entries.clone());
        let mut reversed = entries.clone();
        reversed.reverse();
        prop_assert_eq!(backward(&table).unwrap(), reversed);

        for (k, seq) in probes {
            let key = format!("t1/Product/p{k:03}");
            let seq = SeqNo::new(u64::from(seq));
            // The first version at or after the target, and the last at or
            // before it, by brute force.
            let at = entries.iter().position(|e| e.cmp_version(key.as_bytes(), seq).is_ge());
            let before = entries.iter().rposition(|e| e.cmp_version(key.as_bytes(), seq).is_le());

            let expected = at
                .map(|i| entries[i].clone())
                .filter(|e| e.key == key.as_bytes());
            prop_assert_eq!(table.get(key.as_bytes(), seq).unwrap(), expected);

            let mut cursor = table.cursor();
            cursor.seek(key.as_bytes(), seq).unwrap();
            prop_assert_eq!(cursor.entry(), at.map(|i| &entries[i]));
            cursor.seek_for_prev(key.as_bytes(), seq).unwrap();
            prop_assert_eq!(cursor.entry(), before.map(|i| &entries[i]));
        }
    }
}

#[test]
fn every_key_written_passes_the_filter() {
    let entries = versions((0..200).map(|k| (k as u8, 1, Some(3))).collect());
    let fs = sim();
    write(&fs, "/t", &entries, TableOptions::default());
    let table = open(&fs, "/t").unwrap();
    assert!(entries.iter().all(|e| table.may_contain(&e.key)));
    let missing = (0..1000)
        .filter(|i| table.may_contain(format!("absent-{i}").as_bytes()))
        .count();
    assert!(missing < 50, "{missing} of 1000 absent keys passed");
}

#[test]
fn an_empty_table_holds_nothing() {
    let fs = sim();
    let info = write(&fs, "/t", &[], SMALL);
    assert_eq!((info.entries, info.first), (0, None));
    let table = open(&fs, "/t").unwrap();
    assert_eq!(forward(&table).unwrap(), Vec::new());
    assert_eq!(table.get(b"k", SeqNo::new(1)).unwrap(), None);
}

#[test]
fn out_of_order_or_repeated_versions_are_refused() {
    let fs = sim();
    let mut writer = TableWriter::new(fs.create_new(Path::new("/t")).unwrap(), SMALL);
    writer.add(b"b", SeqNo::new(5), Kind::Put, b"x").unwrap();
    let refused = |result: Result<()>| matches!(result, Err(Error::InvalidInput(_)));
    assert!(refused(writer.add(b"a", SeqNo::new(9), Kind::Put, b"x")));
    assert!(refused(writer.add(b"b", SeqNo::new(5), Kind::Put, b"x")));
    assert!(
        refused(writer.add(b"b", SeqNo::new(6), Kind::Put, b"x")),
        "newer after older"
    );
    assert!(
        refused(writer.add(b"c", SeqNo::new(1), Kind::Delete, b"x")),
        "deletion with value"
    );
    assert!(refused(writer.add(b"", SeqNo::new(1), Kind::Put, b"")));
    writer.add(b"b", SeqNo::new(4), Kind::Delete, b"").unwrap();
    writer.add(b"c", SeqNo::new(9), Kind::Put, b"y").unwrap();
}

/// A flipped bit anywhere in the file is reported when the table is opened
/// or read, and no read returns anything else than what was written.
#[test]
fn a_flipped_bit_anywhere_is_detected() {
    let entries = versions(
        (0..30u8)
            .map(|k| (k, u16::from(k % 4) + 1, (k % 5 != 0).then_some(k)))
            .collect(),
    );
    let fs = sim();
    write(&fs, "/t", &entries, SMALL);
    let bytes = fs.read(Path::new("/t")).unwrap();
    for at in 0..bytes.len() {
        for bit in 0..8 {
            let mut damaged = bytes.clone();
            damaged[at] ^= 1 << bit;
            let fs = sim();
            let file = fs.create_new(Path::new("/d")).unwrap();
            file.append(&damaged).unwrap();
            let outcome = open(&fs, "/d").and_then(|table| {
                let found = forward(&table)?;
                for entry in &entries {
                    let got = table.get(&entry.key, entry.seq)?;
                    assert!(
                        got.is_none() || got.as_ref() == Some(entry),
                        "byte {at} bit {bit}: get served {got:?}"
                    );
                }
                Ok(found)
            });
            assert!(
                matches!(outcome, Err(Error::Corruption(_))),
                "byte {at} bit {bit}: {outcome:?}"
            );
        }
    }
}

#[test]
fn a_cut_table_is_refused() {
    let entries = versions((0..20).map(|k| (k, 1, Some(5))).collect());
    let fs = sim();
    write(&fs, "/t", &entries, SMALL);
    let bytes = fs.read(Path::new("/t")).unwrap();
    for len in 0..bytes.len() {
        let fs = sim();
        let file = fs.create_new(Path::new("/d")).unwrap();
        file.append(&bytes[..len]).unwrap();
        assert!(
            matches!(open(&fs, "/d"), Err(Error::Corruption(_))),
            "cut at {len}"
        );
    }
}

#[test]
fn the_index_and_filter_are_small_next_to_the_data() {
    let entries = versions(
        (0..=255u8)
            .flat_map(|k| (1..4).map(move |seq| (k, seq, Some(100))))
            .collect(),
    );
    let fs = sim();
    let info = write(&fs, "/t", &entries, TableOptions::default());
    let table = open(&fs, "/t").unwrap();
    assert!(table.blocks() > 10);
    assert!(
        table.memory() * 10 < info.len as usize,
        "{} bytes in memory for a {}-byte file",
        table.memory(),
        info.len
    );
}
