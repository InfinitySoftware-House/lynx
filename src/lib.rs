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
//!   with [`Upload`] messages.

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
