//! `semctl context write` — the agent-context block of a repository.
//!
//! The block tells an agent what semctx indexed and which tools to call, in at
//! most 250 tokens, between `<!-- SEMCTX:START -->` and `<!-- SEMCTX:END -->`.
//! `write` puts it in the instruction file that the repository uses:
//!
//! 1. the file that already holds a block, AGENTS.md before CLAUDE.md;
//! 2. else AGENTS.md when it exists, else CLAUDE.md when it exists;
//! 3. else a new AGENTS.md.
//!
//! `semctl index` refreshes a block that a file already holds, and never adds
//! one. The block is deterministic, so a refresh that finds nothing new leaves
//! the file untouched.

mod block;
mod facts;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Subcommand;

use crate::cli::Cli;
use crate::client::{self, Client};

#[derive(Debug, Subcommand)]
pub enum ContextCommand {
    /// Write or refresh the semctx block in AGENTS.md or CLAUDE.md of the
    /// repository. Creates AGENTS.md when the repository has neither file.
    Write {
        /// A directory in the repository. Defaults to the current directory.
        #[arg(default_value = ".")]
        path: PathBuf,
    },
}

/// The instruction files, in order of preference.
const FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

/// What one write did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WriteOutcome {
    Created(PathBuf),
    Updated(PathBuf),
    Unchanged(PathBuf),
}

impl std::fmt::Display for WriteOutcome {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Created(path) => write!(formatter, "created {}", path.display()),
            Self::Updated(path) => {
                write!(formatter, "updated the semctx block of {}", path.display())
            }
            Self::Unchanged(path) => {
                write!(
                    formatter,
                    "the semctx block of {} is current",
                    path.display()
                )
            }
        }
    }
}

pub async fn run(command: ContextCommand, cli: &Cli) -> Result<()> {
    match command {
        ContextCommand::Write { path } => {
            let dir = std::fs::canonicalize(&path)
                .with_context(|| format!("resolve path {}", path.display()))?;
            let root = crate::codebase::working_copy_root(&dir).await;
            let client = client::from_cli(cli)?;
            let resolved = crate::codebase::resolve(&client, &root)
                .await?
                .with_context(|| {
                    format!(
                        "{} is not indexed; run `semctl index` first",
                        root.display()
                    )
                })?;
            let client = client.with_codebase(resolved.id);
            let facts = facts::gather(&client).await?;
            let lines = block::render(&facts);
            let outcome =
                tokio::task::spawn_blocking(move || write_block(&root, &lines, Placement::Always))
                    .await
                    .context("wait for the instruction file write")??;
            if let Some(outcome) = outcome {
                crate::term::ok(&outcome.to_string());
            }
            Ok(())
        }
    }
}

/// Refresh the block of `root` when one of its instruction files holds one.
/// `semctl index` calls this after a sync; it never adds a block.
pub(crate) async fn refresh_if_present(
    client: &Client,
    root: &Path,
) -> Result<Option<WriteOutcome>> {
    let probe = root.to_path_buf();
    let has_block = tokio::task::spawn_blocking(move || block_file(&probe).is_some())
        .await
        .context("wait for the instruction file read")?;
    if !has_block {
        return Ok(None);
    }
    let facts = facts::gather(client).await?;
    let lines = block::render(&facts);
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || write_block(&root, &lines, Placement::IfPresent))
        .await
        .context("wait for the instruction file write")?
}

/// Whether a write may add a block to a file that has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    Always,
    IfPresent,
}

/// The instruction file of `root` that holds a block.
fn block_file(root: &Path) -> Option<PathBuf> {
    FILES
        .iter()
        .map(|name| root.join(name))
        .find(|path| std::fs::read_to_string(path).is_ok_and(|text| block::has_block(&text)))
}

/// The file that a new block goes to.
fn target_file(root: &Path) -> PathBuf {
    block_file(root)
        .or_else(|| {
            FILES
                .iter()
                .map(|name| root.join(name))
                .find(|path| path.is_file())
        })
        .unwrap_or_else(|| root.join(FILES[0]))
}

/// Put `lines` in the instruction file of `root`. `None` when `placement`
/// forbids a new block and no file holds one.
fn write_block(
    root: &Path,
    lines: &[String],
    placement: Placement,
) -> Result<Option<WriteOutcome>> {
    let path = match placement {
        Placement::Always => target_file(root),
        Placement::IfPresent => match block_file(root) {
            Some(path) => path,
            None => return Ok(None),
        },
    };
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let updated = block::splice(existing.as_deref().unwrap_or_default(), lines)
        .with_context(|| format!("update {}", path.display()))?;
    if existing.as_deref() == Some(updated.as_str()) {
        return Ok(Some(WriteOutcome::Unchanged(path)));
    }
    std::fs::write(&path, &updated).with_context(|| format!("write {}", path.display()))?;
    Ok(Some(if existing.is_some() {
        WriteOutcome::Updated(path)
    } else {
        WriteOutcome::Created(path)
    }))
}

#[cfg(test)]
mod tests {
    use super::block::{END, START};
    use super::{Placement, WriteOutcome, write_block};

    fn lines() -> Vec<String> {
        vec!["fact one".into(), "fact two".into()]
    }

    #[test]
    fn a_repository_without_instruction_files_gets_a_new_agents_md() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = write_block(dir.path(), &lines(), Placement::Always).unwrap();
        assert_eq!(
            outcome,
            Some(WriteOutcome::Created(dir.path().join("AGENTS.md")))
        );
        let second = write_block(dir.path(), &lines(), Placement::Always).unwrap();
        assert_eq!(
            second,
            Some(WriteOutcome::Unchanged(dir.path().join("AGENTS.md")))
        );
    }

    #[test]
    fn a_repository_that_uses_the_second_file_gets_the_block_there() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("CLAUDE.md"), "# Rules\r\n").unwrap();
        let outcome = write_block(dir.path(), &lines(), Placement::Always).unwrap();
        assert_eq!(
            outcome,
            Some(WriteOutcome::Updated(dir.path().join("CLAUDE.md")))
        );
        let text = std::fs::read_to_string(dir.path().join("CLAUDE.md")).unwrap();
        assert_eq!(
            text,
            format!("# Rules\r\n\r\n{START}\r\nfact one\r\nfact two\r\n{END}\r\n")
        );
        assert!(!dir.path().join("AGENTS.md").exists());
    }

    #[test]
    fn a_refresh_touches_only_a_file_that_already_holds_a_block() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "# Agents\n").unwrap();
        assert_eq!(
            write_block(dir.path(), &lines(), Placement::IfPresent).unwrap(),
            None
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("AGENTS.md")).unwrap(),
            "# Agents\n"
        );

        std::fs::write(
            dir.path().join("CLAUDE.md"),
            format!("{START}\nold\n{END}\n"),
        )
        .unwrap();
        let outcome = write_block(dir.path(), &lines(), Placement::IfPresent).unwrap();
        assert_eq!(
            outcome,
            Some(WriteOutcome::Updated(dir.path().join("CLAUDE.md")))
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("AGENTS.md")).unwrap(),
            "# Agents\n",
            "the file without a block stays as it was"
        );
    }
}
