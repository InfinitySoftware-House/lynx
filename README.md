# Lynx

Self-hosted, low-latency screen sharing, up to 4K60, built for poor networks.
One person streams from Windows or a Mac, everyone else watches in the browser. The relay runs on your own
server.

[Italiano](README.it.md) · [Contributing](CONTRIBUTING.md) · [MIT license](LICENSE)

```
[Lynx Studio]  gfxcapture (GPU) ──► NVENC/AMF AV1, simulcast layers ┐
               system sound, microphone ──► Opus 10 ms ─────────────┤ QUIC (WebTransport)
                                                                    ▼
[lynx-server]  room → picks for each viewer the layer their network can sustain
                                                                    │ QUIC
                                                                    ▼
[browser]      WebCodecs (hardware decode) → canvas, AudioDecoder → WebAudio
```

The streaming app, **Lynx Studio**, is in Italian (default) or English: choose at the top right of its
window.

## Why it copes with bad networks

- **QUIC, one stream per frame**: no head-of-line blocking. BBR congestion control.
- **Simulcast**: source, 1080p, 720p and 480p are encoded on the GPU; the relay gives each viewer
  the best layer their connection sustains.
- **No growing delay**: late frames are dropped, the viewer steps down a layer and resumes at the
  next keyframe.
- **One upload**: Lynx Studio sends each layer once, however many people watch. The relay is an
  SFU: it forwards every frame as received and never re-encodes.
- **Only what is watched**: five seconds after a layer loses its last viewer Lynx Studio stops
  sending it. The smallest one is always sent, so whoever joins sees a picture at once.
- **Audio** over QUIC datagrams, each packet also carrying the previous one. System sound and
  microphone are separate tracks, each with its own volume; the viewer mixes them.
- **AV1** by default (10-bit on NVENC), H.264 as a fallback.
- **Nitido**, optional, on the viewer's side: when the picture is shown larger than it arrives, the
  page can upscale and sharpen it on the viewer's GPU with AMD FidelityFX Super Resolution 1. Off
  by default; the **Nitido** button or `U` turns it on, and a slider sets the sharpness, from none to the
  maximum (disabled while the picture is not enlarged).

## Self-hosting

Replace `stream.example.com` with your domain everywhere.

### Requirements

- a Linux server with a public IP (examples use Debian or Ubuntu, as `root`);
- a domain with a DNS record pointing to the server;
- a Windows PC with an NVIDIA or AMD GPU to stream;
- Chrome or Edge to watch.

### 1. Prepare the server

Open **80/TCP** (certificate only), **443/TCP** (page) and **443/UDP** (video and audio) in every
firewall. Then:

```sh
curl -fsSL https://get.docker.com | sh
apt install -y certbot git
certbot certonly --standalone -d stream.example.com --deploy-hook "docker restart lynx"
```

### 2. Create the publish token

The token authorizes **streaming**. Viewers do not need it.

```sh
(umask 077; echo "LYNX_TOKEN=$(openssl rand -hex 24)" > /root/lynx.env)
cat /root/lynx.env
```

### 3. Start the relay

```sh
git clone https://github.com/InfinitySoftware-House/lynx.git
cd lynx
docker build -t lynx .
docker run -d --name lynx --restart unless-stopped --network host \
  --env-file /root/lynx.env -v /etc/letsencrypt:/etc/letsencrypt:ro lynx \
  --cert /etc/letsencrypt/live/stream.example.com/fullchain.pem \
  --key  /etc/letsencrypt/live/stream.example.com/privkey.pem
```

Check it: `curl https://stream.example.com/config` must answer with `"port":443`.

#### If the server already runs nginx

The relay uses port **4433** instead (open **4433/UDP**): nginx serves the page on 443, video and
audio go straight to the relay.

1. Get the certificate with `certbot certonly --nginx`, same other options as above.
2. In the repository: `cp deploy/.env.example deploy/.env`, set your domain in `deploy/.env`, then
   `docker compose -f deploy/relay.yaml up -d --build`.
3. In the nginx `server` block for the domain add, then reload nginx:

   ```nginx
   location / {
       proxy_pass https://127.0.0.1:4433;
   }
   ```

4. In Lynx Studio use URL `https://stream.example.com:4433` and viewer page
   `https://stream.example.com`.

### 4. Build Lynx Studio (Windows)

Update the GPU driver, then install the tools:

```powershell
winget install Rustlang.Rustup
```

```powershell
winget install Microsoft.VisualStudio.2022.BuildTools --override "--passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

```powershell
winget install Git.Git
```

```powershell
winget install Gyan.FFmpeg
```

Reopen the terminal, clone the repository and run in its folder:

```powershell
powershell -ExecutionPolicy Bypass -File package.ps1
```

The result is `dist\lynx-studio.exe`, a single file with ffmpeg inside. It contains no server
address and no token. The bundled ffmpeg is **GPLv3**: if you give the exe to others, you must
comply with that license (license text and ffmpeg sources available).

### Streaming from a Mac (experimental)

Only a whole screen, in H.264 on the hardware encoder (VideoToolbox). You need an Apple Silicon
Mac and macOS 14.6 or later for the system sound.

On the build Mac, install Rust with [rustup](https://rustup.rs) and ffmpeg with Homebrew, then
run in the repository folder:

```sh
brew install ffmpeg
```

```sh
./package.sh
```

The result is `dist/Lynx Studio.app` (and a zip of it), with ffmpeg inside: open it and set it
up as in step 5. Two limits when you give it to others:

- it runs on the macOS version of the libraries it was built with, or later (the script prints
  it): Homebrew builds for recent versions. Pass `./package.sh /path/to/ffmpeg` to bundle another;
- it is signed ad hoc, so macOS asks them to confirm it in System Settings > Privacy & Security,
  and asks again for the permissions after every new build. `SIGN_IDENTITY="Developer ID
  Application: …" ./package.sh` signs it with your certificate; the script does not notarize.

As on Windows, the bundled ffmpeg is **GPLv3**. `package.sh` puts the license text and a note on
the version and its sources in `Lynx Studio.app/Contents/Resources/Licenses`.

The first stream asks for **screen recording** permission (System Settings > Privacy &
Security): grant it, then quit and reopen the app. macOS also asks before recording the system
sound and, if you turn it on, the microphone. The picture is sent at most 1920 pixels on its
longer side, in three layers (source, 720p, 480p). Windows and video devices can be shared from
Windows only.

The command line works too (`cargo build --release --bin lynx-stream`, with `ffmpeg` installed);
the permissions then belong to your terminal.

### 5. Go live

Open `lynx-studio.exe`. In the **Server** section set the URL (`https://stream.example.com:443`)
and the token; leave the viewer page empty unless you use nginx. Choose a room name (and ideally a
passcode), the video source and the audio, then press **Vai in diretta** (**Go live** in English). Share the link,
for example `https://stream.example.com:443/?room=myroom`.

**Audio di sistema** is what the computer plays (or another device, such as a capture card).
**Microfono** (off by default) adds a microphone. Each has a volume from 0 to 200%, which you can
also move while live. Wear headphones, or the microphone picks the speakers up again.

**Escludi Discord dall'audio** (Windows 10 version 2004 or newer, default output only) keeps Discord out of
the stream while you still hear it. It follows Discord being opened or closed while live, and also leaves
out the programs Discord started. Only one Discord build is excluded if several run. macOS: not available.

The window shows what you are sharing, before going live too. **Nascondi anteprima** (or the
checkbox in **Video**) hides it; hidden before going live, it is not produced at all and saves
some processing.

**Esporta** (export) saves the settings to a `.config` file that holds **token and passcode in
clear text**: treat it as a password.

From a terminal:

```powershell
$env:LYNX_TOKEN = "<token>"
lynx-studio --server https://stream.example.com:443 --room myroom
```

`lynx-studio --help` lists all options. For audio: `--mic`, `--mic-device`, `--audio-device`,
`--audio-volume`, `--mic-volume`, `--exclude-discord` (Windows) and `--no-audio` for no system sound.

### Updating

On the server run `git pull`, then rebuild and recreate the container (step 3). On the PC run
`git pull` and `package.ps1`. Update relay, viewer page and Lynx Studio together. With the nginx
setup, `deploy/deploy.sh relay` does the server part.

Streamer upload is roughly the sum of the layers being watched plus the smallest: at most the sum
of all of them, so on a slow line keep two, for example `--layers "source:5000,480:1200"`. Server
bandwidth is roughly the bitrate of the watched layer × number of viewers.

### How many viewers

The relay is an SFU: it sends each frame once per viewer, so the limit is almost always **outgoing
bandwidth**: the bitrate of the layer each viewer watches × the number of viewers. On a 1 Gbps link
that is about 250 viewers at 4 Mbps, or 500 at 2 Mbps — the page already steps down the layer of
anyone who cannot keep up. The CPU encrypts every packet of every connection; four cores are
comfortable in the hundreds of viewers, and RAM is a few MB per viewer (frames in flight).

Before blaming the relay, look at what is saturated:

```sh
top -p "$(pgrep lynx-server)"      # CPU
iftop -i eth0                      # network egress
```

If the link is at its maximum, viewers are already stepping down: that is bandwidth, not the relay.

A few server-side settings help:

- **UDP buffers.** Linux gives a socket ~200 KB, a few milliseconds of traffic: the relay asks for
  8 MB receive and 4 MB send, but the kernel only grants them if the limits allow it:
  ```sh
  printf 'net.core.rmem_max=16777216\nnet.core.wmem_max=16777216\n' > /etc/sysctl.d/99-lynx.conf
  sysctl --system
  ```
- **Docker**: `--network host` (already in the examples). Behind NAT every viewer costs a conntrack
  entry and loses some performance.
- **One relay per port.** Two processes on the same port cannot listen together.
- **nginx in front only handles TCP** (if you use it): video goes straight to the relay over UDP.

## Known limits

- Streaming needs Windows and an NVIDIA or AMD GPU, or an Apple Silicon Mac (whole screen only,
  H.264 only); watching needs Chrome or Edge.
- On a Mac, an output device that also records (some USB headsets) cannot have its sound captured:
  choose another with `--audio-device`.
- The system sound is everything the streaming computer plays, voice chats included: use
  headphones.
- One publish token per server, shared by all its streamers.

More detail (all options, troubleshooting) is in the [Italian README](README.it.md).

## Contributing

Issues and pull requests are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE): use, modify and redistribute as you like. ffmpeg, bundled by `package.ps1`, keeps
its own license (GPLv3).
The viewer page includes a port of AMD FidelityFX Super Resolution 1, © 2021 Advanced Micro
Devices, Inc., under the MIT license reproduced in [static/index.html](static/index.html).
