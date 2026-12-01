//! "Exclude Discord": the system sound without the sound of Discord (Windows).
//!
//! Windows can capture everything the computer plays except one program and the programs it
//! started (process loopback, `PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE`). Discord is
//! an Electron app: the process that plays the call is a child of its main process, so the main
//! process is the one to exclude. [`discord_root`] finds it.

/// One running program: enough to find the root of Discord's process tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// Executable file name, e.g. `Discord.exe`.
    pub name: String,
}

/// Executables of Discord and its test builds, in the order they are preferred when several run.
const DISCORD_EXES: [&str; 4] = ["discord.exe", "discordptb.exe", "discordcanary.exe", "discorddevelopment.exe"];

/// The main process of Discord: the one whose parent is not Discord too. `None` if it is not running.
/// Only one tree can be excluded: with two Discord builds open, the first of [`DISCORD_EXES`] wins.
pub fn discord_root(procs: &[Proc]) -> Option<u32> {
    let is = |p: &Proc, exe: &str| p.name.eq_ignore_ascii_case(exe);
    DISCORD_EXES.iter().find_map(|exe| {
        procs
            .iter()
            .filter(|p| is(p, exe))
            // The parent being another Discord process makes this one a helper (renderer, GPU, voice).
            .filter(|p| !procs.iter().any(|q| q.pid == p.ppid && q.pid != p.pid && is(q, exe)))
            .map(|p| p.pid)
            .min()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, name: &str) -> Proc {
        Proc { pid, ppid, name: name.into() }
    }

    #[test]
    fn root_of_the_tree_not_a_helper() {
        let procs = [
            p(4, 0, "System"),
            p(10, 4, "Update.exe"),
            p(200, 10, "Discord.exe"),
            p(201, 200, "Discord.exe"), // voice / renderer
            p(202, 200, "discord.exe"),
            p(203, 201, "Discord.exe"),
        ];
        assert_eq!(discord_root(&procs), Some(200));
    }

    #[test]
    fn helper_listed_before_its_parent_is_still_a_helper() {
        let procs = [p(900, 100, "Discord.exe"), p(100, 4, "Discord.exe")];
        assert_eq!(discord_root(&procs), Some(100));
    }

    #[test]
    fn orphaned_helpers_after_the_main_process_exited() {
        // The parent died: its pid is gone, so the helper is the top of what is left.
        assert_eq!(discord_root(&[p(7, 999, "Discord.exe")]), Some(7));
    }

    #[test]
    fn not_running_or_only_look_alikes() {
        assert_eq!(discord_root(&[]), None);
        assert_eq!(discord_root(&[p(1, 0, "DiscordSetup.exe"), p(2, 0, "notdiscord.exe")]), None);
    }

    #[test]
    fn stable_build_is_preferred_to_canary() {
        let procs = [p(5, 1, "DiscordCanary.exe"), p(6, 1, "Discord.exe")];
        assert_eq!(discord_root(&procs), Some(6));
        assert_eq!(discord_root(&procs[..1]), Some(5));
    }
}

#[cfg(windows)]
pub use capture::{Capture, FORMAT_BYTES, FORMAT_CHANNELS, FORMAT_RATE, running};

#[cfg(windows)]
mod capture {
    use super::{Proc, discord_root};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use wasapi::{AudioClient, Direction, SampleType, StreamMode, WaveFormat, initialize_mta};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };

    /// Process loopback cannot say what the mix format is: it is asked for, and Windows converts.
    pub const FORMAT_RATE: u32 = 48_000;
    pub const FORMAT_CHANNELS: u16 = 2;
    /// 32 bit float.
    pub const FORMAT_BYTES: u16 = 4;

    /// How often it is checked whether Discord was started or closed.
    const WATCH: Duration = Duration::from_secs(1);

    fn processes() -> Vec<Proc> {
        let mut out = Vec::new();
        // SAFETY: plain Toolhelp calls; the snapshot is closed, the entry is sized as asked.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e) != 0;
            while ok {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                out.push(Proc {
                    pid: e.th32ProcessID,
                    ppid: e.th32ParentProcessID,
                    name: String::from_utf16_lossy(&e.szExeFile[..len]),
                });
                ok = Process32NextW(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
        out
    }

    /// Whether Discord is running now: for the settings window to say what is going on.
    pub fn running() -> bool {
        discord_root(&processes()).is_some()
    }

    /// The system sound without Discord, as 32 bit float, 48 kHz, stereo.
    pub struct Capture;

    impl Capture {
        /// Starts capturing on a thread of its own and calls `on_data` with each block of sound.
        /// `on_data` returns false to stop. Returns once the first capture is running, or why it
        /// is not. Discord opening or closing later is followed: the capture restarts, with a
        /// gap of a few milliseconds, around the new Discord.
        pub fn start(mut on_data: impl FnMut(&[u8]) -> bool + Send + 'static) -> anyhow::Result<()> {
            let (ok_tx, ok_rx) = mpsc::channel();
            std::thread::spawn(move || {
                let mut ok_tx = Some(ok_tx);
                loop {
                    let root = discord_root(&processes());
                    // Without Discord, the tree of this very program is excluded: it plays
                    // nothing, so everything else is captured, and it is already in place the
                    // moment Discord starts.
                    let target = root.unwrap_or_else(std::process::id);
                    // The first capture running is announced to `start`, once.
                    let mut started = || {
                        if let Some(tx) = ok_tx.take() {
                            let _ = tx.send(Ok(()));
                        }
                    };
                    match run(target, root.is_some(), &mut on_data, &mut started) {
                        // The sink closed: the stream is over.
                        Ok(Ended::SinkClosed) => return,
                        Ok(Ended::DiscordChanged) => {}
                        Err(e) => match ok_tx.take() {
                            // Never started: that is the answer.
                            Some(tx) => {
                                let _ = tx.send(Err(e));
                                return;
                            }
                            None => {
                                eprintln!("audio without Discord: {e:#}, trying again");
                                std::thread::sleep(WATCH);
                            }
                        },
                    }
                }
            });
            ok_rx.recv()?
        }
    }

    enum Ended {
        SinkClosed,
        DiscordChanged,
    }

    /// One capture, until Discord starts or closes or the sink closes. `started` is called once it runs.
    fn run(
        target: u32,
        discord: bool,
        on_data: &mut impl FnMut(&[u8]) -> bool,
        started: &mut impl FnMut(),
    ) -> anyhow::Result<Ended> {
        use anyhow::Context;
        initialize_mta().ok().context("starting COM")?;
        let format = WaveFormat::new(32, 32, SampleType::Float, FORMAT_RATE as usize, FORMAT_CHANNELS as usize, None);
        let block = format.get_blockalign() as usize;
        let mut client = AudioClient::new_application_loopback_client(target, false)
            .context("capturing without one program needs Windows 10 (version 2004) or newer")?;
        // 100 ms of buffer; Windows converts to the requested format.
        let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 1_000_000 };
        client.initialize_client(&format, Direction::Capture, mode, None).context("initializing the capture")?;
        let event = client.set_get_eventhandle()?;
        let capture = client.get_audiocaptureclient()?;
        client.start_stream()?;
        started();
        eprintln!(
            "audio: everything but Discord ({})",
            if discord { format!("excluding its process {target}") } else { "Discord is not running yet".into() }
        );
        let mut buf = vec![0u8; block * FORMAT_RATE as usize / 10];
        let mut checked = Instant::now();
        loop {
            // No packets while nothing plays: a timeout only means silence.
            let _ = event.wait_for_event(100);
            while let Some(frames) = capture.get_next_packet_size()?.filter(|&f| f > 0) {
                let want = frames as usize * block;
                if buf.len() < want {
                    buf.resize(want, 0);
                }
                let (read, _) = capture.read_from_device(&mut buf)?;
                if !on_data(&buf[..read as usize * block]) {
                    return Ok(Ended::SinkClosed);
                }
            }
            if checked.elapsed() >= WATCH {
                checked = Instant::now();
                if discord_root(&processes()) != discord.then_some(target) {
                    let _ = client.stop_stream();
                    return Ok(Ended::DiscordChanged);
                }
            }
        }
    }
}
