//! Warning when the disk the profile lives on is nearly full.

/// Free bytes on the filesystem holding `path`, or `None` if it cannot be asked.
///
/// `df` rather than a crate for `statvfs`, because this is a diagnostic. `None` is
/// "unknown" and must never be reported as "full".
fn free_bytes(path: &std::path::Path) -> Option<u64> {
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        probe = probe.parent()?.to_path_buf();
    }
    let out = std::process::Command::new("df").args(["-k", "--output=avail"]).arg(&probe).output().ok()?;
    String::from_utf8(out.stdout).ok()?.lines().nth(1)?.trim().parse::<u64>().ok().map(|kb| kb * 1024)
}

/// Say so when the disk is nearly full.
///
/// When Roblox cannot write its storage, logs or asset cache it does not report a disk
/// error, it crashes or wedges somewhere unrelated. Before a launch there is still time
/// to act; afterwards the only useful thing to say is that this is probably why.
pub(crate) fn report_disk(where_: &std::path::Path, when: DiskMoment) {
    let Some(free) = free_bytes(where_) else { return };
    if let Some(line) = disk_warning(free, when, where_) {
        tracing::warn!(target: "disk", "{line}");
    }
}

/// What to say about `free` bytes, or nothing. Apart from [`report_disk`] because a
/// test cannot fill a disk.
fn disk_warning(free: u64, when: DiskMoment, where_: &std::path::Path) -> Option<String> {
    const LOW: u64 = 2 * 1024 * 1024 * 1024;
    const CRITICAL: u64 = 512 * 1024 * 1024;
    let mb = free / 1_048_576;
    let at = where_.display();
    match when {
        DiskMoment::BeforeLaunch if free < CRITICAL => Some(format!(
            "{mb} MB free on {at}. Roblox writes its storage, logs and asset cache \
             here, and at this little space it will probably fail in a way that does not \
             mention the disk"
        )),
        DiskMoment::BeforeLaunch if free < LOW => {
            Some(format!("{mb} MB free on {at}; Roblox writes its storage and asset cache here"))
        }
        DiskMoment::AfterExit if free < CRITICAL => Some(format!(
            "the client stopped with only {mb} MB free on {at}. A failed write is the \
             most likely cause: the engine does not report a full disk, it fails somewhere \
             unrelated to it"
        )),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DiskMoment {
    BeforeLaunch,
    AfterExit,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// `df` refuses `-P` beside `--output`, so this answered "unknown" for
    /// every path and neither warning was ever printed.
    #[test]
    fn free_space_can_actually_be_asked() {
        assert!(free_bytes(&std::env::temp_dir()).is_some());
    }

    /// A warning on every launch is one nobody reads.
    #[test]
    fn a_healthy_disk_is_silent() {
        let p = Path::new("/tmp");
        assert!(disk_warning(50 * 1024 * 1024 * 1024, DiskMoment::BeforeLaunch, p).is_none());
        assert!(disk_warning(50 * 1024 * 1024 * 1024, DiskMoment::AfterExit, p).is_none());
    }

    /// Before a launch there is time to act, so a merely low disk is worth a line.
    /// Afterwards "you were a bit low" explains nothing.
    #[test]
    fn low_warns_only_before_a_launch() {
        let p = Path::new("/tmp");
        let low = 1024 * 1024 * 1024;
        assert!(disk_warning(low, DiskMoment::BeforeLaunch, p).is_some());
        assert!(disk_warning(low, DiskMoment::AfterExit, p).is_none());
    }

    /// The engine does not report a failed write, so a client that stopped on a
    /// nearly full disk has to.
    #[test]
    fn a_nearly_full_disk_is_named_at_both_moments() {
        let p = Path::new("/home/someone/.local/share/cordial/profiles/x/files");
        let critical = 100 * 1024 * 1024;

        let before = disk_warning(critical, DiskMoment::BeforeLaunch, p).expect("a warning");
        assert!(before.contains("100 MB free"), "{before}");
        assert!(before.contains("asset cache"), "{before}");

        let after = disk_warning(critical, DiskMoment::AfterExit, p).expect("a warning");
        assert!(after.contains("the client stopped"), "{after}");
        assert!(after.contains("does not report a full disk"), "{after}");
        // And it names where, because a machine has more than one filesystem
        // and the profile is not always on the one the user is watching.
        assert!(after.contains("profiles/x/files"), "{after}");
    }
}
