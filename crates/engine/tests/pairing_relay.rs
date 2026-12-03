//! Pairing end to end against the **real** Node relay (`relay/src/server.ts`).
//!
//! The engine's unit tests use an in-process mock relay; this test proves the
//! Rust client and the Node relay agree on the wire format: device A mints a
//! code, device B claims it, A approves (minting the group key), and B collects
//! the wrapped key and ends up with the same group key as A.
//!
//! The second test goes one step further: after that pairing, two real engines
//! boot on their own data directories, A creates a chat and runs a mock turn,
//! and B — through the relay's registry room and sealed chat room — sees the
//! chat and its transcript. That is the "does a session really travel between
//! paired devices" check.
//!
//! Skips (with a note) when `node` or `relay/` is unavailable, so a machine
//! without the relay checkout still runs the suite. Point
//! `ZERON_PAIRING_E2E_RELAY` at a running relay (e.g. a deployed one) to test
//! it instead of spawning a throwaway server.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;
use zeron_engine::pairing::Pairing;
use zeron_engine::{Engine, EngineConfig, HarnessId};
use zeron_rpc::{connect_ipc, methods};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

struct Relay {
    /// `None` when the test was pointed at an already-running relay.
    child: Option<Child>,
    url: String,
}

impl Drop for Relay {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Start `node relay/src/server.ts` on an ephemeral port with a throwaway DB.
fn start_relay(db: &Path) -> Relay {
    let relay_dir = repo_root().join("relay");
    let mut child = Command::new("node")
        .arg("src/server.ts")
        .current_dir(&relay_dir)
        .env("ZERON_RELAY_PORT", "0")
        .env("ZERON_RELAY_HOST", "127.0.0.1")
        .env("ZERON_RELAY_DB", db)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn node relay");

    // `[relay] listening on http://127.0.0.1:<port> (db: ...)`
    let stdout = child.stdout.take().expect("relay stdout");
    let mut line = String::new();
    BufReader::new(stdout)
        .read_line(&mut line)
        .expect("read relay banner");
    let url = line
        .split_whitespace()
        .find(|word| word.starts_with("http://"))
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("no relay URL in banner: {line:?}"));

    // Health check: do not race the first pairing request against startup.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if std::net::TcpStream::connect(url.trim_start_matches("http://")).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Relay {
        child: Some(child),
        url,
    }
}

fn relay_available() -> bool {
    if !repo_root().join("relay/src/server.ts").exists() {
        eprintln!("skipping pairing E2E: relay/ is not in this checkout");
        return false;
    }
    match Command::new("node").arg("--version").output() {
        Ok(output) if output.status.success() => true,
        _ => {
            eprintln!("skipping pairing E2E: node is not installed");
            false
        }
    }
}

#[tokio::test]
async fn two_devices_pair_through_the_real_relay() {
    // An explicitly named relay (a deployment under test) wins over spawning.
    let external = std::env::var("ZERON_PAIRING_E2E_RELAY").ok();
    if external.is_none() && !relay_available() {
        return;
    }

    let db = tempfile::tempdir().expect("relay db dir");
    let relay = match external {
        Some(url) => Relay { child: None, url },
        None => start_relay(&db.path().join("relay.sqlite")),
    };

    let a_dir = tempfile::tempdir().expect("device A dir");
    let b_dir = tempfile::tempdir().expect("device B dir");
    let a = Pairing::load(a_dir.path(), &relay.url).expect("device A pairing");
    let b = Pairing::load(b_dir.path(), &relay.url).expect("device B pairing");

    // A shows a code; B types it.
    let code = a.new_code().expect("A mints a code");
    assert!(code.code.starts_with(char::is_alphanumeric));
    assert!(!b.status().paired);
    let claim = b.claim(&code.code).await.expect("B claims the code");
    assert_eq!(claim.group_id.as_deref(), Some(code.group_id.as_str()));
    assert!(
        !b.status().paired,
        "a claim is not membership until approval"
    );

    // A sees the claim and approves it.
    let pending = a.pending().await.expect("A lists claims");
    let waiting = pending
        .iter()
        .find(|claim| claim.device_id == b.device_id())
        .unwrap_or_else(|| panic!("B's claim is not pending: {pending:?}"));
    assert_eq!(waiting.group_id.as_deref(), Some(code.group_id.as_str()));
    assert!(!waiting.has_wrapped_key, "B had no group key to bring");

    let approval = a.approve(&waiting.claim_id).await.expect("A approves");
    assert_eq!(approval.group_id, code.group_id);
    assert_eq!(approval.delivered, 1, "the new key is wrapped to B");
    let a_key = a.group_key().expect("A adopted a group key");

    // B collects the wrapped key and derives the same group key.
    let status = b.sync().await.expect("B collects its key");
    assert!(status.paired);
    assert_eq!(status.group_id.as_deref(), Some(code.group_id.as_str()));
    let b_key = b.group_key().expect("B unwrapped the group key");
    assert_eq!(
        a_key.as_bytes(),
        b_key.as_bytes(),
        "both devices hold one key"
    );

    // The collected key really is the sync key: what A seals, B opens.
    let sealed = zeron_sync::cipher::seal(a_key.as_bytes(), b"a synced row").expect("A seals");
    let opened = zeron_sync::cipher::open(b_key.as_bytes(), &sealed).expect("B opens");
    assert_eq!(opened, b"a synced row");

    // Both see each other as peers.
    let peers = a.peers().await.expect("A lists peers");
    assert!(peers.iter().any(|peer| peer.device_id == b.device_id()));
    let peers = b.peers().await.expect("B lists peers");
    assert!(peers.iter().any(|peer| peer.device_id == a.device_id()));

    // The pairing state survives a restart: the key is persisted, not held.
    drop(a);
    let a = Pairing::load(a_dir.path(), &relay.url).expect("A reloads");
    assert_eq!(
        a.group_key().expect("persisted key").as_bytes(),
        b_key.as_bytes()
    );
}

/// A port to bind IPC to; the listener is dropped so the engine can take it.
async fn free_port() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("free port");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    port
}

/// Boot a real `zeron headless` runtime on `dir`, pointed at `edge`.
async fn start_engine(
    dir: &Path,
    edge: &str,
) -> (
    tokio::task::JoinHandle<anyhow::Result<()>>,
    zeron_rpc::RpcClient,
) {
    let port = free_port().await;
    let config = EngineConfig {
        data_dir: dir.to_path_buf(),
        edge_url: edge.to_owned(),
        edge_token: None,
        ipc_port: port,
        default_harness: HarnessId::Mock,
        org_id: None,
    };
    let daemon = tokio::spawn(Engine::new(config).run());
    let client = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(client) = connect_ipc(port, Some(dir)).await {
                break client;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("engine IPC did not start");
    (daemon, client)
}

async fn stop_engine(
    client: &zeron_rpc::RpcClient,
    daemon: tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let _ = client.call(methods::STOP_ENGINE, json!({})).await;
    let _ = tokio::time::timeout(Duration::from_secs(10), daemon).await;
}

/// The next stream frame matching `ok`, or a timeout naming `what`.
async fn watch_until(
    rx: &mut tokio::sync::mpsc::Receiver<serde_json::Value>,
    what: &str,
    mut ok: impl FnMut(&serde_json::Value) -> bool,
) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    let debug = std::env::var_os("ZERON_PAIRING_E2E_DEBUG").is_some();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(value)) if ok(&value) => {
                if debug {
                    eprintln!("{what}: matched frame {}", value);
                }
                return value;
            }
            Ok(Some(value)) => {
                if debug {
                    let text = value.to_string();
                    eprintln!("{what}: frame {}", &text[..text.len().min(400)]);
                }
            }
            Ok(None) => panic!("{what}: stream closed"),
            Err(_) => panic!("{what}: timed out"),
        }
    }
}

/// Pair A and B through the relay, exactly as `zeron login` and Settings →
/// Devices do, leaving both data dirs with the group and its key.
async fn pair_devices(relay_url: &str, a_dir: &Path, b_dir: &Path) -> (Pairing, Pairing) {
    let a = Pairing::load(a_dir, relay_url).expect("device A pairing");
    let b = Pairing::load(b_dir, relay_url).expect("device B pairing");
    let code = a.new_code().expect("A mints a code");
    b.claim(&code.code).await.expect("B claims the code");
    let pending = a.pending().await.expect("A lists claims");
    let waiting = pending
        .iter()
        .find(|claim| claim.device_id == b.device_id())
        .expect("B's claim is pending");
    a.approve(&waiting.claim_id).await.expect("A approves");
    b.sync().await.expect("B collects its key");
    assert_eq!(
        a.group_key().expect("A key").as_bytes(),
        b.group_key().expect("B key").as_bytes()
    );
    (a, b)
}

/// A git repository with one branch besides the default, so a branch listing
/// has something to find.
fn make_repo(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "--quiet"]);
    git(&["config", "user.email", "zeron@example.com"]);
    git(&["config", "user.name", "Zeron"]);
    std::fs::write(repo.join("README.md"), b"# zeron\n").expect("readme");
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "init"]);
    git(&["branch", "feature/remote"]);
    repo
}

/// After pairing: A creates a chat and runs a mock turn; B sees the chat in
/// its registry and the transcript through the sealed chat room.
#[tokio::test(flavor = "multi_thread")]
async fn a_paired_device_receives_anothers_session_through_the_relay() {
    let external = std::env::var("ZERON_PAIRING_E2E_RELAY").ok();
    if external.is_none() && !relay_available() {
        return;
    }
    let db = tempfile::tempdir().expect("relay db dir");
    let relay = match external {
        Some(url) => Relay { child: None, url },
        None => start_relay(&db.path().join("relay.sqlite")),
    };

    let a_dir = tempfile::tempdir().expect("device A dir");
    let b_dir = tempfile::tempdir().expect("device B dir");
    let (a, _b) = pair_devices(&relay.url, a_dir.path(), b_dir.path()).await;

    let (a_daemon, a_rpc) = start_engine(a_dir.path(), &relay.url).await;
    let (b_daemon, b_rpc) = start_engine(b_dir.path(), &relay.url).await;

    // A's project-less chats are hosted on its own workspace device.
    let a_device = a_rpc
        .call(methods::LOCAL_DEVICE, json!({}))
        .await
        .expect("A's device id")["deviceId"]
        .as_str()
        .expect("deviceId")
        .to_owned();
    assert_eq!(a_device, a.device_id(), "the device id is the pairing id");

    // B watches the workspace before A writes, so the arrival is the sync.
    let mut b_chats = b_rpc
        .subscribe(methods::WATCH_CHATS, json!({}))
        .await
        .expect("B watches chats");

    const CHAT: &str = "paired-session-chat";
    a_rpc
        .call(
            methods::MUTATE,
            json!({ "op": "createChat", "chatId": CHAT, "deviceId": a_device }),
        )
        .await
        .expect("A creates the chat");

    watch_until(&mut b_chats, "B sees the chat", |value| {
        value
            .as_array()
            .is_some_and(|chats| chats.iter().any(|chat| chat["id"] == CHAT))
    })
    .await;

    // B opens the transcript: this sheet is a relay client for the chat doc.
    let mut b_messages = b_rpc
        .subscribe(methods::WATCH_DOC_MESSAGES, json!({ "chatId": CHAT }))
        .await
        .expect("B watches the transcript");
    let mut a_messages = a_rpc
        .subscribe(methods::WATCH_DOC_MESSAGES, json!({ "chatId": CHAT }))
        .await
        .expect("A watches its transcript");

    // A's host runs a turn; the doc rows travel sealed through the relay.
    let command = zeron_doc::SessionCommandPayload::Run {
        message_id: "hello-user".into(),
        request: zeron_proto::RunRequest {
            mcp: None,
            prompt: "say hello across devices".into(),
            harness: Some(HarnessId::Mock),
            model: None,
            reasoning: None,
            model_options: Default::default(),
            cwd: a_dir.path().display().to_string(),
            sandbox: zeron_proto::SandboxLevel::WorkspaceWrite,
            auto_approve: false,
            access: Default::default(),
            plan: false,
            code_mode: false,
            zeron_mcp_only: false,
            attachments: Vec::new(),
            worktree: None,
            resume: None,
            env: Default::default(),
            extra_mcp: Vec::new(),
            system_instructions: None,
            disable_native_subagents: false,
        },
    };
    a_rpc
        .call(
            methods::QUEUE_COMMAND,
            json!({ "chatId": CHAT, "command": command }),
        )
        .await
        .expect("A queues the run");

    // First prove the host itself ran the turn (else B's silence says nothing
    // about the relay).
    watch_until(&mut a_messages, "A runs the turn", |value| {
        value.to_string().contains("Streaming pipeline")
    })
    .await;

    // Frames are deltas: the prompt and the reply arrive in different ones.
    let mut saw_prompt = false;
    let mut saw_reply = false;
    let transcript = watch_until(&mut b_messages, "B sees the transcript", |value| {
        let frame = value.to_string();
        saw_prompt |= frame.contains("say hello across devices");
        saw_reply |= frame.contains("Streaming pipeline");
        saw_prompt && saw_reply
    })
    .await;
    assert!(
        saw_prompt && saw_reply,
        "B did not receive the whole turn: {transcript}"
    );

    stop_engine(&a_rpc, a_daemon).await;
    stop_engine(&b_rpc, b_daemon).await;
}

/// After pairing, A reaches B's data **through the relay**: the folder
/// listing of B's disk, the branches of B's repository, a project created on
/// B, and a session A hands to B.
///
/// This is the "new project → browse the other device's folders" check: the
/// ids A addresses B by must be the ones the relay knows B by, or every
/// forwarded call dies at the door with "unknown device".
#[tokio::test(flavor = "multi_thread")]
async fn a_paired_device_reaches_the_other_device_over_the_relay() {
    let external = std::env::var("ZERON_PAIRING_E2E_RELAY").ok();
    if external.is_none() && !relay_available() {
        return;
    }
    let db = tempfile::tempdir().expect("relay db dir");
    let relay = match external {
        Some(url) => Relay { child: None, url },
        None => start_relay(&db.path().join("relay.sqlite")),
    };

    let a_dir = tempfile::tempdir().expect("device A dir");
    let b_dir = tempfile::tempdir().expect("device B dir");
    let (_a, b) = pair_devices(&relay.url, a_dir.path(), b_dir.path()).await;

    // B's disk: a folder with a file, and a repository with a branch.
    let folder = b_dir.path().join("projects").join("demo");
    std::fs::create_dir_all(&folder).expect("B's folder");
    std::fs::write(folder.join("notes.txt"), b"on B's disk\n").expect("B's file");
    let repo = make_repo(b_dir.path());

    let (a_daemon, a_rpc) = start_engine(a_dir.path(), &relay.url).await;
    let (b_daemon, b_rpc) = start_engine(b_dir.path(), &relay.url).await;

    // The id A addresses B by is the one the relay knows B by: the pairing
    // fingerprint. Two ids for one device would make every forwarded call
    // address a device the relay has never heard of.
    let b_device = b.device_id().to_owned();
    let b_engine_device = b_rpc
        .call(methods::LOCAL_DEVICE, json!({}))
        .await
        .expect("B's device id")["deviceId"]
        .as_str()
        .expect("deviceId")
        .to_owned();
    assert_eq!(
        b_engine_device, b_device,
        "the engine's device id is the pairing id the relay knows"
    );

    // A sees B in its device list (the registry room carries the row).
    let mut a_devices = a_rpc
        .subscribe(methods::WATCH_DEVICES, json!({}))
        .await
        .expect("A watches devices");
    watch_until(&mut a_devices, "A sees B's device", |value| {
        value
            .as_array()
            .is_some_and(|devices| devices.iter().any(|device| device["id"] == b_device))
    })
    .await;

    // The files: B's folder listing, over the relay.
    let listing = a_rpc
        .call(
            methods::LIST_FOLDERS,
            json!({ "path": folder.to_string_lossy(), "targetDeviceId": b_device }),
        )
        .await
        .expect("A lists B's folders");
    let names: Vec<&str> = listing["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .collect();
    assert!(
        names.contains(&"notes.txt"),
        "A did not see B's file: {names:?}"
    );

    // The branches: B's repository branches, over the relay.
    let branches = a_rpc
        .call(
            methods::LIST_BRANCHES,
            json!({ "repoPath": repo.to_string_lossy(), "targetDeviceId": b_device }),
        )
        .await
        .expect("A lists B's branches");
    let branches: Vec<&str> = branches
        .as_array()
        .expect("branches")
        .iter()
        .filter_map(|branch| branch.as_str())
        .collect();
    assert!(
        branches.contains(&"feature/remote"),
        "A did not see B's branch: {branches:?}"
    );

    // The project: a space on B's disk, created from A.
    let mut b_spaces = b_rpc
        .subscribe(methods::WATCH_SPACES, json!({}))
        .await
        .expect("B watches spaces");
    a_rpc
        .call(
            methods::MUTATE,
            json!({
                "op": "createSpace",
                "spaceId": "space-on-b",
                "deviceId": b_device,
                "path": folder.to_string_lossy(),
                "gitDetected": false,
            }),
        )
        .await
        .expect("A creates a project on B");
    watch_until(&mut b_spaces, "B sees the project", |value| {
        value
            .as_array()
            .is_some_and(|spaces| spaces.iter().any(|space| space["id"] == "space-on-b"))
    })
    .await;

    // The session: A starts a chat hosted on B and sends it a message; B runs it.
    const CHAT: &str = "chat-on-b";
    let mut b_messages = b_rpc
        .subscribe(methods::WATCH_DOC_MESSAGES, json!({ "chatId": CHAT }))
        .await
        .expect("B watches the transcript");
    a_rpc
        .call(
            methods::MUTATE,
            json!({ "op": "createChat", "chatId": CHAT, "deviceId": b_device }),
        )
        .await
        .expect("A creates the chat on B");
    let command = zeron_doc::SessionCommandPayload::Run {
        message_id: "hello-b".into(),
        request: zeron_proto::RunRequest {
            mcp: None,
            prompt: "run this on device B".into(),
            harness: Some(HarnessId::Mock),
            model: None,
            reasoning: None,
            model_options: Default::default(),
            cwd: b_dir.path().display().to_string(),
            sandbox: zeron_proto::SandboxLevel::WorkspaceWrite,
            auto_approve: false,
            access: Default::default(),
            plan: false,
            code_mode: false,
            zeron_mcp_only: false,
            attachments: Vec::new(),
            worktree: None,
            resume: None,
            env: Default::default(),
            extra_mcp: Vec::new(),
        },
    };
    a_rpc
        .call(
            methods::QUEUE_COMMAND,
            json!({ "chatId": CHAT, "command": command }),
        )
        .await
        .expect("A sends the session to B");
    // Frames are deltas: the prompt and the reply arrive in different ones.
    let mut saw_prompt = false;
    let mut saw_reply = false;
    watch_until(&mut b_messages, "B runs the session", |value| {
        let frame = value.to_string();
        saw_prompt |= frame.contains("run this on device B");
        saw_reply |= frame.contains("Streaming pipeline");
        saw_prompt && saw_reply
    })
    .await;

    stop_engine(&a_rpc, a_daemon).await;
    stop_engine(&b_rpc, b_daemon).await;
}
