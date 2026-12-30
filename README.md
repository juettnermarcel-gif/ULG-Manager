<div align="center">
  <img src="frontend/logo.png" alt="ULG Manager Logo" width="110" />
  <h1>ULG Manager</h1>
  <p><strong>Ultra-Light Gameserver Manager – moderne Dark-Glass Web-GUI als einzelne Rust-Binary</strong></p>

  <p>
    <img src="https://img.shields.io/badge/Rust-Single%20Binary%20(~2.4%20MB)-orange?style=flat-square&logo=rust" alt="Rust Single Binary" />
    <img src="https://img.shields.io/badge/RAM-~4.5%20MB%20Idle-22c55e?style=flat-square" alt="RAM Footprint" />
    <img src="https://img.shields.io/badge/OS-Debian%20%7C%20Ubuntu%20%7C%20RPi%20OS-3b82f6?style=flat-square&logo=debian" alt="Supported OS" />
    <img src="https://img.shields.io/badge/Arch-x86__64%20%7C%20ARM64-8b5cf6?style=flat-square" alt="Architectures" />
    <img src="https://img.shields.io/badge/Dependencies-Kein%20Docker%20%7C%20Kein%20Node.js%20%7C%20Keine%20DB-06b6d4?style=flat-square" alt="Zero Dependencies" />
  </p>

  <p>
    <a href="#features">Features</a> •
    <a href="#screenshots">Screenshots</a> •
    <a href="#schnellstart-debian--ubuntu">Schnellstart</a> •
    <a href="./INSTALLATION.md">Komplette Community-Anleitung</a> •
    <a href="#projektstruktur">Projektstruktur</a>
  </p>
</div>

---

**ULG Manager** ist eine extrem ressourcenschonende, eigenständige Gameserver-Verwaltung für Linux-Server (Debian, Ubuntu, Raspberry Pi OS) in **Rust** (`axum`, `tokio`, `rust-embed`).

**Kein Docker, kein Node.js, keine separate Datenbank** – das komplette Dark-Glass-Frontend (HTML, CSS, Vanilla JS & Logo) ist direkt in die ausführbare Datei eingebettet: **~2,4 MB Binary** und nur **~4–5 MB RAM im Leerlauf**, damit nahezu der gesamte Arbeitsspeicher deines Servers für deine Gameserver frei bleibt.

<p align="center">
  <img src="docs/screenshots/dashboard.png" alt="ULG Manager – Server-Übersicht Dashboard" />
</p>

> 📖 **Neu bei Linux oder frischer Server?** Die ausführliche Schritt-für-Schritt-Anleitung für die Community – von der frischen Debian-Minimalinstallation über SSH, `systemd`, Java, SteamCMD, Wine und Tailscale VPN bis hin zu Updates & Backups – findest du in **[INSTALLATION.md](./INSTALLATION.md)**.

---

## Features

### 🎮 Gameserver-Verwaltung & Live-Monitoring
- **Server-Übersicht im Dark-Glass-Design:** Alle Gameserver auf einen Blick mit einheitlichen Karten, Live-CPU/RAM/Speicher-Werten, Schnell-Buttons (**Start / Restart / Stop**) sowie **Drag-&-Drop-** und `↑`/`↓`-Sortierung in der Sidebar.
- **Live-Spieleranzeige:** Automatische Abfrage aktiver Spielerzahlen und Spielernamen per **Minecraft Server List Ping (SLP)**, **Palworld REST API** und **Source Engine A2S Query** (z. B. Valheim, Enshrouded, CS2, ARK, V Rising).
- **Automatische Live-Port-Erkennung:** Liest geöffnete TCP- und UDP-Ports direkt aus `/proc/net` (inkl. Erkennung von Konfig-Ports im gestoppten Zustand und Hinweis auf rein lokale `127.0.0.1`-Ports) – ideal für gezielte Router-Portfreigaben.
- **Host-Monitoring & Power-Steuerung:** Dynamische Live-Leisten für **Host-CPU**, **RAM** und **Netzwerk (`NET`)** oben im Header sowie **Neustart** und **Herunterfahren** des Linux-Hosts (über eng begrenzte `sudoers`-Regeln, ohne die Web-GUI als `root` auszuführen).
- **Fertige Server-Vorlagen:**
  - **Minecraft:** Start per `.jar` (Paper, Purpur, Vanilla, Fabric) oder `.sh` (NeoForge / Forge `run.sh`) inkl. `-Xms`/`-Xmx`-RAM-Konfiguration.
  - **SteamCMD (Linux & Windows via Wine):** Eingebaute Vorlagen für **Palworld**, **Enshrouded**, **Valheim**, **Satisfactory**, **Counter-Strike 2**, **7 Days to Die**, **ARK**, **Rust**, **V Rising** und **Core Keeper** – inkl. Windows-Plattform-Flag (`+@sSteamCmdForcePlatformType windows`), automatischer Wine-Erkennung mit Ein-Klick-Installation, Login, Beta-Branch, `validate` und Direkt-Installation.
  - **Benutzerdefiniert:** Beliebige ausführbare Programme oder Start-Skripte (direkte Prozessausführung ohne Shell-Injection).
- **Live-Konsole & Ressourcen-Diagramme:** Echtzeit-Konsole über WebSocket mit Befehlsverlauf sowie SVG-Tortendiagramme für CPU, RAM und Festplatte (erfasst auch Wine- und Daemon-Kindprozesse zuverlässig über Prozessgruppe & Arbeitsverzeichnis).
- **Automatischer Restart-Plan pro Server:** Wochentage, mehrere Uhrzeiten, optional nur bei laufendem Server, konfigurierbare In-Game-Vorwarnung (`{min}`) sowie optionales automatisches **SteamCMD-Update vor dem Restart**.

### 🛠️ Integrierte System-Werkzeuge
- **📁 Datei-Explorer (global & pro Server):** Rekursiver **Ordner- & Multi-File-Streaming-Upload** per Drag & Drop (64 KiB Chunks direkt auf Festplatte), **Windows-kompatibler Streaming-ZIP64-Download** ohne temporäre Dateien, integrierter Code-/Text-Editor (`Strg+S`), `.zip`/`.tar.gz`-Entpacken, `▶ Ausführen` für `.jar`/`.sh` sowie strikter Path-Traversal-, Symlink- und Zip-Slip-Schutz.
- **`>_` Interaktives Web-Terminal:** Echtes Linux-PTY (`/bin/bash`) direkt im Browser per WebSocket – jederzeit auch direkt im aktuellen Server-Ordner startbar.
- **🔒 Tailscale VPN:** Sicherer WireGuard-Fernzugriff ganz ohne offene Router-Ports – inkl. Ein-Klick-Installation, Browser-Anmeldelink, kopierbaren Fernzugriffs-Adressen (`Web-GUI`, `SMB`, `SSH`), Tailnet-Geräteliste und optionaler Samba-Freigabe (`100.64.0.0/10`).
- **🖧 File-Server (Samba):** Direkter Windows-Explorer-Zugriff (`\\<SERVER-IP>\servers`, nur SMB2/3 im LAN) mit Kopier-Button, Live-RAM-Anzeige, Start/Stopp und Autostart-Schalter.
- **⚡ Dienste & RAM-Sparzentrale:** Live-RAM-Überblick über optionale Hintergrunddienste (**SSH**, **Tailscale**, **Samba**, **Winbind**, **NetBIOS**) mit **„⚡ Maximal RAM sparen“** und **„🧹 Logs leeren“** (`journald`). Deaktivierte Werkzeuge werden in der Sidebar automatisch ausgeblendet.
- **⬆ ULG Update (Browser-Self-Update):** Neue Versionen als `.tar.gz`/`.zip` direkt in der Web-GUI hochladen – ULG Manager entpackt, testet, kompiliert, tauscht die Binary automatisch und bietet bei Bedarf **Ein-Klick-Rollback (`.bak`)**.

---

## Screenshots

### Live-Konsole & Ressourcen-Diagramme (CPU / RAM / Festplatte)
![ULG Manager – Live-Konsole und Ressourcen-Tortendiagramme](docs/screenshots/console.png)

### Integrierter Filebrowser (Drag & Drop Upload, Streaming-ZIP64-Backup & Editor)
![ULG Manager – Datei-Explorer und Filebrowser](docs/screenshots/filebrowser.png)

### Dienste & RAM-Sparzentrale
![ULG Manager – Dienste und RAM-Sparzentrale](docs/screenshots/services.png)

### Tailscale VPN Integration (Sicherer Fernzugriff ohne Router-Portfreigaben)
![ULG Manager – Tailscale VPN Integration](docs/screenshots/tailscale.png)

---

## Schnellstart (Debian / Ubuntu)

> **Voraussetzung:** Debian 12/13, Ubuntu 22.04/24.04 oder Raspberry Pi OS mit einem normalen Linux-Benutzer (nicht `root`).

### 1. Repository klonen & Installationsassistent starten

```bash
sudo apt update && sudo apt install -y git
git clone https://github.com/juettnermarcel-gif/ULG-Manager.git ~/gameserver-gui-src
cd ~/gameserver-gui-src
sudo bash install.sh
```

Das Skript `install.sh` übernimmt alles automatisch:
- Installiert benötigte Systempakete und die minimale Rust-Toolchain
- Führt Unit-Tests aus und kompiliert die optimierte Release-Binary (`~2,4 MB`)
- Richtet optional **Java (OpenJDK 21 / 25)** und **SteamCMD** (inkl. 32-Bit-Libs & SDK-Symlinks) ein
- Konfiguriert den **`systemd`-Autostartdienst** sowie eng begrenzte `sudoers`-Regeln für Power-Buttons & RAM-Sparzentrale
- Gibt am Ende die **Web-GUI-URL** (`http://<SERVER-IP>:8080`) und das **initiale Passwort** aus

### Unbeaufsichtigte Installation (Einzeiler mit Flags)

```bash
sudo bash install.sh --user gamer --port 8080 --java 25 --steamcmd --yes
```

*(Alle Optionen anzeigen mit `bash install.sh --help`.)*

### Später aktualisieren

```bash
cd ~/gameserver-gui-src
git pull
sudo bash install.sh --update
```

*(Alternativ direkt im Browser unter **⬆ ULG Update** mit einem heruntergeladenen `.tar.gz`- oder `.zip`-Archiv.)*

---

## Unterstützte Spiele & Vorlagen

| Typ | Spiele / Engines | Besonderheiten |
|---|---|---|
| **Minecraft** | Paper, Purpur, Vanilla, Fabric, NeoForge, Forge | `.jar` oder `.sh` (`run.sh`), RAM-Limits (`-Xms`/`-Xmx`), Live-Spielerliste via SLP |
| **SteamCMD (Linux)** | Palworld, Valheim, Satisfactory, CS2, 7 Days to Die, ARK, Rust, Core Keeper | Direkt-Installation, Beta-Branch, `validate`, Auto-Update beim Restart, Live-Spieler via Palworld REST / A2S |
| **SteamCMD (Windows / Wine)** | Enshrouded, V Rising u. a. Windows-only Dedicated Server | Automatische `+@sSteamCmdForcePlatformType windows`-Option, Wine-Prüfung & Ein-Klick-Installation |
| **Benutzerdefiniert** | Beliebige Linux-Binaries, Skripte oder Modpacks | Direkte Prozessausführung ohne Shell, eigene Umgebungsvariablen & Stop-Befehle |

---

## Sicherheit

- **Kein `root`-Betrieb:** ULG Manager und alle Gameserver laufen unter einem normalen Linux-Benutzerkonto. Administrative Aktionen (Neustart, optionale Dienste) sind auf eine strikte `sudoers`-Whitelist beschränkt.
- **Sichere Authentifizierung:** PBKDF2-HMAC-SHA256 Passwort-Hashing (200.000 Iterationen), Rate-Limiting gegen Brute-Force und `HttpOnly`-Session-Cookies.
- **Dateisystem-Sicherheit:** Strenge Path-Traversal-, Symlink- und Zip-Slip-Prüfungen (`src/fs_safe.rs`) mit automatisierten Unit-Tests.
- **Netzwerk-Empfehlung:** Leite im Router **ausschließlich benötigte Spiel-Ports** weiter – **niemals** Port `8080` (Web-GUI), `22` (SSH) oder `445` (Samba) ungeschützt ins Internet. Nutze für Fernzugriff das integrierte **Tailscale VPN**.

---

## Projektstruktur

```text
ULG-Manager/
├── Cargo.toml             # Rust-Paketkonfiguration & optimiertes Release-Profil
├── Cargo.lock             # Reproduzierbare Abhängigkeitsversionen
├── install.sh             # Interaktives & unbeaufsichtigtes Installationsskript (Debian/Ubuntu)
├── README.md              # Projektübersicht & Schnellstart
├── INSTALLATION.md        # Ausführliche Community-Installations- & Betriebsanleitung
├── docs/
│   └── screenshots/       # Screenshots der Web-GUI
├── frontend/              # Wird via rust-embed direkt in die Binary eingebettet
│   ├── index.html
│   ├── style.css
│   ├── app.js
│   └── logo.png
└── src/
    ├── main.rs            # CLI-Optionen, Axum-Router, Graceful Shutdown
    ├── config.rs          # config.json-Persistenz, PBKDF2-Hashing, Validierung
    ├── auth.rs            # Session-Store, HttpOnly-Cookie-Middleware, Login/Passwort
    ├── api.rs             # Server-CRUD, Reorder, Prozesssteuerung, Host-Power, WS-Konsole
    ├── process.rs         # Verwaltete Kindprozesse, Ringpuffer, SteamCMD-Update-Runner
    ├── query.rs           # Live-Spielerabfragen (Minecraft SLP, Palworld REST, A2S UDP)
    ├── scheduler.rs       # Leichtgewichtiger Hintergrund-Restart-Planer
    ├── monitor.rs         # Direktes /proc CPU/RAM/Netzwerk, Live-Ports & Wine-Prozess-Tracking
    ├── files.rs           # Filebrowser-API (Streaming-Upload/-Download, Editor, Archive)
    ├── fs_safe.rs         # Path-Traversal- & Zip-Slip-Schutz + Unit-Tests
    ├── zip_stream.rs      # Reiner Rust Streaming-ZIP64-Writer (0 Temp-Dateien)
    ├── terminal.rs        # Interaktives Linux-PTY Web-Terminal über WebSocket
    ├── tailscale.rs       # Tailscale VPN Status, Login-Link, Peers & Samba-Prüfung
    ├── samba.rs           # File-Server (Samba) Status, RAM-Messung & Start/Stop/Autostart
    ├── services.rs        # RAM-Sparzentrale (Dienst-Whitelist, Gaming-Modus, journald-Vacuum)
    ├── updater.rs         # Browser-Self-Update (Entpacken, Test, Build, Neustart & Rollback)
    └── assets.rs          # Auslieferung des eingebetteten Frontends
```

---

## Lizenz & Mitwirken

Feedback, Bug-Reports und Pull Requests aus der Community sind jederzeit willkommen! Erstelle einfach ein [Issue](https://github.com/juettnermarcel-gif/ULG-Manager/issues) oder reiche einen Pull Request ein.
