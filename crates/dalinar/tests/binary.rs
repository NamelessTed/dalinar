//! The `dalinar` binary: listens on loopback only, on a configurable port.

use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use dalinar::ServiceConfig;

/// The child process and its data dir (kept alive until the child is killed).
struct Running(Child, #[allow(dead_code)] tempfile::TempDir);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn spawn_dalinar(args: &[&str], env: &[(&str, &str)]) -> Running {
    // Never touch the user's real data dir.
    let data_dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dalinar"));
    cmd.args(args)
        .env("DALINAR_DATA_DIR", data_dir.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    Running(cmd.spawn().expect("spawn dalinar"), data_dir)
}

async fn wait_until_serving(port: u16) -> serde_json::Value {
    let url = format!("http://127.0.0.1:{port}/api/host");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(resp) = reqwest::get(&url).await {
            return resp.json().await.expect("JSON from /api/host");
        }
        assert!(
            Instant::now() < deadline,
            "dalinar never served on port {port}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The Host's own non-loopback address, if it has one (no packets are sent).
fn lan_ip() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:80").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

#[test]
fn default_is_loopback_port_8400() {
    let c = ServiceConfig::default();
    assert_eq!(c.listen, "127.0.0.1:8400".parse::<SocketAddr>().unwrap());
}

#[tokio::test]
async fn serves_on_the_port_given_with_dash_dash_port() {
    let port = free_port();
    let _svc = spawn_dalinar(&["--port", &port.to_string()], &[]);
    let host = wait_until_serving(port).await;
    assert!(host["devices"].is_array());
}

#[tokio::test]
async fn serves_on_the_port_given_in_dalinar_port() {
    let port = free_port();
    let _svc = spawn_dalinar(&[], &[("DALINAR_PORT", &port.to_string())]);
    wait_until_serving(port).await;
}

#[tokio::test]
async fn is_not_reachable_on_the_hosts_network_address() {
    let Some(ip) = lan_ip() else {
        eprintln!("no non-loopback address on this machine; skipping");
        return;
    };
    let port = free_port();
    let _svc = spawn_dalinar(&["--port", &port.to_string()], &[]);
    wait_until_serving(port).await;

    let result = TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_secs(2));
    assert!(
        result.is_err(),
        "dalinar accepted a connection on {ip}:{port}"
    );
}

/// Network access on the real network interfaces (19): opens every
/// interface for a few seconds, so it's opt-in.
#[tokio::test]
#[ignore = "binds 0.0.0.0 (every network interface); run with --ignored"]
async fn network_access_opens_the_hosts_network_address_over_https_and_closes_it_again() {
    let Some(ip) = lan_ip() else {
        eprintln!("no non-loopback address on this machine; skipping");
        return;
    };
    let port = free_port();
    let _svc = spawn_dalinar(&["--port", &port.to_string()], &[]);
    wait_until_serving(port).await;
    let local = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");
    let put =
        |path: &str, body: serde_json::Value| local.put(format!("{base}{path}")).json(&body).send();
    let r = put(
        "/api/access/password",
        serde_json::json!({ "password": "correct horse battery" }),
    )
    .await
    .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    let r = put(
        "/api/access/network",
        serde_json::json!({ "enabled": true }),
    )
    .await
    .unwrap();
    let access: serde_json::Value = r.json().await.unwrap();
    assert_eq!(access["listen"], format!("0.0.0.0:{port}"), "{access}");

    let lan = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .no_proxy()
        .build()
        .unwrap();
    let host = match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };
    // Reaching the Host through its LAN address is the network, not the Host.
    let resp = lan
        .get(format!("https://{host}:{port}/api/host"))
        .send()
        .await
        .expect("HTTPS on the LAN address");
    assert_eq!(resp.status(), 401);
    // Plain HTTP on the LAN address is pointed at the HTTPS one (39).
    let plain = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{host}:{port}/api/host"))
        .send()
        .await
        .expect("a reply to plain HTTP");
    assert_eq!(plain.status(), 307);
    assert_eq!(
        plain.headers()["location"],
        format!("https://{host}:{port}/api/host").as_str()
    );
    // The Host's own plain-HTTP address keeps working.
    assert!(
        local
            .get(format!("{base}/api/host"))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );

    let r = put(
        "/api/access/network",
        serde_json::json!({ "enabled": false }),
    )
    .await
    .unwrap();
    assert!(r.status().is_success());
    let result = TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_secs(2));
    assert!(result.is_err(), "still listening on {ip}:{port}");
    assert!(
        local
            .get(format!("{base}/api/host"))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
}

/// ADR-0010: the self-update config location is the root-owned
/// `/etc/dalinar/self-update.toml`, never an environment override.
#[tokio::test]
async fn ignores_dalinar_self_update_config_env() {
    // This asserts `not_configured`, which only holds when the real system
    // path has no file. On a Host that has actually run a self-update
    // rehearsal, `/etc/dalinar/self-update.toml` is real and root-owned by
    // design (ADR-0010) — there is no env seam to isolate it, and that is
    // the point of the test. Skip rather than fail: the env-ignored
    // behaviour this test pins is unaffected either way.
    if std::path::Path::new(dalinar_release::config::SYSTEM_CONFIG_PATH).exists() {
        eprintln!(
            "skipping: {} exists on this Host (real self-update config, e.g. from a \
             rehearsal) — the test's `not_configured` expectation only holds on a Host \
             with no self-update config installed",
            dalinar_release::config::SYSTEM_CONFIG_PATH
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("self-update.toml");
    std::fs::write(&cfg, "location = \"/releases\"\npublic_key = \"RWnope\"\n").unwrap();
    let port = free_port();
    let cfg_str = cfg.display().to_string();
    let _svc = spawn_dalinar(
        &["--port", &port.to_string()],
        &[("DALINAR_SELF_UPDATE_CONFIG", &cfg_str)],
    );
    wait_until_serving(port).await;
    let view: serde_json::Value = reqwest::get(format!("http://127.0.0.1:{port}/api/self-update"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        view["state"], "not_configured",
        "the env override was honoured: {view}"
    );
}

#[test]
fn rejects_an_invalid_port() {
    let out = Command::new(env!("CARGO_BIN_EXE_dalinar"))
        .args(["--port", "not-a-port"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--port"));
}

#[tokio::test]
async fn runs_as_many_downloads_at_once_as_dash_dash_max_downloads_or_dalinar_max_downloads_says() {
    for (args, env) in [
        (vec!["--max-downloads", "3"], vec![]),
        (vec![], vec![("DALINAR_MAX_DOWNLOADS", "4")]),
    ] {
        let port = free_port().to_string();
        let mut all = vec!["--port", port.as_str()];
        all.extend(args.iter().copied());
        let _svc = spawn_dalinar(&all, &env);
        wait_until_serving(port.parse().unwrap()).await;
        let view: serde_json::Value =
            reqwest::get(format!("http://127.0.0.1:{port}/api/downloads"))
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
        let expected = if args.is_empty() { 4 } else { 3 };
        assert_eq!(view["max_concurrent"], expected, "{args:?} {env:?}");
    }
}

#[test]
fn rejects_zero_concurrent_downloads() {
    let out = Command::new(env!("CARGO_BIN_EXE_dalinar"))
        .args(["--max-downloads", "0"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--max-downloads"));
}

/// 34: the running binary's Settings → Downloads card names which of
/// `--max-downloads` / `DALINAR_MAX_DOWNLOADS` set it, so the UI can show
/// that and grey out its own control.
#[tokio::test]
async fn settings_names_the_cli_or_env_override_that_set_max_downloads() {
    for (args, env, expect) in [
        (vec!["--max-downloads", "3"], vec![], "cli"),
        (vec![], vec![("DALINAR_MAX_DOWNLOADS", "4")], "env"),
    ] {
        let port = free_port().to_string();
        let mut all = vec!["--port", port.as_str()];
        all.extend(args.iter().copied());
        let _svc = spawn_dalinar(&all, &env);
        wait_until_serving(port.parse().unwrap()).await;
        let settings: serde_json::Value =
            reqwest::get(format!("http://127.0.0.1:{port}/api/downloads/settings"))
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
        assert_eq!(
            settings["max_concurrent_override"], expect,
            "{args:?} {env:?}"
        );
    }
}

/// What `systemctl --user stop dalinar` (and a package removal or a
/// reboot) does: SIGTERM. The service shuts down cleanly and exits 0, so
/// systemd records a clean stop rather than a failure.
#[tokio::test]
async fn exits_cleanly_on_sigterm() {
    let port = free_port();
    let mut svc = spawn_dalinar(&["--port", &port.to_string()], &[]);
    wait_until_serving(port).await;

    let pid = svc.0.id().to_string();
    let sent = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    assert!(sent.success());

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = svc.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "dalinar ignored SIGTERM");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(status.success(), "{status:?}");
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
}
