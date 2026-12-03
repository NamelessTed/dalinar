//! `packaging/arch/install.sh`: the one command that installs (or upgrades)
//! Dalinar on another PC from the package next to it, plus ticket 04's
//! bootstrap mode: a clone of the Release Repo (no package anywhere) fetches
//! `latest` from a stubbed Release Location, verifies against a stub key with
//! the real minisign, and installs only the verified file.
//!
//! The script runs for real, with `sudo`, `pacman`, `loginctl`,
//! `systemctl` and `id` replaced by stubs on `PATH` that log their
//! arguments, and `DALINAR_ETC_DIR` + `DALINAR_EXAMPLE_DIR` (the script's
//! test seams) pointed at temp folders, so nothing on this Host is touched.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use dalinar_release::sign::ReleaseSigner;
use dalinar_testkit::fakes::releases::{
    package_bytes, package_name, release_signer, stranger_signer,
};

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/arch/install.sh")
}

fn fetch_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/arch/fetch-from-release-repo.sh")
}

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/arch/self-update.toml.example")
}

/// A folder like the USB stick's: `install.sh` and some packages. A clone
/// of the Release Repo is the same shape with no packages (ticket 04).
struct Stick {
    dir: tempfile::TempDir,
    stubs: PathBuf,
    log: PathBuf,
    /// Stands in for the root-owned `/etc/dalinar`.
    etc: PathBuf,
    /// Stands in for `/usr/share/doc/dalinar`.
    doc: PathBuf,
}

/// How the stubbed Host looks before the script runs.
#[derive(Default, Clone, Copy)]
struct HostState {
    root: bool,
    installed: bool,
    lingering: bool,
    enabled: bool,
    /// `/etc/dalinar/self-update.toml` already exists (not a fresh install).
    config: bool,
}

impl Stick {
    fn new(packages: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let stick = dir.path().join("stick");
        std::fs::create_dir(&stick).unwrap();
        std::fs::copy(script(), stick.join("install.sh")).unwrap();
        // Ticket 04: bootstrap mode runs fetch-from-release-repo.sh from
        // next to the script, exactly as the Release Repo clone has it.
        std::fs::copy(fetch_script(), stick.join("fetch-from-release-repo.sh")).unwrap();
        for p in packages {
            std::fs::write(stick.join(p), b"not really a package").unwrap();
        }
        let stubs = dir.path().join("bin");
        std::fs::create_dir(&stubs).unwrap();
        let log = dir.path().join("calls.log");
        let etc = dir.path().join("etc-dalinar");
        let doc = dir.path().join("doc-dalinar");
        std::fs::create_dir(&doc).unwrap();
        std::fs::copy(example(), doc.join("self-update.toml.example")).unwrap();
        Self {
            dir,
            stubs,
            log,
            etc,
            doc,
        }
    }

    fn stick(&self) -> PathBuf {
        self.dir.path().join("stick")
    }

    /// Overwrite `name` (already created by `Stick::new`) with real bytes
    /// and a valid `.minisig` for exactly that file name, signed by
    /// `signer` (ticket 53: local mode verifies against this).
    fn sign(&self, name: &str, signer: &ReleaseSigner) {
        sign_at(&self.stick().join(name), signer);
    }

    fn stub(&self, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = self.stubs.join(name);
        std::fs::write(
            &path,
            format!(
                "#!/usr/bin/env bash\necho \"{name} $*\" >> \"{}\"\n{body}\n",
                self.log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn run(&self, host: HostState, args: &[&str], cwd: &Path) -> Output {
        self.run_env(host, args, cwd, &[])
    }

    /// Same, with extra environment (the bootstrap seams
    /// `DALINAR_RELEASE_LOCATION`, `DALINAR_RELEASE_KEY`, `DALINAR_MINISIGN`).
    fn run_env(
        &self,
        host: HostState,
        args: &[&str],
        cwd: &Path,
        extra: &[(&str, String)],
    ) -> Output {
        let yes_no = |b: bool| if b { "yes" } else { "no" };
        self.stub("id", if host.root { "echo 0" } else { "echo 1000" });
        self.stub("sudo", "exec \"$@\"");
        self.stub("install", "exec /usr/bin/install \"$@\"");
        // The `-S` case stands in for `pacman -S minisign` on a machine that
        // has none: the "install" puts a working minisign on the stub PATH.
        self.stub(
            "pacman",
            &format!(
                "case \"$1\" in -Q) [ {} = yes ] && echo 'dalinar 0.1.0.r300.gaaaaaaa-1' && exit 0; exit 1;; -S) [ -x /usr/bin/minisign ] && cp /usr/bin/minisign '{}/minisign-stub' && exit 0; exit 1;; esac",
                yes_no(host.installed),
                self.stubs.display()
            ),
        );
        self.stub(
            "loginctl",
            &format!(
                "case \"$1\" in show-user) echo 'Linger={}';; esac",
                yes_no(host.lingering)
            ),
        );
        self.stub(
            "systemctl",
            &format!(
                "case \"$*\" in *is-enabled*) [ {} = yes ] && echo enabled && exit 0; echo disabled; exit 1;; esac",
                yes_no(host.enabled)
            ),
        );
        if host.config {
            std::fs::create_dir_all(&self.etc).unwrap();
            std::fs::write(self.etc.join("self-update.toml"), "the Host's own config\n").unwrap();
        }
        let path = format!(
            "{}:{}",
            self.stubs.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = Command::new("bash");
        cmd.arg(self.stick().join("install.sh"))
            .args(args)
            .current_dir(cwd)
            .env("PATH", path)
            .env("USER", "alice")
            .env("DALINAR_ETC_DIR", &self.etc)
            .env("DALINAR_EXAMPLE_DIR", &self.doc);
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd.output().expect("bash runs the script")
    }

    /// The stubbed commands the script ran, in order.
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.starts_with("id "))
            .map(str::to_owned)
            .collect()
    }

    /// The calls that change the Host (queries left out).
    fn changes(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|c| {
                !(c.starts_with("pacman -Q")
                    || c.starts_with("loginctl show-user")
                    || c.contains("is-enabled"))
            })
            .collect()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// Write real bytes at `path` and a sibling `<path>.minisig` signed by
/// `signer` for exactly `path`'s file name (ticket 53's local-mode seam).
fn sign_at(path: &Path, signer: &ReleaseSigner) {
    let name = path.file_name().unwrap().to_str().unwrap().to_owned();
    let bytes = format!("dalinar package bytes for {name}\n").into_bytes();
    std::fs::write(path, &bytes).unwrap();
    std::fs::write(
        format!("{}.minisig", path.display()),
        signer.sign(&name, &bytes),
    )
    .unwrap();
}

/// `DALINAR_RELEASE_KEY` pointed at the test signer, the same seam
/// bootstrap mode's tests use, so local-mode verification runs for real.
fn local_env(signer: &ReleaseSigner) -> Vec<(&'static str, String)> {
    vec![("DALINAR_RELEASE_KEY", signer.public_key())]
}

const OLD: &str = "dalinar-0.1.0.r99.g1111111-1-x86_64.pkg.tar.zst";
const NEW: &str = "dalinar-0.1.0.r356.g568828a-1-x86_64.pkg.tar.zst";

#[test]
fn a_first_install_installs_the_newest_package_lingers_and_starts_the_service() {
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    let stick = Stick::new(&[
        OLD,
        NEW,
        "dalinar-debug-0.1.0.r400.g2222222-1-x86_64.pkg.tar.zst",
    ]);
    let signer = release_signer();
    stick.sign(OLD, &signer);
    stick.sign(NEW, &signer);
    // Run from elsewhere: "its folder" is the script's, not the cwd.
    let out = stick.run_env(
        HostState::default(),
        &[],
        stick.dir.path(),
        &local_env(&signer),
    );
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let pkg = stick.stick().join(NEW);
    let cfg = stick.etc.join("self-update.toml");
    let ex = stick.doc.join("self-update.toml.example");
    assert_eq!(
        stick.changes(),
        [
            format!("sudo pacman -U {}", pkg.display()),
            format!("pacman -U {}", pkg.display()),
            format!("sudo install -d -m755 {}", stick.etc.display()),
            format!("install -d -m755 {}", stick.etc.display()),
            format!("sudo install -m644 {} {}", ex.display(), cfg.display()),
            format!("install -m644 {} {}", ex.display(), cfg.display()),
            "loginctl enable-linger".to_owned(),
            "systemctl --user enable --now dalinar.service".to_owned(),
        ]
    );
    // The fresh install ends with self-update configured (ticket 02):
    // the canonical example, copied, mode 644.
    assert_eq!(
        std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777,
        0o644
    );
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        std::fs::read_to_string(example()).unwrap()
    );
    assert!(
        stdout(&out).contains("http://127.0.0.1:8400/"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn an_upgrade_only_installs_the_package() {
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    let stick = Stick::new(&[NEW]);
    let signer = release_signer();
    stick.sign(NEW, &signer);
    let host = HostState {
        installed: true,
        lingering: true,
        enabled: true,
        config: true,
        ..HostState::default()
    };
    let out = stick.run_env(host, &[], &stick.stick(), &local_env(&signer));
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let pkg = stick.stick().join(NEW);
    assert_eq!(
        stick.changes(),
        [
            format!("sudo pacman -U {}", pkg.display()),
            format!("pacman -U {}", pkg.display()),
        ]
    );
    // The Host's own config is left exactly as it was.
    assert_eq!(
        std::fs::read_to_string(stick.etc.join("self-update.toml")).unwrap(),
        "the Host's own config\n"
    );
    assert!(stdout(&out).contains("http://127.0.0.1:8400/"));
}

#[test]
fn a_re_run_finishes_only_the_steps_still_missing() {
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    // Installed and lingering, but the service was never enabled.
    let stick = Stick::new(&[NEW]);
    let signer = release_signer();
    stick.sign(NEW, &signer);
    let host = HostState {
        installed: true,
        lingering: true,
        config: true,
        ..HostState::default()
    };
    let out = stick.run_env(host, &[], &stick.stick(), &local_env(&signer));
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let changes = stick.changes();
    assert_eq!(changes.len(), 3, "{changes:?}");
    assert_eq!(changes[2], "systemctl --user enable --now dalinar.service");
}

#[test]
fn it_refuses_to_run_as_root() {
    let stick = Stick::new(&[NEW]);
    let host = HostState {
        root: true,
        ..HostState::default()
    };
    let out = stick.run(host, &[], &stick.stick());
    assert!(!out.status.success());
    assert!(stderr(&out).contains("not as root"), "{}", stderr(&out));
    assert_eq!(stick.changes(), Vec::<String>::new());
}

#[test]
fn a_folder_without_a_package_is_an_error() {
    // A named folder is the stick/USB path: a folder without a package is
    // an error, not a bootstrap. Bootstrap mode is the no-argument path
    // (the tests below), and it only starts when nothing is named.
    let stick = Stick::new(&["dalinar-debug-0.1.0.r400.g2222222-1-x86_64.pkg.tar.zst"]);
    let out = stick.run(
        HostState::default(),
        &[stick.stick().to_str().unwrap()],
        stick.dir.path(),
    );
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("no dalinar-*.pkg.tar.zst"),
        "{}",
        stderr(&out)
    );
    assert_eq!(stick.changes(), Vec::<String>::new());
}

#[test]
fn a_package_or_folder_can_be_named() {
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    // As installed in /usr/share/dalinar/, the script has no package next
    // to it: name the folder (or the file).
    let stick = Stick::new(&[OLD]);
    let elsewhere = tempfile::tempdir().unwrap();
    let signer = release_signer();
    sign_at(&elsewhere.path().join(NEW), &signer);
    let out = stick.run_env(
        HostState::default(),
        &[elsewhere.path().to_str().unwrap()],
        &stick.stick(),
        &local_env(&signer),
    );
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert_eq!(
        stick.changes()[0],
        format!("sudo pacman -U {}", elsewhere.path().join(NEW).display())
    );
}

// ------------------------------------------------------------ local-mode signature verification (ticket 53)

#[test]
fn a_named_package_without_a_signature_is_refused() {
    // The stick/upgrade path has no .minisig next to the package: refuse,
    // same refusal discipline as bootstrap, and install nothing.
    let stick = Stick::new(&[NEW]);
    let pkg = stick.stick().join(NEW);
    let out = stick.run(
        HostState::default(),
        &[pkg.to_str().unwrap()],
        &stick.stick(),
    );
    assert!(!out.status.success());
    let text = format!("{}{}", stdout(&out), stderr(&out));
    assert!(text.contains("no signature file"), "{text}");
    assert!(text.contains("nothing was installed"), "{text}");
    assert_eq!(stick.changes(), Vec::<String>::new());
}

#[test]
fn a_package_signed_by_a_different_key_is_refused() {
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    let stick = Stick::new(&[NEW]);
    let signer = release_signer();
    stick.sign(NEW, &stranger_signer());
    let pkg = stick.stick().join(NEW);
    let out = stick.run_env(
        HostState::default(),
        &[pkg.to_str().unwrap()],
        &stick.stick(),
        &local_env(&signer),
    );
    assert!(!out.status.success());
    let text = format!("{}{}", stdout(&out), stderr(&out));
    assert!(text.contains("signature verification failed"), "{text}");
    assert!(text.contains("nothing was installed"), "{text}");
    assert_eq!(stick.changes(), Vec::<String>::new());
}

#[test]
fn a_valid_signed_package_installs() {
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    let stick = Stick::new(&[NEW]);
    let signer = release_signer();
    stick.sign(NEW, &signer);
    let pkg = stick.stick().join(NEW);
    let out = stick.run_env(
        HostState::default(),
        &[pkg.to_str().unwrap()],
        &stick.stick(),
        &local_env(&signer),
    );
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let text = format!("{}{}", stdout(&out), stderr(&out));
    assert!(
        text.contains(&format!("Verified by the release key: {NEW}")),
        "{text}"
    );
    assert_eq!(
        stick.changes()[0],
        format!("sudo pacman -U {}", pkg.display())
    );
}

#[test]
fn the_stick_folder_with_extra_files_still_picks_and_verifies_the_right_package() {
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    let stick = Stick::new(&[
        OLD,
        NEW,
        "dalinar-debug-0.1.0.r400.g2222222-1-x86_64.pkg.tar.zst",
    ]);
    std::fs::write(stick.stick().join("README.md"), b"stick notes").unwrap();
    let signer = release_signer();
    stick.sign(OLD, &signer);
    stick.sign(NEW, &signer);
    let out = stick.run_env(
        HostState::default(),
        &[stick.stick().to_str().unwrap()],
        stick.dir.path(),
        &local_env(&signer),
    );
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let text = format!("{}{}", stdout(&out), stderr(&out));
    assert!(
        text.contains(&format!("Verified by the release key: {NEW}")),
        "{text}"
    );
    let pkg = stick.stick().join(NEW);
    assert_eq!(
        stick.changes()[0],
        format!("sudo pacman -U {}", pkg.display())
    );
}

// ---------------------------------------------------------------- bootstrap (ticket 04)
//
// A Release Repo clone is a stick with no packages. The stub Release
// Location is a local HTTP server serving `latest`, the package and its
// `.minisig`; `DALINAR_RELEASE_KEY` stands in for the embedded release key.
// The real minisign verifies the test key's signatures — the same format the
// NAS signs with (`signature.rs` is built on it), so the suite exercises the
// genuine verification path against a stubbed delivery.

fn minisign_available() -> bool {
    Command::new("bash")
        .arg("-c")
        .arg("command -v minisign >/dev/null")
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Stub Release Location: files served at `/releases/<name>`, clean 404 for
/// anything else. Returns the base URL, ending in `/` as a Release Location
/// must.
fn stub_location(files: Vec<(String, Vec<u8>)>) -> String {
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let files: HashMap<String, Vec<u8>> = files.into_iter().collect();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        req.extend_from_slice(&buf[..n]);
                        if req.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            let path = String::from_utf8_lossy(&req)
                .split_whitespace()
                .nth(1)
                .unwrap_or("")
                .to_owned();
            let name = path.strip_prefix("/releases/").unwrap_or("");
            match files.get(name) {
                Some(b) => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        b.len()
                    );
                    let _ = stream
                        .write_all(head.as_bytes())
                        .and_then(|_| stream.write_all(b));
                }
                None => {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            }
        }
    });
    format!("http://{addr}/releases/")
}

/// A release as the Release Repo stores it: `latest` names the package,
/// then the package, then `.minisig` signed by `signer` for that file name.
fn release_files(version: &str, signer: &ReleaseSigner) -> Vec<(String, Vec<u8>)> {
    let name = package_name(version);
    let bytes = package_bytes(version);
    let sig = signer.sign(&name, &bytes);
    vec![
        ("latest".to_owned(), format!("{name}\n").into_bytes()),
        (name, bytes),
        (
            format!("{}.minisig", package_name(version)),
            sig.into_bytes(),
        ),
    ]
}

fn bootstrap_env(base: String, key: String) -> Vec<(&'static str, String)> {
    vec![
        ("DALINAR_RELEASE_LOCATION", base),
        ("DALINAR_RELEASE_KEY", key),
    ]
}

/// A bootstrap refusal: the script fails, nothing installs, nothing enables,
/// no config is written, and the message names the reason.
fn assert_refused(stick: &Stick, out: &Output, needles: &[&str], why: &str) {
    let text = format!("{}{}", stdout(out), stderr(out));
    assert!(
        !out.status.success(),
        "{why}: the script must refuse\n{text}"
    );
    for c in stick.changes() {
        assert!(
            !c.contains("pacman -U"),
            "{why}: nothing installs, saw '{c}'\n{text}"
        );
        assert!(
            !c.contains("enable"),
            "{why}: nothing enabled, saw '{c}'\n{text}"
        );
        assert!(
            !c.contains("install -m644"),
            "{why}: no config write, saw '{c}'\n{text}"
        );
    }
    assert!(
        !stick.etc.join("self-update.toml").exists(),
        "{why}: no config file"
    );
    assert!(
        text.contains("bootstrap refused"),
        "{why}: expected 'bootstrap refused'\n{text}"
    );
    for needle in needles {
        assert!(text.contains(needle), "{why}: expected '{needle}'\n{text}");
    }
}

#[test]
fn bootstrap_installs_the_signed_latest_and_configures_the_host() {
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    let base = stub_location(release_files("0.2.0-1", &release_signer()));
    let stick = Stick::new(&[]);
    let out = stick.run_env(
        HostState::default(),
        &[],
        stick.dir.path(),
        &bootstrap_env(base, release_signer().public_key()),
    );
    let text = format!("{}{}", stdout(&out), stderr(&out));
    assert!(out.status.success(), "{text}");
    let name = package_name("0.2.0-1");
    let changes = stick.changes();
    assert_eq!(changes.len(), 8, "{changes:?}");
    assert!(
        changes[0].starts_with("sudo pacman -U ") && changes[0].ends_with(&format!("/{name}")),
        "{changes:?}"
    );
    assert_eq!(changes[6], "loginctl enable-linger");
    assert_eq!(changes[7], "systemctl --user enable --now dalinar.service");
    // The verified install ends self-update configured (ticket 02): the
    // canonical example copied, mode 644.
    let cfg = stick.etc.join("self-update.toml");
    assert_eq!(
        std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777,
        0o644
    );
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        std::fs::read_to_string(example()).unwrap()
    );
    assert!(text.contains("signature OK for"), "{text}");
    assert!(
        text.contains("trusted comment binds the signature"),
        "{text}"
    );
    assert!(
        text.contains(&format!("==> Verified by the release key: {name}")),
        "{text}"
    );
    assert!(
        stdout(&out).contains("http://127.0.0.1:8400/"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn bootstrap_installs_minisign_first_when_the_machine_has_none() {
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    let base = stub_location(release_files("0.2.0-1", &release_signer()));
    let mut env = bootstrap_env(base, release_signer().public_key());
    // The seam names a command that does not exist yet, as on a brand-new
    // machine; the stubbed `pacman -S` installs a working minisign under it.
    env.push(("DALINAR_MINISIGN", "minisign-stub".to_owned()));
    let stick = Stick::new(&[]);
    let out = stick.run_env(HostState::default(), &[], stick.dir.path(), &env);
    let text = format!("{}{}", stdout(&out), stderr(&out));
    assert!(out.status.success(), "{text}");
    let changes = stick.changes();
    assert_eq!(changes.len(), 10, "{changes:?}");
    assert_eq!(changes[0], "sudo pacman -S --needed --noconfirm minisign");
    assert_eq!(changes[1], "pacman -S --needed --noconfirm minisign");
    assert!(changes[2].starts_with("sudo pacman -U "), "{changes:?}");
    assert_eq!(changes[9], "systemctl --user enable --now dalinar.service");
}

#[test]
fn bootstrap_refuses_a_signature_that_does_not_verify() {
    // The .minisig was signed over bytes other than what is served.
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    let name = package_name("0.2.0-1");
    let mut files = release_files("0.2.0-1", &release_signer());
    files[2].1 = release_signer()
        .sign(&name, &package_bytes("0.9.9-9"))
        .into_bytes();
    let stick = Stick::new(&[]);
    let out = stick.run_env(
        HostState::default(),
        &[],
        stick.dir.path(),
        &bootstrap_env(stub_location(files), release_signer().public_key()),
    );
    assert_refused(
        &stick,
        &out,
        &[
            "Signature verification failed",
            "SIGNATURE VERIFICATION FAILED",
        ],
        "a package whose signature does not verify",
    );
}

#[test]
fn bootstrap_refuses_a_minisig_signed_by_a_different_key() {
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    let stick = Stick::new(&[]);
    let out = stick.run_env(
        HostState::default(),
        &[],
        stick.dir.path(),
        &bootstrap_env(
            stub_location(release_files("0.2.0-1", &stranger_signer())),
            release_signer().public_key(),
        ),
    );
    assert_refused(
        &stick,
        &out,
        &["key id", "SIGNATURE VERIFICATION FAILED"],
        "a .minisig made by a stranger key",
    );
}

#[test]
fn bootstrap_refuses_a_package_renamed_from_a_signed_one() {
    // The bytes and .minisig are the signed release's; `latest` names them
    // under a new name. minisign passes (same bytes), the trusted comment
    // check must refuse: a signature cannot be moved onto a renamed file.
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    let signed = package_name("0.2.0-1");
    let renamed = package_name("0.3.0-1");
    let mut files = release_files("0.2.0-1", &release_signer());
    files[0].1 = format!("{renamed}\n").into_bytes();
    files[1].0 = renamed.clone();
    files[2].0 = format!("{renamed}.minisig");
    let stick = Stick::new(&[]);
    let out = stick.run_env(
        HostState::default(),
        &[],
        stick.dir.path(),
        &bootstrap_env(stub_location(files), release_signer().public_key()),
    );
    assert_refused(
        &stick,
        &out,
        &[&format!("file:{signed}"), "renamed package cannot install"],
        "a package renamed from a signed one",
    );
}

#[test]
fn bootstrap_refuses_a_truncated_download() {
    // Half the package bytes arrive; the pre-hashed signature cannot match.
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    let mut files = release_files("0.2.0-1", &release_signer());
    let half = files[1].1.len() / 2;
    files[1].1.truncate(half);
    let stick = Stick::new(&[]);
    let out = stick.run_env(
        HostState::default(),
        &[],
        stick.dir.path(),
        &bootstrap_env(stub_location(files), release_signer().public_key()),
    );
    assert_refused(
        &stick,
        &out,
        &[
            "Signature verification failed",
            "SIGNATURE VERIFICATION FAILED",
        ],
        "a truncated download",
    );
}

#[test]
fn bootstrap_refuses_when_latest_names_a_missing_package() {
    let files = vec![(
        "latest".to_owned(),
        format!("{}\n", package_name("0.2.0-1")).into_bytes(),
    )];
    let stick = Stick::new(&[]);
    let out = stick.run_env(
        HostState::default(),
        &[],
        stick.dir.path(),
        &bootstrap_env(stub_location(files), release_signer().public_key()),
    );
    assert_refused(
        &stick,
        &out,
        &["HTTP 404 fetching"],
        "latest naming a package that is not in the Release Repo",
    );
}

#[test]
fn bootstrap_never_touches_an_existing_self_update_config() {
    if !minisign_available() {
        eprintln!("skipping: this machine has no minisign (the suite verifies for real)");
        return;
    }
    let stick = Stick::new(&[]);
    let host = HostState {
        config: true,
        ..HostState::default()
    };
    let out = stick.run_env(
        host,
        &[],
        stick.dir.path(),
        &bootstrap_env(
            stub_location(release_files("0.2.0-1", &release_signer())),
            release_signer().public_key(),
        ),
    );
    let text = format!("{}{}", stdout(&out), stderr(&out));
    assert!(out.status.success(), "{text}");
    assert_eq!(
        std::fs::read_to_string(stick.etc.join("self-update.toml")).unwrap(),
        "the Host's own config\n"
    );
    // Install, linger, enable — and no config write.
    let changes = stick.changes();
    assert_eq!(changes.len(), 4, "{changes:?}");
    assert!(changes[0].starts_with("sudo pacman -U "), "{changes:?}");
    assert_eq!(changes[2], "loginctl enable-linger");
    assert_eq!(changes[3], "systemctl --user enable --now dalinar.service");
    assert!(!text.contains("Setting up self-update"), "{text}");
}

#[test]
fn bootstrap_refuses_to_run_as_root() {
    let stick = Stick::new(&[]);
    let host = HostState {
        root: true,
        ..HostState::default()
    };
    let out = stick.run_env(
        host,
        &[],
        stick.dir.path(),
        &bootstrap_env(
            stub_location(release_files("0.2.0-1", &release_signer())),
            release_signer().public_key(),
        ),
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("not as root"), "{}", stderr(&out));
    assert_eq!(stick.changes(), Vec::<String>::new());
}

#[test]
fn bootstrap_ships_the_canonical_release_location_and_key() {
    // A brand-new machine carries nothing: install.sh embeds the canonical
    // Release Location and release public key, the same as ticket 02's config.
    let text = std::fs::read_to_string(script()).unwrap();
    assert!(
        text.contains(
            "https://raw.githubusercontent.com/NamelessTed/dalinar-releases/main/releases/"
        ),
        "install.sh must embed the canonical Release Location"
    );
    let key = std::fs::read_to_string(example())
        .unwrap()
        .lines()
        .find(|l| l.starts_with("public_key = \""))
        .unwrap()
        .split('"')
        .nth(1)
        .unwrap()
        .to_owned();
    assert!(
        text.contains(&key),
        "install.sh must embed the release public key ({key})"
    );
}
