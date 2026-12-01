//! Lynx Studio, the streamer (Windows, macOS): desktop capture -> hardware encoder -> QUIC to the relay.
//!
//! Windows video path: `gfxcapture` (Windows Graphics Capture,
//! frames stay on the GPU, lower simulcast layers scaled on the GPU) feeds the hardware
//! encoder directly, one ffmpeg per layer, read from its stdout as IVF (AV1: zero-latency
//! framing) or Annex B (H.264).
//! macOS video path (screen only): `avfoundation` -> CPU scaling -> VideoToolbox H.264, one ffmpeg
//! for all layers, each read as Annex B from a Unix socket.
//! Audio: up to two tracks, system sound and microphone. Each is cpal (WASAPI or Core Audio;
//! loopback of a playback device, or a recording device) -> volume -> its own ffmpeg (Opus 10 ms)
//! -> QUIC datagrams. The viewer mixes them.

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!("lynx-stream only runs on Windows and macOS.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    // No arguments (double click): settings window.
    if std::env::args_os().len() == 1 {
        return gui::run();
    }
    app::main()
}

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    // No arguments (double click on the app): settings window.
    if std::env::args_os().len() == 1 {
        return gui::run();
    }
    app::main()
}

#[cfg(any(windows, target_os = "macos"))]
#[path = "../gui.rs"]
mod gui;

#[cfg(target_os = "macos")]
#[path = "../mac.rs"]
mod mac;

/// Answer to the screen prompt: empty = screen 0 (primary), else an index below `n`.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_choice(input: &str, n: usize) -> Option<usize> {
    let s = input.trim();
    if s.is_empty() {
        return (n > 0).then_some(0);
    }
    s.parse().ok().filter(|&i| i < n)
}

/// Window meant by `--window`: the one with exactly that title, else the only one containing it.
#[cfg_attr(not(windows), allow(dead_code))]
fn find_title(titles: &[&str], query: &str) -> Option<usize> {
    let q = query.to_lowercase();
    let only = |hit: &dyn Fn(String) -> bool| {
        let mut hits = (0..titles.len()).filter(|&i| hit(titles[i].to_lowercase()));
        hits.next().filter(|_| hits.next().is_none())
    };
    only(&|t| t == q).or_else(|| only(&|t| t.contains(&q))).filter(|_| !q.is_empty())
}

/// Frame size in ffmpeg's description of the captured stream, whose format starts with `video`.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn captured_size(log: &str, video: &str) -> Option<(u32, u32)> {
    let line = log.lines().find(|l| l.split_once("Video: ").is_some_and(|(_, f)| f.starts_with(video)))?;
    line.split([' ', ',']).filter_map(|t| t.split_once('x')).find_map(|(w, h)| {
        // A pixel format tag such as `0x3231564E` is not a size.
        Some((w.parse().ok().filter(|&w| w > 0)?, h.parse().ok()?))
    })
}

/// Number of screens in the output of `ffmpeg -list_devices true -f avfoundation`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn avf_screens(log: &str) -> usize {
    log.lines().filter(|l| l.contains("] Capture screen ")).count()
}

/// Size a Mac screen is sent at: its shape, no side longer than 1920, even sides.
// shortcut: layers are scaled on the CPU and the M1 Pro encoder reaches about 42 fps with a
// 3024x1964 layer among four; 1920 wide with two lower layers reaches about 90. Offer larger
// sizes once scaling and encoding keep up (scale_vt, or a newer chip).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn mac_size(w: u32, h: u32) -> (u32, u32) {
    let k = (1920.0 / w.max(h) as f64).min(1.0);
    let even = |v: u32| (v as f64 * k).round() as u32 & !1;
    (even(w), even(h))
}

/// A DirectShow video device: webcam, capture card, virtual camera.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
struct VideoDevice {
    /// Stable identifier (ffmpeg's "alternative name").
    id: String,
    name: String,
}

/// One way a video device can deliver pictures.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
struct Mode {
    /// `vcodec=...` or `pixel_format=...`
    format: String,
    width: u32,
    height: u32,
    max_fps: f64,
}

/// The video devices in the output of `ffmpeg -list_devices true -f dshow`.
#[cfg_attr(not(windows), allow(dead_code))]
fn dshow_devices(log: &str) -> Vec<VideoDevice> {
    let mut out = Vec::new();
    let mut name = None;
    for line in log.lines() {
        if let Some((_, rest)) = line.split_once("Alternative name \"") {
            if let (Some(name), Some(id)) = (name.take(), rest.trim_end().strip_suffix('"')) {
                out.push(VideoDevice { id: id.to_string(), name });
            }
        } else if let Some((_, rest)) = line.split_once("] \"") {
            // Some virtual cameras are listed as "(none)".
            let rest = rest.trim_end();
            name = rest.strip_suffix("\" (video)").or_else(|| rest.strip_suffix("\" (none)")).map(String::from);
        }
    }
    out
}

/// The modes in the output of `ffmpeg -list_options true -f dshow`.
#[cfg_attr(not(windows), allow(dead_code))]
fn dshow_modes(log: &str) -> Vec<Mode> {
    let parse = |line: &str| {
        let mut words = line.split_whitespace();
        let format = words.find(|w| w.starts_with("vcodec=") || w.starts_with("pixel_format="))?.to_string();
        let (_, max) = line.split_once(" max s=")?;
        let mut max = max.split_whitespace();
        let (w, h) = max.next()?.split_once('x')?;
        let max_fps = max.next()?.strip_prefix("fps=")?.parse().ok()?;
        Some(Mode { format, width: w.parse().ok()?, height: h.parse().ok()?, max_fps })
    };
    log.lines().filter_map(parse).collect()
}

/// The mode to ask for: smooth (24 fps or more) before large, then the largest picture, then the
/// most fps up to `want`, then uncompressed before MJPEG before the rest.
#[cfg_attr(not(windows), allow(dead_code))]
fn pick_mode(modes: &[Mode], want: u32) -> Option<&Mode> {
    let key = |m: &Mode| {
        let fps = m.max_fps.min(want as f64);
        let format = match m.format.as_str() {
            f if f.starts_with("pixel_format=") => 2,
            "vcodec=mjpeg" => 1,
            _ => 0,
        };
        (fps >= 23.9, m.width as u64 * m.height as u64, (fps * 100.0) as u64, format)
    };
    modes.iter().max_by_key(|m| key(m))
}

/// Header of an endless WAV stream (`tag`: 1 = integer, 3 = float samples). Raw PCM would do,
/// but ffmpeg reads it in ~85 ms blocks and the audio leaves in bursts; its WAV reader takes `-max_size`.
#[cfg_attr(not(windows), allow(dead_code))]
fn wav_header(tag: u16, rate: u32, ch: u16, bytes: u16) -> Vec<u8> {
    let block = ch * bytes;
    let mut h = b"RIFF\xff\xff\xff\xffWAVEfmt ".to_vec();
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&tag.to_le_bytes());
    h.extend_from_slice(&ch.to_le_bytes());
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&(rate * block as u32).to_le_bytes());
    h.extend_from_slice(&block.to_le_bytes());
    h.extend_from_slice(&(bytes * 8).to_le_bytes());
    h.extend_from_slice(b"data\xff\xff\xff\xff");
    h
}

/// Longest side of a preview picture: more costs too much to move between processes.
const PREVIEW_MAX: u32 = 2560;

/// Size of the preview of a `w` x `h` source: the source's own up to `PREVIEW_MAX`, even sides.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn preview_size(w: u32, h: u32) -> (u32, u32) {
    let k = (f64::from(PREVIEW_MAX) / f64::from(w.max(h))).min(1.0);
    let even = |v: u32| ((f64::from(v) * k).round() as u32 & !1).max(2);
    (even(w), even(h))
}

/// What the preview's output starts with, before the RGBA pictures: their size.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn preview_header(w: u32, h: u32) -> [u8; 12] {
    let mut out = *b"LXPV\0\0\0\0\0\0\0\0";
    out[4..8].copy_from_slice(&w.to_le_bytes());
    out[8..].copy_from_slice(&h.to_le_bytes());
    out
}

/// The size in a `preview_header`.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn read_preview_header(header: &[u8; 12]) -> Option<(u32, u32)> {
    let side = |at: usize| {
        let v = u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
        (1..=PREVIEW_MAX).contains(&v).then_some(v)
    };
    header.starts_with(b"LXPV").then(|| Some((side(4)?, side(8)?)))?
}

/// Highest volume of an audio track, in percent of the captured level.
const MAX_VOLUME: u32 = 200;

/// Applies a volume in percent to native-endian samples (`tag` and `bytes` as in `wav_header`),
/// clipping at full scale. 100 leaves them untouched.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn apply_volume(data: &mut [u8], tag: u16, bytes: u16, percent: u32) {
    if percent == 100 {
        return;
    }
    match (tag, bytes) {
        (3, 4) => {
            let k = percent as f32 / 100.0;
            for s in data.chunks_exact_mut(4) {
                let v = f32::from_ne_bytes([s[0], s[1], s[2], s[3]]);
                s.copy_from_slice(&(v * k).clamp(-1.0, 1.0).to_ne_bytes());
            }
        }
        (1, 2) => {
            for s in data.chunks_exact_mut(2) {
                let v = i64::from(i16::from_ne_bytes([s[0], s[1]])) * i64::from(percent) / 100;
                s.copy_from_slice(&(v.clamp(i16::MIN.into(), i16::MAX.into()) as i16).to_ne_bytes());
            }
        }
        (1, 4) => {
            for s in data.chunks_exact_mut(4) {
                let v = i64::from(i32::from_ne_bytes([s[0], s[1], s[2], s[3]])) * i64::from(percent) / 100;
                s.copy_from_slice(&(v.clamp(i32::MIN.into(), i32::MAX.into()) as i32).to_ne_bytes());
            }
        }
        _ => unreachable!("sample format refused before capturing"),
    }
}

/// The line the settings window writes to the running streamer to change a track's volume.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn volume_line(track: u8, percent: u32) -> String {
    format!("volume {track} {percent}")
}

/// Track and percent of a `volume_line`.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn parse_volume_line(line: &str) -> Option<(usize, u32)> {
    let (track, percent) = line.trim().strip_prefix("volume ")?.split_once(' ')?;
    let track = track.parse().ok().filter(|&t| t < 2)?;
    Some((track, percent.parse::<u32>().ok()?.min(MAX_VOLUME)))
}

/// Queues sound for direct listening; past `cap` bytes the oldest go, so the delay cannot grow.
// shortcut: the two devices' clocks are not matched, so a rare click; resample if it is audible.
#[cfg_attr(not(windows), allow(dead_code))]
fn hear_push(q: &mut std::collections::VecDeque<u8>, data: &[u8], cap: usize, block: usize) {
    q.extend(data);
    if q.len() > cap {
        let keep = cap / 2 / block * block;
        q.drain(..q.len() - keep);
    }
}

/// Fills the output with queued sound, silence where there is none.
#[cfg_attr(not(windows), allow(dead_code))]
fn hear_pop(q: &mut std::collections::VecDeque<u8>, out: &mut [u8]) {
    let n = out.len().min(q.len());
    for (o, b) in out.iter_mut().zip(q.drain(..n)) {
        *o = b;
    }
    out[n..].fill(0);
}

/// Splits an Ogg stream into packets (Opus over Ogg from ffmpeg).
#[cfg_attr(not(windows), allow(dead_code))]
fn ogg_packets(mut r: impl std::io::Read, mut f: impl FnMut(Vec<u8>)) -> std::io::Result<()> {
    let mut pkt = Vec::new();
    loop {
        let mut h = [0u8; 27];
        r.read_exact(&mut h)?;
        if &h[..4] != b"OggS" {
            return Err(std::io::Error::other("bad ogg page"));
        }
        let mut segs = vec![0u8; h[26] as usize];
        r.read_exact(&mut segs)?;
        for s in segs {
            let start = pkt.len();
            pkt.resize(start + s as usize, 0);
            r.read_exact(&mut pkt[start..])?;
            if s < 255 {
                f(std::mem::take(&mut pkt));
            }
        }
    }
}

/// Keyframe test for one IVF AV1 temporal unit: NVENC repeats the sequence
/// header OBU (type 1) on every keyframe.
#[cfg_attr(not(windows), allow(dead_code))]
fn av1_is_key(tu: &[u8]) -> bool {
    let mut p = 0;
    while p < tu.len() {
        let h = tu[p];
        let ty = (h >> 3) & 15;
        if ty == 1 {
            return true;
        }
        p += 1 + ((h >> 2) & 1) as usize;
        if h & 2 == 0 {
            return false; // no size field: last OBU
        }
        let (mut len, mut shift) = (0usize, 0);
        while p < tu.len() {
            let c = tu[p];
            p += 1;
            len |= ((c & 127) as usize) << shift;
            shift += 7;
            if c & 128 == 0 || shift > 56 {
                break;
            }
        }
        p += len;
    }
    false
}

/// Splits Annex B H.264 into access units at each AUD (ffmpeg `-aud 1`).
/// Returns complete AUs; keeps the trailing partial one in `buf`.
#[cfg_attr(not(windows), allow(dead_code))]
fn h264_split(buf: &mut Vec<u8>) -> Vec<(Vec<u8>, bool)> {
    let mut auds = Vec::new();
    let mut i = 0;
    while i + 3 < buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
            if buf[i + 3] & 0x1f == 9 {
                // include a 4th leading zero of a 4-byte start code
                auds.push(if i > 0 && buf[i - 1] == 0 { i - 1 } else { i });
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for w in auds.windows(2) {
        let au = buf[w[0]..w[1]].to_vec();
        let key = au.windows(4).any(|x| x[0] == 0 && x[1] == 0 && x[2] == 1 && x[3] & 0x1f == 5);
        out.push((au, key));
    }
    if auds.len() >= 2 {
        buf.drain(..auds[auds.len() - 1]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_devices_are_listed() {
        let log = "[in#0 @ 1] \"Cam A\" (video)\n[in#0 @ 1]   Alternative name \"@device_a\"\n\
                   [in#0 @ 1] \"Mic\" (audio)\n[in#0 @ 1]   Alternative name \"@device_m\"\n\
                   [in#0 @ 1] \"Virtual\" (none)\r\n[in#0 @ 1]   Alternative name \"@device_v\"\r\n";
        let got: Vec<_> = dshow_devices(log).into_iter().map(|d| (d.name, d.id)).collect();
        assert_eq!(got, [("Cam A".into(), "@device_a".into()), ("Virtual".into(), "@device_v".into())]);
    }

    #[test]
    fn video_mode_choice() {
        let log = "[in#0 @ 1]   pixel_format=yuyv422  min s=640x480 fps=5 max s=640x480 fps=30\n\
                   [in#0 @ 1]   pixel_format=yuyv422  min s=1920x1080 fps=5 max s=1920x1080 fps=5 (tv, topleft)\n\
                   [in#0 @ 1]   vcodec=h264  min s=1920x1080 fps=5 max s=1920x1080 fps=30\n\
                   [in#0 @ 1]   vcodec=mjpeg  min s=1920x1080 fps=5 max s=1920x1080 fps=30\n\
                   [in#0 @ 1]   vcodec=mjpeg  min s=1280x720 fps=5 max s=1280x720 fps=60.0002\n";
        let modes = dshow_modes(log);
        assert_eq!(modes.len(), 5);
        let m = pick_mode(&modes, 60).unwrap();
        assert_eq!((m.format.as_str(), m.width, m.max_fps), ("vcodec=mjpeg", 1920, 30.0), "smooth, large, MJPEG");
        let slow = &modes[1..2];
        assert_eq!(pick_mode(slow, 60).unwrap().width, 1920, "a slow mode is better than none");
        assert!(pick_mode(&[], 60).is_none());
    }

    #[test]
    fn window_by_title() {
        let t = ["Notes - Editor", "Editor", "Game"];
        assert_eq!(find_title(&t, "game"), Some(2));
        assert_eq!(find_title(&t, "editor"), Some(1), "exact title wins over containing");
        assert_eq!(find_title(&t, "notes"), Some(0));
        assert_eq!(find_title(&t, "o"), None, "ambiguous");
        assert_eq!(find_title(&t, "missing"), None);
        assert_eq!(find_title(&["only"], ""), None);
    }

    #[test]
    fn reads_the_captured_size() {
        let log = "Input #0\n  Stream #0:0: Video: wrapped_avframe, d3d11(pc, gbr/bt709), 902x550, q=2-31, 200 kb/s\n";
        assert_eq!(captured_size(log, "wrapped_avframe"), Some((902, 550)));
        assert_eq!(captured_size("Error opening input", "wrapped_avframe"), None);
        let mac = "  Stream #0:0: Video: rawvideo (NV12 / 0x3231564E), nv12, 3024x1964, 1000k tbr\n";
        assert_eq!(captured_size(mac, "rawvideo"), Some((3024, 1964)));
    }

    #[test]
    fn mac_screens_are_counted() {
        let log = "[AVFoundation indev @ 0x1] [0] FaceTime HD Camera\n[AVFoundation indev @ 0x1] [1] Capture screen 0\n\
                   [AVFoundation indev @ 0x1] [2] Capture screen 1\n";
        assert_eq!(avf_screens(log), 2);
        assert_eq!(avf_screens("Input/output error"), 0);
    }

    #[test]
    fn mac_screen_is_sent_at_most_1920_long() {
        assert_eq!(mac_size(3024, 1964), (1920, 1246));
        assert_eq!(mac_size(5120, 2880), (1920, 1080));
        assert_eq!(mac_size(1440, 2560), (1080, 1920));
        assert_eq!(mac_size(1511, 983), (1510, 982));
    }

    #[test]
    fn screen_choice() {
        assert_eq!(parse_choice("\r\n", 2), Some(0));
        assert_eq!(parse_choice(" 1\n", 2), Some(1));
        assert_eq!(parse_choice("2", 2), None);
        assert_eq!(parse_choice("-1", 2), None);
        assert_eq!(parse_choice("x", 2), None);
        assert_eq!(parse_choice("", 0), None);
    }

    #[test]
    fn wav_header_describes_the_samples() {
        let h = wav_header(3, 48_000, 2, 4);
        assert_eq!(h.len(), 44);
        assert_eq!((&h[..4], &h[8..16], &h[36..40]), (&b"RIFF"[..], &b"WAVEfmt "[..], &b"data"[..]));
        assert_eq!(h[20..24], [3, 0, 2, 0]);
        assert_eq!(u32::from_le_bytes(h[28..32].try_into().unwrap()), 384_000);
        assert_eq!(h[32..36], [8, 0, 32, 0]);
    }

    #[test]
    fn preview_keeps_the_source_size_up_to_a_limit() {
        assert_eq!(preview_size(1920, 1246), (1920, 1246));
        assert_eq!(preview_size(3840, 2160), (2560, 1440));
        assert_eq!(preview_size(1440, 2561), (1438, 2560));
        assert_eq!(preview_size(901, 551), (900, 550));
        assert_eq!(read_preview_header(&preview_header(1920, 1246)), Some((1920, 1246)));
        assert_eq!(read_preview_header(&preview_header(0, 10)), None);
        assert_eq!(read_preview_header(&preview_header(100_000, 10)), None);
        assert_eq!(read_preview_header(b"RIFF\0\0\0\0\0\0\0\0"), None);
    }

    #[test]
    fn volume_scales_every_sample_format() {
        let i16s = |v: [i16; 3]| v.map(i16::to_ne_bytes).concat();
        let mut s = i16s([1000, -20_000, 30_000]);
        apply_volume(&mut s, 1, 2, 100);
        assert_eq!(s, i16s([1000, -20_000, 30_000]));
        apply_volume(&mut s, 1, 2, 200);
        assert_eq!(s, i16s([2000, i16::MIN, i16::MAX]), "clips instead of wrapping");
        apply_volume(&mut s, 1, 2, 0);
        assert_eq!(s, i16s([0, 0, 0]));
        let mut s = [i32::MAX, -1000].map(i32::to_ne_bytes).concat();
        apply_volume(&mut s, 1, 4, 50);
        assert_eq!(s, [i32::MAX / 2, -500].map(i32::to_ne_bytes).concat());
        let mut s = [0.25f32, -0.75].map(f32::to_ne_bytes).concat();
        apply_volume(&mut s, 3, 4, 200);
        assert_eq!(s, [0.5f32, -1.0].map(f32::to_ne_bytes).concat());
    }

    #[test]
    fn volume_travels_from_the_window_to_the_streamer() {
        assert_eq!(parse_volume_line(&volume_line(1, 35)), Some((1, 35)));
        assert_eq!(parse_volume_line("volume 0 999\r\n"), Some((0, MAX_VOLUME)));
        for bad in ["", "volume", "volume 2 50", "volume 0", "volume 0 -1", "gain 0 50"] {
            assert_eq!(parse_volume_line(bad), None, "{bad}");
        }
    }

    #[test]
    fn direct_listening_queue_stays_short_and_aligned() {
        let mut q = Default::default();
        hear_push(&mut q, &[1, 1, 2, 2], 8, 2);
        hear_push(&mut q, &[3, 3, 4, 4, 5, 5], 8, 2);
        assert_eq!(q, [4, 4, 5, 5], "oldest dropped, whole frames kept");
        let mut out = [9; 6];
        hear_pop(&mut q, &mut out);
        assert_eq!(out, [4, 4, 5, 5, 0, 0]);
        assert!(q.is_empty());
    }

    #[test]
    fn ogg_parses_spanning_packets() {
        let big = vec![7u8; 300]; // spans 2 lacing values: 255 + 45
        let mut page = b"OggS".to_vec();
        page.extend_from_slice(&[0; 22]);
        page.push(3);
        page.extend_from_slice(&[255, 45, 2]);
        page.extend_from_slice(&big);
        page.extend_from_slice(&[1, 2]);
        let mut got = Vec::new();
        let _ = ogg_packets(&page[..], |p| got.push(p));
        assert_eq!(got, vec![big, vec![1, 2]]);
    }

    #[test]
    fn av1_key_detection() {
        // temporal delimiter (type 2, size 0) + sequence header (type 1, size 1)
        assert!(av1_is_key(&[0x12, 0x00, 0x0a, 0x01, 0xff]));
        // temporal delimiter + frame (type 6)
        assert!(!av1_is_key(&[0x12, 0x00, 0x32, 0x01, 0xff]));
    }

    #[test]
    fn h264_splits_on_aud() {
        let aud = [0, 0, 0, 1, 9, 0xf0];
        let idr = [0, 0, 1, 0x65, 0x88];
        let p = [0, 0, 1, 0x41, 0x9a];
        let mut buf = [&aud[..], &idr, &aud, &p, &aud].concat();
        let aus = h264_split(&mut buf);
        assert_eq!(aus.len(), 2);
        assert!(aus[0].1 && !aus[1].1);
        assert_eq!(aus[0].0, [&aud[..], &idr].concat());
        assert_eq!(buf, aud);
    }
}

#[cfg(any(windows, target_os = "macos"))]
mod app {
    use super::*;
    use std::{
        collections::VecDeque,
        io::Write,
        process::Stdio,
        sync::{
            Arc,
            atomic::{AtomicU32, Ordering},
        },
        time::{Duration, Instant},
    };

    use anyhow::{Context, Result, bail};
    use bytes::Bytes;
    use clap::{CommandFactory, FromArgMatches, Parser};
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use lynx::{
        AUDIO_MIC, AUDIO_SYSTEM, Header, KIND_AUDIO, KIND_VIDEO, LayerInfo, MAX_FRAME, PubHello, StreamInit, Upload,
        frame_json,
    };
    use lynx::Profile;
    use tokio::{
        io::{AsyncRead, AsyncReadExt, BufReader},
        process::Command,
        sync::{mpsc, watch},
        task::JoinHandle,
    };
    #[cfg(windows)]
    use std::{io::IsTerminal, os::windows::process::CommandExt};
    #[cfg(windows)]
    use tokio::net::windows::named_pipe::ServerOptions;
    #[cfg(windows)]
    use windows_sys::Win32::{
        System::Threading::CREATE_NO_WINDOW,
        Foundation::{HWND, LPARAM, RECT},
        Graphics::Gdi::{
            DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, HDC,
            HMONITOR, MONITORINFOEXW,
        },
        Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        UI::WindowsAndMessaging::{
            EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowTextW,
            GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, MONITORINFOF_PRIMARY, WS_EX_APPWINDOW,
            WS_EX_TOOLWINDOW,
        },
    };
    use wtransport::{ClientConfig, Connection, Endpoint, RecvStream, VarInt, quinn, tls::Sha256Digest};

    #[cfg(windows)]
    pub(crate) const CODECS: [&str; 2] = ["av1", "h264"];
    #[cfg(windows)]
    pub(crate) const ENCODERS: [&str; 2] = ["nvenc", "amf"];
    // No Mac has an AV1 hardware encoder.
    #[cfg(target_os = "macos")]
    pub(crate) const CODECS: [&str; 1] = ["h264"];
    #[cfg(target_os = "macos")]
    pub(crate) const ENCODERS: [&str; 1] = ["videotoolbox"];

    #[cfg(windows)]
    pub(crate) const DEFAULT_LAYERS: &str = "source,1080:10000,720:4000,480:1500";
    // One layer fewer: see `mac_size`.
    #[cfg(target_os = "macos")]
    pub(crate) const DEFAULT_LAYERS: &str = "source,720:4000,480:1500";

    #[derive(Parser)]
    #[command(about = "Lynx Studio: share your screen into a Lynx room. Without arguments: settings window")]
    pub(crate) struct Args {
        /// Relay URL, e.g. https://stream.example.com:4433.
        // The port is the relay's: video goes over UDP straight to it, not through a web proxy.
        #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
        pub(crate) server: String,
        #[arg(long)]
        room: String,
        /// Publish token, the same the relay was started with.
        #[arg(long, env = "LYNX_TOKEN", hide_env_values = true, value_parser = clap::builder::NonEmptyStringValueParser::new())]
        token: String,
        /// Pin the relay's self-signed certificate (printed by lynx-server).
        #[arg(long)]
        cert_hash: Option<String>,
        /// Passcode viewers must type to watch. Without it the room is open.
        #[arg(long, env = "LYNX_PASSWORD", hide_env_values = true, value_parser = clap::builder::NonEmptyStringValueParser::new())]
        password: Option<String>,
        /// Show this room in the list on the viewer page.
        #[arg(long)]
        listed: bool,
        /// Do not let viewers draw on the picture (their strokes are seen by the other viewers
        /// for a few seconds, never in the video).
        #[arg(long)]
        pub(crate) no_annotations: bool,
        /// Screen to share (0 = primary). Without it you are asked when there are several.
        #[arg(long)]
        monitor: Option<usize>,
        /// Share one window instead of a screen: its title, or a part only that window has.
        /// Windows only.
        #[arg(long, conflicts_with = "monitor")]
        window: Option<String>,
        /// Same, by window handle: how the settings window passes its choice.
        #[arg(long, hide = true, conflicts_with_all = ["monitor", "window"])]
        pub(crate) hwnd: Option<u64>,
        /// What the stream is for: `general`, `text` (text and code: sharper, 30 fps, no layers
        /// under 720p) or `gaming` (60 fps, lighter on the GPU). Sets the defaults of --fps,
        /// --layers and --buffer-ms; whatever you pass yourself wins.
        #[arg(long, value_parser = Profile::NAMES, default_value = Profile::NAMES[0])]
        profile: String,
        /// 120 and 240 only make sense with a fast encoder and a matching monitor.
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(1..=240))]
        fps: u32,
        /// Simulcast layers, best first: `source[:kbps]` then `height:kbps` entries.
        /// Layers not smaller than the source are skipped.
        #[arg(long, default_value = DEFAULT_LAYERS)]
        layers: String,
        /// Highest bitrate (kbps) of the full-resolution layer. Replaces the `source` bitrate of --layers.
        /// Up to 120 kbps: at 120 fps a 4K layer wants 80 kbps or more for the usual quality.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1000..=120000))]
        pub(crate) max_kbps: Option<u32>,
        /// Windows: av1 (default) or h264. macOS: h264.
        #[arg(long, value_parser = CODECS, default_value = CODECS[0])]
        codec: String,
        /// Windows: nvenc (default) or amf. macOS: videotoolbox.
        #[arg(long, value_parser = ENCODERS, default_value = ENCODERS[0])]
        encoder: String,
        /// NVENC preset p1 (fastest) .. p7 (best). `auto`: p7 up to 1440p, p5 above (GPU time).
        #[arg(long, default_value = "auto")]
        preset: String,
        /// Anti-stutter buffer on the viewers, in ms: more is smoother and later. 0 = lowest latency.
        #[arg(long, default_value_t = 150, value_parser = clap::value_parser!(u32).range(0..=1000))]
        pub(crate) buffer_ms: u32,
        /// Share a video device (webcam, capture card, virtual camera) instead of a screen:
        /// part of its name. Windows only.
        #[arg(long, conflicts_with_all = ["monitor", "window", "hwnd"])]
        pub(crate) video_device: Option<String>,
        /// Hear the shared recording device (e.g. a capture card) on the default playback device.
        #[arg(long, conflicts_with = "no_audio")]
        pub(crate) hear: bool,
        /// Write a small raw picture of what is shared to stdout: the settings window's preview.
        #[arg(long, hide = true)]
        pub(crate) preview: bool,
        /// Send nothing: only write the preview of the source, until stdin closes. How the
        /// settings window shows it before going live. Server, room and token are not used.
        #[arg(long, hide = true, requires = "stop_on_stdin_close")]
        pub(crate) preview_only: bool,
        /// Seconds between keyframes (= worst-case wait when a viewer joins or switches layer).
        #[arg(long, default_value_t = 2)]
        gop_sec: u32,
        /// Bitrate of each audio track.
        #[arg(long, default_value_t = 128)]
        audio_kbps: u32,
        /// Do not send the system sound. The microphone, if asked for, is still sent.
        #[arg(long)]
        pub(crate) no_audio: bool,
        /// Source of the system sound: part of a device name. A playback device sends what it plays,
        /// a recording device (e.g. a capture card) what it hears. Default: what plays on the
        /// default device.
        #[arg(long, conflicts_with = "no_audio")]
        pub(crate) audio_device: Option<String>,
        /// Windows: leave the sound of Discord out of the system sound (what plays on the default
        /// device, without Discord). Follows Discord being opened or closed while live.
        #[arg(long, conflicts_with_all = ["no_audio", "audio_device"])]
        pub(crate) exclude_discord: bool,
        /// Send a microphone too, as a track of its own: the default recording device.
        #[arg(long)]
        pub(crate) mic: bool,
        /// Microphone to send: part of a recording device's name. Implies --mic.
        #[arg(long)]
        pub(crate) mic_device: Option<String>,
        /// Volume of the system sound, in percent.
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u32).range(0..=MAX_VOLUME as i64))]
        pub(crate) audio_volume: u32,
        /// Volume of the microphone, in percent.
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u32).range(0..=MAX_VOLUME as i64))]
        pub(crate) mic_volume: u32,
        #[arg(long, default_value = "ffmpeg")]
        ffmpeg: String,
        /// Exit when stdin closes (how the settings window stops the stream) and read volume
        /// changes from it until then.
        #[arg(long, hide = true)]
        stop_on_stdin_close: bool,
    }

    /// The ffmpeg shipped inside the exe: unpacked on first start, then reused.
    #[cfg(all(windows, feature = "bundle-ffmpeg"))]
    fn bundled_ffmpeg() -> Result<String> {
        const XZ: &[u8] = include_bytes!("../../vendor/ffmpeg.exe.xz");
        let local = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA not set")?;
        let path = unpack(XZ, &std::path::Path::new(&local).join("Lynx"))?;
        path.into_os_string().into_string().map_err(|p| anyhow::anyhow!("path is not unicode: {p:?}"))
    }

    #[cfg(all(windows, feature = "bundle-ffmpeg"))]
    fn unpack(xz: &[u8], dir: &std::path::Path) -> Result<std::path::PathBuf> {
        use std::hash::Hasher;
        // The name follows the content, so an updated exe unpacks its own ffmpeg.
        let mut id = std::hash::DefaultHasher::new();
        id.write(xz);
        let path = dir.join(format!("ffmpeg-{:016x}.exe", id.finish()));
        if !path.exists() {
            eprintln!("first start: unpacking ffmpeg to {} (a few seconds)", path.display());
            std::fs::create_dir_all(dir)?;
            // Unpack aside then rename, so an interrupted start never leaves a broken exe.
            let tmp = dir.join(format!("ffmpeg-{}.tmp", std::process::id()));
            std::io::copy(&mut liblzma::read::XzDecoder::new(xz), &mut std::fs::File::create(&tmp)?)?;
            std::fs::rename(&tmp, &path)?;
            // Copies left by older builds are 200 MB each. One in use cannot be removed: it stays.
            for old in std::fs::read_dir(dir)?.flatten().map(|e| e.path()) {
                let name = old.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name.starts_with("ffmpeg-") && name.ends_with(".exe") && old != path {
                    let _ = std::fs::remove_file(&old);
                }
            }
        }
        Ok(path)
    }

    #[cfg(all(test, windows, feature = "bundle-ffmpeg"))]
    #[test]
    fn unpacks_once_and_rejects_corruption() {
        let dir = std::env::temp_dir().join(format!("lynx-unpack-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (old, other) = (dir.join("ffmpeg-0000.exe"), dir.join("keep.txt"));
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(&other, b"mine").unwrap();
        let mut enc = liblzma::write::XzEncoder::new(Vec::new(), 6);
        enc.write_all(b"fake ffmpeg").unwrap();
        let mut xz = enc.finish().unwrap();
        let path = unpack(&xz, &dir).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"fake ffmpeg");
        assert!(!old.exists() && other.exists());
        assert_eq!(unpack(&xz, &dir).unwrap(), path);
        let middle = xz.len() / 2;
        xz[middle] ^= 1;
        assert!(unpack(&xz, &dir).is_err());
        assert!(path.exists(), "a failed unpack removes nothing");
        assert!(unpack(&xz[..middle], &dir).is_err(), "truncated");
        std::fs::remove_dir_all(dir).unwrap();
    }

    // shortcut: raw pictures through a pipe, about 290 MB/s for a 1920 wide screen at 30 fps;
    // share a GPU texture if that weighs, or if 60 fps is needed.
    const PREVIEW_FPS: u32 = 30;

    /// Tells the settings window the size of the pictures about to follow on our stdout, and
    /// returns it. To be called before ffmpeg, which inherits stdout, starts writing them.
    fn announce_preview(sw: u32, sh: u32) -> Result<(u32, u32)> {
        let (w, h) = preview_size(sw, sh);
        let mut out = std::io::stdout().lock();
        out.write_all(&preview_header(w, h)).and_then(|()| out.flush()).context("writing the preview")?;
        Ok((w, h))
    }

    /// The screen is captured at this multiple of the target fps, then thinned out.
    #[cfg(windows)]
    const OVERSAMPLE: u32 = 4;

    #[cfg(all(test, windows))]
    #[test]
    fn encoder_gets_rates_scaled_for_the_capture_rate() {
        let args = |extra: &str| {
            let line = format!("lynx-stream --room r --token t --server https://h --preset p7 {extra}");
            encoder_args(&Args::try_parse_from(line.split_whitespace()).unwrap(), 12_000, OVERSAMPLE).join(" ")
        };
        let plain = Args::try_parse_from(["x", "--room=r", "--token=t", "--server=https://h"]).unwrap();
        assert!(encoder_args(&plain, 12_000, 1).join(" ").contains("-b:v 10000k"), "a device: no scaling");
        let nv = args("");
        assert!(nv.contains("-b:v 40000k -maxrate 40000k -bufsize 2400k"), "{nv}");
        assert!(nv.contains("-rc vbr -cq 24"), "{nv}");
        assert!(args("--codec h264").contains("-cq 21"));
        let amf = args("--encoder amf");
        assert!(amf.contains("-b:v 48000k -maxrate 48000k -bufsize 2400k") && amf.contains("-rc cbr"), "{amf}");
        assert!(Args::try_parse_from(["x", "--room=r", "--token=t", "--server=https://h", "--max-kbps=130000"]).is_err());
        assert!(Args::try_parse_from(["x", "--room=r", "--token=t", "--server=https://h", "--max-kbps=120000"]).is_ok());
    }

    impl Args {
        fn profile(&self) -> Profile {
            Profile::parse(&self.profile).unwrap_or_default()
        }
    }

    /// Parses the command line; the profile fills in `--fps`, `--layers` and `--buffer-ms` where
    /// they were not given.
    fn try_parse_args<I: IntoIterator<Item = T>, T: Into<std::ffi::OsString> + Clone>(it: I) -> Result<Args, clap::Error> {
        let m = Args::command().try_get_matches_from(it)?;
        let mut a = Args::from_arg_matches(&m)?;
        let unset = |id: &str| m.value_source(id) == Some(clap::parser::ValueSource::DefaultValue);
        let p = a.profile();
        if unset("fps") {
            a.fps = p.fps();
        }
        if unset("layers") {
            a.layers = p.layers(DEFAULT_LAYERS);
        }
        if unset("buffer_ms") {
            a.buffer_ms = p.buffer_ms();
        }
        Ok(a)
    }

    fn parse_args<I: IntoIterator<Item = std::ffi::OsString>>(it: I) -> Args {
        try_parse_args(it).unwrap_or_else(|e| e.exit())
    }

    #[cfg(test)]
    mod profile_tests {
        use super::*;

        fn args(extra: &[&str]) -> Args {
            try_parse_args(["x", "--room=r", "--token=t", "--server=https://h"].into_iter().chain(extra.iter().copied())).unwrap()
        }

        #[test]
        fn profile_sets_defaults_and_explicit_flags_win() {
            let general = args(&[]);
            assert_eq!((general.fps, general.buffer_ms, general.layers.as_str()), (60, 150, DEFAULT_LAYERS));
            let text = args(&["--profile=text"]);
            assert_eq!(text.fps, 30);
            assert!(!text.layers.contains("480"), "{}", text.layers);
            assert_eq!(args(&["--profile=gaming"]).buffer_ms, 100);
            let own = args(&["--profile=text", "--fps=60", "--layers=source", "--buffer-ms=0"]);
            assert_eq!((own.fps, own.layers.as_str(), own.buffer_ms), (60, "source", 0));
            assert!(try_parse_args(["x", "--room=r", "--token=t", "--server=https://h", "--profile=x"]).is_err());
        }
    }

    struct Layer {
        width: u32,
        height: u32,
        kbps: u32,
    }

    enum Msg {
        Video { layer: u8, key: bool, ts_us: u64, data: Vec<u8> },
        Audio(Bytes),
    }

    #[tokio::main]
    pub async fn main() -> Result<()> {
        let mut a = parse_args(std::env::args_os());
        #[cfg(all(windows, feature = "bundle-ffmpeg"))]
        if a.ffmpeg == "ffmpeg" {
            a.ffmpeg = bundled_ffmpeg().context("unpacking ffmpeg")?;
        }
        #[cfg(target_os = "macos")]
        {
            a.ffmpeg = mac::find_ffmpeg(&a.ffmpeg);
        }
        if a.preview_only {
            // Watched from the start: looking for the source can take seconds.
            let mut stop = stdin_closed(None);
            return tokio::select! {
                r = preview_only(a) => r,
                _ = stop.recv() => Ok(()),
            };
        }
        let (capture, sw, sh, fps) = select_capture(&a).await?;
        if a.preset == "auto" {
            a.preset = a.profile().nvenc_preset(sh, a.fps).into();
        }
        let mut layers = plan_layers(&a.layers, sw, sh, &a.codec)?;
        if let Some(k) = a.max_kbps {
            layers[0].kbps = k;
        }
        let h264 = a.codec == "h264";
        let init = StreamInit {
            layers: layers
                .iter()
                .map(|l| LayerInfo {
                    codec: codec_string(h264, ten_bit(&a), l.width, l.height, fps),
                    width: l.width,
                    height: l.height,
                    fps,
                    kbps: l.kbps,
                })
                .collect(),
            audio: !a.no_audio || a.mic || a.mic_device.is_some(),
            buffer_ms: a.buffer_ms,
            sharp: a.profile().sharp(),
            annotations: !a.no_annotations,
        };
        eprintln!("viewer buffer: {} ms", init.buffer_ms);
        for l in &init.layers {
            // Read by the window, for the badges on the preview.
            eprintln!("layer {}x{} {} fps @ {} kbps ({})", l.width, l.height, l.fps, l.kbps, l.codec);
        }

        // Resolved before anything starts: a missing device must never turn into another source.
        let audio_source = match &a.audio_device {
            Some(q) => Some(find_audio(audio_devices(), q)?),
            None => None,
        };
        let mic_source = match &a.mic_device {
            Some(q) => Some(find_audio(recording(audio_devices()), q)?),
            None => None,
        };

        let preview = if a.preview { Some(announce_preview(sw, sh)?) } else { None };

        let (tx, rx) = mpsc::channel::<Msg>(512);
        let start = Instant::now();
        let mut dead = match &capture {
            #[cfg(windows)]
            Capture::Gpu(source) => {
                let dead = spawn_video(&a, *source, &layers, start, tx.clone()).await?;
                if let Some(size) = preview {
                    // Without a preview the stream is still good.
                    match spawn_preview(&a.ffmpeg, *source, size) {
                        Ok(mut ended) => {
                            tokio::spawn(async move {
                                if let Some(why) = ended.recv().await {
                                    eprintln!("{why}");
                                }
                            });
                        }
                        Err(e) => eprintln!("preview unavailable: {e:#}"),
                    }
                }
                dead
            }
            #[cfg(windows)]
            Capture::Device(device, mode) => {
                let input = device_input(device, mode, a.fps);
                spawn_device(&a, input, &layers, preview, start, tx.clone())?
            }
            #[cfg(target_os = "macos")]
            Capture::Screen(i) => {
                spawn_device(&a, mac::screen_input(*i, a.fps), &layers, preview, start, tx.clone())?
            }
        };
        // Indexed by track. Changed while live by the settings window.
        let volumes = Arc::new([AtomicU32::new(a.audio_volume), AtomicU32::new(a.mic_volume)]);
        let tracks = [
            (AUDIO_SYSTEM, !a.no_audio, audio_source.as_ref()),
            (AUDIO_MIC, a.mic || a.mic_device.is_some(), mic_source.as_ref()),
        ];
        let mut audio = Vec::new();
        for (track, wanted, source) in tracks {
            if !wanted {
                continue;
            }
            // One track failing leaves the other one on air.
            match spawn_audio(&a, track, source, volumes.clone(), start, tx.clone()) {
                Ok(c) => audio.push(c),
                Err(e) => eprintln!("{} disabled: {e:#}", track_name(track)),
            }
        }
        drop(tx);

        // Without the option nothing ever arrives on it.
        let mut stop = if a.stop_on_stdin_close { stdin_closed(Some(volumes)) } else { mpsc::channel(1).1 };

        let r = tokio::select! {
            r = network(&a, PubHello { password: a.password.clone(), listed: a.listed, pausable: true, init }, rx) => r,
            Some(why) = dead.recv() => match capture {
                // SAFETY: IsWindow accepts any value.
                #[cfg(windows)]
                Capture::Gpu(Source::Window(h)) if unsafe { IsWindow(h as usize as HWND) } == 0 => {
                    Err(anyhow::anyhow!("the shared window was closed"))
                }
                #[cfg(windows)]
                Capture::Device(d, _) => {
                    Err(anyhow::anyhow!("'{}' stopped: unplugged, or used by another program? ({why})", d.name))
                }
                _ => Err(anyhow::anyhow!(why)),
            },
            Some(()) = stop.recv() => Ok(()),
            _ = tokio::signal::ctrl_c() => Ok(()),
        };
        // Kill it: left to flush into pipes that are closing, it logs alarming errors on stop.
        for mut c in audio {
            let _ = c.kill();
        }
        r
    }

    /// Fires when stdin closes (how the settings window stops us). Until then volume changes
    /// are read from it.
    fn stdin_closed(volumes: Option<Arc<[AtomicU32; 2]>>) -> mpsc::Receiver<()> {
        let (stop_tx, stop) = mpsc::channel(1);
        // A plain thread: a pending tokio stdin read would keep the runtime from shutting down.
        std::thread::spawn(move || {
            for line in std::io::stdin().lines() {
                let Ok(line) = line else { break };
                if let (Some(volumes), Some((track, percent))) = (&volumes, parse_volume_line(&line)) {
                    volumes[track].store(percent, Ordering::Relaxed);
                }
            }
            let _ = stop_tx.blocking_send(());
        });
        stop
    }

    /// Writes the source's preview to stdout; returns only if the capture fails.
    async fn preview_only(mut a: Args) -> Result<()> {
        #[cfg(target_os = "macos")]
        let fps = a.fps.min(PREVIEW_FPS);
        a.preview = true;
        let (capture, sw, sh, _) = select_capture(&a).await?;
        let size = announce_preview(sw, sh)?;
        // No layers: the preview is the only output.
        #[cfg(any(windows, target_os = "macos"))]
        let (tx, _rx) = mpsc::channel::<Msg>(1);
        let mut dead = match &capture {
            #[cfg(windows)]
            Capture::Gpu(source) => spawn_preview(&a.ffmpeg, *source, size)?,
            #[cfg(windows)]
            Capture::Device(device, mode) => {
                spawn_device(&a, device_input(device, mode, a.fps), &[], Some(size), Instant::now(), tx)?
            }
            #[cfg(target_os = "macos")]
            Capture::Screen(i) => spawn_device(&a, mac::screen_input(*i, fps), &[], Some(size), Instant::now(), tx)?,
        };
        let why = dead.recv().await.unwrap_or_else(|| "the preview stopped".into());
        bail!(why)
    }

    /// What to share, its picture size and its frame rate.
    #[cfg(windows)]
    async fn select_capture(a: &Args) -> Result<(Capture, u32, u32, u32)> {
        if let Some(query) = &a.video_device {
            let (device, mode) = choose_device(&a.ffmpeg, query, a.fps)?;
            // Encoders need even sizes; the filter scales an odd one by that single pixel.
            let (w, h) = (mode.width & !1, mode.height & !1);
            if w < MIN_WIDTH || h < MIN_HEIGHT {
                bail!("video device picture too small ({w}x{h})");
            }
            let fps = (mode.max_fps.min(a.fps as f64).round() as u32).max(1);
            Ok((Capture::Device(device, mode), w, h, fps))
        } else if let Some(h) = choose_window(a)? {
            let (w, height) = window_size(&a.ffmpeg, h).await?;
            if w < MIN_WIDTH || height < MIN_HEIGHT {
                bail!("window too small ({w}x{height}), the encoder needs at least {MIN_WIDTH}x{MIN_HEIGHT}");
            }
            Ok((Capture::Gpu(Source::Window(h)), w, height, a.fps))
        } else {
            let screen = choose_monitor(a.monitor)?;
            Ok((Capture::Gpu(Source::Monitor(screen.handle)), screen.width, screen.height, a.fps))
        }
    }

    /// What to share, its picture size and its frame rate.
    #[cfg(target_os = "macos")]
    async fn select_capture(a: &Args) -> Result<(Capture, u32, u32, u32)> {
        if a.window.is_some() || a.hwnd.is_some() || a.video_device.is_some() {
            bail!("--window and --video-device work on Windows only: on a Mac only a screen can be shared");
        }
        let (screen, w, h) = mac::choose_screen(&a.ffmpeg, a.monitor).await?;
        let (w, h) = mac_size(w, h);
        if w < MIN_WIDTH || h < MIN_HEIGHT {
            bail!("screen too small ({w}x{h})");
        }
        Ok((Capture::Screen(screen), w, h, a.fps))
    }

    #[cfg(windows)]
    pub(crate) struct Monitor {
        handle: u64,
        name: String,
        /// Physical pixels (not affected by Windows display scaling).
        width: u32,
        height: u32,
        x: i32,
        y: i32,
        primary: bool,
    }

    #[cfg(windows)]
    impl std::fmt::Display for Monitor {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let primary = if self.primary { ", primary" } else { "" };
            write!(f, "{} {}x{} at ({},{}){primary}", self.name, self.width, self.height, self.x, self.y)
        }
    }

    #[cfg(windows)]
    /// Active screens, primary first, then left to right.
    pub(crate) fn monitors() -> Vec<Monitor> {
        unsafe extern "system" fn add(h: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> windows_sys::core::BOOL {
            // SAFETY: `out` is the Vec passed below, alive for the whole enumeration.
            let out = unsafe { &mut *(out as *mut Vec<Monitor>) };
            // SAFETY: plain C structs, all-zero is a valid initial value.
            let (mut info, mut mode): (MONITORINFOEXW, DEVMODEW) = unsafe { std::mem::zeroed() };
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            mode.dmSize = size_of::<DEVMODEW>() as u16;
            // SAFETY: both structs are sized as declared; szDevice is NUL terminated by Windows.
            let ok = unsafe {
                GetMonitorInfoW(h, (&raw mut info).cast()) != 0
                    && EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) != 0
            };
            if ok {
                let len = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
                out.push(Monitor {
                    handle: h as usize as u64,
                    name: String::from_utf16_lossy(&info.szDevice[..len]).trim_start_matches(r"\\.\").to_string(),
                    width: mode.dmPelsWidth,
                    height: mode.dmPelsHeight,
                    x: info.monitorInfo.rcMonitor.left,
                    y: info.monitorInfo.rcMonitor.top,
                    primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                });
            }
            1 // keep enumerating
        }
        let mut out: Vec<Monitor> = Vec::new();
        // SAFETY: the callback only runs during this call.
        unsafe {
            EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(add), (&raw mut out) as LPARAM);
        }
        out.sort_by_key(|m| (!m.primary, m.x, m.y));
        out
    }

    #[cfg(windows)]
    /// `--monitor` if given, else ask on the terminal when there is a choice, else the primary.
    fn choose_monitor(wanted: Option<usize>) -> Result<Monitor> {
        let mut all = monitors();
        if all.is_empty() {
            bail!("no screen found");
        }
        let list: String = all.iter().enumerate().map(|(i, m)| format!("  [{i}] {m}\n")).collect();
        let i = match wanted {
            Some(i) if i < all.len() => i,
            Some(i) => bail!("no screen {i}, available:\n{list}"),
            None if all.len() > 1 && std::io::stdin().is_terminal() => loop {
                eprint!("Screens:\n{list}Screen to share [0]: ");
                let mut line = String::new();
                if std::io::stdin().read_line(&mut line)? == 0 {
                    bail!("no screen chosen");
                }
                if let Some(i) = parse_choice(&line, all.len()) {
                    break i;
                }
            },
            None => 0,
        };
        let m = all.swap_remove(i);
        eprintln!("sharing screen [{i}] {m}");
        Ok(m)
    }

    #[cfg(windows)]
    pub(crate) struct Window {
        pub(crate) handle: u64,
        pub(crate) title: String,
    }

    #[cfg(windows)]
    /// The windows a user would recognise on the taskbar, front to back. Minimized ones are
    /// left out: Windows produces no picture for them.
    pub(crate) fn windows() -> Vec<Window> {
        unsafe extern "system" fn add(h: HWND, out: LPARAM) -> windows_sys::core::BOOL {
            // SAFETY: `out` is the Vec passed below, alive for the whole enumeration.
            let out = unsafe { &mut *(out as *mut Vec<Window>) };
            let (mut title, mut class) = ([0u16; 256], [0u16; 64]);
            let (mut pid, mut cloaked) = (0u32, 0u32);
            // SAFETY: `h` comes from the enumeration.
            unsafe { GetWindowThreadProcessId(h, &mut pid) };
            // Our own windows are skipped before anything else: asking one for its title sends it a
            // message, which re-enters the settings window while it is drawing and freezes it.
            if pid == std::process::id() {
                return 1;
            }
            // SAFETY: as above; every buffer is passed with its real size.
            let (shown, len, class_len) = unsafe {
                let style = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
                // Cloaked: on another virtual desktop, or a suspended app that only looks open.
                DwmGetWindowAttribute(h, DWMWA_CLOAKED as u32, (&raw mut cloaked).cast(), size_of::<u32>() as u32);
                let shown = IsWindowVisible(h) != 0
                    && IsIconic(h) == 0
                    && style & WS_EX_TOOLWINDOW == 0
                    && (GetWindow(h, GW_OWNER).is_null() || style & WS_EX_APPWINDOW != 0);
                let len = GetWindowTextW(h, title.as_mut_ptr(), title.len() as i32);
                let class_len = GetClassNameW(h, class.as_mut_ptr(), class.len() as i32);
                (shown, len.max(0) as usize, class_len.max(0) as usize)
            };
            let desktop = String::from_utf16_lossy(&class[..class_len]) == "Progman";
            if shown && len > 0 && cloaked == 0 && !desktop {
                out.push(Window { handle: h as usize as u64, title: String::from_utf16_lossy(&title[..len]) });
            }
            1 // keep enumerating
        }
        let mut out: Vec<Window> = Vec::new();
        // SAFETY: the callback only runs during this call.
        unsafe { EnumWindows(Some(add), (&raw mut out) as LPARAM) };
        out
    }

    #[cfg(windows)]
    /// The window asked for with `--window` or `--hwnd`; `None` means a screen is shared.
    fn choose_window(a: &Args) -> Result<Option<u64>> {
        if a.window.is_none() && a.hwnd.is_none() {
            return Ok(None);
        }
        let mut all = windows();
        let titles: Vec<&str> = all.iter().map(|w| w.title.as_str()).collect();
        let found = match a.hwnd {
            Some(h) => all.iter().position(|w| w.handle == h),
            None => find_title(&titles, a.window.as_deref().unwrap_or_default()),
        };
        let Some(i) = found else {
            let list: String = titles.iter().map(|t| format!("  {t}\n")).collect();
            bail!("window not found (closed, minimized, or the title matches several), open windows:\n{list}");
        };
        let w = all.swap_remove(i);
        eprintln!("sharing window '{}'", w.title);
        Ok(Some(w.handle))
    }

    #[cfg(windows)]
    /// The size ffmpeg captures a window at: its content, rounded down to even numbers.
    async fn window_size(ffmpeg: &str, hwnd: u64) -> Result<(u32, u32)> {
        let probe = Command::new(ffmpeg)
            .args(["-hide_banner", "-filter_complex"])
            .arg(format!("gfxcapture=hwnd={hwnd}:width=-2:height=-2[v]"))
            .args(["-map", "[v]", "-frames:v", "1", "-f", "null", "-"])
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(Duration::from_secs(10), probe)
            .await
            .context("the window shows no picture: is it minimized?")?
            .context("running ffmpeg (is it installed and in PATH?)")?;
        captured_size(&String::from_utf8_lossy(&out.stderr), "wrapped_avframe").context("this window cannot be captured")
    }

    /// Smallest picture both hardware encoders accept.
    const MIN_WIDTH: u32 = 160;
    const MIN_HEIGHT: u32 = 120;

    /// What is being shared.
    enum Capture {
        #[cfg(windows)]
        Gpu(Source),
        #[cfg(windows)]
        Device(VideoDevice, Mode),
        /// Index among the Mac's screens.
        #[cfg(target_os = "macos")]
        Screen(usize),
    }

    #[cfg(windows)]
    /// ffmpeg's description of the video devices (`query` = None) or of one device's modes.
    fn dshow_query(ffmpeg: &str, device: Option<&str>) -> Result<String> {
        let (option, input) = match device {
            Some(id) => ("-list_options", format!("video={id}")),
            None => ("-list_devices", "dummy".to_string()),
        };
        let out = std::process::Command::new(ffmpeg)
            .args(["-hide_banner", option, "true", "-f", "dshow", "-i", &input])
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW) // the settings window has no console to share
            .output()
            .context("running ffmpeg (is it installed and in PATH?)")?;
        Ok(String::from_utf8_lossy(&out.stderr).into_owned())
    }

    #[cfg(windows)]
    /// Names and ids for the settings window; `ffmpeg` is its ffmpeg setting.
    pub(crate) fn video_devices(ffmpeg: &str) -> Result<Vec<(String, String)>> {
        #[cfg(feature = "bundle-ffmpeg")]
        let bundled = if ffmpeg == "ffmpeg" { Some(bundled_ffmpeg()?) } else { None };
        #[cfg(feature = "bundle-ffmpeg")]
        let ffmpeg = bundled.as_deref().unwrap_or(ffmpeg);
        Ok(dshow_devices(&dshow_query(ffmpeg, None)?).into_iter().map(|d| (d.id, d.name)).collect())
    }

    #[cfg(windows)]
    /// The device meant by `--video-device` (its id, or a part of its name) and the mode to use.
    fn choose_device(ffmpeg: &str, query: &str, want_fps: u32) -> Result<(VideoDevice, Mode)> {
        let mut all = dshow_devices(&dshow_query(ffmpeg, None)?);
        let names: Vec<&str> = all.iter().map(|d| d.name.as_str()).collect();
        let Some(i) = all.iter().position(|d| d.id == query).or_else(|| find_title(&names, query)) else {
            let list: String = all.iter().map(|d| format!("  {}  (id {})\n", d.name, d.id)).collect();
            bail!("video device not found (unplugged, or the name matches several), available:\n{list}");
        };
        let device = all.swap_remove(i);
        let modes = dshow_modes(&dshow_query(ffmpeg, Some(&device.id))?);
        let mode = pick_mode(&modes, want_fps).context("the video device offers no usable format")?.clone();
        eprintln!(
            "sharing video device '{}': {}x{} up to {} fps ({})",
            device.name, mode.width, mode.height, mode.max_fps, mode.format
        );
        Ok((device, mode))
    }

    #[cfg(windows)]
    /// ffmpeg input options opening `device` in `mode`.
    fn device_input(device: &VideoDevice, mode: &Mode, want_fps: u32) -> Vec<String> {
        let fps = mode.max_fps.min(want_fps as f64);
        let (key, value) = mode.format.split_once('=').unwrap_or(("pixel_format", "yuyv422"));
        [
            "-f", "dshow", "-rtbufsize", "256M",
            "-video_size", &format!("{}x{}", mode.width, mode.height),
            "-framerate", &fps.to_string(),
            &format!("-{key}"), value,
            "-i", &format!("video={}", device.id),
        ]
        .map(String::from)
        .to_vec()
    }

    /// Splits one input into the layers (and the preview), scaled on the CPU.
    fn device_graph(layers: &[Layer], preview: Option<(u32, u32)>) -> String {
        let n = layers.len() + usize::from(preview.is_some());
        let split: String = (0..n).map(|i| format!("[s{i}]")).collect();
        let mut graph = format!("[0:v]setpts=PTS-STARTPTS,split={n}{split}");
        for (i, l) in layers.iter().enumerate() {
            // Webcam MJPEG is full range: convert to the video range the other sources use.
            // Planar output also for a Mac's NV12 screen: ffmpeg 7.1 loses the colour when this
            // filter goes from NV12 to NV12 at the same size.
            let (w, h) = (l.width, l.height);
            graph += &format!(";[s{i}]scale={w}:{h}:flags=bicubic:out_range=tv,format=yuv420p[v{i}]");
        }
        if let Some((w, h)) = preview {
            let i = layers.len();
            graph += &format!(";[s{i}]fps={PREVIEW_FPS},scale={w}:{h}:flags=bicubic,format=rgba[preview]");
        }
        graph
    }

    /// A pipe ffmpeg writes one layer to: the output to give it, and the reading end once it
    /// has connected.
    #[cfg(windows)]
    fn layer_pipe(name: &str) -> Result<(String, impl Future<Output = std::io::Result<impl AsyncRead + Unpin + Send + use<>>> + use<>)> {
        let pipe = format!(r"\\.\pipe\{name}");
        let server = ServerOptions::new()
            .first_pipe_instance(true) // nobody else may own the name already
            .access_outbound(false)
            .in_buffer_size(1 << 20)
            .create(&pipe)
            .context("creating a pipe")?;
        let connected = async move {
            server.connect().await?;
            Ok(server)
        };
        Ok((pipe, connected))
    }

    #[cfg(target_os = "macos")]
    use mac::layer_pipe;

    /// One ffmpeg for all layers (a device can only be opened once), each layer coming back
    /// through a pipe of its own.
    fn spawn_device(
        a: &Args,
        input: Vec<String>,
        layers: &[Layer],
        preview: Option<(u32, u32)>,
        start: Instant,
        tx: mpsc::Sender<Msg>,
    ) -> Result<mpsc::Receiver<String>> {
        static RUN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let run = RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut cmd = Command::new(&a.ffmpeg);
        cmd.args(["-hide_banner", "-nostats", "-loglevel", "warning", "-y"])
            .args(input)
            .args(["-filter_complex", &device_graph(layers, preview)]);
        for (i, l) in layers.iter().enumerate() {
            let (pipe, server) = layer_pipe(&format!("lynx-{}-{run}-{i}", std::process::id()))?;
            // The device delivers at the rate ffmpeg is told: no oversampling to compensate.
            cmd.args(["-map", &format!("[v{i}]")]).args(encoder_args(a, l.kbps, 1)).arg(&pipe);
            let (tx, h264) = (tx.clone(), a.codec == "h264");
            tokio::spawn(async move {
                let read = async { read_layer(server.await?, i as u8, h264, start, tx).await };
                if let Err(e) = read.await {
                    eprintln!("layer {i} reader stopped: {e:#}");
                }
            });
        }
        if preview.is_some() {
            // ffmpeg inherits our stdout, so the frames reach the settings window directly.
            cmd.args(["-map", "[preview]", "-f", "rawvideo", "-flush_packets", "1", "pipe:1"]);
        }
        let mut child = cmd.stdin(Stdio::null()).kill_on_drop(true).spawn().context("starting ffmpeg")?;
        let (dead_tx, dead_rx) = mpsc::channel(1);
        tokio::spawn(async move {
            let s = child.wait().await;
            let _ = dead_tx.send(format!("ffmpeg (video device) exited: {s:?}")).await;
        });
        Ok(dead_rx)
    }

    /// Runs the real multi-layer pipeline on a generated picture. Needs ffmpeg and an NVIDIA GPU
    /// or a Mac: `cargo test -- --ignored`.
    #[cfg(test)]
    #[tokio::test]
    #[ignore]
    async fn one_input_feeds_every_layer_through_pipes() {
        let a = Args::try_parse_from(["x", "--room=r", "--token=t", "--server=https://h", "--preset=p5"]).unwrap();
        let layers = plan_layers(&a.layers, 1280, 720, &a.codec).unwrap();
        assert!(layers.len() > 1);
        let input = ["-re", "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=30:duration=3"].map(String::from).to_vec();
        let (tx, mut rx) = mpsc::channel(512);
        let mut dead = spawn_device(&a, input, &layers, None, Instant::now(), tx).unwrap();
        let mut frames = vec![0; layers.len()];
        let mut first_is_key = vec![None; layers.len()];
        while let Some(Msg::Video { layer, key, .. }) = rx.recv().await {
            frames[layer as usize] += 1;
            first_is_key[layer as usize].get_or_insert(key);
        }
        assert!(dead.recv().await.unwrap().contains("exited"));
        // Annex B has no frame lengths: the last H.264 frame waits for a delimiter that never comes.
        let expected = if a.codec == "h264" { 89 } else { 90 };
        assert!(frames.iter().all(|&n| n == expected), "{frames:?}");
        assert!(first_is_key.iter().all(|&k| k == Some(true)));
    }

    #[cfg(test)]
    #[test]
    fn paused_layer_sends_nothing_and_comes_back_decodable() {
        let (mut t, t0) = (LayerTx::new(), Instant::now());
        let ms = |n| t0 + Duration::from_millis(n);
        let patience = Duration::from_secs(3);
        let seqs = |frames: &[Bytes]| frames.iter().map(|f| Header::parse(f).unwrap().seq).collect::<Vec<_>>();
        let offer = |t: &mut LayerTx, key, at| t.frame(1, key, 0, vec![0], ms(at)).is_some();

        assert!(offer(&mut t, true, 0) && offer(&mut t, false, 16));
        t.set_paused(true, ms(20));
        assert!(!offer(&mut t, true, 32) && !offer(&mut t, false, 48));
        assert!(t.catch_up(ms(5000), patience).is_empty(), "nothing leaves while paused");

        // A moving picture: wait for the keyframe.
        t.set_paused(false, ms(5000));
        assert!(!offer(&mut t, false, 5010));
        assert!(t.catch_up(ms(5100), patience).is_empty());
        assert!(offer(&mut t, true, 5200) && offer(&mut t, false, 5216));
        assert!(t.catch_up(ms(9000), patience).is_empty(), "already going: nothing is repeated");

        // A still picture: the group since the last keyframe, then on from there.
        t.set_paused(true, ms(9000));
        assert!(!offer(&mut t, false, 9016));
        t.set_paused(false, ms(9100));
        assert_eq!(seqs(&t.catch_up(ms(9600), patience)), [5, 6, 7]);
        assert!(offer(&mut t, false, 9700));

        // A picture that keeps changing without ever bringing a keyframe: the same, after a while.
        t.set_paused(true, ms(10_000));
        t.set_paused(false, ms(10_000));
        for at in (10_100..13_000).step_by(100) {
            assert!(!offer(&mut t, false, at) && t.catch_up(ms(at), patience).is_empty());
        }
        assert!(!offer(&mut t, false, 13_000));
        assert_eq!(seqs(&t.catch_up(ms(13_000), patience)), (5..39).collect::<Vec<_>>());
    }

    #[cfg(all(test, target_os = "macos"))]
    #[test]
    fn videotoolbox_command_pieces() {
        let a = Args::try_parse_from(["x", "--room=r", "--token=t", "--server=https://h"]).unwrap();
        assert_eq!((a.codec.as_str(), a.encoder.as_str()), ("h264", "videotoolbox"));
        assert_eq!(a.layers, "source,720:4000,480:1500");
        let args = encoder_args(&a, 12_000, 1).join(" ");
        assert!(args.starts_with("-c:v h264_videotoolbox -b:v 12000k -maxrate 12000k"), "{args}");
        assert!(args.contains("-flags +low_delay") && args.contains("-bsf:v h264_metadata=aud=insert -f h264"), "{args}");
        assert!(!args.contains("-aud 1") && !args.contains("-preset"), "{args}");
        assert!(Args::try_parse_from(["x", "--room=r", "--token=t", "--server=https://h", "--codec=av1"]).is_err());
        let g = device_graph(&[Layer { width: 640, height: 360, kbps: 1 }], None);
        assert!(g.ends_with("out_range=tv,format=yuv420p[v0]"), "{g}");
        let input = mac::screen_input(1, 30).join(" ");
        assert!(input.ends_with("-framerate 30 -capture_cursor 1 -pixel_format nv12 -i Capture screen 1:none"), "{input}");
    }

    #[cfg(all(test, windows))]
    #[test]
    fn device_command_pieces() {
        let d = VideoDevice { id: "@device_a".into(), name: "Cam".into() };
        let m = Mode { format: "vcodec=mjpeg".into(), width: 1920, height: 1080, max_fps: 30.0 };
        let input = device_input(&d, &m, 60).join(" ");
        assert!(input.contains("-video_size 1920x1080 -framerate 30 -vcodec mjpeg -i video=@device_a"), "{input}");
        let layers = [Layer { width: 640, height: 360, kbps: 1 }, Layer { width: 320, height: 180, kbps: 1 }];
        let g = device_graph(&layers, Some((640, 360)));
        assert!(g.contains("split=3[s0][s1][s2]") && g.ends_with(";[s2]fps=30,scale=640:360:flags=bicubic,format=rgba[preview]"), "{g}");
        assert!(Args::try_parse_from(["x", "--room=r", "--token=t", "--server=https://h", "--preview"]).is_ok(), "screens too");
        let g = device_graph(&layers, None);
        assert!(g.contains("split=2[s0][s1]") && g.ends_with("[s1]scale=320:180:flags=bicubic:out_range=tv,format=yuv420p[v1]"), "{g}");
        assert!(Args::try_parse_from(["x", "--room=r", "--token=t", "--server=https://h", "--video-device=a", "--monitor=0"]).is_err());
    }

    #[cfg(windows)]
    /// What ffmpeg captures.
    #[derive(Clone, Copy)]
    enum Source {
        Monitor(u64),
        Window(u64),
    }

    #[cfg(windows)]
    impl Source {
        /// The `gfxcapture` option choosing the source.
        fn target(self) -> String {
            match self {
                Source::Monitor(h) => format!("hmonitor={h}"),
                Source::Window(h) => format!("hwnd={h}"),
            }
        }

        /// `gfxcapture` options choosing the source and the size of layer `i`.
        fn options(self, i: usize, l: &Layer) -> String {
            let size = |mode: &str| format!(":width={}:height={}:resize_mode={mode}:scale_mode=bicubic", l.width, l.height);
            let target = self.target();
            match self {
                // The full-resolution layer of a screen is captured as is.
                Source::Monitor(_) if i == 0 => target,
                Source::Monitor(_) => format!("{target}{}", size("scale")),
                // A window can be resized while shared: keep the announced size and its shape.
                Source::Window(_) => format!("{target}{}", size("scale_aspect")),
            }
        }
    }

    #[cfg(all(test, windows))]
    #[test]
    fn capture_options_and_layers_of_a_narrow_window() {
        let l = Layer { width: 640, height: 360, kbps: 1 };
        assert_eq!(Source::Monitor(7).options(0, &l), "hmonitor=7");
        assert!(Source::Monitor(7).options(1, &l).ends_with("resize_mode=scale:scale_mode=bicubic"));
        let preview = preview_graph(Source::Window(9), (1280, 720));
        assert!(preview.starts_with("gfxcapture=hwnd=9:max_framerate=30:width=1280:height=720:"), "{preview}");
        assert!(preview.ends_with(",hwdownload,format=bgra,format=rgba[preview]"), "{preview}");
        assert_eq!(Source::Window(9).options(0, &l), "hwnd=9:width=640:height=360:resize_mode=scale_aspect:scale_mode=bicubic");
        // 480 px high from a 200x900 window would be 106 px wide: too small to encode.
        let narrow = plan_layers("source,720:4000,480:1500", 200, 900, "av1").unwrap();
        assert_eq!(narrow.iter().map(|l| (l.width, l.height)).collect::<Vec<_>>(), [(200, 900), (160, 720)]);
        assert!(Args::try_parse_from(["x", "--room=r", "--token=t", "--server=https://h", "--window=a", "--monitor=1"]).is_err());
    }

    fn plan_layers(spec: &str, sw: u32, sh: u32, codec: &str) -> Result<Vec<Layer>> {
        let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(2);
        let auto = |h: u32| {
            let k = match h {
                2000.. => 28_000,
                1400.. => 16_000,
                1000.. => 10_000,
                700.. => 4_000,
                _ => 1_500,
            };
            if codec == "h264" { k * 3 / 2 } else { k }
        };
        let mut out: Vec<Layer> = Vec::new();
        for item in spec.split(',').map(str::trim) {
            let (h, k) = item.split_once(':').map_or((item, None), |(h, k)| (h, Some(k)));
            let (w, h) = if h == "source" {
                (sw, sh)
            } else {
                let h: u32 = h.parse().with_context(|| format!("bad layer {item}"))?;
                if out.iter().any(|l| l.height <= h) || h >= sh {
                    continue; // not smaller than an existing layer
                }
                let size = (even(h as f64 * sw as f64 / sh as f64), even(h as f64));
                if size.0 < MIN_WIDTH || size.1 < MIN_HEIGHT {
                    continue; // too small to encode
                }
                size
            };
            let kbps = match k {
                Some(k) => k.parse().with_context(|| format!("bad bitrate in {item}"))?,
                None => auto(h),
            };
            out.push(Layer { width: w, height: h, kbps });
        }
        if out.is_empty() || out[0].height != sh {
            bail!("--layers must start with `source`");
        }
        Ok(out)
    }

    /// AV1 on NVENC is encoded in 10 bit from the 8 bit capture: less banding in skies and
    /// shadows at the same bitrate; browsers decode it (in hardware on recent GPUs).
    fn ten_bit(a: &Args) -> bool {
        a.codec == "av1" && a.encoder == "nvenc"
    }

    fn codec_string(h264: bool, ten_bit: bool, w: u32, h: u32, fps: u32) -> String {
        let rate = w as u64 * h as u64 * fps as u64;
        if h264 {
            let lvl = match rate {
                ..=124_416_000 => "2a",
                ..=221_184_000 => "33",
                _ => "34",
            };
            format!("avc1.6400{lvl}")
        } else {
            let lvl = match rate {
                ..=133_693_440 => "09",
                ..=267_386_880 => "12",
                _ => "13",
            };
            format!("av01.0.{lvl}M.{}", if ten_bit { "10" } else { "08" })
        }
    }

    /// `oversample`: how many times the real frame rate ffmpeg believes the input has.
    fn encoder_args(a: &Args, kbps: u32, oversample: u32) -> Vec<String> {
        let enc = format!("{}_{}", a.codec, a.encoder);
        let mut v: Vec<String> = vec!["-c:v".into(), enc];
        let nvenc = a.encoder == "nvenc";
        // ffmpeg tells the encoder the capture rate (fps x OVERSAMPLE), so it budgets each frame as
        // if that many arrived: rates must be scaled up or the output is a quarter of what was asked.
        // NVENC VBR overshoots its maximum by up to 20%, hence 5/6. The VBV stays in real bits.
        let told = kbps.saturating_mul(oversample);
        let told = if nvenc { told / 6 * 5 } else { told };
        let common = format!(
            // Small VBV (~200 ms) keeps keyframes from bursting far above the link rate.
            // Keyframes by time, not frame count: capture is variable-rate (no frames on a static screen).
            "-b:v {told}k -maxrate {told}k -bufsize {}k -g 100000 -force_key_frames expr:gte(t,n_forced*{}) -bf 0",
            kbps / 5,
            a.gop_sec.max(1)
        );
        let vendor = if a.encoder == "videotoolbox" {
            // low_delay selects VideoToolbox's low latency rate control (Apple Silicon).
            "-profile:v high -realtime 1 -flags +low_delay".to_string()
        } else if nvenc {
            // VBR at constant quality: when little moves, the few frames get the bits to stay sharp,
            // up to the maximum. cq scales differ: AV1 0-63, H.264 0-51.
            // forced-idr: forced keyframes must be real IDR/KEY frames (with sequence header), not intra-only.
            // multipass qres + AQ: measurably better quality, still far below the GPU's budget.
            let cq = a.profile().cq(a.codec == "av1");
            let mut o = format!(
                "-preset {} -tune ull -rc vbr -cq {cq} -zerolatency 1 -delay 0 -multipass qres -spatial-aq 1 -temporal-aq 1 -forced-idr 1",
                a.preset
            );
            if ten_bit(a) {
                o += " -highbitdepth 1";
            }
            o
        } else {
            "-usage ultralowlatency -rc cbr -quality speed".to_string()
        };
        v.extend(common.split(' ').chain(vendor.split(' ')).map(String::from));
        if a.codec == "h264" {
            // The reader splits frames at access unit delimiters; VideoToolbox cannot add them.
            if a.encoder == "videotoolbox" {
                v.extend(["-bsf:v", "h264_metadata=aud=insert"].map(String::from));
            } else {
                v.extend(["-aud", "1"].map(String::from));
            }
            v.extend(["-f", "h264"].map(String::from));
        } else {
            v.extend(["-f", "ivf"].map(String::from));
        }
        // passthrough: never let the CLI duplicate frames to fake a constant rate (bursts of dups).
        // Fine time base: at the default 1/fps two jittery frames share a tick, and from then on
        // ffmpeg rewrites (and logs) the timestamp of every frame.
        v.extend(["-fps_mode", "passthrough", "-enc_time_base", "1/90000", "-flush_packets", "1"].map(String::from));
        v
    }

    /// `gfxcapture` graph of the preview: sized on the GPU, then brought to memory.
    #[cfg(windows)]
    fn preview_graph(source: Source, (w, h): (u32, u32)) -> String {
        let target = source.target();
        format!(
            "gfxcapture={target}:max_framerate={PREVIEW_FPS}:width={w}:height={h}:resize_mode=scale_aspect:scale_mode=bicubic,\
             hwdownload,format=bgra,format=rgba[preview]"
        )
    }

    /// A capture of its own for the settings window's preview, writing to our stdout. Apart from
    /// the layers, so that it can fail or lag without touching what viewers get.
    #[cfg(windows)]
    fn spawn_preview(ffmpeg: &str, source: Source, size: (u32, u32)) -> Result<mpsc::Receiver<String>> {
        let mut child = Command::new(ffmpeg)
            .args(["-hide_banner", "-nostats", "-loglevel", "warning", "-filter_complex"])
            .arg(preview_graph(source, size))
            .args(["-map", "[preview]", "-fps_mode", "passthrough"])
            .args(["-f", "rawvideo", "-flush_packets", "1", "pipe:1"])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("starting ffmpeg (preview)")?;
        let (ended_tx, ended) = mpsc::channel(1);
        tokio::spawn(async move {
            let s = child.wait().await;
            let _ = ended_tx.send(format!("preview stopped: {s:?}")).await;
        });
        Ok(ended)
    }

    #[cfg(windows)]
    /// One ffmpeg per layer: several Windows Graphics Capture sessions inside one process
    /// starve each other (measured: 7 fps instead of 60), separate processes do not.
    /// Returns a channel that fires when any of them exits.
    async fn spawn_video(
        a: &Args,
        source: Source,
        layers: &[Layer],
        start: Instant,
        tx: mpsc::Sender<Msg>,
    ) -> Result<mpsc::Receiver<String>> {
        let (dead_tx, dead_rx) = mpsc::channel(layers.len());
        let h264 = a.codec == "h264";
        for (i, l) in layers.iter().enumerate() {
            // Windows Graphics Capture is event driven: no Sleep() pacing, whose 15.6 ms timer
            // granularity made ddagrab emit frames in uneven pairs. Capture at 4x the target
            // rate, stamp frames with the wall clock, then keep at most one per 1/fps slot
            // (drop-only: unlike `fps`, it never invents duplicates after a static period).
            // Lower layers are scaled by the capture itself, on the GPU.
            let target = source.options(i, l);
            let (rate, s) = (a.fps * OVERSAMPLE, format!("{:.5}", 1.0 / a.fps as f64));
            // ld(0) = start of the next slot; a third of the slot absorbs vsync quantization
            // (5 ms at 60 fps, and still meaningful at 120 and 240, where a fixed 4 ms
            // would swallow almost the whole 4.2 ms slot).
            let tol = format!("{:.5}", 0.3 / a.fps as f64);
            let graph = format!(
                r"gfxcapture={target}:max_framerate={rate},setpts=(RTCTIME-RTCSTART)/(TB*1000000),select='if(gte(t\,ld(0)-{tol})\,st(0\,if(gt(t\,ld(0)+{s})\,t+{s}\,ld(0)+{s}))*0+1\,0)'[v]"
            );
            let mut child = Command::new(&a.ffmpeg)
                .args(["-hide_banner", "-nostats", "-loglevel", "warning", "-filter_complex"])
                .arg(&graph)
                .args(["-map", "[v]"])
                .args(encoder_args(a, l.kbps, OVERSAMPLE))
                .arg("pipe:1")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .context("starting ffmpeg")?;
            let out = child.stdout.take().unwrap();
            let tx = tx.clone();
            tokio::spawn(async move {
                if let Err(e) = read_layer(out, i as u8, h264, start, tx).await {
                    eprintln!("layer {i} reader stopped: {e:#}");
                }
            });
            let dead_tx = dead_tx.clone();
            tokio::spawn(async move {
                let s = child.wait().await;
                let _ = dead_tx.send(format!("ffmpeg (layer {i}) exited: {s:?}")).await;
            });
        }
        Ok(dead_rx)
    }

    async fn read_layer(
        out: impl AsyncRead + Unpin,
        layer: u8,
        h264: bool,
        start: Instant,
        tx: mpsc::Sender<Msg>,
    ) -> Result<()> {
        let mut r = BufReader::with_capacity(1 << 20, out);
        let ts = || start.elapsed().as_micros() as u64;
        let send = |key: bool, data: Vec<u8>| {
            // Never block the encoder: if the network lags, drop here (the sender then waits for a key).
            let _ = tx.try_send(Msg::Video { layer, key, ts_us: ts(), data });
        };
        if h264 {
            // shortcut: Annex B has no frame lengths, so an AU is emitted when the next AUD arrives
            // (+1 frame latency); AV1/IVF has none of this.
            let mut buf = Vec::new();
            let mut chunk = vec![0u8; 1 << 20];
            loop {
                let n = r.read(&mut chunk).await?;
                if n == 0 {
                    bail!("eof");
                }
                buf.extend_from_slice(&chunk[..n]);
                for (au, key) in h264_split(&mut buf) {
                    send(key, au);
                }
                if buf.len() > MAX_FRAME {
                    bail!("h264 stream without AUDs");
                }
            }
        }
        let mut hdr = [0u8; 32];
        r.read_exact(&mut hdr).await?;
        if &hdr[..4] != b"DKIF" {
            bail!("not an IVF stream");
        }
        loop {
            let mut fh = [0u8; 12];
            r.read_exact(&mut fh).await?;
            let size = u32::from_le_bytes(fh[..4].try_into()?) as usize;
            if size > MAX_FRAME {
                bail!("frame too large: {size}");
            }
            let mut data = vec![0u8; size];
            r.read_exact(&mut data).await?;
            send(av1_is_key(&data), data);
        }
    }

    #[derive(Clone)]
    pub(crate) struct AudioDevice {
        /// System id of the device: stays the same across restarts.
        pub(crate) id: String,
        pub(crate) name: String,
        /// Recording device (microphone, line in); otherwise playback, captured by loopback.
        pub(crate) input: bool,
    }

    /// Playback devices first, then recording ones.
    pub(crate) fn audio_devices() -> Vec<AudioDevice> {
        // On a thread of its own: audio calls on the settings window's thread could process its
        // messages while it is drawing, and freeze it.
        std::thread::spawn(|| {
            let host = cpal::default_host();
            let describe = |d: cpal::Device, input| {
                Some(AudioDevice { id: d.id().ok()?.to_string(), name: d.description().ok()?.name().to_string(), input })
            };
            let mut all: Vec<AudioDevice> = Vec::new();
            if let Ok(out) = host.output_devices() {
                all.extend(out.filter_map(|d| describe(d, false)));
            }
            if let Ok(inp) = host.input_devices() {
                all.extend(inp.filter_map(|d| describe(d, true)));
            }
            all
        })
        .join()
        .unwrap_or_default()
    }

    /// The devices a microphone can be chosen from.
    fn recording(mut all: Vec<AudioDevice>) -> Vec<AudioDevice> {
        all.retain(|d| d.input);
        all
    }

    /// The device meant by `--audio-device` or `--mic-device`: its id, or its name (or a part
    /// only it has).
    fn find_audio(mut all: Vec<AudioDevice>, query: &str) -> Result<AudioDevice> {
        let names: Vec<&str> = all.iter().map(|d| d.name.as_str()).collect();
        let Some(i) = all.iter().position(|d| d.id == query).or_else(|| find_title(&names, query)) else {
            let list: String = all
                .iter()
                // The id also works: the way to pick between two devices with the same name.
                .map(|d| format!("  [{}] {}  (id {})\n", if d.input { "recording" } else { "playback" }, d.name, d.id))
                .collect();
            bail!("audio device not found (unplugged, or the name matches several), available:\n{list}");
        };
        Ok(all.swap_remove(i))
    }

    #[cfg(test)]
    #[test]
    fn audio_device_by_id_or_name() {
        let dev = |id: &str, name: &str, input| AudioDevice { id: id.into(), name: name.into(), input };
        let all = vec![dev("a", "Speakers (USB)", false), dev("b", "Microphone (USB)", true)];
        assert_eq!(find_audio(all.clone(), "b").unwrap().name, "Microphone (USB)");
        assert_eq!(find_audio(all.clone(), "speakers").unwrap().id, "a");
        assert!(find_audio(all.clone(), "usb").is_err(), "ambiguous");
        assert_eq!(find_audio(recording(all.clone()), "usb").unwrap().id, "b", "a microphone is a recording device");
        assert!(find_audio(all, "gone").is_err());
        let parse = |extra: [&str; 2]| {
            Args::try_parse_from(["x", "--room=r", "--token=t", "--server=https://h"].into_iter().chain(extra))
        };
        assert!(parse(["--no-audio", "--audio-device=a"]).is_err());
        assert!(parse(["--no-audio", "--mic"]).is_ok(), "the microphone does not need the system sound");
        assert!(parse(["--mic", "--mic-volume=201"]).is_err());
    }

    /// Plays `queue` on the default playback device until the returned stream is dropped.
    fn listen(cfg: &cpal::SupportedStreamConfig, queue: Arc<std::sync::Mutex<VecDeque<u8>>>) -> Result<cpal::Stream> {
        let out = cpal::default_host().default_output_device().context("no output device")?;
        let stream = out.build_output_stream_raw(
            cfg.config(),
            cfg.sample_format(),
            move |data: &mut cpal::Data, _: &_| hear_pop(&mut queue.lock().unwrap(), data.bytes_mut()),
            |e| eprintln!("direct listening error: {e}"),
            None,
        )?;
        stream.play()?;
        let name = out.description().map(|d| d.name().to_string()).unwrap_or_default();
        eprintln!("direct listening on '{name}'");
        Ok(stream)
    }

    /// Needs real audio devices, plays only silence: `cargo test -- --ignored`.
    #[cfg(test)]
    #[test]
    #[ignore]
    fn playback_accepts_every_recording_format() {
        for w in audio_devices().into_iter().filter(|d| d.input) {
            let dev = cpal::default_host().device_by_id(&w.id.parse().unwrap()).unwrap();
            let cfg = dev.default_input_config().unwrap();
            println!("{}: {} Hz, {} ch", w.name, cfg.sample_rate(), cfg.channels());
            let _stream = listen(&cfg, Default::default()).unwrap();
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn track_name(track: u8) -> &'static str {
        if track == AUDIO_MIC { "microphone" } else { "audio" }
    }

    /// One track: capture -> volume -> ffmpeg (Opus) -> Ogg packets -> datagrams. `wanted` is the
    /// chosen device; without it the system track takes what plays on the default output, the
    /// microphone track the default recording device.
    fn spawn_audio(
        a: &Args,
        track: u8,
        wanted: Option<&AudioDevice>,
        volumes: Arc<[AtomicU32; 2]>,
        start: Instant,
        tx: mpsc::Sender<Msg>,
    ) -> Result<std::process::Child> {
        let host = cpal::default_host();
        let mic = track == AUDIO_MIC;
        let label = track_name(track);
        // The system sound without Discord is not a device: Windows serves it by process loopback.
        let exclude = a.exclude_discord && !mic && wanted.is_none();
        if exclude && !cfg!(windows) {
            eprintln!("--exclude-discord is Windows only: the sound of Discord is sent");
        }
        let exclude = exclude && cfg!(windows);
        // (device, whether it records) of a cpal capture.
        let source = if exclude {
            None
        } else {
            let dev = match wanted {
                Some(w) => host.device_by_id(&w.id.parse()?).context("the chosen audio device is gone")?,
                None if mic => host.default_input_device().context("no recording device")?,
                None => host.default_output_device().context("no output device")?,
            };
            // cpal records a playback device by loopback.
            let input = mic || wanted.is_some_and(|w| w.input);
            // On a Mac cpal records the microphone, not the playback, of a device that has both.
            if cfg!(target_os = "macos") && !input && dev.supports_input() {
                bail!("this output device also records, so its sound cannot be captured: pick another output");
            }
            Some((dev, input))
        };
        let input = source.as_ref().is_some_and(|(_, input)| *input);
        let (tag, bytes, rate, ch, cfg) = match &source {
            Some((dev, input)) => {
                let cfg = if *input { dev.default_input_config()? } else { dev.default_output_config()? };
                let (tag, bytes) = match cfg.sample_format() {
                    cpal::SampleFormat::F32 => (3, 4),
                    cpal::SampleFormat::I16 => (1, 2),
                    cpal::SampleFormat::I32 => (1, 4),
                    other => bail!("unsupported mix format {other:?}"),
                };
                let (rate, ch) = (cfg.sample_rate(), cfg.channels());
                let name = dev.description().map(|d| d.name().to_string()).unwrap_or_default();
                let kind = if *input { "recording" } else { "playback" };
                eprintln!("{label}: {kind} device '{name}', {rate} Hz, {ch} ch");
                (tag, bytes, rate, ch, Some(cfg))
            }
            #[cfg(windows)]
            None => {
                use lynx::exclude::{FORMAT_BYTES, FORMAT_CHANNELS, FORMAT_RATE};
                (3, FORMAT_BYTES, FORMAT_RATE, FORMAT_CHANNELS, None)
            }
            #[cfg(not(windows))]
            None => unreachable!("only Windows excludes"),
        };
        // Playing back what a playback device plays would feed it to itself. Never the microphone.
        let hear = a.hear && input && !mic;
        if a.hear && !input {
            eprintln!("direct listening needs a recording device (e.g. the capture card's input)");
        }
        let kbps = a.audio_kbps;
        let mut child = std::process::Command::new(&a.ffmpeg)
            // One 10 ms block per read, so every Opus packet leaves as soon as its sound exists.
            .args(["-hide_banner", "-loglevel", "error", "-f", "wav", "-ignore_length", "1"])
            .args(["-max_size", &(rate / 100 * u32::from(ch) * u32::from(bytes)).to_string()])
            .args(["-i", "pipe:0", "-ac", "2", "-ar", "48000"])
            .args(["-c:a", "libopus", "-b:a", &format!("{kbps}k"), "-application", "lowdelay"])
            .args(["-frame_duration", "10", "-f", "ogg", "-page_duration", "10000", "-flush_packets", "1", "pipe:1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("starting ffmpeg (audio)")?;
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        stdin.write_all(&wav_header(tag, rate, ch, bytes)).context("starting ffmpeg (audio)")?;

        let (pcm_tx, pcm_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(64);
        std::thread::spawn(move || {
            for buf in pcm_rx {
                if stdin.write_all(&buf).is_err() {
                    break;
                }
            }
        });
        // cpal streams are !Send: keep it alive on its own thread.
        let (ok_tx, ok_rx) = std::sync::mpsc::channel();
        match source {
            None => {
                // Everything but Discord: raw WASAPI, which cpal cannot do. Its own thread inside.
                #[cfg(windows)]
                let started = lynx::exclude::Capture::start(move |data| {
                    let mut sent = data.to_vec();
                    apply_volume(&mut sent, tag, bytes, volumes[usize::from(track)].load(Ordering::Relaxed));
                    // Disconnected: ffmpeg is gone, the stream is over.
                    !matches!(pcm_tx.try_send(sent), Err(std::sync::mpsc::TrySendError::Disconnected(_)))
                });
                #[cfg(windows)]
                started?;
                let _ = ok_tx.send(Ok(()));
            }
            Some((dev, _)) => {
                let cfg = cfg.expect("cpal capture has its config");
                std::thread::spawn(move || {
                    let queue = Arc::new(std::sync::Mutex::new(VecDeque::new()));
                    let block = usize::from(ch) * bytes as usize;
                    let cap = rate as usize / 10 * block; // 100 ms
                    // Same format as the capture: Windows converts it for the playback device.
                    let _speaker = hear.then(|| listen(&cfg, queue.clone())).and_then(|s| {
                        s.map_err(|e| eprintln!("direct listening unavailable: {e:#}")).ok()
                    });
                    let stream = dev.build_input_stream_raw(
                        cfg.config(),
                        cfg.sample_format(),
                        move |data: &cpal::Data, _: &_| {
                            // Already little endian, in the format ffmpeg was told.
                            let mut sent = data.bytes().to_vec();
                            apply_volume(&mut sent, tag, bytes, volumes[usize::from(track)].load(Ordering::Relaxed));
                            let _ = pcm_tx.try_send(sent);
                            // Direct listening keeps the captured level: the volume is the viewers'.
                            if hear {
                                hear_push(&mut queue.lock().unwrap(), data.bytes(), cap, block);
                            }
                        },
                        move |e| eprintln!("{label} capture error: {e}"),
                        None,
                    );
                    match stream.and_then(|s| s.play().map(|_| s).map_err(Into::into)) {
                        Ok(s) => {
                            let _ = ok_tx.send(Ok(()));
                            loop {
                                std::thread::park();
                                let _ = &s;
                            }
                        }
                        Err(e) => {
                            let _ = ok_tx.send(Err(anyhow::anyhow!("audio capture: {e}")));
                        }
                    }
                });
            }
        }
        ok_rx.recv()??;

        std::thread::spawn(move || {
            let mut seq = 0u32;
            let mut prev: Vec<u8> = Vec::new();
            let _ = ogg_packets(stdout, |pkt| {
                if pkt.starts_with(b"OpusHead") || pkt.starts_with(b"OpusTags") {
                    return;
                }
                let h = Header { kind: KIND_AUDIO, layer: track, key: true, seq, ts_us: start.elapsed().as_micros() as u64 };
                let mut d = Vec::with_capacity(18 + pkt.len() + prev.len());
                h.write(&mut d);
                d.extend_from_slice(&(pkt.len() as u16).to_be_bytes());
                d.extend_from_slice(&pkt);
                d.extend_from_slice(&prev); // redundancy: previous packet rides along
                let _ = tx.blocking_send(Msg::Audio(d.into()));
                prev = pkt;
                seq = seq.wrapping_add(1);
            });
        });
        Ok(child)
    }

    fn transport() -> quinn::TransportConfig {
        let mut t = quinn::TransportConfig::default();
        t.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
        t.send_fairness(false);
        t.keep_alive_interval(Some(Duration::from_secs(2)));
        t.max_idle_timeout(Some(Duration::from_secs(15).try_into().unwrap()));
        t
    }

    async fn connect(a: &Args) -> Result<Connection> {
        let builder = ClientConfig::builder().with_bind_default();
        let mut cfg = match &a.cert_hash {
            Some(h) => builder.with_server_certificate_hashes([h.parse::<Sha256Digest>()?]).build(),
            None => builder.with_native_certs().build(),
        };
        cfg.quic_config_mut().transport_config(Arc::new(transport()));
        let url = format!("{}/pub/{}?token={}", a.server.trim_end_matches('/'), a.room, a.token);
        Ok(Endpoint::client(cfg)?.connect(url).await?)
    }

    /// A layer coming out of a pause on a picture that stopped changing sends what it has.
    const STILL: Duration = Duration::from_millis(500);

    /// Per-layer uplink: same idea as the relay, if the streamer's own upload
    /// cannot keep up, stale frames of that layer are reset and it restarts at a keyframe.
    /// While the relay has it paused nothing is sent.
    struct LayerTx {
        inflight: VecDeque<(Instant, JoinHandle<()>)>,
        gen_tx: watch::Sender<u64>,
        need_key: bool,
        seq: u32,
        paused: bool,
        /// Frames since the latest keyframe, as sent on the wire; kept while paused too.
        group: Vec<Bytes>,
        /// When the pause ended, until the layer is going again.
        resumed: Option<Instant>,
        last_frame: Instant,
    }

    impl LayerTx {
        fn new() -> Self {
            LayerTx {
                inflight: VecDeque::new(),
                gen_tx: watch::channel(0).0,
                need_key: true,
                seq: 0,
                paused: false,
                group: Vec::new(),
                resumed: None,
                last_frame: Instant::now(),
            }
        }

        /// Takes a frame from the encoder; returns it if it is to be sent now.
        fn frame(&mut self, layer: u8, key: bool, ts_us: u64, data: Vec<u8>, now: Instant) -> Option<Bytes> {
            let seq = self.seq;
            self.seq = self.seq.wrapping_add(1);
            let mut buf = Vec::with_capacity(16 + data.len());
            Header { kind: KIND_VIDEO, layer, key, seq, ts_us }.write(&mut buf);
            buf.extend_from_slice(&data);
            let buf = Bytes::from(buf);
            self.last_frame = now;
            // An incomplete group is useless: none until a keyframe, none past the relay's limit.
            if key || self.group.len() >= 900 {
                self.group.clear();
            }
            if key || !self.group.is_empty() {
                self.group.push(buf.clone());
            }
            if self.paused || (self.need_key && !key) {
                return None;
            }
            self.need_key = false;
            self.resumed = None;
            Some(buf)
        }

        fn set_paused(&mut self, paused: bool, now: Instant) {
            if paused == self.paused {
                return;
            }
            self.paused = paused;
            self.need_key = true;
            self.resumed = (!paused).then_some(now);
        }

        /// After a pause the layer restarts at the next keyframe. A picture that stands still, or
        /// changes rarely, may not bring one for a long time: then the current group goes out.
        fn catch_up(&mut self, now: Instant, patience: Duration) -> Vec<Bytes> {
            let due = self.resumed.is_some_and(|since| {
                now.duration_since(self.last_frame) >= STILL || now.duration_since(since) >= patience
            });
            if !due || self.group.is_empty() {
                return Vec::new();
            }
            self.resumed = None;
            self.need_key = false;
            self.group.clone()
        }

        fn send(&mut self, conn: &Connection, layer: u8, key: bool, ts_us: u64, data: Vec<u8>) {
            while self.inflight.front().is_some_and(|(_, h)| h.is_finished()) {
                self.inflight.pop_front();
            }
            let limit = conn.rtt() * 3 / 2 + Duration::from_millis(300);
            if self.inflight.front().is_some_and(|(t, _)| t.elapsed() > limit) {
                self.gen_tx.send_modify(|g| *g += 1);
                self.inflight.clear();
                self.need_key = true;
            }
            if let Some(buf) = self.frame(layer, key, ts_us, data, Instant::now()) {
                self.put(conn, layer, buf);
            }
        }

        /// Sends one frame on a stream of its own.
        fn put(&mut self, conn: &Connection, layer: u8, buf: Bytes) {
            let conn = conn.clone();
            let mut gen_rx = self.gen_tx.subscribe();
            let gen_now = *gen_rx.borrow();
            let h = tokio::spawn(async move {
                let Ok(opening) = conn.open_uni().await else { return };
                let Ok(mut s) = opening.await else { return };
                // Smaller layers first: on a weak uplink the low layers must survive.
                s.set_priority(layer as i32);
                let cancelled = tokio::select! {
                    _ = async {
                        if s.write_all(&buf).await.is_ok() && s.finish().await.is_ok() {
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

    /// The relay's next message; `None` once the stream is over or makes no sense.
    async fn read_upload(s: &mut RecvStream) -> Option<Upload> {
        let mut len = [0u8; 4];
        s.read_exact(&mut len).await.ok()?;
        let len = u32::from_be_bytes(len) as usize;
        if len > 64 << 10 {
            return None;
        }
        let mut body = vec![0; len];
        s.read_exact(&mut body).await.ok()?;
        serde_json::from_slice(&body).ok()
    }

    async fn network(a: &Args, hello: PubHello, mut rx: mpsc::Receiver<Msg>) -> Result<()> {
        loop {
            let conn = match connect(a).await {
                Ok(c) => c,
                Err(e) => {
                    // TLS errors quote the host name, which is not to be shown.
                    let host = a.server.trim_start_matches("https://").trim_end_matches('/');
                    let host = host.rsplit_once(':').filter(|(_, p)| p.parse::<u16>().is_ok()).map_or(host, |(h, _)| h);
                    let e = format!("{e:#}").replace(host, "server");
                    eprintln!("connect failed: {e}; retrying in 2 s");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
            };
            let access = if hello.password.is_some() { "passcode" } else { "open" };
            eprintln!("connected, room '{}' ({access})", a.room);
            let r = async {
                let (mut ctl, mut from_relay) = conn.open_bi().await?.await?;
                ctl.write_all(&frame_json(&hello)).await?;
                // Read on a task of its own: a read abandoned half way would lose its place.
                // An older relay says nothing, and every layer keeps being sent.
                let (upload_tx, mut upload) = watch::channel(Vec::new());
                tokio::spawn(async move {
                    while let Some(u) = read_upload(&mut from_relay).await {
                        upload_tx.send_replace(u.layers);
                    }
                });
                let patience = Duration::from_secs(u64::from(a.gop_sec) + 1);
                let mut tick = tokio::time::interval(Duration::from_millis(100));
                while rx.try_recv().is_ok() {} // drop what piled up while offline
                let mut tx: Vec<LayerTx> = hello.init.layers.iter().map(|_| LayerTx::new()).collect();
                loop {
                    tokio::select! {
                        m = rx.recv() => match m {
                            Some(Msg::Video { layer, key, ts_us, data }) => {
                                if let Some(t) = tx.get_mut(layer as usize) {
                                    t.send(&conn, layer, key, ts_us, data);
                                }
                            }
                            Some(Msg::Audio(d)) => { let _ = conn.send_datagram(d); }
                            None => bail!("capture stopped"),
                        },
                        Ok(()) = upload.changed() => {
                            let wanted = upload.borrow_and_update().clone();
                            let now = Instant::now();
                            for (i, t) in tx.iter_mut().enumerate() {
                                t.set_paused(!wanted.get(i).copied().unwrap_or(true), now);
                            }
                            let sizes: Vec<String> = hello.init.layers.iter().zip(&tx)
                                .filter(|(_, t)| !t.paused)
                                .map(|(l, _)| format!("{}p", l.height))
                                .collect();
                            eprintln!("uploading: {}", sizes.join(", "));
                        }
                        _ = tick.tick() => {
                            for (i, t) in tx.iter_mut().enumerate() {
                                for frame in t.catch_up(Instant::now(), patience) {
                                    t.put(&conn, i as u8, frame);
                                }
                            }
                        }
                        e = conn.closed() => bail!("connection closed: {e}"),
                    }
                }
                #[allow(unreachable_code)]
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if let Err(e) = r {
                eprintln!("{e:#}; reconnecting");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}
