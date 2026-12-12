//! The headers of a search or grep result that describe how the server built
//! it: the cut of a response budget ([`ResultTruncation`]) and the rerank
//! stage of a search ([`Rerank`]).
//!
//! semctx sends the rerank headers on `POST /v1/search` (see
//! `SearchResponseHeaders` in the semctx server):
//!
//! - `X-Semctx-Rerank`: `applied`, `none`, or `degraded`. A degraded rerank
//!   returns the hits in their fused order. Absent when the search reports no
//!   rerank stage.
//! - `X-Semctx-Rerank-Model`: the rerank model, when the reranker named one.
//! - `X-Semctx-Rerank-Reason`: why the status is `none` or `degraded`.

use reqwest::header::HeaderMap;

use super::ResultTruncation;

const RERANK_HEADER: &str = "X-Semctx-Rerank";
const MODEL_HEADER: &str = "X-Semctx-Rerank-Model";
const REASON_HEADER: &str = "X-Semctx-Rerank-Reason";

/// The headers of one search or grep result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ResultHeaders {
    /// Why the server shortened the result. `None` for a complete result.
    pub(crate) truncation: Option<ResultTruncation>,
    /// What the rerank stage did. `None` when the server reports no stage.
    pub(crate) rerank: Option<Rerank>,
}

impl ResultHeaders {
    pub(super) fn from_headers(headers: &HeaderMap) -> Self {
        Self {
            truncation: ResultTruncation::from_headers(headers),
            rerank: Rerank::from_headers(headers),
        }
    }
}

/// What the rerank stage of a search did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RerankStatus {
    /// The reranker ordered the hits (`applied`).
    Applied,
    /// The search did not rerank (`none`), for example because no reranker
    /// is configured.
    Skipped,
    /// The reranker failed (`degraded`). The hits keep their fused order.
    Degraded,
    /// A value that this client does not know. The client reports it as it is.
    Other(String),
}

/// The rerank headers of a search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rerank {
    pub(crate) status: RerankStatus,
    pub(crate) model: Option<String>,
    pub(crate) reason: Option<String>,
}

impl Rerank {
    /// Read the rerank headers. `None` when the status header is absent.
    fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let text = |name: &str| {
            headers
                .get(name)
                .map(|value| String::from_utf8_lossy(value.as_bytes()).trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let status = text(RERANK_HEADER)?;
        let status = match status.to_ascii_lowercase().as_str() {
            "applied" => RerankStatus::Applied,
            "none" => RerankStatus::Skipped,
            "degraded" => RerankStatus::Degraded,
            _ => RerankStatus::Other(status),
        };
        Some(Self {
            status,
            model: text(MODEL_HEADER),
            reason: text(REASON_HEADER),
        })
    }
}

#[cfg(test)]
mod tests {
    use reqwest::header::{HeaderMap, HeaderValue};

    use super::{Rerank, RerankStatus, ResultHeaders};
    use crate::client::ResultTruncation;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn a_result_without_rerank_headers_reports_no_stage() {
        assert_eq!(
            ResultHeaders::from_headers(&HeaderMap::new()),
            ResultHeaders::default()
        );
    }

    #[test]
    fn each_rerank_status_and_its_details_are_read() {
        for (value, status) in [
            ("applied", RerankStatus::Applied),
            (" None ", RerankStatus::Skipped),
            ("DEGRADED", RerankStatus::Degraded),
            ("later", RerankStatus::Other("later".into())),
        ] {
            let read = ResultHeaders::from_headers(&headers(&[
                ("X-Semctx-Rerank", value),
                ("X-Semctx-Rerank-Model", "bge-reranker"),
                ("X-Semctx-Rerank-Reason", "timeout"),
                ("X-Semctx-Result-Truncated", "content-budget"),
            ]));

            assert_eq!(
                read,
                ResultHeaders {
                    truncation: Some(ResultTruncation::ContentBudget),
                    rerank: Some(Rerank {
                        status,
                        model: Some("bge-reranker".into()),
                        reason: Some("timeout".into()),
                    }),
                }
            );
        }
    }
}
