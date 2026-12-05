use super::*;
use crate::HostProfile;

fn temp_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    (dir, store)
}

/// A database the engine cannot read must not keep the app from starting:
/// the damaged file is parked beside itself (never deleted) and a fresh
/// one takes its place, and the parking path is reported to the shell.
#[test]
fn an_unusable_database_is_parked_and_a_fresh_one_takes_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("deskvnc.db");
    std::fs::write(&db, b"this is not a sqlite database").unwrap();

    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    let backup = store
        .recovery_backup()
        .expect("a recovery must be reported");
    assert_eq!(
        std::fs::read(backup).unwrap(),
        b"this is not a sqlite database",
        "the damaged file is parked, not deleted or rewritten"
    );
    assert!(
        backup.to_string_lossy().contains(".bad-"),
        "the backup name says what it is"
    );
    assert!(store.list_hosts().unwrap().is_empty(), "fresh store works");

    // A later open is normal: no second recovery.
    let again = Store::open(Some(dir.path().to_path_buf())).unwrap();
    assert!(again.recovery_backup().is_none());
}

#[test]
fn a_failed_migration_leaves_the_library_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("deskvnc.db");
    let connection = Connection::open(&db).unwrap();
    connection
        .execute_batch("CREATE TABLE hosts (id TEXT); INSERT INTO hosts VALUES ('keep');")
        .unwrap();
    drop(connection);

    assert!(Store::open(Some(dir.path().to_path_buf())).is_err());
    let connection = Connection::open(&db).unwrap();
    let id: String = connection
        .query_row("SELECT id FROM hosts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(id, "keep");
}

#[test]
fn a_failed_upgrade_opens_compatible_hosts_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("deskvnc.db");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(MIGRATIONS[0]).unwrap();
    // Migration 2 cannot rename the older pin table while this name exists.
    conn.execute_batch(
        "PRAGMA user_version=1;
         CREATE TABLE cert_pins_v1 (marker TEXT);
         INSERT INTO hosts (id, friendly_name, address) VALUES ('keep','Main','localhost');",
    )
    .unwrap();
    drop(conn);

    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(store.failed_migration(), Some(2));
    assert!(store.recovery_backup().is_none());
    let hosts = store.list_hosts().unwrap();
    assert_eq!(hosts[0].id, "keep");
    assert_eq!(hosts[0].protocol, "vnc");
    assert!(matches!(
        store.ensure_writable(),
        Err(Error::ReadOnlyLibrary)
    ));
    assert!(store.delete_host("keep").is_err());
    drop(store);

    let conn = Connection::open(&db).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 1);
    let count: i64 = conn
        .query_row("SELECT count(*) FROM hosts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn a_locked_database_is_not_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("deskvnc.db");
    let connection = Connection::open(&db).unwrap();
    connection.execute_batch("CREATE TABLE marker (value TEXT); INSERT INTO marker VALUES ('keep'); BEGIN EXCLUSIVE;").unwrap();

    let error = match Store::open(Some(dir.path().to_path_buf())) {
        Ok(_) => panic!("opening a locked database must fail"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        Error::Db(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                ..
            },
            _
        ))
    ));
    connection.execute_batch("ROLLBACK").unwrap();
    drop(connection);
    let connection = Connection::open(&db).unwrap();
    let marker: String = connection
        .query_row("SELECT value FROM marker", [], |row| row.get(0))
        .unwrap();
    assert_eq!(marker, "keep");
    assert!(!std::fs::read_dir(dir.path()).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains(".bad-")));
}

/// Parking moves the WAL and SHM sidecars with the database: a torn WAL
/// is the usual real-world source of the damage, and leaving it behind
/// would poison the fresh open. (SQLite itself may have eaten an invalid
/// WAL during the failed open, which is why this drives `park_damaged`
/// directly rather than through `Store::open`.)
#[test]
fn parking_a_damaged_database_moves_its_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("deskvnc.db");
    std::fs::write(&db, b"garbage").unwrap();
    std::fs::write(dir.path().join("deskvnc.db-wal"), b"torn wal").unwrap();
    std::fs::write(dir.path().join("deskvnc.db-shm"), b"torn shm").unwrap();

    let backup = park_damaged(&db).unwrap();
    let mut parked_wal = backup.as_os_str().to_owned();
    parked_wal.push("-wal");
    let mut parked_shm = backup.as_os_str().to_owned();
    parked_shm.push("-shm");
    assert!(backup.exists());
    assert_eq!(std::fs::read(&backup).unwrap(), b"garbage");
    assert_eq!(
        std::fs::read(std::path::PathBuf::from(parked_wal)).unwrap(),
        b"torn wal"
    );
    assert_eq!(
        std::fs::read(std::path::PathBuf::from(parked_shm)).unwrap(),
        b"torn shm"
    );
    assert!(!db.exists());
    assert!(!dir.path().join("deskvnc.db-wal").exists());
    assert!(!dir.path().join("deskvnc.db-shm").exists());
}

/// The inbox is a list of MACHINES: the same number twice is one row,
/// because a person who sends the same number twice means the same
/// machine and a second row would make the operator connect twice.
#[test]
fn the_inbox_is_a_list_of_machines() {
    let (_dir, store) = temp_store();
    let first = store.inbox_add("250739098", Some("a client")).unwrap();
    let second = store
        .inbox_add("250739098", Some("the same client"))
        .unwrap();
    assert_eq!(first.id, second.id, "one number is one row");
    let rows = store.inbox_list().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].number, "250739098");
    assert_eq!(rows[0].state, "unknown", "nothing has been asked yet");
}

/// A state is what the registry answered, and it is stored with the time
/// it was answered, so the UI can say "as of" rather than "now".
#[test]
fn a_state_is_recorded_with_its_time() {
    let (_dir, store) = temp_store();
    let row = store.inbox_add("250739098", None).unwrap();
    store
        .inbox_set_state(
            &row.id,
            Some("abc123"),
            "no-address",
            Some("it published no address"),
            1234,
        )
        .unwrap();
    let rows = store.inbox_list().unwrap();
    assert_eq!(rows[0].state, "no-address");
    assert_eq!(rows[0].device_id.as_deref(), Some("abc123"));
    assert_eq!(rows[0].last_checked_at, Some(1234));
}

/// Removing a row forgets the LIST, not the machine: nothing here
/// touches a device, and the operator can add the number again.
#[test]
fn removing_a_row_forgets_only_the_row() {
    let (_dir, store) = temp_store();
    let row = store.inbox_add("250739098", None).unwrap();
    store.inbox_remove(&row.id).unwrap();
    assert!(store.inbox_list().unwrap().is_empty());
    let again = store.inbox_add("250739098", None).unwrap();
    assert_eq!(again.number, "250739098");
}

fn sample_host(name: &str, address: &str) -> HostProfile {
    HostProfile {
        friendly_name: name.to_string(),
        address: address.to_string(),
        port: 5901,
        os_hint: Some("macos".into()),
        server_hint: Some("macOS Screen Sharing".into()),
        security_pref: Some("apple-dh".into()),
        quality_pref: "high".into(),
        color_depth: Some(24),
        scaling_mode: "aspect-fit".into(),
        keyboard_mode: "unicode".into(),
        passthrough: true,
        view_only: false,
        ssh_tunnel: Some(r#"{"enabled":true,"host":"jump","port":22}"#.into()),
        wol_mac: Some("aa:bb:cc:dd:ee:ff".into()),
        wol_broadcast: Some("192.168.1.255".into()),
        network_id: Some("home-wifi".into()),
        cert_pin: Some("ab".repeat(32)),
        has_password: true,
        ..Default::default()
    }
}

/// A tag that is not there is refused, on both paths that write a host's
/// tag set.
///
/// `host_tags` has no foreign keys, so a row naming a deleted tag can be
/// written. Such a row cannot be looked up in the interface, yet it still
/// filters the host out of a tag search, and the host then disappears with
/// no way to find it. `add_tag_to_hosts` already refused this; the whole
/// set is refused, so the two paths agree.
#[test]
fn a_tag_that_does_not_exist_is_refused() {
    let (_dir, store) = temp_store();
    let tag = Tag {
        id: "tag-real".into(),
        name: "Real".into(),
        color: "red".into(),
    };
    store.save_tag(&tag).unwrap();
    let mut host = sample_host("Studio", "192.168.1.20");
    host.id = "host-1".into();
    host.tags = vec!["tag-real".into()];
    store.save_host(&host).unwrap();

    // A host carrying a tag that is not there is refused, and nothing is
    // written.
    let mut bad = sample_host("Studio", "192.168.1.20");
    bad.id = "host-2".into();
    bad.tags = vec!["tag-real".into(), "tag-gone".into()];
    assert!(store.save_host(&bad).is_err());
    assert!(store.get_host("host-2").unwrap().is_none());

    // The same set through the other path.
    assert!(store.set_host_tags("host-1", &["tag-gone".into()]).is_err());
    // And the host keeps the tags it had.
    let kept = store.get_host("host-1").unwrap().unwrap();
    assert_eq!(kept.tags, vec!["tag-real".to_string()]);

    // A tag that IS there is accepted.
    store.set_host_tags("host-1", &["tag-real".into()]).unwrap();
    let kept = store.get_host("host-1").unwrap().unwrap();
    assert_eq!(kept.tags, vec!["tag-real".to_string()]);
}

#[test]
fn schema_creation_and_migration_idempotency() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
        let conn = store.conn.lock();
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
        for table in [
            "hosts",
            "groups",
            "tags",
            "host_tags",
            "history",
            "settings",
            "cert_pins",
        ] {
            let n: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "missing table {table}");
        }
        // Migration v3's columns, checked by name rather than by
        // `MIGRATIONS.len()` alone: a migration that ran and did nothing
        // would still bump the pragma.
        for (table, column) in [
            ("hosts", "protocol"),
            ("hosts", "rdp_settings"),
            ("hosts", "ssh_settings"),
            ("history", "protocol"),
        ] {
            let found: i64 = conn
                .query_row(
                    &format!("SELECT count(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
                    [column],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(found, 1, "missing column {table}.{column}");
        }
    }
    // Re-opening must not fail or re-run migrations.
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    let v: i64 = store
        .conn
        .lock()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v as usize, MIGRATIONS.len());
}

#[test]
fn host_crud_round_trip() {
    let (_dir, store) = temp_store();
    let host = sample_host("Living Room Mac", "192.168.1.42");
    store.save_host(&host).unwrap();

    let got = store
        .get_host(&host.id)
        .unwrap()
        .expect("host should exist");
    assert_eq!(got.friendly_name, "Living Room Mac");
    assert_eq!(got.address, "192.168.1.42");
    assert_eq!(got.port, 5901);
    assert_eq!(got.os_hint.as_deref(), Some("macos"));
    assert_eq!(got.quality_pref, "high");
    assert_eq!(got.scaling_mode, "aspect-fit");
    assert_eq!(got.keyboard_mode, "unicode");
    assert!(got.passthrough);
    assert!(!got.view_only);
    assert!(got.has_password);
    assert_eq!(got.ssh_tunnel, host.ssh_tunnel);
    assert_eq!(got.cert_pin, host.cert_pin);
    assert_eq!(got.created_at, host.created_at);

    // Update (upsert on same id) preserves created_at.
    let mut renamed = got.clone();
    renamed.friendly_name = "Bedroom Mac".into();
    store.save_host(&renamed).unwrap();
    let got2 = store.get_host(&host.id).unwrap().unwrap();
    assert_eq!(got2.friendly_name, "Bedroom Mac");
    assert_eq!(got2.created_at, host.created_at);
    assert_eq!(store.list_hosts().unwrap().len(), 1);

    // find_host_by_address
    let found = store
        .find_host_by_address(ProtocolKind::Vnc, "192.168.1.42", 5901)
        .unwrap()
        .unwrap();
    assert_eq!(found.id, host.id);
    assert!(store
        .find_host_by_address(ProtocolKind::Vnc, "192.168.1.42", 5900)
        .unwrap()
        .is_none());
    assert!(
        store
            .find_host_by_address(ProtocolKind::Rdp, "192.168.1.42", 5901)
            .unwrap()
            .is_none(),
        "a VNC profile must never answer an RDP lookup"
    );

    // touch_connected
    store.touch_connected(&host.id).unwrap();
    store.touch_connected(&host.id).unwrap();
    let touched = store.get_host(&host.id).unwrap().unwrap();
    assert_eq!(touched.connect_count, 2);
    assert!(touched.last_connected.is_some());

    // Delete
    store.delete_host(&host.id).unwrap();
    assert!(store.get_host(&host.id).unwrap().is_none());
    assert!(store.list_hosts().unwrap().is_empty());
}

/// A profile write is an upsert of CONFIGURATION. The columns that record
/// history, and the one that records whether the keychain holds a secret,
/// belong to the operations that own them: renaming a host must not reset
/// its connection count, and must not claim a deleted password is still
/// saved.
#[test]
fn editing_a_host_keeps_its_history_and_key_flag() {
    let (_dir, store) = temp_store();
    let mut host = sample_host("Studio", "10.0.0.7");
    host.connect_count = 0;
    host.last_connected = None;
    host.has_password = false;
    store.save_host(&host).unwrap();

    store.touch_connected(&host.id).unwrap();
    store.touch_connected(&host.id).unwrap();
    store.set_has_password(&host.id, true).unwrap();

    // The stale snapshot an editor window would send back: counters from
    // before the connects, and the flag as it was before the password.
    let stale = host.clone();
    store.save_host(&stale).unwrap();
    let kept = store.get_host(&host.id).unwrap().expect("host survives");
    assert_eq!(kept.connect_count, 2, "a rename does not reset the count");
    assert!(
        kept.last_connected.is_some(),
        "a rename keeps the last connect"
    );
    assert!(
        kept.has_password,
        "a profile write does not clear the key flag"
    );

    // Clearing goes through the one writer that means it.
    store.set_has_password(&host.id, false).unwrap();
    store.save_host(&host).unwrap();
    assert!(
        !store.get_host(&host.id).unwrap().unwrap().has_password,
        "a profile write does not resurrect a cleared key flag"
    );

    // INSERT, not UPDATE: a restored row keeps whatever it was saved with.
    let mut restored = sample_host("Restored", "10.0.0.8");
    restored.connect_count = 5;
    restored.has_password = true;
    store.save_host(&restored).unwrap();
    let got = store.get_host(&restored.id).unwrap().unwrap();
    assert_eq!(got.connect_count, 5);
    assert!(got.has_password);
}

/// Ticking "remember this password" on a quick connect has to produce a
/// host to key the credential by, or the tick is a lie (credentials live
/// under a host id, never under a bare endpoint).
#[test]
fn a_quick_connect_that_saves_its_password_gains_a_host_record() {
    let (_dir, store) = temp_store();
    assert!(store.list_hosts().unwrap().is_empty());

    let adopted = store.adopt_endpoint("10.0.0.5", 5900).unwrap();
    assert_eq!(adopted.address, "10.0.0.5");
    assert_eq!(adopted.port, 5900);
    assert_eq!(
        adopted.friendly_name, "10.0.0.5",
        "the address is the only name known at this point"
    );
    assert!(uuid::Uuid::parse_str(&adopted.id).is_ok());
    assert!(!adopted.has_password, "the credential write sets that flag");

    let hosts = store.list_hosts().unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].id, adopted.id);
}

/// Quick connecting to the same machine twice must reuse its host, not
/// pile up a tile per connect.
#[test]
fn a_second_quick_connect_to_the_same_endpoint_reuses_its_host_record() {
    let (_dir, store) = temp_store();
    let first = store.adopt_endpoint("10.0.0.5", 5900).unwrap();
    let second = store.adopt_endpoint("10.0.0.5", 5900).unwrap();
    assert_eq!(first.id, second.id);
    assert_eq!(store.list_hosts().unwrap().len(), 1);

    // A host the user saved by hand is adopted too, rather than shadowed
    // by a second record for the same endpoint.
    let mut named = store.get_host(&first.id).unwrap().unwrap();
    named.friendly_name = "Studio".into();
    store.save_host(&named).unwrap();
    let again = store.adopt_endpoint("10.0.0.5", 5900).unwrap();
    assert_eq!(again.id, first.id);
    assert_eq!(
        again.friendly_name, "Studio",
        "adopting an existing host must not rename it back to its address"
    );
}

/// The session layer already treats these spellings as one machine; the
/// library has to agree or a re-connect mints a duplicate tile.
#[test]
fn case_and_the_mdns_trailing_dot_do_not_split_one_endpoint_in_two() {
    let (_dir, store) = temp_store();
    let adopted = store.adopt_endpoint("Studio.local", 5900).unwrap();

    for spelling in [
        "studio.local",
        "STUDIO.LOCAL",
        "studio.local.",
        " studio.local ",
    ] {
        assert_eq!(
            store.adopt_endpoint(spelling, 5900).unwrap().id,
            adopted.id,
            "{spelling} is the same machine"
        );
    }
    assert_eq!(store.list_hosts().unwrap().len(), 1);

    // …and it works the other way round: a host stored fully-qualified is
    // found by the short spelling the user types.
    let fq = store.adopt_endpoint("pi.local.", 5901).unwrap();
    assert_eq!(fq.address, "pi.local.", "the stored address is left as-is");
    assert_eq!(
        store
            .find_host_by_address(ProtocolKind::Vnc, "PI.local", 5901)
            .unwrap()
            .unwrap()
            .id,
        fq.id
    );
}

/// One address, two servers: a second display on the same box is its own
/// machine as far as the library is concerned.
#[test]
fn the_same_address_on_another_port_is_another_host() {
    let (_dir, store) = temp_store();
    let a = store.adopt_endpoint("10.0.0.5", 5900).unwrap();
    let b = store.adopt_endpoint("10.0.0.5", 5901).unwrap();
    assert_ne!(a.id, b.id);
    assert_eq!(store.list_hosts().unwrap().len(), 2);
}

#[test]
fn groups_round_trip() {
    let (_dir, store) = temp_store();
    let g = Group {
        id: "g1".into(),
        name: "Home".into(),
        parent_id: None,
        sort: 0,
    };
    let child = Group {
        id: "g2".into(),
        name: "Office".into(),
        parent_id: Some("g1".into()),
        sort: 1,
    };
    store.save_group(&g).unwrap();
    store.save_group(&child).unwrap();
    assert_eq!(store.list_groups().unwrap().len(), 2);

    let mut host = sample_host("Grouped", "10.0.0.1");
    host.group_id = Some("g1".into());
    store.save_host(&host).unwrap();

    store.delete_group("g1").unwrap();
    let groups = store.list_groups().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].parent_id, None, "child group re-rooted");
    let h = store.get_host(&host.id).unwrap().unwrap();
    assert_eq!(h.group_id, None, "host ungrouped when its group is deleted");
}

#[test]
fn tag_assignment() {
    let (_dir, store) = temp_store();
    let t1 = Tag {
        id: "t1".into(),
        name: "prod".into(),
        color: "#ff0000".into(),
    };
    let t2 = Tag {
        id: "t2".into(),
        name: "lab".into(),
        color: "#00ff00".into(),
    };
    store.save_tag(&t1).unwrap();
    store.save_tag(&t2).unwrap();
    assert_eq!(store.list_tags().unwrap().len(), 2);

    let host = sample_host("Tagged", "10.0.0.2");
    store.save_host(&host).unwrap();
    store
        .set_host_tags(&host.id, &["t1".into(), "t2".into()])
        .unwrap();
    let got = store.get_host(&host.id).unwrap().unwrap();
    assert_eq!(got.tags, vec!["t1".to_string(), "t2".to_string()]);
    assert_eq!(store.list_hosts().unwrap()[0].tags.len(), 2);

    // Replacing the set works.
    store.set_host_tags(&host.id, &["t2".into()]).unwrap();
    assert_eq!(
        store.get_host(&host.id).unwrap().unwrap().tags,
        vec!["t2".to_string()]
    );

    // Deleting a tag removes assignments.
    store.delete_tag("t2").unwrap();
    assert!(store.get_host(&host.id).unwrap().unwrap().tags.is_empty());

    // save_host also syncs tags carried on the profile.
    store.save_tag(&t1).unwrap();
    let mut host2 = store.get_host(&host.id).unwrap().unwrap();
    host2.tags = vec!["t1".into()];
    store.save_host(&host2).unwrap();
    assert_eq!(
        store.get_host(&host.id).unwrap().unwrap().tags,
        vec!["t1".to_string()]
    );
}

#[test]
fn set_hosts_group_moves_a_selection_in_and_out_of_a_group() {
    let (_dir, store) = temp_store();
    store
        .save_group(&Group {
            id: "g1".into(),
            name: "Home".into(),
            parent_id: None,
            sort: 0,
        })
        .unwrap();
    let a = sample_host("A", "10.0.0.10");
    let b = sample_host("B", "10.0.0.11");
    store.save_host(&a).unwrap();
    store.save_host(&b).unwrap();
    let ids = vec![a.id.clone(), b.id.clone()];

    store.set_hosts_group(&ids, Some("g1")).unwrap();
    assert_eq!(
        store.get_host(&a.id).unwrap().unwrap().group_id,
        Some("g1".to_string())
    );
    assert_eq!(
        store.get_host(&b.id).unwrap().unwrap().group_id,
        Some("g1".to_string())
    );
    for host in store.list_hosts().unwrap() {
        assert_eq!(host.group_id, Some("g1".to_string()));
    }

    // Moving back out (None) clears the group on every id in the selection.
    store.set_hosts_group(&ids, None).unwrap();
    assert_eq!(store.get_host(&a.id).unwrap().unwrap().group_id, None);
    assert_eq!(store.get_host(&b.id).unwrap().unwrap().group_id, None);
}

#[test]
fn set_hosts_group_into_an_unknown_group_errors_and_touches_nothing() {
    let (_dir, store) = temp_store();
    let a = sample_host("A", "10.0.0.12");
    store.save_host(&a).unwrap();
    let before = store.get_host(&a.id).unwrap().unwrap();

    assert!(
        store
            .set_hosts_group(std::slice::from_ref(&a.id), Some("does-not-exist"))
            .is_err(),
        "a nonexistent group id must surface as an error"
    );
    let after = store.get_host(&a.id).unwrap().unwrap();
    assert_eq!(after.group_id, before.group_id);
}

#[test]
fn add_and_remove_tag_from_hosts_leaves_other_tags_alone() {
    let (_dir, store) = temp_store();
    for t in ["prod", "lab", "shared"] {
        store
            .save_tag(&Tag {
                id: t.into(),
                name: t.into(),
                color: "#000000".into(),
            })
            .unwrap();
    }
    let a = sample_host("A", "10.0.0.20");
    let b = sample_host("B", "10.0.0.21");
    store.save_host(&a).unwrap();
    store.save_host(&b).unwrap();
    // A already carries a tag the bulk add must not clobber.
    store.set_host_tags(&a.id, &["prod".into()]).unwrap();
    let ids = vec![a.id.clone(), b.id.clone()];

    store.add_tag_to_hosts(&ids, "shared").unwrap();
    let got_a = store.get_host(&a.id).unwrap().unwrap();
    let got_b = store.get_host(&b.id).unwrap().unwrap();
    assert_eq!(got_a.tags, vec!["prod".to_string(), "shared".to_string()]);
    assert_eq!(got_b.tags, vec!["shared".to_string()]);

    // Adding a tag a host already has is a no-op, not an error or a duplicate.
    store.add_tag_to_hosts(&ids, "shared").unwrap();
    assert_eq!(
        store.get_host(&a.id).unwrap().unwrap().tags,
        vec!["prod".to_string(), "shared".to_string()]
    );

    // Removing it drops only that tag.
    store.remove_tag_from_hosts(&ids, "shared").unwrap();
    assert_eq!(
        store.get_host(&a.id).unwrap().unwrap().tags,
        vec!["prod".to_string()]
    );
    assert!(store.get_host(&b.id).unwrap().unwrap().tags.is_empty());
}

#[test]
fn bulk_group_and_tag_ops_on_an_empty_selection_are_a_no_op() {
    let (_dir, store) = temp_store();
    store.set_hosts_group(&[], Some("whatever")).unwrap();
    store.add_tag_to_hosts(&[], "whatever").unwrap();
    store.remove_tag_from_hosts(&[], "whatever").unwrap();
    assert!(store.list_hosts().unwrap().is_empty());
}

/// `host_tags` has no foreign keys, so this check is the only thing
/// standing between a deleted tag and a row nothing can ever show.
#[test]
fn add_tag_to_hosts_refuses_a_tag_that_does_not_exist() {
    let (_dir, store) = temp_store();
    let a = sample_host("A", "10.0.0.30");
    store.save_host(&a).unwrap();

    assert!(
        store
            .add_tag_to_hosts(std::slice::from_ref(&a.id), "deleted-in-another-window")
            .is_err(),
        "an unknown tag id must not be written as an orphan row"
    );
    assert!(store.get_host(&a.id).unwrap().unwrap().tags.is_empty());
}

#[test]
fn history_round_trip() {
    let (_dir, store) = temp_store();
    let host = sample_host("Hist", "10.0.0.3");
    store.save_host(&host).unwrap();
    for i in 0..5 {
        let id = store
            .add_history(&HistoryEntry {
                id: 0,
                host_id: host.id.clone(),
                connected_at: 1000 + i,
                duration_s: Some(60 * i),
                security_type: Some("VeNCrypt/X509Plain".into()),
                disconnect_reason: if i == 4 { Some("user".into()) } else { None },
                protocol: "vnc".into(),
            })
            .unwrap();
        assert!(id > 0);
    }
    store
        .add_history(&HistoryEntry {
            id: 0,
            host_id: "other-host".into(),
            connected_at: 2000,
            duration_s: None,
            // The RDP vocabulary for this column, PRDRDP/00 R12: the
            // authentication method, not a display string.
            security_type: Some("nla-ntlm".into()),
            disconnect_reason: None,
            protocol: "rdp".into(),
        })
        .unwrap();

    let all = store.list_history(None, 100).unwrap();
    assert_eq!(all.len(), 6);
    assert_eq!(all[0].connected_at, 2000, "most recent first");

    assert_eq!(all[0].protocol, "rdp");
    assert_eq!(all[0].security_type.as_deref(), Some("nla-ntlm"));

    let for_host = store.list_history(Some(&host.id), 3).unwrap();
    assert_eq!(for_host.len(), 3);
    assert_eq!(for_host[0].connected_at, 1004);
    assert!(for_host.iter().all(|e| e.host_id == host.id));
    assert!(for_host.iter().all(|e| e.protocol == "vnc"));
}

#[test]
fn settings_kv() {
    let (_dir, store) = temp_store();
    assert!(store.get_setting("theme").unwrap().is_none());
    store.set_setting("theme", "dark").unwrap();
    assert_eq!(store.get_setting("theme").unwrap().as_deref(), Some("dark"));
    store.set_setting("theme", "light").unwrap();
    assert_eq!(
        store.get_setting("theme").unwrap().as_deref(),
        Some("light")
    );
}

fn sample_pin(host: &str, port: u16, scheme: &str, spki: &str) -> CertPin {
    CertPin {
        host: host.into(),
        port,
        scheme: scheme.into(),
        sha256_spki: spki.into(),
        subject: format!("CN={host}"),
        first_trusted_at: 111,
        last_seen_at: 111,
        security_type: None,
    }
}

#[test]
fn tofu_pin_cannot_replace_a_trusted_fingerprint() {
    let (_dir, store) = temp_store();
    let pin = sample_pin("host.local", 3389, "rdp-tls", &"ab".repeat(32));
    assert!(store.save_cert_pin_if_absent(&pin).unwrap());
    // The same fingerprint is idempotent and only refreshes the timestamp.
    let mut same = pin.clone();
    same.last_seen_at = 999;
    assert!(!store.save_cert_pin_if_absent(&same).unwrap());
    assert_eq!(
        store
            .get_cert_pin("host.local", 3389, "rdp-tls")
            .unwrap()
            .unwrap()
            .last_seen_at,
        999
    );
    // A different fingerprint under the same scheme is a changed identity.
    let other = sample_pin("host.local", 3389, "rdp-tls", &"cd".repeat(32));
    let err = store
        .save_cert_pin_if_absent(&other)
        .expect_err("a different pin must not be accepted");
    assert!(matches!(err, crate::Error::InvalidData(_)), "{err}");
    assert_eq!(
        store
            .get_cert_pin("host.local", 3389, "rdp-tls")
            .unwrap()
            .unwrap()
            .sha256_spki,
        pin.sha256_spki
    );
    // Another scheme for the same endpoint is independent.
    let other_scheme = sample_pin("host.local", 3389, "tls", &"cd".repeat(32));
    assert!(store.save_cert_pin_if_absent(&other_scheme).unwrap());
}

#[test]
fn cert_pin_round_trip() {
    let (_dir, store) = temp_store();
    assert!(store
        .get_cert_pin("mac.local", 5900, "tls")
        .unwrap()
        .is_none());
    let mut pin = sample_pin("mac.local", 5900, "tls", &"aa".repeat(32));
    pin.security_type = Some("VeNCrypt/X509Vnc".into());
    store.save_cert_pin(&pin).unwrap();
    let got = store
        .get_cert_pin("mac.local", 5900, "tls")
        .unwrap()
        .unwrap();
    assert_eq!(got.sha256_spki, pin.sha256_spki);
    assert_eq!(got.subject, "CN=mac.local");
    assert_eq!(got.port, 5900);
    assert_eq!(got.scheme, "tls");

    // Upsert updates last_seen_at.
    let mut updated = got.clone();
    updated.last_seen_at = 222;
    store.save_cert_pin(&updated).unwrap();
    assert_eq!(
        store
            .get_cert_pin("mac.local", 5900, "tls")
            .unwrap()
            .unwrap()
            .last_seen_at,
        222
    );

    store.delete_cert_pin("mac.local", 5900, "tls").unwrap();
    assert!(store
        .get_cert_pin("mac.local", 5900, "tls")
        .unwrap()
        .is_none());
}

/// A server can offer VeNCrypt *and* RA2 (wayvnc does). The two keys are
/// unrelated, so both pins must live side by side for one endpoint and
/// neither may be returned when the other is asked for, otherwise the
/// path that was not pinned first sees a "changed" fingerprint and hard
/// stops on a server that changed nothing.
#[test]
fn tls_and_ra2_pins_coexist_without_shadowing() {
    let (_dir, store) = temp_store();
    let tls = sample_pin("pi.local", 5900, "tls", &"aa".repeat(32));
    let ra2 = sample_pin("pi.local", 5900, "ra2", &"bb".repeat(32));
    store.save_cert_pin(&tls).unwrap();
    store.save_cert_pin(&ra2).unwrap();

    assert_eq!(
        store
            .get_cert_pin("pi.local", 5900, "tls")
            .unwrap()
            .unwrap()
            .sha256_spki,
        "aa".repeat(32)
    );
    assert_eq!(
        store
            .get_cert_pin("pi.local", 5900, "ra2")
            .unwrap()
            .unwrap()
            .sha256_spki,
        "bb".repeat(32),
        "saving the TLS pin must not have overwritten the RA2 one"
    );

    let all = store.list_cert_pins("pi.local", 5900).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(
        all.iter().map(|p| p.scheme.as_str()).collect::<Vec<_>>(),
        ["ra2", "tls"]
    );
}

/// Trusting a key under one scheme must not silently vouch for the other.
#[test]
fn a_pin_never_satisfies_a_different_scheme() {
    let (_dir, store) = temp_store();
    store
        .save_cert_pin(&sample_pin("pi.local", 5900, "tls", &"aa".repeat(32)))
        .unwrap();

    assert!(
        store
            .get_cert_pin("pi.local", 5900, "ra2")
            .unwrap()
            .is_none(),
        "a TLS pin must not answer an RA2 lookup"
    );
    // An unrecognised scheme string matches nothing rather than aliasing
    // onto a known one.
    assert!(store
        .get_cert_pin("pi.local", 5900, "quantum")
        .unwrap()
        .is_none());
    assert!(store.get_cert_pin("pi.local", 5900, "").unwrap().is_none());
}

/// "Forget saved key" means stop trusting the machine, not one of its
/// keys, so every scheme goes.
#[test]
fn deleting_an_endpoint_clears_every_scheme() {
    let (_dir, store) = temp_store();
    store
        .save_cert_pin(&sample_pin("pi.local", 5900, "tls", &"aa".repeat(32)))
        .unwrap();
    store
        .save_cert_pin(&sample_pin("pi.local", 5900, "ra2", &"bb".repeat(32)))
        .unwrap();
    // A different endpoint must survive.
    store
        .save_cert_pin(&sample_pin("pi.local", 5901, "tls", &"cc".repeat(32)))
        .unwrap();

    assert_eq!(store.delete_cert_pins("pi.local", 5900).unwrap(), 2);
    assert!(store.list_cert_pins("pi.local", 5900).unwrap().is_empty());
    assert_eq!(store.list_cert_pins("pi.local", 5901).unwrap().len(), 1);
}

/// REGRESSION: a host trusted before the scheme column existed must still
/// be trusted afterwards.
///
/// Every v1 row was written by the TLS path, so v2 backfills `'tls'`.
/// Getting this wrong re-prompts for every host the user already trusted,
/// which looks exactly like the false-mismatch bug the column fixes.
#[test]
fn migrating_a_v1_database_preserves_its_pins() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("deskvnc.db");

    // Build a v1 database by hand: the v1 schema, one pin, user_version 1.
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.execute(
            "INSERT INTO cert_pins (host, port, sha256_spki, subject, first_trusted_at,
                                        last_seen_at, security_type)
                 VALUES ('192.168.77.152', 5900, ?1, 'CN=raspberrypi', 7, 9, 'VeNCrypt/X509Plain')",
            params!["d2".repeat(32)],
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 1i64).unwrap();
    }

    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(
        store
            .conn
            .lock()
            .query_row::<i64, _, _>("PRAGMA user_version", [], |r| r.get(0))
            .unwrap() as usize,
        MIGRATIONS.len(),
        "the database must be fully migrated"
    );

    let got = store
        .get_cert_pin("192.168.77.152", 5900, "tls")
        .unwrap()
        .expect("a pin trusted before the migration must survive it");
    assert_eq!(got.sha256_spki, "d2".repeat(32));
    assert_eq!(got.scheme, "tls", "v1 rows were all TLS pins");
    assert_eq!(got.subject, "CN=raspberrypi");
    assert_eq!(got.first_trusted_at, 7, "first-trusted date is not reset");
    assert_eq!(got.last_seen_at, 9);
    assert_eq!(got.security_type.as_deref(), Some("VeNCrypt/X509Plain"));

    // It is a TLS pin only, RA2 on the same endpoint is still first contact.
    assert!(store
        .get_cert_pin("192.168.77.152", 5900, "ra2")
        .unwrap()
        .is_none());

    // And the migrated table is the real one, still writable per scheme.
    store
        .save_cert_pin(&sample_pin("192.168.77.152", 5900, "ra2", &"11".repeat(32)))
        .unwrap();
    assert_eq!(
        store.list_cert_pins("192.168.77.152", 5900).unwrap().len(),
        2
    );
}

/// A database written by v0.10.0 is at `user_version = 2`. Opening it
/// must leave every host row exactly as it was, and say out loud that it
/// is a VNC profile.
///
/// This is the test that stands between migration v3 and somebody losing
/// their saved hosts, so it asserts the whole row rather than the two new
/// columns: an `ALTER TABLE` that SQLite chose to implement as a rebuild
/// would be visible here as a changed `created_at` or a lost port.
#[test]
fn migrating_a_v2_database_gives_every_host_the_vnc_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("deskvnc.db");

    // Build a v2 database by hand: the v1 and v2 schemas, one host row
    // with the column list v1 had, user_version 2.
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.execute_batch(MIGRATIONS[1]).unwrap();
        conn.execute(
            "INSERT INTO hosts (id, friendly_name, address, port, quality_pref,
                                    scaling_mode, keyboard_mode, passthrough, view_only,
                                    ssh_tunnel, cert_pin, has_password, connect_count,
                                    created_at, updated_at)
                 VALUES ('host-uuid-1', 'Studio iMac', 'studio.local', 5902, 'high',
                         'aspect-fit', 'unicode', 1, 0,
                         '{\"enabled\":true,\"host\":\"jump\"}', 'ab12', 1, 7,
                         1000, 1001)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO history (host_id, connected_at, duration_s, security_type,
                                      disconnect_reason)
                 VALUES ('host-uuid-1', 500, 60, 'VeNCrypt/X509Plain', 'user')",
            [],
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 2i64).unwrap();
    }

    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(
        store
            .conn
            .lock()
            .query_row::<i64, _, _>("PRAGMA user_version", [], |r| r.get(0))
            .unwrap() as usize,
        MIGRATIONS.len(),
        "the database must be fully migrated"
    );
    // Bump deliberately when a migration is added, so that adding one
    // is a decision recorded here rather than a silent schema drift.
    assert_eq!(MIGRATIONS.len(), 5);

    let got = store
        .get_host("host-uuid-1")
        .unwrap()
        .expect("a host saved before the migration must survive it");
    assert_eq!(got.friendly_name, "Studio iMac");
    assert_eq!(got.address, "studio.local");
    assert_eq!(got.port, 5902, "the port is not rewritten to 5900");
    assert_eq!(got.quality_pref, "high");
    assert_eq!(got.scaling_mode, "aspect-fit");
    assert_eq!(got.keyboard_mode, "unicode");
    assert!(got.passthrough);
    assert!(got.has_password);
    assert_eq!(got.connect_count, 7);
    assert_eq!(got.created_at, 1000, "the created date is not reset");
    assert_eq!(got.cert_pin.as_deref(), Some("ab12"));
    assert!(got.ssh_tunnel.is_some());

    assert_eq!(got.protocol, "vnc", "every pre-RDP row was a VNC profile");
    assert_eq!(got.protocol_kind(), Some(ProtocolKind::Vnc));
    assert!(
        got.rdp_settings.is_none(),
        "a VNC profile has no RDP settings, and NULL is not '{{}}'"
    );

    // The row is still found by the lookups, and by the VNC one only.
    assert_eq!(
        store
            .find_host_by_address(ProtocolKind::Vnc, "STUDIO.local.", 5902)
            .unwrap()
            .unwrap()
            .id,
        "host-uuid-1"
    );
    assert!(store
        .find_host_by_address(ProtocolKind::Rdp, "studio.local", 5902)
        .unwrap()
        .is_none());

    // And it is still writable through the new column list.
    let mut edited = got.clone();
    edited.friendly_name = "Studio".into();
    store.save_host(&edited).unwrap();
    let again = store.get_host("host-uuid-1").unwrap().unwrap();
    assert_eq!(again.friendly_name, "Studio");
    assert_eq!(again.created_at, 1000);
    assert_eq!(again.protocol, "vnc");

    // The history row backfills the same way.
    let history = store.list_history(Some("host-uuid-1"), 10).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].protocol, "vnc");
    assert_eq!(
        history[0].security_type.as_deref(),
        Some("VeNCrypt/X509Plain")
    );
}

/// CRITICAL invariant: saving a profile must never write any secret to
/// the DB file (or its WAL).
#[test]
fn no_secrets_in_db_file() {
    // Seven sentinels, one per credential field. The RDP domain and
    // username are not secrets in the way a password is, and they are
    // treated as secrets here anyway: a domain name in a SQLite file is an
    // organisational disclosure, and `StoredCredentials` is the one place
    // any of it belongs.
    let sentinels = [
        "sup3r-s3cret-hunter2-passw0rd",
        "vencrypt-user-sentinel",
        "vencrypt-pass-sentinel",
        "ssh-passphrase-sentinel",
        "rdp-user-sentinel",
        "rdp-domain-sentinel",
        "rdp-pass-sentinel",
    ];
    let secret = sentinels[0];
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();

    let mut host = sample_host("Secret Host", "10.9.9.9");
    host.has_password = true;
    // A profile that carries an RDP blob, so the blob's own bytes are in
    // the file the sentinels are searched for. The domain inside it looks
    // plausible and is not one of the sentinels.
    host.protocol = "rdp".into();
    host.rdp_settings = Some(r#"{"v":1,"domain":"CORP.EXAMPLE","nla":"required"}"#.into());
    store.save_host(&host).unwrap();

    // Store a real credential through the encrypted-file fallback in the
    // same data dir, it must not leak into the DB either.
    let creds = crate::CredentialStore::new_with_file_backend(dir.path().to_path_buf());
    creds.set_kdf_params_for_tests(8, 1, 1);
    creds.unlock("master-pw").unwrap();
    creds
        .save(
            &host.id,
            &crate::StoredCredentials {
                vnc_password: Some(sentinels[0].to_string()),
                vencrypt_user: Some(sentinels[1].to_string()),
                vencrypt_pass: Some(sentinels[2].to_string()),
                ssh_passphrase: Some(sentinels[3].to_string()),
                rdp_user: Some(sentinels[4].to_string()),
                rdp_domain: Some(sentinels[5].to_string()),
                rdp_password: Some(sentinels[6].to_string()),
                ssh_user: None,
                ssh_password: None,
            },
        )
        .unwrap();

    store.checkpoint().unwrap();
    let mut blob = Vec::new();
    for name in [
        "deskvnc.db",
        "deskvnc.db-wal",
        "deskvnc.db-shm",
        "credentials.enc",
    ] {
        if let Ok(bytes) = std::fs::read(dir.path().join(name)) {
            blob.extend_from_slice(&bytes);
        }
    }
    assert!(!blob.is_empty());
    for sentinel in sentinels {
        let needle = sentinel.as_bytes();
        let found = blob.windows(needle.len()).any(|w| w == needle);
        assert!(
            !found,
            "{sentinel} must never appear in the DB or credential file"
        );
    }
    // The profile's own RDP blob is in there, which is what proves the
    // search above is looking at the right bytes.
    assert!(blob
        .windows(b"CORP.EXAMPLE".len())
        .any(|w| w == b"CORP.EXAMPLE"));
    let _ = secret;
}

#[test]
fn recent_connections_are_persistent_and_separate_from_saved_hosts() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(Some(directory.path().to_owned())).unwrap();
    let record = |id: &str, address: Option<&str>, protocol| crate::RecentConnection {
        id: id.into(),
        name: "Work device".into(),
        address: address.map(str::to_owned),
        port: 0,
        protocol,
        connected_at: 123,
        custom_name: false,
    };
    // Data written by earlier versions lacks the custom-name marker.
    store.set_setting("library.recent_connections", r#"[{"id":"old","name":"Work device","address":"MACHINE.","port":0,"protocol":"boundary","connectedAt":100}]"#).unwrap();
    store
        .edit_recent_connection("old", Some("Office display"))
        .unwrap();
    for (id, address, protocol) in [
        ("new", Some("machine"), ProtocolKind::Boundary),
        ("manual", Some("machine"), ProtocolKind::Vnc),
        ("invited", None, ProtocolKind::Boundary),
    ] {
        store
            .record_recent_connection(record(id, address, protocol))
            .unwrap();
    }
    assert!(store.list_hosts().unwrap().is_empty());
    drop(store);
    let reopened = Store::open(Some(directory.path().to_owned())).unwrap();
    let raw = reopened
        .get_setting("library.recent_connections")
        .unwrap()
        .unwrap();
    let recent: Vec<crate::RecentConnection> = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        recent
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        ["invited", "manual", "old"]
    );
    assert!(recent[0].address.is_none());
    assert_eq!(recent[2].name, "Office display");
    assert!(recent[2].custom_name);
    assert_eq!(recent[2].connected_at, 123);
    assert!(reopened
        .edit_recent_connection("invited", Some("Unsupported"))
        .is_err());
    assert!(reopened.save_recent_connection("invited").is_err());

    let host = reopened.save_recent_connection("old").unwrap();
    assert_eq!(host.friendly_name, "Office display");
    assert_eq!(host.last_connected, Some(123));
    assert_eq!(reopened.save_recent_connection("old").unwrap().id, host.id);
    reopened.rename_host(&host.id, "Saved office").unwrap();
    let updated = reopened.get_host(&host.id).unwrap().unwrap();
    assert_eq!(updated.friendly_name, "Saved office");
    assert_eq!(updated.last_connected, host.last_connected);
    assert_eq!(updated.connect_count, host.connect_count);

    // A repeat from an already-open menu must not recreate stale history.
    reopened.edit_recent_connection("old", None).unwrap();
    reopened.edit_recent_connection("old", None).unwrap();
    assert!(reopened
        .edit_recent_connection("old", Some("Stale"))
        .is_err());
    assert!(reopened.save_recent_connection("old").is_err());
    assert_eq!(reopened.list_hosts().unwrap().len(), 1);
}
