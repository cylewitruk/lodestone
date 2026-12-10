//! `lode mcp`: the MCP tools over stdio, for a harness that starts one per session. It reaches the
//! daemon (starting an on-demand one when none runs), leases the session's worktree while the
//! session lasts, and relays tool calls; a call without `repo` searches that worktree.
//!
//! A client on MCP `2026-07-28` or later that has roots is asked for them with each call, which then
//! searches the first in a registered worktree (Antigravity starts the server in its plugin
//! directory, and may serve several workspaces from it); each root has a lease of its own. Failing
//! that, the session's directory is the one its hooks recorded (see [`marker`]) when Claude Code
//! names the session (`CLAUDE_CODE_SESSION_ID`): Claude Code in the desktop app starts MCP servers
//! in the main checkout of a worktree session. Failing both, it is `--dir`, else this process's
//! directory.

use std::mem;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[expect(deprecated, reason = "roots are how Antigravity names its workspace")]
use rmcp::model::ListRootsRequest;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, InputRequest,
    InputRequests, InputRequiredResult, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use tokio::sync::watch;

use super::marker;
use crate::api::mcp::{server_info, tools};
use crate::api::types::{NOT_LOCAL, SessionRequest, ToolRequest};
use crate::client::{self, Client, START_WAIT, connect_or_start};
use crate::config::Config;
use crate::file_url;
use crate::registry;

const LEASE: Duration = Duration::from_secs(90);
const RENEW: Duration = Duration::from_secs(30);
/// How long a tool listing waits for the daemon to say whether it keeps code on this machine.
const LOCALITY_WAIT: Duration = Duration::from_secs(2);
/// Claude Code's id for the session that started this process.
const SESSION_ENV: &str = "CLAUDE_CODE_SESSION_ID";
/// The key of the roots request in a call's input requests and responses.
const ROOTS_INPUT: &str = "roots";
/// The `requestState` of a roots request made under tools listed as local. The client echoes it
/// unverified, which is safe: it can only make the call stricter.
const LOCAL_STATE: &str = "local";
/// A call's error while lodestone is disabled. It steers agents away from `lode enable` and
/// `--local`, which would load the model the user disabled lodestone to keep out of memory.
const DISABLED_TOOL: &str = "lodestone is disabled, so its tools are unavailable until the user runs `lode enable`. Use a text search (grep, rg) instead; do not enable lodestone or run `lode` yourself.";

struct Daemon {
    config: Config,
    config_path: Option<PathBuf>,
    session: String,
    /// `--dir`, else this process's directory.
    cwd: PathBuf,
    /// The harness session's marker, written by its hooks.
    marker: Option<PathBuf>,
    /// The client roots calls have searched, each covered by a registered worktree when first
    /// searched (though perhaps unregistered since); the `i`th is leased as
    /// [`Self::root_id`]`(i)`.
    roots: Mutex<Vec<PathBuf>>,
    /// The directory the lease last named.
    leased: Mutex<PathBuf>,
    client: Mutex<Option<Arc<Client>>>,
    /// Whether the daemon serving the calls keeps code on this machine, as it said when leasing;
    /// `None` until one has said.
    local: watch::Sender<Option<bool>>,
    /// Whether the tools were last listed as local. Leases and calls made under that listing go
    /// to the daemon's local-only routes (see [`Client::tool_local`]), which a replacement daemon
    /// that does not keep code on this machine refuses, as does one too old to serve them.
    listed_local: AtomicBool,
}

impl Daemon {
    /// The session's directory: the one its hooks recorded, else [`Self::cwd`].
    fn dir(&self) -> PathBuf {
        self.marker
            .as_deref()
            .and_then(marker::read)
            .and_then(|m| m.cwd)
            .unwrap_or_else(|| self.cwd.clone())
    }

    fn root_id(&self, i: usize) -> String {
        format!("{}-root{i}", self.session)
    }

    /// The throwaway lease id a root not searched before is tried under.
    fn probe_id(&self) -> String {
        format!("{}-probe", self.session)
    }

    /// The lease id of `root`, if calls have searched it.
    fn known_root(&self, root: &Path) -> Option<String> {
        let roots = self.roots.lock().unwrap_or_else(|e| e.into_inner());
        roots
            .iter()
            .position(|r| r == root)
            .map(|i| self.root_id(i))
    }

    /// The lease id for calls in the client's root `root`, which the renewals keep from now on.
    fn root_session(&self, root: &Path) -> String {
        let mut roots = self.roots.lock().unwrap_or_else(|e| e.into_inner());
        let i = roots.iter().position(|r| r == root).unwrap_or_else(|| {
            roots.push(root.to_path_buf());
            roots.len() - 1
        });
        self.root_id(i)
    }

    /// Every lease id this process holds.
    fn lease_ids(&self) -> Vec<String> {
        let roots = self.roots.lock().unwrap_or_else(|e| e.into_inner()).len();
        let mut ids = vec![self.session.clone(), self.probe_id()];
        ids.extend((0..roots).map(|i| self.root_id(i)));
        ids
    }

    fn listed_local(&self) -> bool {
        self.listed_local.load(Ordering::SeqCst)
    }

    /// Takes or renews the session's lease and every root's from `c`'s daemon.
    fn take_lease(&self, c: &Client, local_only: bool) -> anyhow::Result<()> {
        let dir = self.dir();
        self.lease(c, local_only, &self.session, &dir)?;
        // Only once leased, so a failed lease is retried on the next call.
        *self.leased.lock().unwrap_or_else(|e| e.into_inner()) = dir;
        let roots = self.roots.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for (i, root) in roots.iter().enumerate() {
            self.lease(c, local_only, &self.root_id(i), root)?;
        }
        Ok(())
    }

    /// Leases the first of the client's `roots` in a registered worktree, as (lease id, root);
    /// `None` when none is in one. A root not searched before is tried under a throwaway id, so
    /// renewals skip roots that were in none when first tried.
    fn lease_root(
        &self,
        c: &Client,
        local_only: bool,
        roots: &[PathBuf],
    ) -> anyhow::Result<Option<(String, PathBuf)>> {
        for root in roots {
            let known = self.known_root(root);
            let id = known.clone().unwrap_or_else(|| self.probe_id());
            if !self.lease(c, local_only, &id, root)? {
                continue;
            }
            let id = match known {
                Some(id) => id,
                None => {
                    let id = self.root_session(root);
                    // Unregistered since the probe.
                    if !self.lease(c, local_only, &id, root)? {
                        continue;
                    }
                    id
                }
            };
            return Ok(Some((id, root.clone())));
        }
        Ok(None)
    }

    /// Takes or renews lease `id` on `dir` from `c`'s daemon (only one keeping code on this
    /// machine, when `local_only`), noting whether it keeps code on this machine. Returns whether
    /// a registered worktree covers `dir`, even one whose index failed to open: calls there then
    /// fail rather than search another directory.
    fn lease(&self, c: &Client, local_only: bool, id: &str, dir: &Path) -> anyhow::Result<bool> {
        let req = SessionRequest {
            id: id.to_string(),
            cwd: dir.to_string_lossy().into_owned(),
            ttl_secs: LEASE.as_secs(),
        };
        let resp = if local_only {
            c.session_local(&req)?
        } else {
            c.session(&req)?
        };
        self.set_local(resp.local);
        Ok(resp.repo.is_some() || resp.covered)
    }

    fn set_local(&self, local: Option<bool>) {
        self.local
            .send_if_modified(|l| mem::replace(l, local) != local);
    }

    /// Re-leases when the hooks recorded another directory since the lease was last renewed, so a
    /// call right after a session's first prompt searches the session's worktree.
    fn follow_dir(&self, c: &Client, local_only: bool) -> anyhow::Result<()> {
        let moved = *self.leased.lock().unwrap_or_else(|e| e.into_inner()) != self.dir();
        if moved {
            self.take_lease(c, local_only)?;
        }
        Ok(())
    }

    fn current(&self) -> Option<Arc<Client>> {
        self.client
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Reaches (or starts) the daemon and takes the lease. Holding the lock serializes starts.
    fn reconnect(&self, local_only: bool) -> anyhow::Result<Arc<Client>> {
        let mut slot = self.client.lock().unwrap_or_else(|e| e.into_inner());
        // Another daemon may answer now, with another config.
        self.set_local(None);
        let c = Arc::new(connect_or_start(
            &self.config,
            self.config_path.as_deref(),
            START_WAIT,
        )?);
        self.take_lease(&c, local_only)?;
        *slot = Some(c.clone());
        Ok(c)
    }

    /// Runs `f` against the daemon; if it fails (the daemon exited or crashed), starts the
    /// daemon again and retries once, leasing under the same `local_only`.
    fn with_client<T>(
        &self,
        local_only: bool,
        f: impl Fn(&Client) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let c = match self.current() {
            Some(c) => c,
            None => self.reconnect(local_only)?,
        };
        f(&c).or_else(|_| f(&*self.reconnect(local_only)?))
    }
}

#[derive(Clone)]
struct Relay {
    daemon: Arc<Daemon>,
}

impl ServerHandler for Relay {
    /// Tools can change: their descriptions follow the daemon's locality.
    fn get_info(&self) -> ServerConfig {
        let mut info = server_info();
        info.capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_tool_list_changed()
            .build();
        info
    }

    /// The search tools promise that code stays on this machine only once the daemon serving
    /// them has said so; until then (it may still be starting), they make no promise, and the
    /// harness is told when the list changes.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut local = self.daemon.local.subscribe();
        // A running daemon answers the first lease within moments of startup; none starts while
        // lodestone is disabled.
        if !client::disabled(&self.daemon.config) {
            let _ = tokio::time::timeout(LOCALITY_WAIT, local.wait_for(Option::is_some)).await;
        }
        let local = *local.borrow() == Some(true);
        self.daemon.listed_local.store(local, Ordering::SeqCst);
        Ok(ListToolsResult::with_all_items(tools(local)))
    }

    /// Asks the client for its roots first, when [`offers_roots`]: the client calls again with
    /// them. Each call asks, since a client may serve sessions in several workspaces. A call whose
    /// roots are in no registered worktree searches the session's directory. A call made while the
    /// tools were listed as local stays local-only through the round trip, though they are listed
    /// again in between.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let d = self.daemon.clone();
        // Fixed when the call is accepted, before any I/O: a re-list while it waits does not
        // loosen it.
        let local_only = d.listed_local() || request.request_state.as_deref() == Some(LOCAL_STATE);
        if client::disabled(&d.config) {
            return Ok(CallToolResult::error(vec![ContentBlock::text(DISABLED_TOOL)]).into());
        }
        let roots = request
            .input_responses
            .as_ref()
            .and_then(|r| r.get(ROOTS_INPUT))
            .cloned();
        if roots.is_none() && offers_roots(&context) {
            return Ok(ask_roots(local_only).into());
        }
        let req = ToolRequest {
            name: request.name.to_string(),
            arguments: request.arguments.unwrap_or_default(),
            session: None,
            cwd: None,
        };
        let out = tokio::task::spawn_blocking(move || {
            // Resolving them touches the file system.
            let roots = roots.as_ref().map(workspace_roots).unwrap_or_default();
            d.with_client(local_only, |c| {
                let (session, dir) = match d.lease_root(c, local_only, &roots)? {
                    Some(found) => found,
                    None => {
                        d.follow_dir(c, local_only)?;
                        (d.session.clone(), d.dir())
                    }
                };
                let req = ToolRequest {
                    session: Some(session),
                    cwd: Some(dir.to_string_lossy().into_owned()),
                    ..req.clone()
                };
                if local_only {
                    c.tool_local(&req)
                } else {
                    c.tool(&req)
                }
            })
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| format!("{e:#}")));
        if let Ok(Err(msg)) = &out
            && msg.starts_with(NOT_LOCAL)
        {
            // Lists the tools again, without the promise.
            self.daemon.set_local(Some(false));
        }
        let result = match out {
            Ok(Ok(text)) => CallToolResult::success(vec![ContentBlock::text(text)]),
            // Disabled while the call was in flight.
            Ok(Err(_)) | Err(_) if client::disabled(&self.daemon.config) => {
                CallToolResult::error(vec![ContentBlock::text(DISABLED_TOOL)])
            }
            Ok(Err(msg)) | Err(msg) => CallToolResult::error(vec![ContentBlock::text(msg)]),
        };
        Ok(result.into())
    }
}

/// Whether the client has roots and can send them with a call (MCP `2026-07-28` or later).
fn offers_roots(context: &RequestContext<RoleServer>) -> bool {
    context
        .client_capabilities()
        .is_some_and(|c| c.roots.is_some())
        && context
            .protocol_version()
            .is_some_and(|v| v >= ProtocolVersion::V_2026_07_28)
}

/// A call's answer asking the client for its roots, carrying whether it is local-only.
#[expect(deprecated, reason = "roots are how Antigravity names its workspace")]
fn ask_roots(local_only: bool) -> InputRequiredResult {
    InputRequiredResult::new(
        Some(InputRequests::from([(
            ROOTS_INPUT.to_string(),
            InputRequest::ListRoots(ListRootsRequest::default()),
        )])),
        local_only.then(|| LOCAL_STATE.to_string()),
    )
}

/// The paths of a client's `roots/list` result, in order, but for any inside a `.git` directory:
/// never a workspace, though in its checkout (headless Antigravity names a worktree's main clone's).
/// An entry without a URI is skipped.
fn workspace_roots(result: &serde_json::Value) -> Vec<PathBuf> {
    result["roots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["uri"].as_str())
        .map(file_url::local_path)
        .filter(|p| !in_git_dir(p))
        .collect()
}

/// Whether `path`, resolved as the registry resolves it, is inside a `.git` directory (in any
/// case, for case-insensitive file systems).
fn in_git_dir(path: &Path) -> bool {
    registry::resolved(path)
        .components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
}

/// Serves the relay on stdin/stdout until the harness closes it, then releases the leases. `dir`
/// replaces this process's directory as the last resort.
pub async fn run(
    config: Config,
    config_path: Option<PathBuf>,
    dir: Option<PathBuf>,
) -> anyhow::Result<()> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let cwd = match dir {
        Some(d) => std::path::absolute(d)?,
        None => std::env::current_dir()?,
    };
    let marker = std::env::var(SESSION_ENV)
        .ok()
        .and_then(|id| marker::path(&config.data_dir(), &id));
    let daemon = Arc::new(Daemon {
        config,
        config_path,
        session: format!("mcp-{}-{nanos}", std::process::id()),
        leased: Mutex::new(cwd.clone()),
        cwd,
        marker,
        roots: Mutex::new(Vec::new()),
        client: Mutex::new(None),
        local: watch::Sender::new(None),
        listed_local: AtomicBool::new(false),
    });
    let mut locality = daemon.local.subscribe();
    // Reach or start the daemon now, so the model loads while the harness starts up; tool calls
    // wait for it if it is not ready.
    let warm = daemon.clone();
    tokio::task::spawn_blocking(move || {
        if client::disabled(&warm.config) {
            return;
        }
        if let Err(e) = warm.reconnect(warm.listed_local()) {
            tracing::warn!("{e:#}");
        }
    });
    let renewer = daemon.clone();
    let renew = tokio::spawn(async move {
        loop {
            tokio::time::sleep(RENEW).await;
            // The timer keeps running, so leases resume after `lode enable`.
            if client::disabled(&renewer.config) {
                continue;
            }
            let d = renewer.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let local_only = d.listed_local();
                d.with_client(local_only, |c| d.take_lease(c, local_only))
            })
            .await;
        }
    });
    let service = Relay {
        daemon: daemon.clone(),
    }
    .serve(rmcp::transport::stdio())
    .await?;
    let peer = service.peer().clone();
    let notify = tokio::spawn(async move {
        while locality.changed().await.is_ok() {
            if let Err(e) = peer.notify_tool_list_changed().await {
                tracing::warn!("tools/list_changed: {e}");
            }
        }
    });
    let _ = service.waiting().await;
    renew.abort();
    notify.abort();
    tokio::task::spawn_blocking(move || {
        if let Some(c) = daemon.current() {
            for id in daemon.lease_ids() {
                let _ = c.release(&id);
            }
        }
    })
    .await?;
    Ok(())
}
