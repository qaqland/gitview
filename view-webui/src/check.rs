//! Startup and reload checks for repository names, configured refs, and
//! branch names that collide with the WebUI's URL conventions.

use std::collections::{BTreeMap, HashMap};

use crate::data::RepositoryPort;
use crate::page::split_tail;
use crate::url::UrlRev;
use crate::web::AppState;

/// Top-level static routes registered ahead of `/{repo}` in `web::router`.
const STATIC_TOP_LEVEL_ROUTES: &[&str] = &["llms.txt"];

fn is_ambiguous_branch_name(branch: &str) -> bool {
    let expected = UrlRev::Branch(branch.to_owned());
    split_tail(&expected.to_string(), false)
        .ok()
        .is_none_or(|(parsed, path)| parsed != expected || !path.is_empty())
}

/// Log warnings for configuration or repository naming problems.
/// Startup and reload only; never called per request.
pub async fn warn_problems(state: &AppState) {
    let config = state.config.load_full();
    let repos = match state
        .repo_port
        .list_repositories_with_head_time(BTreeMap::new())
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "cannot check registered repositories");
            return;
        }
    };

    let mut by_name = HashMap::with_capacity(repos.len());
    for (repo, _) in &repos {
        by_name.insert(repo.name.as_str(), repo);

        if STATIC_TOP_LEVEL_ROUTES.contains(&repo.name.as_str()) {
            tracing::warn!(
                repo = %repo.name,
                "repository entry '/{}' is shadowed by a static route",
                repo.name
            );
        }

        if let Some(head) = repo.head.as_deref()
            && is_ambiguous_branch_name(head)
        {
            tracing::warn!(
                repo = %repo.name,
                branch = head,
                "default branch name collides with URL revision syntax"
            );
        }

        if repo.head.as_deref() != Some("tag")
            && let Ok(true) = state.repo_port.has_ref(repo.id, "refs/heads/tag").await
        {
            tracing::warn!(
                repo = %repo.name,
                branch = "tag",
                "branch name collides with URL tag prefix"
            );
        }
    }

    for name in config.site.repo_names() {
        let Some(repo) = by_name.get(name) else {
            tracing::warn!(repo = name, "configured repository is not registered");
            continue;
        };
        let Some(preferred) = config.site.default_ref(name) else {
            continue;
        };
        if let Some(branch) = preferred.strip_prefix("refs/heads/")
            && is_ambiguous_branch_name(branch)
            && repo.head.as_deref() != Some(branch)
        {
            tracing::warn!(
                repo = name,
                default_ref = preferred,
                "configured default_ref branch name collides with URL revision syntax"
            );
        }
        match state.repo_port.has_ref(repo.id, preferred).await {
            Ok(true) => {}
            Ok(false) => tracing::warn!(
                repo = name,
                default_ref = preferred,
                "configured default_ref does not exist"
            ),
            Err(error) => {
                tracing::warn!(%error, "cannot check configured default refs");
                return;
            }
        }
    }
}
