//! Safe, zero-side-effect in-memory SQLite snapshot reader shared across
//! SQLite-backed transcript adapters (`opencode`, `copilot_app`, `hermes`,
//! `openclaw`).
//!
//! Copies a live database file into memory with two ordinary shared reads,
//! refuses active WAL or rollback journals, normalises header version bytes
//! in memory, runs `PRAGMA quick_check(1)`, enables `PRAGMA query_only = ON`,
//! and installs a SQLite authorizer allowing `SELECT`/`READ` strictly on the
//! caller's table allowlist.

use std::io::{ErrorKind, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::{Connection, MAIN_DB};

/// Hard SQLite string/blob allocation cap during integrity checks and queries (1 MiB).
const SQLITE_MAX_VALUE_BYTES: i32 = 1_048_576;
/// Maximum expression nesting depth permitted in untrusted schemas.
const SQLITE_MAX_EXPR_DEPTH: i32 = 64;
/// Maximum progress-handler ticks (x100 VM ops = 5M ops) per connection.
const SQLITE_MAX_VM_TICKS: u32 = 50_000;
/// Hard SQLite string/blob cap for a snapshot read without the file-size cap (8 MiB),
/// twice the largest entry OpenClaw stores.
const SQLITE_MAX_UNSIZED_VALUE_BYTES: i32 = 8 * 1024 * 1024;

/// Why a copy whose quick check fails, or cannot run, is not read.
const QUICK_CHECK_FAILED: &str =
    "the copy fails SQLite's quick check, so the database may be damaged";

/// A SQLite store's path and its sessions, one `Vec` of Claude Code records a session, or
/// why it cannot be read.
pub(crate) type Store = (std::path::PathBuf, Result<Vec<Vec<String>>, String>);

/// Maximum database file size copied into memory when bounded (64 MiB).
pub(crate) const MAX_SQLITE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    wal: Option<u64>,
    journal: Option<u64>,
    shm: bool,
}

fn sidecar_len(db: &Path, suffix: &str) -> Result<Option<u64>, ()> {
    let mut name = db.as_os_str().to_owned();
    name.push(suffix);
    match std::fs::metadata(Path::new(&name)) {
        Ok(m) => Ok(Some(m.len())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

impl Stamp {
    fn of(db: &Path) -> Option<Self> {
        let m = std::fs::symlink_metadata(db).ok()?;
        if !m.file_type().is_file() {
            return None;
        }
        Some(Self {
            len: m.len(),
            modified: m.modified().ok()?,
            wal: sidecar_len(db, "-wal").ok()?,
            journal: sidecar_len(db, "-journal").ok()?,
            shm: sidecar_len(db, "-shm").ok()?.is_some(),
        })
    }
}

/// Copies `db` into an in-memory read-only SQLite connection restricted to
/// `allowed_tables`, taking no locks and creating no files beside `db`.
/// Double-reading detects concurrent modification but does not guarantee
/// transactional consistency without locking.
pub(crate) fn open_snapshot(
    db: &Path,
    allowed_tables: &'static [&'static str],
    product: &str,
    max_bytes: Option<u64>,
) -> Result<Connection, String> {
    open_snapshot_with(db, allowed_tables, product, max_bytes, || {})
}

/// [`open_snapshot`], running `during` between the 2 reads of `db` for concurrency tests.
pub(crate) fn open_snapshot_with(
    db: &Path,
    allowed_tables: &'static [&'static str],
    product: &str,
    max_bytes: Option<u64>,
    during: impl FnOnce(),
) -> Result<Connection, String> {
    snapshot(db, allowed_tables, product, max_bytes, false, during)
}

/// [`open_snapshot`] without the file-size cap, but with SQLite's work still bounded: no
/// value may exceed [`SQLITE_MAX_UNSIZED_VALUE_BYTES`], and the VM steps allowed grow with
/// the file's size, as a real store's checks and reads do.
pub(crate) fn open_snapshot_limited(
    db: &Path,
    allowed_tables: &'static [&'static str],
    product: &str,
) -> Result<Connection, String> {
    snapshot(db, allowed_tables, product, None, true, || {})
}

fn snapshot(
    db: &Path,
    allowed_tables: &'static [&'static str],
    product: &str,
    max_bytes: Option<u64>,
    limited: bool,
    during: impl FnOnce(),
) -> Result<Connection, String> {
    let stamp = Stamp::of(db).ok_or("the database's size and time cannot be read")?;
    if let Some(cap) = max_bytes
        && stamp.len > cap
    {
        return Err(format!(
            "{product}'s database exceeds the {cap}-byte in-memory safety cap"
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
    let mut copy = read_bounded(db, product, max_bytes)?;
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
    let limits = match max_bytes {
        Some(_) => Some((SQLITE_MAX_VALUE_BYTES, SQLITE_MAX_VM_TICKS)),
        None if limited => Some((
            SQLITE_MAX_UNSIZED_VALUE_BYTES,
            SQLITE_MAX_VM_TICKS.max(u32::try_from(copy.len() / 64).unwrap_or(u32::MAX)),
        )),
        None => None,
    };
    deserialize_and_harden(&copy, allowed_tables, limits)
}

fn require_regular(ft: std::fs::FileType) -> Result<(), String> {
    if !ft.is_file() {
        return Err("path is not a regular file".to_owned());
    }
    Ok(())
}

/// Opens `path` read-only only if it is a regular file, using `O_NONBLOCK` on
/// Linux/macOS so opening a FIFO cannot block before metadata verification.
pub(crate) fn open_regular_readonly(path: &Path) -> Result<std::fs::File, String> {
    let pre = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    require_regular(pre.file_type())?;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(0x0800); // O_NONBLOCK
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(0x0004); // O_NONBLOCK
    }
    let file = opts.open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    require_regular(meta.file_type())?;
    Ok(file)
}

fn read_bounded(db: &Path, product: &str, max_bytes: Option<u64>) -> Result<Vec<u8>, String> {
    let file = open_regular_readonly(db)?;
    let mut copy = Vec::new();
    match max_bytes {
        Some(cap) => {
            file.take(cap.saturating_add(1))
                .read_to_end(&mut copy)
                .map_err(|e| e.to_string())?;
            if copy.len() as u64 > cap {
                return Err(format!(
                    "{product}'s database exceeds the {cap}-byte in-memory safety cap"
                ));
            }
        }
        None => {
            let mut f = file;
            f.read_to_end(&mut copy).map_err(|e| e.to_string())?;
        }
    }
    Ok(copy)
}

fn deserialize_and_harden(
    copy: &[u8],
    allowed_tables: &'static [&'static str],
    limits: Option<(i32, u32)>,
) -> Result<Connection, String> {
    let mut conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
    conn.deserialize_read_exact(MAIN_DB, copy, copy.len(), true)
        .map_err(|e| e.to_string())?;
    conn.execute_batch(
        "PRAGMA trusted_schema = OFF; PRAGMA temp_store = MEMORY; PRAGMA query_only = ON;",
    )
    .map_err(|e| e.to_string())?;
    if let Some((max_value, max_ticks)) = limits {
        conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, max_value)
            .map_err(|e| e.to_string())?;
        conn.set_limit(Limit::SQLITE_LIMIT_EXPR_DEPTH, SQLITE_MAX_EXPR_DEPTH)
            .map_err(|e| e.to_string())?;
        let ticks = AtomicU32::new(0);
        conn.progress_handler(
            100,
            Some(move || ticks.fetch_add(1, Ordering::Relaxed) >= max_ticks),
        )
        .map_err(|e| e.to_string())?;
    }
    // A check that cannot run gives the same reason: SQLite's message can quote the
    // schema or a row's value.
    let passed = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))
        .is_ok_and(|check| check == "ok");
    if !passed {
        return Err(QUICK_CHECK_FAILED.to_owned());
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
    let Ok(file) = open_regular_readonly(db) else {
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
        assert!(Stamp::of(&dir).is_none());
        assert!(read_bounded(&dir, "Test", Some(16)).is_err());
        let db = dir.join("big.db");
        std::fs::write(&db, vec![0u8; 64]).expect("write");
        let err = open_snapshot_with(&db, &["sqlite_master"], "Test", Some(16), || {})
            .expect_err("cap error");
        assert!(err.contains("16-byte in-memory safety cap"));
        assert!(
            read_bounded(&db, "Test", Some(16))
                .expect_err("bounded read cap")
                .contains("16-byte")
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert!(sidecar_len(Path::new("bad\0name"), "-wal").is_err());
        assert!(!holds_reader(FlakyReader(0), b"abc"));
    }

    #[test]
    fn snapshot_authorizer_denies_forbidden_tables_writes_and_attach() {
        let dir = std::env::temp_dir().join(format!("bs-snap-auth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let db = dir.join("auth.db");
        let c = Connection::open(&db).expect("open");
        c.execute_batch(
            "CREATE TABLE allowed (k TEXT); CREATE TABLE secrets (s TEXT);
             INSERT INTO allowed VALUES ('ok'); INSERT INTO secrets VALUES ('NO');",
        )
        .expect("seed");
        drop(c);

        let snap = open_snapshot(&db, &["allowed"], "Test", Some(MAX_SQLITE_BYTES)).expect("snap");
        let v: String = snap
            .query_row("SELECT k FROM allowed", [], |r| r.get(0))
            .expect("allowed");
        assert_eq!(v, "ok");
        assert!(snap.prepare("SELECT s FROM secrets").is_err());
        assert!(
            snap.execute("INSERT INTO allowed VALUES ('x')", [])
                .is_err()
        );
        assert!(
            snap.execute("ATTACH DATABASE ':memory:' AS extra", [])
                .is_err()
        );

        std::fs::write(dir.join("auth.db-journal"), b"active-journal").expect("journal");
        let j_err = open_snapshot(&db, &["allowed"], "Test", Some(MAX_SQLITE_BYTES))
            .expect_err("journal refused");
        assert!(j_err.contains("rollback journal"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_rejects_resource_intensive_schema_check_during_quick_check() {
        let dir = std::env::temp_dir().join(format!("bs-snap-chk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let db = dir.join("bomb.db");
        let c = Connection::open(&db).expect("open");
        c.execute_batch(
            "CREATE TABLE t (x INTEGER CHECK(length(zeroblob(2000000)) > 0));
             INSERT INTO t VALUES (1);",
        )
        .expect("seed check bomb");
        drop(c);

        let err = open_snapshot(&db, &["t"], "Test", Some(MAX_SQLITE_BYTES))
            .expect_err("oversized CHECK allocation must be rejected");
        assert_eq!(err, QUICK_CHECK_FAILED);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_quick_check_error_gives_a_fixed_reason_without_row_text() {
        let dir = std::env::temp_dir().join(format!("bs-snap-chk-text-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let db = dir.join("text.db");
        let c = Connection::open(&db).expect("open");
        // A row the CHECK, run by the quick check, fails on with the row's text in SQLite's
        // message ("bad JSON path: 'SENTINEL_ROW'").
        c.execute_batch(
            "PRAGMA ignore_check_constraints = ON;
             CREATE TABLE t (x TEXT CHECK (json_extract('{}', x) IS NULL));
             INSERT INTO t VALUES ('SENTINEL_ROW');",
        )
        .expect("seed");
        drop(c);

        let err = open_snapshot(&db, &["t"], "Test", None).expect_err("quick check error");
        assert_eq!(err, QUICK_CHECK_FAILED);
        assert!(!err.contains("SENTINEL"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unbounded_opencode_snapshot_reads_record_over_one_mib() {
        let dir = std::env::temp_dir().join(format!("bs-snap-oc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let db = dir.join("opencode.db");
        let big = "a".repeat(1_200_000);
        let c = Connection::open(&db).expect("open");
        c.execute_batch("CREATE TABLE part (data TEXT);")
            .expect("schema");
        c.execute("INSERT INTO part VALUES (?1)", [&big])
            .expect("insert");
        drop(c);

        let snap = open_snapshot(&db, &["part"], "OpenCode", None).expect("unbounded open");
        let read_back: String = snap
            .query_row("SELECT data FROM part", [], |r| r.get(0))
            .expect("read >1 MiB text");
        assert_eq!(read_back.len(), big.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bounded_snapshot_executes_progress_handler_on_multi_row_query() {
        let dir = std::env::temp_dir().join(format!("bs-snap-prog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let db = dir.join("rows.db");
        let c = Connection::open(&db).expect("open");
        c.execute_batch("CREATE TABLE t (x INTEGER);")
            .expect("schema");
        for i in 0..80 {
            c.execute("INSERT INTO t VALUES (?1)", [i]).expect("insert");
        }
        drop(c);

        let snap = open_snapshot(&db, &["t"], "Test", Some(MAX_SQLITE_BYTES)).expect("bounded");
        let mut stmt = snap.prepare("SELECT x FROM t").expect("prepare");
        let count = stmt
            .query_map([], |r| r.get::<_, i64>(0))
            .expect("query")
            .count();
        assert_eq!(count, 80);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
