//! Which watch events justify a reconcile, and which rule directories to watch.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use notify::Event;
use tracing::warn;

use super::{CheckoutCoordinator, Watch, WatcherState, lock};
use crate::engine::watch_hub::can_change_tree;
use crate::sync::blocking;
use crate::sync::policy::{SourcePolicy, event_may_affect_policy};

/// Whether this batch of events justifies a reconcile, and the policy sources
/// to keep watching for the next one.
///
/// Runs on the blocking pool: the cheap event filter is followed by a policy
/// load, which reads rule files. Notifications and manifests share one checked
/// policy engine. A load error reports the batch as relevant, so the
/// authoritative scanner runs, reports the error, and refuses to upload rather
/// than treating unreadable rules as empty.
pub(super) async fn relevance(
    root: &Path,
    events: Vec<Event>,
    observed: HashSet<PathBuf>,
) -> (bool, HashSet<PathBuf>) {
    let root = root.to_path_buf();
    blocking::run(move |cancellation| {
        if !events.iter().any(|event| {
            can_change_tree(event)
                && event
                    .paths
                    .iter()
                    .any(|path| event_may_affect_policy(&root, path, &observed))
        }) {
            return Ok((false, observed));
        }
        let Ok(mut policy) = SourcePolicy::load(&root, &cancellation) else {
            return Ok((true, observed));
        };
        let relevant = events
            .iter()
            .any(|event| is_interesting(event, &mut policy));
        let mut observed = observed;
        observed.extend(policy.observed_sources());
        Ok((relevant, observed))
    })
    .await
    // A cancelled or panicking worker leaves the decision to the scanner.
    .unwrap_or_else(|_| (true, HashSet::new()))
}

/// Subscribe to every rule directory the current policy names.
///
/// Best effort: a failure is logged and the periodic re-sync covers the change.
/// Runs on the blocking pool, because it probes the filesystem and touches the
/// platform watcher.
pub(super) async fn refresh_external_watches(coordinator: &Arc<CheckoutCoordinator>) {
    if !matches!(coordinator.watcher_state(), WatcherState::Active) {
        return;
    }
    let coordinator = coordinator.clone();
    let root = coordinator.root.clone();
    let refreshed = blocking::run(move |cancellation| {
        let policy = SourcePolicy::load(&root, &cancellation)?;
        let watch = lock(&coordinator.watch);
        let Watch::Active(registration) = &*watch else {
            return Ok(());
        };
        for path in policy.external_sources() {
            registration.watch_external(&path);
        }
        Ok(())
    })
    .await;
    if let Err(error) = refreshed {
        warn!(%error, "source policy watch refresh failed; periodic sync covers changes");
    }
}

/// Filesystem errors wake the authoritative scanner, which fails closed.
pub(super) fn is_interesting(event: &Event, policy: &mut SourcePolicy) -> bool {
    can_change_tree(event)
        && event.paths.iter().any(|path| {
            policy
                .event_is_relevant(path, path.is_dir(), &blocking::Cancellation::default())
                .unwrap_or(true)
        })
}
