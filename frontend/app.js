(() => {
  'use strict';

  const EXPLORER_ROOT_ID = '_root';

  const state = {
    authenticated: false,
    host: null,
    serverTime: '',
    servers: [],
    view: 'dashboard', // 'dashboard' | 'home' | 'terminal' | 'server'
    selectedId: null,
    pendingRestartId: null,
    pendingDeleteId: null,
    draggingServerId: null,
    activeTab: 'console',
    currentPath: '',
    homePath: '',
    homeRootDir: '',
    schedule: {
      serverId: null,
      dirty: false,
      days: [1, 2, 3, 4, 5, 6, 7],
      times: ['04:00'],
    },
    ws: null,
    wsReconnectTimer: null,
    termWs: null,
    termTarget: '_root',
    termPath: '',
    termPendingCmd: null,
    termHistory: [],
    termHistoryIdx: -1,
    pollTimer: null,
    cmdHistory: [],
    cmdHistoryIdx: -1,
    editor: {
      open: false,
      targetId: null,
      path: '',
      original: '',
      dirty: false,
    },
  };

  const $ = (id) => document.getElementById(id);

  // ---------- Utilities ----------
  function formatBytes(bytes) {
    if (!bytes || bytes <= 0) return '0 B';
    const units = ['B', 'KB', 'MB', 'GB', 'TB'];
    const i = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
    const val = bytes / Math.pow(1024, i);
    return `${val >= 100 || i === 0 ? val.toFixed(0) : val.toFixed(1)} ${units[i]}`;
  }

  function formatRate(bytesPerSec) {
    const bps = bytesPerSec || 0;
    if (bps < 1024) return `${bps} B/s`;
    if (bps < 1024 * 1024) return `${(bps / 1024).toFixed(bps >= 100 * 1024 ? 0 : 1)} KB/s`;
    if (bps < 1024 * 1024 * 1024) return `${(bps / (1024 * 1024)).toFixed(1)} MB/s`;
    return `${(bps / (1024 * 1024 * 1024)).toFixed(2)} GB/s`;
  }

  function formatUptime(startedAt) {
    if (!startedAt) return '–';
    const sec = Math.max(0, Math.floor(Date.now() / 1000) - startedAt);
    const d = Math.floor(sec / 86400);
    const h = Math.floor((sec % 86400) / 3600);
    const m = Math.floor((sec % 3600) / 60);
    const s = sec % 60;
    if (d > 0) return `${d}d ${h}h ${m}m`;
    if (h > 0) return `${h}h ${m}m ${s}s`;
    if (m > 0) return `${m}m ${s}s`;
    return `${s}s`;
  }

  function formatDate(ts) {
    if (!ts) return '–';
    return new Intl.DateTimeFormat('de-DE', {
      dateStyle: 'short',
      timeStyle: 'short',
    }).format(new Date(ts * 1000));
  }

  function statusLabel(status) {
    switch (status) {
      case 'running': return 'Läuft';
      case 'starting': return 'Startet…';
      case 'stopping': return 'Stoppt…';
      default: return 'Gestoppt';
    }
  }

  function stripAnsi(str) {
    return str.replace(/\x1b\[[0-9;]*[a-zA-Z]/g, '');
  }

  function toast(msg, type = 'info') {
    const el = document.createElement('div');
    el.className = `toast ${type}`;
    el.textContent = msg;
    $('toast-container').appendChild(el);
    setTimeout(() => el.remove(), 4000);
  }

  async function api(url, opts = {}) {
    const headers = Object.assign({}, opts.headers || {});
    if (opts.body && !(opts.body instanceof FormData)) {
      headers['Content-Type'] = 'application/json';
    }
    const res = await fetch(url, { ...opts, headers, credentials: 'same-origin' });
    if (res.status === 401 && !url.includes('/api/auth/')) {
      if (typeof waitingForRestart !== 'undefined' && waitingForRestart) {
        window.location.reload();
        return {};
      }
      showLogin();
      throw new Error('Sitzung abgelaufen.');
    }
    const text = await res.text();
    let data = {};
    try { data = text ? JSON.parse(text) : {}; } catch { data = { error: text }; }
    if (!res.ok) {
      throw new Error(data.error || `HTTP ${res.status}`);
    }
    return data;
  }

  // ---------- Custom Confirm / Prompt Dialog ----------
  function showDialog({ title, message, inputDefault = null, confirmText = 'OK', danger = false }) {
    return new Promise((resolve) => {
      const modal = $('dialog-modal');
      $('dialog-title').textContent = title;
      $('dialog-message').textContent = message;
      const inputWrap = $('dialog-input-wrap');
      const input = $('dialog-input');
      const confirmBtn = $('dialog-confirm');

      confirmBtn.textContent = confirmText;
      confirmBtn.className = danger ? 'btn btn-danger' : 'btn btn-primary';

      if (inputDefault !== null) {
        inputWrap.classList.remove('hidden');
        input.value = inputDefault;
        input.required = true;
      } else {
        inputWrap.classList.add('hidden');
        input.required = false;
      }

      modal.classList.remove('hidden');
      if (inputDefault !== null) {
        setTimeout(() => { input.focus(); input.select(); }, 20);
      } else {
        setTimeout(() => confirmBtn.focus(), 20);
      }

      const cleanup = (val) => {
        modal.classList.add('hidden');
        $('dialog-form').onsubmit = null;
        $('dialog-cancel').onclick = null;
        $('dialog-close-x').onclick = null;
        resolve(val);
      };

      $('dialog-form').onsubmit = (e) => {
        e.preventDefault();
        cleanup(inputDefault !== null ? input.value.trim() : true);
      };
      $('dialog-cancel').onclick = () => cleanup(null);
      $('dialog-close-x').onclick = () => cleanup(null);
    });
  }

  // ---------- Auth ----------
  function showLogin() {
    state.authenticated = false;
    stopPolling();
    closeWs();
    closeTermWs();
    $('app-view').classList.add('hidden');
    $('login-view').classList.remove('hidden');
    $('login-password').value = '';
    $('login-error').classList.add('hidden');
    setTimeout(() => $('login-password').focus(), 30);
  }

  function showApp() {
    state.authenticated = true;
    $('login-view').classList.add('hidden');
    $('app-view').classList.remove('hidden');
    loadServers(false);
    homeExplorer.load(state.homePath);
    loadTailscaleStatus(true);
    loadSambaStatus(true);
    startPolling();
  }

  async function checkAuth() {
    try {
      const res = await api('/api/auth/status');
      if (res.authenticated) showApp();
      else showLogin();
    } catch {
      showLogin();
    }
  }

  $('login-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const errEl = $('login-error');
    errEl.classList.add('hidden');
    try {
      await api('/api/auth/login', {
        method: 'POST',
        body: JSON.stringify({ password: $('login-password').value }),
      });
      showApp();
    } catch (err) {
      errEl.textContent = err.message;
      errEl.classList.remove('hidden');
    }
  });

  $('btn-logout').addEventListener('click', async () => {
    try { await api('/api/auth/logout', { method: 'POST' }); } catch {}
    showLogin();
  });

  // Host Power Controls (Debian Server Neustart / Herunterfahren)
  $('btn-host-reboot').addEventListener('click', async () => {
    const ok = await showDialog({
      title: 'Server neu starten',
      message: 'Möchtest du den gesamten Debian-Server wirklich neu starten? Alle laufenden Gameserver werden vorher sauber gestoppt.',
      confirmText: 'Jetzt neu starten',
      danger: true,
    });
    if (!ok) return;
    try {
      const res = await api('/api/host/reboot', { method: 'POST' });
      toast(res.message || 'Server wird neu gestartet…', 'info');
    } catch (err) {
      toast(err.message, 'error');
    }
  });

  $('btn-host-shutdown').addEventListener('click', async () => {
    const ok = await showDialog({
      title: 'Server herunterfahren',
      message: 'Möchtest du den gesamten Debian-Server wirklich herunterfahren? Alle laufenden Gameserver werden sauber gestoppt und der Server ist danach nicht mehr erreichbar.',
      confirmText: 'Jetzt herunterfahren',
      danger: true,
    });
    if (!ok) return;
    try {
      const res = await api('/api/host/shutdown', { method: 'POST' });
      toast(res.message || 'Server wird heruntergefahren…', 'info');
    } catch (err) {
      toast(err.message, 'error');
    }
  });

  // Password Change Modal
  $('btn-change-password').addEventListener('click', () => {
    $('password-form').reset();
    $('pw-error').classList.add('hidden');
    $('password-modal').classList.remove('hidden');
  });

  $('password-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const errEl = $('pw-error');
    errEl.classList.add('hidden');
    const cur = $('pw-current').value;
    const nw = $('pw-new').value;
    const conf = $('pw-confirm').value;
    if (nw !== conf) {
      errEl.textContent = 'Die neuen Passwörter stimmen nicht überein.';
      errEl.classList.remove('hidden');
      return;
    }
    try {
      await api('/api/auth/password', {
        method: 'POST',
        body: JSON.stringify({ current_password: cur, new_password: nw }),
      });
      $('password-modal').classList.add('hidden');
      toast('Passwort erfolgreich geändert.', 'success');
    } catch (err) {
      errEl.textContent = err.message;
      errEl.classList.remove('hidden');
    }
  });

  // ---------- Polling & Server List ----------
  function startPolling() {
    stopPolling();
    state.pollTimer = setInterval(() => {
      if (state.authenticated) loadServers(false);
    }, 2500);
  }

  function stopPolling() {
    if (state.pollTimer) {
      clearInterval(state.pollTimer);
      state.pollTimer = null;
    }
  }

  async function loadServers(refreshDisk = false) {
    try {
      const url = refreshDisk ? '/api/servers?refresh_disk=true' : '/api/servers';
      const data = await api(url);
      state.host = data.host;
      state.serverTime = data.server_time || '';
      state.wineInstalled = !!data.wine_installed;
      if (data.servers_root) {
        state.homeRootDir = data.servers_root;
      }
      state.servers = data.servers || [];
      renderHostMetrics();
      renderSidebar();

      if (state.selectedId && !state.servers.some((s) => s.id === state.selectedId)) {
        state.selectedId = null;
        if (state.view === 'server') state.view = 'dashboard';
        closeWs();
      }
      renderSelectedServer();
    } catch (err) {
      if (state.authenticated) console.error(err);
    }
  }

  function renderHostMetrics() {
    if (!state.host) return;
    const cpuPct = Math.max(0, Math.min(100, state.host.cpu_percent || 0));
    $('host-cpu').textContent = `${cpuPct.toFixed(1)}% (${state.host.cpu_cores}C)`;
    const cpuFill = $('host-cpu-fill');
    cpuFill.style.width = `${cpuPct.toFixed(1)}%`;
    cpuFill.className = `metric-fill ${cpuPct >= 90 ? 'crit' : cpuPct >= 75 ? 'warn' : 'cpu'}`;

    const ramTotal = state.host.ram_total_bytes || 0;
    const ramUsed = state.host.ram_used_bytes || 0;
    const ramPct = ramTotal > 0 ? Math.max(0, Math.min(100, (ramUsed / ramTotal) * 100)) : 0;
    $('host-ram').textContent = ramTotal > 0
      ? `${formatBytes(ramUsed)} / ${formatBytes(ramTotal)} (${ramPct.toFixed(0)}%)`
      : '–';
    const ramFill = $('host-ram-fill');
    ramFill.style.width = `${ramPct.toFixed(1)}%`;
    ramFill.className = `metric-fill ${ramPct >= 90 ? 'crit' : ramPct >= 75 ? 'warn' : 'ram'}`;

    const netRx = state.host.net_rx_bytes_per_sec || 0;
    const netTx = state.host.net_tx_bytes_per_sec || 0;
    const netPct = Math.max(0, Math.min(100, state.host.net_percent || 0));
    const linkMbps = state.host.net_link_mbps || 1000;
    $('host-net').textContent = `↓ ${formatRate(netRx)} ↑ ${formatRate(netTx)}`;
    $('host-net-pill').title = `Netzwerkauslastung: ${netPct.toFixed(1)}% (${linkMbps} Mbit/s Link) • Down ${formatRate(netRx)} / Up ${formatRate(netTx)}`;
    const netFill = $('host-net-fill');
    netFill.style.width = `${netPct.toFixed(1)}%`;
    netFill.className = `metric-fill ${netPct >= 90 ? 'crit' : netPct >= 75 ? 'warn' : 'net'}`;
  }

  async function persistServerOrder(newServers) {
    state.servers = newServers;
    renderSidebar();
    if (state.view === 'dashboard') renderDashboard();
    try {
      await api('/api/servers/reorder', {
        method: 'PUT',
        body: JSON.stringify({ ids: state.servers.map((s) => s.id) }),
      });
    } catch (err) {
      toast(`Reihenfolge konnte nicht gespeichert werden: ${err.message}`, 'error');
      loadServers(false);
    }
  }

  function moveServerByOffset(idx, delta) {
    const targetIdx = idx + delta;
    if (targetIdx < 0 || targetIdx >= state.servers.length) return;
    const copy = [...state.servers];
    const [moved] = copy.splice(idx, 1);
    copy.splice(targetIdx, 0, moved);
    persistServerOrder(copy);
  }

  function renderSidebar() {
    $('btn-nav-dashboard').classList.toggle('active', state.view === 'dashboard');
    $('btn-nav-home').classList.toggle('active', state.view === 'home');
    $('btn-nav-terminal').classList.toggle('active', state.view === 'terminal');
    $('btn-nav-tailscale').classList.toggle('active', state.view === 'tailscale');
    $('btn-nav-smb').classList.toggle('active', state.view === 'samba');
    $('btn-nav-services').classList.toggle('active', state.view === 'services');
    $('btn-nav-update').classList.toggle('active', state.view === 'update');

    // Avoid rebuilding sidebar DOM while actively dragging a server item
    if (state.draggingServerId) return;

    const list = $('server-list');
    list.innerHTML = '';
    if (state.servers.length === 0) {
      const empty = document.createElement('div');
      empty.className = 'muted';
      empty.style.padding = '14px 10px';
      empty.style.fontSize = '12.5px';
      empty.textContent = 'Noch keine Server konfiguriert.';
      list.appendChild(empty);
      return;
    }

    state.servers.forEach((srv, idx) => {
      const item = document.createElement('div');
      item.className = `server-item${state.view === 'server' && srv.id === state.selectedId ? ' active' : ''}`;
      item.draggable = state.servers.length > 1;
      item.dataset.id = srv.id;
      item.onclick = () => selectServer(srv.id);

      // Drag & Drop handlers
      item.addEventListener('dragstart', (e) => {
        state.draggingServerId = srv.id;
        item.classList.add('dragging');
        e.dataTransfer.effectAllowed = 'move';
        e.dataTransfer.setData('text/plain', srv.id);
      });
      item.addEventListener('dragend', () => {
        state.draggingServerId = null;
        item.classList.remove('dragging');
        list.querySelectorAll('.server-item').forEach((el) => {
          el.classList.remove('drag-over-top', 'drag-over-bottom');
        });
      });
      item.addEventListener('dragover', (e) => {
        if (!state.draggingServerId || state.draggingServerId === srv.id) return;
        e.preventDefault();
        e.dataTransfer.dropEffect = 'move';
        const rect = item.getBoundingClientRect();
        const before = (e.clientY - rect.top) < rect.height / 2;
        item.classList.toggle('drag-over-top', before);
        item.classList.toggle('drag-over-bottom', !before);
      });
      item.addEventListener('dragleave', () => {
        item.classList.remove('drag-over-top', 'drag-over-bottom');
      });
      item.addEventListener('drop', (e) => {
        e.preventDefault();
        const fromId = state.draggingServerId || e.dataTransfer.getData('text/plain');
        item.classList.remove('drag-over-top', 'drag-over-bottom');
        if (!fromId || fromId === srv.id) return;
        const rect = item.getBoundingClientRect();
        const insertBefore = (e.clientY - rect.top) < rect.height / 2;

        const copy = [...state.servers];
        const fromIdx = copy.findIndex((s) => s.id === fromId);
        if (fromIdx === -1) return;
        const [moved] = copy.splice(fromIdx, 1);
        let toIdx = copy.findIndex((s) => s.id === srv.id);
        if (!insertBefore) toIdx += 1;
        copy.splice(toIdx, 0, moved);
        state.draggingServerId = null;
        persistServerOrder(copy);
      });

      const top = document.createElement('div');
      top.className = 'server-item-top';

      if (state.servers.length > 1) {
        const grip = document.createElement('span');
        grip.className = 'drag-grip';
        grip.title = 'Ziehen zum Sortieren';
        grip.textContent = '⋮⋮';
        top.appendChild(grip);
      }

      const dot = document.createElement('span');
      dot.className = `status-dot ${srv.runtime.status}`;
      const name = document.createElement('span');
      name.className = 'server-item-name';
      name.textContent = srv.name;
      name.title = srv.name;
      top.append(dot, name);

      if (state.servers.length > 1) {
        const btns = document.createElement('div');
        btns.className = 'reorder-btns';
        const upBtn = document.createElement('button');
        upBtn.type = 'button';
        upBtn.className = 'reorder-btn';
        upBtn.title = 'Nach oben verschieben';
        upBtn.textContent = '↑';
        upBtn.disabled = idx === 0;
        upBtn.onclick = (e) => {
          e.stopPropagation();
          moveServerByOffset(idx, -1);
        };
        const downBtn = document.createElement('button');
        downBtn.type = 'button';
        downBtn.className = 'reorder-btn';
        downBtn.title = 'Nach unten verschieben';
        downBtn.textContent = '↓';
        downBtn.disabled = idx === state.servers.length - 1;
        downBtn.onclick = (e) => {
          e.stopPropagation();
          moveServerByOffset(idx, 1);
        };
        btns.append(upBtn, downBtn);
        top.appendChild(btns);
      }

      const stats = document.createElement('div');
      stats.className = 'server-item-stats';
      if (srv.runtime.status === 'running') {
        stats.classList.add('running');
        const cpuSpan = document.createElement('span');
        cpuSpan.className = 'stat-chip';
        cpuSpan.innerHTML = `<span>CPU</span><b>${srv.resources.cpu_percent.toFixed(1)}%</b>`;

        const ramSpan = document.createElement('span');
        ramSpan.className = 'stat-chip';
        ramSpan.innerHTML = `<span>RAM</span><b>${formatBytes(srv.resources.ram_bytes)}</b>`;

        const diskSpan = document.createElement('span');
        diskSpan.className = srv.players ? 'stat-chip' : 'stat-chip full-row';
        diskSpan.innerHTML = `<span>Speicher</span><b>${formatBytes(srv.resources.dir_size_bytes)}</b>`;

        if (srv.players) {
          const plSpan = document.createElement('span');
          plSpan.className = `stat-chip${srv.players.online > 0 ? ' players-online' : ''}`;
          const maxTxt = srv.players.max > 0 ? `/${srv.players.max}` : '';
          plSpan.innerHTML = `<span>Spieler</span><b>${srv.players.online}${maxTxt}</b>`;
          if (srv.players.names && srv.players.names.length > 0) {
            plSpan.title = `Online: ${srv.players.names.join(', ')}`;
          }
          stats.append(cpuSpan, ramSpan, diskSpan, plSpan);
        } else {
          stats.append(cpuSpan, ramSpan, diskSpan);
        }
      } else {
        const left = document.createElement('span');
        left.className = 'stat-chip';
        left.textContent = statusLabel(srv.runtime.status);

        const right = document.createElement('span');
        right.className = 'stat-chip';
        right.innerHTML = `Speicher <b>${formatBytes(srv.resources.dir_size_bytes)}</b>`;

        stats.append(left, right);
      }

      item.append(top, stats);
      list.appendChild(item);
    });
  }

  function getSelectedServer() {
    return state.servers.find((s) => s.id === state.selectedId) || null;
  }

  function selectDashboard() {
    state.view = 'dashboard';
    state.selectedId = null;
    closeWs();
    renderSidebar();
    renderSelectedServer();
  }

  function selectHome() {
    state.view = 'home';
    state.selectedId = null;
    closeWs();
    renderSidebar();
    renderSelectedServer();
    homeExplorer.load(state.homePath);
  }

  function selectTailscale() {
    state.view = 'tailscale';
    state.selectedId = null;
    closeWs();
    renderSidebar();
    renderSelectedServer();
    loadTailscaleStatus(false);
  }

  function selectSamba() {
    state.view = 'samba';
    state.selectedId = null;
    closeWs();
    renderSidebar();
    renderSelectedServer();
    loadSambaStatus(false);
  }

  function selectServices() {
    state.view = 'services';
    state.selectedId = null;
    closeWs();
    renderSidebar();
    renderSelectedServer();
    loadServicesOverview(false);
  }

  function selectUpdate() {
    state.view = 'update';
    state.selectedId = null;
    closeWs();
    renderSidebar();
    renderSelectedServer();
    loadUpdateStatus(false);
  }

  function openTerminalView(target = EXPLORER_ROOT_ID, path = '', initialCmd = null, forceReconnect = false) {
    const needReconnect = forceReconnect
      || !state.termWs
      || state.termWs.readyState !== WebSocket.OPEN
      || state.termTarget !== target
      || state.termPath !== path;

    state.view = 'terminal';
    state.selectedId = null;
    state.termTarget = target;
    state.termPath = path;
    closeWs();
    renderSidebar();
    renderSelectedServer();

    if (needReconnect) {
      state.termPendingCmd = initialCmd;
      connectTermWs(target, path);
    } else if (initialCmd) {
      sendTermInput(initialCmd + '\r');
    }
    setTimeout(() => $('term-screen').focus(), 40);
  }

  $('btn-brand-home').addEventListener('click', selectDashboard);
  $('btn-nav-dashboard').addEventListener('click', selectDashboard);
  $('btn-nav-home').addEventListener('click', selectHome);
  $('btn-dash-add').addEventListener('click', () => openServerModal(null));
  $('btn-dash-refresh').addEventListener('click', () => {
    toast('Aktualisiere Übersicht & Speichergrößen…', 'info');
    loadServers(true);
  });
  $('btn-nav-terminal').addEventListener('click', () => {
    openTerminalView(state.termTarget || EXPLORER_ROOT_ID, state.termPath || '', null, false);
  });
  $('btn-nav-tailscale').addEventListener('click', selectTailscale);
  $('btn-nav-update').addEventListener('click', selectUpdate);

  // ---------- ULG Manager Self-Update ----------
  let lastUpdateStatus = null;
  let selectedUpdateFile = null;
  let updatePollTimer = null;
  let waitingForRestart = false;
  let preUpdateBinaryMtime = 0;

  function updatePhaseBadge(phase) {
    switch (phase) {
      case 'extracting': return { text: 'Entpacken…', cls: 'starting' };
      case 'testing': return { text: 'Tests laufen…', cls: 'starting' };
      case 'building': return { text: 'Kompiliert…', cls: 'starting' };
      case 'installing': return { text: 'Installiert…', cls: 'starting' };
      case 'restarting': return { text: 'Neustart…', cls: 'running' };
      case 'error': return { text: 'Fehler', cls: 'warning' };
      default: return { text: 'Bereit', cls: 'stopped' };
    }
  }

  function isUpdateBusy(phase) {
    return ['extracting', 'testing', 'building', 'installing', 'restarting'].includes(phase);
  }

  function stopUpdatePolling() {
    if (updatePollTimer) {
      clearInterval(updatePollTimer);
      updatePollTimer = null;
    }
  }

  function startUpdatePolling() {
    if (updatePollTimer) return;
    updatePollTimer = setInterval(async () => {
      if (waitingForRestart) {
        try {
          const res = await fetch('/api/system/update/status', { credentials: 'same-origin' });
          if (res.status === 401) {
            // New instance booted and session store was reset -> reload into new ULG Manager!
            stopUpdatePolling();
            waitingForRestart = false;
            toast('ULG Manager wurde erfolgreich aktualisiert!', 'success');
            setTimeout(() => window.location.reload(), 600);
            return;
          }
          if (res.ok) {
            const st = await res.json();
            if (st.phase === 'idle' || (preUpdateBinaryMtime > 0 && st.binary_mtime !== preUpdateBinaryMtime)) {
              stopUpdatePolling();
              waitingForRestart = false;
              toast('ULG Manager wurde erfolgreich aktualisiert!', 'success');
              setTimeout(() => window.location.reload(), 600);
              return;
            }
          }
        } catch {
          // Server is restarting right now – keep polling until it comes back
        }
        return;
      }

      if (state.view !== 'update' && (!lastUpdateStatus || !isUpdateBusy(lastUpdateStatus.phase))) {
        stopUpdatePolling();
        return;
      }
      await loadUpdateStatus(true);
    }, 1200);
  }

  function renderUpdateView(st) {
    lastUpdateStatus = st;
    $('upd-sum-version').textContent = `v${st.version || '1.0.0'}`;
    $('upd-sum-mtime').textContent = st.binary_mtime ? `Build: ${formatDate(st.binary_mtime)}` : 'Build: –';
    $('upd-sum-cargo').textContent = st.cargo_available ? 'Rust / Cargo bereit' : 'Cargo fehlt';
    $('upd-sum-srcdir').textContent = st.src_dir || '–';
    $('upd-sum-srcdir').title = st.src_dir || '';

    const running = st.running_servers || [];
    $('upd-sum-running').textContent = String(running.length);
    $('upd-sum-running-sub').textContent = running.length > 0
      ? 'Bitte zuerst stoppen'
      : 'Bereit für Update';
    $('upd-sum-backup').textContent = st.backup_available ? 'Vorhanden (.bak)' : 'Noch kein Backup';

    $('btn-upd-rollback').classList.toggle('hidden', !st.backup_available || isUpdateBusy(st.phase));

    const warnEl = $('upd-running-warn');
    if (running.length > 0) {
      $('upd-running-names').textContent = running.join(', ');
      warnEl.classList.remove('hidden');
    } else {
      warnEl.classList.add('hidden');
    }

    const errEl = $('upd-error-banner');
    if (st.error) {
      errEl.textContent = st.error;
      errEl.classList.remove('hidden');
    } else {
      errEl.classList.add('hidden');
    }

    const restartBanner = $('upd-restart-banner');
    restartBanner.classList.toggle('hidden', st.phase !== 'restarting' && !waitingForRestart);

    const badge = updatePhaseBadge(st.phase);
    const badgeEl = $('upd-phase-badge');
    badgeEl.className = `badge ${badge.cls}`;
    badgeEl.textContent = badge.text;
    $('upd-status-msg').textContent = st.message || 'Bereit für Update-Paket.';

    // Stepper
    const steps = $('upd-stepper').querySelectorAll('.upd-step');
    steps.forEach((el) => {
      const n = parseInt(el.dataset.step, 10);
      el.classList.remove('active', 'done', 'error');
      if (st.phase === 'error') {
        if (n < st.step) el.classList.add('done');
        else if (n === st.step) el.classList.add('error');
      } else if (st.step > 0) {
        if (n < st.step) el.classList.add('done');
        else if (n === st.step) el.classList.add('active');
      }
    });

    // Live build log
    const logEl = $('upd-log');
    if (st.logs && st.logs.length > 0) {
      const atBottom = (logEl.scrollHeight - logEl.scrollTop - logEl.clientHeight) < 36;
      logEl.textContent = st.logs.join('\n');
      logEl.classList.remove('hidden');
      if (atBottom) logEl.scrollTop = logEl.scrollHeight;
    } else {
      logEl.classList.add('hidden');
    }

    const busy = isUpdateBusy(st.phase) || waitingForRestart;
    $('btn-upd-start').disabled = busy || !selectedUpdateFile || !st.cargo_available || running.length > 0;

    if (st.phase === 'restarting') {
      waitingForRestart = true;
      startUpdatePolling();
    } else if (busy) {
      startUpdatePolling();
    } else if (!waitingForRestart) {
      stopUpdatePolling();
    }
  }

  async function loadUpdateStatus(silent = false) {
    try {
      const st = await api('/api/system/update/status');
      renderUpdateView(st);
    } catch (err) {
      if (!silent) toast(err.message, 'error');
    }
  }

  function setSelectedUpdateFile(file) {
    if (!file) {
      selectedUpdateFile = null;
      $('upd-dropzone').classList.remove('has-file');
      $('upd-drop-title').textContent = 'Update-Paket hier ablegen oder klicken zum Auswählen';
      $('upd-drop-sub').innerHTML = 'Unterstützt <code>gameserver-gui.tar.gz</code>, <code>.tgz</code> oder <code>Gameserver_WebGUI.zip</code> (max. 150 MB)';
      if (lastUpdateStatus) renderUpdateView(lastUpdateStatus);
      return;
    }
    const lower = file.name.toLowerCase();
    if (!lower.endsWith('.tar.gz') && !lower.endsWith('.tgz') && !lower.endsWith('.zip')) {
      toast('Bitte wähle eine .tar.gz-, .tgz- oder .zip-Datei aus.', 'error');
      return;
    }
    selectedUpdateFile = file;
    $('upd-dropzone').classList.add('has-file');
    $('upd-drop-title').textContent = file.name;
    $('upd-drop-sub').textContent = `${formatBytes(file.size)} – bereit zur Installation`;
    if (lastUpdateStatus) renderUpdateView(lastUpdateStatus);
    else $('btn-upd-start').disabled = false;
  }

  const updDropzone = $('upd-dropzone');
  const updFileInput = $('upd-file-input');
  updDropzone.addEventListener('click', () => updFileInput.click());
  updDropzone.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      updFileInput.click();
    }
  });
  updFileInput.addEventListener('change', () => {
    if (updFileInput.files && updFileInput.files[0]) {
      setSelectedUpdateFile(updFileInput.files[0]);
    }
  });
  updDropzone.addEventListener('dragover', (e) => {
    e.preventDefault();
    updDropzone.classList.add('drag-over');
  });
  updDropzone.addEventListener('dragleave', () => {
    updDropzone.classList.remove('drag-over');
  });
  updDropzone.addEventListener('drop', (e) => {
    e.preventDefault();
    updDropzone.classList.remove('drag-over');
    if (e.dataTransfer?.files && e.dataTransfer.files[0]) {
      setSelectedUpdateFile(e.dataTransfer.files[0]);
    }
  });

  $('btn-upd-refresh').addEventListener('click', () => loadUpdateStatus(false));

  $('btn-upd-start').addEventListener('click', async () => {
    if (!selectedUpdateFile) return;
    const ok = await showDialog({
      title: 'ULG Manager aktualisieren',
      message: `Möchtest du das Update-Paket "${selectedUpdateFile.name}" jetzt hochladen, testen, kompilieren und automatisch installieren? ULG Manager startet am Ende kurz neu.`,
      confirmText: 'Jetzt aktualisieren',
    });
    if (!ok) return;

    preUpdateBinaryMtime = lastUpdateStatus?.binary_mtime || 0;
    $('upd-error-banner').classList.add('hidden');
    $('btn-upd-start').disabled = true;

    const barWrap = $('upd-upload-bar-wrap');
    const barFill = $('upd-upload-fill');
    const barPct = $('upd-upload-pct');
    const barLbl = $('upd-upload-label');
    barWrap.classList.remove('hidden');
    barFill.style.width = '0%';
    barPct.textContent = '0%';
    barLbl.textContent = `Lade ${selectedUpdateFile.name} hoch…`;

    const fd = new FormData();
    fd.append('file', selectedUpdateFile, selectedUpdateFile.name);

    const xhr = new XMLHttpRequest();
    xhr.open('POST', '/api/system/update/upload', true);
    xhr.withCredentials = true;

    xhr.upload.onprogress = (ev) => {
      if (ev.lengthComputable) {
        const pct = Math.min(100, Math.round((ev.loaded / ev.total) * 100));
        barFill.style.width = `${pct}%`;
        barPct.textContent = `${pct}%`;
      }
    };

    xhr.onload = () => {
      barWrap.classList.add('hidden');
      let resp = {};
      try { resp = JSON.parse(xhr.responseText || '{}'); } catch {}
      if (xhr.status >= 200 && xhr.status < 300) {
        toast('Paket hochgeladen – automatischer Build & Installation gestartet!', 'success');
        setSelectedUpdateFile(null);
        updFileInput.value = '';
        loadUpdateStatus(true);
        startUpdatePolling();
      } else {
        const msg = resp.error || `Upload fehlgeschlagen (HTTP ${xhr.status}).`;
        $('upd-error-banner').textContent = msg;
        $('upd-error-banner').classList.remove('hidden');
        toast(msg, 'error');
        loadUpdateStatus(true);
      }
    };

    xhr.onerror = () => {
      barWrap.classList.add('hidden');
      const msg = 'Netzwerkfehler beim Hochladen des Update-Pakets.';
      $('upd-error-banner').textContent = msg;
      $('upd-error-banner').classList.remove('hidden');
      toast(msg, 'error');
      loadUpdateStatus(true);
    };

    xhr.send(fd);
  });

  $('btn-upd-rollback').addEventListener('click', async () => {
    const ok = await showDialog({
      title: 'Vorherige Version wiederherstellen',
      message: 'ULG Manager wechselt zurück auf die zuletzt gesicherte Binary (.bak) und startet den Web-Dienst kurz neu.',
      confirmText: 'Rollback starten',
      danger: true,
    });
    if (!ok) return;
    try {
      preUpdateBinaryMtime = lastUpdateStatus?.binary_mtime || 0;
      await api('/api/system/update/rollback', { method: 'POST' });
      waitingForRestart = true;
      toast('Rollback gestartet – ULG Manager startet neu…', 'info');
      loadUpdateStatus(true);
      startUpdatePolling();
    } catch (err) {
      toast(err.message, 'error');
    }
  });

  // ---------- Tailscale VPN Settings ----------
  let lastTailscaleStatus = null;

  function tailscaleStateLabel(st) {
    if (!st || !st.installed) return { text: 'Nicht installiert', dot: 'stopped' };
    if (st.logged_in || st.backend_state === 'Running') return { text: 'Verbunden', dot: 'running' };
    if (st.backend_state === 'NeedsLogin') return { text: 'Anmeldung nötig', dot: 'starting' };
    if (st.backend_state === 'Starting') return { text: 'Verbindet…', dot: 'starting' };
    return { text: 'Getrennt', dot: 'stopped' };
  }

  function renderTailscaleView(st) {
    lastTailscaleStatus = st;
    const info = tailscaleStateLabel(st);
    const navBtn = $('btn-nav-tailscale');
    if (navBtn) {
      const showInSidebar = !!(st && st.installed && st.service_active);
      navBtn.classList.toggle('hidden', !showInSidebar);
    }
    const navDot = $('nav-ts-dot');
    if (navDot) {
      navDot.className = `status-dot ${info.dot}`;
      navDot.title = `Tailscale: ${info.text}`;
    }

    if (!$('ts-sum-state')) return;

    $('ts-sum-state').textContent = info.text;
    const sumDot = $('ts-sum-dot');
    sumDot.className = `metric-dot ${info.dot === 'running' ? 'online' : ''}`;
    if (info.dot !== 'running') {
      sumDot.style.background = info.dot === 'starting' ? '#fbbf24' : '#64748b';
    } else {
      sumDot.style.background = '';
    }
    $('ts-sum-version').textContent = st.installed
      ? (st.version ? `Version ${st.version}` : (st.service_active ? 'Dienst aktiv' : 'Dienst gestoppt'))
      : 'Noch nicht installiert';

    const primaryIp = (st.tailscale_ips && st.tailscale_ips.length > 0) ? st.tailscale_ips[0] : '';
    $('ts-sum-ip').textContent = primaryIp || '–';
    $('ts-sum-ip-hint').textContent = primaryIp ? 'Klick kopiert IP' : 'Noch nicht verbunden';

    $('ts-sum-dns').textContent = st.dns_name || '–';
    $('ts-sum-host').textContent = `Hostname: ${st.hostname || '–'}`;
    $('ts-sum-peers').textContent = `${st.peers_online || 0} / ${st.peers_total || 0}`;

    // Error banner
    const errEl = $('ts-error-banner');
    if (st.error) {
      errEl.textContent = st.error;
      errEl.classList.remove('hidden');
    } else {
      errEl.classList.add('hidden');
    }

    // Auth URL banner
    const authBanner = $('ts-auth-banner');
    if (st.auth_url) {
      $('ts-auth-link').href = st.auth_url;
      authBanner.classList.remove('hidden');
    } else {
      authBanner.classList.add('hidden');
    }

    // Direct access card when connected
    const accessCard = $('ts-access-card');
    if (primaryIp) {
      const guiUrl = `http://${primaryIp}:${st.gui_port || 8080}`;
      const smbUrl = `\\\\${primaryIp}\\servers`;
      const sshCmd = `ssh ${st.current_user || 'gamer'}@${primaryIp}`;
      $('ts-url-gui').textContent = guiUrl;
      $('ts-url-smb').textContent = smbUrl;
      $('ts-url-ssh').textContent = sshCmd;
      accessCard.classList.remove('hidden');
    } else {
      accessCard.classList.add('hidden');
    }

    // Install vs installed controls
    const user = st.current_user || 'gamer';
    const installCmd = `su - -c "curl -fsSL https://tailscale.com/install.sh | sh && tailscale set --operator=${user}"`;
    $('ts-install-cmd-preview').textContent = installCmd;
    $('ts-not-installed-box').classList.toggle('hidden', !!st.installed);
    $('ts-installed-box').classList.toggle('hidden', !st.installed);

    if (st.installed) {
      if (!$('ts-hostname').value && st.hostname) {
        $('ts-hostname').placeholder = st.hostname;
      }
      $('btn-ts-down').disabled = !st.logged_in;
      $('btn-ts-logout').disabled = !st.logged_in && st.backend_state === 'NeedsLogin';
    }

    // Samba status box
    const smbBox = $('ts-samba-box');
    if (st.samba_installed) {
      smbBox.classList.remove('hidden');
      const badge = $('ts-samba-badge');
      const desc = $('ts-samba-desc');
      const actWrap = $('ts-samba-action-wrap');
      if (st.samba_allows_tailscale) {
        badge.className = 'badge running';
        badge.textContent = 'Freigegeben';
        desc.textContent = 'Samba erlaubt bereits Zugriffe aus dem Tailscale-Netz (100.64.0.0/10).';
        actWrap.classList.add('hidden');
      } else {
        badge.className = 'badge warning';
        badge.textContent = 'Nur LAN';
        desc.textContent = 'Samba erlaubt aktuell nur dein lokales Heimnetz. Für SMB-Zugriff über Tailscale kannst du 100. hier freischalten.';
        actWrap.classList.remove('hidden');
      }
    } else {
      smbBox.classList.add('hidden');
    }

    // Peers list
    const peersWrap = $('ts-peers-wrap');
    const peersList = $('ts-peers-list');
    if (st.peers && st.peers.length > 0) {
      peersWrap.classList.remove('hidden');
      peersList.innerHTML = '';
      for (const peer of st.peers) {
        const row = document.createElement('div');
        row.className = 'ts-peer-row';
        const left = document.createElement('div');
        left.className = 'ts-peer-left';
        const dot = document.createElement('span');
        dot.className = `status-dot ${peer.online ? 'running' : 'stopped'}`;
        const name = document.createElement('strong');
        name.textContent = peer.hostname;
        const osTag = document.createElement('span');
        osTag.className = 'muted';
        osTag.textContent = peer.os ? `(${peer.os})` : '';
        left.append(dot, name, osTag);

        const right = document.createElement('span');
        right.className = 'mono muted';
        right.textContent = peer.ip || '–';
        row.append(left, right);
        peersList.appendChild(row);
      }
    } else {
      peersWrap.classList.add('hidden');
    }
  }

  async function loadTailscaleStatus(silent = false) {
    try {
      const data = await api('/api/tailscale/status');
      renderTailscaleView(data);
    } catch (err) {
      if (!silent) toast(`Tailscale-Statusfehler: ${err.message}`, 'error');
    }
  }

  $('btn-ts-refresh').addEventListener('click', () => {
    toast('Prüfe Tailscale-Status…', 'info');
    loadTailscaleStatus(false);
  });

  $('ts-sum-ip').addEventListener('click', () => {
    const ip = $('ts-sum-ip').textContent.trim();
    if (ip && ip !== '–') {
      copyTextToClipboard(ip).then((ok) => ok && toast(`Tailscale-IP ${ip} kopiert.`, 'success'));
    }
  });
  $('ts-sum-dns').addEventListener('click', () => {
    const dns = $('ts-sum-dns').textContent.trim();
    if (dns && dns !== '–') {
      copyTextToClipboard(dns).then((ok) => ok && toast(`MagicDNS ${dns} kopiert.`, 'success'));
    }
  });
  $('btn-ts-copy-gui').addEventListener('click', () => {
    const v = $('ts-url-gui').textContent.trim();
    if (v && v !== '–') copyTextToClipboard(v).then((ok) => ok && toast('Web-GUI-URL kopiert.', 'success'));
  });
  $('btn-ts-copy-smb').addEventListener('click', () => {
    const v = $('ts-url-smb').textContent.trim();
    if (v && v !== '–') copyTextToClipboard(v).then((ok) => ok && toast(`„${v}“ kopiert.`, 'success'));
  });
  $('btn-ts-copy-ssh').addEventListener('click', () => {
    const v = $('ts-url-ssh').textContent.trim();
    if (v && v !== '–') copyTextToClipboard(v).then((ok) => ok && toast('SSH-Befehl kopiert.', 'success'));
  });
  $('btn-ts-copy-auth').addEventListener('click', () => {
    const url = $('ts-auth-link').href;
    if (url && url !== '#') copyTextToClipboard(url).then((ok) => ok && toast('Anmeldelink kopiert.', 'success'));
  });

  $('btn-ts-install').addEventListener('click', () => {
    const user = lastTailscaleStatus?.current_user || 'gamer';
    const cmd = `su - -c "curl -fsSL https://tailscale.com/install.sh | sh && tailscale set --operator=${user}"`;
    openTerminalView(EXPLORER_ROOT_ID, '', cmd, true);
  });

  $('btn-ts-grant-op').addEventListener('click', () => {
    const user = lastTailscaleStatus?.current_user || 'gamer';
    openTerminalView(EXPLORER_ROOT_ID, '', `su - -c "tailscale set --operator=${user}"`, true);
  });

  $('btn-ts-term-up').addEventListener('click', () => {
    const user = lastTailscaleStatus?.current_user || 'gamer';
    const host = $('ts-hostname').value.trim();
    const sshFlag = $('ts-enable-ssh').checked ? ' --ssh' : '';
    const hostFlag = host ? ` --hostname=${host.replace(/[^A-Za-z0-9-]/g, '')}` : '';
    const cmd = `su - -c "tailscale set --operator=${user} && tailscale up${hostFlag}${sshFlag}"`;
    openTerminalView(EXPLORER_ROOT_ID, '', cmd, true);
  });

  $('btn-ts-enable-smb').addEventListener('click', () => {
    const cmd = `su - -c "sed -i '/^[[:space:]]*hosts allow[[:space:]]*=/ s/$/ 100./' /etc/samba/smb.conf && testparm -s >/dev/null && systemctl reload smbd && echo 'Samba fuer Tailscale (100.) aktiviert.'"`;
    openTerminalView(EXPLORER_ROOT_ID, '', cmd, true);
  });

  $('btn-ts-up').addEventListener('click', async () => {
    $('ts-error-banner').classList.add('hidden');
    $('ts-operator-hint').classList.add('hidden');
    const btn = $('btn-ts-up');
    btn.disabled = true;
    try {
      const res = await fetch('/api/tailscale/up', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        credentials: 'same-origin',
        body: JSON.stringify({
          hostname: $('ts-hostname').value.trim(),
          auth_key: $('ts-authkey').value.trim(),
          enable_ssh: $('ts-enable-ssh').checked,
        }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) {
        if (data.needs_operator) {
          $('ts-operator-hint').classList.remove('hidden');
        }
        $('ts-error-banner').textContent = data.error || 'Tailscale-Verbindung fehlgeschlagen.';
        $('ts-error-banner').classList.remove('hidden');
        return;
      }
      $('ts-authkey').value = '';
      if (data.auth_url) {
        $('ts-auth-link').href = data.auth_url;
        $('ts-auth-banner').classList.remove('hidden');
      }
      toast(data.message || 'Tailscale gestartet.', 'success');
      await loadTailscaleStatus(true);
    } catch (err) {
      toast(err.message, 'error');
    } finally {
      btn.disabled = false;
    }
  });

  $('btn-ts-down').addEventListener('click', async () => {
    $('ts-error-banner').classList.add('hidden');
    $('ts-operator-hint').classList.add('hidden');
    try {
      const res = await fetch('/api/tailscale/down', { method: 'POST', credentials: 'same-origin' });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) {
        if (data.needs_operator) $('ts-operator-hint').classList.remove('hidden');
        $('ts-error-banner').textContent = data.error || 'Trennen fehlgeschlagen.';
        $('ts-error-banner').classList.remove('hidden');
        return;
      }
      toast(data.message || 'Tailscale getrennt.', 'info');
      await loadTailscaleStatus(true);
    } catch (err) {
      toast(err.message, 'error');
    }
  });

  $('btn-ts-logout').addEventListener('click', async () => {
    const ok = await showDialog({
      title: 'Von Tailscale abmelden',
      message: 'Möchtest du diesen Server wirklich vollständig von deinem Tailscale-Konto abmelden? Für eine neue Verbindung ist danach ein erneuter Login nötig.',
      confirmText: 'Abmelden',
      danger: true,
    });
    if (!ok) return;
    $('ts-error-banner').classList.add('hidden');
    $('ts-operator-hint').classList.add('hidden');
    try {
      const res = await fetch('/api/tailscale/logout', { method: 'POST', credentials: 'same-origin' });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) {
        if (data.needs_operator) $('ts-operator-hint').classList.remove('hidden');
        $('ts-error-banner').textContent = data.error || 'Abmelden fehlgeschlagen.';
        $('ts-error-banner').classList.remove('hidden');
        return;
      }
      toast(data.message || 'Von Tailscale abgemeldet.', 'info');
      await loadTailscaleStatus(true);
    } catch (err) {
      toast(err.message, 'error');
    }
  });

  function getSmbSharePath() {
    const host = window.location.hostname || 'localhost';
    return `\\\\${host}\\servers`;
  }

  function copyTextToClipboard(text) {
    if (navigator.clipboard && window.isSecureContext && navigator.clipboard.writeText) {
      return navigator.clipboard.writeText(text).then(() => true).catch(() => fallbackCopyText(text));
    }
    return Promise.resolve(fallbackCopyText(text));
  }

  function fallbackCopyText(text) {
    try {
      const ta = document.createElement('textarea');
      ta.value = text;
      ta.setAttribute('readonly', '');
      ta.style.position = 'fixed';
      ta.style.top = '-9999px';
      ta.style.left = '-9999px';
      document.body.appendChild(ta);
      ta.focus();
      ta.select();
      const ok = document.execCommand('copy');
      document.body.removeChild(ta);
      return ok;
    } catch {
      return false;
    }
  }

  (function initSmbCopyButton() {
    const smbPath = getSmbSharePath();
    const pathEl = $('nav-smb-path');
    if (pathEl) pathEl.textContent = smbPath;
    const btn = $('btn-nav-smb');
    const copyIco = $('nav-smb-copy-ico');
    if (!btn) return;

    btn.addEventListener('click', selectSamba);

    let resetTimer = null;
    const doQuickCopy = async (e) => {
      e.stopPropagation();
      const currentPath = getSmbSharePath();
      const ok = await copyTextToClipboard(currentPath);
      if (ok) {
        toast(`„${currentPath}“ kopiert – einfach im Windows-Explorer einfügen.`, 'success');
        btn.classList.add('copied');
        if (copyIco) copyIco.textContent = '✓';
        if (resetTimer) clearTimeout(resetTimer);
        resetTimer = setTimeout(() => {
          btn.classList.remove('copied');
          if (copyIco) copyIco.textContent = '⧉';
        }, 1800);
      } else {
        toast(`Pfad: ${currentPath}`, 'info');
      }
    };

    if (copyIco) {
      copyIco.addEventListener('click', doQuickCopy);
      copyIco.addEventListener('keydown', (e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          doQuickCopy(e);
        }
      });
    }
  })();

  // ---------- Samba / Windows-Explorer Settings ----------
  let lastSambaStatus = null;

  function renderSambaView(st) {
    lastSambaStatus = st;
    const navBtn = $('btn-nav-smb');
    if (navBtn) {
      const showInSidebar = !!(st && st.installed && st.service_active);
      navBtn.classList.toggle('hidden', !showInSidebar);
    }
    const navDot = $('nav-smb-dot');
    if (navDot) {
      navDot.className = `status-dot ${st.service_active ? 'running' : 'stopped'}`;
      navDot.title = !st.installed
        ? 'Samba: Nicht installiert'
        : (st.service_active ? 'Samba: Aktiv' : 'Samba: Gestoppt (RAM gespart)');
    }

    if (!$('smb-sum-state')) return;

    const sumDot = $('smb-sum-dot');
    if (!st.installed) {
      $('smb-sum-state').textContent = 'Nicht installiert';
      $('smb-sum-procs').textContent = 'smbd nicht vorhanden';
      sumDot.className = 'metric-dot';
      sumDot.style.background = '#64748b';
    } else if (st.service_active) {
      $('smb-sum-state').textContent = 'Aktiv';
      $('smb-sum-procs').textContent = `${st.process_count || 1} smbd-Prozess(e) • Port 445/TCP`;
      sumDot.className = 'metric-dot online';
      sumDot.style.background = '';
    } else {
      $('smb-sum-state').textContent = 'Gestoppt';
      $('smb-sum-procs').textContent = 'RAM freigegeben (Dienst aus)';
      sumDot.className = 'metric-dot';
      sumDot.style.background = '#64748b';
    }

    $('smb-sum-ram').textContent = st.service_active ? formatBytes(st.ram_bytes || 0) : '0 B';
    $('smb-sum-ram-hint').textContent = st.service_active
      ? 'Aktueller Verbrauch von smbd'
      : 'Kein RAM belegt';

    $('smb-sum-autostart').textContent = !st.installed
      ? '–'
      : (st.service_enabled ? 'Aktiviert' : 'Deaktiviert');

    $('smb-sum-share').textContent = st.share_path || '–';
    $('smb-sum-user').textContent = `Benutzer: ${st.current_user || '–'} • Freigabe: ${st.share_name || 'servers'}`;
    $('smb-tip-user').textContent = st.current_user || 'gamer';

    const unc = getSmbSharePath();
    $('smb-url-unc').textContent = unc;
    $('smb-url-netuse').textContent = `net use S: ${unc} /persistent:yes`;

    $('smb-not-installed-box').classList.toggle('hidden', !!st.installed);
    $('smb-installed-box').classList.toggle('hidden', !st.installed);

    if (st.installed) {
      $('btn-smb-start').disabled = !!st.service_active;
      $('btn-smb-stop').disabled = !st.service_active;
      const autoBtn = $('btn-smb-toggle-autostart');
      autoBtn.textContent = st.service_enabled ? 'Autostart deaktivieren' : 'Autostart aktivieren';
      $('smb-sudoers-hint').classList.toggle('hidden', !!st.can_control);
    }

    const netBadge = $('smb-net-badge');
    const hostsVal = $('smb-hosts-allow-val');
    if (st.hosts_allow) {
      hostsVal.textContent = st.hosts_allow;
      netBadge.className = st.tailscale_allowed ? 'badge running' : 'badge type';
      netBadge.textContent = st.tailscale_allowed ? 'LAN + Tailscale' : 'Nur LAN';
    } else if (st.installed) {
      hostsVal.textContent = 'Standard (keine hosts allow Einschränkung)';
      netBadge.className = 'badge warning';
      netBadge.textContent = 'Standard';
    } else {
      hostsVal.textContent = '–';
      netBadge.className = 'badge stopped';
      netBadge.textContent = '–';
    }
  }

  async function loadSambaStatus(silent = false) {
    try {
      const data = await api('/api/samba/status');
      renderSambaView(data);
    } catch (err) {
      if (!silent) toast(`Samba-Statusfehler: ${err.message}`, 'error');
    }
  }

  $('btn-smb-refresh').addEventListener('click', () => {
    toast('Prüfe Samba-Status…', 'info');
    loadSambaStatus(false);
  });

  $('btn-smb-copy-unc').addEventListener('click', () => {
    const unc = getSmbSharePath();
    copyTextToClipboard(unc).then((ok) => ok && toast(`„${unc}“ kopiert – einfach im Windows-Explorer einfügen.`, 'success'));
  });
  $('btn-smb-copy-netuse').addEventListener('click', () => {
    const v = $('smb-url-netuse').textContent.trim();
    if (v && v !== '–') copyTextToClipboard(v).then((ok) => ok && toast('net use Befehl kopiert.', 'success'));
  });

  $('btn-smb-install').addEventListener('click', () => {
    const user = lastSambaStatus?.current_user || 'gamer';
    const cmd = `su - -c "apt-get update && apt-get install -y samba && echo '${user} ALL=(root) NOPASSWD: /usr/bin/systemctl start smbd, /usr/bin/systemctl stop smbd, /usr/bin/systemctl restart smbd, /usr/bin/systemctl enable smbd, /usr/bin/systemctl disable smbd' > /etc/sudoers.d/gameserver-gui-samba && chmod 0440 /etc/sudoers.d/gameserver-gui-samba && smbpasswd -a ${user}"`;
    openTerminalView(EXPLORER_ROOT_ID, '', cmd, true);
  });

  $('btn-smb-grant-sudo').addEventListener('click', () => {
    const user = lastSambaStatus?.current_user || 'gamer';
    const cmd = `su - -c "echo '${user} ALL=(root) NOPASSWD: /usr/bin/systemctl start smbd, /usr/bin/systemctl stop smbd, /usr/bin/systemctl restart smbd, /usr/bin/systemctl enable smbd, /usr/bin/systemctl disable smbd' > /etc/sudoers.d/gameserver-gui-samba && chmod 0440 /etc/sudoers.d/gameserver-gui-samba && echo 'Samba-Steuerung freigeschaltet.'"`;
    openTerminalView(EXPLORER_ROOT_ID, '', cmd, true);
  });

  async function callSambaAction(endpoint, body = null) {
    $('smb-error-banner').classList.add('hidden');
    try {
      const opts = { method: 'POST', credentials: 'same-origin' };
      if (body !== null) {
        opts.headers = { 'Content-Type': 'application/json' };
        opts.body = JSON.stringify(body);
      }
      const res = await fetch(endpoint, opts);
      const data = await res.json().catch(() => ({}));
      if (!res.ok) {
        if (data.needs_sudoers) $('smb-sudoers-hint').classList.remove('hidden');
        $('smb-error-banner').textContent = data.error || 'Samba-Aktion fehlgeschlagen.';
        $('smb-error-banner').classList.remove('hidden');
        return;
      }
      toast(data.message || 'Samba aktualisiert.', 'success');
      await loadSambaStatus(true);
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  $('btn-smb-start').addEventListener('click', () => callSambaAction('/api/samba/start'));
  $('btn-smb-stop').addEventListener('click', () => callSambaAction('/api/samba/stop'));
  $('btn-smb-toggle-autostart').addEventListener('click', () => {
    const nextEnabled = !(lastSambaStatus && lastSambaStatus.service_enabled);
    callSambaAction('/api/samba/autostart', { enabled: nextEnabled });
  });

  // ---------- System Services & RAM Saver ----------
  $('btn-nav-services').addEventListener('click', selectServices);
  let lastServicesData = null;

  function renderServicesView(data) {
    lastServicesData = data;
    if (!$('svc-list')) return;

    const ramUsed = state.host?.ram_used_bytes || 0;
    const ramTotal = state.host?.ram_total_bytes || 0;
    $('svc-sum-host-ram').textContent = ramTotal > 0
      ? `${formatBytes(ramUsed)} / ${formatBytes(ramTotal)}`
      : formatBytes(ramUsed);
    const ramPct = ramTotal > 0 ? ((ramUsed / ramTotal) * 100).toFixed(1) : '0.0';
    $('svc-sum-host-sub').textContent = `Auslastung: ${ramPct}%`;

    $('svc-sum-opt-ram').textContent = formatBytes(data.total_optional_ram_bytes || 0);
    $('svc-sum-active').textContent = `${data.active_count || 0} / ${data.installed_count || 0}`;
    $('svc-sum-gui-ram').textContent = formatBytes(state.host?.gui_ram_bytes || 0);
    $('svc-sum-journal-sub').textContent = `systemd-journald: ${formatBytes(data.journald_ram_bytes || 0)}`;

    $('svc-sudoers-hint').classList.toggle('hidden', !!data.can_control);

    const listEl = $('svc-list');
    listEl.innerHTML = '';

    const installed = (data.services || []).filter((s) => s.installed);
    if (installed.length === 0) {
      const empty = document.createElement('div');
      empty.className = 'dash-empty';
      empty.innerHTML = '<h3>Keine optionalen Zusatzdienste gefunden</h3><p class="muted">Dein System läuft bereits maximal schlank.</p>';
      listEl.appendChild(empty);
      return;
    }

    const discouragedIds = new Set(['winbind', 'nmbd']);
    const primaryOrder = { ssh: 0, tailscaled: 1, smbd: 2 };
    const primaryList = installed
      .filter((s) => !discouragedIds.has(s.id))
      .sort((a, b) => (primaryOrder[a.id] ?? 99) - (primaryOrder[b.id] ?? 99));
    const discouragedList = installed.filter((s) => discouragedIds.has(s.id));

    const appendServiceRow = (svc, isDiscouraged) => {
      const row = document.createElement('div');
      row.className = `svc-row${svc.active ? ' active' : ''}${isDiscouraged ? ' discouraged' : ''}`;

      const info = document.createElement('div');
      info.className = 'svc-row-info';

      const head = document.createElement('div');
      head.className = 'svc-row-head';

      const dot = document.createElement('span');
      dot.className = `status-dot ${svc.active ? 'running' : 'stopped'}`;

      const title = document.createElement('strong');
      title.textContent = svc.name;

      const unitBadge = document.createElement('span');
      unitBadge.className = 'badge type mono';
      unitBadge.textContent = svc.unit;

      const stBadge = document.createElement('span');
      stBadge.className = `badge ${svc.active ? 'running' : 'stopped'}`;
      stBadge.textContent = svc.active ? 'Aktiv' : 'Gestoppt';

      const autoBadge = document.createElement('span');
      autoBadge.className = `badge ${svc.enabled ? 'warning' : 'stopped'}`;
      autoBadge.textContent = svc.enabled ? 'Autostart: An' : 'Autostart: Aus';

      head.append(dot, title, unitBadge, stBadge, autoBadge);

      const desc = document.createElement('div');
      desc.className = 'svc-row-desc';
      desc.textContent = svc.description;

      const rec = document.createElement('div');
      rec.className = 'svc-row-rec';
      rec.textContent = `Tipp: ${svc.recommendation}`;

      info.append(head, desc, rec);

      const right = document.createElement('div');
      right.className = 'svc-row-right';

      const ramBox = document.createElement('div');
      ramBox.className = 'svc-ram-pill';
      ramBox.innerHTML = `<strong>${svc.active ? formatBytes(svc.ram_bytes) : '0 B'}</strong><span>${svc.active ? `${svc.process_count} Prozess(e)` : 'RAM frei'}</span>`;

      const toggleBtn = document.createElement('button');
      toggleBtn.type = 'button';
      toggleBtn.className = svc.active ? 'btn btn-danger btn-sm' : 'btn btn-success btn-sm';
      toggleBtn.textContent = svc.active ? '⏹ Stoppen' : '▶ Starten';
      toggleBtn.onclick = async () => {
        if (svc.active && svc.caution) {
          const ok = await showDialog({
            title: `${svc.name} wirklich stoppen?`,
            message: 'Ohne SSH-Server ist kein SSH/SCP-Zugriff mehr möglich (das Web-Terminal in dieser GUI bleibt aber aktiv). Wirklich stoppen?',
            confirmText: 'Trotzdem stoppen',
            danger: true,
          });
          if (!ok) return;
        }
        await runServiceAction(svc.id, svc.active ? 'stop' : 'start');
      };

      const autoBtn = document.createElement('button');
      autoBtn.type = 'button';
      autoBtn.className = 'btn btn-ghost btn-sm';
      autoBtn.textContent = svc.enabled ? 'Autostart aus' : 'Autostart an';
      autoBtn.onclick = () => runServiceAction(svc.id, svc.enabled ? 'disable' : 'enable');

      let col4;
      if (svc.id === 'tailscaled' || svc.id === 'smbd') {
        const openBtn = document.createElement('button');
        openBtn.type = 'button';
        openBtn.className = 'btn btn-ghost btn-sm';
        openBtn.textContent = 'Öffnen →';
        openBtn.onclick = () => (svc.id === 'tailscaled' ? selectTailscale() : selectSamba());
        col4 = openBtn;
      } else {
        col4 = document.createElement('span');
        col4.className = 'svc-open-spacer';
        col4.setAttribute('aria-hidden', 'true');
      }

      right.append(ramBox, toggleBtn, autoBtn, col4);
      row.append(info, right);
      listEl.appendChild(row);
    };

    for (const svc of primaryList) {
      appendServiceRow(svc, false);
    }

    if (discouragedList.length > 0) {
      const banner = document.createElement('div');
      banner.className = 'svc-group-banner';
      banner.innerHTML = '<strong>⚠ Optional – Nicht empfohlen</strong><span>Nur für Windows-Domänen / veraltetes NetBIOS nötig – zum RAM-Sparen deaktiviert lassen.</span>';
      listEl.appendChild(banner);

      for (const svc of discouragedList) {
        appendServiceRow(svc, true);
      }
    }

    // Show install shortcuts for optional tools not installed yet (Tailscale / Samba)
    const installable = (data.services || []).filter(
      (s) => !s.installed && (s.id === 'tailscaled' || s.id === 'smbd')
    );
    for (const svc of installable) {
      const row = document.createElement('div');
      row.className = 'svc-row';
      row.style.opacity = '0.82';

      const info = document.createElement('div');
      info.className = 'svc-row-info';
      const head = document.createElement('div');
      head.className = 'svc-row-head';
      const title = document.createElement('strong');
      title.textContent = svc.name;
      const badge = document.createElement('span');
      badge.className = 'badge stopped';
      badge.textContent = 'Nicht installiert';
      head.append(title, badge);
      const desc = document.createElement('div');
      desc.className = 'svc-row-desc';
      desc.textContent = svc.description;
      info.append(head, desc);

      const setupBtn = document.createElement('button');
      setupBtn.type = 'button';
      setupBtn.className = 'btn btn-primary btn-sm';
      setupBtn.textContent = 'Einrichten →';
      setupBtn.onclick = () => (svc.id === 'tailscaled' ? selectTailscale() : selectSamba());

      row.append(info, setupBtn);
      listEl.appendChild(row);
    }
  }

  async function loadServicesOverview(silent = false) {
    try {
      const data = await api('/api/services');
      renderServicesView(data);
    } catch (err) {
      if (!silent) toast(`Dienste-Statusfehler: ${err.message}`, 'error');
    }
  }

  async function runServiceAction(service, action) {
    $('svc-error-banner').classList.add('hidden');
    try {
      const res = await fetch('/api/services/control', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        credentials: 'same-origin',
        body: JSON.stringify({ service, action }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) {
        if (data.needs_sudoers) $('svc-sudoers-hint').classList.remove('hidden');
        $('svc-error-banner').textContent = data.error || 'Aktion fehlgeschlagen.';
        $('svc-error-banner').classList.remove('hidden');
        return;
      }
      toast(data.message || 'Dienst aktualisiert.', 'success');
      await Promise.all([
        loadServicesOverview(true),
        loadTailscaleStatus(true),
        loadSambaStatus(true),
        loadServers(false),
      ]);
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  $('btn-svc-refresh').addEventListener('click', () => {
    toast('Aktualisiere Dienst- & RAM-Übersicht…', 'info');
    loadServicesOverview(false);
    loadServers(false);
  });

  $('btn-svc-ram-saver').addEventListener('click', async () => {
    $('svc-error-banner').classList.add('hidden');
    try {
      const res = await fetch('/api/services/ram-saver', { method: 'POST', credentials: 'same-origin' });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) {
        if (data.needs_sudoers) $('svc-sudoers-hint').classList.remove('hidden');
        $('svc-error-banner').textContent = data.error || 'RAM-Sparmodus fehlgeschlagen.';
        $('svc-error-banner').classList.remove('hidden');
        return;
      }
      toast(data.message || 'RAM-Sparmodus aktiviert.', 'success');
      await Promise.all([
        loadServicesOverview(true),
        loadTailscaleStatus(true),
        loadSambaStatus(true),
        loadServers(false),
      ]);
    } catch (err) {
      toast(err.message, 'error');
    }
  });

  $('btn-svc-vacuum').addEventListener('click', async () => {
    $('svc-error-banner').classList.add('hidden');
    try {
      const res = await fetch('/api/services/vacuum-logs', { method: 'POST', credentials: 'same-origin' });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) {
        if (data.needs_sudoers) $('svc-sudoers-hint').classList.remove('hidden');
        $('svc-error-banner').textContent = data.error || 'Log-Bereinigung fehlgeschlagen.';
        $('svc-error-banner').classList.remove('hidden');
        return;
      }
      toast(data.message || 'System-Logs bereinigt.', 'success');
      await loadServicesOverview(true);
    } catch (err) {
      toast(err.message, 'error');
    }
  });

  $('btn-svc-grant-sudo').addEventListener('click', () => {
    const user = lastServicesData?.current_user || 'gamer';
    const units = ['tailscaled', 'smbd', 'winbind', 'nmbd', 'ssh'];
    const cmds = [];
    for (const u of units) {
      for (const a of ['start', 'stop', 'enable', 'disable']) {
        cmds.push(`/usr/bin/systemctl ${a} ${u}`);
      }
    }
    cmds.push('/usr/bin/systemctl restart gameserver-gui');
    cmds.push('/usr/bin/journalctl --vacuum-size=16M');
    const rule = `${user} ALL=(root) NOPASSWD: ${cmds.join(', ')}`;
    const cmd = `su - -c "echo '${rule}' > /etc/sudoers.d/gameserver-gui-services && chmod 0440 /etc/sudoers.d/gameserver-gui-services && visudo -cf /etc/sudoers.d/gameserver-gui-services && echo Dienst-Steuerung freigeschaltet."`;
    openTerminalView(EXPLORER_ROOT_ID, '', cmd, true);
  });
  $('home-btn-terminal').addEventListener('click', () => {
    openTerminalView(EXPLORER_ROOT_ID, state.homePath, null, true);
  });
  $('btn-srv-terminal').addEventListener('click', () => {
    if (state.selectedId) {
      openTerminalView(state.selectedId, state.currentPath, null, true);
    }
  });

  function selectServer(id) {
    if (state.view === 'server' && state.selectedId === id) return;
    state.view = 'server';
    state.selectedId = id;
    state.currentPath = '';
    $('console-output').innerHTML = '';
    renderSidebar();
    renderSelectedServer();
    connectConsoleWs(id);
    if (state.activeTab === 'files') {
      serverExplorer.load('');
    }
  }

  function shortTypeLabel(t) {
    switch (t) {
      case 'minecraft-jar':
      case 'minecraft-sh': return 'Minecraft';
      case 'steamcmd': return 'SteamCMD';
      default: return 'Custom';
    }
  }

  function renderDashboard() {
    const total = state.servers.length;
    const running = state.servers.filter((s) => s.runtime.status === 'running').length;
    const queriedServers = state.servers.filter((s) => s.runtime.status === 'running' && s.players);
    const totalPlayers = queriedServers.reduce((acc, s) => acc + (s.players.online || 0), 0);
    $('dash-sum-online').textContent = `${running} / ${total}`;
    const timeStr = state.serverTime ? `Serverzeit: ${state.serverTime} Uhr` : 'Serverzeit: –';
    $('dash-sum-time').textContent = queriedServers.length > 0
      ? `Spieler online: ${totalPlayers} • ${timeStr}`
      : timeStr;

    const hostCpu = Math.max(0, Math.min(100, state.host?.cpu_percent || 0));
    $('dash-sum-cpu').textContent = `${hostCpu.toFixed(1)}% (${state.host?.cpu_cores ?? '?'}C)`;
    $('dash-sum-cpu-bar').style.width = `${hostCpu.toFixed(1)}%`;

    const ramTotal = state.host?.ram_total_bytes || 0;
    const ramUsed = state.host?.ram_used_bytes || 0;
    const ramPct = ramTotal > 0 ? Math.min(100, (ramUsed / ramTotal) * 100) : 0;
    $('dash-sum-ram').textContent = ramTotal > 0 ? `${formatBytes(ramUsed)} / ${formatBytes(ramTotal)}` : '–';
    $('dash-sum-ram-bar').style.width = `${ramPct.toFixed(1)}%`;

    const totalDirSize = state.servers.reduce((acc, s) => acc + (s.resources?.dir_size_bytes || 0), 0);
    $('dash-sum-disk').textContent = formatBytes(totalDirSize);
    const sampleDisk = state.servers.find((s) => s.resources?.disk_total_bytes > 0);
    $('dash-sum-disk-sub').textContent = sampleDisk
      ? `Partition frei: ${formatBytes(sampleDisk.resources.disk_free_bytes)} / ${formatBytes(sampleDisk.resources.disk_total_bytes)}`
      : `${total} Server konfiguriert`;

    const grid = $('dash-server-grid');
    grid.innerHTML = '';

    if (total === 0) {
      const empty = document.createElement('div');
      empty.className = 'dash-empty';
      empty.innerHTML = `
        <h3>Noch keine Gameserver eingerichtet</h3>
        <p class="muted">Lege deinen ersten Minecraft-, SteamCMD- oder benutzerdefinierten Server an oder verwalte deine Dateien über den Datei-Explorer unten links.</p>
      `;
      const btnRow = document.createElement('div');
      btnRow.className = 'page-header-actions';
      const addBtn = document.createElement('button');
      addBtn.className = 'btn btn-primary';
      addBtn.textContent = '+ Ersten Gameserver anlegen';
      addBtn.onclick = () => openServerModal(null);
      const expBtn = document.createElement('button');
      expBtn.className = 'btn btn-ghost';
      expBtn.textContent = '📁 Datei-Explorer öffnen';
      expBtn.onclick = selectHome;
      btnRow.append(addBtn, expBtn);
      empty.appendChild(btnRow);
      grid.appendChild(empty);
      return;
    }

    for (const srv of state.servers) {
      const st = srv.runtime.status;
      const card = document.createElement('article');
      card.className = `dash-card ${st}`;

      // Header
      const head = document.createElement('div');
      head.className = 'dash-card-head';
      const titleBtn = document.createElement('button');
      titleBtn.className = 'dash-card-title-btn';
      titleBtn.title = srv.name;
      titleBtn.onclick = () => selectServer(srv.id);
      const dot = document.createElement('span');
      dot.className = `status-dot ${st}`;
      const nameSpan = document.createElement('span');
      nameSpan.textContent = srv.name;
      titleBtn.append(dot, nameSpan);

      const badges = document.createElement('div');
      badges.className = 'dash-card-badges';
      const typeBadge = document.createElement('span');
      typeBadge.className = 'badge type';
      typeBadge.textContent = shortTypeLabel(srv.server_type);
      const stBadge = document.createElement('span');
      stBadge.className = `badge ${st}`;
      stBadge.textContent = statusLabel(st);
      badges.append(typeBadge, stBadge);
      if (st === 'running' && srv.players) {
        badges.append(buildPlayersBadge(srv.players));
      }
      head.append(titleBtn, badges);

      // 3 Mini Metrics: CPU, RAM, Speicher
      const cpuPct = Math.min(100, srv.resources.cpu_percent || 0);
      const srvRam = srv.resources.ram_bytes || 0;
      const srvRamPct = ramTotal > 0 ? Math.min(100, (srvRam / ramTotal) * 100) : 0;
      const dirBytes = srv.resources.dir_size_bytes || 0;
      const fsTotal = srv.resources.disk_total_bytes || 0;
      const dirPct = fsTotal > 0 ? Math.min(100, (dirBytes / fsTotal) * 100) : 0;

      const metrics = document.createElement('div');
      metrics.className = 'dash-card-metrics';
      metrics.innerHTML = `
        <div class="dash-mini-metric">
          <div class="dash-mini-top"><span>CPU</span></div>
          <div class="dash-mini-val">${cpuPct.toFixed(1)}%</div>
          <div class="progress-track"><div class="progress-fill cpu" style="width:${cpuPct.toFixed(1)}%"></div></div>
        </div>
        <div class="dash-mini-metric">
          <div class="dash-mini-top"><span>RAM</span></div>
          <div class="dash-mini-val">${formatBytes(srvRam)}</div>
          <div class="progress-track"><div class="progress-fill ram" style="width:${srvRamPct.toFixed(1)}%"></div></div>
        </div>
        <div class="dash-mini-metric">
          <div class="dash-mini-top"><span>Speicher</span></div>
          <div class="dash-mini-val">${formatBytes(dirBytes)}</div>
          <div class="progress-track"><div class="progress-fill disk" style="width:${Math.max(dirBytes > 0 ? 4 : 0, dirPct).toFixed(1)}%"></div></div>
        </div>
      `;

      // Meta line
      const meta = document.createElement('div');
      meta.className = 'dash-card-meta';
      const metaParts = [
        `<span>Laufzeit: <strong>${formatUptime(srv.runtime.started_at)}</strong></span>`,
        `<span>PID: <strong class="mono">${srv.runtime.pid ?? '–'}</strong></span>`,
      ];
      if (srv.restart_schedule?.enabled && srv.next_restart) {
        metaParts.push(`<span>↻ Restart: <strong>${srv.next_restart}</strong></span>`);
      }
      meta.innerHTML = metaParts.join('');

      // Actions
      const actions = document.createElement('div');
      actions.className = 'dash-card-actions';
      const leftBtns = document.createElement('div');
      leftBtns.className = 'dash-card-btn-group';

      const startBtn = document.createElement('button');
      startBtn.className = 'btn btn-success btn-sm';
      startBtn.textContent = 'Start';
      startBtn.disabled = st !== 'stopped';
      startBtn.onclick = async () => {
        try {
          await api(`/api/servers/${srv.id}/start`, { method: 'POST' });
          toast(`Server "${srv.name}" wird gestartet…`, 'success');
          loadServers(false);
        } catch (err) { toast(err.message, 'error'); }
      };

      const restartBtn = document.createElement('button');
      restartBtn.className = 'btn btn-warning btn-sm';
      restartBtn.textContent = 'Restart';
      restartBtn.disabled = st === 'starting' || st === 'stopping';
      restartBtn.onclick = () => triggerRestartFlow(srv);

      const stopBtn = document.createElement('button');
      stopBtn.className = 'btn btn-danger btn-sm';
      stopBtn.textContent = 'Stop';
      stopBtn.disabled = st === 'stopped';
      stopBtn.onclick = async () => {
        try {
          await api(`/api/servers/${srv.id}/stop`, { method: 'POST' });
          toast(`Stop-Signal an "${srv.name}" gesendet.`, 'info');
          loadServers(false);
        } catch (err) { toast(err.message, 'error'); }
      };

      leftBtns.append(startBtn, restartBtn, stopBtn);

      const openBtn = document.createElement('button');
      openBtn.className = 'btn btn-ghost btn-sm';
      openBtn.textContent = 'Öffnen →';
      openBtn.onclick = () => selectServer(srv.id);

      actions.append(leftBtns, openBtn);

      const portsRow = buildPortsRow(srv.resources?.ports || [], srv.runtime.status === 'running', 'dash-card-ports');
      const playersRow = st === 'running' ? buildPlayersRow(srv.players, 'dash-card-players') : null;
      card.append(head, metrics);
      if (portsRow) card.append(portsRow);
      if (playersRow) card.append(playersRow);
      card.append(meta, actions);
      grid.appendChild(card);
    }
  }

  function playerProtocolLabel(proto) {
    switch (proto) {
      case 'minecraft': return 'Minecraft SLP';
      case 'a2s': return 'Steam / Source A2S';
      case 'palworld':
      case 'palworld-rest': return 'Palworld REST-API';
      default: return proto || 'Query';
    }
  }

  function formatPlayersCount(players) {
    return players.max > 0 ? `${players.online} / ${players.max}` : `${players.online}`;
  }

  function buildPlayersTooltip(players) {
    const base = `Verbundene Spieler: ${formatPlayersCount(players)} (${playerProtocolLabel(players.protocol)})`;
    if (players.names && players.names.length > 0) {
      return `${base}\nOnline: ${players.names.join(', ')}`;
    }
    return base;
  }

  function buildPlayersBadge(players) {
    const el = document.createElement('span');
    el.className = `badge players${players.online > 0 ? ' has-online' : ''}`;
    el.textContent = `👥 ${formatPlayersCount(players)}`;
    el.title = buildPlayersTooltip(players);
    return el;
  }

  function buildPlayersRow(players, className) {
    if (!players || !players.names || players.names.length === 0) return null;
    const row = document.createElement('div');
    row.className = className;

    const lbl = document.createElement('span');
    lbl.className = 'players-label';
    lbl.textContent = 'Spieler online:';
    row.appendChild(lbl);

    const list = document.createElement('div');
    list.className = 'players-list';
    for (const name of players.names) {
      const chip = document.createElement('span');
      chip.className = 'player-chip';
      const dot = document.createElement('span');
      dot.className = 'player-dot';
      const txt = document.createElement('span');
      txt.textContent = name;
      chip.append(dot, txt);
      list.appendChild(chip);
    }
    row.appendChild(list);
    return row;
  }

  function copyPortToClipboard(port, protocol) {
    copyTextToClipboard(String(port)).then((ok) => {
      if (ok) toast(`Port ${port} (${protocol}) in Zwischenablage kopiert.`, 'success');
      else toast(`Port: ${port}/${protocol}`, 'info');
    });
  }

  function buildPortsRow(ports, isRunning, className) {
    if (!ports || ports.length === 0) return null;
    const row = document.createElement('div');
    row.className = className;

    const lbl = document.createElement('span');
    lbl.className = 'ports-label';
    lbl.textContent = isRunning ? 'Aktive Ports:' : 'Konfig. Ports:';
    row.appendChild(lbl);

    const list = document.createElement('div');
    list.className = 'ports-list';

    for (const p of ports) {
      const btn = document.createElement('button');
      btn.type = 'button';
      const cls = ['port-badge'];
      if (!p.live) cls.push('config-only');
      else if (p.loopback) cls.push('loopback');
      btn.className = cls.join(' ');

      const dot = document.createElement('span');
      dot.className = 'port-dot';
      btn.appendChild(dot);

      const txt = document.createElement('span');
      txt.textContent = `${p.port}/${p.protocol}`;
      btn.appendChild(txt);

      if (p.loopback) {
        const sub = document.createElement('span');
        sub.className = 'port-tag-sub';
        sub.textContent = '(lokal)';
        btn.appendChild(sub);
        btn.title = `Nur lokal (127.0.0.1:${p.port}/${p.protocol}) – NICHT im Router freigeben`;
      } else if (p.live) {
        btn.title = `Aktiv geöffneter Port ${p.port} (${p.protocol}) – für Internetzugriff im Router weiterleiten (Klick kopiert Port)`;
      } else {
        const sub = document.createElement('span');
        sub.className = 'port-tag-sub';
        sub.textContent = '(Konfig)';
        btn.appendChild(sub);
        btn.title = `Aus Server-Konfiguration erkannt (${p.port}/${p.protocol}) – beim Start wird der aktive Port live geprüft (Klick kopiert Port)`;
      }

      btn.onclick = (e) => {
        e.stopPropagation();
        copyPortToClipboard(p.port, p.protocol);
      };
      list.appendChild(btn);
    }
    row.appendChild(list);
    return row;
  }

  function renderSelectedServer() {
    $('dashboard-view').classList.toggle('hidden', state.view !== 'dashboard');
    $('home-view').classList.toggle('hidden', state.view !== 'home');
    $('terminal-view').classList.toggle('hidden', state.view !== 'terminal');
    $('tailscale-view').classList.toggle('hidden', state.view !== 'tailscale');
    $('samba-view').classList.toggle('hidden', state.view !== 'samba');
    $('services-view').classList.toggle('hidden', state.view !== 'services');
    $('update-view').classList.toggle('hidden', state.view !== 'update');

    if (state.view === 'dashboard') {
      $('server-detail').classList.add('hidden');
      renderDashboard();
      return;
    }

    if (state.view === 'terminal' || state.view === 'home' || state.view === 'tailscale' || state.view === 'samba' || state.view === 'services' || state.view === 'update') {
      $('server-detail').classList.add('hidden');
      return;
    }

    const srv = state.view === 'server' ? getSelectedServer() : null;
    if (!srv) {
      state.view = 'dashboard';
      $('dashboard-view').classList.remove('hidden');
      $('server-detail').classList.add('hidden');
      renderDashboard();
      return;
    }

    $('server-detail').classList.remove('hidden');

    const st = srv.runtime.status;
    $('srv-name').textContent = srv.name;
    $('srv-status-dot').className = `status-dot ${st}`;
    $('srv-status-badge').className = `badge ${st}`;
    $('srv-status-badge').textContent = statusLabel(st);

    const srvPlayersBadge = $('srv-players-badge');
    if (st === 'running' && srv.players) {
      srvPlayersBadge.className = `badge players${srv.players.online > 0 ? ' has-online' : ''}`;
      srvPlayersBadge.textContent = `👥 ${formatPlayersCount(srv.players)}`;
      srvPlayersBadge.title = buildPlayersTooltip(srv.players);
    } else {
      srvPlayersBadge.className = 'badge players hidden';
      srvPlayersBadge.textContent = '';
      srvPlayersBadge.title = '';
    }

    $('srv-pid').textContent = `PID: ${srv.runtime.pid ?? '–'}`;
    $('srv-uptime').textContent = `Laufzeit: ${formatUptime(srv.runtime.started_at)}`;
    $('srv-workdir-label').textContent = srv.work_dir;

    const srvPortsEl = $('srv-ports');
    const srvPorts = srv.resources?.ports || [];
    if (srvPorts.length > 0) {
      const built = buildPortsRow(srvPorts, st === 'running', 'server-ports-row');
      srvPortsEl.innerHTML = '';
      while (built.firstChild) srvPortsEl.appendChild(built.firstChild);
      srvPortsEl.classList.remove('hidden');
    } else {
      srvPortsEl.innerHTML = '';
      srvPortsEl.classList.add('hidden');
    }

    const srvPlayersListEl = $('srv-players-list');
    const builtPlayers = st === 'running' ? buildPlayersRow(srv.players, 'server-players-row') : null;
    if (builtPlayers) {
      srvPlayersListEl.innerHTML = '';
      while (builtPlayers.firstChild) srvPlayersListEl.appendChild(builtPlayers.firstChild);
      srvPlayersListEl.classList.remove('hidden');
    } else {
      srvPlayersListEl.innerHTML = '';
      srvPlayersListEl.classList.add('hidden');
    }

    $('btn-start').disabled = st !== 'stopped';
    $('btn-stop').disabled = st === 'stopped';
    $('btn-restart').disabled = st === 'starting' || st === 'stopping';
    $('btn-steam-update').classList.toggle('hidden', !srv.steam_app_id);
    $('console-input').disabled = st !== 'running';

    // Resource Tortendiagramme (SVG Pie Charts: circumference = 2 * PI * 16 = 100.531)
    const PIE_C = 100.531;
    const setPie = (id, pct) => {
      const clamped = Math.max(0, Math.min(100, pct || 0));
      const len = (clamped / 100) * PIE_C;
      $(id).setAttribute('stroke-dasharray', `${len.toFixed(2)} ${PIE_C}`);
    };

    // 1. CPU Pie
    const srvCpu = srv.resources.cpu_percent || 0;
    const hostCpu = Math.max(srvCpu, state.host?.cpu_percent || 0);
    const freeCpu = Math.max(0, 100 - hostCpu);
    setPie('pie-cpu-host', hostCpu);
    setPie('pie-cpu-srv', srvCpu);
    $('stat-cpu-val').textContent = `${srvCpu.toFixed(1)}%`;
    $('leg-cpu-srv').textContent = `Server: ${srvCpu.toFixed(1)}%`;
    $('leg-cpu-host').textContent = `Host: ${hostCpu.toFixed(1)}% (${state.host?.cpu_cores ?? '?'} Kerne)`;
    $('stat-cpu-sub').textContent = `Frei: ${freeCpu.toFixed(1)}%`;

    // 2. RAM Pie
    const srvRam = srv.resources.ram_bytes || 0;
    const hostRamTotal = state.host?.ram_total_bytes || 0;
    const hostRamUsed = Math.max(srvRam, state.host?.ram_used_bytes || 0);
    const hostRamFree = hostRamTotal > hostRamUsed ? hostRamTotal - hostRamUsed : 0;
    const srvRamPct = hostRamTotal > 0 ? (srvRam / hostRamTotal) * 100 : 0;
    const hostRamPct = hostRamTotal > 0 ? (hostRamUsed / hostRamTotal) * 100 : 0;
    setPie('pie-ram-host', hostRamPct);
    setPie('pie-ram-srv', srvRamPct);
    $('stat-ram-val').textContent = formatBytes(srvRam);
    $('leg-ram-srv').textContent = `Server: ${srvRamPct.toFixed(1)}% (${formatBytes(srvRam)})`;
    $('leg-ram-host').textContent = hostRamTotal > 0
      ? `Host: ${hostRamPct.toFixed(1)}% (${formatBytes(hostRamUsed)})`
      : 'Host: –';
    $('stat-ram-sub').textContent = hostRamTotal > 0
      ? `Frei: ${formatBytes(hostRamFree)} / ${formatBytes(hostRamTotal)}`
      : 'Prozess-RSS';

    // 3. Disk Pie
    const dirSize = srv.resources.dir_size_bytes || 0;
    const fsTotal = srv.resources.disk_total_bytes || 0;
    const fsFree = srv.resources.disk_free_bytes || 0;
    const fsUsed = fsTotal > fsFree ? fsTotal - fsFree : 0;
    const dirPct = fsTotal > 0 ? (dirSize / fsTotal) * 100 : 0;
    const fsUsedPct = fsTotal > 0 ? Math.max(dirPct, (fsUsed / fsTotal) * 100) : 0;
    setPie('pie-disk-host', fsUsedPct);
    setPie('pie-disk-srv', dirPct);
    $('stat-disk-val').textContent = formatBytes(dirSize);
    $('leg-disk-srv').textContent = `Ordner: ${dirPct.toFixed(1)}% (${formatBytes(dirSize)})`;
    $('leg-disk-used').textContent = fsTotal > 0
      ? `Belegt: ${fsUsedPct.toFixed(1)}% (${formatBytes(fsUsed)})`
      : 'Belegt: –';
    $('stat-disk-sub').textContent = fsTotal > 0
      ? `Frei: ${formatBytes(fsFree)} / ${formatBytes(fsTotal)}`
      : 'Ordnergröße';

    // Info tab
    const typeLabels = {
      'minecraft-jar': 'Minecraft (Java-Datei .jar)',
      'minecraft-sh': 'Minecraft (.sh Skript)',
      'steamcmd': 'SteamCMD',
      'custom': 'Benutzerdefiniert',
    };
    $('info-id').textContent = srv.id;
    $('info-type').textContent = typeLabels[srv.server_type] || 'Benutzerdefiniert';
    let steamInfo = srv.steam_app_id || '–';
    if (srv.steam_app_id) {
      const details = [];
      details.push(`Login: ${srv.steam_login || 'anonymous'}`);
      if (srv.steam_beta) details.push(`Beta: ${srv.steam_beta}`);
      if (srv.steam_validate !== false) details.push('validate');
      steamInfo = `${srv.steam_app_id} (${details.join(', ')})`;
    }
    $('info-steam-appid').textContent = steamInfo;
    $('info-workdir').textContent = srv.work_dir;
    $('info-exec').textContent = srv.executable || '(noch nicht gesetzt – erst per SteamCMD installieren)';
    $('info-args').textContent = srv.args.length ? srv.args.join(' ') : '(keine)';
    $('info-stopcmd').textContent = srv.stop_command || '(SIGTERM)';
    $('info-timeout').textContent = `${srv.stop_timeout_secs} Sekunden`;
    const envEntries = Object.entries(srv.env || {});
    $('info-env').textContent = envEntries.length
      ? envEntries.map(([k, v]) => `${k}=${v}`).join('\n')
      : '(Standard)';

    // Restart-Plan live status & initial populate on server switch
    $('sched-server-time').textContent = state.serverTime ? `${state.serverTime} Uhr` : '–';
    $('sched-steam-update-wrap').classList.toggle('hidden', !srv.steam_app_id);
    const nextBadge = $('sched-next-badge');
    if (srv.restart_schedule && srv.restart_schedule.enabled && srv.next_restart) {
      nextBadge.className = 'badge running';
      nextBadge.textContent = `Nächster: ${srv.next_restart}`;
    } else if (srv.restart_schedule && srv.restart_schedule.enabled) {
      nextBadge.className = 'badge warning';
      nextBadge.textContent = 'Aktiv (kein Termin)';
    } else {
      nextBadge.className = 'badge stopped';
      nextBadge.textContent = 'Deaktiviert';
    }

    if (state.schedule.serverId !== srv.id && !state.schedule.dirty) {
      loadScheduleFormFromServer(srv);
    } else if (state.schedule.serverId !== srv.id) {
      loadScheduleFormFromServer(srv);
    }
  }

  // ---------- Per-Server Restart Schedule Form ----------
  function loadScheduleFormFromServer(srv) {
    const sc = srv.restart_schedule || {
      enabled: false,
      times: ['04:00'],
      days: [1, 2, 3, 4, 5, 6, 7],
      only_if_running: true,
      warn_minutes: [],
      warn_command: null,
    };
    state.schedule.serverId = srv.id;
    state.schedule.dirty = false;
    state.schedule.days = Array.isArray(sc.days) ? [...sc.days] : [1, 2, 3, 4, 5, 6, 7];
    state.schedule.times = Array.isArray(sc.times) ? [...sc.times] : ['04:00'];

    $('sched-enabled').checked = !!sc.enabled;
    $('sched-only-running').checked = sc.only_if_running !== false;
    $('sched-steam-update-wrap').classList.toggle('hidden', !srv.steam_app_id);
    $('sched-steam-update').checked = !!sc.update_on_restart;
    $('sched-warn-mins').value = Array.isArray(sc.warn_minutes) && sc.warn_minutes.length
      ? sc.warn_minutes.join(', ')
      : '';
    $('sched-warn-cmd').value = sc.warn_command || '';
    $('sched-error').classList.add('hidden');
    $('sched-dirty-badge').classList.add('hidden');
    renderScheduleDays();
    renderScheduleTimes();
  }

  function markScheduleDirty() {
    state.schedule.dirty = true;
    $('sched-dirty-badge').classList.remove('hidden');
  }

  function renderScheduleDays() {
    document.querySelectorAll('#sched-days .day-pill').forEach((btn) => {
      const d = parseInt(btn.dataset.day, 10);
      btn.classList.toggle('active', state.schedule.days.includes(d));
    });
  }

  function renderScheduleTimes() {
    const wrap = $('sched-times-list');
    wrap.innerHTML = '';
    if (state.schedule.times.length === 0) {
      const empty = document.createElement('span');
      empty.className = 'muted';
      empty.style.fontSize = '12px';
      empty.textContent = 'Keine Uhrzeit eingetragen.';
      wrap.appendChild(empty);
      return;
    }
    const sorted = [...state.schedule.times].sort();
    for (const t of sorted) {
      const chip = document.createElement('span');
      chip.className = 'time-chip';
      const label = document.createElement('span');
      label.textContent = `${t} Uhr`;
      const rm = document.createElement('button');
      rm.type = 'button';
      rm.className = 'time-chip-rm';
      rm.title = 'Uhrzeit entfernen';
      rm.textContent = '✕';
      rm.onclick = () => {
        state.schedule.times = state.schedule.times.filter((x) => x !== t);
        markScheduleDirty();
        renderScheduleTimes();
      };
      chip.append(label, rm);
      wrap.appendChild(chip);
    }
  }

  document.querySelectorAll('#sched-days .day-pill').forEach((btn) => {
    btn.addEventListener('click', () => {
      const d = parseInt(btn.dataset.day, 10);
      if (state.schedule.days.includes(d)) {
        state.schedule.days = state.schedule.days.filter((x) => x !== d);
      } else {
        state.schedule.days.push(d);
      }
      markScheduleDirty();
      renderScheduleDays();
    });
  });

  $('btn-sched-add-time').addEventListener('click', () => {
    const val = ($('sched-time-input').value || '').trim();
    if (!/^\d{2}:\d{2}$/.test(val)) {
      toast('Bitte gültige Uhrzeit (HH:MM) wählen.', 'error');
      return;
    }
    if (!state.schedule.times.includes(val)) {
      state.schedule.times.push(val);
      state.schedule.times.sort();
      markScheduleDirty();
      renderScheduleTimes();
    }
  });

  ['sched-enabled', 'sched-only-running', 'sched-steam-update', 'sched-warn-mins', 'sched-warn-cmd'].forEach((id) => {
    $(id).addEventListener('input', markScheduleDirty);
    $(id).addEventListener('change', markScheduleDirty);
  });

  $('schedule-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const srv = getSelectedServer();
    if (!srv) return;
    const errEl = $('sched-error');
    errEl.classList.add('hidden');

    const rawWarn = $('sched-warn-mins').value.trim();
    const warnMinutes = [];
    if (rawWarn) {
      for (const part of rawWarn.split(/[,\s;]+/)) {
        if (!part) continue;
        const n = parseInt(part, 10);
        if (isNaN(n) || n < 1 || n > 60) {
          errEl.textContent = `Ungültige Vorwarnzeit "${part}" (erlaubt: 1–60 Minuten).`;
          errEl.classList.remove('hidden');
          return;
        }
        warnMinutes.push(n);
      }
    }

    const payload = {
      enabled: $('sched-enabled').checked,
      times: state.schedule.times,
      days: state.schedule.days,
      only_if_running: $('sched-only-running').checked,
      update_on_restart: !!srv.steam_app_id && $('sched-steam-update').checked,
      warn_minutes: warnMinutes,
      warn_command: $('sched-warn-cmd').value.trim() || null,
    };

    try {
      const res = await api(`/api/servers/${srv.id}/schedule`, {
        method: 'PUT',
        body: JSON.stringify(payload),
      });
      srv.restart_schedule = res.restart_schedule;
      srv.next_restart = res.next_restart;
      loadScheduleFormFromServer(srv);
      renderSelectedServer();
      toast('Restart-Plan gespeichert.', 'success');
    } catch (err) {
      errEl.textContent = err.message;
      errEl.classList.remove('hidden');
    }
  });

  // ---------- Server Actions ----------
  $('btn-start').addEventListener('click', async () => {
    const srv = getSelectedServer();
    if (!srv) return;
    try {
      await api(`/api/servers/${srv.id}/start`, { method: 'POST' });
      toast(`Server "${srv.name}" wird gestartet…`, 'success');
      loadServers(false);
    } catch (err) {
      toast(err.message, 'error');
    }
  });

  $('btn-stop').addEventListener('click', async () => {
    const srv = getSelectedServer();
    if (!srv) return;
    try {
      await api(`/api/servers/${srv.id}/stop`, { method: 'POST' });
      toast(`Stop-Signal an "${srv.name}" gesendet.`, 'info');
      loadServers(false);
    } catch (err) {
      toast(err.message, 'error');
    }
  });

  async function executeRestart(srv, withUpdate = false) {
    try {
      if (withUpdate) {
        toast(`Stoppe "${srv.name}" und starte SteamCMD-Update…`, 'info');
        await api(`/api/servers/${srv.id}/restart`, {
          method: 'POST',
          body: JSON.stringify({ update: true }),
        });
        selectServer(srv.id);
        document.querySelector('.tab-btn[data-tab="console"]')?.click();
        loadServers(false);
      } else {
        toast(`Starte "${srv.name}" neu…`, 'info');
        await api(`/api/servers/${srv.id}/restart`, {
          method: 'POST',
          body: JSON.stringify({ update: false }),
        });
        toast(`Server "${srv.name}" neu gestartet.`, 'success');
        loadServers(false);
      }
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  function triggerRestartFlow(srv) {
    if (!srv) return;
    if (srv.steam_app_id) {
      state.pendingRestartId = srv.id;
      $('restart-modal-text').textContent =
        `Wie möchtest du "${srv.name}" (Steam App-ID ${srv.steam_app_id}) neu starten? Bei einem Update wird der Fortschritt live in der Server-Konsole angezeigt.`;
      $('restart-modal').classList.remove('hidden');
      return;
    }
    executeRestart(srv, false);
  }

  $('btn-restart').addEventListener('click', () => {
    triggerRestartFlow(getSelectedServer());
  });

  $('btn-restart-plain').addEventListener('click', async () => {
    $('restart-modal').classList.add('hidden');
    const srv = state.servers.find((s) => s.id === state.pendingRestartId) || getSelectedServer();
    state.pendingRestartId = null;
    if (srv) await executeRestart(srv, false);
  });

  $('btn-restart-update').addEventListener('click', async () => {
    $('restart-modal').classList.add('hidden');
    const srv = state.servers.find((s) => s.id === state.pendingRestartId) || getSelectedServer();
    state.pendingRestartId = null;
    if (srv) await executeRestart(srv, true);
  });

  $('btn-refresh-disk').addEventListener('click', () => {
    toast('Berechne Ordnergröße neu…', 'info');
    loadServers(true);
  });

  function buildSteamCmdCommand(srv) {
    const safeDir = (srv.work_dir || '').replace(/"/g, '\\"');
    const login = (srv.steam_login || 'anonymous').trim() || 'anonymous';
    const parts = ['steamcmd'];
    if (srv.steam_platform === 'windows') {
      parts.push('+@sSteamCmdForcePlatformType windows');
    }
    parts.push(
      `+force_install_dir "${safeDir}"`,
      `+login ${login}`,
      `+app_update ${srv.steam_app_id}`,
    );
    if (srv.steam_beta) parts.push(`-beta ${srv.steam_beta}`);
    if (srv.steam_beta_password) parts.push(`-betapassword "${srv.steam_beta_password}"`);
    if (srv.steam_validate !== false) parts.push('validate');
    parts.push('+quit');
    return parts.join(' ');
  }

  $('btn-steam-update').addEventListener('click', async () => {
    const srv = getSelectedServer();
    if (!srv || !srv.steam_app_id) return;
    if (srv.runtime.status !== 'stopped') {
      toast('Bitte stoppe den Server zuerst vor dem SteamCMD-Update.', 'error');
      return;
    }
    const defaultCmd = buildSteamCmdCommand(srv);
    const cmd = await showDialog({
      title: 'SteamCMD Update / Installation',
      message: `SteamCMD-Befehl für "${srv.name}" (App-ID ${srv.steam_app_id}) im Terminal ausführen:`,
      inputDefault: defaultCmd,
      confirmText: 'Im Terminal starten',
    });
    if (!cmd) return;
    openTerminalView(srv.id, '', cmd, true);
  });

  // SteamCMD Game Presets
  const STEAM_PRESETS = {
    palworld: {
      name: 'Palworld',
      appId: '2394010',
      login: 'anonymous',
      bin: './PalServer.sh',
      args: '-useperfthreads -NoAsyncLoadingThread -UseMultithreadForDS',
    },
    valheim: {
      name: 'Valheim',
      appId: '896660',
      login: 'anonymous',
      bin: './start_server.sh',
      args: '',
    },
    satisfactory: {
      name: 'Satisfactory',
      appId: '1690800',
      login: 'anonymous',
      bin: './FactoryServer.sh',
      args: '',
    },
    cs2: {
      name: 'Counter-Strike 2',
      appId: '730',
      login: 'anonymous',
      bin: './game/bin/linuxsteamrt64/cs2',
      args: '-dedicated +map de_dust2',
    },
    '7dtd': {
      name: '7 Days to Die',
      appId: '294420',
      login: 'anonymous',
      bin: './startserver.sh',
      args: '-configfile=serverconfig.xml',
    },
    ark: {
      name: 'ARK Survival Evolved',
      appId: '376030',
      login: 'anonymous',
      bin: './ShooterGame/Binaries/Linux/ShooterGameServer',
      args: 'TheIsland?listen -server -log',
    },
    rust: {
      name: 'Rust',
      appId: '258550',
      login: 'anonymous',
      bin: './RustDedicated',
      args: '-batchmode +server.port 28015 +server.level "Procedural Map"',
    },
    vrising: {
      name: 'V Rising',
      appId: '1829350',
      login: 'anonymous',
      platform: 'windows',
      bin: 'wine ./VRisingServer.exe',
      args: '-persistentDataPath ./save-data',
      env: 'WINEDEBUG=-all',
    },
    corekeeper: {
      name: 'Core Keeper',
      appId: '1963720',
      login: 'anonymous',
      bin: './_launch.sh',
      args: '',
    },
    enshrouded: {
      name: 'Enshrouded',
      appId: '2278520',
      login: 'anonymous',
      platform: 'windows',
      bin: 'wine ./enshrouded_server.exe',
      args: '',
      env: 'WINEDEBUG=-all',
    },
  };

  // Add / Edit / Delete Server (with Minecraft / SteamCMD / Custom presets)
  let modalServerType = 'minecraft'; // 'minecraft' | 'steamcmd' | 'custom'
  let modalMcMode = 'jar'; // 'jar' | 'sh'
  let modalWorkdirTouched = false;

  function quoteArg(val) {
    const s = (val || '').trim();
    if (!s) return '';
    return /\s/.test(s) ? `"${s.replace(/"/g, '\\"')}"` : s;
  }

  function slugifyFolder(name) {
    return (name || '')
      .trim()
      .replace(/[^A-Za-z0-9._-]+/g, '_')
      .replace(/^_+|_+$/g, '');
  }

  function getServersRootBase() {
    return (state.homeRootDir || '').replace(/\/+$/, '');
  }

  function stripServersRoot(fullPath) {
    const raw = (fullPath || '').trim();
    const base = getServersRootBase();
    if (base && raw.startsWith(`${base}/`)) {
      return raw.slice(base.length + 1);
    }
    return raw;
  }

  function resolveWorkDirInput(rawInput) {
    const val = (rawInput || '').trim();
    if (!val) return '';
    if (val.startsWith('/')) return val;
    const base = getServersRootBase();
    const clean = val.replace(/^\/+/, '');
    return base ? `${base}/${clean}` : clean;
  }

  function updateWorkdirPrefixUI() {
    const base = getServersRootBase();
    const prefixEl = $('srv-form-workdir-prefix');
    const val = $('srv-form-workdir').value.trim();
    if (!base || val.startsWith('/')) {
      prefixEl.classList.add('hidden');
    } else {
      prefixEl.textContent = `${base}/`;
      prefixEl.classList.remove('hidden');
    }
  }

  function maybeAutoFillWorkdir() {
    if (modalWorkdirTouched || $('srv-form-id').value) return;
    const slug = slugifyFolder($('srv-form-name').value);
    $('srv-form-workdir').value = slug;
    updateWorkdirPrefixUI();
  }

  $('srv-form-name').addEventListener('input', maybeAutoFillWorkdir);
  $('srv-form-workdir').addEventListener('input', () => {
    modalWorkdirTouched = true;
    updateWorkdirPrefixUI();
  });

  function updatePresetUI(rebuildCmd = true) {
    document.querySelectorAll('#srv-type-tabs .preset-tab').forEach((b) => {
      b.classList.toggle('active', b.dataset.type === modalServerType);
    });
    document.querySelectorAll('#mc-mode-tabs .preset-subtab').forEach((b) => {
      b.classList.toggle('active', b.dataset.mode === modalMcMode);
    });

    const isEdit = !!$('srv-form-id').value;
    $('preset-minecraft-box').classList.toggle('hidden', modalServerType !== 'minecraft');
    $('preset-steamcmd-box').classList.toggle('hidden', modalServerType !== 'steamcmd');
    $('steam-install-now-wrap').classList.toggle('hidden', isEdit);
    $('mc-jar-fields').classList.toggle('hidden', modalMcMode !== 'jar');
    $('mc-sh-fields').classList.toggle('hidden', modalMcMode !== 'sh');
    updateSteamWineBanner();

    const cmdInput = $('srv-form-command');
    const cmdHint = $('srv-form-command-hint');
    if (modalServerType === 'steamcmd') {
      cmdInput.required = false;
      cmdInput.placeholder = 'Optional – erst per SteamCMD installieren oder z. B. bash ./PalServer.sh';
      cmdHint.textContent = 'Bei SteamCMD optional: Du kannst den Server erst herunterladen und die Start-Datei später unter „Bearbeiten“ eintragen.';
    } else if (modalServerType === 'minecraft') {
      cmdInput.required = true;
      cmdInput.placeholder = modalMcMode === 'jar'
        ? 'java -Xms2G -Xmx4G -jar server.jar nogui'
        : 'bash run.sh nogui';
      cmdHint.textContent = 'Wird aus den Feldern oben erzeugt (bei Bedarf frei anpassbar) und ohne Shell ausgeführt.';
    } else {
      cmdInput.required = true;
      cmdInput.placeholder = './mein-server --port 7777';
      cmdHint.textContent = 'Direkte Prozessausführung ohne Shell (Schutz vor Command Injection).';
    }

    if (rebuildCmd) rebuildPresetCommand();
  }

  function rebuildPresetCommand() {
    if (modalServerType === 'minecraft') {
      if (modalMcMode === 'jar') {
        const xms = $('mc-ram-min').value.trim();
        const xmx = $('mc-ram-max').value.trim();
        const jar = $('mc-jar-file').value.trim() || 'server.jar';
        const extra = $('mc-jar-args').value.trim();
        const parts = ['java'];
        if (xms) parts.push(`-Xms${xms}`);
        if (xmx) parts.push(`-Xmx${xmx}`);
        parts.push('-jar', quoteArg(jar));
        if (extra) parts.push(extra);
        $('srv-form-command').value = parts.join(' ');
      } else {
        const sh = $('mc-sh-file').value.trim() || 'run.sh';
        const extra = $('mc-sh-args').value.trim();
        const parts = ['bash', quoteArg(sh)];
        if (extra) parts.push(extra);
        $('srv-form-command').value = parts.join(' ');
      }
      if (!$('srv-form-stopcmd').value.trim()) {
        $('srv-form-stopcmd').value = 'stop';
      }
    } else if (modalServerType === 'steamcmd') {
      const bin = $('steam-start-bin').value.trim();
      const args = $('steam-start-args').value.trim();
      if (bin) {
        let parts;
        if (bin.startsWith('wine ')) {
          parts = ['wine', quoteArg(bin.slice(5).trim())];
        } else if (bin.endsWith('.exe')) {
          parts = ['wine', quoteArg(bin)];
        } else if (bin.endsWith('.sh') && !bin.startsWith('bash ')) {
          parts = ['bash', quoteArg(bin)];
        } else {
          parts = [quoteArg(bin)];
        }
        if (args) parts.push(args);
        $('srv-form-command').value = parts.join(' ');
      } else {
        $('srv-form-command').value = '';
      }
    }
  }

  function updateSteamWineBanner() {
    const isWin = $('steam-windows').checked && modalServerType === 'steamcmd';
    const banner = $('steam-wine-banner');
    if (!isWin) {
      banner.classList.add('hidden');
      return;
    }
    banner.classList.remove('hidden');
    if (state.wineInstalled) {
      banner.classList.add('ok');
      $('steam-wine-msg').innerHTML = '<strong>✓ Wine ist installiert:</strong> Windows-Server (<code>.exe</code>) können direkt gestartet werden.';
      $('steam-wine-install-wrap').classList.add('hidden');
    } else {
      banner.classList.remove('ok');
      $('steam-wine-msg').innerHTML = '<strong>Wine fehlt auf dem Server:</strong> Für Windows-Dedicated-Server wie Enshrouded oder V Rising muss einmalig <code>wine</code> installiert werden.';
      $('steam-wine-install-wrap').classList.remove('hidden');
    }
  }

  $('steam-windows').addEventListener('change', () => {
    updateSteamWineBanner();
    if ($('steam-windows').checked && !$('srv-form-env').value.includes('WINEDEBUG=')) {
      const cur = $('srv-form-env').value.trim();
      $('srv-form-env').value = cur ? `${cur}\nWINEDEBUG=-all` : 'WINEDEBUG=-all';
    }
  });

  $('btn-install-wine').addEventListener('click', () => {
    $('server-modal').classList.add('hidden');
    const cmd = 'su - -c "dpkg --add-architecture i386 && apt-get update && apt-get install -y wine wine64 wine32 && echo Wine erfolgreich installiert."';
    openTerminalView(EXPLORER_ROOT_ID, '', cmd, true);
  });

  $('steam-preset').addEventListener('change', (e) => {
    const key = e.target.value;
    const preset = STEAM_PRESETS[key];
    if (!preset) return;
    $('steam-app-id').value = preset.appId;
    $('steam-login').value = preset.login || 'anonymous';
    $('steam-windows').checked = preset.platform === 'windows';
    $('steam-start-bin').value = preset.bin || '';
    $('steam-start-args').value = preset.args || '';
    if (preset.env && !$('srv-form-env').value.includes(preset.env)) {
      const cur = $('srv-form-env').value.trim();
      $('srv-form-env').value = cur ? `${cur}\n${preset.env}` : preset.env;
    }
    if (!$('srv-form-name').value.trim()) {
      $('srv-form-name').value = preset.name;
      maybeAutoFillWorkdir();
    }
    updateSteamWineBanner();
    rebuildPresetCommand();
  });

  document.querySelectorAll('#srv-type-tabs .preset-tab').forEach((btn) => {
    btn.addEventListener('click', () => {
      modalServerType = btn.dataset.type;
      if (modalServerType === 'minecraft') {
        if (!$('srv-form-stopcmd').value.trim()) $('srv-form-stopcmd').value = 'stop';
      } else if (modalServerType === 'steamcmd') {
        if ($('srv-form-stopcmd').value.trim() === 'stop') $('srv-form-stopcmd').value = '';
      }
      updatePresetUI(modalServerType !== 'custom');
    });
  });

  document.querySelectorAll('#mc-mode-tabs .preset-subtab').forEach((btn) => {
    btn.addEventListener('click', () => {
      modalMcMode = btn.dataset.mode;
      updatePresetUI(true);
    });
  });

  ['mc-jar-file', 'mc-ram-min', 'mc-ram-max', 'mc-jar-args', 'mc-sh-file', 'mc-sh-args', 'steam-start-bin', 'steam-start-args']
    .forEach((id) => {
      $(id).addEventListener('input', () => rebuildPresetCommand());
    });

  function populatePresetFieldsFromServer(srv) {
    const exe = (srv.executable || '').trim();
    const args = Array.isArray(srv.args) ? srv.args : [];

    // Reset preset fields to clean defaults before parsing
    $('mc-jar-file').value = 'server.jar';
    $('mc-ram-min').value = '';
    $('mc-ram-max').value = '';
    $('mc-jar-args').value = '';
    $('mc-sh-file').value = 'run.sh';
    $('mc-sh-args').value = '';
    $('steam-start-bin').value = '';
    $('steam-start-args').value = '';

    if (srv.server_type === 'minecraft-jar') {
      let xms = '';
      let xmx = '';
      let jar = '';
      const extra = [];
      for (let i = 0; i < args.length; i++) {
        const a = args[i];
        if (a.startsWith('-Xms') && !xms) {
          xms = a.slice(4);
        } else if (a.startsWith('-Xmx') && !xmx) {
          xmx = a.slice(4);
        } else if (a === '-jar' && i + 1 < args.length && !jar) {
          jar = args[++i];
        } else {
          extra.push(quoteArg(a));
        }
      }
      $('mc-ram-min').value = xms;
      $('mc-ram-max').value = xmx;
      $('mc-jar-file').value = jar || 'server.jar';
      $('mc-jar-args').value = extra.join(' ');
    } else if (srv.server_type === 'minecraft-sh') {
      const isShell = exe === 'bash' || exe === 'sh' || exe === '/bin/bash' || exe === '/bin/sh';
      if (isShell && args.length > 0) {
        $('mc-sh-file').value = args[0];
        $('mc-sh-args').value = args.slice(1).map(quoteArg).join(' ');
      } else if (exe) {
        $('mc-sh-file').value = exe;
        $('mc-sh-args').value = args.map(quoteArg).join(' ');
      }
    } else if (srv.server_type === 'steamcmd') {
      const isShell = exe === 'bash' || exe === 'sh' || exe === '/bin/bash' || exe === '/bin/sh';
      const isWine = exe === 'wine' || exe === 'wine64' || exe === '/usr/bin/wine' || exe === '/usr/bin/wine64';
      if (isShell && args.length > 0) {
        $('steam-start-bin').value = args[0];
        $('steam-start-args').value = args.slice(1).map(quoteArg).join(' ');
      } else if (isWine && args.length > 0) {
        $('steam-start-bin').value = `wine ${args[0]}`;
        $('steam-start-args').value = args.slice(1).map(quoteArg).join(' ');
      } else if (exe) {
        $('steam-start-bin').value = exe;
        $('steam-start-args').value = args.map(quoteArg).join(' ');
      }
    }
  }

  function openServerModal(srv = null, prefill = null) {
    $('server-form-error').classList.add('hidden');
    if (srv) {
      modalWorkdirTouched = true;
      $('server-modal-title').textContent = 'Gameserver bearbeiten';
      $('srv-form-id').value = srv.id;
      $('srv-form-name').value = srv.name;
      $('srv-form-workdir').value = stripServersRoot(srv.work_dir);
      $('srv-form-workdir').placeholder = 'mein-server';
      updateWorkdirPrefixUI();
      $('srv-form-createdir').checked = false;
      $('srv-form-command').value = srv.command_display;
      $('srv-form-stopcmd').value = srv.stop_command || '';
      $('srv-form-timeout').value = srv.stop_timeout_secs || 15;
      $('steam-preset').value = '';
      $('steam-app-id').value = srv.steam_app_id || '';
      $('steam-login').value = srv.steam_login || 'anonymous';
      $('steam-beta').value = srv.steam_beta || '';
      $('steam-beta-pw').value = srv.steam_beta_password || '';
      $('steam-validate').checked = srv.steam_validate !== false;
      $('steam-windows').checked = srv.steam_platform === 'windows';
      populatePresetFieldsFromServer(srv);
      $('srv-form-env').value = Object.entries(srv.env || {})
        .map(([k, v]) => `${k}=${v}`)
        .join('\n');

      if (srv.server_type === 'minecraft-jar') {
        modalServerType = 'minecraft';
        modalMcMode = 'jar';
      } else if (srv.server_type === 'minecraft-sh') {
        modalServerType = 'minecraft';
        modalMcMode = 'sh';
      } else if (srv.server_type === 'steamcmd') {
        modalServerType = 'steamcmd';
      } else {
        modalServerType = 'custom';
      }
      updatePresetUI(false);
      updateSteamWineBanner();
    } else {
      modalWorkdirTouched = !!(prefill && prefill.workDir);
      $('server-modal-title').textContent = 'Neuer Gameserver';
      $('server-form').reset();
      $('srv-form-id').value = '';
      $('srv-form-timeout').value = 15;
      $('srv-form-createdir').checked = true;
      $('mc-jar-file').value = 'server.jar';
      $('mc-ram-min').value = '2G';
      $('mc-ram-max').value = '4G';
      $('mc-jar-args').value = 'nogui';
      $('mc-sh-file').value = 'run.sh';
      $('mc-sh-args').value = 'nogui';
      $('srv-form-stopcmd').value = 'stop';
      $('steam-preset').value = '';
      $('steam-app-id').value = '';
      $('steam-login').value = 'anonymous';
      $('steam-beta').value = '';
      $('steam-beta-pw').value = '';
      $('steam-validate').checked = true;
      $('steam-windows').checked = false;
      $('steam-install-now').checked = true;
      $('steam-start-bin').value = '';
      $('steam-start-args').value = '';

      modalServerType = 'minecraft';
      modalMcMode = 'jar';

      $('srv-form-workdir').placeholder = 'mein-server';

      if (prefill) {
        if (prefill.name) $('srv-form-name').value = prefill.name;
        if (prefill.workDir) $('srv-form-workdir').value = stripServersRoot(prefill.workDir);
      }
      updateWorkdirPrefixUI();
      updatePresetUI(true);
      updateSteamWineBanner();
    }
    $('server-modal').classList.remove('hidden');
    setTimeout(() => $('srv-form-name').focus(), 20);
  }

  $('btn-add-server').addEventListener('click', () => openServerModal(null));
  $('btn-empty-add').addEventListener('click', () => openServerModal(null));
  $('btn-edit-server').addEventListener('click', () => {
    const srv = getSelectedServer();
    if (srv) openServerModal(srv);
  });

  $('server-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const errEl = $('server-form-error');
    errEl.classList.add('hidden');

    const env = {};
    const envLines = $('srv-form-env').value.split(/\r?\n/);
    for (const raw of envLines) {
      const line = raw.trim();
      if (!line || line.startsWith('#')) continue;
      const idx = line.indexOf('=');
      if (idx <= 0) {
        errEl.textContent = `Ungültige Umgebungsvariable (erwartet KEY=WERT): ${line}`;
        errEl.classList.remove('hidden');
        return;
      }
      env[line.slice(0, idx).trim()] = line.slice(idx + 1);
    }

    const id = $('srv-form-id').value;
    const resolvedType = modalServerType === 'minecraft'
      ? (modalMcMode === 'jar' ? 'minecraft-jar' : 'minecraft-sh')
      : modalServerType;
    const isSteam = modalServerType === 'steamcmd';
    const steamAppId = isSteam ? ($('steam-app-id').value.trim() || null) : null;
    if (isSteam && !steamAppId) {
      errEl.textContent = 'Bitte eine Steam App-ID angeben (z. B. 2394010 für Palworld).';
      errEl.classList.remove('hidden');
      return;
    }

    const payload = {
      name: $('srv-form-name').value.trim(),
      server_type: resolvedType,
      steam_app_id: steamAppId,
      steam_login: isSteam ? ($('steam-login').value.trim() || 'anonymous') : null,
      steam_beta: isSteam ? ($('steam-beta').value.trim() || null) : null,
      steam_beta_password: isSteam ? ($('steam-beta-pw').value.trim() || null) : null,
      steam_validate: isSteam ? $('steam-validate').checked : true,
      steam_platform: isSteam ? ($('steam-windows').checked ? 'windows' : 'linux') : null,
      work_dir: resolveWorkDirInput($('srv-form-workdir').value),
      command_line: $('srv-form-command').value.trim(),
      stop_command: $('srv-form-stopcmd').value.trim() || null,
      stop_timeout_secs: parseInt($('srv-form-timeout').value, 10) || 15,
      create_dir: $('srv-form-createdir').checked,
      env,
    };

    const installNow = !id && isSteam && steamAppId && $('steam-install-now').checked;

    try {
      let createdSrv = null;
      if (id) {
        await api(`/api/servers/${id}`, { method: 'PUT', body: JSON.stringify(payload) });
        toast('Server-Konfiguration gespeichert.', 'success');
      } else {
        createdSrv = await api('/api/servers', { method: 'POST', body: JSON.stringify(payload) });
        state.view = 'server';
        state.selectedId = createdSrv.id;
        toast('Gameserver angelegt.', 'success');
      }
      $('server-modal').classList.add('hidden');
      await loadServers(true);
      if (installNow && createdSrv) {
        const cmd = buildSteamCmdCommand(createdSrv);
        openTerminalView(createdSrv.id, '', cmd, true);
      } else if (state.selectedId) {
        connectConsoleWs(state.selectedId);
        if (state.activeTab === 'files') serverExplorer.load('');
      }
    } catch (err) {
      errEl.textContent = err.message;
      errEl.classList.remove('hidden');
    }
  });

  $('btn-delete-server').addEventListener('click', () => {
    const srv = getSelectedServer();
    if (!srv) return;
    state.pendingDeleteId = srv.id;
    $('del-srv-name').textContent = srv.name;
    $('del-srv-workdir').textContent = srv.work_dir;
    $('del-srv-files').checked = false;
    $('del-srv-warn').classList.add('hidden');
    $('del-srv-error').classList.add('hidden');
    $('btn-del-srv-confirm').textContent = 'Nur aus GUI entfernen';
    $('delete-server-modal').classList.remove('hidden');
  });

  $('del-srv-files').addEventListener('change', (e) => {
    const checked = e.target.checked;
    $('del-srv-warn').classList.toggle('hidden', !checked);
    $('btn-del-srv-confirm').textContent = checked
      ? 'Server & alle Dateien löschen'
      : 'Nur aus GUI entfernen';
  });

  $('delete-server-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const srv = state.servers.find((s) => s.id === state.pendingDeleteId) || getSelectedServer();
    if (!srv) return;
    const errEl = $('del-srv-error');
    errEl.classList.add('hidden');
    const deleteFiles = $('del-srv-files').checked;

    try {
      const res = await api(`/api/servers/${srv.id}?delete_files=${deleteFiles ? 'true' : 'false'}`, {
        method: 'DELETE',
      });
      $('delete-server-modal').classList.add('hidden');
      state.pendingDeleteId = null;
      toast(
        res.files_deleted
          ? `"${srv.name}" inkl. aller Dateien wurde gelöscht.`
          : `"${srv.name}" wurde aus der GUI entfernt (Dateien behalten).`,
        'success'
      );
      state.view = 'dashboard';
      state.selectedId = null;
      closeWs();
      loadServers(true);
    } catch (err) {
      errEl.textContent = err.message;
      errEl.classList.remove('hidden');
    }
  });

  // ---------- Tabs ----------
  document.querySelectorAll('.tab-btn').forEach((btn) => {
    btn.addEventListener('click', () => {
      const tab = btn.dataset.tab;
      state.activeTab = tab;
      document.querySelectorAll('.tab-btn').forEach((b) => b.classList.toggle('active', b === btn));
      document.querySelectorAll('.tab-panel').forEach((p) => p.classList.toggle('active', p.id === `tab-${tab}`));
      if (tab === 'files' && state.selectedId) {
        serverExplorer.load(state.currentPath);
      }
    });
  });

  // ---------- Live WebSocket Console ----------
  function closeWs() {
    if (state.wsReconnectTimer) {
      clearTimeout(state.wsReconnectTimer);
      state.wsReconnectTimer = null;
    }
    if (state.ws) {
      state.ws.onclose = null;
      state.ws.close();
      state.ws = null;
    }
    $('ws-dot').classList.remove('open');
    $('ws-label').textContent = 'Getrennt';
  }

  function connectConsoleWs(serverId) {
    closeWs();
    if (!serverId || !state.authenticated) return;

    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const ws = new WebSocket(`${proto}//${location.host}/api/servers/${serverId}/console/ws`);
    state.ws = ws;

    ws.onopen = () => {
      $('ws-dot').classList.add('open');
      $('ws-label').textContent = 'Live verbunden';
    };

    ws.onmessage = (ev) => {
      let msg;
      try { msg = JSON.parse(ev.data); } catch { return; }

      if (msg.type === 'init') {
        const out = $('console-output');
        out.innerHTML = '';
        for (const line of (msg.lines || [])) {
          appendConsoleLine(line, false);
        }
        scrollConsoleToBottom();
      } else if (msg.type === 'log') {
        appendConsoleLine(msg.line, true);
      } else if (msg.type === 'status') {
        const srv = state.servers.find((s) => s.id === serverId);
        if (srv) {
          srv.runtime = {
            status: msg.status,
            pid: msg.pid,
            started_at: msg.started_at,
            exit_code: msg.exit_code,
          };
          renderSidebar();
          renderSelectedServer();
        }
      }
    };

    ws.onclose = () => {
      $('ws-dot').classList.remove('open');
      $('ws-label').textContent = 'Verbindung getrennt – verbinde neu…';
      if (state.authenticated && state.selectedId === serverId) {
        state.wsReconnectTimer = setTimeout(() => connectConsoleWs(serverId), 2000);
      }
    };
  }

  function appendConsoleLine(rawLine, autoScroll = true) {
    const out = $('console-output');
    const clean = stripAnsi(rawLine);
    const div = document.createElement('div');
    div.className = 'log-line';
    if (clean.startsWith('[GUI]')) div.classList.add('gui');
    else if (clean.startsWith('> ')) div.classList.add('cmd');
    else if (/\b(ERROR|FATAL|SEVERE|Exception)\b/i.test(clean)) div.classList.add('err');
    else if (/\b(WARN|WARNING)\b/i.test(clean)) div.classList.add('warn');
    div.textContent = clean;
    out.appendChild(div);

    // Keep DOM light (< 700 nodes)
    while (out.childElementCount > 700) {
      out.firstElementChild.remove();
    }
    if (autoScroll && $('chk-autoscroll').checked) {
      scrollConsoleToBottom();
    }
  }

  function scrollConsoleToBottom() {
    const out = $('console-output');
    out.scrollTop = out.scrollHeight;
  }

  $('btn-clear-console').addEventListener('click', () => {
    $('console-output').innerHTML = '';
  });

  $('console-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const input = $('console-input');
    const cmd = input.value.trim();
    if (!cmd || !state.selectedId) return;

    state.cmdHistory.push(cmd);
    if (state.cmdHistory.length > 50) state.cmdHistory.shift();
    state.cmdHistoryIdx = state.cmdHistory.length;
    input.value = '';

    if (state.ws && state.ws.readyState === WebSocket.OPEN) {
      state.ws.send(JSON.stringify({ type: 'command', command: cmd }));
    } else {
      try {
        await api(`/api/servers/${state.selectedId}/command`, {
          method: 'POST',
          body: JSON.stringify({ command: cmd }),
        });
      } catch (err) {
        toast(err.message, 'error');
      }
    }
  });

  $('console-input').addEventListener('keydown', (e) => {
    if (e.key === 'ArrowUp') {
      if (state.cmdHistory.length === 0) return;
      e.preventDefault();
      state.cmdHistoryIdx = Math.max(0, state.cmdHistoryIdx - 1);
      $('console-input').value = state.cmdHistory[state.cmdHistoryIdx] || '';
    } else if (e.key === 'ArrowDown') {
      if (state.cmdHistory.length === 0) return;
      e.preventDefault();
      state.cmdHistoryIdx = Math.min(state.cmdHistory.length, state.cmdHistoryIdx + 1);
      $('console-input').value = state.cmdHistory[state.cmdHistoryIdx] || '';
    }
  });

  // ---------- Reusable File Explorer Controller (Hauptseite + Server-Tab) ----------
  function fileIcon(entry) {
    if (entry.is_dir) return '📁';
    if (entry.extractable) return '📦';
    if (entry.editable) return '📝';
    return '📄';
  }

  function createFileExplorer(cfg) {
    let dragDepth = 0;
    const dropzone = $(cfg.dropzoneId);
    const overlay = $(cfg.overlayId);
    const queue = $(cfg.queueId);

    async function load(path = '') {
      const targetId = cfg.getTargetId();
      if (!targetId) return;
      try {
        const q = encodeURIComponent(path);
        const data = await api(`/api/servers/${targetId}/files?path=${q}`);
        cfg.setPath(data.current_path || '');
        if (cfg.onRootDir && data.root_dir) cfg.onRootDir(data.root_dir);
        renderBreadcrumbs(data.breadcrumbs || []);
        renderTable(targetId, data.entries || []);
      } catch (err) {
        toast(err.message, 'error');
      }
    }

    function renderBreadcrumbs(crumbs) {
      const nav = $(cfg.breadcrumbsId);
      nav.innerHTML = '';
      crumbs.forEach((c, idx) => {
        if (idx > 0) {
          const sep = document.createElement('span');
          sep.className = 'crumb-sep';
          sep.textContent = '/';
          nav.appendChild(sep);
        }
        const btn = document.createElement('button');
        btn.className = 'crumb-btn';
        btn.textContent = c.name === '/' ? cfg.rootLabel : c.name;
        btn.onclick = () => load(c.path);
        nav.appendChild(btn);
      });
    }

    function renderTable(targetId, entries) {
      const tbody = $(cfg.tbodyId);
      tbody.innerHTML = '';
      const currentPath = cfg.getPath();

      if (currentPath) {
        const parentPath = currentPath.includes('/')
          ? currentPath.slice(0, currentPath.lastIndexOf('/'))
          : '';
        const tr = document.createElement('tr');
        const td = document.createElement('td');
        td.colSpan = 4;
        const btn = document.createElement('button');
        btn.className = 'file-name-btn mono';
        btn.innerHTML = '<span class="file-icon">↩</span><span>..</span>';
        btn.onclick = () => load(parentPath);
        td.appendChild(btn);
        tr.appendChild(td);
        tbody.appendChild(tr);
      }

      if (entries.length === 0) {
        const tr = document.createElement('tr');
        const td = document.createElement('td');
        td.colSpan = 4;
        td.className = 'muted';
        td.style.textAlign = 'center';
        td.style.padding = '24px';
        td.textContent = 'Dieser Ordner ist leer.';
        tr.appendChild(td);
        tbody.appendChild(tr);
        return;
      }

      for (const entry of entries) {
        const tr = document.createElement('tr');

        const tdName = document.createElement('td');
        const nameBtn = document.createElement('button');
        nameBtn.className = 'file-name-btn';
        const iconSpan = document.createElement('span');
        iconSpan.className = 'file-icon';
        iconSpan.textContent = fileIcon(entry);
        const txtSpan = document.createElement('span');
        txtSpan.textContent = entry.name;
        nameBtn.append(iconSpan, txtSpan);
        nameBtn.onclick = () => {
          if (entry.is_dir) load(entry.path);
          else if (entry.editable) openEditor(targetId, entry.path);
          else window.location.href = `/api/servers/${targetId}/files/download?path=${encodeURIComponent(entry.path)}`;
        };
        tdName.appendChild(nameBtn);

        const tdSize = document.createElement('td');
        tdSize.className = 'col-size muted';
        tdSize.textContent = entry.is_dir ? '–' : formatBytes(entry.size);

        const tdDate = document.createElement('td');
        tdDate.className = 'col-date muted';
        tdDate.textContent = formatDate(entry.modified);

        const tdAct = document.createElement('td');
        tdAct.className = 'col-actions';
        const actions = document.createElement('div');
        actions.className = 'row-actions';

        if (cfg.allowCreateServerFromDir && entry.is_dir) {
          const srvBtn = document.createElement('button');
          srvBtn.className = 'row-btn accent';
          srvBtn.textContent = '+ Server';
          srvBtn.title = 'Diesen Ordner als neuen Gameserver anlegen';
          srvBtn.onclick = () => {
            const base = (state.homeRootDir || '').replace(/\/+$/, '');
            const fullDir = base ? `${base}/${entry.path}` : entry.path;
            openServerModal(null, { name: entry.name, workDir: fullDir });
          };
          actions.appendChild(srvBtn);
        }

        if (entry.editable) {
          const editBtn = document.createElement('button');
          editBtn.className = 'row-btn';
          editBtn.textContent = 'Bearbeiten';
          editBtn.onclick = () => openEditor(targetId, entry.path);
          actions.appendChild(editBtn);
        }

        const lowerName = entry.name.toLowerCase();
        if (!entry.is_dir && (lowerName.endsWith('.jar') || lowerName.endsWith('.sh'))) {
          const runBtn = document.createElement('button');
          runBtn.className = 'row-btn run';
          runBtn.textContent = '▶ Ausführen';
          runBtn.title = 'Im Terminal ausführen';
          runBtn.onclick = async () => {
            const safeName = entry.name.replace(/"/g, '\\"');
            let defaultCmd;
            if (lowerName.endsWith('.jar')) {
              defaultCmd = lowerName.includes('installer')
                ? `java -jar "${safeName}" --installServer`
                : `java -jar "${safeName}"`;
            } else {
              defaultCmd = `bash "${safeName}"`;
            }
            const cmd = await showDialog({
              title: 'Im Terminal ausführen',
              message: `Befehl im Ordner "${cfg.getPath() || cfg.rootLabel}" ausführen:`,
              inputDefault: defaultCmd,
              confirmText: 'Ausführen',
            });
            if (!cmd) return;
            openTerminalView(targetId, cfg.getPath(), cmd, true);
          };
          actions.appendChild(runBtn);
        }

        if (entry.extractable) {
          const extBtn = document.createElement('button');
          extBtn.className = 'row-btn';
          extBtn.textContent = 'Entpacken';
          extBtn.onclick = () => extractArchive(targetId, entry);
          actions.appendChild(extBtn);
        }

        if (!entry.is_dir) {
          const dlLink = document.createElement('a');
          dlLink.className = 'row-btn';
          dlLink.textContent = '↓';
          dlLink.title = 'Datei herunterladen';
          dlLink.href = `/api/servers/${targetId}/files/download?path=${encodeURIComponent(entry.path)}`;
          actions.appendChild(dlLink);
        } else {
          const dlDirLink = document.createElement('a');
          dlDirLink.className = 'row-btn';
          dlDirLink.textContent = '↓ ZIP';
          dlDirLink.title = 'Ordner als Windows-kompatible .zip herunterladen';
          dlDirLink.href = `/api/servers/${targetId}/files/download-dir?path=${encodeURIComponent(entry.path)}`;
          actions.appendChild(dlDirLink);
        }

        const renBtn = document.createElement('button');
        renBtn.className = 'row-btn';
        renBtn.textContent = 'Umbenennen';
        renBtn.onclick = () => renameEntry(targetId, entry);
        actions.appendChild(renBtn);

        const delBtn = document.createElement('button');
        delBtn.className = 'row-btn danger';
        delBtn.textContent = '✕';
        delBtn.title = 'Löschen';
        delBtn.onclick = () => deleteEntry(targetId, entry);
        actions.appendChild(delBtn);

        tdAct.appendChild(actions);
        tr.append(tdName, tdSize, tdDate, tdAct);
        tbody.appendChild(tr);
      }
    }

    async function renameEntry(targetId, entry) {
      const newName = await showDialog({
        title: 'Umbenennen',
        message: `Neuer Name für "${entry.name}":`,
        inputDefault: entry.name,
        confirmText: 'Umbenennen',
      });
      if (!newName || newName === entry.name) return;
      try {
        await api(`/api/servers/${targetId}/files/rename`, {
          method: 'POST',
          body: JSON.stringify({ path: entry.path, new_name: newName }),
        });
        toast('Erfolgreich umbenannt.', 'success');
        load(cfg.getPath());
      } catch (err) {
        toast(err.message, 'error');
      }
    }

    async function deleteEntry(targetId, entry) {
      const kind = entry.is_dir ? 'den Ordner inkl. aller Inhalte' : 'die Datei';
      const ok = await showDialog({
        title: 'Löschen bestätigen',
        message: `Möchtest du ${kind} "${entry.name}" unwiderruflich löschen?`,
        confirmText: 'Endgültig löschen',
        danger: true,
      });
      if (!ok) return;
      try {
        await api(`/api/servers/${targetId}/files?path=${encodeURIComponent(entry.path)}`, {
          method: 'DELETE',
        });
        toast(`"${entry.name}" gelöscht.`, 'success');
        load(cfg.getPath());
      } catch (err) {
        toast(err.message, 'error');
      }
    }

    async function extractArchive(targetId, entry) {
      const ok = await showDialog({
        title: 'Archiv entpacken',
        message: `Möchtest du "${entry.name}" in den aktuellen Ordner entpacken? Bestehende Dateien mit gleichem Namen werden überschrieben.`,
        confirmText: 'Entpacken',
      });
      if (!ok) return;
      try {
        toast(`Entpacke "${entry.name}"…`, 'info');
        const res = await api(`/api/servers/${targetId}/files/extract`, {
          method: 'POST',
          body: JSON.stringify({ path: entry.path }),
        });
        toast(`Archiv entpackt (${res.extracted_entries} Einträge).`, 'success');
        load(cfg.getPath());
      } catch (err) {
        toast(err.message, 'error');
      }
    }

    let activeUploadXhr = null;
    let uploadCancelled = false;

    async function readAllDirEntries(dirReader) {
      const all = [];
      while (true) {
        const batch = await new Promise((resolve, reject) => {
          dirReader.readEntries(resolve, reject);
        });
        if (!batch || batch.length === 0) break;
        all.push(...batch);
      }
      return all;
    }

    async function collectEntryItems(entry, relDir, outFiles, outEmptyDirs) {
      if (entry.isFile) {
        const file = await new Promise((resolve, reject) => entry.file(resolve, reject));
        outFiles.push({ file, subpath: relDir });
      } else if (entry.isDirectory) {
        const nextDir = relDir ? `${relDir}/${entry.name}` : entry.name;
        const reader = entry.createReader();
        const children = await readAllDirEntries(reader);
        if (children.length === 0) {
          outEmptyDirs.push(nextDir);
        } else {
          for (const child of children) {
            await collectEntryItems(child, nextDir, outFiles, outEmptyDirs);
          }
        }
      }
    }

    async function extractDroppedItems(dataTransfer) {
      const outFiles = [];
      const outEmptyDirs = [];
      const items = dataTransfer.items ? Array.from(dataTransfer.items) : [];
      const entries = items
        .map((it) => (typeof it.webkitGetAsEntry === 'function' ? it.webkitGetAsEntry() : null))
        .filter(Boolean);

      if (entries.length > 0) {
        for (const entry of entries) {
          try {
            await collectEntryItems(entry, '', outFiles, outEmptyDirs);
          } catch (err) {
            toast(`Ordner/Datei konnte nicht gelesen werden (${entry.name}): ${err.message || err}`, 'error');
          }
        }
        return { files: outFiles, emptyDirs: outEmptyDirs };
      }

      // Fallback for browsers without webkitGetAsEntry
      for (const f of Array.from(dataTransfer.files || [])) {
        outFiles.push({ file: f, subpath: '' });
      }
      return { files: outFiles, emptyDirs: outEmptyDirs };
    }

    function extractPickerFiles(fileList) {
      return Array.from(fileList || []).map((file) => {
        let subpath = '';
        if (file.webkitRelativePath) {
          const parts = file.webkitRelativePath.replace(/\\/g, '/').split('/');
          if (parts.length > 1) {
            parts.pop();
            subpath = parts.join('/');
          }
        }
        return { file, subpath };
      });
    }

    async function uploadFileItems(items, emptyDirs = []) {
      const targetId = cfg.getTargetId();
      if (!targetId || (items.length === 0 && emptyDirs.length === 0)) return;

      uploadCancelled = false;
      queue.innerHTML = '';
      queue.classList.remove('hidden');

      const targetPath = cfg.getPath();

      // Create any dropped empty directories first
      for (const dirRel of emptyDirs) {
        const parts = dirRel.split('/').filter(Boolean);
        let acc = targetPath;
        for (const seg of parts) {
          try {
            await api(`/api/servers/${targetId}/files/mkdir`, {
              method: 'POST',
              body: JSON.stringify({ path: acc, name: seg }),
            });
          } catch {
            // Ignore if directory already exists
          }
          acc = acc ? `${acc}/${seg}` : seg;
        }
      }

      if (items.length === 0) {
        queue.classList.add('hidden');
        load(targetPath);
        toast('Leere Ordner wurden erstellt.', 'success');
        return;
      }

      const totalFiles = items.length;
      const totalBytes = items.reduce((sum, it) => sum + (it.file.size || 0), 0);
      let completedBytes = 0;
      let okCount = 0;
      let errCount = 0;

      // Compact summary + active file row (stays super fast even for 1000+ files!)
      const sumRow = document.createElement('div');
      sumRow.className = 'upload-row';
      const sumTop = document.createElement('div');
      sumTop.className = 'upload-row-top';
      const sumTitle = document.createElement('strong');
      sumTitle.textContent = `Gesamt: 0 / ${totalFiles} Dateien (0 B / ${formatBytes(totalBytes)})`;
      const cancelBtn = document.createElement('button');
      cancelBtn.type = 'button';
      cancelBtn.className = 'row-btn danger';
      cancelBtn.textContent = 'Abbrechen';
      cancelBtn.onclick = () => {
        uploadCancelled = true;
        if (activeUploadXhr) activeUploadXhr.abort();
      };
      sumTop.append(sumTitle, cancelBtn);
      const sumTrack = document.createElement('div');
      sumTrack.className = 'progress-track';
      const sumFill = document.createElement('div');
      sumFill.className = 'progress-fill cpu';
      sumFill.style.width = '0%';
      sumTrack.appendChild(sumFill);
      sumRow.append(sumTop, sumTrack);

      const curRow = document.createElement('div');
      curRow.className = 'upload-row';
      const curTop = document.createElement('div');
      curTop.className = 'upload-row-top';
      const curName = document.createElement('span');
      curName.className = 'upload-row-name mono';
      const curPct = document.createElement('span');
      curPct.className = 'muted';
      curTop.append(curName, curPct);
      const curTrack = document.createElement('div');
      curTrack.className = 'progress-track';
      const curFill = document.createElement('div');
      curFill.className = 'progress-fill ram';
      curFill.style.width = '0%';
      curTrack.appendChild(curFill);
      curRow.append(curTop, curTrack);

      queue.append(sumRow, curRow);

      for (let idx = 0; idx < items.length; idx++) {
        if (uploadCancelled) break;
        const { file, subpath } = items[idx];
        const displayName = subpath ? `${subpath}/${file.name}` : file.name;
        curName.textContent = displayName;
        curPct.textContent = `0% (${formatBytes(file.size)})`;
        curFill.style.width = '0%';
        curFill.style.background = '';

        try {
          await uploadSingleFileXhr(targetId, targetPath, subpath, file, (loaded, total) => {
            const pct = total > 0 ? Math.round((loaded / total) * 100) : 100;
            curFill.style.width = `${pct}%`;
            curPct.textContent = `${pct}% (${formatBytes(loaded)} / ${formatBytes(total)})`;

            const overallLoaded = completedBytes + Math.min(loaded, file.size || loaded);
            const overallPct = totalBytes > 0 ? Math.min(100, Math.round((overallLoaded / totalBytes) * 100)) : Math.round(((idx + 1) / totalFiles) * 100);
            sumFill.style.width = `${overallPct}%`;
            sumTitle.textContent = `Gesamt: ${idx + 1} / ${totalFiles} Dateien (${formatBytes(overallLoaded)} / ${formatBytes(totalBytes)} • ${overallPct}%)`;
          }, (xhr) => { activeUploadXhr = xhr; });

          okCount++;
          completedBytes += file.size || 0;
          const overallPct = totalBytes > 0 ? Math.min(100, Math.round((completedBytes / totalBytes) * 100)) : Math.round(((idx + 1) / totalFiles) * 100);
          sumFill.style.width = `${overallPct}%`;
          sumTitle.textContent = `Gesamt: ${okCount} / ${totalFiles} Dateien (${formatBytes(completedBytes)} / ${formatBytes(totalBytes)} • ${overallPct}%)`;
        } catch (err) {
          if (uploadCancelled) break;
          errCount++;
          completedBytes += file.size || 0;
          toast(`Upload fehlgeschlagen (${displayName}): ${err.message}`, 'error');
        } finally {
          activeUploadXhr = null;
        }
      }

      cancelBtn.remove();
      if (uploadCancelled) {
        sumFill.style.background = 'var(--warning)';
        sumTitle.textContent = `Abgebrochen nach ${okCount} / ${totalFiles} Dateien.`;
        curName.textContent = '';
        curPct.textContent = '';
      } else if (errCount === 0) {
        sumFill.style.width = '100%';
        sumFill.style.background = 'var(--success)';
        sumTitle.textContent = `Upload abgeschlossen: ${okCount} Datei(en) (${formatBytes(totalBytes)})`;
        curRow.remove();
        toast(`${okCount} Datei(en) erfolgreich hochgeladen.`, 'success');
      } else {
        sumFill.style.background = 'var(--warning)';
        sumTitle.textContent = `Abgeschlossen: ${okCount} OK, ${errCount} Fehler`;
        curRow.remove();
      }

      if (cfg.getTargetId() === targetId && cfg.getPath() === targetPath) {
        load(targetPath);
      }
      setTimeout(() => {
        if (!activeUploadXhr && queue.childElementCount > 0) {
          queue.innerHTML = '';
          queue.classList.add('hidden');
        }
      }, 5000);
    }

    // Bind toolbar buttons
    $(cfg.btnRefreshId).addEventListener('click', () => load(cfg.getPath()));

    if (cfg.btnBackupId) {
      $(cfg.btnBackupId).addEventListener('click', () => {
        const targetId = cfg.getTargetId();
        if (!targetId) return;
        const p = cfg.getPath();
        toast('Ordner-Backup (.zip) wird gestreamt…', 'info');
        window.location.href = `/api/servers/${targetId}/files/download-dir?path=${encodeURIComponent(p)}`;
      });
    }

    $(cfg.btnNewFolderId).addEventListener('click', async () => {
      const targetId = cfg.getTargetId();
      if (!targetId) return;
      const name = await showDialog({
        title: 'Neuer Ordner',
        message: 'Gib den Namen für den neuen Ordner ein:',
        inputDefault: '',
        confirmText: 'Erstellen',
      });
      if (!name) return;
      try {
        await api(`/api/servers/${targetId}/files/mkdir`, {
          method: 'POST',
          body: JSON.stringify({ path: cfg.getPath(), name }),
        });
        toast(`Ordner "${name}" erstellt.`, 'success');
        load(cfg.getPath());
      } catch (err) {
        toast(err.message, 'error');
      }
    });

    $(cfg.btnNewFileId).addEventListener('click', async () => {
      const targetId = cfg.getTargetId();
      if (!targetId) return;
      const name = await showDialog({
        title: 'Neue Datei',
        message: 'Gib den Dateinamen ein (z. B. server.properties):',
        inputDefault: '',
        confirmText: 'Erstellen',
      });
      if (!name) return;
      try {
        const res = await api(`/api/servers/${targetId}/files/touch`, {
          method: 'POST',
          body: JSON.stringify({ path: cfg.getPath(), name }),
        });
        toast(`Datei "${name}" erstellt.`, 'success');
        await load(cfg.getPath());
        if (res.path) openEditor(targetId, res.path);
      } catch (err) {
        toast(err.message, 'error');
      }
    });

    $(cfg.btnUploadId).addEventListener('click', () => $(cfg.uploadInputId).click());
    $(cfg.uploadInputId).addEventListener('change', (e) => {
      if (e.target.files && e.target.files.length > 0) {
        uploadFileItems(extractPickerFiles(e.target.files));
        e.target.value = '';
      }
    });

    if (cfg.btnUploadFolderId && cfg.folderInputId) {
      $(cfg.btnUploadFolderId).addEventListener('click', () => $(cfg.folderInputId).click());
      $(cfg.folderInputId).addEventListener('change', (e) => {
        if (e.target.files && e.target.files.length > 0) {
          uploadFileItems(extractPickerFiles(e.target.files));
          e.target.value = '';
        }
      });
    }

    dropzone.addEventListener('dragenter', (e) => {
      e.preventDefault();
      dragDepth++;
      dropzone.classList.add('drag-over');
      overlay.classList.remove('hidden');
    });
    dropzone.addEventListener('dragover', (e) => e.preventDefault());
    dropzone.addEventListener('dragleave', (e) => {
      e.preventDefault();
      dragDepth = Math.max(0, dragDepth - 1);
      if (dragDepth === 0) {
        dropzone.classList.remove('drag-over');
        overlay.classList.add('hidden');
      }
    });
    dropzone.addEventListener('drop', async (e) => {
      e.preventDefault();
      dragDepth = 0;
      dropzone.classList.remove('drag-over');
      overlay.classList.add('hidden');
      if (e.dataTransfer) {
        const { files, emptyDirs } = await extractDroppedItems(e.dataTransfer);
        if (files.length > 0 || emptyDirs.length > 0) {
          uploadFileItems(files, emptyDirs);
        }
      }
    });

    return { load };
  }

  function uploadSingleFileXhr(serverId, path, subpath, file, onProgress, onXhr) {
    return new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      if (onXhr) onXhr(xhr);
      let url = `/api/servers/${serverId}/files/upload?path=${encodeURIComponent(path)}`;
      if (subpath) url += `&subpath=${encodeURIComponent(subpath)}`;
      xhr.open('POST', url, true);
      xhr.withCredentials = true;

      xhr.upload.onprogress = (ev) => {
        if (ev.lengthComputable) onProgress(ev.loaded, ev.total);
      };

      xhr.onload = () => {
        if (xhr.status >= 200 && xhr.status < 300) {
          resolve();
        } else {
          let msg = `HTTP ${xhr.status}`;
          try {
            const parsed = JSON.parse(xhr.responseText);
            if (parsed.error) msg = parsed.error;
          } catch {}
          reject(new Error(msg));
        }
      };
      xhr.onabort = () => reject(new Error('Abgebrochen.'));
      xhr.onerror = () => reject(new Error('Netzwerkfehler beim Upload.'));

      const form = new FormData();
      form.append('file', file, file.name);
      xhr.send(form);
    });
  }

  const homeExplorer = createFileExplorer({
    getTargetId: () => EXPLORER_ROOT_ID,
    getPath: () => state.homePath,
    setPath: (p) => { state.homePath = p; },
    onRootDir: (dir) => {
      state.homeRootDir = dir;
      $('home-root-dir').textContent = dir;
    },
    rootLabel: 'servers',
    allowCreateServerFromDir: true,
    breadcrumbsId: 'home-breadcrumbs',
    tbodyId: 'home-file-tbody',
    dropzoneId: 'home-dropzone',
    overlayId: 'home-drop-overlay',
    queueId: 'home-upload-queue',
    uploadInputId: 'home-upload-input',
    folderInputId: 'home-folder-input',
    btnUploadId: 'home-btn-upload',
    btnUploadFolderId: 'home-btn-upload-folder',
    btnBackupId: 'home-btn-backup',
    btnNewFolderId: 'home-btn-new-folder',
    btnNewFileId: 'home-btn-new-file',
    btnRefreshId: 'home-btn-refresh',
  });

  const serverExplorer = createFileExplorer({
    getTargetId: () => state.selectedId,
    getPath: () => state.currentPath,
    setPath: (p) => { state.currentPath = p; },
    rootLabel: 'root',
    allowCreateServerFromDir: false,
    breadcrumbsId: 'breadcrumbs',
    tbodyId: 'file-tbody',
    dropzoneId: 'file-dropzone',
    overlayId: 'drop-overlay',
    queueId: 'upload-queue',
    uploadInputId: 'file-upload-input',
    folderInputId: 'file-folder-input',
    btnUploadId: 'btn-upload-trigger',
    btnUploadFolderId: 'btn-upload-folder-trigger',
    btnBackupId: 'btn-backup-dir',
    btnNewFolderId: 'btn-new-folder',
    btnNewFileId: 'btn-new-file',
    btnRefreshId: 'btn-refresh-files',
  });

  // ---------- Integrated Text Editor ----------
  async function openEditor(targetId, path) {
    try {
      const data = await api(`/api/servers/${targetId}/files/content?path=${encodeURIComponent(path)}`);
      state.editor = {
        open: true,
        targetId,
        path: data.path,
        original: data.content,
        dirty: false,
      };
      const filename = data.path.split('/').pop();
      $('editor-filename').textContent = filename;
      $('editor-path').textContent = data.path;
      $('editor-meta').textContent = `${formatBytes(data.size)} • UTF-8`;
      $('editor-textarea').value = data.content;
      $('editor-dirty').classList.add('hidden');
      updateEditorGutter();
      $('editor-modal').classList.remove('hidden');
      setTimeout(() => $('editor-textarea').focus(), 20);
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  function updateEditorGutter() {
    const ta = $('editor-textarea');
    const lines = ta.value.split('\n').length;
    let out = '';
    for (let i = 1; i <= lines; i++) out += i + '\n';
    $('editor-lines').textContent = out;
  }

  $('editor-textarea').addEventListener('input', () => {
    updateEditorGutter();
    const dirty = $('editor-textarea').value !== state.editor.original;
    state.editor.dirty = dirty;
    $('editor-dirty').classList.toggle('hidden', !dirty);
  });

  $('editor-textarea').addEventListener('scroll', () => {
    $('editor-lines').scrollTop = $('editor-textarea').scrollTop;
  });

  $('editor-textarea').addEventListener('keydown', (e) => {
    if (e.key === 'Tab') {
      e.preventDefault();
      const ta = $('editor-textarea');
      const start = ta.selectionStart;
      const end = ta.selectionEnd;
      ta.value = ta.value.substring(0, start) + '  ' + ta.value.substring(end);
      ta.selectionStart = ta.selectionEnd = start + 2;
      ta.dispatchEvent(new Event('input'));
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
      e.preventDefault();
      saveEditor();
    }
  });

  async function saveEditor() {
    if (!state.editor.open || !state.editor.targetId) return;
    const content = $('editor-textarea').value;
    try {
      await api(`/api/servers/${state.editor.targetId}/files/content`, {
        method: 'PUT',
        body: JSON.stringify({ path: state.editor.path, content }),
      });
      state.editor.original = content;
      state.editor.dirty = false;
      $('editor-dirty').classList.add('hidden');
      toast('Datei gespeichert.', 'success');
      if (state.editor.targetId === EXPLORER_ROOT_ID) {
        homeExplorer.load(state.homePath);
      } else {
        serverExplorer.load(state.currentPath);
      }
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  async function closeEditor() {
    if (state.editor.dirty) {
      const ok = await showDialog({
        title: 'Ungespeicherte Änderungen',
        message: 'Änderungen verwerfen und Editor schließen?',
        confirmText: 'Verwerfen',
        danger: true,
      });
      if (!ok) return;
    }
    state.editor.open = false;
    $('editor-modal').classList.add('hidden');
  }

  $('btn-editor-save').addEventListener('click', saveEditor);
  $('btn-editor-close').addEventListener('click', closeEditor);

  // Generic modal close buttons
  document.querySelectorAll('[data-close]').forEach((btn) => {
    btn.addEventListener('click', () => {
      $(btn.dataset.close).classList.add('hidden');
    });
  });

  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      if (!$('dialog-modal').classList.contains('hidden')) {
        $('dialog-cancel').click();
      } else if (state.editor.open) {
        closeEditor();
      } else {
        ['server-modal', 'password-modal', 'restart-modal', 'delete-server-modal'].forEach((id) => $(id).classList.add('hidden'));
      }
    }
  });

  // ---------- Interactive Linux PTY Web-Terminal ----------
  const termState = {
    lines: [''],
    cursorCol: 0,
    escBuf: '',
    curClasses: '',
  };

  function termResetScreen() {
    termState.lines = [''];
    termState.cursorCol = 0;
    termState.escBuf = '';
    termState.curClasses = '';
    renderTermScreen();
  }

  function escapeHtml(s) {
    return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  }

  // Lightweight ANSI/VT100 chunk processor supporting colors, \r overwrites (apt/neoforge progress bars), \b, clear
  function termAppendChunk(raw) {
    const data = termState.escBuf + raw;
    termState.escBuf = '';
    let i = 0;

    // Store lines as arrays of { ch, cls }? For maximum speed & low RAM, keep plain/styled segments per line:
    // Use array of { ch, cls } for ONLY the active last line, and finalized HTML strings for completed lines!
    if (!termState.activeChars) termState.activeChars = [];

    const flushLine = () => {
      termState.lines[termState.lines.length - 1] = renderStyledChars(termState.activeChars);
      termState.lines.push('');
      termState.activeChars = [];
      termState.cursorCol = 0;
      if (termState.lines.length > 900) {
        termState.lines.splice(0, termState.lines.length - 900);
      }
    };

    while (i < data.length) {
      const ch = data[i];

      if (ch === '\x1b') {
        if (i + 1 >= data.length) {
          termState.escBuf = data.slice(i);
          break;
        }
        const next = data[i + 1];
        if (next === '[') {
          // CSI sequence: \x1b[ ... final byte in 0x40..0x7E
          let j = i + 2;
          while (j < data.length && (data.charCodeAt(j) < 0x40 || data.charCodeAt(j) > 0x7e)) j++;
          if (j >= data.length) {
            termState.escBuf = data.slice(i);
            break;
          }
          const params = data.slice(i + 2, j);
          const cmd = data[j];
          handleCsi(params, cmd);
          i = j + 1;
          continue;
        } else if (next === ']') {
          // OSC sequence: ends with \x07 or \x1b\\
          let j = i + 2;
          let found = -1;
          while (j < data.length) {
            if (data[j] === '\x07') { found = j + 1; break; }
            if (data[j] === '\x1b' && j + 1 < data.length && data[j + 1] === '\\') { found = j + 2; break; }
            j++;
          }
          if (found === -1) {
            termState.escBuf = data.slice(i);
            break;
          }
          i = found;
          continue;
        } else {
          // Other 2-byte ESC sequence (e.g. \x1b(B)
          i += (next === '(' || next === ')') ? 3 : 2;
          continue;
        }
      } else if (ch === '\r') {
        termState.cursorCol = 0;
      } else if (ch === '\n') {
        flushLine();
      } else if (ch === '\b') {
        if (termState.cursorCol > 0) termState.cursorCol--;
      } else if (ch === '\x07') {
        // Bell: ignore
      } else if (ch === '\t') {
        const spaces = 4 - (termState.cursorCol % 4);
        for (let s = 0; s < spaces; s++) putTermChar(' ');
      } else if (ch >= ' ' || ch.charCodeAt(0) >= 128) {
        putTermChar(ch);
      }
      i++;
    }

    termState.lines[termState.lines.length - 1] = renderStyledChars(termState.activeChars);
    renderTermScreen();
  }

  function putTermChar(ch) {
    while (termState.activeChars.length < termState.cursorCol) {
      termState.activeChars.push({ ch: ' ', cls: '' });
    }
    termState.activeChars[termState.cursorCol] = { ch, cls: termState.curClasses };
    termState.cursorCol++;
  }

  function handleCsi(params, cmd) {
    if (cmd === 'm') {
      const codes = params === '' ? [0] : params.split(';').map((n) => parseInt(n, 10) || 0);
      let bold = termState.curClasses.includes('ansi-bold');
      let fg = (termState.curClasses.match(/ansi-\d+/) || [''])[0];
      for (const c of codes) {
        if (c === 0) { bold = false; fg = ''; }
        else if (c === 1) { bold = true; }
        else if (c === 22) { bold = false; }
        else if (c === 39) { fg = ''; }
        else if ((c >= 30 && c <= 37) || (c >= 90 && c <= 97)) { fg = `ansi-${c}`; }
      }
      termState.curClasses = [bold ? 'ansi-bold' : '', fg].filter(Boolean).join(' ');
    } else if (cmd === 'K') {
      const mode = parseInt(params || '0', 10);
      if (mode === 0) {
        termState.activeChars.length = Math.min(termState.activeChars.length, termState.cursorCol);
      } else if (mode === 2) {
        termState.activeChars = [];
        termState.cursorCol = 0;
      }
    } else if (cmd === 'J') {
      const mode = parseInt(params || '0', 10);
      if (mode === 2 || mode === 3) {
        termState.lines = [''];
        termState.activeChars = [];
        termState.cursorCol = 0;
      }
    } else if (cmd === 'G') {
      const col = Math.max(1, parseInt(params || '1', 10));
      termState.cursorCol = col - 1;
    } else if (cmd === 'D') {
      const n = Math.max(1, parseInt(params || '1', 10));
      termState.cursorCol = Math.max(0, termState.cursorCol - n);
    } else if (cmd === 'C') {
      const n = Math.max(1, parseInt(params || '1', 10));
      termState.cursorCol += n;
    }
  }

  function renderStyledChars(chars) {
    if (!chars || chars.length === 0) return '';
    let html = '';
    let openCls = '';
    for (const cell of chars) {
      if (cell.cls !== openCls) {
        if (openCls) html += '</span>';
        if (cell.cls) html += `<span class="${cell.cls}">`;
        openCls = cell.cls;
      }
      html += escapeHtml(cell.ch);
    }
    if (openCls) html += '</span>';
    return html;
  }

  function renderTermScreen() {
    const el = $('term-screen');
    const lastIdx = termState.lines.length - 1;
    const html = termState.lines
      .map((line, idx) => {
        const cursor = idx === lastIdx ? '<span class="term-cursor"></span>' : '';
        return `<div class="term-line">${line}${cursor}</div>`;
      })
      .join('');
    el.innerHTML = html;
    el.scrollTop = el.scrollHeight;
  }

  function closeTermWs() {
    if (state.termWs) {
      state.termWs.onclose = null;
      state.termWs.close();
      state.termWs = null;
    }
    $('term-ws-dot').classList.remove('open');
    $('term-ws-label').textContent = 'Getrennt';
  }

  function sendTermInput(data) {
    if (state.termWs && state.termWs.readyState === WebSocket.OPEN) {
      state.termWs.send(JSON.stringify({ type: 'input', data }));
    }
  }

  function connectTermWs(target = EXPLORER_ROOT_ID, path = '') {
    closeTermWs();
    if (!state.authenticated) return;
    termResetScreen();

    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const qs = `target=${encodeURIComponent(target)}&path=${encodeURIComponent(path)}`;
    const ws = new WebSocket(`${proto}//${location.host}/api/terminal/ws?${qs}`);
    state.termWs = ws;

    ws.onopen = () => {
      $('term-ws-dot').classList.add('open');
      $('term-ws-label').textContent = 'Verbunden (PTY)';
      const screen = $('term-screen');
      const cols = Math.max(60, Math.floor((screen.clientWidth - 28) / 8) || 100);
      const rows = Math.max(16, Math.floor((screen.clientHeight - 24) / 20) || 28);
      ws.send(JSON.stringify({ type: 'resize', cols, rows }));
    };

    ws.onmessage = (ev) => {
      let msg;
      try { msg = JSON.parse(ev.data); } catch { return; }
      if (msg.type === 'ready') {
        $('term-cwd').textContent = msg.cwd || '–';
        if (state.termPendingCmd) {
          const cmd = state.termPendingCmd;
          state.termPendingCmd = null;
          setTimeout(() => sendTermInput(cmd + '\r'), 250);
        }
      } else if (msg.type === 'output') {
        termAppendChunk(msg.data || '');
      } else if (msg.type === 'error') {
        termAppendChunk(`\r\n\x1b[31m[Fehler] ${msg.message}\x1b[0m\r\n`);
      } else if (msg.type === 'exit') {
        termAppendChunk('\r\n\x1b[33m[Shell beendet – klicke auf „Neu verbinden“ für eine neue Sitzung]\x1b[0m\r\n');
      }
    };

    ws.onclose = () => {
      $('term-ws-dot').classList.remove('open');
      $('term-ws-label').textContent = 'Getrennt';
    };
  }

  $('term-screen').addEventListener('keydown', (e) => {
    if (!state.termWs || state.termWs.readyState !== WebSocket.OPEN) return;
    // Allow copying selected text with Ctrl+C
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'c') {
      const sel = window.getSelection();
      if (sel && sel.toString().length > 0) return;
      e.preventDefault();
      sendTermInput('\x03');
      return;
    }
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'v') {
      return; // handled by paste event
    }
    if (e.ctrlKey && e.key.length === 1) {
      const code = e.key.toLowerCase().charCodeAt(0) - 96;
      if (code >= 1 && code <= 26) {
        e.preventDefault();
        sendTermInput(String.fromCharCode(code));
        return;
      }
    }

    const special = {
      Enter: '\r',
      Backspace: '\x7f',
      Tab: '\t',
      Escape: '\x1b',
      ArrowUp: '\x1b[A',
      ArrowDown: '\x1b[B',
      ArrowRight: '\x1b[C',
      ArrowLeft: '\x1b[D',
      Home: '\x1b[H',
      End: '\x1b[F',
      Delete: '\x1b[3~',
    };
    if (special[e.key]) {
      e.preventDefault();
      sendTermInput(special[e.key]);
      return;
    }
    if (!e.ctrlKey && !e.metaKey && !e.altKey && e.key.length === 1) {
      e.preventDefault();
      sendTermInput(e.key);
    }
  });

  $('term-screen').addEventListener('paste', (e) => {
    const text = e.clipboardData?.getData('text');
    if (text) {
      e.preventDefault();
      sendTermInput(text.replace(/\r?\n/g, '\r'));
    }
  });

  $('term-input-form').addEventListener('submit', (e) => {
    e.preventDefault();
    const input = $('term-input');
    const val = input.value;
    if (val) {
      state.termHistory.push(val);
      if (state.termHistory.length > 50) state.termHistory.shift();
      state.termHistoryIdx = state.termHistory.length;
    }
    input.value = '';
    sendTermInput(val + '\r');
    $('term-screen').focus();
  });

  $('term-input').addEventListener('keydown', (e) => {
    if (e.key === 'ArrowUp') {
      if (state.termHistory.length === 0) return;
      e.preventDefault();
      state.termHistoryIdx = Math.max(0, state.termHistoryIdx - 1);
      $('term-input').value = state.termHistory[state.termHistoryIdx] || '';
    } else if (e.key === 'ArrowDown') {
      if (state.termHistory.length === 0) return;
      e.preventDefault();
      state.termHistoryIdx = Math.min(state.termHistory.length, state.termHistoryIdx + 1);
      $('term-input').value = state.termHistory[state.termHistoryIdx] || '';
    }
  });

  $('btn-term-ctrlc').addEventListener('click', () => {
    sendTermInput('\x03');
    $('term-screen').focus();
  });
  $('btn-term-clear').addEventListener('click', () => {
    termResetScreen();
    sendTermInput('\x0c');
    $('term-screen').focus();
  });
  $('btn-term-reconnect').addEventListener('click', () => {
    connectTermWs(state.termTarget || EXPLORER_ROOT_ID, state.termPath || '');
    $('term-screen').focus();
  });

  // Boot
  checkAuth();
})();
