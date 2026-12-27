//! Copies a disc to a folder, reads everything a second time, and reports
//! anything that does not match. No user interface code lives here.

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

pub const REPORTS: &str = "CD reports";
/// Attempts at one spot on the disc before that file is given up on.
const READ_TRIES: u32 = 5;
/// Full copy-and-check rounds for a file whose copies do not match.
const COPY_ROUNDS: u32 = 3;
const BIG_READ: usize = 256 * 1024;
/// 16 CD sectors: small reads get more off a scratched disc than big ones.
const SMALL_READ: usize = 32 * 1024;

pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}
/// How a file on the disc gets opened. Tests swap this for a faulty disc.
pub type Opener = dyn Fn(&Path) -> io::Result<Box<dyn ReadSeek>> + Send + Sync;

#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    pub size: u64,
    pub hash: String,
}

#[derive(Clone, Debug)]
pub struct Issue {
    pub file: String,
    pub what: String,
}

#[derive(Clone, Default)]
pub struct Progress {
    /// 0 = looking at the disc, 1 = copying, 2 = checking
    pub step: u8,
    pub done: u64,
    pub total: u64,
    pub files_done: usize,
    pub files_total: usize,
    pub current: String,
    pub issues: usize,
}

pub struct Job {
    pub src: PathBuf,
    pub dest: PathBuf,
    pub name: String,
    pub label: String,
    /// Files already copied and checked in an earlier attempt.
    pub checked: BTreeMap<PathBuf, Checked>,
    pub retry: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    Passed,
    Failed,
    /// Did not get to the end: cancelled, disc removed, SSD full and so on.
    Stopped,
}

#[derive(Clone, Debug)]
pub struct Outcome {
    pub status: Status,
    pub message: String,
    pub checked: BTreeMap<PathBuf, Checked>,
    pub issues: Vec<Issue>,
    pub folder: PathBuf,
    pub files_total: usize,
    pub bytes: u64,
    /// False when nothing was created, so a retry would make no sense.
    pub started: bool,
}

struct Found {
    rel: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
}

enum Fail {
    Read(io::Error),
    Write(io::Error),
    WrongSize(u64),
    Stop(String),
}

pub fn real_opener(path: &Path) -> io::Result<Box<dyn ReadSeek>> {
    let f = File::open(path)?;
    skip_cache(&f);
    Ok(Box::new(f))
}

/// Ask macOS not to keep this file in memory, so that checking it later reads
/// the disc or SSD again instead of a remembered copy.
#[cfg(target_os = "macos")]
fn skip_cache(f: &File) {
    use std::os::fd::AsRawFd;
    unsafe { libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1) };
}
#[cfg(not(target_os = "macos"))]
fn skip_cache(_: &File) {}

/// Returns the tidied name, or what is wrong with it.
pub fn check_name(raw: &str, dest: &Path) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("Type a name for this CD.".into());
    }
    if let Some(c) = name.chars().find(|c| "/\\:*?\"<>|".contains(*c) || c.is_control()) {
        return Err(format!("A folder name can't contain  {c}"));
    }
    if name.starts_with('.') || name.ends_with('.') {
        return Err("The name can't start or end with a full stop.".into());
    }
    if name.len() > 150 {
        return Err("That name is too long.".into());
    }
    if name.eq_ignore_ascii_case(REPORTS) {
        return Err("That name is used for the reports folder. Pick another.".into());
    }
    if fs::symlink_metadata(dest.join(name)).is_ok() {
        return Err("You already have a folder with that name. Pick another.".into());
    }
    Ok(name.to_string())
}

pub fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    Some(s.f_bavail as u64 * s.f_frsize as u64)
}

pub fn human(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} KB", b / 1e3)
    } else {
        format!("{bytes} bytes")
    }
}

pub fn count(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

struct Run<'a> {
    job: &'a Job,
    folder: PathBuf,
    open: &'a Opener,
    cancel: &'a AtomicBool,
    report: &'a mut dyn FnMut(&Progress),
    p: Progress,
    pause: Duration,
}

pub fn run(
    job: &Job,
    open: &Opener,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(&Progress),
) -> Outcome {
    run_with_pause(job, open, cancel, report, Duration::from_millis(400))
}

fn run_with_pause(
    job: &Job,
    open: &Opener,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(&Progress),
    pause: Duration,
) -> Outcome {
    let folder = job.dest.join(&job.name);
    let mut out = Outcome {
        status: Status::Stopped,
        message: String::new(),
        checked: job.checked.clone(),
        issues: vec![],
        folder: folder.clone(),
        files_total: 0,
        bytes: 0,
        started: job.retry,
    };
    // Never copy a folder into itself.
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if real(&job.dest).starts_with(real(&job.src)) {
        out.message = "The place you're saving to is inside the disc or folder being copied.".into();
        return out;
    }
    let made = if job.retry { fs::create_dir_all(&folder) } else { fs::create_dir(&folder) };
    if let Err(e) = made {
        out.message = format!("Couldn't create the folder on the SSD: {}", plain(&e));
        return out;
    }
    out.started = true;
    // Replaced at the end. If the app or Mac dies part way, this stays behind.
    out.message = "This copy was interrupted before it finished. Do not rely on it.".into();
    if let Err(e) = write_report(job, &out, "NOT FINISHED") {
        out.message = format!("Couldn't write to the SSD: {}", plain(&e));
        return out;
    }

    let mut r = Run { job, folder, open, cancel, report, p: Progress::default(), pause };
    match r.go(&mut out) {
        Ok(()) if out.issues.is_empty() => {
            out.status = Status::Passed;
            out.message = format!(
                "{} copied, then read again and matched.",
                count(out.files_total, "file")
            );
        }
        Ok(()) => {
            out.status = Status::Failed;
            let good = out.checked.len();
            out.message = format!(
                "{} found. {} copied safely.",
                count(out.issues.len(), "problem"),
                count(good, "file"),
            );
        }
        Err(why) => {
            out.status = Status::Stopped;
            out.message = why;
        }
    }
    let word = match out.status {
        Status::Passed => "PASSED",
        Status::Failed => "FAILED",
        Status::Stopped => "NOT FINISHED",
    };
    if let Err(e) = write_report(job, &out, word) {
        // Without a saved report the SSD itself is suspect, so never say PASSED.
        if out.status == Status::Passed {
            out.status = Status::Failed;
        }
        out.issues.push(Issue {
            file: format!("{REPORTS}/{}", job.name),
            what: format!("couldn't save the report: {}", plain(&e)),
        });
    }
    out
}

impl Run<'_> {
    fn go(&mut self, out: &mut Outcome) -> Result<(), String> {
        (self.report)(&self.p);
        let files = self.scan(&mut out.issues)?;
        out.files_total = files.len();
        out.bytes = files.iter().map(|f| f.size).sum();
        if files.is_empty() && out.issues.is_empty() {
            return Err("There are no files on this disc. It may be blank or a music CD.".into());
        }

        if self.job.retry {
            let sizes: BTreeMap<&Path, u64> =
                files.iter().map(|f| (f.rel.as_path(), f.size)).collect();
            let same = out.checked.iter().all(|(rel, c)| sizes.get(rel.as_path()) == Some(&c.size));
            if !same {
                return Err("This looks like a different CD, so nothing was changed.".into());
            }
        }

        let todo: Vec<&Found> =
            files.iter().filter(|f| !out.checked.contains_key(&f.rel)).collect();
        let need: u64 = todo.iter().map(|f| f.size).sum();
        if let Some(free) = free_space(&self.job.dest)
            && free < need + 10_000_000
        {
            return Err(format!(
                "Not enough room on the SSD: this CD needs {}, and {} is free.",
                human(need),
                human(free)
            ));
        }
        self.make_empty_folders(&mut out.issues);

        self.p.step = 1;
        self.p.total = need;
        self.p.files_total = todo.len();
        self.p.issues = out.issues.len();

        // First pass: copy everything, fingerprinting what comes off the disc.
        let mut claimed: HashSet<String> = out.checked.keys().map(|r| lower(r)).collect();
        let mut copied: Vec<(&Found, String)> = vec![];
        for f in todo {
            let before = self.p.done;
            self.p.current = f.rel.display().to_string();
            let dst = self.folder.join(&f.rel);
            // On a first attempt the folder starts empty, so anything already
            // there means the SSD sees two of the disc's names as the same.
            let clash = fs::symlink_metadata(&dst).is_ok()
                && (!self.job.retry || claimed.contains(&lower(&f.rel)));
            let result = if clash {
                Err("the disc has two files here whose names the SSD can't tell apart".to_string())
            } else {
                match self.copy_one(f, true) {
                    Ok(h) => Ok(h),
                    Err(e) => Err(self.explain(e)?),
                }
            };
            match result {
                Ok(hash) => {
                    claimed.insert(lower(&f.rel));
                    copied.push((f, hash));
                }
                Err(what) => self.flag(out, &f.rel, what),
            }
            self.p.done = before + f.size;
            self.p.files_done += 1;
            (self.report)(&self.p);
        }

        // Second pass: read the disc again and the SSD copy, and compare both.
        self.p.step = 2;
        self.p.done = 0;
        self.p.total = copied.iter().map(|(f, _)| f.size).sum();
        self.p.files_done = 0;
        self.p.files_total = copied.len();
        for (f, first) in copied {
            let before = self.p.done;
            self.p.current = f.rel.display().to_string();
            (self.report)(&self.p);
            match self.check_one(f, first)? {
                Ok(hash) => {
                    out.checked.insert(f.rel.clone(), Checked { size: f.size, hash });
                }
                Err(what) => {
                    let _ = fs::remove_file(self.folder.join(&f.rel));
                    self.flag(out, &f.rel, what);
                }
            }
            self.p.done = before + f.size;
            self.p.files_done += 1;
            (self.report)(&self.p);
        }

        // Last look: everything called safe must still be there.
        let gone: Vec<PathBuf> = out
            .checked
            .iter()
            .filter(|(rel, c)| {
                !fs::metadata(self.folder.join(rel)).is_ok_and(|m| m.len() == c.size)
            })
            .map(|(rel, _)| rel.clone())
            .collect();
        for rel in gone {
            out.checked.remove(&rel);
            self.flag(out, &rel, "the copy has gone missing from the SSD".into());
        }
        Ok(())
    }

    fn flag(&mut self, out: &mut Outcome, rel: &Path, what: String) {
        out.issues.push(Issue { file: rel.display().to_string(), what });
        self.p.issues = out.issues.len();
    }

    /// Lists every file. A folder that can't be opened is a problem, not a skip.
    fn scan(&mut self, issues: &mut Vec<Issue>) -> Result<Vec<Found>, String> {
        let mut files = vec![];
        let mut folders = vec![PathBuf::new()];
        while let Some(dir) = folders.pop() {
            if self.cancel.load(Ordering::Relaxed) {
                return Err("You stopped this copy.".into());
            }
            let shown = if dir.as_os_str().is_empty() {
                "(top level of the disc)".to_string()
            } else {
                dir.display().to_string()
            };
            let bad = |e: io::Error| Issue {
                file: shown.clone(),
                what: format!("couldn't read this folder: {}", plain(&e)),
            };
            let entries = match fs::read_dir(self.job.src.join(&dir)) {
                Ok(e) => e,
                Err(e) => {
                    if dir.as_os_str().is_empty() {
                        return Err(format!("Couldn't read the disc: {}", plain(&e)));
                    }
                    issues.push(bad(e));
                    continue;
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        issues.push(bad(e));
                        break;
                    }
                };
                let rel = dir.join(entry.file_name());
                if dir.as_os_str().is_empty() && is_mac_housekeeping(&entry.file_name()) {
                    continue;
                }
                match fs::symlink_metadata(entry.path()) {
                    Ok(m) if m.is_dir() => folders.push(rel),
                    Ok(m) if m.is_file() => {
                        files.push(Found { rel, size: m.len(), modified: m.modified().ok() })
                    }
                    Ok(_) => issues.push(Issue {
                        file: rel.display().to_string(),
                        what: "a shortcut or special file, not copied".into(),
                    }),
                    Err(e) => issues.push(Issue {
                        file: rel.display().to_string(),
                        what: format!("couldn't read it: {}", plain(&e)),
                    }),
                }
            }
        }
        files.sort_by(|a, b| a.rel.cmp(&b.rel));
        Ok(files)
    }

    /// Keeps the disc's folder layout, including folders with nothing in them.
    fn make_empty_folders(&self, issues: &mut Vec<Issue>) {
        let mut folders = vec![PathBuf::new()];
        while let Some(dir) = folders.pop() {
            let Ok(entries) = fs::read_dir(self.job.src.join(&dir)) else { continue };
            for entry in entries.flatten() {
                if dir.as_os_str().is_empty() && is_mac_housekeeping(&entry.file_name()) {
                    continue;
                }
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    let rel = dir.join(entry.file_name());
                    if let Err(e) = fs::create_dir_all(self.folder.join(&rel)) {
                        issues.push(Issue {
                            file: rel.display().to_string(),
                            what: format!("couldn't create this folder: {}", plain(&e)),
                        });
                    }
                    folders.push(rel);
                }
            }
        }
    }

    fn copy_one(&mut self, f: &Found, count_it: bool) -> Result<String, Fail> {
        let dst = self.folder.join(&f.rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(Fail::Write)?;
        }
        // Left over from an earlier round or a stopped copy.
        if fs::symlink_metadata(&dst).is_ok() {
            fs::remove_file(&dst).map_err(Fail::Write)?;
        }
        let mut w =
            OpenOptions::new().write(true).create_new(true).open(&dst).map_err(Fail::Write)?;
        skip_cache(&w);
        let src = self.job.src.join(&f.rel);
        let open = self.open;
        let result = (open)(&src).map_err(Fail::Read).and_then(|mut r| {
            let hash = self.read_all(&mut *r, f.size, count_it, &mut |b| w.write_all(b))?;
            w.sync_all().map_err(Fail::Write)?;
            Ok(hash)
        });
        if result.is_err() {
            drop(w);
            let _ = fs::remove_file(&dst); // never leave half a file behind
            return result;
        }
        if let Some(t) = f.modified {
            let _ = w.set_modified(t);
        }
        result
    }

    /// Outer error: the whole job must stop. Inner error: only this file is bad.
    fn check_one(&mut self, f: &Found, first: String) -> Result<Result<String, String>, String> {
        let mut hash = first;
        let mut why = String::new();
        for round in 0..COPY_ROUNDS {
            if round > 0 {
                hash = match self.copy_one(f, false) {
                    Ok(h) => h,
                    Err(e) => {
                        why = self.explain(e)?;
                        continue;
                    }
                };
            }
            let open = self.open;
            let again = (open)(&self.job.src.join(&f.rel))
                .map_err(Fail::Read)
                .and_then(|mut r| self.read_all(&mut *r, f.size, round == 0, &mut |_| Ok(())));
            match again {
                Ok(h) if h == hash => {}
                Ok(_) => {
                    why = "the disc gave different data each time it was read".into();
                    continue;
                }
                Err(e) => {
                    why = self.explain(e)?;
                    continue;
                }
            }
            let saved = real_opener(&self.folder.join(&f.rel))
                .map_err(Fail::Write)
                .and_then(|mut r| self.read_all(&mut *r, f.size, false, &mut |_| Ok(())));
            match saved {
                Ok(h) if h == hash => return Ok(Ok(hash)),
                Ok(_) | Err(Fail::WrongSize(_)) => {
                    why = "the copy on the SSD doesn't match the disc".into()
                }
                Err(Fail::Read(e)) => why = self.explain(Fail::Write(e))?,
                Err(e) => why = self.explain(e)?,
            }
        }
        Ok(Err(why))
    }

    /// Reads a file to the end, going back over any spot that fails.
    fn read_all(
        &mut self,
        r: &mut dyn ReadSeek,
        size: u64,
        count_it: bool,
        sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<String, Fail> {
        let mut buf = vec![0u8; BIG_READ];
        let mut hasher = Sha256::new();
        let mut pos = 0u64;
        let mut tries = 0;
        // After a bad spot, read in small pieces until well past it.
        let mut careful_until = 0u64;
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Fail::Stop("You stopped this copy.".into()));
            }
            let want = if pos < careful_until { SMALL_READ } else { BIG_READ };
            match r.read(&mut buf[..want]) {
                Ok(0) => break,
                Ok(n) => {
                    tries = 0;
                    hasher.update(&buf[..n]);
                    sink(&buf[..n]).map_err(Fail::Write)?;
                    pos += n as u64;
                    if count_it {
                        self.p.done += n as u64;
                        (self.report)(&self.p);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    tries += 1;
                    if tries >= READ_TRIES || !self.job.src.exists() {
                        return Err(Fail::Read(e));
                    }
                    careful_until = pos + 2 * BIG_READ as u64;
                    std::thread::sleep(self.pause * tries);
                    r.seek(SeekFrom::Start(pos)).map_err(Fail::Read)?;
                }
            }
        }
        if pos != size {
            return Err(Fail::WrongSize(pos));
        }
        Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    /// Ok = one bad file, carry on. Err = no point carrying on.
    fn explain(&self, e: Fail) -> Result<String, String> {
        if let Fail::Stop(s) = e {
            return Err(s);
        }
        if fs::read_dir(&self.job.dest).is_err() {
            return Err("The SSD was disconnected.".into());
        }
        if fs::read_dir(&self.job.src).is_err() {
            return Err("The disc was removed, or the drive was unplugged.".into());
        }
        match e {
            Fail::Read(e) => Ok(format!("couldn't read it from the disc: {}", plain(&e))),
            Fail::Write(e) if e.kind() == io::ErrorKind::StorageFull => {
                Err("The SSD is full.".into())
            }
            Fail::Write(e) => Ok(format!("couldn't save it to the SSD: {}", plain(&e))),
            Fail::WrongSize(got) => {
                Ok(format!("only part of it could be read ({} came off the disc)", human(got)))
            }
            Fail::Stop(s) => Err(s),
        }
    }
}

fn lower(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

/// Invisible folders macOS makes for itself; often locked, never your files.
fn is_mac_housekeeping(name: &std::ffi::OsStr) -> bool {
    [".Trashes", ".Spotlight-V100", ".fseventsd", ".TemporaryItems"].iter().any(|n| name == *n)
}

fn plain(e: &io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::EIO) => "unreadable, probably scratched or worn".into(),
        Some(libc::EACCES) | Some(libc::EPERM) => "macOS wouldn't allow it".into(),
        Some(libc::EROFS) => "that drive is read-only".into(),
        _ => e.to_string(),
    }
}

fn write_report(job: &Job, out: &Outcome, word: &str) -> io::Result<()> {
    let dir = job.dest.join(REPORTS);
    fs::create_dir_all(&dir)?;
    let mut t = String::new();
    t += &format!("{word}: {}\n\n{}\n\n", job.name, out.message);
    t += &format!("Disc's own label: {}\n", job.label);
    t += &format!("Copied to: {}\n", out.folder.display());
    t += &format!("Date: {}\n", now());
    t += &format!("Files on disc: {} ({})\n", out.files_total, human(out.bytes));
    t += &format!("Files copied and checked: {}\n", out.checked.len());
    if !out.issues.is_empty() {
        t += "\nPROBLEMS\n";
        for i in &out.issues {
            t += &format!("- {}: {}\n", i.file, i.what);
        }
    }
    if !out.checked.is_empty() {
        t += "\nFINGERPRINTS (SHA-256) of the files that were checked\n";
        for (rel, c) in &out.checked {
            t += &format!("{}  {}\n", c.hash, rel.display());
        }
    }
    let path = dir.join(format!("{} - {word}.txt", job.name));
    let mut f = File::create(&path)?;
    f.write_all(t.as_bytes())?;
    f.sync_all()?;
    for old in ["PASSED", "FAILED", "NOT FINISHED"] {
        if old != word {
            let _ = fs::remove_file(dir.join(format!("{} - {old}.txt", job.name)));
        }
    }
    Ok(())
}

fn now() -> String {
    std::process::Command::new("date")
        .arg("+%d %B %Y, %H:%M")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
