//! The file system underneath the storage layer.
//!
//! Every byte the storage reads or writes goes through [`FileSystem`]. In
//! production that is [`RealFs`], the operating system's; in tests it can
//! be [`SimFs`], which keeps files in memory, remembers what was synced and
//! what was not, and on a crash throws away what a real disk could lose
//! (`docs/design.md` §13, *The file system underneath*).
//!
//! The trait is used as an object, `Arc<dyn FileSystem>`, so storage types
//! do not carry a type parameter: the layers above never see which file
//! system is underneath. A call through it costs nanoseconds; the cheapest
//! real file system call costs microseconds.

mod sim;

use std::fmt;
use std::fs::{self, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use sim::SimFs;

/// The calls the storage makes on files and directories.
///
/// Paths are absolute or relative to the process's working directory, as
/// with `std::fs`. Durability follows POSIX: a file's bytes and length are
/// durable once [`File::sync`] returns; a directory's entries — files
/// created, renamed or removed in it — once [`FileSystem::sync_dir`] does.
/// Nothing else is.
pub trait FileSystem: Send + Sync + fmt::Debug {
    /// Creates `dir` and its parents if they do not exist.
    fn create_dir_all(&self, dir: &Path) -> io::Result<()>;

    /// Creates `dir`, whose parent must exist. Fails with
    /// [`io::ErrorKind::AlreadyExists`] if anything is already there.
    fn create_dir(&self, dir: &Path) -> io::Result<()>;

    /// Takes an exclusive lock on the file at `path`, creating it if needed.
    /// The lock lasts until the returned guard is dropped. If it is held
    /// elsewhere, the error has kind [`io::ErrorKind::WouldBlock`].
    fn lock(&self, path: &Path) -> io::Result<Box<dyn Lock>>;

    /// Creates a file that must not exist yet, open for appending.
    fn create_new(&self, path: &Path) -> io::Result<Arc<dyn File>>;

    /// Creates a file, or empties one that exists, open for appending.
    fn create(&self, path: &Path) -> io::Result<Arc<dyn File>>;

    /// Opens a file that exists, for reading and appending.
    fn open(&self, path: &Path) -> io::Result<Arc<dyn File>>;

    /// Reads a whole file.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;

    /// Renames a file, replacing any file at `to`, atomically.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Gives the file at `from` a second name, `to`, which must not exist.
    /// Both names are the same file: its bytes are shared, and it is removed
    /// only when its last name is. An immutable file can be linked to be
    /// copied for free; a file still being written must not be.
    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Removes a file.
    fn remove_file(&self, path: &Path) -> io::Result<()>;

    /// Removes an empty directory. Fails if it holds anything.
    fn remove_dir(&self, path: &Path) -> io::Result<()>;

    /// The names of the files in `dir`, in no particular order.
    fn list(&self, dir: &Path) -> io::Result<Vec<String>>;

    /// Makes the changes to `dir`'s entries durable.
    fn sync_dir(&self, dir: &Path) -> io::Result<()>;
}

/// An open file. Every method takes `&self`, so one handle can be shared by
/// readers and a writer.
pub trait File: Send + Sync + fmt::Debug {
    /// Fills `buf` from `offset`; reading past the end is an error.
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()>;

    /// Appends `buf` at the end of the file.
    fn append(&self, buf: &[u8]) -> io::Result<()>;

    /// The file's length.
    fn len(&self) -> io::Result<u64>;

    /// Whether the file holds no bytes.
    fn is_empty(&self) -> io::Result<bool> {
        self.len().map(|len| len == 0)
    }

    /// Cuts the file to `len` bytes, or extends it with zeros.
    fn set_len(&self, len: u64) -> io::Result<()>;

    /// Makes the file's bytes and length durable.
    fn sync(&self) -> io::Result<()>;
}

/// A held lock, released when dropped.
pub trait Lock: Send + Sync + fmt::Debug {}

/// A directory on a file system: where the storage keeps its files.
#[derive(Debug, Clone)]
pub struct Dir {
    fs: Arc<dyn FileSystem>,
    path: PathBuf,
}

impl Dir {
    /// `path` on `fs`.
    pub fn new(fs: Arc<dyn FileSystem>, path: impl Into<PathBuf>) -> Dir {
        Dir {
            fs,
            path: path.into(),
        }
    }

    /// `path` on the operating system's file system.
    pub fn real(path: impl Into<PathBuf>) -> Dir {
        Dir::new(Arc::new(RealFs), path)
    }

    /// The file system.
    pub fn fs(&self) -> &dyn FileSystem {
        &*self.fs
    }

    /// A subdirectory, on the same file system.
    pub fn child(&self, name: &str) -> Dir {
        Dir::new(self.fs.clone(), self.join(name))
    }

    /// The directory's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The path of the file `name` in this directory.
    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// Makes changes to this directory's entries durable.
    pub fn sync(&self) -> io::Result<()> {
        self.fs.sync_dir(&self.path)
    }
}

/// Writes through a [`File`] with [`io::Write`], appending.
#[derive(Debug)]
pub(crate) struct Appender(pub(crate) Arc<dyn File>);

impl io::Write for Appender {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.append(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The operating system's file system.
///
/// A sync is `fsync` on the file or directory; on macOS the standard
/// library makes it `F_FULLFSYNC`, which also flushes the drive's cache.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealFs;

#[derive(Debug)]
struct RealFile(fs::File);

#[derive(Debug)]
struct RealLock(#[allow(dead_code)] fs::File);

impl Lock for RealLock {}

impl File for RealFile {
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        self.0.read_exact_at(buf, offset)
    }

    fn append(&self, buf: &[u8]) -> io::Result<()> {
        io::Write::write_all(&mut &self.0, buf)
    }

    fn len(&self) -> io::Result<u64> {
        Ok(self.0.metadata()?.len())
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.0.set_len(len)
    }

    fn sync(&self) -> io::Result<()> {
        self.0.sync_data()
    }
}

impl FileSystem for RealFs {
    fn create_dir_all(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)
    }

    fn create_dir(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir(dir)
    }

    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::hard_link(from, to)
    }

    fn lock(&self, path: &Path) -> io::Result<Box<dyn Lock>> {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Box::new(RealLock(file))),
            Err(TryLockError::WouldBlock) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("{} is locked elsewhere", path.display()),
            )),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    fn create_new(&self, path: &Path) -> io::Result<Arc<dyn File>> {
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create_new(true)
            .open(path)?;
        Ok(Arc::new(RealFile(file)))
    }

    fn create(&self, path: &Path) -> io::Result<Arc<dyn File>> {
        // Truncation needs write access; appending needs every write at the
        // end, which a file opened only for appending guarantees.
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        self.open(path)
    }

    fn open(&self, path: &Path) -> io::Result<Arc<dyn File>> {
        let file = OpenOptions::new().read(true).append(true).open(path)?;
        Ok(Arc::new(RealFile(file)))
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        fs::read(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir(path)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if let Some(name) = entry.file_name().to_str() {
                names.push(name.to_owned());
            }
        }
        Ok(names)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        fs::File::open(dir)?.sync_all()
    }
}
