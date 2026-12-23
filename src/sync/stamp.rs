//! File stamps that prove unchanged content without a read.
//!
//! A [`Stamp`] is the size, the change time, the modification time, and the
//! file id of a regular file. The change time is `ctime` on Unix and
//! `ChangeTime` on Windows. The operating system sets it to the current time
//! at each write of the file and at each change of its metadata. A program
//! can restore the modification time, but that restore is itself a metadata
//! change and moves the change time. A scan reads a file when one part of its
//! stamp differs from the cached stamp.
//!
//! # Changes that a scan sees
//!
//! - A write in place, also with the old size and a restored modification
//!   time: the change time moves.
//! - A replacement by a rename or a copy, also with restored times: the file
//!   id differs, and the rename moves the change time.
//! - A write right after the scan. Two changes within one step of the clock
//!   get the same change time, so [`settled`] gives no stamp to a file whose
//!   change time is not [`SETTLING_SECONDS`] older than the clock of the file
//!   system. The next scan reads that file again. Git calls this case a racy
//!   index entry. The scan takes the clock before its first read, so a write
//!   during a read or after it is newer than each stamp that the scan keeps.
//! - A write through another name of the file (a hard link). On Unix the
//!   names share one inode. An NTFS directory holds a copy of the stamp for
//!   each name and updates only the copy of the name that a program used. So
//!   a file with more than one name gets no stamp on Windows. A new link
//!   moves the change time of the name that it copies.
//! - A clock that goes back: stamps are compared for equality, not for order.
//!
//! # Volumes without a dependable change time
//!
//! A file on such a volume gets no stamp, and each scan reads it. Only file
//! systems that are known to keep the change time give stamps: a local NTFS
//! volume on Windows, APFS and HFS+ on macOS, and the common local file
//! systems on Linux. FAT keeps no change time. A network file system can
//! answer from an old copy of the attributes. `ReFS` is not verified.
//!
//! # Changes that no stamp shows
//!
//! - On Windows, a write through a memory map does not move any time of the
//!   file. On Unix it moves the change time at the first write to a clean
//!   page, and not at each later write.
//! - On Windows, a directory shows a write only after the program flushes or
//!   closes its handle. The scan after that sees it.
//! - A Windows program can set the change time with a call that exists only
//!   for that purpose (`FILE_BASIC_INFO`). `SetFileTime` cannot set it.
//! - A write to the volume below the file system.
//!
//! Git has the same limits for its index. A removed `sync-cache/` makes the
//! next `semctl index` read every file.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::fs::File;

use serde::{Deserialize, Serialize};

use super::scratch::Scratch;
#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

#[cfg(unix)]
pub(super) use unix::Listing;
#[cfg(windows)]
pub(super) use windows::Listing;

/// How much older than the clock a change time must be, in seconds. It covers
/// the coarsest change time of the accepted file systems (one second on HFS+)
/// and one more step for the rounding.
const SETTLING_SECONDS: i64 = 2;

/// The identity of the content of one regular file, without its content.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct Stamp {
    /// The size in bytes.
    pub(super) size: u64,
    /// The change time, in the unit of the platform.
    changed: i64,
    /// The modification time, in the unit of the platform.
    modified: i64,
    /// The high and the low half of the file id. Unix uses the low half only.
    file_id: (u64, u64),
}

/// What a directory tells about one name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Listed {
    Directory,
    /// A regular file on a volume that keeps change times.
    File(Stamp),
}

/// The stamp of an open file. `None` when the file is not regular, or when
/// its directory can hold an old stamp of it.
pub(super) fn of_file(file: &File) -> Option<Stamp> {
    platform::of_file(file).ok().flatten()
}

/// The clock of the local file systems now, as a change time: the stamp of a
/// new file in the temporary directory. All local file systems of a computer
/// take their times from one kernel clock. `None` when the temporary
/// directory is on a volume that gives no stamps.
pub(super) fn clock() -> Option<i64> {
    let scratch = Scratch::new().ok()?;
    if !platform::keeps_change_times(&scratch.file) {
        return None;
    }
    of_file(&scratch.file).map(|stamp| stamp.changed)
}

/// The stamp that a scan may keep for a file that it read. `listed` is the
/// stamp in the directory, and `opened` is the stamp of the open file before
/// the read. Both must agree, because the next scan reads only the directory.
/// `clock` is the time of the file system before the first read of the scan.
pub(super) fn settled(
    listed: Option<Stamp>,
    opened: Option<Stamp>,
    clock: Option<i64>,
) -> Option<Stamp> {
    let latest = clock?.checked_sub(SETTLING_SECONDS * platform::UNITS_PER_SECOND)?;
    listed.filter(|stamp| listed == opened && stamp.changed > 0 && stamp.changed < latest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn listed(directory: &Path, name: &str) -> Option<Listed> {
        Listing::read(&fs::canonicalize(directory).unwrap())
            .unwrap()
            .get(name)
    }

    #[test]
    fn a_directory_and_an_open_file_give_one_stamp() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("größe 1.rs");
        fs::write(&path, "fn main() {}\n").unwrap();
        fs::create_dir(temp.path().join("src")).unwrap();

        let opened = of_file(&File::open(&path).unwrap()).unwrap();

        assert_eq!(opened.size, 13);
        assert_eq!(
            listed(temp.path(), "größe 1.rs"),
            Some(Listed::File(opened))
        );
        assert_eq!(listed(temp.path(), "src"), Some(Listed::Directory));
        assert_eq!(listed(temp.path(), "absent.rs"), None);
    }

    /// More entries than one answer of the operating system holds.
    #[test]
    fn a_large_directory_is_listed_whole() {
        let temp = tempfile::tempdir().unwrap();
        let names: Vec<_> = (0..1_500)
            .map(|n| format!("a_generated_file_with_a_long_name_{n}.rs"))
            .collect();
        for name in &names {
            fs::write(temp.path().join(name), name).unwrap();
        }
        let listing = Listing::read(&fs::canonicalize(temp.path()).unwrap()).unwrap();
        for name in &names {
            let Some(Listed::File(stamp)) = listing.get(name) else {
                panic!("{name} is not listed");
            };
            assert_eq!(stamp.size, name.len() as u64, "{name}");
        }
    }

    #[test]
    fn only_an_agreed_and_old_change_time_is_kept() {
        let stamp = |changed| Stamp {
            size: 1,
            changed,
            modified: 1,
            file_id: (0, 1),
        };
        let clock = 100 * platform::UNITS_PER_SECOND;
        let old = clock - SETTLING_SECONDS * platform::UNITS_PER_SECOND - 1;
        for (case, listed, opened, clock, kept) in [
            ("old", Some(old), Some(old), Some(clock), true),
            ("racy", Some(old + 1), Some(old + 1), Some(clock), false),
            (
                "newer than the clock",
                Some(clock + 1),
                Some(clock + 1),
                Some(clock),
                false,
            ),
            (
                "the directory is late",
                Some(old - 1),
                Some(old),
                Some(clock),
                false,
            ),
            ("no change time", Some(0), Some(0), Some(clock), false),
            (
                "no stamp in the directory",
                None,
                Some(old),
                Some(clock),
                false,
            ),
            ("no stamp of the file", Some(old), None, Some(clock), false),
            ("no clock", Some(old), Some(old), None, false),
        ] {
            let result = settled(listed.map(stamp), opened.map(stamp), clock);
            assert_eq!(result, listed.map(stamp).filter(|_| kept), "{case}");
        }
    }

    #[test]
    fn the_clock_is_not_before_a_file_that_exists() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("main.rs");
        fs::write(&path, "fn main() {}\n").unwrap();
        let stamp = of_file(&File::open(&path).unwrap()).unwrap();
        assert!(clock().unwrap() >= stamp.changed);
    }
}
