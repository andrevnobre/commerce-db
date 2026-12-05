//! The manifest: which table files are live, and where the log resumes.
//!
//! One small file, `MANIFEST`, rewritten whole for every change: written
//! under a temporary name, synced, renamed over the old one, and the
//! directory synced (`docs/design.md` §13, *The LSM storage*, decision 3).
//! The rename is the commit point — the same one the log rewrite uses. A
//! change happens once per flush, every few MiB of writes, so two syncs and
//! a few KiB per change are noise, and the file is always whole: there is
//! nothing to replay and no torn record to tell from damage.
//!
//! ```text
//! magic "CDBMAN\0\0"  version u16  reserved [6]
//! next file u64  flushed through u64  table count u32
//! per table: number u64  level u8  length u64  entries u64
//!            smallest seq u64  largest seq u64
//!            first key (u32 length, bytes)  last key (u32 length, bytes)
//! crc32c u32 of everything before it
//! ```
//!
//! Little-endian, fixed width, like the log: it is read once per open.
//! Version 1, written before compaction existed (#66), has no level byte:
//! every table in it is in level 0.

use bytes::Bytes;

use crate::fault::{self, Point};
use crate::vfs::{Appender, Dir};
use crate::wal::crc32c::crc32c;
use crate::{Error, Result, SeqNo};

pub(super) const NAME: &str = "MANIFEST";
pub(super) const TEMPORARY: &str = "MANIFEST.tmp";

const MAGIC: [u8; 8] = *b"CDBMAN\0\0";
const VERSION: u16 = 2;
const HEADER_LEN: usize = 16;

/// What the manifest records about one table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TableMeta {
    /// Its file is `<number>.sst`.
    pub(super) number: u64,
    /// 0 for a flushed memtable; 1 and below for compaction's output.
    pub(super) level: u8,
    pub(super) len: u64,
    pub(super) entries: u64,
    pub(super) smallest_seq: SeqNo,
    pub(super) largest_seq: SeqNo,
    pub(super) first_key: Bytes,
    pub(super) last_key: Bytes,
}

/// The live files of an LSM storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Manifest {
    /// The number the next table file gets.
    pub(super) next_file: u64,
    /// Every batch up to here is in the tables; the log replays from the
    /// one after.
    pub(super) flushed: SeqNo,
    /// In no particular order; the storage sorts them into levels.
    pub(super) tables: Vec<TableMeta>,
}

impl Manifest {
    /// The manifest of an empty storage.
    pub(super) fn empty() -> Manifest {
        Manifest {
            next_file: 1,
            flushed: SeqNo::ZERO,
            tables: Vec::new(),
        }
    }

    /// The name of table `number`'s file.
    pub(super) fn table_name(number: u64) -> String {
        format!("{number:020}.sst")
    }

    /// The table number in a file name, if it names a table.
    pub(super) fn parse_table_name(name: &str) -> Option<u64> {
        let digits = name.strip_suffix(".sst")?;
        if digits.len() != 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.tables.len() * 80);
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&[0; 6]);
        out.extend_from_slice(&self.next_file.to_le_bytes());
        out.extend_from_slice(&self.flushed.get().to_le_bytes());
        out.extend_from_slice(&(self.tables.len() as u32).to_le_bytes());
        for table in &self.tables {
            out.extend_from_slice(&table.number.to_le_bytes());
            out.push(table.level);
            for n in [
                table.len,
                table.entries,
                table.smallest_seq.get(),
                table.largest_seq.get(),
            ] {
                out.extend_from_slice(&n.to_le_bytes());
            }
            for key in [&table.first_key, &table.last_key] {
                out.extend_from_slice(&(key.len() as u32).to_le_bytes());
                out.extend_from_slice(key);
            }
        }
        let crc = crc32c(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        out
    }

    fn decode(data: &[u8]) -> std::result::Result<Manifest, String> {
        let body_len = data
            .len()
            .checked_sub(4)
            .ok_or("too short for a checksum")?;
        let (body, crc) = data.split_at(body_len);
        if crc32c(body) != u32::from_le_bytes(crc.try_into().expect("4 bytes")) {
            return Err("checksum mismatch".into());
        }
        if body.len() < HEADER_LEN || body[..8] != MAGIC {
            return Err("not a manifest".into());
        }
        let version = u16::from_le_bytes([body[8], body[9]]);
        if version != VERSION && version != 1 {
            return Err(format!("format version {version}, expected {VERSION}"));
        }
        let mut reader = Reader(&body[HEADER_LEN..]);
        let next_file = reader.u64()?;
        let flushed = SeqNo::new(reader.u64()?);
        let count = reader.u32()?;
        let mut tables = Vec::new();
        for _ in 0..count {
            tables.push(TableMeta {
                number: reader.u64()?,
                level: if version == 1 { 0 } else { reader.u8()? },
                len: reader.u64()?,
                entries: reader.u64()?,
                smallest_seq: SeqNo::new(reader.u64()?),
                largest_seq: SeqNo::new(reader.u64()?),
                first_key: reader.bytes()?,
                last_key: reader.bytes()?,
            });
        }
        if !reader.0.is_empty() {
            return Err("bytes after the last table".into());
        }
        if tables.iter().any(|table| table.number >= next_file) {
            return Err("a table numbered at or after the next file".into());
        }
        Ok(Manifest {
            next_file,
            flushed,
            tables,
        })
    }

    /// Reads the manifest in `dir`, or `None` if there is none.
    pub(super) fn load(dir: &Dir) -> Result<Option<Manifest>> {
        let data = match dir.fs().read(&dir.join(NAME)) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        Manifest::decode(&data)
            .map(Some)
            .map_err(|problem| Error::Corruption(format!("{NAME}: {problem}")))
    }

    /// Makes this the manifest in `dir`, durably. When it returns `Ok`, the
    /// change is committed; on an error, it may or may not be, until the
    /// storage is reopened, so the caller must stop writing.
    pub(super) fn commit(&self, dir: &Dir) -> Result<()> {
        let temporary = dir.join(TEMPORARY);
        let file = dir.fs().create(&temporary)?;
        fault::write_all(
            Point::ManifestWrite,
            &mut Appender(file.clone()),
            &self.encode(),
        )?;
        fault::inject(Point::ManifestSync)?;
        file.sync()?;
        dir.fs().rename(&temporary, &dir.join(NAME))?;
        dir.sync()?;
        Ok(())
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> std::result::Result<&[u8], String> {
        if self.0.len() < n {
            return Err("cut short".into());
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn u64(&mut self) -> std::result::Result<u64, String> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    fn u8(&mut self) -> std::result::Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> std::result::Result<u32, String> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    fn bytes(&mut self) -> std::result::Result<Bytes, String> {
        let len = self.u32()? as usize;
        Ok(Bytes::copy_from_slice(self.take(len)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Manifest {
        Manifest {
            next_file: 8,
            flushed: SeqNo::new(900),
            tables: vec![
                TableMeta {
                    number: 7,
                    level: 0,
                    len: 4096,
                    entries: 30,
                    smallest_seq: SeqNo::new(601),
                    largest_seq: SeqNo::new(900),
                    first_key: Bytes::from("apple"),
                    last_key: Bytes::from("melon"),
                },
                TableMeta {
                    number: 5,
                    level: 2,
                    len: 8192,
                    entries: 60,
                    smallest_seq: SeqNo::new(1),
                    largest_seq: SeqNo::new(600),
                    first_key: Bytes::from("a"),
                    last_key: Bytes::from("z"),
                },
            ],
        }
    }

    #[test]
    fn reads_back_what_it_wrote() {
        let manifest = sample();
        assert_eq!(Manifest::decode(&manifest.encode()), Ok(manifest));
        let empty = Manifest::empty();
        assert_eq!(Manifest::decode(&empty.encode()), Ok(empty));
    }

    #[test]
    fn version_1_has_every_table_in_level_0() {
        // Built by hand: version 1 is the layout without the level byte.
        let mut old = Vec::new();
        old.extend_from_slice(&MAGIC);
        old.extend_from_slice(&1u16.to_le_bytes());
        old.extend_from_slice(&[0; 6]);
        for n in [8u64, 900] {
            old.extend_from_slice(&n.to_le_bytes());
        }
        old.extend_from_slice(&1u32.to_le_bytes());
        for n in [7u64, 4096, 30, 601, 900] {
            old.extend_from_slice(&n.to_le_bytes());
        }
        for key in [&b"apple"[..], b"melon"] {
            old.extend_from_slice(&(key.len() as u32).to_le_bytes());
            old.extend_from_slice(key);
        }
        let crc = crc32c(&old);
        old.extend_from_slice(&crc.to_le_bytes());
        let mut expected = sample();
        expected.tables.truncate(1);
        assert_eq!(Manifest::decode(&old), Ok(expected));
    }

    #[test]
    fn any_flipped_bit_or_cut_is_refused() {
        let data = sample().encode();
        for at in 0..data.len() {
            for bit in 0..8 {
                let mut damaged = data.clone();
                damaged[at] ^= 1 << bit;
                assert!(
                    Manifest::decode(&damaged).is_err(),
                    "bit {bit} of byte {at}"
                );
            }
            assert!(Manifest::decode(&data[..at]).is_err(), "cut at {at}");
        }
    }

    #[test]
    fn table_names_round_trip() {
        let name = Manifest::table_name(7);
        assert_eq!(name, "00000000000000000007.sst");
        assert_eq!(Manifest::parse_table_name(&name), Some(7));
        assert_eq!(Manifest::parse_table_name("7.sst"), None);
        assert_eq!(Manifest::parse_table_name(NAME), None);
    }
}
