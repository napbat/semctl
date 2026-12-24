//! One checked source policy for manifest walks and filesystem notifications.
//!
//! In a Git checkout, Git decides the file set: the walk lists it with
//! `git ls-files`, and a notification asks `git check-ignore`. The policy then
//! only finds nested repositories and observes the Git files outside the
//! working tree. In a folder, rule bytes are compiled once through `ignore`'s
//! public matcher. Filesystem errors are never converted into empty rules. The
//! snapshot records absent rules too, so creating, replacing, or removing a
//! rule during a scan aborts it.

mod git;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use super::binding::SyncRefusal;
use super::blocking::Cancellation;
use super::walker::{FORMER_IGNORE_FILE, IGNORE_FILE};

#[derive(Clone, PartialEq, Eq)]
enum State {
    Missing,
    Directory(PathBuf),
    File(blake3::Hash),
}

#[derive(Default)]
struct Sources(BTreeMap<PathBuf, State>);

impl Sources {
    fn inspect(path: &Path) -> Result<(State, Option<Vec<u8>>)> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_symlink() => fs::metadata(path)
                .with_context(|| format!("resolve policy file {}", path.display()))?,
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((State::Missing, None));
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect policy file {}", path.display()));
            }
        };
        if metadata.is_dir() {
            return Ok((
                State::Directory(
                    fs::canonicalize(path)
                        .with_context(|| format!("resolve policy directory {}", path.display()))?,
                ),
                None,
            ));
        }
        ensure!(
            metadata.is_file() || is_null_device(path, &metadata),
            "policy path is not a regular file: {}",
            path.display()
        );
        let bytes =
            fs::read(path).with_context(|| format!("read policy file {}", path.display()))?;
        Ok((State::File(blake3::hash(&bytes)), Some(bytes)))
    }

    fn observe(&mut self, path: &Path) -> Result<(State, Option<Vec<u8>>)> {
        let (state, bytes) = Self::inspect(path)?;
        if let Some(previous) = self.0.get(path) {
            ensure!(
                previous == &state,
                "source policy changed during sync: {}",
                path.display()
            );
        } else {
            self.0.insert(path.to_path_buf(), state.clone());
        }
        Ok((state, bytes))
    }

    fn read(&mut self, path: &Path) -> Result<Option<Vec<u8>>> {
        let (state, bytes) = self.observe(path)?;
        ensure!(
            !matches!(state, State::Directory(_)),
            "policy path is a directory: {}",
            path.display()
        );
        Ok(bytes)
    }

    fn rules(
        &mut self,
        root: &Path,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> Result<Gitignore> {
        let mut builder = GitignoreBuilder::new(root);
        for path in paths {
            let Some(bytes) = self.read(&path)? else {
                continue;
            };
            let text = std::str::from_utf8(&bytes)
                .with_context(|| format!("policy file is not UTF-8: {}", path.display()))?;
            for (index, line) in text.lines().enumerate() {
                let line = if index == 0 {
                    line.trim_start_matches('\u{feff}')
                } else {
                    line
                };
                builder
                    .add_line(Some(path.clone()), line)
                    .with_context(|| {
                        format!("parse ignore rule {}:{}", path.display(), index + 1)
                    })?;
            }
        }
        builder.build().context("compile source policy")
    }

    fn verify(&self, cancellation: &Cancellation) -> Result<()> {
        for (path, expected) in &self.0 {
            cancellation.check()?;
            ensure!(
                &Self::inspect(path)?.0 == expected,
                "source policy changed during sync: {}",
                path.display()
            );
        }
        Ok(())
    }
}

fn is_null_device(path: &Path, metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        // Git commonly uses /dev/null to disable a config or ignore file.
        // Other devices and pipes can block, so only this empty input is safe.
        metadata.file_type().is_char_device()
            && fs::canonicalize(path).is_ok_and(|resolved| resolved == Path::new("/dev/null"))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, metadata);
        false
    }
}

struct DirectoryRules {
    custom: Gitignore,
    ignore: Gitignore,
    gitignore: Gitignore,
    exclude: Gitignore,
    global: Option<Gitignore>,
}

impl DirectoryRules {
    /// A directory of a checkout: Git applies its rules.
    fn checkout() -> Self {
        Self {
            custom: Gitignore::empty(),
            ignore: Gitignore::empty(),
            gitignore: Gitignore::empty(),
            exclude: Gitignore::empty(),
            global: None,
        }
    }
}

pub(crate) struct SourcePolicy {
    root: PathBuf,
    sources: Sources,
    directories: BTreeMap<PathBuf, DirectoryRules>,
    configurations: BTreeMap<PathBuf, git::Configuration>,
    global: Gitignore,
    /// Whether the root lies in a Git working tree. Then Git decides the files
    /// of the manifest, and a nested repository is another checkout. A plain
    /// folder that holds several repositories (an umbrella) indexes all of
    /// them with the rules of this policy.
    checkout: bool,
    /// Directories below the root that hold their own `.git` entry while the
    /// root is a checkout. Git does not descend into them, and neither does
    /// the manifest: their files belong to another checkout.
    nested: BTreeSet<PathBuf>,
}

impl SourcePolicy {
    pub(crate) fn load(root: &Path, cancellation: &Cancellation) -> Result<Self> {
        let mut sources = Sources::default();
        let configuration = git::Configuration::load(root, &mut sources, cancellation)?;
        let ancestors: Vec<_> = root.ancestors().map(Path::to_path_buf).collect();
        // The closest repository that holds the root is the checkout.
        let mut repository = None;
        for directory in ancestors.iter().rev() {
            cancellation.check()?;
            if let Some(common) = git::common_directory(directory, &mut sources)? {
                repository = Some(common);
            }
        }
        if let Some(common) = repository {
            // Git applies its exclusions itself. Observe the files outside the
            // working tree so that a change wakes the scanner and fails a scan
            // that it overlaps.
            sources.read(&common.join("info/exclude"))?;
            if let Some(excludes) = &configuration.excludes {
                sources.read(excludes)?;
            }
            return Ok(Self {
                root: root.to_path_buf(),
                sources,
                directories: BTreeMap::new(),
                configurations: BTreeMap::from([(root.to_path_buf(), configuration)]),
                global: Gitignore::empty(),
                checkout: true,
                nested: BTreeSet::new(),
            });
        }
        let global = sources.rules(root, configuration.excludes.iter().cloned())?;
        let mut policy = Self {
            root: root.to_path_buf(),
            sources,
            directories: BTreeMap::new(),
            configurations: BTreeMap::from([(root.to_path_buf(), configuration)]),
            global,
            checkout: false,
            nested: BTreeSet::new(),
        };
        for directory in ancestors.iter().rev() {
            policy.load_directory(directory, cancellation)?;
        }
        Ok(policy)
    }

    /// Whether Git decides the files of the manifest. See [`Self::checkout_files`].
    pub(super) fn is_checkout(&self) -> bool {
        self.checkout
    }

    /// Load the rules of `directory`. In a checkout, only find out whether it
    /// is a nested repository: Git applies the rules.
    pub(super) fn load_directory(
        &mut self,
        directory: &Path,
        cancellation: &Cancellation,
    ) -> Result<()> {
        cancellation.check()?;
        if self.nested.contains(directory) || self.directories.contains_key(directory) {
            return Ok(());
        }
        let git_dir = git::common_directory(directory, &mut self.sources)?;
        if self.checkout {
            if git_dir.is_some() && directory != self.root && directory.starts_with(&self.root) {
                // Another checkout: none of its files apply.
                self.nested.insert(directory.to_path_buf());
            } else {
                self.directories
                    .insert(directory.to_path_buf(), DirectoryRules::checkout());
            }
            return Ok(());
        }
        // Git never read this file, so it matters only in a folder. Observe it,
        // so that a file that appears during a sync stops that sync too.
        let former = directory.join(FORMER_IGNORE_FILE);
        if self.sources.observe(&former)?.0 != State::Missing {
            return Err(SyncRefusal::former_ignore_file(&self.root, former).into());
        }
        let custom = self
            .sources
            .rules(directory, [directory.join(IGNORE_FILE)])?;
        let ignore = self.sources.rules(directory, [directory.join(".ignore")])?;
        let gitignore = self
            .sources
            .rules(directory, [directory.join(".gitignore")])?;
        let (exclude, global) = if let Some(git_dir) = git_dir {
            let exclude = self
                .sources
                .rules(directory, [git_dir.join("info/exclude")])?;
            if !self.configurations.contains_key(directory) {
                let configuration =
                    git::Configuration::load(directory, &mut self.sources, cancellation)?;
                self.configurations
                    .insert(directory.to_path_buf(), configuration);
            }
            let configuration = &self.configurations[directory];
            let global = self
                .sources
                .rules(directory, configuration.excludes.iter().cloned())?;
            (exclude, Some(global))
        } else {
            (Gitignore::empty(), None)
        };
        self.directories.insert(
            directory.to_path_buf(),
            DirectoryRules {
                custom,
                ignore,
                gitignore,
                exclude,
                global,
            },
        );
        Ok(())
    }

    /// The files of Git's view of the working tree below the root: every
    /// tracked file, whatever exclusion matches it, and every untracked file
    /// that no Git exclusion matches. Files of nested repositories and private
    /// paths are left out. A path that is not UTF-8 is left out too, as the
    /// server pull of a commit leaves it out. The paths are relative, with
    /// forward slashes, sorted, and unique. Only for a checkout.
    pub(super) fn checkout_files(&mut self, cancellation: &Cancellation) -> Result<Vec<String>> {
        let listed = git::list_files(&self.root, cancellation)?;
        let mut files = Vec::new();
        for path in listed.split(|byte| *byte == 0) {
            cancellation.check()?;
            // Git lists an untracked nested repository as a directory.
            let Ok(path) = std::str::from_utf8(path) else {
                continue;
            };
            if path.is_empty() || path.ends_with('/') || !self.in_checkout(path, cancellation)? {
                continue;
            }
            files.push(path.to_string());
        }
        // Git lists an unmerged file once for each stage.
        files.sort_unstable();
        files.dedup();
        Ok(files)
    }

    /// Whether the relative `path` can belong to this checkout: it is not in
    /// Git's own data or in a nested repository, and it is not private.
    fn in_checkout(&mut self, path: &str, cancellation: &Cancellation) -> Result<bool> {
        let path = Path::new(path);
        if is_private_path(path) || path.components().any(|part| part.as_os_str() == ".git") {
            return Ok(false);
        }
        let mut directory = self.root.clone();
        if let Some(parent) = path.parent() {
            for component in parent.components() {
                directory.push(component);
                self.load_directory(&directory, cancellation)?;
                if self.nested.contains(&directory) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Match precedence follows `ignore`: custom rules, `.ignore`, `.gitignore`,
    /// repository excludes, then global excludes. Within one class, the closest
    /// directory wins. Only these rules exclude a path: no built-in name, such
    /// as a hidden file or a build directory of one language, excludes it.
    pub(super) fn includes(&self, path: &Path, is_dir: bool) -> bool {
        if is_private_path(path) {
            return false;
        }
        if path
            .strip_prefix(&self.root)
            .is_ok_and(|relative| relative.components().any(|part| part.as_os_str() == ".git"))
        {
            return false;
        }
        if path
            .ancestors()
            .any(|directory| self.nested.contains(directory))
        {
            return false;
        }
        let layers: Vec<_> = path
            .ancestors()
            .filter_map(|directory| self.directories.get(directory))
            .collect();
        for select in [
            (|rules: &DirectoryRules| &rules.custom) as fn(&DirectoryRules) -> &Gitignore,
            |rules| &rules.ignore,
            |rules| &rules.gitignore,
            |rules| &rules.exclude,
        ] {
            for rules in &layers {
                let matched = select(rules).matched(path, is_dir);
                if !matched.is_none() {
                    return matched.is_whitelist();
                }
            }
        }
        let global = layers
            .iter()
            .find_map(|rules| rules.global.as_ref())
            .unwrap_or(&self.global);
        let matched = global.matched(path, is_dir);
        !matched.is_ignore()
    }

    /// Whether any of `paths` can change the manifest. Notifications use the
    /// same file set as the scan: Git's view in a checkout, and the rules of
    /// this policy in a folder. A changed rule always wakes the scanner, even
    /// if that rule file is itself excluded from the manifest.
    pub(crate) fn any_relevant(
        &mut self,
        paths: &[PathBuf],
        cancellation: &Cancellation,
    ) -> Result<bool> {
        let observed: Vec<_> = self.observed_sources().collect();
        let mut unmatched = Vec::new();
        for path in paths {
            let absolute = self.root.join(path);
            let path = absolute.as_path();
            if is_private_path(path) {
                continue;
            }
            if observed
                .iter()
                .any(|source| source == path || source.starts_with(path))
                || is_rule_path(path)
            {
                return Ok(true);
            }
            let Ok(relative) = path.strip_prefix(&self.root) else {
                continue;
            };
            if !self.checkout {
                if self.folder_includes(relative, path.is_dir(), cancellation)? {
                    return Ok(true);
                }
                continue;
            }
            // A path that is not UTF-8 is never in a checkout manifest.
            let Some(relative) = relative.to_str() else {
                continue;
            };
            if relative.is_empty() {
                return Ok(true);
            }
            let relative = relative.replace('\\', "/");
            if self.in_checkout(&relative, cancellation)? {
                unmatched.push(relative);
            }
        }
        if unmatched.is_empty() {
            return Ok(false);
        }
        // One Git query for the batch: a build that writes many ignored files
        // costs one process, not one for each file.
        let ignored = git::ignored(&self.root, &unmatched, cancellation)?;
        Ok(unmatched.iter().any(|path| !ignored.contains(path)))
    }

    /// Whether the rules of a folder (not a checkout) include `relative`.
    fn folder_includes(
        &mut self,
        relative: &Path,
        is_dir: bool,
        cancellation: &Cancellation,
    ) -> Result<bool> {
        let mut directory = self.root.clone();
        if let Some(parent) = relative.parent() {
            for component in parent.components() {
                directory.push(component);
                if !self.includes(&directory, true) {
                    return Ok(false);
                }
                self.load_directory(&directory, cancellation)?;
            }
        }
        Ok(self.includes(&self.root.join(relative), is_dir))
    }

    /// Fail when a rule changed after this policy read it. A sync calls it
    /// once before it sends the manifest and once before each upload batch.
    pub(super) fn verify(&self, cancellation: &Cancellation) -> Result<()> {
        for configuration in self.configurations.values() {
            configuration.verify(cancellation)?;
        }
        // Configuration resolution can take time. Check rule bytes after it
        // so a rule changed during a Git probe cannot pass this verification.
        self.sources.verify(cancellation)
    }

    pub(crate) fn external_sources(&self) -> impl Iterator<Item = PathBuf> {
        self.observed_sources()
            .filter(|path| !path.starts_with(&self.root))
    }

    pub(crate) fn observed_sources(&self) -> impl Iterator<Item = PathBuf> {
        // Watch both the logical path and its target. The former detects a
        // retargeted symlink; the latter detects edits through another alias.
        self.sources
            .0
            .keys()
            .flat_map(|path| [path.clone(), watch_target(path)])
    }
}

fn watch_target(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(canonical) = fs::canonicalize(ancestor) {
            return path
                .strip_prefix(ancestor)
                .map_or(canonical.clone(), |suffix| canonical.join(suffix));
        }
    }
    path.to_path_buf()
}

/// Recovery bytes and private process output are never source, even when a
/// project whitelist includes hidden files. Check ancestors to cover contents.
pub(crate) fn is_private_path(path: &Path) -> bool {
    path.components().any(|part| {
        part.as_os_str().to_str().is_some_and(|name| {
            let Some(stem) = name
                .strip_suffix(".edit")
                .or_else(|| name.strip_suffix(".tmp"))
                .or_else(|| name.strip_suffix(".bak"))
                .and_then(|name| name.strip_prefix(".semctl-"))
            else {
                return false;
            };
            let Some((digest, index)) = stem.split_once('-') else {
                return false;
            };
            digest.len() == 12
                && digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                && !index.is_empty()
                && index.bytes().all(|byte| byte.is_ascii_digit())
                && (index == "0" || !index.starts_with('0'))
        })
    })
}

/// Filter unrelated events before loading policy. In particular, probing Git
/// creates private scratch files under the temporary directory; those events
/// must not cause another policy probe through an external parent watch.
pub(crate) fn event_may_affect_policy(
    root: &Path,
    path: &Path,
    observed: &std::collections::HashSet<PathBuf>,
) -> bool {
    if is_private_path(path) {
        return false;
    }
    if observed.contains(path) || observed.iter().any(|source| source.starts_with(path)) {
        return true;
    }
    path.strip_prefix(root).is_ok_and(|relative| {
        is_rule_path(path) || !relative.components().any(|part| part.as_os_str() == ".git")
    })
}

fn is_rule_path(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        name == ".git"
            || name == ".gitignore"
            || name == ".ignore"
            || name == IGNORE_FILE
            || name == FORMER_IGNORE_FILE
    }) || path.ends_with(".git/config")
        || path.ends_with(".git/info/exclude")
}

#[cfg(test)]
mod tests;
