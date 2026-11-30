//! macOS parts of the streamer: screen capture through ffmpeg's `avfoundation` and the sockets
//! the encoded layers come back on.

use std::{io::IsTerminal, time::Duration};

use anyhow::{Context, Result, bail};
use tokio::{
    net::{UnixListener, UnixStream},
    process::Command,
};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    safe fn CGPreflightScreenCaptureAccess() -> bool;
    safe fn CGRequestScreenCaptureAccess() -> bool;
}

/// ffmpeg input options capturing screen `i` (0 = main screen).
pub fn screen_input(i: usize, fps: u32) -> Vec<String> {
    [
        "-f", "avfoundation",
        "-framerate", &fps.to_string(),
        "-capture_cursor", "1",
        "-pixel_format", "nv12",
        "-i", &format!("Capture screen {i}:none"),
    ]
    .map(String::from)
    .to_vec()
}

/// `--monitor` if given, else ask on the terminal when there is a choice, else the main screen.
/// Returns its index and its size in pixels.
pub async fn choose_screen(ffmpeg: &str, wanted: Option<usize>) -> Result<(usize, u32, u32)> {
    // Without the permission ffmpeg waits for frames that never come.
    if !CGPreflightScreenCaptureAccess() && !CGRequestScreenCaptureAccess() {
        bail!(
            "screen recording is not allowed: enable your terminal in System Settings > Privacy & \
             Security > Screen & System Audio Recording, then quit and reopen it"
        );
    }
    let list = Command::new(ffmpeg)
        .args(["-hide_banner", "-f", "avfoundation", "-list_devices", "true", "-i", ""])
        .output()
        .await
        .context("running ffmpeg (is it installed and in PATH?)")?;
    let n = crate::avf_screens(&String::from_utf8_lossy(&list.stderr));
    if n == 0 {
        bail!("no screen found");
    }
    let i = match wanted {
        Some(i) if i < n => i,
        Some(i) => bail!("no screen {i}, available: 0 to {}", n - 1),
        None if n > 1 && std::io::stdin().is_terminal() => loop {
            eprint!("{n} screens (0 = main). Screen to share [0]: ");
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line)? == 0 {
                bail!("no screen chosen");
            }
            if let Some(i) = crate::parse_choice(&line, n) {
                break i;
            }
        },
        None => 0,
    };
    // The frame rate does not change the size: any rate the screen accepts will do.
    let probe = Command::new(ffmpeg)
        .arg("-hide_banner")
        .args(screen_input(i, 30))
        .args(["-frames:v", "1", "-f", "null", "-"])
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(10), probe)
        .await
        .context("the screen shows no picture: check the screen recording permission")?
        .context("running ffmpeg")?;
    let (w, h) = crate::captured_size(&String::from_utf8_lossy(&out.stderr), "rawvideo")
        .context("this screen cannot be captured")?;
    eprintln!("sharing screen [{i}] {w}x{h}");
    Ok((i, w, h))
}

/// A socket ffmpeg writes one layer to: the output to give it, and the reading end once it has
/// connected. It lives in the user's temporary folder, which other users cannot enter.
pub fn layer_pipe(name: &str) -> Result<(String, impl Future<Output = std::io::Result<UnixStream>> + use<>)> {
    let path = std::env::temp_dir().join(format!("{name}.sock"));
    let _ = std::fs::remove_file(&path); // left by an earlier run that reused this process id
    let listener = UnixListener::bind(&path).with_context(|| format!("creating {}", path.display()))?;
    let url = format!("unix:{}", path.display());
    let connected = async move {
        let accepted = listener.accept().await;
        let _ = std::fs::remove_file(&path); // the open connection does not need the name
        Ok(accepted?.0)
    };
    Ok((url, connected))
}
