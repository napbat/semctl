use super::*;
use crate::sync::tests::git;

#[test]
fn changed_or_new_rules_invalidate_a_loaded_policy() {
    for existed in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let rule = directory.path().join(".semctlignore");
        if existed {
            fs::write(&rule, "old.txt\n").unwrap();
        }
        let cancellation = Cancellation::default();
        let policy = SourcePolicy::load(directory.path(), &cancellation).unwrap();
        fs::write(&rule, "private.txt\n").unwrap();
        assert!(policy.verify(&cancellation).is_err());
    }
}

#[test]
fn custom_rule_precedence_and_nested_whitelists_match_the_walker() {
    let directory = tempfile::tempdir().unwrap();
    let child = directory.path().join("src");
    fs::create_dir(&child).unwrap();
    fs::write(directory.path().join(".gitignore"), "*.txt\n").unwrap();
    fs::write(directory.path().join(".semctxignore"), "!allowed.txt\n").unwrap();
    fs::write(directory.path().join(".semctlignore"), "allowed.txt\n").unwrap();
    fs::write(child.join(".semctlignore"), "!allowed.txt\n").unwrap();
    let cancellation = Cancellation::default();
    let mut policy = SourcePolicy::load(directory.path(), &cancellation).unwrap();
    policy.load_directory(&child, &cancellation).unwrap();
    assert!(!policy.includes(&directory.path().join("allowed.txt"), false));
    assert!(policy.includes(&child.join("allowed.txt"), false));
    assert!(!policy.includes(&child.join("other.txt"), false));
    assert!(
        policy
            .any_relevant(&[child.join("allowed.txt")], &cancellation)
            .unwrap()
    );
    assert!(
        !policy
            .any_relevant(&[child.join("other.txt")], &cancellation)
            .unwrap()
    );
}

#[test]
fn policy_preserves_ignore_precedence_across_nested_repositories() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let nested = root.join("nested");
    fs::create_dir_all(nested.join(".git/info")).unwrap();
    fs::write(
        nested.join(".git/config"),
        "[core]\nrepositoryformatversion = 0\n",
    )
    .unwrap();
    fs::create_dir_all(nested.join(".git/objects")).unwrap();
    fs::create_dir_all(nested.join(".git/refs")).unwrap();
    fs::write(nested.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(root.join(".gitignore"), "*.tmp\nblocked/\n*.data\n").unwrap();
    fs::write(root.join(".ignore"), "*.txt\n").unwrap();
    fs::write(root.join(".semctxignore"), "!custom.txt\n").unwrap();
    fs::write(root.join(".semctlignore"), "custom.txt\n").unwrap();
    fs::write(nested.join(".gitignore"), "!allowed.data\n").unwrap();
    fs::write(nested.join(".semctlignore"), "!custom.txt\n").unwrap();
    fs::write(nested.join(".git/info/exclude"), "private.rs\n").unwrap();
    for name in [
        "main.rs",
        "hidden.tmp",
        "custom.txt",
        "nested/custom.txt",
        "nested/allowed.data",
        "nested/hidden.data",
        "nested/private.rs",
        "blocked/private.rs",
    ] {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "fixture\n").unwrap();
    }
    let mut builder = ignore::WalkBuilder::new(root);
    // A folder has no built-in hidden-file rule; Git's own data never counts.
    builder.require_git(false).hidden(false);
    for name in IGNORE_FILES {
        builder.add_custom_ignore_filename(name);
    }
    let mut expected: Vec<_> = builder
        .build()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter(|entry| {
            !entry
                .path()
                .components()
                .any(|part| part.as_os_str() == ".git")
        })
        .map(|entry| entry.path().strip_prefix(root).unwrap().to_path_buf())
        .collect();
    expected.sort();
    let actual = crate::sync::walker::walk(
        root,
        crate::sync::walker::WalkOptions::default(),
        &Cancellation::default(),
    )
    .unwrap();
    let paths: Vec<_> = actual
        .candidates
        .iter()
        .map(|entry| PathBuf::from(&entry.rel))
        .collect();
    assert_eq!(paths, expected);
}

#[test]
fn ignored_directory_rules_are_not_loaded() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join(".gitignore"), "ignored/\n").unwrap();
    fs::create_dir_all(directory.path().join("ignored/.semctlignore")).unwrap();
    fs::write(directory.path().join("main.rs"), "fn main() {}\n").unwrap();
    let walk = crate::sync::walker::walk(
        directory.path(),
        crate::sync::walker::WalkOptions::default(),
        &Cancellation::default(),
    )
    .unwrap();
    let paths: Vec<_> = walk
        .candidates
        .iter()
        .map(|entry| entry.rel.as_str())
        .collect();
    assert_eq!(paths, [".gitignore", "main.rs"]);
}

#[test]
fn explicit_whitelists_cannot_expose_private_recovery_files() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join(".semctlignore"), "!*\n").unwrap();
    let recovery = directory.path().join(".semctl-123456abcdef-0.edit");
    fs::create_dir(&recovery).unwrap();
    fs::write(recovery.join("preimage"), "private fixture\n").unwrap();
    fs::write(
        directory.path().join(".semctl-123456abcdef-1.tmp"),
        "private fixture\n",
    )
    .unwrap();
    fs::write(
        directory.path().join(".semctl-123456abcdef-1.bak"),
        "private fixture\n",
    )
    .unwrap();
    fs::write(directory.path().join("main.rs"), "fn main() {}\n").unwrap();
    let cancellation = Cancellation::default();
    let mut policy = SourcePolicy::load(directory.path(), &cancellation).unwrap();
    assert!(
        !policy
            .any_relevant(&[recovery.join("preimage")], &cancellation)
            .unwrap()
    );
    let walk = crate::sync::walker::walk(
        directory.path(),
        crate::sync::walker::WalkOptions::default(),
        &cancellation,
    )
    .unwrap();
    assert!(
        walk.candidates
            .iter()
            .all(|entry| !is_private_path(Path::new(&entry.rel)))
    );
    assert!(walk.candidates.iter().any(|entry| entry.rel == "main.rs"));
}

#[cfg(unix)]
#[test]
fn retargeting_a_git_directory_symlink_invalidates_the_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first");
    let second = directory.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let marker = directory.path().join(".git");
    std::os::unix::fs::symlink(&first, &marker).unwrap();
    let mut sources = Sources::default();
    sources.observe(&marker).unwrap();
    fs::remove_file(&marker).unwrap();
    std::os::unix::fs::symlink(&second, &marker).unwrap();
    assert!(sources.verify(&Cancellation::default()).is_err());
}

#[test]
fn private_policy_probe_events_cannot_create_a_watch_feedback_loop() {
    let root = Path::new("/checkout");
    let observed = std::collections::HashSet::new();
    assert!(!event_may_affect_policy(
        root,
        Path::new("/tmp/.semctl-123456abcdef-1.tmp"),
        &observed
    ));
    assert!(!event_may_affect_policy(
        root,
        Path::new("/checkout/.semctl-123456abcdef-1.tmp"),
        &observed
    ));
    assert!(!event_may_affect_policy(
        root,
        Path::new("/tmp/unrelated"),
        &observed
    ));
    assert!(event_may_affect_policy(
        root,
        Path::new("/checkout/main.rs"),
        &observed
    ));
}

/// Write the files that make `git` treat `directory` as a repository.
fn repository_fixture(directory: &Path) {
    let git = directory.join(".git");
    fs::create_dir_all(git.join("objects")).unwrap();
    fs::create_dir_all(git.join("refs")).unwrap();
    fs::write(git.join("config"), "[core]\nrepositoryformatversion = 0\n").unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

#[test]
fn a_checkout_walk_skips_nested_repositories_and_worktrees() {
    let directory = tempfile::tempdir().unwrap();
    let plain = directory.path();
    repository_fixture(plain);
    repository_fixture(&plain.join("vendor/other"));
    // A linked worktree of the root repository: its `.git` is a file. Git
    // writes the absolute administrative path with forward slashes on every
    // platform.
    let admin = plain.join(".git/worktrees/branch");
    fs::create_dir_all(&admin).unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    fs::write(admin.join("HEAD"), "ref: refs/heads/branch\n").unwrap();
    let worktree = plain.join("wt/branch");
    fs::create_dir_all(&worktree).unwrap();
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", admin.to_string_lossy().replace('\\', "/")),
    )
    .unwrap();
    for name in [
        "src/main.rs",
        "vendor/other/lib.rs",
        "vendor/other/deep/mod.rs",
        "vendor/kept.rs",
        "wt/branch/src/main.rs",
        "wt/loose.rs",
    ] {
        let path = plain.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "fixture\n").unwrap();
    }
    let cancellation = Cancellation::default();
    // The codebase resolver canonicalizes the root. On Windows, that form has
    // the verbatim prefix (`\\?\C:\...`) while the `gitdir` value does not.
    let canonical = fs::canonicalize(plain).unwrap();

    for root in [plain, canonical.as_path()] {
        let walk = crate::sync::walker::walk(
            root,
            crate::sync::walker::WalkOptions::default(),
            &cancellation,
        )
        .unwrap();

        let paths: Vec<_> = walk
            .candidates
            .iter()
            .map(|entry| entry.rel.as_str())
            .collect();
        assert_eq!(
            paths,
            ["src/main.rs", "vendor/kept.rs", "wt/loose.rs"],
            "{}",
            root.display()
        );
        let mut policy = SourcePolicy::load(root, &cancellation).unwrap();
        for (name, relevant) in [
            ("wt/branch/src/main.rs", false),
            ("vendor/other/deep/mod.rs", false),
            ("src/main.rs", true),
        ] {
            assert_eq!(
                policy
                    .any_relevant(&[PathBuf::from(name)], &cancellation)
                    .unwrap(),
                relevant,
                "{name} under {}",
                root.display()
            );
        }
    }
}

/// A notification is relevant when its file is in Git's view of the working
/// tree, so the watch and the manifest agree: a tracked file counts whatever
/// exclusion matches it, and an ignored untracked file does not.
#[test]
fn checkout_events_follow_the_git_file_listing() {
    let directory = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    git(&root, &["init", "--quiet"]);
    fs::write(root.join(".gitignore"), "*.log\nbuild/\n").unwrap();
    fs::write(root.join("tracked.log"), "tracked\n").unwrap();
    git(&root, &["add", "--force", ".gitignore", "tracked.log"]);
    fs::create_dir(root.join("nested")).unwrap();
    git(&root.join("nested"), &["init", "--quiet"]);
    let cancellation = Cancellation::default();
    let mut policy = SourcePolicy::load(&root, &cancellation).unwrap();
    for (paths, relevant) in [
        (&["tracked.log"][..], true),
        (&["build/out.txt", "debug.log"], false),
        (&["debug.log", "src/new.rs"], true),
        (&[".env"], true),
        (&["nested/lib.rs"], false),
        (&[".git/index"], false),
    ] {
        let events: Vec<_> = paths.iter().map(|path| root.join(path)).collect();
        assert_eq!(
            policy.any_relevant(&events, &cancellation).unwrap(),
            relevant,
            "{paths:?}"
        );
    }
}
