//! One `Request::Code` RPC served by the shared daemon.
//!
//! Executes the program through [`crate::code::service::execute`] on the
//! daemon's shared engine so CLI and native host `code` callers share warm
//! checkout coordinators, first-index readiness gates, freshness caches,
//! fixture snapshots, and HTTP connection pools with every MCP session.
//!
//! While execution runs, this handler watches the client socket for EOF or
//! reset so killing the thin client cancels in-flight network requests and
//! interrupts `QuickJS` immediately.

use tokio::io::AsyncReadExt;
use tracing::debug;

use super::VERSION;
use super::serve::{ConnectionGuard, Daemon, Sessions, version_mismatch};
use crate::code::service::{CodeInput, ExecutionMode};
use crate::ipc::Stream;
use crate::ipc::handshake::{self, CodeAnswer, SessionRequest};
use crate::session::SessionContext;

/// Refreshes the daemon's idle clock when a `code` RPC ends so active CLI or
/// native-tool traffic keeps the shared daemon warm.
struct ActivityGuard<'a>(&'a Sessions);

impl Drop for ActivityGuard<'_> {
    fn drop(&mut self) {
        self.0.record_activity();
    }
}

/// Serve one `Request::Code` over `stream`, then close.
///
/// `_connection` stays alive until this function returns so the daemon never
/// drains as idle while the call runs.
pub(super) async fn serve(
    daemon: &Daemon,
    mut stream: Stream,
    protocol: u32,
    version: &str,
    request: SessionRequest,
    input: CodeInput,
    _connection: ConnectionGuard,
) {
    if let Some(reason) = version_mismatch(protocol, version) {
        refuse(&mut stream, &reason).await;
        return;
    }
    let context = match SessionContext::from_handshake(request) {
        Ok(context) => context,
        Err(error) => {
            refuse(&mut stream, &format!("{error:#}")).await;
            return;
        }
    };

    daemon.sessions().record_activity();
    // Dropped before `_connection`, so `idle_since` moves forward before
    // `in_flight` returns to zero.
    let _activity = ActivityGuard(daemon.sessions());
    daemon
        .engine()
        .start_update_check(context.server.clone(), context.update_check);

    let outcome = tokio::select! {
        result = crate::code::service::execute(
            &context,
            daemon.engine(),
            input,
            ExecutionMode::Shared,
        ) => Some(result),
        () = wait_for_peer_disconnect(&mut stream) => {
            debug!("client disconnected before code RPC finished; cancelling execution");
            None
        }
    };

    let Some(result) = outcome else {
        return;
    };
    let answer = match result {
        Ok(execution) => CodeAnswer::ok(VERSION, execution),
        Err(error) => CodeAnswer::err(VERSION, error.to_wire()),
    };
    if let Err(error) = handshake::write_answer_async(&mut stream, &answer).await {
        debug!(%error, "could not deliver the code RPC answer");
    }
}

/// Resolves as soon as the peer closes or resets the connection.
///
/// The client writes one request line and sends nothing else while waiting for
/// its answer, so EOF or a transport error on read signals client cancellation.
async fn wait_for_peer_disconnect(stream: &mut Stream) {
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

async fn refuse(stream: &mut Stream, reason: &str) {
    debug!(reason, "refusing a code RPC request");
    if let Err(error) =
        handshake::write_answer_async(stream, &CodeAnswer::rejected(VERSION, reason)).await
    {
        debug!(%error, "could not deliver the code refusal");
    }
}

#[cfg(all(test, unix))]
mod tests;
