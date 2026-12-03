//! Network Access through the Host's firewall (39): the `firewall` Host
//! Check names the active firewall service (nftables, firewalld, ufw) and
//! says it *may* block Dalinar's port (reading the live ruleset needs root,
//! so it never claims more); its fix opens the port for private LAN ranges
//! through the one privileged helper run, and switching Network Access off
//! offers to take the rule out again.
//!
//! Every fact comes from `FakeHostSystem`; the real adapter and the helper's
//! nftables edit are `tests/host_system.rs`.

use dalinar::setup::{Firewall, FirewallFacts, FirewallRule, OpenPort, PrivilegedAction};
use dalinar_testkit::TestHarness;
use dalinar_testkit::fakes::host_system::FakeHostSystem;
use serde_json::{Value, json};

const PASSWORD: &str = "correct horse battery";

async fn harness(host: &FakeHostSystem) -> TestHarness {
    TestHarness::builder()
        .host_system(host.clone())
        .start()
        .await
}

async fn firewall_check(svc: &TestHarness) -> (Value, Value) {
    let checks: Value = svc.get_json("/api/setup/checks").await;
    let check = checks["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "firewall")
        .unwrap_or_else(|| panic!("no firewall check in {checks:#}"))
        .clone();
    (check, checks)
}

fn fix<'a>(checks: &'a Value, id: &str) -> Option<&'a Value> {
    checks["fixes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == id)
}

async fn network(svc: &TestHarness, on: bool) {
    if on {
        let r = svc
            .put("/api/access/password", &json!({ "password": PASSWORD }))
            .await;
        assert!(r.status().is_success());
    }
    let r = svc
        .put("/api/access/network", &json!({ "enabled": on }))
        .await;
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
}

fn active(host: &FakeHostSystem, firewalls: &[Firewall]) {
    host.update(|f| f.firewall.active = Ok(firewalls.to_vec()));
}

#[tokio::test]
async fn no_active_firewall_service_passes() {
    let host = FakeHostSystem::prepared();
    active(&host, &[]);
    let svc = harness(&host).await;
    network(&svc, true).await;
    let (check, checks) = firewall_check(&svc).await;
    assert_eq!(check["status"], "pass", "{check:#}");
    assert!(fix(&checks, "open_firewall_port").is_none());
}

#[tokio::test]
async fn an_active_firewall_may_block_the_port_while_network_access_is_on() {
    for (fw, name, manual) in [
        (
            Firewall::Ufw,
            "ufw",
            "sudo ufw allow from 192.168.0.0/16 to any port",
        ),
        (Firewall::Nftables, "nftables", "/etc/nftables.conf"),
        (
            Firewall::Firewalld,
            "firewalld",
            "sudo firewall-cmd --reload",
        ),
    ] {
        let host = FakeHostSystem::desktop();
        active(&host, &[fw]);
        let svc = harness(&host).await;
        let port = svc.addr().port();

        // Off: nothing to block yet, so it isn't a problem (the wizard
        // stays green), but it says what will happen.
        let (check, checks) = firewall_check(&svc).await;
        assert_eq!(check["status"], "pass", "{check:#}");
        let message = check["message"].as_str().unwrap();
        assert!(message.contains(name), "{message}");
        assert!(message.contains(&port.to_string()), "{message}");
        assert!(fix(&checks, "open_firewall_port").is_none());

        network(&svc, true).await;
        let (check, checks) = firewall_check(&svc).await;
        assert_eq!(check["status"], "warn", "{check:#}");
        assert_eq!(check["code"], "firewall_may_block");
        let message = check["message"].as_str().unwrap();
        assert!(message.contains(name), "{message}");
        assert!(message.contains(&port.to_string()), "{message}");
        assert!(message.contains("may block"), "{message}");
        assert!(!message.contains(" is blocked"), "{message}");
        assert_eq!(check["fixes"], json!(["open_firewall_port"]));

        let open = fix(&checks, "open_firewall_port").expect("the fix is offered");
        assert_eq!(open["privileged"], true);
        assert_eq!(
            open["firewall_rules"],
            json!([{ "firewall": name, "port": port }])
        );
        let command = open["command"].as_str().unwrap();
        assert!(command.contains(manual), "{command}");
        assert!(command.contains(&port.to_string()), "{command}");
        assert_eq!(checks["authentication_prompts"], 1);
    }
}

#[tokio::test]
async fn a_port_the_firewall_already_lets_in_passes() {
    let host = FakeHostSystem::desktop();
    active(&host, &[Firewall::Ufw]);
    let svc = harness(&host).await;
    let port = svc.addr().port();
    host.update(|f| f.firewall.open_ports = vec![OpenPort::single(Firewall::Ufw, port, false)]);
    network(&svc, true).await;
    let (check, checks) = firewall_check(&svc).await;
    assert_eq!(check["status"], "pass", "{check:#}");
    assert!(fix(&checks, "open_firewall_port").is_none());
}

#[tokio::test]
async fn when_systemd_cant_say_the_check_warns_without_guessing() {
    let host = FakeHostSystem::desktop();
    host.update(|f| {
        f.firewall = FirewallFacts {
            active: Err("Failed to connect to bus".into()),
            ..FirewallFacts::default()
        }
    });
    let svc = harness(&host).await;
    network(&svc, true).await;
    let (check, checks) = firewall_check(&svc).await;
    assert_eq!(check["status"], "warn");
    assert_eq!(check["code"], "firewall_unknown");
    assert!(fix(&checks, "open_firewall_port").is_none());
}

#[tokio::test]
async fn opening_the_port_is_one_privileged_run_and_then_the_check_passes() {
    let host = FakeHostSystem::desktop();
    active(&host, &[Firewall::Ufw, Firewall::Nftables]);
    let svc = harness(&host).await;
    let port = svc.addr().port();
    network(&svc, true).await;

    let r = svc
        .post(
            "/api/setup/fixes",
            &json!({ "fixes": ["open_firewall_port"] }),
        )
        .await;
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
    let runs = host.privileged_runs();
    assert_eq!(runs.len(), 1, "one authentication prompt");
    assert_eq!(
        runs[0].actions,
        vec![
            PrivilegedAction::OpenPort(FirewallRule {
                firewall: Firewall::Nftables,
                port
            }),
            PrivilegedAction::OpenPort(FirewallRule {
                firewall: Firewall::Ufw,
                port
            }),
        ]
    );
    let (check, _) = firewall_check(&svc).await;
    assert_eq!(check["status"], "pass", "{check:#}");
}

#[tokio::test]
async fn a_firewall_whose_rules_dalinar_cant_read_remembers_what_the_helper_opened() {
    // firewalld's zone files are root-only: after the helper opened the
    // port, the check trusts that run instead of saying "may block" forever.
    let host = FakeHostSystem::desktop();
    active(&host, &[Firewall::Firewalld]);
    let dir = tempfile::tempdir().unwrap();
    let svc = TestHarness::builder()
        .host_system(host.clone())
        .data_dir(dir.path())
        .start()
        .await;
    network(&svc, true).await;
    let r = svc
        .post(
            "/api/setup/fixes",
            &json!({ "fixes": ["open_firewall_port"] }),
        )
        .await;
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
    let (check, _) = firewall_check(&svc).await;
    assert_eq!(check["status"], "pass", "{check:#}");

    // ...and still after a restart.
    let port = svc.addr().port();
    svc.stop().await;
    let svc = TestHarness::builder()
        .host_system(host.clone())
        .data_dir(dir.path())
        .config(|c| c.listen = std::net::SocketAddr::from(([127, 0, 0, 1], port)))
        .start()
        .await;
    let access: Value = svc.get_json("/api/access").await;
    assert_eq!(access["network_access"], true, "back on after the restart");
    let (check, _) = firewall_check(&svc).await;
    assert_eq!(check["status"], "pass", "{check:#}");
}

#[tokio::test]
async fn switching_network_access_off_offers_to_remove_dalinars_rule() {
    let host = FakeHostSystem::desktop();
    active(&host, &[Firewall::Ufw]);
    let svc = harness(&host).await;
    let port = svc.addr().port();
    network(&svc, true).await;
    let r = svc
        .post(
            "/api/setup/fixes",
            &json!({ "fixes": ["open_firewall_port"] }),
        )
        .await;
    assert_eq!(r.status(), 200);

    network(&svc, false).await;
    let (check, checks) = firewall_check(&svc).await;
    assert_eq!(check["status"], "warn", "{check:#}");
    assert_eq!(check["code"], "firewall_rule_unused");
    assert_eq!(check["fixes"], json!(["close_firewall_port"]));
    let close = fix(&checks, "close_firewall_port").unwrap();
    let close_command = close["command"].as_str().unwrap();
    assert!(close_command.contains("sudo ufw delete allow"), "{close:#}");
    // The open rule carries a comment (so it can be told apart from a
    // rule the user made by hand); ufw's delete matches a rule's full
    // tuple, so the close command must repeat that same comment or it
    // silently fails to remove the comment-bearing rule (ticket 39's own
    // implementer flagged this; ticket 46 fixes it).
    assert!(
        close_command.contains("comment 'dalinar network access'"),
        "{close:#}"
    );

    let r = svc
        .post(
            "/api/setup/fixes",
            &json!({ "fixes": ["close_firewall_port"] }),
        )
        .await;
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
    assert_eq!(
        host.privileged_runs().last().unwrap().actions,
        vec![PrivilegedAction::ClosePort(FirewallRule {
            firewall: Firewall::Ufw,
            port
        })]
    );
    let (check, checks) = firewall_check(&svc).await;
    assert_eq!(check["status"], "pass", "{check:#}");
    assert!(fix(&checks, "close_firewall_port").is_none());
}

#[tokio::test]
async fn a_rule_the_user_made_is_never_offered_for_removal() {
    let host = FakeHostSystem::desktop();
    active(&host, &[Firewall::Ufw]);
    let svc = harness(&host).await;
    let port = svc.addr().port();
    host.update(|f| f.firewall.open_ports = vec![OpenPort::single(Firewall::Ufw, port, false)]);
    let (check, checks) = firewall_check(&svc).await;
    assert_eq!(check["status"], "pass", "{check:#}");
    assert!(fix(&checks, "close_firewall_port").is_none());
}
