//! The rows of a graph listing, read page by page up to one local bound.

use std::fmt::Write;

use reqwest::StatusCode;
use serde::de::DeserializeOwned;

use super::urlencode;
use crate::client::{ApiFailure, Client, api};

/// The largest page that the server serves.
pub(super) const PAGE_MAX: u32 = 1000;

/// The most rows that a listing accumulates. It keeps a very large codebase
/// from streaming an unbounded dump into the agent; the tool says when it cut
/// the list.
pub(super) const GRAPH_LIST_CAP: usize = 20_000;

/// The rows that a listing read.
pub(super) struct Listing<T> {
    pub(super) rows: Vec<T>,
    /// Whether these are all rows. False when [`GRAPH_LIST_CAP`] or a failure
    /// ended the listing.
    pub(super) complete: bool,
}

impl<T> Default for Listing<T> {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            complete: false,
        }
    }
}

/// Read a listing that the server pages by number: the external links.
pub(super) async fn read_pages<T: DeserializeOwned>(
    client: &Client,
    path: &str,
) -> anyhow::Result<Listing<T>> {
    let first = first_parameter(path);
    let mut listing = Listing::default();
    for number in 0.. {
        let url = format!("{path}{first}page={number}&pageSize={PAGE_MAX}");
        let page = client.get_page::<T>(&url).await?;
        let last = page.items.is_empty();
        listing.rows.extend(page.items);
        listing.complete = last || listing.rows.len() >= page.total as usize;
        if listing.complete || listing.rows.len() >= GRAPH_LIST_CAP {
            break;
        }
    }
    Ok(listing)
}

/// Read a listing that the server pages by cursor: the import and symbol
/// edges.
pub(super) async fn read_edges<T: DeserializeOwned>(
    client: &Client,
    path: &str,
) -> anyhow::Result<Listing<T>> {
    let mut listing = Listing::default();
    read_edges_into(client, path, &mut listing).await?;
    Ok(listing)
}

/// [`read_edges`] into `listing`, which keeps the rows of the pages before a
/// failure.
///
/// Every page belongs to the snapshot of the first one. When the server no
/// longer holds that snapshot, the listing starts again, one time.
pub(super) async fn read_edges_into<T: DeserializeOwned>(
    client: &Client,
    path: &str,
    listing: &mut Listing<T>,
) -> anyhow::Result<()> {
    let first = first_parameter(path);
    let mut cursor: Option<String> = None;
    let mut restarted = false;
    loop {
        let mut url = format!("{path}{first}pageSize={PAGE_MAX}");
        if let Some(cursor) = &cursor {
            write!(url, "&cursor={}", urlencode(cursor)).expect("writing to a String cannot fail");
        }
        let page: api::CursorPage<T> = match client.get_flat(&url).await {
            Err(error) if cursor.is_some() && !restarted && released_snapshot(&error) => {
                restarted = true;
                cursor = None;
                listing.rows.clear();
                continue;
            }
            answer => answer?,
        };
        listing.rows.extend(page.rows);
        // A page can have no row and still name a next page.
        cursor = page.next_cursor;
        listing.complete = cursor.is_none();
        if listing.complete || listing.rows.len() >= GRAPH_LIST_CAP {
            return Ok(());
        }
    }
}

/// Whether the server refused a cursor because its snapshot is gone.
fn released_snapshot(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<ApiFailure>())
        .any(|failure| failure.status() == StatusCode::CONFLICT && !failure.is_loading())
}

/// The separator before the first parameter that this module adds to `path`.
fn first_parameter(path: &str) -> char {
    if path.contains('?') { '&' } else { '?' }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::stub::{Reply, Stub};

    const PATH: &str = "/v1/codebases/A/graph/imports";

    fn edge(from: &str) -> String {
        format!(r#"[{{"from":"{from}","to":"b.rs","importPath":"b"}}]"#)
    }

    #[tokio::test]
    async fn an_empty_page_with_a_cursor_does_not_end_the_listing() {
        let stub = Stub::serve(vec![
            Reply::cursor_page("[]", None, Some("s:1")),
            Reply::cursor_page(&edge("a.rs"), None, None),
        ])
        .await;
        let client = Client::for_test_server(&stub.url);

        let listing: Listing<api::ImportEdge> = read_edges(&client, PATH).await.unwrap();

        assert!(listing.complete);
        assert_eq!(listing.rows.len(), 1);
        let lines = stub.request_lines();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].contains("/graph/imports?pageSize=1000 "),
            "{lines:?}"
        );
        assert!(
            lines[1].contains("pageSize=1000&cursor=s%3A1 "),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn a_released_snapshot_restarts_the_listing_one_time() {
        let released = || Reply::Answer {
            status: "409 Conflict",
            headers: Vec::new(),
            body: r#"{"success":false,"errors":[{"code":"StaleRevision","message":"released"}]}"#
                .to_string(),
        };
        let stub = Stub::serve(vec![
            Reply::cursor_page(&edge("old.rs"), None, Some("old")),
            released(),
            Reply::cursor_page(&edge("new.rs"), None, None),
        ])
        .await;
        let client = Client::for_test_server(&stub.url);

        let listing: Listing<api::ImportEdge> = read_edges(&client, PATH).await.unwrap();

        assert_eq!(
            listing.rows.len(),
            1,
            "no row of the released snapshot stays"
        );
        assert_eq!(listing.rows[0].from, "new.rs");

        let stub = Stub::serve(vec![
            Reply::cursor_page(&edge("old.rs"), None, Some("old")),
            released(),
            Reply::cursor_page(&edge("new.rs"), None, Some("new")),
            released(),
        ])
        .await;
        let client = Client::for_test_server(&stub.url);
        assert!(read_edges::<api::ImportEdge>(&client, PATH).await.is_err());
        assert_eq!(stub.requests(), 4);
    }
}
