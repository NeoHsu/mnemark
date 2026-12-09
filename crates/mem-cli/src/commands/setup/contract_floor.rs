//! The contract floor of ADR 0009: the minor release whose skill, policy
//! block, and session hook every later release still accepts.
//!
//! Raise it, to the minor release that makes the change, only when that
//! release breaks something that older agent text uses: a command, flag,
//! default, JSON field, error code, or the behavior of the session gate. Then
//! replace the copy of the floor release's agent text in
//! `crates/mem-cli/tests/fixtures/contract-floor/` with
//! `mise run contract:floor-update`. The floor names a minor release only, so
//! the version bump leaves it alone. Tests include this file through
//! `tests/support/mod.rs`.

/// `[MAJOR, MINOR]` of the floor. 0.12 raised it to 0.12: policy version 7
/// and the prime gate changed how a session starts.
pub(crate) const CONTRACT_FLOOR: [u64; 2] = [0, 12];
