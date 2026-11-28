//! Lynx relay server (SFU): one streamer publishes simulcast layers into a room,
//! every viewer gets the best layer its own connection can sustain.
//!
//! Per viewer: each frame goes out on its own QUIC stream. If the oldest
//! undelivered frame gets too old, all in-flight frames are reset (no stale
//! backlog, latency snaps back), the viewer drops one layer and resumes at
//! that layer's next keyframe. After a quiet period it probes one layer up.

use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use axum::{Json, Router, response::Html, routing::get};
use bytes::Bytes;
use clap::Parser;
use lynx::{HEADER_LEN, Header, KIND_AUDIO, KIND_VIDEO, MAX_FRAME, PubHello, StreamInit, frame_json};
use tokio::{
    sync::{broadcast, watch},
    task::JoinHandle,
};
use wtransport::{
    Connection, Endpoint, Identity, RecvStream, SendStream, ServerConfig, VarInt,
    endpoint::IncomingSession, quinn, tls::Sha256DigestFmt,
};

#[derive(Parser)]
#[command(about = "Lynx relay server")]
struct Args {
    /// Port for HTTPS (TCP) and WebTransport (UDP). Open both in the firewall.
    #[arg(long, default_value_t = 4433)]
    port: u16,
    /// Extra plain-HTTP port for the viewer page (localhost testing or behind a TLS proxy).
    #[arg(long)]
    http_port: Option<u16>,
    /// TLS certificate chain (PEM), e.g. Let's Encrypt fullchain.pem. Without it a
    /// 14-day self-signed cert is generated and pinned by hash.
    #[arg(long, requires = "key")]
    cert: Option<PathBuf>,
    /// TLS private key (PEM).
    #[arg(long, requires = "cert")]
    key: Option<PathBuf>,
    /// Token the streamer must present to publish.
    #[arg(long, env = "LYNX_TOKEN")]
    token: String,
    /// Hostnames/IPs for the self-signed certificate (comma separated).
    #[arg(long, default_value = "localhost,127.0.0.1,::1")]
    san: String,
}

#[derive(Clone)]
struct Packet {
    h: Header,
    /// Full wire bytes (header included): forwarded as-is, zero copy.
    data: Bytes,
}

/// Who may watch a room, as set by its latest streamer. Kept while the streamer is away,
/// so a protected room does not open up during a reconnect.
#[derive(Default)]
struct Access {
    password: Option<String>,
    listed: bool,
}

impl Access {
    fn allows(&self, given: &str) -> bool {
        self.password.as_deref().is_none_or(|p| p == given)
    }
}

struct Room {
    access: watch::Sender<Access>,
    /// Held while checking a passcode: one guess at a time per room.
    auth: tokio::sync::Mutex<()>,
    tx: broadcast::Sender<Packet>,
    init: watch::Sender<Option<StreamInit>>,
    publisher: Mutex<Option<Connection>>,
    /// Per layer: last keyframe + the frames after it. A joining viewer gets it at once,
    /// so it sees a picture immediately even on a static screen (no frames are produced).
    gop: Mutex<Vec<Vec<Packet>>>,
}

impl Room {
    fn cache(&self, p: &Packet) {
        let l = p.h.layer as usize;
        let mut g = self.gop.lock().unwrap();
        if l >= 16 {
            return;
        }
        if g.len() <= l {
            g.resize(l + 1, Vec::new());
        }
        let c = &mut g[l];
        // Frames are read concurrently, so they can land slightly out of order.
        if p.h.key {
            if c.first().is_none_or(|k| p.h.seq >= k.h.seq) {
                c.clear();
                c.push(p.clone());
            }
        } else if c.first().is_some_and(|k| p.h.seq > k.h.seq) {
            if c.len() >= 900 {
                c.clear(); // too long since a keyframe: an incomplete GOP is useless
            } else {
                c.push(p.clone());
            }
        }
    }
}

struct State {
    token: String,
    rooms: Mutex<HashMap<String, Arc<Room>>>,
}

impl State {
    fn room(&self, name: &str) -> Arc<Room> {
        self.rooms
            .lock()
            .unwrap()
            .entry(name.to_string())
            .or_insert_with(|| {
                Arc::new(Room {
                    access: watch::channel(Access::default()).0,
                    auth: Default::default(),
                    tx: broadcast::channel(1024).0,
                    init: watch::channel(None).0,
                    publisher: Mutex::new(None),
                    gop: Mutex::default(),
                })
            })
            .clone()
    }

    /// Live rooms whose streamer asked to be listed.
    fn listing(&self) -> Vec<serde_json::Value> {
        let rooms = self.rooms.lock().unwrap();
        let mut live: Vec<_> = rooms
            .iter()
            .filter(|(_, r)| r.access.borrow().listed && r.init.borrow().is_some())
            .collect();
        live.sort_by_key(|(name, _)| name.as_str());
        live.into_iter()
            .map(|(name, r)| {
                let locked = r.access.borrow().password.is_some();
                serde_json::json!({ "name": name, "locked": locked, "viewers": r.tx.receiver_count() })
            })
            .collect()
    }

    fn gc(&self, name: &str) {
        let mut rooms = self.rooms.lock().unwrap();
        if let Some(r) = rooms.get(name) {
            if r.tx.receiver_count() == 0 && r.publisher.lock().unwrap().is_none() {
                rooms.remove(name);
            }
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let _ = rustls::crypto::ring::default_provider().install_default();

    let (identity, cert_hash) = match (&args.cert, &args.key) {
        (Some(c), Some(k)) => (Identity::load_pemfiles(c, k).await.context("loading cert/key")?, None),
        _ => {
            // shortcut: self-signed certs are valid 14 days (WebTransport hash-pinning limit), restart to renew; use --cert/--key in production.
            let id = Identity::self_signed(args.san.split(',').map(str::trim))?;
            let hash = id.certificate_chain().as_slice()[0].hash().fmt(Sha256DigestFmt::DottedHex);
            (id, Some(hash))
        }
    };

    let tls = axum_server::tls_rustls::RustlsConfig::from_der(
        identity.certificate_chain().as_slice().iter().map(|c| c.der().to_vec()).collect(),
        identity.private_key().secret_der().to_vec(),
    )
    .await?;

    let mut config = ServerConfig::builder()
        .with_bind_default(args.port)
        .with_identity(identity)
        .build();
    config.quic_config_mut().transport_config(Arc::new(transport()));
    let endpoint = Endpoint::server(config)?;

    let state = Arc::new(State { token: args.token.clone(), rooms: Mutex::default() });
    let page_cfg = serde_json::json!({ "port": args.port, "certHash": cert_hash });
    let list_state = state.clone();
    let app = Router::new()
        .route("/", get(|| async { Html(include_str!("../../static/index.html")) }))
        .route("/config", get(move || async move { Json(page_cfg) }))
        .route("/rooms", get(move || async move { Json(list_state.listing()) }));

    eprintln!("lynx-server: https://<host>:{}/?room=<name>  (UDP+TCP {})", args.port, args.port);
    if let Some(h) = &cert_hash {
        eprintln!("self-signed cert, streamer needs: --cert-hash {h}");
    }

    let https = axum_server::bind_rustls(SocketAddr::from(([0, 0, 0, 0], args.port)), tls)
        .serve(app.clone().into_make_service());
    let http = async {
        match args.http_port {
            Some(p) => {
                eprintln!("plain http viewer page: http://localhost:{p}/?room=<name>");
                let l = tokio::net::TcpListener::bind(("0.0.0.0", p)).await?;
                axum::serve(l, app).await
            }
            None => std::future::pending().await,
        }
    };
    let wt = async {
        loop {
            let inc = endpoint.accept().await;
            let st = state.clone();
            tokio::spawn(async move {
                if let Err(e) = handle(inc, st).await {
                    eprintln!("session ended: {e:#}");
                }
            });
        }
    };
    tokio::select! {
        r = https => r?,
        r = http => r?,
        _ = wt => {},
    }
    Ok(())
}

fn transport() -> quinn::TransportConfig {
    let mut t = quinn::TransportConfig::default();
    // BBR copes with random loss far better than loss-based Cubic on bad links.
    t.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
    t.max_concurrent_uni_streams(quinn::VarInt::from_u32(4096));
    t.stream_receive_window(quinn::VarInt::from_u32(MAX_FRAME as u32));
    // Drain one frame before the next instead of interleaving them.
    t.send_fairness(false);
    t.keep_alive_interval(Some(Duration::from_secs(2)));
    t.max_idle_timeout(Some(Duration::from_secs(15).try_into().unwrap()));
    t.datagram_receive_buffer_size(Some(1 << 20));
    t
}

fn valid_room(r: &str) -> bool {
    (1..=64).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn handle(inc: IncomingSession, st: Arc<State>) -> Result<()> {
    let req = inc.await?;
    let path = req.path().to_string();
    let (route, query) = path.split_once('?').unwrap_or((&path, ""));
    let parts: Vec<&str> = route.trim_matches('/').split('/').collect();
    match parts.as_slice() {
        ["pub", room] if valid_room(room) => {
            let token = query.split('&').find_map(|kv| kv.strip_prefix("token="));
            if token != Some(st.token.as_str()) {
                req.forbidden().await;
                bail!("publisher with bad token");
            }
            let conn = req.accept().await?;
            let r = publisher(conn, st.room(room)).await;
            st.gc(room);
            r
        }
        ["watch", room] if valid_room(room) => {
            let conn = req.accept().await?;
            let r = viewer(conn, st.room(room)).await;
            st.gc(room);
            r
        }
        _ => {
            req.not_found().await;
            Ok(())
        }
    }
}

async fn read_json<T: serde::de::DeserializeOwned>(s: &mut RecvStream) -> Result<T> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len > 64 << 10 {
        bail!("control message too large");
    }
    let mut body = vec![0; len];
    s.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

async fn publisher(conn: Connection, room: Arc<Room>) -> Result<()> {
    let id = conn.stable_id();
    if let Some(old) = room.publisher.lock().unwrap().replace(conn.clone()) {
        old.close(VarInt::from_u32(1), b"replaced by new streamer");
    }
    let r = async {
        let (_ctl_send, mut ctl) = conn.accept_bi().await?;
        let PubHello { password, listed, init } = read_json(&mut ctl).await?;
        eprintln!(
            "streamer up: {} layers, audio={}, passcode={}, listed={listed}",
            init.layers.len(),
            init.audio,
            password.is_some()
        );
        // Access first: no new frame may reach a viewer who lacks the new passcode.
        room.access.send_replace(Access { password, listed });
        room.gop.lock().unwrap().clear();
        room.init.send_replace(Some(init));
        loop {
            tokio::select! {
                s = conn.accept_uni() => {
                    let mut s = s?;
                    let room = room.clone();
                    tokio::spawn(async move {
                        if let Ok(buf) = s.quic_stream_mut().read_to_end(MAX_FRAME).await {
                            if let Some(h) = Header::parse(&buf).filter(|h| h.kind == KIND_VIDEO) {
                                let p = Packet { h, data: buf.into() };
                                room.cache(&p);
                                let _ = room.tx.send(p);
                            }
                        }
                    });
                }
                d = conn.receive_datagram() => {
                    let data = d?.payload();
                    if let Some(h) = Header::parse(&data).filter(|h| h.kind == KIND_AUDIO) {
                        let _ = room.tx.send(Packet { h, data });
                    }
                }
            }
        }
        #[allow(unreachable_code)]
        Ok::<_, anyhow::Error>(())
    }
    .await;
    let mut cur = room.publisher.lock().unwrap();
    if cur.as_ref().is_some_and(|c| c.stable_id() == id) {
        *cur = None;
        room.init.send_replace(None);
    }
    r
}

#[derive(serde::Deserialize)]
struct Pref {
    /// None = automatic.
    layer: Option<u8>,
}

/// First message from the viewer on the control stream.
#[derive(serde::Deserialize)]
struct ViewerHello {
    #[serde(default)]
    password: String,
}

/// Tells the viewer its passcode is not accepted, then hangs up.
async fn deny(conn: Connection, mut ctl: SendStream) -> Result<()> {
    ctl.write_all(&frame_json(&serde_json::json!({ "denied": true }))).await?;
    ctl.finish().await?;
    // The viewer closes on receipt; closing first could discard the message.
    let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
    conn.close(VarInt::from_u32(2), b"denied");
    Ok(())
}

async fn viewer(conn: Connection, room: Arc<Room>) -> Result<()> {
    // Subscribed before authentication so `gc` counts this viewer.
    let mut rx = room.tx.subscribe();
    let (mut ctl_send, mut ctl_recv) = conn.open_bi().await?.await?;
    let ViewerHello { password } =
        tokio::time::timeout(Duration::from_secs(10), read_json(&mut ctl_recv)).await??;
    if !password.is_empty() {
        // shortcut: a flood of wrong guesses also delays honest joins to this room; rate limit
        // by client address if that ever happens.
        let _turn = tokio::select! {
            t = room.auth.lock() => t,
            _ = conn.closed() => return Ok(()),
        };
        if !room.access.borrow().allows(&password) {
            tokio::time::sleep(Duration::from_secs(1)).await;
            return deny(conn, ctl_send).await;
        }
    } else if !room.access.borrow().allows(&password) {
        return deny(conn, ctl_send).await; // no passcode given: not a guess, no delay
    }

    rx = rx.resubscribe(); // skip what queued up during authentication (one receiver = one viewer)
    let mut access_rx = room.access.subscribe();
    let mut init_rx = room.init.subscribe();
    let (pref_tx, mut pref_rx) = watch::channel::<Option<u8>>(None);
    tokio::spawn(async move {
        while let Ok(p) = read_json::<Pref>(&mut ctl_recv).await {
            pref_tx.send_replace(p.layer);
        }
    });

    let mut fwd = Fwd::new(conn.clone(), room.clone(), password.clone());
    let init = init_rx.borrow_and_update().clone();
    fwd.reset(init.as_ref());
    ctl_send.write_all(&frame_json(&init)).await?;

    let mut revoked = false;
    loop {
        tokio::select! {
            // The passcode changed under this viewer.
            _ = async { let _ = access_rx.wait_for(|a| !a.allows(&password)).await; } => {
                revoked = true;
                break;
            }
            Ok(()) = init_rx.changed() => {
                let init = init_rx.borrow_and_update().clone();
                fwd.reset(init.as_ref());
                ctl_send.write_all(&frame_json(&init)).await?;
            }
            Ok(()) = pref_rx.changed() => {
                fwd.manual = *pref_rx.borrow_and_update();
                fwd.apply_manual();
                fwd.jump();
            }
            p = rx.recv() => match p {
                Ok(p) => fwd.on_packet(p),
                Err(broadcast::error::RecvError::Lagged(_)) => fwd.congestion(),
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = conn.closed() => break,
        }
    }
    fwd.cancel_inflight();
    if revoked {
        return deny(conn, ctl_send).await;
    }
    Ok(())
}

/// Per-viewer forwarding and adaptive layer selection.
struct Fwd {
    conn: Connection,
    room: Arc<Room>,
    /// What this viewer authenticated with, re-checked before anything is sent.
    password: String,
    n_layers: u8,
    /// Layer currently forwarded (None = waiting for a keyframe of `target`).
    cur: Option<u8>,
    target: u8,
    manual: Option<u8>,
    inflight: VecDeque<(Instant, JoinHandle<()>)>,
    gen_tx: watch::Sender<u64>,
    sent: u32,
    last_change: Instant,
    last_up: Instant,
    fails: u32,
}

impl Fwd {
    fn allowed(&self) -> bool {
        self.room.access.borrow().allows(&self.password)
    }

    fn new(conn: Connection, room: Arc<Room>, password: String) -> Self {
        let now = Instant::now();
        Fwd {
            conn,
            room,
            password,
            n_layers: 0,
            cur: None,
            target: 0,
            manual: None,
            inflight: VecDeque::new(),
            gen_tx: watch::channel(0).0,
            sent: 0,
            last_change: now,
            last_up: now - Duration::from_secs(3600),
            fails: 0,
        }
    }

    fn reset(&mut self, init: Option<&StreamInit>) {
        self.cancel_inflight();
        self.n_layers = init.map_or(0, |i| i.layers.len().min(255) as u8);
        self.cur = None;
        // Start one below the best: a 4K keyframe is a bad first impression on a weak link.
        self.target = self.n_layers.saturating_sub(1).min(1);
        self.apply_manual();
        self.last_change = Instant::now();
        self.jump();
    }

    /// Switch to `target` right now using the cached GOP instead of waiting for its next
    /// keyframe. Used on join and manual changes, not for congestion/probing (it is a burst).
    fn jump(&mut self) {
        if self.cur == Some(self.target) {
            return;
        }
        let mut gop = self.room.gop.lock().unwrap().get(self.target as usize).cloned().unwrap_or_default();
        if !gop.first().is_some_and(|k| k.h.key) {
            return;
        }
        gop.sort_by_key(|p| p.h.seq);
        self.cancel_inflight();
        self.cur = Some(self.target);
        for p in gop {
            self.send(p);
        }
    }

    fn apply_manual(&mut self) {
        if let Some(m) = self.manual {
            self.target = m.min(self.n_layers.saturating_sub(1));
        }
    }

    fn cancel_inflight(&mut self) {
        self.gen_tx.send_modify(|g| *g += 1);
        self.inflight.clear();
    }

    fn congestion(&mut self) {
        let now = Instant::now();
        self.cancel_inflight();
        self.cur = None;
        if self.manual.is_none() && self.target + 1 < self.n_layers {
            self.target += 1;
            if now - self.last_up < Duration::from_secs(15) {
                self.fails = (self.fails + 1).min(5);
            }
        }
        self.last_change = now;
    }

    fn maybe_upgrade(&mut self) {
        let since = self.last_change.elapsed();
        if since > Duration::from_secs(60) {
            self.fails = 0;
        }
        if self.manual.is_none()
            && self.cur == Some(self.target)
            && self.target > 0
            && since > Duration::from_secs(8 << self.fails)
        {
            // Keep forwarding the current layer until the next keyframe of the better one.
            self.target -= 1;
            self.last_change = Instant::now();
            self.last_up = self.last_change;
        }
    }

    fn congested(&mut self) -> bool {
        while self.inflight.front().is_some_and(|(_, h)| h.is_finished()) {
            self.inflight.pop_front();
        }
        let limit = self.conn.rtt() * 3 / 2 + Duration::from_millis(300);
        self.inflight.front().is_some_and(|(t, _)| t.elapsed() > limit)
    }

    fn on_packet(&mut self, p: Packet) {
        if !self.allowed() {
            return;
        }
        if p.h.kind == KIND_AUDIO {
            let _ = self.conn.send_datagram(p.data);
            return;
        }
        if p.data.len() <= HEADER_LEN || p.h.layer >= self.n_layers {
            return;
        }
        if p.h.key && p.h.layer == self.target && self.cur != Some(self.target) {
            self.cur = Some(self.target);
        }
        if self.cur != Some(p.h.layer) {
            return;
        }
        if self.congested() {
            self.congestion();
            return;
        }
        self.send(p);
        self.maybe_upgrade();
    }

    fn send(&mut self, p: Packet) {
        if !self.allowed() {
            return;
        }
        let conn = self.conn.clone();
        let mut gen_rx = self.gen_tx.subscribe();
        let gen_now = *gen_rx.borrow();
        self.sent = self.sent.wrapping_add(1);
        // shortcut: priority wraps after 2^31 frames (~1 year at 60 fps per viewer session).
        let prio = -((self.sent & 0x7fff_ffff) as i32);
        let h = tokio::spawn(async move {
            let Ok(opening) = conn.open_uni().await else { return };
            let Ok(mut s) = opening.await else { return };
            s.set_priority(prio);
            let cancelled = tokio::select! {
                _ = async {
                    if s.write_all(&p.data).await.is_ok() && s.finish().await.is_ok() {
                        // Resolves once the viewer acked every byte: true delivery time.
                        let _ = s.quic_stream_mut().stopped().await;
                    }
                } => false,
                _ = gen_rx.wait_for(|g| *g != gen_now) => true,
            };
            if cancelled {
                let _ = s.reset(VarInt::from_u32(0));
            }
        });
        self.inflight.push_back((Instant::now(), h));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passcode_gate() {
        assert!(Access::default().allows("") && Access::default().allows("anything"));
        let a = Access { password: Some("s3cret".into()), listed: false };
        assert!(a.allows("s3cret"));
        assert!(!a.allows("") && !a.allows("S3cret") && !a.allows("s3cret "));
    }

    #[test]
    fn listing_shows_only_live_listed_rooms() {
        let st = State { token: String::new(), rooms: Mutex::default() };
        for (name, listed, live) in [("b", true, true), ("hidden", false, true), ("off", true, false), ("a", true, true)] {
            let r = st.room(name);
            let password = (name == "a").then(|| "x".to_string());
            r.access.send_replace(Access { password, listed });
            r.init.send_replace(live.then(|| StreamInit { layers: vec![], audio: false, buffer_ms: 0 }));
        }
        let got: Vec<_> = st.listing().iter().map(|v| (v["name"].clone(), v["locked"].clone())).collect();
        assert_eq!(got, [("a".into(), true.into()), ("b".into(), false.into())]);
        assert!(!serde_json::to_string(&st.listing()).unwrap().contains("password"));
    }
}
