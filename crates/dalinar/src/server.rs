//! The accept loop: one port for the web UI, control API and Gateway.
//!
//! Network access off (the default): listen on `config.listen`
//! (127.0.0.1) and close any connection whose peer isn't the Host.
//!
//! Network access on: listen on `config.network_ip` (every interface) on
//! the same port. Each connection's first byte says what it speaks: a TLS
//! handshake is served with the self-signed certificate; plain HTTP is
//! served only to the Host itself (so the local window and front-ends keep
//! `http://127.0.0.1:<port>`), and a network peer speaking plain HTTP gets
//! a redirect to the HTTPS address (with a short HTML page saying so) and
//! nothing else.
//!
//! Every request carries a [`Peer`] (from the socket's peer address) for
//! `access::guard`. Switching network access off rebinds to loopback and
//! drops every open network connection, SSE streams included.

use std::convert::Infallible;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::Request;
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{AbortHandle, JoinHandle, JoinSet};
use tower::ServiceExt;

use crate::access::{Access, AccessError, ErrorKind, Peer};

/// A connection must say something (and finish a TLS handshake) this soon.
const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(10);
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// The first byte of every TLS connection (a handshake record).
const TLS_HANDSHAKE: u8 = 0x16;

#[derive(Clone)]
pub struct Listener {
    inner: Arc<Inner>,
}

struct Inner {
    loopback: SocketAddr,
    network: SocketAddr,
    access: Access,
    /// The app every connection is served by; taken on close (the app
    /// holds this listener, through `AppState`).
    app: Mutex<Option<Router>>,
    /// The running accept loop. The async lock also serialises switches.
    accepting: tokio::sync::Mutex<Option<Accepting>>,
    /// The same accept loop, for `close` (which can't wait for a switch).
    accept_abort: Mutex<Option<AbortHandle>>,
    host_conns: Mutex<JoinSet<()>>,
    remote_conns: Mutex<JoinSet<()>>,
}

struct Accepting {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl Listener {
    /// `loopback` is the address already bound (port resolved).
    pub fn new(loopback: SocketAddr, network_ip: IpAddr, access: Access) -> Self {
        Self {
            inner: Arc::new(Inner {
                loopback,
                network: SocketAddr::new(network_ip, loopback.port()),
                access,
                app: Mutex::new(None),
                accepting: tokio::sync::Mutex::new(None),
                accept_abort: Mutex::new(None),
                host_conns: Mutex::new(JoinSet::new()),
                remote_conns: Mutex::new(JoinSet::new()),
            }),
        }
    }

    /// Start serving `app` on the loopback `listener`, then switch network
    /// access back on if it was on when the service last ran.
    pub async fn start(&self, listener: TcpListener, app: Router) {
        *self.inner.app.lock().unwrap() = Some(app);
        *self.inner.accepting.lock().await = Some(self.spawn_accept(listener));
        if self.inner.access.wanted_at_start()
            && let Err(e) = self.switch(true, false).await
        {
            tracing::error!("network access stays off: {}", e.message);
        }
    }

    /// Stop accepting and drop every connection.
    pub fn close(&self) {
        self.inner.app.lock().unwrap().take();
        if let Some(a) = self.inner.accept_abort.lock().unwrap().take() {
            a.abort();
        }
        self.inner.host_conns.lock().unwrap().abort_all();
        self.inner.remote_conns.lock().unwrap().abort_all();
    }

    /// [`Self::close`], then wait until the accept loop and every
    /// connection task has really ended (their sockets are closed), so a
    /// test can restart on the same state without guessing (STD-4).
    pub async fn close_and_wait(&self) {
        self.close();
        let accepting = self.inner.accepting.lock().await.take();
        if let Some(a) = accepting {
            a.task.abort();
            let _ = a.task.await;
        }
        for conns in [&self.inner.host_conns, &self.inner.remote_conns] {
            let mut set = std::mem::take(&mut *conns.lock().unwrap());
            set.abort_all();
            while set.join_next().await.is_some() {}
        }
    }

    /// Switch network access on or off, and save the choice. Runs to the
    /// end even if the request asking for it is cut off (switching off
    /// drops the network connections, perhaps the caller's own).
    pub async fn set_network(&self, on: bool) -> Result<(), AccessError> {
        let me = self.clone();
        tokio::spawn(async move { me.switch(on, true).await })
            .await
            .map_err(|e| AccessError {
                kind: ErrorKind::Internal,
                code: "network_switch_failed",
                message: e.to_string(),
            })?
    }

    async fn switch(&self, on: bool, save: bool) -> Result<(), AccessError> {
        let access = &self.inner.access;
        let mut accepting = self.inner.accepting.lock().await;
        if on {
            if !access.password_set() {
                return Err(AccessError {
                    kind: ErrorKind::Conflict,
                    code: "password_required",
                    message: "set the Dalinar password before switching network access on".into(),
                });
            }
            let a = access.clone();
            tokio::task::spawn_blocking(move || a.ensure_certificate())
                .await
                .map_err(|e| AccessError {
                    kind: ErrorKind::Internal,
                    code: "certificate_failed",
                    message: e.to_string(),
                })??;
            if !access.network_on() {
                self.rebind(&mut accepting, self.inner.network)
                    .await
                    .map_err(|e| AccessError {
                        kind: ErrorKind::Internal,
                        code: "network_bind_failed",
                        message: format!("cannot listen on {}: {e}", self.inner.network),
                    })?;
                access.set_network(true);
            }
        } else {
            // Lock down first: from here no network request is served.
            {
                let mut remote = self.inner.remote_conns.lock().unwrap();
                access.set_network(false);
                remote.abort_all();
            }
            let current = accepting.as_ref().map(|a| a.addr);
            if current != Some(self.inner.loopback) || self.inner.network == self.inner.loopback {
                self.rebind(&mut accepting, self.inner.loopback)
                    .await
                    .map_err(|e| AccessError {
                        kind: ErrorKind::Internal,
                        code: "loopback_bind_failed",
                        message: format!("cannot listen on {}: {e}", self.inner.loopback),
                    })?;
            }
        }
        if save {
            access.save_network(on)?;
        }
        Ok(())
    }

    /// Stop the accept loop and listen on `addr` instead. If that fails,
    /// go back to loopback.
    async fn rebind(&self, accepting: &mut Option<Accepting>, addr: SocketAddr) -> io::Result<()> {
        if let Some(a) = accepting.take() {
            a.task.abort();
            let _ = a.task.await; // the listening socket is closed once this returns
        }
        match bind(addr).await {
            Ok(l) => {
                *accepting = Some(self.spawn_accept(l));
                Ok(())
            }
            Err(e) => {
                if addr != self.inner.loopback {
                    match bind(self.inner.loopback).await {
                        Ok(l) => *accepting = Some(self.spawn_accept(l)),
                        Err(e2) => tracing::error!(
                            "cannot listen on {} again: {e2}; the service is unreachable",
                            self.inner.loopback
                        ),
                    }
                }
                Err(e)
            }
        }
    }

    fn spawn_accept(&self, listener: TcpListener) -> Accepting {
        let addr = listener.local_addr().unwrap_or(self.inner.loopback);
        self.inner.access.set_listen(addr);
        let me = self.clone();
        let task = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, peer)) => me.connection(stream, peer),
                    Err(e) => {
                        // Out of file descriptors and the like: keep going.
                        tracing::warn!("accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        });
        *self.inner.accept_abort.lock().unwrap() = Some(task.abort_handle());
        Accepting { addr, task }
    }

    fn connection(&self, stream: TcpStream, peer_addr: SocketAddr) {
        let access = &self.inner.access;
        let ip = peer_addr.ip().to_canonical();
        let host = access.is_host(ip);
        // Read the switch under the set's lock: switching off aborts the
        // set under the same lock, so no network connection slips past.
        let mut set = if host {
            self.inner.host_conns.lock().unwrap()
        } else {
            self.inner.remote_conns.lock().unwrap()
        };
        let network = access.network_on();
        if !host && !network {
            return; // closed: the network gets nothing while access is off
        }
        let Some(app) = self.inner.app.lock().unwrap().clone() else {
            return;
        };
        let tls = access.tls_config();
        let _ = stream.set_nodelay(true);
        let peer = move |tls| Peer {
            ip: Some(ip),
            host,
            tls,
        };
        let serve_it = async move {
            if !network {
                return serve(stream, app, peer(false)).await;
            }
            let mut first = [0u8; 1];
            match tokio::time::timeout(FIRST_BYTE_TIMEOUT, stream.peek(&mut first)).await {
                Ok(Ok(1)) => {}
                _ => return,
            }
            if first[0] == TLS_HANDSHAKE {
                let Some(tls) = tls else { return };
                let acceptor = tokio_rustls::TlsAcceptor::from(tls);
                let Ok(Ok(stream)) =
                    tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await
                else {
                    return;
                };
                serve(stream, app, peer(true)).await;
            } else if host {
                serve(stream, app, peer(false)).await;
            } else {
                refuse_plain_http(stream).await;
            }
        };
        while set.try_join_next().is_some() {}
        set.spawn(serve_it);
    }
}

async fn bind(addr: SocketAddr) -> io::Result<TcpListener> {
    TcpListener::bind(addr).await
}

/// Serve HTTP/1.1 or HTTP/2 on one connection, tagging every request with
/// the connection's [`Peer`].
async fn serve<I>(io: I, app: Router, peer: Peer)
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = hyper::service::service_fn(move |mut req: Request<Incoming>| {
        req.extensions_mut().insert(peer);
        let app = app.clone();
        async move { Ok::<_, Infallible>(app.oneshot(req).await.unwrap_or_else(|e| match e {})) }
    });
    let builder = auto::Builder::new(TokioExecutor::new());
    let _ = builder
        .serve_connection_with_upgrades(TokioIo::new(io), service)
        .await;
}

/// A network peer spoke plain HTTP: point it at the HTTPS address, serve
/// nothing else (39). The address is the one this connection reached (the
/// socket's local address, which the certificate names), never the
/// request's `Host` header, so the reply can't send a browser elsewhere.
async fn refuse_plain_http(mut stream: TcpStream) {
    // Read the request head first, so the client isn't reset before it
    // reads the reply.
    let mut buf = [0u8; 8192];
    let mut seen = 0;
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while seen < buf.len() {
            match stream.read(&mut buf[seen..]).await {
                Ok(0) | Err(_) => break,
                Ok(n) => seen += n,
            }
            if buf[..seen].windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
    })
    .await;
    let reply = match stream.local_addr() {
        Ok(local) => {
            let ip = local.ip().to_canonical();
            let authority = match ip {
                IpAddr::V4(v4) => format!("{v4}:{}", local.port()),
                IpAddr::V6(v6) => format!("[{v6}]:{}", local.port()),
            };
            let location = format!("https://{authority}{}", request_path(&buf[..seen]));
            let body = format!(
                "<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>Dalinar: use HTTPS</title></head>\n\
                 <body><p>Dalinar serves the network over HTTPS only. Go to \
                 <a href=\"{location}\">{location}</a>.</p>\n\
                 <p>Your browser warns about the certificate the first time: Dalinar made it \
                 itself. Compare its SHA-256 fingerprint with the one on the Host's Network \
                 Access page before you continue.</p></body></html>\n"
            );
            format!(
                "HTTP/1.1 307 Temporary Redirect\r\nlocation: {location}\r\n\
                 content-type: text/html; charset=utf-8\r\ncache-control: no-store\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
        }
        Err(_) => {
            let body = "Dalinar serves the network over HTTPS only. \
                        Use https:// with the same address and port.\n";
            format!(
                "HTTP/1.1 400 Bad Request\r\ncontent-type: text/plain; charset=utf-8\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
        }
    };
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// The request line's path, if it is a plain one (`/...`, visible ASCII,
/// nothing that could break out of a header or an HTML attribute); `/`
/// otherwise.
fn request_path(head: &[u8]) -> &str {
    let line = head
        .split(|b| *b == b'\r' || *b == b'\n')
        .next()
        .unwrap_or_default();
    let target = line.split(|b| *b == b' ').nth(1).unwrap_or_default();
    let plain = target.first() == Some(&b'/')
        && !target.starts_with(b"//")
        && target.len() <= 2048
        && target
            .iter()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'<' | b'>' | b'\\' | b'&'));
    match std::str::from_utf8(target) {
        Ok(t) if plain => t,
        _ => "/",
    }
}
