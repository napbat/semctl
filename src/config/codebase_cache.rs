//! Directory → codebase cache and umbrella-root resolution.
//!
//! The cache (populated by `semctl index`) lets `semctl mcp` resolve a folder it
//! has indexed before without a server round-trip. Umbrella roots are the opt-in
//! mechanism that lets a cached *parent* stand in for an un-indexed sub-repo.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;

use super::Config;
use crate::codebase::{path_from_key, path_key};

impl Config {
    /// The codebase explicitly recorded for this exact canonical checkout root.
    /// Unlike [`Self::cached_codebase_for`], this never inherits an umbrella
    /// ancestor. Registration uses this stricter lookup: explicitly indexing a
    /// child path means creating/reusing that child's own codebase.
    pub fn cached_codebase_exact(&self, dir: &Path) -> Option<String> {
        self.codebase_cache.get(&cache_key(dir)).cloned()
    }

    /// Resolve `dir` to a cached codebase. An **exact** match (the folder
    /// `semctl index` recorded) always wins. Otherwise a cached *ancestor* is
    /// used ONLY when it's opted in as an umbrella root ([`super::Config::umbrella_roots`] /
    /// [`super::Config::umbrella_globs`]); the nearest (longest) eligible ancestor wins.
    ///
    /// With no umbrella config this returns `None` for any non-exact folder — the
    /// deliberate default: a folder that is its own git repo (e.g.
    /// `.../napbat/platform`, under a bare dir-of-repos) won't silently resolve to
    /// the parent's index; the caller reports "not indexed" and the user runs
    /// `semctl index`. A genuine multi-repo umbrella opts back in via config.
    ///
    /// Returns the id and a short note on how it matched (for the stderr line).
    pub fn cached_codebase_for(&self, dir: &Path) -> Option<(String, &'static str)> {
        let dir = canonical(dir);

        if let Some(id) = self.cached_codebase_exact(&dir) {
            return Some((id, "cache"));
        }
        // Ancestor resolution is opt-in: the cached parent must be declared an
        // umbrella root. `dir.starts_with(k)` is component-wise, so only true
        // ancestors match (never a mere string-prefix sibling).
        if let Some((_, id)) = self
            .codebase_cache
            .iter()
            .filter_map(|(key, id)| path_from_key(key).map(|path| (path, id)))
            .filter(|(path, _)| dir.starts_with(path) && self.is_umbrella_root(path))
            .max_by_key(|(path, _)| path.components().count())
        {
            return Some((id.clone(), "cache (umbrella ancestor)"));
        }
        None
    }

    /// Whether `ancestor` is an opted-in umbrella root — a cached parent that a
    /// different sub-repo is allowed to resolve to. True when it equals a
    /// [`super::Config::umbrella_roots`] entry (trailing slash ignored) or matches a
    /// [`super::Config::umbrella_globs`] pattern. Empty config ⇒ always false, which is what
    /// makes plain per-folder scoping the default.
    fn is_umbrella_root(&self, ancestor: &Path) -> bool {
        if self
            .umbrella_roots
            .iter()
            .any(|root| canonical(Path::new(root)) == ancestor)
        {
            return true;
        }
        // Separator-literal so `*` stays within one path segment (see the
        // `umbrella_globs` field doc). `glob`'s default would let `*` cross `/`.
        let opts = glob::MatchOptions {
            require_literal_separator: true,
            ..glob::MatchOptions::new()
        };
        self.umbrella_globs
            .iter()
            .filter_map(|g| glob::Pattern::new(g).ok())
            .any(|p| p.matches_path_with(ancestor, opts))
    }

    /// Reverse of the codebase cache: the local checkout root
    /// `semctl index` recorded for `codebase_id`, if any. The MCP server
    /// uses this to absolutize the server's codebase-relative hit paths.
    /// If more than one directory maps to the same id (indexed from two
    /// checkouts), prefer one that contains `prefer` (the launch cwd) so
    /// the paths resolve under the checkout the host is actually in. Without
    /// such a root, the order of [`RootStanding`] decides, then the path.
    pub fn codebase_root(
        &self,
        codebase_id: &str,
        prefer: Option<&std::path::Path>,
    ) -> Option<PathBuf> {
        let matches = self
            .codebase_cache
            .iter()
            .filter(|(_, id)| id.as_str() == codebase_id)
            .filter_map(|(key, _)| path_from_key(key));
        if let Some(p) = prefer {
            let p = canonical(p);
            // Re-collect so the preference scan doesn't consume the fallback.
            let all: Vec<PathBuf> = matches.collect();
            if let Some(hit) = all
                .iter()
                .filter(|root| p.starts_with(root))
                .max_by_key(|root| root.components().count())
            {
                return Some(hit.clone());
            }
            return preferred_root(all);
        }
        preferred_root(matches)
    }

    /// Bind the codebase cache to the account that `owner` names, and clear
    /// the cache unless it already belongs to that account. A login calls this
    /// before it publishes the new configuration.
    ///
    /// A cache without a recorded owner, or a login whose owner cannot be read,
    /// cannot prove that the cached ids belong to the new account. Such a cache
    /// is cleared. A server that reports `codebase-versions` finds the checkouts
    /// of the new account again by source id.
    pub(crate) fn claim_codebase_cache(&mut self, owner: Option<String>) {
        if owner.is_none() || self.codebase_cache_owner != owner {
            self.codebase_cache.clear();
        }
        self.codebase_cache_owner = owner;
    }
}

/// How well a recorded root stands for its codebase when the caller is in none
/// of its checkouts. Linked worktrees come and go, so the main checkout answers
/// first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RootStanding {
    /// A main checkout, or a folder without Git.
    Main,
    /// A checkout whose `.git` is a file: a linked worktree or a submodule.
    Linked,
    /// The folder does not exist now.
    Missing,
}

impl RootStanding {
    fn of(root: &Path) -> Self {
        if !root.is_dir() {
            Self::Missing
        } else if root.join(".git").is_file() {
            Self::Linked
        } else {
            Self::Main
        }
    }
}

/// The root that stands for a codebase among all its recorded `roots`.
fn preferred_root(roots: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    roots
        .into_iter()
        .min_by_key(|root| (RootStanding::of(root), root.clone()))
}

/// Record the linked worktree `dir` under the codebase of its repository, and
/// drop the entries of that codebase whose folder is gone. Worktrees are
/// short-lived, so their entries would pile up. A folder that comes back
/// resolves again by its source id or its main worktree.
pub(crate) async fn cache_worktree(dir: &Path, codebase_id: &str) -> Result<()> {
    let key = cache_key(dir);
    let id = codebase_id.to_string();
    super::update(move |cfg| {
        cfg.codebase_cache.retain(|key, value| {
            *value != id || path_from_key(key).is_none_or(|root| root.is_dir())
        });
        cfg.codebase_cache.insert(key, id);
    })
    .await?;
    Ok(())
}

/// Record `dir → codebase_id` in the on-disk cache (load, update, save).
pub async fn cache_codebase(dir: &std::path::Path, codebase_id: &str) -> Result<()> {
    let key = cache_key(dir);
    let id = codebase_id.to_string();
    super::update(move |cfg| {
        cfg.codebase_cache.insert(key, id);
    })
    .await?;
    Ok(())
}

/// Drop every `dir → codebase_id` mapping pointing at `codebase_id`. Called when
/// the server reports the id gone (deleted/expired, or the cache predates a
/// switch to a different server) — the cache isn't server-scoped, so a dead id
/// is purged everywhere rather than clung to. A re-`index` then registers fresh.
pub async fn uncache_codebase_id(codebase_id: &str) -> Result<()> {
    let id = codebase_id.to_string();
    super::update(move |cfg| {
        cfg.codebase_cache.retain(|_, value| value != &id);
    })
    .await?;
    Ok(())
}

/// Drop the mapping of the checkout at `dir` while it still names
/// `codebase_id`. Sync calls this when the server refuses that codebase for
/// this checkout. The mappings of other checkouts stay, because each checkout
/// recovers on its own. A mapping that a concurrent index changed also stays.
pub(crate) async fn uncache_checkout(dir: &Path, codebase_id: &str) -> Result<()> {
    let key = cache_key(dir);
    let id = codebase_id.to_string();
    super::update(move |cfg| {
        if cfg.codebase_cache.get(&key) == Some(&id) {
            cfg.codebase_cache.remove(&key);
        }
    })
    .await?;
    Ok(())
}

/// Absolute, canonical form of `p`, falling back to `p` unchanged when it can't
/// be canonicalized (e.g. it doesn't exist yet).
fn canonical(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Canonical cache key with a reversible native encoding for non-UTF-8 paths.
fn cache_key(dir: &Path) -> String {
    path_key(&canonical(dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a Config with the given `dir -> id` cache entries. Paths are absolute
    /// and non-existent, so `cached_codebase_for`'s canonicalize falls back to the
    /// path as-is — matching is purely lexical/component-wise, no disk needed.
    fn cfg(cache: &[(&str, &str)]) -> Config {
        Config {
            codebase_cache: cache
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Config::default()
        }
    }

    fn resolved(c: &Config, dir: &str) -> Option<String> {
        c.cached_codebase_for(Path::new(dir)).map(|(id, _)| id)
    }

    #[test]
    fn exact_match_wins_over_umbrella_parent() {
        let mut c = cfg(&[("/x", "id-umbrella"), ("/x/repo", "id-repo")]);
        c.umbrella_roots = vec!["/x".into()];
        assert_eq!(resolved(&c, "/x/repo"), Some("id-repo".into()));
    }

    #[test]
    fn exact_lookup_never_inherits_an_umbrella_parent() {
        let mut c = cfg(&[("/x", "id-umbrella")]);
        c.umbrella_roots = vec!["/x".into()];
        assert_eq!(c.cached_codebase_exact(Path::new("/x/repo")), None);
        assert_eq!(resolved(&c, "/x/repo"), Some("id-umbrella".into()));
    }

    #[test]
    fn no_ancestor_match_without_umbrella_config() {
        // The whole point: a sub-repo under a bare dir-of-repos does NOT grab it.
        let c = cfg(&[("/home/git/napbat", "id-napbat")]);
        assert_eq!(resolved(&c, "/home/git/napbat/platform"), None);
    }

    #[test]
    fn umbrella_root_opts_the_parent_back_in() {
        let mut c = cfg(&[("/home/git/napbat", "id-napbat")]);
        c.umbrella_roots = vec!["/home/git/napbat/".into()]; // trailing slash tolerated
        assert_eq!(
            resolved(&c, "/home/git/napbat/platform"),
            Some("id-napbat".into())
        );
    }

    #[test]
    fn umbrella_glob_opts_the_parent_back_in() {
        let mut c = cfg(&[("/home/git/napbat", "id-napbat")]);
        c.umbrella_globs = vec!["/home/git/*".into()];
        assert_eq!(
            resolved(&c, "/home/git/napbat/platform"),
            Some("id-napbat".into())
        );
    }

    #[test]
    fn umbrella_glob_star_does_not_cross_slash() {
        // `/home/git/*` blesses napbat but not a deeper cached dir-of-repos, so a
        // grandchild leaf under an undeclared inner dir stays unresolved.
        let mut c = cfg(&[("/home/git/napbat/inner", "id-inner")]);
        c.umbrella_globs = vec!["/home/git/*".into()];
        assert_eq!(resolved(&c, "/home/git/napbat/inner/leaf"), None);
    }

    #[test]
    fn string_prefix_sibling_is_not_an_ancestor() {
        // `/x/repo-two` must not resolve to `/x/repo` just because the string
        // starts with it — component-wise `starts_with` guards this.
        let mut c = cfg(&[("/x/repo", "id-repo")]);
        c.umbrella_roots = vec!["/x/repo".into()];
        assert_eq!(resolved(&c, "/x/repo-two"), None);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_cache_roots_round_trip_without_aliasing() {
        use std::os::unix::ffi::OsStringExt;

        let first = PathBuf::from(std::ffi::OsString::from_vec(b"/work/\xff".to_vec()));
        let second = PathBuf::from(std::ffi::OsString::from_vec(b"/work/\xfe".to_vec()));
        let mut config = Config::default();
        config
            .codebase_cache
            .insert(cache_key(&first), "first".into());
        config
            .codebase_cache
            .insert(cache_key(&second), "second".into());
        assert_eq!(
            config.cached_codebase_exact(&first).as_deref(),
            Some("first")
        );
        assert_eq!(
            config.cached_codebase_exact(&second).as_deref(),
            Some("second")
        );
        assert_eq!(config.codebase_root("first", None), Some(first));
        assert_eq!(config.codebase_root("second", None), Some(second));
    }

    #[test]
    fn a_main_checkout_stands_for_its_codebase_before_a_worktree_and_a_missing_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        // The names sort against the expected order.
        let (missing, linked, main) = (base.join("a"), base.join("b"), base.join("c"));
        std::fs::create_dir_all(main.join(".git")).unwrap();
        std::fs::create_dir_all(linked.join("src")).unwrap();
        std::fs::write(linked.join(".git"), "gitdir: elsewhere").unwrap();
        let mut config = Config::default();
        for root in [&missing, &linked, &main] {
            config
                .codebase_cache
                .insert(cache_key(root), "shared".into());
        }

        assert_eq!(config.codebase_root("shared", None), Some(main.clone()));
        assert_eq!(config.codebase_root("shared", Some(&base)), Some(main));
        assert_eq!(
            config.codebase_root("shared", Some(&linked.join("src"))),
            Some(linked)
        );
    }

    #[cfg(unix)]
    #[test]
    fn literal_backslashes_do_not_grant_umbrella_consent() {
        let mut config = cfg(&[("/work/same/checkout", "other")]);
        config.umbrella_roots = vec!["/work/same\\checkout".into()];
        assert_eq!(resolved(&config, "/work/same/checkout/child"), None);
    }

    #[test]
    fn lossy_legacy_cache_keys_cannot_authorize_a_different_checkout() {
        let mut config = cfg(&[("/work/\u{fffd}", "legacy")]);
        config.umbrella_roots = vec!["/work/\u{fffd}".into()];
        assert_eq!(resolved(&config, "/work/\u{fffd}"), None);
        assert_eq!(resolved(&config, "/work/\u{fffd}/child"), None);
        assert_eq!(config.codebase_root("legacy", None), None);
    }

    #[test]
    fn a_login_of_the_same_account_keeps_the_codebase_cache() {
        let mut config = cfg(&[("/x/repo", "id-repo")]);
        config.codebase_cache_owner = Some("account-a".into());

        config.claim_codebase_cache(Some("account-a".into()));

        assert_eq!(resolved(&config, "/x/repo"), Some("id-repo".into()));
    }

    #[test]
    fn a_login_of_another_or_an_unknown_account_clears_the_codebase_cache() {
        for (recorded, login) in [
            (Some("account-a"), Some("account-b")),
            (None, Some("account-b")),
            (Some("account-a"), None),
            (None, None),
        ] {
            let mut config = cfg(&[("/x/repo", "id-repo")]);
            config.codebase_cache_owner = recorded.map(str::to_string);

            config.claim_codebase_cache(login.map(str::to_string));

            assert_eq!(
                resolved(&config, "/x/repo"),
                None,
                "{recorded:?} -> {login:?}"
            );
            assert_eq!(config.codebase_cache_owner.as_deref(), login);
        }
    }
}
