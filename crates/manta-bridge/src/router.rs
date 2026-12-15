//! Request dispatch: worktree & workspace MCP auth, policy, driver calls and approval flow.

use std::sync::Arc;
use std::time::Duration;

use manta_core::approval::{ApprovalDecision, ApprovalPreview, ApprovalRequest, ApprovalState};
use manta_core::connection::{AccessMode, WorktreeKey};
use manta_core::driver::{RoutineDetail, SchemaResponse, SchemaSummary, routine_matches};
use manta_core::ipc::{
    BridgeCapabilities, BridgeMethod, BridgeRequest, BridgeResponse, MutateOutcome, StatusPayload,
    UiEvent, WorkspaceConnectionInfo,
};
use manta_core::policy::{ExecutionIntent, PolicyDecision, check_execution};
use manta_core::{MantaError, Result};
use serde_json::Value;

use crate::{MCP_WORKSPACE_SESSION_ID, SessionScope, Shared};

const DEFAULT_QUERY_LIMIT: usize = 1000;
const PREVIEW_LIMIT: usize = 50;
const NOT_FOUND_MESSAGE: &str = "approval not found";
/// Suffix of the audit outcome when the agent session closed while its approved write ran.
const SESSION_CLOSED: &str = "session closed";
const MAX_CLIENT_NAME_CHARS: usize = 64;

#[derive(Debug, Clone)]
enum AuthContext {
    Worktree(SessionScope),
    Workspace { client_name: String },
}

/// Up to three of `known` that look like a typo of `wanted` (case ignored), closest first.
fn close_names(wanted: &str, known: &[String]) -> Vec<String> {
    let w = wanted.to_lowercase();
    let max = (w.chars().count() / 3).max(1);
    let mut scored: Vec<(usize, &String)> = known
        .iter()
        .filter_map(|k| {
            let d = edit_distance(&w, &k.to_lowercase());
            (d <= max).then_some((d, k))
        })
        .collect();
    scored.sort();
    scored.dedup_by(|a, b| a.1 == b.1);
    scored.into_iter().take(3).map(|(_, k)| k.clone()).collect()
}

/// Levenshtein distance over chars.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push(
                (prev[j] + usize::from(ca != *cb))
                    .min(prev[j + 1] + 1)
                    .min(cur[j] + 1),
            );
        }
        prev = cur;
    }
    prev[b.len()]
}

fn sanitize_client_name(raw: Option<&str>) -> String {
    let Some(s) = raw else {
        return "MCP Client".to_string();
    };
    let cleaned: String = s
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_CLIENT_NAME_CHARS)
        .collect();
    if cleaned.is_empty() {
        "MCP Client".to_string()
    } else {
        cleaned
    }
}

pub(crate) async fn handle(shared: &Arc<Shared>, req: BridgeRequest) -> BridgeResponse {
    if let BridgeMethod::Launch { args } = req.method {
        let _ = shared.events.send(UiEvent::Launch { args });
        return BridgeResponse::success(req.id, Value::Null);
    }
    let auth = if let Some(scope) = shared.tokens.lookup(&req.token) {
        AuthContext::Worktree(scope)
    } else if shared.workspace.authenticate(&req.token) {
        AuthContext::Workspace {
            client_name: sanitize_client_name(req.client_name.as_deref()),
        }
    } else {
        return BridgeResponse::failure(
            req.id,
            "auth",
            "invalid or missing session token (or MCP server disabled)",
        );
    };

    match dispatch(shared, &auth, &req.token, req.method).await {
        Ok(data) => BridgeResponse::success(req.id, data),
        Err(e) => {
            let (code, message) = map_error(&e);
            BridgeResponse::failure(req.id, code, message)
        }
    }
}

fn map_error(e: &MantaError) -> (&'static str, String) {
    match e {
        MantaError::Auth(_) => ("auth", e.to_string()),
        MantaError::QueryRejected(_) => ("query_rejected", e.to_string()),
        MantaError::QueryTimedOut { .. } => ("query_timeout", e.to_string()),
        MantaError::SessionSwitchBlocked(_) => ("session_switch_blocked", e.to_string()),
        MantaError::ReadOnlyBlocked(_) => ("read_only_blocked", e.to_string()),
        MantaError::SshHostKeyUnknown { .. } => ("ssh_host_key_unknown", e.to_string()),
        MantaError::SshHostKeyMismatch { .. } => ("ssh_host_key_mismatch", e.to_string()),
        // Same body for unknown ids and ids owned by other sessions: no existence oracle.
        MantaError::ApprovalNotFound(_) => ("approval_not_found", NOT_FOUND_MESSAGE.to_string()),
        MantaError::Unsupported(_) | MantaError::ApprovalNotPending(_) => {
            ("bad_request", e.to_string())
        }
        _ => ("driver", e.to_string()),
    }
}

fn json<T: serde::Serialize>(v: &T) -> Result<Value> {
    serde_json::to_value(v).map_err(|e| MantaError::Driver(format!("serialize response: {e}")))
}

fn worktree(scope: &SessionScope) -> WorktreeKey {
    WorktreeKey::new(scope.connection_id.clone(), scope.database.clone())
}

fn clamp_wait(shared: &Shared, wait_secs: Option<u64>) -> Duration {
    let cfg = &shared.config;
    wait_secs
        .map(Duration::from_secs)
        .unwrap_or(cfg.default_wait)
        .max(Duration::from_secs(1))
        .min(cfg.max_wait)
}

fn scope_from_workspace(
    conn: &WorkspaceConnectionInfo,
    database: String,
    client_name: &str,
) -> SessionScope {
    SessionScope {
        connection_id: conn.id.clone(),
        connection_name: conn.name.clone(),
        engine: conn.engine,
        env_tag: conn.env_tag,
        database,
        access_mode: conn.access_mode,
        agent_session_id: MCP_WORKSPACE_SESSION_ID.to_string(),
        agent_name: client_name.to_string(),
        agent_query_timeout_secs: conn.agent_query_timeout_secs,
    }
}

/// Runs an agent read under the scope's agent query timeout (0 = no limit). On expiry the
/// read future is dropped, which cancels the query server-side.
async fn with_agent_timeout<T>(
    scope: &SessionScope,
    fut: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    let secs = scope.agent_query_timeout_secs;
    if secs == 0 {
        return fut.await;
    }
    tokio::time::timeout(Duration::from_secs(secs.into()), fut)
        .await
        .map_err(|_| MantaError::QueryTimedOut {
            secs,
            connection: scope.connection_name.clone(),
        })?
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    Tab,
    AgentCross,
    Workspace,
}

impl ScopeKind {
    /// Re-resolved from the catalog after every await (workspace and cross scopes).
    fn live_catalog(self) -> bool {
        !matches!(self, ScopeKind::Tab)
    }
    /// Owned by an in-app tab: UI events carry its agent_session_id.
    fn tab_owned(self) -> bool {
        !matches!(self, ScopeKind::Workspace)
    }
}

/// Explicit database argument, else the connection default, else the engine's implicit one.
fn pick_database(conn: &WorkspaceConnectionInfo, database: Option<String>) -> Result<String> {
    database
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .or_else(|| {
            conn.default_database
                .clone()
                .filter(|d| !d.trim().is_empty())
        })
        .or_else(|| conn.engine.implicit_default_database().map(str::to_string))
        .ok_or_else(|| {
            MantaError::Unsupported(format!(
                "database is required for connection {:?}",
                conn.name
            ))
        })
}

fn not_open(name: &str) -> MantaError {
    MantaError::Unsupported(format!(
        "connection {name:?} is not open in Manta; ask the user to open it first"
    ))
}

/// Live cross target for an in-app agent: allowed by the catalog and currently connected.
fn live_cross_target(shared: &Shared, connection_id: &str) -> Result<WorkspaceConnectionInfo> {
    let conn = shared.workspace.resolve_live_for_agent(connection_id)?;
    if !shared.drivers.is_connected(&conn.id) {
        return Err(not_open(&conn.name));
    }
    Ok(conn)
}

/// The in-app tab's token, or an auth error once the agent session ended.
fn tab_live(shared: &Shared, token: &str) -> Result<SessionScope> {
    shared
        .tokens
        .lookup(token)
        .ok_or_else(|| MantaError::Auth("session token revoked".into()))
}

/// A tab-scoped database override is a cross-connection capability: refused once the switch is off.
fn check_own_database_override(shared: &Shared, database: &str, original: &str) -> Result<()> {
    if database != original && !shared.workspace.agent_cross_connection() {
        return Err(MantaError::Unsupported(
            "cross-connection access was turned off; the database override is no longer allowed"
                .into(),
        ));
    }
    Ok(())
}

/// Resolves an in-app agent's `connection` selector: `None` for the tab's own connection (never
/// subject to exclusion or connected checks), else an allowed, connected cross target.
/// Order: tab id; exact name across the tab and allowed connections (duplicates are ambiguous);
/// the catalog resolver; finally a case-insensitive match on the tab's own name.
fn resolve_agent_target(
    shared: &Shared,
    tab: &SessionScope,
    selector: &str,
) -> Result<Option<WorkspaceConnectionInfo>> {
    let needle = selector.trim();
    if needle == tab.connection_id {
        return Ok(None);
    }
    // Allowed only: excluded connections must never cause (and so reveal) ambiguity.
    let others: Vec<WorkspaceConnectionInfo> = shared
        .workspace
        .agent_connections()
        .into_iter()
        .filter(|c| c.id != tab.connection_id)
        .collect();
    if needle == tab.connection_name {
        if others.iter().any(|c| c.name == needle) {
            return Err(MantaError::Unsupported(format!(
                "multiple enabled connections are named {needle:?}; specify the connection id instead"
            )));
        }
        return Ok(None);
    }
    let conn = match shared.workspace.resolve_for_agent(needle) {
        Ok(conn) => conn,
        // No other connection matches even case-insensitively, so this was a not-found.
        Err(_)
            if needle.eq_ignore_ascii_case(&tab.connection_name)
                && !others.iter().any(|c| c.name.eq_ignore_ascii_case(needle)) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    if conn.id == tab.connection_id {
        return Ok(None);
    }
    if !shared.drivers.is_connected(&conn.id) {
        return Err(not_open(&conn.name));
    }
    Ok(Some(conn))
}

fn resolve_target_scope(
    shared: &Shared,
    auth: &AuthContext,
    token: &str,
    connection: Option<String>,
    database: Option<String>,
) -> Result<(SessionScope, ScopeKind)> {
    match auth {
        AuthContext::Worktree(scope) => {
            if connection.is_none() && database.is_none() {
                return Ok((scope.clone(), ScopeKind::Tab));
            }
            if !shared.workspace.agent_cross_connection() {
                return Err(MantaError::Unsupported(
                    "worktree-scoped token cannot override connection or database".into(),
                ));
            }
            let target = match connection.as_deref() {
                Some(selector) => resolve_agent_target(shared, scope, selector)?,
                None => None,
            };
            match target {
                None => {
                    let mut own = scope.clone();
                    if let Some(db) = database
                        .map(|d| d.trim().to_string())
                        .filter(|d| !d.is_empty())
                    {
                        own.database = db;
                    }
                    Ok((own, ScopeKind::Tab))
                }
                Some(conn) => {
                    let db = pick_database(&conn, database)?;
                    let mut cross = scope_from_workspace(&conn, db, &scope.agent_name);
                    cross.agent_session_id = scope.agent_session_id.clone();
                    Ok((cross, ScopeKind::AgentCross))
                }
            }
        }
        AuthContext::Workspace { client_name } => {
            let selector = connection.ok_or_else(|| {
                MantaError::Unsupported(
                    "connection is required in workspace MCP mode".into(),
                )
            })?;
            let conn = shared.workspace.resolve_connection(token, &selector)?;
            let db = pick_database(&conn, database)?;
            Ok((
                scope_from_workspace(&conn, db, client_name),
                ScopeKind::Workspace,
            ))
        }
    }
}

fn reverify_live_scope(
    shared: &Shared,
    kind: ScopeKind,
    token: &str,
    prev: &SessionScope,
) -> Result<SessionScope> {
    match kind {
        ScopeKind::Tab => {
            let live = tab_live(shared, token)?;
            check_own_database_override(shared, &prev.database, &live.database)?;
            // A database override survives re-verification; everything else comes from the live tab.
            Ok(SessionScope {
                database: prev.database.clone(),
                ..live
            })
        }
        ScopeKind::AgentCross => {
            tab_live(shared, token)?;
            let conn = live_cross_target(shared, &prev.connection_id)?;
            let mut scope = scope_from_workspace(&conn, prev.database.clone(), &prev.agent_name);
            scope.agent_session_id = prev.agent_session_id.clone();
            Ok(scope)
        }
        ScopeKind::Workspace => {
            let conn = shared
                .workspace
                .resolve_live_connection(token, &prev.connection_id)?;
            Ok(scope_from_workspace(
                &conn,
                prev.database.clone(),
                &prev.agent_name,
            ))
        }
    }
}

async fn dispatch(
    shared: &Arc<Shared>,
    auth: &AuthContext,
    token: &str,
    method: BridgeMethod,
) -> Result<Value> {
    match method {
        // Answered in `handle` before auth.
        BridgeMethod::Launch { .. } => Ok(Value::Null),
        BridgeMethod::Capabilities => match auth {
            AuthContext::Worktree(scope) => json(&BridgeCapabilities::Worktree(StatusPayload {
                connection_name: scope.connection_name.clone(),
                engine: scope.engine,
                database: scope.database.clone(),
                access_mode: scope.access_mode,
                env_tag: scope.env_tag,
                cross_connection: shared.workspace.agent_cross_connection(),
            })),
            AuthContext::Workspace { .. } => json(&BridgeCapabilities::Workspace {
                connections: shared.workspace.enabled_connections(),
            }),
        },
        BridgeMethod::Status => match auth {
            AuthContext::Worktree(scope) => json(&StatusPayload {
                connection_name: scope.connection_name.clone(),
                engine: scope.engine,
                database: scope.database.clone(),
                access_mode: scope.access_mode,
                env_tag: scope.env_tag,
                cross_connection: shared.workspace.agent_cross_connection(),
            }),
            AuthContext::Workspace { .. } => Err(MantaError::Unsupported(
                "status is only available for worktree-scoped tokens; use list_connections or capabilities".into(),
            )),
        },
        BridgeMethod::ListConnections => match auth {
            AuthContext::Workspace { .. } => json(&shared.workspace.enabled_connections()),
            AuthContext::Worktree(scope) => {
                if !shared.workspace.agent_cross_connection() {
                    return Err(MantaError::Unsupported(
                        "list_connections is not available for worktree-scoped tokens".into(),
                    ));
                }
                let mut conns: Vec<WorkspaceConnectionInfo> =
                    shared.workspace.find(&scope.connection_id).into_iter().collect();
                for conn in shared.workspace.agent_connections() {
                    if conn.id != scope.connection_id && shared.drivers.is_connected(&conn.id) {
                        conns.push(conn);
                    }
                }
                json(&conns)
            }
        },
        BridgeMethod::ListDatabases { connection } => match auth {
            AuthContext::Workspace { .. } => {
                let conn = shared.workspace.resolve_connection(token, &connection)?;
                let driver = shared.drivers.driver(&conn.id).await?;
                shared.workspace.resolve_live_connection(token, &conn.id)?;
                json(&driver.list_databases().await?)
            }
            AuthContext::Worktree(scope) => {
                if !shared.workspace.agent_cross_connection() {
                    return Err(MantaError::Unsupported(
                        "list_databases is not available for worktree-scoped tokens".into(),
                    ));
                }
                match resolve_agent_target(shared, scope, &connection)? {
                    None => {
                        let driver = shared.drivers.driver(&scope.connection_id).await?;
                        reverify_live_scope(shared, ScopeKind::Tab, token, scope)?;
                        json(&driver.list_databases().await?)
                    }
                    Some(conn) => {
                        let driver = shared.drivers.driver(&conn.id).await?;
                        tab_live(shared, token)?;
                        live_cross_target(shared, &conn.id)?;
                        json(&driver.list_databases().await?)
                    }
                }
            }
        },
        BridgeMethod::Schema {
            object,
            connection,
            database,
        } => {
            let (scope, kind) =
                resolve_target_scope(shared, auth, token, connection, database)?;
            let driver = shared.drivers.driver(&scope.connection_id).await?;
            let live = reverify_live_scope(shared, kind, token, &scope)?;
            let summary = driver.get_schema(&live.database, object.as_deref()).await;
            let Some(name) = object.as_deref() else {
                // A routine listing failure must never hide the tables.
                let routines = driver
                    .list_routines(&live.database)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|info| RoutineDetail {
                        info,
                        definition: None,
                    })
                    .collect();
                return json(&SchemaResponse {
                    summary: summary?,
                    routines,
                });
            };
            let all_routines = driver.list_routines(&live.database).await.unwrap_or_default();
            let mut routines = Vec::new();
            for info in all_routines.iter().cloned() {
                if !routine_matches(&info, name) {
                    continue;
                }
                match driver.routine_definition(&live.database, &info).await {
                    Ok(None) => {}
                    Ok(definition) => routines.push(RoutineDetail { info, definition }),
                    Err(_) => routines.push(RoutineDetail {
                        info,
                        definition: None,
                    }),
                }
            }
            let summary = match summary {
                Ok(s) => s,
                Err(MantaError::Driver(m))
                    if !routines.is_empty() && m.starts_with("object not found") =>
                {
                    SchemaSummary {
                        database: live.database.clone(),
                        objects: vec![],
                    }
                }
                Err(MantaError::Driver(m)) if m.starts_with("object not found") => {
                    let mut known: Vec<String> = all_routines.into_iter().map(|r| r.name).collect();
                    if let Ok(s) = driver.get_schema(&live.database, None).await {
                        known.extend(s.objects.into_iter().map(|o| o.name));
                    }
                    let close = close_names(name, &known);
                    return Err(MantaError::Driver(if close.is_empty() {
                        m
                    } else {
                        format!("{m} (did you mean: {}?)", close.join(", "))
                    }));
                }
                Err(e) => return Err(e),
            };
            json(&SchemaResponse { summary, routines })
        }
        BridgeMethod::Query {
            query,
            limit,
            open_tab,
            connection,
            database,
        } => {
            let (scope, kind) =
                resolve_target_scope(shared, auth, token, connection, database)?;
            check_execution(
                scope.engine,
                scope.access_mode,
                ExecutionIntent::Read,
                &query,
            )?;
            let driver = shared.drivers.driver(&scope.connection_id).await?;
            let live = reverify_live_scope(shared, kind, token, &scope)?;
            check_execution(live.engine, live.access_mode, ExecutionIntent::Read, &query)?;
            let result = with_agent_timeout(
                &live,
                driver.execute_read(&live.database, &query, limit.or(Some(DEFAULT_QUERY_LIMIT))),
            )
            .await?;
            if open_tab {
                let _ = shared.events.send(UiEvent::OpenQueryResultTab {
                    worktree: worktree(&live),
                    title: query.chars().take(60).collect(),
                    result: result.clone(),
                    agent_session_id: kind.tab_owned().then(|| live.agent_session_id.clone()),
                });
            }
            json(&result)
        }
        BridgeMethod::Open {
            target,
            connection,
            database,
        } => {
            let (scope, kind) =
                resolve_target_scope(shared, auth, token, connection, database)?;
            let _ = shared.events.send(UiEvent::OpenObjectTab {
                worktree: worktree(&scope),
                object: target,
                agent_session_id: kind.tab_owned().then(|| scope.agent_session_id.clone()),
            });
            Ok(Value::Null)
        }
        BridgeMethod::AgentStatus {
            status,
            provider_session_id,
        } => match auth {
            AuthContext::Worktree(scope) => {
                let _ = shared.events.send(UiEvent::AgentStatus {
                    worktree: worktree(scope),
                    agent_session_id: scope.agent_session_id.clone(),
                    status,
                    provider_session_id,
                });
                Ok(Value::Null)
            }
            AuthContext::Workspace { .. } => Err(MantaError::Auth(
                "agent-status needs an agent session token".into(),
            )),
        },
        BridgeMethod::Mutate {
            statement,
            reason,
            preview,
            wait_secs,
            connection,
            database,
        } => {
            let (scope, kind) =
                resolve_target_scope(shared, auth, token, connection, database)?;
            mutate(
                shared,
                &scope,
                kind,
                token,
                statement,
                reason,
                preview,
                wait_secs,
            )
            .await
        }
        BridgeMethod::Wait {
            approval_id,
            wait_secs,
        } => {
            let session_id = match auth {
                AuthContext::Worktree(scope) => scope.agent_session_id.as_str(),
                AuthContext::Workspace { .. } => MCP_WORKSPACE_SESSION_ID,
            };
            match shared.approvals.get(&approval_id).await {
                Some(r) if r.request.agent_session_id == session_id => {}
                _ => return Err(MantaError::ApprovalNotFound(approval_id)),
            }
            let record = shared
                .approvals
                .wait_until_terminal(&approval_id, clamp_wait(shared, wait_secs))
                .await?;
            json(&MutateOutcome {
                approval_id: Some(approval_id),
                state: record.state,
            })
        }
    }
}

fn audit(shared: &Shared, scope: &SessionScope, statement: &str, outcome: String) {
    let _ = shared.events.send(UiEvent::AuditLogged {
        worktree: worktree(scope),
        agent_session_id: scope.agent_session_id.clone(),
        statement: statement.to_string(),
        outcome,
    });
}

#[allow(clippy::too_many_arguments)]
async fn mutate(
    shared: &Arc<Shared>,
    scope: &SessionScope,
    kind: ScopeKind,
    token: &str,
    statement: String,
    reason: String,
    preview: Option<String>,
    wait_secs: Option<u64>,
) -> Result<Value> {
    // Fail fast, before touching the driver; the decision is taken on the live scope below.
    check_execution(
        scope.engine,
        scope.access_mode,
        ExecutionIntent::Mutate,
        &statement,
    )?;
    let driver = shared.drivers.driver(&scope.connection_id).await?;
    // Re-verify immediately after `driver().await` so a revoked token or disabled MCP
    // connection cannot even execute the optional `preview` read query.
    let live = reverify_live_scope(shared, kind, token, scope)?;

    let preview = match preview {
        Some(query) => {
            check_execution(
                live.engine,
                AccessMode::ReadOnly,
                ExecutionIntent::Read,
                &query,
            )?;
            let result = with_agent_timeout(
                &live,
                driver.execute_read(&live.database, &query, Some(PREVIEW_LIMIT)),
            )
            .await?;
            Some(ApprovalPreview::new(query, result))
        }
        None => None,
    };

    // The connection or MCP config may have been edited again while we awaited `preview`.
    let live = reverify_live_scope(shared, kind, token, &live)?;
    let scope = &live;
    let decision = check_execution(
        scope.engine,
        scope.access_mode,
        ExecutionIntent::Mutate,
        &statement,
    )?;

    match decision {
        PolicyDecision::AutoApprove(_) | PolicyDecision::Allow(_) => {
            // Detached so a client disconnect (which drops this future) neither cancels the
            // write mid-flight nor skips its audit line.
            let (shared, scope) = (shared.clone(), scope.clone());
            let write = tokio::spawn(async move {
                match driver.execute_write(&scope.database, &statement).await {
                    Ok(result) => {
                        audit(&shared, &scope, &statement, "executed".into());
                        ApprovalState::Executed { result }
                    }
                    Err(e) => {
                        audit(&shared, &scope, &statement, format!("failed: {e}"));
                        ApprovalState::Failed {
                            error: e.to_string(),
                        }
                    }
                }
            });
            let state = write
                .await
                .map_err(|e| MantaError::Driver(format!("write task failed: {e}")))?;
            json(&MutateOutcome {
                approval_id: None,
                state,
            })
        }
        PolicyDecision::NeedsApproval(classification) => {
            let mut request = ApprovalRequest::new(
                worktree(scope),
                scope.agent_session_id.clone(),
                scope.engine,
                scope.agent_name.clone(),
                statement,
                classification.kind,
                reason,
            );
            if let Some(p) = preview {
                request = request.with_preview(p);
            }
            let id = shared.approvals.submit(request).await;
            // Re-check after submit: if the token/connection was revoked concurrently, clean up
            // so this fresh record cannot outlive its authorization.
            if let Err(err) = reverify_live_scope(shared, kind, token, scope) {
                if kind.live_catalog() {
                    if shared
                        .approvals
                        .decide(
                            &id,
                            ApprovalDecision::Reject {
                                note: Some(err.to_string()),
                            },
                        )
                        .await
                        .is_err()
                    {
                        // Human approved in the microsecond after submit: fail cleanly so the
                        // record never stalls in `Executing`.
                        let _ = shared.approvals.complete(&id, Err(err.to_string())).await;
                    }
                } else {
                    shared
                        .approvals
                        .close_session(&scope.agent_session_id)
                        .await;
                }
                return Err(err);
            }
            tokio::spawn(execute_when_approved(
                shared.clone(),
                scope.clone(),
                kind,
                token.to_string(),
                id.clone(),
            ));
            let record = shared
                .approvals
                .wait_until_terminal(&id, clamp_wait(shared, wait_secs))
                .await?;
            json(&MutateOutcome {
                approval_id: Some(id),
                state: record.state,
            })
        }
    }
}

/// Runs the approved statement exactly once, independent of any client connection.
/// Driver and access mode are resolved at execution time, not at submit, so connection edits
/// made while the approval was pending apply.
async fn execute_when_approved(
    shared: Arc<Shared>,
    scope: SessionScope,
    kind: ScopeKind,
    token: String,
    id: String,
) {
    let Ok(ApprovalState::Executing { statement, .. }) =
        shared.approvals.wait_for_decision(&id).await
    else {
        return;
    };
    let outcome = async {
        // Never create a driver for a cross target that was closed or disallowed meanwhile.
        if kind == ScopeKind::AgentCross {
            live_cross_target(&shared, &scope.connection_id)?;
        }
        let driver = shared.drivers.driver(&scope.connection_id).await?;
        // Re-check right before the write: a human-edited statement bypassed the submit-time
        // check, and the access mode (or MCP workspace exposure) may have changed since.
        let access_mode = match kind {
            ScopeKind::Workspace => {
                shared
                    .workspace
                    .resolve_live_connection(&token, &scope.connection_id)?
                    .access_mode
            }
            ScopeKind::AgentCross => live_cross_target(&shared, &scope.connection_id)?.access_mode,
            ScopeKind::Tab => {
                // A stopped in-app agent's session is gone; its approved write still runs under
                // the scope it was submitted with unless the connection was edited while live.
                let live = shared.tokens.lookup(&token);
                let base = live.as_ref().unwrap_or(&scope);
                check_own_database_override(&shared, &scope.database, &base.database)?;
                base.access_mode
            }
        };
        check_execution(
            scope.engine,
            access_mode,
            ExecutionIntent::Mutate,
            &statement,
        )?;
        driver.execute_write(&scope.database, &statement).await
    }
    .await
    .map_err(|e| e.to_string());
    let label = match &outcome {
        Ok(_) => "executed".to_string(),
        Err(e) => format!("failed: {e}"),
    };
    match shared.approvals.complete(&id, outcome).await {
        Ok(_) => audit(&shared, &scope, &statement, label),
        Err(MantaError::ApprovalNotFound(_)) => audit(
            &shared,
            &scope,
            &statement,
            format!("{label} ({SESSION_CLOSED})"),
        ),
        Err(_) => {}
    }
}
