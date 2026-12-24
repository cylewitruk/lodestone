//! End-to-end tests against the `lode` binary with a deterministic embedder
//! (`LODESTONE_TEST_EMBEDDER=hash`): REST, MCP over streamable HTTP, watcher freshness, branch
//! switches, concurrent clients and crash consistency.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
#[cfg(not(unix))]
use std::net::{TcpListener as FakeListener, TcpStream as FakeStream};
#[cfg(unix)]
use std::os::unix::net::{UnixListener as FakeListener, UnixStream as FakeStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lodestone::api::mcp::{
    LOCAL_NOTE, SEMANTIC_DESCRIPTION, SIMILAR_DESCRIPTION, STATUS_DESCRIPTION,
};
use lodestone::api::types::{
    NOT_LOCAL, RegisterRequest, SearchResponse, SessionRequest, StatusOverview, StatusReport,
    ToolRequest, UnregisterRequest,
};
use lodestone::cache::EmbeddingCache;
use lodestone::client::Client;
use lodestone::config::Config;
use lodestone::index::{ItemStore, Lexical, Manifest, TokenizerKind, VectorIndex, worktree_id};
use lodestone::testutil::tempdir;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_lode");

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

pub fn git(root: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args([
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// A Cargo workspace with `n` generated modules.
pub fn repo(n: usize) -> PathBuf {
    let root = tempdir().join("repo");
    write(&root, "Cargo.toml", "[workspace]\nmembers = [\"core\"]\n");
    write(&root, "core/Cargo.toml", "[package]\nname = \"core\"\n");
    write(&root, ".gitignore", "target/\n");
    for i in 0..n {
        write(
            &root,
            &format!("core/src/m{i}.rs"),
            &format!(
                "/// Module {i} helper that computes value {i}.\npub fn helper_{i}(x: u64) -> u64 {{ x + {i} }}\n\n/// Second helper {i}.\npub fn other_{i}() {{}}\n"
            ),
        );
    }
    root
}

struct Daemon {
    child: Child,
    base: String,
}

impl Daemon {
    fn start(home: &Path, delay_ms: u64) -> Self {
        Self::start_with_env(home, delay_ms, &[])
    }

    fn start_with_env(home: &Path, delay_ms: u64, env: &[(&str, &Path)]) -> Self {
        let port = free_port();
        // Windows has no socket: the CLI reaches this daemon on the configured port.
        if cfg!(windows) && !home.join("config.toml").exists() {
            write(home, "config.toml", &format!("port = {port}\n"));
        }
        let child = Command::new(BIN)
            .args(["serve", "--port", &port.to_string()])
            .env("LODESTONE_HOME", home)
            .env("LODESTONE_TEST_EMBEDDER", "hash")
            .env("LODESTONE_TEST_EMBED_DELAY_MS", delay_ms.to_string())
            .envs(env.iter().copied())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let d = Daemon {
            child,
            base: format!("http://127.0.0.1:{port}"),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while ureq::get(format!("{}/v1/repos", d.base)).call().is_err() {
            assert!(Instant::now() < deadline, "daemon did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        d
    }

    fn post(&self, path: &str, body: Value) -> Value {
        ureq::post(format!("{}{path}", self.base))
            .send_json(&body)
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    }

    fn status(&self) -> StatusReport {
        ureq::get(format!("{}/v1/status", self.base))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    }

    fn search(&self, q: &str) -> SearchResponse {
        serde_json::from_value(self.post("/v1/search", json!({ "query": q, "top_k": 8 }))).unwrap()
    }

    fn wait_fresh(&self, timeout: Duration) -> Duration {
        let start = Instant::now();
        loop {
            let st = self.status();
            if st.files_indexed > 0 && !st.stale && !st.indexing.running {
                return start.elapsed();
            }
            assert!(
                start.elapsed() < timeout,
                "not fresh after {timeout:?}: {st:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Minimal MCP client over streamable HTTP (JSON or SSE responses).
struct Mcp {
    url: String,
    session: Option<String>,
    next: u64,
}

impl Mcp {
    fn connect(base: &str) -> Self {
        let mut m = Mcp {
            url: format!("{base}/mcp"),
            session: None,
            next: 1,
        };
        m.request("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } }));
        m.notify("notifications/initialized");
        m
    }

    fn send(&mut self, body: Value) -> Option<Value> {
        let mut req = ureq::post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("MCP-Protocol-Version", "2025-06-18");
        if let Some(s) = &self.session {
            req = req.header("Mcp-Session-Id", s);
        }
        let mut resp = req.send_json(&body).unwrap();
        if let Some(s) = resp.headers().get("mcp-session-id") {
            self.session = Some(s.to_str().unwrap().to_string());
        }
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        let id = body.get("id").cloned()?;
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            return Some(v);
        }
        text.lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
            .find(|v| v.get("id") == Some(&id))
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let v = self
            .send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .expect("response");
        assert!(v.get("error").is_none(), "{v}");
        v["result"].clone()
    }

    fn notify(&mut self, method: &str) {
        self.send(json!({ "jsonrpc": "2.0", "method": method }));
    }
}

#[test]
fn daemon_rest_mcp_and_freshness() {
    let root = repo(20);
    let home = tempdir();
    let d = Daemon::start(&home, 0);
    d.post("/v1/register", json!({ "path": root.to_string_lossy() }));
    d.wait_fresh(Duration::from_secs(30));
    assert_eq!(d.search("helper_7").results[0].name, "helper_7");

    // MCP: three tools with the exact descriptions, all callable.
    let mut mcp = Mcp::connect(&d.base);
    let tools = mcp.request("tools/list", json!({}))["tools"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(tools.len(), 3);
    let desc = |n: &str| {
        tools.iter().find(|t| t["name"] == n).unwrap()["description"]
            .as_str()
            .unwrap()
            .to_string()
    };
    // The test daemon's embeddings are local.
    assert_eq!(
        desc("semantic_code_search"),
        format!("{SEMANTIC_DESCRIPTION} {LOCAL_NOTE}")
    );
    assert_eq!(
        desc("similar_code_search"),
        format!("{SIMILAR_DESCRIPTION} {LOCAL_NOTE}")
    );
    assert_eq!(desc("status"), STATUS_DESCRIPTION);
    let out = mcp.request(
        "tools/call",
        json!({ "name": "semantic_code_search", "arguments": { "query": "helper_3" } }),
    );
    let text = out["content"][0]["text"].as_str().unwrap();
    assert!(
        text.lines().next().unwrap().starts_with(
            "core/src/m3.rs:2:8  lines 2-2  pub fn helper_3(x: u64) -> u64  — Module 3 helper"
        ),
        "{text}"
    );
    let out = mcp.request(
        "tools/call",
        json!({ "name": "similar_code_search", "arguments": { "code": "pub fn helper_3(x: u64) -> u64 { x + 3 }" } }),
    );
    let text = out["content"][0]["text"].as_str().unwrap();
    // The passed code's own definition is listed apart, after the ranked results.
    let (ranked, matching) = text.split_once("# matching the passed code").unwrap();
    assert!(!ranked.contains("fn helper_3("), "{text}");
    assert!(
        matching
            .lines()
            .nth(1)
            .unwrap()
            .starts_with("core/src/m3.rs:2:8"),
        "{text}"
    );
    // Several definitions in one call: a section each, fewer results each.
    let out = mcp.request(
        "tools/call",
        json!({ "name": "similar_code_search", "arguments": { "code": [
            "pub fn helper_3(x: u64) -> u64 { x + 3 }",
            "+pub fn other_5() {}",
        ] } }),
    );
    let text = out["content"][0]["text"].as_str().unwrap();
    let sections: Vec<&str> = text.split("\n\n").collect();
    assert_eq!(sections.len(), 2, "{text}");
    assert!(sections[0].starts_with("## 1/2: pub fn helper_3"), "{text}");
    assert!(
        sections[1].starts_with("## 2/2: pub fn other_5()"),
        "{text}"
    );
    for s in &sections {
        let ranked = s.split("# matching the passed code").next().unwrap();
        let results = ranked.lines().filter(|l| l.contains("  lines ")).count();
        assert!((1..=12).contains(&results), "{s}");
    }
    assert!(sections[0].contains("# matching the passed code"), "{text}");
    let out = mcp.request("tools/call", json!({ "name": "status", "arguments": {} }));
    let text = out["content"][0]["text"].as_str().unwrap();
    assert!(
        text.lines()
            .any(|l| l.split_whitespace().eq(["files", "20"])),
        "{text}"
    );

    // Edit → searchable within 2 s.
    let t = Instant::now();
    write(
        &root,
        "core/src/fresh.rs",
        "/// Freshly written.\npub fn freshly_written_helper() {}\n",
    );
    loop {
        if d.search("freshly_written_helper")
            .results
            .first()
            .is_some_and(|r| r.name == "freshly_written_helper")
        {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "edit not searchable within 2s"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("edit_to_searchable_ms={}", t.elapsed().as_millis());

    // Deletion propagates.
    fs::remove_file(root.join("core/src/m0.rs")).unwrap();
    let t = Instant::now();
    while d
        .search("helper_0")
        .results
        .iter()
        .any(|r| r.name == "helper_0")
    {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn branch_switch_rescans_with_cache_hits() {
    let root = repo(200);
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "init"]);
    git(&root, &["checkout", "-q", "-b", "feature"]);
    for i in 0..5 {
        write(
            &root,
            &format!("core/src/m{i}.rs"),
            &format!("/// Feature version {i}.\npub fn feature_{i}() {{}}\n"),
        );
    }
    git(&root, &["commit", "-q", "-am", "feature"]);
    git(&root, &["checkout", "-q", "main"]);
    let home = tempdir();
    let d = Daemon::start(&home, 0);
    d.post("/v1/register", json!({ "path": root.to_string_lossy() }));
    d.wait_fresh(Duration::from_secs(60));
    std::thread::sleep(Duration::from_millis(800));
    let t = Instant::now();
    git(&root, &["checkout", "-q", "feature"]);
    // Presence, not rank: the test embedder hashes words into 64 buckets, so different items
    // can get identical vectors (`helper_3` and `helper_44` do), and their order is arbitrary.
    let has = |query: &str, name: &str| d.search(query).results.iter().any(|r| r.name == name);
    loop {
        let found = has("feature_3", "feature_3");
        let st = d.status();
        if found && !st.stale {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(30),
            "branch switch not fresh in 30s: {st:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    println!("branch_switch_fresh_ms={}", t.elapsed().as_millis());
    // Switching back is all cache hits: nothing new reaches the embedding cache. (It may take
    // several passes, as file and ref changes can land in separate debounce windows.)
    let cache = EmbeddingCache::open(&home.join("cache.sqlite")).unwrap();
    let (before, _) = cache.stats().unwrap();
    assert!(before > 0, "no embedding cache at {}", home.display());
    git(&root, &["checkout", "-q", "main"]);
    let t = Instant::now();
    loop {
        let st = d.status();
        let back = has("helper_3", "helper_3") && !has("feature_3", "feature_3");
        if back && !st.stale {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(30),
            "switch back not fresh in 30s (top results for helper_3: {:?}): {st:?}",
            d.search("helper_3")
                .results
                .iter()
                .take(3)
                .map(|r| format!("{} {}:{}", r.name, r.path, r.line))
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let (after, _) = cache.stats().unwrap();
    assert_eq!(after, before, "switching back embedded new chunks");
}

#[test]
fn concurrent_clients_during_reindex() {
    let root = repo(300);
    let home = tempdir();
    let d = Daemon::start(&home, 20);
    d.post("/v1/register", json!({ "path": root.to_string_lossy() }));
    d.wait_fresh(Duration::from_secs(60));
    let stop = Arc::new(AtomicBool::new(false));
    let editor = {
        let (root, stop) = (root.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut i = 0;
            while !stop.load(Ordering::SeqCst) {
                write(
                    &root,
                    &format!("core/src/m{}.rs", i % 300),
                    &format!("/// Edited {i}.\npub fn edited_{i}() {{}}\n"),
                );
                i += 1;
                std::thread::sleep(Duration::from_millis(30));
            }
        })
    };
    let errors = Arc::new(std::sync::Mutex::new(Vec::new()));
    let latencies = Arc::new(std::sync::Mutex::new(Vec::new()));
    let threads: Vec<_> = (0..8)
        .map(|t| {
            let (base, errors, latencies) = (d.base.clone(), errors.clone(), latencies.clone());
            std::thread::spawn(move || {
                for i in 0..200 {
                    let start = Instant::now();
                    let r = ureq::post(format!("{base}/v1/search")).send_json(
                        json!({ "query": format!("helper {} value", (t * 200 + i) % 300) }),
                    );
                    let error = match r {
                        Ok(mut resp) if resp.status() == 200 => {
                            let _: SearchResponse = resp.body_mut().read_json().unwrap();
                            None
                        }
                        Ok(mut resp) => Some(format!(
                            "{}: {}",
                            resp.status(),
                            resp.body_mut().read_to_string().unwrap_or_default()
                        )),
                        Err(e) => Some(e.to_string()),
                    };
                    if let Some(e) = error {
                        errors.lock().unwrap().push(e);
                    }
                    latencies
                        .lock()
                        .unwrap()
                        .push(start.elapsed().as_secs_f64() * 1000.0);
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    stop.store(true, Ordering::SeqCst);
    editor.join().unwrap();
    let mut l = latencies.lock().unwrap().clone();
    l.sort_by(f64::total_cmp);
    println!(
        "concurrent: requests={} errors={} p50_ms={:.1} p99_ms={:.1}",
        l.len(),
        errors.lock().unwrap().len(),
        l[l.len() / 2],
        l[l.len() * 99 / 100]
    );
    let errors = errors.lock().unwrap();
    assert!(
        errors.is_empty(),
        "{} failed: {:?}",
        errors.len(),
        &errors[..errors.len().min(5)]
    );
    assert_eq!(l.len(), 1600);
}

/// Kill an indexing process mid-run, then restart: the index must be consistent (every
/// manifest entry backed by items, every item by a vector and a lexical doc).
#[test]
fn kill_mid_index_leaves_consistent_index() {
    let root = repo(600);
    let home = tempdir();
    let mut child = Command::new(BIN)
        .args(["--local", "index", &root.to_string_lossy()])
        .env("LODESTONE_HOME", &home)
        .env("LODESTONE_TEST_EMBEDDER", "hash")
        .env("LODESTONE_TEST_EMBED_DELAY_MS", "150")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let canonical = fs::canonicalize(&root).unwrap();
    let dir = home.join("worktrees").join(worktree_id(&canonical));
    let manifest_path = dir.join("manifest.json");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let n = Manifest::load(&manifest_path)
            .ok()
            .flatten()
            .map(|m| m.files.len())
            .unwrap_or(0);
        if n > 0 {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(120));
    child.kill().unwrap();
    child.wait().unwrap();
    let partial = Manifest::load(&manifest_path).unwrap().unwrap();
    assert!(
        partial.files.len() < 600,
        "killed too late: {}",
        partial.files.len()
    );

    let ok = Command::new(BIN)
        .args(["--local", "index", &root.to_string_lossy()])
        .env("LODESTONE_HOME", &home)
        .env("LODESTONE_TEST_EMBEDDER", "hash")
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let m = Manifest::load(&manifest_path).unwrap().unwrap();
    assert_eq!(m.files.len(), 600);
    let rows = ItemStore::open(&dir.join("items.sqlite"))
        .unwrap()
        .load_all()
        .unwrap();
    let ids: std::collections::HashSet<u64> = rows.iter().map(|r| r.id).collect();
    let manifest_ids: std::collections::HashSet<u64> = m
        .files
        .values()
        .flat_map(|e| e.chunk_ids.iter().copied())
        .collect();
    assert_eq!(ids, manifest_ids, "items and manifest disagree");
    let config = Config {
        data_dir: Some(home.clone()),
        ..Config::default()
    };
    let v = VectorIndex::load(&dir.join("vectors.usearch"), 64, config.vector_precision)
        .unwrap()
        .unwrap();
    assert!(
        rows.iter().all(|r| v.contains(r.id)),
        "items without vectors"
    );
    let lex = Lexical::open(&dir.join("lexical"), TokenizerKind::Code).unwrap();
    assert_eq!(lex.searcher().num_docs() as usize, rows.len());
    println!(
        "kill_mid_index: partial_files={} final_items={}",
        partial.files.len(),
        rows.len()
    );
}

/// Writes `home/gitconfig`, which makes the empty `home/git-ignore` the global git excludes file
/// for a process given `GIT_CONFIG_GLOBAL` pointing at it, so the machine's git config cannot
/// interfere. Returns the config's path.
fn own_git_config(home: &Path) -> PathBuf {
    write(home, "git-ignore", "");
    // `ignore` expands every `~` in the path, and Windows temp dirs can be 8.3 short names
    // (`RUNNER~1`); canonicalizing resolves them. Git config reads `\` as an escape.
    let excludes = fs::canonicalize(home.join("git-ignore")).unwrap();
    let excludes = excludes.to_string_lossy();
    let excludes = excludes.strip_prefix(r"\\?\").unwrap_or(&excludes);
    write(
        home,
        "gitconfig",
        &format!("[core]\n\texcludesFile = {}\n", excludes.replace('\\', "/")),
    );
    home.join("gitconfig")
}

#[test]
fn watcher_indexes_only_files_a_full_scan_would() {
    let root = repo(2);
    let home = tempdir();
    let gitconfig = own_git_config(&home);
    write(&home, "git-ignore", "scratch/\n");
    let d = Daemon::start_with_env(&home, 0, &[("GIT_CONFIG_GLOBAL", &gitconfig)]);
    d.post("/v1/register", json!({ "path": root.to_string_lossy() }));
    d.wait_fresh(Duration::from_secs(30));
    let before = d.status().files_indexed;

    // Excluded by a nested .gitignore, by being hidden, and by the global excludes file; only
    // the last file is indexable.
    write(&root, "core/nested/.gitignore", "ignored/\n");
    write(
        &root,
        "core/nested/ignored/n.rs",
        "pub fn nested_ignored() {}\n",
    );
    write(&root, "core/.hidden/h.rs", "pub fn in_hidden_dir() {}\n");
    write(&root, "scratch/g.rs", "pub fn globally_ignored() {}\n");
    write(&root, "core/src/fresh.rs", "pub fn freshly_added() {}\n");

    wait_until(
        "the new file to be indexed",
        Duration::from_secs(30),
        || d.status().files_indexed > before,
    );
    // Let any later batch of events land before checking nothing else came in.
    std::thread::sleep(Duration::from_secs(2));
    d.wait_fresh(Duration::from_secs(30));
    assert_eq!(d.status().files_indexed, before + 1);
    let paths: Vec<String> = [
        "nested_ignored",
        "in_hidden_dir",
        "globally_ignored",
        "freshly_added",
    ]
    .iter()
    .flat_map(|q| d.search(q).results)
    .map(|r| r.path)
    .collect();
    assert!(paths.iter().any(|p| p == "core/src/fresh.rs"), "{paths:?}");
    for excluded in [
        "core/nested/ignored/n.rs",
        "core/.hidden/h.rs",
        "scratch/g.rs",
    ] {
        assert!(
            !paths.iter().any(|p| p == excluded),
            "{excluded} indexed: {paths:?}"
        );
    }
}

/// A home whose config sets a short idle timeout for on-demand daemons, which listen only on the
/// home's Unix socket.
pub fn on_demand_home(idle_secs: u64) -> PathBuf {
    let home = tempdir();
    let mut config = format!("idle_timeout_secs = {idle_secs}\n");
    // Windows has no socket; each test's daemon needs a port of its own.
    if cfg!(windows) {
        config.push_str(&format!("port = {}\n", free_port()));
    }
    write(&home, "config.toml", &config);
    own_git_config(&home);
    home
}

pub fn lode(home: &Path) -> Command {
    lode_at(Path::new(BIN), home)
}

/// [`lode`], running the binary at `exe`.
fn lode_at(exe: &Path, home: &Path) -> Command {
    let mut c = Command::new(exe);
    c.env("LODESTONE_HOME", home)
        // `own_git_config`'s, where the test wrote one; otherwise the machine's.
        .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
        .env("LODESTONE_TEST_EMBEDDER", "hash")
        .env_remove("LODESTONE_PORT")
        .env_remove("LODESTONE_SOCKET")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        // Never the developer's harness config.
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME");
    c
}

fn home_config(home: &Path) -> Config {
    Config {
        data_dir: Some(home.to_path_buf()),
        ..Config::load(Some(&home.join("config.toml"))).unwrap()
    }
}

/// A client for the daemon serving `home`, if one answers.
fn client(home: &Path) -> Option<Client> {
    Client::connect(&home_config(home).endpoint())
}

pub fn wait_until(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A session outside every registered worktree (Codex starts in its own directory) that searches
/// one by `repo` keeps it watched for as long as the session, not just the request lease.
#[test]
fn a_session_keeps_the_worktrees_it_searched_watched() {
    let root = repo(3);
    let home = on_demand_home(4);
    let mut child = lode(&home)
        .args(["serve", "--on-demand"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the daemon", Duration::from_secs(30), || {
        client(&home).is_some()
    });
    let c = client(&home).unwrap();
    let watcher = || c.status(None).unwrap().watcher;
    c.register(&RegisterRequest {
        path: root.to_string_lossy().into_owned(),
    })
    .unwrap();
    let elsewhere = tempdir();
    c.session(&SessionRequest {
        id: "s1".into(),
        cwd: elsewhere.to_string_lossy().into_owned(),
        ttl_secs: 60,
    })
    .unwrap();
    let mut arguments = serde_json::Map::new();
    arguments.insert("query".into(), json!("helper that computes a value"));
    arguments.insert("repo".into(), json!(root.to_string_lossy()));
    c.tool(&ToolRequest {
        name: "semantic_code_search".into(),
        arguments,
        session: Some("s1".into()),
        ..ToolRequest::default()
    })
    .unwrap()
    .unwrap();

    // Past the request lease (capped at the 4 s idle timeout) and a few sweeps: still watched.
    std::thread::sleep(Duration::from_secs(9));
    assert!(watcher().starts_with("watching"), "{}", watcher());

    // The session ends: unwatched.
    c.release("s1").unwrap();
    wait_until("unwatch", Duration::from_secs(15), || {
        watcher().starts_with("not watched")
    });
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn on_demand_daemon_watches_leased_worktrees_and_exits_when_idle() {
    let root = repo(3);
    let home = on_demand_home(4);
    let mut child = lode(&home)
        .args(["serve", "--on-demand"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the daemon", Duration::from_secs(30), || {
        client(&home).is_some()
    });
    let c = client(&home).unwrap();
    let watcher = || c.status(None).unwrap().watcher;
    c.register(&RegisterRequest {
        path: root.to_string_lossy().into_owned(),
    })
    .unwrap();

    // A session in a subdirectory leases the worktree; it stays watched while the lease lives.
    let resp = c
        .session(&SessionRequest {
            id: "s1".into(),
            cwd: root.join("core").to_string_lossy().into_owned(),
            ttl_secs: 60,
        })
        .unwrap();
    assert_eq!(resp.repo.unwrap().name, "repo");
    assert!(watcher().starts_with("watching"));

    // Released (and the registration's lease, capped at the idle timeout, expired): unwatched,
    // then the daemon exits and removes its socket.
    c.release("s1").unwrap();
    wait_until("unwatch", Duration::from_secs(15), || {
        watcher().starts_with("not watched")
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            break;
        }
        assert!(Instant::now() < deadline, "daemon did not exit when idle");
        std::thread::sleep(Duration::from_millis(100));
    }
    #[cfg(unix)]
    assert!(!home_config(&home).socket_path().exists());
}

#[cfg(unix)]
#[test]
fn one_daemon_per_socket_and_stale_sockets_are_replaced() {
    use std::os::unix::fs::PermissionsExt;

    let home = on_demand_home(0);
    // A socket file left by a daemon that crashed: nothing listens on it.
    let socket = home_config(&home).socket_path();
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    assert!(socket.exists() && client(&home).is_none());

    let mut first = lode(&home)
        .args(["serve", "--on-demand"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the daemon", Duration::from_secs(30), || {
        client(&home).is_some()
    });
    let mode = fs::metadata(&socket).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "socket mode {mode:o}");

    let second = lode(&home).arg("serve").output().unwrap();
    assert!(!second.status.success());
    let err = String::from_utf8_lossy(&second.stderr);
    assert!(err.contains("another lodestone daemon"), "{err}");
    assert!(client(&home).is_some(), "the first daemon still answers");

    first.kill().unwrap();
    first.wait().unwrap();
}

#[test]
fn cli_starts_the_daemon_on_demand_but_status_does_not() {
    let root = repo(3);
    let home = on_demand_home(3);
    let run = |args: &[&str]| {
        let out = lode(&home).args(args).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), text)
    };

    run(&["status"]);
    assert!(client(&home).is_none(), "status started a daemon");

    let (ok, text) = run(&["register", &root.to_string_lossy()]);
    assert!(ok, "{text}");
    assert!(text.contains("indexing in the daemon"), "{text}");
    assert!(client(&home).is_some());

    wait_until("a search to find helper_1", Duration::from_secs(30), || {
        let (ok, text) = run(&["search", "helper_1", "--repo", &root.to_string_lossy()]);
        ok && text.contains("pub fn helper_1")
    });

    // The CLI's leases are capped at the idle timeout, so the daemon exits soon after.
    wait_until("the idle daemon to exit", Duration::from_secs(30), || {
        client(&home).is_none()
    });
}

#[cfg(unix)]
#[test]
fn cli_fails_fast_when_the_daemon_cannot_start() {
    let home = on_demand_home(3);
    // The socket's directory cannot be created, so the daemon exits at once.
    write(&home, "blocker", "");
    let socket = home.join("blocker").join("daemon.sock");
    write(
        &home,
        "config.toml",
        &format!(
            "idle_timeout_secs = 3\nsocket = {:?}\n",
            socket.to_string_lossy()
        ),
    );
    let started = Instant::now();
    let out = lode(&home).args(["search", "anything"]).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(err.contains("daemon exited"), "{err}");
    assert!(err.contains("daemon.log"), "{err}");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
}

#[cfg(unix)]
#[test]
fn stop_and_sigterm_shut_the_daemon_down_gracefully() {
    let home = on_demand_home(0);
    let socket = home_config(&home).socket_path();
    let serve = |delay_ms: &str| {
        lode(&home)
            .args(["serve", "--on-demand"])
            .env("LODESTONE_TEST_EMBED_DELAY_MS", delay_ms)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    let stop = || {
        let out = lode(&home).arg("stop").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let mut daemon = serve("0");
    wait_until("the daemon", Duration::from_secs(30), || {
        client(&home).is_some()
    });
    assert!(stop().contains("stopped"));
    assert!(daemon.wait().unwrap().success());
    assert!(!socket.exists());
    assert!(stop().contains("no lodestone daemon running"));

    // SIGTERM while an indexing pass is running: the daemon exits promptly and cleanly, without
    // waiting for the pass (each embedding call takes 6 s).
    let mut daemon = serve("6000");
    wait_until("the daemon", Duration::from_secs(30), || {
        client(&home).is_some()
    });
    let c = client(&home).unwrap();
    c.register(&RegisterRequest {
        path: repo(3).to_string_lossy().into_owned(),
    })
    .unwrap();
    wait_until("indexing", Duration::from_secs(10), || {
        c.status(None).unwrap().indexing.running
    });
    let started = Instant::now();
    let killed = Command::new("kill")
        .args(["-TERM", &daemon.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    assert!(daemon.wait().unwrap().success(), "not a graceful exit");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(!socket.exists());
}

/// `lode stop` waits for a daemon still starting (holding the endpoint's lock, not yet
/// answering) rather than taking it for none.
#[test]
fn stop_waits_for_a_daemon_still_starting() {
    let home = on_demand_home(0);
    let lock = fs::File::create(home_config(&home).lock_path()).unwrap();
    lock.lock().unwrap();
    let mut stop = lode(&home)
        .arg("stop")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        stop.try_wait().unwrap().is_none(),
        "stop returned while a daemon was starting"
    );
    drop(lock);
    let out = stop.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("no lodestone daemon running"));
}

/// `lode disable` stops the daemon, and nothing starts one until `lode enable`: not the CLI, not
/// `lode serve`, not an agent's `lode mcp` relay or session hook.
#[test]
fn disable_keeps_the_daemon_stopped_until_enable() {
    use std::io::{BufRead, BufReader, Write};

    let root = git_repo(3);
    let home = on_demand_home(30);
    let run = |args: &[&str]| {
        let out = lode(&home)
            .args(args)
            .current_dir(&root)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), text)
    };
    let (ok, text) = run(&["register"]);
    assert!(ok, "{text}");

    // An agent session's relay, running throughout.
    let mut relay = lode(&home)
        .arg("mcp")
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = relay.stdin.take().unwrap();
    let mut lines = BufReader::new(relay.stdout.take().unwrap()).lines();
    let mut send = |v: Value| writeln!(stdin, "{v}").unwrap();
    send(
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": { "name": "test", "version": "0" } } }),
    );
    rpc_response(&mut lines, 1);
    send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let mut search = |id: u64| {
        send(
            json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "semantic_code_search", "arguments": { "query": "helper_1" } } }),
        );
        let out = rpc_response(&mut lines, id);
        let text = out["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        (out["result"]["isError"] == true, text.to_string())
    };
    wait_until(
        "the relay to find helper_1",
        Duration::from_secs(30),
        || {
            let (is_error, text) = search(2);
            !is_error && text.contains("pub fn helper_1")
        },
    );

    let (ok, text) = run(&["disable"]);
    assert!(ok, "{text}");
    assert!(text.contains("stopped the daemon"), "{text}");
    assert!(client(&home).is_none());

    let (ok, text) = run(&["search", "helper_1"]);
    assert!(!ok && text.contains("lode enable"), "{text}");
    let (ok, text) = run(&["serve", "--on-demand"]);
    assert!(!ok && text.contains("lode enable"), "{text}");
    let (is_error, text) = search(3);
    assert!(is_error && text.contains("Use a text search"), "{text}");
    let mut hook = lode(&home)
        .args(["hook", "session-start"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(hook.stdin.take().unwrap(), "{}", json!({ "cwd": root })).unwrap();
    let out = hook.wait_with_output().unwrap();
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    std::thread::sleep(Duration::from_millis(500));
    assert!(client(&home).is_none(), "a daemon started while disabled");

    // The same relay starts the daemon again once enabled.
    let (ok, text) = run(&["enable"]);
    assert!(ok && text.contains("enabled lodestone"), "{text}");
    let (is_error, text) = search(4);
    assert!(!is_error && text.contains("pub fn helper_1"), "{text}");
    drop(send);
    drop(stdin);
    assert!(relay.wait().unwrap().success());
    assert!(run(&["stop"]).0);
    let (ok, text) = run(&["enable"]);
    assert!(ok && text.contains("not disabled"), "{text}");
}

/// A stand-in daemon at `home`'s endpoint, holding its lock.
struct FakeDaemon {
    lock: fs::File,
    listener: FakeListener,
}

impl FakeDaemon {
    fn bind(home: &Path) -> Self {
        let config = home_config(home);
        let lock = fs::File::create(config.lock_path()).unwrap();
        lock.lock().unwrap();
        #[cfg(unix)]
        let listener = FakeListener::bind(config.socket_path()).unwrap();
        #[cfg(not(unix))]
        let listener = {
            let lodestone::config::Endpoint::Tcp(port) = config.endpoint();
            FakeListener::bind(("127.0.0.1", port)).unwrap()
        };
        Self { lock, listener }
    }

    /// Answers every request `200 []` until one for `/v1/shutdown`, which it leaves unanswered.
    fn serve_until_shutdown(&self) -> FakeStream {
        loop {
            let (mut stream, _) = self.listener.accept().unwrap();
            let mut head = Vec::new();
            let mut byte = [0];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() == 1 {
                head.push(byte[0]);
            }
            if String::from_utf8_lossy(&head).starts_with("POST /v1/shutdown ") {
                return stream;
            }
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n[]");
        }
    }
}

/// `lode stop` gives up on a daemon that answers probes but never accepts the shutdown request,
/// rather than waiting on it indefinitely.
#[test]
fn stop_gives_up_on_a_daemon_that_stalls_on_shutdown() {
    let home = on_demand_home(0);
    let daemon = FakeDaemon::bind(&home);
    // Holds the daemon and the unanswered request open until joined.
    let fake = std::thread::spawn(move || (daemon.serve_until_shutdown(), daemon));
    let started = Instant::now();
    let out = lode(&home).arg("stop").output().unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("shutdown request"), "{err}");
    drop(fake.join().unwrap());
}

/// `lode stop` returns only once the daemon releases its endpoint's lock, not when it stops
/// answering (it may still be draining a long request).
#[test]
fn stop_waits_for_the_daemon_to_release_its_lock() {
    let home = on_demand_home(0);
    let daemon = FakeDaemon::bind(&home);
    let released = std::thread::spawn(move || {
        let mut req = daemon.serve_until_shutdown();
        req.write_all(b"HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .unwrap();
        drop(req);
        let FakeDaemon { lock, listener } = daemon;
        drop(listener);
        std::thread::sleep(Duration::from_secs(1));
        let at = Instant::now();
        drop(lock);
        at
    });
    let out = lode(&home).arg("stop").output().unwrap();
    let returned = Instant::now();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("stopped"));
    assert!(
        returned >= released.join().unwrap(),
        "stop returned before the lock was released"
    );
}

/// `lode upgrade --force` in an install the lodestone installer made (a sandboxed receipt and
/// prefix), with a daemon running from the same binary: the latest release's installer replaces
/// the binary, and the daemon is stopped.
#[test]
#[ignore = "downloads the latest release from GitHub; CI runs it on every platform"]
fn upgrade_installs_the_latest_release_over_a_running_daemon() {
    let home = on_demand_home(0);
    let sandbox = tempdir();
    let config_home = sandbox.join("config");
    let receipts = config_home.join("lodestone-cli");
    let prefix = sandbox.join("prefix");
    let exe = prefix.join("bin").join(Path::new(BIN).file_name().unwrap());
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::create_dir_all(&receipts).unwrap();
    fs::copy(BIN, &exe).unwrap();
    let (owner, name) = env!("CARGO_PKG_REPOSITORY")
        .strip_prefix("https://github.com/")
        .and_then(|r| r.split_once('/'))
        .unwrap();
    let receipt = json!({
        "install_prefix": prefix,
        "install_layout": "cargo-home",
        "binaries": ["lode"],
        "cdylibs": [],
        "cstaticlibs": [],
        "source": {
            "release_type": "github",
            "owner": owner,
            "name": name,
            "app_name": env!("CARGO_PKG_NAME"),
        },
        "version": env!("CARGO_PKG_VERSION"),
        "provider": { "source": "cargo-dist", "version": "0.34.0" },
        "binary_aliases": {},
        "modify_path": false,
    });
    fs::write(
        receipts.join("lodestone-cli-receipt.json"),
        receipt.to_string(),
    )
    .unwrap();

    // Killed on drop, should the download or an assertion fail.
    let mut daemon = Daemon {
        child: lode_at(&exe, &home)
            .args(["serve", "--on-demand"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
        base: String::new(),
    };
    wait_until("the daemon", Duration::from_secs(30), || {
        client(&home).is_some()
    });

    // Where the installer reads and writes its receipt, on every platform.
    let out = lode_at(&exe, &home)
        .args(["upgrade", "--force"])
        .env("HOME", sandbox.join("home"))
        .env("XDG_CONFIG_HOME", &config_home)
        .env("LOCALAPPDATA", sandbox.join("local"))
        .env("AXOUPDATER_CONFIG_PATH", &receipts)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    let version = stdout
        .lines()
        .find_map(|l| l.strip_prefix("installed lode "))
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or_else(|| panic!("no installed version in {stdout}"));
    assert!(stdout.contains("stopped the daemon"), "{stdout}");
    assert!(daemon.child.wait().unwrap().success());

    let installed = Command::new(&exe).arg("--version").output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&installed.stdout).trim(),
        format!("lode {version}")
    );
    assert_ne!(
        fs::read(&exe).unwrap(),
        fs::read(BIN).unwrap(),
        "not replaced"
    );
}

/// Calls one MCP tool through a `lode mcp` relay started in `dir`; returns (is_error, text).
fn relay_call(home: &Path, dir: &Path, tool: &str, arguments: Value) -> (bool, String) {
    relay_call_in(home, dir, None, tool, arguments)
}

/// [`relay_call`] from a relay Claude Code started for session `session`.
fn relay_call_in(
    home: &Path,
    dir: &Path,
    session: Option<&str>,
    tool: &str,
    arguments: Value,
) -> (bool, String) {
    let mut cmd = lode(home);
    if let Some(id) = session {
        cmd.env("CLAUDE_CODE_SESSION_ID", id);
    }
    cmd.arg("mcp");
    relay_call_with(cmd, dir, json!({ "name": tool, "arguments": arguments }))
}

/// Makes one `tools/call` with `params` through the relay `cmd` starts in `dir`; returns
/// (is_error, text).
fn relay_call_with(mut cmd: Command, dir: &Path, params: Value) -> (bool, String) {
    use std::io::{BufRead, BufReader, Write};

    let mut relay = cmd
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = relay.stdin.take().unwrap();
    let mut lines = BufReader::new(relay.stdout.take().unwrap()).lines();
    let mut send = |v: Value| writeln!(stdin, "{v}").unwrap();
    send(
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": { "name": "test", "version": "0" } } }),
    );
    rpc_response(&mut lines, 1);
    send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": params }));
    let out = rpc_response(&mut lines, 2);
    drop(stdin);
    relay.wait().unwrap();
    (
        out["result"]["isError"] == true,
        out["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
    )
}

fn git_repo(n: usize) -> PathBuf {
    let root = repo(n);
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "init"]);
    root
}

#[test]
fn sessions_search_their_own_worktree_never_another_checkouts() {
    let root = git_repo(3);
    // A linked worktree inside the checkout, as agents create them, with its own changes.
    git(
        &root,
        &["worktree", "add", "-q", ".worktrees/feat", "-b", "feat"],
    );
    let feat = root.join(".worktrees/feat").canonicalize().unwrap();
    fs::remove_file(feat.join("core/src/m0.rs")).unwrap();
    write(
        &feat,
        "core/src/only_feat.rs",
        "/// Only on the feature branch.\npub fn only_in_feat() {}\n",
    );
    // An unrelated checkout nobody registered.
    let stray = git_repo(2);
    let home = on_demand_home(3);
    let ok = lode(&home)
        .args(["--local", "register"])
        .arg(&root)
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok);

    // The session hook counts the worktree as served (and starts the daemon).
    let hook = |args: &str, input: Value| {
        let mut hook = lode(&home)
            .arg("hook")
            .args(args.split(' '))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            let mut stdin = hook.stdin.take().unwrap();
            writeln!(stdin, "{input}").unwrap();
        }
        let out = hook.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let core = feat.join("core");
    let started = hook("session-start", json!({ "cwd": core, "session_id": "s1" }));
    assert!(started.contains("additionalContext"), "{started}");
    // Antigravity's hook gets its own format, and a JSON object also when it adds nothing.
    let agy = |cwd: &Path| {
        let out = hook(
            "session-start --client antigravity",
            json!({ "cwd": cwd, "conversationId": "a1", "hookEventName": "SessionStart" }),
        );
        serde_json::from_str::<Value>(&out).unwrap()
    };
    let reminder = agy(&core)["injectSteps"][0]["systemMessage"]["systemMessage"].clone();
    assert!(
        reminder.as_str().unwrap().contains("semantic_code_search"),
        "{reminder}"
    );
    assert_eq!(agy(&stray), json!({}));
    // Every typed prompt in a served directory asks for a search; the reminder comes first, once,
    // in a session no other hook has reminded.
    let submit = |cwd: &Path, id: Option<&str>, text: &str| {
        hook(
            "prompt-submit",
            json!({ "cwd": cwd, "session_id": id, "prompt": text }),
        )
    };
    let prompt = |cwd: &Path, id: Option<&str>| submit(cwd, id, "hi");
    let asks = |out: &str| {
        out.contains("UserPromptSubmit") && out.contains("at least one lodestone search")
    };
    let reminds = |out: &str| out.contains("indexed by lodestone");
    let later = prompt(&core, Some("s1"));
    assert!(asks(&later) && !reminds(&later), "{later}");
    let first = prompt(&core, Some("s2"));
    assert!(asks(&first) && reminds(&first), "{first}");
    let again = prompt(&core, Some("s2"));
    assert!(asks(&again) && !reminds(&again), "{again}");
    let anonymous = prompt(&core, None);
    assert!(asks(&anonymous) && !reminds(&anonymous), "{anonymous}");
    assert_eq!(prompt(&stray, Some("s3")), "");
    // A prompt the harness wrote asks for nothing, but still brings a new session its reminder.
    let event = "<task-notification>done</task-notification>";
    assert_eq!(submit(&core, Some("s2"), event), "");
    let opening = submit(&core, Some("s4"), event);
    assert!(!asks(&opening) && reminds(&opening), "{opening}");
    // Each subagent is reminded, whatever its session has had.
    for _ in 0..2 {
        let sub = hook(
            "subagent-start",
            json!({ "cwd": core, "session_id": "s1", "agent_type": "Explore" }),
        );
        assert!(
            sub.contains("additionalContext") && sub.contains("SubagentStart"),
            "{sub}"
        );
    }
    // An older install's grep-nudge hook adds nothing now.
    let nudge = hook(
        "pre-tool-use",
        json!({ "cwd": core, "session_id": "s1", "tool_name": "Bash",
            "tool_input": { "command": "grep -rn 'fn a\\|fn b\\|fn c' ." } }),
    );
    assert_eq!(nudge, "");
    // A hook from a newer install is not an error, which a harness could take as a refusal.
    assert_eq!(hook("some-later-event", json!({ "cwd": core })), "");

    // A session in the worktree searches the worktree's own index, registered on first use.
    let search = |dir: &Path, query: &str| {
        relay_call(
            &home,
            dir,
            "semantic_code_search",
            json!({ "query": query }),
        )
    };
    wait_until("the worktree's index", Duration::from_secs(30), || {
        let (err, text) = search(&feat.join("core"), "only_in_feat");
        !err && text.contains("core/src/only_feat.rs")
    });
    let (_, text) = search(&feat.join("core"), "helper_0");
    assert!(!text.contains("core/src/m0.rs"), "{text}");
    let registry = fs::read_to_string(home.join("registry.json")).unwrap();
    assert!(registry.contains("\"auto\": true"), "{registry}");

    // The main checkout is unaffected by the worktree's changes.
    let (_, text) = search(&root, "helper_0");
    assert!(text.contains("core/src/m0.rs"), "{text}");
    let (_, text) = search(&root, "only_in_feat");
    assert!(!text.contains("only_feat.rs"), "{text}");

    // Claude Code in the desktop app starts the relay in the main checkout of a worktree session:
    // the relay searches the directory the session's hooks recorded.
    let (_, text) = relay_call_in(
        &home,
        &root,
        Some("s2"),
        "semantic_code_search",
        json!({ "query": "only_in_feat" }),
    );
    assert!(text.contains("core/src/only_feat.rs"), "{text}");
    // A session whose hooks recorded nothing keeps the relay's own directory.
    let (_, text) = relay_call_in(
        &home,
        &root,
        Some("unknown"),
        "semantic_code_search",
        json!({ "query": "only_in_feat" }),
    );
    assert!(!text.contains("only_feat.rs"), "{text}");

    // An unrelated checkout gets an error, not another checkout's results.
    let (err, text) = search(&stray, "helper_0");
    assert!(err && text.contains("lode register"), "{text}");
    let out = lode(&home)
        .args(["search", "helper_0"])
        .current_dir(&stray)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("lode register"),
        "{out:?}"
    );

    // A session in a folder holding indexed worktrees is told which, and must name one.
    let folder = root.parent().unwrap();
    let listed = format!("({})", root.canonicalize().unwrap().display());
    let note = hook(
        "session-start",
        json!({ "cwd": folder, "session_id": "s3" }),
    );
    let note: Value = serde_json::from_str(&note).unwrap();
    let note = note["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        note.contains("indexes these repositories") && note.contains(&listed),
        "{note}"
    );
    let (err, text) = relay_call_in(
        &home,
        folder,
        None,
        "semantic_code_search",
        json!({ "query": "helper_0" }),
    );
    assert!(
        err && text.contains(&listed) && text.contains("as `repo`"),
        "{text}"
    );

    // Once the worktree is removed, the next daemon drops it and its index.
    let id = lodestone::index::worktree_id(&feat);
    assert!(home.join("worktrees").join(&id).exists());
    git(&root, &["worktree", "remove", "--force", ".worktrees/feat"]);
    assert!(lode(&home).arg("stop").status().unwrap().success());
    let out = lode(&home)
        .args(["search", "helper_1", "--repo"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let registry = fs::read_to_string(home.join("registry.json")).unwrap();
    assert!(!registry.contains("feat"), "{registry}");
    assert!(!home.join("worktrees").join(&id).exists());
    assert!(lode(&home).arg("stop").status().unwrap().success());
}

/// The global git excludes file applies relative to the checkout being indexed, as in git: a rule
/// that hides nested checkouts from their parent does not hide a nested checkout's own files.
#[test]
fn global_excludes_apply_relative_to_the_indexed_checkout() {
    let root = git_repo(3);
    git(&root, &["worktree", "add", "-q", "trees/wt", "-b", "wt"]);
    let wt = root.join("trees/wt").canonicalize().unwrap();
    write(
        &wt,
        "core/src/only_wt.rs",
        "/// Only in this worktree.\npub fn only_in_wt() {}\n",
    );
    let home = on_demand_home(60);
    write(&home, "git-ignore", "**/trees/**\n");
    // Indexed from outside both checkouts, as the daemon does.
    let outside = tempdir();
    let ok = lode(&home)
        .args(["--local", "register"])
        .arg(&root)
        .current_dir(&outside)
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let search = |query: &str, repo: &Path| {
        relay_call(
            &home,
            &outside,
            "semantic_code_search",
            json!({ "query": query, "repo": repo.to_string_lossy() }),
        )
    };

    let (err, text) = search("only_in_wt", &root);
    assert!(!err && !text.contains("only_wt.rs"), "{text}");
    let (err, text) = search("only_in_wt", &wt);
    assert!(!err && text.contains("core/src/only_wt.rs"), "{text}");

    // A watched edit is filtered by the same rules.
    write(
        &wt,
        "core/src/later.rs",
        "/// Added after the first index.\npub fn added_later() {}\n",
    );
    wait_until("the edit", Duration::from_secs(30), || {
        search("added_later", &wt).1.contains("core/src/later.rs")
    });
    assert!(lode(&home).arg("stop").status().unwrap().success());
}

#[test]
fn a_search_naming_a_new_worktree_indexes_it() {
    let root = git_repo(3);
    git(
        &root,
        &["worktree", "add", "-q", ".worktrees/wt", "-b", "wt"],
    );
    let wt = root.join(".worktrees/wt").canonicalize().unwrap();
    write(
        &wt,
        "core/src/only_wt.rs",
        "/// Only in this worktree.\npub fn only_in_wt() {}\n",
    );
    let home = on_demand_home(3);
    let ok = lode(&home)
        .args(["--local", "register"])
        .arg(&root)
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok);

    // The session runs outside every repository, as Codex's often do, and names the worktree.
    let outside = tempdir();
    let search = || {
        relay_call(
            &home,
            &outside,
            "semantic_code_search",
            json!({ "query": "only_in_wt", "repo": wt.to_string_lossy() }),
        )
    };
    // The first search waits for the new worktree's first index instead of answering from an
    // empty one.
    let (err, first) = search();
    assert!(!err && first.contains("core/src/only_wt.rs"), "{first}");
    // Named after its repository, and reachable by that name.
    let registry = fs::read_to_string(home.join("registry.json")).unwrap();
    assert!(registry.contains("\"auto\": true"), "{registry}");
    assert!(registry.contains("\"name\": \"repo:wt\""), "{registry}");
    let (err, text) = relay_call(
        &home,
        &outside,
        "semantic_code_search",
        json!({ "query": "only_in_wt", "repo": "repo:wt" }),
    );
    assert!(!err && text.contains("core/src/only_wt.rs"), "{text}");

    // An older automatic registration named after the directory alone is renamed.
    assert!(lode(&home).arg("stop").status().unwrap().success());
    fs::write(
        home.join("registry.json"),
        registry.replace("\"repo:wt\"", "\"wt\""),
    )
    .unwrap();
    let out = lode(&home)
        .args(["search", "only_in_wt", "--repo"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let registry = fs::read_to_string(home.join("registry.json")).unwrap();
    assert!(registry.contains("\"name\": \"repo:wt\""), "{registry}");
    assert!(lode(&home).arg("stop").status().unwrap().success());
}

#[test]
fn mcp_dir_names_the_session_for_a_relay_started_elsewhere() {
    let root = git_repo(3);
    let home = on_demand_home(3);
    let ok = lode(&home)
        .args(["--local", "register"])
        .arg(&root)
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok);
    // Started outside every repository, as Antigravity starts a hand-configured server.
    let outside = tempdir();
    let (err, text) = relay_call(
        &home,
        &outside,
        "semantic_code_search",
        json!({ "query": "helper_0" }),
    );
    assert!(
        err && text.contains("not in a worktree lodestone indexes"),
        "{text}"
    );

    let search = || {
        let mut cmd = lode(&home);
        cmd.args(["mcp", "--dir"]).arg(&root);
        relay_call_with(
            cmd,
            &outside,
            json!({ "name": "semantic_code_search", "arguments": { "query": "helper_0" } }),
        )
    };
    wait_until("the checkout's index", Duration::from_secs(30), || {
        let (err, text) = search();
        !err && text.contains("core/src/m0.rs")
    });
    assert!(lode(&home).arg("stop").status().unwrap().success());
}

/// Makes one call, as a client on MCP `2026-07-28` with roots (stateless, no `initialize`),
/// answering the roots request with `roots`' URIs, through the relay `cmd` starts in `dir`;
/// returns (is_error, text).
fn roots_call(mut cmd: Command, dir: &Path, query: &str, roots: &[&Path]) -> (bool, String) {
    use std::io::{BufRead, BufReader, Write};

    let mut relay = cmd
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = relay.stdin.take().unwrap();
    let mut lines = BufReader::new(relay.stdout.take().unwrap()).lines();
    let roots: Vec<Value> = roots
        .iter()
        .map(|p| json!({ "uri": url::Url::from_file_path(p).unwrap().to_string() }))
        .collect();
    let params = json!({
        "_meta": {
            "io.modelcontextprotocol/clientCapabilities": { "roots": { "listChanged": true } },
            "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "0" },
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        },
        "name": "semantic_code_search",
        "arguments": { "query": query },
        "inputResponses": { "roots": { "roots": roots } },
    });
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params })
    )
    .unwrap();
    let out = rpc_response(&mut lines, 1)["result"].clone();
    drop(stdin);
    relay.wait().unwrap();
    (
        out["isError"] == true,
        out["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
    )
}

#[test]
fn a_call_searches_the_first_root_in_a_registered_worktree_else_mcp_dir() {
    let only = |repo: &Path, name: &str| {
        write(
            repo,
            &format!("core/src/{name}.rs"),
            &format!("/// Only here.\npub fn only_in_{name}() {{}}\n"),
        );
    };
    let dir = git_repo(2);
    only(&dir, "dir");
    let usable = git_repo(2);
    only(&usable, "usable");
    // A registered repository whose `.git` the client names, as headless Antigravity names a
    // worktree's main clone's.
    let other = git_repo(2);
    only(&other, "other");
    let home = on_demand_home(3);
    for r in [&dir, &usable, &other] {
        let ok = lode(&home)
            .args(["--local", "register"])
            .arg(r)
            .stdout(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }
    let outside = tempdir();
    let unregistered = tempdir();
    let (unregistered, git_dir) = (unregistered.as_path(), other.join(".git"));
    let git_dir = git_dir.as_path();
    let finds = |name: &str, roots: &[&Path]| {
        let mut cmd = lode(&home);
        cmd.args(["mcp", "--dir"]).arg(&dir);
        let (err, text) = roots_call(cmd, &outside, &format!("only_in_{name}"), roots);
        !err && text.contains(&format!("core/src/{name}.rs"))
    };
    // Past roots in no registered worktree, to the first in one (not the last).
    wait_until("the usable root", Duration::from_secs(30), || {
        finds("usable", &[unregistered, git_dir, &usable, &dir])
    });
    // With none in one, or none at all, `--dir`.
    for roots in [&[unregistered, git_dir][..], &[]] {
        wait_until("the --dir checkout", Duration::from_secs(30), || {
            finds("dir", roots)
        });
    }

    // A registered root whose index fails to open fails the call, never searching `--dir`.
    assert!(lode(&home).arg("stop").status().unwrap().success());
    let index = home
        .join("worktrees")
        .join(worktree_id(&usable.canonicalize().unwrap()));
    fs::remove_dir_all(&index).unwrap();
    fs::write(&index, "not an index").unwrap();
    let mut cmd = lode(&home);
    cmd.args(["mcp", "--dir"]).arg(&dir);
    let (err, text) = roots_call(cmd, &outside, "only_in_dir", &[&usable]);
    assert!(err && !text.contains("core/src/dir.rs"), "{text}");
    assert!(lode(&home).arg("stop").status().unwrap().success());
}

#[test]
fn register_and_index_default_to_the_current_checkout() {
    let root = git_repo(3).canonicalize().unwrap();
    let home = on_demand_home(3);
    let run = |dir: &Path, args: &[&str]| {
        let out = lode(&home).args(args).current_dir(dir).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), text)
    };
    let roots = || -> Vec<String> {
        let reg: Value =
            serde_json::from_str(&fs::read_to_string(home.join("registry.json")).unwrap()).unwrap();
        reg["repos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["root"].as_str().unwrap().to_string())
            .collect()
    };
    let core = root.join("core");
    let root_str = root.to_string_lossy().into_owned();

    // Not registered yet: `index` refuses rather than registering the subdirectory.
    let (ok, text) = run(&core, &["--local", "index"]);
    assert!(!ok && text.contains("lode register"), "{text}");
    assert!(!home.join("registry.json").exists());

    // `register` from a subdirectory takes the checkout.
    let (ok, text) = run(&core, &["--local", "register"]);
    assert!(ok, "{text}");
    assert_eq!(roots(), slice::from_ref(&root_str));

    // `index` from a subdirectory, or naming one, re-indexes the checkout; nothing new registered.
    let (ok, text) = run(&core.join("src"), &["--local", "index"]);
    assert!(ok && text.starts_with(&root_str), "{text}");
    let (ok, text) = run(&root, &["--local", "index", "core"]);
    assert!(ok && text.starts_with(&root_str), "{text}");
    assert_eq!(roots(), slice::from_ref(&root_str));

    // The same through the daemon.
    let (ok, text) = run(&core, &["index"]);
    assert!(ok && text.starts_with(&root_str), "{text}");
    assert_eq!(roots(), [root_str]);
    assert!(lode(&home).arg("stop").status().unwrap().success());
}

/// `unregister` (`rm`) takes the current worktree, a relative path or a name, in-process or
/// through a running daemon, and deletes the index.
#[test]
fn unregister_defaults_to_the_current_worktree_and_uses_a_running_daemon() {
    let (a, b) = (
        git_repo(2).canonicalize().unwrap(),
        git_repo(2).canonicalize().unwrap(),
    );
    let home = on_demand_home(3);
    let run = |dir: &Path, args: &[&str]| {
        let out = lode(&home).args(args).current_dir(dir).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), text)
    };
    let registered = |root: &Path| {
        fs::read_to_string(home.join("registry.json"))
            .unwrap()
            .contains(&*serde_json::to_string(root).unwrap())
    };
    let index_dir = |root: &Path| home.join("worktrees").join(worktree_id(root));

    for root in [&a, &b] {
        assert!(run(root, &["--local", "register"]).0);
        assert!(index_dir(root).exists());
    }
    let (ok, text) = run(&a.join("core"), &["--local", "rm"]);
    assert!(ok && text.contains(&*a.to_string_lossy()), "{text}");
    assert!(!registered(&a) && !index_dir(&a).exists());
    let (ok, text) = run(&a, &["--local", "rm"]);
    assert!(!ok && text.contains("not a registered worktree"), "{text}");

    // Through the daemon `register` starts: by relative path, then by name.
    assert!(run(&a, &["register"]).0);
    assert!(client(&home).is_some());
    let (ok, text) = run(&a.join("core"), &["unregister", ".."]);
    assert!(ok, "{text}");
    assert!(!registered(&a) && !index_dir(&a).exists());
    let name = client(&home)
        .unwrap()
        .repos()
        .unwrap()
        .into_iter()
        .find(|r| Path::new(&r.root) == b)
        .unwrap()
        .name;
    let (ok, text) = run(&home, &["unregister", &name]);
    assert!(ok, "{text}");
    assert!(!registered(&b) && !index_dir(&b).exists());
    assert!(client(&home).unwrap().repos().unwrap().is_empty());
    assert!(lode(&home).arg("stop").status().unwrap().success());
}

/// Retrying an interrupted `lode rm <name>` inside another worktree with a directory of that name
/// removes the named worktree only.
#[test]
fn an_interrupted_removal_is_retried_by_name() {
    let (a, b) = (
        git_repo(2).canonicalize().unwrap(),
        git_repo(2).canonicalize().unwrap(),
    );
    let home = on_demand_home(3);
    let lode_in = |dir: &Path, args: &[&str]| lode(&home).args(args).current_dir(dir).output();
    for root in [&a, &b] {
        assert!(
            lode_in(root, &["--local", "register"])
                .unwrap()
                .status
                .success()
        );
    }
    let path = home.join("registry.json");
    let mut reg: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let entry = reg["repos"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| Path::new(r["root"].as_str().unwrap()) == b)
        .unwrap();
    entry["removing"] = true.into();
    let name = entry["name"].as_str().unwrap().to_string();
    fs::write(&path, serde_json::to_vec(&reg).unwrap()).unwrap();
    fs::create_dir(a.join(&name)).unwrap();

    let out = lode_in(&a, &["--local", "rm", &name]).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let index_dir = |root: &Path| home.join("worktrees").join(worktree_id(root));
    assert!(index_dir(&a).exists() && !index_dir(&b).exists());
    let raw = fs::read_to_string(&path).unwrap();
    let has = |root: &Path| raw.contains(&*serde_json::to_string(root).unwrap());
    assert!(has(&a) && !has(&b), "{raw}");
}

/// From a deleted directory, `lode rm` still takes an absolute path or a name.
#[cfg(unix)]
#[test]
fn unregister_works_from_a_deleted_directory() {
    let (a, b) = (
        git_repo(2).canonicalize().unwrap(),
        git_repo(2).canonicalize().unwrap(),
    );
    let home = on_demand_home(3);
    for root in [&a, &b] {
        let out = lode(&home)
            .args(["--local", "register"])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    let reg: serde_json::Value =
        serde_json::from_slice(&fs::read(home.join("registry.json")).unwrap()).unwrap();
    let b_name = reg["repos"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| Path::new(r["root"].as_str().unwrap()) == b)
        .unwrap()["name"]
        .as_str()
        .unwrap()
        .to_string();
    let gone = tempdir().join("gone");
    // `lode --local rm <target>`, run in `gone` once it is deleted.
    let rm_from_gone = |target: &str| {
        fs::create_dir_all(&gone).unwrap();
        let lode = lode(&home);
        let mut sh = Command::new("sh");
        for (k, v) in lode.get_envs() {
            match v {
                Some(v) => sh.env(k, v),
                None => sh.env_remove(k),
            };
        }
        sh.args([
            "-c",
            "cd \"$1\" && rmdir \"$1\" && exec \"$0\" --local rm \"$2\"",
        ])
        .arg(lode.get_program())
        .arg(&gone)
        .arg(target)
        .output()
        .unwrap()
    };
    let index_dir = |root: &Path| home.join("worktrees").join(worktree_id(root));
    for (target, root) in [(&*a.to_string_lossy(), &a), (&*b_name, &b)] {
        let out = rm_from_gone(target);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!index_dir(root).exists());
    }
}

/// A removal the daemon undoes (its index could not be deleted) leaves the worktree watched.
#[cfg(unix)]
#[test]
fn a_failed_removal_keeps_the_worktree_watched() {
    use std::os::unix::fs::PermissionsExt;
    let root = repo(2).canonicalize().unwrap();
    let home = on_demand_home(60);
    let mut child = lode(&home)
        .arg("serve")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the daemon", Duration::from_secs(30), || {
        client(&home).is_some()
    });
    let c = client(&home).unwrap();
    let repo = Some(root.to_string_lossy().into_owned());
    c.register(&RegisterRequest {
        path: root.to_string_lossy().into_owned(),
    })
    .unwrap();
    let indexed = || {
        let s = c.status(repo.as_deref()).unwrap();
        s.files_indexed > 0 && !s.indexing.running
    };
    wait_until("the first index", Duration::from_secs(30), indexed);

    // Moved aside, but not deleted (see `a_failed_deletion_keeps_the_registration`).
    let dir = home.join("worktrees").join(worktree_id(&root));
    let chmod = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
    chmod(&dir, 0o555);
    let removed = c.unregister(&UnregisterRequest {
        repo: Some(root.to_string_lossy().into_owned()),
        cwd: None,
    });
    chmod(&dir.with_extension("deleting"), 0o755);
    assert!(removed.is_err(), "{removed:?}");

    // Picked up by the watcher: `status`, unlike a search, never watches a worktree itself.
    let files = c.status(repo.as_deref()).unwrap().files_indexed;
    write(
        &root,
        "core/src/added.rs",
        "/// Added later.\npub fn added_after_rollback() {}\n",
    );
    wait_until("the new file", Duration::from_secs(30), || {
        c.status(repo.as_deref()).unwrap().files_indexed > files
    });
    assert!(
        c.status(repo.as_deref())
            .unwrap()
            .watcher
            .starts_with("watching")
    );
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn status_outside_a_repository_summarises_every_registered_one() {
    let home = on_demand_home(60);
    let elsewhere = tempdir();
    let run = |args: &[&str]| {
        let out = lode(&home)
            .args(args)
            .current_dir(&elsewhere)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let overview = |args: &[&str]| -> StatusOverview {
        serde_json::from_str(&run(&[args, &["status", "--json"]].concat())).unwrap()
    };

    assert!(run(&["--local", "status"]).contains("no repositories registered"));

    // A lone repository is shown in detail, as when it is named.
    run(&["--local", "register", &repo(3).to_string_lossy()]);
    let text = run(&["--local", "status"]);
    assert!(text.starts_with("repository\n  name "), "{text}");
    let st: StatusReport = serde_json::from_str(&run(&["--local", "status", "--json"])).unwrap();
    assert_eq!(st.name, "repo");

    run(&["--local", "register", &repo(2).to_string_lossy()]);
    let all = overview(&["--local"]);
    let names: Vec<&str> = all.repos.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["repo", "repo-2"]);
    assert_eq!(all.totals.repos, 2);
    assert_eq!(
        all.totals.files_indexed,
        all.repos.iter().map(|r| r.files_indexed).sum::<usize>()
    );
    assert_eq!(
        all.totals.items,
        all.repos.iter().map(|r| r.items).sum::<usize>()
    );
    let text = run(&["--local", "status"]);
    for row in ["repository", "repo ", "repo-2 ", "total "] {
        assert!(
            text.lines().any(|l| l.trim_start().starts_with(row)),
            "{text}"
        );
    }

    // A name still shows that repository in detail.
    let text = run(&["--local", "status", "--repo", "repo-2"]);
    assert!(text.contains("\n  name          repo-2\n"), "{text}");

    // The same through the daemon.
    let mut daemon = lode(&home)
        .args(["serve", "--on-demand"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the daemon", Duration::from_secs(30), || {
        client(&home).is_some()
    });
    assert_eq!(overview(&[]).totals, all.totals);
    assert!(run(&["stop"]).contains("stopped"));
    assert!(daemon.wait().unwrap().success());
}

/// Reads JSON-RPC responses from the relay until the one with `id`.
fn rpc_response(lines: &mut impl Iterator<Item = std::io::Result<String>>, id: u64) -> Value {
    for line in lines {
        let v: Value = serde_json::from_str(&line.unwrap()).unwrap();
        if v["id"] == id {
            return v;
        }
    }
    panic!("relay closed before answering {id}");
}

#[test]
fn mcp_relay_starts_the_daemon_and_searches_the_session_worktree() {
    use std::io::{BufRead, BufReader, Write};

    let root = repo(5);
    // A second repository, so a call without `repo` is ambiguous unless the session decides.
    let other = repo(2);
    let home = on_demand_home(3);
    for r in [&other, &root] {
        let ok = lode(&home)
            .args(["--local", "register"])
            .arg(r)
            .stdout(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }
    assert!(client(&home).is_none());

    let mut relay = lode(&home)
        .arg("mcp")
        .current_dir(root.join("core"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = relay.stdin.take().unwrap();
    let mut lines = BufReader::new(relay.stdout.take().unwrap()).lines();
    let mut send = |v: Value| writeln!(stdin, "{v}").unwrap();
    send(
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": { "name": "test", "version": "0" } } }),
    );
    assert_eq!(
        rpc_response(&mut lines, 1)["result"]["serverInfo"]["name"],
        "lodestone"
    );
    send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }));
    let tools = rpc_response(&mut lines, 2);
    let tools = tools["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 3);
    for t in tools {
        assert_eq!(t["annotations"]["readOnlyHint"], true, "{t}");
    }

    // No `repo`: the relay's session lease supplies the worktree it runs in.
    send(
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
        "name": "semantic_code_search", "arguments": { "query": "helper_3" } } }),
    );
    let out = rpc_response(&mut lines, 3);
    let text = out["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(out["result"]["isError"], false, "{text}");
    assert!(text.contains("pub fn helper_3"), "{text}");
    assert!(text.contains("core/src/m3.rs"), "{text}");
    assert!(client(&home).is_some(), "the relay started a daemon");

    // Closing stdin ends the session; the daemon then exits after its idle timeout.
    drop(stdin);
    assert!(relay.wait().unwrap().success());
    wait_until("the idle daemon to exit", Duration::from_secs(30), || {
        client(&home).is_none()
    });
}

#[test]
fn a_relay_outside_the_workspace_searches_the_clients_root() {
    use std::io::{BufRead, BufReader, Write};

    // `helper_3` is in `root` only.
    let root = repo(5);
    let other = repo(2);
    let home = on_demand_home(3);
    for r in [&other, &root] {
        let ok = lode(&home)
            .args(["--local", "register"])
            .arg(r)
            .stdout(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }
    // As Antigravity runs it: in its plugin directory, over stateless MCP, with roots; started
    // from a Claude Code terminal, it inherits a session id no hook recorded.
    let outside = tempdir();
    let mut relay = lode(&home)
        .arg("mcp")
        .env("CLAUDE_CODE_SESSION_ID", "inherited")
        .current_dir(&outside)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = relay.stdin.take().unwrap();
    let mut lines = BufReader::new(relay.stdout.take().unwrap()).lines();
    let meta = json!({
        "io.modelcontextprotocol/clientCapabilities": { "roots": { "listChanged": true } },
        "io.modelcontextprotocol/clientInfo": { "name": "antigravity-client", "version": "v1.0.0" },
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
    });
    // Calls again with `roots`, the URIs of the client's roots; with `repo`, if given.
    let mut send = |id: u64, roots: Option<&[String]>, repo: Option<Value>| {
        let mut params = json!({
            "_meta": meta, "name": "semantic_code_search", "arguments": { "query": "helper_3" },
        });
        if let Some(repo) = repo {
            params["arguments"]["repo"] = repo;
        }
        if let Some(roots) = roots {
            let roots: Vec<Value> = roots.iter().map(|uri| json!({ "uri": uri })).collect();
            params["inputResponses"] = json!({ "roots": { "roots": roots } });
        }
        writeln!(
            stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params })
        )
        .unwrap();
    };
    // The call asks for the client's roots, and searches the first when it calls again with them.
    send(1, None, None);
    let ask = rpc_response(&mut lines, 1)["result"].clone();
    assert_eq!(ask["resultType"], "input_required", "{ask}");
    assert_eq!(
        ask["inputRequests"]["roots"]["method"], "roots/list",
        "{ask}"
    );
    let uri = |p: &Path| url::Url::from_file_path(p).unwrap();
    let mut on_localhost = uri(&root.join("core"));
    on_localhost.set_host(Some("localhost")).unwrap();
    send(2, Some(&[on_localhost.to_string()]), None);
    let out = rpc_response(&mut lines, 2)["result"].clone();
    let text = out["content"][0]["text"].as_str().unwrap();
    assert_eq!(out["isError"], false, "{text}");
    assert!(text.contains("core/src/m3.rs"), "{text}");
    // A client naming no roots searches the session's directory, here in no worktree.
    for (id, repo) in [(3, None), (4, Some(Value::Null))] {
        send(id, Some(&[]), repo);
        let out = rpc_response(&mut lines, id)["result"].clone();
        assert_eq!(out["isError"], true, "{out}");
        let text = out["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("not in a worktree lodestone indexes"),
            "{text}"
        );
    }
    // Interleaved calls in two roots each search their own.
    let uri = |p: &Path| uri(p).to_string();
    let calls: Vec<u64> = (5..25).collect();
    for &id in &calls {
        let dir = if id % 2 == 0 { &root } else { &other };
        send(id, Some(&[uri(dir)]), None);
    }
    let mut answers = std::collections::HashMap::new();
    while answers.len() < calls.len() {
        let v: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        if let Some(id) = v["id"].as_u64() {
            answers.insert(id, v["result"].clone());
        }
    }
    for id in calls {
        let out = &answers[&id];
        let text = out["content"][0]["text"].as_str().unwrap();
        assert_eq!(out["isError"], false, "{id}: {text}");
        assert_eq!(text.contains("core/src/m3.rs"), id % 2 == 0, "{id}: {text}");
    }
    drop(stdin);
    assert!(relay.wait().unwrap().success());
}

/// The first search tool's description as a `lode mcp` relay lists it, run with `config`.
fn relay_description(home: &Path, config: &Path) -> Value {
    use std::io::{BufRead, BufReader, Write};

    let mut relay = lode(home)
        .arg("--config")
        .arg(config)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = relay.stdin.take().unwrap();
    let mut lines = BufReader::new(relay.stdout.take().unwrap()).lines();
    let mut send = |v: Value| writeln!(stdin, "{v}").unwrap();
    send(
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": { "name": "test", "version": "0" } } }),
    );
    let init = rpc_response(&mut lines, 1);
    assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], true);
    send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }));
    let tools = rpc_response(&mut lines, 2);
    drop(stdin);
    relay.wait().unwrap();
    tools["result"]["tools"][0]["description"].clone()
}

/// The relay promises local processing only as the daemon serving it says: a daemon started
/// with remote embeddings keeps them though the relay's own config has changed to local ones.
#[test]
fn the_relay_takes_locality_from_the_running_daemon() {
    let home = on_demand_home(30);
    let local = fs::read_to_string(home.join("config.toml")).unwrap();
    write(&home, "local.toml", &local);
    let remote = format!(
        "{local}backend = \"remote\"\n[remote]\nurl = \"https://embed.example.com/v1/embeddings\"\napi_key_env = \"NONE\"\n"
    );
    for (daemon_config, expected) in [
        (remote, SEMANTIC_DESCRIPTION.to_string()),
        (local, format!("{SEMANTIC_DESCRIPTION} {LOCAL_NOTE}")),
    ] {
        write(&home, "config.toml", &daemon_config);
        let mut daemon = lode(&home)
            .args(["serve", "--on-demand"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_until("the daemon to start", Duration::from_secs(30), || {
            client(&home).is_some()
        });
        assert_eq!(relay_description(&home, &home.join("local.toml")), expected);
        client(&home).unwrap().stop().unwrap();
        daemon.wait().unwrap();
    }
}

/// A relay that listed its tools as local never has a call served by a daemon that is not: the
/// replacement daemon refuses it, and the relay lists the tools again without the promise.
#[test]
fn a_replaced_daemon_with_remote_embeddings_refuses_local_only_calls() {
    use std::io::{BufRead, BufReader, Write};

    let home = on_demand_home(30);
    let local = fs::read_to_string(home.join("config.toml")).unwrap();
    let serve = |config: &str| {
        write(&home, "config.toml", config);
        let daemon = lode(&home)
            .args(["serve", "--on-demand"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_until("the daemon to start", Duration::from_secs(30), || {
            client(&home).is_some()
        });
        daemon
    };
    let mut daemon = serve(&local);
    let mut relay = lode(&home)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = relay.stdin.take().unwrap();
    let mut lines = BufReader::new(relay.stdout.take().unwrap()).lines();
    let mut send = |v: Value| writeln!(stdin, "{v}").unwrap();
    send(
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": { "name": "test", "version": "0" } } }),
    );
    rpc_response(&mut lines, 1);
    send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }));
    let description = |tools: Value| tools["result"]["tools"][0]["description"].clone();
    assert_eq!(
        description(rpc_response(&mut lines, 2)),
        format!("{SEMANTIC_DESCRIPTION} {LOCAL_NOTE}")
    );

    client(&home).unwrap().stop().unwrap();
    daemon.wait().unwrap();
    let mut daemon = serve(&format!(
        "{local}backend = \"remote\"\n[remote]\nurl = \"https://embed.example.com/v1/embeddings\"\napi_key_env = \"NONE\"\n"
    ));
    send(
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
        "name": "semantic_code_search", "arguments": { "query": "anything", "repo": "x" } } }),
    );
    let out = rpc_response(&mut lines, 3);
    assert_eq!(out["result"]["isError"], true, "{out}");
    let text = out["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with(NOT_LOCAL), "{text}");
    send(json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": {} }));
    assert_eq!(
        description(rpc_response(&mut lines, 4)),
        SEMANTIC_DESCRIPTION
    );
    // Nor does it lease (and so index) a worktree for a session promised local processing.
    let root = repo(1);
    let c = client(&home).unwrap();
    let lease = |local_only| {
        let req = SessionRequest {
            id: "s".into(),
            cwd: root.to_string_lossy().into_owned(),
            ttl_secs: 60,
        };
        if local_only {
            c.session_local(&req).unwrap()
        } else {
            c.session(&req).unwrap()
        }
    };
    let refused = lease(true);
    assert_eq!((refused.repo, refused.local), (None, Some(false)));
    c.register(&RegisterRequest {
        path: root.to_string_lossy().into_owned(),
    })
    .unwrap();
    assert!(lease(true).repo.is_none());
    assert!(lease(false).repo.is_some());

    drop(stdin);
    relay.wait().unwrap();
    client(&home).unwrap().stop().unwrap();
    daemon.wait().unwrap();
}

/// A call started while the tools were listed as local stays local-only across the roots round
/// trip, though the tools are listed again without the promise in between.
#[test]
fn a_roots_round_trip_keeps_the_calls_locality() {
    use std::io::{BufRead, BufReader, Write};

    let home = on_demand_home(30);
    let local = fs::read_to_string(home.join("config.toml")).unwrap();
    let serve = |config: &str| {
        write(&home, "config.toml", config);
        let daemon = lode(&home)
            .args(["serve", "--on-demand"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_until("the daemon to start", Duration::from_secs(30), || {
            client(&home).is_some()
        });
        daemon
    };
    let mut daemon = serve(&local);
    let mut relay = lode(&home)
        .arg("mcp")
        .current_dir(tempdir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = relay.stdin.take().unwrap();
    let mut lines = BufReader::new(relay.stdout.take().unwrap()).lines();
    // Stateless, as a client on MCP `2026-07-28` with roots.
    let meta = json!({
        "io.modelcontextprotocol/clientCapabilities": { "roots": { "listChanged": true } },
        "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "0" },
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
    });
    let mut send = |id: u64, method: &str, params: Value| {
        let mut params = params;
        params["_meta"] = meta.clone();
        writeln!(
            stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
        )
        .unwrap();
    };
    let description = |tools: Value| tools["result"]["tools"][0]["description"].clone();
    send(1, "tools/list", json!({}));
    assert_eq!(
        description(rpc_response(&mut lines, 1)),
        format!("{SEMANTIC_DESCRIPTION} {LOCAL_NOTE}")
    );
    let call = json!({ "name": "semantic_code_search", "arguments": { "query": "anything" } });
    send(2, "tools/call", call.clone());
    let ask = rpc_response(&mut lines, 2)["result"].clone();
    assert_eq!(ask["resultType"], "input_required", "{ask}");

    // Replaced by a daemon with remote embeddings, which a call under the promise learns of; the
    // tools are then listed without it.
    client(&home).unwrap().stop().unwrap();
    daemon.wait().unwrap();
    let mut daemon = serve(&format!(
        "{local}backend = \"remote\"\n[remote]\nurl = \"https://embed.example.com/v1/embeddings\"\napi_key_env = \"NONE\"\n"
    ));
    send(
        3,
        "tools/call",
        json!({ "name": "semantic_code_search", "arguments": { "query": "x", "repo": "x" },
            "inputResponses": { "roots": { "roots": [] } } }),
    );
    let text = rpc_response(&mut lines, 3)["result"]["content"][0]["text"].clone();
    assert!(text.as_str().unwrap().starts_with(NOT_LOCAL), "{text}");
    send(4, "tools/list", json!({}));
    assert_eq!(
        description(rpc_response(&mut lines, 4)),
        SEMANTIC_DESCRIPTION
    );

    // The first call, completed with its roots, is still refused rather than run remotely.
    let mut retry = call;
    retry["inputResponses"] = json!({ "roots": { "roots": [] } });
    retry["requestState"] = ask["requestState"].clone();
    send(5, "tools/call", retry);
    let out = rpc_response(&mut lines, 5)["result"].clone();
    let text = out["content"][0]["text"].as_str().unwrap();
    assert_eq!(out["isError"], true, "{out}");
    assert!(text.starts_with(NOT_LOCAL), "{text}");

    drop(stdin);
    relay.wait().unwrap();
    client(&home).unwrap().stop().unwrap();
    daemon.wait().unwrap();
}

/// A daemon too old to serve the local-only routes (here a stub with v0.1.1's session and tool
/// routes) neither runs a local-only call nor takes a local-only lease, whether it answers 404 or,
/// where a route with a path parameter matches, 405.
#[test]
fn a_daemon_without_local_only_routes_refuses_them() {
    use axum::routing::{delete, get, post};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let ran = Arc::new(AtomicBool::new(false));
    let leased = ran.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let app = axum::Router::new()
                .route("/v1/repos", get(|| async { "[]" }))
                .route(
                    "/v1/sessions",
                    post(move || {
                        leased.store(true, Ordering::SeqCst);
                        async { "{\"repo\":null}" }
                    }),
                )
                .route("/v1/sessions/{id}", delete(|| async { "" }))
                .route("/v1/tool", post(|| async { "ran" }))
                // Matches `/v1/local/tool` for another method: 405.
                .route("/v1/local/{route}", delete(|| async { "" }));
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    let c = (0..50)
        .find_map(|_| {
            std::thread::sleep(Duration::from_millis(50));
            Client::connect(&lodestone::config::Endpoint::Tcp(port))
        })
        .unwrap();
    let lease = c
        .session_local(&SessionRequest {
            id: "s".into(),
            cwd: "/".into(),
            ttl_secs: 60,
        })
        .unwrap();
    assert_eq!((lease.repo, lease.local), (None, Some(false)));
    assert!(!ran.load(Ordering::SeqCst), "no lease taken");
    let out = c.tool_local(&ToolRequest::default()).unwrap();
    assert!(out.unwrap_err().starts_with(NOT_LOCAL));
    assert_eq!(c.tool(&ToolRequest::default()).unwrap(), Ok("ran".into()));
}

/// A git directory created outside the tree after watching began (`git init --separate-git-dir`,
/// here then pointed to relatively) is watched too: a commit there rescans.
#[test]
fn a_new_external_git_dir_is_watched() {
    let root = repo(2);
    let home = tempdir();
    let d = Daemon::start(&home, 0);
    d.post("/v1/register", json!({ "path": root.to_string_lossy() }));
    d.wait_fresh(Duration::from_secs(30));
    let git_dir = root.parent().unwrap().join("gd");
    git(
        &root,
        &[
            "init",
            "-q",
            "--separate-git-dir",
            &git_dir.to_string_lossy(),
        ],
    );
    // A relative pointer: `<root>/../gd` is outside the tree, though it starts with its path.
    std::thread::sleep(Duration::from_secs(1));
    write(&root, ".git", "gitdir: ../gd\n");
    std::thread::sleep(Duration::from_secs(2));
    d.wait_fresh(Duration::from_secs(30));
    // Index runs are stamped in whole seconds.
    std::thread::sleep(Duration::from_millis(1100));
    let before = d.status().last_update;
    git(&root, &["commit", "-q", "--allow-empty", "-m", "x"]);
    wait_until("a rescan after the commit", Duration::from_secs(20), || {
        d.status().last_update > before
    });
}

/// A tool call with `"repo": null` searches the session's worktree, as one without `repo` does:
/// none, for a session outside every registered one.
#[test]
fn a_null_repo_is_the_sessions() {
    let root = repo(2);
    let home = tempdir();
    let d = Daemon::start(&home, 0);
    d.post("/v1/register", json!({ "path": root.to_string_lossy() }));
    d.wait_fresh(Duration::from_secs(30));
    let outside = tempdir();
    d.post(
        "/v1/sessions",
        json!({ "id": "s", "cwd": outside.to_string_lossy(), "ttl_secs": 60 }),
    );
    for repo in [json!({}), json!({ "repo": null })] {
        let mut arguments = json!({ "query": "helper_1" });
        arguments
            .as_object_mut()
            .unwrap()
            .extend(repo.as_object().unwrap().clone());
        let status = ureq::post(format!("{}/v1/tool", d.base))
            .config()
            .http_status_as_error(false)
            .build()
            .send_json(json!({
                "name": "semantic_code_search", "arguments": arguments, "session": "s",
            }))
            .unwrap()
            .status();
        assert_eq!(status, 400, "{repo}");
    }
}

/// The local-only lease route leaves the session namespace alone: a session named `local` is
/// released like any other.
#[test]
fn a_session_named_local_is_released() {
    let home = tempdir();
    let d = Daemon::start(&home, 0);
    let release = |id: &str| {
        ureq::delete(format!("{}/v1/sessions/{id}", d.base))
            .call()
            .unwrap()
            .status()
    };
    assert_eq!(release("local"), 204);
    assert_eq!(release("other"), 204);
}

/// While indexing fails (the embedding service down), the watcher keeps the change pending and
/// searches say so; once the service is back, the next change indexes it too.
#[test]
fn a_failed_watcher_pass_stays_pending_until_one_succeeds() {
    let root = repo(2);
    let home = tempdir();
    let flag = home.join("down");
    let d = Daemon::start_with_env(&home, 0, &[("LODESTONE_TEST_EMBED_FAIL_FLAG", &flag)]);
    d.post("/v1/register", json!({ "path": root.to_string_lossy() }));
    d.wait_fresh(Duration::from_secs(30));
    fs::write(&flag, "").unwrap();
    write(
        &root,
        "core/src/m0.rs",
        "/// Renamed helper.\npub fn renamed_0(x: u64) -> u64 { x }\n",
    );
    wait_until("the failed pass", Duration::from_secs(30), || {
        d.status()
            .stale_reasons
            .iter()
            .any(|r| r.contains("failed"))
    });
    let resp = d.search("helper_0");
    assert!(resp.stale, "{resp:?}");
    fs::remove_file(&flag).unwrap();
    // An unrelated change: its pass retries the failed one's.
    write(&root, "core/src/m1.rs", "pub fn unrelated_1() {}\n");
    wait_until("the renamed function", Duration::from_secs(30), || {
        let resp = d.search("renamed_0");
        !resp.stale && resp.results.first().is_some_and(|r| r.name == "renamed_0")
    });
    assert!(
        d.search("helper_0")
            .results
            .iter()
            .all(|r| r.name != "helper_0")
    );
}

/// An external git directory named (absolutely) before it exists is watched once it does.
#[test]
fn an_external_git_dir_created_after_its_pointer_is_watched() {
    let root = repo(2);
    let home = tempdir();
    let d = Daemon::start(&home, 0);
    d.post("/v1/register", json!({ "path": root.to_string_lossy() }));
    d.wait_fresh(Duration::from_secs(30));
    // Canonical, so it resolves to the very path written (macOS temp paths are symlinked). Not on
    // Windows, where a canonical path is a `\\?\` one, which git does not take.
    let base = tempdir();
    #[cfg(not(windows))]
    let base = base.canonicalize().unwrap();
    let git_dir = base.join("later.git");
    write(&root, ".git", &format!("gitdir: {}\n", git_dir.display()));
    std::thread::sleep(Duration::from_secs(2));
    git(
        root.parent().unwrap(),
        &["init", "-q", "--bare", &git_dir.to_string_lossy()],
    );
    // Any change in the tree lets the watcher find it.
    write(&root, "core/src/m1.rs", "pub fn unrelated_1() {}\n");
    std::thread::sleep(Duration::from_secs(2));
    d.wait_fresh(Duration::from_secs(30));
    std::thread::sleep(Duration::from_millis(1100));
    let before = d.status().last_update;
    fs::write(git_dir.join("HEAD"), "ref: refs/heads/other\n").unwrap();
    wait_until("a rescan after HEAD moved", Duration::from_secs(20), || {
        d.status().last_update > before
    });
}
