//! One block of a set: up to 65,536 ids that share their high bits, held as
//! whichever of two forms is smaller.

use std::cmp::Ordering;

use crate::DecodeError;

/// The most ids a container holds as an array. An array of 4,096 `u16`s
/// takes 8 KiB, as much as a bitmap of the whole block, so past it the
/// bitmap is smaller.
pub const ARRAY_MAX: usize = 4096;

/// The 64-bit words of a bitmap container: 65,536 bits.
const WORDS: usize = 1024;

const TAG_ARRAY: u8 = 1;
const TAG_BITMAP: u8 = 2;

/// The ids of one block, by their low 16 bits.
///
/// Always in its canonical form: an array of at most [`ARRAY_MAX`] ids in
/// ascending order, or a bitmap of more. So two equal containers are equal
/// in form and encode to the same bytes, which lets a stored container be
/// compared byte for byte with one derived from scratch.
#[derive(Clone, PartialEq, Eq)]
pub struct Container(Form);

#[derive(Clone, PartialEq, Eq)]
enum Form {
    /// Ascending, without repeats; at most [`ARRAY_MAX`] long.
    Array(Vec<u16>),
    /// One bit per id; more than [`ARRAY_MAX`] bits set.
    Bitmap(Box<[u64; WORDS]>),
}

impl Container {
    /// An empty container.
    pub fn new() -> Container {
        Container(Form::Array(Vec::new()))
    }

    /// How many ids it holds.
    pub fn len(&self) -> usize {
        match &self.0 {
            Form::Array(ids) => ids.len(),
            Form::Bitmap(words) => count(words),
        }
    }

    /// Whether it holds no id.
    pub fn is_empty(&self) -> bool {
        match &self.0 {
            Form::Array(ids) => ids.is_empty(),
            Form::Bitmap(_) => false,
        }
    }

    /// Whether it holds `id`.
    pub fn contains(&self, id: u16) -> bool {
        match &self.0 {
            Form::Array(ids) => ids.binary_search(&id).is_ok(),
            Form::Bitmap(words) => bit(words, id),
        }
    }

    /// Adds `id`. Returns whether it was absent.
    pub fn insert(&mut self, id: u16) -> bool {
        match &mut self.0 {
            Form::Array(ids) => {
                let Err(at) = ids.binary_search(&id) else {
                    return false;
                };
                ids.insert(at, id);
                if ids.len() > ARRAY_MAX {
                    self.0 = Form::Bitmap(to_bitmap(ids));
                }
                true
            }
            Form::Bitmap(words) => {
                let (word, mask) = place(id);
                let absent = words[word] & mask == 0;
                words[word] |= mask;
                absent
            }
        }
    }

    /// Removes `id`. Returns whether it was present.
    pub fn remove(&mut self, id: u16) -> bool {
        match &mut self.0 {
            Form::Array(ids) => match ids.binary_search(&id) {
                Ok(at) => {
                    ids.remove(at);
                    true
                }
                Err(_) => false,
            },
            Form::Bitmap(words) => {
                let (word, mask) = place(id);
                let present = words[word] & mask != 0;
                words[word] &= !mask;
                if present {
                    self.normalize();
                }
                present
            }
        }
    }

    /// Its ids in ascending order.
    pub fn iter(&self) -> impl Iterator<Item = u16> + '_ {
        let (array, bitmap) = match &self.0 {
            Form::Array(ids) => (Some(ids.iter().copied()), None),
            Form::Bitmap(words) => (None, Some(bits(words))),
        };
        array
            .into_iter()
            .flatten()
            .chain(bitmap.into_iter().flatten())
    }

    /// The ids in both.
    pub fn intersection(&self, other: &Container) -> Container {
        match (&self.0, &other.0) {
            (Form::Array(a), Form::Array(b)) => Container(Form::Array(intersect(a, b))),
            (Form::Array(ids), Form::Bitmap(words)) | (Form::Bitmap(words), Form::Array(ids)) => {
                Container(Form::Array(
                    ids.iter().copied().filter(|&id| bit(words, id)).collect(),
                ))
            }
            (Form::Bitmap(a), Form::Bitmap(b)) => {
                Container::from_words(zip_words(a, b, |a, b| a & b))
            }
        }
    }

    /// How many ids are in both, without building the intersection.
    pub fn intersection_len(&self, other: &Container) -> usize {
        match (&self.0, &other.0) {
            (Form::Array(a), Form::Array(b)) => intersect(a, b).len(),
            (Form::Array(ids), Form::Bitmap(words)) | (Form::Bitmap(words), Form::Array(ids)) => {
                ids.iter().filter(|&&id| bit(words, id)).count()
            }
            (Form::Bitmap(a), Form::Bitmap(b)) => a
                .iter()
                .zip(b.iter())
                .map(|(a, b)| (a & b).count_ones() as usize)
                .sum(),
        }
    }

    /// The ids in either.
    pub fn union(&self, other: &Container) -> Container {
        match (&self.0, &other.0) {
            (Form::Array(a), Form::Array(b)) => {
                let merged = unite(a, b);
                if merged.len() > ARRAY_MAX {
                    Container(Form::Bitmap(to_bitmap(&merged)))
                } else {
                    Container(Form::Array(merged))
                }
            }
            (Form::Array(ids), Form::Bitmap(words)) | (Form::Bitmap(words), Form::Array(ids)) => {
                let mut words = words.clone();
                for &id in ids {
                    let (word, mask) = place(id);
                    words[word] |= mask;
                }
                Container(Form::Bitmap(words))
            }
            (Form::Bitmap(a), Form::Bitmap(b)) => {
                Container(Form::Bitmap(zip_words(a, b, |a, b| a | b)))
            }
        }
    }

    /// The ids in any of `containers`, in one pass. Uniting many small
    /// containers two at a time copies the growing result each time; this
    /// copies each id once.
    pub fn union_all<'a>(containers: impl IntoIterator<Item = &'a Container>) -> Container {
        let containers: Vec<&Container> = containers.into_iter().collect();
        let total: usize = containers.iter().map(|container| container.len()).sum();
        if total <= ARRAY_MAX {
            // Every input is an array: a bitmap holds more than ARRAY_MAX.
            let mut ids = Vec::with_capacity(total);
            for container in &containers {
                if let Form::Array(more) = &container.0 {
                    ids.extend_from_slice(more);
                }
            }
            ids.sort_unstable();
            ids.dedup();
            return Container(Form::Array(ids));
        }
        let mut words = Box::new([0; WORDS]);
        for container in &containers {
            match &container.0 {
                Form::Array(ids) => {
                    for &id in ids {
                        let (word, mask) = place(id);
                        words[word] |= mask;
                    }
                }
                Form::Bitmap(more) => {
                    for (word, &bits) in words.iter_mut().zip(more.iter()) {
                        *word |= bits;
                    }
                }
            }
        }
        Container::from_words(words)
    }

    /// The ids in `self` and not in `other`.
    pub fn difference(&self, other: &Container) -> Container {
        match (&self.0, &other.0) {
            (Form::Array(a), Form::Array(b)) => Container(Form::Array(subtract(a, b))),
            (Form::Array(ids), Form::Bitmap(words)) => Container(Form::Array(
                ids.iter().copied().filter(|&id| !bit(words, id)).collect(),
            )),
            (Form::Bitmap(words), Form::Array(ids)) => {
                let mut words = words.clone();
                for &id in ids {
                    let (word, mask) = place(id);
                    words[word] &= !mask;
                }
                Container::from_words(words)
            }
            (Form::Bitmap(a), Form::Bitmap(b)) => {
                Container::from_words(zip_words(a, b, |a, b| a & !b))
            }
        }
    }

    /// The bytes it is stored as: a tag, then the ids as little-endian
    /// `u16`s for an array, or the bitmap as 1,024 little-endian `u64`s.
    pub fn encode(&self) -> Vec<u8> {
        match &self.0 {
            Form::Array(ids) => {
                let mut bytes = Vec::with_capacity(1 + 2 * ids.len());
                bytes.push(TAG_ARRAY);
                for id in ids {
                    bytes.extend_from_slice(&id.to_le_bytes());
                }
                bytes
            }
            Form::Bitmap(words) => {
                let mut bytes = Vec::with_capacity(1 + 8 * WORDS);
                bytes.push(TAG_BITMAP);
                for word in words.iter() {
                    bytes.extend_from_slice(&word.to_le_bytes());
                }
                bytes
            }
        }
    }

    /// Reads what [`Container::encode`] wrote. Bytes that are not a
    /// container in canonical form are refused.
    pub fn decode(bytes: &[u8]) -> Result<Container, DecodeError> {
        let (&tag, body) = bytes.split_first().ok_or(DecodeError::Empty)?;
        match tag {
            TAG_ARRAY => {
                if body.len() % 2 != 0 || body.len() / 2 > ARRAY_MAX {
                    return Err(DecodeError::Length(body.len()));
                }
                let ids: Vec<u16> = body
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&pair| u16::from_le_bytes(pair))
                    .collect();
                if ids.windows(2).any(|pair| pair[0] >= pair[1]) {
                    return Err(DecodeError::Unsorted);
                }
                Ok(Container(Form::Array(ids)))
            }
            TAG_BITMAP => {
                if body.len() != 8 * WORDS {
                    return Err(DecodeError::Length(body.len()));
                }
                let mut words = Box::new([0; WORDS]);
                for (word, &bytes) in words.iter_mut().zip(body.as_chunks::<8>().0) {
                    *word = u64::from_le_bytes(bytes);
                }
                if count(&words) <= ARRAY_MAX {
                    return Err(DecodeError::SparseBitmap);
                }
                Ok(Container(Form::Bitmap(words)))
            }
            tag => Err(DecodeError::Tag(tag)),
        }
    }

    /// The container holding `ids`, which must be ascending, without
    /// repeats, and not empty.
    pub(crate) fn from_sorted(ids: Vec<u16>) -> Container {
        debug_assert!(ids.is_sorted_by(|a, b| a < b));
        if ids.len() > ARRAY_MAX {
            Container(Form::Bitmap(to_bitmap(&ids)))
        } else {
            Container(Form::Array(ids))
        }
    }

    /// The canonical container holding the bits of `words`.
    fn from_words(words: Box<[u64; WORDS]>) -> Container {
        let mut container = Container(Form::Bitmap(words));
        container.normalize();
        container
    }

    /// Turns a bitmap that has become small enough back into an array.
    fn normalize(&mut self) {
        if let Form::Bitmap(words) = &self.0
            && count(words) <= ARRAY_MAX
        {
            self.0 = Form::Array(bits(words).collect());
        }
    }
}

impl Default for Container {
    fn default() -> Container {
        Container::new()
    }
}

impl std::fmt::Debug for Container {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

fn place(id: u16) -> (usize, u64) {
    (usize::from(id >> 6), 1 << (id & 63))
}

fn bit(words: &[u64; WORDS], id: u16) -> bool {
    let (word, mask) = place(id);
    words[word] & mask != 0
}

fn count(words: &[u64; WORDS]) -> usize {
    words.iter().map(|word| word.count_ones() as usize).sum()
}

fn bits(words: &[u64; WORDS]) -> impl Iterator<Item = u16> + '_ {
    words.iter().enumerate().flat_map(|(index, &word)| {
        let base = (index as u16) << 6;
        let mut rest = word;
        std::iter::from_fn(move || {
            if rest == 0 {
                return None;
            }
            let offset = rest.trailing_zeros() as u16;
            rest &= rest - 1;
            Some(base | offset)
        })
    })
}

fn to_bitmap(ids: &[u16]) -> Box<[u64; WORDS]> {
    let mut words = Box::new([0; WORDS]);
    for &id in ids {
        let (word, mask) = place(id);
        words[word] |= mask;
    }
    words
}

fn zip_words(
    a: &[u64; WORDS],
    b: &[u64; WORDS],
    op: impl Fn(u64, u64) -> u64,
) -> Box<[u64; WORDS]> {
    let mut words = Box::new([0; WORDS]);
    for (index, word) in words.iter_mut().enumerate() {
        *word = op(a[index], b[index]);
    }
    words
}

/// Walks two ascending arrays together, keeping what `keep` says of each
/// id: whether it is in the first, and whether it is in the second.
fn merge(a: &[u16], b: &[u16], keep: impl Fn(bool, bool) -> bool) -> Vec<u16> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        let order = match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) => x.cmp(y),
            (Some(_), None) => Ordering::Less,
            (None, _) => Ordering::Greater,
        };
        let (id, in_a, in_b) = match order {
            Ordering::Less => (a[i], true, false),
            Ordering::Greater => (b[j], false, true),
            Ordering::Equal => (a[i], true, true),
        };
        if keep(in_a, in_b) {
            out.push(id);
        }
        if in_a {
            i += 1;
        }
        if in_b {
            j += 1;
        }
    }
    out
}

fn intersect(a: &[u16], b: &[u16]) -> Vec<u16> {
    merge(a, b, |in_a, in_b| in_a && in_b)
}

fn unite(a: &[u16], b: &[u16]) -> Vec<u16> {
    merge(a, b, |_, _| true)
}

fn subtract(a: &[u16], b: &[u16]) -> Vec<u16> {
    merge(a, b, |in_a, in_b| in_a && !in_b)
}
