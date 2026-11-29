//! Who a key belongs to: a tenant, or the system.

use std::fmt;
use std::num::NonZeroU64;

/// A tenant's internal id. A tenant's name maps to its id elsewhere, so that
/// renaming a tenant rewrites none of its keys.
///
/// Never zero: id 0 is the system's space, so a tenant id cannot point into
/// it, even by a forgotten default. `TenantId` has no `Default` for the same
/// reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TenantId(NonZeroU64);

impl TenantId {
    /// The tenant with id `id`, or `None` for 0, which is reserved for the
    /// system.
    pub const fn new(id: u64) -> Option<TenantId> {
        match NonZeroU64::new(id) {
            Some(id) => Some(TenantId(id)),
            None => None,
        }
    }

    /// The id as a number.
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl fmt::Display for TenantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tenant {}", self.0)
    }
}

/// The first field of every key: whose data it is.
///
/// Each space is a contiguous range of the keyspace, the system's first and
/// then each tenant's in id order, so a prefix scan over a space never
/// reaches another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Space {
    /// Data that belongs to no tenant, such as the table from tenant names
    /// to ids.
    System,
    /// One tenant's data.
    Tenant(TenantId),
}

impl Space {
    /// The number this space is encoded as.
    pub(crate) const fn id(self) -> u64 {
        match self {
            Space::System => 0,
            Space::Tenant(tenant) => tenant.get(),
        }
    }

    pub(crate) const fn from_id(id: u64) -> Space {
        match TenantId::new(id) {
            Some(tenant) => Space::Tenant(tenant),
            None => Space::System,
        }
    }
}

impl From<TenantId> for Space {
    fn from(tenant: TenantId) -> Space {
        Space::Tenant(tenant)
    }
}

impl fmt::Display for Space {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Space::System => f.write_str("system"),
            Space::Tenant(tenant) => tenant.fmt(f),
        }
    }
}
