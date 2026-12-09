//! Safe, zero-side-effect in-memory SQLite snapshot reader shared across
//! SQLite-backed transcript adapters (`opencode`, `copilot_app`).
//!
//! Copies a live database file into memory with two ordinary shared reads,
//! refuses active WAL or rollback journals, normalises header version bytes
//! in memory, runs `PRAGMA quick_check(1)`, enables `PRAGMA query_only = ON`,
//! and installs a SQLite authorizer allowing `SELECT`/`READ` strictly on the
//! caller's table allowlist.

use std::io::Read;
use std::path::Path;
use std::time::SystemTime;

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{Connection, MAIN_DB};

/// Maximum database file size copied into memory (64 MiB).
pub(crate) const MAX_SQLITE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    wal: Option<u64>,
    journal: Option<u64>,
    shm: bool,
}

impl Stamp {
    fn of(db: &Path) -> Option<Self> {
        let m = std::fs::metadata(db).ok()?;
        let beside = |suffix: &str| {
            let mut name = db.as_os_str().to_owned();
            name.push(suffix);
            std::fs::metadata(Path::new(&name))
        };
        Some(Self {
            len: m.len(),
            modified: m.modified().ok()?,
            wal: beside("-wal").ok().map(|w| w.len()),
            journal: beside("-journal").ok().map(|j| j.len()),
            shm: beside("-shm").is_ok(),
        })
    }
}

/// Copies `db` into an in-memory read-only SQLite connection restricted to
/// `allowed_tables`, taking no locks and creating no files beside `db`.
pub(crate) fn open_snapshot(
    db: &Path,
    allowed_tables: &'static [&'static str],
    product: &str,
) -> Result<Connection, String> {
    open_snapshot_with(db, allowed_tables, product, || {})
}

/// [`open_snapshot`], running `during` between the 2 reads of `db` for concurrency tests.
pub(crate) fn open_snapshot_with(
    db: &Path,
    allowed_tables: &'static [&'static str],
    product: &str,
    during: impl FnOnce(),
) -> Result<Connection, String> {
    open_snapshot_capped(db, allowed_tables, product, MAX_SQLITE_BYTES, during)
}

fn open_snapshot_capped(
    db: &Path,
    allowed_tables: &'static [&'static str],
    product: &str,
    max_bytes: u64,
    during: impl FnOnce(),
) -> Result<Connection, String> {
    let stamp = Stamp::of(db).ok_or("the database's size and time cannot be read")?;
    if stamp.len > max_bytes {
        return Err(format!(
            "{product}'s database exceeds the {max_bytes}-byte in-memory safety cap"
        ));
    }
    if stamp.wal.is_some_and(|len| len > 0) {
        return Err(format!(
            "{product}'s write-ahead log holds records, as it does from {product}'s first write until the log is emptied, as on a clean stop: quit {product} (if it was killed, start and quit it again) and run again"
        ));
    }
    if stamp.journal.is_some_and(|len| len > 0) {
        return Err(format!(
            "the database's rollback journal holds records, so a write is under way or was cut short: quit {product} and run again (a journal kept after every write, as in PERSIST mode, always refuses the database)"
        ));
    }
    let mut copy = std::fs::read(db).map_err(|e| e.to_string())?;
    during();
    if !holds(db, &copy) {
        return Err(format!(
            "the database changed whilst it was copied: quit {product} and run again"
        ));
    }
    if Stamp::of(db) != Some(stamp) {
        return Err(format!(
            "the database's time or a file beside it changed whilst it was copied: quit {product} and run again"
        ));
    }
    if let Some(versions) = copy.get_mut(18..20) {
        versions.fill(1);
    }
    deserialize_and_harden(&copy, allowed_tables)
}

fn deserialize_and_harden(
    copy: &[u8],
    allowed_tables: &'static [&'static str],
) -> Result<Connection, String> {
    let mut conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
    conn.deserialize_read_exact(MAIN_DB, copy, copy.len(), true)
        .map_err(|e| e.to_string())?;
    conn.execute_batch("PRAGMA query_only = ON;")
        .map_err(|e| e.to_string())?;
    let check: String = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if check != "ok" {
        return Err(
            "the copy fails SQLite's quick check, so the database may be damaged".to_owned(),
        );
    }
    conn.authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Select => Authorization::Allow,
        AuthAction::Read { table_name, .. } if allowed_tables.contains(&table_name) => {
            Authorization::Allow
        }
        _ => Authorization::Deny,
    }))
    .map_err(|e| e.to_string())?;
    Ok(conn)
}

pub(crate) fn holds(db: &Path, copy: &[u8]) -> bool {
    let Ok(file) = std::fs::File::open(db) else {
        return false;
    };
    holds_reader(file, copy)
}

fn holds_reader(mut file: impl Read, copy: &[u8]) -> bool {
    let mut piece = vec![0; 1 << 16];
    let mut at = 0;
    loop {
        match file.read(&mut piece) {
            Ok(0) => return at == copy.len(),
            Ok(n) => {
                if copy.get(at..at + n) != Some(&piece[..n]) {
                    return false;
                }
                at += n;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FlakyReader(u8);

    impl Read for FlakyReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            self.0 += 1;
            if self.0 == 1 {
                return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
            }
            Err(std::io::Error::other("io"))
        }
    }

    #[test]
    fn snapshot_cap_and_flaky_reader_fail_closed() {
        let dir = std::env::temp_dir().join(format!("bs-snap-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let db = dir.join("big.db");
        std::fs::write(&db, vec![0u8; 64]).expect("write");
        let err = open_snapshot_capped(&db, &["sqlite_master"], "Test", 16, || {})
            .expect_err("cap error");
        assert!(err.contains("16-byte in-memory safety cap"));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!holds_reader(FlakyReader(0), b"abc"));
    }
}
