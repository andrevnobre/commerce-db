/// Result type for storage operations.
pub type Result<T> = std::result::Result<T, Error>;

/// What can go wrong in the storage layer.
///
/// A missing key is not an error: reads return `Ok(None)` for it. Each variant
/// tells the caller something different about what to do next.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The operating system reported an I/O failure. Depending on the cause,
    /// retrying may succeed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Stored data failed a consistency check, such as a checksum. The data
    /// must not be served; the caller should stop rather than retry.
    #[error("corruption: {0}")]
    Corruption(String),

    /// The caller broke the contract, for example with an empty or oversized
    /// key. Retrying the same call fails the same way.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// The storage can no longer guarantee durability and refuses further
    /// writes until it is reopened and recovered from its log.
    ///
    /// The main cause is a failed sync. After `fsync` fails, the operating
    /// system may already have dropped the unwritten pages, and a later
    /// `fsync` can report success for data that was lost. Treating the first
    /// failure as fatal is the only safe response.
    #[error("storage has failed and must be recovered: {0}")]
    Failed(String),

    /// The storage is behind on background work — flushes or compaction —
    /// and held this write as long as it allows. Nothing was written;
    /// retrying later may succeed.
    #[error("storage is busy: {0}")]
    Busy(String),
}

impl Error {
    /// The same error again, for each of several callers it failed.
    pub(crate) fn again(&self) -> Error {
        match self {
            Error::Io(error) => Error::Io(std::io::Error::new(error.kind(), error.to_string())),
            Error::Corruption(why) => Error::Corruption(why.clone()),
            Error::InvalidInput(why) => Error::InvalidInput(why.clone()),
            Error::Failed(why) => Error::Failed(why.clone()),
            Error::Busy(why) => Error::Busy(why.clone()),
        }
    }
}
