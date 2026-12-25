//! `semctl files …` — the current codebase's file catalog: the directory tree,
//! or a filtered listing. The CLI face of the MCP `file_tree` / `list_files`
//! tools.

use anyhow::Result;
use clap::{Args, Subcommand};

use crate::cli::Cli;
use crate::client;
use crate::query;

#[derive(Debug, Subcommand)]
pub enum FilesCommand {
    /// The codebase's files as an indented directory tree (from the catalog).
    Tree,

    /// List indexed files in path order, one page at a time. `--filter` narrows
    /// the whole catalog to paths containing a substring. The footer names the
    /// `--after` of the next page.
    List(ListArgs),

    /// Read a revision-pinned source line or byte range.
    Read(ReadArgs),
}

#[derive(Debug, Args)]
pub struct ReadArgs {
    /// Codebase-relative path.
    path: String,
    /// Strong indexed content hash.
    #[arg(long)]
    revision: Option<String>,
    /// First byte of the range (0-based). Needs `--byte-end`.
    #[arg(long, requires = "byte_end", conflicts_with = "line_start")]
    byte_start: Option<u64>,
    /// End of the byte range (0-based, exclusive). Needs `--byte-start`.
    #[arg(long, requires = "byte_start", conflicts_with = "line_end")]
    byte_end: Option<u64>,
    /// First line of the range (1-based). Needs `--line-end`.
    #[arg(long, requires = "line_end", conflicts_with = "byte_start")]
    line_start: Option<u32>,
    /// Last line of the range (1-based, inclusive). Needs `--line-start`.
    #[arg(long, requires = "line_start", conflicts_with = "byte_end")]
    line_end: Option<u32>,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Case-insensitive path substring to filter by (spans the whole catalog).
    #[arg(long)]
    filter: Option<String>,

    /// Continue after this path: the value that the footer of the previous page
    /// names.
    #[arg(long)]
    after: Option<String>,

    /// Rows per page (1–1000). Defaults to 1000 — the whole list in one call for
    /// a normal repo.
    #[arg(long)]
    page_size: Option<u32>,
}

pub async fn run(cmd: FilesCommand, cli: &Cli) -> Result<()> {
    let client = client::for_cwd(cli).await?;
    let out = match cmd {
        FilesCommand::Tree => query::file_tree(&client).await,
        FilesCommand::List(a) => {
            query::list_files(
                &client,
                a.filter.as_deref(),
                a.after.as_deref(),
                a.page_size,
            )
            .await
        }
        FilesCommand::Read(a) => query::read_source(
            &client,
            &a.path,
            a.revision.as_deref(),
            a.byte_start.zip(a.byte_end),
            a.line_start.zip(a.line_end),
            query::QueryPresentation::Plain,
        )
        .await
        .map(|output| output.text),
    };
    let out = out.map_err(query::ToolError::into_cli_error)?;
    print!("{out}");
    if !out.ends_with('\n') {
        println!();
    }
    Ok(())
}
