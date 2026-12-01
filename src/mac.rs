//! macOS parts of the streamer: screen capture through ffmpeg's `avfoundation`, the sockets
//! the encoded layers come back on, and what the settings window asks the system for.

use std::{
    io::IsTerminal,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tokio::{
    net::{UnixListener, UnixStream},
    process::Command,
};

use crate::gui::Lingua;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    safe fn CGPreflightScreenCaptureAccess() -> bool;
    safe fn CGRequestScreenCaptureAccess() -> bool;
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
}

/// How many screens the settings window can offer; in `--monitor` order, the main one is first.
pub fn screen_count() -> usize {
    let mut count = 0;
    // SAFETY: with room for no display only `count` is written.
    let ok = unsafe { CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count) } == 0;
    if ok { count as usize } else { 0 }
}

/// The ffmpeg inside the app, from the folder of our own executable (see `package.sh`).
fn app_ffmpeg_dir(own: &Path) -> Option<PathBuf> {
    Some(own.parent()?.parent()?.join("Helpers"))
}

/// The program meant by the ffmpeg setting. Left at its default it is the copy inside the app,
/// else the one in PATH, else Homebrew's: an app opened from the Finder has a bare PATH.
pub fn find_ffmpeg(setting: &str) -> String {
    if setting != "ffmpeg" {
        return setting.to_string();
    }
    let inside = std::env::current_exe().ok().and_then(|p| app_ffmpeg_dir(&p));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let usual = ["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from);
    first_ffmpeg(inside.into_iter().chain(std::env::split_paths(&path)).chain(usual))
        .unwrap_or_else(|| setting.to_string())
}

fn first_ffmpeg(dirs: impl Iterator<Item = PathBuf>) -> Option<String> {
    dirs.map(|d| d.join("ffmpeg")).find(|p| p.is_file()).and_then(|p| p.into_os_string().into_string().ok())
}

/// Whether the app carries its own ffmpeg.
pub fn ffmpeg_bundled() -> bool {
    std::env::current_exe().ok().and_then(|p| app_ffmpeg_dir(&p)).is_some_and(|d| d.join("ffmpeg").is_file())
}

/// System dialog to choose a .config file; `None` if cancelled.
// shortcut: through osascript, which needs no Objective-C but freezes the window while the dialog
// is up; use NSSavePanel if that bothers.
pub fn pick_config(save: bool, l: Lingua) -> Option<PathBuf> {
    let ask = if save {
        l.t(
            r#"choose file name with prompt "Esporta la configurazione di Lynx" default name "lynx.config""#,
            r#"choose file name with prompt "Export the Lynx configuration" default name "lynx.config""#,
        )
    } else {
        l.t(
            r#"choose file of type {"config"} with prompt "Importa una configurazione di Lynx""#,
            r#"choose file of type {"config"} with prompt "Import a Lynx configuration""#,
        )
    };
    let out = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", &format!("POSIX path of ({ask})")])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let chosen = String::from_utf8(out.stdout).ok()?;
    let chosen = Path::new(chosen.strip_suffix('\n').unwrap_or(&chosen));
    // The dialog does not add the extension to a name typed without it.
    Some(if save && chosen.extension().is_none() { chosen.with_extension("config") } else { chosen.to_path_buf() })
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
            "screen recording is not allowed: enable Lynx Studio (or your terminal) in System \
             Settings > Privacy & Security > Screen & System Audio Recording, then quit and reopen it"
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

#[cfg(test)]
#[test]
fn ffmpeg_is_taken_from_the_first_folder_that_has_it() {
    let root = std::env::temp_dir().join(format!("lynx-ffmpeg-{}", std::process::id()));
    let (empty, full) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir_all(full.join("ffmpeg")).unwrap();
    assert_eq!(first_ffmpeg([empty.clone(), full.clone()].into_iter()), None, "a folder is not a program");
    std::fs::remove_dir(full.join("ffmpeg")).unwrap();
    std::fs::write(full.join("ffmpeg"), "").unwrap();
    assert_eq!(first_ffmpeg([empty, full.clone()].into_iter()), full.join("ffmpeg").to_str().map(String::from));
    assert_eq!(find_ffmpeg("/some/other"), "/some/other", "a chosen program is left alone");
    let own = Path::new("/Apps/Lynx Studio.app/Contents/MacOS/lynx-stream");
    assert_eq!(app_ffmpeg_dir(own).unwrap(), Path::new("/Apps/Lynx Studio.app/Contents/Helpers"));
    std::fs::remove_dir_all(root).unwrap();
}
