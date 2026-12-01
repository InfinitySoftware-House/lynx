//! Settings window (Windows, macOS), shown when lynx-stream is started without arguments. "Avvia" runs
//! this same exe with the chosen options as a child process and shows its log.

use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontFamily, FontId, Margin, Rect, RichText, Stroke, StrokeKind, TextStyle, pos2, vec2,
};
use lynx::{AUDIO_MIC, AUDIO_SYSTEM, Profile};
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use std::{
    ffi::OsString,
    os::windows::{ffi::OsStringExt, process::CommandExt},
};
#[cfg(windows)]
use windows_sys::Win32::{
    System::{Console::FreeConsole, Threading::CREATE_NO_WINDOW},
    UI::{
        Controls::Dialogs::{
            GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OPENFILENAMEW,
        },
        WindowsAndMessaging::GetForegroundWindow,
    },
};

use crate::app::{AudioDevice, CODECS, DEFAULT_LAYERS, ENCODERS};
use crate::{MAX_VOLUME, read_preview_header, volume_line};
#[cfg(target_os = "macos")]
use crate::mac::pick_config;

const MAX_MBPS: u32 = 80;
const MAX_BUFFER_MS: u32 = 1000;

/// Language of the window's texts. Proper names and the streamer's own messages are not translated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum Lingua {
    #[default]
    It,
    En,
}

impl Lingua {
    /// The text in this language. Both are given where it is used, so none can be missing.
    pub fn t<'a>(self, it: &'a str, en: &'a str) -> &'a str {
        match self {
            Lingua::It => it,
            Lingua::En => en,
        }
    }
}

/// Anything but "en", also a value written by a newer version, is the default.
impl From<String> for Lingua {
    fn from(code: String) -> Self {
        if code == "en" { Lingua::En } else { Lingua::It }
    }
}

impl From<Lingua> for String {
    fn from(l: Lingua) -> Self {
        l.t("it", "en").into()
    }
}

fn default_audio(l: Lingua) -> &'static str {
    if cfg!(windows) {
        l.t("Predefinita di Windows (quello che senti)", "Windows default (what you hear)")
    } else {
        l.t("Predefinita del Mac (quello che senti)", "Mac default (what you hear)")
    }
}

fn default_mic(l: Lingua) -> &'static str {
    if cfg!(windows) {
        l.t("Predefinito di Windows", "Windows default")
    } else {
        l.t("Predefinito del Mac", "Mac default")
    }
}

/// The app's icon, drawn from `macos/icon.svg`:
/// `sips -s format png -z 128 128 macos/icon.svg --out assets/icon.png`.
const ICON: &[u8] = include_bytes!("../assets/icon.png");

/// Width of the right-hand panel with the stream's information and controls.
const SIDE_WIDTH: f32 = 400.0;

// Same palette as the viewer page.
const BG: Color32 = Color32::from_rgb(0x0c, 0x0c, 0x0e);
const SURFACE: Color32 = Color32::from_rgb(0x17, 0x17, 0x1a);
const FIELD: Color32 = Color32::from_rgb(0x1f, 0x1f, 0x23);
const LINE: Color32 = Color32::from_rgb(0x27, 0x27, 0x2c);
const HOVER: Color32 = Color32::from_rgb(0x33, 0x33, 0x3a);
const TEXT: Color32 = Color32::from_rgb(0xed, 0xed, 0xef);
const DIM: Color32 = Color32::from_rgb(0x90, 0x90, 0x99);
const ERROR: Color32 = Color32::from_rgb(0xff, 0x8f, 0x85);
const LIVE: Color32 = Color32::from_rgb(0x5e, 0xd3, 0x8c);

/// The side panel's sections before going live.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Section {
    #[default]
    Room,
    Video,
    Audio,
    Server,
}

fn sections(l: Lingua) -> [(Section, &'static str); 4] {
    [(Section::Room, l.t("Stanza", "Room")), (Section::Video, "Video"), (Section::Audio, "Audio"), (Section::Server, "Server")]
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    /// Language of this window.
    language: Lingua,
    /// Relay URL, `https://host:port`.
    server: String,
    /// Address of the page viewers open, empty = the relay's own.
    page: String,
    /// Publish token, the same the relay was started with.
    token: String,
    room: String,
    password: String,
    listed: bool,
    /// Viewers may draw on the picture.
    annotations: bool,
    monitor: usize,
    /// Share one window instead of a screen.
    share_window: bool,
    window_title: String,
    /// Handle of the chosen window, 0 = none. Handles change between runs, so only the title is saved.
    #[serde(skip)]
    hwnd: u64,
    /// Share a video device (webcam, capture card) instead of a screen or window.
    share_device: bool,
    /// Chosen video device id, empty = none. The name is for display.
    video_device: String,
    video_name: String,
    /// Send the system sound.
    audio: bool,
    /// Chosen audio device id, empty = the default playback device. The name is for display.
    audio_device: String,
    audio_name: String,
    /// Volume of the system sound, in percent.
    audio_volume: u32,
    /// Windows: leave Discord's sound out of the system sound (default playback device only).
    exclude_discord: bool,
    /// Send a microphone too.
    mic: bool,
    /// Chosen microphone id, empty = the default recording device. The name is for display.
    mic_device: String,
    mic_name: String,
    /// Volume of the microphone, in percent.
    mic_volume: u32,
    /// With a video device: play its audio input on this PC while streaming.
    hear: bool,
    /// Show in this window what is being sent.
    show_preview: bool,
    /// What the stream is for: `general`, `text` or `gaming` (see `Profile`).
    profile: String,
    fps: u32,
    layers: String,
    /// Highest bitrate of the full-resolution layer; 0 = chosen from the resolution.
    max_mbps: u32,
    /// Anti-stutter delay added by the viewers; 0 = off.
    buffer_ms: u32,
    codec: String,
    encoder: String,
    preset: String,
    gop_sec: u32,
    audio_kbps: u32,
    ffmpeg: String,
}

/// Same defaults as the command line.
impl Default for Settings {
    fn default() -> Self {
        Settings {
            language: Lingua::It,
            server: String::new(),
            page: String::new(),
            token: String::new(),
            room: String::new(),
            password: String::new(),
            listed: false,
            annotations: true,
            monitor: 0,
            share_window: false,
            window_title: String::new(),
            hwnd: 0,
            share_device: false,
            video_device: String::new(),
            video_name: String::new(),
            audio: true,
            audio_device: String::new(),
            audio_name: String::new(),
            audio_volume: 100,
            exclude_discord: false,
            mic: false,
            mic_device: String::new(),
            mic_name: String::new(),
            mic_volume: 100,
            hear: true,
            show_preview: true,
            profile: Profile::General.name().into(),
            fps: 60,
            layers: DEFAULT_LAYERS.into(),
            max_mbps: 0,
            buffer_ms: 150,
            codec: CODECS[0].into(),
            encoder: ENCODERS[0].into(),
            preset: "auto".into(),
            gop_sec: 2,
            audio_kbps: 128,
            ffmpeg: "ffmpeg".into(),
        }
    }
}

impl Settings {
    /// Drops what this system cannot do: a file can come from a PC with another one.
    fn adapt(&mut self) {
        if !CODECS.contains(&self.codec.as_str()) {
            self.codec = CODECS[0].into();
        }
        if !ENCODERS.contains(&self.encoder.as_str()) {
            self.encoder = ENCODERS[0].into();
        }
        // Only whole screens can be shared from a Mac.
        if cfg!(target_os = "macos") {
            (self.share_window, self.share_device) = (false, false);
        }
        self.find_window();
    }

    /// Selects the window with the saved title, if one is open.
    #[cfg(target_os = "macos")]
    fn find_window(&mut self) {}

    /// Selects the window with the saved title, if one is open.
    #[cfg(windows)]
    fn find_window(&mut self) {
        self.hwnd = crate::app::windows().into_iter().find(|w| w.title == self.window_title).map_or(0, |w| w.handle);
    }

    fn room_ok(&self) -> bool {
        let room = self.room.trim();
        (1..=64).contains(&room.len()) && room.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }

    /// Where viewers watch: `?room=` opens a room directly.
    fn page(&self) -> &str {
        let page = trimmed(&self.page);
        if page.is_empty() { trimmed(&self.server) } else { page }
    }

    /// Link that opens the room in the viewer page. Never holds the passcode.
    fn link(&self) -> Option<String> {
        (self.room_ok() && url_ok(self.page())).then(|| format!("{}/?room={}", self.page(), self.room.trim()))
    }

    /// What still prevents starting, if anything, and the section where to fix it.
    fn problem(&self) -> Option<(Section, &'static str)> {
        let l = self.language;
        if !self.room_ok() {
            Some((Section::Room, l.t(
                "Stanza: da 1 a 64 caratteri tra lettere, numeri, - e _.",
                "Room: 1 to 64 characters among letters, numbers, - and _.",
            )))
        } else if trimmed(&self.server).is_empty() {
            Some((Section::Server, l.t(
                "Scrivi l'URL del server nella sezione Server.",
                "Type the server URL in the Server section.",
            )))
        } else if !url_ok(trimmed(&self.server)) {
            Some((Section::Server, l.t(
                "Server: scrivi https://nome:porta, senza altro.",
                "Server: type https://name:port, nothing else.",
            )))
        } else if !url_ok(self.page()) {
            Some((Section::Server, l.t("Pagina: scrivi https://nome, senza altro.", "Page: type https://name, nothing else.")))
        } else if self.token.trim().is_empty() {
            Some((Section::Server, l.t("Scrivi il token nella sezione Server.", "Type the token in the Server section.")))
        } else if !self.token.trim().bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            Some((Section::Server, l.t("Token: solo lettere, numeri, - e _.", "Token: only letters, numbers, - and _.")))
        } else if self.share_device && self.video_device.is_empty() {
            Some((Section::Video, l.t("Scegli il dispositivo video.", "Choose the video device.")))
        } else if self.share_window && !self.share_device && self.hwnd == 0 {
            Some((Section::Video, l.t("Scegli la finestra da condividere.", "Choose the window to share.")))
        } else {
            None
        }
    }

    /// What the preview shows: a change of any of these needs another one.
    fn source_key(&self) -> String {
        if self.share_device {
            format!("device {}", self.video_device)
        } else if self.share_window {
            format!("window {}", self.hwnd)
        } else {
            format!("screen {}", self.monitor)
        }
    }

    /// The option choosing what is shared.
    fn source_arg(&self) -> String {
        if self.share_device {
            format!("--video-device={}", self.video_device)
        } else if self.share_window {
            format!("--hwnd={}", self.hwnd)
        } else {
            format!("--monitor={}", self.monitor)
        }
    }

    /// The streamer showing the source without going live; `None` while none is chosen.
    fn preview_command(&self, exe: &Path) -> Option<Command> {
        let chosen = if self.share_device { !self.video_device.is_empty() } else { !self.share_window || self.hwnd != 0 };
        chosen.then(|| {
            let mut c = Command::new(exe);
            c.args([
                "--preview-only".to_string(),
                // Required by the command line, not used: nothing is sent.
                "--server=-".into(),
                "--room=-".into(),
                "--token=-".into(),
                self.source_arg(),
                format!("--ffmpeg={}", self.ffmpeg.trim()),
                "--stop-on-stdin-close".into(),
            ]);
            c
        })
    }

    /// The streamer command. Passcode and token go in the environment, not in the visible command
    /// line, and replace whatever this PC has there.
    fn command(&self, exe: &Path) -> Command {
        let mut c = Command::new(exe);
        c.args([
            format!("--server={}", trimmed(&self.server)),
            format!("--room={}", self.room.trim()),
            self.source_arg(),
            format!("--profile={}", self.profile),
            format!("--fps={}", self.fps),
            format!("--layers={}", self.layers.trim()),
            format!("--codec={}", self.codec),
            format!("--encoder={}", self.encoder),
            format!("--preset={}", self.preset),
            format!("--gop-sec={}", self.gop_sec),
            format!("--buffer-ms={}", self.buffer_ms.min(MAX_BUFFER_MS)),
            format!("--audio-kbps={}", self.audio_kbps),
            format!("--audio-volume={}", self.audio_volume.min(MAX_VOLUME)),
            format!("--mic-volume={}", self.mic_volume.min(MAX_VOLUME)),
            format!("--ffmpeg={}", self.ffmpeg.trim()),
            "--stop-on-stdin-close".into(),
        ]);
        if self.max_mbps > 0 {
            c.arg(format!("--max-kbps={}", self.max_mbps.min(MAX_MBPS) * 1000));
        }
        if self.listed {
            c.arg("--listed");
        }
        if !self.annotations {
            c.arg("--no-annotations");
        }
        if !self.audio {
            c.arg("--no-audio");
        } else if !self.audio_device.is_empty() {
            c.arg(format!("--audio-device={}", self.audio_device));
        } else if self.exclude_discord {
            c.arg("--exclude-discord");
        }
        if self.mic {
            if self.mic_device.is_empty() {
                c.arg("--mic");
            } else {
                c.arg(format!("--mic-device={}", self.mic_device));
            }
        }
        if self.show_preview {
            c.arg("--preview");
        }
        if self.share_device && self.audio && self.hear {
            c.arg("--hear");
        }
        c.env("LYNX_TOKEN", self.token.trim()).env_remove("LYNX_PASSWORD");
        if !self.password.is_empty() {
            c.env("LYNX_PASSWORD", &self.password);
        }
        c
    }
}

/// An address as typed, without spaces around or a final slash.
fn trimmed(url: &str) -> &str {
    url.trim().trim_end_matches('/')
}

/// `https://host` or `https://host:port`, nothing else.
fn url_ok(url: &str) -> bool {
    url.strip_prefix("https://")
        .is_some_and(|h| !h.is_empty() && h.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b)))
}

fn settings_path() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = PathBuf::from(std::env::var_os("APPDATA")?);
    #[cfg(target_os = "macos")]
    let base = PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support");
    Some(base.join("Lynx").join("streamer.json"))
}

// shortcut: passcode and token are saved in clear text in the user's profile; use DPAPI or the
// Keychain if the computer is shared with people who must not see them.
fn save(s: &Settings) -> Result<()> {
    let path = settings_path()
        .context(s.language.t("cartella delle impostazioni non trovata", "settings folder not found").to_string())?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    write(s, &path)
}

fn write(s: &Settings, path: &Path) -> Result<()> {
    // Write aside then rename, so a crash never leaves a half-written file.
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

/// Reads an exported file. The ffmpeg path stays this PC's: a file received from someone else
/// must not choose which program runs. So does the language.
fn imported(bytes: &[u8], ffmpeg: &str, l: Lingua) -> Result<Settings> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).context(l.t("file non leggibile", "unreadable file").to_string())?;
    // Every field has a default, so without this any JSON would wipe the settings.
    anyhow::ensure!(
        value.get("room").is_some() || value.get("server").is_some(),
        "{}",
        l.t("non è una configurazione di Lynx", "not a Lynx configuration")
    );
    let mut s: Settings =
        serde_json::from_value(value).context(l.t("configurazione non valida", "invalid configuration").to_string())?;
    s.language = l;
    s.ffmpeg = ffmpeg.to_string();
    s.adapt();
    Ok(s)
}

/// Windows dialog to choose a .config file; `None` if cancelled.
#[cfg(windows)]
fn pick_config(save: bool, l: Lingua) -> Option<PathBuf> {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let filter = wide(l.t(
        "Configurazione Lynx (*.config)\0*.config\0Tutti i file\0*.*\0",
        "Lynx configuration (*.config)\0*.config\0All files\0*.*\0",
    ));
    let extension = wide("config");
    let mut file = vec![0; 32768];
    if save {
        let name = wide("lynx.config");
        file[..name.len()].copy_from_slice(&name);
    }
    // SAFETY: zero is valid for every field; the buffers outlive the call and their sizes are right.
    let chosen = unsafe {
        let mut o: OPENFILENAMEW = std::mem::zeroed();
        o.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        o.hwndOwner = GetForegroundWindow();
        o.lpstrFilter = filter.as_ptr();
        o.lpstrFile = file.as_mut_ptr();
        o.nMaxFile = file.len() as u32;
        o.lpstrDefExt = extension.as_ptr();
        o.Flags = OFN_NOCHANGEDIR | if save { OFN_OVERWRITEPROMPT } else { OFN_FILEMUSTEXIST };
        if save { GetSaveFileNameW(&mut o) } else { GetOpenFileNameW(&mut o) }
    };
    let end = file.iter().position(|&c| c == 0)?;
    (chosen != 0).then(|| OsString::from_wide(&file[..end]).into())
}

type Log = Arc<Mutex<VecDeque<String>>>;

/// Newest preview picture not yet shown.
type Frame = Arc<Mutex<Option<egui::ColorImage>>>;

/// Reads the streamer's raw preview until it stops. Always draining: a full pipe would stall ffmpeg.
fn read_preview(mut out: impl Read, frame: &Frame, ctx: &egui::Context) {
    let mut header = [0; 12];
    if out.read_exact(&mut header).is_err() {
        return;
    }
    let Some((w, h)) = read_preview_header(&header) else {
        let _ = std::io::copy(&mut out, &mut std::io::sink());
        return;
    };
    let (w, h) = (w as usize, h as usize);
    let mut buf = vec![0; w * h * 4];
    while out.read_exact(&mut buf).is_ok() {
        *frame.lock().unwrap() = Some(egui::ColorImage::from_rgba_premultiplied([w, h], &buf));
        ctx.request_repaint();
    }
}

fn push(log: &Log, line: String) {
    let mut l = log.lock().unwrap();
    if l.len() >= 500 {
        l.pop_front();
    }
    l.push_back(line);
}

/// Why the preview stopped, from the last messages of the process that made it.
fn explain(log: &VecDeque<String>, lang: Lingua) -> String {
    if log.iter().any(|l| l.contains("screen recording is not allowed")) {
        return lang
            .t(
                "Consenti a Lynx Studio la registrazione dello schermo in Impostazioni di Sistema > Privacy e \
                 sicurezza, poi chiudi e riapri l'app. Se risulta già consentita, toglila dall'elenco e consentila \
                 di nuovo.",
                "Allow Lynx Studio to record the screen in System Settings > Privacy & Security, then quit and \
                 reopen the app. If it already shows as allowed, remove it from the list and allow it again.",
            )
            .into();
    }
    let said: Vec<&str> = log.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    said[said.len().saturating_sub(4)..].join(" ")
}

/// Whether the streamer's latest news about the server is that it is connected.
fn connected<'a>(log: impl DoubleEndedIterator<Item = &'a String>) -> bool {
    log.rev()
        .find_map(|l| {
            if l.starts_with("connected, room") {
                Some(true)
            } else {
                (l.starts_with("connect failed") || l.ends_with("; reconnecting")).then_some(false)
            }
        })
        .unwrap_or(false)
}

/// The qualities being sent now: every layer the streamer announced, or those of them the relay
/// still wants.
// shortcut: read from the messages, of which the last 500 are kept; keep the layers apart if a
// long broadcast loses its badges.
fn uploading(log: &VecDeque<String>) -> Vec<String> {
    let since_connected = log.iter().rev().take_while(|l| !l.starts_with("connected, room"));
    let wanted = { since_connected }.find_map(|l| l.strip_prefix("uploading: "));
    log.iter()
        .filter_map(|l| {
            let mut words = l.strip_prefix("layer ")?.split(' ');
            let height = words.next()?.split_once('x')?.1;
            let fps = words.next()?;
            let sent = wanted.is_none_or(|w| w.split(", ").any(|p| p.strip_suffix('p') == Some(height)));
            (words.next() == Some("fps") && sent).then(|| format!("{height}p {fps} FPS"))
        })
        .collect()
}

/// Percent-encodes a value for a query string.
fn url_encode(s: &str) -> String {
    s.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
        out
    })
}

/// "1:02:03" / "02:03".
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{:02}:{:02}", s / 60, s % 60) }
}

/// The streamer showing the source while not live.
struct Idle {
    /// `source_key` it was started for.
    key: String,
    /// `None` once it stopped by itself; kept so that it is not started again and again.
    child: Option<Child>,
    /// What it said, to explain a failure.
    log: Log,
}

impl Idle {
    /// Closes its input and waits: a killed streamer would leave its ffmpeg running, and a
    /// video device can be open only once.
    fn stop(mut self) {
        let Some(mut c) = self.child.take() else { return };
        drop(c.stdin.take());
        let since = Instant::now();
        while matches!(c.try_wait(), Ok(None)) {
            if since.elapsed() > Duration::from_secs(2) {
                let _ = c.kill();
                let _ = c.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

struct App {
    s: Settings,
    section: Section,
    /// The icon beside the name, once the window is up.
    logo: Option<egui::TextureHandle>,
    /// Windows: one description for each screen.
    #[cfg(windows)]
    screens: Vec<String>,
    /// macOS: how many screens there are; their names depend on the language.
    #[cfg(target_os = "macos")]
    screens: usize,
    /// Refreshed each time the audio menu is opened.
    devices: Vec<AudioDevice>,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    videos: Videos,
    child: Option<Child>,
    log: Log,
    frame: Frame,
    preview: Option<egui::TextureHandle>,
    /// The running streamer was asked for preview pictures.
    previewing: bool,
    idle: Option<Idle>,
    /// The preview fills the whole screen.
    fullscreen: bool,
    show_log: bool,
    /// Something went wrong since the messages were last opened: their icon turns red.
    alert: bool,
    /// When the streamer was started, for the time on air.
    started: Option<Instant>,
    /// When the link was last copied, to show it for a moment.
    copied: Option<Instant>,
    /// Put the passcode in the message sent through WhatsApp or Telegram.
    share_password: bool,
}

impl App {
    fn start(&mut self, ctx: &egui::Context) -> Result<()> {
        if let Err(e) = save(&self.s) {
            let what = self.s.language.t("impostazioni non salvate", "settings not saved");
            push(&self.log, format!("{what}: {e:#}"));
        }
        self.stop_idle();
        self.alert = false;
        let command = self.s.command(&std::env::current_exe()?);
        self.log.lock().unwrap().clear();
        let child = self.spawn(command, self.s.show_preview, self.log.clone(), ctx)?;
        self.previewing = self.s.show_preview;
        self.child = Some(child);
        self.started = Some(Instant::now());
        Ok(())
    }

    /// Runs the streamer: its messages go to `log`, its preview, if asked for, to the window.
    fn spawn(&mut self, mut command: Command, preview: bool, log: Log, ctx: &egui::Context) -> Result<Child> {
        command
            .stdin(Stdio::piped()) // closing it is the stop signal, also if this window dies
            .stdout(if preview { Stdio::piped() } else { Stdio::null() })
            .stderr(Stdio::piped());
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        let what = self.s.language.t("avvio dello streamer", "starting the streamer");
        let mut child = command.spawn().context(what.to_string())?;
        // A new one: a process that is ending cannot write into it.
        self.frame = Frame::default();
        self.preview = None;
        if let Some(out) = child.stdout.take() {
            let (frame, ctx) = (self.frame.clone(), ctx.clone());
            std::thread::spawn(move || read_preview(out, &frame, &ctx));
        }
        let err = child.stderr.take().unwrap();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(err).split(b'\n') {
                let Ok(line) = line else { break };
                push(&log, String::from_utf8_lossy(&line).trim_end().to_string());
                ctx.request_repaint();
            }
        });
        Ok(child)
    }

    fn stop_idle(&mut self) {
        if let Some(idle) = self.idle.take() {
            idle.stop();
            self.preview = None;
        }
    }

    /// While not live, keeps the preview of the chosen source running, if it is wanted.
    fn follow_source(&mut self, ctx: &egui::Context) {
        if self.child.is_some() {
            return;
        }
        let exe = std::env::current_exe().ok().filter(|_| self.s.show_preview);
        let Some(command) = exe.and_then(|exe| self.s.preview_command(&exe)) else {
            self.stop_idle();
            return;
        };
        let key = self.s.source_key();
        if let Some(idle) = &mut self.idle
            && idle.key == key
        {
            let ended = idle.child.as_mut().is_some_and(|c| !matches!(c.try_wait(), Ok(None)));
            if ended {
                idle.child = None;
                self.preview = None;
            } else if idle.child.is_some() {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
            return;
        }
        self.stop_idle();
        let log = Log::default();
        let child = self.spawn(command, true, log.clone(), ctx);
        let child = child.map_err(|e| push(&log, format!("{e:#}"))).ok();
        self.idle = Some(Idle { key, child, log });
    }

    /// The settings of the chosen section.
    fn form(&mut self, ui: &mut egui::Ui) {
        match self.section {
            Section::Room => self.room(ui),
            Section::Video => self.video(ui),
            Section::Audio => self.audio(ui),
            Section::Server => self.server(ui),
        }
    }

    fn room(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.s;
        let l = s.language;
        card(ui, l.t("Stanza", "Room"), |ui| {
            text(ui, l.t("Nome", "Name"), &mut s.room, l.t("es. gta6", "e.g. gta6"), false);
            let passcode = l.t("Passcode per chi guarda", "Passcode for viewers");
            text(ui, passcode, &mut s.password, l.t("vuoto = stanza aperta", "empty = open room"), true);
            ui.checkbox(&mut s.listed, l.t("Mostra la stanza nella pagina del server", "List the room on the server's page"));
            ui.checkbox(&mut s.annotations, l.t("Gli spettatori possono disegnare sul video", "Viewers can draw on the video"))
                .on_hover_text(l.t(
                    "I segni restano visibili agli altri spettatori per pochi secondi e non entrano nel video.",
                    "Other viewers see the strokes for a few seconds; they are not part of the video.",
                ));
        });
        self.share(ui);
    }

    fn video(&mut self, ui: &mut egui::Ui) {
        let screens = self.screen_names();
        let s = &mut self.s;
        let l = s.language;
        #[cfg(windows)]
        let videos = &self.videos;
        card(ui, l.t("Sorgente video", "Video source"), |ui| {
            // A Mac only shares screens: no kind to choose.
            #[cfg(windows)]
            {
                let mut kind = if s.share_device { 2 } else { u8::from(s.share_window) };
                let kinds = [(0, l.t("Schermo", "Screen")), (1, l.t("Finestra", "Window")), (2, l.t("Dispositivo", "Device"))];
                segmented(ui, &mut kind, &kinds);
                (s.share_window, s.share_device) = (kind == 1, kind == 2);
            }
            #[cfg(windows)]
            let other = if s.share_device {
                video_picker(ui, s, videos);
                true
            } else if s.share_window {
                window_picker(ui, s);
                true
            } else {
                false
            };
            #[cfg(target_os = "macos")]
            let other = false;
            if !other {
                let label = caption(ui, l.t("Schermo", "Screen"));
                s.monitor = if s.monitor < screens.len() { s.monitor } else { 0 };
                egui::ComboBox::from_id_salt("screen")
                    .selected_text(screens.get(s.monitor).map_or(l.t("nessuno", "none"), String::as_str))
                    .width(ui.available_width())
                    .truncate()
                    .show_ui(ui, |ui| {
                        for (i, name) in screens.iter().enumerate() {
                            ui.selectable_value(&mut s.monitor, i, name);
                        }
                    })
                    .response
                    .labelled_by(label);
            }
        });
        card(ui, l.t("Anteprima", "Preview"), |ui| {
            ui.checkbox(&mut s.show_preview, l.t("Mostra l'anteprima", "Show the preview"));
            hint(ui, l.t(
                "Vedi qui ciò che mandi, anche prima della diretta. Spegnila se il computer fatica.",
                "See here what you send, even before going live. Turn it off if the computer struggles.",
            ));
        });
        card(ui, l.t("Qualità", "Quality"), |ui| {
            let was = Profile::parse(&s.profile).unwrap_or_default();
            let mut profile = was;
            segmented(
                ui,
                &mut profile,
                &[
                    (Profile::General, l.t("Generico", "General")),
                    (Profile::Text, l.t("Testo/codice", "Text/code")),
                    (Profile::Gaming, "Gaming"),
                ],
            );
            // Choosing one sets FPS, layer e buffer, which stay editable below.
            if profile != was || Profile::parse(&s.profile).is_none() {
                s.profile = profile.name().into();
                s.fps = profile.fps();
                s.layers = profile.layers(DEFAULT_LAYERS);
                s.buffer_ms = profile.buffer_ms();
            }
            hint(
                ui,
                match profile {
                    Profile::General => l.t("60 fps con la qualità di sempre.", "60 fps at the usual quality."),
                    Profile::Text => l.t(
                        "Più nitido, 30 fps, niente layer sotto i 720p. Chi guarda parte con Nitido acceso.",
                        "Sharper, 30 fps, no layers below 720p. Viewers start with Sharpen on.",
                    ),
                    Profile::Gaming => l.t(
                        "60 fps, buffer più corto e encoder più leggero per lasciare la GPU al gioco.",
                        "60 fps, shorter buffer and lighter encoder to leave the GPU to the game.",
                    ),
                },
            );
            let label = caption(ui, l.t("Bitrate massimo", "Maximum bitrate"));
            let auto_or_mbps = |v: f64, _| if v < 0.5 { "auto".to_string() } else { format!("{v:.0} Mbps") };
            ui.spacing_mut().slider_width = ui.available_width() - 90.0;
            ui.add(egui::Slider::new(&mut s.max_mbps, 0..=MAX_MBPS).custom_formatter(auto_or_mbps))
                .on_hover_text(l.t(
                    "Più alto = immagine più nitida, ma serve più upload (questo valore + circa 6 Mbps).",
                    "Higher = sharper picture, but it needs more upload (this value + about 6 Mbps).",
                ))
                .labelled_by(label);
            let label = caption(ui, l.t("Buffer anti-scatti", "Anti-stutter buffer"));
            let off = l.t("spento", "off");
            let off_or_ms = move |v: f64, _| if v < 0.5 { off.to_string() } else { format!("{v:.0} ms") };
            ui.add(egui::Slider::new(&mut s.buffer_ms, 0..=MAX_BUFFER_MS).step_by(50.0).custom_formatter(off_or_ms))
                .on_hover_text(l.t(
                    "Più alto = video più fluido, ma chi guarda lo vede più in ritardo. Spento = minimo ritardo.",
                    "Higher = smoother video, but viewers see it later. Off = lowest delay.",
                ))
                .labelled_by(label);
        });
        let advanced = egui::CollapsingHeader::new(RichText::new(l.t("Impostazioni avanzate", "Advanced settings")).color(DIM));
        advanced.id_salt("advanced").show(ui, |ui| {
            card(ui, "", |ui| {
                egui::Grid::new("numbers").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                    number(ui, "FPS", &mut s.fps, 1..=240);
                    choice(ui, "Codec", &mut s.codec, &CODECS);
                    choice(ui, "Encoder", &mut s.encoder, &ENCODERS);
                    if cfg!(windows) {
                        choice(ui, "Preset NVENC", &mut s.preset, &["auto", "p1", "p2", "p3", "p4", "p5", "p6", "p7"]);
                    }
                    number(ui, l.t("Keyframe ogni (s)", "Keyframe every (s)"), &mut s.gop_sec, 1..=10);
                });
                text(ui, "Layer (kbps)", &mut s.layers, "source,1080:10000", false);
                #[cfg(windows)]
                let bundled = cfg!(feature = "bundle-ffmpeg");
                #[cfg(target_os = "macos")]
                let bundled = crate::mac::ffmpeg_bundled();
                let ffmpeg = if bundled { l.t("ffmpeg (incluso)", "ffmpeg (included)") } else { "ffmpeg" };
                text(ui, ffmpeg, &mut s.ffmpeg, "ffmpeg", false);
            });
        });
    }

    fn audio(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.s;
        let devices = &mut self.devices;
        let l = s.language;
        card(ui, l.t("Audio di sistema", "System audio"), |ui| {
            ui.checkbox(&mut s.audio, l.t("Trasmetti l'audio di sistema", "Stream the system audio"));
            if s.audio {
                audio_picker(ui, s, devices);
                // Only the default output can be captured without one program (Windows).
                if cfg!(windows) && s.audio_device.is_empty() {
                    let exclude = l.t("Escludi Discord dall'audio", "Leave Discord out of the audio");
                    ui.checkbox(&mut s.exclude_discord, exclude).on_hover_text(l.t(
                        "Discord resta udibile per te ma non finisce nello stream. Funziona anche se lo apri o lo chiudi mentre trasmetti.",
                        "You still hear Discord, but it stays out of the stream. It works even if you open or close it while live.",
                    ));
                    if s.exclude_discord {
                        hint(ui, l.t(
                            "Serve Windows 10 (versione 2004) o successivo. Esclude anche i programmi avviati da Discord.",
                            "Needs Windows 10 (version 2004) or later. Programs started by Discord are left out too.",
                        ));
                    }
                }
                volume_slider(ui, l.t("Volume audio di sistema", "System audio volume"), &mut s.audio_volume);
            }
            if s.audio && s.share_device {
                ui.checkbox(&mut s.hear, l.t("Ascolta l'ingresso su questo PC", "Play the input on this PC"));
                if s.hear && !devices.iter().any(|d| d.input && d.id == s.audio_device) {
                    hint(ui, l.t(
                        "Per sentire il gioco scegli come sorgente l'ingresso della scheda.",
                        "To hear the game, choose the capture card's input as the source.",
                    ));
                }
            }
        });
        card(ui, l.t("Microfono", "Microphone"), |ui| {
            ui.checkbox(&mut s.mic, l.t("Trasmetti il microfono", "Stream the microphone"));
            if s.mic {
                mic_picker(ui, s, devices);
                volume_slider(ui, l.t("Volume microfono", "Microphone volume"), &mut s.mic_volume);
            }
        });
        let advanced = egui::CollapsingHeader::new(RichText::new(l.t("Impostazioni avanzate", "Advanced settings")).color(DIM));
        advanced.id_salt("audio_advanced").show(ui, |ui| {
            card(ui, "", |ui| {
                egui::Grid::new("audio_numbers").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                    number(ui, "Audio kbps", &mut s.audio_kbps, 16..=510);
                });
            });
        });
    }

    /// Which relay to stream to, and the settings as a file to carry elsewhere.
    fn server(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.s;
        let l = s.language;
        card(ui, "Server", |ui| {
            text(ui, "URL", &mut s.server, l.t("https://nome:4433", "https://name:4433"), false);
            text(ui, "Token", &mut s.token, l.t("lo stesso del server", "the same as the server's"), true);
            let page = l.t("Pagina per chi guarda", "Page for viewers");
            text(ui, page, &mut s.page, l.t("vuoto = stesso indirizzo del server", "empty = same address as the server"), false);
        });
        let mut export = None;
        card(ui, l.t("Configurazione", "Configuration"), |ui| {
            let half = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
            ui.horizontal(|ui| {
                for (name, save) in [(l.t("Esporta…", "Export…"), true), (l.t("Importa…", "Import…"), false)] {
                    if ui.add_sized([half, 34.0], egui::Button::new(name).corner_radius(10)).clicked() {
                        export = Some(save);
                    }
                }
            });
            hint(ui, l.t(
                "Il file .config contiene passcode e token in chiaro.",
                "The .config file holds passcode and token in clear text.",
            ));
        });
        if let Some(export) = export {
            self.transfer(export);
        }
    }

    /// Exports the settings to a file chosen by the user, or imports them from one.
    fn transfer(&mut self, export: bool) {
        let l = self.s.language;
        let Some(path) = pick_config(export, l) else { return };
        let done = if export {
            let what = l.t("configurazione esportata in", "configuration exported to");
            write(&self.s, &path).map(|()| format!("{what} {}", path.display()))
        } else {
            std::fs::read(&path).map_err(Into::into).and_then(|b| imported(&b, &self.s.ffmpeg, l)).map(|s| {
                self.s = s;
                let server = Some(trimmed(&self.s.server)).filter(|u| !u.is_empty());
                let server = server.unwrap_or(l.t("non impostato", "not set"));
                format!("{} {server}", l.t("configurazione importata, server", "configuration imported, server"))
            })
        };
        match done {
            Ok(message) => push(&self.log, message),
            Err(e) => {
                push(&self.log, format!("{}: {e:#}", path.display()));
                self.alert = true;
            }
        }
    }

    /// The screens, as listed in the window.
    fn screen_names(&self) -> Vec<String> {
        #[cfg(windows)]
        return self.screens.clone();
        #[cfg(target_os = "macos")]
        return (0..self.screens).map(|i| screen_name(i, self.s.language)).collect();
    }

    /// Name of what is being shared, for display.
    fn source(&self) -> String {
        if self.s.share_device {
            self.s.video_name.clone()
        } else if self.s.share_window {
            self.s.window_title.clone()
        } else {
            let chosen = self.screen_names().into_iter().nth(self.s.monitor);
            chosen.unwrap_or_else(|| self.s.language.t("Schermo", "Screen").into())
        }
    }

    /// The big preview on the left: what is shared, live or about to be.
    fn stage(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_size();
        let (rect, _) = ui.allocate_exact_size(avail, egui::Sense::hover());
        let live = self.child.is_some();
        let radius = if self.fullscreen { 0 } else { 14 };
        let mut toggle = false;
        let corner = |x: f32| Rect::from_min_size(pos2(x, rect.max.y - 48.0), vec2(150.0, 34.0));
        match &self.preview {
            Some(t) if self.s.show_preview => {
                ui.painter().rect_filled(rect, radius, Color32::BLACK);
                // As large as fits, in the shared source's own shape.
                let source = t.size_vec2();
                let size = source * (avail.x / source.x).min(avail.y / source.y).max(0.0);
                let fitted = Rect::from_center_size(rect.center(), size);
                ui.put(fitted, egui::Image::new((t.id(), size)).corner_radius(radius));
                // Before the buttons, which have to stay on top.
                let picture = ui.interact(rect, ui.scope_id().with("preview"), egui::Sense::click());
                // In full screen the button gets out of the way while the mouse is still.
                let button = (!self.fullscreen || ui.input(|i| i.pointer.time_since_last_movement()) < 2.0).then(|| {
                    let l = self.s.language;
                    let name = if self.fullscreen {
                        l.t("Esci (Esc)", "Exit (Esc)")
                    } else {
                        l.t("Schermo intero (F)", "Full screen (F)")
                    };
                    ui.put(corner(rect.max.x - 164.0), egui::Button::new(name).fill(BG).corner_radius(10))
                });
                // F typed in a field is just a letter.
                let typing = ui.ctx().egui_wants_keyboard_input();
                let (f, esc) = ui.input(|i| (i.key_pressed(egui::Key::F), i.key_pressed(egui::Key::Escape)));
                toggle = (f && !typing)
                    || (self.fullscreen && esc)
                    || picture.double_clicked()
                    || button.is_some_and(|b| b.clicked());
                if !self.fullscreen {
                    let hide = self.s.language.t("Nascondi anteprima", "Hide preview");
                    let hide = egui::Button::new(hide).fill(BG).corner_radius(10);
                    if ui.put(corner(rect.min.x + 14.0), hide).clicked() {
                        self.s.show_preview = false;
                    }
                }
            }
            _ => self.no_picture(ui, rect),
        }
        if !self.fullscreen {
            ui.painter().rect_stroke(rect, radius, Stroke::new(1.0, LINE), StrokeKind::Inside);
        }
        if live {
            let log = self.log.lock().unwrap();
            let on_air = connected(log.iter());
            let sending = if on_air { uploading(&log) } else { Vec::new() };
            drop(log);
            let l = self.s.language;
            let (color, label) = if on_air {
                (LIVE, l.t("IN DIRETTA", "LIVE"))
            } else {
                (TEXT, l.t("CONNESSIONE…", "CONNECTING…"))
            };
            // The state, then one badge for each quality being sent.
            let qualities = sending.into_iter().map(|q| (BG, TEXT, q));
            let p = ui.painter();
            let mut at = rect.min + vec2(14.0, 14.0);
            for (fill, ink, label) in std::iter::once((color, BG, label.to_string())).chain(qualities) {
                let galley = p.layout_no_wrap(label, semibold(13.0), ink);
                let badge = Rect::from_min_size(at, galley.size() + vec2(24.0, 10.0));
                p.rect_filled(badge, 6, fill);
                p.galley(badge.min + vec2(12.0, 5.0), galley, ink);
                at.x = badge.max.x + 6.0;
            }
        }
        if toggle {
            self.set_fullscreen(ui.ctx(), !self.fullscreen);
        }
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.fullscreen = on;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }

    /// The link to watch the room, and quick ways to send it around.
    fn share(&mut self, ui: &mut egui::Ui) {
        let link = self.s.link();
        let l = self.s.language;
        // The words that go with the link; the passcode only if asked.
        let mut note = l.t("Guardami in diretta su Lynx", "Watch me live on Lynx").to_string();
        if self.share_password && !self.s.password.is_empty() {
            note += &format!(" (passcode: {})", self.s.password);
        }
        card(ui, l.t("Condividi", "Share"), |ui| {
            let missing = l.t("Completa stanza e server per avere il link", "Fill in room and server to get the link");
            let shown = link.as_deref().unwrap_or(missing);
            egui::Frame::new().fill(FIELD).corner_radius(8).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let color = if link.is_some() { TEXT } else { DIM };
                ui.add(egui::Label::new(RichText::new(shown).color(color)).truncate());
            });
            let fresh = self.copied.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
            if fresh {
                ui.ctx().request_repaint_after(Duration::from_millis(500));
            }
            let Some(link) = link else { return };
            let full = vec2(ui.available_width(), 38.0);
            let copy = if fresh { l.t("Copiato", "Copied") } else { l.t("Copia link", "Copy link") };
            let copy = egui::Button::new(RichText::new(copy).font(semibold(14.0)));
            if ui.add_sized(full, copy.corner_radius(10)).clicked() {
                ui.ctx().copy_text(link.clone());
                self.copied = Some(Instant::now());
            }
            let third = (ui.available_width() - 2.0 * ui.spacing().item_spacing.x) / 3.0;
            let (wa, tg) = (url_encode(&format!("{note}: {link}")), url_encode(&note));
            ui.horizontal(|ui| {
                let open = |ui: &mut egui::Ui, name: &str, url: String| {
                    if ui.add_sized([third, 34.0], egui::Button::new(name).corner_radius(10)).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                    }
                };
                open(ui, "WhatsApp", format!("https://wa.me/?text={wa}"));
                open(ui, "Telegram", format!("https://t.me/share/url?url={}&text={tg}", url_encode(&link)));
                open(ui, l.t("Apri", "Open"), link.clone());
            });
            if !self.s.password.is_empty() {
                ui.checkbox(&mut self.share_password, l.t("Includi il passcode nel messaggio", "Put the passcode in the message"));
            }
        });
    }

    /// What the right-hand panel shows while streaming.
    fn live(&mut self, ui: &mut egui::Ui) {
        let l = self.s.language;
        card(ui, l.t("Stanza", "Room"), |ui| {
            ui.label(RichText::new(self.s.room.trim()).font(semibold(20.0)));
            let access = if self.s.password.is_empty() {
                l.t("Stanza aperta", "Open room")
            } else {
                l.t("Protetta da passcode", "Passcode protected")
            };
            hint(ui, &format!("{access} · {}", self.source()));
        });
        self.share(ui);
        self.volumes(ui);
        let on_air = self.started.map_or(String::new(), |t| clock(t.elapsed()));
        let s = &self.s;
        let bitrate = if s.max_mbps == 0 { "auto".to_string() } else { format!("{} Mbps", s.max_mbps.min(MAX_MBPS)) };
        let off = || l.t("spento", "off").to_string();
        let buffer = if s.buffer_ms == 0 { off() } else { format!("{} ms", s.buffer_ms.min(MAX_BUFFER_MS)) };
        let audio = if !s.audio {
            off()
        } else if s.audio_device.is_empty() {
            if cfg!(windows) {
                l.t("predefinita di Windows", "Windows default")
            } else {
                l.t("predefinita del Mac", "Mac default")
            }
            .to_string()
        } else {
            s.audio_name.clone()
        };
        let mic = if !s.mic {
            off()
        } else if s.mic_device.is_empty() {
            match l {
                Lingua::It => default_mic(l).to_lowercase(),
                Lingua::En => default_mic(l).to_string(),
            }
        } else {
            s.mic_name.clone()
        };
        let yes_no = |yes: bool| if yes { l.t("sì", "yes") } else { "no" }.to_string();
        let rows = [
            (l.t("In onda da", "On air for"), on_air),
            ("Video", format!("{} fps · {}", s.fps, s.codec.to_uppercase())),
            (l.t("Bitrate massimo", "Maximum bitrate"), bitrate),
            (l.t("Buffer anti-scatti", "Anti-stutter buffer"), buffer),
            (l.t("Audio di sistema", "System audio"), audio),
            (l.t("Microfono", "Microphone"), mic),
            (l.t("In lista pubblica", "Publicly listed"), yes_no(s.listed)),
            (l.t("Disegni degli spettatori", "Viewers' drawings"), yes_no(s.annotations)),
        ];
        card(ui, "Stream", |ui| {
            egui::Grid::new("stats").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                for (name, value) in rows {
                    ui.label(RichText::new(name).color(DIM));
                    ui.add(egui::Label::new(value).truncate());
                    ui.end_row();
                }
            });
        });
    }

    /// Volume of each track on air, applied at once.
    fn volumes(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.s;
        if !s.audio && !s.mic {
            return;
        }
        let mut changed = Vec::new();
        let l = s.language;
        card(ui, l.t("Volumi", "Volumes"), |ui| {
            let tracks = [
                (AUDIO_SYSTEM, s.audio, l.t("Audio di sistema", "System audio"), &mut s.audio_volume),
                (AUDIO_MIC, s.mic, l.t("Microfono", "Microphone"), &mut s.mic_volume),
            ];
            for (track, on, name, volume) in tracks {
                if on && volume_slider(ui, name, volume) {
                    changed.push(volume_line(track, *volume));
                }
            }
        });
        if let Some(stdin) = self.child.as_mut().and_then(|c| c.stdin.as_mut()) {
            // A streamer that stopped meanwhile has nothing left to change.
            for line in changed {
                let _ = writeln!(stdin, "{line}");
            }
        }
    }

    /// The preview area when there is no picture: why, and what to do about it.
    fn no_picture(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let live = self.child.is_some();
        let l = self.s.language;
        // The preview that stopped by itself says why in its last message.
        let failure = self.idle.as_ref().filter(|i| !live && i.child.is_none() && self.s.show_preview);
        let failure = failure.map(|i| explain(&i.log.lock().unwrap(), l));
        let starting = !live && self.idle.as_ref().is_some_and(|i| i.child.is_some());
        let title = if failure.is_some() {
            l.t("Anteprima non disponibile", "Preview not available")
        } else if live && self.previewing && self.s.show_preview {
            l.t("In attesa dell'immagine…", "Waiting for the picture…")
        } else if live {
            l.t("Stai trasmettendo", "You are live")
        } else if starting {
            l.t("Preparo l'anteprima…", "Preparing the preview…")
        } else {
            l.t("Pronto per andare in diretta", "Ready to go live")
        };
        let center = rect.center();
        let detail = self.source();
        let p = ui.painter();
        p.rect_filled(rect, 14, SURFACE);
        p.text(center - vec2(0.0, 12.0), Align2::CENTER_CENTER, title, semibold(22.0), TEXT);
        p.text(center + vec2(0.0, 16.0), Align2::CENTER_CENTER, detail, FontId::proportional(14.0), DIM);
        let button = Rect::from_center_size(center + vec2(0.0, 58.0), vec2(170.0, 34.0));
        if let Some(why) = failure {
            let space = Rect::from_center_size(center + vec2(0.0, 118.0), vec2(rect.width() * 0.8, 70.0));
            ui.put(space, egui::Label::new(RichText::new(why).small().color(DIM)).wrap());
            if ui.put(button, egui::Button::new(l.t("Riprova", "Try again")).corner_radius(10)).clicked() {
                self.idle = None; // started again at the next frame
            }
        } else if live && !self.previewing {
            let note = l.t(
                "Anteprima spenta in questa diretta: tornerà alla prossima.",
                "Preview off for this stream: it will be back on the next one.",
            );
            let at = center + vec2(0.0, 44.0);
            ui.painter().text(at, Align2::CENTER_CENTER, note, FontId::proportional(12.0), DIM);
        } else if !self.s.show_preview
            && ui.put(button, egui::Button::new(l.t("Mostra anteprima", "Show preview")).corner_radius(10)).clicked()
        {
            self.s.show_preview = true;
        }
    }

    /// The streamer's messages, above the buttons, while asked for with their icon.
    fn messages(&mut self, ui: &mut egui::Ui) {
        let log = self.log.lock().unwrap();
        if !self.show_log || log.is_empty() {
            return;
        }
        egui::Frame::new().fill(SURFACE).corner_radius(10).inner_margin(10).show(ui, |ui| {
            let scroll = egui::ScrollArea::vertical().max_height(160.0).auto_shrink([false, true]);
            scroll.stick_to_bottom(true).show(ui, |ui| {
                for line in log.iter() {
                    ui.label(RichText::new(line).monospace().color(DIM));
                }
            });
        });
    }

    /// The button that shows and hides the messages; its icon turns red after a failure.
    fn messages_button(&mut self, ui: &mut egui::Ui) {
        let l = self.s.language;
        let name = if self.show_log {
            l.t("Nascondi messaggi", "Hide messages")
        } else {
            l.t("Mostra messaggi", "Show messages")
        };
        let button = ui.add_sized([56.0, 56.0], egui::Button::new("").selected(self.show_log).corner_radius(12));
        let color = if self.alert { ERROR } else if self.show_log { TEXT } else { DIM };
        message_icon(ui.painter(), button.rect.center(), color);
        button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
        if button.on_hover_text(name).clicked() {
            self.show_log = !self.show_log;
            self.alert = false;
        }
    }

    /// The streamer's messages, what prevents starting, and last the buttons: messages, then go
    /// live or stop.
    fn footer(&mut self, ui: &mut egui::Ui) {
        self.messages(ui);
        let l = self.s.language;
        let problem = if self.child.is_none() { self.s.problem() } else { None };
        if let Some((section, what)) = problem {
            let text = RichText::new(what).small().color(DIM);
            let link = ui.add(egui::Label::new(text).sense(egui::Sense::click()));
            if link.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.section = section;
            }
        }
        ui.horizontal(|ui| {
            self.messages_button(ui);
            let size = vec2(ui.available_width(), 56.0);
            if let Some(c) = &mut self.child {
                let stop = RichText::new(l.t("Termina la diretta", "End the stream")).font(semibold(14.0)).color(ERROR);
                let stop = egui::Button::new(stop);
                if ui.add_sized(size, stop.corner_radius(12)).clicked() {
                    drop(c.stdin.take());
                }
            } else {
                let start = RichText::new(l.t("Vai in diretta", "Go live")).font(semibold(14.0)).color(BG);
                let start = egui::Button::new(start).fill(LIVE);
                let enabled = ui.add_enabled_ui(problem.is_none(), |ui| ui.add_sized(size, start.corner_radius(12)));
                if enabled.inner.clicked()
                    && let Err(e) = self.start(ui.ctx())
                {
                    push(&self.log, format!("{e:#}"));
                    self.alert = true;
                }
            }
        });
    }
}

/// A line drawing 22 points wide: a rounded speech bubble with two lines of text.
fn message_icon(p: &egui::Painter, center: egui::Pos2, color: Color32) {
    // Drawn on a 24 unit grid, like the icons of the viewer page.
    let at = |x: f32, y: f32| center + (vec2(x, y) - vec2(12.0, 12.0)) * (22.0 / 24.0);
    let line = Stroke::new(1.6, color);
    // The tail's tip, then the top left, top right and bottom right corners, clockwise.
    let mut outline = vec![at(3.0, 21.0)];
    for (x, y, from) in [(6.0, 6.0, 180.0_f32), (18.0, 6.0, 270.0), (18.0, 14.0, 0.0)] {
        outline.extend((0..=6).map(|i| {
            let (sin, cos) = (from + 15.0 * i as f32).to_radians().sin_cos();
            at(x + 3.0 * cos, y + 3.0 * sin)
        }));
    }
    outline.push(at(7.0, 17.0));
    p.add(egui::Shape::closed_line(outline, line));
    for (y, end) in [(8.0, 16.0), (12.0, 13.0)] {
        let ends = [at(8.0, y), at(end, y)];
        p.line_segment(ends, line);
        // Round ends.
        for end in ends {
            p.circle_filled(end, line.width / 2.0, color);
        }
    }
}

#[cfg(windows)]
fn window_picker(ui: &mut egui::Ui, s: &mut Settings) {
    let l = s.language;
    let label = caption(ui, l.t("Finestra", "Window"));
    let chosen = if s.hwnd == 0 { l.t("scegli…", "choose…").to_string() } else { s.window_title.clone() };
    egui::ComboBox::from_id_salt("window")
        .selected_text(chosen)
        .width(ui.available_width())
        .truncate()
        .show_ui(ui, |ui| {
            // Listed while the menu is open, so windows opened after Lynx show up too.
            for w in crate::app::windows() {
                if ui.selectable_label(s.hwnd == w.handle, &w.title).clicked() {
                    s.hwnd = w.handle;
                    s.window_title = w.title;
                }
            }
        })
        .response
        .on_hover_text(l.t(
            "Le finestre ridotte a icona non compaiono. Se la riduci durante lo stream, l'immagine si ferma.",
            "Minimized windows are not listed. If you minimize it while live, the picture freezes.",
        ))
        .labelled_by(label);
}

/// Video devices, searched in the background because it means running ffmpeg.
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[derive(Clone, Default)]
struct Videos(Arc<Mutex<VideoList>>);

#[cfg_attr(target_os = "macos", allow(dead_code))]
#[derive(Default)]
struct VideoList {
    searching: bool,
    /// (id, name); `None` until the first search ends.
    found: Option<Result<Vec<(String, String)>, String>>,
}

#[cfg(windows)]
impl Videos {
    fn search(&self, ffmpeg: &str, ctx: &egui::Context) {
        if std::mem::replace(&mut self.0.lock().unwrap().searching, true) {
            return;
        }
        let (list, ffmpeg, ctx) = (self.0.clone(), ffmpeg.to_string(), ctx.clone());
        std::thread::spawn(move || {
            let found = crate::app::video_devices(&ffmpeg).map_err(|e| format!("{e:#}"));
            *list.lock().unwrap() = VideoList { searching: false, found: Some(found) };
            ctx.request_repaint();
        });
    }
}

#[cfg(windows)]
fn video_picker(ui: &mut egui::Ui, s: &mut Settings, videos: &Videos) {
    let l = s.language;
    let label = caption(ui, l.t("Dispositivo", "Device"));
    let chosen = if s.video_device.is_empty() { l.t("scegli…", "choose…").to_string() } else { s.video_name.clone() };
    let menu = egui::ComboBox::from_id_salt("video")
        .selected_text(chosen)
        .width(ui.available_width())
        .truncate()
        .show_ui(ui, |ui| match &videos.0.lock().unwrap().found {
            None => {
                ui.label(l.t("ricerca in corso…", "searching…"));
            }
            Some(Err(e)) => {
                ui.label(e);
            }
            Some(Ok(found)) if found.is_empty() => {
                ui.label(l.t("nessun dispositivo video", "no video device"));
            }
            Some(Ok(found)) => {
                for (id, name) in found {
                    if ui.selectable_label(&s.video_device == id, name).clicked() {
                        s.video_device.clone_from(id);
                        s.video_name.clone_from(name);
                    }
                }
            }
        })
        .response
        .on_hover_text(l.t(
            "Webcam, scheda di acquisizione o videocamera virtuale. Per il suo audio scegli la sorgente audio.",
            "Webcam, capture card or virtual camera. For its sound, choose the audio source.",
        ))
        .labelled_by(label);
    // After the menu, which holds the list's lock while it draws.
    if menu.clicked() {
        videos.search(&s.ffmpeg, ui.ctx());
    }
}

/// Name of a screen of a Mac, the main one first.
#[cfg(target_os = "macos")]
fn screen_name(i: usize, l: Lingua) -> String {
    match i {
        0 => l.t("Schermo principale", "Main screen").into(),
        _ => format!("{} {}", l.t("Schermo", "Screen"), i + 1),
    }
}

fn device_label(d: &AudioDevice, l: Lingua) -> String {
    format!("{} · {}", if d.input { l.t("Ingresso", "Input") } else { l.t("Uscita", "Output") }, d.name)
}

/// Source of the system sound: any device, since a capture card's sound comes in as a recording one.
fn audio_picker(ui: &mut egui::Ui, s: &mut Settings, devices: &mut Vec<AudioDevice>) {
    let l = s.language;
    let hover = l.t(
        "Uscita: tutto ciò che si sente da quel dispositivo. Ingresso: per esempio una scheda di acquisizione.",
        "Output: everything heard from that device. Input: a capture card, for example.",
    );
    let chosen = (&mut s.audio_device, &mut s.audio_name);
    device_menu(ui, "audio", chosen, l, false, devices).on_hover_text(hover);
}

fn mic_picker(ui: &mut egui::Ui, s: &mut Settings, devices: &mut Vec<AudioDevice>) {
    let l = s.language;
    let hover = l.t(
        "Si aggiunge all'audio di sistema, con un volume suo. Usa le cuffie per evitare l'eco.",
        "Added to the system audio, with its own volume. Use headphones to avoid echo.",
    );
    let chosen = (&mut s.mic_device, &mut s.mic_name);
    device_menu(ui, "mic", chosen, l, true, devices).on_hover_text(hover);
}

/// Drop-down of audio devices writing the chosen (id, name), both empty = the default one.
fn device_menu(
    ui: &mut egui::Ui,
    salt: &str,
    (id, name): (&mut String, &mut String),
    l: Lingua,
    recording_only: bool,
    devices: &mut Vec<AudioDevice>,
) -> egui::Response {
    // A menu of recording devices only is the microphone's.
    let default = if recording_only { default_mic(l) } else { default_audio(l) };
    let listed = |d: &&AudioDevice| d.input || !recording_only;
    let chosen = if id.is_empty() {
        default.to_string()
    } else {
        let found = devices.iter().filter(listed).find(|d| d.id == *id);
        let missing = || format!("{name} ({})", l.t("non collegata", "not connected"));
        found.map_or_else(missing, |d| device_label(d, l))
    };
    let label = caption(ui, l.t("Sorgente", "Source"));
    let menu = egui::ComboBox::from_id_salt(salt)
        .selected_text(chosen)
        .width(ui.available_width())
        .truncate()
        .show_ui(ui, |ui| {
            if ui.selectable_label(id.is_empty(), default).clicked() {
                id.clear();
                name.clear();
            }
            for d in devices.iter().filter(listed) {
                if ui.selectable_label(*id == d.id, device_label(d, l)).clicked() {
                    id.clone_from(&d.id);
                    name.clone_from(&d.name);
                }
            }
        })
        .response
        .labelled_by(label);
    if menu.clicked() {
        *devices = crate::app::audio_devices();
    }
    menu
}

/// Volume of one track, in percent; true when moved.
fn volume_slider(ui: &mut egui::Ui, name: &str, value: &mut u32) -> bool {
    let label = caption(ui, name);
    ui.spacing_mut().slider_width = ui.available_width() - 90.0;
    let slider = egui::Slider::new(value, 0..=MAX_VOLUME).suffix("%");
    ui.add(slider).labelled_by(label).changed()
}

/// A titled block of related settings.
fn card(ui: &mut egui::Ui, title: &str, content: impl FnOnce(&mut egui::Ui)) {
    if !title.is_empty() {
        ui.label(RichText::new(title).font(semibold(13.0)).color(DIM));
    }
    let frame = egui::Frame::new().fill(SURFACE).stroke(Stroke::new(1.0, LINE)).corner_radius(12).inner_margin(14);
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        content(ui);
    });
    ui.add_space(8.0);
}

/// Small label above a field; returns its id for accessibility.
fn caption(ui: &mut egui::Ui, label: &str) -> egui::Id {
    ui.label(RichText::new(label).small().color(DIM)).id
}

fn hint(ui: &mut egui::Ui, what: &str) {
    ui.label(RichText::new(what).small().color(DIM));
}

/// One choice out of a few, side by side.
fn segmented<T: Copy + PartialEq>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str)]) {
    egui::Frame::new().fill(FIELD).corner_radius(10).inner_margin(3).show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        // The row and the buttons must be equally tall, or the buttons sit off centre.
        ui.spacing_mut().interact_size.y = 30.0;
        // The system font plus the global padding is taller than 30: each button would grow the row.
        ui.spacing_mut().button_padding.y = 0.0;
        let gaps = 3.0 * (options.len() - 1) as f32;
        let width = (ui.available_width() - gaps) / options.len() as f32;
        ui.horizontal(|ui| {
            for &(option, name) in options {
                let button = egui::Button::selectable(*value == option, name).corner_radius(8);
                if ui.add_sized([width, 30.0], button).clicked() {
                    *value = option;
                }
            }
        });
    });
}

fn text(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str, secret: bool) {
    let label = caption(ui, label);
    let field = egui::TextEdit::singleline(value).hint_text(hint).password(secret);
    ui.add(field.margin(Margin::symmetric(12, 8)).desired_width(f32::INFINITY)).labelled_by(label);
}

fn number(ui: &mut egui::Ui, label: &str, value: &mut u32, range: std::ops::RangeInclusive<u32>) {
    let label = ui.label(label).id;
    ui.add(egui::DragValue::new(value).range(range)).labelled_by(label);
    ui.end_row();
}

fn choice(ui: &mut egui::Ui, label: &str, value: &mut String, options: &[&str]) {
    let id = ui.label(label).id;
    egui::ComboBox::from_id_salt(label)
        .selected_text(value.as_str())
        .show_ui(ui, |ui| {
            for o in options {
                ui.selectable_value(value, o.to_string(), *o);
            }
        })
        .response
        .labelled_by(id);
    ui.end_row();
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        if let Some(c) = &mut self.child {
            if let Ok(Some(status)) = c.try_wait() {
                push(&self.log, format!("{} ({status})", self.s.language.t("streamer fermato", "streamer stopped")));
                self.alert |= !status.success(); // a failure explains itself there
                self.child = None;
                self.started = None;
                self.preview = None;
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(500));
            }
        }
        self.follow_source(ui.ctx());
        let new = self.frame.lock().unwrap().take();
        let showing = self.child.is_some() || self.idle.as_ref().is_some_and(|i| i.child.is_some());
        if let (true, Some(image)) = (showing, new) {
            match &mut self.preview {
                Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                None => self.preview = Some(ui.ctx().load_texture("preview", image, egui::TextureOptions::LINEAR)),
            }
        }
        // No picture left to show: back to the window, where the controls are.
        if self.fullscreen && (self.preview.is_none() || !self.s.show_preview) {
            self.set_fullscreen(ui.ctx(), false);
        }
        if self.fullscreen {
            let black = egui::Frame::new().fill(Color32::BLACK);
            egui::CentralPanel::default().frame(black).show(ui, |ui| self.stage(ui));
            return;
        }
        let bar = |top, bottom| egui::Frame::new().fill(BG).inner_margin(Margin { left: 20, right: 20, top, bottom });
        egui::Panel::top("header").frame(bar(16, 8)).show_separator_line(false).show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(logo) = &self.logo {
                    ui.add(egui::Image::new((logo.id(), vec2(40.0, 40.0))));
                }
                ui.label(RichText::new("Lynx Studio").font(semibold(24.0)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // The language, in its own names so that it can be found from either one.
                    let languages = [(Lingua::It, "Italiano"), (Lingua::En, "English")];
                    ui.allocate_ui_with_layout(vec2(180.0, 36.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        let was = self.s.language;
                        segmented(ui, &mut self.s.language, &languages);
                        // Saved at once: a window that is killed keeps the choice.
                        if self.s.language != was
                            && let Err(e) = save(&self.s)
                        {
                            let what = self.s.language.t("impostazioni non salvate", "settings not saved");
                            push(&self.log, format!("{what}: {e:#}"));
                        }
                    });
                    ui.add_space(12.0);
                    let l = self.s.language;
                    let (color, state) = match &self.child {
                        None => (DIM, l.t("Non in onda", "Off air")),
                        Some(_) if connected(self.log.lock().unwrap().iter()) => (LIVE, l.t("In diretta", "Live")),
                        Some(_) => (TEXT, l.t("Connessione…", "Connecting…")),
                    };
                    ui.label(RichText::new(state).color(color));
                    let (dot, _) = ui.allocate_exact_size(vec2(8.0, 8.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot.center(), 4.0, color);
                });
            });
        });
        let side = egui::Frame::new().fill(BG).inner_margin(Margin { left: 12, right: 20, top: 4, bottom: 0 });
        egui::Panel::right("side").frame(side).resizable(false).exact_size(SIDE_WIDTH).show_separator_line(false).show(ui, |ui| {
            egui::Panel::bottom("footer").frame(bar(12, 14)).resizable(false).show(ui, |ui| self.footer(ui));
            egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show(ui, |ui| {
                let live = self.child.is_some();
                if !live {
                    segmented(ui, &mut self.section, &sections(self.s.language));
                    ui.add_space(4.0);
                }
                let all = sections(self.s.language);
                let area = if live { None } else { Some(all.iter().position(|s| s.0 == self.section)) };
                egui::ScrollArea::vertical().id_salt(("side", area)).auto_shrink(false).show(ui, |ui| {
                    // Room for the scroll bar, so it never covers the cards.
                    ui.set_max_width(ui.available_width() - 8.0);
                    if live {
                        self.live(ui);
                    } else {
                        self.form(ui);
                    }
                });
            });
        });
        let stage = egui::Frame::new().fill(BG).inner_margin(Margin { left: 20, right: 12, top: 4, bottom: 14 });
        egui::CentralPanel::default().frame(stage).show(ui, |ui| self.stage(ui));
    }

    fn on_exit(&mut self) {
        self.stop_idle();
        let _ = save(&self.s);
    }
}

// Both: quitting a Mac app may end the process without dropping it.
impl Drop for App {
    fn drop(&mut self) {
        let _ = save(&self.s);
    }
}

fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

/// The system's interface font in its two weights: (name, file, weight of a variable font).
fn system_fonts() -> [(&'static str, PathBuf, Option<f32>, FontFamily); 2] {
    let semibold = FontFamily::Name("semibold".into());
    #[cfg(windows)]
    {
        let dir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
        [
            ("regular", dir.join("segoeui.ttf"), None, FontFamily::Proportional),
            ("semibold", dir.join("seguisb.ttf"), None, semibold),
        ]
    }
    #[cfg(target_os = "macos")]
    {
        let file = PathBuf::from("/System/Library/Fonts/SFNS.ttf");
        [
            ("regular", file.clone(), Some(400.0), FontFamily::Proportional),
            ("semibold", file, Some(600.0), semibold),
        ]
    }
}

/// Dark theme matching the viewer page, with the system's interface font.
fn style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    fonts.families.insert(FontFamily::Name("semibold".into()), fallback);
    for (name, file, weight, family) in system_fonts() {
        // Missing font: the built-in one stays.
        if let Ok(bytes) = std::fs::read(file) {
            let mut data = egui::FontData::from_owned(bytes);
            if let Some(weight) = weight {
                data.tweak.coords = egui::epaint::text::VariationCoords::new([(b"wght", weight)]);
            }
            fonts.font_data.insert(name.into(), Arc::new(data));
            fonts.families.entry(family).or_default().insert(0, name.into());
        }
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        for (style, size) in [(TextStyle::Body, 14.0), (TextStyle::Button, 14.0), (TextStyle::Small, 12.0)] {
            s.text_styles.insert(style, FontId::proportional(size));
        }
        s.text_styles.insert(TextStyle::Monospace, FontId::monospace(11.5));
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 7.0);
        s.spacing.interact_size.y = 34.0;
        s.spacing.icon_width = 18.0;
        s.spacing.icon_width_inner = 10.0;
        s.spacing.combo_height = 300.0;
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = SURFACE;
        v.window_stroke = Stroke::new(1.0, LINE);
        v.menu_corner_radius = CornerRadius::same(10);
        v.extreme_bg_color = FIELD;
        v.weak_text_color = Some(DIM);
        v.selection.bg_fill = Color32::from_rgb(0x5c, 0x5c, 0x68);
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.slider_trailing_fill = true;
        v.indent_has_left_vline = false;
        let w = &mut v.widgets;
        for (state, fill, line) in [
            (&mut w.noninteractive, SURFACE, LINE),
            (&mut w.inactive, FIELD, HOVER),
            (&mut w.hovered, HOVER, DIM),
            (&mut w.active, HOVER, DIM),
            (&mut w.open, FIELD, DIM),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0, line);
            state.fg_stroke.color = TEXT;
            state.corner_radius = CornerRadius::same(8);
            state.expansion = 0.0;
        }
        // Checkboxes and slider rails sit on cards: they need to stand out more than fields.
        w.inactive.bg_fill = HOVER;
    });
}

fn icon() -> Result<egui::IconData> {
    eframe::icon_data::from_png_bytes(ICON).context("unreadable icon")
}

fn window() -> Result<()> {
    let mut s: Settings = settings_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    // Also preselects the window shared last time.
    s.adapt();
    #[cfg(windows)]
    let screens = crate::app::monitors().iter().enumerate().map(|(i, m)| format!("[{i}] {m}")).collect();
    #[cfg(target_os = "macos")]
    let screens = crate::mac::screen_count();
    let devices = crate::app::audio_devices();
    // Without a server nothing can start: open there.
    let unset = trimmed(&s.server).is_empty() || s.token.trim().is_empty();
    let mut app = App {
        section: if unset { Section::Server } else { Section::Room },
        s,
        logo: None,
        screens,
        devices,
        videos: Videos::default(),
        child: None,
        log: Log::default(),
        frame: Frame::default(),
        preview: None,
        previewing: false,
        idle: None,
        fullscreen: false,
        show_log: false,
        alert: false,
        started: None,
        copied: None,
        share_password: false,
    };
    let viewport = egui::ViewportBuilder::default().with_inner_size([1200.0, 720.0]).with_min_inner_size([900.0, 560.0]);
    // An empty icon leaves the Dock the app's own: without it eframe puts its logo there.
    #[cfg(target_os = "macos")]
    let viewport = viewport.with_icon(egui::IconData::default());
    // Title bar and taskbar.
    #[cfg(windows)]
    let viewport = viewport.with_icon(icon()?);
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(
        "Lynx Studio",
        options,
        Box::new(|cc| {
            style(&cc.egui_ctx);
            let icon = icon()?;
            let image = egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba);
            app.logo = Some(cc.egui_ctx.load_texture("logo", image, egui::TextureOptions::LINEAR));
            // The window is up: drop the console that a double click opened.
            // SAFETY: no arguments, nothing in this process writes to the console afterwards.
            #[cfg(windows)]
            unsafe {
                FreeConsole()
            };
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow!("{e}"))
}

/// The saved language, for the messages shown when there is no window.
fn saved_language() -> Lingua {
    let saved = settings_path().and_then(|p| std::fs::read(p).ok());
    saved.and_then(|b| serde_json::from_slice::<Settings>(&b).ok()).map_or_else(Lingua::default, |s| s.language)
}

pub fn run() -> Result<()> {
    let r = window();
    if let Err(e) = &r {
        // Keep a double-clicked console open long enough to read why.
        let l = saved_language();
        eprintln!("{}: {e:#}", l.t("finestra non disponibile", "window not available"));
        #[cfg(windows)]
        {
            eprintln!("{}", l.t("Premi Invio per chiudere.", "Press Enter to close."));
            let _ = std::io::stdin().read_line(&mut String::new());
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// The least that can go live.
    fn ready() -> Settings {
        Settings { room: "r".into(), server: "https://h:1".into(), token: "tok".into(), ..Default::default() }
    }

    #[test]
    fn settings_from_another_system_are_adapted() {
        let json = r#"{"room":"r","codec":"x","encoder":"y","share_device":true,"video_device":"d"}"#;
        let s = imported(json.as_bytes(), "ffmpeg", Lingua::It).unwrap();
        assert_eq!((s.codec.as_str(), s.encoder.as_str()), (CODECS[0], ENCODERS[0]));
        assert_eq!(s.share_device, cfg!(windows), "a Mac shares screens only");
        let c = Settings { room: "r".into(), ..ready() }.command(Path::new("x"));
        let line = ["x".into(), "--token=tok".into()].into_iter().chain(c.get_args().map(|a| a.to_os_string()));
        assert!(crate::app::Args::try_parse_from::<_, std::ffi::OsString>(line).is_ok(), "the defaults can start");
    }

    // Shares a window and a video device: Windows only.
    #[cfg(windows)]
    #[test]
    fn window_settings_are_valid_command_line() {
        let s = Settings {
            room: "r_1".into(),
            password: "pw".into(),
            listed: true,
            audio: false,
            ..ready()
        };
        assert_eq!(s.problem(), None);
        let c = s.command(Path::new("lynx-stream"));
        let args: Vec<_> = c.get_args().map(|a| a.to_str().unwrap().to_string()).collect();
        assert!(args.iter().all(|a| !a.contains("tok") && !a.contains("pw")), "secret on command line");
        assert!(!args.iter().any(|a| a == "--hear"), "devices only");
        let line = ["lynx-stream".to_string(), "--token=tok".into()].into_iter().chain(args);
        let parsed = crate::app::Args::try_parse_from(line).unwrap();
        assert_eq!(parsed.server, "https://h:1");
        assert_eq!(parsed.max_kbps, None, "auto sends no limit");
        assert_eq!(parsed.buffer_ms, 150);
        let text = Settings { profile: "text".into(), fps: 30, ..ready() }.command(Path::new("x"));
        assert!(text.get_args().any(|a| a == "--profile=text"));
        assert!(!parsed.no_annotations, "viewers may draw by default");
        let quiet = Settings { annotations: false, ..ready() }.command(Path::new("x"));
        assert!(quiet.get_args().any(|a| a == "--no-annotations"));
        let off = Settings { buffer_ms: 0, ..ready() }.command(Path::new("x"));
        assert!(off.get_args().any(|a| a == "--buffer-ms=0"));
        let fast = Settings { max_mbps: 500, ..ready() }.command(Path::new("x"));
        assert!(fast.get_args().any(|a| a == "--max-kbps=80000"));
        let one = Settings { share_window: true, ..ready() };
        assert!(one.problem().is_some(), "no window chosen yet");
        let one = Settings { hwnd: 42, ..one };
        assert_eq!(one.problem(), None);
        let args = one.command(Path::new("x"));
        let line = ["x".into(), "--token=tok".into()].into_iter().chain(args.get_args().map(|a| a.to_os_string()));
        assert_eq!(crate::app::Args::try_parse_from::<_, std::ffi::OsString>(line).unwrap().hwnd, Some(42));
        assert!(!args.get_args().any(|a| a.to_str().unwrap().starts_with("--monitor")));
        let cam = Settings { share_device: true, ..ready() };
        assert!(cam.problem().is_some(), "no device chosen yet");
        let cam = Settings { video_device: "@device_a".into(), share_window: true, ..cam };
        assert_eq!(cam.problem(), None);
        let cmd = cam.command(Path::new("x"));
        let line = ["x".into(), "--token=tok".into()].into_iter().chain(cmd.get_args().map(|a| a.to_os_string()));
        let parsed = crate::app::Args::try_parse_from::<_, std::ffi::OsString>(line).unwrap();
        assert_eq!((parsed.video_device.as_deref(), parsed.hwnd), (Some("@device_a"), None));
        assert!(parsed.preview && parsed.hear);
        let quiet = Settings { audio: false, video_device: "d".into(), share_device: true, ..ready() };
        assert!(!quiet.command(Path::new("x")).get_args().any(|a| a == "--hear"), "conflicts with --no-audio");
        let has = |c: &Command, p: &str| c.get_args().any(|a| a.to_str().unwrap().starts_with(p));
        let mic = Settings { audio_device: "wasapi:{1}".into(), ..ready() };
        let chosen = mic.command(Path::new("x"));
        assert!(has(&chosen, "--audio-device=wasapi:{1}") && !has(&chosen, "--no-audio"));
        let muted = Settings { audio: false, ..mic }.command(Path::new("x"));
        assert!(has(&muted, "--no-audio") && !has(&muted, "--audio-device"), "the two flags conflict");
        let env: Vec<_> = c.get_envs().collect();
        assert!(env.contains(&("LYNX_PASSWORD".as_ref(), Some("pw".as_ref()))));
        assert!(env.contains(&("LYNX_TOKEN".as_ref(), Some("tok".as_ref()))));

        let open = Settings { password: String::new(), ..s }.command(Path::new("x"));
        assert!(open.get_envs().any(|e| e == ("LYNX_PASSWORD".as_ref(), None)));
    }

    #[test]
    fn each_audio_track_is_chosen_on_its_own() {
        let parsed = |s: Settings| {
            let c = s.command(Path::new("x"));
            let line = ["x".into(), "--token=tok".into()].into_iter().chain(c.get_args().map(|a| a.to_os_string()));
            crate::app::Args::try_parse_from::<_, std::ffi::OsString>(line).unwrap()
        };
        let discord = parsed(Settings { exclude_discord: true, ..ready() });
        assert!(discord.exclude_discord && !discord.no_audio);
        let other = parsed(Settings { exclude_discord: true, audio_device: "d".into(), ..ready() });
        assert!(!other.exclude_discord, "a chosen device is captured as it is");
        let plain = parsed(ready());
        assert!(!plain.mic && plain.mic_device.is_none(), "the microphone stays off until asked for");
        let both = parsed(Settings { mic: true, audio_volume: 40, mic_volume: 900, ..ready() });
        assert!(both.mic && !both.no_audio);
        assert_eq!((both.audio_volume, both.mic_volume), (40, MAX_VOLUME), "an imported file cannot go over");
        let voice = parsed(Settings { audio: false, mic: true, mic_device: "m".into(), ..ready() });
        assert!(voice.no_audio);
        assert_eq!(voice.mic_device.as_deref(), Some("m"));
        let off = parsed(Settings { mic_device: "m".into(), ..ready() });
        assert!(off.mic_device.is_none(), "a remembered device does not turn the microphone on");
    }

    #[test]
    fn the_icon_can_be_read() {
        let icon = icon().unwrap();
        assert_eq!((icon.width, icon.height, icon.rgba.len()), (128, 128, 128 * 128 * 4));
    }

    #[test]
    fn preview_is_asked_for_unless_turned_off() {
        let asked = |s: Settings| s.command(Path::new("x")).get_args().any(|a| a == "--preview");
        assert!(asked(ready()), "on by default, for screens too");
        assert!(!asked(Settings { show_preview: false, ..ready() }));
    }

    #[test]
    fn preview_before_going_live_needs_only_a_source() {
        let command = |s: &Settings| s.preview_command(Path::new("x"));
        let c = command(&Settings { token: "s3cret".into(), password: "s3cret".into(), ..Default::default() }).expect("a screen needs no server");
        assert!(c.get_args().all(|a| !a.to_str().unwrap().contains("s3cret")), "secret on command line");
        let line = ["x".into()].into_iter().chain(c.get_args().map(|a| a.to_os_string()));
        let parsed = crate::app::Args::try_parse_from::<_, std::ffi::OsString>(line).unwrap();
        assert!(parsed.preview_only && c.get_envs().next().is_none(), "no secrets");
        assert!(command(&Settings { share_device: true, ..ready() }).is_none(), "no device chosen yet");
        assert!(command(&Settings { share_window: true, ..ready() }).is_none(), "no window chosen yet");
        let other = Settings { monitor: 1, ..ready() };
        assert_ne!(ready().source_key(), other.source_key());
        assert_eq!(ready().source_key(), Settings { room: "x".into(), ..ready() }.source_key());
    }

    #[test]
    fn a_stopped_preview_says_why() {
        let log = |lines: &[&str]| explain(&lines.iter().map(|l| l.to_string()).collect(), Lingua::It);
        assert_eq!(log(&["Error: starting ffmpeg", "", "Caused by:", "    not found"]), "Error: starting ffmpeg Caused by: not found");
        assert!(log(&["Error: screen recording is not allowed: x"]).starts_with("Consenti a Lynx Studio"));
        let blocked = ["Error: screen recording is not allowed: x".to_string()].into();
        assert!(explain(&blocked, Lingua::En).starts_with("Allow Lynx Studio"));
        assert_eq!(log(&[]), "");
    }

    #[test]
    fn a_problem_points_to_its_section() {
        let at = |s: Settings| s.problem().map(|p| p.0);
        assert_eq!(at(Settings { room: String::new(), ..ready() }), Some(Section::Room));
        assert_eq!(at(Settings { server: String::new(), ..ready() }), Some(Section::Server));
        assert_eq!(at(Settings { token: String::new(), ..ready() }), Some(Section::Server));
        assert_eq!(at(Settings { share_device: true, ..ready() }), Some(Section::Video));
        assert_eq!(at(ready()), None);
    }

    #[test]
    fn status_follows_the_latest_connection_news() {
        let on = |lines: &[&str]| connected(lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().iter());
        assert!(!on(&[]) && !on(&["layer 1920x1080"]));
        assert!(on(&["connected, room 'a' (open)", "audio capture error"]));
        assert!(!on(&["connected, room 'a' (open)", "connection closed: x; reconnecting"]));
        assert!(!on(&["connect failed: x; retrying in 2 s"]));
        assert!(on(&["connect failed: x; retrying in 2 s", "connected, room 'a' (open)"]));
    }

    #[test]
    fn badges_show_the_qualities_being_sent() {
        let sent = |lines: &[&str]| uploading(&lines.iter().map(|l| l.to_string()).collect());
        let start = ["layer 1920x1080 60 fps @ 10000 kbps (av01)", "layer 854x480 30 fps @ 1500 kbps (av01)", "connected, room 'a' (open)"];
        let after = |more: &[&str]| sent(&[&start[..], more].concat());
        assert_eq!(after(&[]), ["1080p 60 FPS", "480p 30 FPS"]);
        assert_eq!(after(&["uploading: 480p", "layer 0 reader stopped: x"]), ["480p 30 FPS"]);
        assert_eq!(after(&["uploading: 480p", "uploading: 1080p, 480p"]).len(), 2);
        assert_eq!(after(&["uploading: 480p", "connected, room 'a' (open)"]).len(), 2, "a new connection sends all");
        assert!(sent(&[]).is_empty());
    }

    #[test]
    fn invite_link_opens_the_room_and_hides_the_passcode() {
        let s = Settings { room: " gta6 ".into(), password: "pw".into(), server: " https://my.host:4433/ ".into(), ..ready() };
        assert_eq!(s.link().as_deref(), Some("https://my.host:4433/?room=gta6"), "the relay serves the page");
        let s = Settings { page: "https://my.host/".into(), ..s };
        assert_eq!(s.link().as_deref(), Some("https://my.host/?room=gta6"), "or another address does");
        assert_eq!(Settings::default().link(), None, "no room, no link");
        assert_eq!(Settings { room: "r".into(), ..Default::default() }.link(), None, "no server, no link");
    }

    #[test]
    fn share_text_is_percent_encoded() {
        assert_eq!(url_encode("a b:c/d?é"), "a%20b%3Ac%2Fd%3F%C3%A9");
        assert_eq!(url_encode("AZ-az_09.~"), "AZ-az_09.~");
        assert_eq!(clock(Duration::from_secs(125)), "02:05");
        assert_eq!(clock(Duration::from_secs(3725)), "1:02:05");
    }

    #[test]
    fn server_and_token_must_be_given() {
        assert_eq!(ready().problem(), None);
        assert!(Settings { server: String::new(), ..ready() }.problem().is_some());
        assert!(Settings { token: " ".into(), ..ready() }.problem().is_some());
        assert!(Settings { token: "a&b".into(), ..ready() }.problem().is_some());
        for bad in ["my.host", "http://my.host", "https://", "https://a@b", "https://a/b", "https://a?x"] {
            let s = Settings { server: bad.into(), ..ready() };
            assert!(s.problem().is_some() && s.link().is_none(), "{bad}");
            assert!(Settings { page: bad.into(), ..ready() }.problem().is_some(), "{bad}");
        }
        let c = Settings { token: " abc ".into(), ..ready() }.command(Path::new("x"));
        assert!(c.get_args().all(|a| !a.to_str().unwrap().contains("abc")), "secret on command line");
        assert!(c.get_envs().any(|e| e == ("LYNX_TOKEN".as_ref(), Some("abc".as_ref()))));
    }

    #[test]
    fn exported_file_comes_back_but_does_not_choose_ffmpeg() {
        let path = std::env::temp_dir().join(format!("lynx-test-{}.config", std::process::id()));
        let s = Settings { room: "r".into(), token: "t".into(), fps: 30, ffmpeg: "evil.exe".into(), ..Default::default() };
        write(&s, &path).unwrap();
        write(&s, &path).unwrap(); // overwriting works too
        let back = imported(&std::fs::read(&path).unwrap(), "ffmpeg", Lingua::En).unwrap();
        assert_eq!(back.language, Lingua::En, "the file does not choose the language");
        std::fs::remove_file(path).unwrap();
        assert_eq!((back.room.as_str(), back.token.as_str(), back.fps, back.ffmpeg.as_str()), ("r", "t", 30, "ffmpeg"));
        for bad in ["", "{}", "[1]", r#"{"name":"x"}"#, r#"{"room":1}"#] {
            assert!(imported(bad.as_bytes(), "ffmpeg", Lingua::It).is_err(), "{bad}");
        }
    }

    #[test]
    fn incomplete_settings_cannot_start() {
        assert!(Settings::default().problem().is_some());
        let s = Settings { room: "no spaces".into(), ..Default::default() };
        assert!(s.problem().is_some());
    }

    #[test]
    fn the_language_is_saved_and_italian_unless_chosen() {
        let read = |json: &str| serde_json::from_str::<Settings>(json).unwrap().language;
        assert_eq!(read("{}"), Lingua::It, "files written before there was a choice");
        assert_eq!(read(r#"{"language":"en"}"#), Lingua::En);
        assert_eq!(read(r#"{"language":"xx"}"#), Lingua::It, "an unknown one does not lose the other settings");
        let saved = serde_json::to_string(&Settings { language: Lingua::En, ..ready() }).unwrap();
        assert_eq!(read(&saved), Lingua::En);
        let en = Settings { language: Lingua::En, ..Default::default() };
        assert!(en.problem().unwrap().1.starts_with("Room:"));
    }

    #[test]
    fn old_settings_file_keeps_defaults() {
        let s: Settings = serde_json::from_str(r#"{"room":"a"}"#).unwrap();
        assert!(s.room == "a" && s.audio && s.fps == 60 && s.annotations);
    }
}
