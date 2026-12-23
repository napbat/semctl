//! Stamps from the metadata of each name of a directory.

use std::fs::{self, File, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::{Listed, Stamp};

/// Unix file times are kept here as nanoseconds.
pub(super) const UNITS_PER_SECOND: i64 = 1_000_000_000;

/// A directory whose names are looked up on demand: one metadata call for a
/// name costs about as much as one entry of a listing.
#[derive(Debug, Default)]
pub(in crate::sync) struct Listing(Option<PathBuf>);

impl Listing {
    /// Open `directory`. The listing is empty when the volume does not give
    /// dependable stamps.
    pub(in crate::sync) fn read(directory: &Path) -> io::Result<Self> {
        let keeps = keeps_change_times(&File::open(directory)?);
        Ok(Self(keeps.then(|| directory.to_path_buf())))
    }

    pub(in crate::sync) fn get(&self, name: &str) -> Option<Listed> {
        let metadata = fs::symlink_metadata(self.0.as_ref()?.join(name)).ok()?;
        if metadata.is_dir() {
            return Some(Listed::Directory);
        }
        stamp(&metadata).map(Listed::File)
    }
}

/// The stamp of a regular file. The names of a file share one inode, so a
/// write through any name moves the change time that each name shows.
fn stamp(metadata: &Metadata) -> Option<Stamp> {
    metadata.is_file().then_some(())?;
    let nanoseconds = |seconds: i64, rest: i64| {
        seconds
            .checked_mul(UNITS_PER_SECOND)
            .and_then(|time| time.checked_add(rest))
    };
    Some(Stamp {
        size: metadata.len(),
        changed: nanoseconds(metadata.ctime(), metadata.ctime_nsec())?,
        modified: nanoseconds(metadata.mtime(), metadata.mtime_nsec())?,
        file_id: (0, metadata.ino()),
    })
}

/// The stamp of an open file.
pub(super) fn of_file(file: &File) -> io::Result<Option<Stamp>> {
    Ok(stamp(&file.metadata()?))
}

/// The local file systems of Linux that keep the change time in the inode, by
/// the magic number that `statfs` gives (`linux/magic.h` and the sources of
/// ZFS and bcachefs).
#[cfg(target_os = "linux")]
const LOCAL_FILE_SYSTEMS: [u32; 8] = [
    0xEF53,      // ext2, ext3, ext4
    0x5846_5342, // XFS
    0x9123_683E, // Btrfs
    0xF2F5_2010, // F2FS
    0xCA45_1A4E, // bcachefs
    0x2FC1_2FC1, // ZFS
    0x0102_1994, // tmpfs
    0x794C_7630, // overlayfs
];

/// Whether the volume of `file` is a known local file system. Any failure
/// means no.
#[cfg(target_os = "linux")]
pub(super) fn keeps_change_times(file: &File) -> bool {
    rustix::fs::fstatfs(file).is_ok_and(|volume| {
        LOCAL_FILE_SYSTEMS
            .iter()
            .any(|known| i128::from(volume.f_type) == i128::from(*known))
    })
}

/// Whether the volume of `file` is a known local file system. Any failure
/// means no.
#[cfg(target_os = "macos")]
pub(super) fn keeps_change_times(file: &File) -> bool {
    rustix::fs::fstatfs(file).is_ok_and(|volume| {
        let name: Vec<u8> = volume
            .f_fstypename
            .iter()
            .map(|character| character.cast_unsigned())
            .take_while(|character| *character != 0)
            .collect();
        name == b"apfs" || name == b"hfs"
    })
}

/// No file system of another Unix is verified, so each scan reads every file.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn keeps_change_times(_file: &File) -> bool {
    false
}
