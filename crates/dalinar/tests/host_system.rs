//! The real Host System adapter (22) and the privileged helper it runs.
//!
//! `SystemHost` reads a device tree, `/proc/self/status` and `/etc/group`
//! from a temp dir and runs stub `id` / `podman` / `systemctl` / `pkexec`
//! scripts, so nothing here needs root or touches the real Host. The stub
//! `pkexec` runs the real `packaging/arch/dalinar-host-setup` in its dry-run
//! mode, so the words the service sends are checked against the script.
//!
//! `real_host_checks` (ignored) prints what the wizard sees on this Host,
//! read-only: `cargo test -p dalinar --test host_system real_host -- --ignored --nocapture`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use dalinar::devices::DeviceProbe;
use dalinar::devices::sysfs::SysfsDeviceProbe;
use dalinar::setup::system::{SystemHost, ufw_open_ports};
use dalinar::setup::{
    BootUnit, DeviceNode, Firewall, FirewallFacts, FirewallRule, FixErrorKind, HostFacts,
    HostSystem, OpenPort, PodmanFact, PrivilegedAction,
};
use dalinar_testkit::TestHarness;
use serde_json::{Value, json};

/// Tests here write stub executables and run them. A fork in a parallel
/// test can briefly hold a just-written script open for writing, and then
/// running it fails with ETXTBSY ("Text file busy"). One test at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn helper() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/arch/dalinar-host-setup")
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dalinar-testkit/fixtures")
        .join(name)
}

/// A copy of Arch's stock `/etc/nftables.conf` (the main PC's, read-only).
fn stock_nftables_conf() -> PathBuf {
    fixture("arch-stock-nftables.conf")
}

fn own(flag: &str) -> String {
    let out = Command::new("id").arg(flag).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// One `card<N>` under a fake `/sys/class/drm`: the driver, and the GTT
/// total the amdgpu driver publishes (`None` = the attribute is absent).
fn drm_card(drm: &Path, name: &str, driver: &str, gtt: Option<u64>) {
    let dev = drm.join(name).join("device");
    std::fs::create_dir_all(&dev).unwrap();
    std::fs::write(
        dev.join("uevent"),
        format!("DRIVER={driver}\nPCI_SLOT_NAME=0000:03:00.0\n"),
    )
    .unwrap();
    if let Some(bytes) = gtt {
        std::fs::write(dev.join("mem_info_gtt_total"), format!("{bytes}\n")).unwrap();
    }
}

fn node_file(path: &Path, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"").unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// The desktop's GTT total, read live (`mem_info_gtt_total`, 2026-11-29).
const DESKTOP_GTT: u64 = 33_255_931_904;

/// A Host shaped like the desktop: `nameless` in `video` but not `render`,
/// `/dev/kfd` and `renderD*` 0666, `card*` 0660, lingering on, no unit.
struct Stubs {
    dir: tempfile::TempDir,
    host: SystemHost,
}

impl Stubs {
    fn desktop() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let dev = d.join("dev");
        node_file(&dev.join("kfd"), 0o666);
        node_file(&dev.join("dri/renderD129"), 0o666);
        node_file(&dev.join("dri/renderD128"), 0o666);
        node_file(&dev.join("dri/card1"), 0o660);
        node_file(&dev.join("dri/card0"), 0o660);
        // The files belong to the test runner; this "process" is someone
        // else whose groups don't include theirs, so the world bits decide.
        let gid = own("-g");
        std::fs::write(d.join("group"), format!("render:x:{gid}:\n")).unwrap();
        std::fs::write(
            d.join("status"),
            "Name:\tdalinar\nUid:\t4242\t4242\t4242\t4242\nGid:\t4242\t4242\t4242\t4242\nGroups:\t4243 4244\n",
        )
        .unwrap();
        std::fs::create_dir_all(d.join("linger")).unwrap();
        std::fs::write(d.join("linger/nameless"), b"").unwrap();
        // systemd's default for user services: 8 MiB (SPEC-C-10).
        std::fs::write(
            d.join("limits"),
            "Limit                     Soft Limit           Hard Limit           Units     \n\
             Max open files            1024                 524288               files     \n\
             Max locked memory         8388608              8388608              bytes     \n",
        )
        .unwrap();
        std::fs::copy(stock_nftables_conf(), d.join("nftables.conf")).unwrap();
        std::fs::create_dir_all(d.join("ufw")).unwrap();
        std::fs::copy(fixture("ufw-user.rules"), d.join("ufw/user.rules")).unwrap();
        let drm = d.join("drm");
        drm_card(&drm, "card0", "amdgpu", Some(DESKTOP_GTT));
        drm_card(&drm, "card1", "amdgpu", Some(DESKTOP_GTT));
        let host = SystemHost {
            drm: drm.clone(),
            nftables_conf: d.join("nftables.conf"),
            ufw_rules: vec![d.join("ufw/user.rules"), d.join("ufw/user6.rules")],
            dev,
            proc_status: d.join("status"),
            group_file: d.join("group"),
            linger_dir: d.join("linger"),
            proc_limits: d.join("limits"),
            id: script(
                d,
                "id",
                r#"case "$*" in
  -un) echo nameless ;;
  "-Gn nameless"|-Gn) echo "nameless wheel video" ;;
  *) exit 1 ;;
esac"#,
            ),
            podman: script(
                d,
                "podman",
                r#"case "$1" in
  --version) echo "podman version 6.2.0" ;;
  info) echo '{"host":{}}' ;;
esac"#,
            ),
            // As on the real desktop (2026-11-26): ufw is the active
            // firewall, nftables.service and firewalld aren't.
            systemctl: script(
                d,
                "systemctl",
                r#"case "$1" in
  is-active) printf 'inactive\ninactive\nactive\n'; exit 3 ;;
  *) echo not-found; exit 4 ;;
esac"#,
            ),
            pkexec: d.join("no-pkexec-here"),
            // Passes through to what follows `--`, like the real systemd-run
            // does with the transient unit's command line.
            systemd_run: script(
                d,
                "systemd-run",
                r#"while [ "$1" != "--" ]; do shift; done
shift
exec "$@""#,
            ),
        };
        Self { dir, host }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// A `pkexec` that records its arguments and runs the helper in its
    /// dry-run mode as the test runner, appending the commands it would run.
    fn dry_run_pkexec(&mut self) {
        let d = self.path().to_owned();
        self.host.pkexec = script(
            &d,
            "pkexec",
            &format!(
                r#"printf '%s\n' "$*" >> "{log}/pkexec-args"
PKEXEC_UID=$(id -u) DALINAR_HOST_SETUP_DRY_RUN=1 exec "$@" >> "{log}/commands""#,
                log = d.display()
            ),
        );
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path().join(name)).unwrap_or_default()
    }
}

fn node(path: &str, group: &str, mode: u32, accessible: bool) -> DeviceNode {
    DeviceNode {
        path: path.into(),
        group: group.into(),
        mode,
        accessible,
    }
}

#[tokio::test]
async fn reads_the_desktops_facts() {
    let _serial = SERIAL.lock().await;
    let stubs = Stubs::desktop();
    let facts = stubs.host.facts().await;
    let groups: Vec<String> = ["nameless", "wheel", "video"].map(String::from).into();
    assert_eq!(
        facts,
        HostFacts {
            user: "nameless".into(),
            podman: PodmanFact::Working {
                version: "6.2.0".into()
            },
            kfd: Some(node("/dev/kfd", "render", 0o666, true)),
            render_nodes: vec![
                node("/dev/dri/renderD128", "render", 0o666, true),
                node("/dev/dri/renderD129", "render", 0o666, true),
            ],
            card_nodes: vec![
                node("/dev/dri/card0", "render", 0o660, false),
                node("/dev/dri/card1", "render", 0o660, false),
            ],
            account_groups: groups.clone(),
            service_groups: groups,
            lingering: true,
            boot_unit: BootUnit::NotInstalled,
            memlock_limit_bytes: Some(8 * 1024 * 1024),
            gtt_total_bytes: Some(DESKTOP_GTT),
            firewall: FirewallFacts {
                active: Ok(vec![Firewall::Ufw]),
                // KDE Connect's TCP range from the real user.rules.
                open_ports: vec![OpenPort {
                    firewall: Firewall::Ufw,
                    first_port: 1714,
                    last_port: 1764,
                    by_dalinar: false,
                }],
                readable: vec![Firewall::Nftables, Firewall::Ufw],
            },
        }
    );
}

/// The GTT Host Check's reading (ticket 07): the smallest `mem_info_gtt_total`
/// of the amdgpu cards, read from `/sys/class/drm`. Other drivers are ignored.
#[tokio::test]
async fn the_gtt_limit_is_the_smallest_reading_of_an_amdgpu_card() {
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    let drm = tempfile::tempdir().unwrap();
    let gib = 1024 * 1024 * 1024;
    drm_card(drm.path(), "card0", "amdgpu", Some(64 * gib));
    drm_card(drm.path(), "card1", "amdgpu", Some(30 * gib));
    drm_card(drm.path(), "card2", "amdgpu", None);
    drm_card(drm.path(), "card3", "i915", Some(gib));
    drm_card(drm.path(), "card1-DP-1", "amdgpu", Some(gib));
    stubs.host.drm = drm.path().to_owned();
    assert_eq!(stubs.host.facts().await.gtt_total_bytes, Some(30 * gib));
}

#[tokio::test]
async fn no_amdgpu_card_gives_no_gtt_reading() {
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    let drm = tempfile::tempdir().unwrap();
    drm_card(drm.path(), "card0", "i915", Some(1024 * 1024 * 1024));
    stubs.host.drm = drm.path().to_owned();
    assert_eq!(stubs.host.facts().await.gtt_total_bytes, None);
}

#[tokio::test]
async fn a_node_is_open_to_its_group_and_to_its_owner() {
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    let gid = own("-g");
    let uid = own("-u");
    std::fs::write(
        stubs.path().join("status"),
        format!("Uid:\t4242\t4242\t4242\t4242\nGid:\t4242\t4242\t4242\t4242\nGroups:\t{gid}\n"),
    )
    .unwrap();
    let facts = stubs.host.facts().await;
    assert!(facts.card_nodes.iter().all(|n| n.accessible), "group bits");

    std::fs::write(
        stubs.path().join("status"),
        format!("Uid:\t{uid}\t{uid}\t{uid}\t{uid}\nGid:\t4242\t4242\t4242\t4242\nGroups:\t4243\n"),
    )
    .unwrap();
    std::fs::set_permissions(
        stubs.path().join("dev/kfd"),
        std::fs::Permissions::from_mode(0o066),
    )
    .unwrap();
    stubs.host.dev = stubs.path().join("dev");
    let facts = stubs.host.facts().await;
    assert!(
        !facts.kfd.unwrap().accessible,
        "owner bits win for the owner"
    );
}

#[tokio::test]
async fn missing_nodes_and_missing_podman() {
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    std::fs::remove_dir_all(stubs.path().join("dev")).unwrap();
    stubs.host.podman = stubs.path().join("no-podman");
    let facts = stubs.host.facts().await;
    assert_eq!(facts.kfd, None);
    assert!(facts.render_nodes.is_empty() && facts.card_nodes.is_empty());
    assert_eq!(facts.podman, PodmanFact::Missing);
}

#[tokio::test]
async fn podman_that_fails_reports_its_error() {
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    let d = stubs.path().to_owned();
    stubs.host.podman = script(
        &d,
        "podman",
        r#"case "$1" in
  --version) echo "podman version 6.2.0" ;;
  info) echo "Error: cannot find newuidmap" >&2; exit 125 ;;
esac"#,
    );
    let facts = stubs.host.facts().await;
    assert_eq!(
        facts.podman,
        PodmanFact::Broken {
            message: "Error: cannot find newuidmap".into()
        }
    );
}

#[tokio::test]
async fn the_boot_units_state_comes_from_systemctl() {
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    let d = stubs.path().to_owned();
    for (says, unit) in [
        ("echo enabled", BootUnit::Enabled),
        ("echo disabled; exit 1", BootUnit::Disabled),
        ("echo not-found; exit 4", BootUnit::NotInstalled),
        (
            "echo 'Failed to connect to bus: No medium found' >&2; exit 1",
            BootUnit::Unknown("Failed to connect to bus: No medium found".into()),
        ),
    ] {
        stubs.host.systemctl = script(&d, "systemctl", says);
        assert_eq!(stubs.host.facts().await.boot_unit, unit, "{says}");
    }
    std::fs::remove_file(d.join("linger/nameless")).unwrap();
    assert!(!stubs.host.facts().await.lingering);
}

#[tokio::test]
async fn the_active_firewall_comes_from_systemctl_is_active() {
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    let d = stubs.path().to_owned();
    for (says, active) in [
        ("inactive\ninactive\nactive", vec![Firewall::Ufw]),
        ("active\ninactive\ninactive", vec![Firewall::Nftables]),
        ("inactive\nactive\nunknown", vec![Firewall::Firewalld]),
        ("inactive\ninactive\ninactive", vec![]),
    ] {
        stubs.host.systemctl = script(
            &d,
            "systemctl",
            &format!(
                r#"[ "$1" = is-active ] || exit 4
printf '%s\n' "$*" > "{}/systemctl-args"
printf '{says}\n'; exit 3"#,
                d.display()
            ),
        );
        assert_eq!(
            stubs.host.facts().await.firewall.active,
            Ok(active),
            "{says}"
        );
        // The system manager (no --user), no root needed.
        assert_eq!(
            stubs.read("systemctl-args"),
            "is-active nftables.service firewalld.service ufw.service\n"
        );
    }
    stubs.host.systemctl = d.join("no-systemctl");
    assert!(stubs.host.facts().await.firewall.active.is_err());
}

#[tokio::test]
async fn nftables_conf_says_which_ports_it_lets_in_and_which_rule_is_dalinars() {
    let _serial = SERIAL.lock().await;
    let stubs = Stubs::desktop();
    let conf = stubs.path().join("nftables.conf");
    let nft_ports = |f: &HostFacts| -> Vec<OpenPort> {
        f.firewall
            .open_ports
            .iter()
            .filter(|p| p.firewall == Firewall::Nftables)
            .copied()
            .collect()
    };
    // Arch's stock ruleset: only `ssh`, by name.
    assert_eq!(nft_ports(&stubs.host.facts().await), vec![]);

    let stock = std::fs::read_to_string(&conf).unwrap();
    let edited = stock.replace(
        "    tcp dport ssh accept comment \"allow sshd\"\n",
        "    tcp dport ssh accept comment \"allow sshd\"\n\
         \x20   tcp dport { 80, 8000-8100 } accept\n\
         \x20   # dalinar begin: Network Access, port 8400\n\
         \x20   tcp dport 8400 ip saddr { 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16 } accept\n\
         \x20   tcp dport 8400 ip6 saddr { fe80::/10, fc00::/7 } accept\n\
         \x20   # dalinar end\n",
    );
    assert_ne!(edited, stock);
    std::fs::write(&conf, edited).unwrap();
    let facts = stubs.host.facts().await;
    let range = |a, b| OpenPort {
        firewall: Firewall::Nftables,
        first_port: a,
        last_port: b,
        by_dalinar: false,
    };
    assert_eq!(
        nft_ports(&facts),
        vec![
            range(80, 80),
            range(8000, 8100),
            OpenPort::single(Firewall::Nftables, 8400, true),
        ]
    );
    assert!(facts.firewall.readable.contains(&Firewall::Nftables));

    // A config this service can't read tells it nothing.
    std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o000)).unwrap();
    let facts = stubs.host.facts().await;
    if std::fs::read(&conf).is_err() {
        assert!(!facts.firewall.readable.contains(&Firewall::Nftables));
        assert_eq!(nft_ports(&facts), vec![]);
    }
}

#[tokio::test]
async fn ufw_rules_come_from_its_user_rules_files() {
    let _serial = SERIAL.lock().await;
    let stubs = Stubs::desktop();
    let ours = "### tuple ### allow tcp 8400 0.0.0.0/0 any 192.168.0.0/16 in \
                comment=64616c696e6172206e6574776f726b20616363657373\n\
                ### tuple ### deny tcp 9000 0.0.0.0/0 any 0.0.0.0/0 in\n\
                ### tuple ### allow tcp 8500 0.0.0.0/0 any 0.0.0.0/0 out\n";
    std::fs::write(
        stubs.path().join("ufw/user6.rules"),
        "### tuple ### allow any 8401 ::/0 any fe80::/10 in\n",
    )
    .unwrap();
    let rules = stubs.path().join("ufw/user.rules");
    let mut text = std::fs::read_to_string(&rules).unwrap();
    text = text.replace("### END RULES ###", &format!("{ours}### END RULES ###"));
    std::fs::write(&rules, text).unwrap();
    let ufw: Vec<OpenPort> = stubs
        .host
        .facts()
        .await
        .firewall
        .open_ports
        .into_iter()
        .filter(|p| p.firewall == Firewall::Ufw)
        .collect();
    assert_eq!(
        ufw,
        vec![
            OpenPort {
                firewall: Firewall::Ufw,
                first_port: 1714,
                last_port: 1764,
                by_dalinar: false,
            },
            OpenPort::single(Firewall::Ufw, 8400, true),
            OpenPort::single(Firewall::Ufw, 8401, false),
        ]
    );
}

/// The recorded `ufw-user.rules` fixture (plain KDE Connect rules, no
/// Dalinar rule) — the state the close path's verification must find:
/// nothing with the Dalinar comment survives. Then adds a comment-bearing
/// rule shaped exactly like the helper's `open-port` output and confirms
/// the parser (the same one the close path's verification would read)
/// does find it — so the detection the verification step relies on is
/// solid in both directions (ticket 46).
#[test]
fn the_ufw_user_rules_fixture_has_no_dalinar_rule_until_one_is_added() {
    let text = std::fs::read_to_string(fixture("ufw-user.rules")).unwrap();
    assert!(
        ufw_open_ports(&text).iter().all(|p| !p.by_dalinar),
        "the recorded fixture should start with no Dalinar rule"
    );

    // Shaped like the helper's `ufw allow from 192.168.0.0/16 to any
    // port 8400 proto tcp comment 'dalinar network access'`, as
    // `user.rules` records it (comment hex-encoded).
    let comment_hex: String = "dalinar network access"
        .bytes()
        .map(|b| format!("{b:02x}"))
        .collect();
    let with_rule = text.replace(
        "### END RULES ###",
        &format!(
            "### tuple ### allow tcp 8400 0.0.0.0/0 any 192.168.0.0/16 in \
             comment={comment_hex}\n\
             ### END RULES ###"
        ),
    );
    let open = ufw_open_ports(&with_rule);
    assert!(
        open.iter()
            .any(|p| p.by_dalinar && p.covers(8400) && p.firewall == Firewall::Ufw),
        "{open:#?}"
    );
}

#[tokio::test]
async fn enabling_the_boot_service_runs_systemctl_user_enable() {
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    let d = stubs.path().to_owned();
    stubs.host.systemctl = script(
        &d,
        "systemctl",
        &format!(r#"printf '%s\n' "$*" >> "{}/systemctl-args""#, d.display()),
    );
    stubs.host.enable_boot_service().await.unwrap();
    assert_eq!(
        stubs.read("systemctl-args"),
        "--user enable dalinar.service\n"
    );
}

#[tokio::test]
async fn one_pkexec_run_carries_every_action_to_the_helper() {
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    stubs.dry_run_pkexec();
    let actions = [
        PrivilegedAction::InstallPodman,
        PrivilegedAction::AddToGroup("video".into()),
        PrivilegedAction::AddToGroup("render".into()),
        PrivilegedAction::EnableLingering,
    ];
    stubs
        .host
        .run_privileged(&helper(), &actions)
        .await
        .unwrap();
    let user = own("-un");
    let args = stubs.read("pkexec-args");
    assert_eq!(args.lines().count(), 1, "one prompt: {args}");
    assert_eq!(
        args,
        format!(
            "{} install-podman add-group video add-group render enable-linger\n",
            helper().display()
        )
    );
    assert_eq!(
        stubs.read("commands"),
        format!(
            "pacman -S --needed --noconfirm podman\nusermod -aG video {user}\n\
             usermod -aG render {user}\nloginctl enable-linger {user}\n"
        )
    );
}

#[tokio::test]
async fn the_privileged_run_starts_in_its_own_transient_unit() {
    // SPEC-C-15 (ADR-0010): `pkexec`, the helper and the `pacman` it runs
    // must never be children of `dalinar.service`, and `pkexec` is named by
    // absolute path so nothing on `PATH` can stand in for it.
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    let d = stubs.path().to_owned();
    stubs.host.systemd_run = script(
        &d,
        "systemd-run",
        &format!(
            r#"printf '%s\n' "$*" >> "{}/systemd-run-args"
while [ "$1" != "--" ]; do shift; done
shift
exec "$@""#,
            d.display()
        ),
    );
    stubs.dry_run_pkexec();
    stubs
        .host
        .run_privileged(&helper(), &[PrivilegedAction::InstallPodman])
        .await
        .unwrap();
    let argv = stubs.read("systemd-run-args");
    for flag in [
        "--user",
        "--pipe",
        "--collect",
        "--unit=dalinar-setup-",
        "--",
    ] {
        assert!(argv.contains(flag), "{argv} missing {flag}");
    }
    assert!(
        argv.contains(&stubs.host.pkexec.display().to_string()),
        "{argv} must name pkexec by path"
    );
    assert!(stubs.host.pkexec.is_absolute());

    let real = SystemHost::default();
    assert_eq!(real.pkexec, PathBuf::from("/usr/bin/pkexec"));
    assert_eq!(real.systemd_run, PathBuf::from("/usr/bin/systemd-run"));
}

#[tokio::test]
async fn pkexecs_exit_codes_become_fix_errors() {
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    let d = stubs.path().to_owned();
    for (body, kind) in [
        ("exit 126", FixErrorKind::Cancelled),
        (
            "echo 'Error executing command as another user: No authentication agent found.' >&2; exit 127",
            FixErrorKind::NotAuthorized,
        ),
        (
            "echo 'usermod: group render does not exist' >&2; exit 6",
            FixErrorKind::Failed,
        ),
    ] {
        stubs.host.pkexec = script(&d, "pkexec", body);
        let err = stubs
            .host
            .run_privileged(&helper(), &[PrivilegedAction::EnableLingering])
            .await
            .unwrap_err();
        assert_eq!(err.kind, kind, "{body}: {err:?}");
    }
    assert!(
        stubs
            .host
            .run_privileged(&helper(), &[PrivilegedAction::EnableLingering])
            .await
            .unwrap_err()
            .message
            .contains("group render does not exist")
    );

    stubs.host.pkexec = d.join("no-pkexec");
    let err = stubs
        .host
        .run_privileged(&helper(), &[PrivilegedAction::EnableLingering])
        .await
        .unwrap_err();
    assert_eq!(err.kind, FixErrorKind::PkexecMissing);

    let err = stubs
        .host
        .run_privileged(&d.join("no-helper"), &[PrivilegedAction::EnableLingering])
        .await
        .unwrap_err();
    assert_eq!(err.kind, FixErrorKind::HelperMissing);
}

#[tokio::test]
async fn the_wizard_on_the_desktop_fixes_render_through_the_real_helper() {
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    stubs.dry_run_pkexec();
    let svc = TestHarness::builder()
        .host_system(stubs.host.clone())
        .config(|c| c.setup_helper = helper())
        .start()
        .await;
    let checks: Value = svc.get_json("/api/setup/checks").await;
    let render = checks["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "render_group")
        .unwrap();
    assert_eq!(render["status"], "warn");
    assert_eq!(render["code"], "group_missing");

    let _: Value = svc.post_json("/api/setup/fixes", &json!({})).await;
    assert_eq!(stubs.read("pkexec-args").lines().count(), 1);
    assert_eq!(
        stubs.read("commands"),
        format!("usermod -aG render {}\n", own("-un"))
    );
}

// ---- The helper on its own -------------------------------------------------

fn run_helper(args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(helper());
    cmd.args(args).env_remove("PKEXEC_UID");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn the_helper_refuses_anything_but_its_own_actions() {
    let _serial = SERIAL.blocking_lock();
    let uid = own("-u");
    let dry = [
        ("PKEXEC_UID", uid.as_str()),
        ("DALINAR_HOST_SETUP_DRY_RUN", "1"),
    ];
    for args in [
        vec![],
        vec!["add-group", "wheel"],
        vec!["add-group"],
        vec!["add-group", "render", "rm", "-rf"],
        vec!["usermod", "-aG", "wheel", "root"],
    ] {
        let (code, stdout, _) = run_helper(&args, &dry);
        assert_eq!(code, 2, "{args:?}");
        assert!(stdout.is_empty(), "{args:?} changed nothing: {stdout}");
    }
    // Not through pkexec, or for root's own account.
    let (code, _, err) = run_helper(&["enable-linger"], &[("DALINAR_HOST_SETUP_DRY_RUN", "1")]);
    assert_eq!(code, 2);
    assert!(err.contains("pkexec"), "{err}");
    let (code, ..) = run_helper(
        &["enable-linger"],
        &[("PKEXEC_UID", "0"), ("DALINAR_HOST_SETUP_DRY_RUN", "1")],
    );
    assert_eq!(code, 2);
    // Without dry run it must be root.
    let (code, stdout, err) = run_helper(&["enable-linger"], &[("PKEXEC_UID", uid.as_str())]);
    assert_eq!(code, 2);
    assert!(stdout.is_empty());
    assert!(err.contains("root"), "{err}");
}

#[tokio::test]
#[ignore = "reads the real Host (read-only): podman, /dev, groups, lingering, systemctl"]
async fn real_host_checks() {
    let _serial = SERIAL.lock().await;
    let facts = SystemHost::default().facts().await;
    println!("{facts:#?}");
    let devices = SysfsDeviceProbe::default().snapshot();
    // As if Network Access were on, on the usual port.
    let network = dalinar::setup::NetworkAccess {
        port: 8400,
        on: true,
    };
    let view = dalinar::setup::checks::evaluate(&facts, devices, network);
    println!("{}", serde_json::to_string_pretty(&view).unwrap());
}

// ---- The helper's firewall fix (39) ----------------------------------------

/// A stand-in `/etc` for the helper's dry run: a copy of Arch's stock
/// `nftables.conf` and an `nft` that logs its arguments and says yes.
struct FakeEtc {
    dir: tempfile::TempDir,
}

impl FakeEtc {
    fn arch_stock() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::copy(stock_nftables_conf(), dir.path().join("nftables.conf")).unwrap();
        std::fs::create_dir_all(dir.path().join("default")).unwrap();
        std::fs::write(dir.path().join("default/ufw"), "IPV6=yes\n").unwrap();
        let me = Self { dir };
        me.nft("exit 0");
        me
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// `nft` runs `body` after logging its arguments.
    fn nft(&self, body: &str) -> PathBuf {
        let d = self.path();
        script(
            d,
            "nft",
            &format!(
                r#"printf '%s\n' "$*" >> "{}/nft-args"
{body}"#,
                d.display()
            ),
        )
    }

    fn conf(&self) -> String {
        std::fs::read_to_string(self.path().join("nftables.conf")).unwrap()
    }

    fn nft_args(&self) -> String {
        std::fs::read_to_string(self.path().join("nft-args")).unwrap_or_default()
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let uid = own("-u");
        let etc = self.path().display().to_string();
        let nft = self.path().join("nft").display().to_string();
        run_helper(
            args,
            &[
                ("PKEXEC_UID", uid.as_str()),
                ("DALINAR_HOST_SETUP_DRY_RUN", "1"),
                ("DALINAR_HOST_SETUP_ETC", etc.as_str()),
                ("DALINAR_HOST_SETUP_NFT", nft.as_str()),
            ],
        )
    }
}

/// Arch's stock ruleset with Dalinar's block for port 8400: in `chain
/// input`, after the ssh rule and before the rate-limited reject (written
/// out by hand from the ticket, not by the helper's code).
const STOCK_WITH_8400: &str = r#"#!/usr/bin/nft -f
# vim:set ts=2 sw=2 et:

# IPv4/IPv6 Simple & Safe firewall ruleset.
# More examples in /usr/share/nftables/ and /usr/share/doc/nftables/examples/.

destroy table inet filter
table inet filter {
  chain input {
    type filter hook input priority filter
    policy drop

    ct state invalid drop comment "early drop of invalid connections"
    ct state {established, related} accept comment "allow tracked connections"
    iif lo accept comment "allow from loopback"
    meta l4proto { icmp, icmpv6 } accept comment "allow icmp"
    tcp dport ssh accept comment "allow sshd"
    # dalinar begin: Network Access (port 8400); remove with dalinar-host-setup close-port
    tcp dport 8400 ip saddr { 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16 } accept comment "dalinar network access"
    tcp dport 8400 ip6 saddr { fe80::/10, fc00::/7 } accept comment "dalinar network access"
    # dalinar end
    pkttype host limit rate 5/second counter reject with icmpx type admin-prohibited
    counter
  }
  chain forward {
    type filter hook forward priority filter
    policy drop
  }
}
"#;

#[test]
fn the_stock_fixture_is_archs_nftables_conf() {
    let stock = std::fs::read_to_string(stock_nftables_conf()).unwrap();
    assert!(stock.contains("destroy table inet filter"));
    assert!(stock.contains("tcp dport ssh accept"));
    assert_eq!(
        STOCK_WITH_8400.lines().count(),
        stock.lines().count() + 4,
        "the hand-written expectation is the stock file plus the block"
    );
}

#[test]
fn opening_the_port_in_nftables_adds_one_marked_block_to_chain_input() {
    let _serial = SERIAL.blocking_lock();
    let etc = FakeEtc::arch_stock();
    let stock = etc.conf();
    let (code, _, err) = etc.run(&["open-port", "nftables", "8400"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(etc.conf(), STOCK_WITH_8400);
    // The original is kept, the edit was validated before it was put in
    // place, then the ruleset was reloaded from the file.
    assert_eq!(
        std::fs::read_to_string(etc.path().join("nftables.conf.dalinar-backup")).unwrap(),
        stock
    );
    let conf = etc.path().join("nftables.conf").display().to_string();
    let args = etc.nft_args();
    let lines: Vec<&str> = args.lines().collect();
    assert_eq!(lines.len(), 2, "{args}");
    assert!(lines[0].starts_with("-c -f "), "{args}");
    assert_ne!(
        lines[0],
        format!("-c -f {conf}"),
        "checked before replacing"
    );
    assert_eq!(lines[1], format!("-f {conf}"));
    // What the service reads back is Dalinar's rule for that port.
    assert_eq!(
        dalinar::setup::system::nftables_open_ports(&etc.conf()),
        vec![OpenPort::single(Firewall::Nftables, 8400, true)]
    );
}

#[test]
fn opening_twice_changes_nothing_and_a_new_port_replaces_the_block() {
    let _serial = SERIAL.blocking_lock();
    let etc = FakeEtc::arch_stock();
    assert_eq!(etc.run(&["open-port", "nftables", "8400"]).0, 0);
    assert_eq!(etc.run(&["open-port", "nftables", "8400"]).0, 0);
    assert_eq!(etc.conf(), STOCK_WITH_8400, "idempotent");

    assert_eq!(etc.run(&["open-port", "nftables", "8401"]).0, 0);
    assert_eq!(etc.conf(), STOCK_WITH_8400.replace("8400", "8401"));
    assert_eq!(etc.conf().matches("# dalinar begin").count(), 1);
}

#[test]
fn closing_the_port_gives_back_the_stock_file() {
    let _serial = SERIAL.blocking_lock();
    let etc = FakeEtc::arch_stock();
    let stock = etc.conf();
    assert_eq!(etc.run(&["open-port", "nftables", "8400"]).0, 0);
    let (code, _, err) = etc.run(&["close-port", "nftables", "8400"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(etc.conf(), stock, "reversible, byte for byte");
    // Again: nothing to remove, still fine.
    assert_eq!(etc.run(&["close-port", "nftables", "8400"]).0, 0);
    assert_eq!(etc.conf(), stock);
}

#[test]
fn an_edit_nft_rejects_is_never_put_in_place() {
    let _serial = SERIAL.blocking_lock();
    let etc = FakeEtc::arch_stock();
    let stock = etc.conf();
    etc.nft(r#"[ "$1" = -c ] && { echo "Error: syntax error" >&2; exit 1; }; exit 0"#);
    let (code, _, err) = etc.run(&["open-port", "nftables", "8400"]);
    assert_ne!(code, 0);
    assert!(err.contains("unchanged"), "{err}");
    assert_eq!(etc.conf(), stock);
    assert_eq!(etc.nft_args().lines().count(), 1, "no reload");
    let leftovers: Vec<_> = std::fs::read_dir(etc.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("nftables.conf."))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn a_ruleset_without_an_input_chain_is_refused() {
    let _serial = SERIAL.blocking_lock();
    let etc = FakeEtc::arch_stock();
    let only_forward = "table inet filter {\n  chain forward {\n    type filter hook forward priority filter\n  }\n}\n";
    std::fs::write(etc.path().join("nftables.conf"), only_forward).unwrap();
    let (code, _, err) = etc.run(&["open-port", "nftables", "8400"]);
    assert_ne!(code, 0);
    assert!(err.contains("input"), "{err}");
    assert_eq!(etc.conf(), only_forward);
}

#[test]
fn an_ip_family_table_gets_only_the_ipv4_rule() {
    let _serial = SERIAL.blocking_lock();
    let etc = FakeEtc::arch_stock();
    std::fs::write(
        etc.path().join("nftables.conf"),
        "table ip filter {\n  chain input {\n    type filter hook input priority 0; policy drop;\n  }\n}\n",
    )
    .unwrap();
    assert_eq!(etc.run(&["open-port", "nftables", "8400"]).0, 0);
    let conf = etc.conf();
    assert!(
        conf.contains("tcp dport 8400 ip saddr { 10.0.0.0/8"),
        "{conf}"
    );
    assert!(!conf.contains("ip6 saddr"), "{conf}");
    // Before the chain's closing brace: there is no reject rule.
    assert!(conf.contains("    # dalinar end\n  }\n}\n"), "{conf}");
}

/// The edited stock file is a valid ruleset for the real `nft`, checked
/// and loaded inside a throwaway user + network namespace (no root, the
/// Host's firewall untouched). Skips where unprivileged namespaces are off.
#[test]
fn the_edited_stock_ruleset_is_valid_nft() {
    let _serial = SERIAL.blocking_lock();
    let ns_ok = Command::new("unshare")
        .args(["-rn", "nft", "-c", "-f"])
        .arg(stock_nftables_conf())
        .output()
        .is_ok_and(|o| o.status.success());
    if !ns_ok {
        eprintln!("skipped: no `unshare -rn nft` here");
        return;
    }
    let etc = FakeEtc::arch_stock();
    etc.nft(r#"exec unshare -rn nft "$@""#);
    let (code, _, err) = etc.run(&["open-port", "nftables", "8400"]);
    assert_eq!(code, 0, "real nft rejected it: {err}");
    assert_eq!(etc.conf(), STOCK_WITH_8400);
}

#[test]
fn ufw_and_firewalld_open_the_port_for_private_ranges_only() {
    let _serial = SERIAL.blocking_lock();
    let etc = FakeEtc::arch_stock();
    let (code, out, err) = etc.run(&["open-port", "ufw", "8400"]);
    assert_eq!(code, 0, "{err}");
    let expect = |verb: &str, extra: &str| -> String {
        [
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "fe80::/10",
            "fc00::/7",
        ]
        .map(|r| format!("ufw {verb}from {r} to any port 8400 proto tcp{extra}\n"))
        .concat()
    };
    assert_eq!(out, expect("allow ", " comment 'dalinar network access'"));
    let (code, out, _) = etc.run(&["close-port", "ufw", "8400"]);
    assert_eq!(code, 0);
    // The close commands repeat the comment (ufw matches a rule to
    // delete by its full tuple, comment included) and a verification
    // line follows, checking nothing with that comment is left.
    let mut lines = out.lines();
    for expected in expect("delete allow ", " comment 'dalinar network access'").lines() {
        assert_eq!(lines.next(), Some(expected), "{out}");
    }
    let verify = lines.next().expect("a verification line");
    assert!(verify.contains("ufw status numbered"), "{out}");
    assert!(verify.contains("dalinar network access"), "{out}");
    assert!(verify.contains("8400/tcp"), "{out}");
    assert_eq!(lines.next(), None, "{out}");

    // ufw with IPv6 off would refuse the IPv6 ranges.
    std::fs::write(etc.path().join("default/ufw"), "IPV6=no\n").unwrap();
    let (_, out, _) = etc.run(&["open-port", "ufw", "8400"]);
    assert_eq!(out.lines().count(), 3, "{out}");
    assert!(!out.contains("fe80"), "{out}");

    let (code, out, err) = etc.run(&["open-port", "firewalld", "8400"]);
    assert_eq!(code, 0, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 6, "{out}");
    assert_eq!(
        lines[0],
        r#"firewall-cmd --permanent '--add-rich-rule=rule family="ipv4" source address="10.0.0.0/8" port port="8400" protocol="tcp" accept'"#
    );
    assert!(
        lines[4].contains(r#"family="ipv6" source address="fc00::/7""#),
        "{out}"
    );
    assert_eq!(lines[5], "firewall-cmd --reload");
    let (_, out, _) = etc.run(&["close-port", "firewalld", "8400"]);
    assert!(
        out.starts_with("firewall-cmd --permanent '--remove-rich-rule=rule"),
        "{out}"
    );
    // Nothing touched nftables.conf.
    assert_eq!(etc.nft_args(), "");
}

#[test]
fn the_helper_refuses_bad_firewall_arguments() {
    let _serial = SERIAL.blocking_lock();
    let etc = FakeEtc::arch_stock();
    let stock = etc.conf();
    for args in [
        vec!["open-port"],
        vec!["open-port", "ufw"],
        vec!["open-port", "iptables", "8400"],
        vec!["open-port", "ufw", "0"],
        vec!["open-port", "ufw", "65536"],
        vec!["open-port", "ufw", "08400"],
        vec!["open-port", "ufw", "84a0"],
        vec!["open-port", "ufw", "8400;id"],
        vec!["open-port", "ufw", "-1"],
        vec!["close-port", "nftables", ""],
        vec!["open-port", "nftables", "8400", "rm"],
        // A bad action after a good one: nothing at all is done.
        vec!["open-port", "nftables", "8400", "close-port", "pf", "8400"],
    ] {
        let (code, out, _) = etc.run(&args);
        assert_eq!(code, 2, "{args:?}");
        assert!(out.is_empty(), "{args:?} printed {out}");
        assert_eq!(etc.conf(), stock, "{args:?}");
        assert_eq!(etc.nft_args(), "", "{args:?}");
    }
    // The ETC / NFT stand-ins are for the dry run only.
    let uid = own("-u");
    let fake = etc.path().display().to_string();
    let (code, _, err) = run_helper(
        &["open-port", "nftables", "8400"],
        &[
            ("PKEXEC_UID", uid.as_str()),
            ("DALINAR_HOST_SETUP_ETC", fake.as_str()),
        ],
    );
    assert_eq!(code, 2);
    assert!(err.contains("root"), "{err}");
}

#[tokio::test]
async fn the_service_sends_the_firewall_fix_to_the_helper_as_its_words() {
    let _serial = SERIAL.lock().await;
    let mut stubs = Stubs::desktop();
    stubs.dry_run_pkexec();
    let rule = FirewallRule {
        firewall: Firewall::Ufw,
        port: 8400,
    };
    stubs
        .host
        .run_privileged(&helper(), &[PrivilegedAction::OpenPort(rule)])
        .await
        .unwrap();
    assert_eq!(
        stubs.read("pkexec-args"),
        format!("{} open-port ufw 8400\n", helper().display())
    );
    assert!(
        stubs
            .read("commands")
            .starts_with("ufw allow from 10.0.0.0/8 to any port 8400 proto tcp"),
        "{}",
        stubs.read("commands")
    );
}
