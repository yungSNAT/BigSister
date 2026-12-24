//! Bounded parallel preparation pipeline and synthetic root scanners.

use std::any::Any;
use std::collections::{BTreeMap, HashSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};

use super::feed::{Earlier, Feed, Window, scan_file};
use super::files::read_error;
use super::prep::{
    MAX_PREP_EVENTS, MAX_PREP_RAW_BYTES, PrepBuffers, PrepareOpts, PreparedFile, Transcript,
    open_for_agent, prepare_file_with_bufs, record_open_error,
};
use super::prune::CompactId;
use super::{Agent, Detector, LineHints, Prefilter, RootStats, Session};

/// Files prepared in parallel per batch, bounding peak memory on large corpora.
const PARALLEL_BATCH: usize = 16;
/// Maximum concurrent preparation workers to curb allocator contention and per-thread buffers.
const MAX_PREP_WORKERS: usize = 8;

fn scan_path(
    path: &Path,
    window: &Window<'_>,
    dets: &mut [&mut (dyn Detector + 'static)],
    active: &[usize],
    st: &mut RootStats,
    earlier: &mut Earlier,
) {
    match open_for_agent(&st.root, path, st.agent) {
        Ok(transcript) => {
            st.files += 1;
            if let Err(e) = scan_file(transcript, path, window, dets, active, st, earlier) {
                st.count_unreadable(read_error(&e));
            }
        }
        Err(err) => record_open_error(st, &err),
    }
}

/// Reads each of `files`, a root's transcripts.
pub(super) fn scan_files(
    files: Vec<PathBuf>,
    window: &Window<'_>,
    dets: &mut [&mut (dyn Detector + 'static)],
    active: &[usize],
    st: &mut RootStats,
    earlier: &mut Earlier,
) {
    scan_files_with_budget(
        files,
        window,
        dets,
        active,
        st,
        earlier,
        MAX_PREP_EVENTS,
        MAX_PREP_RAW_BYTES,
    );
}

fn detector_masks(
    agent: Agent,
    dets: &[&mut (dyn Detector + 'static)],
    active: &[usize],
) -> (u64, u64) {
    let probe = Session {
        agent,
        subagent: false,
    };
    let (mut hints_skip_raw, mut api_request) = (0u64, 0u64);
    for (slot, &i) in active.iter().enumerate() {
        if dets[i].hints_skip_raw(&probe, LineHints::default()) {
            hints_skip_raw |= 1u64 << slot;
        }
        if dets[i].needs_api_request() {
            api_request |= 1u64 << slot;
        }
    }
    (hints_skip_raw, api_request)
}

#[expect(
    clippy::too_many_arguments,
    reason = "testable memory budget for parallel prep"
)]
pub(super) fn scan_files_with_budget(
    files: Vec<PathBuf>,
    window: &Window<'_>,
    dets: &mut [&mut (dyn Detector + 'static)],
    active: &[usize],
    st: &mut RootStats,
    earlier: &mut Earlier,
    max_events: usize,
    max_raw_bytes: usize,
) {
    if !active.iter().any(|&i| dets[i].scans_whole_file()) {
        for path in files {
            scan_path(&path, window, dets, active, st, earlier);
        }
        return;
    }
    let prefilters: Option<Vec<Prefilter>> = (active.len() <= 64)
        .then(|| active.iter().map(|&i| dets[i].prefilter()).collect())
        .flatten();
    let claude_bits: Option<Vec<(u64, u64)>> = (st.agent == Agent::Claude && prefilters.is_some())
        .then(|| active.iter().map(|&i| dets[i].claude_scan_bits()).collect())
        .flatten();
    let (hints_skip_raw_mask, api_request_mask) = if prefilters.is_some() {
        detector_masks(st.agent, dets, active)
    } else {
        (0, 0)
    };
    let allow_claude_pruning =
        st.agent == Agent::Claude && active.iter().all(|&i| dets[i].allows_claude_pruning());
    let root = st.root.clone();
    let hierarchy = st.antigravity_hierarchy.clone();
    let opts = PrepareOpts {
        agent: st.agent,
        root: &root,
        prefilters: prefilters.as_deref(),
        claude_bits: claude_bits.as_deref(),
        hints_skip_raw_mask,
        api_request_mask,
        allow_claude_pruning,
        prices: window.prices,
        max_events,
        max_raw_bytes,
        antigravity_hierarchy: hierarchy.as_ref(),
    };
    run_parallel_chunks(&files, &opts, window, dets, active, st, earlier);
}

fn recycle_buffers(file: PreparedFile) -> PrepBuffers {
    match file {
        PreparedFile::Ready(r) => PrepBuffers {
            raw_buf: r.raw_buf,
            slim: r.slim,
            events: r.events,
        },
        _ => PrepBuffers::default(),
    }
}

pub(super) struct ApplyCtx<'a, 'd> {
    pub(super) window: &'a Window<'a>,
    pub(super) dets: &'a mut [&'d mut (dyn Detector + 'static)],
    pub(super) active: &'a [usize],
    pub(super) st: &'a mut RootStats,
    pub(super) earlier: &'a mut Earlier,
    pub(super) uuids: HashSet<CompactId>,
    pub(super) replies: HashSet<CompactId>,
}

impl ApplyCtx<'_, '_> {
    fn apply(&mut self, path: &Path, file: &PreparedFile) {
        let ready = match file {
            PreparedFile::OpenErr(err) => {
                record_open_error(self.st, err);
                return;
            }
            PreparedFile::Empty(over_long) => {
                self.st.files += 1;
                self.st.bad_lines += over_long;
                return;
            }
            PreparedFile::TooLarge => {
                scan_path(
                    path,
                    self.window,
                    self.dets,
                    self.active,
                    self.st,
                    self.earlier,
                );
                return;
            }
            PreparedFile::Ready(ready) => ready,
        };
        self.st.files += 1;
        self.st.bad_lines += ready.bad_lines;
        let session = ready.session;
        for &i in self.active {
            self.dets[i].begin(&session);
        }
        let mut feed = Feed::with_scratch(
            session,
            self.window,
            self.earlier,
            self.dets,
            self.active,
            self.st,
            std::mem::take(&mut self.uuids),
            std::mem::take(&mut self.replies),
        );
        feed.set_skip_api_request_detectors(!ready.has_api_request);
        for event in &ready.events {
            feed.apply_event(event, &ready.raw_buf, &ready.slim);
        }
        let (mut uuids, mut replies) = feed.finish(0, ready.read_err.as_deref());
        self.earlier
            .extend_drain(session.agent, path, &mut uuids, &mut replies);
        self.uuids = uuids;
        self.replies = replies;
    }

    fn run_sequential(&mut self, files: &[PathBuf], opts: &PrepareOpts<'_>) {
        let mut bufs = PrepBuffers::default();
        for path in files {
            let ready = prepare_file_with_bufs(path, opts, bufs);
            self.apply(path, &ready);
            bufs = recycle_buffers(ready);
        }
    }

    fn drain_ready(
        &mut self,
        files: &[PathBuf],
        pending: &mut BTreeMap<usize, PreparedFile>,
        next_apply: &mut usize,
        next_submit: &mut usize,
        work_tx: &mpsc::Sender<(usize, PrepBuffers)>,
    ) {
        while let Some(ready) = pending.remove(next_apply) {
            self.apply(&files[*next_apply], &ready);
            let bufs = recycle_buffers(ready);
            *next_apply += 1;
            if *next_submit < files.len() {
                let _ = work_tx.send((*next_submit, bufs));
                *next_submit += 1;
            }
        }
    }
}

fn run_parallel_chunks(
    files: &[PathBuf],
    opts: &PrepareOpts<'_>,
    window: &Window<'_>,
    dets: &mut [&mut (dyn Detector + 'static)],
    active: &[usize],
    st: &mut RootStats,
    earlier: &mut Earlier,
) {
    let mut ctx = ApplyCtx {
        window,
        dets,
        active,
        st,
        earlier,
        uuids: HashSet::new(),
        replies: HashSet::new(),
    };
    let workers = rayon::current_num_threads()
        .min(files.len().min(PARALLEL_BATCH))
        .min(MAX_PREP_WORKERS);
    if files.len() <= 1 || rayon::current_thread_index().is_some() || workers <= 1 {
        ctx.run_sequential(files, opts);
        return;
    }
    run_pipeline_with(files, &mut ctx, workers, |path, bufs| {
        prepare_file_with_bufs(path, opts, bufs)
    });
}

type WorkerOutcome = (usize, Result<PreparedFile, Box<dyn Any + Send>>);

pub(super) fn run_pipeline_with<F>(
    files: &[PathBuf],
    ctx: &mut ApplyCtx<'_, '_>,
    workers: usize,
    prepare: F,
) where
    F: Fn(&Path, PrepBuffers) -> PreparedFile + Sync,
{
    let window_size = files.len().min(PARALLEL_BATCH);
    let (work_tx, work_rx) = mpsc::channel::<(usize, PrepBuffers)>();
    let (done_tx, done_rx) = mpsc::channel::<WorkerOutcome>();
    let work_rx = Mutex::new(work_rx);
    let mut next_submit = 0usize;
    for i in 0..window_size {
        let _ = work_tx.send((i, PrepBuffers::default()));
        next_submit = i + 1;
    }
    let mut worker_panic = None;
    rayon::in_place_scope(|s| {
        // Move `work_tx` into the scope closure so unwinding drops it before
        // `in_place_scope` waits for workers blocked on `rx.recv()`.
        let work_tx = work_tx;
        for _ in 0..workers {
            let (tx, rx, prep) = (done_tx.clone(), &work_rx, &prepare);
            s.spawn(move |_| worker_loop(files, prep, rx, &tx));
        }
        drop(done_tx);
        let (mut pending, mut next_apply) = (BTreeMap::new(), 0usize);
        while next_apply < files.len() {
            let (idx, res) = done_rx.recv().expect("prep worker exited early");
            match res {
                Ok(file) => {
                    pending.insert(idx, file);
                    ctx.drain_ready(
                        files,
                        &mut pending,
                        &mut next_apply,
                        &mut next_submit,
                        &work_tx,
                    );
                }
                Err(err) => {
                    worker_panic = Some(err);
                    break;
                }
            }
        }
        drop(work_tx);
    });
    if let Some(err) = worker_panic {
        resume_unwind(err);
    }
}

fn worker_loop<F>(
    files: &[PathBuf],
    prepare: &F,
    rx: &Mutex<mpsc::Receiver<(usize, PrepBuffers)>>,
    tx: &mpsc::Sender<WorkerOutcome>,
) where
    F: Fn(&Path, PrepBuffers) -> PreparedFile + Sync,
{
    loop {
        let next = rx.lock().expect("work queue").recv();
        let Ok((idx, bufs)) = next else { break };
        let res = catch_unwind(AssertUnwindSafe(|| prepare(&files[idx], bufs)));
        let _ = tx.send((idx, res));
    }
}

/// Reads the OpenCode sessions in `root`'s `opencode.db`, each as one transcript. A
/// folder without the file holds none. A database that cannot be read, or whose
/// presence cannot be checked, counts as one unreadable file, with the reason the reader
/// gives, and none of its sessions are read.
pub(super) fn scan_opencode(
    root: &Path,
    window: &Window<'_>,
    dets: &mut [&mut (dyn Detector + 'static)],
    active: &[usize],
    st: &mut RootStats,
    earlier: &mut Earlier,
) {
    let db = root.join("opencode.db");
    if std::fs::metadata(&db).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return;
    }
    let sessions = match crate::opencode::read(&db, window.since) {
        Ok(sessions) => sessions,
        Err(reason) => {
            st.files += 1;
            st.count_unreadable(reason);
            return;
        }
    };
    for s in sessions {
        st.files += 1;
        // The first line says whether a subagent's session it is, as a Codex
        // transcript's first record does.
        let mut text =
            serde_json::json!({"type": "opencode_session", "subagent": s.subagent}).to_string();
        for line in s.lines {
            text.push('\n');
            text.push_str(&line);
        }
        let reader = Box::new(io::Cursor::new(text.into_bytes()));
        // An in-memory transcript cannot fail to read.
        let _ = scan_file(
            Transcript::new(reader, None),
            &db,
            window,
            dets,
            active,
            st,
            earlier,
        );
    }
}

/// Reads Copilot VS Code workspace chat-session exports under `root`.
pub(super) fn scan_copilot_vscode(
    root: &Path,
    window: &Window<'_>,
    dets: &mut [&mut (dyn Detector + 'static)],
    active: &[usize],
    st: &mut RootStats,
    earlier: &mut Earlier,
) {
    let items = crate::copilot_vscode::read_root(root)
        .into_iter()
        .map(|r| r.map(|s| (s.lines, s.skipped)))
        .collect();
    scan_synthetic_sessions(root, items, window, dets, active, st, earlier);
}

/// Reads Copilot App SQLite databases under `root` via read-only in-memory snapshots.
pub(super) fn scan_copilot_app(
    root: &Path,
    window: &Window<'_>,
    dets: &mut [&mut (dyn Detector + 'static)],
    active: &[usize],
    st: &mut RootStats,
    earlier: &mut Earlier,
) {
    let items = crate::copilot_app::read_root(root)
        .into_iter()
        .map(|r| r.map(|s| (s.lines, s.skipped)))
        .collect();
    scan_synthetic_sessions(root, items, window, dets, active, st, earlier);
}

/// Scans each session of each Hermes Agent or OpenClaw SQLite store under `root`, as
/// [`crate::hermes::read_root`] and [`crate::openclaw::read_root`] give them, as one
/// transcript. A store that cannot be read counts as one unreadable file, with the reason
/// the reader gives.
pub(super) fn scan_sqlite_stores(
    agent: Agent,
    root: &Path,
    window: &Window<'_>,
    dets: &mut [&mut (dyn Detector + 'static)],
    active: &[usize],
    st: &mut RootStats,
    earlier: &mut Earlier,
) {
    let stores = if agent == Agent::Hermes {
        crate::hermes::read_root(root, &mut earlier.hermes)
    } else {
        crate::openclaw::read_root(root)
    };
    let items = stores
        .into_iter()
        .flat_map(|(_, read)| match read {
            Ok(sessions) => sessions.into_iter().map(|lines| Ok((lines, 0))).collect(),
            Err(reason) => vec![Err(reason)],
        })
        .collect();
    scan_synthetic_sessions(root, items, window, dets, active, st, earlier);
}

fn scan_synthetic_sessions(
    root: &Path,
    items: Vec<Result<(Vec<String>, u64), String>>,
    window: &Window<'_>,
    dets: &mut [&mut (dyn Detector + 'static)],
    active: &[usize],
    st: &mut RootStats,
    earlier: &mut Earlier,
) {
    for item in items {
        st.files += 1;
        match item {
            Ok((lines, skipped)) => {
                st.bad_lines += skipped;
                let text = lines.join("\n");
                let reader = Box::new(io::Cursor::new(text.into_bytes()));
                let _ = scan_file(
                    Transcript::new(reader, None),
                    root,
                    window,
                    dets,
                    active,
                    st,
                    earlier,
                );
            }
            Err(reason) => st.count_unreadable(reason),
        }
    }
}
