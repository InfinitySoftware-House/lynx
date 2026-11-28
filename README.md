# Lynx

Screen sharing a bassa latenza, fino a 4K60, pensato per reti scadenti.
Uno streamma, gli altri guardano dal browser.

```
[PC streamer]  gfxcapture (GPU) ──► NVENC/AMF AV1, simulcast 3 layer ┐
               WASAPI loopback ──► Opus 10 ms ─────────────────────┤ QUIC (WebTransport)
                                                                   ▼
[lynx-server]  stanza → per ogni viewer sceglie il layer che la sua rete regge
                                                                   │ QUIC
                                                                   ▼
[browser]      WebCodecs (decodifica HW) → canvas, AudioDecoder → WebAudio
```

## Perché regge le reti brutte

- **QUIC con un frame per stream**: niente head-of-line blocking; un frame vecchio
  non blocca quelli nuovi. Controllo di congestione **BBR** (tollera la perdita casuale).
- **Simulcast**: lo streamer codifica in parallelo sulla GPU sorgente + 1080p + 720p + 480p.
  Il relay assegna a ogni viewer il layer migliore che la sua connessione sostiene.
- **Niente coda di ritardo**: se il frame più vecchio non ancora consegnato supera
  circa RTT×1,5 + 300 ms, il relay resetta i frame in volo, scende di un layer e
  riparte dal keyframe successivo. Ogni 8 s (con backoff) prova a risalire.
- **Audio** su datagram QUIC (nessuna ritrasmissione); ogni pacchetto porta anche il
  precedente, quindi una singola perdita si recupera senza ritardo.
- **AV1** per default: a parità di bitrate rende molto meglio di H.264. Su NVENC è
  codificato a **10 bit** (meno banding in cieli e ombre), preset `p7` fino a 1440p
  (`p5` sopra), multipass `qres`, AQ spaziale e temporale.
- **Cattura a eventi** (Windows Graphics Capture), non a `Sleep`: su Windows lo sleep
  arrotonda a 15,6 ms e produceva frame a coppie (scatti). Si cattura a 4× gli fps
  e si tiene al massimo un frame per slot di 1/60 s, in base all'orologio reale.
- **Cache del GOP** sul relay: chi entra vede subito l'immagine, anche a schermo fermo.

## Server (VPS Linux)

Servono un dominio e un certificato vero (es. `certbot certonly --standalone -d stream.tuodominio.it`).
Apri la porta **443 sia TCP che UDP**.

```sh
docker build -t lynx .
docker run -d --network host --env-file /root/lynx.env \
  -v /etc/letsencrypt:/etc/letsencrypt:ro lynx \
  --cert /etc/letsencrypt/live/stream.tuodominio.it/fullchain.pem \
  --key  /etc/letsencrypt/live/stream.tuodominio.it/privkey.pem
```

`lynx.env` contiene il token (`LYNX_TOKEN=...`), lo stesso incluso negli streamer: lo crea
`package.ps1` al primo avvio, va copiato sul server. È segreto.

Senza `--cert/--key` il server genera un certificato self-signed (valido 14 giorni)
e stampa l'hash da passare allo streamer: va bene solo per i test.

### Pubblicare il relay (da GitHub)

Su `lynx.francescocogliandro.com` il relay usa [deploy/relay.yaml](deploy/relay.yaml). Sul PC:
commit e `git push`. Poi:

```powershell
ssh root@100.101.219.18 /opt/lynx-repo/deploy/deploy.sh relay
```

Lo script scarica `main` e costruisce l'immagine mentre il relay vecchio continua a funzionare;
se è cambiata lo riavvia (gli stream si interrompono per qualche secondo) e controlla che
risponda. L'immagine sostituita resta come `lynx:previous`. Per tornare indietro, sul server:

```sh
docker tag lynx:previous lynx
docker compose -f /opt/lynx-repo/deploy/relay.yaml up -d --no-build
```

### Pubblicare la pagina (da GitHub)

La pagina si aggiorna senza riavviare il relay: un container a parte (`lynx-web`, nginx su
`127.0.0.1:8095`) e l'nginx del server gli passa `location = /`. Sul PC: commit e `git push`.
Poi:

```powershell
ssh root@100.101.219.18 /opt/lynx-repo/deploy/deploy.sh
```

Lo script scarica `main`, ricostruisce il container e controlla che risponda con la pagina nuova.
Per tornare indietro: `git revert`, push e di nuovo lo script.

Preparazione del server, una volta sola:

1. chiave SSH di sola lettura aggiunta al repo come *deploy key*, con alias `github-lynx`
   in `/root/.ssh/config`;
2. `git clone git@github-lynx:InfinitySoftware-House/lynx.git /opt/lynx-repo` ed esecuzione
   dello script;
3. in nginx, dentro il server di Lynx:

```nginx
location = / {
    proxy_pass http://127.0.0.1:8095;
    add_header Cache-Control "no-cache";
}
```

Quando si ricostruisce il relay con la stessa pagina, togli la regola, altrimenti copre quella
incorporata.

Banda del server: circa (somma dei bitrate dei layer guardati) × numero di viewer.

## Streamer (Windows, GPU NVIDIA o AMD)

### Exe autonomo

Sul PC che compila (Rust, Git for Windows per `xz`, `winget install Gyan.FFmpeg`):

```powershell
powershell -ExecutionPolicy Bypass -File package.ps1
```

`dist\lynx-stream.exe` (~67 MB) contiene ffmpeg: sul PC dello streamer non serve installare
altro oltre al driver della GPU. Al primo avvio scompatta ffmpeg in `%LOCALAPPDATA%\Lynx`
(qualche secondo, circa 220 MB su disco) e rimuove le copie delle versioni precedenti.
La build ffmpeg di Gyan è GPLv3: se distribuisci l'exe ad altri devi rispettare quella licenza
(testo e sorgenti di ffmpeg a disposizione).

Download pubblico: https://lynx.francescocogliandro.com/streamer-download (file
`/var/www/lynx/lynx-stream.exe` sul server, servito da nginx). Dopo ogni build va ricaricato:

```powershell
scp dist\lynx-stream.exe root@100.101.219.18:/var/www/lynx/lynx-stream.exe
```

Essendo pubblico, chiunque abbia il link ottiene anche il token: in caso di abusi cambialo
(vedi sotto) e ricarica l'exe, oppure rimuovi il blocco `streamer-download` da nginx.

Doppio clic: si apre la finestra con tutte le impostazioni, salvate in
`%APPDATA%\Lynx\streamer.json` (passcode in chiaro).

La finestra ha a sinistra l'anteprima grande e a destra il pannello con stanza, link e
impostazioni. **Vai in diretta** avvia la trasmissione; mentre sei in onda il pannello mostra il
link da condividere (copia, WhatsApp, Telegram, apri) e i dati dello stream. L'anteprima c'è solo
per webcam e schede di acquisizione; per schermi e finestre si guarda la stanza dal browser.

Il token è incluso nell'exe, uguale per tutti: chi ha l'exe può estrarlo e trasmettere sul
server. Per cambiarlo cancella `lynx.env`, riesegui `package.ps1`, aggiorna il server e
ridistribuisci l'exe.

### Da terminale

Con argomenti niente finestra. Compilato senza `package.ps1`, serve `ffmpeg` nel PATH.
Il server è fissato nel codice (`--server`, nascosto, serve solo per i test in locale).
Senza `package.ps1` il token non è incluso: passa `--token` o `LYNX_TOKEN`.

```powershell
lynx-stream --room gta6
```

### Scelta dello schermo

Con più schermi, all'avvio lo streamer li elenca e chiede quale condividere
(Invio = principale):

```
Screens:
  [0] DISPLAY1 1920x1080 at (0,0), primary
  [1] DISPLAY2 1920x1080 at (1920,-383)
Screen to share [0]:
```

`--monitor 1` sceglie senza chiedere. Se l'input non è un terminale (script, servizio)
si usa il principale. Per cambiare schermo bisogna riavviare lo streamer.

### Una sola finestra

Nella finestra dello streamer scegli **Condividi → una finestra** e selezionala dal menu.
Da terminale: `--window "parte del titolo"` (deve indicare una sola finestra).

- Si trasmette solo il contenuto della finestra: ciò che le sta sopra non si vede.
- L'audio resta quello di tutto il PC; per escluderlo togli la spunta o usa `--no-audio`.
- Ridotta a icona non produce immagini: gli spettatori vedono l'ultimo frame finché la
  riapri. Se la chiudi lo streamer si ferma.
- La dimensione trasmessa è quella all'avvio; ridimensionandola l'immagine viene adattata
  con bande nere. Per usare la nuova dimensione riavvia lo stream.
- Minimo 160x120.

### Webcam e schede di acquisizione

**Condividi → un dispositivo** trasmette direttamente una sorgente video DirectShow:
webcam, scheda di acquisizione (console, fotocamera) o videocamera virtuale. Da
terminale: `--video-device "parte del nome"`.

- Il formato è scelto in automatico: almeno 24 fps se possibile, poi la risoluzione più
  alta, fino agli FPS impostati.
- Il dispositivo si apre una volta sola: se un altro programma lo sta usando lo streamer
  si ferma. I livelli di qualità si ridimensionano sulla CPU.
- L'audio non segue il dispositivo: in **Sorgente audio** scegli il suo ingresso.
- Mentre trasmetti la finestra mostra l'anteprima (30 fps) e, con **Ascolto** attivo, senti
  l'ingresso scelto sul dispositivo di uscita predefinito di Windows. Da terminale: `--hear`.

### Sorgente audio

Di default si trasmette ciò che senti sul dispositivo predefinito di Windows. Nella
finestra dello streamer, **Sorgente audio** permette di scegliere:

- **Uscita**: tutto ciò che viene riprodotto su quel dispositivo (cuffie, casse, cavo
  virtuale);
- **Ingresso**: ciò che registra (microfono, linea, scheda di acquisizione).

Da terminale: `--audio-device "parte del nome"` (un nome inesistente stampa l'elenco).
Si usa una sola sorgente alla volta. Se il dispositivo scelto non c'è, lo streamer non
parte, invece di trasmetterne un altro. Per sentire gioco senza le voci di Discord,
manda il gioco o Discord su un'uscita diversa e scegli quella del gioco.

### Stanze e passcode

- `--password <passcode>` (o variabile `LYNX_PASSWORD`, che non resta visibile nella
  lista dei processi): chi guarda deve inserirlo. Senza, la stanza è aperta a chiunque
  ne conosca il nome.
- `--listed`: la stanza compare nell'elenco "In diretta ora" della pagina viewer, con
  numero di spettatori e indicazione del passcode. Senza, non è elencata.
- Il passcode è quello dell'ultimo streamer e resta valido mentre si riconnette (finché
  c'è almeno un viewer collegato). Se cambia, chi ha quello vecchio viene disconnesso.
- Contro i tentativi a forza bruta il relay controlla un passcode alla volta per stanza,
  con 1 s di attesa dopo ogni errore. Usate comunque un passcode non banale.

Server e streamer vanno aggiornati insieme: il protocollo non è compatibile con la
versione precedente.

### Altre opzioni
- **Bitrate massimo** (finestra) o `--max-kbps 30000`: tetto del layer a piena
  risoluzione, da 1 a 80 Mbps. "auto" lo sceglie dalla risoluzione (10 Mbps a 1080p,
  16 a 1440p, 28 in 4K). Con NVENC è VBR a qualità costante: si sale fino al tetto solo
  quando serve per restare nitidi.
- **Buffer anti-scatti** (finestra) o `--buffer-ms 150`: i viewer trattengono video e
  audio per quel tempo, così i frame in ritardo arrivano comunque in orario. Predefinito
  150 ms, massimo 1000; `0` lo spegne (minimo ritardo). Non evita i blocchi dovuti a una
  rete che non regge il bitrate. Richiede relay aggiornato.
- `--layers "source:28000,1080:10000,720:4000,480:1500"`: bitrate in kbps per layer.
  Upload necessario ≈ somma dei bitrate.
- `--codec h264`: per GPU senza encoder AV1 (+1 frame di latenza).
- `--encoder amf`: GPU AMD.
- `--fps 60`, `--gop-sec 2`, `--audio-kbps 64`, `--no-audio`.

Cattura lo schermo intero (il gioco in fullscreen senza bordi o in finestra
funziona; anche l'anteprima di una capture card per le console).

## Viewer

`https://stream.tuodominio.it/?room=gta6` su Chrome o Edge (serve WebTransport + WebCodecs):
il link apre direttamente la stanza. Il browser tiene l'audio spento finché non si clicca
sulla pagina. Se la stanza è protetta, inserisci il passcode (non finisce mai nell'URL).

In alto si scrive il nome di una stanza; a sinistra e nella pagina iniziale ci sono le stanze
pubbliche in diretta. Per quelle aperte la pagina iniziale mostra un'anteprima: entra un
istante come spettatore e decodifica un keyframe del layer più piccolo, ogni 30 s. Per quelle
con passcode non riceve alcuna immagine (solo un segnaposto sfocato). Il numero di spettatori
si vede solo per le stanze pubbliche.

Nel player: volume, qualità (Auto oppure un layer fisso), statistiche (`I`), finestrella
flottante (`P`), modalità teatro (`T`), schermo intero (`F` o doppio clic); `M` muto, frecce
su/giù per il volume. Volume e qualità vengono ricordati dal browser, e lo schermo resta
acceso mentre si guarda.

## Test in locale

```powershell
lynx-server --token test --http-port 8080
lynx-stream --server https://127.0.0.1:4433 --room test --token test --cert-hash <hash stampato dal server>
```
Poi apri `http://localhost:8080/?room=test`.

## Limiti noti

- L'audio è tutto quello che esce dalle casse dello streamer, comprese le voci di Discord:
  chi è nella stessa chiamata si risente in ritardo. Usate le cuffie e, se serve, `--no-audio`.
- Se guardi la stanza sullo stesso PC che streamma, l'audio va in loop (eco): per i test
  in locale usa `--no-audio` o abbassa a zero il volume del viewer.
- Un processo ffmpeg per layer: più sessioni di cattura nello stesso processo si
  rallentano a vicenda (misurato: 7 fps invece di 60). Lo scaling avviene nella cattura, su GPU.
- Il frame rate è variabile: se lo schermo è fermo non si inviano frame (banda zero).
- Nel cambio automatico di layer si aspetta il keyframe successivo (al massimo `--gop-sec`).
- Il pannello browser integrato dell'app Claude rallenta il disegno quando non è in primo
  piano: per giudicare la fluidità usa Chrome o Edge.
- Il tetto di bitrate è fisso per layer: l'adattamento alla rete avviene cambiando layer.
- Schermo del tutto fermo = nessun frame nuovo: l'immagine resta quella dell'ultimo frame
  codificato, finché qualcosa si muove.
