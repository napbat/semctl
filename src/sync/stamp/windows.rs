//! Stamps from one listing of a directory, without an open of each file.

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_EXTD_DIR_INFO, FILE_ID_INFO, FILE_INFO_BY_HANDLE_CLASS,
    FILE_LIST_DIRECTORY, FILE_STANDARD_INFO, FileBasicInfo, FileIdExtdDirectoryInfo, FileIdInfo,
    FileRemoteProtocolInfo, FileStandardInfo, GetFileInformationByHandleEx,
    GetVolumeInformationByHandleW,
};

use super::{Listed, Stamp};

/// Windows file times count units of 100 nanoseconds.
pub(super) const UNITS_PER_SECOND: i64 = 10_000_000;

/// The size of one answer of a directory listing, in bytes. It holds about a
/// hundred entries, more than most source directories have.
const LISTING_BYTES: usize = 16 * 1024;

/// More characters than the name of any file system has.
const FILE_SYSTEM_NAME_CHARACTERS: usize = 32;

/// Memory for the answer to one query, aligned for every information type.
#[repr(C, align(8))]
struct Answer<const N: usize>([u8; N]);

/// The entries of one directory by name. An entry with a reparse point is not
/// in it: such an entry can be a link, and only its own metadata tells.
#[derive(Debug, Default)]
pub(in crate::sync) struct Listing(HashMap<String, Listed>);

impl Listing {
    /// List `directory`. The listing is empty when the volume does not give
    /// dependable stamps.
    pub(in crate::sync) fn read(directory: &Path) -> io::Result<Self> {
        let directory = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(directory)?;
        let mut listing = Self::default();
        if !keeps_change_times(&directory) {
            return Ok(listing);
        }
        let mut answer = Box::new(Answer([0; LISTING_BYTES]));
        loop {
            if let Err(error) = query(&directory, FileIdExtdDirectoryInfo, &mut answer) {
                return if is_error(&error, ERROR_NO_MORE_FILES) {
                    Ok(listing)
                } else {
                    Err(error)
                };
            }
            listing
                .add(&answer.0)
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
        }
    }

    pub(in crate::sync) fn get(&self, name: &str) -> Option<Listed> {
        self.0.get(name).copied()
    }

    /// Add the chained entries of one answer. `None` means that the answer
    /// does not have the documented shape.
    fn add(&mut self, answer: &[u8]) -> Option<()> {
        let mut rest = answer;
        loop {
            let length = word(rest, offset_of!(FILE_ID_EXTD_DIR_INFO, FileNameLength))? as usize;
            let start = offset_of!(FILE_ID_EXTD_DIR_INFO, FileName);
            let name: Vec<u16> = rest
                .get(start..start.checked_add(length)?)?
                .as_chunks()
                .0
                .iter()
                .map(|unit| u16::from_le_bytes(*unit))
                .collect();
            let attributes = word(rest, offset_of!(FILE_ID_EXTD_DIR_INFO, FileAttributes))?;
            // A manifest path is UTF-8, so no manifest path has another name.
            if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
                && let Ok(name) = String::from_utf16(&name)
            {
                let entry = if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
                    Listed::File(entry_stamp(rest)?)
                } else {
                    Listed::Directory
                };
                self.0.insert(name, entry);
            }
            match word(rest, offset_of!(FILE_ID_EXTD_DIR_INFO, NextEntryOffset))? {
                0 => return Some(()),
                next => rest = rest.get(next as usize..)?,
            }
        }
    }
}

fn entry_stamp(entry: &[u8]) -> Option<Stamp> {
    let id = offset_of!(FILE_ID_EXTD_DIR_INFO, FileId);
    Some(Stamp {
        size: long(entry, offset_of!(FILE_ID_EXTD_DIR_INFO, EndOfFile))?,
        changed: long(entry, offset_of!(FILE_ID_EXTD_DIR_INFO, ChangeTime))?.cast_signed(),
        modified: long(entry, offset_of!(FILE_ID_EXTD_DIR_INFO, LastWriteTime))?.cast_signed(),
        file_id: (long(entry, id + size_of::<u64>())?, long(entry, id)?),
    })
}

fn word(bytes: &[u8], offset: usize) -> Option<u32> {
    let field = bytes.get(offset..)?.first_chunk()?;
    Some(u32::from_le_bytes(*field))
}

fn long(bytes: &[u8], offset: usize) -> Option<u64> {
    let field = bytes.get(offset..)?.first_chunk()?;
    Some(u64::from_le_bytes(*field))
}

/// The stamp of an open file. A file with more than one name has none: a
/// write through another name does not reach the directory of this name.
pub(super) fn of_file(file: &File) -> io::Result<Option<Stamp>> {
    let mut answer = Answer([0; size_of::<FILE_STANDARD_INFO>()]);
    query(file, FileStandardInfo, &mut answer)?;
    let links = word(&answer.0, offset_of!(FILE_STANDARD_INFO, NumberOfLinks));
    let size = long(&answer.0, offset_of!(FILE_STANDARD_INFO, EndOfFile));
    let mut answer = Answer([0; size_of::<FILE_BASIC_INFO>()]);
    query(file, FileBasicInfo, &mut answer)?;
    let changed = long(&answer.0, offset_of!(FILE_BASIC_INFO, ChangeTime));
    let modified = long(&answer.0, offset_of!(FILE_BASIC_INFO, LastWriteTime));
    let attributes = word(&answer.0, offset_of!(FILE_BASIC_INFO, FileAttributes));
    let mut answer = Answer([0; size_of::<FILE_ID_INFO>()]);
    query(file, FileIdInfo, &mut answer)?;
    let id = offset_of!(FILE_ID_INFO, FileId);
    let low = long(&answer.0, id);
    let high = long(&answer.0, id + size_of::<u64>());
    let special = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
    if links != Some(1) || attributes.is_none_or(|attributes| attributes & special != 0) {
        return Ok(None);
    }
    Ok(size.zip(changed).zip(modified).zip(high.zip(low)).map(
        |(((size, changed), modified), file_id)| Stamp {
            size,
            changed: changed.cast_signed(),
            modified: modified.cast_signed(),
            file_id,
        },
    ))
}

/// Whether the volume of `file` is a local NTFS volume. Any failure means no.
pub(super) fn keeps_change_times(file: &File) -> bool {
    // The query names the protocol of a remote volume, and a local volume has
    // none: it refuses the query with this error.
    let mut protocol = Answer([0; 256]);
    let local = query(file, FileRemoteProtocolInfo, &mut protocol)
        .is_err_and(|error| is_error(&error, ERROR_INVALID_PARAMETER));
    local && file_system(file).is_ok_and(|name| name == "NTFS")
}

fn is_error(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code.cast_signed())
}

/// The name of the file system that holds `file`.
#[expect(
    unsafe_code,
    reason = "GetVolumeInformationByHandleW is a Win32 call that no dependency wraps"
)]
fn file_system(file: &File) -> io::Result<String> {
    let mut name = [0_u16; FILE_SYSTEM_NAME_CHARACTERS];
    // SAFETY: the handle is open for the lifetime of `file`. `name` is a
    // writable buffer of the stated count of characters, and the API permits a
    // null pointer for each other answer.
    let succeeded = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            name.as_mut_ptr(),
            u32::try_from(name.len()).map_err(io::Error::other)?,
        )
    };
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }
    let length = name.iter().position(|unit| *unit == 0).unwrap_or(0);
    Ok(String::from_utf16_lossy(&name[..length]))
}

/// Fill `answer` with the information `class` of `file`.
#[expect(
    unsafe_code,
    reason = "GetFileInformationByHandleEx is a Win32 call that no dependency wraps"
)]
fn query<const N: usize>(
    file: &File,
    class: FILE_INFO_BY_HANDLE_CLASS,
    answer: &mut Answer<N>,
) -> io::Result<()> {
    let length = u32::try_from(N).map_err(io::Error::other)?;
    // SAFETY: the handle is open for the lifetime of `file`. `answer` is
    // writable for `length` bytes and has the alignment of the widest field of
    // an information type. Its bytes are plain integers, so every answer is a
    // valid value.
    let succeeded = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            class,
            answer.0.as_mut_ptr().cast::<c_void>(),
            length,
        )
    };
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
