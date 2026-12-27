use super::*;
use std::io::Cursor;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

struct Tmp(PathBuf);
impl Tmp {
    fn new(n: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("cdcopy-{n}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(p.join("disc/PHOTOS/1999")).unwrap();
        fs::create_dir_all(p.join("disc/Empty folder")).unwrap();
        fs::create_dir_all(p.join("ssd")).unwrap();
        fs::write(p.join("disc/README.TXT"), b"hello").unwrap();
        fs::write(p.join("disc/zero.dat"), b"").unwrap();
        let big: Vec<u8> = (0..1_500_000u32).map(|i| (i * 7 % 251) as u8).collect();
        fs::write(p.join("disc/PHOTOS/1999/été beach (1).jpg"), big).unwrap();
        fs::write(p.join("disc/PHOTOS/b.jpg"), vec![9u8; 70_000]).unwrap();
        Tmp(p)
    }
    fn job(&self, name: &str) -> Job {
        Job {
            src: self.0.join("disc"),
            dest: self.0.join("ssd"),
            name: name.into(),
            label: "TEST".into(),
            checked: BTreeMap::new(),
            retry: false,
        }
    }
    fn report(&self, f: &str) -> bool {
        self.0.join("ssd").join(REPORTS).join(f).exists()
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn go(job: &Job, open: &Opener) -> Outcome {
    run_with_pause(job, open, &AtomicBool::new(false), &mut |_| {}, Duration::ZERO)
}

/// Fails at byte `at`, `left` times, then behaves.
struct Scratched {
    inner: Cursor<Vec<u8>>,
    at: u64,
    left: Arc<AtomicUsize>,
}
impl Read for Scratched {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let pos = self.inner.position();
        let hits = pos <= self.at && self.at < pos + b.len() as u64;
        if hits && self.left.load(Ordering::SeqCst) > 0 {
            self.left.fetch_sub(1, Ordering::SeqCst);
            // Leave the position somewhere wrong, as a real failure may.
            self.inner.set_position(pos + 13);
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        self.inner.read(b)
    }
}
impl Seek for Scratched {
    fn seek(&mut self, s: SeekFrom) -> io::Result<u64> {
        self.inner.seek(s)
    }
}
fn scratched(name: &'static str, times: usize) -> Box<Opener> {
    let left = Arc::new(AtomicUsize::new(times));
    Box::new(move |p: &Path| {
        if p.ends_with(name) {
            let inner = Cursor::new(fs::read(p)?);
            return Ok(Box::new(Scratched { inner, at: 50_000, left: left.clone() }) as _);
        }
        real_opener(p)
    })
}

#[test]
fn clean_disc_passes() {
    let t = Tmp::new("clean");
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(930_000_000);
    File::options().write(true).open(t.0.join("disc/PHOTOS/b.jpg")).unwrap().set_modified(old).unwrap();
    let o = go(&t.job("Holiday 1999"), &real_opener);
    assert_eq!(o.status, Status::Passed, "{o:?}");
    assert_eq!((o.files_total, o.checked.len()), (4, 4));
    let d = t.0.join("ssd/Holiday 1999");
    assert!(d.join("Empty folder").is_dir());
    assert_eq!(fs::read(d.join("README.TXT")).unwrap(), b"hello");
    assert_eq!(fs::metadata(d.join("PHOTOS/b.jpg")).unwrap().modified().unwrap(), old);
    assert!(t.report("Holiday 1999 - PASSED.txt"));
    assert!(!t.report("Holiday 1999 - NOT FINISHED.txt"));
    // Known answer for "hello".
    let h = &o.checked[Path::new("README.TXT")].hash;
    assert_eq!(h, "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824");
}

#[test]
fn brief_read_error_recovers() {
    let t = Tmp::new("brief");
    let o = go(&t.job("A"), &*scratched("b.jpg", 3));
    assert_eq!(o.status, Status::Passed, "{o:?}");
    assert_eq!(fs::read(t.0.join("ssd/A/PHOTOS/b.jpg")).unwrap(), vec![9u8; 70_000]);
}

#[test]
fn scratch_is_flagged_rest_copied_then_retry_finishes() {
    let t = Tmp::new("scratch");
    let o = go(&t.job("A"), &*scratched("b.jpg", usize::MAX));
    assert_eq!(o.status, Status::Failed);
    assert_eq!((o.issues.len(), o.checked.len()), (1, 3));
    assert_eq!(o.issues[0].file, "PHOTOS/b.jpg");
    assert!(o.issues[0].what.contains("scratched"), "{o:?}");
    assert!(!t.0.join("ssd/A/PHOTOS/b.jpg").exists(), "no half files");
    assert!(t.report("A - FAILED.txt"));

    let mut j = t.job("A");
    j.retry = true;
    j.checked = o.checked;
    let opened = Arc::new(Mutex::new(vec![]));
    let log = opened.clone();
    let o = go(&j, &move |p: &Path| {
        log.lock().unwrap().push(p.to_path_buf());
        real_opener(p)
    });
    assert_eq!(o.status, Status::Passed, "{o:?}");
    assert_eq!(o.checked.len(), 4);
    assert!(opened.lock().unwrap().iter().all(|p| p.ends_with("b.jpg")), "only missing files");
    assert!(t.report("A - PASSED.txt") && !t.report("A - FAILED.txt"));
}

/// One flipped byte on the first `bad` reads of a file.
fn flaky(bad: usize) -> Box<Opener> {
    let n = AtomicUsize::new(0);
    Box::new(move |p: &Path| {
        let mut d = fs::read(p)?;
        if p.ends_with("b.jpg") {
            let k = n.fetch_add(1, Ordering::SeqCst);
            if k < bad {
                d[1000] ^= 1 + k as u8;
            }
        }
        Ok(Box::new(Cursor::new(d)) as _)
    })
}

#[test]
fn one_wrong_read_is_caught_and_fixed() {
    let t = Tmp::new("flip");
    let o = go(&t.job("A"), &*flaky(1));
    assert_eq!(o.status, Status::Passed, "{o:?}");
    assert_eq!(fs::read(t.0.join("ssd/A/PHOTOS/b.jpg")).unwrap(), vec![9u8; 70_000]);
}

#[test]
fn disc_that_never_agrees_is_flagged() {
    let t = Tmp::new("flaky");
    let o = go(&t.job("A"), &*flaky(usize::MAX));
    assert_eq!(o.status, Status::Failed);
    assert!(o.issues[0].what.contains("different data"), "{o:?}");
    assert!(!t.0.join("ssd/A/PHOTOS/b.jpg").exists());
}

#[test]
fn corruption_on_the_ssd_is_caught() {
    let t = Tmp::new("ssdbad");
    let copy = t.0.join("ssd/A/PHOTOS/b.jpg");
    // Damage the SSD copy every time the disc is re-read, just before checking.
    let o = go(&t.job("A"), &move |p: &Path| {
        if p.ends_with("b.jpg") && fs::metadata(&copy).is_ok_and(|m| m.len() == 70_000) {
            let mut d = fs::read(&copy)?;
            d[5] ^= 0xff;
            fs::write(&copy, d)?;
        }
        real_opener(p)
    });
    assert_eq!(o.status, Status::Failed);
    assert!(o.issues[0].what.contains("doesn't match"), "{o:?}");
}

#[test]
fn short_file_is_flagged() {
    let t = Tmp::new("short");
    let o = go(&t.job("A"), &|p: &Path| {
        let mut d = fs::read(p)?;
        if p.ends_with("b.jpg") {
            d.truncate(40_000);
        }
        Ok(Box::new(Cursor::new(d)) as _)
    });
    assert_eq!(o.status, Status::Failed);
    assert!(o.issues[0].what.contains("only part"), "{o:?}");
}

#[test]
fn disc_removed_or_ssd_unplugged_stops() {
    for (gone, want) in [("disc", "disc was removed"), ("ssd", "SSD was disconnected")] {
        let t = Tmp::new(gone);
        let (from, to) = (t.0.join(gone), t.0.join("away"));
        let o = go(&t.job("A"), &move |p: &Path| {
            if p.ends_with("b.jpg") {
                fs::rename(&from, &to)?;
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            real_opener(p)
        });
        assert_ne!(o.status, Status::Passed);
        assert!(o.message.contains(want), "{o:?}");
    }
}

#[test]
fn cancel_then_carry_on() {
    let t = Tmp::new("cancel");
    let cancel = AtomicBool::new(false);
    let o = run_with_pause(
        &t.job("A"),
        &real_opener,
        &cancel,
        &mut |p| {
            if p.step == 2 && p.files_done == 2 {
                cancel.store(true, Ordering::Relaxed)
            }
        },
        Duration::ZERO,
    );
    assert_eq!(o.status, Status::Stopped);
    assert!(t.report("A - NOT FINISHED.txt"));
    assert_eq!(o.checked.len(), 2);
    let mut j = t.job("A");
    j.retry = true;
    j.checked = o.checked;
    assert_eq!(go(&j, &real_opener).status, Status::Passed);
}

#[test]
fn retry_refuses_a_different_disc() {
    let t = Tmp::new("other");
    let o = go(&t.job("A"), &*scratched("b.jpg", usize::MAX));
    fs::write(t.0.join("disc/README.TXT"), b"another disc").unwrap();
    let mut j = t.job("A");
    j.retry = true;
    j.checked = o.checked;
    let o = go(&j, &real_opener);
    assert!(o.message.contains("different CD"), "{o:?}");
    assert_eq!(o.checked.len(), 3);
}

#[test]
fn deleted_copy_is_noticed_on_retry() {
    let t = Tmp::new("deleted");
    let o = go(&t.job("A"), &*scratched("b.jpg", usize::MAX));
    fs::remove_file(t.0.join("ssd/A/README.TXT")).unwrap();
    let mut j = t.job("A");
    j.retry = true;
    j.checked = o.checked;
    let o = go(&j, &real_opener);
    assert_eq!(o.status, Status::Failed);
    assert!(o.issues[0].what.contains("gone missing"));
}

#[test]
fn never_overwrites_and_never_copies_into_itself() {
    let t = Tmp::new("exists");
    fs::create_dir(t.0.join("ssd/A")).unwrap();
    fs::write(t.0.join("ssd/A/keep"), b"mine").unwrap();
    let o = go(&t.job("A"), &real_opener);
    assert_eq!(o.status, Status::Stopped);
    assert!(!o.started);
    assert_eq!(fs::read(t.0.join("ssd/A/keep")).unwrap(), b"mine");
    let mut j = t.job("B");
    j.dest = j.src.join("PHOTOS");
    assert!(go(&j, &real_opener).message.contains("inside"));
}

#[test]
fn blank_disc_is_not_a_pass() {
    let t = Tmp::new("blank");
    let mut j = t.job("A");
    j.src = t.0.join("disc/Empty folder");
    assert_eq!(go(&j, &real_opener).status, Status::Stopped);
}

#[test]
fn names() {
    let t = Tmp::new("names");
    let d = t.0.join("ssd");
    fs::create_dir(d.join("Taken")).unwrap();
    assert_eq!(check_name("  Mum's photos, 2003 & 2004 ", &d).unwrap(), "Mum's photos, 2003 & 2004");
    for bad in ["", "   ", "a/b", "a:b", ".hidden", "dot.", "Taken", "cd REPORTS", "a\nb"] {
        assert!(check_name(bad, &d).is_err(), "{bad:?}");
    }
}
