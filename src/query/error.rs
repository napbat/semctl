//! The one failure surface of every MCP tool and CLI query.
//!
//! A failed call returns a [`ToolError`]. The MCP layer turns it into a result
//! with `isError: true`. The CLI reports the same cause and exits with a
//! non-zero status. Both read the typed cause, never the message text.

use std::{fmt, time::Duration};

use rmcp::model::{Content, IntoContents};
use serde::{Deserialize, Serialize};

use crate::client::{ApiFailure, LoadingKind};

/// What the caller can do about a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// The server is still loading the code graph.
    GraphLoading { after: Duration },
    /// The server is still loading the requested file.
    FileLoading { after: Duration },
    /// The server, a gateway, the network, or the credentials did not give an
    /// answer. The caller uses its local tools.
    Unavailable,
    /// The call named something that does not exist or is not valid.
    InvalidArgument,
    /// The first index of the codebase is still running.
    IndexPending,
    /// The first index of the codebase failed.
    IndexFailed,
    /// A change of the checkout is not safe. No file changed.
    Refused,
}

/// Serializable wire projection of [`FailureKind`] for daemon IPC responses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum FailureKindWire {
    /// The server is still loading the code graph.
    GraphLoading { after_ms: u64 },
    /// The server is still loading the requested file.
    FileLoading { after_ms: u64 },
    /// The server, gateway, network, or credentials did not answer.
    Unavailable,
    /// The caller passed an invalid argument.
    InvalidArgument,
    /// The first index is still running.
    IndexPending,
    /// The first index failed.
    IndexFailed,
    /// A change of the checkout was refused.
    Refused,
}

impl From<FailureKind> for FailureKindWire {
    fn from(kind: FailureKind) -> Self {
        match kind {
            FailureKind::GraphLoading { after } => Self::GraphLoading {
                after_ms: u64::try_from(after.as_millis()).unwrap_or(u64::MAX),
            },
            FailureKind::FileLoading { after } => Self::FileLoading {
                after_ms: u64::try_from(after.as_millis()).unwrap_or(u64::MAX),
            },
            FailureKind::Unavailable => Self::Unavailable,
            FailureKind::InvalidArgument => Self::InvalidArgument,
            FailureKind::IndexPending => Self::IndexPending,
            FailureKind::IndexFailed => Self::IndexFailed,
            FailureKind::Refused => Self::Refused,
        }
    }
}

impl From<FailureKindWire> for FailureKind {
    fn from(kind: FailureKindWire) -> Self {
        match kind {
            FailureKindWire::GraphLoading { after_ms } => Self::GraphLoading {
                after: Duration::from_millis(after_ms),
            },
            FailureKindWire::FileLoading { after_ms } => Self::FileLoading {
                after: Duration::from_millis(after_ms),
            },
            FailureKindWire::Unavailable => Self::Unavailable,
            FailureKindWire::InvalidArgument => Self::InvalidArgument,
            FailureKindWire::IndexPending => Self::IndexPending,
            FailureKindWire::IndexFailed => Self::IndexFailed,
            FailureKindWire::Refused => Self::Refused,
        }
    }
}

/// Serializable wire projection of [`ToolError`] for daemon IPC responses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ToolErrorWire {
    /// Operation name (for example `"code"`).
    pub(crate) op: String,
    /// Typed failure classification.
    #[serde(flatten)]
    pub(crate) kind: FailureKindWire,
    /// Full error detail chain.
    pub(crate) detail: String,
    /// Optional server-supplied next step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) next: Option<String>,
}

impl ToolErrorWire {
    /// Reconstruct a [`ToolError`] from its wire representation.
    pub(crate) fn into_tool_error(self) -> ToolError {
        let op = match self.op.as_str() {
            "index_codebase" => "index_codebase",
            _ => "code",
        };
        ToolError {
            op,
            kind: self.kind.into(),
            detail: self.detail,
            next: self.next,
        }
    }
}

/// A failed tool call: the operation, the kind of failure, and the reason.
#[derive(Debug)]
pub struct ToolError {
    op: &'static str,
    kind: FailureKind,
    detail: String,
    /// The next step that the server's answer tells, such as how to request
    /// access. It replaces the general next step of `kind`.
    next: Option<String>,
}

impl ToolError {
    pub fn new(op: &'static str, kind: FailureKind, detail: impl Into<String>) -> Self {
        Self {
            op,
            kind,
            detail: detail.into(),
            next: None,
        }
    }

    /// Convert this error into its serializable IPC wire representation.
    pub(crate) fn to_wire(&self) -> ToolErrorWire {
        ToolErrorWire {
            op: self.op.to_owned(),
            kind: self.kind.into(),
            detail: self.detail.clone(),
            next: self.next.clone(),
        }
    }

    /// Classify an error from the HTTP client by its typed cause. The detail is
    /// the full error chain, as a user reads it.
    pub fn from_client(op: &'static str, error: &anyhow::Error) -> Self {
        let failure = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<ApiFailure>());
        let kind = failure.map_or(FailureKind::Unavailable, classify);
        Self {
            next: failure.and_then(ApiFailure::next_step),
            ..Self::new(op, kind, format!("{error:#}"))
        }
    }

    /// The leading line of the error, without HTTP details for loading failures.
    pub fn summary(&self) -> String {
        match self.kind {
            FailureKind::GraphLoading { .. } => format!(
                "{}: the server is still loading the code graph for this codebase (GraphLoading).",
                self.op
            ),
            FailureKind::FileLoading { .. } => format!(
                "{}: the server is still loading the requested file (FileLoading).",
                self.op
            ),
            _ => format!("{} failed: {}", self.op, self.detail),
        }
    }

    /// Loading failures give CLI users a next step and retain the HTTP cause.
    pub fn into_cli_error(self) -> anyhow::Error {
        let summary = self.summary();
        let next = match self.kind {
            FailureKind::GraphLoading { after } => format!(
                "run `semctl search` or search the local checkout now. \
                 Try graph commands again in about {} s.",
                seconds(after)
            ),
            FailureKind::FileLoading { after } => format!(
                "read the local file if the requested revision is available. \
                 Try the file request again in about {} s.",
                seconds(after)
            ),
            _ => {
                return match self.next {
                    Some(next) => anyhow::Error::msg(format!("{summary}\nnext: {next}")),
                    None => anyhow::Error::msg(summary),
                };
            }
        };
        anyhow::Error::msg(self.detail).context(format!("{summary}\nnext: {next}"))
    }
}

fn classify(failure: &ApiFailure) -> FailureKind {
    match failure.loading_kind() {
        Some(LoadingKind::Graph) => FailureKind::GraphLoading {
            after: failure.loading_window(),
        },
        Some(LoadingKind::File) => FailureKind::FileLoading {
            after: failure.loading_window(),
        },
        None => match failure.status().as_u16() {
            400 | 404 | 422 if failure.is_api_response() => FailureKind::InvalidArgument,
            _ => FailureKind::Unavailable,
        },
    }
}

fn seconds(delay: Duration) -> u128 {
    delay.as_millis().div_ceil(1000)
}

impl fmt::Display for ToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.summary())?;
        if matches!(
            self.kind,
            FailureKind::GraphLoading { .. } | FailureKind::FileLoading { .. }
        ) {
            write!(formatter, "\ndetail: {}", self.detail)?;
        }
        formatter.write_str("\nnext: ")?;
        if let Some(next) = &self.next {
            return formatter.write_str(next);
        }
        match self.kind {
            FailureKind::GraphLoading { after } => write!(
                formatter,
                "use code with search(...) or repo.grep(...) now; they do not need the graph. \
                 Try graph lookups again in about {} s. repo.status() reports index state.",
                seconds(after)
            ),
            FailureKind::FileLoading { after } => write!(
                formatter,
                "use local Read if the requested revision is available. \
                 Try the file request again in about {} s.",
                seconds(after)
            ),
            FailureKind::Unavailable => {
                formatter.write_str("use local Read/Grep for this request.")
            }
            FailureKind::InvalidArgument => {
                formatter.write_str("correct the argument and call again.")
            }
            FailureKind::IndexPending => formatter.write_str(
                "use local Read/Grep until the first index completes, or check progress with \
                 repo.status() in code.",
            ),
            FailureKind::IndexFailed => {
                formatter.write_str("call index_codebase for this path to retry the first index.")
            }
            FailureKind::Refused => formatter
                .write_str("read the reason above, and do not repeat the same call unchanged."),
        }
    }
}

impl std::error::Error for ToolError {}

/// With this conversion a tool that returns `Result<String, ToolError>` makes
/// rmcp mark the failure result with `isError: true`.
impl IntoContents for ToolError {
    fn into_contents(self) -> Vec<Content> {
        vec![Content::text(self.to_string())]
    }
}

#[cfg(test)]
mod tests;
