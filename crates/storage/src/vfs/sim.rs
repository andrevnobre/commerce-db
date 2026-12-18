//! A file system in memory that can crash.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{File, FileSystem, Lock};

/// The unit a disk writes whole. A crash keeps or loses each sector of
/// unsynced data as a unit, never part of one.
const SECTOR: usize = 512;

/// A file system in memory that remembers what was synced, and can crash.
///
/// [`crash`](SimFs::crash) is a power cut followed by a reboot. What was
/// synced survives. Everything else is decided by a seeded random choice:
///
/// - each unsynced change to a directory — a file created, renamed or
///   removed — survives or not, independently of the others, applied in the
///   order it was made;
/// - each file still named afterwards gets its synced length, its latest
///   one, or one in between, and each sector where its unsynced bytes differ from
///   its synced ones holds either, independently; bytes never synced read
///   as zeros;
/// - a file no name points to is gone.
///
/// That is crueller than most real file systems, which keep directory
/// changes in order, so every state a real disk can leave is among the ones
/// it produces. Handles and locks from before a crash stop working, as the
/// process that held them would have died.
///
/// [`crash_after`](SimFs::crash_after) stops the machine in the middle of
/// what the storage is doing: after a given number of further changes,
/// every call fails until the crash.
///
/// Cloning a `SimFs` gives another handle on the same files.
#[derive(Debug, Clone, Default)]
pub struct SimFs {
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Default)]
struct State {
    /// Bumped by each crash; handles from an older epoch are dead.
    epoch: u64,
    files: BTreeMap<u64, Node>,
    next_file: u64,
    dirs: BTreeMap<PathBuf, DirState>,
    locks: BTreeSet<PathBuf>,
    /// Changes left before the machine stops, if it is to stop.
    budget: Option<u64>,
    down: bool,
}

#[derive(Debug, Default)]
struct Node {
    data: Vec<u8>,
    durable: Vec<u8>,
}

#[derive(Debug, Default)]
struct DirState {
    entries: BTreeMap<String, u64>,
    durable: BTreeMap<String, u64>,
    /// Changes since the last sync, in order.
    pending: Vec<DirOp>,
}

#[derive(Debug, Clone)]
enum DirOp {
    Link(String, u64),
    Unlink(String),
    Rename(String, String, u64),
}

fn down() -> io::Error {
    io::Error::other("the simulated machine is down")
}

fn stale() -> io::Error {
    io::Error::other("handle opened before a simulated crash")
}

fn not_found(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{} not found", path.display()),
    )
}

/// A path's directory and file name.
fn split(path: &Path) -> io::Result<(&Path, String)> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    Ok((path.parent().unwrap_or(Path::new("")), name.to_owned()))
}

impl State {
    fn alive(&self) -> io::Result<()> {
        if self.down { Err(down()) } else { Ok(()) }
    }

    /// Spends one change of the budget, stopping the machine when it runs
    /// out: the change that finds it empty does not happen.
    fn change(&mut self) -> io::Result<()> {
        self.alive()?;
        match self.budget {
            Some(0) => {
                self.down = true;
                Err(down())
            }
            Some(left) => {
                self.budget = Some(left - 1);
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn dir(&mut self, path: &Path) -> io::Result<&mut DirState> {
        self.dirs.get_mut(path).ok_or_else(|| not_found(path))
    }

    fn lookup(&self, path: &Path) -> io::Result<u64> {
        let (dir, name) = split(path)?;
        self.dirs
            .get(dir)
            .and_then(|dir| dir.entries.get(&name))
            .copied()
            .ok_or_else(|| not_found(path))
    }

    fn link_new(&mut self, path: &Path) -> io::Result<u64> {
        let (dir, name) = split(path)?;
        let id = self.next_file;
        let dir = self.dir(dir)?;
        if dir.entries.contains_key(&name) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists", path.display()),
            ));
        }
        dir.entries.insert(name.clone(), id);
        dir.pending.push(DirOp::Link(name, id));
        self.next_file += 1;
        self.files.insert(id, Node::default());
        Ok(id)
    }

    fn node(&mut self, id: u64) -> &mut Node {
        self.files.get_mut(&id).expect("a handle's file exists")
    }
}

impl SimFs {
    /// An empty file system.
    pub fn new() -> SimFs {
        SimFs::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn handle(&self, id: u64, epoch: u64) -> Arc<dyn File> {
        Arc::new(SimFile {
            state: self.state.clone(),
            id,
            epoch,
        })
    }

    /// Stops the machine after `changes` more changes — appends, length
    /// changes, syncs, and creating, renaming or removing files. The change
    /// after them fails, and so does every call until [`crash`](Self::crash).
    pub fn crash_after(&self, changes: u64) {
        self.state().budget = Some(changes);
    }

    /// Whether the machine stopped, from [`crash_after`](Self::crash_after).
    pub fn is_down(&self) -> bool {
        self.state().down
    }

    /// Cuts the power and reboots: keeps what was synced, decides the rest
    /// with `seed`, and invalidates every handle and lock. The same seed on
    /// the same history gives the same files.
    ///
    /// Whatever was using the file system must be dropped first: what it
    /// does afterwards would land after the reboot.
    pub fn crash(&self, seed: u64) {
        let mut rng = Rng(seed);
        let mut state = self.state();
        let mut named = BTreeSet::new();
        for dir in state.dirs.values_mut() {
            let mut entries = std::mem::take(&mut dir.durable);
            for op in std::mem::take(&mut dir.pending) {
                if !rng.coin() {
                    continue;
                }
                match op {
                    DirOp::Link(name, id) => {
                        entries.insert(name, id);
                    }
                    DirOp::Unlink(name) => {
                        entries.remove(&name);
                    }
                    DirOp::Rename(from, to, id) => {
                        if entries.get(&from) == Some(&id) {
                            entries.remove(&from);
                            entries.insert(to, id);
                        }
                    }
                }
            }
            named.extend(entries.values().copied());
            dir.entries = entries.clone();
            dir.durable = entries;
        }
        state.files.retain(|id, _| named.contains(id));
        for node in state.files.values_mut() {
            let data = survivor(&node.durable, &node.data, &mut rng);
            node.durable = data.clone();
            node.data = data;
        }
        state.epoch += 1;
        state.locks.clear();
        state.budget = None;
        state.down = false;
    }
}

/// What a crash leaves of a file whose synced bytes are `durable` and whose
/// latest bytes are `latest`.
fn survivor(durable: &[u8], latest: &[u8], rng: &mut Rng) -> Vec<u8> {
    if durable == latest {
        return latest.to_vec();
    }
    // The length change itself may or may not have landed: a third of the
    // time each, and otherwise anything in between.
    let (low, high) = if durable.len() <= latest.len() {
        (durable.len(), latest.len())
    } else {
        (latest.len(), durable.len())
    };
    let len = match rng.below(3) {
        0 => durable.len(),
        1 => latest.len(),
        _ => low + rng.below(high - low + 1),
    };
    let byte = |bytes: &[u8], at: usize| bytes.get(at).copied().unwrap_or(0);
    let mut data = vec![0; len];
    for start in (0..len).step_by(SECTOR) {
        let end = (start + SECTOR).min(len);
        let differs = (start..end).any(|at| byte(durable, at) != byte(latest, at));
        let from = if differs && rng.coin() {
            latest
        } else {
            durable
        };
        for (at, slot) in data[start..end].iter_mut().enumerate() {
            *slot = byte(from, start + at);
        }
    }
    data
}

/// SplitMix64, so a seed always gives the same crash.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn coin(&mut self) -> bool {
        self.next() & 1 == 1
    }

    fn below(&mut self, n: usize) -> usize {
        ((u128::from(self.next()) * n as u128) >> 64) as usize
    }
}

impl FileSystem for SimFs {
    fn create_dir_all(&self, dir: &Path) -> io::Result<()> {
        let mut state = self.state();
        state.alive()?;
        // Directories are created durably: the storage's directory is made
        // once, before anything in it matters.
        for ancestor in dir.ancestors() {
            state.dirs.entry(ancestor.to_path_buf()).or_default();
        }
        Ok(())
    }

    fn create_dir(&self, dir: &Path) -> io::Result<()> {
        let mut state = self.state();
        state.change()?;
        if state.dirs.contains_key(dir) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists", dir.display()),
            ));
        }
        let parent = dir.parent().unwrap_or(Path::new(""));
        state.dir(parent)?;
        state.dirs.insert(dir.to_path_buf(), DirState::default());
        Ok(())
    }

    fn lock(&self, path: &Path) -> io::Result<Box<dyn Lock>> {
        let mut state = self.state();
        state.alive()?;
        if state.lookup(path).is_err() {
            state.change()?;
            state.link_new(path)?;
        }
        if !state.locks.insert(path.to_path_buf()) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("{} is locked elsewhere", path.display()),
            ));
        }
        Ok(Box::new(SimLock {
            state: self.state.clone(),
            path: path.to_path_buf(),
            epoch: state.epoch,
        }))
    }

    fn create_new(&self, path: &Path) -> io::Result<Arc<dyn File>> {
        let mut state = self.state();
        state.change()?;
        let id = state.link_new(path)?;
        let epoch = state.epoch;
        drop(state);
        Ok(self.handle(id, epoch))
    }

    fn create(&self, path: &Path) -> io::Result<Arc<dyn File>> {
        let mut state = self.state();
        state.change()?;
        let id = match state.lookup(path) {
            Ok(id) => {
                state.node(id).data.clear();
                id
            }
            Err(_) => state.link_new(path)?,
        };
        let epoch = state.epoch;
        drop(state);
        Ok(self.handle(id, epoch))
    }

    fn open(&self, path: &Path) -> io::Result<Arc<dyn File>> {
        let state = self.state();
        state.alive()?;
        let id = state.lookup(path)?;
        let epoch = state.epoch;
        drop(state);
        Ok(self.handle(id, epoch))
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let mut state = self.state();
        state.alive()?;
        let id = state.lookup(path)?;
        Ok(state.node(id).data.clone())
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (dir, from_name) = split(from)?;
        let (to_dir, to_name) = split(to)?;
        if dir != to_dir {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "renames across directories are not simulated",
            ));
        }
        let mut state = self.state();
        state.change()?;
        let dir = state.dir(dir)?;
        let id = dir
            .entries
            .remove(&from_name)
            .ok_or_else(|| not_found(from))?;
        dir.entries.insert(to_name.clone(), id);
        dir.pending.push(DirOp::Rename(from_name, to_name, id));
        Ok(())
    }

    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (to_dir, to_name) = split(to)?;
        let mut state = self.state();
        state.change()?;
        let id = state.lookup(from)?;
        let dir = state.dir(to_dir)?;
        if dir.entries.contains_key(&to_name) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists", to.display()),
            ));
        }
        dir.entries.insert(to_name.clone(), id);
        dir.pending.push(DirOp::Link(to_name, id));
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        let (dir, name) = split(path)?;
        let mut state = self.state();
        state.change()?;
        let dir = state.dir(dir)?;
        dir.entries.remove(&name).ok_or_else(|| not_found(path))?;
        dir.pending.push(DirOp::Unlink(name));
        Ok(())
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        let mut state = self.state();
        state.change()?;
        let dir = state.dirs.get(path).ok_or_else(|| not_found(path))?;
        if !dir.entries.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::DirectoryNotEmpty,
                format!("{} is not empty", path.display()),
            ));
        }
        state.dirs.remove(path);
        Ok(())
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<String>> {
        let mut state = self.state();
        state.alive()?;
        // Like a real directory, a listing includes the subdirectories too.
        let mut names: Vec<String> = state.dir(dir)?.entries.keys().cloned().collect();
        names.extend(
            state
                .dirs
                .keys()
                .filter(|child| child.parent() == Some(dir))
                .filter_map(|child| child.file_name())
                .map(|name| name.to_string_lossy().into_owned()),
        );
        Ok(names)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        let mut state = self.state();
        state.change()?;
        let dir = state.dir(dir)?;
        dir.durable = dir.entries.clone();
        dir.pending.clear();
        Ok(())
    }
}

#[derive(Debug)]
struct SimFile {
    state: Arc<Mutex<State>>,
    id: u64,
    epoch: u64,
}

impl SimFile {
    fn state(&self) -> io::Result<MutexGuard<'_, State>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.epoch != self.epoch {
            return Err(stale());
        }
        Ok(state)
    }
}

impl File for SimFile {
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        let mut state = self.state()?;
        state.alive()?;
        let data = &state.node(self.id).data;
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let bytes = start
            .checked_add(buf.len())
            .and_then(|end| data.get(start..end))
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        buf.copy_from_slice(bytes);
        Ok(())
    }

    fn append(&self, buf: &[u8]) -> io::Result<()> {
        let mut state = self.state()?;
        state.change()?;
        state.node(self.id).data.extend_from_slice(buf);
        Ok(())
    }

    fn len(&self) -> io::Result<u64> {
        let mut state = self.state()?;
        state.alive()?;
        Ok(state.node(self.id).data.len() as u64)
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        let mut state = self.state()?;
        state.change()?;
        let len = usize::try_from(len).map_err(io::Error::other)?;
        state.node(self.id).data.resize(len, 0);
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        let mut state = self.state()?;
        state.change()?;
        let node = state.node(self.id);
        node.durable = node.data.clone();
        Ok(())
    }
}

#[derive(Debug)]
struct SimLock {
    state: Arc<Mutex<State>>,
    path: PathBuf,
    epoch: u64,
}

impl Lock for SimLock {}

impl Drop for SimLock {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.epoch == self.epoch {
            state.locks.remove(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> (SimFs, PathBuf) {
        let fs = SimFs::new();
        let dir = PathBuf::from("/db");
        fs.create_dir_all(&dir).unwrap();
        (fs, dir)
    }

    /// Every outcome of crashing a copy of the same history, over many seeds.
    fn outcomes<T: Ord>(
        history: impl Fn(&SimFs, &Path),
        observe: impl Fn(&SimFs, &Path) -> T,
    ) -> BTreeSet<T> {
        (0..200)
            .map(|seed| {
                let (fs, dir) = dir();
                history(&fs, &dir);
                fs.crash(seed);
                observe(&fs, &dir)
            })
            .collect()
    }

    #[test]
    fn what_was_synced_survives_every_crash() {
        let found = outcomes(
            |fs, dir| {
                let file = fs.create_new(&dir.join("a")).unwrap();
                file.append(b"hello").unwrap();
                file.sync().unwrap();
                fs.sync_dir(dir).unwrap();
            },
            |fs, dir| fs.read(&dir.join("a")).unwrap(),
        );
        assert_eq!(found, BTreeSet::from([b"hello".to_vec()]));
    }

    #[test]
    fn unsynced_bytes_may_be_lost_or_zeroed() {
        let found = outcomes(
            |fs, dir| {
                let file = fs.create_new(&dir.join("a")).unwrap();
                file.append(&[1; 600]).unwrap();
                file.sync().unwrap();
                fs.sync_dir(dir).unwrap();
                file.append(&[2; 600]).unwrap();
            },
            |fs, dir| fs.read(&dir.join("a")).unwrap(),
        );
        // Any length from the synced one to the latest one, and the
        // second sector (bytes 512..1024) holds old or new bytes.
        assert!(
            found
                .iter()
                .all(|data| data.len() >= 600 && data.len() <= 1200)
        );
        assert!(found.iter().all(|data| data[..512] == [1; 512]));
        assert!(found.iter().any(|data| data.len() > 600 && data[600] == 0));
        assert!(found.iter().any(|data| data.len() > 600 && data[600] == 2));
        assert!(found.iter().any(|data| data.len() == 600));
    }

    #[test]
    fn a_synced_file_without_a_synced_directory_may_vanish() {
        let found = outcomes(
            |fs, dir| {
                let file = fs.create_new(&dir.join("a")).unwrap();
                file.append(b"x").unwrap();
                file.sync().unwrap();
            },
            |fs, dir| fs.read(&dir.join("a")).ok(),
        );
        assert_eq!(found, BTreeSet::from([None, Some(b"x".to_vec())]));
    }

    #[test]
    fn an_unsynced_rename_may_be_undone() {
        let found = outcomes(
            |fs, dir| {
                let file = fs.create_new(&dir.join("tmp")).unwrap();
                file.append(b"x").unwrap();
                file.sync().unwrap();
                fs.sync_dir(dir).unwrap();
                fs.rename(&dir.join("tmp"), &dir.join("final")).unwrap();
            },
            |fs, dir| {
                let mut names = fs.list(dir).unwrap();
                names.sort();
                names
            },
        );
        assert_eq!(
            found,
            BTreeSet::from([vec!["final".to_owned()], vec!["tmp".to_owned()]])
        );
    }

    #[test]
    fn the_same_seed_gives_the_same_crash() {
        let run = |seed| {
            let (fs, dir) = dir();
            let file = fs.create_new(&dir.join("a")).unwrap();
            file.append(&[7; 5000]).unwrap();
            fs.crash(seed);
            fs.read(&dir.join("a")).ok()
        };
        assert!((0..50).all(|seed| run(seed) == run(seed)));
    }

    #[test]
    fn the_machine_stops_after_its_budget() {
        let (fs, dir) = dir();
        let file = fs.create_new(&dir.join("a")).unwrap();
        fs.crash_after(2);
        file.append(b"1").unwrap();
        file.append(b"2").unwrap();
        assert!(file.append(b"3").is_err());
        assert!(fs.is_down());
        assert!(fs.list(&dir).is_err(), "nothing works until the reboot");
        fs.crash(0);
        assert!(!fs.is_down());
        assert!(file.append(b"4").is_err(), "handles die with the machine");
        assert!(fs.list(&dir).is_ok());
    }

    #[test]
    fn locks_exclude_and_die_with_the_machine() {
        let (fs, dir) = dir();
        let lock = fs.lock(&dir.join("LOCK")).unwrap();
        let again = fs.lock(&dir.join("LOCK")).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::WouldBlock);
        drop(lock);
        let held = fs.lock(&dir.join("LOCK")).unwrap();
        fs.crash(1);
        drop(held);
        fs.lock(&dir.join("LOCK")).unwrap();
    }
}
