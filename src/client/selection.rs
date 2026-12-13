//! The codebase selector of a one-shot command (`--codebase`,
//! `SEMCTX_CODEBASE`, `--codebase-id`): a codebase id, or the path of an
//! indexed local directory. It resolves with
//! [`crate::codebase::selector`], the rules of the MCP tools.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};

use super::{Client, HttpTransport, from_context};
use crate::codebase::selector::{self, Selector, SelectorError};
use crate::session::SessionContext;

/// Like [`super::from_cli`], but a codebase selector that names a directory
/// (`--codebase .`) resolves to its codebase and local checkout.
pub async fn with_selection(cli: &crate::cli::Cli) -> Result<Client> {
    Ok(selected_from_cli(cli).await?.0)
}

/// Like [`super::from_cli`], but ensures a codebase is set — resolving the
/// session's working directory's codebase when one wasn't configured
/// explicitly. For the codebase-scoped commands (`projects`, `graph …`) run
/// inside a repo.
pub async fn for_cwd(cli: &crate::cli::Cli) -> Result<Client> {
    let (client, selection, dir) = selected_from_cli(cli).await?;
    match selection {
        Selection::Directory => return Ok(client),
        Selection::Id => return Ok(client.with_cached_local_root(Some(&dir))),
        Selection::None => {}
    }
    let id = crate::codebase::resolve(&client, &dir)
        .await?
        .map(|r| r.id)
        .ok_or_else(|| {
            anyhow!(
                "no codebase for {} — run `semctl index` first",
                dir.display()
            )
        })?;
    Ok(client.with_codebase(id).with_cached_local_root(Some(&dir)))
}

/// How the client of a command got its codebase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Selection {
    /// No codebase is configured.
    None,
    /// A codebase id. The client keeps it as given.
    Id,
    /// A directory. The client has its codebase and the local checkout.
    Directory,
}

/// The client of a one-shot command, with its codebase selector resolved, and
/// the working directory of the session.
async fn selected_from_cli(cli: &crate::cli::Cli) -> Result<(Client, Selection, PathBuf)> {
    let context = SessionContext::from_process(cli)?;
    // A one-shot command sends one interactive request at a time, so it needs
    // no remote bound.
    let client = from_context(&context, &HttpTransport::new()?, None)?;
    let Some(raw) = client.codebase_raw().map(str::to_owned) else {
        return Ok((client, Selection::None, context.cwd));
    };
    let (id, root) = select(&client, &context.cwd, &raw).await?;
    let Some(root) = root else {
        return Ok((client, Selection::Id, context.cwd));
    };
    let client = client.with_codebase(id).with_local_root(Some(root));
    Ok((client, Selection::Directory, context.cwd))
}

/// The codebase id that a command-line selector `raw` names, and the local
/// checkout when `raw` is a directory. A relative path resolves against
/// `cwd`. A codebase id stays as given, without a local checkout.
pub(crate) async fn select(
    client: &Client,
    cwd: &Path,
    raw: &str,
) -> Result<(String, Option<PathBuf>)> {
    match Selector::parse(cwd, raw).map_err(selector_failure)? {
        Selector::Id(id) => Ok((id, None)),
        Selector::Directory(dir) => {
            let selected = selector::resolve_directory(client, &dir)
                .await
                .map_err(selector_failure)?;
            Ok((selected.id, Some(selected.root)))
        }
    }
}

/// The command-line failure of a codebase selector, with its next step.
fn selector_failure(error: SelectorError) -> anyhow::Error {
    let next = match &error {
        SelectorError::NotIndexed(dir) => {
            format!("run `semctl index {}`, then try again", dir.display())
        }
        SelectorError::Unreadable { .. }
        | SelectorError::NotDirectory(_)
        | SelectorError::InvalidId(_) => "pass a codebase id (`semctl inspect codebases` lists \
                                          them) or the path of an indexed local directory"
            .to_owned(),
        SelectorError::Lookup { .. } => return anyhow::Error::new(error),
    };
    anyhow!("{error}\nnext: {next}")
}
