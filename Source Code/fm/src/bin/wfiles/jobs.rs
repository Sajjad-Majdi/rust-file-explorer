//! The copy queue: every copy and move goes through one worker, in order. Before a job runs, its top-level targets
//! are checked: identical files (same size and time) are skipped without a question, the rest of the clashes
//! wait inside the job (Skip / Replace / Keep both) while every other item is copied first.
use fmcore::ops::{self, Conflict, Control, Progress};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Copy,
    Move,
    /// unpack an archive (all of it, or the items picked while browsing inside it)
    Extract,
    /// make a new archive
    Compress,
}

/// What an Extract / Compress job does (the archive engine runs it on the queue's worker).
#[derive(Clone, Debug)]
pub struct ArcJob {
    /// Extract: the archive. Compress: unused.
    pub archive: PathBuf,
    /// Compress: the files and folders to pack.
    pub sources: Vec<PathBuf>,
    /// Extract: the folder the new folder goes into (or the items, with `here`). Compress: the new archive file.
    pub out: PathBuf,
    /// Extract: the new folder's name ("Extract to"), or the name used when `here` meets a clash.
    pub stem: String,
    pub here: bool,
    /// Extract: only these inside paths (None = all), written from inside folder `strip` down.
    pub select: Option<Vec<String>>,
    pub strip: String,
    pub password: Option<String>,
    pub create: Option<fmcore::archive::CreateOpts>,
    /// Compress: cut the new archive into volumes of this many bytes (name.7z.001, .002 ...)
    pub split: Option<u64>,
}

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Waiting,
    Running,
    /// clashes need an answer (the other items are done)
    Asking,
    Done,
    Failed(String),
    Cancelled,
    Undone,
}

#[derive(Clone, Debug)]
pub struct Clash {
    pub src: PathBuf,
    pub target: PathBuf,
    pub src_size: u64,
    pub src_time: u64,
    pub dst_size: u64,
    pub dst_time: u64,
    pub choice: Option<Conflict>,
}

#[derive(Clone)]
pub struct Job {
    pub id: u64,
    pub kind: Kind,
    pub srcs: Vec<PathBuf>,
    pub dest: PathBuf,
    pub state: State,
    pub done: u64,
    pub total: u64,
    pub files_done: u64,
    pub files_total: u64,
    pub speed: f64,
    pub eta: Option<u64>,
    pub ctl: Control,
    pub clashes: Vec<Clash>,
    pub same_for_rest: bool,
    pub journal: Vec<u64>,
    pub identical: usize,
    pub errors: Vec<String>,
    pub results: Vec<PathBuf>,
    pub started: Option<Instant>,
    /// Extract / Compress: what to do
    pub arc: Option<ArcJob>,
    /// the job stopped for a password: Some(false) = none was given, Some(true) = the one given is wrong
    pub need_pw: Option<bool>,
    /// Extract: names that had to change on disk (inside path -> name used)
    pub renamed: usize,
}

impl Job {
    pub fn title(&self) -> String {
        let n = self.srcs.len();
        if let Some(a) = &self.arc {
            let done = matches!(self.state, State::Done | State::Undone);
            return match self.kind {
                Kind::Compress => format!("{} {}", if done { "Compressed into" } else { "Compressing into" }, fmcore::archive::file_name(&a.out)),
                _ => format!("{} {}", if done { "Extracted" } else { "Extracting" }, fmcore::archive::file_name(&a.archive)),
            };
        }
        let verb = match (self.kind, &self.state) {
            (Kind::Copy, State::Done | State::Undone) => "Copied",
            (Kind::Move, State::Done | State::Undone) => "Moved",
            (Kind::Copy, _) => "Copying",
            (Kind::Move, _) => "Moving",
            (_, _) => "Working on",
        };
        format!("{verb} {n} item{}", if n == 1 { "" } else { "s" })
    }
    pub fn paused(&self) -> bool {
        self.ctl.pause.load(Relaxed)
    }
    pub fn active(&self) -> bool {
        matches!(self.state, State::Waiting | State::Running | State::Asking)
    }
    pub fn open_clashes(&self) -> usize {
        self.clashes.iter().filter(|c| c.choice.is_none()).count()
    }
}

#[derive(Default)]
pub struct Queue {
    pub jobs: Vec<Job>,
    next: u64,
}

pub type Shared = Arc<(Mutex<Queue>, Condvar)>;

pub fn new_queue() -> Shared {
    Arc::new((Mutex::new(Queue::default()), Condvar::new()))
}

/// Add a job; `notify` is called (from the worker) on every change so the window repaints.
pub fn add(q: &Shared, kind: Kind, srcs: Vec<PathBuf>, dest: PathBuf) -> u64 {
    add_inner(q, kind, srcs, dest, None)
}

fn add_inner(q: &Shared, kind: Kind, srcs: Vec<PathBuf>, dest: PathBuf, arc: Option<ArcJob>) -> u64 {
    let (m, cv) = &**q;
    let mut g = m.lock().unwrap();
    g.next += 1;
    let id = g.next;
    g.jobs.push(Job {
        id,
        kind,
        srcs,
        dest,
        state: State::Waiting,
        done: 0,
        total: 0,
        files_done: 0,
        files_total: 0,
        speed: 0.0,
        eta: None,
        ctl: Control::default(),
        clashes: vec![],
        same_for_rest: true,
        journal: vec![],
        identical: 0,
        errors: vec![],
        results: vec![],
        started: None,
        arc,
        need_pw: None,
        renamed: 0,
    });
    cv.notify_all();
    id
}

/// Add an Extract or Compress job atomically (so the worker never sees `arc: None`).
pub fn add_arc(q: &Shared, kind: Kind, a: ArcJob) -> u64 {
    let srcs = if kind == Kind::Compress { a.sources.clone() } else { vec![a.archive.clone()] };
    let dest = if kind == Kind::Compress { a.out.parent().map(Path::to_path_buf).unwrap_or_default() } else { a.out.clone() };
    add_inner(q, kind, srcs, dest, Some(a))
}

/// Answer a clash. `all` = use the same choice for the other open clashes of the job.
pub fn decide(q: &Shared, job: u64, idx: usize, choice: Conflict, all: bool) {
    let (m, cv) = &**q;
    let mut g = m.lock().unwrap();
    if let Some(j) = g.jobs.iter_mut().find(|j| j.id == job) {
        if all {
            for c in j.clashes.iter_mut().filter(|c| c.choice.is_none()) {
                c.choice = Some(choice);
            }
        } else if let Some(c) = j.clashes.iter_mut().filter(|c| c.choice.is_none()).nth(idx) {
            c.choice = Some(choice);
        }
    }
    cv.notify_all();
}

pub fn cancel(q: &Shared, job: u64) {
    let (m, cv) = &**q;
    let mut g = m.lock().unwrap();
    if let Some(j) = g.jobs.iter_mut().find(|j| j.id == job) {
        j.ctl.cancel.store(true, Relaxed);
        j.ctl.pause.store(false, Relaxed);
        if j.state == State::Waiting || j.state == State::Asking {
            j.state = State::Cancelled;
        }
    }
    cv.notify_all();
}

pub fn toggle_pause(q: &Shared, job: Option<u64>) {
    let (m, cv) = &**q;
    let mut g = m.lock().unwrap();
    let all_paused = g.jobs.iter().filter(|j| j.active()).all(|j| j.paused());
    for j in g.jobs.iter_mut().filter(|j| job.is_none_or(|id| j.id == id)) {
        let v = if job.is_none() { !all_paused } else { !j.paused() };
        j.ctl.pause.store(v, Relaxed);
    }
    cv.notify_all();
}

/// Undo a finished job when its journal entries are still the newest ones.
pub fn undo(q: &Shared, job: u64) -> Result<String, String> {
    let (m, _) = &**q;
    let ids = {
        let g = m.lock().unwrap();
        let j = g.jobs.iter().find(|j| j.id == job).ok_or("no such job")?;
        if j.state != State::Done {
            return Err("only a finished job can be undone".into());
        }
        j.journal.clone()
    };
    let log = fmcore::journal::load();
    let newest: Vec<u64> = log.iter().rev().take(ids.len()).map(|o| o.id).collect();
    let mut want = ids.clone();
    want.reverse();
    if ids.is_empty() || newest != want {
        return Err("newer changes came after this one; undo them first (Ctrl+Z)".into());
    }
    let mut last = String::new();
    for _ in &ids {
        last = fmcore::journal::undo_last()?.summary();
    }
    let mut g = m.lock().unwrap();
    if let Some(j) = g.jobs.iter_mut().find(|j| j.id == job) {
        j.state = State::Undone;
    }
    Ok(last)
}

fn same_file(a: &Path, b: &Path) -> Option<(bool, u64, u64, u64, u64)> {
    let ma = std::fs::metadata(a).ok()?;
    let mb = std::fs::metadata(b).ok()?;
    let ft = |m: &std::fs::Metadata| m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    let (ta, tb) = (ft(&ma), ft(&mb));
    // same size and the exact same time (a copy keeps it) = the same file; within 2 s (FAT keeps 2 s steps) only
    // when the bytes match too, so two different files saved in the same second are never skipped silently
    let exact = ma.modified().ok() == mb.modified().ok();
    let same_bytes = || ma.len() <= 64 << 20 && std::fs::read(a).ok().zip(std::fs::read(b).ok()).map(|(x, y)| x == y).unwrap_or(false);
    let identical = ma.is_file() && mb.is_file() && ma.len() == mb.len() && (exact || (ta.abs_diff(tb) <= 2 && same_bytes()));
    let to_ft = |s: u64| fmcore::util::unix_ft(s as i64);
    Some((identical, ma.len(), to_ft(ta), mb.len(), to_ft(tb)))
}

/// Start the worker thread. `notify()` runs after every visible change.
pub fn start(q: Shared, notify: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let _com = fmcore::util::com();
        loop {
            // next waiting job
            let job = {
                let (m, cv) = &*q;
                let mut g = m.lock().unwrap();
                loop {
                    if let Some(j) = g.jobs.iter_mut().find(|j| j.state == State::Waiting) {
                        j.state = State::Running;
                        j.started = Some(Instant::now());
                        break j.clone();
                    }
                    g = cv.wait(g).unwrap();
                }
            };
            notify();
            run_job(&q, job, &notify);
            notify();
        }
    });
}

fn set<F: FnOnce(&mut Job)>(q: &Shared, id: u64, f: F) {
    let (m, _) = &**q;
    let mut g = m.lock().unwrap();
    if let Some(j) = g.jobs.iter_mut().find(|j| j.id == id) {
        f(j);
    }
}

/// Extract / Compress on a helper thread; this worker copies its progress into the job (and repaints) meanwhile.
fn run_arc(q: &Shared, job: Job, notify: &impl Fn()) {
    use fmcore::archive::{Error, Opts, Progress as AP};
    let id = job.id;
    let a = job.arc.clone().unwrap();
    let prog = Arc::new(Mutex::new(AP::default()));
    let p2 = prog.clone();
    let opts = Opts { password: a.password.clone(), cancel: job.ctl.cancel.clone(), progress: Some(Arc::new(move |p: &AP| *p2.lock().unwrap() = p.clone())) };
    let kind = job.kind;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = if kind == Kind::Compress {
            let co = a.create.clone().unwrap_or(fmcore::archive::CreateOpts { format: fmcore::archive::CreateFormat::Zip, level: 6, password: None, encrypt_names: false });
            fmcore::archive::create(&a.sources, &a.out, &co, &opts).and_then(|out| match a.split {
                Some(size) => fmcore::zip::split_into_volumes(&out, size).map_err(fmcore::archive::Error::Io).map(|parts| {
                    let first = parts.first().cloned().unwrap_or_else(|| out.clone());
                    let jid = fmcore::zip::record_created("zip", parts);
                    (first, fmcore::archive::Report::default(), jid)
                }),
                None => {
                    let jid = fmcore::zip::record_created("zip", vec![out.clone()]);
                    Ok((out, fmcore::archive::Report::default(), jid))
                }
            })
        } else {
            fmcore::zip::extract_engine(&a.archive, &a.out, &a.stem, a.here, a.select.as_deref(), &a.strip, &opts).map(|(out, _, rep, jid)| (out, rep, jid))
        };
        let _ = tx.send(r);
    });
    let t0 = Instant::now();
    let r = loop {
        match rx.recv_timeout(std::time::Duration::from_millis(120)) {
            Ok(r) => break r,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let p = prog.lock().unwrap().clone();
                set(q, id, |j| {
                    j.done = p.done;
                    j.total = p.total.max(p.done);
                    let s = t0.elapsed().as_secs_f64();
                    j.speed = if s > 0.5 { p.done as f64 / s } else { 0.0 };
                    j.eta = (j.speed > 0.0 && j.total > j.done).then(|| ((j.total - j.done) as f64 / j.speed) as u64);
                });
                notify();
            }
            Err(_) => break Err(Error::Other("the archive worker stopped".into())),
        }
    };
    // a job quicker than one poll still shows its size (the last progress the engine reported)
    let last = prog.lock().unwrap().clone();
    set(q, id, |j| match r {
        Ok((out, rep, jid)) => {
            j.total = j.total.max(last.total).max(last.done);
            j.done = j.total;
            j.results = vec![out];
            if jid != 0 {
                j.journal = vec![jid];
            }
            j.errors = rep.failed.iter().map(|(p, why)| format!("{p}: {why}")).collect();
            j.renamed = rep.renamed.len();
            j.state = State::Done;
        }
        Err(Error::Cancelled) => j.state = State::Cancelled,
        Err(Error::NeedPassword) => {
            j.need_pw = Some(false);
            j.state = State::Failed("password".into());
        }
        Err(Error::WrongPassword) => {
            j.need_pw = Some(true);
            j.state = State::Failed("password".into());
        }
        Err(e) => j.state = State::Failed(crate::arcview::say(&e)),
    });
}

/// Smoothed transfer-rate tracker for a phone copy. Ignores pre-copy scanning/measuring (`!started`) and paused
/// intervals so only active transfer time counts toward displayed speed and ETA.
#[derive(Default)]
struct PhoneRate {
    xfer_start: Option<std::time::Duration>,
    paused_since: Option<std::time::Duration>,
    paused_total: std::time::Duration,
    last_active: std::time::Duration,
    last_done: u64,
    speed: f64,
}

impl PhoneRate {
    fn sample(&mut self, now: std::time::Duration, started: bool, paused: bool, done: u64, total: u64) -> (f64, Option<u64>) {
        if !started {
            return (0.0, None);
        }
        let xfer_start = *self.xfer_start.get_or_insert(now);
        if paused {
            self.paused_since.get_or_insert(now);
            return (self.speed, None);
        }
        if let Some(ps) = self.paused_since.take() {
            self.paused_total += now.saturating_sub(ps);
        }
        let active = now.saturating_sub(xfer_start).saturating_sub(self.paused_total);
        let dt = active.saturating_sub(self.last_active).as_secs_f64();
        if dt >= 0.25 && done > self.last_done {
            let inst = (done - self.last_done) as f64 / dt;
            self.speed = if self.speed == 0.0 { inst } else { self.speed * 0.75 + inst * 0.25 };
            self.last_active = active;
            self.last_done = done;
        } else if self.speed == 0.0 && active.as_secs_f64() > 0.5 && done > 0 {
            self.speed = done as f64 / active.as_secs_f64();
        }
        let eta = (self.speed > 1.0 && total > done).then(|| ((total - done) as f64 / self.speed) as u64);
        (self.speed, eta)
    }
}

/// A copy from or to a phone, on a helper thread; this worker copies its progress into the job meanwhile. Nothing
/// is ever moved off a phone or overwritten.
fn run_phone(q: &Shared, job: Job, notify: &impl Fn()) {
    let id = job.id;
    let live = fmcore::phone::Live { cancel: job.ctl.cancel.clone(), pause: job.ctl.pause.clone(), ..Default::default() };
    set(q, id, |j| j.kind = Kind::Copy);
    let (srcs, dest, l2) = (job.srcs.clone(), job.dest.clone(), live.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(fmcore::phone::copy(&srcs, &dest, &l2));
    });
    let t0 = Instant::now();
    let mut rate = PhoneRate::default();
    let r = loop {
        match rx.recv_timeout(std::time::Duration::from_millis(150)) {
            Ok(r) => break r,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let started = live.started.load(Relaxed);
                let paused = live.pause.load(Relaxed);
                let part = live.part();
                let now = t0.elapsed();
                set(q, id, |j| {
                    j.total = live.bytes.load(Relaxed);
                    j.done = if started { (j.total as f64 * part) as u64 } else { 0 };
                    j.files_total = live.files.load(Relaxed);
                    j.files_done = if started { (j.files_total as f64 * part) as u64 } else { 0 };
                    let (sp, eta) = rate.sample(now, started, paused, j.done, j.total);
                    j.speed = sp;
                    j.eta = eta;
                });
                notify();
            }
            Err(_) => break Err("the copy stopped".into()),
        }
    };
    set(q, id, |j| {
        j.total = live.bytes.load(Relaxed);
        j.eta = None;
        match r {
            Ok(rep) => {
                j.state = if rep.cancelled {
                    State::Cancelled
                } else if !rep.errors.is_empty() && rep.results.is_empty() {
                    State::Failed(rep.errors[0].clone())
                } else {
                    j.done = j.total;
                    j.files_total = live.files.load(Relaxed);
                    j.files_done = j.files_total;
                    State::Done
                };
                j.errors = rep.errors;
                j.results = rep.results;
            }
            Err(e) => j.state = State::Failed(e),
        }
    });
}

fn run_job(q: &Shared, job: Job, notify: &impl Fn()) {
    if job.arc.is_some() {
        return run_arc(q, job, notify);
    }
    if fmcore::phone::is(&job.dest) || job.srcs.iter().any(|s| fmcore::phone::is(s)) {
        return run_phone(q, job, notify);
    }
    let id = job.id;
    let dest = job.dest.clone();
    // 1. find clashes
    let mut plain = vec![];
    let mut clashes = vec![];
    let mut identical = 0;
    let mut total = 0u64;
    for s in &job.srcs {
        let Some(name) = s.file_name() else { continue };
        let t = dest.join(name);
        let same_place = fmcore::util::path_eq(s, &t);
        if same_place && job.kind == Kind::Move {
            identical += 1;
            continue;
        }
        if same_place {
            // copy into its own folder: always a second copy next to it
            clashes.push(Clash { src: s.clone(), target: t, src_size: 0, src_time: 0, dst_size: 0, dst_time: 0, choice: Some(Conflict::KeepBoth) });
            total += ops::tree_size(s).0;
            continue;
        }
        if fmcore::journal::exists(&t) {
            match same_file(s, &t) {
                Some((true, ..)) => {
                    identical += 1;
                    continue;
                }
                Some((false, ss, st, ds, dt)) => {
                    total += ops::tree_size(s).0;
                    clashes.push(Clash { src: s.clone(), target: t, src_size: ss, src_time: st, dst_size: ds, dst_time: dt, choice: None });
                    continue;
                }
                None => {}
            }
        }
        if job.kind == Kind::Copy || !fmcore::util::same_volume(s, &dest) {
            total += ops::tree_size(s).0;
        }
        plain.push(s.clone());
    }
    set(q, id, |j| {
        j.total = total;
        j.identical = identical;
        j.clashes = clashes.clone();
    });
    notify();
    let mut base = 0u64;
    let mut t_last = Instant::now();
    let mut done_last = 0u64;
    let mut speed = 0.0f64;
    let mut run_part = |srcs: &[PathBuf], policy: Conflict| -> Result<ops::Report, String> {
        let ctl = job.ctl.clone();
        let mut on = |p: &Progress| {
            let done = base + p.bytes_done;
            let dt = t_last.elapsed().as_secs_f64();
            if dt > 0.25 {
                let inst = (done.saturating_sub(done_last)) as f64 / dt;
                speed = if speed == 0.0 { inst } else { speed * 0.85 + inst * 0.15 };
                t_last = Instant::now();
                done_last = done;
            }
            let sp = speed;
            set(q, id, |j| {
                j.done = done.min(j.total.max(done));
                j.files_done = p.files_done;
                j.files_total = p.files_total;
                j.speed = sp;
                j.eta = if sp > 1.0 { Some((j.total.saturating_sub(done) as f64 / sp) as u64) } else { None };
            });
            notify();
        };
        let r = match job.kind {
            Kind::Copy => ops::copy(srcs, &dest, policy, &ctl, &mut on),
            Kind::Move => ops::move_items(srcs, &dest, policy, &ctl, &mut on),
            // archive jobs never get here (run_arc)
            Kind::Extract | Kind::Compress => Err("not a copy job".into()),
        };
        if let Ok(rep) = &r {
            base += rep.bytes;
        }
        r
    };
    let mut journal = vec![];
    let mut errors = vec![];
    let mut results = vec![];
    let mut cancelled = false;
    let mut denied: Vec<(PathBuf, PathBuf)> = vec![];
    let mut take = |r: Result<ops::Report, String>, journal: &mut Vec<u64>, errors: &mut Vec<String>, results: &mut Vec<PathBuf>| -> bool {
        match r {
            Ok(rep) => {
                if rep.journal_id != 0 {
                    journal.push(rep.journal_id);
                }
                errors.extend(rep.errors);
                denied.extend(rep.denied);
                results.extend(rep.done.into_iter().map(|d| d.1));
                rep.cancelled
            }
            Err(e) => {
                errors.push(e);
                false
            }
        }
    };
    // 2. everything without a clash first
    if !plain.is_empty() {
        cancelled |= take(run_part(&plain, Conflict::Fail), &mut journal, &mut errors, &mut results);
    }
    // 3. ask about the clashes (unless already decided), then do them grouped by choice
    if !cancelled && !clashes.is_empty() {
        let (m, cv) = &**q;
        let mut g = m.lock().unwrap();
        loop {
            let Some(j) = g.jobs.iter_mut().find(|j| j.id == id) else { return };
            if j.state == State::Cancelled || j.ctl.cancelled() {
                cancelled = true;
                break;
            }
            if j.open_clashes() == 0 {
                j.state = State::Running;
                clashes = j.clashes.clone();
                break;
            }
            if j.state != State::Asking {
                j.state = State::Asking;
                drop(g);
                notify();
                g = m.lock().unwrap();
                continue;
            }
            g = cv.wait(g).unwrap();
        }
        drop(g);
        notify();
        if !cancelled {
            for policy in [Conflict::Replace, Conflict::KeepBoth] {
                let srcs: Vec<PathBuf> = clashes.iter().filter(|c| c.choice == Some(policy)).map(|c| c.src.clone()).collect();
                if !srcs.is_empty() {
                    cancelled |= take(run_part(&srcs, policy), &mut journal, &mut errors, &mut results);
                }
            }
        }
    }
    // 4. what Windows refused for lack of permission (a file straight into C:\, Program Files): again through
    // Windows' own file operation, which asks for administrator permission the way File Explorer does
    if !cancelled && !job.ctl.cancelled() && !denied.is_empty() {
        let is_move = job.kind == Kind::Move;
        match ops::shell_transfer(&denied, is_move) {
            Ok(done) => {
                if !done.is_empty() {
                    let mut op = fmcore::journal::Op::new(if is_move { "move" } else { "copy" });
                    if is_move {
                        op.moved = done.clone();
                    } else {
                        op.created = done.iter().map(|d| d.1.clone()).collect();
                    }
                    let jid = fmcore::journal::record_quiet(op);
                    if jid != 0 {
                        journal.push(jid);
                    }
                }
                for (s, d) in &denied {
                    if !done.iter().any(|x| fmcore::util::path_eq(&x.1, d)) {
                        errors.push(format!("cannot {} {}: administrator permission is needed for {}", if is_move { "move" } else { "copy" }, s.display(), d.parent().unwrap_or(d).display()));
                    }
                }
                results.extend(done.into_iter().map(|d| d.1));
            }
            Err(e) => errors.push(e),
        }
    }
    set(q, id, |j| {
        j.journal = journal;
        j.results = results;
        j.done = j.total;
        j.eta = None;
        j.state = if cancelled || j.ctl.cancelled() {
            State::Cancelled
        } else if !errors.is_empty() && j.results.is_empty() {
            State::Failed(errors.first().cloned().unwrap_or_default())
        } else {
            State::Done
        };
        j.errors = errors;
    });
}

#[cfg(test)]
mod phone_rate_tests {
    use super::PhoneRate;
    use std::time::Duration;

    #[test]
    fn excludes_prep_and_pause_time() {
        let mut r = PhoneRate::default();
        let total = 100 * 1_000_000;
        // 10 s of pre-copy listing/measuring: speed stays 0
        assert_eq!(r.sample(Duration::from_secs(10), false, false, 0, total), (0.0, None));
        // transfer starts at t=10 s, moves 20 MB in 1 s -> 20 MB/s
        assert_eq!(r.sample(Duration::from_secs(10), true, false, 0, total), (0.0, None));
        let (sp, eta) = r.sample(Duration::from_secs(11), true, false, 20 * 1_000_000, total);
        assert!((sp - 20_000_000.0).abs() < 1.0, "sp={sp}");
        assert_eq!(eta, Some(4));
        // paused for 30 s: speed kept, ETA hidden
        let (sp_p, eta_p) = r.sample(Duration::from_secs(12), true, true, 20 * 1_000_000, total);
        assert!((sp_p - 20_000_000.0).abs() < 1.0);
        assert_eq!(eta_p, None);
        assert_eq!(r.sample(Duration::from_secs(41), true, true, 20 * 1_000_000, total).1, None);
        // resume at t=42 s, +20 MB in 1 active second -> still ~20 MB/s (not dragged down by 30 s pause)
        let _ = r.sample(Duration::from_secs(42), true, false, 20 * 1_000_000, total);
        let (sp2, eta2) = r.sample(Duration::from_secs(43), true, false, 40 * 1_000_000, total);
        assert!(sp2 > 14_000_000.0 && sp2 <= 21_000_000.0, "sp2={sp2}");
        assert!(eta2.is_some());
    }
}
