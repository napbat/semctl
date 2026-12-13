//! Which watch events justify a reconcile, and which rule directories to watch.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use notify::Event;
use notify::event::{EventKind, ModifyKind};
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
            changes_tree(event)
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
        let relevant = is_interesting(&events, &mut policy);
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

/// Whether `event` can change the manifest.
///
/// The own modification of a directory cannot. Windows reports one for a
/// directory each time an entry in it is added, removed, or renamed, and that
/// entry has an event of its own. Git reports such an event for `.git` each
/// time it rewrites the index. Counting it let one sync start the next: a
/// sync runs `git status`, which can rewrite the index. A rename and a rescan
/// request still count.
fn changes_tree(event: &Event) -> bool {
    let directory_touch = matches!(event.kind, EventKind::Modify(kind) if !matches!(kind, ModifyKind::Name(_)))
        && !event.need_rescan()
        && !event.paths.is_empty()
        && event.paths.iter().all(|path| path.is_dir());
    can_change_tree(event) && !directory_touch
}

/// Whether any tree change of `events` can change the manifest. The policy
/// decides the batch at once, so a checkout costs one Git query for it.
/// Filesystem errors wake the authoritative scanner, which fails closed.
pub(super) fn is_interesting(events: &[Event], policy: &mut SourcePolicy) -> bool {
    let paths: Vec<PathBuf> = events
        .iter()
        .filter(|event| changes_tree(event))
        .flat_map(|event| event.paths.iter().cloned())
        .collect();
    !paths.is_empty()
        && policy
            .any_relevant(&paths, &blocking::Cancellation::default())
            .unwrap_or(true)
}
