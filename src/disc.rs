//! Finding, ejecting and announcing discs, using tools built into macOS.

use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(Clone, Debug, PartialEq)]
pub struct Disc {
    pub device: String,
    pub mount: PathBuf,
    pub label: String,
    pub music: bool,
    /// Picked by hand rather than found in the drive.
    pub by_hand: bool,
}

impl Disc {
    pub fn key(&self) -> String {
        format!("{}|{}", self.device, self.mount.display())
    }
    pub fn from_folder(path: PathBuf) -> Disc {
        let label = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        Disc { device: String::new(), mount: path, label, music: false, by_hand: true }
    }
}

struct Mounted {
    device: String,
    path: String,
    kind: String,
}

/// Lines look like: /dev/disk4 on /Volumes/MY DISC (cd9660, local, read-only)
fn parse_mounts(text: &str) -> Vec<Mounted> {
    text.lines()
        .filter_map(|l| {
            let (device, rest) = l.split_once(" on ")?;
            let (path, options) = rest.rsplit_once(" (")?;
            let kind = options.split([',', ')']).next()?.trim();
            Some(Mounted { device: device.into(), path: path.into(), kind: kind.into() })
        })
        .collect()
}

/// `drive_disk` is the disk macOS says is in the CD drive, such as /dev/disk4.
/// It catches discs in formats other than the two usual PC ones.
fn discs_in(mounts: &[Mounted], drive_disk: Option<&str>) -> Vec<Disc> {
    let in_drive = |device: &str| {
        drive_disk.is_some_and(|d| {
            device.strip_prefix(d).is_some_and(|rest| rest.is_empty() || rest.starts_with('s'))
        })
    };
    mounts
        .iter()
        .filter(|m| matches!(&*m.kind, "cd9660" | "udf" | "cddafs") || in_drive(&m.device))
        .map(|m| {
            let mount = PathBuf::from(&m.path);
            Disc {
                label: mount.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                device: m.device.clone(),
                mount,
                music: m.kind == "cddafs",
                by_hand: false,
            }
        })
        .collect()
}

#[derive(Debug, PartialEq)]
enum Drive {
    Empty,
    Loaded(Option<String>),
}

/// Reads the "Type: CD-R    Name: /dev/disk4" line from `drutil status`.
fn parse_drive(text: &str) -> Drive {
    for line in text.lines() {
        let Some((_, rest)) = line.split_once("Type:") else { continue };
        let (kind, name) = match rest.split_once("Name:") {
            Some((k, n)) => (k, n.split_whitespace().next().map(String::from)),
            None => (rest, None),
        };
        if kind.trim().is_empty() || kind.contains("No Media") {
            return Drive::Empty;
        }
        return Drive::Loaded(name.filter(|n| n.starts_with("/dev/")));
    }
    Drive::Empty
}

fn output(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

pub struct Look {
    pub discs: Vec<Disc>,
    /// Something is in the drive but macOS shows no files for it.
    pub unreadable: bool,
}

/// `ask_drive` is off while copying so the drive isn't disturbed.
pub fn look(ask_drive: bool) -> Look {
    let mounts = parse_mounts(&output("mount", &[]));
    let mut discs = discs_in(&mounts, None);
    let mut unreadable = false;
    if discs.is_empty()
        && ask_drive
        && let Drive::Loaded(name) = parse_drive(&output("drutil", &["status"]))
    {
        discs = discs_in(&mounts, name.as_deref());
        unreadable = discs.is_empty();
    }
    Look { discs, unreadable }
}

pub fn eject(disc: &Disc) -> bool {
    let ok = |cmd: &str, arg: &str| {
        Command::new(cmd)
            .args(["eject", arg])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    ok("diskutil", &disc.device) || ok("diskutil", &disc.mount.to_string_lossy())
}

/// Shows a macOS notification with a sound.
pub fn announce(title: &str, text: &str) {
    let _ = Command::new("osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv) sound name \"Glass\"",
            "-e",
            "end run",
            title,
            text,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Stops the Mac going to sleep until this is dropped.
pub struct Awake(Option<std::process::Child>);
impl Awake {
    pub fn new() -> Awake {
        let pid = std::process::id().to_string();
        Awake(Command::new("caffeinate").args(["-i", "-w", &pid]).spawn().ok())
    }
}
impl Drop for Awake {
    fn drop(&mut self) {
        if let Some(c) = &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTS: &str = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)
/dev/disk4 on /Volumes/030412_1530 (cd9660, local, nodev, nosuid, read-only, noowners)
/dev/disk5s1 on /Volumes/My SSD (2TB) (exfat, local, nodev, nosuid, noowners)
/dev/disk6 on /Volumes/Pics on CD (old) (udf, local, nodev, read-only)
/dev/disk7 on /Volumes/Audio CD (cddafs, local, nodev, read-only)
/dev/disk41s1 on /Volumes/Other (hfs, local)
map auto_home on /System/Volumes/Data/home (autofs, automounted, nobrowse)
";

    #[test]
    fn finds_discs_and_ignores_drives() {
        let d = discs_in(&parse_mounts(MOUNTS), None);
        let labels: Vec<_> = d.iter().map(|d| (&*d.label, d.music)).collect();
        assert_eq!(
            labels,
            [("030412_1530", false), ("Pics on CD (old)", false), ("Audio CD", true)]
        );
    }

    #[test]
    fn finds_unusual_format_by_drive_name() {
        let text = "/dev/disk4s2 on /Volumes/Old Mac (hfs, local)\n/dev/disk41 on /Volumes/X (hfs)\n";
        let d = discs_in(&parse_mounts(text), Some("/dev/disk4"));
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].label, "Old Mac");
    }

    #[test]
    fn reads_drive_status() {
        let head = " Vendor   Product           Rev \n HL-DT-ST DVDRAM GP65NB60  RF00\n\n";
        let full = format!("{head}           Type: CD-R                 Name: /dev/disk4\n");
        assert_eq!(parse_drive(&full), Drive::Loaded(Some("/dev/disk4".into())));
        assert_eq!(parse_drive(&format!("{head}  Type: No Media Inserted\n")), Drive::Empty);
        assert_eq!(parse_drive(""), Drive::Empty);
    }

    /// Needs a disc image called TEST CD mounted; the GitHub build does that.
    #[test]
    #[ignore]
    fn copies_a_real_mounted_disc() {
        let found = look(false).discs;
        let d = found.iter().find(|d| d.label == "TEST CD").expect("TEST CD not detected");
        let dest = std::env::temp_dir().join(format!("cdcopy-real-{}", std::process::id()));
        std::fs::create_dir_all(&dest).unwrap();
        let job = crate::engine::Job {
            src: d.mount.clone(),
            dest: dest.clone(),
            name: "Real".into(),
            label: d.label.clone(),
            checked: Default::default(),
            retry: false,
        };
        let go = std::sync::atomic::AtomicBool::new(false);
        let o = crate::engine::run(&job, &crate::engine::real_opener, &go, &mut |_| {});
        assert_eq!(o.status, crate::engine::Status::Passed, "{o:?}");
        assert_eq!(std::fs::read(dest.join("Real/PHOTOS/a.txt")).unwrap(), b"hello\n");
        assert!(eject(d));
        std::fs::remove_dir_all(&dest).unwrap();
    }
}
