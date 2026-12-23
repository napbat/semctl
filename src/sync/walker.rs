//! Filesystem walker for `semctl index` and the `semctl mcp` auto-index.
//!
//! Produces the candidate file list both sync paths share, with the stamp of
//! each file from its directory. The scanner then reads and hashes the
//! candidates whose stamp changed. The file set:
//!   - in a Git checkout, Git's view of the working tree: every tracked file,
//!     whatever exclusion or leading dot it has, and every untracked file that
//!     no Git exclusion (`.gitignore`, `info/exclude`, `core.excludesFile`)
//!     matches. A nested repository or linked worktree is another checkout,
//!     as Git treats it. This is the file set of the server pull of a commit;
//!   - in a folder that is not a checkout, every file except those that the
//!     ignore files present in the tree exclude: `.gitignore`, `.ignore`,
//!     `.semctlignore` and the legacy `.semctxignore`, and the Git global
//!     exclusions.
//!
//! No built-in name excludes a file: no build directory of one language, no
//! hidden file, no lock file. Both apply the size cap of the server
//! ([`MAX_FILE_BYTES`]). No rule looks at the content: docstore classifies
//! generated, minified, lock, and binary files for a checkout copy and a
//! pulled copy alike.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use tracing::debug;

use super::blocking::Cancellation;
use super::parallel;
use super::policy::SourcePolicy;
use super::stamp::{Listed, Listing, Stamp};

/// The largest file that a copy holds, in bytes. The server applies the same
/// limit to a manifest and to the files of a pulled commit (`SourceFiles` of
/// semctx), so a larger file is in neither copy.
pub(crate) const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Both names remain supported at the indexing boundary of a folder.
pub(crate) const IGNORE_FILES: &[&str] = &[".semctxignore", ".semctlignore"];

/// A file accepted by the source policy.
#[derive(Debug)]
pub struct Candidate {
    /// Forward-slashed path relative to the walk root (the server's key).
    pub rel: String,
    /// The stamp of the file in its directory. `None` for a symbolic link and
    /// on a volume that gives no dependable stamps: the scanner reads it.
    pub(super) stamp: Option<Stamp>,
}

/// Tunables for [`walk`]. [`Default`] matches what the server indexes.
#[derive(Clone, Copy)]
pub struct WalkOptions {
    /// Skip files larger than this. A file this size uploads in its own PUT
    /// (see `UPLOAD_BATCH_BYTES`), and its Base64 form stays under the
    /// server's request-body limit of about 30 MB.
    pub max_file_bytes: u64,
}

impl Default for WalkOptions {
    fn default() -> Self {
        Self {
            max_file_bytes: MAX_FILE_BYTES,
        }
    }
}

/// Walk `root`, returning the candidate files sorted by path for a stable
/// manifest. Directories, oversized files, and excluded paths are filtered
/// out. No file contents are read.
pub(super) struct WalkResult {
    pub(super) candidates: Vec<Candidate>,
    pub(super) policy: SourcePolicy,
}

pub(super) fn walk(
    root: &Path,
    opts: WalkOptions,
    cancellation: &Cancellation,
) -> Result<WalkResult> {
    cancellation.check()?;
    let metadata =
        fs::metadata(root).with_context(|| format!("read checkout root {}", root.display()))?;
    ensure!(
        metadata.is_dir(),
        "checkout root is not a directory: {}",
        root.display()
    );
    let mut policy = SourcePolicy::load(root, cancellation)?;
    let mut candidates = if policy.is_checkout() {
        checkout_candidates(root, &mut policy, opts, cancellation)?
    } else {
        folder_candidates(root, &mut policy, opts, cancellation)?
    };
    candidates.sort_unstable_by(|a, b| a.rel.cmp(&b.rel));
    Ok(WalkResult { candidates, policy })
}

/// The files that Git lists and that the working tree holds. A tracked file
/// that the working tree deleted is absent. A tracked directory is a
/// submodule: another repository. A symbolic link is a file, as Git stores it.
fn checkout_candidates(
    root: &Path,
    policy: &mut SourcePolicy,
    opts: WalkOptions,
    cancellation: &Cancellation,
) -> Result<Vec<Candidate>> {
    let files = policy.checkout_files(cancellation)?;
    let mut directories: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for rel in &files {
        let (directory, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        directories.entry(directory).or_default().push(name);
    }
    let root = fs::canonicalize(root).context("resolve scan root")?;
    let listed = parallel::map(directories.into_iter().collect(), |(directory, names)| {
        cancellation.check()?;
        directory_candidates(&root, directory, &names, opts)
    })?;
    Ok(listed.into_iter().flatten().collect())
}

/// The files of `names` that one directory of a checkout holds. The directory
/// must resolve inside `root`. This check and one listing serve all its files,
/// so a file whose stamp did not change needs no call of its own.
fn directory_candidates(
    root: &Path,
    directory: &str,
    names: &[&str],
    opts: WalkOptions,
) -> Result<Vec<Candidate>> {
    let resolved = if directory.is_empty() {
        root.to_path_buf()
    } else {
        match fs::canonicalize(root.join(directory)) {
            Ok(resolved) => resolved,
            Err(error) if is_absent(&error) => return Ok(Vec::new()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("resolve checkout directory {directory}"));
            }
        }
    };
    let listing = list(&resolved);
    let mut out = Vec::new();
    for name in names {
        let (size, stamp) = match listing.get(name) {
            Some(Listed::Directory) => continue,
            Some(Listed::File(stamp)) => (stamp.size, Some(stamp)),
            // A link, a name in another letter case, an absent file, or a
            // volume without stamps: only the metadata of the path tells.
            None => {
                let path = resolved.join(name);
                match fs::symlink_metadata(&path) {
                    Ok(metadata) if metadata.is_dir() => continue,
                    Ok(metadata) => (metadata.len(), None),
                    Err(error) if is_absent(&error) => continue,
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("read metadata for {}", path.display()));
                    }
                }
            }
        };
        ensure!(
            resolved.starts_with(root),
            "checkout path escapes its root: {directory}/{name}"
        );
        if size <= opts.max_file_bytes {
            let rel = if directory.is_empty() {
                (*name).to_string()
            } else {
                format!("{directory}/{name}")
            };
            out.push(Candidate { rel, stamp });
        }
    }
    Ok(out)
}

fn is_absent(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// The stamps of `directory`. A failed listing gives none, so the metadata and
/// the read of each file then report the failure or succeed without it.
fn list(directory: &Path) -> Listing {
    Listing::read(directory).unwrap_or_else(|error| {
        debug!(%error, directory = %directory.display(), "no stamps for a directory");
        Listing::default()
    })
}

/// The files of a folder that is not a checkout, by the rules of `policy`.
fn folder_candidates(
    root: &Path,
    policy: &mut SourcePolicy,
    opts: WalkOptions,
    cancellation: &Cancellation,
) -> Result<Vec<Candidate>> {
    let mut pending = vec![root.to_path_buf()];
    let mut out = Vec::new();
    while let Some(directory) = pending.pop() {
        cancellation.check()?;
        policy.load_directory(&directory, cancellation)?;
        let listing = list(&directory);
        for entry in
            fs::read_dir(&directory).with_context(|| format!("walk {}", directory.display()))?
        {
            cancellation.check()?;
            let entry = entry.with_context(|| format!("walk {}", directory.display()))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .with_context(|| format!("read file type for {}", path.display()))?;
            if !file_type.is_dir() && !file_type.is_file() {
                continue;
            }
            if !policy.includes(&path, file_type.is_dir()) {
                continue;
            }
            if file_type.is_dir() {
                pending.push(path);
                continue;
            }
            let stamp = entry.file_name().to_str().and_then(|name| {
                let Some(Listed::File(stamp)) = listing.get(name) else {
                    return None;
                };
                Some(stamp)
            });
            let size = match stamp {
                Some(stamp) => stamp.size,
                None => entry
                    .metadata()
                    .with_context(|| format!("read metadata for {}", path.display()))?
                    .len(),
            };
            if size <= opts.max_file_bytes {
                out.push(Candidate {
                    rel: rel_path(root, &path)?,
                    stamp,
                });
            }
        }
    }
    Ok(out)
}

/// Forward-slashed path of `file` relative to `root` — the form the server keys
/// on. `None` if `file` isn't under `root`.
fn rel_path(root: &Path, file: &Path) -> Result<String> {
    let rel = file
        .strip_prefix(root)
        .context("file is outside the checkout root")?;
    let mut normalized = String::new();
    for component in rel.components() {
        if !normalized.is_empty() {
            normalized.push('/');
        }
        normalized.push_str(
            component
                .as_os_str()
                .to_str()
                .context("file path is not UTF-8")?,
        );
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::tests::git;
    use std::fs;

    fn walk(root: &Path, opts: WalkOptions, cancellation: &Cancellation) -> Result<Vec<Candidate>> {
        super::walk(root, opts, cancellation).map(|walk| walk.candidates)
    }

    fn rels(files: &[Candidate]) -> Vec<&str> {
        files.iter().map(|c| c.rel.as_str()).collect()
    }

    #[test]
    fn honors_nested_gitignore_without_a_git_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // No `.git` is ever created: this only passes with require_git(false).
        fs::create_dir_all(root.join("svc/bin")).unwrap();
        fs::write(root.join("svc/.gitignore"), "bin/\n").unwrap();
        fs::write(root.join("svc/bin/artifact.json"), "{\"built\": true}\n").unwrap();
        fs::write(root.join("svc/main.rs"), "fn main() {}\n").unwrap();

        let files = walk(root, WalkOptions::default(), &Cancellation::default()).unwrap();
        let names = rels(&files);
        assert!(names.contains(&"svc/main.rs"), "got {names:?}");
        assert!(
            !names.iter().any(|n| n.contains("bin/")),
            "nested .gitignore not applied: {names:?}"
        );
    }

    #[test]
    fn a_folder_walk_keeps_lock_minified_hidden_and_vendored_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("real.rs"), "fn a() {}\n").unwrap();
        fs::create_dir_all(root.join("node_modules/dep")).unwrap();
        fs::write(root.join("node_modules/dep/index.js"), "x\n").unwrap();
        fs::create_dir_all(root.join("vendor/lib")).unwrap();
        fs::write(root.join("vendor/lib/source.go"), "package lib\n").unwrap();
        fs::create_dir_all(root.join(".github")).unwrap();
        fs::write(root.join(".github/ci.yml"), "on: push\n").unwrap();
        fs::write(root.join("Cargo.lock"), "[[package]]\n").unwrap();
        fs::write(root.join("app.min.js"), "a\n").unwrap();

        let files = walk(root, WalkOptions::default(), &Cancellation::default()).unwrap();
        assert_eq!(
            rels(&files),
            vec![
                ".github/ci.yml",
                "Cargo.lock",
                "app.min.js",
                "node_modules/dep/index.js",
                "real.rs",
                "vendor/lib/source.go"
            ]
        );
    }

    /// No built-in directory name excludes files from a folder: only an ignore
    /// file in the tree does.
    #[test]
    fn only_an_ignore_file_excludes_a_build_directory_of_a_folder() {
        for (ignore, expected) in [
            (None, &["main.rs", "target/debug/app"][..]),
            (Some("target/\n"), &[".gitignore", "main.rs"]),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();
            fs::create_dir_all(root.join("target/debug")).unwrap();
            fs::write(root.join("target/debug/app"), "built\n").unwrap();
            if let Some(rules) = ignore {
                fs::write(root.join(".gitignore"), rules).unwrap();
            }

            let files = walk(root, WalkOptions::default(), &Cancellation::default()).unwrap();

            assert_eq!(rels(&files), expected, "ignore file {ignore:?}");
        }
    }

    #[test]
    fn size_cap_excludes_large_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("small.txt"), "hi\n").unwrap();
        fs::write(root.join("big.txt"), "x\n".repeat(100)).unwrap();

        let opts = WalkOptions { max_file_bytes: 10 };
        let files = walk(root, opts, &Cancellation::default()).unwrap();
        assert_eq!(rels(&files), vec!["small.txt"]);
    }

    /// The manifest of a checkout is Git's view of its working tree: what
    /// `git ls-files --cached --others --exclude-standard` lists, without a
    /// nested repository and without a tracked file that the tree deleted.
    #[test]
    fn a_checkout_walk_equals_the_git_file_listing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        git(&root, &["init", "--quiet"]);
        for (name, content) in [
            (".gitignore", &b"*.log\nsecrets.json\nbuild/\n"[..]),
            (".github/workflows/ci.yml", b"on: push\n"),
            (".editorconfig", b"root = true\n"),
            ("secrets.json", b"{}\n"),
            ("src/generated.ts", b"// @generated by a tool\nexport {};\n"),
            ("pnpm-lock.yaml", b"lockfileVersion: 9\n"),
            ("logo.png", b"\x89PNG\r\n\x1a\n\0\0"),
            ("empty.txt", b""),
            ("gone.rs", b"fn gone() {}\n"),
            ("debug.log", b"untracked and ignored\n"),
            ("build/out.txt", b"untracked and ignored\n"),
            ("new.rs", b"fn new() {}\n"),
            (".env.example", b"KEY=\n"),
            ("vendor/other/lib.rs", b"fn other() {}\n"),
        ] {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        git(&root.join("vendor/other"), &["init", "--quiet"]);
        git(
            &root,
            &[
                "add",
                "--force",
                ".gitignore",
                ".github",
                ".editorconfig",
                "secrets.json",
                "src",
                "pnpm-lock.yaml",
                "logo.png",
                "empty.txt",
                "gone.rs",
            ],
        );
        fs::remove_file(root.join("gone.rs")).unwrap();

        let files = walk(&root, WalkOptions::default(), &Cancellation::default()).unwrap();
        let expected = [
            ".editorconfig",
            ".env.example",
            ".github/workflows/ci.yml",
            ".gitignore",
            "empty.txt",
            "logo.png",
            "new.rs",
            "pnpm-lock.yaml",
            "secrets.json",
            "src/generated.ts",
        ];
        assert_eq!(rels(&files), expected);

        let listed = git(
            &root,
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
        );
        let mut present: Vec<_> = listed
            .split(|byte| *byte == 0)
            .map(|path| std::str::from_utf8(path).unwrap())
            .filter(|path| !path.is_empty() && root.join(path).is_file())
            .collect();
        present.sort_unstable();
        assert_eq!(rels(&files), present);
    }

    #[test]
    fn a_missing_or_non_directory_root_cannot_be_an_empty_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let cancellation = Cancellation::default();
        assert!(
            walk(
                &temp.path().join("missing"),
                WalkOptions::default(),
                &cancellation
            )
            .is_err()
        );
        let file = temp.path().join("file.txt");
        fs::write(&file, "text").unwrap();
        assert!(walk(&file, WalkOptions::default(), &cancellation).is_err());
    }

    #[test]
    fn malformed_ignore_rules_abort_the_walk() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join(".semctxignore"), "{unterminated\n").unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        assert!(
            walk(
                temp.path(),
                WalkOptions::default(),
                &Cancellation::default()
            )
            .is_err()
        );
    }

    #[test]
    fn an_unreadable_ignore_path_aborts_the_walk() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join(".semctxignore")).unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        let error = walk(
            temp.path(),
            WalkOptions::default(),
            &Cancellation::default(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("policy path is a directory"));
    }

    #[test]
    fn both_project_ignore_names_apply_in_nested_directories() {
        let temp = tempfile::tempdir().unwrap();
        for (index, name) in IGNORE_FILES.iter().enumerate() {
            let directory = temp.path().join(format!("part{index}"));
            fs::create_dir(&directory).unwrap();
            fs::write(directory.join(name), "private.txt\n").unwrap();
            fs::write(directory.join("private.txt"), "TEST DATA\n").unwrap();
            fs::write(directory.join("main.rs"), "fn main() {}\n").unwrap();
        }
        let files = walk(
            temp.path(),
            WalkOptions::default(),
            &Cancellation::default(),
        )
        .unwrap();
        assert_eq!(
            rels(&files),
            vec![
                "part0/.semctxignore",
                "part0/main.rs",
                "part1/.semctlignore",
                "part1/main.rs"
            ]
        );
    }
}
