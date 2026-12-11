use serde::{Deserialize, Serialize};

/// Unique identifier for a terminal session.
///
/// Each bootstrapped subshell (including SSH sessions) gets its own `SessionId`.
/// This type is defined in `warp_core` so that lower-level crates (e.g. `repo_metadata`)
/// can reference it without depending on the `app` crate.
#[derive(Copy, Clone, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct SessionId(u64);

impl SessionId {
    pub fn as_u64(&self) -> u64 {
        self.0
    }

    /// The ID as SQLite stores it. SQLite integers are signed, so an ID above `i64::MAX` is
    /// stored as the negative number with the same bits.
    pub fn to_sqlite(self) -> i64 {
        self.0.cast_signed()
    }

    /// The inverse of [`Self::to_sqlite`].
    pub fn from_sqlite(id: i64) -> Self {
        Self(id.cast_unsigned())
    }
}

impl From<u64> for SessionId {
    fn from(id: u64) -> Self {
        Self(id)
    }
}

impl From<SessionId> for u64 {
    fn from(session_id: SessionId) -> Self {
        session_id.as_u64()
    }
}

#[cfg(test)]
#[path = "session_id_tests.rs"]
mod tests;
