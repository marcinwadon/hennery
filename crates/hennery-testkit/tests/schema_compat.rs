//! A database with the whole schema of this binary, opened by the binary
//! of release 0.18.0 (redesign 2026-12, plan 9 B). That binary knows the
//! `kernel` and `gateway` components and the store's `user_version` at the
//! lengths pinned here, and nothing of `history` (slice 9) or `launcher`
//! ("All hats"): `migrate_component` refuses a component newer than the
//! binary and leaves one it does not ask about alone, so a return to
//! 0.18.0 keeps working as long as those three lists do not grow. A list
//! that grows fails this test, and that is the point: a new table goes in
//! a component of its own.
use hennery_gateway::store::GatewayStore;
use hennery_kernel::db;
use hennery_kernel::{hosts::Hosts, operator::Operator};
use hennery_sessions::store::Store;
use std::collections::BTreeMap;

/// The lengths of the lists release 0.18.0 was built with.
const KERNEL_0_18_0: usize = 19;
const GATEWAY_0_18_0: usize = 6;
// The 0.18.0 release includes the per-hat auto-continue migration (#511).
const STORE_0_18_0: usize = 70;

/// A list of `len` steps that is never run: a component already at `len`
/// has nothing to apply, so only the version gate speaks.
fn gate(len: usize) -> Vec<&'static str> {
    vec!["SELECT 1 WHERE 0"; len]
}

#[test]
fn the_binary_of_0_18_0_opens_a_database_with_the_whole_new_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hennery.db");
    // Everything the collector opens at start.
    let hosts = Hosts::open(&path).unwrap();
    let _store = Store::open(&path).unwrap();
    let _operator = Operator::open(&path).unwrap();
    let _gateway = GatewayStore::open(&path).unwrap();
    drop(hosts);

    let mut conn = rusqlite::Connection::open(&path).unwrap();
    let versions: BTreeMap<String, usize> = conn
        .prepare("SELECT component, version FROM schema_versions ORDER BY component")
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let user_version: usize = conn
        .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
        .unwrap() as usize;
    assert_eq!(
        (versions.get("kernel"), versions.get("gateway"), user_version),
        (Some(&KERNEL_0_18_0), Some(&GATEWAY_0_18_0), STORE_0_18_0),
        "a list release 0.18.0 was built with grew: that binary would refuse this database ({versions:?}, user_version {user_version})"
    );
    assert!(versions.contains_key("history"), "{versions:?}");
    assert!(versions.contains_key("launcher"), "{versions:?}");
    assert!(versions.contains_key("hat_hosts"), "{versions:?}");
    assert!(versions.contains_key("external_work_changes"), "{versions:?}");
    assert_eq!(versions.get("work_profile_checks"), Some(&1));
    assert_eq!(versions.get("work_origins"), Some(&1));
    assert_eq!(versions.get("external_work_run"), Some(&1));
    assert_eq!(versions.get("work_decisions"), Some(&1));
    assert_eq!(versions.get("work_decision_peers"), Some(&1));
    assert!(versions.contains_key("external_work"), "{versions:?}");
    assert_eq!(versions.get("work_feedback"), Some(&1));
    assert_eq!(versions.get("work_outcome"), Some(&1));
    assert_eq!(versions.get("work_plans"), Some(&1));
    assert_eq!(versions.get("work_maintenance"), Some(&1));
    assert_eq!(versions.get("work_autopilot"), Some(&1));
    assert!(versions.contains_key("work_projects"), "{versions:?}");
    assert_eq!(versions.get("work_manual_runs"), Some(&1));
    db::migrate_component(&mut conn, "work_projects", &gate(2)).unwrap();

    // The gates of 0.18.0 pass and leave the newer components alone.
    db::migrate_component(&mut conn, "kernel", &gate(KERNEL_0_18_0)).unwrap();
    db::migrate_component(&mut conn, "gateway", &gate(GATEWAY_0_18_0)).unwrap();
    db::migrate(&mut conn, &gate(STORE_0_18_0)).unwrap();
    let after: Vec<(String, i64)> = conn
        .prepare("SELECT component, version FROM schema_versions WHERE component IN ('history', 'launcher', 'work_projects') ORDER BY component")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(after.len(), 3, "{after:?}");
    assert!(after.iter().all(|(_, v)| *v >= 1), "{after:?}");

    // And the gates do refuse a database that is newer than the binary:
    // a list one step shorter is a binary from before.
    let err = db::migrate_component(&mut conn, "kernel", &gate(KERNEL_0_18_0 - 1)).unwrap_err();
    assert!(format!("{err:#}").contains("newer than this binary"), "{err:#}");
    let err = db::migrate(&mut conn, &gate(STORE_0_18_0 - 1)).unwrap_err();
    assert!(format!("{err:#}").contains("newer than this binary"), "{err:#}");

    // What the older binary saves meanwhile is read by both: a hat's values
    // through the kernel's own tables, a host's path rules the same; the
    // rules' revision is a digest of the stored set, so a set the older
    // binary replaced is seen as changed by a page that read it before.
    let hosts = Hosts::open(&path).unwrap();
    assert!(!hosts.hats().unwrap().is_empty());
}
