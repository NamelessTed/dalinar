//! Did the service answer? (ticket 37)
//!
//! When nothing answers at the service's base URL within a few seconds,
//! the shell opens its window anyway on a plain page that says the Dalinar
//! service isn't running — with the checks to run, how to start it and a
//! Retry button — and it switches that same window to the web UI as soon
//! as a service answers, without restarting the shell. The shell never
//! starts, stops or restarts the service: it only ever asks.
//!
//! The address and the clock are arguments: a `Check` carries the base
//! URL and every timing, so the readiness rules run with a fake address
//! (nothing listening), with the real service from the test kit, and on
//! a test clock instead of the shell's 5 s — always without a desktop.

use std::time::Duration;

/// The first check: does the base URL answer a GET within this budget?
/// 5 s is the ticket's promise: which page the window opens on is known
/// inside the budget, never after an unbounded wait.
pub const BUDGET: Duration = Duration::from_millis(5000);

/// How often an open window re-asks a service that was not running:
/// patient enough to leave a failed service alone, quick enough that
/// the web UI appears seconds after the user starts the service again.
pub const RECONNECT_INTERVAL: Duration = Duration::from_millis(2000);

/// The gap between tries while the first check burns its budget.
pub const RETRY_GAP: Duration = Duration::from_millis(250);

/// One try: how long a GET may take before it counts as not answering.
/// Short enough that several tries fit inside the budget — a service
/// that accepts connections and never replies (crashed on start) is
/// caught by this rather than hanging the check open.
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(1200);

/// The readiness rules as data: the address to ask and the clock.
pub struct Check {
    pub base: String,
    pub timeout: Duration,
    pub budget: Duration,
    pub gap: Duration,
    pub interval: Duration,
}

impl Check {
    /// The shell's own check on `base`: the packaged address with the
    /// shell's clock — the 5 s budget the ticket asks for.
    pub fn shell(base: &str) -> Check {
        Check {
            base: base.to_owned(),
            timeout: PROBE_TIMEOUT,
            budget: BUDGET,
            gap: RETRY_GAP,
            interval: RECONNECT_INTERVAL,
        }
    }

    /// The same rules on a test clock, so a test never waits 5 s.
    pub fn quick(
        base: &str,
        timeout: Duration,
        budget: Duration,
        gap: Duration,
        interval: Duration,
    ) -> Check {
        Check {
            base: base.to_owned(),
            timeout,
            budget,
            gap,
            interval,
        }
    }
}

/// Which page the window opens on.
#[derive(Debug, Clone, PartialEq)]
pub enum Page {
    /// The web UI served at `base`: the service answered inside the budget.
    WebUi(String),
    /// The page bundled in the shell that says the service isn't running:
    /// the budget ran out with nothing answering.
    ServiceDown,
}

impl Page {
    /// The address the window opens on: the service's own address when it
    /// answered inside the budget, the bundled page's address when it did
    /// not — which is what the window's URL is set to, either way.
    pub fn url(self: Page) -> String {
        match self {
            Page::WebUi(at) => at,
            Page::ServiceDown => SERVICE_DOWN_URL.to_owned(),
        }
    }
}

/// One try: does the service answer a GET on `check.base`? `GET /api/service`
/// answers exactly when the Dalinar service is serving that address (it
/// is the same route the web UI's top bar reads). A service that is not
/// running refuses the connection; a wedged one never replies inside
/// `check.timeout`. Either way the answer is that it did not answer.
pub async fn answered(check: &Check) -> bool {
    let client = reqwest::Client::builder().timeout(check.timeout).build();
    if client.is_err() {
        return false;
    }
    let url = check.base.clone() + "/api/service";
    let resp = client.unwrap().get(url).send();
    match resp.await {
        Err(_) => false,
        Ok(resp) => resp.status().is_success(),
    }
}

/// The first check: keep trying until the service answers or the budget
/// is spent, napping `gap` between tries. Either way the page the window
/// opens on is known inside the budget: tokio's timer bounds the wait,
/// so a service that accepts connections and never replies cannot hold
/// the check past it.
pub async fn wait_for_service(check: &Check) -> Page {
    let asking = async {
        loop {
            if answered(check).await {
                return Page::WebUi(check.base.clone());
            }
            tokio::time::sleep(check.gap).await;
        }
    };
    match tokio::time::timeout(check.budget, asking).await {
        Ok(page) => page,
        Err(_) => Page::ServiceDown,
    }
}

/// Once the page is up: keep asking once every `interval` for as long as
/// the shell runs, and hand back the address the window switches to.
/// This is what switches the window to the web UI without restarting the
/// shell: a service that comes up later is noticed, not waited on at
/// boot.
pub async fn await_service(check: &Check) -> String {
    loop {
        if answered(check).await {
            return check.base.clone();
        }
        tokio::time::sleep(check.interval).await;
    }
}

/// The not-running page, compiled into the shell from `static/` and
/// served through the shell's own URI scheme: it needs no server, no
/// files on disk, and no running service to show it.
pub const SERVICE_DOWN_HTML: &str = include_str!("../static/service-down.html");

/// What the page's Retry button loads: the readiness page again, so the
/// user sees the check re-run while the reconnect carries on underneath.
pub const RETRY_HTML: &str = include_str!("../static/retry.html");

/// The scheme the shell registers for its own pages.
pub const PAGE_SCHEME: &str = "dalinar-shell";

/// The window's URL while the service is not running.
pub const SERVICE_DOWN_URL: &str = "dalinar-shell://localhost/service-down";

/// Which page the shell's scheme serves for `path`: the not-running page,
/// the page Retry reloads, or nothing. Split out so the rules are testable
/// without building an HTTP request.
pub fn page_at(path: &str) -> (bool, &str) {
    if path == "/service-down" {
        (true, SERVICE_DOWN_HTML)
    } else if path == "/retry" {
        (true, RETRY_HTML)
    } else {
        (false, "this shell has no such page")
    }
}

/// Serve the shell's own pages under the registered scheme: the not-running
/// page, the page Retry reloads, and nothing else.
pub fn serve(request: tauri::http::Request<Vec<u8>>) -> tauri::http::Response<Vec<u8>> {
    let path = request.uri().path();
    let (found, body) = page_at(path);
    let status = if found {
        tauri::http::StatusCode::OK
    } else {
        tauri::http::StatusCode::NOT_FOUND
    };
    tauri::http::Response::builder()
        .status(status)
        .header("content-type", "text/html; charset=utf-8")
        .body(body.as_bytes().to_vec())
        .unwrap()
}
