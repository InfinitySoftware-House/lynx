//! Lynx relay server (SFU): one streamer publishes simulcast layers into a room,
//! every viewer gets the best layer its own connection can sustain.
//!
//! Per viewer: each frame goes out on its own QUIC stream. If the oldest
//! undelivered frame gets too old, all in-flight frames are reset (no stale
//! backlog, latency snaps back), the viewer drops one layer and resumes at
//! that layer's next keyframe. After a quiet period it probes one layer up.
//!
//! The streamer is told which layers somebody needs and uploads only those, plus the smallest.

use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU16, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use axum::{Json, Router, response::Html, routing::get};
use bytes::Bytes;
use clap::Parser;
use lynx::{HEADER_LEN, Header, KIND_AUDIO, KIND_VIDEO, MAX_FRAME, Note, PubHello, StreamInit, Upload, frame_json};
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

/// Layers the relay caches and can ask to pause; any beyond are forwarded and always uploaded.
const MAX_LAYERS: usize = 16;
/// How long a layer is still uploaded after its last viewer left, so that quality going back and
/// forth does not stop and restart it.
const LINGER: Duration = Duration::from_secs(5);

fn bit(layer: usize) -> u16 {
    if layer < MAX_LAYERS { 1 << layer } else { 0 }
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
    /// Until a layer's first keyframe lands it holds only the deltas that got here before it.
    gop: Mutex<Vec<Vec<Packet>>>,
    /// Layers the streamer was told not to send (bit per layer); changed only under `gop`'s lock.
    paused: AtomicU16,
    /// Per layer: how many viewers receive it or wait for it.
    want: watch::Sender<[u32; MAX_LAYERS]>,
    /// Strokes viewers draw, passed on to the other viewers (never to the video).
    notes: broadcast::Sender<(u64, Note)>,
    /// Hands out the ids that tell a viewer's own strokes from the others'.
    viewers: AtomicU64,
}

/// Strokes a viewer may send: a burst, then a steady rate. The rest is dropped.
struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Bucket {
    const BURST: f64 = 40.0;
    const PER_SEC: f64 = 40.0;

    fn new() -> Self {
        Bucket { tokens: Self::BURST, at: Instant::now() }
    }

    fn take(&mut self) -> bool {
        let now = Instant::now();
        self.tokens = (self.tokens + (now - self.at).as_secs_f64() * Self::PER_SEC).min(Self::BURST);
        self.at = now;
        let ok = self.tokens >= 1.0;
        if ok {
            self.tokens -= 1.0;
        }
        ok
    }
}

impl Room {
    fn cache(&self, p: &Packet) {
        let l = p.h.layer as usize;
        let mut g = self.gop.lock().unwrap();
        // A paused layer's last frames are still arriving: cached, they would be shown as current.
        if l >= MAX_LAYERS || self.paused.load(Ordering::Relaxed) & bit(l) != 0 {
            return;
        }
        if g.len() <= l {
            g.resize(l + 1, Vec::new());
        }
        let c = &mut g[l];
        // Frames are read concurrently, so they can land out of order: a keyframe is big, and the
        // small deltas that follow it often arrive first.
        if p.h.key {
            if c.first().is_none_or(|k| !k.h.key || p.h.seq >= k.h.seq) {
                c.retain(|f| f.h.seq > p.h.seq);
                c.insert(0, p.clone());
            }
        } else if c.first().is_none_or(|k| !k.h.key || p.h.seq > k.h.seq) {
            if c.len() >= 900 {
                c.clear(); // too long since a keyframe: an incomplete GOP is useless
            } else {
                c.push(p.clone());
            }
        }
    }

    /// Marks the layers in `mask` as paused and drops their cache, which is about to go stale.
    fn pause(&self, mask: u16) {
        let mut g = self.gop.lock().unwrap();
        self.paused.store(mask, Ordering::Relaxed);
        for (l, c) in g.iter_mut().enumerate() {
            if mask & bit(l) != 0 {
                c.clear();
            }
        }
    }

    /// The cached frames that follow the keyframe `key` and are already here.
    fn after(&self, key: &Header) -> Vec<Packet> {
        let g = self.gop.lock().unwrap();
        let c = g.get(key.layer as usize).map_or(&[][..], Vec::as_slice);
        if !c.first().is_some_and(|k| k.h.key && k.h.seq == key.seq) {
            return Vec::new();
        }
        let mut later = c[1..].to_vec();
        later.sort_by_key(|p| p.h.seq);
        later
    }
}

struct State {
    token: String,
    linger: Duration,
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
                    paused: AtomicU16::new(0),
                    want: watch::channel([0; MAX_LAYERS]).0,
                    notes: broadcast::channel(256).0,
                    viewers: AtomicU64::new(0),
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

    let state = Arc::new(State { token: args.token.clone(), linger: LINGER, rooms: Mutex::default() });
    let page_cfg = serde_json::json!({ "port": args.port, "certHash": cert_hash });
    let list_state = state.clone();
    let app = Router::new()
        .route("/", get(|| async { Html(include_str!("../../static/index.html")) }))
        .route("/watch", get(|| async { Html(include_str!("../../static/index.html")) }))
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
            let r = publisher(conn, st.room(room), st.linger).await;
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

/// Tells the streamer which layers to upload: those somebody receives or waits for, kept for
/// `linger` after the last one left, and always the smallest, so that whoever joins sees a picture
/// at once. Never returns.
async fn steer(mut ctl: SendStream, room: &Room, publisher: usize, n: usize, linger: Duration) {
    use tokio::time::Instant;
    let mut want = room.want.subscribe();
    let mut unwanted_since = [None::<Instant>; MAX_LAYERS];
    let mut sent = vec![true; n];
    loop {
        let counts = *want.borrow_and_update();
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let mut layers = vec![true; n];
        for (l, upload) in layers.iter_mut().enumerate().take(MAX_LAYERS.min(n.saturating_sub(1))) {
            if counts[l] > 0 {
                unwanted_since[l] = None;
                continue;
            }
            let until = *unwanted_since[l].get_or_insert(now) + linger;
            *upload = until > now;
            if *upload {
                next = Some(next.map_or(until, |t| t.min(until)));
            }
        }
        if layers != sent {
            {
                // A streamer that has just been replaced must not pause its successor's layers.
                let current = room.publisher.lock().unwrap();
                if current.as_ref().is_none_or(|c| c.stable_id() != publisher) {
                    break;
                }
                room.pause(layers.iter().enumerate().filter(|(_, on)| !**on).fold(0, |m, (l, _)| m | bit(l)));
            }
            if ctl.write_all(&frame_json(&Upload { layers: layers.clone() })).await.is_err() {
                break;
            }
            sent = layers;
        }
        tokio::select! {
            r = want.changed() => if r.is_err() { break },
            _ = tokio::time::sleep_until(next.unwrap_or(now)), if next.is_some() => {}
        }
    }
    std::future::pending().await
}

async fn publisher(conn: Connection, room: Arc<Room>, linger: Duration) -> Result<()> {
    let id = conn.stable_id();
    if let Some(old) = room.publisher.lock().unwrap().replace(conn.clone()) {
        old.close(VarInt::from_u32(1), b"replaced by new streamer");
    }
    let r = async {
        let (ctl_send, mut ctl) = conn.accept_bi().await?;
        let PubHello { password, listed, pausable, init } = read_json(&mut ctl).await?;
        eprintln!(
            "streamer up: {} layers, audio={}, passcode={}, listed={listed}",
            init.layers.len(),
            init.audio,
            password.is_some()
        );
        // Access first: no new frame may reach a viewer who lacks the new passcode.
        room.access.send_replace(Access { password, listed });
        room.pause(0);
        room.gop.lock().unwrap().clear();
        let n = init.layers.len();
        room.init.send_replace(Some(init));
        let steering = async {
            match pausable {
                true => steer(ctl_send, &room, id, n, linger).await,
                // Holds the stream open: an older streamer expects nothing on it.
                false => {
                    let _open = ctl_send;
                    std::future::pending().await
                }
            }
        };
        tokio::pin!(steering);
        loop {
            tokio::select! {
                _ = &mut steering => {}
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
    /// Layer asked for from the start (one past the end = the smallest); previews use it so as not
    /// to wake a bigger one.
    #[serde(default)]
    layer: Option<u8>,
    /// The page can draw and show annotations; an older one gets none.
    #[serde(default)]
    notes: bool,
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
    let ViewerHello { password, layer, notes } =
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
    let id = room.viewers.fetch_add(1, Ordering::Relaxed);
    let mut note_rx = room.notes.subscribe();
    let from = room.clone();
    tokio::spawn(async move {
        let mut bucket = Bucket::new();
        while let Ok(m) = read_json::<serde_json::Value>(&mut ctl_recv).await {
            if let Some(n) = m.get("note") {
                let allowed = from.init.borrow().as_ref().is_some_and(|i| i.annotations);
                if let Ok(n) = serde_json::from_value::<Note>(n.clone())
                    && notes
                    && allowed
                    && n.valid()
                    && bucket.take()
                {
                    let _ = from.notes.send((id, n));
                }
            } else if let Ok(p) = serde_json::from_value::<Pref>(m) {
                pref_tx.send_replace(p.layer);
            }
        }
    });

    let mut fwd = Fwd::new(conn.clone(), room.clone(), password.clone());
    fwd.manual = layer;
    let init = init_rx.borrow_and_update().clone();
    fwd.reset(init.as_ref());
    ctl_send.write_all(&frame_json(&init)).await?;

    let mut revoked = false;
    loop {
        fwd.declare();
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
            n = note_rx.recv() => match n {
                // Only while the streamer allows it: switched off, strokes still in flight are dropped.
                Ok((by, n)) if notes && by != id && room.init.borrow().as_ref().is_some_and(|i| i.annotations) => {
                    let msg = serde_json::json!({ "note": { "by": by, "s": n.s, "t": n.t, "c": n.c, "p": n.p } });
                    ctl_send.write_all(&frame_json(&msg)).await?;
                }
                _ => {}
            },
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
    /// Layers counted in the room's `want` on behalf of this viewer.
    declared: u16,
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
            declared: 0,
        }
    }

    /// Records in the room which layers this viewer receives or waits for.
    fn declare(&mut self) {
        let mask = if self.n_layers == 0 {
            0
        } else {
            bit(self.target.into()) | self.cur.map_or(0, |l| bit(l.into()))
        };
        let old = std::mem::replace(&mut self.declared, mask);
        if mask != old {
            self.room.want.send_modify(|count| {
                for (l, c) in count.iter_mut().enumerate() {
                    *c = *c + u32::from(mask & bit(l) != 0) - u32::from(old & bit(l) != 0);
                }
            });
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
        if self.cur == Some(self.target) || self.send_cached(self.target) {
            return;
        }
        // Nothing of the target yet (nobody was watching it): show the smallest layer, which is
        // always uploaded, until the target's keyframe arrives.
        if self.cur.is_none() && self.n_layers > 0 {
            self.send_cached(self.n_layers - 1);
        }
    }

    /// Moves to `layer` if its group of pictures is here.
    fn send_cached(&mut self, layer: u8) -> bool {
        let mut gop = self.room.gop.lock().unwrap().get(layer as usize).cloned().unwrap_or_default();
        if !gop.first().is_some_and(|k| k.h.key) {
            return false;
        }
        gop.sort_by_key(|p| p.h.seq);
        self.cancel_inflight();
        self.cur = Some(layer);
        for p in gop {
            self.send(p);
        }
        true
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
        let switching = p.h.key && p.h.layer == self.target && self.cur != Some(self.target);
        if switching {
            self.cur = Some(self.target);
        }
        if self.cur != Some(p.h.layer) {
            return;
        }
        if self.congested() {
            self.congestion();
            return;
        }
        // Deltas that overtook this keyframe were skipped while another layer was being sent. One
        // still queued behind it goes out twice; the viewer ignores the repeat.
        let early = if switching { self.room.after(&p.h) } else { Vec::new() };
        self.send(p);
        for p in early {
            self.send(p);
        }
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

impl Drop for Fwd {
    fn drop(&mut self) {
        self.n_layers = 0;
        self.declare();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lynx::{LayerInfo, PubHello};
    use wtransport::{ClientConfig, tls::Sha256Digest};

    const WAIT: Duration = Duration::from_secs(5);

    /// The relay on a free local port, plus what a client needs to reach it.
    fn relay() -> (Arc<State>, u16, Sha256Digest) {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let identity = Identity::self_signed(["127.0.0.1"]).unwrap();
        let hash = identity.certificate_chain().as_slice()[0].hash();
        let mut config = ServerConfig::builder().with_bind_default(0).with_identity(identity).build();
        config.quic_config_mut().transport_config(Arc::new(transport()));
        let endpoint = Endpoint::server(config).unwrap();
        let port = endpoint.local_addr().unwrap().port();
        let linger = Duration::from_millis(200);
        let state = Arc::new(State { token: "t".into(), linger, rooms: Mutex::default() });
        let st = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::spawn(handle(endpoint.accept().await, st.clone()));
            }
        });
        (state, port, hash)
    }

    async fn dial(port: u16, hash: &Sha256Digest, path: &str) -> Connection {
        let config = ClientConfig::builder().with_bind_default().with_server_certificate_hashes([hash.clone()]).build();
        Endpoint::client(config).unwrap().connect(format!("https://127.0.0.1:{port}/{path}")).await.unwrap()
    }

    /// Connects a streamer announcing these layers and waits until the room is live.
    async fn publish(
        st: &State,
        port: u16,
        hash: &Sha256Digest,
        heights: &[u32],
        pausable: bool,
    ) -> (Connection, SendStream, RecvStream) {
        let conn = dial(port, hash, "pub/r?token=t").await;
        let (mut ctl, from_relay) = conn.open_bi().await.unwrap().await.unwrap();
        let layer = |height| LayerInfo { codec: "avc1.640028".into(), width: height * 16 / 9, height, fps: 60, kbps: height };
        let init = StreamInit {
            layers: heights.iter().map(|h| layer(*h)).collect(),
            audio: false,
            buffer_ms: 0,
            sharp: false,
            annotations: true,
        };
        let hello = PubHello { password: None, listed: false, pausable, init };
        ctl.write_all(&frame_json(&hello)).await.unwrap();
        let room = st.room("r");
        tokio::time::timeout(WAIT, room.init.subscribe().wait_for(Option::is_some)).await.unwrap().unwrap();
        (conn, ctl, from_relay)
    }

    /// Reads what the relay asks the streamer to upload until it asks for `layers`.
    async fn asked(from_relay: &mut RecvStream, layers: &[bool]) {
        let find = async { while read_json::<Upload>(from_relay).await.unwrap().layers != layers {} };
        tokio::time::timeout(WAIT, find).await.unwrap_or_else(|_| panic!("never asked for {layers:?}"));
    }

    /// Sends one frame and returns its wire bytes once the relay has taken it in.
    async fn send_frame(st: &State, conn: &Connection, layer: u8, key: bool, seq: u32) -> Vec<u8> {
        let mut arrived = st.room("r").tx.subscribe();
        let mut wire = Vec::new();
        Header { kind: KIND_VIDEO, layer, key, seq, ts_us: u64::from(seq) * 16_000 }.write(&mut wire);
        // A keyframe is much bigger than a delta: that is why a delta can overtake it.
        wire.extend((0..if key { 200_000 } else { 2_000 }).map(|i| (i as u32 + seq) as u8));
        let mut s = conn.open_uni().await.unwrap().await.unwrap();
        s.write_all(&wire).await.unwrap();
        s.finish().await.unwrap();
        tokio::time::timeout(WAIT, arrived.recv()).await.unwrap().unwrap();
        wire
    }

    /// Joins as a viewer; returns once the relay is forwarding to it.
    async fn watch(port: u16, hash: &Sha256Digest) -> (Connection, SendStream, RecvStream) {
        join(port, hash, serde_json::json!({ "password": "" })).await
    }

    async fn join(port: u16, hash: &Sha256Digest, hello: serde_json::Value) -> (Connection, SendStream, RecvStream) {
        let conn = dial(port, hash, "watch/r").await;
        let (mut send, mut recv) = tokio::time::timeout(WAIT, conn.accept_bi()).await.unwrap().unwrap();
        send.write_all(&frame_json(&hello)).await.unwrap();
        let init: Option<StreamInit> = tokio::time::timeout(WAIT, read_json(&mut recv)).await.unwrap().unwrap();
        assert!(init.is_some());
        (conn, send, recv)
    }

    /// The next `n` frames this viewer receives, oldest first.
    async fn receive(conn: &Connection, n: usize) -> Vec<Vec<u8>> {
        let mut got = Vec::new();
        while got.len() < n {
            let mut s = tokio::time::timeout(WAIT, conn.accept_uni()).await.expect("frame missing").unwrap();
            got.push(s.quic_stream_mut().read_to_end(MAX_FRAME).await.unwrap());
        }
        got.sort_by_key(|b| Header::parse(b).map(|h| (h.layer, h.seq)));
        got
    }

    #[tokio::test]
    async fn one_upload_reaches_every_viewer_byte_for_byte() {
        let (st, port, hash) = relay();
        let (cam, _ctl, _from_relay) = publish(&st, port, &hash, &[1080, 480], false).await;
        // Automatic viewers start one step below the best layer.
        let mut viewers = Vec::new();
        for _ in 0..3 {
            viewers.push(watch(port, &hash).await);
        }
        let mut sent = Vec::new();
        for (key, seq) in [(true, 0), (false, 1), (false, 2)] {
            send_frame(&st, &cam, 0, key, seq).await;
            sent.push(send_frame(&st, &cam, 1, key, seq).await);
        }
        for (conn, ..) in &viewers {
            assert_eq!(receive(conn, 3).await, sent);
        }
    }

    #[tokio::test]
    async fn delta_that_overtakes_its_keyframe_is_not_lost() {
        let (st, port, hash) = relay();
        let (cam, _ctl, _from_relay) = publish(&st, port, &hash, &[1080, 480], false).await;
        let (early_bird, ..) = watch(port, &hash).await;
        // First keyframe of the stream: the viewer is waiting for it.
        let delta = send_frame(&st, &cam, 1, false, 1).await;
        let key = send_frame(&st, &cam, 1, true, 0).await;
        assert_eq!(receive(&early_bird, 2).await, [key, delta]);

        // A later keyframe: whoever joins afterwards gets the whole group from the cache.
        let delta = send_frame(&st, &cam, 1, false, 3).await;
        let key = send_frame(&st, &cam, 1, true, 2).await;
        let (late, ..) = watch(port, &hash).await;
        assert_eq!(receive(&late, 2).await, [key, delta]);
    }

    #[tokio::test]
    async fn only_the_layers_somebody_needs_are_uploaded() {
        let (st, port, hash) = relay();
        let (cam, _ctl, mut relay_says) = publish(&st, port, &hash, &[1080, 720, 480], true).await;
        send_frame(&st, &cam, 1, true, 0).await;
        // Nobody watches: only the smallest layer stays.
        asked(&mut relay_says, &[false, false, true]).await;
        let small = send_frame(&st, &cam, 2, true, 0).await;

        // A newcomer wants the middle layer. It sees the small one at once, not the middle
        // layer's picture from before the pause, and moves up at the next keyframe.
        let (viewer, mut ctl, _from_relay) = watch(port, &hash).await;
        asked(&mut relay_says, &[false, true, true]).await;
        assert_eq!(receive(&viewer, 1).await, [small]);
        let middle = send_frame(&st, &cam, 1, true, 5).await;
        assert_eq!(receive(&viewer, 1).await, [middle]);

        ctl.write_all(&frame_json(&serde_json::json!({ "layer": 0 }))).await.unwrap();
        asked(&mut relay_says, &[true, true, true]).await;
        viewer.close(VarInt::from_u32(0), b"");
        asked(&mut relay_says, &[false, false, true]).await;

        // A preview names the smallest layer on joining, and so wakes nothing else.
        let small = send_frame(&st, &cam, 2, true, 7).await;
        let (preview, ..) = join(port, &hash, serde_json::json!({ "password": "", "layer": 255 })).await;
        assert_eq!(receive(&preview, 1).await, [small]);
        assert_eq!(st.room("r").want.borrow()[..3], [0, 0, 1]);
    }

    /// Waits for the next control message on a viewer's stream and returns its `note`.
    async fn note_from(recv: &mut RecvStream) -> Option<serde_json::Value> {
        let m: serde_json::Value = tokio::time::timeout(Duration::from_millis(700), read_json(recv)).await.ok()?.ok()?;
        m.get("note").cloned()
    }

    #[tokio::test]
    async fn strokes_reach_the_other_viewers_only_while_allowed() {
        let (st, port, hash) = relay();
        let (_cam, _ctl, _from_relay) = publish(&st, port, &hash, &[480], false).await;
        let hello = serde_json::json!({ "password": "", "notes": true });
        let (_a, mut a_send, mut a_recv) = join(port, &hash, hello.clone()).await;
        let (_b, _b_send, mut b_recv) = join(port, &hash, hello).await;
        let (_old, _old_send, mut old_recv) = watch(port, &hash).await; // does not ask for notes

        let stroke = serde_json::json!({ "note": { "s": 7, "t": 1, "c": 2, "p": [0.1, 0.2, 0.3, 0.4] } });
        a_send.write_all(&frame_json(&stroke)).await.unwrap();
        let got = note_from(&mut b_recv).await.expect("the other viewer sees it");
        assert_eq!((got["s"].clone(), got["t"].clone(), got["c"].clone()), (7.into(), 1.into(), 2.into()));
        assert_eq!(got["p"].as_array().unwrap().len(), 4);
        assert!(note_from(&mut a_recv).await.is_none(), "not echoed to its author");
        assert!(note_from(&mut old_recv).await.is_none(), "a page that cannot show it gets nothing");

        // Out of range or unknown tool: dropped.
        for bad in [
            serde_json::json!({ "note": { "s": 8, "t": 0, "c": 0, "p": [2.0, 0.2] } }),
            serde_json::json!({ "note": { "s": 8, "t": 9, "c": 0, "p": [0.2, 0.2] } }),
        ] {
            a_send.write_all(&frame_json(&bad)).await.unwrap();
        }
        assert!(note_from(&mut b_recv).await.is_none());

        // The streamer switches them off: the stream is announced again, and strokes stop.
        let mut init = st.room("r").init.borrow().clone().unwrap();
        init.annotations = false;
        st.room("r").init.send_replace(Some(init));
        let m: StreamInit = read_json(&mut b_recv).await.unwrap();
        assert!(!m.annotations);
        a_send.write_all(&frame_json(&stroke)).await.unwrap();
        assert!(note_from(&mut b_recv).await.is_none());
    }

    #[test]
    fn a_viewer_cannot_flood_with_strokes() {
        let mut b = Bucket::new();
        let sent = (0..1000).filter(|_| b.take()).count();
        assert!((40..=50).contains(&sent), "{sent}");
    }

    #[test]
    fn passcode_gate() {
        assert!(Access::default().allows("") && Access::default().allows("anything"));
        let a = Access { password: Some("s3cret".into()), listed: false };
        assert!(a.allows("s3cret"));
        assert!(!a.allows("") && !a.allows("S3cret") && !a.allows("s3cret "));
    }

    #[test]
    fn listing_shows_only_live_listed_rooms() {
        let st = State { token: String::new(), linger: LINGER, rooms: Mutex::default() };
        for (name, listed, live) in [("b", true, true), ("hidden", false, true), ("off", true, false), ("a", true, true)] {
            let r = st.room(name);
            let password = (name == "a").then(|| "x".to_string());
            r.access.send_replace(Access { password, listed });
            r.init.send_replace(live.then(|| StreamInit { layers: vec![], audio: false, buffer_ms: 0, sharp: false, annotations: false }));
        }
        let got: Vec<_> = st.listing().iter().map(|v| (v["name"].clone(), v["locked"].clone())).collect();
        assert_eq!(got, [("a".into(), true.into()), ("b".into(), false.into())]);
        assert!(!serde_json::to_string(&st.listing()).unwrap().contains("password"));
    }
}
