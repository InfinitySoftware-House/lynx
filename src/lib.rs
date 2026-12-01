//! Lynx wire protocol, shared by server and streamer (the browser viewer mirrors it in JS).
//!
//! Every media unit starts with a 16-byte header:
//! `[kind u8][layer u8][flags u8][0u8][seq u32 BE][ts_us u64 BE]`.
//! - Video: one QUIC uni stream per frame (no head-of-line blocking between frames;
//!   stale frames can be reset individually).
//! - Audio: one QUIC datagram per Opus packet, carrying the previous packet too
//!   (`[u16 BE len(cur)][cur][prev]`) so a single loss is recovered without retransmit.
//!   `layer` is the track (`AUDIO_SYSTEM`, `AUDIO_MIC`), each with its own `seq`: the viewer
//!   mixes the tracks it receives.
//! - Control: bidi stream with `[u32 BE len][json]` messages. The relay may answer a streamer
//!   with [`Upload`] messages. A viewer that sent `"notes": true` in its hello may send
//!   `{"note": Note}` and receives `{"note": {"by": id, ..Note}}` from the others, only while the
//!   streamer allows it (`StreamInit::annotations`). Notes never travel inside the video.

pub mod exclude;

pub const HEADER_LEN: usize = 16;
pub const KIND_VIDEO: u8 = 1;
pub const KIND_AUDIO: u8 = 2;
pub const FLAG_KEY: u8 = 1;
/// Audio track of the shared sound: what the computer plays, or the device chosen in its place.
pub const AUDIO_SYSTEM: u8 = 0;
/// Audio track of the microphone, sent beside the shared sound.
pub const AUDIO_MIC: u8 = 1;
/// Upper bound for one encoded frame (a 4K keyframe is well under this).
pub const MAX_FRAME: usize = 16 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Header {
    pub kind: u8,
    pub layer: u8,
    pub key: bool,
    pub seq: u32,
    pub ts_us: u64,
}

impl Header {
    pub fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[self.kind, self.layer, if self.key { FLAG_KEY } else { 0 }, 0]);
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.ts_us.to_be_bytes());
    }

    pub fn parse(b: &[u8]) -> Option<Header> {
        if b.len() < HEADER_LEN {
            return None;
        }
        Some(Header {
            kind: b[0],
            layer: b[1],
            key: b[2] & FLAG_KEY != 0,
            seq: u32::from_be_bytes(b[4..8].try_into().ok()?),
            ts_us: u64::from_be_bytes(b[8..16].try_into().ok()?),
        })
    }
}

/// One simulcast layer as announced by the streamer. Layers are ordered best first.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct LayerInfo {
    /// WebCodecs codec string, e.g. `av01.0.13M.08`.
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct StreamInit {
    pub layers: Vec<LayerInfo>,
    pub audio: bool,
    /// Anti-stutter delay the viewer adds before showing and playing, in ms; 0 = none.
    #[serde(default)]
    pub buffer_ms: u32,
    /// The picture is mostly text or code: viewers start with the sharpening upscaler on, unless
    /// they chose otherwise.
    #[serde(default)]
    pub sharp: bool,
    /// Viewers may draw on the picture; the relay passes their strokes on to the others.
    #[serde(default)]
    pub annotations: bool,
}

/// What the stream is for. Picks the defaults that trade fluidity against sharpness; every one
/// can still be set by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Profile {
    /// Mixed content: 60 fps at the usual quality.
    #[default]
    General,
    /// Text, code, documents: sharpness before motion.
    Text,
    /// Games: fluidity and a light load on the GPU the game is using.
    Gaming,
}

impl Profile {
    pub const ALL: [Profile; 3] = [Profile::General, Profile::Text, Profile::Gaming];
    /// Command-line names, in `ALL` order.
    pub const NAMES: [&'static str; 3] = ["general", "text", "gaming"];

    pub fn name(self) -> &'static str {
        Self::NAMES[self as usize]
    }

    pub fn parse(name: &str) -> Option<Profile> {
        Self::ALL.into_iter().find(|p| p.name() == name)
    }

    pub fn fps(self) -> u32 {
        if self == Profile::Text { 30 } else { 60 }
    }

    pub fn buffer_ms(self) -> u32 {
        if self == Profile::Gaming { 100 } else { 150 }
    }

    /// Simulcast layers for `default` (`source,1080:10000,...`). Text stays readable only on
    /// large pictures, so the layers under 720p are left out.
    pub fn layers(self, default: &str) -> String {
        if self != Profile::Text {
            return default.to_string();
        }
        let big = |item: &&str| {
            let h = item.split(':').next().unwrap_or("").trim();
            h == "source" || h.parse::<u32>().is_ok_and(|h| h >= 720)
        };
        default.split(',').filter(big).collect::<Vec<_>>().join(",")
    }

    /// Constant-quality target of NVENC (AV1 scale 0-63, H.264 scale 0-51; lower = sharper).
    pub fn cq(self, av1: bool) -> u32 {
        match (self == Profile::Text, av1) {
            (true, true) => 18,
            (true, false) => 16,
            (false, true) => 24,
            (false, false) => 21,
        }
    }

    /// Games leave GPU time to the game: one NVENC preset below the best for any size.
    /// From 120 fps up, one preset lighter again: NVENC must keep the pace, or the encoder
    /// becomes the bottleneck and frames are dropped.
    pub fn nvenc_preset(self, height: u32, fps: u32) -> &'static str {
        if fps >= 120 {
            if height > 1440 || self == Profile::Gaming { "p4" } else { "p5" }
        } else if height > 1440 || self == Profile::Gaming {
            "p5"
        } else {
            "p7"
        }
    }

    pub fn sharp(self) -> bool {
        self == Profile::Text
    }
}

/// Most points in one [`Note`]: a longer stroke is sent as several.
pub const MAX_NOTE_POINTS: usize = 32;
/// Colors a viewer can pick for a stroke: the viewer page owns the palette, this is its size.
pub const NOTE_COLORS: u8 = 6;

/// A piece of a stroke a viewer draws over the video, coordinates in 0..=1 of the picture.
/// Chunks of one stroke share `s` (per viewer); the viewer page fades them out after a few seconds.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct Note {
    /// Stroke id, chosen by the viewer.
    pub s: u32,
    /// Tool: 0 = pen, 1 = highlighter.
    pub t: u8,
    /// Color, an index into the palette.
    pub c: u8,
    /// Points: `x0, y0, x1, y1, ...`.
    pub p: Vec<f32>,
}

impl Note {
    /// Whether the relay may pass it on: nothing a viewer sends is trusted past this.
    pub fn valid(&self) -> bool {
        self.t < 2
            && self.c < NOTE_COLORS
            && !self.p.is_empty()
            && self.p.len() % 2 == 0
            && self.p.len() <= 2 * MAX_NOTE_POINTS
            && self.p.iter().all(|v| (0.0..=1.0).contains(v))
    }
}

/// First message from the streamer on its control stream.
#[derive(serde::Serialize, serde::Deserialize, Debug)]
pub struct PubHello {
    /// Passcode viewers must send; `None` = open room.
    pub password: Option<String>,
    /// Show the room in the relay's public list.
    pub listed: bool,
    /// The streamer follows [`Upload`] messages: it can stop sending layers nobody watches.
    #[serde(default)]
    pub pausable: bool,
    pub init: StreamInit,
}

/// From the relay to a `pausable` streamer: the layers to send from now on.
#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
pub struct Upload {
    /// One entry per layer, in `StreamInit` order.
    pub layers: Vec<bool>,
}

/// `[u32 BE len][json]` control message.
pub fn frame_json<T: serde::Serialize>(v: &T) -> Vec<u8> {
    let body = serde_json::to_vec(v).expect("serializable");
    let mut out = (body.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(&body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_travels_to_the_viewer_and_defaults_to_off() {
        let old: StreamInit = serde_json::from_str(r#"{"layers":[],"audio":true}"#).unwrap();
        assert_eq!(old.buffer_ms, 0);
        let sent = serde_json::to_value(StreamInit { buffer_ms: 250, ..old }).unwrap();
        assert_eq!(sent["buffer_ms"], 250);
    }

    #[test]
    fn profiles_trade_sharpness_for_fluidity() {
        assert_eq!(Profile::parse("text"), Some(Profile::Text));
        assert_eq!(Profile::parse("nope"), None);
        for p in Profile::ALL {
            assert_eq!(Profile::parse(p.name()), Some(p));
        }
        assert_eq!(Profile::default().fps(), 60, "the default keeps the old behavior");
        assert_eq!(Profile::default().cq(true), 24);
        assert!(Profile::Text.fps() < Profile::Gaming.fps());
        assert!(Profile::Text.cq(true) < Profile::General.cq(true));
        assert!(Profile::Text.cq(false) < Profile::General.cq(false));
        assert!(Profile::Text.sharp() && !Profile::Gaming.sharp() && !Profile::General.sharp());
        assert_eq!(Profile::General.nvenc_preset(1080, 60), "p7");
        assert_eq!(Profile::Gaming.nvenc_preset(1080, 60), "p5");
        assert_eq!(Profile::Text.nvenc_preset(2160, 30), "p5");
        assert_eq!(Profile::General.nvenc_preset(1080, 120), "p5");
        assert_eq!(Profile::General.nvenc_preset(2160, 120), "p4");
        assert_eq!(Profile::Gaming.nvenc_preset(720, 240), "p4");
    }

    #[test]
    fn text_layers_drop_the_small_ones() {
        let win = "source,1080:10000,720:4000,480:1500";
        assert_eq!(Profile::Text.layers(win), "source,1080:10000,720:4000");
        assert_eq!(Profile::Text.layers("source,720:4000,480:1500"), "source,720:4000");
        assert_eq!(Profile::Gaming.layers(win), win);
    }

    #[test]
    fn sharp_hint_defaults_to_off() {
        let old: StreamInit = serde_json::from_str(r#"{"layers":[],"audio":true}"#).unwrap();
        assert!(!old.sharp);
    }

    #[test]
    fn annotations_default_to_off_and_bad_notes_are_refused() {
        let old: StreamInit = serde_json::from_str(r#"{"layers":[],"audio":true}"#).unwrap();
        assert!(!old.annotations);
        let ok = Note { s: 1, t: 0, c: 0, p: vec![0.0, 0.5, 1.0, 1.0] };
        assert!(ok.valid());
        for bad in [
            Note { t: 2, ..ok.clone() },
            Note { c: NOTE_COLORS, ..ok.clone() },
            Note { p: vec![], ..ok.clone() },
            Note { p: vec![0.1], ..ok.clone() },
            Note { p: vec![1.5, 0.0], ..ok.clone() },
            Note { p: vec![f32::NAN, 0.0], ..ok.clone() },
            Note { p: vec![0.5; 2 * MAX_NOTE_POINTS + 2], ..ok.clone() },
        ] {
            assert!(!bad.valid(), "{bad:?}");
        }
    }

    #[test]
    fn older_streamer_is_never_asked_to_pause() {
        let old = r#"{"password":null,"listed":false,"init":{"layers":[],"audio":true}}"#;
        assert!(!serde_json::from_str::<PubHello>(old).unwrap().pausable);
    }

    #[test]
    fn header_roundtrip() {
        let h = Header { kind: KIND_VIDEO, layer: 2, key: true, seq: 0xdead_beef, ts_us: 1 << 40 };
        let mut b = Vec::new();
        h.write(&mut b);
        assert_eq!(b.len(), HEADER_LEN);
        assert_eq!(Header::parse(&b), Some(h));
        assert_eq!(Header::parse(&b[..15]), None);
    }
}
