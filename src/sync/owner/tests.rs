use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{Decision, Facts, Hold, Record, SyncOwner, decide, read_record};

fn record(version: &str, executable: Option<&str>) -> Record {
    Record {
        version: version.to_string(),
        executable: executable.map(PathBuf::from),
    }
}

#[test]
fn the_owner_rules_let_one_version_sync() {
    let newer = record("0.5.0", Some("/opt/semctl"));
    let newer_unknown_path = record("0.5.0", None);
    let older = record("0.4.0", Some("/opt/semctl"));
    let garbage = record("nightly", Some("/opt/semctl"));
    let same = record("0.4.7", Some("/elsewhere/semctl"));
    let cases: [(&str, bool, Option<&Record>, bool, Decision); 9] = [
        ("no record", false, None, true, Decision::Claim),
        (
            "the recorded version",
            false,
            Some(&same),
            true,
            Decision::Sync,
        ),
        ("an older owner", false, Some(&older), true, Decision::Claim),
        (
            "an unreadable version",
            false,
            Some(&garbage),
            true,
            Decision::Claim,
        ),
        (
            "a newer owner that stays installed",
            false,
            Some(&newer),
            true,
            Decision::Pause(Hold::Newer(newer.clone())),
        ),
        (
            "a newer owner that is gone",
            false,
            Some(&newer),
            false,
            Decision::Claim,
        ),
        (
            "a newer owner at an unknown path",
            false,
            Some(&newer_unknown_path),
            true,
            Decision::Pause(Hold::Newer(newer_unknown_path.clone())),
        ),
        (
            "a replaced executable of the recorded version",
            true,
            Some(&same),
            true,
            Decision::Pause(Hold::Replaced),
        ),
        (
            "a replaced executable with no record",
            true,
            None,
            true,
            Decision::Pause(Hold::Replaced),
        ),
    ];
    for (name, replaced, record, owner_installed, expected) in cases {
        let facts = Facts {
            version: "0.4.7",
            executable: Some(Path::new("/home/user/bin/semctl")),
            replaced,
            record,
            owner_installed,
        };
        assert_eq!(decide(&facts), expected, "{name}");
    }
}

/// A downgrade in place puts an older build at the path of the newer owner.
/// The older build is then the installed one, and it claims the record.
#[test]
fn a_downgrade_in_place_claims_the_record_of_the_newer_version() {
    let newer = record("0.5.0", Some("/home/user/bin/semctl"));
    let facts = Facts {
        version: "0.4.7",
        executable: Some(Path::new("/home/user/bin/semctl")),
        replaced: false,
        record: Some(&newer),
        owner_installed: true,
    };
    assert_eq!(decide(&facts), Decision::Claim);
}

struct Install {
    _directory: tempfile::TempDir,
    record: PathBuf,
    newer: PathBuf,
    older: PathBuf,
}

impl Install {
    /// Two installed executables side by side, and one configuration
    /// directory.
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let newer = directory.path().join("newer-semctl");
        let older = directory.path().join("older-semctl");
        fs::write(&newer, b"newer build").unwrap();
        fs::write(&older, b"older build").unwrap();
        Self {
            record: directory.path().join("config").join("sync-owner.json"),
            newer: fs::canonicalize(newer).unwrap(),
            older: fs::canonicalize(older).unwrap(),
            _directory: directory,
        }
    }

    fn owner(&self, version: &str, executable: &Path) -> Arc<SyncOwner> {
        Arc::new(SyncOwner::new(
            version.to_string(),
            Ok(self.record.clone()),
            Some(executable.to_path_buf()),
        ))
    }

    fn recorded(&self) -> Option<Record> {
        read_record(&self.record).unwrap()
    }
}

/// The incident: an old process stays alive after an upgrade and keeps
/// syncing with its old file rules. Once the newer version runs, the old
/// process stops, and it takes over again only after the newer one is gone.
#[tokio::test]
async fn an_older_process_stops_while_a_newer_version_is_installed() {
    let install = Install::new();
    let older = install.owner("0.4.7", &install.older);
    let newer = install.owner("0.5.0", &install.newer);

    assert!(older.admit().await.is_ok(), "the first process claims");
    assert!(newer.admit().await.is_ok(), "a newer version claims");
    assert_eq!(
        install.recorded(),
        Some(Record {
            version: "0.5.0".to_string(),
            executable: Some(install.newer.clone()),
        })
    );

    let pause = older
        .admit()
        .await
        .expect_err("the older process must not sync");
    assert!(pause.reason.contains("semctl 0.5.0"), "{pause}");
    assert!(pause.next.contains("Restart the agent session"), "{pause}");
    assert!(newer.admit().await.is_ok(), "the owner keeps syncing");

    fs::remove_file(&install.newer).unwrap();
    assert!(older.admit().await.is_ok(), "the newer install is gone");
    assert_eq!(install.recorded().unwrap().version, "0.4.7");
}

/// An installer replaces the file at the path. The process that runs the old
/// file never syncs again, even though it is the recorded owner.
#[tokio::test]
async fn a_process_whose_executable_was_replaced_never_syncs_again() {
    let install = Install::new();
    let owner = install.owner("0.4.7", &install.older);
    assert!(owner.admit().await.is_ok());

    let staged = install.older.with_extension("staged");
    fs::write(&staged, b"older build").unwrap();
    fs::rename(&staged, &install.older).unwrap();

    let pause = owner
        .admit()
        .await
        .expect_err("a replaced process must not sync");
    assert!(pause.reason.contains("was replaced on disk"), "{pause}");
    assert_eq!(install.recorded().unwrap().version, "0.4.7");
}
