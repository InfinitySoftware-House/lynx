# Lynx

Screen sharing a bassa latenza, fino a 4K60, pensato per reti scadenti.
Uno streamma, gli altri guardano dal browser. Open source e self-hosted: il relay gira sul
tuo server.

[English](README.md) · [Come contribuire](CONTRIBUTING.md) · [Licenza MIT](LICENSE)

```
[Lynx Studio]  gfxcapture (GPU) ──► NVENC/AMF AV1, simulcast 3 layer ┐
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
- **Un solo invio**: lo streamer manda ogni layer una volta sola, qualunque sia il numero di
  spettatori. Il relay è un SFU: inoltra ogni frame così come lo riceve, senza ricodificare.
- **Solo ciò che si guarda**: cinque secondi dopo che un layer resta senza spettatori, lo
  streamer smette di inviarlo. Il più piccolo parte sempre, così chi entra vede subito
  l'immagine.
- **Audio** su datagram QUIC (nessuna ritrasmissione); ogni pacchetto porta anche il
  precedente, quindi una singola perdita si recupera senza ritardo.
- **AV1** per default: a parità di bitrate rende molto meglio di H.264. Su NVENC è
  codificato a **10 bit** (meno banding in cieli e ombre), preset `p7` fino a 1440p
  (`p5` sopra), multipass `qres`, AQ spaziale e temporale.
- **Cattura a eventi** (Windows Graphics Capture), non a `Sleep`: su Windows lo sleep
  arrotonda a 15,6 ms e produceva frame a coppie (scatti). Si cattura a 4× gli fps
  e si tiene al massimo un frame per slot di 1/60 s, in base all'orologio reale.
- **Cache del GOP** sul relay: chi entra vede subito l'immagine, anche a schermo fermo.

## Tutorial: configurare tutto da zero

Alla fine avrai il relay su un tuo server, Lynx Studio sul PC Windows e un link da mandare a
chi guarda. Sostituisci ovunque `stream.tuodominio.it` con il tuo dominio.

### Cosa serve

- un server Linux con IP pubblico (gli esempi usano Debian o Ubuntu, da `root`);
- un dominio, con un record DNS `A` (ed eventualmente `AAAA`) che punta al server;
- un PC Windows con GPU NVIDIA o AMD per trasmettere;
- Chrome o Edge per guardare.

### 1. Prepara il server

Apri nel firewall (anche in quello del provider) le porte **80/TCP** (solo per il certificato),
**443/TCP** (la pagina) e **443/UDP** (video e audio). Senza la 443 UDP la pagina si apre ma
lo stream non arriva.

Installa Docker, certbot e git:

```sh
curl -fsSL https://get.docker.com | sh
apt install -y certbot git
```

### 2. Ottieni il certificato

La porta 80 deve essere libera (se sul server c'è già un sito, vedi
[Server che ha già nginx](#server-che-ha-già-nginx)).

```sh
certbot certonly --standalone -d stream.tuodominio.it --deploy-hook "docker restart lynx"
```

`--deploy-hook` riavvia il relay a ogni rinnovo, così carica il certificato nuovo.

### 3. Crea il token

Il token è la password che autorizza a **trasmettere**. Non serve per guardare.

```sh
(umask 077; echo "LYNX_TOKEN=$(openssl rand -hex 24)" > /root/lynx.env)
cat /root/lynx.env
```

Copia il valore dopo `=`: servirà in Lynx Studio. Usa solo lettere, numeri, `-` e `_`.

### 4. Avvia il relay

Clona questo repository e avvia:

```sh
git clone https://github.com/InfinitySoftware-House/lynx.git
cd lynx
docker build -t lynx .
docker run -d --name lynx --restart unless-stopped --network host \
  --env-file /root/lynx.env -v /etc/letsencrypt:/etc/letsencrypt:ro lynx \
  --cert /etc/letsencrypt/live/stream.tuodominio.it/fullchain.pem \
  --key  /etc/letsencrypt/live/stream.tuodominio.it/privkey.pem
```

La prima compilazione richiede alcuni minuti. Controlla:

```sh
docker logs lynx
curl https://stream.tuodominio.it/config
```

Il secondo comando deve rispondere con `"port":443`.

### 5. Prepara Lynx Studio (PC Windows)

Aggiorna il driver della GPU, poi installa gli strumenti di compilazione:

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

Chiudi e riapri il terminale, clona il repository e dalla sua cartella esegui:

```powershell
powershell -ExecutionPolicy Bypass -File package.ps1
```

Il risultato è `dist\lynx-studio.exe`: contiene ffmpeg e basta copiarlo sul PC che trasmette.
Non contiene indirizzo né token.

### 6. Configura Lynx Studio

Apri `lynx-studio.exe` con un doppio clic. Il pannello a destra ha quattro sezioni: **Stanza**,
**Video**, **Audio** e **Server**. In **Server**:

| Campo | Cosa scrivere |
|---|---|
| URL | `https://stream.tuodominio.it:443` |
| Token | il valore copiato al passo 3 |
| Pagina per chi guarda | vuoto (serve solo [con nginx](#server-che-ha-già-nginx)) |

Poi, nelle altre sezioni:

1. **Stanza**: un nome (lettere, numeri, `-`, `_`) e, consigliato, un passcode per chi guarda.
2. **Video**, Sorgente video: schermo, finestra oppure dispositivo (webcam, scheda di acquisizione).
3. **Audio**, Audio di sistema: lascia quello predefinito di Windows o scegli un altro ingresso o
   uscita. **Microfono** (spento di default) aggiunge la tua voce. Ognuno ha il suo volume.
4. **Video**, Qualità: parti con bitrate `auto`. Lynx Studio invia solo i livelli guardati più
   il più piccolo; nel caso peggiore, la somma di tutti: a 1080p quasi 16 Mbps. Con una linea più
   lenta abbassa il bitrate massimo e riduci i **Layer** nelle impostazioni avanzate, per esempio
   `source:5000,480:1200`.
5. GPU AMD: in **Video**, Impostazioni avanzate, scegli encoder `amf`. GPU senza encoder AV1: codec
   `h264`.

Premi **Vai in diretta**. Lo stato in alto diventa **In diretta** quando il relay accetta la
connessione. La finestra è in italiano; per l'inglese scegli **English** in alto a destra (la scelta
viene ricordata).

La finestra mostra ciò che stai per mandare e, in diretta, ciò che mandi. **Nascondi
anteprima** (o la spunta in **Video**) la nasconde; se è nascosta quando vai in diretta non
viene proprio prodotta, e il computer lavora un po' di meno.

### 7. Condividi e guarda

Usa **Copia link** (o WhatsApp, Telegram) e manda il link, per esempio
`https://stream.tuodominio.it:443/?room=gta6`. Chi guarda lo apre in Chrome o Edge, inserisce
il passcode se c'è e clicca sulla pagina per attivare l'audio. Prova da un altro dispositivo,
meglio se su un'altra rete.

### 8. Salva o passa la configurazione

**Esporta…** crea un file `.config` con tutte le impostazioni; su un altro PC basta
**Importa…**. Il file contiene **token e passcode in chiaro**: passalo solo a chi deve poter
trasmettere, con un canale privato, e non metterlo nel repository (`*.config` è già escluso da
git). Se non vuoi dare il tuo passcode, svuota il campo prima di esportare.

### Server che ha già nginx

Se le porte 80 e 443 sono occupate da nginx, il relay usa la **4433**: nginx serve la pagina
sulla 443, video e audio vanno direttamente al relay. Apri la **4433/UDP**.

1. Certificato: `certbot certonly --nginx -d stream.tuodominio.it --deploy-hook "docker restart lynx"`.
2. Dalla cartella del repository: `cp deploy/.env.example deploy/.env`, scrivi il tuo dominio
   in `deploy/.env`, poi `docker compose -f deploy/relay.yaml up -d --build`.
3. Nel blocco `server` di nginx per quel dominio (con `listen 443 ssl` e lo stesso
   certificato) aggiungi, poi ricarica con `nginx -t && systemctl reload nginx`:

   ```nginx
   location / {
       proxy_pass https://127.0.0.1:4433;
   }
   ```

4. In Lynx Studio: URL `https://stream.tuodominio.it:4433`, Pagina per chi guarda
   `https://stream.tuodominio.it`.

### Aggiornare

Sul server, nella cartella del repository (con nginx basta
`git pull` e il comando `docker compose` del punto 2):

```sh
git pull
docker build -t lynx .
docker rm -f lynx
# poi di nuovo il comando "docker run" del passo 4
```

Sul PC: `git pull` e `package.ps1`. Relay, pagina e Lynx Studio vanno aggiornati insieme.

Per **cambiare il token** (per esempio se è finito in mani sbagliate): ricrea `lynx.env`,
ricrea il container (`docker restart` non rilegge il file: `docker rm -f lynx` e `docker run`,
oppure `docker compose -f deploy/relay.yaml up -d --force-recreate`) e scrivi il nuovo valore
negli streamer.

### Se qualcosa non va

I messaggi di Lynx Studio si leggono con l'icona a fumetto, accanto al tasto di avvio: diventa rossa se
qualcosa è andato storto. In diretta, i badge sull'anteprima mostrano le qualità in invio.

| Sintomo | Cosa controllare |
|---|---|
| **Vai in diretta** è spento | il testo sopra il tasto dice quale campo manca o è sbagliato |
| `connect failed` ripetuto | URL e porta, DNS, porta UDP aperta, certificato valido, token uguale a quello del server (`docker logs lynx` segnala `bad token`) |
| La pagina si apre ma non arriva il video | porta UDP chiusa nel firewall, oppure rete di chi guarda che blocca UDP |
| Lynx Studio ferma subito la diretta | apri i messaggi: encoder non adatto alla GPU, codec AV1 non supportato, dispositivo già in uso |
| Video a scatti | upload insufficiente: abbassa bitrate e layer, o aumenta il buffer anti-scatti |
| Eco | usa le cuffie; non guardare la stanza sullo stesso PC che trasmette |

## Server (VPS Linux)

`lynx.env` contiene il token (`LYNX_TOKEN=...`) che gli streamer devono presentare. È segreto.

Senza `--cert/--key` il server genera un certificato self-signed (valido 14 giorni)
e stampa l'hash da passare allo streamer: va bene solo per i test.

### Script di aggiornamento (installazione con nginx)

`deploy/deploy.sh relay`, eseguito sul server, scarica il ramo corrente e costruisce l'immagine
mentre il relay vecchio continua a funzionare; se è cambiata lo riavvia (gli stream si
interrompono per qualche secondo) e controlla che risponda. L'immagine sostituita resta come
`lynx:previous`. Per tornare indietro:

```sh
docker tag lynx:previous lynx
docker compose -f deploy/relay.yaml up -d --no-build
```

### Aggiornare solo la pagina (facoltativo)

La pagina si può aggiornare senza riavviare il relay: un container a parte (`lynx-web`, nginx su
`127.0.0.1:8095`) e l'nginx del server gli passa `location = /`:

```nginx
location = / {
    proxy_pass http://127.0.0.1:8095;
    add_header Cache-Control "no-cache";
}
```

Poi `deploy/deploy.sh` sul server. Quando si ricostruisce il relay con la stessa pagina, togli la
regola, altrimenti copre quella incorporata.

Banda del server: circa (somma dei bitrate dei layer guardati) × numero di viewer.

### Quanti spettatori regge

Il relay è un SFU: manda ogni fotogramma una volta per spettatore, quindi il limite è quasi sempre
la **banda in uscita**, cioè (bitrate del layer che ognuno guarda) × (numero di spettatori). Con
1 Gbps sono circa 250 spettatori a 4 Mbps, o 500 a 2 Mbps: la pagina abbassa da sola il layer di
chi non regge. Il processore cifra ogni pacchetto di ogni connessione; quattro core stanno comodi
nelle centinaia di spettatori, e la RAM è qualche MB per spettatore (i fotogrammi in volo).

Prima di dare la colpa al relay, guarda dove si satura:

```sh
top -p "$(pgrep lynx-server)"      # CPU
iftop -i eth0                      # uscita di rete
```

Se la rete è al massimo, gli spettatori stanno già scendendo di layer: è la banda, non il relay.

Alcune regolazioni lato server aiutano:

- **Buffer UDP.** Linux dà a un socket ~200 KB, pochi millisecondi di traffico: il relay ne chiede
  8 MB in ricezione e 4 MB in trasmissione, ma il kernel li concede solo se i limiti lo permettono:
  ```sh
  printf 'net.core.rmem_max=16777216\nnet.core.wmem_max=16777216\n' > /etc/sysctl.d/99-lynx.conf
  sysctl --system
  ```
- **Docker**: `--network host` (già negli esempi). Con la NAT ogni spettatore costa una voce di
  conntrack e si perde un po' di prestazioni.
- **Un solo relay per porta.** Due processi sulla stessa porta non possono ascoltare insieme.
- **nginx davanti serve solo al TCP** (se lo usi): il video va dritto al relay in UDP.

## Lynx Studio (Windows, GPU NVIDIA o AMD)

### Exe autonomo

Sul PC che compila (Rust, Git for Windows per `xz`, `winget install Gyan.FFmpeg`):

```powershell
powershell -ExecutionPolicy Bypass -File package.ps1
```

`dist\lynx-studio.exe` (~67 MB) contiene ffmpeg: sul PC dello streamer non serve installare
altro oltre al driver della GPU. Al primo avvio scompatta ffmpeg in `%LOCALAPPDATA%\Lynx`
(qualche secondo, circa 220 MB su disco) e rimuove le copie delle versioni precedenti.
La build ffmpeg di Gyan è GPLv3: se distribuisci l'exe ad altri devi rispettare quella licenza
(testo e sorgenti di ffmpeg a disposizione).

L'exe non contiene né l'indirizzo del server né il token: chi trasmette li scrive nella
finestra o importa un file `.config`.

Doppio clic: si apre la finestra con tutte le impostazioni, salvate in
`%APPDATA%\Lynx\streamer.json` (passcode e token in chiaro).

La finestra ha a sinistra l'anteprima grande e a destra il pannello con stanza, link e
impostazioni. **Vai in diretta** avvia la trasmissione; mentre sei in onda il pannello mostra il
link da condividere (copia, WhatsApp, Telegram, apri) e i dati dello stream. L'anteprima
mostra schermo, finestra o dispositivo condiviso (30 fps).
L'anteprima va a schermo intero con il suo pulsante, con `F` o con un doppio clic; `Esc` per
uscire.

Nella sezione **Server** vanno scritti l'URL del relay (`https://nome:porta`) e il suo token.
**Pagina per chi guarda** serve solo se la pagina è a un altro indirizzo (per esempio dietro
nginx sulla 443): è quello usato nel link da condividere. Il certificato deve essere valido.

**Esporta** salva le impostazioni in un file `.config` (passcode e token in chiaro: trattalo
come una password), **Importa** le rilegge. Il percorso di ffmpeg non viene importato.

Per cambiare il token modifica `lynx.env` sul server, riavvia il relay e ridai agli streamer il
nuovo valore.

### Da terminale

Con argomenti niente finestra. Compilato senza `package.ps1`, serve `ffmpeg` nel PATH.
Servono `--server` e il token (`--token` o la variabile `LYNX_TOKEN`).

```powershell
$env:LYNX_TOKEN = "<token>"
lynx-studio --server https://stream.tuodominio.it:4433 --room gta6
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

Nella finestra di Lynx Studio scegli **Condividi → una finestra** e selezionala dal menu.
Da terminale: `--window "parte del titolo"` (deve indicare una sola finestra).

- Si trasmette solo il contenuto della finestra: ciò che le sta sopra non si vede.
- L'audio di sistema resta quello di tutto il PC; per escluderlo togli la spunta o usa
  `--no-audio`. Per tenere fuori solo Discord, vedi **Escludi Discord dall'audio**.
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
- L'audio non segue il dispositivo: in **Audio di sistema** scegli il suo ingresso.
- Mentre trasmetti la finestra mostra l'anteprima (30 fps) e, con **Ascolto** attivo, senti
  l'ingresso scelto sul dispositivo di uscita predefinito di Windows. Da terminale: `--hear`.

### Audio di sistema e microfono

Sono due tracce separate, ognuna con la sua sorgente e il suo volume (da 0 a 200%), regolabile
anche durante la diretta. La pagina di chi guarda le mescola: va aggiornata insieme a Lynx
Studio.

**Audio di sistema** (acceso di default) è ciò che senti sul dispositivo predefinito. Con
**Escludi Discord dall'audio** (Windows 10 versione 2004 o successivo, solo con il dispositivo
predefinito; da terminale `--exclude-discord`) Discord non finisce nello stream ma tu lo senti
ancora. Segue Discord anche se lo apri o lo chiudi in diretta ed esclude i programmi che avvia.
Se sono aperte più versioni di Discord (normale, PTB, Canary) ne viene esclusa una sola. Su Mac
non è disponibile. In
**Sorgente** puoi scegliere:

- **Uscita**: tutto ciò che viene riprodotto su quel dispositivo (cuffie, casse, cavo
  virtuale);
- **Ingresso**: ciò che registra, per esempio una scheda di acquisizione.

**Microfono** (spento di default) usa il dispositivo di registrazione predefinito o quello
scelto in **Sorgente**. Usate le cuffie, altrimenti il microfono riprende le casse.

Da terminale: `--audio-device "parte del nome"`, `--mic` oppure `--mic-device "parte del nome"`
(un nome inesistente stampa l'elenco), `--audio-volume 80`, `--mic-volume 150`; `--no-audio`
toglie solo l'audio di sistema. Se un dispositivo scelto non c'è, la diretta non parte, invece
di trasmetterne un altro. `--audio-kbps` vale per ciascuna traccia. Per sentire gioco senza le
voci di Discord, manda il gioco o Discord su un'uscita diversa e scegli quella del gioco.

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
  Upload massimo ≈ somma dei bitrate; i livelli che nessuno guarda non vengono inviati (il più
  piccolo sì).
- `--codec h264`: per GPU senza encoder AV1 (+1 frame di latenza).
- `--encoder amf`: GPU AMD.
- `--fps 60`, `--gop-sec 2`, `--audio-kbps 64`, `--no-audio`.

Cattura lo schermo intero (il gioco in fullscreen senza bordi o in finestra
funziona; anche l'anteprima di una capture card per le console).

## Lynx Studio su Mac (sperimentale)

Solo uno schermo intero, in H.264 sull'encoder hardware (VideoToolbox). Serve un Mac con Apple
Silicon e, per l'audio di sistema, macOS 14.6 o successivo.

Sul Mac che compila installa Rust con [rustup](https://rustup.rs), poi nella cartella del
progetto:

```sh
brew install ffmpeg
./package.sh
```

Il risultato è `dist/Lynx Studio.app` (con lo zip accanto): contiene ffmpeg, si apre con un
doppio clic e si configura come su Windows. Se la dai ad altri:

- funziona dalla versione di macOS delle librerie incluse in poi (lo script la stampa): Homebrew
  compila per versioni recenti. Con `./package.sh /percorso/ffmpeg` se ne include un altro;
- è firmata «ad hoc»: macOS chiede di confermarla in Impostazioni di Sistema > Privacy e
  sicurezza, e richiede di nuovo i permessi a ogni nuova compilazione. Con
  `SIGN_IDENTITY="Developer ID Application: …" ./package.sh` la firmi col tuo certificato; lo
  script non la notarizza;
- ffmpeg incluso è **GPLv3**, come su Windows.

Al primo avvio della diretta concedi il permesso di **registrazione dello schermo**
(Impostazioni di Sistema > Privacy e sicurezza), poi chiudi e riapri l'app; macOS chiede conferma
anche per registrare l'audio di sistema e, se lo attivi, il microfono.

- L'immagine parte con il lato lungo di al massimo 1920 pixel, in tre layer (sorgente, 720p,
  480p): lo scaling avviene sulla CPU e un M1 Pro non regge 60 fps con layer più grandi.
- Finestre e dispositivi video si condividono solo da Windows.
- Un dispositivo di uscita che registra anche (alcune cuffie USB) non si può catturare: scegline
  un altro come sorgente audio.
- Le impostazioni sono in `~/Library/Application Support/Lynx/streamer.json`.
- Da terminale: `cargo build --release --bin lynx-stream`, poi le stesse opzioni di Windows
  (`--monitor N`, 0 = principale). Serve `ffmpeg` installato e i permessi vanno al terminale.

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
su/giù per il volume. Se lo streamer ha il microfono acceso compare il **mixer** (`X`): volume
dell'audio di sistema e del microfono, indipendenti (da 0 a 200%). Volume, mixer e qualità vengono
ricordati dal browser, e lo schermo resta acceso mentre si guarda.

**Nitido** (o `U`) accende AMD FidelityFX Super Resolution 1: quando il video è mostrato più grande
di come arriva, la pagina lo ingrandisce e lo rende più nitido sulla GPU di chi guarda, con un
cursore per la nitidezza, da nulla al massimo (disattivato quando il video non è ingrandito). È
spento di default perché usa GPU e batteria; la scelta viene ricordata. Senza WebGL 2 con
accelerazione hardware resta il video normale, e anche la finestrella flottante mostra il video
normale.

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

## Contribuire e licenza

Segnalazioni e pull request sono benvenute: vedi [CONTRIBUTING.md](CONTRIBUTING.md).
Il codice è distribuito con [licenza MIT](LICENSE): usalo, modificalo e ridistribuiscilo come
preferisci. ffmpeg, incluso nell'exe creato da `package.ps1`, mantiene la sua licenza (GPLv3).
La pagina per chi guarda include un adattamento di AMD FidelityFX Super Resolution 1,
© 2021 Advanced Micro Devices, Inc., con la licenza MIT riportata in
[static/index.html](static/index.html).
