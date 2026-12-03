//! `packaging/public-mirror.sh`: the fresh-history public export script
//! (ticket public-source-mirror/01). Exercises only the script's own logic
//! — allow-list copy, deny-list never-copied, the one content fix to the
//! live-library fixture, and the confirmation gate before the force-push —
//! with `git` replaced by a stub on `PATH` that logs its arguments,
//! mirroring `publish_from_desktop_script.rs`'s stubbing approach. The real
//! end-to-end run (an actual push to the real public GitHub remote) is not
//! automatable and stays a human-verified step (see the ticket).

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/public-mirror.sh")
}

const FIXTURE_REL: &str = "crates/dalinar-testkit/fixtures/live-library-2026-11-26.json";

struct Mirror {
    dir: tempfile::TempDir,
    stubs: PathBuf,
    log: PathBuf,
    repo: PathBuf,
}

impl Mirror {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let stubs = dir.path().join("bin");
        std::fs::create_dir(&stubs).unwrap();
        let log = dir.path().join("git-calls.log");
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        Self {
            dir,
            stubs,
            log,
            repo,
        }
    }

    fn stub(&self, name: &str, exit_code: i32) {
        let path = self.stubs.join(name);
        std::fs::write(
            &path,
            format!(
                "#!/usr/bin/env bash\necho \"{name} $*\" >> \"{}\"\nexit {exit_code}\n",
                self.log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Build a minimal but shape-faithful repo: every allow-list path plus
    /// deny-listed directories carrying a marker file.
    fn repo(&self) -> PathBuf {
        let repo = self.repo.clone();
        for (rel, content) in [
            ("crates/dalinar/src/main.rs", "fn main() {}"),
            ("docs/design/style.md", "style"),
            ("docs/user/install.md", "install"),
            ("docs/screenshots/shot.png", "png"),
            ("packaging/arch/PKGBUILD", "pkgbuild"),
            ("packaging/arch/.gitignore", "/src/\n/pkg/\n/*.pkg.tar.*\n"),
            ("packaging/mallard/PKGBUILD", "pkgbuild"),
            ("packaging/radiance-selfbuilt/PKGBUILD", "pkgbuild"),
            ("packaging/release-repo/README", "repo"),
            ("packaging/README.md", "readme"),
            ("packaging/release-package-name.sh", "#!/bin/sh\necho x\n"),
            ("README.md", "# dalinar"),
            ("LICENSE", "MIT"),
            ("GLOSSARY.md", "glossary"),
            ("IDEA.md", "idea"),
            ("AGENTS.md", "agents"),
            ("Cargo.toml", "[workspace]\n"),
            ("Cargo.lock", "# lock\n"),
            (".gitignore", "target/\n"),
        ] {
            let p = repo.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }
        let fixture = repo.join(FIXTURE_REL);
        std::fs::create_dir_all(fixture.parent().unwrap()).unwrap();
        std::fs::write(
            &fixture,
            "{\"root\":\"/home/nameless/models\"}\n{\"root\":\"/home/nameless/models\"}\n",
        )
        .unwrap();
        for deny in [
            ".scratch",
            "dalinar-agent-notes",
            "packaging/nas",
            "docs/adr",
            "docs/dev",
        ] {
            let p = repo.join(deny);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("secret.txt"), "internal-only").unwrap();
        }
        // Gitignored build byproducts sitting next to packaging/arch's
        // tracked source (what a real `makepkg -f` run leaves behind).
        // These must never reach the export even though they live inside
        // an allow-listed directory — see it_never_copies_a_directorys_own_gitignored_build_output.
        for rel in [
            "packaging/arch/src/dalinar-0.1.0/target/release/dalinar",
            "packaging/arch/pkg/dalinar/usr/bin/dalinar",
        ] {
            let p = repo.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "build output").unwrap();
        }
        repo
    }

    fn temp_root(&self) -> PathBuf {
        // The script mktemp's inside TMPDIR; point TMPDIR here and inspect.
        self.dir.path().join("scratch")
    }

    fn run(&self, stdin: Option<&str>) -> Output {
        self.run_inner(stdin, None)
    }

    fn run_inner(&self, stdin: Option<&str>, extra_env: Option<(&str, &str)>) -> Output {
        self.repo();
        let scratch = self.temp_root();
        std::fs::create_dir_all(&scratch).unwrap();
        let path = format!(
            "{}:{}",
            self.stubs.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = Command::new("bash");
        cmd.arg(script())
            .env("PATH", path)
            .env("TMPDIR", &scratch)
            .env("DALINAR_PUBLIC_MIRROR_REPO", &self.repo)
            .env(
                "DALINAR_PUBLIC_MIRROR_REMOTE_URL",
                "https://github.com/owner/public-repo.git",
            )
            .env("DALINAR_PUBLIC_MIRROR_REMOTE_NAME", "public")
            .env(
                extra_env
                    .unwrap_or(("DALINAR_PUBLIC_MIRROR_ASSUME_YES", "0"))
                    .0,
                extra_env.map(|e| e.1).unwrap_or("0"),
            )
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = cmd.spawn().expect("bash runs the script");
        if let Some(input) = stdin {
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        child.wait_with_output().expect("wait for script")
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|s| s.to_owned())
            .collect()
    }

    fn exported_tree(&self) -> PathBuf {
        let scratch = self.temp_root();
        let mut entries: Vec<_> = std::fs::read_dir(&scratch)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(entries.len(), 1, "expected one exported tree");
        entries.pop().unwrap()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn it_copies_the_allow_list_into_a_fresh_tree_and_never_the_deny_list() {
    let m = Mirror::new();
    m.stub("git", 0);
    let out = m.run(Some("y\n"));
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let tree = m.exported_tree();
    for rel in [
        "crates/dalinar/src/main.rs",
        "docs/design/style.md",
        "docs/user/install.md",
        "docs/screenshots/shot.png",
        "packaging/arch/PKGBUILD",
        "packaging/mallard/PKGBUILD",
        "packaging/radiance-selfbuilt/PKGBUILD",
        "packaging/release-repo/README",
        "packaging/README.md",
        "packaging/release-package-name.sh",
        "README.md",
        "LICENSE",
        "GLOSSARY.md",
        "IDEA.md",
        "AGENTS.md",
        "Cargo.toml",
        "Cargo.lock",
        ".gitignore",
        FIXTURE_REL,
    ] {
        assert!(tree.join(rel).exists(), "missing allow-listed path {rel}");
    }
    for deny in [
        ".scratch",
        "dalinar-agent-notes",
        "packaging/nas",
        "docs/adr",
        "docs/dev",
    ] {
        assert!(
            !tree.join(deny).exists(),
            "deny-listed path {deny} must not be copied"
        );
        assert!(
            !tree.join(deny).join("secret.txt").exists(),
            "deny-listed marker under {deny} must not exist"
        );
    }
}

#[test]
fn it_never_copies_a_directorys_own_gitignored_build_output() {
    let m = Mirror::new();
    m.stub("git", 0);
    let out = m.run(Some("y\n"));
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let tree = m.exported_tree();
    // The .gitignore itself is a tracked file and must survive the copy.
    assert!(
        tree.join("packaging/arch/.gitignore").exists(),
        "packaging/arch/.gitignore must still be copied"
    );
    // Everything it ignores must not.
    for rel in ["packaging/arch/src", "packaging/arch/pkg"] {
        assert!(
            !tree.join(rel).exists(),
            "{rel} is gitignored build output and must never reach the export"
        );
    }
}

#[test]
fn it_applies_the_fixture_content_fix_exactly_once() {
    let m = Mirror::new();
    m.stub("git", 0);
    let out = m.run(Some("y\n"));
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let tree = m.exported_tree();
    let fixture = std::fs::read_to_string(tree.join(FIXTURE_REL)).unwrap();
    assert!(
        !fixture.contains("/home/nameless"),
        "personal path must not survive: {fixture}"
    );
    assert_eq!(
        fixture.matches("/home/user/models").count(),
        2,
        "placeholder must replace both occurrences: {fixture}"
    );
}

#[test]
fn it_git_inits_the_temp_tree_fresh_and_pushes_only_after_the_copy_succeeds() {
    let m = Mirror::new();
    m.stub("git", 0);
    let out = m.run(Some("y\n"));
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let calls = m.calls();
    let joined = calls.join("\n");
    assert!(joined.contains("init -q -b main"), "{calls:?}");
    assert!(joined.contains("add -A"), "{calls:?}");
    assert!(
        joined.contains(" commit -q -m Public source export"),
        "{calls:?}"
    );
    assert!(
        joined.contains("remote add public https://github.com/owner/public-repo.git"),
        "{calls:?}"
    );
    assert!(joined.contains("push --force public main"), "{calls:?}");
    // init/add/commit/remote-add precede the push
    let push_pos = joined.find("push --force").unwrap();
    let init_pos = joined.find("init -q -b main").unwrap();
    assert!(init_pos < push_pos, "{calls:?}");
    assert!(joined.find("remote add").unwrap() < push_pos, "{calls:?}");
}

#[test]
fn it_refuses_to_push_when_the_copy_fails() {
    let m = Mirror::new();
    m.stub("git", 0);
    m.repo();
    // Remove a required allow-list entry before running so cp fails.
    std::fs::remove_file(m.repo.join("LICENSE")).unwrap();
    let path = format!(
        "{}:{}",
        m.stubs.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let scratch = m.temp_root();
    std::fs::create_dir_all(&scratch).unwrap();
    let out = Command::new("bash")
        .arg(script())
        .env("PATH", path)
        .env("TMPDIR", &scratch)
        .env("DALINAR_PUBLIC_MIRROR_REPO", &m.repo)
        .env(
            "DALINAR_PUBLIC_MIRROR_REMOTE_URL",
            "https://github.com/owner/public-repo.git",
        )
        .env("DALINAR_PUBLIC_MIRROR_REMOTE_NAME", "public")
        .env("TMPDIR", &scratch)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child.stdin.as_mut().unwrap().write_all(b"y\n").unwrap();
            child.wait_with_output()
        })
        .expect("bash runs the script");
    assert!(!out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(
        stderr(&out).contains("LICENSE"),
        "expected a missing-path error naming LICENSE: {}",
        stderr(&out)
    );
    assert_eq!(
        m.calls(),
        Vec::<String>::new(),
        "git must never run when the copy fails"
    );
}

#[test]
fn it_defaults_to_no_and_pushes_nothing_without_confirmation() {
    let m = Mirror::new();
    m.stub("git", 0);
    let out = m.run(Some("n\n"));
    assert!(!out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let calls = m.calls();
    let joined = calls.join("\n");
    assert!(!joined.contains("git push"), "{calls:?}");
    assert!(!joined.contains("git remote add"), "{calls:?}");
}

#[test]
fn it_defaults_to_no_when_stdin_is_eof() {
    let m = Mirror::new();
    m.stub("git", 0);
    let out = m.run(None);
    assert!(!out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let calls = m.calls();
    let joined = calls.join("\n");
    assert!(!joined.contains("git push"), "{calls:?}");
    assert!(!joined.contains("git remote add"), "{calls:?}");
}

#[test]
fn it_skips_the_interactive_prompt_with_the_non_interactive_seam_and_pushes() {
    let m = Mirror::new();
    m.stub("git", 0);
    let out = m.run_inner(None, Some(("DALINAR_PUBLIC_MIRROR_ASSUME_YES", "1")));
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let joined = m.calls().join("\n");
    assert!(joined.contains("remote add"), "{joined}");
    assert!(joined.contains("push --force"), "{joined}");
}
