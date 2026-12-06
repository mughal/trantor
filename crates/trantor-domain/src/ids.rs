//! Strongly typed identifiers, so IDs of different kinds can never be mixed up
//! at compile time.
//!
//! Persistent IDs (`RootId`, `FileId`, `ChunkId`, `JobId`) wrap the SQLite
//! `INTEGER PRIMARY KEY` assigned by `trantor-storage` (ADR-0002 §4). They are
//! local to one database and never minted by other crates. `EventId` stays a
//! UUID because events are created in memory before (or without) persistence.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use uuid::Uuid;

macro_rules! define_row_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub i64);

        impl $name {
            /// Wrap a database row id.
            #[must_use]
            pub const fn new(id: i64) -> Self {
                Self(id)
            }

            /// The underlying row id.
            #[must_use]
            pub const fn get(self) -> i64 {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl FromStr for $name {
            type Err = std::num::ParseIntError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                s.parse().map(Self)
            }
        }
    };
}

define_row_id!(
    /// Identifies a user-approved scan root.
    RootId
);
define_row_id!(
    /// Identifies a file record. Stable across renames when the filesystem
    /// provides a stable identity.
    FileId
);
define_row_id!(
    /// Identifies an extracted text chunk.
    ChunkId
);
define_row_id!(
    /// Identifies a background job.
    JobId
);

/// Identifies a recorded change or domain event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EventId(pub Uuid);

impl EventId {
    /// Generate a new random identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Wrap an existing UUID.
    #[must_use]
    pub const fn from_uuid(id: Uuid) -> Self {
        Self(id)
    }

    /// The underlying UUID.
    #[must_use]
    pub const fn as_uuid(&self) -> &Uuid {
        &self.0
    }
}

impl Default for EventId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for EventId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for EventId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_ids_round_trip_through_strings() {
        let id = FileId::new(42);
        let parsed: FileId = id.to_string().parse().expect("valid id");
        assert_eq!(id, parsed);
        assert_eq!(parsed.get(), 42);
    }

    #[test]
    fn invalid_id_string_is_rejected() {
        assert!("not-a-number".parse::<RootId>().is_err());
        assert!("not-a-uuid".parse::<EventId>().is_err());
    }

    #[test]
    fn ids_serialize_transparently() {
        let json = serde_json::to_string(&RootId::new(7)).expect("serialize");
        assert_eq!(json, "7");
        let json = serde_json::to_string(&EventId::from_uuid(Uuid::nil())).expect("serialize");
        assert_eq!(json, "\"00000000-0000-0000-0000-000000000000\"");
    }
}
