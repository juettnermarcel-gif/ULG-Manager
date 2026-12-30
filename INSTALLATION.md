# Community-Installations- & Betriebsanleitung – ULG Manager

Diese Schritt-für-Schritt-Anleitung begleitet dich von einem **frischen Debian-/Ubuntu-Server (ohne grafische Oberfläche)** über die Installation des **ULG Managers** bis hin zum Betrieb deiner Gameserver inkl. **Java**, **SteamCMD**, **Wine**, **Tailscale VPN**, **Samba**, **Updates** und **Backups**.

> **Du hast bereits einen laufenden Debian-/Ubuntu-Server mit SSH?** Dann kannst du direkt bei **[2. Schnellinstallation per Skript](#2-schnellinstallation-per-skript-empfohlen)** starten.

---

## Inhaltsverzeichnis

1. [Voraussetzungen & optional: Frisches Debian minimal installieren](#1-voraussetzungen--optional-frisches-debian-minimal-installieren)
2. [Schnellinstallation per Skript (Empfohlen)](#2-schnellinstallation-per-skript-empfohlen)
3. [Manuelle Installation aus dem Quellcode (Referenz)](#3-manuelle-installation-aus-dem-quellcode-referenz)
4. [Optionale Laufzeiten: Java, SteamCMD & Wine](#4-optionale-laufzeiten-java-steamcmd--wine)
5. [Erste Schritte & Werkzeuge in der Web-GUI](#5-erste-schritte--werkzeuge-in-der-web-gui)
6. [Firewall (UFW) & Router-Sicherheit](#6-firewall-ufw--router-sicherheit)
7. [Konfiguration, CLI-Optionen & Umgebungsvariablen](#7-konfiguration-cli-optionen--umgebungsvariablen)
8. [ULG Manager aktualisieren (Git oder Browser-Update)](#8-ulg-manager-aktualisieren-git-oder-browser-update)
9. [Backup & Umzug auf einen neuen Server](#9-backup--umzug-auf-einen-neuen-server)
10. [Häufige Probleme & Lösungen (Troubleshooting)](#10-häufige-probleme--lösungen-troubleshooting)

---

## 1. Voraussetzungen & optional: Frisches Debian minimal installieren

### Systemvoraussetzungen
- **Betriebssystem:** Debian 12 (Bookworm) / Debian 13 (Trixie), Ubuntu Server 22.04/24.04 oder Raspberry Pi OS (`x86_64` oder `ARM64`)
- **Benutzer:** Ein normaler Linux-Benutzer (in dieser Anleitung `gamer` genannt – bitte durch deinen eigenen Benutzernamen ersetzen). ULG Manager läuft **nicht** als `root`.
- **Ressourcen:** ~4–5 MB RAM im Leerlauf für ULG Manager + ausreichend CPU/RAM/Speicher für deine gewünschten Gameserver (z. B. 8–32 GB RAM).

### Optional: Debian Linux minimal installieren (nur SSH, kein Desktop)

Für maximale Performance und minimalen RAM-Verbrauch empfiehlt sich eine **Debian-Minimalinstallation ohne Desktop-Umgebung**:

1. **ISO laden:** Lade das aktuelle Debian Netinst-ISO (`amd64` oder `arm64`) von [debian.org/download](https://www.debian.org/download) herunter (~600–700 MB).
2. **Medium erstellen:**
   - **PC / Mini-PC:** Mit [Rufus](https://rufus.ie/) oder [balenaEtcher](https://etcher.balena.io/) auf einen USB-Stick schreiben und davon booten.
   - **VM (Proxmox / VirtualBox / VMware):** Neue Linux-VM anlegen und Netzwerk auf **Netzwerkbrücke (Bridged)** stellen, damit der Server eine eigene LAN-IP bekommt.
3. **Im Debian-Installer:**
   - Hostname vergeben (z. B. `gameserver`), Domain leer lassen.
   - Sicheres `root`-Passwort vergeben **und** einen normalen Benutzer anlegen (z. B. `gamer`).
   - Partitionierung: *„Geführt – gesamte Platte verwenden“* → *„Alle Dateien in einer Partition“* (so hat `/home` den gesamten Platz für Gameserver).
4. **Softwareauswahl (WICHTIG):** Alle Desktop-Umgebungen abwählen und **ausschließlich** diese beiden Punkte aktivieren:
   ```text
   [ ] Debian-Desktop-Umgebung
   [ ] ... GNOME / Xfce / KDE Plasma / Cinnamon / MATE / LXDE / LXQt
   [ ] Webserver
   [X] SSH-Server
   [X] Standard-Systemwerkzeuge
   ```
5. **LAN-IP ablesen:** Nach dem Neustart einmal lokal anmelden und die IP-Adresse anzeigen:
   ```bash
   hostname -I
   ```
   > **Tipp:** Vergib in deinem Router (z. B. FRITZ!Box, UniFi, TP-Link) eine feste DHCP-IP für den Server (z. B. `192.168.178.50`), damit die Web-GUI-Adresse dauerhaft gleich bleibt.
6. **Per SSH verbinden:** Monitor und Tastatur können ab jetzt abgesteckt werden. Verbinde dich von deinem PC (Windows Terminal, PowerShell, macOS oder Linux):
   ```bash
   ssh gamer@192.168.178.50
   ```
   *(Hinweis: Debian erlaubt standardmäßig keinen direkten Passwort-Login für `root` per SSH. Melde dich als normaler Benutzer an und nutze `sudo` oder `su -`.)*

---

## 2. Schnellinstallation per Skript (Empfohlen)

Das mitgelieferte Skript **`install.sh`** übernimmt die gesamte Einrichtung vollautomatisch:
- Systempakete & minimale Rust-Toolchain (`rustup`)
- Unit-Tests & optimierter Release-Build (`~2,4 MB` Single Binary)
- Optional **Java (OpenJDK 21 oder 25)** für Minecraft
- Optional **SteamCMD** inkl. 32-Bit-Bibliotheken & `steamclient.so`-Symlinks
- Eng begrenzte **`sudoers`-Regeln** für Host-Power-Buttons & Dienste-/RAM-Sparzentrale
- **`systemd`-Dienst** inkl. Autostart beim Booten & automatischer UFW-Portfreigabe (falls UFW aktiv)

### Variante 2A: Mit `git` (empfohlen – einfachste Updates per `git pull`)

```bash
# Falls sudo noch nicht eingerichtet ist, zuerst kurz per `su -` installieren:
# apt update && apt install -y sudo git && usermod -aG sudo gamer && exit

sudo apt update && sudo apt install -y git
git clone https://github.com/juettnermarcel-gif/ULG-Manager.git ~/gameserver-gui-src
cd ~/gameserver-gui-src
sudo bash install.sh
```

*(Falls dein Benutzer noch kein `sudo` hat, wechsle mit `su -` zu root und führe `cd /home/gamer/gameserver-gui-src && bash install.sh` aus.)*

### Variante 2B: Ohne `git` (direkt als Tarball von GitHub)

```bash
mkdir -p ~/gameserver-gui-src
curl -fsSL https://github.com/juettnermarcel-gif/ULG-Manager/archive/refs/heads/main.tar.gz \
  | tar -xz --strip-components=1 -C ~/gameserver-gui-src
cd ~/gameserver-gui-src
sudo bash install.sh
```

### Variante 2C: Unbeaufsichtigte Ein-Zeilen-Installation

Alle Optionen können direkt als Parameter übergeben werden (ohne Rückfragen):

```bash
sudo bash install.sh --user gamer --port 8080 --java 25 --steamcmd --yes
```

Alle verfügbaren Optionen anzeigen:

```bash
bash install.sh --help
```

> **Nach Abschluss** zeigt `install.sh` direkt deine **Web-GUI-URL** (z. B. `http://192.168.178.50:8080`), das generierte **Start-Passwort** und den aktuellen RAM-Verbrauch an.

---

## 3. Manuelle Installation aus dem Quellcode (Referenz)

Falls du lieber jeden einzelnen Schritt selbst ausführen oder nachvollziehen möchtest:

### 3.1 Systempakete installieren (als `root` oder mit `sudo`)

```bash
sudo apt update
sudo apt install -y build-essential curl git pkg-config ca-certificates sudo
```

### 3.2 Rust installieren & Single Binary kompilieren (als normaler Benutzer, NICHT als `root`)

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
source "$HOME/.cargo/env"

mkdir -p ~/gameserver-gui ~/servers
git clone https://github.com/juettnermarcel-gif/ULG-Manager.git ~/gameserver-gui-src
cd ~/gameserver-gui-src

cargo test
cargo build --release
cp target/release/gameserver-gui ~/gameserver-gui/gameserver-gui
chmod +x ~/gameserver-gui/gameserver-gui
```

### 3.3 `systemd`-Dienst für Autostart anlegen (als `root` / mit `sudo`)

Ersetze `gamer` durch deinen Linux-Benutzernamen:

```bash
sudo tee /etc/systemd/system/gameserver-gui.service >/dev/null <<'EOF'
[Unit]
Description=ULG Manager - Ultra-Light Gameserver Web-GUI
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=gamer
Group=gamer
WorkingDirectory=/home/gamer/gameserver-gui
Environment="GAMESERVER_GUI_SERVERS_DIR=/home/gamer/servers"
ExecStart=/home/gamer/gameserver-gui/gameserver-gui --bind 0.0.0.0:8080 --config /home/gamer/gameserver-gui/config.json
Restart=on-failure
RestartSec=5
TimeoutStopSec=25

[Install]
WantedBy=multi-user.target
EOF

sudo systemctl daemon-reload
sudo systemctl enable --now gameserver-gui
```

### 3.4 Initiales Passwort auslesen (nur beim Erststart)

Beim allerersten Start erzeugt ULG Manager automatisch `config.json` mit einem zufälligen Startpasswort:

```bash
sudo journalctl -u gameserver-gui -n 20 --no-pager
```

Alternativ kannst du direkt ein eigenes Passwort setzen:

```bash
sudo systemctl stop gameserver-gui
~/gameserver-gui/gameserver-gui --config ~/gameserver-gui/config.json --password "MeinSicheresPasswort"
# Nach dem Start mit Strg+C beenden und Dienst wieder aktivieren:
sudo systemctl start gameserver-gui
```

### 3.5 Eingeschränkte `sudoers`-Regeln für Host-Power & Dienste/RAM (optional)

Damit **Neustart / Herunterfahren**, die **Dienste- & RAM-Sparzentrale** sowie **Browser-Updates** ohne `root`-Ausführung der Web-GUI funktionieren (`gamer` anpassen):

```bash
sudo tee /etc/sudoers.d/gameserver-gui-power >/dev/null <<'EOF'
gamer ALL=(root) NOPASSWD: /usr/bin/systemctl reboot, /usr/bin/systemctl poweroff
EOF
sudo chmod 0440 /etc/sudoers.d/gameserver-gui-power

sudo tee /etc/sudoers.d/gameserver-gui-services >/dev/null <<'EOF'
gamer ALL=(root) NOPASSWD: /usr/bin/systemctl start tailscaled, /usr/bin/systemctl stop tailscaled, /usr/bin/systemctl enable tailscaled, /usr/bin/systemctl disable tailscaled, /usr/bin/systemctl start smbd, /usr/bin/systemctl stop smbd, /usr/bin/systemctl restart smbd, /usr/bin/systemctl enable smbd, /usr/bin/systemctl disable smbd, /usr/bin/systemctl start winbind, /usr/bin/systemctl stop winbind, /usr/bin/systemctl enable winbind, /usr/bin/systemctl disable winbind, /usr/bin/systemctl start nmbd, /usr/bin/systemctl stop nmbd, /usr/bin/systemctl enable nmbd, /usr/bin/systemctl disable nmbd, /usr/bin/systemctl start ssh, /usr/bin/systemctl stop ssh, /usr/bin/systemctl enable ssh, /usr/bin/systemctl disable ssh, /usr/bin/systemctl restart gameserver-gui, /usr/bin/journalctl --vacuum-size=16M
EOF
sudo chmod 0440 /etc/sudoers.d/gameserver-gui-services
```

---

## 4. Optionale Laufzeiten: Java, SteamCMD & Wine

Falls du diese Komponenten noch nicht über `install.sh` installiert hast, kannst du sie jederzeit nachinstallieren – auch direkt im integrierten **Web-Terminal**.

### 4.1 Java (für Minecraft / Paper / Fabric / NeoForge / Forge)

```bash
sudo apt update
# Für Minecraft 1.21+:
sudo apt install -y openjdk-21-jre-headless
# Für Minecraft / NeoForge 26.x (Debian 13):
sudo apt install -y openjdk-25-jre-headless
```

### 4.2 SteamCMD (für Palworld, Valheim, Satisfactory, CS2, ARK, Rust u. a.)

**Schritt 1 – 32-Bit-Bibliotheken & Wrapper installieren** (`gamer` anpassen):

```bash
sudo dpkg --add-architecture i386
sudo apt update
sudo apt install -y lib32gcc-s1 lib32stdc++6 ca-certificates curl

sudo tee /usr/local/bin/steamcmd >/dev/null <<'EOF'
#!/bin/sh
exec /home/gamer/steamcmd/steamcmd.sh "$@"
EOF
sudo chmod 0755 /usr/local/bin/steamcmd
```

**Schritt 2 – SteamCMD herunterladen & `steamclient.so` verlinken (als normaler Benutzer):**

```bash
mkdir -p ~/steamcmd
curl -fsSL https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz | tar -xz -C ~/steamcmd

# Einmalige Selbst-Aktualisierung:
steamcmd +quit

# Wichtig für viele Linux Dedicated Server (z. B. Palworld, Valheim):
mkdir -p ~/.steam/sdk64 ~/.steam/sdk32
ln -sf ~/steamcmd/linux64/steamclient.so ~/.steam/sdk64/steamclient.so
ln -sf ~/steamcmd/linux32/steamclient.so ~/.steam/sdk32/steamclient.so
```

### 4.3 Wine (für Windows-only Dedicated Server wie Enshrouded oder V Rising)

Wenn du beim Anlegen eines SteamCMD-Servers **„Windows-Server herunterladen (`+@sSteamCmdForcePlatformType windows`)“** aktivierst, prüft ULG Manager automatisch, ob Wine installiert ist, und bietet direkt einen Ein-Klick-Installationsbutton an. Alternativ manuell:

```bash
sudo dpkg --add-architecture i386
sudo apt update
sudo apt install -y wine wine64 wine32
```

---

## 5. Erste Schritte & Werkzeuge in der Web-GUI

1. **Anmelden:** Öffne im Browser `http://<SERVER-IP>:8080`, melde dich mit dem Startpasswort an und ändere es oben rechts über **Passwort**.
2. **Server-Übersicht:** Zeigt alle Server inkl. Live-CPU/RAM/Speicher, aktiven Spielern (Minecraft SLP, Palworld REST, A2S) sowie **Live-Ports**:
   - **Türkis:** Aktiv offener Port (relevant für Router-Portfreigabe)
   - **Gelb (`lokal`):** Nur an `127.0.0.1` gebunden (z. B. RCON)
   - **Gestrichelt (`Konfig`):** Erkannter Konfig-Port im gestoppten Zustand
3. **Minecraft-Server anlegen:** Klicke auf **+ Neu** → **⛏ Minecraft**, gib einfach den Ordnernamen ein (z. B. `minecraft-paper` – `/home/gamer/servers/` wird automatisch vorangestellt) und wähle **`.jar`** oder **`.sh`** (`run.sh`). Installer-JARs lassen sich im Datei-Explorer direkt per **▶ Ausführen** starten.
4. **SteamCMD-Server anlegen:** Klicke auf **+ Neu** → **🎮 SteamCMD** und wähle eine fertige Spiel-Vorlage (z. B. Palworld, Enshrouded, Valheim, Satisfactory, CS2, V Rising). Aktiviere **„Nach dem Speichern direkt per SteamCMD im Terminal installieren“**, um den Download sofort zu starten.
5. **Automatischer Restart-Plan:** Im Server-Tab **Konfiguration** kannst du Wochentage, mehrere Uhrzeiten, In-Game-Vorwarnungen (`say Server startet in {min} Min. neu!`) und bei SteamCMD-Servern automatische Updates vor dem Restart einstellen.
6. **Werkzeuge (unten links in der Sidebar):**
   - **📁 Datei-Explorer:** Rekursiver Ordner- & Datei-Upload per Drag & Drop, Streaming-ZIP64-Backup, Text-Editor (`Strg+S`) und Archiv-Entpacken.
   - **`>_` Terminal (Shell):** Interaktive Linux-Konsole im Browser.
   - **🔒 Tailscale VPN:** WireGuard-Fernzugriff ohne offene Router-Ports (Ein-Klick-Installation im Terminal, Browser-Login, kopierbare Web-GUI/SMB/SSH-Adressen).
   - **🖧 File-Server (Samba):** Windows-Netzlaufwerk (`\\<SERVER-IP>\servers`) mit Ein-Klick-Start/Stopp zum RAM-Sparen.
   - **⚡ Dienste & RAM:** Zentrale RAM-Sparzentrale mit Live-Verbrauch, **„⚡ Maximal RAM sparen“** und **„🧹 Logs leeren“**.
   - **⬆ ULG Update:** Browser-basiertes Self-Update mit Live-Fortschritt und Rollback.

---

## 6. Firewall (UFW) & Router-Sicherheit

### Typische Ports (falls `ufw` aktiv ist)

| Dienst / Spiel | Standard-Port | Protokoll | UFW-Befehl (falls aktiv) |
|---|---|---|---|
| ULG Manager Web-GUI | `8080` | TCP | `sudo ufw allow 8080/tcp` *(nur LAN!)* |
| SSH | `22` | TCP | `sudo ufw allow 22/tcp` *(nur LAN!)* |
| Minecraft | `25565` | TCP | `sudo ufw allow 25565/tcp` |
| Palworld | `8211` | UDP | `sudo ufw allow 8211/udp` |
| Valheim | `2456–2458` | UDP | `sudo ufw allow 2456:2458/udp` |
| Satisfactory | `7777` | TCP + UDP | `sudo ufw allow 7777` |
| Enshrouded | `15636–15637` | UDP | `sudo ufw allow 15636:15637/udp` |
| V Rising | `9876–9877` | UDP | `sudo ufw allow 9876:9877/udp` |
| Counter-Strike 2 | `27015` | TCP + UDP | `sudo ufw allow 27015` |

> ⚠️ **Wichtiger Sicherheitshinweis für Router-Portfreigaben:**
> Gib im Router **ausschließlich** die tatsächlich benötigten Spiel-Ports frei (und nutze Whitelist/Server-Passwort). Leite **niemals** Port `8080` (Web-GUI), `22` (SSH) oder `445` (Samba) ungeschützt ins öffentliche Internet weiter! Für sicheren Zugriff von unterwegs nutze einfach das integrierte **Tailscale VPN**.

---

## 7. Konfiguration, CLI-Optionen & Umgebungsvariablen

| CLI-Option | Umgebungsvariable | Standard | Beschreibung |
|---|---|---|---|
| `-c, --config <PFAD>` | `GAMESERVER_GUI_CONFIG` | `./config.json` | Speicherort der Konfigurationsdatei |
| `-b, --bind <IP:PORT>` | `GAMESERVER_GUI_BIND` | `0.0.0.0:8080` | Listen-IP und Port der Web-GUI |
| `-p, --password <PASS>` | `GAMESERVER_GUI_PASSWORD` | zufällig bei Erststart | Login-Passwort initial setzen oder zurücksetzen |
| *(in `config.json`: `servers_root`)* | `GAMESERVER_GUI_SERVERS_DIR` | `$HOME/servers` | Wurzelverzeichnis für Gameserver & Datei-Explorer |
| *(für Browser-Update)* | `ULG_SRC_DIR` | `$HOME/gameserver-gui-src` | Quellcode-Ordner für Self-Update-Builds |

---

## 8. ULG Manager aktualisieren (Git oder Browser-Update)

Stoppe vor einem Update am besten alle laufenden Gameserver in der Web-GUI, damit keine Spieler getrennt werden.

### Methode A: Per Git & `install.sh --update` (SSH / Web-Terminal)

```bash
cd ~/gameserver-gui-src
git pull
sudo bash install.sh --update
```

### Methode B: Direkt im Browser über „⬆ ULG Update“

1. Lade das aktuelle Quellcode-Archiv (`.tar.gz` oder `.zip`) von der [GitHub-Repository-Seite](https://github.com/juettnermarcel-gif/ULG-Manager) herunter.
2. Öffne in der Web-GUI links unten **⬆ ULG Update** und ziehe das Archiv in die Dropzone.
3. Klicke auf **⬆ Update jetzt installieren** – ULG Manager entpackt, testet, kompiliert, legt automatisch eine `.bak`-Sicherung an und startet den Dienst neu.
4. Sollte etwas unerwartet sein, kannst du jederzeit mit **↶ Rollback (`.bak`)** zur vorherigen Version zurückkehren.

*(Nach einem Update im Browser einmal `Strg + F5` drücken, um das aktualisierte Frontend frisch zu laden.)*

---

## 9. Backup & Umzug auf einen neuen Server

1. Alle laufenden Gameserver in der Web-GUI sauber stoppen.
2. Zwei Dinge auf das neue Gerät sichern/kopieren:
   - `~/gameserver-gui/config.json` *(alle Server-Konfigurationen, Sortierung, Restart-Pläne & Passwort-Hash)*
   - `~/servers/` *(alle Gameserver-Ordner, Welten & Spielstände)*
3. Falls der Linux-Benutzername auf dem neuen Server anders lautet, die Pfade in `config.json` (`/home/<ALT>/...` → `/home/<NEU>/...`) anpassen.
4. ULG Manager auf dem neuen Gerät installieren und Dienst neu starten:
   ```bash
   sudo systemctl restart gameserver-gui
   ```

---

## 10. Häufige Probleme & Lösungen (Troubleshooting)

| Problem / Meldung | Ursache & Lösung |
|---|---|
| **Passwort für Web-GUI vergessen** | Dienst stoppen (`sudo systemctl stop gameserver-gui`), Binary einmalig mit `--password "NeuesPasswort"` starten, mit `Strg+C` beenden und Dienst wieder starten (`sudo systemctl start gameserver-gui`). |
| **SteamCMD: `Error! App '<ID>' state is 0x6 after update job`** | Veraltetes App-Manifest (z. B. nach Kopieren eines Server-Ordners). Manifest löschen (Spielstände bleiben unberührt) und Update neu starten:<br>`rm -rf ~/servers/<SERVER>/steamapps/appmanifest_*.acf ~/servers/<SERVER>/steamapps/downloading` |
| **`Permission denied` beim Starten einer `.sh`-Datei oder Binary** | Nach Uploads von Windows fehlen unter Linux die Ausführungsrechte (`+x`). Im Web-Terminal setzen:<br>`chmod +x ~/servers/<SERVER>/start.sh` |
| **Ordner nicht gefunden (`Arbeitsverzeichnis existiert nicht`)** | Linux unterscheidet strikt zwischen Groß- und Kleinschreibung (`/home/gamer/servers/mc` ≠ `/home/gamer/servers/MC`). |
| **Palworld-Konsole loggt alle 5 Sek. `sentry.io / HTTP/2 429`** | Harmloses Telemetrie-Logging von Pocketpair (Server läuft normal). Optional am Ende von `Pal/Saved/Config/LinuxServer/Engine.ini` ergänzen:<br>`[/Script/Sentry.SentrySettings]`<br>`Dsn=`<br>`EnableVerboseLogging=False` |
| **Server bootet ohne Grafikkarte (Headless) nicht durch** | Wenn nach der Einrichtung die GPU zum Stromsparen ausgebaut wird, im Mainboard-BIOS ggf. *„Halt on: No Errors“* / *Headless Boot* aktivieren. |
