//! `semctl search` — cross-domain semantic search over the indexed codebase.

use anyhow::{Context, Result};
use clap::Args;

use super::answer;
use crate::cli::Cli;
use crate::client::{self, PartialAnswers};
use crate::query;

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Natural-language query.
    pub query: String,

    /// Max hits to return, 1 to 1000. Another value fails before the search.
    #[arg(long, default_value_t = 20)]
    pub top_k: u32,

    /// Restrict to specific registered domains by id. Repeatable.
    /// Without this, fan-out hits every registered domain.
    #[arg(long = "domain", value_name = "ID")]
    pub domains: Vec<String>,

    /// Ranking bias: `code` demotes docs (markdown), `docs` demotes code.
    #[arg(long, value_name = "CODE|DOCS")]
    pub prefer: Option<String>,

    /// Restrict to these chunk kinds (`function`, `container`, `block`).
    /// Repeatable.
    #[arg(long = "kind", value_name = "KIND")]
    pub kinds: Vec<String>,

    /// Render the full enclosing-symbol body per hit instead of a short snippet.
    /// Each hit is marked `[expanded]`, or `[not expanded: <reason>]` when its
    /// snippet is only a chunk.
    #[arg(long)]
    pub expand: bool,

    /// Search the server's local/personal/organization/global scope lens instead
    /// of the current checkout.
    #[arg(long, conflicts_with = "codebase_ids")]
    pub scope: Option<String>,

    /// Search an explicit visible codebase: its id, or the path of an indexed
    /// local directory. Repeatable.
    #[arg(long = "codebase-id", value_name = "ID|PATH", conflicts_with = "scope")]
    pub codebase_ids: Vec<String>,
}

pub async fn run(args: SearchArgs, cli: &Cli) -> Result<()> {
    let partial = PartialAnswers::default();
    let mut client = client::with_selection(cli)
        .await?
        .with_partial_answers(partial.clone());

    // Opportunistically bind the cwd's codebase so `--expand` and the staleness
    // check can use the local checkout. Harmless if it stays unbound — search
    // then spans every codebase the caller can see.
    if client.codebase_raw().is_none()
        && let Ok(dir) = std::env::current_dir()
        && let Ok(Some(r)) = crate::codebase::resolve(&client, &dir).await
    {
        client = client.with_codebase(r.id);
    }
    // A directory selector already attached the checkout that holds it.
    if client.local_root().is_none() {
        client = client.with_cached_local_root(std::env::current_dir().ok().as_deref());
    }

    let cwd = std::env::current_dir().context("read the working directory")?;
    let mut codebase_ids = Vec::with_capacity(args.codebase_ids.len());
    for raw in &args.codebase_ids {
        codebase_ids.push(client::select(&client, &cwd, raw).await?.0);
    }

    // The command line applies the same tolerant rule as the MCP tools: an
    // unknown value is dropped with a warning that names the valid values.
    let mut ignored = Vec::new();
    let opts = query::SearchOpts {
        prefer: query::choices::PREFER.tolerant(args.prefer.as_deref(), &mut ignored),
        kinds: query::choices::CHUNK_KIND.tolerant_list(&args.kinds, &mut ignored),
        expand: args.expand,
        scope: query::choices::SCOPE.tolerant(args.scope.as_deref(), &mut ignored),
        codebase_ids,
    };
    for argument in &ignored {
        crate::term::warn(&format!("ignored {argument}"));
    }
    let out = query::search(
        &client,
        &args.query,
        args.top_k,
        &args.domains,
        &opts,
        query::QueryPresentation::Plain,
    )
    .await
    .map_err(query::ToolError::into_cli_error)?
    .text;
    answer::print(&out, &answer::take(&partial, client.local_root()).await)
}
