#!/usr/bin/env bash
# ==============================================================================
# Ultra-Light Gameserver Web-GUI – Automatisches Installationsskript (Debian/Ubuntu)
# ==============================================================================
# Aufruf im Projektordner (als root oder mit sudo):
#   sudo bash install.sh
#
# Optionale Parameter für unbeaufsichtigte Installation / Update:
#   --user <NAME>        Linux-Benutzer für den Dienst (Standard: $SUDO_USER)
#   --port <PORT>        Web-GUI Port (Standard: 8080)
#   --password <PASS>    Initiales Web-GUI-Passwort (leer = automatisch generiert)
#   --java <none|21|25>  OpenJDK JRE installieren (Standard: Abfrage)
#   --steamcmd           SteamCMD inkl. 32-Bit-Libs & SDK-Symlinks installieren
#   --no-steamcmd        SteamCMD überspringen
#   --no-power           Keine sudoers-Regel für Host-Neustart/Herunterfahren
#   --update             Nur Quellcode aktualisieren, neu bauen & Dienst neu starten
#   --yes                Alle Standardwerte ohne Rückfrage übernehmen
# ==============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Farben
C_BLUE='\033[1;34m'
C_GREEN='\033[1;32m'
C_YELLOW='\033[1;33m'
C_RED='\033[1;31m'
C_RESET='\033[0m'

info()  { printf "${C_BLUE}[INFO]${C_RESET} %s\n" "$*"; }
ok()    { printf "${C_GREEN}[ OK ]${C_RESET} %s\n" "$*"; }
warn()  { printf "${C_YELLOW}[WARN]${C_RESET} %s\n" "$*"; }
error() { printf "${C_RED}[ERR ]${C_RESET} %s\n" "$*" >&2; exit 1; }

# Standardwerte
TARGET_USER="${SUDO_USER:-}"
BIND_PORT="8080"
GUI_PASSWORD=""
ENABLE_POWER="yes"
INSTALL_JAVA=""
INSTALL_STEAMCMD=""
AUTO_YES="no"
UPDATE_ONLY="no"

usage() {
  cat <<EOF
Verwendung: sudo bash install.sh [OPTIONEN]

Optionen:
  --user <NAME>        Normaler Linux-Benutzer, unter dem die GUI läuft
  --port <PORT>        Port der Web-GUI (Standard: 8080)
  --password <PASS>    Eigenes Login-Passwort setzen (sonst automatisch erzeugt)
  --java <none|21|25>  OpenJDK Headless installieren
  --steamcmd           SteamCMD installieren
  --no-steamcmd        SteamCMD nicht installieren
  --no-power           Host-Neustart/Herunterfahren per sudoers nicht einrichten
  --update             Bestehende Installation nur aktualisieren (Build & Neustart)
  --yes                Ohne Rückfragen mit Standardwerten installieren
  -h, --help           Diese Hilfe anzeigen
EOF
  exit 0
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --user)         TARGET_USER="${2:-}"; shift 2 ;;
    --port)         BIND_PORT="${2:-}"; shift 2 ;;
    --password)     GUI_PASSWORD="${2:-}"; shift 2 ;;
    --java)         INSTALL_JAVA="${2:-}"; shift 2 ;;
    --steamcmd)     INSTALL_STEAMCMD="yes"; shift ;;
    --no-steamcmd)  INSTALL_STEAMCMD="no"; shift ;;
    --no-power)     ENABLE_POWER="no"; shift ;;
    --update)       UPDATE_ONLY="yes"; shift ;;
    --yes|-y)       AUTO_YES="yes"; shift ;;
    -h|--help)      usage ;;
    *)              error "Unbekannte Option: $1 (nutze --help)" ;;
  esac
done

# 1. Root- & OS-Prüfung
if [[ "${EUID}" -ne 0 ]]; then
  error "Bitte dieses Skript als root oder mit sudo ausführen: sudo bash install.sh"
fi

if ! command -v apt-get >/dev/null 2>&1; then
  error "Dieses Skript unterstützt Debian/Ubuntu-Systeme (apt-get nicht gefunden)."
fi

if [[ ! -f "${SCRIPT_DIR}/Cargo.toml" ]] && [[ ! -x "${SCRIPT_DIR}/gameserver-gui" ]]; then
  error "Weder Cargo.toml noch eine fertige 'gameserver-gui'-Binary in ${SCRIPT_DIR} gefunden."
fi

ask_yes_no() {
  local prompt="$1"
  local default="$2" # yes oder no
  if [[ "${AUTO_YES}" == "yes" ]]; then
    [[ "${default}" == "yes" ]]
    return
  fi
  local hint="[J/n]"
  [[ "${default}" == "no" ]] && hint="[j/N]"
  local reply=""
  read -r -p "${prompt} ${hint}: " reply
  reply="${reply,,}"
  if [[ -z "${reply}" ]]; then
    [[ "${default}" == "yes" ]]
  elif [[ "${reply}" == "j" || "${reply}" == "ja" || "${reply}" == "y" || "${reply}" == "yes" ]]; then
    return 0
  else
    return 1
  fi
}

echo "=================================================================="
echo "  Ultra-Light Gameserver Web-GUI – Installationsassistent"
echo "=================================================================="
echo ""

# 2. Benutzer abfragen / anlegen (bei --update automatisch aus bestehendem Dienst lesen)
if [[ "${UPDATE_ONLY}" == "yes" && ( -z "${TARGET_USER}" || "${TARGET_USER}" == "root" ) ]]; then
  if [[ -f /etc/systemd/system/gameserver-gui.service ]]; then
    TARGET_USER="$(sed -n 's/^User=//p' /etc/systemd/system/gameserver-gui.service | head -n 1)"
  fi
fi

if [[ -z "${TARGET_USER}" || "${TARGET_USER}" == "root" ]]; then
  if [[ "${AUTO_YES}" == "yes" ]]; then
    TARGET_USER="gamer"
  else
    read -r -p "Linux-Benutzer für die Web-GUI (nicht root) [gamer]: " TARGET_USER
    TARGET_USER="${TARGET_USER:-gamer}"
  fi
fi

if [[ "${TARGET_USER}" == "root" ]]; then
  error "Die Gameserver Web-GUI darf aus Sicherheitsgründen nicht als 'root' laufen."
fi

if ! id "${TARGET_USER}" >/dev/null 2>&1; then
  if ask_yes_no "Benutzer '${TARGET_USER}' existiert noch nicht. Jetzt anlegen?" "yes"; then
    useradd -m -s /bin/bash "${TARGET_USER}"
    ok "Benutzer '${TARGET_USER}' angelegt."
  else
    error "Abbruch: Benutzer '${TARGET_USER}' existiert nicht."
  fi
fi

USER_HOME="$(getent passwd "${TARGET_USER}" | cut -d: -f6)"
INSTALL_DIR="${USER_HOME}/gameserver-gui"
SRC_DIR="${USER_HOME}/gameserver-gui-src"
SERVERS_DIR="${USER_HOME}/servers"
CONFIG_FILE="${INSTALL_DIR}/config.json"

# Schnellpfad: --update (nur Build, Binary-Tausch & Neustart)
if [[ "${UPDATE_ONLY}" == "yes" ]]; then
  info "Update-Modus für Benutzer '${TARGET_USER}' (${INSTALL_DIR})..."
  if [[ "${SCRIPT_DIR}" != "${SRC_DIR}" && -f "${SCRIPT_DIR}/Cargo.toml" ]]; then
    mkdir -p "${SRC_DIR}"
    rm -rf "${SRC_DIR}/src" "${SRC_DIR}/frontend"
    cp -a "${SCRIPT_DIR}/Cargo.toml" "${SRC_DIR}/"
    [[ -f "${SCRIPT_DIR}/Cargo.lock" ]] && cp -a "${SCRIPT_DIR}/Cargo.lock" "${SRC_DIR}/"
    cp -a "${SCRIPT_DIR}/src" "${SCRIPT_DIR}/frontend" "${SRC_DIR}/"
    chown -R "${TARGET_USER}:${TARGET_USER}" "${SRC_DIR}"
  fi

  info "Führe Tests aus und kompiliere Release-Binary..."
  su - "${TARGET_USER}" -c "
    set -e
    export PATH=\"\$HOME/.cargo/bin:\$PATH\"
    cd '${SRC_DIR}'
    cargo test
    cargo build --release
  "

  if systemctl is-active --quiet gameserver-gui 2>/dev/null; then
    info "Stoppe gameserver-gui-Dienst für Binary-Tausch..."
    systemctl stop gameserver-gui
  fi
  install -o "${TARGET_USER}" -g "${TARGET_USER}" -m 0755 \
    "${SRC_DIR}/target/release/gameserver-gui" "${INSTALL_DIR}/gameserver-gui"
  systemctl start gameserver-gui
  sleep 2
  if ! systemctl is-active --quiet gameserver-gui; then
    journalctl -u gameserver-gui -n 30 --no-pager || true
    error "Dienst gameserver-gui konnte nach Update nicht gestartet werden."
  fi
  ok "Update erfolgreich abgeschlossen! Dienst gameserver-gui läuft."
  exit 0
fi

# 3. Interaktive Optionen (falls nicht per CLI gesetzt)
if [[ "${AUTO_YES}" != "yes" ]]; then
  read -r -p "Port für die Web-GUI [${BIND_PORT}]: " input_port
  BIND_PORT="${input_port:-${BIND_PORT}}"

  if [[ -z "${GUI_PASSWORD}" && ! -f "${CONFIG_FILE}" ]]; then
    read -r -s -p "Initiales Web-GUI-Passwort (leer lassen für Zufallspasswort): " input_pw
    echo ""
    GUI_PASSWORD="${input_pw}"
  fi

  if [[ "${ENABLE_POWER}" == "yes" ]]; then
    if ! ask_yes_no "Host-Neustart & Herunterfahren über Web-GUI (eingeschränktes sudoers) erlauben?" "yes"; then
      ENABLE_POWER="no"
    fi
  fi

  if [[ -z "${INSTALL_JAVA}" ]]; then
    echo "Java für Minecraft installieren?"
    echo "  1) Nein"
    echo "  2) OpenJDK 21 JRE (Minecraft 1.21+)"
    echo "  3) OpenJDK 25 JRE (Minecraft 26.x / NeoForge 26.x – Debian 13)"
    read -r -p "Auswahl [1]: " java_choice
    case "${java_choice:-1}" in
      2) INSTALL_JAVA="21" ;;
      3) INSTALL_JAVA="25" ;;
      *) INSTALL_JAVA="none" ;;
    esac
  fi

  if [[ -z "${INSTALL_STEAMCMD}" ]]; then
    if ask_yes_no "SteamCMD installieren (für Palworld, Valheim, CS2, ARK, Satisfactory …)?" "yes"; then
      INSTALL_STEAMCMD="yes"
    else
      INSTALL_STEAMCMD="no"
    fi
  fi
else
  INSTALL_JAVA="${INSTALL_JAVA:-none}"
  INSTALL_STEAMCMD="${INSTALL_STEAMCMD:-no}"
fi

if ! [[ "${BIND_PORT}" =~ ^[0-9]+$ ]] || (( BIND_PORT < 1 || BIND_PORT > 65535 )); then
  error "Ungültiger Port: ${BIND_PORT}"
fi

echo ""
info "Installationsplan:"
echo "  Benutzer:         ${TARGET_USER} (${USER_HOME})"
echo "  Binary & Config:  ${INSTALL_DIR}"
echo "  Server-Ordner:    ${SERVERS_DIR}"
echo "  Listen-Adresse:   0.0.0.0:${BIND_PORT}"
echo "  Host-Power-Btns:  ${ENABLE_POWER}"
echo "  Java:             ${INSTALL_JAVA}"
echo "  SteamCMD:         ${INSTALL_STEAMCMD}"
echo ""

# 4. System-Pakete installieren
info "Aktualisiere Paketlisten & installiere benötigte Pakete..."
export DEBIAN_FRONTEND=noninteractive
apt-get update
BASE_PKGS=(curl ca-certificates sudo)
if [[ -f "${SCRIPT_DIR}/Cargo.toml" ]]; then
  BASE_PKGS+=(build-essential pkg-config)
fi
apt-get install -y "${BASE_PKGS[@]}"
ok "System-Pakete installiert."

# 5. Optional: Java installieren
if [[ "${INSTALL_JAVA}" == "21" || "${INSTALL_JAVA}" == "25" ]]; then
  JAVA_PKG="openjdk-${INSTALL_JAVA}-jre-headless"
  if apt-cache show "${JAVA_PKG}" >/dev/null 2>&1; then
    info "Installiere ${JAVA_PKG}..."
    apt-get install -y "${JAVA_PKG}"
    ok "${JAVA_PKG} installiert."
  else
    warn "Paket ${JAVA_PKG} ist in dieser Debian/Ubuntu-Version nicht verfügbar – installiere default-jre-headless..."
    apt-get install -y default-jre-headless
    ok "default-jre-headless installiert."
  fi
fi

# 6. Optional: SteamCMD installieren
if [[ "${INSTALL_STEAMCMD}" == "yes" ]]; then
  info "Installiere 32-Bit-Bibliotheken & SteamCMD..."
  dpkg --add-architecture i386
  apt-get update
  apt-get install -y lib32gcc-s1 lib32stdc++6

  STEAM_DIR="${USER_HOME}/steamcmd"
  mkdir -p "${STEAM_DIR}"
  chown -R "${TARGET_USER}:${TARGET_USER}" "${STEAM_DIR}"

  cat <<EOF > /usr/local/bin/steamcmd
#!/bin/sh
exec "${STEAM_DIR}/steamcmd.sh" "\$@"
EOF
  chmod 0755 /usr/local/bin/steamcmd

  su - "${TARGET_USER}" -c "
    set -e
    if [ ! -x '${STEAM_DIR}/steamcmd.sh' ]; then
      curl -fsSL https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz | tar -xz -C '${STEAM_DIR}'
    fi
    /usr/local/bin/steamcmd +quit
    mkdir -p '${USER_HOME}/.steam/sdk64' '${USER_HOME}/.steam/sdk32'
    [ -f '${STEAM_DIR}/linux64/steamclient.so' ] && ln -sf '${STEAM_DIR}/linux64/steamclient.so' '${USER_HOME}/.steam/sdk64/steamclient.so'
    [ -f '${STEAM_DIR}/linux32/steamclient.so' ] && ln -sf '${STEAM_DIR}/linux32/steamclient.so' '${USER_HOME}/.steam/sdk32/steamclient.so'
  "
  ok "SteamCMD inkl. SDK-Symlinks installiert (/usr/local/bin/steamcmd)."
fi

# 7. Ordner anlegen & Binary bauen bzw. installieren
mkdir -p "${INSTALL_DIR}" "${SERVERS_DIR}"
chown -R "${TARGET_USER}:${TARGET_USER}" "${INSTALL_DIR}" "${SERVERS_DIR}"

USE_PREBUILT="no"
if [[ -x "${SCRIPT_DIR}/gameserver-gui" && ! -f "${SCRIPT_DIR}/Cargo.toml" ]]; then
  USE_PREBUILT="yes"
fi

if [[ "${USE_PREBUILT}" == "yes" ]]; then
  info "Installiere vorkompilierte Binary..."
  install -o "${TARGET_USER}" -g "${TARGET_USER}" -m 0755 "${SCRIPT_DIR}/gameserver-gui" "${INSTALL_DIR}/gameserver-gui"
else
  info "Kopiere Quellcode nach ${SRC_DIR}..."
  if [[ "${SCRIPT_DIR}" != "${SRC_DIR}" ]]; then
    mkdir -p "${SRC_DIR}"
    rm -rf "${SRC_DIR}/src" "${SRC_DIR}/frontend"
    cp -a "${SCRIPT_DIR}/Cargo.toml" "${SRC_DIR}/"
    [[ -f "${SCRIPT_DIR}/Cargo.lock" ]] && cp -a "${SCRIPT_DIR}/Cargo.lock" "${SRC_DIR}/"
    cp -a "${SCRIPT_DIR}/src" "${SCRIPT_DIR}/frontend" "${SRC_DIR}/"
    chown -R "${TARGET_USER}:${TARGET_USER}" "${SRC_DIR}"
  fi

  info "Prüfe/installiere Rust-Toolchain für Benutzer '${TARGET_USER}'..."
  su - "${TARGET_USER}" -c "
    set -e
    if [ ! -x \"\$HOME/.cargo/bin/cargo\" ]; then
      curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    fi
    export PATH=\"\$HOME/.cargo/bin:\$PATH\"
    cd '${SRC_DIR}'
    cargo test
    cargo build --release
  "

  if systemctl is-active --quiet gameserver-gui 2>/dev/null; then
    info "Stoppe laufenden gameserver-gui-Dienst für Binary-Update..."
    systemctl stop gameserver-gui
  fi
  install -o "${TARGET_USER}" -g "${TARGET_USER}" -m 0755 \
    "${SRC_DIR}/target/release/gameserver-gui" "${INSTALL_DIR}/gameserver-gui"
fi
ok "Single Binary installiert: ${INSTALL_DIR}/gameserver-gui"

# 8. Optionales Passwort direkt initialisieren (ohne im systemd-Service zu stehen)
if [[ -n "${GUI_PASSWORD}" ]]; then
  info "Setze gewünschtes Login-Passwort in ${CONFIG_FILE}..."
  su - "${TARGET_USER}" -c "
    GAMESERVER_GUI_SERVERS_DIR='${SERVERS_DIR}' \
    GAMESERVER_GUI_PASSWORD='${GUI_PASSWORD}' \
    timeout 2 '${INSTALL_DIR}/gameserver-gui' --bind 127.0.0.1:0 --config '${CONFIG_FILE}' >/dev/null 2>&1 || true
  "
  ok "Passwort gespeichert."
fi

# 9. Eingeschränkte sudoers-Regeln für Host-Power & Dienst-/RAM-Steuerung
if [[ "${ENABLE_POWER}" == "yes" ]]; then
  SYSTEMCTL_BIN="$(command -v systemctl)"
  JOURNALCTL_BIN="$(command -v journalctl)"
  cat <<EOF > /etc/sudoers.d/gameserver-gui-power
${TARGET_USER} ALL=(root) NOPASSWD: ${SYSTEMCTL_BIN} reboot, ${SYSTEMCTL_BIN} poweroff
EOF
  chmod 0440 /etc/sudoers.d/gameserver-gui-power

  cat <<EOF > /etc/sudoers.d/gameserver-gui-services
${TARGET_USER} ALL=(root) NOPASSWD: ${SYSTEMCTL_BIN} start tailscaled, ${SYSTEMCTL_BIN} stop tailscaled, ${SYSTEMCTL_BIN} enable tailscaled, ${SYSTEMCTL_BIN} disable tailscaled, ${SYSTEMCTL_BIN} start smbd, ${SYSTEMCTL_BIN} stop smbd, ${SYSTEMCTL_BIN} restart smbd, ${SYSTEMCTL_BIN} enable smbd, ${SYSTEMCTL_BIN} disable smbd, ${SYSTEMCTL_BIN} start winbind, ${SYSTEMCTL_BIN} stop winbind, ${SYSTEMCTL_BIN} enable winbind, ${SYSTEMCTL_BIN} disable winbind, ${SYSTEMCTL_BIN} start nmbd, ${SYSTEMCTL_BIN} stop nmbd, ${SYSTEMCTL_BIN} enable nmbd, ${SYSTEMCTL_BIN} disable nmbd, ${SYSTEMCTL_BIN} start ssh, ${SYSTEMCTL_BIN} stop ssh, ${SYSTEMCTL_BIN} enable ssh, ${SYSTEMCTL_BIN} disable ssh, ${SYSTEMCTL_BIN} restart gameserver-gui, ${JOURNALCTL_BIN} --vacuum-size=16M
EOF
  chmod 0440 /etc/sudoers.d/gameserver-gui-services
  ok "Eingeschränkte sudoers-Regeln eingerichtet (Power & Dienste/RAM)."
fi

# 10. systemd-Dienst einrichten & starten
info "Richte systemd-Dienst gameserver-gui.service ein..."
cat <<EOF > /etc/systemd/system/gameserver-gui.service
[Unit]
Description=Ultra-Light Gameserver Web-GUI
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${TARGET_USER}
Group=${TARGET_USER}
WorkingDirectory=${INSTALL_DIR}
Environment="GAMESERVER_GUI_SERVERS_DIR=${SERVERS_DIR}"
ExecStart=${INSTALL_DIR}/gameserver-gui --bind 0.0.0.0:${BIND_PORT} --config ${CONFIG_FILE}
Restart=on-failure
RestartSec=5
TimeoutStopSec=25

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable --now gameserver-gui
sleep 2

if ! systemctl is-active --quiet gameserver-gui; then
  journalctl -u gameserver-gui -n 30 --no-pager || true
  error "Dienst gameserver-gui konnte nicht gestartet werden."
fi
ok "Dienst gameserver-gui läuft und ist für den Autostart aktiviert."

# 11. Optional: UFW-Regel falls Firewall aktiv ist
if command -v ufw >/dev/null 2>&1 && ufw status | grep -qi "Status: active"; then
  info "UFW Firewall aktiv – gebe Port ${BIND_PORT}/tcp frei..."
  ufw allow "${BIND_PORT}/tcp" >/dev/null
  ok "Port ${BIND_PORT}/tcp in UFW freigegeben."
fi

# 12. Abschlussübersicht
LAN_IP="$(hostname -I 2>/dev/null | awk '{print $1}')"
LAN_IP="${LAN_IP:-<SERVER-IP>}"
MAIN_PID="$(systemctl show -p MainPID --value gameserver-gui)"
RSS_KB="$(awk '/^VmRSS:/ {print $2}' "/proc/${MAIN_PID}/status" 2>/dev/null || echo "?")"
GENERATED_PW="$(journalctl -u gameserver-gui -n 25 --no-pager 2>/dev/null | sed -n 's/.*Initiales Login-Passwort: //p' | tail -n 1 || true)"

echo ""
echo "=================================================================="
echo "  Installation erfolgreich abgeschlossen!"
echo "=================================================================="
echo "  Web-GUI URL:     http://${LAN_IP}:${BIND_PORT}"
if [[ -n "${GUI_PASSWORD}" ]]; then
  echo "  Login-Passwort:  (dein festgelegtes Passwort)"
elif [[ -n "${GENERATED_PW}" ]]; then
  echo "  Login-Passwort:  ${GENERATED_PW}"
else
  echo "  Login-Passwort:  (bestehende config.json unverändert)"
fi
echo "  Konfiguration:   ${CONFIG_FILE}"
echo "  Server-Ordner:   ${SERVERS_DIR}"
echo "  Live RAM-Bedarf: ${RSS_KB} kB VmRSS (PID ${MAIN_PID})"
echo "=================================================================="
echo "  Nützliche Befehle:"
echo "    sudo systemctl status gameserver-gui"
echo "    sudo journalctl -u gameserver-gui -f"
echo "=================================================================="
