# Lynx

Self-hosted, low-latency screen sharing, up to 4K60, built for poor networks.
One person streams from Windows (or, from the terminal, a Mac), everyone else watches in the browser. The relay runs on your own
server.

[Italiano](README.it.md) · [Contributing](CONTRIBUTING.md) · [MIT license](LICENSE)

```
[streamer PC]  gfxcapture (GPU) ──► NVENC/AMF AV1, simulcast layers ┐
               WASAPI loopback ──► Opus 10 ms ──────────────────────┤ QUIC (WebTransport)
                                                                    ▼
[lynx-server]  room → picks for each viewer the layer their network can sustain
                                                                    │ QUIC
                                                                    ▼
[browser]      WebCodecs (hardware decode) → canvas, AudioDecoder → WebAudio
```

The streamer window and the viewer page are currently in Italian.

## Why it copes with bad networks

- **QUIC, one stream per frame**: no head-of-line blocking. BBR congestion control.
- **Simulcast**: source, 1080p, 720p and 480p are encoded on the GPU; the relay gives each viewer
  the best layer their connection sustains.
- **No growing delay**: late frames are dropped, the viewer steps down a layer and resumes at the
  next keyframe.
- **Audio** over QUIC datagrams, each packet also carrying the previous one.
- **AV1** by default (10-bit on NVENC), H.264 as a fallback.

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

4. In the streamer use URL `https://stream.example.com:4433` and viewer page
   `https://stream.example.com`.

### 4. Build the streamer (Windows)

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

The result is `dist\lynx-stream.exe`, a single file with ffmpeg inside. It contains no server
address and no token. The bundled ffmpeg is **GPLv3**: if you give the exe to others, you must
comply with that license (license text and ffmpeg sources available).

### Streaming from a Mac (experimental)

Only a whole screen, only from the terminal, in H.264 on the hardware encoder (VideoToolbox).
You need an Apple Silicon Mac and macOS 14.6 or later for the system sound.

Install Rust with [rustup](https://rustup.rs) and ffmpeg with Homebrew, then build and run in
the repository folder:

```sh
brew install ffmpeg
```

```sh
cargo build --release --bin lynx-stream
```

```sh
LYNX_TOKEN="<token>" target/release/lynx-stream --server https://stream.example.com:443 --room myroom
```

The first run asks for **screen recording** permission for your terminal (System Settings >
Privacy & Security): grant it, then quit and reopen the terminal. macOS also asks before
recording the system sound. The picture is sent at most 1920 pixels on its longer side, in three
layers (source, 720p, 480p). `--window` and `--video-device` work on Windows only.

### 5. Go live

Open `lynx-stream.exe`. In the **Server** section set the URL (`https://stream.example.com:443`)
and the token; leave the viewer page empty unless you use nginx. Choose a room name (and ideally a
passcode), the video and audio source, then press **Vai in diretta** (go live). Share the link,
for example `https://stream.example.com:443/?room=myroom`.

**Esporta** (export) saves the settings to a `.config` file that holds **token and passcode in
clear text**: treat it as a password.

From a terminal:

```powershell
$env:LYNX_TOKEN = "<token>"
lynx-stream --server https://stream.example.com:443 --room myroom
```

`lynx-stream --help` lists all options.

### Updating

On the server run `git pull`, then rebuild and recreate the container (step 3). On the PC run
`git pull` and `package.ps1`. Update relay and streamer together. With the nginx setup,
`deploy/deploy.sh relay` does the server part.

Server bandwidth is roughly the bitrate of the watched layer × number of viewers.

## Known limits

- Streaming needs Windows and an NVIDIA or AMD GPU, or an Apple Silicon Mac (screen only, no
  window, H.264 only); watching needs Chrome or Edge.
- On a Mac, an output device that also records (some USB headsets) cannot have its sound captured:
  choose another with `--audio-device`.
- Audio is everything the streamer PC plays, voice chats included: use headphones.
- One publish token per server, shared by all its streamers.

More detail (all options, troubleshooting) is in the [Italian README](README.it.md).

## Contributing

Issues and pull requests are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE): use, modify and redistribute as you like. ffmpeg, bundled by `package.ps1`, keeps
its own license (GPLv3).
