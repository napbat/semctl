//! Extended graph, search, flow, analysis, and repo-orientation host bridge
//! functions for [`super::build_host`].

use std::cell::RefCell;
use std::rc::Rc;

use rquickjs::function::Opt;
use rquickjs::{Ctx, Function, Object, Value};

use super::{
    RunState, install_cached_0, install_cached_json, install_cached_opt_str, install_lookup, to_js,
};
use crate::code::model::{
    CallGraphData, CatalogFilesPageData, IncomingRefs, LookupKey, ProjectGraphData, RepoStatusData,
    SearchSpec, ServerGrepSpec, ServerReadSpec, SymbolSearchSpec, TypeHierarchyData,
    UnusedPageData,
};

pub(super) fn install_extended_bridge<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    install_graph_edges(ctx, host, state)?;
    install_search_and_position(ctx, host, state)?;
    install_hierarchy(ctx, host, state)?;
    install_flow(ctx, host, state)?;
    install_repo_queries(ctx, host, state)?;
    Ok(())
}

fn install_graph_edges<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    let st = Rc::clone(state);
    host.set(
        "refsToNs",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, id: String, namespace: String| -> rquickjs::Result<Value<'js>> {
                let mut guard = st.borrow_mut();
                let key = (id.clone(), namespace.clone());
                let value = guard
                    .cache
                    .refs_to_ns
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| {
                        guard
                            .missing
                            .insert(LookupKey::RefsToNamespace { id, namespace });
                        IncomingRefs::default()
                    });
                to_js(&ctx, &value)
            },
        )?,
    )?;

    install_lookup(ctx, host, state, "callers", |st, id| {
        st.cache.callers.get(&id).cloned().or_else(|| {
            st.missing.insert(LookupKey::Callers(id));
            None
        })
    })?;

    let st = Rc::clone(state);
    host.set(
        "callPath",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, from: String, to: String| -> rquickjs::Result<Value<'js>> {
                let mut guard = st.borrow_mut();
                let key = (from.clone(), to.clone());
                let value = guard
                    .cache
                    .call_paths
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| {
                        guard.missing.insert(LookupKey::CallPath { from, to });
                        None
                    });
                to_js(&ctx, &value)
            },
        )?,
    )?;

    install_lookup(ctx, host, state, "fileImports", |st, path| {
        st.cache.file_imports.get(&path).cloned().or_else(|| {
            st.missing.insert(LookupKey::FileImports(path));
            None
        })
    })?;

    Ok(())
}

fn install_search_and_position<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    install_cached_json::<SearchSpec, _, _>(ctx, host, state, "search", |st, spec| {
        st.cache.searches.get(&spec).cloned().unwrap_or_else(|| {
            st.missing.insert(LookupKey::Search(spec));
            Vec::new()
        })
    })?;

    install_cached_json::<SymbolSearchSpec, _, _>(ctx, host, state, "symbolSearch", |st, spec| {
        st.cache
            .symbol_searches
            .get(&spec)
            .cloned()
            .unwrap_or_else(|| {
                st.missing.insert(LookupKey::SymbolSearch(spec));
                Vec::new()
            })
    })?;

    let st = Rc::clone(state);
    host.set(
        "symbolAt",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  path: String,
                  line: u32,
                  column: Opt<u32>|
                  -> rquickjs::Result<Value<'js>> {
                let col = column.0.filter(|&c| c > 0);
                let mut guard = st.borrow_mut();
                let key = (path.clone(), line, col);
                let value = guard.cache.symbol_at.get(&key).cloned().unwrap_or_else(|| {
                    guard.missing.insert(LookupKey::SymbolAt {
                        path,
                        line,
                        column: col,
                    });
                    None
                });
                to_js(&ctx, &value)
            },
        )?,
    )?;

    Ok(())
}

fn install_hierarchy<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    let st = Rc::clone(state);
    host.set(
        "typeHierarchy",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  symbol: String,
                  direction: String,
                  depth: u32|
                  -> rquickjs::Result<Value<'js>> {
                let mut guard = st.borrow_mut();
                let key = (symbol.clone(), direction.clone(), depth);
                let value = guard
                    .cache
                    .type_hierarchies
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| {
                        guard.missing.insert(LookupKey::TypeHierarchy {
                            symbol,
                            direction,
                            depth,
                        });
                        TypeHierarchyData::default()
                    });
                to_js(&ctx, &value)
            },
        )?,
    )?;

    let st = Rc::clone(state);
    host.set(
        "callGraph",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  symbol: String,
                  direction: String,
                  depth: u32|
                  -> rquickjs::Result<Value<'js>> {
                let mut guard = st.borrow_mut();
                let key = (symbol.clone(), direction.clone(), depth);
                let value = guard
                    .cache
                    .call_graphs
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| {
                        guard.missing.insert(LookupKey::CallGraph {
                            symbol,
                            direction,
                            depth,
                        });
                        CallGraphData::default()
                    });
                to_js(&ctx, &value)
            },
        )?,
    )?;

    Ok(())
}

fn install_flow<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    install_lookup(ctx, host, state, "flowReaches", |st, from| {
        st.cache
            .flow_reaches
            .get(&from)
            .cloned()
            .unwrap_or_else(|| {
                st.missing.insert(LookupKey::FlowReaches(from));
                Vec::new()
            })
    })?;

    install_lookup(ctx, host, state, "flowInto", |st, to| {
        st.cache.flow_into.get(&to).cloned().unwrap_or_else(|| {
            st.missing.insert(LookupKey::FlowInto(to));
            Vec::new()
        })
    })?;

    let st = Rc::clone(state);
    host.set(
        "flowBetween",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, from: String, to: String| -> rquickjs::Result<Value<'js>> {
                let mut guard = st.borrow_mut();
                let key = (from.clone(), to.clone());
                let value = guard
                    .cache
                    .flow_between
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| {
                        guard.missing.insert(LookupKey::FlowBetween { from, to });
                        Vec::new()
                    });
                to_js(&ctx, &value)
            },
        )?,
    )?;

    Ok(())
}

fn install_repo_queries<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    install_repo_analyses(ctx, host, state)?;
    install_repo_orientation(ctx, host, state)?;
    install_repo_content(ctx, host, state)?;
    Ok(())
}

fn install_repo_analyses<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    install_cached_opt_str(ctx, host, state, "externalLinks", |st, path| {
        st.cache
            .external_links
            .get(&path)
            .cloned()
            .unwrap_or_else(|| {
                st.missing.insert(LookupKey::ExternalLinks(path));
                Vec::new()
            })
    })?;

    install_cached_opt_str(ctx, host, state, "symbolEdges", |st, path| {
        st.cache
            .symbol_edges
            .get(&path)
            .cloned()
            .unwrap_or_else(|| {
                st.missing.insert(LookupKey::SymbolEdges(path));
                Vec::new()
            })
    })?;

    let st = Rc::clone(state);
    host.set(
        "unused",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, page: u32, page_size: u32| -> rquickjs::Result<Value<'js>> {
                let mut guard = st.borrow_mut();
                let key = (page, page_size);
                let value = guard.cache.unused.get(&key).cloned().unwrap_or_else(|| {
                    guard.missing.insert(LookupKey::Unused { page, page_size });
                    UnusedPageData::default()
                });
                to_js(&ctx, &value)
            },
        )?,
    )?;

    install_cached_0(ctx, host, state, "cycles", |st| {
        st.cache.cycles.clone().unwrap_or_else(|| {
            st.missing.insert(LookupKey::Cycles);
            Vec::new()
        })
    })?;

    install_cached_0(ctx, host, state, "duplicates", |st| {
        st.cache.duplicates.clone().unwrap_or_else(|| {
            st.missing.insert(LookupKey::Duplicates);
            Vec::new()
        })
    })?;

    Ok(())
}

fn install_repo_orientation<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    install_cached_0(ctx, host, state, "projects", |st| {
        st.cache.projects.clone().unwrap_or_else(|| {
            st.missing.insert(LookupKey::Projects);
            ProjectGraphData::default()
        })
    })?;

    install_cached_0(ctx, host, state, "domains", |st| {
        st.cache.domains.clone().unwrap_or_else(|| {
            st.missing.insert(LookupKey::Domains);
            Vec::new()
        })
    })?;

    install_cached_0(ctx, host, state, "codebases", |st| {
        st.cache.codebases.clone().unwrap_or_else(|| {
            st.missing.insert(LookupKey::Codebases);
            Vec::new()
        })
    })?;

    install_cached_0(ctx, host, state, "status", |st| {
        st.cache.status.clone().unwrap_or_else(|| {
            st.missing.insert(LookupKey::Status);
            RepoStatusData::default()
        })
    })?;

    Ok(())
}

fn install_repo_content<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    let st = Rc::clone(state);
    host.set(
        "serverFiles",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  filter: Option<String>,
                  page: u32,
                  page_size: u32|
                  -> rquickjs::Result<Value<'js>> {
                let filter = filter.filter(|f| !f.is_empty());
                let mut guard = st.borrow_mut();
                let key = (filter.clone(), page, page_size);
                let value = guard
                    .cache
                    .server_files
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| {
                        guard.missing.insert(LookupKey::ServerFiles {
                            filter,
                            page,
                            page_size,
                        });
                        CatalogFilesPageData::default()
                    });
                to_js(&ctx, &value)
            },
        )?,
    )?;

    install_cached_0(ctx, host, state, "fileTree", |st| {
        st.cache.file_tree.clone().unwrap_or_else(|| {
            st.missing.insert(LookupKey::FileTree);
            Vec::new()
        })
    })?;

    install_cached_json::<ServerReadSpec, _, _>(ctx, host, state, "serverRead", |st, spec| {
        st.cache
            .server_reads
            .get(&spec)
            .cloned()
            .unwrap_or_else(|| {
                st.missing.insert(LookupKey::ServerRead(spec));
                None
            })
    })?;

    install_cached_json::<ServerGrepSpec, _, _>(ctx, host, state, "serverGrep", |st, spec| {
        st.cache
            .server_greps
            .get(&spec)
            .cloned()
            .unwrap_or_else(|| {
                st.missing.insert(LookupKey::ServerGrep(spec));
                Vec::new()
            })
    })?;

    Ok(())
}
