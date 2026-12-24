//! Listing transcript files and reading their lines, compressed or not.

use std::borrow::Cow;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use jiff::Timestamp;
use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use ruzstd::decoding::{FrameDecoder, StreamingDecoder};
use serde_json::Value;

use super::RootStats;

/// A `*.json` OTLP file, which holds one object, compact or not, as one compact line, so
/// that it reads as a `*.jsonl` file of one line does. A file that is not one JSON value,
/// or is longer than `MAX_LINE`, is read as it is, so its lines count as skipped. A byte
/// order mark before it is dropped.
pub(super) fn one_line(mut reader: Box<dyn BufRead>) -> Box<dyn BufRead> {
    let mut text = Vec::new();
    let read = reader.by_ref().take(MAX_LINE + 1).read_to_end(&mut text);
    if read.is_ok()
        && text.len() as u64 <= MAX_LINE
        && let Ok(v) =
            serde_json::from_slice::<Value>(text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&text))
    {
        text = v.to_string().into_bytes();
    }
    Box::new(io::Cursor::new(text).chain(reader))
}

/// The transcripts under `root` modified at or after `cutoff`: `*.jsonl` and `*.jsonl.zst`
/// files, and `*.json` ones too when `json`.
pub(super) fn list_files(
    root: &Path,
    cutoff: SystemTime,
    json: bool,
    st: &mut RootStats,
) -> Vec<PathBuf> {
    walk_files(root, cutoff, st, |path| {
        let compressed = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".jsonl.zst"));
        let wanted = |x: &std::ffi::OsStr| x == "jsonl" || (json && x == "json");
        compressed || path.extension().is_some_and(wanted)
    })
}

/// Cline SDK session files (`*.messages.json`) and legacy task histories
/// (`api_conversation_history.json`) under `root` modified at or after `cutoff`.
/// Rejects symlinks, Windows reparse points and special files at discovery without
/// traversing or opening their targets.
pub(super) fn cline_logs(root: &Path, cutoff: SystemTime, st: &mut RootStats) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Some(entries) = st.readable(fs::read_dir(&dir), "a folder cannot be listed") else {
            continue;
        };
        let entries: Vec<_> = entries
            .filter_map(|entry| {
                let read = entry.and_then(|e| e.file_type().map(|ft| (e, ft)));
                st.readable(read, "a folder entry cannot be read")
            })
            .collect();
        for (entry, ft) in entries {
            let path = entry.path();
            if ft.is_dir() {
                if !ft.is_symlink() && fs::symlink_metadata(&path).is_ok_and(|m| is_safe_dir(&m)) {
                    stack.push(path);
                }
            } else if is_cline_transcript(&path)
                && let Some(meta) =
                    st.readable(fs::symlink_metadata(&path), "a file cannot be opened")
            {
                if is_regular_file(&meta) {
                    keep_recent(path, Ok(meta), cutoff, &mut out, st);
                } else {
                    st.count_unreadable("a Cline transcript is not a regular file".to_owned());
                }
            }
        }
    }
    out.sort();
    out
}

fn is_cline_transcript(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        name == "api_conversation_history.json"
            || name.as_encoded_bytes().ends_with(b".messages.json")
    })
}

pub(super) fn is_regular_file(meta: &fs::Metadata) -> bool {
    let ft = meta.file_type();
    ft.is_file() && !ft.is_symlink() && !is_reparse_point(meta)
}

fn is_safe_dir(meta: &fs::Metadata) -> bool {
    let ft = meta.file_type();
    ft.is_dir() && !ft.is_symlink() && !is_reparse_point(meta)
}

#[cfg(windows)]
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &fs::Metadata) -> bool {
    false
}

fn walk_files(
    root: &Path,
    cutoff: SystemTime,
    st: &mut RootStats,
    matches: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Some(entries) = st.readable(fs::read_dir(&dir), "a folder cannot be listed") else {
            continue;
        };
        // Collected first, so the loop below can count into `st` too.
        let entries: Vec<_> = entries
            .filter_map(|entry| {
                let read = entry.and_then(|e| e.file_type().map(|ft| (e, ft)));
                st.readable(read, "a folder entry cannot be read")
            })
            .collect();
        for (entry, ft) in entries {
            let path = entry.path();
            if ft.is_dir() {
                stack.push(path);
            } else if matches(&path) {
                keep_recent(path, entry.metadata(), cutoff, &mut out, st);
            }
        }
    }
    out.sort();
    out
}

/// Adds `path` to `out` when it is a regular file (or symlink to be checked on open)
/// modified at or after `cutoff`, or counts why it cannot be read.
fn keep_recent(
    path: PathBuf,
    meta: io::Result<fs::Metadata>,
    cutoff: SystemTime,
    out: &mut Vec<PathBuf>,
    st: &mut RootStats,
) {
    if let Ok(m) = &meta {
        let ft = m.file_type();
        if !ft.is_file() && !ft.is_symlink() {
            st.count_unreadable("a file is not a regular file".to_owned());
            return;
        }
    }
    match meta.and_then(|m| m.modified()) {
        Ok(t) if t >= cutoff => out.push(path),
        Ok(_) => {}
        Err(e) => st.count_unreadable(format!("a file's time cannot be read: {e}")),
    }
}

/// Antigravity's log of each conversation folder in `root` modified at or after
/// `cutoff`: `<id>/.system_generated/logs/transcript_full.jsonl`, or `transcript.jsonl`
/// beside it when there is no full log, whose long fields are cut short. Only those
/// paths are looked at, as a conversation folder can hold whole repositories.
pub(super) fn antigravity_logs(
    root: &Path,
    cutoff: SystemTime,
    st: &mut RootStats,
) -> Vec<PathBuf> {
    let Some(entries) = st.readable(fs::read_dir(root), "a folder cannot be listed") else {
        return Vec::new();
    };
    let entries: Vec<_> = entries
        .filter_map(|entry| st.readable(entry, "a folder entry cannot be read"))
        .collect();
    let mut out = Vec::new();
    for entry in entries {
        let logs = entry.path().join(".system_generated").join("logs");
        let full = logs.join("transcript_full.jsonl");
        let path = if full.is_file() {
            full
        } else {
            logs.join("transcript.jsonl")
        };
        if path.is_file() {
            let meta = fs::metadata(&path);
            keep_recent(path, meta, cutoff, &mut out, st);
        }
    }
    out.sort();
    out
}

/// The top-level `timestamp` of a transcript's first record that has one, or `None`
/// when no record has one or the file cannot be read.
pub(super) fn first_time(path: &Path) -> Option<Timestamp> {
    if path.extension().is_none_or(|x| x != "zst") {
        let mut file = open_file_nonblock(path).ok()?;
        let mut buf = [0u8; 4096];
        if let Ok(n) = file.read(&mut buf) {
            let chunk = &buf[..n];
            let end = chunk.iter().position(|&b| b == b'\n');
            if let Some(pos) = end
                && let Ok(line) = std::str::from_utf8(&chunk[..pos])
                && let Some(t) = super::json_scan::scan_first_timestamp(
                    line.trim_start_matches('\u{feff}').trim_end(),
                )
            {
                return Some(t);
            }
            if end.is_none()
                && n < buf.len()
                && let Ok(line) = std::str::from_utf8(chunk)
                && let Some(t) = super::json_scan::scan_first_timestamp(
                    line.trim_start_matches('\u{feff}').trim_end(),
                )
            {
                return Some(t);
            }
        }
    }
    first_time_in(open(path).ok()?)
}

/// The top-level `timestamp` of the first record in `reader` that has one.
pub(super) fn first_time_in(reader: Box<dyn BufRead>) -> Option<Timestamp> {
    let mut lines = Lines::new(reader);
    while let Ok(Some(line)) = lines.next_line() {
        if let Some(t) = super::json_scan::scan_first_timestamp(line.trim_end()) {
            return Some(t);
        }
    }
    None
}

/// The longest line read, in bytes. A decoded `*.jsonl.zst` line is not bounded by
/// the file's size: a small frame can decode to gigabytes with no newline.
pub(crate) const MAX_LINE: u64 = 64 << 20;

/// shortcut: a line is held whole up to `MAX_LINE` bytes, far above the few MB of
/// the longest lines seen in real transcripts; a longer one is skipped unread and
/// counted as a skipped line. Parsing records as a stream would remove the cap.
pub(crate) struct Lines {
    reader: Box<dyn BufRead>,
    buf: Vec<u8>,
    cap: u64,
    /// Lines skipped for being longer than `cap`.
    pub(super) over_long: u64,
}

/// Why a transcript could not be opened.
pub(super) enum Open {
    /// A `*.jsonl.zst` file that does not start with the zstd magic number, or is
    /// shorter than it.
    NotZstd,
    /// A file that cannot be opened, or a zstd frame header that cannot be decoded,
    /// and why.
    Io(String),
}

/// Why a zstd frame header could not be read. The decoder's message is not given, as
/// it can quote the file's bytes.
const ZSTD_HEADER: &str = "its zstd frame header cannot be read";

/// Why a transcript failed part way. An error the system gives names no file content;
/// any other comes from decoding a `*.jsonl.zst` one, whose message can quote the data,
/// so it is named only as such.
pub(crate) fn read_error(e: &io::Error) -> String {
    if e.raw_os_error().is_some() {
        format!("a file cannot be read: {e}")
    } else {
        "its zstd data cannot be decoded (damaged, cut short or more than one frame)".to_owned()
    }
}

/// Opens `path` read-only with `O_NONBLOCK` on Unix and refuses special files
/// (FIFOs, sockets and device nodes) before reading. Directories remain readable
/// so callers report `EISDIR` on read.
pub(super) fn open_file_nonblock(path: &Path) -> Result<File, Open> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = opts.open(path).map_err(io_open)?;
    let ft = file.metadata().map_err(io_open)?.file_type();
    if !ft.is_file() && !ft.is_dir() {
        return Err(Open::Io("a file is not a regular file".to_owned()));
    }
    Ok(file)
}

/// Opens a transcript, decoding a `*.jsonl.zst` one as it is read.
pub(super) fn open(path: &Path) -> Result<Box<dyn BufRead>, Open> {
    let file = BufReader::new(open_file_nonblock(path)?);
    if path.extension().is_none_or(|x| x != "zst") {
        return Ok(Box::new(file));
    }
    let decoder = StreamingDecoder::new(file).map_err(header_error)?;
    Ok(Box::new(BufReader::new(OneFrame(decoder))))
}

/// Opens a Cline transcript inside `root` without following symlinks, Windows reparse
/// points or blocking on special files, verifying containment and file identity on the
/// opened handle.
pub(super) fn open_cline(
    root: &Path,
    path: &Path,
) -> Result<(Box<dyn BufRead>, Option<Timestamp>), Open> {
    open_cline_with_hooks(root, path, || {}, || {}, || {})
}

#[cfg(test)]
pub(super) fn open_cline_with(
    root: &Path,
    path: &Path,
    before_open: impl FnOnce(),
) -> Result<(Box<dyn BufRead>, Option<Timestamp>), Open> {
    open_cline_with_hooks(root, path, before_open, || {}, || {})
}

#[cfg(all(test, windows))]
pub(super) fn open_cline_with_after(
    root: &Path,
    path: &Path,
    before_open: impl FnOnce(),
    after_open: impl FnOnce(),
) -> Result<(Box<dyn BufRead>, Option<Timestamp>), Open> {
    open_cline_with_hooks(root, path, before_open, || {}, after_open)
}

fn io_open(e: impl std::fmt::Display) -> Open {
    Open::Io(format!("a file cannot be opened: {e}"))
}

fn split_relative_parts<'a>(
    root: &Path,
    path: &'a Path,
) -> Result<(Vec<&'a std::ffi::OsStr>, &'a std::ffi::OsStr), Open> {
    let rel = path
        .strip_prefix(root)
        .map_err(|_| Open::Io("a Cline transcript lies outside its folder".to_owned()))?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(p) => parts.push(p),
            _ => {
                return Err(Open::Io(
                    "a Cline transcript lies outside its folder".to_owned(),
                ));
            }
        }
    }
    let Some((file_part, dir_parts)) = parts.split_last() else {
        return Err(Open::Io(
            "a Cline transcript is not a regular file".to_owned(),
        ));
    };
    Ok((dir_parts.to_vec(), *file_part))
}

#[cfg(not(windows))]
pub(super) fn open_cline_with_hooks(
    root: &Path,
    path: &Path,
    before_open: impl FnOnce(),
    _mid_walk: impl FnOnce(),
    after_open: impl FnOnce(),
) -> Result<(Box<dyn BufRead>, Option<Timestamp>), Open> {
    let (canon_root, checked, pre_id) = resolve_contained(root, path)?;
    before_open();
    let file = open_no_follow(&checked)?;
    let opened = file.metadata().map_err(io_open)?;
    let opened_id = meta_id(&opened);
    after_open();
    let (post_root, _, post_id) = resolve_contained(root, path)?;
    if post_root != canon_root
        || !is_regular_file(&opened)
        || pre_id != opened_id
        || pre_id != post_id
    {
        return Err(Open::Io(
            "a Cline transcript is not a regular file or changed whilst opening".to_owned(),
        ));
    }
    let mtime = opened
        .modified()
        .ok()
        .and_then(|t| Timestamp::try_from(t).ok());
    Ok((Box::new(BufReader::new(file)), mtime))
}

#[cfg(not(windows))]
fn resolve_contained(root: &Path, path: &Path) -> Result<(PathBuf, PathBuf, FileId), Open> {
    let canon_root = fs::canonicalize(root).map_err(io_open)?;
    let (dir_parts, file_part) = split_relative_parts(root, path)?;
    let mut cur = canon_root.clone();
    for part in dir_parts {
        cur.push(part);
        let meta = fs::symlink_metadata(&cur).map_err(io_open)?;
        if !is_safe_dir(&meta) {
            return Err(Open::Io(
                "a Cline transcript traverses a symlink or reparse point".to_owned(),
            ));
        }
    }
    cur.push(file_part);
    let meta = fs::symlink_metadata(&cur).map_err(io_open)?;
    if !is_regular_file(&meta) {
        return Err(Open::Io(
            "a Cline transcript is not a regular file".to_owned(),
        ));
    }
    Ok((canon_root, cur, meta_id(&meta)))
}

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "loongarch64"
        )
    )
))]
pub(super) fn open_no_follow(path: &Path) -> Result<File, Open> {
    use std::os::unix::fs::OpenOptionsExt;
    #[cfg(target_os = "macos")]
    const FLAGS: i32 = 0x0100 | 0x0004;
    // Linux `arch/arm64/include/uapi/asm/fcntl.h` and `arch/arm/include/uapi/asm/fcntl.h`
    // both define `O_NOFOLLOW = (1 << 15)` (`0o100_000`), not generic `0o400_000`.
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    const FLAGS: i32 = 0o100_000 | 0o4_000;
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "loongarch64"
        )
    ))]
    const FLAGS: i32 = 0o400_000 | 0o4_000;

    OpenOptions::new()
        .read(true)
        .custom_flags(FLAGS)
        .open(path)
        .map_err(io_open)
}

#[cfg(not(any(
    windows,
    target_os = "macos",
    all(
        target_os = "linux",
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "loongarch64"
        )
    )
)))]
pub(super) fn open_no_follow(_path: &Path) -> Result<File, Open> {
    Err(io_open(
        "safe transcript opening is unsupported on this target",
    ))
}

#[cfg(unix)]
#[derive(PartialEq, Eq)]
struct FileId {
    dev: u64,
    ino: u64,
    len: u64,
    modified: Option<SystemTime>,
    ctime: i64,
    ctime_nsec: i64,
}

#[cfg(unix)]
fn meta_id(meta: &fs::Metadata) -> FileId {
    use std::os::unix::fs::MetadataExt;
    FileId {
        dev: meta.dev(),
        ino: meta.ino(),
        len: meta.len(),
        modified: meta.modified().ok(),
        ctime: meta.ctime(),
        ctime_nsec: meta.ctime_nsec(),
    }
}

#[cfg(windows)]
pub(super) const FILE_READ_DATA: u32 = 0x0000_0001;
#[cfg(windows)]
const FILE_TRAVERSE: u32 = 0x0000_0020;
#[cfg(windows)]
pub(super) const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
#[cfg(windows)]
pub(super) const SYNCHRONIZE: u32 = 0x0010_0000;
#[cfg(windows)]
const FILE_SHARE_ALL: u32 = 0x7;
#[cfg(windows)]
const OBJ_CASE_INSENSITIVE: u32 = 0x40;
#[cfg(windows)]
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
#[cfg(windows)]
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
#[cfg(windows)]
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
#[cfg(windows)]
const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = FILE_OPEN_REPARSE_POINT;
#[cfg(windows)]
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
#[cfg(windows)]
const FILE_ATTRIBUTE_DEVICE: u32 = 0x0000_0040;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
#[cfg(windows)]
const FILE_TYPE_DISK: u32 = 1;

#[cfg(windows)]
#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[cfg(windows)]
#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: *mut core::ffi::c_void,
    object_name: *const UnicodeString,
    attributes: u32,
    security_descriptor: *const core::ffi::c_void,
    security_quality_of_service: *const core::ffi::c_void,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct IoStatusBlock {
    status_or_pointer: usize,
    information: usize,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct FileTime {
    low: u32,
    high: u32,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct ByHandleFileInfo {
    file_attributes: u32,
    creation_time: FileTime,
    last_access_time: FileTime,
    last_write_time: FileTime,
    volume_serial_number: u32,
    file_size_high: u32,
    file_size_low: u32,
    number_of_links: u32,
    file_index_high: u32,
    file_index_low: u32,
}

#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FileId {
    volume_serial_number: u32,
    file_index_high: u32,
    file_index_low: u32,
    file_attributes: u32,
    creation_time: FileTime,
    last_write_time: FileTime,
    file_size_high: u32,
    file_size_low: u32,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandle(file: *mut core::ffi::c_void, info: *mut ByHandleFileInfo)
    -> i32;
    fn GetFileType(file: *mut core::ffi::c_void) -> u32;
}

#[cfg(windows)]
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtOpenFile(
        file_handle: *mut *mut core::ffi::c_void,
        desired_access: u32,
        object_attributes: *const ObjectAttributes,
        io_status_block: *mut IoStatusBlock,
        share_access: u32,
        open_options: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

/// Opens a Cline transcript relative to `root` without following symlinks or junctions.
/// `root` itself is opened once directly with `FILE_FLAG_OPEN_REPARSE_POINT` and pinned
/// as an `OwnedHandle` across all three anchored walks (removing any canonicalize-to-open
/// TOCTOU gap); caller-configured ancestors of `root` are trusted, matching Unix `resolve_contained`.
#[cfg(windows)]
pub(super) fn open_cline_with_hooks(
    root: &Path,
    path: &Path,
    before_open: impl FnOnce(),
    mid_walk: impl FnOnce(),
    after_open: impl FnOnce(),
) -> Result<(Box<dyn BufRead>, Option<Timestamp>), Open> {
    use std::os::windows::io::AsHandle;
    let (raw_dirs, raw_leaf) = split_relative_parts(root, path)?;
    let dir_units = raw_dirs
        .into_iter()
        .map(validate_nt_component)
        .collect::<Result<Vec<_>, _>>()?;
    let leaf_units = validate_nt_component(raw_leaf)?;
    let root_handle = open_anchored_root(root)?;
    let pre_id = {
        let (pre_leaf, id) = open_leaf_from_root(
            root_handle.as_handle(),
            &dir_units,
            &leaf_units,
            FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            || {},
        )?;
        drop(pre_leaf);
        id
    };
    before_open();
    let (leaf, opened_id) = open_leaf_from_root(
        root_handle.as_handle(),
        &dir_units,
        &leaf_units,
        FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        mid_walk,
    )?;
    after_open();
    let (_, post_id) = open_leaf_from_root(
        root_handle.as_handle(),
        &dir_units,
        &leaf_units,
        FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        || {},
    )?;
    if pre_id != opened_id || pre_id != post_id {
        return Err(Open::Io(
            "a Cline transcript is not a regular file or changed whilst opening".to_owned(),
        ));
    }
    let file = File::from(leaf);
    let mtime = file
        .metadata()
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| Timestamp::try_from(t).ok());
    Ok((Box::new(BufReader::new(file)), mtime))
}

#[cfg(windows)]
pub(super) fn validate_nt_component(comp: &std::ffi::OsStr) -> Result<Vec<u16>, Open> {
    use std::os::windows::ffi::OsStrExt;
    let units: Vec<u16> = comp.encode_wide().collect();
    if units.is_empty() || units.iter().any(|&u| matches!(u, 0 | 0x3A | 0x5C | 0x2F)) {
        return Err(Open::Io(
            "a Cline transcript name contains an invalid Windows component".to_owned(),
        ));
    }
    Ok(units)
}

#[cfg(windows)]
pub(super) fn open_anchored_root(root: &Path) -> Result<std::os::windows::io::OwnedHandle, Open> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsHandle, OwnedHandle};
    let dir = OpenOptions::new()
        .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root)
        .map_err(io_open)?;
    let owned = OwnedHandle::from(dir);
    let info = handle_id(owned.as_handle())?;
    if info.file_attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
        != FILE_ATTRIBUTE_DIRECTORY
    {
        return Err(Open::Io(
            "a Cline transcript folder is not a safe directory".to_owned(),
        ));
    }
    Ok(owned)
}

#[cfg(windows)]
pub(super) fn open_leaf_from_root(
    root: std::os::windows::io::BorrowedHandle<'_>,
    dir_parts: &[Vec<u16>],
    leaf_units: &[u16],
    desired_access: u32,
    before_leaf: impl FnOnce(),
) -> Result<(std::os::windows::io::OwnedHandle, FileId), Open> {
    use std::os::windows::io::AsHandle;
    let mut parts = dir_parts.iter();
    let mut cur_owned = match parts.next() {
        Some(first) => Some(open_safe_dir(root, first)?),
        None => None,
    };
    if let Some(dir) = cur_owned.as_mut() {
        for part in parts {
            *dir = open_safe_dir(dir.as_handle(), part)?;
        }
    }
    before_leaf();
    let parent = cur_owned.as_ref().map_or(root, AsHandle::as_handle);
    let leaf = nt_open_component(
        parent,
        leaf_units,
        desired_access,
        FILE_OPEN_REPARSE_POINT | FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
    )?;
    let id = validate_leaf_handle(&leaf)?;
    Ok((leaf, id))
}

#[cfg(windows)]
fn open_safe_dir(
    parent: std::os::windows::io::BorrowedHandle<'_>,
    part: &[u16],
) -> Result<std::os::windows::io::OwnedHandle, Open> {
    use std::os::windows::io::AsHandle;
    let dir = nt_open_component(
        parent,
        part,
        FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_OPEN_REPARSE_POINT | FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
    )?;
    let info = handle_id(dir.as_handle())?;
    if info.file_attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
        != FILE_ATTRIBUTE_DIRECTORY
    {
        return Err(Open::Io(
            "a Cline transcript traverses a symlink or reparse point".to_owned(),
        ));
    }
    Ok(dir)
}

#[cfg(windows)]
pub(super) fn validate_leaf_handle(
    handle: &std::os::windows::io::OwnedHandle,
) -> Result<FileId, Open> {
    use std::os::windows::io::{AsHandle, AsRawHandle};
    // SAFETY: `handle` owns a live Windows handle for the duration of `GetFileType`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- Win32 GetFileType verifies disk-backed file type before reading
    let file_type = unsafe { GetFileType(handle.as_raw_handle()) };
    let id = handle_id(handle.as_handle())?;
    if file_type != FILE_TYPE_DISK
        || id.file_attributes
            & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE)
            != 0
    {
        return Err(Open::Io(
            "a Cline transcript is not a regular file".to_owned(),
        ));
    }
    Ok(id)
}

#[cfg(windows)]
fn handle_id(handle: std::os::windows::io::BorrowedHandle<'_>) -> Result<FileId, Open> {
    use std::os::windows::io::AsRawHandle;
    // SAFETY: `BorrowedHandle` guarantees the handle is valid and open for the call duration.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- I/O-safe BorrowedHandle passed to GetFileInformationByHandle
    unsafe { identity_from_raw_handle_err(handle.as_raw_handle()) }
}

#[cfg(windows)]
pub(super) fn nt_open_component(
    parent: std::os::windows::io::BorrowedHandle<'_>,
    name_units: &[u16],
    desired_access: u32,
    open_options: u32,
) -> Result<std::os::windows::io::OwnedHandle, Open> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    let byte_len = u16::try_from(name_units.len().saturating_mul(2))
        .map_err(|_| io_open("component name is too long"))?;
    let name = UnicodeString {
        length: byte_len,
        maximum_length: byte_len,
        buffer: name_units.as_ptr(),
    };
    let oa = ObjectAttributes {
        length: core::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: parent.as_raw_handle(),
        object_name: &raw const name,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: core::ptr::null(),
        security_quality_of_service: core::ptr::null(),
    };
    let mut iosb = IoStatusBlock::default();
    let mut raw_handle = core::ptr::null_mut();
    // SAFETY: `raw_handle`, `oa` (referencing live `parent` and `name_units`) and `iosb` are valid for the synchronous `NtOpenFile` syscall.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- Win32 NtOpenFile opens one handle-relative component with FILE_OPEN_REPARSE_POINT
    let status = unsafe {
        NtOpenFile(
            &raw mut raw_handle,
            desired_access,
            &raw const oa,
            &raw mut iosb,
            FILE_SHARE_ALL,
            open_options,
        )
    };
    if status < 0 {
        // SAFETY: `status` is a negative NTSTATUS code returned by `NtOpenFile`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- maps NTSTATUS failure code via ntdll RtlNtStatusToDosError
        let dos = unsafe { RtlNtStatusToDosError(status) };
        return Err(io_open(io::Error::from_raw_os_error(dos as i32)));
    }
    // SAFETY: `NtOpenFile` succeeded (`status >= 0`) and wrote a fresh kernel handle into `raw_handle`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- wraps new NT handle immediately in OwnedHandle RAII
    Ok(unsafe { OwnedHandle::from_raw_handle(raw_handle) })
}

#[cfg(windows)]
/// Reads Windows file identity (`FileId`) from a raw file handle, returning `None` if `GetFileInformationByHandle` fails.
///
/// # Safety
/// `handle` must be null or a valid open Windows handle for the duration of this call.
pub(super) unsafe fn identity_from_raw_handle(handle: *mut core::ffi::c_void) -> Option<FileId> {
    let mut info = ByHandleFileInfo::default();
    // SAFETY: Caller guarantees `handle` is null or valid; `info` is stack-allocated for `GetFileInformationByHandle`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- Win32 GetFileInformationByHandle reads volume serial and file index (std MetadataExt lacks them on stable Rust)
    let ok = unsafe { GetFileInformationByHandle(handle, &raw mut info) };
    if ok == 0 {
        return None;
    }
    Some(FileId {
        volume_serial_number: info.volume_serial_number,
        file_index_high: info.file_index_high,
        file_index_low: info.file_index_low,
        file_attributes: info.file_attributes,
        creation_time: info.creation_time,
        last_write_time: info.last_write_time,
        file_size_high: info.file_size_high,
        file_size_low: info.file_size_low,
    })
}

#[cfg(windows)]
/// Maps `identity_from_raw_handle` failure on an invalid handle to `Open::Io`.
///
/// # Safety
/// `handle` must be null or a valid open Windows handle for the duration of this call.
pub(super) unsafe fn identity_from_raw_handle_err(
    handle: *mut core::ffi::c_void,
) -> Result<FileId, Open> {
    // SAFETY: Caller guarantees `handle` satisfies `identity_from_raw_handle`'s contract.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage -- delegates to Win32 GetFileInformationByHandle wrapper on caller-verified handle
    let Some(id) = (unsafe { identity_from_raw_handle(handle) }) else {
        return Err(io_open(io::Error::last_os_error()));
    };
    Ok(id)
}

#[cfg(not(any(unix, windows)))]
#[derive(PartialEq, Eq)]
struct FileId {
    len: u64,
    modified: Option<SystemTime>,
}

#[cfg(not(any(unix, windows)))]
fn meta_id(meta: &fs::Metadata) -> FileId {
    FileId {
        len: meta.len(),
        modified: meta.modified().ok(),
    }
}

/// Why a zstd frame header could not be read: a file that ends before the magic
/// number is not zstd, but one whose read fails is unreadable.
fn header_error(e: FrameDecoderError) -> Open {
    use ReadFrameHeaderError::{BadMagicNumber, MagicNumberReadError};
    let FrameDecoderError::ReadFrameHeaderError(e) = e else {
        return Open::Io(ZSTD_HEADER.to_owned());
    };
    match e {
        BadMagicNumber(_) => Open::NotZstd,
        MagicNumberReadError(e) if e.kind() == io::ErrorKind::UnexpectedEof => Open::NotZstd,
        _ => Open::Io(ZSTD_HEADER.to_owned()),
    }
}

/// Decodes a compressed transcript and fails, rather than stopping quietly, on a bad
/// checksum or anything after the frame.
///
/// shortcut: reads one zstd frame, as Codex writes one per rollout (all 203 on one
/// machine had one, 13 November 2026); a file with more frames counts as unreadable
/// after its first. Decoding each frame in turn would be the upgrade.
struct OneFrame(StreamingDecoder<BufReader<File>, FrameDecoder>);

impl Read for OneFrame {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        if n == 0 && !buf.is_empty() {
            let frame = &self.0.decoder;
            if let Some(sum) = frame.get_checksum_from_data()
                && frame.get_calculated_checksum() != Some(sum)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "zstd checksum mismatch",
                ));
            }
            if !self.0.get_mut().fill_buf()?.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "data after the zstd frame",
                ));
            }
        }
        Ok(n)
    }
}

impl Lines {
    pub(crate) fn new(reader: Box<dyn BufRead>) -> Self {
        Self::with_cap(reader, MAX_LINE)
    }

    pub(crate) fn with_cap(reader: Box<dyn BufRead>, cap: u64) -> Self {
        Lines {
            reader,
            buf: Vec::new(),
            cap,
            over_long: 0,
        }
    }

    /// The next line of at most `self.cap` bytes before its newline, skipping and
    /// counting longer ones.
    pub(crate) fn next_line(&mut self) -> io::Result<Option<Cow<'_, str>>> {
        loop {
            self.buf.clear();
            let n = (&mut self.reader)
                .take(self.cap)
                .read_until(b'\n', &mut self.buf)?;
            if n == 0 {
                return Ok(None);
            }
            if n as u64 == self.cap && self.buf.last() != Some(&b'\n') {
                // The cap was reached: the line is longer only if more of it follows.
                match self.reader.fill_buf()?.first() {
                    None => {}
                    Some(b'\n') => self.reader.consume(1),
                    Some(_) => {
                        self.reader.skip_until(b'\n')?;
                        self.over_long += 1;
                        self.buf = Vec::new();
                        continue;
                    }
                }
            }
            return Ok(Some(String::from_utf8_lossy(&self.buf)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_time_does_not_read_plain_json_from_a_zst_path() {
        let fake_zst =
            std::env::temp_dir().join(format!("bs-first-time-{}.jsonl.zst", std::process::id()));
        fs::write(&fake_zst, "{\"timestamp\":\"2026-01-01T00:00:00Z\"}\n").unwrap();
        let found = first_time(&fake_zst);
        let _ = fs::remove_file(&fake_zst);
        assert!(found.is_none());
    }
}
