//! `forskap search` — query the daemon's cached search corpus.
//!
//! Pure cache read: the daemon's background search sync owns freshness
//! (incremental `updated_after` pulls, a periodic full resync), so this just
//! serves whatever was last synced — no fetch, effectively free.

use anyhow::Result;
use forskap_api::admin::{self, VarlinkClientInterface as _};
use forskap_api::{
    Scope, Search_Reply, SearchKind as WireKind, SearchOptions, VarlinkClientInterface,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cli::{OutputFormat, SearchKind};
use crate::cmd::project;
use crate::friendly::{friendly, is_method_not_found};
use crate::item::is_epic;
use crate::{client, output, style};

#[derive(Serialize, Deserialize)]
struct Hit {
    plugin: String,
    resource: String,
    title: String,
}

#[derive(Serialize)]
struct Results {
    #[serde(flatten)]
    native: Search_Reply,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    plugins: Vec<Hit>,
}

async fn plugin_hits(admin: &admin::VarlinkClient, query: &str, limit: i64) -> Result<Vec<Hit>> {
    let options = json!({"query": query, "limit": limit});
    match admin
        .manage_plugin("search".into(), String::new(), options)
        .call()
        .await
    {
        Ok(mut reply) => Ok(serde_json::from_value(reply.result["results"].take())?),
        Err(e) if is_method_not_found(&e) => Ok(Vec::new()),
        Err(e) => Err(friendly("Plugin search", e)),
    }
}

pub async fn run(
    query: Vec<String>,
    kinds: Vec<SearchKind>,
    limit: Option<i64>,
    project: Option<String>,
    groups: Vec<String>,
    format: OutputFormat,
) -> Result<()> {
    let (client, admin) = client::connect_both().await?;
    let query = query.join(" ");
    let projects = match project {
        Some(p) => Some(vec![project::by_arg(&client, &p).await?]),
        None => None,
    };
    let scope = (projects.is_some() || !groups.is_empty()).then(|| Scope {
        projects,
        groups: (!groups.is_empty()).then_some(groups),
    });
    let options = SearchOptions {
        limit,
        scope,
        ..wire_filter(&kinds)
    };
    // No query → the daemon's "frequently opened" view (only items with opens).
    let frequent_only = query.trim().is_empty();
    let plugins = if !frequent_only && kinds.is_empty() && options.scope.is_none() {
        plugin_hits(&admin, &query, limit.unwrap_or(50))
            .await
            .unwrap_or_else(|e| {
                eprintln!("warning: {e}");
                Vec::new()
            })
    } else {
        Vec::new()
    };
    let native = match client.search(query, Some(options)).call().await {
        Ok(reply) => reply,
        Err(e) if !plugins.is_empty() => {
            eprintln!("warning: {}", friendly("GitLab search", e));
            Search_Reply {
                work_items: vec![],
                merge_requests: vec![],
                projects: vec![],
                groups: vec![],
            }
        }
        Err(e) => return Err(friendly("Search", e)),
    };
    output::emit(format, &Results { native, plugins }, |results| {
        let reply = &results.native;
        let (epics, issues): (Vec<_>, Vec<_>) = reply.work_items.iter().partition(|w| is_epic(w));
        if reply.work_items.is_empty()
            && reply.merge_requests.is_empty()
            && reply.projects.is_empty()
            && reply.groups.is_empty()
            && results.plugins.is_empty()
        {
            return outln!(
                "{}",
                style::muted(if frequent_only {
                    "no frequently opened items yet (see `forskap issue open`)"
                } else {
                    "no matches"
                })
            );
        }
        if !issues.is_empty() {
            outln!("{}", style::heading("Issues:"))?;
            for i in issues {
                outln!(
                    "  {:<6} {:<8} {}  {}{}",
                    style::reference('#', i.iid),
                    style::state(&i.state),
                    i.title,
                    style::muted(&i.web_url),
                    style::muted(&opened(i.open_count))
                )?;
            }
        }
        if !reply.merge_requests.is_empty() {
            outln!("{}", style::heading("Merge requests:"))?;
            for m in &reply.merge_requests {
                outln!(
                    "  {:<6} {:<8} {}  {}{}",
                    style::reference('!', m.iid),
                    style::state(&m.state),
                    m.title,
                    style::muted(&m.web_url),
                    style::muted(&opened(m.open_count))
                )?;
            }
        }
        if !epics.is_empty() {
            outln!("{}", style::heading("Epics:"))?;
            for e in epics {
                outln!(
                    "  {:<6} {:<8} {}  {}{}",
                    style::reference('&', e.iid),
                    style::state(&e.state),
                    e.title,
                    style::muted(&e.web_url),
                    style::muted(&opened(e.open_count))
                )?;
            }
        }
        if !reply.projects.is_empty() {
            outln!("{}", style::heading("Projects:"))?;
            for p in &reply.projects {
                outln!(
                    "  {}  {}",
                    style::path(&p.full_path),
                    style::muted(&p.web_url)
                )?;
            }
        }
        if !reply.groups.is_empty() {
            outln!("{}", style::heading("Groups:"))?;
            for g in &reply.groups {
                outln!(
                    "  {}  {}",
                    style::path(&g.full_path),
                    style::muted(&g.web_url)
                )?;
            }
        }
        if !results.plugins.is_empty() {
            outln!("{}", style::heading("Plugins:"))?;
            for hit in &results.plugins {
                outln!("  {}/{}  {}", hit.plugin, hit.resource, hit.title)?;
            }
        }
        Ok(())
    })
}

/// Trailing open-count marker for the text rows; empty when never opened.
fn opened(count: i64) -> String {
    if count > 0 {
        format!("  (opened {count}×)")
    } else {
        String::new()
    }
}

/// The `Search` options `kinds` ask for: its kinds and work item types.
/// Issues and epics are both work items, told apart by their type: an issue
/// is any work item but an epic.
pub fn wire_filter(kinds: &[SearchKind]) -> SearchOptions {
    if kinds.is_empty() {
        return SearchOptions::default();
    }
    let mut wire = Vec::new();
    for kind in kinds {
        let kind = match kind {
            SearchKind::Issues | SearchKind::Epics => WireKind::work_items,
            SearchKind::Mrs => WireKind::merge_requests,
            SearchKind::Projects => WireKind::projects,
            SearchKind::Groups => WireKind::groups,
        };
        if !wire.contains(&kind) {
            wire.push(kind);
        }
    }
    let epic = || Some(vec!["epic".to_string()]);
    let (types, exclude_types) = match (
        kinds.contains(&SearchKind::Issues),
        kinds.contains(&SearchKind::Epics),
    ) {
        (true, false) => (None, epic()),
        (false, true) => (epic(), None),
        _ => (None, None),
    };
    SearchOptions {
        kinds: Some(wire),
        types,
        exclude_types,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issues_and_epics_are_work_items_of_their_types() {
        let epic = Some(vec!["epic".to_string()]);
        assert_eq!(wire_filter(&[]), SearchOptions::default());
        assert_eq!(
            wire_filter(&[SearchKind::Epics]),
            SearchOptions {
                kinds: Some(vec![WireKind::work_items]),
                types: epic.clone(),
                ..Default::default()
            }
        );
        assert_eq!(
            wire_filter(&[SearchKind::Issues, SearchKind::Mrs]),
            SearchOptions {
                kinds: Some(vec![WireKind::work_items, WireKind::merge_requests]),
                exclude_types: epic,
                ..Default::default()
            },
            "every type but the epic, those to come included"
        );
        assert_eq!(
            wire_filter(&[SearchKind::Epics, SearchKind::Projects, SearchKind::Issues]),
            SearchOptions {
                kinds: Some(vec![WireKind::work_items, WireKind::projects]),
                ..Default::default()
            },
            "every type"
        );
        let groups = wire_filter(&[SearchKind::Groups]);
        assert_eq!((groups.types, groups.exclude_types), (None, None));
    }
}
