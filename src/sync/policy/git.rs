//! Checked Git configuration, worktree policy discovery, and Git's view of the
//! files of a working tree.

use std::collections::HashSet;
use std::ffi::OsStr;
#[cfg(unix)]
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use super::{Sources, State};
use crate::sync::blocking::Cancellation;

pub(super) struct Configuration {
    directory: PathBuf,
    fingerprint: Option<blake3::Hash>,
    pub(super) excludes: Option<PathBuf>,
}

impl Configuration {
    pub(super) fn load(
        directory: &Path,
        sources: &mut Sources,
        cancellation: &Cancellation,
    ) -> Result<Self> {
        // Git silently skips an unreadable global config. Check the paths that
        // select global configuration before asking Git to resolve includes.
        let candidates = global_config_paths()
            .into_iter()
            .map(|path| absolute(directory, &path));
        let mut configured = false;
        for path in candidates {
            configured |= sources.read(&path)?.is_some();
        }
        let Some((listed, excludes)) = query(directory, cancellation)? else {
            ensure!(
                !configured,
                "Git is required to validate configured source exclusions"
            );
            ensure!(
                !directory
                    .ancestors()
                    .any(|path| path.join(".git").try_exists().unwrap_or(true)),
                "Git is required to validate checkout source policy"
            );
            return Ok(Self {
                directory: directory.to_path_buf(),
                fingerprint: None,
                excludes: default_excludes(),
            });
        };
        // --null keeps origin paths separate from config values. Values can
        // contain credentials, so no command output is included in diagnostics.
        let fields: Vec<_> = listed.split(|byte| *byte == 0).collect();
        for pair in fields[..fields.len().saturating_sub(1)].chunks(2) {
            ensure!(
                pair.len() == 2,
                "Git returned an invalid configuration listing"
            );
            if let Some(origin) = pair[0].strip_prefix(b"file:") {
                let path = absolute(directory, &path_from_bytes(origin)?);
                sources.read(&path)?;
            }
        }
        let fingerprint = Some(fingerprint(&listed, excludes.as_deref()));
        let excludes = match excludes {
            // Git treats an explicitly empty value as disabled. Only an absent
            // setting selects the XDG default ignore file.
            Some(path) if path.as_os_str().is_empty() => None,
            Some(path) => Some(absolute(directory, &path)),
            None => default_excludes(),
        };
        Ok(Self {
            directory: directory.to_path_buf(),
            fingerprint,
            excludes,
        })
    }

    pub(super) fn verify(&self, cancellation: &Cancellation) -> Result<()> {
        let current = query(&self.directory, cancellation)?
            .map(|(listed, excludes)| fingerprint(&listed, excludes.as_deref()));
        ensure!(
            current == self.fingerprint,
            "Git source policy changed during sync; retry sync"
        );
        Ok(())
    }
}

fn fingerprint(listed: &[u8], excludes: Option<&Path>) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    hash.update(listed);
    hash.update(b"\0");
    if let Some(path) = excludes {
        hash.update(path.as_os_str().as_encoded_bytes());
    }
    hash.finalize()
}

fn query(
    directory: &Path,
    cancellation: &Cancellation,
) -> Result<Option<(Vec<u8>, Option<PathBuf>)>> {
    let Some((status, listed)) = run_git(
        directory,
        &["config", "--null", "--show-origin", "--list", "--includes"],
        None,
        &CONFIGURATION_QUERY,
        cancellation,
    )?
    else {
        return Ok(None);
    };
    ensure!(
        status == 0,
        "Git could not read source policy configuration (exit {status})"
    );
    // The complete resolved listing already proves when this key is absent.
    // Only an explicit value needs a second process for Git's path expansion;
    // keep that expansion in the fingerprint when it exists.
    let has_excludes = listed
        .split(|byte| *byte == 0)
        .enumerate()
        .any(|(index, field)| {
            index % 2 == 1
                && (field == b"core.excludesfile" || field.starts_with(b"core.excludesfile\n"))
        });
    if !has_excludes {
        return Ok(Some((listed, None)));
    }
    let (_, excludes) = run_git(
        directory,
        &["config", "--null", "--path", "--get", "core.excludesfile"],
        None,
        &CONFIGURATION_QUERY,
        cancellation,
    )?
    .context("Git became unavailable while reading source policy")?;
    let excludes = if excludes.is_empty() {
        None
    } else {
        Some(path_from_bytes(
            excludes
                .strip_suffix(&[0])
                .context("invalid Git excludes path response")?,
        )?)
    };
    Ok(Some((listed, excludes)))
}

fn global_config_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if std::env::var_os("GIT_CONFIG_NOSYSTEM").is_none() {
        if let Some(path) = std::env::var_os("GIT_CONFIG_SYSTEM") {
            paths.push(path.into());
        } else if cfg!(unix) {
            paths.push(PathBuf::from("/etc/gitconfig"));
        }
    }
    if let Some(path) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        paths.push(path.into());
    } else {
        if let Some(home) = git_home_dir() {
            paths.push(home.join(".gitconfig"));
        }
        if let Some(base) = xdg_config_dir() {
            paths.push(base.join("git/config"));
        }
    }
    paths
}

fn xdg_config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| git_home_dir().map(|home| home.join(".config")))
}

fn git_home_dir() -> Option<PathBuf> {
    // Git honors HOME on Windows too, where the native profile directory can
    // differ from a portable Git installation's configured home directory.
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
}

fn default_excludes() -> Option<PathBuf> {
    xdg_config_dir().map(|base| base.join("git/ignore"))
}

/// Resolve .git files and commondir files used by linked worktrees. Track both
/// indirections so retargeting either one invalidates the policy snapshot.
pub(super) fn common_directory(directory: &Path, sources: &mut Sources) -> Result<Option<PathBuf>> {
    let marker = directory.join(".git");
    let (state, bytes) = sources.observe(&marker)?;
    let git_dir = match state {
        State::Missing => return Ok(None),
        State::Directory(target) => target,
        State::File(_) => {
            let bytes = bytes.context("Git directory marker has no content")?;
            let value = bytes
                .strip_prefix(b"gitdir: ")
                .context("invalid Git directory marker")?;
            let value = without_line_ending(value);
            ensure!(!value.is_empty(), "empty Git directory marker");
            absolute(directory, &path_from_bytes(value)?)
        }
    };
    let common = match sources.read(&git_dir.join("commondir"))? {
        Some(bytes) => {
            let value = without_line_ending(&bytes);
            ensure!(!value.is_empty(), "empty Git common directory");
            absolute(&git_dir, &path_from_bytes(value)?)
        }
        None => git_dir.clone(),
    };
    let common = std::fs::canonicalize(common).context("resolve Git common directory")?;
    sources.read(&common.join("config"))?;
    sources.read(&git_dir.join("config.worktree"))?;
    Ok(Some(common))
}

fn without_line_ending(bytes: &[u8]) -> &[u8] {
    bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(bytes)
}

fn absolute(directory: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        directory.join(path)
    }
}

#[cfg_attr(
    unix,
    expect(
        clippy::unnecessary_wraps,
        reason = "Unix paths are arbitrary bytes; other platforms can reject the encoding"
    )
)]
fn path_from_bytes(bytes: &[u8]) -> Result<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(OsString::from_vec(bytes.to_vec()).into())
    }
    #[cfg(not(unix))]
    {
        Ok(PathBuf::from(
            std::str::from_utf8(bytes).context("Git policy path is not UTF-8")?,
        ))
    }
}

struct Capture {
    path: PathBuf,
    file: File,
}

impl Capture {
    fn new() -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            ".semctl-{:012x}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let file = crate::config::create_private_new(&path)?;
        Ok(Self { path, file })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // This private scratch file contains no live state. A failed cleanup
        // only leaves an owner-readable temporary file.
        let _ = std::fs::remove_file(&self.path);
    }
}

struct GitChild(Child);

impl Drop for GitChild {
    fn drop(&mut self) {
        // Killing an already-exited child is harmless. Always reap the child,
        // including when cancellation or a configuration timeout returns early.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The limits of one Git query: the bytes of its output and its run time.
struct QueryBounds {
    output_bytes: u64,
    timeout: Duration,
}

/// A configuration query prints a few kilobytes and finishes at once. The
/// limits only stop a Git process that hangs or prints without end.
const CONFIGURATION_QUERY: QueryBounds = QueryBounds {
    output_bytes: 16 * 1024 * 1024,
    timeout: Duration::from_secs(10),
};

/// A file listing prints one line for each file of the working tree, and an
/// untracked tree can take Git some time to read. The output limit admits a
/// tree of more than a million files with long paths.
const LISTING_QUERY: QueryBounds = QueryBounds {
    output_bytes: 256 * 1024 * 1024,
    timeout: Duration::from_secs(120),
};

/// The files of Git's view of the working tree below `root`: every tracked
/// file, and every untracked file that no Git exclusion matches. The paths are
/// relative to `root` and end with a NUL byte. Git lists an untracked nested
/// repository as one directory path with a trailing slash, and a tracked file
/// once for each unmerged stage.
pub(super) fn list_files(root: &Path, cancellation: &Cancellation) -> Result<Vec<u8>> {
    let (status, listed) = run_git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
        None,
        &LISTING_QUERY,
        cancellation,
    )?
    .context("Git is required to list the files of a checkout")?;
    ensure!(
        status == 0,
        "Git could not list checkout files (exit {status})"
    );
    Ok(listed)
}

/// The paths of `paths`, relative to `root`, that a Git exclusion matches.
/// Git never reports a tracked path, because exclusions do not apply to it.
pub(super) fn ignored(
    root: &Path,
    paths: &[String],
    cancellation: &Cancellation,
) -> Result<HashSet<String>> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    let (_, output) = run_git(
        root,
        &["check-ignore", "-z", "--stdin"],
        Some(&input),
        &LISTING_QUERY,
        cancellation,
    )?
    .context("Git is required to match checkout exclusions")?;
    output
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| {
            std::str::from_utf8(path)
                .map(str::to_string)
                .context("Git returned an excluded path that is not UTF-8")
        })
        .collect()
}

/// Run one Git query in `directory`. `None` means that no Git executable is
/// installed. Exit status 1 is an answer, such as "no match"; a higher status
/// is a failure.
fn run_git(
    directory: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    bounds: &QueryBounds,
    cancellation: &Cancellation,
) -> Result<Option<(i32, Vec<u8>)>> {
    let mut command = Command::new(OsStr::new("git"));
    command.arg("-C").arg(directory).args(args);
    run_git_command(command, input, bounds, cancellation)
}

fn run_git_command(
    mut command: Command,
    input: Option<&[u8]>,
    bounds: &QueryBounds,
    cancellation: &Cancellation,
) -> Result<Option<(i32, Vec<u8>)>> {
    cancellation.check()?;
    let capture = Capture::new()?;
    // Disk handles avoid the Git for Windows anonymous-pipe startup hang, for
    // the input as for the output. The request file lives until the child ends.
    let request = input
        .map(|bytes| -> Result<Capture> {
            let mut request = Capture::new()?;
            request
                .file
                .write_all(bytes)
                .context("write Git query input")?;
            Ok(request)
        })
        .transpose()?;
    let stdin = match &request {
        Some(request) => Stdio::from(File::open(&request.path).context("open Git query input")?),
        None => Stdio::null(),
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        // A console-less daemon must not allocate a console for each query.
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    command
        .stdin(stdin)
        .stdout(capture.file.try_clone()?)
        .stderr(Stdio::null());
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("start Git query"),
    };
    let mut child = GitChild(child);
    let deadline = Instant::now() + bounds.timeout;
    let status = loop {
        cancellation.check()?;
        if let Some(status) = child.0.try_wait().context("wait for Git query")? {
            break status;
        }
        ensure!(Instant::now() < deadline, "Git query timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    let status = status.code().context("Git query was interrupted")?;
    ensure!(
        status == 0 || status == 1,
        "Git query failed (exit {status})"
    );
    let output = File::open(&capture.path).context("read Git query response")?;
    let mut bytes = Vec::new();
    output
        .take(bounds.output_bytes + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= bounds.output_bytes,
        "Git query response exceeds {} bytes",
        bounds.output_bytes
    );
    Ok(Some((status, bytes)))
}

#[cfg(all(test, windows))]
mod tests {
    use super::{CONFIGURATION_QUERY, Cancellation, Command, run_git_command};

    #[test]
    fn git_policy_query_does_not_allocate_a_console() {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "codebase::git::tests::git_child_has_no_console",
                "--nocapture",
            ])
            .env("SEMCTL_TEST_GIT_CONSOLE", "1");
        let (status, output) = run_git_command(
            command,
            None,
            &CONFIGURATION_QUERY,
            &Cancellation::default(),
        )
        .unwrap()
        .expect("console probe is available");
        assert_eq!(
            status,
            0,
            "Git policy query allocated a console: {}",
            String::from_utf8_lossy(&output)
        );
        assert!(String::from_utf8_lossy(&output).contains("console-free Git probe"));
    }
}
