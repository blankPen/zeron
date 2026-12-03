//! `zeron login` / `zeron logout` / `zeron status` — the standalone identity
//! surface.
//!
//! There are no accounts any more (`docs/plans/2026-12-02-device-pairing.md`):
//! a device's identity is its own key, and `zeron login` **pairs** it with a
//! device you already use. These commands work on the pairing state
//! (`{data_dir}/pairing.json`) and exit, so a service-managed `zeron headless`
//! only ever loads it. While an engine is running it owns that state, so
//! login and logout take the same data-dir lock the engine holds and refuse
//! politely when it is busy.

use std::io::IsTerminal;

use zeron_engine::{AuthState, Engine, EngineConfig, InstanceLock, WorkspaceScope};

#[derive(Debug, PartialEq, Eq)]
struct AccountStatus {
    mode: &'static str,
    auth: String,
    healthy: bool,
}

fn account_status(scope: WorkspaceScope, auth: &AuthState) -> AccountStatus {
    match scope {
        WorkspaceScope::Local => match auth {
            AuthState::SignedOut => AccountStatus {
                mode: "local only",
                auth: "not paired (single-device installation)".into(),
                healthy: true,
            },
            AuthState::SignedIn { user, .. } => AccountStatus {
                mode: "local only",
                auth: format!("{} is this device; no group yet", user.id),
                healthy: true,
            },
        },
        WorkspaceScope::Development => AccountStatus {
            mode: "development",
            auth: "dev mode (bearer = user id)".into(),
            healthy: true,
        },
        WorkspaceScope::Synced => match auth {
            AuthState::SignedIn { user, org_id } => AccountStatus {
                mode: "paired",
                auth: format!(
                    "device {}{}",
                    user.id,
                    org_id
                        .as_ref()
                        .map(|group| format!(" (group {group})"))
                        .unwrap_or_default()
                ),
                healthy: true,
            },
            AuthState::SignedOut => AccountStatus {
                mode: "paired",
                auth: "this device's pairing identity could not be loaded".into(),
                healthy: false,
            },
        },
    }
}

/// `zeron login`: pair this device with one you already use — the other device
/// shows a code, this one enters it — and wait for the approval.
pub async fn login(config: EngineConfig) -> anyhow::Result<()> {
    std::fs::create_dir_all(&config.data_dir)?;
    let _lock = engine_lock(&config, "pair")?;
    let auth = Engine::build_auth(&config).await;
    if !auth.pairing_enabled() {
        println!("This build runs the dev identity (ZERON_PAIRING=0) — there is nothing to pair.");
        return Ok(());
    }
    if let Some(group) = auth.state().org_id() {
        println!("This device is already paired (group {group}).");
        println!("Run `zeron logout` first to leave the group and pair again.");
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        anyhow::bail!("zeron login needs an interactive terminal");
    }
    let device = auth
        .state()
        .user()
        .map(|user| user.id.clone())
        .unwrap_or_else(|| "<unknown>".into());
    println!("Pairing this device ({device}).");
    println!("On a device you already use, open Settings → Devices and show its pairing code.");
    println!("Then paste it here and press enter:");
    let mut code = String::new();
    std::io::stdin().read_line(&mut code)?;
    let code = code.trim();
    if code.is_empty() {
        anyhow::bail!("no pairing code entered");
    }
    auth.pairing_claim(code)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    println!("Waiting for the other device to approve…");
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(10 * 60);
    loop {
        match auth.pairing_status().await {
            Ok(status) if status.paired => {
                println!(
                    "\nPaired (group {}). Sync is ready; start or restart Zeron to open the synced workspace.",
                    status.group_id.as_deref().unwrap_or("<unknown>")
                );
                return Ok(());
            }
            Ok(_) => {}
            Err(error) => eprintln!("pairing status: {error}"),
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("the other device did not approve in time");
        }
        tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;
    }
}

/// `zeron logout`: leave the group (the identity and local data stay).
pub async fn logout(config: EngineConfig) -> anyhow::Result<()> {
    std::fs::create_dir_all(&config.data_dir)?;
    let _lock = engine_lock(&config, "unpair")?;
    let auth = Engine::build_auth(&config).await;
    if !auth.pairing_enabled() {
        auth.sign_out();
        println!("Auth is in dev mode — there is no group to leave.");
        return Ok(());
    }
    match auth.state().org_id() {
        Some(group) => {
            auth.sign_out();
            println!("Left group {group}. The next engine start is local-only; pairing again keeps local data.");
        }
        None => println!("This device is not in a group."),
    }
    Ok(())
}

/// `zeron status`: report the fixed scope a new engine would select, optional
/// identity, and engine liveness. Local-only is a healthy state.
pub async fn status(config: EngineConfig) -> anyhow::Result<()> {
    let auth = Engine::build_auth(&config).await;
    let next_scope = Engine::initial_workspace_scope(&auth);
    let scope = live_engine_scope(config.ipc_port, &config.data_dir)
        .await
        .unwrap_or(next_scope);
    let account = account_status(scope, &auth.state());
    println!("Data dir: {}", config.data_dir.display());
    println!("Relay:    {}", config.edge_url);
    println!("Mode:     {}", account.mode);
    println!("Auth:     {}", account.auth);
    match InstanceLock::holder(&config.data_dir) {
        Some(pid) => println!("Engine:   running (pid {pid})"),
        None => println!("Engine:   not running"),
    }
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], config.ipc_port));
    let ipc = std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(500));
    println!(
        "IPC:      {} 127.0.0.1:{}",
        if ipc.is_ok() {
            "listening on"
        } else {
            "not listening on"
        },
        config.ipc_port
    );
    if !account.healthy {
        std::process::exit(1);
    }
    Ok(())
}

/// Prefer the immutable scope of a live runtime. Falling back to the next-boot
/// derivation is correct when no engine is listening and tolerant of old
/// daemons that predate EngineInfo.
async fn live_engine_scope(ipc_port: u16, data_dir: &std::path::Path) -> Option<WorkspaceScope> {
    let client = zeron_rpc::connect_ipc(ipc_port, Some(data_dir))
        .await
        .ok()?;
    let value = client
        .call(zeron_rpc::methods::ENGINE_INFO, serde_json::json!({}))
        .await
        .ok()?;
    serde_json::from_value::<zeron_engine::EngineInfo>(value)
        .ok()
        .map(|info| info.workspace_scope)
}

/// The same exclusive data-dir lock the engine holds for its lifetime: taken for
/// the whole login/logout mutation so we never change pairing state out from
/// under a running engine.
fn engine_lock(config: &EngineConfig, verb: &str) -> anyhow::Result<InstanceLock> {
    InstanceLock::acquire(&config.data_dir).map_err(|err| {
        anyhow::anyhow!(
            "{err}\nCannot {verb} while an engine is running — stop it first \
             (`zeron daemon stop`, or quit the Zeron app), or use the running UI instead."
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_engine::{AuthUser, HarnessId};

    fn config(data_dir: &std::path::Path) -> EngineConfig {
        EngineConfig {
            data_dir: data_dir.to_path_buf(),
            edge_url: "http://127.0.0.1:1".into(),
            edge_token: None,
            ipc_port: 0,
            default_harness: HarnessId::Mock,
            org_id: None,
        }
    }

    #[test]
    fn signed_out_local_status_is_healthy() {
        let status = account_status(WorkspaceScope::Local, &AuthState::SignedOut);
        assert_eq!(status.mode, "local only");
        assert_eq!(status.auth, "not paired (single-device installation)");
        assert!(status.healthy);
    }

    #[test]
    fn a_paired_device_reports_its_group() {
        let user = AuthUser {
            id: "device-1".into(),
            email: String::new(),
            name: None,
        };
        let status = account_status(
            WorkspaceScope::Synced,
            &AuthState::SignedIn {
                user,
                org_id: Some("group-1".into()),
            },
        );
        assert_eq!(status.mode, "paired");
        assert!(status.auth.contains("device-1") && status.auth.contains("group-1"));
        assert!(status.healthy);
    }

    #[cfg(unix)]
    #[test]
    fn login_and_logout_lock_out_a_running_engine() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let _engine = InstanceLock::acquire(dir.path()).unwrap();

        for verb in ["pair", "unpair"] {
            let error = engine_lock(&config, verb).unwrap_err().to_string();
            assert!(error.contains("while an engine is running"));
            assert!(error.contains("stop it first"));
        }
    }

    #[tokio::test]
    async fn logout_makes_the_next_engine_start_local() {
        use zeron_engine::pairing::Pairing;

        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        // The state approval leaves behind: the group and its key (camelCase,
        // as `Pairing` persists it).
        std::fs::write(
            dir.path().join("pairing.json"),
            format!(
                r#"{{"groupId":"{}","groupKey":"{}"}}"#,
                "aa".repeat(16),
                "11".repeat(32)
            ),
        )
        .unwrap();
        let before = Engine::build_auth(&config).await;
        assert_eq!(
            Engine::initial_workspace_scope(&before),
            WorkspaceScope::Synced
        );

        logout(config.clone()).await.unwrap();

        let after = Engine::build_auth(&config).await;
        assert_eq!(
            Engine::initial_workspace_scope(&after),
            WorkspaceScope::Local
        );
        assert!(
            after.pairing().is_some(),
            "the identity stays after leaving the group"
        );
    }
}
