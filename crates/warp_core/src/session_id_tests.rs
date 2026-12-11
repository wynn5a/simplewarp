use super::*;

#[test]
fn sqlite_representation_round_trips_every_id() {
    for id in [1, i64::MAX as u64, i64::MAX as u64 + 1, u64::MAX] {
        let session_id = SessionId::from(id);
        assert_eq!(SessionId::from_sqlite(session_id.to_sqlite()), session_id);
    }
}

#[test]
fn sqlite_representation_keeps_ids_already_stored() {
    assert_eq!(SessionId::from(42).to_sqlite(), 42);
}
