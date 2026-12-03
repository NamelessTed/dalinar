//! `dalinar-update-helper <package path>`: install one verified Dalinar
//! update. Runs as root through `pkexec` (polkit action
//! `org.dalinar.self-update`); see `dalinar_release::helper` for the rules.

use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;

use dalinar_release::helper::{self, EXIT_REFUSED, HelperSetup, Invoker, Refusal};

fn main() -> ExitCode {
    // Nothing this process creates is for anyone but root.
    // SAFETY: umask has no preconditions.
    unsafe { libc::umask(0o077) };
    let mut out = std::io::stdout();
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        helper::refuse(
            &mut out,
            &Refusal::new("not_root", "run this through pkexec"),
        );
        return ExitCode::from(EXIT_REFUSED as u8);
    }
    let invoker = match Invoker::from_pkexec_env() {
        Ok(i) => i,
        Err(r) => {
            helper::refuse(&mut out, &r);
            return ExitCode::from(EXIT_REFUSED as u8);
        }
    };
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let code = helper::run(&HelperSetup::system(), &invoker, &args, &mut out);
    let _ = out.flush();
    ExitCode::from(code as u8)
}
