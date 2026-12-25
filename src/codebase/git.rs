//! Git-subprocess layer for checkout metadata and root discovery: read the
//! working copy's `origin` remote, HEAD revision/branch, and dirty state via
//! `git -C dir`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::{Output, Stdio};

use tokio::process::Command;

#[cfg(windows)]
use crate::sync::scratch::Scratch;

/// The `origin` remote URL of the git repo at `dir`, if any.
pub(super) async fn git_remote(dir: &Path) -> Option<String> {
    let remote = git_capture(dir, &["remote", "get-url", "origin"]).await?;
    sanitized_remote(&remote)
}

/// Remote metadata excludes passwords and HTTP credentials. SSH user names
/// remain part of the identity because they can select different repositories.
fn sanitized_remote(remote: &str) -> Option<String> {
    if remote.contains("://") {
        let mut url = reqwest::Url::parse(remote).ok()?;
        if url.scheme() != "ssh" && !url.username().is_empty() {
            url.set_username("").ok()?;
        }
        if url.password().is_some() {
            url.set_password(None).ok()?;
        }
        url.set_query(None);
        url.set_fragment(None);
        return Some(url.to_string());
    }
    // A scp-style path can be relative to the SSH user's home directory.
    // Removing that user would collapse distinct repository identities.
    Some(remote.to_string())
}

/// The repository variables that `git rev-parse --local-env-vars` lists.
///
/// A Git hook exports them to its children. Every semctl query names its
/// repository with `git -C dir`, and an inherited `GIT_DIR` or
/// `GIT_INDEX_FILE` would make Git answer about the hook's repository instead
/// of `dir`. A `git init` under an inherited `GIT_DIR` would also write into
/// that repository's configuration.
const LOCAL_ENV_VARS: [&str; 15] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// A `git -C dir` command that ignores inherited repository variables, so Git
/// discovers the repository from `dir` alone.
pub(super) fn git_in(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).kill_on_drop(true);
    for variable in LOCAL_ENV_VARS {
        command.env_remove(variable);
    }
    command
}

/// A synchronous `git --no-optional-locks -C dir` command that clears
/// inherited repository variables and hides the console window on Windows.
pub(crate) fn git_std_command(dir: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command.arg("--no-optional-locks").arg("-C").arg(dir);
    for variable in LOCAL_ENV_VARS {
        command.env_remove(variable);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    command
}

/// Run `git -C dir <args>` and return its trimmed stdout, or `None` if git
/// fails (not a repo, detached, etc.). Uses `tokio::process` with
/// `kill_on_drop` so a caller timeout cancels the direct child rather than
/// leaving a blocking task that delays runtime shutdown. On Windows,
/// [`git_output`] also avoids the anonymous-pipe startup hang that can strand
/// Git's real grandchild beyond that direct-child cleanup.
pub(super) async fn git_capture(dir: &Path, args: &[&str]) -> Option<String> {
    let mut command = git_in(dir);
    command.args(args);
    let out = git_output(&mut command).await.ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Git emits a native absolute path followed by one line terminator. Preserve
/// path whitespace and native bytes instead of applying metadata text trimming.
pub(super) async fn git_working_copy_root(dir: &Path) -> Option<PathBuf> {
    git_path(dir, "--show-toplevel")
        .await
        .filter(|path| path.is_absolute())
}

/// The main worktree of the repository, when `dir` is the root of one of its
/// linked worktrees (`git worktree add`). `None` for a main worktree, a
/// separate clone, a submodule, a worktree of a bare repository, and a folder
/// without Git.
///
/// The `.git` file of a folder can name any repository on the machine. So the
/// repository must also name the folder: Git keeps that back link in the
/// `gitdir` file of the worktree's administrative directory.
pub(super) async fn git_main_worktree(dir: &Path) -> Option<PathBuf> {
    let git_dir = std::fs::canonicalize(dir.join(git_path(dir, "--git-dir").await?)).ok()?;
    let common = std::fs::canonicalize(dir.join(git_path(dir, "--git-common-dir").await?)).ok()?;
    if git_dir == common || common.file_name() != Some(OsStr::new(".git")) {
        return None;
    }
    let back_link = native_path(std::fs::read(git_dir.join("gitdir")).ok()?)?;
    let linked = std::fs::canonicalize(git_dir.join(back_link)).ok()?;
    if linked != std::fs::canonicalize(dir.join(".git")).ok()? {
        return None;
    }
    let main = common.parent()?.to_path_buf();
    let root = std::fs::canonicalize(git_working_copy_root(&main).await?).ok()?;
    (root == main).then_some(main)
}

/// The path that `git rev-parse <option>` prints for `dir`. Git can print it
/// relative to `dir`.
async fn git_path(dir: &Path, option: &str) -> Option<PathBuf> {
    let mut command = git_in(dir);
    command.args(["rev-parse", option]);
    let output = git_output(&mut command).await.ok()?;
    if !output.status.success() {
        return None;
    }
    native_path(output.stdout)
}

/// The path in `bytes`, as Git writes it: native bytes and one line terminator.
#[cfg_attr(
    unix,
    expect(
        clippy::unnecessary_wraps,
        reason = "a path that is not UTF-8 has no native form on Windows"
    )
)]
fn native_path(mut bytes: Vec<u8>) -> Option<PathBuf> {
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        #[cfg(windows)]
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(bytes))
    };
    #[cfg(not(unix))]
    let path = PathBuf::from(String::from_utf8(bytes).ok()?);
    Some(path)
}

/// Capture a Git probe without anonymous output pipes on Windows.
///
/// Git for Windows' MSYS tty detection inspects all three standard handles in
/// the real `mingw64/bin/git.exe` grandchild. An anonymous pipe can wedge that
/// inspection before Git reaches `main`, leaving both the `cmd/git.exe` shim
/// and its grandchild alive forever. MCP stdio makes that failure reproducible.
/// A disk-backed stdout handle plus null stdin/stderr avoids the MSYS pipe path.
/// A probe runs beside a scan, and the temporary directory can be inside the
/// checkout, so the file is a [`Scratch`], which no manifest takes.
#[cfg(windows)]
async fn git_output(command: &mut Command) -> std::io::Result<Output> {
    let stdout = Scratch::new().map_err(std::io::Error::other)?;
    // The daemon has no console to inherit. Redirecting stdio alone still lets
    // Windows allocate a new console for each Git probe.
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let child_stdout = stdout.file.try_clone()?;
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::from(child_stdout))
        .stderr(Stdio::null())
        .status()
        .await?;
    Ok(Output {
        status,
        stdout: std::fs::read(&stdout.path)?,
        stderr: Vec::new(),
    })
}

#[cfg(not(windows))]
async fn git_output(command: &mut Command) -> std::io::Result<std::process::Output> {
    command.output().await
}

/// Where a checkout stands.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Head {
    /// The branch, or `HEAD` when none is checked out.
    pub(super) ref_name: String,
    /// The commit.
    pub(super) revision: String,
    /// Whether the working tree has uncommitted changes.
    pub(super) dirty: bool,
}

/// Where the checkout at `dir` stands, from one `git status`. `None` without Git
/// and in a repository without a commit.
///
/// `--no-optional-locks` keeps this read from writing the index. A plain
/// `git status` rewrites the index when it refreshes stale file times, and the
/// file watcher reports that write, which started the next sync.
pub(super) async fn git_head(dir: &Path) -> Option<Head> {
    let status = git_capture(
        dir,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v2",
            "--branch",
        ],
    )
    .await?;
    parse_head(&status)
}

/// The head in the output of `git status --porcelain=v2 --branch`: header lines
/// (`# branch.oid <commit>`), then one line for each change.
fn parse_head(status: &str) -> Option<Head> {
    let header = |name: &str| {
        status.lines().find_map(|line| {
            line.strip_prefix("# ")?
                .strip_prefix(name)?
                .strip_prefix(' ')
        })
    };
    let revision = header("branch.oid").filter(|oid| *oid != "(initial)")?;
    let branch = header("branch.head")?;
    Some(Head {
        ref_name: if branch == "(detached)" {
            "HEAD"
        } else {
            branch
        }
        .to_string(),
        revision: revision.to_string(),
        dirty: status.lines().any(|line| !line.starts_with("# ")),
    })
}

#[cfg(test)]
mod tests {
    use super::{Head, parse_head, sanitized_remote};

    #[test]
    fn one_status_gives_the_branch_the_commit_and_the_changes() {
        let head = |ref_name: &str, dirty| {
            Some(Head {
                ref_name: ref_name.into(),
                revision: "abc1".into(),
                dirty,
            })
        };
        let change = "1 .M N... 100644 100644 100644 1 1 src/a.rs";
        for (name, status, expected) in [
            (
                "a clean branch with an upstream",
                "# branch.oid abc1\n# branch.head fix/a\n# branch.upstream origin/fix/a\n# branch.ab +1 -0".to_string(),
                head("fix/a", false),
            ),
            (
                "a changed file",
                format!("# branch.oid abc1\n# branch.head main\n{change}"),
                head("main", true),
            ),
            (
                "an untracked file",
                "# branch.oid abc1\n# branch.head main\n? new.rs".to_string(),
                head("main", true),
            ),
            (
                "no branch",
                "# branch.oid abc1\n# branch.head (detached)".to_string(),
                head("HEAD", false),
            ),
            (
                "no commit",
                "# branch.oid (initial)\n# branch.head main\n? new.rs".to_string(),
                None,
            ),
        ] {
            assert_eq!(parse_head(&status), expected, "{name}");
        }
    }

    #[test]
    fn remote_metadata_removes_https_credentials_and_parameters() {
        assert_eq!(
            sanitized_remote(
                "https://oauth2:test-token@example.com/org/repo.git?token=test-query#test-fragment"
            ),
            Some("https://example.com/org/repo.git".into())
        );
        assert_eq!(
            sanitized_remote("https://test-token@example.com/org/repo.git"),
            Some("https://example.com/org/repo.git".into())
        );
    }

    #[test]
    fn remote_metadata_removes_ssh_passwords_and_preserves_user_names() {
        assert_eq!(
            sanitized_remote("ssh://git:test-password@example.com:2222/org/repo.git"),
            Some("ssh://git@example.com:2222/org/repo.git".into())
        );
        assert_eq!(
            sanitized_remote("git@example.com:org/repo.git"),
            Some("git@example.com:org/repo.git".into())
        );
    }

    #[test]
    fn home_relative_ssh_repositories_keep_distinct_user_identities() {
        for (alice, bob) in [
            ("alice@example.com:repo.git", "bob@example.com:repo.git"),
            (
                "ssh://alice@example.com/~/repo.git",
                "ssh://bob@example.com/~/repo.git",
            ),
        ] {
            assert_eq!(sanitized_remote(alice).as_deref(), Some(alice));
            assert_eq!(sanitized_remote(bob).as_deref(), Some(bob));
            assert_ne!(sanitized_remote(alice), sanitized_remote(bob));
        }
    }

    #[test]
    fn ordinary_remote_paths_remain_usable() {
        for remote in [
            "https://example.com/org/repo.git",
            "file:///srv/repo.git",
            "/srv/repo.git",
            "../repo.git",
        ] {
            assert_eq!(sanitized_remote(remote).as_deref(), Some(remote));
        }
    }

    #[test]
    fn malformed_url_credentials_are_not_returned() {
        assert_eq!(
            sanitized_remote("https://user:test-token@[invalid/repo.git"),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    #[expect(unsafe_code, reason = "GetConsoleWindow is a Win32 call")]
    fn git_child_has_no_console() {
        if std::env::var_os("SEMCTL_TEST_GIT_CONSOLE").is_none() {
            return;
        }
        // SAFETY: this query takes no pointers and only inspects this process.
        let window = unsafe { windows_sys::Win32::System::Console::GetConsoleWindow() };
        assert!(
            window.is_null(),
            "Git child has a console window: {window:?}"
        );
        println!("console-free Git probe");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn git_capture_does_not_allocate_a_console() {
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "codebase::git::tests::git_child_has_no_console",
                "--nocapture",
            ])
            .env("SEMCTL_TEST_GIT_CONSOLE", "1")
            .kill_on_drop(true);
        let output = super::git_output(&mut command).await.unwrap();
        assert!(
            output.status.success(),
            "Git probe allocated a console: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("console-free Git probe"));
    }
}
