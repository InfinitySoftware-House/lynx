# TODO

Cose da aggiungere e migliorare. Impegno indicativo: **P** piccolo, **M** medio, **G** grande.
Tra parentesi le parti toccate (un cambio al relay richiede di riavviarlo).

## In sospeso

- [ ] **M** Qualità per bitrate su macOS: provare HEVC e misurare con VMAF a parità di bitrate.
      (streamer)
- [ ] **P** Passphrase per la chiave `lynx_deploy`. (deploy)
- [ ] **P** `deploy.sh` si ferma dopo la build: correggerlo. (deploy)

## Da fare presto

- [ ] Primo deploy del relay da GitHub (`deploy.sh relay`), a stream finito. L'immagine Docker
      nuova non è mai stata costruita.
- [ ] Provare sul sito vero: attivazione audio da link diretto, schermo intero, schermo che resta
      acceso, finestrella flottante con video in movimento.
- [ ] Audio separato: provare su Windows e su Mac microfono e audio di sistema insieme, volumi
      in diretta compresi.
- [ ] Mac: provare la cattura vera dello schermo e dell'audio di sistema (finora provato solo con
      un'immagine generata), colori e fluidità compresi. Nell'app anche i permessi, i dialoghi
      Esporta/Importa e la diretta verso il server vero.
- [ ] Confermare sulla scheda di acquisizione che il warning "Non-monotonic DTS" non ricompare.

## Da indagare

- [ ] Viewer fermo su "In attesa del primo fotogramma" con immagine immobile: visto una volta,
      non riprodotto. Ipotesi: fotogrammi arrivati prima delle informazioni sullo stream e
      scartati. (pagina)
- [ ] `audio capture error: A buffer underrun or overrun occurred` visto una volta all'avvio con
      un dispositivo a 96 kHz e 8 canali. (streamer)

## Fluidità e latenza

Misurare prima di cambiare, soprattutto il buffer.

- [x] **P** Blocco al cambio di qualità: un delta che arrivava prima del suo keyframe veniva
      scartato e il viewer lo aspettava a lungo. (relay `Room::cache` e `Fwd::on_packet`, pagina)
- [ ] **P** Saltare dopo un timeout breve il buco lasciato da un fotogramma perso per strada: oggi
      il viewer aspetta fino a 120 fotogrammi. (pagina)
- [x] **M** Non caricare i livelli che nessuno guarda. (relay, streamer)
- [ ] **M** Spegnere anche gli encoder dei livelli in pausa: oggi lavorano comunque. (streamer)
- [ ] **P** Fotogrammi scartati in silenzio quando la coda di invio è piena: il numero di sequenza
      è assegnato dopo, quindi nessuno nota il buco e l'immagine si corrompe fino al keyframe
      successivo. Segnalare lo scarto e ripartire da un keyframe. (streamer `read_layer`)
- [ ] **M** Timestamp presi all'uscita dell'encoder invece che dalla cattura: le sue irregolarità
      finiscono nella riproduzione. Usare i PTS dell'header IVF (solo AV1). (streamer `read_layer`)
- [ ] **P** Keyframe più dolci: il VBV è di 200 ms contro un buffer predefinito di 150 ms; provare
      100 ms. (streamer `encoder_args`)
- [ ] **P** Preset dell'encoder più leggero quando la GPU è occupata dal gioco (ora `auto` usa p7
      fino a 1440p). (streamer)
- [ ] **M** Audio: recuperare più di un pacchetto perso, gestire meglio i pacchetti arrivati a
      raffica e la deriva tra gli orologi dei due PC; mostrare contatori nelle statistiche.
      (pagina, streamer)
- [ ] **M** Canale per layer nel relay: oggi ogni spettatore riceve e scarta i fotogrammi degli
      altri layer (con tre o quattro layer è la maggior parte del lavoro per spettatore). Farlo
      solo se la misura mostra il relay stretto dalla CPU. (relay)
- [ ] **G** Relay che inoltra i fotogrammi a pezzi invece di aspettarli interi. (relay)

## Funzionalità

### Prima scelta

- [ ] **G** Audio senza Discord: scegliere "solo questo gioco" o "tutto tranne Discord" con la
      cattura audio per applicazione di Windows (fattibilità da verificare). Oggi chi è in
      chiamata si risente in ritardo. (streamer)
- [ ] **P** Pausa privacy: un tasto mostra una schermata di pausa mentre si scrivono password o si
      leggono messaggi. (streamer)
- [ ] **P** Avviso "sono in diretta" su Discord, con link alla stanza. (streamer o relay)
- [ ] **P** Avviso di nuova versione nello streamer, con link per scaricarla. (streamer, server)

### Chi streamma

- [ ] **M** Spettatori collegati e qualità che ricevono, visibili nello streamer. (relay, streamer)
- [ ] **P** Scorciatoia globale per avvio e stop senza uscire dal gioco. (streamer)
- [x] **P** Copiare il link di invito dalla finestra (con scorciatoie WhatsApp e Telegram). (streamer)
- [ ] **M** Registrazione su disco mentre si trasmette. (streamer)
- [ ] **M** Test di rete: misurare l'upload verso il server e consigliare il bitrate.
- [ ] **M** Salute dello stream: banda usata e fotogrammi persi, con avviso se la rete non regge.

### Chi guarda

- [ ] **M** Multivisione: due o quattro stream affiancati, audio da quello selezionato. (pagina)
- [ ] **M** Titolo e gioco sotto il player e nelle anteprime. (streamer, relay, pagina)
- [ ] **M** Salvare gli ultimi 30 secondi; da provare quanto pesa sul PC di chi guarda. (pagina)
- [ ] **M** Rivedere gli ultimi secondi e tornare in diretta. (pagina)
- [ ] **M** Anteprima sfocata vera per le stanze con passcode (ora è un segnaposto): lo streamer
      manda una miniatura già sfocata. (streamer, relay, pagina)
- [ ] **P** Riconnessione rapida dopo un riavvio del relay: avvisare i collegati prima di
      chiudersi. Oggi, con chiusura forzata, lo streamer torna dopo circa 16 s. (relay)

## Sicurezza e privacy

- [ ] **G** Cifratura end-to-end con il passcode: il relay inoltra senza poter vedere il video
      (fattibilità da verificare).
- [ ] **M** Chiavi separate e revocabili per ogni streamer. Oggi il token è uno solo per tutti.
- [ ] **P** Passcode salvato cifrato (DPAPI) invece che in chiaro in `streamer.json`. (streamer)
- [ ] **P** Limite ai tentativi di passcode per indirizzo, così chi prova a indovinare non
      rallenta gli spettatori veri. (relay)

## Progetto per altri

- [ ] **M** Server installabile con un comando, certificato automatico.
- [x] **M** Indirizzo del server scelto nello streamer. (streamer)
- [x] **P** Licenza del progetto (MIT).
- [ ] **P** Rispettare la GPLv3 di ffmpeg quando si distribuisce l'exe.
- [x] **P** README in inglese.
- [ ] **M** Prima di rendere pubblico il repo: togliere indirizzi e dominio del server, anche
      dalla cronologia.
- [ ] **P** Scegliere un altro nome: "Lynx" è già un browser.
- [ ] Far provare l'installazione a 3–5 persone prima di investirci molto.

## Automazione

- [ ] **P** Test eseguiti da GitHub Actions a ogni push.
- [ ] **M** Exe compilato e pubblicato come release da GitHub (ora si compila sul PC e si copia
      sul server).
- [ ] **P** Pubblicazione automatica della pagina: il server controlla GitHub da solo.

## Idee per dopo

Idee di prodotto, tutte senza canali. Da valutare, non ancora impegni.

### Stanze e rete

- [ ] **G** Stanze effimere: un link, la stanza vive finché c'è qualcuno.
- [ ] **G** Condivisione tra pari con WebRTC/WebTransport, con il relay solo quando gli spettatori
      crescono.
- [ ] **G** Sessioni collaborative: più schermi nella stessa stanza.
- [ ] **M** Stanze collegabili e affiancate (si lega alla multivisione).
- [ ] **G** Federazione leggera tra server Lynx.
- [ ] **G** Host che subentra se lo streamer cade.

### Qualità e banda

- [x] **M** Preset di qualità scelti dallo streamer (generico, testo/codice, gaming); con "testo/codice" i
      viewer partono con Nitido acceso. Valori da tarare con VMAF. (streamer, pagina)
- [ ] **M** Qualità a richiesta lato spettatore: risoluzione, fps, modalità Nitido.
- [ ] **M** Regione ad alta qualità scelta dallo streamer (testo, minimappa) a parità di bitrate.
- [ ] **G** Modalità testo/codice: invia delta testuali nitidi a banda quasi zero.
- [ ] **M** Upscaler ML opzionale (WebSR) per chi ha una GPU forte.

### Interazione

- [ ] **G** Controllo remoto della finestra condivisa, con permesso.
- [x] **M** Annotazioni live disegnate dagli spettatori: penna ed evidenziatore, visibili agli altri
      spettatori per pochi secondi, fuori dal video; lo streamer le disattiva dalle impostazioni
      della stanza. (pagina, relay, streamer: da aggiornare insieme)
- [ ] **P** Annotazioni: mostrarle anche nell'anteprima dello streamer, e attivarle o spegnerle
      senza riavviare la diretta. (streamer)
- [ ] **P** Passaggio dello schermo a turno con un clic.
- [ ] **G** Sandbox o app in cloud con controller a turno.
- [ ] **M** Watch party sincronizzato di un file.

### Audio, registrazione e accessibilità

- [ ] **M** Mixer audio per spettatore: sistema, microfono e musica separati.
- [ ] **M** Registrazione locale lato spettatore.
- [ ] **M** Replay degli ultimi 30 secondi per lo spettatore, senza registrazione sul server (vedi
      anche "Salvare gli ultimi 30 secondi").
- [ ] **G** Sottotitoli e traduzione live locali nel browser (Whisper WebGPU).

## Limiti accettati per ora

Annotati nel codice con `shortcut:`.

- Ascolto diretto: gli orologi dei due dispositivi audio non sono allineati, raro clic.
- Anteprima nello streamer a 30 fps.
- H.264: un fotogramma di latenza in più rispetto ad AV1.
- Certificato self-signed (solo test): vale 14 giorni.
- Spettatori solo su Chrome o Edge; streamer su Windows con GPU NVIDIA o AMD, oppure su Mac
  (solo schermo, al massimo 1920 pixel di lato).
