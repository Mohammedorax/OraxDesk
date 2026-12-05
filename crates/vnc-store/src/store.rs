use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use parking_lot::Mutex;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Row};

use remote_core::ProtocolKind;

use crate::{now_ts, CertPin, Error, Group, HistoryEntry, HostProfile, InboxEntry, Result, Tag};

/// Numbered migrations, applied in order. `PRAGMA user_version` records how
/// many have run; future schema changes append a new entry here.
const MIGRATIONS: &[&str] = &[
    // v1, initial schema (PRD 03 §5) + settings + cert_pins.
    r#"
    CREATE TABLE hosts (
      id            TEXT PRIMARY KEY,        -- uuid; also the keyring account key
      friendly_name TEXT NOT NULL,
      address       TEXT NOT NULL,           -- host or IP
      port          INTEGER NOT NULL DEFAULT 5900,
      group_id      TEXT REFERENCES groups(id),
      os_hint       TEXT,                    -- macos|windows|linux|qemu|unknown
      server_hint   TEXT,                    -- e.g. "TigerVNC 3.8", "macOS Screen Sharing"
      security_pref TEXT,                    -- auto|vencrypt-x509|ra2|apple-dh|vncauth|none
      quality_pref  TEXT DEFAULT 'auto',     -- auto|high|medium|low|bw
      color_depth   INTEGER,                 -- override; null = auto
      scaling_mode  TEXT DEFAULT 'fit',      -- fit|aspect-fit|actual|remote-resize
      keyboard_mode TEXT DEFAULT 'auto',     -- keysym|unicode|scancode
      passthrough   INTEGER DEFAULT 0,
      view_only     INTEGER DEFAULT 0,
      ssh_tunnel    TEXT,                    -- json: {enabled,host,user,port,auth,...}
      wol_mac       TEXT,
      wol_broadcast TEXT,
      network_id    TEXT,
      cert_pin      TEXT,                    -- sha256 SPKI for TOFU
      has_password  INTEGER DEFAULT 0,       -- secret lives in keychain, not here
      thumbnail_at  INTEGER,
      last_connected INTEGER,
      connect_count INTEGER DEFAULT 0,
      created_at    INTEGER, updated_at INTEGER
    );
    CREATE TABLE groups (id TEXT PRIMARY KEY, name TEXT, parent_id TEXT, sort INTEGER);
    CREATE TABLE tags   (id TEXT PRIMARY KEY, name TEXT, color TEXT);
    CREATE TABLE host_tags (host_id TEXT, tag_id TEXT, PRIMARY KEY(host_id, tag_id));
    CREATE TABLE history (id INTEGER PRIMARY KEY, host_id TEXT, connected_at INTEGER,
                          duration_s INTEGER, security_type TEXT, disconnect_reason TEXT);
    CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
    CREATE TABLE cert_pins (host TEXT, port INTEGER, sha256_spki TEXT, subject TEXT,
                            first_trusted_at INTEGER, last_seen_at INTEGER,
                            security_type TEXT, PRIMARY KEY(host, port));
    CREATE INDEX idx_hosts_address ON hosts(address, port);
    CREATE INDEX idx_history_host ON history(host_id, connected_at);
    "#,
    // v2, one endpoint can authenticate with more than one kind of server
    // key, so a pin is keyed by which key it describes.
    //
    // TLS/VeNCrypt pins the X.509 SubjectPublicKeyInfo; RA2 pins the server's
    // raw RSA key. They are unrelated values for the same (host, port), so a
    // single-pin table made a server offering both look like an identity
    // change on whichever path it did not pin first.
    //
    // Every row that exists at this point was written by the TLS path (it was
    // the only writer), so it backfills as 'tls'. Dropping or mislabelling
    // them would silently re-prompt for hosts the user already trusted, which
    // is indistinguishable from the bug this migration fixes.
    r#"
    ALTER TABLE cert_pins RENAME TO cert_pins_v1;
    CREATE TABLE cert_pins (host TEXT NOT NULL, port INTEGER NOT NULL,
                            scheme TEXT NOT NULL DEFAULT 'tls',
                            sha256_spki TEXT, subject TEXT,
                            first_trusted_at INTEGER, last_seen_at INTEGER,
                            security_type TEXT, PRIMARY KEY(host, port, scheme));
    INSERT INTO cert_pins (host, port, scheme, sha256_spki, subject,
                           first_trusted_at, last_seen_at, security_type)
      SELECT host, port, 'tls', sha256_spki, subject,
             first_trusted_at, last_seen_at, security_type
      FROM cert_pins_v1;
    DROP TABLE cert_pins_v1;
    "#,
    // v3, a host profile names the protocol it speaks (PRDRDP/00 D8).
    //
    // Every row that exists at this point was created by a build that spoke
    // only RFB, so 'vnc' is the only value those rows could ever have meant,
    // which makes the backfill a statement of fact rather than a guess. Port
    // 5900 stays whatever it was; nothing about an existing profile changes
    // except that it now says out loud what it always was.
    //
    // rdp_settings holds the RDP-only options as JSON, the same way ssh_tunnel
    // holds the SSH gateway options. It is NULL for a VNC profile and must
    // stay NULL rather than becoming '{}', so "no RDP settings" and "RDP
    // settings that happen to be empty" cannot be confused.
    //
    // SQLite allows ADD COLUMN with NOT NULL only when a non-null default is
    // supplied, which is satisfied here, and allows it inside the transaction
    // `Store::migrate` opens for every migration. So unlike v2 this is three
    // statements and no table rebuild, which is why every existing row keeps
    // its rowid, its created_at and its pins untouched.
    //
    // No new index. The obvious candidate, hosts(protocol, address, port),
    // would be dead weight: the only address lookup normalizes the address
    // inside the query and therefore cannot use an index on `address` at all
    // (see `find_host_by_address`). If profile counts ever grow enough to
    // matter, the fix is a stored generated column holding the normalized
    // address, which repays both lookups at once, and it is a separate change
    // with its own migration.
    //
    // history.protocol has no writer yet and neither does the table, but the
    // column is added now: adding it later means a second migration for the
    // same feature, and a history row that does not say which protocol it
    // recorded is ambiguous the moment RDP ships. The alternative considered
    // was namespacing the security_type strings instead ("rdp/tls+credssp"),
    // rejected because it invites the UI to parse meaning out of a display
    // string.
    r#"
    ALTER TABLE hosts ADD COLUMN protocol TEXT NOT NULL DEFAULT 'vnc';
    ALTER TABLE hosts ADD COLUMN rdp_settings TEXT;
    ALTER TABLE history ADD COLUMN protocol TEXT NOT NULL DEFAULT 'vnc';
    "#,
    // SSH joins VNC and RDP as a protocol a profile can speak, and like RDP it
    // needs a settings blob of its own: which multiplexer to attach to, the
    // session name, a startup command, the terminal's appearance.
    //
    // Nullable with no default, exactly like `rdp_settings`, because NULL and
    // `"{}"` must stay different: "not an SSH profile" is not "an SSH profile
    // with nothing set". A `DEFAULT '{}'` would erase that on every existing
    // row.
    //
    // The `protocol` column itself needs nothing: it is free text and the
    // store deliberately never validates it, so `'ssh'` already stores and
    // reads back. That is the same property that keeps a row written by a
    // newer build listable and deletable rather than stranded.
    r#"
    ALTER TABLE hosts ADD COLUMN ssh_settings TEXT;
    "#,
    // The support inbox: the numbers people send, and what the registry last
    // said about each of them. It is a local list, not a queue: nothing here
    // is sent to the Worker, and the note column never leaves this machine.
    r#"
    CREATE TABLE support_inbox (
      id              TEXT PRIMARY KEY,
      number          TEXT NOT NULL,           -- nine digits, as sent
      note            TEXT,                    -- local only
      device_id       TEXT,                    -- what the registry resolved it to
      state           TEXT NOT NULL DEFAULT 'unknown',
      detail          TEXT,
      last_checked_at INTEGER,
      created_at      INTEGER NOT NULL
    );
    CREATE INDEX inbox_number ON support_inbox(number);
    "#,
];

/// The canonical form of a host address, for deciding whether two spellings
/// mean the same machine.
///
/// Host names are case-insensitive and mDNS hands out fully-qualified names
/// with a trailing dot; neither should split one machine into two. This lives
/// here rather than in the shell because the same rule has to hold for the
/// stored `hosts.address` column (see [`Store::find_host_by_address`]) and for
/// the shell's live-session identity, and two copies of it would drift.
///
/// ASCII-only lowercasing, deliberately: it is what SQLite's `lower()` does,
/// so the Rust and SQL sides of the comparison stay identical.
pub fn normalize_address(address: &str) -> String {
    address.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// Set a damaged database file aside (never delete it) so a fresh one can
/// take its place. The `-wal`/`-shm` sidecars move with it: a torn WAL is
/// the usual source of the damage and would poison the fresh open.
fn park_damaged(db_path: &Path) -> Result<PathBuf> {
    let backup = db_path.with_extension(format!("db.bad-{}-{}", now_ts(), uuid::Uuid::new_v4()));
    let with_suffix = |path: &Path, suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    let mut moved = Vec::new();
    // Move the main file last so a failed sidecar move cannot leave the
    // original path ready to be opened as an empty database.
    for suffix in ["-wal", "-shm", ""] {
        let source = with_suffix(db_path, suffix);
        let target = with_suffix(&backup, suffix);
        match std::fs::rename(&source, &target) {
            Ok(()) => moved.push((source, target)),
            Err(e) if !suffix.is_empty() && e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                for (source, target) in moved.into_iter().rev() {
                    if let Err(rollback) = std::fs::rename(&target, &source) {
                        tracing::error!(backup = %target.display(), %rollback, "could not restore database sidecar");
                    }
                }
                return Err(e.into());
            }
        }
    }
    Ok(backup)
}

/// SQLite-backed persistence. `Send + Sync`: the connection is wrapped in a
/// `parking_lot::Mutex`, so the Tauri shell can hold one `Store` in managed
/// state and call it from multiple tasks.
pub struct Store {
    dir: PathBuf,
    conn: Mutex<Connection>,
    /// `Some` when [`Store::open`] had to park an unusable file and start
    /// fresh; the shell reads it to tell the user where the old library went.
    recovery: Option<PathBuf>,
    failed_migration: Option<usize>,
}

impl Store {
    /// Opens (and migrates) the database.
    ///
    /// `data_dir` overrides the location (used by tests); `None` resolves the
    /// platform app-data directory via `directories`.
    ///
    /// When SQLite confirms corruption, the damaged file is parked and a
    /// fresh database takes its place. A failed schema upgrade can reopen
    /// a readable library on a read-only connection.
    pub fn open(data_dir: Option<PathBuf>) -> Result<Self> {
        let dir = match data_dir {
            Some(d) => d,
            None => directories::ProjectDirs::from("com", "deskvncviewer", "DeskVNCViewer")
                .ok_or(Error::NoDataDir)?
                .data_dir()
                .to_path_buf(),
        };
        std::fs::create_dir_all(&dir)?;
        std::fs::create_dir_all(dir.join("thumbnails"))?;
        let db_path = dir.join("deskvnc.db");

        let mut recovery = None;
        let conn = match Self::open_and_migrate(&db_path) {
            Ok(conn) => conn,
            // Busy, permission, I/O, and migration errors can be temporary or
            // environmental. Moving the library on those errors would make a
            // healthy library appear empty. Only confirmed corruption permits
            // automatic recovery.
            Err(
                first @ Error::Db(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error {
                        code:
                            rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase,
                        ..
                    },
                    _,
                )),
            ) => {
                let backup = match park_damaged(&db_path) {
                    Ok(backup) => backup,
                    Err(park) => {
                        // Could not park it (permissions, missing file after
                        // a failed create): report the original failure, not
                        // the parking one.
                        tracing::error!(
                            error = %first,
                            %park,
                            "the library database is unusable and could not be set aside"
                        );
                        return Err(first);
                    }
                };
                tracing::warn!(
                    error = %first,
                    backup = %backup.display(),
                    "the library database was unusable; parked it and started a fresh one"
                );
                recovery = Some(backup);
                Self::open_and_migrate(&db_path)?
            }
            Err(error @ Error::Migration { version, .. }) => {
                let Ok(conn) =
                    Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                else {
                    return Err(error);
                };
                conn.busy_timeout(Duration::from_millis(5000))?;
                let store = Self {
                    dir,
                    conn: Mutex::new(conn),
                    recovery: None,
                    failed_migration: Some(version),
                };
                if store.list_hosts().is_err() {
                    return Err(error);
                }
                tracing::warn!(%error, "opened the library read-only after migration failed");
                return Ok(store);
            }
            Err(error) => return Err(error),
        };
        Ok(Self {
            dir,
            conn: Mutex::new(conn),
            recovery,
            failed_migration: None,
        })
    }

    fn open_and_migrate(path: &Path) -> Result<Connection> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        // journal_mode returns a row; query it instead of pragma_update.
        let _mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Self::migrate(&mut conn)?;
        Ok(conn)
    }

    /// Where the previous, unusable database was parked, if [`Store::open`]
    /// had to replace it. `None` for a normal open. The file is never
    /// deleted: a user whose library matters can still recover from it.
    pub fn recovery_backup(&self) -> Option<&Path> {
        self.recovery.as_deref()
    }

    pub fn failed_migration(&self) -> Option<usize> {
        self.failed_migration
    }

    pub fn ensure_writable(&self) -> Result<()> {
        if self.failed_migration.is_some() {
            return Err(Error::ReadOnlyLibrary);
        }
        Ok(())
    }

    fn migrate(conn: &mut Connection) -> Result<()> {
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let version = version.max(0) as usize;
        for (idx, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            let result = (|| -> rusqlite::Result<()> {
                let tx = conn.transaction()?;
                tx.execute_batch(sql)?;
                tx.pragma_update(None, "user_version", (idx + 1) as i64)?;
                tx.commit()
            })();
            if let Err(source) = result {
                use rusqlite::ErrorCode::*;
                return match source.sqlite_error_code() {
                    Some(DatabaseCorrupt | NotADatabase | DatabaseBusy | DatabaseLocked) => {
                        Err(source.into())
                    }
                    _ => Err(Error::Migration {
                        version: idx + 1,
                        source,
                    }),
                };
            }
            tracing::info!(version = idx + 1, "applied schema migration");
        }
        Ok(())
    }

    /// The resolved data directory (DB, thumbnails, credential file live here).
    pub fn data_dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn conn_lock(&self) -> parking_lot::MutexGuard<'_, Connection> {
        self.conn.lock()
    }

    // ---- hosts ---------------------------------------------------------

    pub fn list_hosts(&self) -> Result<Vec<HostProfile>> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT * FROM hosts ORDER BY friendly_name COLLATE NOCASE, address")?;
        let mut hosts = stmt
            .query_map([], host_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        // Join tag ids in one pass.
        let mut tag_map: HashMap<String, Vec<String>> = HashMap::new();
        let mut stmt = conn.prepare("SELECT host_id, tag_id FROM host_tags ORDER BY tag_id")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (host_id, tag_id) = row?;
            tag_map.entry(host_id).or_default().push(tag_id);
        }
        for host in &mut hosts {
            if let Some(tags) = tag_map.remove(&host.id) {
                host.tags = tags;
            }
        }
        Ok(hosts)
    }

    pub fn get_host(&self, id: &str) -> Result<Option<HostProfile>> {
        let conn = self.conn.lock();
        Self::read_host(&conn, id)
    }

    fn read_host(conn: &Connection, id: &str) -> Result<Option<HostProfile>> {
        let host = conn
            .query_row("SELECT * FROM hosts WHERE id = ?1", [id], host_from_row)
            .optional()?;
        match host {
            Some(mut h) => {
                h.tags = host_tag_ids(conn, id)?;
                Ok(Some(h))
            }
            None => Ok(None),
        }
    }

    /// Upserts the profile (including its tag assignments). `created_at` is
    /// preserved on update; `updated_at` is set to now.
    ///
    /// The three columns that record HISTORY rather than configuration, and
    /// the one that records a fact about the keychain, are deliberately NOT
    /// taken from the incoming profile on update:
    ///
    ///   * `last_connected`, `connect_count` and `thumbnail_at` are written
    ///     by [`Store::touch_connected`] and the thumbnail capture, at moments
    ///     the profile editor cannot see. The editor sends a whole profile
    ///     back, and that snapshot may be minutes old: renaming a host used to
    ///     reset a counter of seven to whatever the window last read, or to
    ///     zero if the list had not arrived yet.
    ///   * `has_password` is a fact about the credential store, and only
    ///     [`Store::set_has_password`] may change it. A profile write must not
    ///     resurrect a flag after `delete_password` cleared it, nor clear one
    ///     when the credential is still there.
    ///
    /// On INSERT (a new host, a duplicate, an undo after a delete) the
    /// incoming values are written as they are: there is no older row to
    /// disagree with, and restoring a deleted host should restore its history.
    pub fn save_host(&self, profile: &HostProfile) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        Self::write_host(&tx, profile)?;
        tx.commit()?;
        Ok(())
    }

    fn write_host(tx: &rusqlite::Transaction<'_>, profile: &HostProfile) -> Result<()> {
        // The tag set is written as part of the same transaction as the
        // profile, so a tag that does not exist must be refused before
        // anything is written. See [`Store::set_host_tags`] for why.
        check_tags_exist(tx, &profile.tags)?;
        let now = now_ts();
        tx.execute(
            "INSERT INTO hosts (
                id, friendly_name, address, port, group_id, os_hint, server_hint,
                security_pref, quality_pref, color_depth, scaling_mode, keyboard_mode,
                passthrough, view_only, ssh_tunnel, wol_mac, wol_broadcast, network_id,
                cert_pin, has_password, thumbnail_at, last_connected, connect_count,
                created_at, updated_at, protocol, rdp_settings, ssh_settings
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,
                       ?19,?20,?21,?22,?23,?24,?25,?26,?27,?28)
             ON CONFLICT(id) DO UPDATE SET
                friendly_name=excluded.friendly_name, address=excluded.address,
                port=excluded.port, group_id=excluded.group_id, os_hint=excluded.os_hint,
                server_hint=excluded.server_hint, security_pref=excluded.security_pref,
                quality_pref=excluded.quality_pref, color_depth=excluded.color_depth,
                scaling_mode=excluded.scaling_mode, keyboard_mode=excluded.keyboard_mode,
                passthrough=excluded.passthrough, view_only=excluded.view_only,
                ssh_tunnel=excluded.ssh_tunnel, wol_mac=excluded.wol_mac,
                wol_broadcast=excluded.wol_broadcast, network_id=excluded.network_id,
                cert_pin=excluded.cert_pin,
                updated_at=excluded.updated_at,
                protocol=excluded.protocol, rdp_settings=excluded.rdp_settings,
                ssh_settings=excluded.ssh_settings",
            params![
                profile.id,
                profile.friendly_name,
                profile.address,
                profile.port,
                profile.group_id,
                profile.os_hint,
                profile.server_hint,
                profile.security_pref,
                profile.quality_pref,
                profile.color_depth,
                profile.scaling_mode,
                profile.keyboard_mode,
                profile.passthrough as i64,
                profile.view_only as i64,
                profile.ssh_tunnel,
                profile.wol_mac,
                profile.wol_broadcast,
                profile.network_id,
                profile.cert_pin,
                profile.has_password as i64,
                profile.thumbnail_at,
                profile.last_connected,
                profile.connect_count,
                if profile.created_at > 0 {
                    profile.created_at
                } else {
                    now
                },
                now,
                profile.protocol,
                profile.rdp_settings,
                profile.ssh_settings,
            ],
        )?;
        tx.execute("DELETE FROM host_tags WHERE host_id = ?1", [&profile.id])?;
        for tag_id in &profile.tags {
            tx.execute(
                "INSERT OR IGNORE INTO host_tags (host_id, tag_id) VALUES (?1, ?2)",
                params![profile.id, tag_id],
            )?;
        }
        Ok(())
    }

    pub fn rename_host(&self, id: &str, name: &str) -> Result<()> {
        self.ensure_writable()?;
        let changed = self.conn.lock().execute(
            "UPDATE hosts SET friendly_name = ?1, updated_at = ?2 WHERE id = ?3",
            params![name, now_ts(), id],
        )?;
        if changed == 0 {
            return Err(Error::InvalidData(
                "the saved computer is no longer available".into(),
            ));
        }
        Ok(())
    }

    /// Deletes the profile, its tag assignments and history rows, its
    /// thumbnail file, and (best-effort) its keychain secret.
    pub fn delete_host(&self, id: &str) -> Result<()> {
        {
            let mut conn = self.conn.lock();
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM host_tags WHERE host_id = ?1", [id])?;
            tx.execute("DELETE FROM history WHERE host_id = ?1", [id])?;
            tx.execute("DELETE FROM hosts WHERE id = ?1", [id])?;
            tx.commit()?;
        }
        self.delete_thumbnail(id)?;
        // Best-effort keychain cleanup. The encrypted-file fallback (if in
        // use) is cleaned by CredentialStore::delete, which the app layer
        // calls alongside this.
        if let Err(e) = crate::creds::keychain_delete(id) {
            tracing::debug!(host_id = id, error = %e, "keychain cleanup failed");
        }
        Ok(())
    }

    /// The saved host for an endpoint, matched on the *normalized* address
    /// (see [`normalize_address`]).
    ///
    /// An exact string compare would treat `Studio.local`, `studio.local` and
    /// the fully-qualified `studio.local.` mDNS hands out as three different
    /// machines, which is precisely how quick connect would end up minting a
    /// duplicate host record for a machine the user already has. The session
    /// layer already calls those one machine, so this has to agree.
    ///
    /// Normalizing inside the query costs the `idx_hosts_address` index, which
    /// is a fair trade: a personal library is tens of rows, and a duplicate
    /// tile is visible to the user in a way a table scan never will be. The
    /// oldest match wins so repeat lookups are stable.
    ///
    /// The protocol is part of the match and is never inferred from the port.
    /// Two profiles for one address and port under different protocols are
    /// allowed to exist, and this is what makes them addressable separately:
    /// one TCP port carries one service, so in practice only one of them ever
    /// works, and refusing to store the pair would mean a user who mistyped a
    /// port once cannot fix it by adding the right profile. The library is a
    /// list of what the user asked for, not a model of the network
    /// (PRDRDP/08 §2.6).
    pub fn find_host_by_address(
        &self,
        protocol: ProtocolKind,
        address: &str,
        port: u16,
    ) -> Result<Option<HostProfile>> {
        let id: Option<String> = {
            let conn = self.conn.lock();
            conn.query_row(
                "SELECT id FROM hosts
                  WHERE lower(rtrim(trim(address), '.')) = ?1 AND port = ?2
                    AND protocol = ?3
                  ORDER BY created_at, id LIMIT 1",
                params![normalize_address(address), port, protocol.as_str()],
                |r| r.get(0),
            )
            .optional()?
        };
        match id {
            Some(id) => self.get_host(&id),
            None => Ok(None),
        }
    }

    /// The host profile for a bare endpoint, creating one if there is none.
    ///
    /// Quick connect has no profile, and credentials are keyed by host id, so
    /// "remember this password" on an ad-hoc session has nowhere to put the
    /// secret. Adopting the endpoint as a host is what makes that tick mean
    /// what it says. Callers must only reach here when the user actually asked
    /// to save something: a plain quick connect stays ad-hoc and leaves no
    /// trace in the library.
    ///
    /// The address doubles as the name, it is the only thing known about the
    /// machine at this point, and the user can rename it afterwards.
    ///
    /// The protocol comes from the caller and is never inferred. Without it
    /// this is a real bug rather than a theoretical one: the profile is built
    /// from [`HostProfile::default`], whose protocol is `"vnc"`, so quick
    /// connecting `rdp://10.0.0.5` and saving the password would mint a VNC
    /// profile pointing at port 3389, which fails on every later connect from
    /// the tile (PRDRDP/08 §2.6).
    pub fn adopt_endpoint_for(
        &self,
        protocol: ProtocolKind,
        address: &str,
        port: u16,
    ) -> Result<HostProfile> {
        if let Some(existing) = self.find_host_by_address(protocol, address, port)? {
            return Ok(existing);
        }
        let profile = HostProfile {
            friendly_name: address.trim().to_string(),
            address: address.trim().to_string(),
            port,
            protocol: protocol.as_str().to_string(),
            ..Default::default()
        };
        self.save_host(&profile)?;
        Ok(profile)
    }

    /// [`Store::adopt_endpoint_for`] under [`ProtocolKind::Vnc`].
    ///
    /// The two argument spelling `src-tauri/src/commands/session.rs:247` still
    /// calls. It stays until the shell lane passes the session's protocol,
    /// because a VNC-only build could not have meant anything else, and it is
    /// deleted in the same commit that changes that call site.
    pub fn adopt_endpoint(&self, address: &str, port: u16) -> Result<HostProfile> {
        self.adopt_endpoint_for(ProtocolKind::Vnc, address, port)
    }

    /// Records a successful connection: bumps `last_connected` and
    /// `connect_count`.
    pub fn touch_connected(&self, id: &str) -> Result<()> {
        let now = now_ts();
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE hosts SET last_connected = ?1, connect_count = connect_count + 1,
                              updated_at = ?1
             WHERE id = ?2",
            params![now, id],
        )?;
        Ok(())
    }

    /// Set the library row's `has_password`, the flag the editor and the key
    /// icon read.
    ///
    /// The ONLY writer of that column. [`Store::save_host`] deliberately
    /// leaves it alone on update, because a profile write carries a snapshot
    /// that can be older than the keychain: renaming a host used to clear the
    /// key icon for a password that was still stored, and undoing a delete
    /// used to bring the icon back for one that was not.
    pub fn set_has_password(&self, id: &str, saved: bool) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE hosts SET has_password = ?1, updated_at = ?2 WHERE id = ?3",
            params![saved as i64, now_ts(), id],
        )?;
        Ok(())
    }

    // ---- groups / tags -------------------------------------------------

    pub fn list_groups(&self) -> Result<Vec<Group>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, name, parent_id, sort FROM groups ORDER BY sort, name COLLATE NOCASE",
        )?;
        let groups = stmt
            .query_map([], |r| {
                Ok(Group {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    parent_id: r.get(2)?,
                    sort: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(groups)
    }

    pub fn save_group(&self, g: &Group) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO groups (id, name, parent_id, sort) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET
                name=excluded.name, parent_id=excluded.parent_id, sort=excluded.sort",
            params![g.id, g.name, g.parent_id, g.sort],
        )?;
        Ok(())
    }

    /// Deletes a group. Hosts in it become ungrouped; child groups are
    /// re-rooted (their `parent_id` is cleared).
    pub fn delete_group(&self, id: &str) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("UPDATE hosts SET group_id = NULL WHERE group_id = ?1", [id])?;
        tx.execute(
            "UPDATE groups SET parent_id = NULL WHERE parent_id = ?1",
            [id],
        )?;
        tx.execute("DELETE FROM groups WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_tags(&self) -> Result<Vec<Tag>> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT id, name, color FROM tags ORDER BY name COLLATE NOCASE")?;
        let tags = stmt
            .query_map([], |r| {
                Ok(Tag {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    color: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(tags)
    }

    pub fn save_tag(&self, t: &Tag) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO tags (id, name, color) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name, color=excluded.color",
            params![t.id, t.name, t.color],
        )?;
        Ok(())
    }

    pub fn delete_tag(&self, id: &str) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM host_tags WHERE tag_id = ?1", [id])?;
        tx.execute("DELETE FROM tags WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// Replaces the host's tag set.
    ///
    /// `host_tags` predates foreign keys and has none, so nothing in the
    /// schema stops a row naming a tag that no longer exists. Such a row is
    /// invisible in the interface (the tag it names cannot be looked up) yet
    /// it silently filters the host out of a tag search, so a tag that is not
    /// there is refused here rather than written. See
    /// [`Store::add_tag_to_hosts`] for the same rule on the other path.
    pub fn set_host_tags(&self, host_id: &str, tag_ids: &[String]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        check_tags_exist(&tx, tag_ids)?;
        tx.execute("DELETE FROM host_tags WHERE host_id = ?1", [host_id])?;
        for tag_id in tag_ids {
            tx.execute(
                "INSERT OR IGNORE INTO host_tags (host_id, tag_id) VALUES (?1, ?2)",
                params![host_id, tag_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Moves every host in `host_ids` into `group_id` in one transaction, or
    /// out of every group when `group_id` is `None`.
    ///
    /// A drag onto a group tile drops a whole selection at once, and a
    /// failure partway through must not leave half the selection moved, so
    /// this runs as one transaction rather than one `save_host` per host.
    ///
    /// `hosts.group_id` references `groups(id)` with foreign keys on, so a
    /// `group_id` that does not exist fails the update and rolls back,
    /// instead of silently leaving hosts pointed at nothing.
    pub fn set_hosts_group(&self, host_ids: &[String], group_id: Option<&str>) -> Result<()> {
        if host_ids.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let now = now_ts();
        for host_id in host_ids {
            tx.execute(
                "UPDATE hosts SET group_id = ?1, updated_at = ?2 WHERE id = ?3",
                params![group_id, now, host_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Adds one tag to every host in `host_ids`, in one transaction.
    ///
    /// This is per-tag, not a whole-set replace like [`Store::set_host_tags`].
    /// A multi-select drag drops one tag onto hosts that likely already carry
    /// different tags of their own, and replacing each host's whole set would
    /// clobber whatever the other hosts in the selection already had.
    /// Re-adding a tag a host already has is a no-op, not an error.
    pub fn add_tag_to_hosts(&self, host_ids: &[String], tag_id: &str) -> Result<()> {
        if host_ids.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        // `host_tags` predates foreign keys and has none, so nothing in the
        // schema stops a row naming a tag that no longer exists. That row is
        // invisible in the interface (the tag it names cannot be looked up)
        // yet it silently filters the host out of a tag search, so refuse it
        // here rather than write it.
        let known: i64 =
            tx.query_row("SELECT count(*) FROM tags WHERE id = ?1", [tag_id], |r| {
                r.get(0)
            })?;
        if known == 0 {
            return Err(crate::Error::InvalidData(format!("no such tag: {tag_id}")));
        }
        let now = now_ts();
        for host_id in host_ids {
            tx.execute(
                "INSERT OR IGNORE INTO host_tags (host_id, tag_id) VALUES (?1, ?2)",
                params![host_id, tag_id],
            )?;
            tx.execute(
                "UPDATE hosts SET updated_at = ?1 WHERE id = ?2",
                params![now, host_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Removes one tag from every host in `host_ids`, in one transaction.
    ///
    /// See [`Store::add_tag_to_hosts`] for why this is per-tag rather than a
    /// whole-set replace: it must leave every other tag on each host alone.
    pub fn remove_tag_from_hosts(&self, host_ids: &[String], tag_id: &str) -> Result<()> {
        if host_ids.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let now = now_ts();
        for host_id in host_ids {
            tx.execute(
                "DELETE FROM host_tags WHERE host_id = ?1 AND tag_id = ?2",
                params![host_id, tag_id],
            )?;
            tx.execute(
                "UPDATE hosts SET updated_at = ?1 WHERE id = ?2",
                params![now, host_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    // ---- history -------------------------------------------------------

    /// Inserts a history record; the entry's `id` is ignored and the newly
    /// assigned row id is returned.
    pub fn add_history(&self, e: &HistoryEntry) -> Result<i64> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO history (host_id, connected_at, duration_s, security_type,
                                  disconnect_reason, protocol)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                e.host_id,
                e.connected_at,
                e.duration_s,
                e.security_type,
                e.disconnect_reason,
                e.protocol
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Most recent first; optionally filtered to one host.
    pub fn list_history(&self, host_id: Option<&str>, limit: u32) -> Result<Vec<HistoryEntry>> {
        let conn = self.conn.lock();
        let map = |r: &Row<'_>| -> rusqlite::Result<HistoryEntry> {
            Ok(HistoryEntry {
                id: r.get(0)?,
                host_id: r.get(1)?,
                connected_at: r.get(2)?,
                duration_s: r.get(3)?,
                security_type: r.get(4)?,
                disconnect_reason: r.get(5)?,
                // Defensive `Option` on a NOT NULL column, matching
                // `host_from_row`: it keeps the mapper total if a future
                // migration ever rebuilds the table.
                protocol: r
                    .get::<_, Option<String>>(6)?
                    .unwrap_or_else(|| ProtocolKind::Vnc.as_str().to_string()),
            })
        };
        let entries = match host_id {
            Some(hid) => {
                let mut stmt = conn.prepare(
                    "SELECT id, host_id, connected_at, duration_s, security_type,
                            disconnect_reason, protocol
                     FROM history WHERE host_id = ?1
                     ORDER BY connected_at DESC, id DESC LIMIT ?2",
                )?;
                let entries = stmt
                    .query_map(params![hid, limit], map)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                entries
            }
            None => {
                let mut stmt = conn.prepare(
                    "SELECT id, host_id, connected_at, duration_s, security_type,
                            disconnect_reason, protocol
                     FROM history ORDER BY connected_at DESC, id DESC LIMIT ?1",
                )?;
                let entries = stmt
                    .query_map(params![limit], map)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                entries
            }
        };
        Ok(entries)
    }

    /// Keep the ad-hoc connection list separate from saved hosts and credentials.
    pub fn record_recent_connection(&self, mut entry: crate::RecentConnection) -> Result<()> {
        self.update_recent_connections(|entries| {
            let address = entry.address.as_deref().map(normalize_address);
            let matches_entry = |other: &crate::RecentConnection| {
                other.id == entry.id
                    || (address.is_some()
                        && (
                            other.protocol,
                            other.address.as_deref().map(normalize_address).as_deref(),
                            other.port,
                        ) == (entry.protocol, address.as_deref(), entry.port))
            };
            let existing = entries
                .iter()
                .position(matches_entry)
                .map(|index| entries.remove(index));
            entries.retain(|other| !matches_entry(other));
            if let Some(previous) = existing {
                // Keep actions opened in another window attached to the same
                // entry, and preserve names the user chose explicitly.
                entry.id = previous.id;
                if previous.custom_name {
                    entry.name = previous.name;
                    entry.custom_name = true;
                }
            }
            entries.insert(0, entry);
            entries.truncate(50);
            Ok(())
        })
    }

    pub fn edit_recent_connection(&self, id: &str, name: Option<&str>) -> Result<()> {
        self.update_recent_connections(|entries| {
            let index = entries.iter().position(|entry| entry.id == id);
            if let Some(name) = name {
                let entry = index
                    .and_then(|index| entries.get_mut(index))
                    .ok_or_else(|| {
                        crate::Error::InvalidData(
                            "the recent connection is no longer available".into(),
                        )
                    })?;
                if entry.address.is_none() {
                    return Err(crate::Error::InvalidData(
                        "one-time invitations cannot be renamed".into(),
                    ));
                }
                entry.name = name.to_owned();
                entry.custom_name = true;
            } else if let Some(index) = index {
                entries.remove(index);
            }
            Ok(())
        })
    }

    pub fn save_recent_connection(&self, id: &str) -> Result<HostProfile> {
        self.ensure_writable()?;
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let entry = Self::read_recent_connections(&tx)?
            .into_iter()
            .find(|entry| entry.id == id)
            .ok_or_else(|| {
                Error::InvalidData("the recent connection is no longer available".into())
            })?;
        let address = entry
            .address
            .ok_or_else(|| Error::InvalidData("one-time invitations cannot be saved".into()))?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM hosts WHERE lower(rtrim(trim(address), '.')) = ?1
             AND port = ?2 AND protocol = ?3 ORDER BY created_at, id LIMIT 1",
                params![
                    normalize_address(&address),
                    entry.port,
                    entry.protocol.as_str()
                ],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(existing) = existing {
            tx.execute(
                "UPDATE hosts SET last_connected = ?1, connect_count = max(connect_count, 1)
                 WHERE id = ?2 AND last_connected IS NULL",
                params![entry.connected_at, existing],
            )?;
            let profile = Self::read_host(&tx, &existing)?.ok_or_else(|| {
                Error::InvalidData("the saved computer is no longer available".into())
            })?;
            tx.commit()?;
            return Ok(profile);
        }
        let profile = HostProfile {
            friendly_name: if entry.name.trim().is_empty() {
                address.clone()
            } else {
                entry.name
            },
            address,
            port: entry.port,
            protocol: entry.protocol.as_str().to_owned(),
            last_connected: Some(entry.connected_at),
            connect_count: 1,
            ..HostProfile::default()
        };
        Self::write_host(&tx, &profile)?;
        tx.commit()?;
        Ok(profile)
    }

    const RECENT_CONNECTIONS_KEY: &str = "library.recent_connections";

    fn read_recent_connections(conn: &Connection) -> Result<Vec<crate::RecentConnection>> {
        let saved: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [Self::RECENT_CONNECTIONS_KEY],
                |row| row.get(0),
            )
            .optional()?;
        Ok(saved
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default())
    }

    fn update_recent_connections(
        &self,
        edit: impl FnOnce(&mut Vec<crate::RecentConnection>) -> Result<()>,
    ) -> Result<()> {
        self.ensure_writable()?;
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut entries = Self::read_recent_connections(&tx)?;
        edit(&mut entries)?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![
                Self::RECENT_CONNECTIONS_KEY,
                serde_json::to_string(&entries)?
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    // ---- settings (simple KV) ------------------------------------------

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // ---- certificate pins (TOFU) ---------------------------------------

    /// The pin for one endpoint *and one key scheme* (`"tls"`, `"ra2"`).
    ///
    /// The scheme is part of the key: a TLS certificate and an RA2 RSA key for
    /// the same `(host, port)` are unrelated values, and matching one against
    /// the other would raise a false "identity changed" alarm. An unrecognised
    /// scheme string simply matches nothing.
    pub fn get_cert_pin(&self, host: &str, port: u16, scheme: &str) -> Result<Option<CertPin>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row(
                "SELECT host, port, scheme, sha256_spki, subject, first_trusted_at,
                        last_seen_at, security_type
                 FROM cert_pins WHERE host = ?1 AND port = ?2 AND scheme = ?3",
                params![host, port, scheme],
                cert_pin_from_row,
            )
            .optional()?)
    }

    /// Every pin stored for an endpoint, whatever the scheme.
    ///
    /// Connecting reads all of them: which security type will be negotiated is
    /// not known until the handshake, so every pin that could apply has to be
    /// in hand before it starts.
    pub fn list_cert_pins(&self, host: &str, port: u16) -> Result<Vec<CertPin>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT host, port, scheme, sha256_spki, subject, first_trusted_at,
                    last_seen_at, security_type
             FROM cert_pins WHERE host = ?1 AND port = ?2 ORDER BY scheme",
        )?;
        let pins = stmt
            .query_map(params![host, port], cert_pin_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(pins)
    }

    pub fn save_cert_pin(&self, pin: &CertPin) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO cert_pins (host, port, scheme, sha256_spki, subject,
                                    first_trusted_at, last_seen_at, security_type)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(host, port, scheme) DO UPDATE SET
                sha256_spki=excluded.sha256_spki, subject=excluded.subject,
                first_trusted_at=excluded.first_trusted_at,
                last_seen_at=excluded.last_seen_at, security_type=excluded.security_type",
            params![
                pin.host,
                pin.port,
                pin.scheme,
                pin.sha256_spki,
                pin.subject,
                pin.first_trusted_at,
                pin.last_seen_at,
                pin.security_type,
            ],
        )?;
        Ok(())
    }

    /// Trust a pin only when this endpoint has no different pin under the same
    /// scheme. Returns `true` when a new row was written, `false` when the same
    /// fingerprint was already trusted (its `last_seen_at` is refreshed).
    ///
    /// `save_cert_pin` is deliberately an upsert for callers that legitimately
    /// refresh a pin. The TOFU prompt is not one of them: replacing a trusted
    /// fingerprint because a webview echoed a different value would defeat the
    /// "changed identity is a hard stop" rule. Refusing here is defence in
    /// depth; the connection layer already stops before prompting on a change.
    pub fn save_cert_pin_if_absent(&self, pin: &CertPin) -> Result<bool> {
        let conn = self.conn.lock();
        let existing: Option<String> = conn
            .query_row(
                "SELECT sha256_spki FROM cert_pins
                 WHERE host = ?1 AND port = ?2 AND scheme = ?3",
                params![pin.host, pin.port, pin.scheme],
                |row| row.get(0),
            )
            .optional()?;
        match existing {
            Some(current) if current == pin.sha256_spki => {
                conn.execute(
                    "UPDATE cert_pins SET last_seen_at = ?4
                     WHERE host = ?1 AND port = ?2 AND scheme = ?3",
                    params![pin.host, pin.port, pin.scheme, pin.last_seen_at],
                )?;
                Ok(false)
            }
            Some(_) => Err(Error::InvalidData(
                "a different certificate pin is already trusted for this endpoint; \
                 forget it explicitly before trusting another"
                    .into(),
            )),
            None => {
                conn.execute(
                    "INSERT INTO cert_pins (host, port, scheme, sha256_spki, subject,
                                            first_trusted_at, last_seen_at, security_type)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        pin.host,
                        pin.port,
                        pin.scheme,
                        pin.sha256_spki,
                        pin.subject,
                        pin.first_trusted_at,
                        pin.last_seen_at,
                        pin.security_type,
                    ],
                )?;
                Ok(true)
            }
        }
    }

    pub fn delete_cert_pin(&self, host: &str, port: u16, scheme: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM cert_pins WHERE host = ?1 AND port = ?2 AND scheme = ?3",
            params![host, port, scheme],
        )?;
        Ok(())
    }

    /// Forget every pin for an endpoint, whatever the scheme.
    ///
    /// This is what "stop trusting this machine" means: the user is not
    /// distinguishing a TLS certificate from an RA2 key, and leaving one
    /// behind would keep the endpoint half-trusted.
    pub fn delete_cert_pins(&self, host: &str, port: u16) -> Result<usize> {
        let conn = self.conn.lock();
        Ok(conn.execute(
            "DELETE FROM cert_pins WHERE host = ?1 AND port = ?2",
            params![host, port],
        )?)
    }

    /// Flushes the WAL into the main database file (used by tests that
    /// inspect the raw DB bytes).
    #[cfg(test)]
    pub(crate) fn checkpoint(&self) -> Result<()> {
        let conn = self.conn.lock();
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }
}

fn host_tag_ids(conn: &Connection, host_id: &str) -> Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT tag_id FROM host_tags WHERE host_id = ?1 ORDER BY tag_id")?;
    let tags = stmt
        .query_map([host_id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(tags)
}

/// Refuse a tag set that names a tag which is not there.
///
/// `host_tags` has no foreign keys, so nothing in the schema stops a row
/// naming a tag that was deleted. Such a row cannot be looked up in the
/// interface, yet it still filters the host out of a tag search, and the host
/// then disappears with no way to find it. One query checks the whole set.
fn check_tags_exist(tx: &rusqlite::Transaction<'_>, tag_ids: &[String]) -> Result<()> {
    if tag_ids.is_empty() {
        return Ok(());
    }
    let placeholders = std::iter::repeat_n("?", tag_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!("SELECT id FROM tags WHERE id IN ({placeholders})");
    let mut stmt = tx.prepare(&sql)?;
    let known: std::collections::HashSet<String> = stmt
        .query_map(rusqlite::params_from_iter(tag_ids.iter()), |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for tag_id in tag_ids {
        if !known.contains(tag_id) {
            return Err(Error::InvalidData(format!("no such tag: {tag_id}")));
        }
    }
    Ok(())
}

/// Column order: host, port, scheme, sha256_spki, subject, first_trusted_at,
/// last_seen_at, security_type.
fn cert_pin_from_row(row: &Row<'_>) -> rusqlite::Result<CertPin> {
    Ok(CertPin {
        host: row.get(0)?,
        port: row.get::<_, i64>(1)? as u16,
        // A row written by a future version with a scheme this build does not
        // know is readable, not fatal, it just never matches a lookup.
        scheme: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
        sha256_spki: row.get(3)?,
        subject: row.get(4)?,
        first_trusted_at: row.get(5)?,
        last_seen_at: row.get(6)?,
        security_type: row.get(7)?,
    })
}

fn host_from_row(row: &Row<'_>) -> rusqlite::Result<HostProfile> {
    let migration_column = |name| match row.get::<_, Option<String>>(name) {
        Err(rusqlite::Error::InvalidColumnName(_)) => Ok(None),
        result => result,
    };
    Ok(HostProfile {
        id: row.get("id")?,
        friendly_name: row.get("friendly_name")?,
        address: row.get("address")?,
        port: row.get::<_, i64>("port")? as u16,
        group_id: row.get("group_id")?,
        os_hint: row.get("os_hint")?,
        server_hint: row.get("server_hint")?,
        security_pref: row.get("security_pref")?,
        quality_pref: row
            .get::<_, Option<String>>("quality_pref")?
            .unwrap_or_else(|| "auto".to_string()),
        color_depth: row.get("color_depth")?,
        scaling_mode: row
            .get::<_, Option<String>>("scaling_mode")?
            .unwrap_or_else(|| "fit".to_string()),
        keyboard_mode: row
            .get::<_, Option<String>>("keyboard_mode")?
            .unwrap_or_else(|| "auto".to_string()),
        passthrough: row.get::<_, Option<i64>>("passthrough")?.unwrap_or(0) != 0,
        view_only: row.get::<_, Option<i64>>("view_only")?.unwrap_or(0) != 0,
        ssh_tunnel: row.get("ssh_tunnel")?,
        wol_mac: row.get("wol_mac")?,
        wol_broadcast: row.get("wol_broadcast")?,
        network_id: row.get("network_id")?,
        cert_pin: row.get("cert_pin")?,
        has_password: row.get::<_, Option<i64>>("has_password")?.unwrap_or(0) != 0,
        thumbnail_at: row.get("thumbnail_at")?,
        last_connected: row.get("last_connected")?,
        connect_count: row.get::<_, Option<i64>>("connect_count")?.unwrap_or(0),
        tags: Vec::new(),
        created_at: row.get::<_, Option<i64>>("created_at")?.unwrap_or(0),
        updated_at: row.get::<_, Option<i64>>("updated_at")?.unwrap_or(0),
        // The `Option` plus `unwrap_or_else` is not dead code even though the
        // column is NOT NULL. It matches the defensive style of every other
        // text column above and keeps the mapper total if a future migration
        // ever rebuilds the table. An unrecognised value is preserved
        // verbatim, never mapped onto a protocol we do know.
        protocol: migration_column("protocol")?
            .unwrap_or_else(|| ProtocolKind::Vnc.as_str().to_string()),
        rdp_settings: migration_column("rdp_settings")?,
        ssh_settings: migration_column("ssh_settings")?,
    })
}

impl Store {
    // ---- support inbox ----------------------------------------------------

    /// Add a number to the inbox, or return the row that already holds it.
    ///
    /// The same number twice is one row: the inbox is a list of machines, and
    /// a person who sends the same number twice means the same machine.
    pub fn inbox_add(&self, number: &str, note: Option<&str>) -> Result<InboxEntry> {
        let number = number.trim().to_string();
        let conn = self.conn.lock();
        if let Some(existing) = conn
            .query_row(
                "SELECT * FROM support_inbox WHERE number = ?1",
                [&number],
                inbox_from_row,
            )
            .optional()?
        {
            return Ok(existing);
        }
        let id = uuid::Uuid::new_v4().to_string();
        let now = now_ts();
        conn.execute(
            "INSERT INTO support_inbox (id, number, note, state, created_at) VALUES (?1, ?2, ?3, 'unknown', ?4)",
            rusqlite::params![id, number, note, now],
        )?;
        Ok(conn.query_row(
            "SELECT * FROM support_inbox WHERE id = ?1",
            [&id],
            inbox_from_row,
        )?)
    }

    /// Every inbox row, newest first.
    pub fn inbox_list(&self) -> Result<Vec<InboxEntry>> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT * FROM support_inbox ORDER BY created_at DESC, number")?;
        let rows = stmt
            .query_map([], inbox_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Forget one row. The machine it names is not touched: this is a list,
    /// not a record of what was done to a device.
    pub fn inbox_remove(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM support_inbox WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Record what the registry answered about one row.
    pub fn inbox_set_state(
        &self,
        id: &str,
        device_id: Option<&str>,
        state: &str,
        detail: Option<&str>,
        checked_at: i64,
    ) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE support_inbox SET device_id = ?2, state = ?3, detail = ?4, last_checked_at = ?5 WHERE id = ?1",
            rusqlite::params![id, device_id, state, detail, checked_at],
        )?;
        Ok(())
    }
}

/// One inbox row, read by name rather than by position: the table grows.
fn inbox_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<InboxEntry> {
    Ok(InboxEntry {
        id: row.get("id")?,
        number: row.get("number")?,
        note: row.get("note")?,
        device_id: row.get("device_id")?,
        state: row.get("state")?,
        detail: row.get("detail")?,
        last_checked_at: row.get("last_checked_at")?,
        created_at: row.get("created_at")?,
    })
}
#[cfg(test)]
mod tests;
