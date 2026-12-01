# Guida alla pubblicazione di Lynx

Come mettere online il sito, il relay e i file da scaricare (`.exe` per Windows, `.zip` per macOS).
Segnaposto usati qui (per `<utente>` si intende `root`, vedi sotto): `<dominio>` (es. `lynx.example.com`), `<server>` (la VPS), `<utente>` (utente di login sulla VPS).
Password, token e chiavi non vanno mai scritti nel repository né in questa guida.

## Accesso al server (SSH)

La VPS si raggiunge con l'indirizzo Tailscale `100.101.219.18` (serve Tailscale attivo sul proprio computer), con utente `root`:

```sh
ssh -i ~/.ssh/lynx_deploy root@100.101.219.18
```

- La chiave è `~/.ssh/lynx_deploy`, creata per Lynx; sul Mac c'è anche una voce `StartUpBusiness-1` in `~/.ssh/config`. Funzionano pure altre chiavi create per altri progetti sulla stessa VPS; le chiavi di default (`id_ed25519`, `id_rsa`) non sono autorizzate.
- La chiave privata non si condivide né si copia nel repository: per dare accesso a un'altra persona o macchina si aggiunge la **sua chiave pubblica** in `/root/.ssh/authorized_keys` sul server.
- Le chiavi autorizzate danno accesso root e non hanno passphrase, e il server accetta ancora l'accesso con password: conviene togliere dalle `authorized_keys` quelle che non servono più e, appena possibile, disattivare la password (`PasswordAuthentication no` in `sshd_config`, poi ricaricare sshd tenendo aperta una seconda sessione per sicurezza).

## Come è organizzato il server

| Cosa | Dove | Note |
| --- | --- | --- |
| Sito di presentazione (`/`) e pagina `/watch` | container `lynx-web` (nginx), solo su `127.0.0.1:8095` | `deploy/compose.yaml` |
| Relay (stream, `/config`, `/rooms`, WebTransport) | container `lynx`, rete host, porta 4433 TCP+UDP | `deploy/relay.yaml` |
| nginx dell'host (porte 80/443) | `/etc/nginx/conf.d/<dominio>.conf` | **non è nel repository**, si modifica a mano |
| File da scaricare | `/var/www/lynx/lynx-studio.exe`, `/var/www/lynx/lynx-studio-macos.zip` | serviti dall'nginx dell'host |
| Password di `/watch` | `/root/lynx-watch.htpasswd` | montato nel container; non è nel repository |
| Token e variabili del relay | `/root/lynx.env`, `deploy/.env` (`LYNX_DOMAIN`) | non nel repository |

L'nginx dell'host manda `/` e `/watch` al container web (`127.0.0.1:8095`), `/lynx-studio.exe` (e `/streamer-download`, che porta allo stesso exe) e `/lynx-studio-macos.zip` ai file in `/var/www/lynx/`, il resto al relay su `:4433`.

## 1. Pubblicare il sito (e la pagina /watch)

Non tocca il relay: le dirette in corso **non** si interrompono.

```sh
ssh <utente>@<server>
cd <cartella del repository>          # il clone di lynx sul server
# Prima di cominciare, tieni un'immagine a cui tornare:
docker tag lynx-web:latest lynx-web:before-<descrizione>   # es. before-hero-colors
./deploy/deploy.sh web
```

`deploy.sh web` fa `git pull --ff-only` su `main`, ricostruisce il container e controlla da solo:
`/watch` risponde 401 (chiede la password), `/` contiene `<title>`, `/?room=x` rimanda a `/watch?room=x`, `/?lang=en` serve l'inglese. Se un controllo fallisce, lo script esce con errore.

- Il nome del prodotto mostrato nella pagina è l'argomento `APP_NAME` in `deploy/compose.yaml`.
- Le due lingue (it/en) sono generate da `site/render.sh` durante la build: non servono passaggi in più.

### Password di /watch

`/watch` usa la basic auth con un file htpasswd creato **sul server**, a mano, dal proprietario:

```sh
htpasswd -c /root/lynx-watch.htpasswd <nome-utente-condiviso>
# senza htpasswd:  printf '<nome-utente-condiviso>:%s\n' "$(openssl passwd -apr1)" > /root/lynx-watch.htpasswd
```

Se il file manca o è vuoto, `/watch` risponde 500 (si chiude invece di restare aperto). Per cambiare password basta rigenerare il file, senza ricostruire nulla: ricarica con `docker restart lynx-web` se serve.
La password protegge solo `/watch` del sito: il relay su `:4433` serve ancora il visualizzatore, quindi le stanze riservate vanno protette con il **passcode** della stanza.

### Rollback del sito

```sh
docker tag lynx-web:before-<descrizione> lynx-web:latest
docker compose -f deploy/compose.yaml up -d --no-build
```

## 2. Pubblicare il relay

**Attenzione: riavvia il relay e interrompe per un momento tutte le dirette.** Farlo solo a dirette ferme, oppure quando il codice del relay è davvero cambiato (modifiche a `src/bin/lynx-server.rs`, alla pagina `static/index.html` che il relay incorpora, o alle dipendenze). I ritocchi al sito (`site/`) non lo richiedono.

```sh
./deploy/deploy.sh relay
```

Costruisce la nuova immagine mentre il relay vecchio continua a servire, poi lo sostituisce. L'immagine sostituita viene salvata come `lynx:previous`. Alla fine controlla `https://127.0.0.1:4433/config`.

Rollback del relay (interrompe di nuovo le dirette):

```sh
docker tag lynx:previous lynx:latest
docker compose -f deploy/relay.yaml up -d
```

Prerequisiti: certificato Let's Encrypt del dominio (`certbot certonly --nginx -d <dominio> --deploy-hook "docker restart lynx"`), `LYNX_DOMAIN` in `deploy/.env`, `LYNX_TOKEN` in `/root/lynx.env`.

## 3. Costruire e pubblicare Lynx Studio per Windows (`.exe`)

Su un PC Windows con Rust e un `ffmpeg` **statico** nel PATH (con il filtro `gfxcapture`) e Git for Windows (serve `xz`):

```powershell
.\package.ps1            # oppure: .\package.ps1 -Ffmpeg C:\percorso\ffmpeg.exe
```

Risultato: `dist\lynx-studio.exe`, un file unico con ffmpeg dentro. Lo script toglie dall'eseguibile i percorsi del PC di build (nome utente, cartelle del progetto).

Controllo dei percorsi personali prima di pubblicare (non deve stampare nulla):

```sh
grep -a -c -i -e '<nome-utente-del-pc>' -e 'C:\\Users' dist/lynx-studio.exe
```

Carica sul server:

```sh
scp dist/lynx-studio.exe <utente>@<server>:/var/www/lynx/lynx-studio.exe.new
ssh <utente>@<server> 'cd /var/www/lynx && cp -p lynx-studio.exe lynx-studio.exe.bak && mv lynx-studio.exe.new lynx-studio.exe && chmod 644 lynx-studio.exe'
```

Rollback: `mv lynx-studio.exe.bak lynx-studio.exe`.

## 4. Costruire e pubblicare Lynx Studio per macOS (`.zip`)

Su un Mac con Rust e `ffmpeg` (es. Homebrew, con `h264_videotoolbox`, `libopus` e `avfoundation`):

```sh
./package.sh             # oppure: ./package.sh /percorso/ffmpeg
```

Crea `dist/Lynx Studio.app` e `dist/Lynx-Studio-macOS.zip`. Lo script:

- rifiuta ffmpeg "nonfree" (non ridistribuibile);
- copia nell'app le librerie di ffmpeg e verifica che non carichi nulla da fuori (`otool -L`);
- toglie i percorsi del Mac di build dal binario;
- firma ad hoc; per firmare con il certificato Developer ID: `SIGN_IDENTITY="Developer ID Application: …" ./package.sh` (la notarizzazione non è automatizzata: senza, macOS mostra l'avviso di app non verificata al primo avvio).

**Licenza di ffmpeg (GPLv3).** L'app distribuisce ffmpeg e le sue librerie: lo zip deve contenere la licenza e l'indicazione del codice sorgente. `package.sh` mette in `Contents/Resources/Licenses/` il testo GPLv3 (`ffmpeg-GPL-3.0.txt`), il file `ffmpeg-SOURCE.txt` (versione, configurazione, pacchetti Homebrew e dove trovare i sorgenti) e le ricette Homebrew. Prima di pubblicare, controlla che ci siano:

```sh
unzip -l dist/Lynx-Studio-macOS.zip | grep -i -e GPL -e SOURCE
```

Controllo dei percorsi personali (non deve stampare nulla):

```sh
unzip -q dist/Lynx-Studio-macOS.zip -d /tmp/lynx-check
grep -r -a -l -e "$HOME" -e '/Users/' /tmp/lynx-check || echo pulito
rm -rf /tmp/lynx-check
```

Carica sul server, come per l'exe:

```sh
scp dist/Lynx-Studio-macOS.zip <utente>@<server>:/var/www/lynx/lynx-studio-macos.zip.new
ssh <utente>@<server> 'cd /var/www/lynx && cp -p lynx-studio-macos.zip lynx-studio-macos.zip.bak && mv lynx-studio-macos.zip.new lynx-studio-macos.zip && chmod 644 lynx-studio-macos.zip'
```

L'nginx dell'host deve avere una regola per `/lynx-studio-macos.zip` (es. `location = /lynx-studio-macos.zip { alias /var/www/lynx/lynx-studio-macos.zip; }`). Dopo ogni modifica all'nginx: `cp` della config in un `.bak`, poi `nginx -t && systemctl reload nginx`. Il reload non interrompe le dirette.

## 5. Verifiche da fuori dopo ogni rilascio

```sh
D=https://<dominio>
curl -s -o /dev/null -w '/ %{http_code}\n'            $D/
curl -s $D/?lang=en | grep -o '<html lang="en"'
curl -s -o /dev/null -w '%{http_code} %{redirect_url}\n' "$D/?room=x"   # 302 → /watch?room=x
curl -s -o /dev/null -w '/watch senza password %{http_code}\n' $D/watch  # 401
curl -s -o /dev/null -w '/config %{http_code}\n'      $D/config
curl -s -o /dev/null -w '/rooms %{http_code}\n'       $D/rooms
curl -sI $D/lynx-studio.exe        | head -1         # 200
curl -sI $D/lynx-studio-macos.zip  | head -1         # 200
```

Con la password (la inserisce chi la conosce, **non** va salvata): `curl -u <utente>:<password> -o /dev/null -w '%{http_code}\n' $D/watch` deve dare 200.

## 6. Quando serve riavviare il relay

| Cambia… | Serve `deploy.sh relay`? |
| --- | --- |
| `site/` (presentazione), `deploy/nginx.conf`, stile, testi | No, solo `deploy.sh web` |
| `static/index.html` (visualizzatore) | `deploy.sh web` aggiorna `/watch`; il relay serve ancora la copia vecchia su `:4433` finché non viene ricostruito |
| `src/` del relay, `Cargo.toml`, `Dockerfile` | Sì (interrompe le dirette) |
| File scaricabili `.exe` / `.zip` | No, si copiano in `/var/www/lynx/` |
| nginx dell'host | No, `nginx -t && systemctl reload nginx` |

## Problemi già incontrati

- **`deploy.sh web` falliva anche a pubblicazione riuscita**: il controllo del redirect si aspettava un URL relativo, ma `curl` mostra quello assoluto. Corretto leggendo l'intestazione `Location`. Se rilanciando lo script con una versione vecchia dà errore, aggiorna prima il repository.
- **Docker non trova l'immagine in uso** quando si prova a salvarla con `docker tag` per il rollback: si risolve etichettando un'immagine equivalente (stesso contenuto verificato con i file serviti) con `lynx-web:before-<descrizione>`.
- **`/watch` risponde 500**: manca `/root/lynx-watch.htpasswd` o è vuoto. Crealo (vedi sopra).
- **Permessi dei file scaricabili**: i file in `/var/www/lynx/` devono essere leggibili dall'nginx (`chmod 644`, cartella `755`), altrimenti il download dà 403.
- **Percorsi personali nei binari**: senza `--remap-path-prefix` l'exe/app conterrebbe nome utente e cartelle del PC di build; `package.ps1` e `package.sh` lo fanno già, ma controlla comunque con i `grep` sopra.
- **Pagina `:4433` ancora vecchia**: il relay incorpora il visualizzatore; dopo aver cambiato `static/index.html` la copia su `:4433` resta quella vecchia (e senza password) fino al prossimo `deploy.sh relay`.
