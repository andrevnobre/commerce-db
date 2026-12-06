//! One tenant's materialized answers: what is kept, under which key, which
//! tags each depends on, and when it is dropped.
//!
//! Three rules keep an answer here correct:
//!
//! - **Dropped on change.** [`Answers::invalidate`] drops every answer that
//!   depends on a tag a write changed, through an index from tag to
//!   answers, without looking at the others.
//! - **Never stored stale.** An answer computed at version 100 may finish
//!   after a write at 101 that changed one of its tags was already
//!   invalidated: there was nothing to drop then, and storing it now would
//!   keep it stale until the next write to that tag. So each tag remembers
//!   the version of the last write that changed it, and an answer older
//!   than that for any of its tags is not stored. Those memories are
//!   bounded: when there are too many, the oldest half is forgotten and the
//!   newest forgotten version becomes a floor below which nothing is
//!   stored.
//! - **Bounded.** At most the budget's answers per tenant; past it, the
//!   least recently read goes.
//!
//! The writes are invalidated in order, one at a time per tenant (the
//! catalog's observer runs under the tenant's write lock), so the version
//! of the last one is a high-water mark: a kept answer is correct at least
//! up to it, whatever version it was computed at. And if invalidating a
//! write fails halfway, every answer of the tenant goes: one that should
//! have been dropped may be left, and a retry of the write would be
//! replayed without invalidating anything.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;

use catalog::{Tag, Version};

use crate::Shape;

/// Most tags whose last change an [`Answers`] remembers before it forgets
/// the older half.
pub(crate) const MAX_REMEMBERED: usize = 16_384;

/// A shape's answer, of the shape's output type.
pub(crate) type Output = Arc<dyn Any + Send + Sync>;

/// What an answer is kept under: its shape and its parameters.
#[derive(Clone)]
pub(crate) struct Key {
    shape: std::any::TypeId,
    params: Arc<dyn Params>,
}

impl Key {
    pub(crate) fn new<Sh: Shape>(params: &Sh::Params) -> Key {
        Key {
            shape: std::any::TypeId::of::<Sh>(),
            params: Arc::new(params.clone()),
        }
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Key) -> bool {
        self.shape == other.shape && self.params.eq_dyn(other.params.as_any())
    }
}

impl Eq for Key {}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.shape.hash(state);
        self.params.hash_dyn(state);
    }
}

/// Parameters of any shape, compared and hashed through a trait object.
trait Params: Send + Sync {
    fn eq_dyn(&self, other: &dyn Any) -> bool;
    fn hash_dyn(&self, state: &mut dyn Hasher);
    fn as_any(&self) -> &dyn Any;
}

impl<T: Eq + Hash + Send + Sync + 'static> Params for T {
    fn eq_dyn(&self, other: &dyn Any) -> bool {
        other.downcast_ref::<T>() == Some(self)
    }

    fn hash_dyn(&self, mut state: &mut dyn Hasher) {
        self.hash(&mut state);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Entry {
    output: Output,
    version: Version,
    tags: BTreeSet<Tag>,
    /// When it was last read, on [`Answers::clock`].
    used: u64,
}

/// What [`Answers::insert`] did with an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Inserted {
    /// Kept, pushing out this many older answers to stay in budget.
    Stored { evicted: usize },
    /// Not kept: a write it does not see changed one of its tags.
    Stale,
    /// Not kept: an answer at the same or a later version already is, or
    /// the budget is 0.
    Skipped,
}

/// One tenant's materialized answers.
pub(crate) struct Answers {
    budget: usize,
    entries: HashMap<Key, Entry>,
    by_tag: HashMap<Tag, HashSet<Key>>,
    /// Keys by last use, least recent first.
    by_use: BTreeMap<u64, Key>,
    clock: u64,
    /// The version of the last write that changed each tag, for the tags
    /// changed since the floor.
    changed: HashMap<Tag, Version>,
    /// Every tag change at or before this version is forgotten.
    floor: Option<Version>,
    /// The version of the last write invalidated: every kept answer is
    /// correct at it.
    through: Option<Version>,
    /// Makes invalidating this tag panic halfway, to test the recovery.
    #[cfg(test)]
    pub(crate) fail_on: Option<Tag>,
}

impl Answers {
    pub(crate) fn new(budget: usize) -> Answers {
        Answers {
            budget,
            entries: HashMap::new(),
            by_tag: HashMap::new(),
            by_use: BTreeMap::new(),
            clock: 0,
            changed: HashMap::new(),
            floor: None,
            through: None,
            #[cfg(test)]
            fail_on: None,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// The answer kept under `key` and the latest version it is known to be
    /// correct at — the one it was computed at, or the last write
    /// invalidated if that is later — if that is `at_least` or later.
    pub(crate) fn get(
        &mut self,
        key: &Key,
        at_least: Option<Version>,
    ) -> Option<(Output, Version)> {
        let entry = self.entries.get_mut(key)?;
        let version = self
            .through
            .map_or(entry.version, |through| through.max(entry.version));
        if at_least.is_some_and(|at_least| version < at_least) {
            return None;
        }
        self.by_use.remove(&entry.used);
        self.clock += 1;
        entry.used = self.clock;
        self.by_use.insert(entry.used, key.clone());
        Some((Arc::clone(&entry.output), version))
    }

    /// The version and tags of the answer kept under `key`, without
    /// counting as a read.
    pub(crate) fn peek(&self, key: &Key) -> Option<(Version, BTreeSet<Tag>)> {
        let entry = self.entries.get(key)?;
        let version = self
            .through
            .map_or(entry.version, |through| through.max(entry.version));
        Some((version, entry.tags.clone()))
    }

    pub(crate) fn budget(&self) -> usize {
        self.budget
    }

    /// Changes the budget to `budget`, pushing out the least recently used
    /// answers until they fit. Returns how many it pushed out.
    pub(crate) fn set_budget(&mut self, budget: usize) -> usize {
        self.budget = budget;
        let mut evicted = 0;
        while self.entries.len() > self.budget {
            let (_, oldest) = self.by_use.pop_first().expect("an entry per use");
            self.remove(&oldest);
            evicted += 1;
        }
        evicted
    }

    /// Keeps an answer computed at `version` that depends on `tags`, unless
    /// it is already stale.
    pub(crate) fn insert(
        &mut self,
        key: Key,
        output: Output,
        version: Version,
        tags: BTreeSet<Tag>,
    ) -> Inserted {
        if self.floor.is_some_and(|floor| version < floor)
            || tags
                .iter()
                .any(|tag| self.changed.get(tag).is_some_and(|&at| at > version))
        {
            return Inserted::Stale;
        }
        if self.budget == 0
            || self
                .entries
                .get(&key)
                .is_some_and(|kept| kept.version >= version)
        {
            return Inserted::Skipped;
        }
        self.remove(&key);
        for tag in &tags {
            self.by_tag
                .entry(tag.clone())
                .or_default()
                .insert(key.clone());
        }
        self.clock += 1;
        self.by_use.insert(self.clock, key.clone());
        self.entries.insert(
            key,
            Entry {
                output,
                version,
                tags,
                used: self.clock,
            },
        );
        let evicted = self.set_budget(self.budget);
        Inserted::Stored { evicted }
    }

    /// Drops every answer that depends on one of `tags`, which the write at
    /// `version` changed, and remembers the change. Called for every write,
    /// in order. Returns how many answers it dropped.
    ///
    /// If it panics, it drops every answer before the panic goes on.
    pub(crate) fn invalidate(&mut self, tags: &BTreeSet<Tag>, version: Version) -> usize {
        match panic::catch_unwind(AssertUnwindSafe(|| self.drop_dependents(tags, version))) {
            Ok(dropped) => {
                self.through = Some(self.through.map_or(version, |through| through.max(version)));
                dropped
            }
            Err(panic) => {
                self.clear(version);
                panic::resume_unwind(panic)
            }
        }
    }

    /// Drops every answer, after a write at `version` whose changes are not
    /// known: no answer computed before it is kept afterwards.
    pub(crate) fn clear(&mut self, version: Version) {
        self.entries.clear();
        self.by_tag.clear();
        self.by_use.clear();
        self.changed.clear();
        self.floor = Some(self.floor.map_or(version, |floor| floor.max(version)));
        self.through = Some(self.through.map_or(version, |through| through.max(version)));
    }

    fn drop_dependents(&mut self, tags: &BTreeSet<Tag>, version: Version) -> usize {
        let mut dropped = 0;
        for tag in tags {
            #[cfg(test)]
            if self.fail_on.as_ref() == Some(tag) {
                panic!("failing on {tag:?} as asked");
            }
            let at = self.changed.entry(tag.clone()).or_insert(version);
            *at = (*at).max(version);
            for key in self.by_tag.remove(tag).unwrap_or_default() {
                if self.remove(&key) {
                    dropped += 1;
                }
            }
        }
        if self.changed.len() > MAX_REMEMBERED {
            self.forget_older_half();
        }
        dropped
    }

    fn forget_older_half(&mut self) {
        let mut versions: Vec<Version> = self.changed.values().copied().collect();
        versions.sort_unstable();
        // The lower median: at least half is forgotten, and no more than
        // ties with it.
        let cut = versions[(versions.len() - 1) / 2];
        self.floor = Some(self.floor.map_or(cut, |floor| floor.max(cut)));
        self.changed.retain(|_, &mut at| at > cut);
    }

    /// Removes the answer under `key`, if any; returns whether there was
    /// one.
    fn remove(&mut self, key: &Key) -> bool {
        let Some(entry) = self.entries.remove(key) else {
            return false;
        };
        self.by_use.remove(&entry.used);
        for tag in &entry.tags {
            if let Some(keys) = self.by_tag.get_mut(tag) {
                keys.remove(key);
                if keys.is_empty() {
                    self.by_tag.remove(tag);
                }
            }
        }
        true
    }

    /// How many tags' last change it remembers.
    pub(crate) fn remembered(&self) -> usize {
        self.changed.len()
    }
}

#[cfg(test)]
mod tests_support {
    use super::*;

    /// Versions without a catalog, through the bytes a client holds: a
    /// protobuf message with the sequence number in field 1.
    pub(super) fn v(seq: u8) -> Version {
        assert!(seq < 0x80);
        Version::from_bytes(&[0x08, seq]).unwrap()
    }

    pub(super) fn key(id: &str) -> Key {
        Key::new::<crate::GetProduct>(&id.to_owned())
    }

    pub(super) fn card(id: &str) -> Tag {
        Tag::ProductCard(id.into())
    }

    pub(super) fn tags<const N: usize>(tags: [Tag; N]) -> BTreeSet<Tag> {
        BTreeSet::from(tags)
    }

    pub(super) fn output() -> Output {
        Arc::new(())
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::*;
    use super::*;

    #[test]
    fn keys_tell_shapes_apart_with_equal_params() {
        let page = Key::new::<crate::GetProduct>(&"p1".to_owned());
        let slow = Key::new::<Other>(&"p1".to_owned());
        assert!(page == key("p1"));
        assert!(page != slow);
    }

    struct Other;

    impl Shape for Other {
        const NAME: &'static str = "other";
        type Params = String;
        type Output = ();

        fn evaluate<Sn: storage::Snapshot>(
            _: &catalog::Reader<Sn>,
            _: &String,
            _: &mut crate::Deps,
        ) -> crate::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn an_answer_computed_before_a_change_it_missed_is_not_stored() {
        let mut answers = Answers::new(10);
        // Computed at 10; a write at 11 changed p1 and was invalidated while
        // there was nothing to drop.
        answers.invalidate(&tags([card("p1")]), v(11));
        let inserted = answers.insert(key("p1"), output(), v(10), tags([card("p1")]));
        assert_eq!(inserted, Inserted::Stale);
        assert_eq!(answers.len(), 0);
        // One computed at the write's version is fine, and so is one whose
        // tags the write did not change.
        assert!(matches!(
            answers.insert(key("p1"), output(), v(11), tags([card("p1")])),
            Inserted::Stored { .. }
        ));
        assert!(matches!(
            answers.insert(key("p2"), output(), v(10), tags([card("p2")])),
            Inserted::Stored { .. }
        ));
    }

    #[test]
    fn an_older_answer_does_not_replace_a_newer_one() {
        let mut answers = Answers::new(10);
        answers.insert(key("p1"), output(), v(12), tags([card("p1")]));
        assert_eq!(
            answers.insert(key("p1"), output(), v(11), tags([card("p1")])),
            Inserted::Skipped
        );
        assert_eq!(answers.get(&key("p1"), None).unwrap().1, v(12));
    }

    #[test]
    fn invalidating_drops_only_the_dependents_and_cleans_the_index() {
        let mut answers = Answers::new(10);
        answers.insert(key("a"), output(), v(1), tags([card("p1"), card("p2")]));
        answers.insert(key("b"), output(), v(1), tags([card("p2")]));
        answers.insert(key("c"), output(), v(1), tags([card("p3")]));
        assert_eq!(answers.invalidate(&tags([card("p1")]), v(2)), 1);
        assert!(answers.get(&key("a"), None).is_none());
        assert!(answers.get(&key("b"), None).is_some());
        // "a" left p2's index with it: dropping p2 drops "b" alone.
        assert_eq!(answers.invalidate(&tags([card("p2")]), v(3)), 1);
        assert_eq!(answers.len(), 1);
        assert!(answers.by_tag.keys().eq([&card("p3")]));
    }

    #[test]
    fn forgetting_old_changes_raises_a_floor_that_keeps_stale_answers_out() {
        let mut answers = Answers::new(10);
        // Many tags changed at 5, then more at 9, past the limit.
        let old: BTreeSet<Tag> = (0..MAX_REMEMBERED / 2 + 1)
            .map(|i| card(&format!("old{i}")))
            .collect();
        let new: BTreeSet<Tag> = (0..MAX_REMEMBERED / 2 + 1)
            .map(|i| card(&format!("new{i}")))
            .collect();
        answers.invalidate(&old, v(5));
        answers.invalidate(&new, v(9));
        assert!(answers.remembered() <= MAX_REMEMBERED / 2 + 1);
        // old0's change at 5 is forgotten, so an answer from before it
        // cannot be told apart from a fresh one: it is kept out.
        assert_eq!(
            answers.insert(key("x"), output(), v(4), tags([card("old0")])),
            Inserted::Stale
        );
        assert!(matches!(
            answers.insert(key("x"), output(), v(5), tags([card("old0")])),
            Inserted::Stored { .. }
        ));
        // new0's change at 9 is still remembered.
        assert_eq!(
            answers.insert(key("y"), output(), v(8), tags([card("new0")])),
            Inserted::Stale
        );
    }
}

#[cfg(test)]
mod closure_tests {
    use super::tests_support::*;
    use super::*;

    #[test]
    fn a_kept_answer_is_correct_up_to_the_last_write_invalidated() {
        let mut answers = Answers::new(10);
        answers.insert(key("p1"), output(), v(10), tags([card("p1")]));
        answers.invalidate(&tags([card("p2")]), v(11));
        answers.invalidate(&BTreeSet::new(), v(12));
        let (_, version) = answers.get(&key("p1"), Some(v(12))).unwrap();
        assert_eq!(version, v(12));
        assert!(answers.get(&key("p1"), Some(v(13))).is_none());
    }

    #[test]
    fn a_closure_that_fails_halfway_drops_every_answer_of_the_tenant() {
        let mut answers = Answers::new(10);
        answers.insert(key("a"), output(), v(10), tags([card("p1")]));
        answers.insert(key("b"), output(), v(10), tags([card("p3")]));
        answers.fail_on = Some(card("p2"));
        let failed = panic::catch_unwind(AssertUnwindSafe(|| {
            answers.invalidate(&tags([card("p1"), card("p2")]), v(11))
        }));
        assert!(failed.is_err());
        assert_eq!(answers.len(), 0);
        // Nothing computed before the failed write is kept afterwards, even
        // for a tag it was not known to change.
        answers.fail_on = None;
        assert_eq!(
            answers.insert(key("b"), output(), v(10), tags([card("p3")])),
            Inserted::Stale
        );
        assert!(matches!(
            answers.insert(key("b"), output(), v(11), tags([card("p3")])),
            Inserted::Stored { .. }
        ));
    }
}
