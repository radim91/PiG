//! The bridge's HTTP server.
//!
//! Three endpoints, all read-only:
//!
//! ```text
//! GET /            the phone page
//! GET /api/stream  SSE: snapshot, then live updates
//! GET /api/state   one-shot status, for a phone checking it is still live
//! ```
//!
//! There is deliberately no endpoint that writes. Sending a prompt means
//! being able to run `bash` as the user, which is a separate decision from
//! being able to read a transcript.

use super::addr::Exposure;
use super::auth::{self, Throttle, Token};
use super::clients::{Client, Clients};
use super::state::Mirror;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Bytes, Frame};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

/// The phone UI, compiled in so it works identically from a Flatpak sandbox.
const PHONE_HTML: &str = include_str!("phone.html");

type BoxBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

/// A running bridge.
pub struct Bridge {
    pub addr: SocketAddr,
    pub exposure: Exposure,
    token: Token,
    clients: Arc<Clients>,
    shutdown: tokio::sync::oneshot::Sender<()>,
    /// Resolves once the accept loop has dropped the listener.
    stopped: tokio::sync::oneshot::Receiver<()>,
}

impl Bridge {
    /// The token, for building the QR URL.
    pub fn token(&self) -> &str {
        self.token.expose()
    }

    /// Who is watching right now.
    ///
    /// "Anyone on this network with the link can read this chat" is only a
    /// meaningful warning if the user can also see whether anybody is.
    pub fn clients(&self) -> Vec<Client> {
        self.clients.list()
    }

    /// Stop serving, and wait for the socket to be released.
    ///
    /// Waiting matters: the accept loop holds the listener, so a `stop`
    /// that only signals leaves the port bound for a moment afterwards and
    /// an immediate re-bind fails with `EADDRINUSE`. Measured — restarting
    /// the bridge to change exposure hit exactly that.
    pub async fn stop(self) {
        let _ = self.shutdown.send(());
        let _ = self.stopped.await;
    }
}

/// Shared state behind every request.
struct Context {
    token: Token,
    throttle: Mutex<Throttle>,
    mirror: Arc<Mirror>,
    clients: Arc<Clients>,
}

/// Start the bridge on `exposure`:`port`.
///
/// Binding is done here, eagerly, so "the port is taken" is reported to the
/// caller rather than discovered later by a user whose QR code does not work.
pub async fn start(exposure: Exposure, port: u16, mirror: Arc<Mirror>) -> std::io::Result<Bridge> {
    let token = Token::generate();
    let listener = TcpListener::bind(exposure.bind_addr(port)).await?;
    let addr = listener.local_addr()?;

    let clients = Arc::new(Clients::new());
    let context = Arc::new(Context {
        token: token.clone(),
        throttle: Mutex::new(Throttle::new()),
        mirror,
        clients: Arc::clone(&clients),
    });

    let (shutdown, mut rx) = tokio::sync::oneshot::channel();
    let (done, stopped) = tokio::sync::oneshot::channel();

    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = &mut rx => break,
                accepted = listener.accept() => accepted,
            };
            let Ok((stream, peer)) = accepted else {
                continue;
            };
            let context = context.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req| {
                    let context = context.clone();
                    async move { Ok::<_, Infallible>(route(req, context, peer).await) }
                });
                if let Err(e) = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await
                {
                    tracing::debug!(error = %e, "bridge connection ended");
                }
            });
        }
        // Dropped explicitly before signalling, so a caller that re-binds
        // the moment this resolves finds the port free.
        drop(listener);
        let _ = done.send(());
        tracing::info!("bridge stopped");
    });

    tracing::info!(%addr, ?exposure, "bridge listening");
    Ok(Bridge {
        addr,
        exposure,
        token,
        clients,
        shutdown,
        stopped,
    })
}

async fn route(
    req: Request<hyper::body::Incoming>,
    context: Arc<Context>,
    peer: SocketAddr,
) -> Response<BoxBody> {
    // Only GET exists. Answering anything else with 405 rather than 404
    // keeps it honest that there is no write surface here at all.
    if req.method() != Method::GET {
        return status(StatusCode::METHOD_NOT_ALLOWED, "read-only bridge");
    }

    let path = req.uri().path().to_string();

    // The page itself is unauthenticated: it carries no data, and it is what
    // reads the token out of the URL fragment to authenticate everything
    // else. Guarding it would make the QR code unopenable.
    if path == "/" {
        return html(PHONE_HTML);
    }

    // Either channel. The header is what a `fetch` can set; the cookie is
    // what `EventSource` has to rely on, since it cannot set headers at all.
    let headers = req.headers();
    let presented = auth::bearer(
        headers
            .get(hyper::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok()),
    )
    .or_else(|| {
        auth::cookie_token(
            headers
                .get(hyper::header::COOKIE)
                .and_then(|v| v.to_str().ok()),
        )
    });

    let verdict = {
        let mut throttle = context.throttle.lock().expect("throttle");
        auth::authorize(
            &context.token,
            presented,
            &mut throttle,
            std::time::Instant::now(),
        )
    };

    if let Err(denied) = verdict {
        tracing::warn!(%peer, ?denied, path, "bridge request refused");
        return status(StatusCode::UNAUTHORIZED, "unauthorized");
    }

    match path.as_str() {
        "/api/state" => json(r#"{"ok":true}"#),
        "/api/stream" => {
            let user_agent = req
                .headers()
                .get(hyper::header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            stream(context, peer, user_agent)
        }
        _ => status(StatusCode::NOT_FOUND, "not found"),
    }
}

/// Server-sent events: the snapshot, then everything that follows.
fn stream(
    context: Arc<Context>,
    peer: SocketAddr,
    user_agent: Option<String>,
) -> Response<BoxBody> {
    let mut receiver = context.mirror.subscribe();
    let snapshot = context.mirror.snapshot();

    // Registered for exactly as long as the stream body lives. Moved into
    // the generator below rather than held here: hyper drops the body when
    // the connection ends, however it ends, which is the only event that
    // reliably means "this phone stopped watching". A list maintained by
    // anything else would need a timeout, and a timeout either forgets a
    // live viewer or keeps a dead one.
    let registration = context.clients.register(peer.ip(), user_agent.as_deref());

    let events = async_stream::stream! {
        let _registration = registration;
        // A comment frame first, before anything else can block. Measured:
        // with an empty mirror — a chat where nothing has happened yet —
        // hyper sends no response headers until the body produces its first
        // chunk, so the phone's `fetch` never resolves and the page sits on
        // "Connecting…" forever. `/api/state` answered in 1ms meanwhile, so
        // the connection itself was fine.
        //
        // `:` starts an SSE comment, which clients ignore.
        yield Ok(Frame::data(Bytes::from_static(b": open\n\n")));

        for update in snapshot {
            yield Ok(Frame::data(sse(&update)));
        }
        loop {
            match receiver.recv().await {
                Ok(update) => yield Ok(Frame::data(sse(&update))),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    // Said out loud rather than silently skipped: a
                    // transcript with holes that claims to be complete is
                    // worse than one that admits the gap.
                    yield Ok(Frame::data(sse(&super::state::Update::Lagged { skipped })));
                }
                Err(_) => break,
            }
        }
    };

    Response::builder()
        .header(hyper::header::CONTENT_TYPE, "text/event-stream")
        .header(hyper::header::CACHE_CONTROL, "no-store")
        // Without this a reverse proxy may hold the stream in a buffer and
        // deliver it only once the run is over, which is exactly backwards.
        .header("X-Accel-Buffering", "no")
        .body(BodyExt::boxed(StreamBody::new(events)))
        .expect("valid response")
}

fn sse(update: &super::state::Update) -> Bytes {
    let json = serde_json::to_string(update).unwrap_or_else(|_| "{}".into());
    // SSE frames are newline-delimited, so an embedded newline would split
    // one record into two malformed ones. JSON escapes them, which is why
    // the payload is serialized rather than interpolated.
    Bytes::from(format!("data: {json}\n\n"))
}

fn html(body: &'static str) -> Response<BoxBody> {
    Response::builder()
        .header(hyper::header::CONTENT_TYPE, "text/html; charset=utf-8")
        .body(full(body))
        .expect("valid response")
}

fn json(body: &'static str) -> Response<BoxBody> {
    Response::builder()
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(full(body))
        .expect("valid response")
}

fn status(code: StatusCode, body: &'static str) -> Response<BoxBody> {
    Response::builder()
        .status(code)
        .body(full(body))
        .expect("valid response")
}

fn full(body: &'static str) -> BoxBody {
    BodyExt::boxed(Full::new(Bytes::from_static(body.as_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::state::Update;

    async fn running_bridge() -> (Bridge, Arc<Mirror>) {
        let mirror = Arc::new(Mirror::new());
        // Port 0: the OS picks a free one, so tests never collide.
        let bridge = start(Exposure::Loopback, 0, mirror.clone())
            .await
            .expect("bridge starts");
        (bridge, mirror)
    }

    async fn get(addr: SocketAddr, path: &str, token: Option<&str>) -> (u16, String) {
        let client = reqwest::Client::new();
        let mut req = client.get(format!("http://{addr}{path}"));
        if let Some(token) = token {
            req = req.header("Authorization", format!("Bearer {token}"));
        }
        let response = req.send().await.expect("request");
        let status = response.status().as_u16();
        (status, response.text().await.unwrap_or_default())
    }

    #[tokio::test]
    async fn the_page_is_served_without_a_token() {
        // It carries no data and is what reads the token out of the
        // fragment; guarding it would make the QR code unopenable.
        let (bridge, _mirror) = running_bridge().await;
        let (status, body) = get(bridge.addr, "/", None).await;
        assert_eq!(status, 200);
        assert!(body.contains("<!doctype html>"), "{body:.80}");
        bridge.stop().await;
    }

    #[tokio::test]
    async fn data_requires_the_token() {
        let (bridge, _mirror) = running_bridge().await;
        assert_eq!(get(bridge.addr, "/api/state", None).await.0, 401);
        assert_eq!(get(bridge.addr, "/api/state", Some("wrong")).await.0, 401);
        assert_eq!(
            get(bridge.addr, "/api/state", Some(bridge.token())).await.0,
            200
        );
        bridge.stop().await;
    }

    #[tokio::test]
    async fn the_stream_requires_the_token_too() {
        // The stream is the one that carries transcript content.
        let (bridge, _mirror) = running_bridge().await;
        assert_eq!(get(bridge.addr, "/api/stream", None).await.0, 401);
        bridge.stop().await;
    }

    #[tokio::test]
    async fn there_is_no_write_endpoint() {
        // The phone can watch, not act. Verified against the running server
        // rather than by reading the routing table.
        let (bridge, _mirror) = running_bridge().await;
        let client = reqwest::Client::new();
        for path in ["/api/prompt", "/api/command", "/", "/api/state"] {
            let response = client
                .post(format!("http://{}{path}", bridge.addr))
                .header("Authorization", format!("Bearer {}", bridge.token()))
                .body("{}")
                .send()
                .await
                .expect("request");
            assert_eq!(
                response.status().as_u16(),
                405,
                "POST {path} was not refused"
            );
        }
        bridge.stop().await;
    }

    #[tokio::test]
    async fn loopback_does_not_listen_on_the_network() {
        // The default exposure must not be reachable from outside this
        // machine; this is the whole security posture.
        let (bridge, _mirror) = running_bridge().await;
        assert!(bridge.addr.ip().is_loopback(), "{}", bridge.addr);
        bridge.stop().await;
    }

    #[tokio::test]
    async fn an_idle_stream_sends_headers_immediately() {
        // The reported fault: a phone opening a chat where nothing has
        // happened yet sat on "Connecting…" forever. hyper withholds the
        // response headers until the body yields its first chunk, so with an
        // empty mirror `fetch` never resolved — while /api/state answered in
        // 1ms, which is why the connection looked fine.
        let mirror = Arc::new(Mirror::new());
        let bridge = start(Exposure::Loopback, 0, mirror)
            .await
            .expect("bridge starts");

        let client = reqwest::Client::new();
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            client
                .get(format!("http://{}/api/stream", bridge.addr))
                .header("Authorization", format!("Bearer {}", bridge.token()))
                .send(),
        )
        .await
        .expect("headers must arrive without waiting for an event")
        .expect("request");

        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        bridge.stop().await;
    }

    #[tokio::test]
    async fn the_token_is_accepted_from_a_cookie() {
        // EventSource cannot set headers, and it is what carries the stream:
        // fetch + response.body.getReader() is the Streams API, which is
        // secure-context only, so over plain HTTP to a LAN address the phone
        // hung on "Connecting…" with response.body undefined.
        let mirror = Arc::new(Mirror::new());
        let bridge = start(Exposure::Loopback, 0, mirror)
            .await
            .expect("bridge starts");

        let client = reqwest::Client::new();
        let response = client
            .get(format!("http://{}/api/state", bridge.addr))
            .header("Cookie", format!("pig_bridge={}", bridge.token()))
            .send()
            .await
            .expect("request");
        assert_eq!(response.status(), 200);

        // And a wrong one is still refused through the same channel.
        let refused = client
            .get(format!("http://{}/api/state", bridge.addr))
            .header("Cookie", "pig_bridge=wrong")
            .send()
            .await
            .expect("request");
        assert_eq!(refused.status(), 401);
        bridge.stop().await;
    }

    #[tokio::test]
    async fn the_stream_replays_the_snapshot() {
        let (bridge, mirror) = running_bridge().await;
        mirror.publish(Update::Delta {
            text: "hello phone".into(),
        });

        let client = reqwest::Client::new();
        let mut response = client
            .get(format!("http://{}/api/stream", bridge.addr))
            .header("Authorization", format!("Bearer {}", bridge.token()))
            .send()
            .await
            .expect("stream");
        assert_eq!(response.headers()["content-type"], "text/event-stream");

        // The first frame is the `: open` comment that gets the headers out
        // before any event exists; the snapshot follows it.
        let mut text = String::new();
        while !text.contains("hello phone") {
            let chunk = response.chunk().await.expect("chunk").expect("data");
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
        assert!(text.starts_with(": open"), "{text}");
        assert!(text.contains("data: "), "{text}");
        assert!(text.ends_with("\n\n"), "{text:?}");
        bridge.stop().await;
    }

    #[tokio::test]
    async fn a_stopped_bridge_stops_answering() {
        let (bridge, _mirror) = running_bridge().await;
        let addr = bridge.addr;
        assert_eq!(get(addr, "/", None).await.0, 200);
        bridge.stop().await;
        // Give the accept loop a moment to notice.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let client = reqwest::Client::new();
        let result = client
            .get(format!("http://{addr}/"))
            .timeout(std::time::Duration::from_secs(2))
            .send()
            .await;
        assert!(result.is_err(), "bridge still answering after stop");
    }

    #[tokio::test]
    async fn the_port_is_free_immediately_after_stopping() {
        // Changing exposure restarts the bridge on the same port. A `stop`
        // that only signals leaves the listener bound for a moment, and the
        // re-bind fails with EADDRINUSE — measured, not hypothetical.
        //
        // Retried: the port is ephemeral, so between the stop and the re-bind
        // anything else on the machine — including another test in this very
        // binary — can take it, and that failure is indistinguishable from
        // the one being tested. Three attempts; a listener that genuinely
        // does not release fails all of them.
        let mirror = Arc::new(Mirror::new());
        let mut last = None;
        for _ in 0..3 {
            let first = start(Exposure::Loopback, 0, mirror.clone())
                .await
                .expect("first bridge");
            let port = first.addr.port();
            first.stop().await;

            match start(Exposure::Loopback, port, mirror.clone()).await {
                Ok(second) => {
                    assert_eq!(second.addr.port(), port);
                    second.stop().await;
                    return;
                }
                Err(e) => last = Some(e),
            }
        }
        panic!("port never free after stop: {last:?}");
    }

    #[test]
    fn an_update_never_breaks_the_sse_framing() {
        // A newline inside the payload would split one record into two
        // malformed ones; JSON escaping is what prevents it.
        let update = Update::Message {
            role: "assistant".into(),
            text: "line one\nline two\n\nparagraph".into(),
        };
        let frame = sse(&update);
        let text = String::from_utf8_lossy(&frame);
        // Exactly one record: the only blank line is the terminator, and the
        // payload itself occupies a single line.
        assert!(text.ends_with("\n\n"), "{text:?}");
        let payload = text.trim_end_matches("\n\n");
        assert!(
            !payload.contains('\n'),
            "newline inside record: {payload:?}"
        );
        assert_eq!(text.matches("\n\n").count(), 1, "{text:?}");
        // The newlines survive, escaped, so the phone renders them.
        assert!(payload.contains("\\n"), "{payload:?}");
    }

    #[tokio::test]
    async fn a_connected_viewer_is_listed_while_its_stream_is_open() {
        // What the panel reports has to come from the connection itself:
        // the user is being told whether anybody is reading their chat.
        let mirror = Arc::new(Mirror::new());
        let bridge = start(Exposure::Loopback, 0, mirror).await.expect("bridge");
        assert!(bridge.clients().is_empty(), "nobody has connected yet");

        let url = format!("http://{}/api/stream", bridge.addr);
        let token = bridge.token().to_string();
        let client = reqwest::Client::new();
        let response = client
            .get(&url)
            .bearer_auth(&token)
            .header(reqwest::header::USER_AGENT, "Mozilla/5.0 (iPhone) Safari")
            .send()
            .await
            .expect("stream opens");
        assert!(response.status().is_success());

        // The registration happens when the body starts; give the task a
        // moment to be polled.
        let mut listed = Vec::new();
        for _ in 0..50 {
            listed = bridge.clients();
            if !listed.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(listed.len(), 1, "the open stream must be listed");
        assert_eq!(listed[0].device, "iPhone · Safari");
        assert!(listed[0].address.is_loopback());

        drop(response);
        for _ in 0..50 {
            if bridge.clients().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            bridge.clients().is_empty(),
            "a dropped connection must leave the list"
        );
        bridge.stop().await;
    }
}
