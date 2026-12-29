(() => {
  const tauri = window.__TAURI__ || {};
  const core = tauri.core || tauri;
  const events = tauri.event || {};
  const command = (type) => String(type)
    .replace(/\./g, '_')
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .toLowerCase();
  const invoke = (type, payload = {}, timeoutMs = 30000) => {
    if (!core.invoke) return Promise.reject(new Error('Tauri host not available'));
    // Tauri rejects with the raw value the Rust command returned (a plain string), not an Error,
    // so `e.message` was undefined and every error toast rendered blank. Normalize it here.
    const toError = (e) => {
      if (e instanceof Error) return e;
      let msg = '';
      if (typeof e === 'string') msg = e;
      else if (e && typeof e.message === 'string') msg = e.message;
      else if (e && typeof e.error === 'string') msg = e.error;
      else if (e != null) { try { msg = JSON.stringify(e); } catch { msg = String(e); } }
      return new Error(msg || 'Something went wrong. Check the log for details.');
    };
    const call = Promise.resolve(core.invoke(command(type), { value: { payload } })).catch((e) => { throw toError(e); });
    if (!timeoutMs || timeoutMs <= 0) return call;
    return Promise.race([
      call,
      new Promise((_, reject) => setTimeout(() => reject(new Error('Request timed out')), timeoutMs))
    ]);
  };
  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => Array.from(r.querySelectorAll(s));
  const on = (s, ev, fn) => { const el = $(s); if (el) el.addEventListener(ev, fn); };

  const PAGES = ['dashboard', 'transfers', 'files', 'bin', 'settings', 'account'];
  const ACCOUNT_DATA_PAGES = ['dashboard', 'transfers', 'files', 'bin'];
  // Everything in this set touches the signed-in account. The Rust host enforces the same rule;
  // keeping it here too means the UI never even asks while signed out.
  const AUTH_COMMANDS = new Set([
    'app_pick_folder', 'app_add_folder', 'app_remove_folder', 'app_set_folder_remote',
    'app_set_folder_enabled', 'app_delete_entry', 'app_pause', 'app_resume',
    'app_scan_now', 'app_scan_folder', 'app_list_entries', 'app_list_files',
    'app_folder_details', 'app_search_entries', 'app_export_db',
    'app_import_notice', 'app_relocate_folder', 'app_list_versions', 'app_folder_versions',
    'app_restore_version', 'app_restore_file_at', 'app_rewind_to_date', 'app_snapshot_now',
    'app_cancel_transfer', 'app_retry_transfer',
    'app_bin', 'app_bin_restore', 'app_bin_purge'
  ]);

  const state = {
    status: null,
    page: 'dashboard',
    maximized: false,
    logPath: null,
    update: null,
    paused: null,
    bannerHidden: false,
    dashView: 'activity',
    txView: 'all',
    settingsLoaded: false,
    settingsBaseline: null,
    dirty: false,
    unsavedOpen: false,
    files: { folderId: null, folder: null, prefix: '', crumbs: [], token: 0, sig: '', back: [], fwd: [], sort: { key: 'name', dir: 1 }, xitems: [], xfoot: null, view: (() => { try { return localStorage.getItem('filesView') === 'grid' ? 'grid' : 'list'; } catch { return 'list'; } })() },
    search: { query: '', active: false, token: 0, timer: 0 },
    activitySig: '',
    activityView: '',
    activityKeys: [],
    rowMenu: null,
    verFolder: null,
    verFileId: null,
    verPrefix: '',
    verPath: null,
    verPick: null,
    verPicker: null,
    verToken: 0,
    bin: { days: 7, files: [], sort: { key: 'del', dir: -1 } },
    binArmed: false,
    binTimer: 0
  };

  function resetFilesState() {
    const view = state.files && state.files.view === 'grid' ? 'grid' : 'list';
    state.files = {
      folderId: null, folder: null, prefix: '', crumbs: [], token: 0, sig: '',
      back: [], fwd: [], sort: { key: 'name', dir: 1 }, xitems: [], xfoot: null, view
    };
    state.verFolder = null;
    state.verFileId = null;
    state.verPrefix = '';
    state.verPath = null;
    state.verPick = null;
    state.verPicker = null;
    closeFolderMenu();
    clearSearch({ rerender: false });
  }


  function diag(message) {
    try { invoke('app.log', { message: String(message).slice(0, 600) }, 0).catch(() => { }); } catch { }
  }
  window.addEventListener('error', (e) => diag(`UI error: ${e.message} (${e.filename}:${e.lineno}:${e.colno})`));
  window.addEventListener('unhandledrejection', (e) => diag(`UI unhandled: ${(e.reason && e.reason.message) || e.reason}`));


  const post = (type, payload = {}, timeoutMs = 30000) => {
    const cmd = command(type);
    if (AUTH_COMMANDS.has(cmd) && !(state.status && state.status.signedIn)) {
      requestPage('account');
      return Promise.reject(new Error('Sign in to MEGA first.'));
    }
    return invoke(cmd, payload, timeoutMs);
  };

  function onEvent(type, fn) {
    if (!events.listen) return;
    events.listen(type, (event) => fn(event.payload)).catch(() => { });
  }


  const clamp = (n, a, b) => Math.max(a, Math.min(b, n));

  function fmtBytes(n) {
    n = Number(n || 0);
    if (!isFinite(n) || n <= 0) return '0 B';
    if (n < 1024) return n + ' B';
    const units = ['KB', 'MB', 'GB', 'TB', 'PB'];
    let u = -1, v = n;
    do { v /= 1024; u++; } while (v >= 1024 && u < units.length - 1);
    return v.toFixed(v >= 10 ? 1 : 2) + ' ' + units[u];
  }

  function fmtDate(iso) {
    if (!iso) return 'never';
    const d = new Date(iso);
    return isNaN(d.getTime()) ? iso : d.toLocaleString();
  }

  function fmtDateTime(d) {
    return d.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
  }

  function relTime(iso) {
    if (!iso) return 'never';
    const d = new Date(iso);
    if (isNaN(d.getTime())) return iso;
    const s = Math.floor((Date.now() - d.getTime()) / 1000);
    if (s < 60) return 'just now';
    if (s < 3600) return Math.floor(s / 60) + 'm ago';
    if (s < 86400) return Math.floor(s / 3600) + 'h ago';
    return Math.floor(s / 86400) + 'd ago';
  }

  function esc(s) {
    return String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  }

  function emailLike(s) {
    return /^[^\s@\\/]+@[^\s@\\/]+\.[^\s@\\/]+$/.test(String(s || '').trim());
  }

  function maskEmail(value) {
    const raw = String(value || '').trim();
    if (!raw) return '';
    if (!emailLike(raw)) return raw;
    const at = raw.indexOf('@');
    const local = raw.slice(0, at);
    const domain = raw.slice(at);
    const keep = local.slice(0, Math.min(2, Math.max(1, local.length - 1)));
    return keep + '•'.repeat(Math.max(3, local.length - keep.length)) + domain;
  }

  function sanitize(value) {
    return String(value ?? '').replace(/[^\s@\\/]+@[^\s@\\/]+\.[^\s@\\/]+/g, (m) => maskEmail(m));
  }

  function setText(el, text) {
    if (el && el.textContent !== text) el.textContent = text;
  }

  function emptyState(glyph, title, text) {
    const el = document.createElement('div');
    el.className = 'empty-state small';
    const icon = glyph && window.ic ? window.ic(glyph) : '';
    el.innerHTML = (icon ? `<span class="empty-glyph">${icon}</span>` : '')
      + '<div class="empty-title"></div><div class="empty-text"></div>';
    el.querySelector('.empty-title').textContent = title;
    el.querySelector('.empty-text').textContent = text;
    return el;
  }

  function setCount(el, value) {
    if (!el) return;
    const to = Number(value) || 0;
    if (el.dataset.value === String(to)) return;
    const from = Number(el.textContent) || 0;
    el.dataset.value = String(to);
    if (from === to) { el.textContent = String(to); return; }
    const t0 = performance.now();
    const step = (t) => {
      const k = Math.min(1, (t - t0) / 420);
      el.textContent = String(Math.round(from + (to - from) * (1 - Math.pow(1 - k, 3))));
      if (k < 1) requestAnimationFrame(step);
    };
    requestAnimationFrame(step);
  }

  function storage(c) {
    const total = Number(c && c.storageTotal) || 0;
    const used = Number(c && c.storageUsed) || 0;
    const pct = total > 0 ? clamp(Math.round(used * 100 / total), 0, 100) : 0;
    return { total, used, pct };
  }

  function pairBytes(used, total) {
    const units = ['B', 'KB', 'MB', 'GB', 'TB'];
    let u = 0, s = Number(used || 0), t = Number(total || 0);
    while (t >= 1024 && u < units.length - 1) { t /= 1024; s /= 1024; u++; }
    const fmt = n => n >= 10 ? n.toFixed(0) : n.toFixed(1);
    return `${fmt(s)}/${fmt(t)} ${units[u]}`;
  }

  function paintRing(ring, pctEl, sizeEl, c, signed) {
    const st = storage(c);
    if (ring) ring.style.setProperty('--p', st.pct + '%');
    setText(pctEl, st.total ? st.pct + '%' : '—');
    setText(sizeEl, st.total ? pairBytes(st.used, st.total) : (signed ? 'Checking…' : 'Sign in'));
    return st;
  }

  function toast(message, kind = 'info', ms = 3200) {
    const wrap = $('#toastWrap') || document.body;
    const el = document.createElement('div');
    el.className = 'toast ' + kind;
    el.textContent = message;
    wrap.appendChild(el);
    setTimeout(() => {
      el.classList.add('out');
      setTimeout(() => el.remove(), 220);
    }, ms);
  }


  function setupSidebarToggle() {
    const shell = $('.shell');
    const btn = $('#sideToggle');
    if (!shell || !btn) return;
    const apply = (collapsed, persist) => {
      shell.classList.toggle('side-collapsed', collapsed);
      const label = collapsed ? 'Expand sidebar' : 'Collapse sidebar';
      btn.title = label;
      btn.setAttribute('aria-label', label);
      btn.setAttribute('aria-expanded', String(!collapsed));
      // Labels are hidden in the icon rail, so show them as tooltips.
      $$('#mainNav .nav-item').forEach((item) => {
        const text = item.querySelector('span:not(.glyph)');
        item.title = collapsed && text ? text.textContent.trim() : '';
      });
      if (persist) { try { localStorage.setItem('sidebarCollapsed', collapsed ? '1' : '0'); } catch { /* storage unavailable */ } }
      requestAnimationFrame(moveNavGlider);
    };
    let saved = false;
    try { saved = localStorage.getItem('sidebarCollapsed') === '1'; } catch { /* storage unavailable */ }
    apply(saved, false);
    btn.addEventListener('click', () => apply(!shell.classList.contains('side-collapsed'), true));
    shell.addEventListener('transitionend', (e) => { if (e.target === shell) moveNavGlider(); });
  }

  function setupNavGlider() {
    const nav = $('#mainNav');
    if (!nav) return;
    const glider = document.createElement('span');
    glider.className = 'slide-glider nav-glider';
    glider.id = 'navGlider';
    nav.prepend(glider);
    requestAnimationFrame(moveNavGlider);
    window.addEventListener('resize', moveNavGlider);
  }

  function moveNavGlider() {
    const glider = $('#navGlider');
    const active = $('.nav-item.active');
    if (!glider || !active) return;
    glider.style.width = active.offsetWidth + 'px';
    glider.style.height = active.offsetHeight + 'px';
    glider.style.transform = `translate(${active.offsetLeft}px, ${active.offsetTop}px)`;
    glider.classList.add('ready');
  }

  function setPage(name) {
    if (!PAGES.includes(name)) return;
    state.page = name;
    $$('.nav-item').forEach(b => b.classList.toggle('active', b.dataset.page === name));
    $$('.page').forEach(p => {
      const active = p.id === 'page-' + name;
      p.classList.toggle('active', active);
      p.classList.remove('anim-fwd', 'anim-back');
      if (active) { void p.offsetWidth; p.classList.add('anim-fwd'); }
    });
    moveNavGlider();
    requestAnimationFrame(placeVisibleGliders);
    if (name === 'files') { clearSearch({ rerender: false }); resetFilesRoot('clear'); }
    else clearSearch();
    if (name === 'bin') loadBin();
  }

  async function requestPage(name) {
    if (!PAGES.includes(name)) return;
    if (ACCOUNT_DATA_PAGES.includes(name) && !(state.status && state.status.signedIn)) {
      toast('Sign in to MEGA first.', 'error');
      name = 'account';
    }
    if (state.page === name) return;
    if (state.page === 'settings' && state.dirty) {
      const choice = await askUnsaved('Leave settings?', 'You have settings changes that are not saved yet.');
      if (choice === 'cancel') return;
      if (choice === 'save' && !(await saveSettings())) return;
      if (choice === 'discard') discardSettings();
    }
    setPage(name);
  }


  function applyStatus(s) {
    if (!s) return;
    state.status = s;
    const c = s.settings || {};
    const signed = !!s.signedIn;
    const paused = !!c.paused;
    const st = paintRing($('#acctRing'), $('#acctPct'), $('#acctSize'), c, signed);
    const masked = maskEmail(s.accountEmail);
    const account = signed ? (masked || 'Signed in') : 'Not signed in';

    setText($('#titleStatus'), s.statusText || 'Idle');
    setText($('#statStatus'), s.statusText || 'Idle');
    setText($('#statLastSync'), 'Last sync: ' + (s.lastSyncUtc ? relTime(s.lastSyncUtc) : 'never'));
    setCount($('#statPending'), s.pendingCount || 0);

    if (state.paused !== paused) {
      state.paused = paused;
      if ($('#pauseLabel')) $('#pauseLabel').textContent = paused ? 'Resume' : 'Pause';
      if ($('#pauseGlyph')) $('#pauseGlyph').textContent = paused ? '\uE768' : '\uE769';
    }

    setText($('#accountLabel'), account);
    setText($('#accountSub'), signed
      ? (st.total ? `${fmtBytes(st.used)} of ${fmtBytes(st.total)}` : 'MEGA account')
      : 'MEGA account');
    if ($('#accountDot')) {
      $('#accountDot').className = 'dot ' + (signed
        ? (s.status === 3 ? 'dot-err' : s.status === 1 ? 'dot-sync' : 'dot-on')
        : 'dot-off');
    }

    if ($('#accountSignedOut')) $('#accountSignedOut').hidden = signed;
    if ($('#accountSignedIn')) $('#accountSignedIn').hidden = !signed;
    setText($('#acctWho'), account);
    setText($('#acctSignedIn'), signed ? 'Yes' : 'No');
    setText($('#acctEmail'), signed ? (masked || '-') : '-');
    setText($('#acctRemote'), c.remoteRoot || '/Apps/MegaSyncUnlocked');

    const ratio = st.total > 0 ? st.used / st.total : 0;
    if (ratio < 0.9) state.bannerHidden = false;
    const banner = $('#storageBanner');
    if (banner) {
      if (signed && ratio >= 0.9 && !state.bannerHidden) {
        banner.hidden = false;
        setText($('#storageBannerText'), `MEGA storage is ${Math.round(ratio * 100)}% full. New versions may fail to upload.`);
      } else {
        banner.hidden = true;
      }
    }

    const expired = !!s.sessionExpired && !signed;
    if ($('#sessionBanner')) $('#sessionBanner').hidden = !expired;
    if ($('#acctExpiredNote')) $('#acctExpiredNote').hidden = !expired;
    if (expired && !state.sessionNoticed) {
      state.sessionNoticed = true;
      showSessionExpired(s);
    }
    if (!expired) state.sessionNoticed = false;

    // Account data must never be visible while signed out, even if the UI was already open.
    const visible = signed && !expired;
    renderBackupFolders(visible ? (s.folders || []) : []);
    renderActivity(visible ? (s.recent || []) : []);
    renderTransfers(visible ? s : { transfers: [], activeTransfers: 0, settings: c });
    if (!visible) {
      state.bin.files = [];
      resetFilesState();
      renderBin();
      if (ACCOUNT_DATA_PAGES.includes(state.page)) setPage('account');
    }
    $$('.nav-item').forEach((b) => {
      const locked = !visible && ACCOUNT_DATA_PAGES.includes(b.dataset.page);
      b.classList.toggle('locked', locked);
      if (locked) b.setAttribute('aria-disabled', 'true');
      else b.removeAttribute('aria-disabled');
    });
    if (!state.settingsLoaded) fillSettings(c);
  }

  // Session ended: go straight to the sign-in form, pre-filled with the saved email.
  function showSessionExpired(s) {
    setPage('account');
    toast('Your session has expired. Please log in again.', 'error', 9000);
    const em = $('#loginEmail');
    if (em && !em.value && s && s.savedEmail) em.value = s.savedEmail;
    setTimeout(() => {
      const target = (em && em.value) ? $('#loginPassword') : em;
      if (target) target.focus();
    }, 250);
  }

  function refreshStatus() {
    return post('app.getStatus').then(applyStatus).catch(e => console.error(e));
  }


  function shortName(path) {
    const raw = String(path || '');
    if (/^[A-Za-z]:[\\/]?$/.test(raw)) return raw.slice(0, 2) + '\\';
    const parts = raw.replace(/[\\/]+$/, '').split(/[\\/]/).filter(Boolean);
    return parts.length ? parts[parts.length - 1] : raw;
  }

  function filesPath(prefix) {
    const base = (state.files.folder && state.files.folder.localPath) || '';
    return prefix ? `${base.replace(/[\\/]+$/, '')}\\${prefix.replace(/\//g, '\\')}` : base;
  }

  function folderIcon(hasStuff) {
    const icon = hasStuff ? 'folder_with_stuff_in_it.png' : 'folder_with_no_stuff_in_it.png';
    return `<div class="folder-icon ${hasStuff ? 'full' : 'empty'}"><img src="icons/${icon}" alt=""></div>`;
  }

  function setFilesChrome() {
    const fs = state.files;
    const root = fs.folderId == null;
    const name = root
      ? 'Backed-up folders'
      : shortName(fs.prefix ? filesPath(fs.prefix) : (fs.folder ? fs.folder.localPath : ''));
    const searching = !!state.search.active;
    setText($('#filesTitle'), searching ? 'Search results' : (name || 'Folder'));
    const back = $('#filesBack');
    if (back) back.hidden = root || searching;
    const crumbs = $('#filesCrumbs');
    if (!crumbs) return;
    crumbs.hidden = root || searching;
    crumbs.replaceChildren();
    if (root || searching) return;
    fs.crumbs.forEach((c, i) => {
      if (i) {
        const sep = document.createElement('span');
        sep.className = 'crumb-sep';
        sep.textContent = '/';
        crumbs.appendChild(sep);
      }
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'crumb' + (i === fs.crumbs.length - 1 ? ' on' : '');
      b.textContent = c.label;
      b.title = c.prefix ? filesPath(c.prefix) : (fs.folder ? fs.folder.localPath : '');
      b.addEventListener('click', () => goCrumb(i));
      crumbs.appendChild(b);
    });
  }

  function goCrumb(index) {
    const fs = state.files;
    if (!fs.folder) return;
    if (index === 0) { resetFilesRoot(); return; }
    const crumb = fs.crumbs[index];
    if (!crumb) return;
    openFolder(fs.folder, crumb.prefix || '', fs.crumbs.slice(0, index + 1));
  }

  function filesSnapshot() {
    const fs = state.files;
    return { folder: fs.folder, prefix: fs.prefix || '', crumbs: (fs.crumbs || []).slice() };
  }

  function pushFilesHistory(targetFolder, targetPrefix) {
    const fs = state.files;
    const sameFolder = (fs.folder ? fs.folder.id : null) === (targetFolder ? targetFolder.id : null);
    if (sameFolder && (fs.prefix || '') === (targetPrefix || '')) return;
    fs.back.push(filesSnapshot());
    if (fs.back.length > 60) fs.back.shift();
    fs.fwd.length = 0;
  }

  function filesHistoryGo(dir) {
    const fs = state.files;
    if (state.page !== 'files') return;
    const from = dir < 0 ? fs.back : fs.fwd;
    const to = dir < 0 ? fs.fwd : fs.back;
    const known = new Set(((state.status && state.status.folders) || []).map(f => f.id));
    let target = null;
    while (from.length) {
      const t = from.pop();
      if (!t.folder || known.has(t.folder.id)) { target = t; break; }
    }
    if (!target) return;
    to.push(filesSnapshot());
    if (!target.folder) resetFilesRoot('hist');
    else openFolder(target.folder, target.prefix, target.crumbs, true);
  }

  function resetFilesRoot(mode) {
    if (mode === 'clear') { state.files.back.length = 0; state.files.fwd.length = 0; }
    else if (mode !== 'hist') pushFilesHistory(null, '');
    clearSearch({ rerender: false });
    state.files.folderId = null;
    state.files.folder = null;
    state.files.prefix = '';
    state.files.crumbs = [];
    state.files.token++;
    state.files.sig = '';
    setFilesChrome();
    renderBackupFolders((state.status && state.status.folders) || []);
  }


  function fmtModified(iso) {
    if (!iso) return '';
    const d = new Date(iso);
    if (isNaN(d.getTime())) return '';
    const sameYear = d.getFullYear() === new Date().getFullYear();
    return d.toLocaleDateString(undefined, sameYear
      ? { month: 'long', day: 'numeric' }
      : { month: 'long', day: 'numeric', year: 'numeric' });
  }

  const CHEVRON = '<svg viewBox="0 0 16 16" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M4 6l4 4 4-4"/></svg>';

  // --- Files list formatting (Name / Date added / Type / Size) ---
  // "Date added" is when the newest copy of the item was uploaded to MEGA (the last backup time).
  function fmtAdded(iso) {
    if (!iso) return '';
    const d = new Date(iso);
    if (isNaN(d.getTime())) return '';
    return d.toLocaleString(undefined, {
      year: 'numeric', month: 'numeric', day: 'numeric',
      hour: '2-digit', minute: '2-digit', hour12: false
    });
  }

  // Whole KB, one decimal from MB up (662 KB, 57.0 MB, 1.2 GB).
  function fmtListSize(n) {
    n = Number(n || 0);
    if (!isFinite(n) || n <= 0) return '0 B';
    if (n < 1024) return n + ' B';
    const kb = Math.round(n / 1024);
    if (kb < 1024) return kb + ' KB';
    const units = ['MB', 'GB', 'TB', 'PB'];
    let v = n / 1024 / 1024, u = 0;
    while (v >= 1024 && u < units.length - 1) { v /= 1024; u++; }
    return v.toFixed(1) + ' ' + units[u];
  }

  const FILE_TYPES = {
    txt: 'Text document', md: 'Markdown file', log: 'Log file', rtf: 'Rich text document',
    pdf: 'PDF document', doc: 'Word document', docx: 'Word document', odt: 'OpenDocument text',
    xls: 'Excel spreadsheet', xlsx: 'Excel spreadsheet', csv: 'CSV file', ods: 'OpenDocument spreadsheet',
    ppt: 'PowerPoint presentation', pptx: 'PowerPoint presentation',
    png: 'PNG image', jpg: 'JPEG image', jpeg: 'JPEG image', gif: 'GIF image', webp: 'WebP image',
    bmp: 'Bitmap image', svg: 'SVG image', ico: 'Icon', tif: 'TIFF image', tiff: 'TIFF image', psd: 'Photoshop document',
    mp4: 'MP4 video', mkv: 'MKV video', avi: 'AVI video', mov: 'QuickTime video', webm: 'WebM video', wmv: 'WMV video',
    mp3: 'MP3 audio', wav: 'WAV audio', flac: 'FLAC audio', ogg: 'OGG audio', m4a: 'M4A audio', aac: 'AAC audio',
    zip: 'ZIP archive', rar: 'RAR archive', '7z': '7-Zip archive', tar: 'TAR archive', gz: 'GZ archive',
    exe: 'Application', dll: 'Application extension', msi: 'Windows Installer package', sys: 'System file',
    bat: 'Batch file', cmd: 'Batch file', ps1: 'PowerShell script', sh: 'Shell script', vbs: 'VBScript file',
    py: 'Python script', js: 'JavaScript file', mjs: 'JavaScript file', ts: 'TypeScript file', jsx: 'JSX file', tsx: 'TSX file',
    json: 'JSON file', xml: 'XML document', yml: 'YAML file', yaml: 'YAML file', toml: 'TOML file',
    ini: 'Configuration settings', cfg: 'Configuration file', conf: 'Configuration file',
    html: 'HTML document', htm: 'HTML document', css: 'CSS file',
    rs: 'Rust source file', c: 'C source file', h: 'C header file', cpp: 'C++ source file', cs: 'C# source file',
    java: 'Java source file', go: 'Go source file', rb: 'Ruby script', php: 'PHP file', lua: 'Lua script',
    iso: 'Disc image file', img: 'Disc image file', vhd: 'Virtual hard disk', vmdk: 'Virtual disk',
    lnk: 'Shortcut', db: 'Database file', sqlite: 'SQLite database', bak: 'Backup file', tmp: 'Temporary file',
    ttf: 'TrueType font', otf: 'OpenType font', woff: 'Web font', woff2: 'Web font'
  };

  function fileTypeLabel(name) {
    const m = /\.([^.\\/\s]+)$/.exec(String(name || ''));
    if (!m) return 'File';
    const ext = m[1].toLowerCase();
    return FILE_TYPES[ext] || (ext.toUpperCase() + ' file');
  }

  function xCompare(a, b) {
    if (a.kind !== b.kind) return a.kind === 'folder' ? -1 : 1;
    const { key, dir } = state.files.sort;
    let r = 0;
    if (key === 'mod') r = (a.modTs || 0) - (b.modTs || 0);
    else if (key === 'size') r = (a.sizeNum || 0) - (b.sizeNum || 0);
    else if (key === 'type') r = String(a.typeText || '').localeCompare(String(b.typeText || ''), undefined, { sensitivity: 'base' });
    if (key === 'name' || r === 0) {
      const byName = a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' });
      return key === 'name' ? byName * dir : (r !== 0 ? r * dir : byName);
    }
    return r * dir;
  }

  function xHeadEl(list) {
    const { key, dir } = state.files.sort;
    const h = document.createElement('div');
    h.className = 'xhead';
    const arrow = dir > 0 ? '↑' : '↓';
    // The sort arrow sits in the icon column for Name, and after the label for the other columns.
    const btn = (k, label) =>
      `<button type="button" data-k="${k}" class="${key === k ? 'on' : ''}">${label}${k !== 'name' && key === k ? `<i>${arrow}</i>` : ''}</button>`;
    h.innerHTML = `<span class="xh-icon">${key === 'name' ? arrow : ''}</span>${btn('name', 'Name')}${btn('mod', 'Date added')}${btn('type', 'Type')}${btn('size', 'Size')}<span></span>`;
    h.addEventListener('click', (e) => {
      const b = e.target.closest('button[data-k]');
      if (!b) return;
      const k = b.dataset.k;
      if (state.files.sort.key === k) state.files.sort.dir *= -1;
      else state.files.sort = { key: k, dir: k === 'name' ? 1 : -1 };
      renderX(list, state.files.xitems, state.files.xfoot);
    });
    return h;
  }

  function xRowEl(it) {
    const row = document.createElement('div');
    row.className = 'xrow ' + it.kind;
    row.tabIndex = 0;
    row.setAttribute('role', 'button');
    row.title = it.tip || '';
    row.innerHTML = `
      <div class="x-icon">${it.icon}</div>
      <div class="x-name">
        <span class="x-title" title="${esc(it.title || it.name)}">${esc(it.name)}</span>
        ${it.sub ? `<span class="x-sub" title="${esc(it.sub)}">${esc(it.sub)}</span>` : ''}
      </div>
      <div class="x-mod">${esc(fmtAdded(it.modIso))}</div>
      <div class="x-type">${esc(it.typeText || '')}</div>
      <div class="x-size">${esc(it.sizeText || '')}</div>
      ${it.onMenu || (it.details && it.kind === 'folder')
        ? `<button class="icon-btn x-menu" data-act="menu" title="${esc(it.menuTitle || 'Actions')}" aria-label="${esc(it.menuTitle || 'Actions')}"><span class="glyph">${window.ic ? window.ic('more') : '⋯'}</span></button>`
        : '<span></span>'}`;
    wireX(row, it);
    return row;
  }

  // Shared by list rows and grid cards: menu button, selection, open, and keyboard shortcuts.
  function wireX(el, it) {
    const mb = el.querySelector('[data-act="menu"]');
    if (mb) mb.addEventListener('click', (e) => {
      e.stopPropagation();
      if (it.details && it.kind === 'folder') openFolderMenu(e.currentTarget, it.details, !!it.details.root);
      else it.onMenu(e.currentTarget);
    });
    el.addEventListener('click', (e) => {
      if (e.target.closest('button')) return;
      el.parentElement && el.parentElement.querySelectorAll('.xrow.sel, .xcard.sel').forEach(x => x.classList.remove('sel'));
      el.classList.add('sel');
    });
    if (it.onOpen) el.addEventListener('dblclick', (e) => { if (!e.target.closest('button')) it.onOpen(); });
    el.addEventListener('keydown', (e) => {
      if (e.target.closest('button') && e.target !== el) return;
      if (e.key === 'Enter' && it.onOpen) { e.preventDefault(); it.onOpen(); }
      else if (e.key === 'Delete' && it.onDelete) { e.preventDefault(); it.onDelete(); }
    });
  }

  function xCardEl(it) {
    const card = document.createElement('div');
    card.className = 'xcard ' + it.kind;
    card.tabIndex = 0;
    card.setAttribute('role', 'button');
    card.title = [it.title || it.name, it.typeText, it.sizeText].filter(Boolean).join(' \u00B7 ');
    const hasMenu = it.onMenu || (it.details && it.kind === 'folder');
    card.innerHTML = `
      ${hasMenu ? `<button class="icon-btn x-menu xcard-menu" data-act="menu" title="${esc(it.menuTitle || 'Actions')}" aria-label="${esc(it.menuTitle || 'Actions')}"><span class="glyph">${window.ic ? window.ic('more') : '\u22EF'}</span></button>` : ''}
      <div class="xcard-icon">${it.icon}</div>
      <div class="xcard-name">${esc(it.cardName || it.name)}</div>
      <div class="xcard-meta">${esc(it.sizeText || '')}</div>`;
    wireX(card, it);
    return card;
  }

  function renderX(list, items, extraFoot) {
    if (!list) return;
    state.files.xitems = items;
    state.files.xfoot = extraFoot || null;
    const grid = state.files.view === 'grid';
    list.classList.toggle('xtable', !grid);
    list.classList.toggle('grid', grid);
    const sorted = items.slice().sort(xCompare);
    const frag = document.createDocumentFragment();
    if (!grid) frag.appendChild(xHeadEl(list));
    sorted.forEach((it) => frag.appendChild(grid ? xCardEl(it) : xRowEl(it)));
    if (extraFoot) frag.appendChild(extraFoot);
    list.replaceChildren(frag);
  }

  function setFilesView(view, persist) {
    state.files.view = view === 'grid' ? 'grid' : 'list';
    [['#viewList', 'list'], ['#viewGrid', 'grid']].forEach(([sel, v]) => {
      const b = $(sel);
      if (!b) return;
      b.classList.toggle('on', state.files.view === v);
      b.setAttribute('aria-pressed', String(state.files.view === v));
    });
    if (persist) { try { localStorage.setItem('filesView', state.files.view); } catch { /* storage unavailable */ } }
    const list = $('#backupList');
    if (list && state.files.xitems.length && (list.classList.contains('xtable') || list.classList.contains('grid'))) {
      renderX(list, state.files.xitems, state.files.xfoot);
    }
  }

  function xFolderItem(o) {
    const n = Number(o.fileCount) || 0;
    const bytes = Number(o.size) || 0;
    return {
      kind: 'folder', name: o.name, title: o.title, sub: o.sub,
      icon: folderIcon(n > 0 || o.full),
      modIso: o.modIso, modTs: o.modIso ? new Date(o.modIso).getTime() : 0,
      sizeText: fmtListSize(bytes), sizeNum: bytes, typeText: 'Folder',
      tip: 'Double-click to open', onOpen: o.onOpen, onMenu: o.onMenu, menuTitle: 'Folder actions',
      details: o.details, onDelete: o.onDelete, cardName: o.cardName
    };
  }

  function xFileItem(o) {
    return {
      kind: 'file', name: o.name, title: o.title, sub: o.sub,
      icon: fileGlyph(o.name),
      modIso: o.modIso, modTs: o.modIso ? new Date(o.modIso).getTime() : 0,
      sizeText: fmtListSize(o.size), sizeNum: Number(o.size) || 0, typeText: fileTypeLabel(o.name),
      tip: 'Double-click for version history', onOpen: o.onOpen, menuTitle: 'File actions', onDelete: o.onDelete,
      onMenu: (anchor) => openFileMenu(anchor, { onVersions: o.onOpen, onDelete: o.onDelete })
    };
  }

  function renderBackupFolders(folders) {
    if (state.files.folderId != null || state.search.active) return;
    const list = $('#backupList');
    if (!list) return;
    const sig = JSON.stringify(folders.map(f => [f.id, f.localPath, f.fileCount, f.versionCount, f.totalSize, f.enabled, f.remoteRoot, f.lastSnapshotUtc]));
    if (state.files.sig === sig) return;
    state.files.sig = sig;
    if (!folders.length) {
      setText($('#backupSub'), 'No backed up folders yet');
      list.classList.remove('xtable', 'grid');
      list.replaceChildren(emptyState('folder', 'No backed up folders', 'Add a folder or disk to start backing it up to MEGA.'));
      return;
    }
    const files = folders.reduce((n, f) => n + (Number(f.fileCount) || 0), 0);
    const versions = folders.reduce((n, f) => n + (Number(f.versionCount) || 0), 0);
    setText($('#backupSub'), `${folders.length} backed up item(s) · ${files} file(s) · ${versions} version(s) · double-click to open`);

    renderX(list, folders.map((f) => {
      const details = { folder: f, prefix: '', label: shortName(f.localPath), root: true };
      return xFolderItem({
        name: f.localPath, cardName: shortName(f.localPath), title: f.localPath, fileCount: f.fileCount, size: f.totalSize, modIso: f.lastSnapshotUtc,
        sub: f.enabled === false ? 'Not linked on this PC \u2014 open \u22EF and choose \u201CRelocate folder\u201D' : undefined,
        details,
        onOpen: () => openFolder(f, '', [
          { label: 'All backups', prefix: null },
          { label: shortName(f.localPath), prefix: '' }
        ])
      });
    }));
  }

  async function openFolder(folder, prefix, crumbs, fromHistory) {
    if (!fromHistory) pushFilesHistory(folder, prefix || '');
    clearSearch({ rerender: false });
    state.files.folder = folder;
    state.files.folderId = folder.id;
    state.files.prefix = prefix || '';
    state.files.crumbs = crumbs || [];
    state.files.sig = '';
    const token = ++state.files.token;
    setFilesChrome();
    const list = $('#backupList');
    setText($('#backupSub'), filesPath(state.files.prefix));
    if (list) list.replaceChildren(emptyState('folder', 'Reading folder', 'Listing backed-up subfolders.'));
    try {
      const rows = await post('app.listEntries', { folderId: folder.id, prefix: state.files.prefix });
      if (token !== state.files.token) return;
      renderEntries(rows || []);
    } catch (e) {
      if (token !== state.files.token) return;
      setText($('#backupSub'), e.message);
      if (list) list.replaceChildren(emptyState('warning', 'Could not open folder', e.message));
    }
  }

  function renderEntries(res) {
    const list = $('#backupList');
    if (!list) return;
    const rows = Array.isArray(res) ? res : ((res && res.folders) || []);
    const files = Array.isArray(res) ? [] : ((res && res.files) || []);
    const fileTotal = Array.isArray(res) ? 0 : (Number(res && res.fileTotal) || files.length);
    if (!rows.length && !files.length) {
      setText($('#backupSub'), 'Nothing backed up here yet');
      list.classList.remove('xtable', 'grid');
      list.replaceChildren(emptyState('folder', 'This folder is empty',
        'No files have been backed up from this folder yet. If a scan is running they will show up shortly.'));
      return;
    }
    setText($('#backupSub'), `${rows.length} folder(s) · ${fileTotal} file(s) in ${filesPath(state.files.prefix)}`);

    const folderItems = rows.map((r) => {
      const details = { folder: state.files.folder, prefix: r.prefix, label: r.name, path: filesPath(r.prefix) };
      return xFolderItem({
        name: r.name, title: filesPath(r.prefix), fileCount: r.fileCount, size: r.size, modIso: r.lastSnapshotUtc,
        details,
        onDelete: () => deleteEntry({ folderId: state.files.folder.id, kind: 'folder', relPath: r.prefix, name: r.name }),
        onOpen: () => openFolder(state.files.folder, r.prefix, [...state.files.crumbs, { label: r.name, prefix: r.prefix }])
      });
    });
    const fileItems = files.map((f) => xFileItem({
      name: f.name, title: f.relPath, size: f.size, modIso: f.lastSnapshotUtc,
      onDelete: () => deleteEntry({ folderId: state.files.folder.id, kind: 'file', relPath: f.relPath, name: f.name }),
      onOpen: () => openVersions({ folder: state.files.folder, prefix: f.prefix || '', fileId: f.fileId, label: f.name, path: f.relPath }, 'versions')
    }));

    let foot = null;
    if (fileTotal > files.length) {
      foot = document.createElement('div');
      foot.className = 'files-more';
      foot.textContent = `Showing the first ${files.length} of ${fileTotal} files in this folder.`;
    }
    renderX(list, folderItems.concat(fileItems), foot);
  }


  function initSearch() {
    const input = $('#filesSearch');
    const clear = $('#filesSearchClear');
    if (!input) return;
    const glyph = $('#filesSearchWrap .search-glyph');
    if (glyph && window.ic) glyph.innerHTML = window.ic('search');
    input.addEventListener('input', () => {
      if (clear) clear.hidden = !input.value;
      scheduleSearch(input.value);
    });
    input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        clearTimeout(state.search.timer);
        runSearch(input.value);
      }
    });
    if (clear) clear.addEventListener('click', () => {
      clearSearch();
      input.focus();
    });
  }

  function setSearchChrome(query) {
    const clear = $('#filesSearchClear');
    if (clear) clear.hidden = !query;
    const input = $('#filesSearch');
    if (input && String(input.value || '') !== query) input.value = query;
  }

  function scheduleSearch(query) {
    clearTimeout(state.search.timer);
    state.search.timer = setTimeout(() => runSearch(query), 180);
  }

  function runSearch(raw) {
    clearTimeout(state.search.timer);
    const q = String(raw || '').trim();
    state.search.query = q;
    state.search.token++;
    setSearchChrome(q);
    closeFolderMenu();
    if (!q) { leaveSearch(); return; }
    state.search.active = true;
    setFilesChrome();
    setText($('#backupSub'), `Searching for “${q}”…`);
    const list = $('#backupList');
    if (list) list.replaceChildren(emptyState('search', 'Searching', 'Looking through backed-up files and folders.'));
    const token = state.search.token;
    post('app.searchEntries', { query: q }).then((res) => {
      if (token !== state.search.token) return;
      renderSearch(q, res || []);
    }).catch((e) => {
      if (token !== state.search.token) return;
      setText($('#backupSub'), e.message);
      if (list) list.replaceChildren(emptyState('warning', 'Search failed', e.message));
    });
  }

  function clearSearch(opts) {
    const rerender = !opts || opts.rerender !== false;
    clearTimeout(state.search.timer);
    state.search.token++;
    const wasActive = state.search.active;
    state.search.query = '';
    state.search.active = false;
    setSearchChrome('');
    closeFolderMenu();
    if (!wasActive) return;
    if (!rerender) {
      state.files.sig = '';
      return;
    }
    leaveSearch();
  }

  function leaveSearch() {
    state.search.active = false;
    setFilesChrome();
    const list = $('#backupList');
    state.files.sig = '';
    if (state.files.folderId == null) {
      renderBackupFolders((state.status && state.status.folders) || []);
      return;
    }
    if (!list) return;
    list.replaceChildren(emptyState('folder', 'Reading folder', 'Listing backed-up subfolders.'));
    setText($('#backupSub'), filesPath(state.files.prefix));
    const token = ++state.files.token;
    post('app.listEntries', { folderId: state.files.folderId, prefix: state.files.prefix })
      .then((rows) => { if (token === state.files.token) renderEntries(rows || []); })
      .catch((e) => {
        if (token !== state.files.token) return;
        setText($('#backupSub'), e.message);
        list.replaceChildren(emptyState('warning', 'Could not open folder', e.message));
      });
  }

  function pathName(path) {
    const parts = String(path || '').replace(/[\\/]+$/, '').split(/[\\/]/).filter(Boolean);
    return parts.length ? parts[parts.length - 1] : String(path || '');
  }

  function fileGlyph(name) {
    const icon = window.fileIcon ? window.fileIcon(name) : (window.ic ? window.ic('file') : '');
    return `<div class="folder-icon file">${icon}</div>`;
  }

  function searchRow(item, kind, context) {
    const name = item.name || pathName(item.relPath);
    const owner = (state.status && state.status.folders || []).find(f => f.id === item.folderId);
    const folderDetails = { folderId: item.folderId, prefix: item.prefix || '', label: name, path: item.relPath };
    if (owner) folderDetails.folder = owner;
    const it = kind === 'folder'
      ? xFolderItem({ name, title: item.relPath, sub: context, fileCount: item.fileCount, size: item.size, modIso: item.lastSnapshotUtc, onOpen: () => goFolderFromSearch(item), details: folderDetails,
        onDelete: item.prefix ? () => deleteEntry({ folderId: item.folderId, kind: 'folder', relPath: item.prefix, name }) : undefined })
      : xFileItem({
        name, title: item.relPath, sub: context, size: item.size, modIso: item.lastSnapshotUtc,
        onDelete: () => deleteEntry({ folderId: item.folderId, kind: 'file', relPath: item.relPath, name }),
        onOpen: () => {
          const folder = (state.status && state.status.folders || []).find(f => f.id === item.folderId);
          if (!folder) { toast('The backup folder for this file was removed.', 'error'); return; }
          openVersions({ folder, prefix: item.prefix || '', fileId: item.fileId, label: name, path: item.relPath }, 'versions');
        }
      });
    return it;
  }

  function renderSearch(query, res) {
    const folders = res.folders || [];
    const files = res.files || [];
    const list = $('#backupList');
    if (!list) return;
    const total = folders.length + files.length;
    if (!total) {
      setText($('#backupSub'), `No matches for “${query}”`);
      list.classList.remove('xtable', 'grid');
      list.replaceChildren(emptyState('search', 'No matches', `Nothing backed up matches “${query}”. Try a different name or part of a folder path.`));
      return;
    }
    const truncated = !!res.truncated;
    setText($('#backupSub'), `${total} result(s) for “${query}”${truncated ? ' · showing the first 300' : ''} · double-click to open`);
    const ctx = (item) => (item.prefix && item.folderPath ? pathName(item.folderPath) : '');
    renderX(list, folders.map(i => searchRow(i, 'folder', ctx(i))).concat(files.map(i => searchRow(i, 'file', ctx(i)))));
  }

  function goFolderFromSearch(item) {
    const folders = (state.status && state.status.folders) || [];
    const folder = folders.find(f => f.id === item.folderId);
    if (!folder) { toast('The backup folder for this result was removed.', 'error'); return; }
    const prefix = item.prefix || '';
    const crumbs = [{ label: 'All backups', prefix: null }];
    const segs = prefix ? prefix.split('/') : [];
    let acc = '';
    crumbs.push({ label: shortName(folder.localPath), prefix: '' });
    segs.forEach((seg) => {
      acc = acc ? acc + '/' + seg : seg;
      crumbs.push({ label: seg, prefix: acc });
    });
    clearSearch({ rerender: false });
    openFolder(folder, prefix, crumbs);
  }

  function openMenu(anchor, entries) {
    closeFolderMenu();
    const menu = document.createElement('div');
    menu.className = 'row-menu';
    menu.setAttribute('role', 'menu');
    entries.forEach(({ icon, label, cls, fn }) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = cls || '';
      b.setAttribute('role', 'menuitem');
      b.innerHTML = `<span class="glyph">${window.ic ? window.ic(icon) : ''}</span><span>${label}</span>`;
      b.addEventListener('click', (e) => {
        e.stopPropagation();
        closeFolderMenu();
        fn();
      });
      menu.appendChild(b);
    });
    document.body.appendChild(menu);
    const r = anchor.getBoundingClientRect();
    const w = menu.offsetWidth || 208;
    const h = menu.offsetHeight || 0;
    menu.style.left = clamp(r.right - w, 8, window.innerWidth - w - 8) + 'px';
    let top = r.bottom + 6;
    if (top + h > window.innerHeight - 8) top = Math.max(8, r.top - h - 6);
    menu.style.top = top + 'px';
    state.rowMenu = menu;
  }

  function openFolderMenu(anchor, target, isRoot) {
    const entries = [{ icon: 'folder', label: 'Details', fn: () => showFolderDetails(target) }];
    if (target.folder) {
      entries.push(
        { icon: 'clock', label: 'Rewind&hellip;', fn: () => openVersions(target, 'rewind') },
        { icon: 'snap', label: 'Older versions', fn: () => openVersions(target, 'versions') },
        { icon: 'refresh', label: 'Update / rescan', fn: () => rescanFolder(target.folder) }
      );
      if (isRoot) entries.push({ icon: 'folder', label: 'Relocate folder&hellip;', fn: () => relocateFolder(target.folder) });
      if (isRoot) entries.push({ icon: 'cloud', label: 'MEGA destination&hellip;', fn: () => changeFolderRemote(target.folder) });
      if (isRoot) entries.push({
        icon: target.folder.enabled === false ? 'play' : 'pause',
        label: target.folder.enabled === false ? 'Resume syncing this folder' : 'Pause syncing this folder (keep in MEGA)',
        fn: () => toggleFolderEnabled(target.folder)
      });
      if (isRoot) entries.push({ icon: 'trash', label: 'Remove from backup', cls: 'danger', fn: () => removeFolder(target.folder) });
    }
    const folderId = target.folder ? target.folder.id : target.folderId;
    if (!isRoot && folderId != null && target.prefix) {
      entries.push({
        icon: 'trash', label: 'Delete', cls: 'danger',
        fn: () => deleteEntry({ folderId, kind: 'folder', relPath: target.prefix, name: target.label })
      });
    }
    openMenu(anchor, entries);
  }

  function openFileMenu(anchor, { onVersions, onDelete }) {
    const entries = [];
    if (onVersions) entries.push({ icon: 'snap', label: 'Version history', fn: onVersions });
    if (onDelete) entries.push({ icon: 'trash', label: 'Delete', cls: 'danger', fn: onDelete });
    openMenu(anchor, entries);
  }

  // Deletes a file or sub-folder from this PC (Recycle Bin) and files it in the app's Recycle bin.
  // MEGA keeps every version until the item is purged from that bin.
  async function deleteEntry({ folderId, kind, relPath, name }) {
    const isFolder = kind === 'folder';
    const sure = await askConfirm({
      title: `Delete ${isFolder ? 'folder' : 'file'}?`,
      text: `"${name}"${isFolder ? ' and everything in it' : ''} will be moved to the Recycle Bin on this PC. `
        + 'Its backed-up versions stay on MEGA and appear in this app\u2019s Recycle bin until you purge them or auto-delete runs.',
      okText: 'Delete',
      danger: true
    });
    if (!sure) return;
    try {
      const r = await post('app.deleteEntry', { folderId, kind, relPath });
      const n = Number(r && r.deleted) || 0;
      toast(isFolder ? `Deleted \u201C${name}\u201D (${n} file${n === 1 ? '' : 's'})` : `Deleted \u201C${name}\u201D`, 'success');
      refreshFilesView();
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  function refreshFilesView() {
    if (state.search.active) { runSearch(state.search.query); return; }
    const fs = state.files;
    if (fs.folder) openFolder(fs.folder, fs.prefix || '', fs.crumbs, true);
  }

  async function showFolderDetails(target) {
    const modal = $('#detailsModal');
    if (!modal) return;
    const scope = target.path || (target.folder && target.folder.localPath) || target.label || 'This folder';
    setText($('#detailsSub'), scope);
    setText($('#detailsFolders'), '…');
    setText($('#detailsFiles'), '…');
    setText($('#detailsSize'), '…');
    modal.hidden = false;
    try {
      const d = await post('app.folderDetails', {
        folderId: target.folder ? target.folder.id : target.folderId,
        prefix: target.prefix || ''
      });
      setText($('#detailsFolders'), `${Number(d.folders) || 0}`);
      setText($('#detailsFiles'), `${Number(d.files) || 0}`);
      setText($('#detailsSize'), fmtBytes(d.totalSize));
    } catch (e) {
      modal.hidden = true;
      toast(e.message, 'error');
    }
  }

  function closeFolderMenu() {
    if (!state.rowMenu) return;
    state.rowMenu.remove();
    state.rowMenu = null;
  }

  async function addFolderFlow() {
    if (!(state.status && state.status.signedIn)) {
      toast('Sign in to MEGA first.', 'error');
      await requestPage('account');
      return;
    }
    try {
      const picked = await post('app.pickFolder');
      if (!picked) return;
      applyStatus(await post('app.addFolder', { path: picked }));
      resetFilesRoot();
      toast('Folder added', 'success');
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  const LONG_MS = 30 * 60 * 1000;

  async function exportDbFlow() {
    try {
      const r = await post('app.exportDb', {}, LONG_MS);
      if (!r || r.cancelled) return;
      toast(`Exported ${r.files} file(s) and ${r.versions} version(s) to ${r.path}`, 'success', 7000);
    } catch (e) {
      toast(e.message, 'error', 7000);
    }
  }

  async function importDbFlow() {
    try {
      const r = await post('app.importDb', {}, LONG_MS);
      if (!r || r.cancelled) return;
      if (r.restarting) toast('Database staged. Restarting\u2026', 'success', 7000);
    } catch (e) {
      toast(e.message, 'error', 7000);
    }
  }

  async function relocateFolder(folder) {
    try {
      const r = await post('app.relocateFolder', { id: folder.id }, LONG_MS);
      if (!r || r.cancelled) return;
      if (r.status) applyStatus(r.status);
      resetFilesRoot();
      toast(r.started ? 'Downloading from MEGA in the background\u2026' : 'Folder linked', 'success', 5000);
    } catch (e) {
      toast(e.message, 'error', 7000);
    }
  }

  async function showImportNotice() {
    try {
      const n = await post('app.importNotice');
      if (!n) return;
      if (n.kind === 'failed') {
        toast('Database import failed: ' + (n.message || 'unknown error'), 'error', 10000);
        return;
      }
      const who = n.email ? ` Sign in as ${maskEmail(n.email)} to continue.` : ' Sign in to MEGA to continue.';
      const miss = (n.detached && n.detached.length)
        ? ` ${n.detached.length} folder(s) are not on this PC: use \u201CRelocate folder\u201D in Files.` : '';
      toast(`Database imported (${n.files} files, ${n.versions} versions).${who}${miss}`, 'success', 12000);
      if (!(state.status && state.status.signedIn)) requestPage('account');
    } catch { }
  }

  async function rescanFolder(folder) {
    try {
      applyStatus(await post('app.scanFolder', { folderId: folder.id }));
      toast('Folder queued for rescan', 'success');
      if (state.files.folderId === folder.id) openFolder(folder, state.files.prefix, state.files.crumbs.slice());
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  // Selective placement: store this folder under its own MEGA destination folder.
  async function changeFolderRemote(folder) {
    const root = await askPrompt({
      title: 'MEGA destination',
      text: `Where should "${folder.localPath}" be backed up inside MEGA? Use a path such as /Backups/Work. Existing files stay where they are; new uploads go to the new folder.`,
      value: folder.remoteRoot || '/Apps/MegaSyncUnlocked',
      placeholder: '/Backups/Work',
      okText: 'Save destination'
    });
    if (!root) return;
    try {
      applyStatus(await post('app.setFolderRemote', { id: folder.id, remoteRoot: root }));
      toast('MEGA destination updated', 'success');
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  // Selective sync: pause or resume one folder without removing it or its history.
  async function toggleFolderEnabled(folder) {
    const enabling = folder.enabled === false;
    if (!enabling) {
      const sure = await askConfirm({
        title: 'Pause syncing this folder?',
        text: `"${folder.localPath}" will no longer be watched or uploaded. Files and versions already in MEGA are kept, and you can resume any time.`,
        okText: 'Pause syncing'
      });
      if (!sure) return;
    }
    try {
      applyStatus(await post('app.setFolderEnabled', { id: folder.id, enabled: enabling }));
      toast(enabling ? 'Folder syncing resumed' : 'Folder syncing paused');
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  async function removeFolder(folder) {
    const sure = await askConfirm({
      title: 'Remove from backup?',
      text: `"${folder.localPath}" will be removed from the backup list. Existing MEGA versions are kept.`,
      okText: 'Remove from backup',
      danger: true
    });
    if (!sure) return;
    try {
      applyStatus(await post('app.removeFolder', { id: folder.id }));
      resetFilesRoot();
      toast('Folder removed from backup');
    } catch (e) {
      toast(e.message, 'error');
    }
  }


  function setupDetailsModal() {
    const modal = $('#detailsModal');
    if (!modal) return;
    const close = () => { modal.hidden = true; };
    on('#detailsClose', 'click', close);
    on('#detailsDone', 'click', close);
    modal.addEventListener('click', (e) => { if (e.target === modal) close(); });
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && !modal.hidden) close();
    });
  }


  function setupVersionModal() {
    const modal = $('#versionsModal');
    if (!modal) return;
    on('#verClose', 'click', closeVersions);
    modal.addEventListener('click', (e) => { if (e.target === modal) closeVersions(); });
    on('#verNow', 'click', () => {
      const now = new Date();
      if (state.verPicker) state.verPicker.set(now);
      markVersionRow(null);
    });
    on('#verRewind', 'click', rewindFolderFromModal);
    on('#verRestore', 'click', () => restoreFileFromModal());
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && !modal.hidden) closeVersions();
    });
    state.verPicker = attachDatePicker($('#verDate'));
  }

  async function openVersions(target, mode) {
    if (!(state.status && state.status.signedIn)) {
      toast('Sign in to MEGA first.', 'error');
      await requestPage('account');
      return;
    }
    const folder = target.folder;
    state.verFolder = folder;
    state.verFileId = target.fileId || null;
    state.verPick = null;
    state.verPrefix = target.prefix || '';
    state.verPath = target.path || folder.localPath;
    const modal = $('#versionsModal');
    if (!modal) return;
    const rewind = $('#verRewind');
    const restore = $('#verRestore');
    if (rewind) rewind.hidden = !!state.verFileId;
    if (restore) restore.hidden = !state.verFileId;
    setText($('#verTitle'), target.label || shortName(folder.localPath));
    setText($('#verSub'), state.verPath);
    const list = $('#verList');
    list.replaceChildren(emptyState('clock', 'Loading versions', 'Reading version history from the local index.'));
    modal.hidden = false;
    const token = ++state.verToken;
    if (state.verPicker) state.verPicker.set(new Date());
    requestAnimationFrame(() => {
      if (mode === 'rewind') $('.ver-foot')?.scrollIntoView({ block: 'nearest' });
    });
    try {
      const versions = state.verFileId
        ? await post('app.listVersions', { fileId: state.verFileId })
        : await post('app.folderVersions', { folderId: folder.id, prefix: state.verPrefix });
      if (token !== state.verToken || modal.hidden) return;
      renderFolderVersions(versions || []);
    } catch (e) {
      if (token !== state.verToken) return;
      setText($('#verSub'), e.message);
      list.replaceChildren(emptyState('warning', 'Could not load versions', e.message));
    }
  }

  function groupVersions(versions) {
    const groups = new Map();
    for (const v of versions) {
      const d = new Date(v.createdUtc);
      if (isNaN(d.getTime())) continue;
      const key = `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}-${d.getHours()}-${d.getMinutes()}`;
      let g = groups.get(key);
      if (!g) { g = { at: d, rows: [] }; groups.set(key, g); }
      g.rows.push(v);
    }
    return Array.from(groups.values()).sort((a, b) => b.at - a.at);
  }

  function renderFolderVersions(versions) {
    const list = $('#verList');
    if (!list) return;
    if (!versions.length) {
      setText($('#verSub'), `${state.verPath || 'This folder'} · no versions yet`);
      list.replaceChildren(emptyState('clock', 'No versions yet', 'Snapshots will appear here after files are backed up.'));
      return;
    }
    const groups = groupVersions(versions);
    setText($('#verSub'), `${versions.length} version(s) · ${groups.length} timestamp(s) · ${state.verPath || ''}`);
    list.replaceChildren();
    groups.slice(0, 300).forEach((g, i) => {
      const total = g.rows.reduce((n, v) => n + (Number(v.size) || 0), 0);
      const reasons = Array.from(new Set(g.rows.map(v => v.reason || 'snapshot'))).slice(0, 2).join(', ');
      const names = g.rows.slice(0, 3).map(v => String(v.relPath || '').split(/[\\/]/).pop()).filter(Boolean).join(', ');
      const more = g.rows.length > 3 ? ` +${g.rows.length - 3} more` : '';
      const row = document.createElement('button');
      row.type = 'button';
      row.className = 'ver-row';
      row.style.setProperty('--i', Math.min(i, 12));
      row.dataset.time = g.at.toISOString();
      row.innerHTML = `
        <span class="ver-time">${esc(fmtDateTime(g.at))}<small>${esc(relTime(g.at.toISOString()))}</small></span>
        <span class="ver-meta">${g.rows.length} file(s) · ${fmtBytes(total)} · ${esc(reasons)}<small>${esc(names)}${esc(more)}</small></span>
        <span class="ver-glyph glyph" title="${state.verFileId ? 'Restore this version…' : 'Pick this timestamp'}">${window.ic ? window.ic(state.verFileId ? 'download' : 'clock') : ''}</span>`;
      row.addEventListener('click', () => {
        if (state.verPicker) state.verPicker.set(g.at);
        state.verPick = g.at;
        markVersionRow(row);
      });
      const glyph = row.querySelector('.ver-glyph');
      if (glyph && state.verFileId) {
        glyph.classList.add('action');
        glyph.addEventListener('click', (e) => {
          e.stopPropagation();
          restoreFileVersion(g.rows[0].id);
        });
      }
      list.appendChild(row);
    });
    if (groups.length > 300) {
      const note = document.createElement('div');
      note.className = 'ver-note';
      note.textContent = `Showing the newest 300 of ${groups.length} timestamps. Pick a date manually to rewind further back.`;
      list.appendChild(note);
    }
  }

  function markVersionRow(row) {
    $$('.ver-row', $('#verList') || document).forEach(x => x.classList.toggle('on', x === row));
  }

  function closeVersions() {
    const modal = $('#versionsModal');
    if (modal) modal.hidden = true;
    state.verToken++;
    state.verFolder = null;
    state.verFileId = null;
    state.verPick = null;
    state.verPrefix = '';
    state.verPath = null;
    const rewind = $('#verRewind');
    const restore = $('#verRestore');
    if (rewind) rewind.hidden = false;
    if (restore) restore.hidden = true;
    if (state.verPicker && state.verPicker.close) state.verPicker.close();
  }

  async function restoreFileVersion(versionId) {
    const btn = $('#verRestore');
    if (btn) btn.disabled = true;
    try {
      const res = await post('app.restoreVersion', { versionId });
      if (res && res.cancelled) return;
      toast('File version restored to ' + (res && res.path ? res.path : 'the chosen location'), 'success');
      closeVersions();
      await refreshStatus();
    } catch (e) {
      toast(e.message, 'error');
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  async function restoreFileFromModal() {
    if (!state.verFileId) return;
    const input = $('#verDate');
    const picked = state.verPick || (input && input.value ? new Date(input.value) : null);
    if (!picked || isNaN(picked.getTime())) { toast('Pick a date and time to restore from.', 'error'); return; }
    const local = picked;
    const btn = $('#verRestore');
    if (btn) btn.disabled = true;
    try {
      const res = await post('app.restoreFileAt', { fileId: state.verFileId, targetUtc: local.toISOString() });
      if (res && res.cancelled) return;
      toast('File restored to ' + (res && res.path ? res.path : 'the chosen location'), 'success');
      closeVersions();
      await refreshStatus();
    } catch (e) {
      toast(e.message, 'error');
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  async function rewindFolderFromModal() {
    const folder = state.verFolder;
    if (!folder) return;
    if (state.verFileId) { await restoreFileFromModal(); return; }
    const input = $('#verDate');
    const raw = input && input.value;
    if (!raw) { toast('Pick a date and time to rewind to.', 'error'); return; }
    const local = new Date(raw);
    if (isNaN(local.getTime())) { toast('Invalid date and time.', 'error'); return; }
    const btn = $('#verRewind');
    if (btn) btn.disabled = true;
    try {
      const res = await post('app.rewindToDate', {
        folderId: folder.id,
        targetUtc: local.toISOString(),
        restoreRoot: null,
        prefix: state.verPrefix || null
      });
      if (res && res.cancelled) return;
      toast(`Restored ${res.restored || 0} file(s) to ${res.restoreRoot}`, 'success');
      closeVersions();
      await refreshStatus();
    } catch (e) {
      toast(e.message, 'error');
    } finally {
      if (btn) btn.disabled = false;
    }
  }


  function setupDashTabs() {
    const tabs = $('#dashTabs');
    if (!tabs) return;
    setupSlidingTabs(tabs, 'button[data-view]');
    tabs.addEventListener('click', (e) => {
      const b = e.target.closest('button[data-view]');
      if (!b) return;
      state.dashView = b.dataset.view;
      $$('button', tabs).forEach(x => {
        x.classList.toggle('on', x === b);
        x.setAttribute('aria-selected', x === b ? 'true' : 'false');
      });
      placeGlider(tabs);
      state.activitySig = '';
      state.activityView = '';
      state.activityKeys = [];
      renderActivity((state.status && state.status.recent) || []);
    });
  }

  function activityKey(it) {
    return [it.timeUtc || '', it.level || '', it.message || '', it.path || ''].join('\u0001');
  }

  function activityRow(it, i) {
    const row = document.createElement('div');
    row.className = 'activity-item';
    row.style.setProperty('--i', Math.min(i || 0, 14));
    const level = (it.level || 'info').toLowerCase();
    const meta = it.path && !emailLike(it.path) ? sanitize(it.path) : '';
    row.innerHTML = `
      <div class="activity-dot ${esc(level)}"></div>
      <div class="activity-main">
        <div class="activity-msg">${esc(sanitize(it.message))}</div>
        <div class="activity-meta">${esc(relTime(it.timeUtc))}${meta ? ' · ' + esc(meta) : ''}</div>
      </div>`;
    return row;
  }

  // The host sends the newest events first. Existing rows are kept as they are and only newly
  // arrived events are inserted at the top, so a new "Snapshot saved" no longer rebuilds (and
  // re-animates) the whole list. A full rebuild only happens when the list changes in any other
  // way (tab switch, cleared history, sign-out).
  function renderActivity(items) {
    const list = $('#activityList');
    if (!list) return;
    const view = state.dashView === 'notifications' ? 'notifications' : 'activity';
    const notifications = (items || []).filter(x => (x.level || 'info').toLowerCase() !== 'info');
    const filtered = view === 'notifications' ? notifications : (items || []);
    const shown = filtered.slice(0, 80);
    const keys = shown.map(activityKey);
    const keySig = keys.join('\u0002');
    if (state.activityView === view && state.activitySig === keySig) return;
    const oldView = state.activityView;
    const oldKeys = state.activityKeys || [];
    state.activityView = view;
    state.activitySig = keySig;
    state.activityKeys = keys;
    setText($('#dashSub'), view === 'notifications'
      ? `${notifications.length} notification(s)`
      : `${items.length} recent event(s)`);
    if (!shown.length) {
      list.replaceChildren(view === 'notifications'
        ? emptyState('bell', 'No notifications', 'Warnings and errors will show up here.')
        : emptyState('clock', 'No activity yet', 'Events will appear here as files are backed up.'));
      return;
    }
    // Number of new rows in front of the previously first row (0 when the old list is not part
    // of the new one, e.g. after switching tabs or clearing).
    const added = oldView === view && oldKeys.length && list.children.length === oldKeys.length
      ? keys.indexOf(oldKeys[0]) : -1;
    if (added > 0) {
      let common = 0;
      while (common < oldKeys.length && added + common < keys.length
        && keys[added + common] === oldKeys[common]) common++;
      if (common > 0) {
        // Drop rows that fell off the 80-row window (they sit at the bottom) ...
        while (list.children.length > common) list.lastElementChild.remove();
        // ... and prepend the new ones, newest first.
        for (let i = added - 1; i >= 0; i--) list.insertBefore(activityRow(shown[i], i), list.firstChild);
        return;
      }
    }
    list.replaceChildren();
    shown.forEach((it, i) => list.appendChild(activityRow(it, i)));
  }


  function setupTxTabs() {
    const tabs = $('#txTabs');
    if (!tabs) return;
    setupSlidingTabs(tabs, 'button[data-view]');
    tabs.addEventListener('click', (e) => {
      const b = e.target.closest('button[data-view]');
      if (!b) return;
      state.txView = b.dataset.view;
      $$('button', tabs).forEach(x => {
        x.classList.toggle('on', x === b);
        x.setAttribute('aria-selected', x === b ? 'true' : 'false');
      });
      placeGlider(tabs);
      renderTransfers(state.status);
    });
    // Per-transfer actions: Cancel stops an upload (the file stays pending), Retry starts it now.
    const list = $('#txList');
    if (list) list.addEventListener('click', async (e) => {
      const b = e.target.closest('[data-tx-act]');
      if (!b || b.disabled) return;
      const id = Number(b.dataset.id);
      const act = b.dataset.txAct;
      b.disabled = true;
      try {
        if (act === 'cancel') {
          await post('app.cancelTransfer', { id });
          toast('Transfer cancelled. The file stays pending and will be retried later.', 'info');
        } else if (act === 'retry') {
          applyStatus(await post('app.retryTransfer', { id }));
          toast('Retrying upload', 'info');
        }
      } catch (err) {
        toast((err && err.message) || String(err), 'error');
      } finally {
        b.disabled = false;
        queueMicrotask(() => renderTransfers(state.status));
      }
    });
  }

  function txPercent(t) {
    const total = (Number(t.size) || 0) * 2;
    if (total <= 0) return 0;
    return clamp(Math.round((Number(t.done) || 0) * 100 / total), 0, 99);
  }

  // State-dependent texts of a transfer row. Kept separate from the DOM so a row can be patched
  // in place when only its progress changed.
  function txParts(t) {
    if (t.state === 'active') {
      const pct = txPercent(t);
      return {
        meta: `Uploading${t.size ? ' · ' + pct + '% · ' + fmtBytes(t.size) : ''}`,
        icon: 'refresh', bar: pct, action: 'cancel'
      };
    }
    if (t.state === 'queued') {
      return {
        meta: `Waiting for a free upload slot${t.size ? ' · ' + fmtBytes(t.size) : ''}`,
        icon: 'clock', bar: -1, action: 'cancel'
      };
    }
    if (t.state === 'failed') {
      return { meta: `Failed · ${sanitize(t.error || 'Unknown error')}`, icon: 'warning', bar: -1, action: 'retry' };
    }
    if (t.state === 'cancelled') {
      return { meta: 'Cancelled · kept pending, will retry later or press Retry', icon: 'clock', bar: -1, action: 'retry' };
    }
    return { meta: `Transfer completed ${relTime(t.finishedUtc)}`, icon: 'check', bar: -1, action: '' };
  }

  function buildTxRow(t, i) {
    const row = document.createElement('div');
    row.className = 'tx-row enter ' + t.state;
    row.dataset.id = String(t.id);
    row.style.setProperty('--i', Math.min(i || 0, 14));
    row.innerHTML = `
      <div class="tx-file">${window.fileIcon ? window.fileIcon(t.name || t.path) : ''}</div>
      <div class="tx-main">
        <div class="tx-name"></div>
        <div class="tx-meta"></div>
        <div class="tx-bar" hidden><span></span></div>
      </div>
      <button class="btn subtle tx-act" type="button" hidden></button>
      <div class="tx-state"><span class="glyph"></span></div>`;
    row._tx = { state: '', name: null, path: null, meta: null, icon: null, bar: -2, action: null, actionId: null };
    return row;
  }

  // Updates only the parts of a row that actually changed (meta text, bar width, icon, action
  // button, state class). The row element itself stays, so the list never reloads or flickers.
  function patchTxRow(row, t) {
    const p = txParts(t);
    const c = row._tx;
    const nameEl = row.querySelector('.tx-name');
    const metaEl = row.querySelector('.tx-meta');
    const barEl = row.querySelector('.tx-bar');
    const actEl = row.querySelector('.tx-act');
    const glyphEl = row.querySelector('.tx-state .glyph');
    const name = t.name || pathName(t.path);
    const path = t.path || t.name || '';
    if (c.name !== name || c.path !== path) {
      nameEl.textContent = name;
      nameEl.title = path;
      c.name = name;
      c.path = path;
    }
    if (c.state !== t.state) {
      row.className = 'tx-row enter ' + t.state;
      c.state = t.state;
    }
    if (c.meta !== p.meta) {
      metaEl.textContent = p.meta;
      c.meta = p.meta;
    }
    if (c.icon !== p.icon) {
      glyphEl.innerHTML = window.ic ? window.ic(p.icon) : '';
      c.icon = p.icon;
    }
    if (c.bar !== p.bar) {
      if (p.bar < 0) {
        barEl.hidden = true;
        barEl.firstElementChild.style.width = '0%';
      } else {
        barEl.hidden = false;
        barEl.firstElementChild.style.width = p.bar + '%';
      }
      c.bar = p.bar;
    }
    if (c.actionId !== t.id || c.action !== p.action) {
      if (!p.action) {
        actEl.hidden = true;
        actEl.textContent = '';
        actEl.removeAttribute('data-tx-act');
        delete actEl.dataset.id;
      } else {
        actEl.hidden = false;
        actEl.textContent = p.action === 'cancel' ? 'Cancel' : 'Retry';
        actEl.dataset.txAct = p.action;
        actEl.dataset.id = String(t.id);
        actEl.disabled = false;
      }
      c.action = p.action;
      c.actionId = t.id;
    }
  }

  // Keyed, in-place transfer list: rows are created once per transfer, patched as progress
  // arrives, reordered only when their order changes, and removed when they drop out of view.
  function renderTransfers(s) {
    if (!s) return;
    const list = $('#txList');
    if (!list) return;
    const c = s.settings || {};
    setText($('#txActive'), String(s.activeTransfers || 0));
    setText($('#txPending'), String(s.pendingCount || 0));
    setText($('#txSent'), fmtBytes(c.transferred || 0));

    const all = s.transfers || [];
    const view = state.txView;
    const shown = all.filter(t =>
      view === 'active' ? (t.state === 'active' || t.state === 'queued')
        : view === 'done' ? t.state === 'done'
          : view === 'failed' ? (t.state === 'failed' || t.state === 'cancelled') : true);

    const active = all.filter(t => t.state === 'active').length;
    const queued = all.filter(t => t.state === 'queued').length;
    setText($('#txSub'), active
      ? `${active} uploading now${queued ? ` · ${queued} queued` : ''} · ${all.length - active - queued} recent`
      : (queued
        ? `${queued} queued for upload · ${all.length - queued} recent`
        : (all.length ? `${all.length} recent transfer(s)` : 'Nothing is uploading right now.')));

    if (!shown.length) {
      const emptyKey = 'empty:' + view;
      if (list.dataset.empty !== emptyKey) {
        list.dataset.empty = emptyKey;
        list.replaceChildren(emptyState('transfer',
          view === 'failed' ? 'No failed transfers' : 'No transfers yet',
          view === 'failed' ? 'Uploads that fail will be listed here and retried automatically.'
            : 'Uploads show up here while files are being backed up to MEGA.'));
      }
      return;
    }
    if (list.dataset.empty) {
      delete list.dataset.empty;
      list.replaceChildren();
    }

    const existing = new Map();
    Array.from(list.children).forEach((el) => {
      if (el.dataset && el.dataset.id != null) existing.set(el.dataset.id, el);
      else el.remove();
    });
    const wanted = new Set(shown.map(t => String(t.id)));
    for (const [id, el] of existing) {
      if (!wanted.has(id)) {
        el.remove();
        existing.delete(id);
      }
    }
    shown.forEach((t, i) => {
      const id = String(t.id);
      let row = existing.get(id);
      if (!row) {
        row = buildTxRow(t, i);
        list.insertBefore(row, list.children[i] || null);
      } else if (list.children[i] !== row) {
        // Move the existing node (never re-created) so the order matches the host's list.
        list.insertBefore(row, list.children[i] || null);
      }
      patchTxRow(row, t);
    });
  }


  function applySettingsValues(s) {
    if (!s) return;
    const set = (id, value) => { const el = $('#' + id); if (el) el.value = value; };
    const check = (id, value) => { const el = $('#' + id); if (el) el.checked = !!value; };
    set('setDebounce', s.debounceSeconds ?? 45);
    set('setCooldown', s.snapshotCooldownMinutes ?? 5);
    set('setRecentPerDay', s.recentVersionsPerDay ?? 20);
    set('setRetentionDays', s.dailyRetentionDays ?? 30);
    set('setConcurrency', s.maxConcurrentUploads ?? 2);
    set('setRemoteRoot', s.remoteRoot ?? '/Apps/MegaSyncUnlocked');
    set('setExcludeFolders', (s.excludeFolders || []).join(', '));
    set('setExcludePatterns', (s.excludePatterns || []).join(', '));
    check('setBackupExeDll', s.backupExeDll);
    check('setStartMinimized', s.startMinimized);
    check('setStartWithWindows', s.startWithWindows);
    check('setScheduleEnabled', !!s.scheduleEnabled);
    set('setScheduleStart', s.scheduleStartHour ?? 0);
    set('setScheduleEnd', s.scheduleEndHour ?? 0);
    set('setUploadLimit', s.uploadSpeedLimitKbps ?? 0);
    set('setDownloadLimit', s.downloadSpeedLimitKbps ?? 0);
    set('setMaxUploadMb', s.maxUploadSizeMb ?? 0);
    check('setAutoRetry', s.autoRetryUploads !== false);
  }

  function fillSettings(s) {
    if (!s) return;
    applySettingsValues(s);
    state.settingsLoaded = true;
    state.settingsBaseline = readSettingsForm();
    state.dirty = false;
    updateDirtyUI();
    notifyDirty(false);
  }

  function splitList(value) {
    return String(value || '').split(',').map(s => s.trim()).filter(Boolean);
  }

  function readSettingsForm() {
    const num = (id, fallback) => {
      const raw = ($('#' + id) || {}).value;
      if (raw === '' || raw == null) return fallback;
      const v = Number(raw);
      return Number.isFinite(v) ? v : fallback;
    };
    const checked = (id) => !!($('#' + id) || {}).checked;
    return {
      debounceSeconds: num('setDebounce', 45),
      snapshotCooldownMinutes: num('setCooldown', 5),
      recentVersionsPerDay: num('setRecentPerDay', 20),
      dailyRetentionDays: num('setRetentionDays', 30),
      maxConcurrentUploads: num('setConcurrency', 2),
      remoteRoot: ($('#setRemoteRoot') || {}).value?.trim() || '/Apps/MegaSyncUnlocked',
      backupExeDll: checked('setBackupExeDll'),
      startMinimized: checked('setStartMinimized'),
      startWithWindows: checked('setStartWithWindows'),
      excludeFolders: splitList(($('#setExcludeFolders') || {}).value),
      excludePatterns: splitList(($('#setExcludePatterns') || {}).value),
      scheduleEnabled: checked('setScheduleEnabled'),
      scheduleStartHour: clamp(Math.round(num('setScheduleStart', 0)), 0, 23),
      scheduleEndHour: clamp(Math.round(num('setScheduleEnd', 0)), 0, 23),
      uploadSpeedLimitKbps: clamp(Math.round(num('setUploadLimit', 0) || 0), 0, 1048576),
      downloadSpeedLimitKbps: clamp(Math.round(num('setDownloadLimit', 0) || 0), 0, 1048576),
      maxUploadSizeMb: clamp(Math.round(num('setMaxUploadMb', 0) || 0), 0, 1048576),
      autoRetryUploads: checked('setAutoRetry')
    };
  }

  function refreshDirty() {
    if (!state.settingsLoaded) return;
    const dirty = JSON.stringify(readSettingsForm()) !== JSON.stringify(state.settingsBaseline);
    if (dirty === state.dirty) { updateDirtyUI(); return; }
    state.dirty = dirty;
    updateDirtyUI();
    notifyDirty(dirty);
  }

  function updateDirtyUI() {
    const btn = $('#btnSaveSettings');
    if (btn) btn.hidden = !state.dirty;
    const note = $('#settingsDirtyNote');
    if (note) note.hidden = !state.dirty;
  }

  function notifyDirty(dirty) {
    post('app.setSettingsDirty', { dirty }).catch(() => { });
  }

  function discardSettings() {
    if (state.settingsBaseline) applySettingsValues(state.settingsBaseline);
    state.dirty = false;
    updateDirtyUI();
    notifyDirty(false);
  }

  async function saveSettings() {
    if (!state.settingsLoaded) return false;
    const btn = $('#btnSaveSettings');
    if (btn) btn.disabled = true;
    try {
      const settings = {
        ...readSettingsForm(),
        paused: !!(state.status && state.status.settings && state.status.settings.paused)
      };
      const status = await post('app.saveSettings', { settings });
      applyStatus(status);
      if (status && status.settings) applySettingsValues(status.settings);
      state.settingsBaseline = readSettingsForm();
      state.dirty = false;
      updateDirtyUI();
      notifyDirty(false);
      toast('Settings saved', 'success');
      return true;
    } catch (e) {
      toast(e.message, 'error');
      return false;
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  function requestTab(tab) {
    if (state.dirty) {
      askUnsaved('Switch settings tab?', 'Save your changes before moving to another settings section.').then((choice) => {
        if (choice === 'cancel') return;
        if (choice === 'save') saveSettings().then(ok => { if (ok) activateTab(tab); });
        if (choice === 'discard') { discardSettings(); activateTab(tab); }
      });
      return;
    }
    activateTab(tab);
  }

  function activateTab(tab) {
    const tabs = $('#settingsTabs');
    if (!tabs) return;
    $$('button', tabs).forEach(x => {
      const on = x.dataset.tab === tab;
      x.classList.toggle('on', on);
      x.setAttribute('aria-selected', on ? 'true' : 'false');
    });
    $$('.pane').forEach(p => {
      const active = p.dataset.pane === tab;
      p.hidden = !active;
      p.classList.remove('anim-fwd');
      if (active) { void p.offsetWidth; p.classList.add('anim-fwd'); }
    });
    placeGlider(tabs);
  }

  function setupTabs() {
    const tabs = $('#settingsTabs');
    if (!tabs) return;
    setupSlidingTabs(tabs, 'button[data-tab]');
    tabs.addEventListener('click', (e) => {
      const b = e.target.closest('button[data-tab]');
      if (!b) return;
      requestTab(b.dataset.tab);
    });
  }


  function askUnsaved(title, text) {
    return new Promise((resolve) => {
      const modal = $('#unsavedModal');
      if (!modal) { resolve('cancel'); return; }
      if (state.unsavedOpen) { resolve('cancel'); return; }
      state.unsavedOpen = true;
      setText($('#unsavedTitle'), title || 'Unsaved changes');
      setText($('#unsavedText'), text || 'You have settings changes that are not saved yet.');
      modal.hidden = false;
      const finish = (choice) => {
        modal.hidden = true;
        state.unsavedOpen = false;
        document.removeEventListener('keydown', esc);
        resolve(choice);
      };
      const save = $('#unsavedSave');
      const discard = $('#unsavedDiscard');
      const cancel = $('#unsavedCancel');
      const esc = (e) => { if (e.key === 'Escape') finish('cancel'); };
      save.onclick = () => finish('save');
      discard.onclick = () => finish('discard');
      cancel.onclick = () => finish('cancel');
      modal.onclick = (e) => { if (e.target === modal) finish('cancel'); };
      document.addEventListener('keydown', esc);
      requestAnimationFrame(() => save.focus());
    });
  }

  // In-app replacement for window.prompt() (not available in WebView2). Resolves to the trimmed
  // text, or null when cancelled.
  function askPrompt({ title, text = '', value = '', placeholder = '', okText = 'OK' } = {}) {
    return new Promise((resolve) => {
      const modal = $('#promptModal');
      if (!modal) { resolve(null); return; }
      const input = $('#promptInput');
      const ok = $('#promptOk');
      const cancel = $('#promptCancel');
      setText($('#promptTitle'), title || 'Enter a value');
      setText($('#promptText'), text);
      input.value = value;
      input.placeholder = placeholder;
      ok.textContent = okText;
      modal.hidden = false;
      const finish = (result) => {
        modal.hidden = true;
        document.removeEventListener('keydown', onKey, true);
        ok.onclick = cancel.onclick = modal.onclick = null;
        resolve(result);
      };
      const onKey = (e) => {
        if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); finish(null); }
        if (e.key === 'Enter') { e.preventDefault(); e.stopPropagation(); finish(input.value.trim() || null); }
      };
      document.addEventListener('keydown', onKey, true);
      ok.onclick = () => finish(input.value.trim() || null);
      cancel.onclick = () => finish(null);
      modal.onclick = (e) => { if (e.target === modal) finish(null); };
      requestAnimationFrame(() => { input.focus(); input.select(); });
    });
  }

  // In-app replacement for window.confirm(): same look as the other dialogs, never a browser popup.
  function askConfirm({ title, text, okText = 'OK', danger = false } = {}) {
    return new Promise((resolve) => {
      const modal = $('#confirmModal');
      if (!modal) { resolve(false); return; }
      setText($('#confirmTitle'), title || 'Are you sure?');
      setText($('#confirmText'), text || '');
      const ok = $('#confirmOk');
      const cancel = $('#confirmCancel');
      ok.textContent = okText;
      ok.className = 'btn ' + (danger ? 'danger' : 'primary');
      modal.hidden = false;
      const finish = (value) => {
        modal.hidden = true;
        document.removeEventListener('keydown', onKey, true);
        ok.onclick = cancel.onclick = modal.onclick = null;
        resolve(value);
      };
      const onKey = (e) => {
        if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); finish(false); }
      };
      document.addEventListener('keydown', onKey, true);
      ok.onclick = () => finish(true);
      cancel.onclick = () => finish(false);
      modal.onclick = (e) => { if (e.target === modal) finish(false); };
      // Destructive actions start on Cancel so a stray Enter can't confirm them.
      requestAnimationFrame(() => (danger ? cancel : ok).focus());
    });
  }

  async function handleCloseRequest() {
    if (!state.dirty) { post('app.confirmClose').catch(() => { }); return; }
    const choice = await askUnsaved('Save changes before closing?', 'Your settings have unsaved changes. Save them before closing the window?');
    if (choice === 'save') {
      if (await saveSettings()) post('app.confirmClose').catch(() => { });
    } else if (choice === 'discard') {
      discardSettings();
      post('app.confirmClose').catch(() => { });
    }
  }


  function upgradeStorage() {
    post('app.openUrl', { url: 'https://mega.io/pricing' }).catch(e => toast(e.message, 'error'));
  }

  const MFA_REQUIRED = 'MFA_REQUIRED:';

  async function login() {
    const email = $('#loginEmail').value.trim();
    const password = $('#loginPassword').value;
    const codeField = $('#loginCodeField');
    const codeInput = $('#loginCode');
    const code = (codeInput && codeInput.value || '').trim();
    if (!email || !password) { toast('Enter email and password.', 'error'); return; }
    if (codeField && !codeField.hidden && !code) {
      toast('Enter the 6-digit code from your authenticator app.', 'error');
      codeInput && codeInput.focus();
      return;
    }
    const btn = $('#btnLogin');
    if (btn.disabled) return;
    btn.disabled = true;
    try {
      applyStatus(await post('app.login', { email, password, code }));
      $('#loginPassword').value = '';
      if (codeInput) codeInput.value = '';
      if (codeField) codeField.hidden = true;
      toast('Signed in to MEGA', 'success');
    } catch (e) {
      const msg = String((e && e.message) || e || '');
      if (msg.startsWith(MFA_REQUIRED)) {
        // Account uses two-factor authentication: reveal the code field and keep the form ready.
        if (codeField) codeField.hidden = false;
        if (codeInput) { codeInput.focus(); if (code) codeInput.select(); }
        toast(msg.slice(MFA_REQUIRED.length), code ? 'error' : 'info');
      } else {
        toast(msg, 'error');
      }
    } finally {
      btn.disabled = false;
    }
  }

  async function loginSession() {
    const session = $('#sessionToken').value.trim();
    const email = $('#sessionEmail').value.trim();
    if (!session) { toast('Paste a session token.', 'error'); return; }
    const btn = $('#btnLoginSession');
    if (btn.disabled) return;
    btn.disabled = true;
    try {
      applyStatus(await post('app.loginSession', { session, email }));
      toast('Signed in with session', 'success');
    } catch (e) {
      toast(e.message, 'error');
    } finally {
      btn.disabled = false;
    }
  }

  async function logout() {
    try {
      state.bin.files = [];
      resetFilesState();
      applyStatus(await post('app.logout'));
      setPage('account');
      toast('Signed out');
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  async function openLogs() {
    try {
      const p = state.logPath || await post('app.getLogPath');
      state.logPath = p;
      const dir = p ? p.replace(/[\\/][^\\/]*$/, '') : null;
      if (dir) await post('app.openPath', { path: dir });
    } catch (e) {
      toast(e.message, 'error');
    }
  }


  async function loadBin() {
    if (!(state.status && state.status.signedIn)) {
      state.bin.files = [];
      renderBin();
      return;
    }
    try {
      const r = await post('app.bin');
      state.bin = { days: r.days ?? 7, files: r.files || [], sort: state.bin.sort };
      const dd = $('#binD');
      if (dd) { dd.value = String(state.bin.days); syncSelects(); }
      renderBin();
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  function fmtDeleted(iso) {
    if (!iso) return '';
    const d = new Date(iso);
    if (isNaN(d.getTime())) return '';
    const m = Math.floor((Date.now() - d.getTime()) / 60000);
    if (m < 1) return 'Just now';
    if (m < 60) return m + (m === 1 ? ' minute ago' : ' minutes ago');
    if (m < 1440) { const h = Math.floor(m / 60); return h + (h === 1 ? ' hour ago' : ' hours ago'); }
    return fmtModified(iso);
  }

  function binDir(f) {
    const p = String(f.path || '').replace(/\\/g, '/');
    const i = p.lastIndexOf('/');
    if (i > 0) return p.slice(0, i);
    return f.root ? shortName(f.root) : '';
  }

  function renderBin() {
    const list = $('#binL');
    if (!list) return;
    const files = state.bin.files.slice();
    const head = $('#binHead');
    if (head) head.hidden = !files.length;
    const all = $('#binAll');
    if (all) all.checked = false;
    if (!files.length) {
      list.replaceChildren(emptyState('trash', 'Recycle bin is empty', 'Files deleted from your local folders will show up here.'));
      setText($('#binMsg'), 'No deleted files');
    } else {
      setText($('#binMsg'), `${files.length} deleted file(s)`);
      const { key, dir } = state.bin.sort;
      const nameOf = (f) => f.name || pathName(f.path);
      files.sort((a, b) => {
        let r = 0;
        if (key === 'del') r = (new Date(a.at || 0)) - (new Date(b.at || 0));
        else if (key === 'size') r = (Number(a.size) || 0) - (Number(b.size) || 0);
        else r = nameOf(a).localeCompare(nameOf(b), undefined, { numeric: true, sensitivity: 'base' });
        return (r || nameOf(a).localeCompare(nameOf(b))) * dir;
      });
      if (head) {
        head.querySelectorAll('button[data-k]').forEach((b) => {
          const on = b.dataset.k === key;
          b.classList.toggle('on', on);
          b.querySelector('i')?.remove();
          const i = document.createElement('i');
          i.innerHTML = on ? (dir > 0 ? '↑' : '↓') : CHEVRON;
          b.appendChild(i);
        });
      }
      list.replaceChildren(...files.map((f) => {
        const row = document.createElement('label');
        row.className = 'xrow brow';
        const nm = nameOf(f);
        const sub = sanitize(binDir(f));
        row.innerHTML = `
          <span class="bin-check"><input type="checkbox" value="${f.id}"></span>
          <div class="x-icon">${fileGlyph(nm)}</div>
          <div class="x-name">
            <span class="x-title" title="${esc(sanitize(f.path))}">${esc(nm)}</span>
            ${sub ? `<span class="x-sub" title="${esc(sub)}">${esc(sub)}</span>` : ''}
          </div>
          <div class="x-mod">${esc(fmtDeleted(f.at))}</div>
          <div class="x-size">${esc(fmtBytes(f.size))}</div>`;
        row.querySelector('input').addEventListener('change', updateBinBar);
        return row;
      }));
    }
    resetPurge();
    updateBinBar();
  }

  const binIds = () => $$('#binL .brow input:checked').map(x => Number(x.value));

  function updateBinBar() {
    const n = binIds().length;
    if ($('#binR')) $('#binR').hidden = n === 0;
    if ($('#binP')) $('#binP').hidden = n === 0;
  }

  function resetPurge() {
    state.binArmed = false;
    clearTimeout(state.binTimer);
    const b = $('#binP');
    if (b) b.innerHTML = '<span class="glyph">&#xE74D;</span><span>Delete permanently</span>';
  }

  async function runBin(type) {
    const ids = binIds();
    if (!ids.length) return;
    try {
      setText($('#binMsg'), 'Working…');
      await post(type, { ids });
      toast(type === 'app.binRestore' ? 'Files restored' : 'Files deleted', 'success');
      await loadBin();
      await refreshStatus();
    } catch (e) {
      toast(e.message, 'error');
      await loadBin();
    }
  }


  function applyUpdateState(r) {
    state.update = r || { available: false };
    const btn = $('#btnUpdate');
    if (!btn) return;
    btn.hidden = !state.update.available;
    btn.classList.toggle('has-update', !!state.update.available);
    const label = state.update.available
      ? `Update to ${state.update.version}`
      : (state.update.error || 'Check for updates');
    btn.title = label;
    btn.setAttribute('aria-label', label);
  }

  async function checkUpdates(manual, force = false) {
    const btn = $('#btnUpdate');
    if (btn && !btn.hidden) btn.classList.add('busy');
    try {
      const r = await post('app.checkUpdate', { force: !!force });
      applyUpdateState(r);
      if (manual) {
        if (state.update.error) toast(state.update.error);
        else if (!state.update.available) toast('You are up to date', 'success');
      }
    } catch (e) {
      if (manual) toast(e.message, 'error');
    } finally {
      if (btn) btn.classList.remove('busy');
    }
  }

  async function applyUpdate() {
    try {
      if (!state.update || !state.update.available) {
        await checkUpdates(true, true);
        if (!state.update || !state.update.available) return;
      }
      await post('app.applyUpdate');
    } catch (e) {
      toast(e.message, 'error');
    }
  }


  function attachDatePicker(input) {
    if (!input) return null;
    input.hidden = true;
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'input date-btn';
    input.after(button);

    let cal = null;
    let selected = new Date();
    let view = new Date();
    const pad = n => String(n).padStart(2, '0');

    const commit = (d) => {
      input.value = `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
      button.textContent = d.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
      input.dispatchEvent(new Event('input', { bubbles: true }));
      input.dispatchEvent(new Event('change', { bubbles: true }));
    };

    const close = () => { if (cal) { cal.remove(); cal = null; } };

    const place = () => {
      if (!cal) return;
      const r = button.getBoundingClientRect();
      const w = cal.offsetWidth || 268;
      const h = cal.offsetHeight || 320;
      cal.style.left = clamp(r.left, 8, window.innerWidth - w - 8) + 'px';
      let top = r.bottom + 6;
      if (top + h > window.innerHeight - 8) top = Math.max(8, r.top - h - 6);
      cal.style.top = top + 'px';
    };

    const draw = () => {
      if (!cal) return;
      cal.replaceChildren();

      const head = document.createElement('div');
      head.className = 'h';
      const month = (delta) => {
        view = new Date(view.getFullYear(), view.getMonth() + delta, 1);
        draw();
      };
      const prev = document.createElement('button');
      prev.type = 'button';
      prev.textContent = '‹';
      prev.addEventListener('click', () => month(-1));
      const label = document.createElement('b');
      label.textContent = view.toLocaleString(undefined, { month: 'long', year: 'numeric' });
      const next = document.createElement('button');
      next.type = 'button';
      next.textContent = '›';
      next.addEventListener('click', () => month(1));
      head.append(prev, label, next);

      const grid = document.createElement('div');
      grid.className = 'g';
      'SMTWTFS'.split('').forEach(ch => {
        const s = document.createElement('small');
        s.textContent = ch;
        grid.appendChild(s);
      });
      const first = new Date(view.getFullYear(), view.getMonth(), 1).getDay();
      const days = new Date(view.getFullYear(), view.getMonth() + 1, 0).getDate();
      for (let i = 0; i < first; i++) grid.appendChild(document.createElement('span'));
      for (let day = 1; day <= days; day++) {
        const b = document.createElement('button');
        b.type = 'button';
        b.textContent = String(day);
        const isSelected = selected.getFullYear() === view.getFullYear()
          && selected.getMonth() === view.getMonth()
          && selected.getDate() === day;
        b.className = isSelected ? 'on' : '';
        b.addEventListener('click', () => {
          selected = new Date(view.getFullYear(), view.getMonth(), day, selected.getHours(), selected.getMinutes());
          commit(selected);
          draw();
        });
        grid.appendChild(b);
      }

      const time = document.createElement('div');
      time.className = 't';
      const hours = document.createElement('input');
      hours.type = 'number';
      hours.min = 0;
      hours.max = 23;
      hours.value = pad(selected.getHours());
      const minutes = document.createElement('input');
      minutes.type = 'number';
      minutes.min = 0;
      minutes.max = 59;
      minutes.value = pad(selected.getMinutes());
      const applyTime = () => {
        selected.setHours(clamp(Number(hours.value) || 0, 0, 23));
        selected.setMinutes(clamp(Number(minutes.value) || 0, 0, 59));
        commit(selected);
        draw();
      };
      hours.addEventListener('change', applyTime);
      minutes.addEventListener('change', applyTime);
      const colon = document.createElement('span');
      colon.textContent = ':';
      time.append(hours, colon, minutes);

      const foot = document.createElement('div');
      foot.className = 'f';
      const now = document.createElement('button');
      now.type = 'button';
      now.textContent = 'Now';
      now.addEventListener('click', () => {
        selected = new Date();
        view = new Date(selected.getFullYear(), selected.getMonth(), 1);
        commit(selected);
        draw();
      });
      const done = document.createElement('button');
      done.type = 'button';
      done.className = 'primary';
      done.textContent = 'Done';
      done.addEventListener('click', close);
      foot.append(now, done);

      cal.append(head, grid, time, foot);
      requestAnimationFrame(place);
    };

    button.addEventListener('click', (e) => {
      e.stopPropagation();
      if (cal) { close(); return; }
      selected = new Date(input.value || Date.now());
      if (isNaN(selected.getTime())) selected = new Date();
      view = new Date(selected.getFullYear(), selected.getMonth(), 1);
      cal = document.createElement('div');
      cal.className = 'cal';
      cal.addEventListener('click', ev => ev.stopPropagation());
      document.body.appendChild(cal);
      draw();
    });

    document.addEventListener('click', close);
    document.addEventListener('keydown', (e) => { if (e.key === 'Escape') close(); });
    window.addEventListener('resize', place);
    document.addEventListener('scroll', place, true);

    const set = (d) => {
      const next = new Date(d);
      if (isNaN(next.getTime())) return;
      selected = next;
      view = new Date(selected.getFullYear(), selected.getMonth(), 1);
      commit(selected);
      if (cal) draw();
    };

    commit(new Date());
    return { set, close, button };
  }


  function setupDropdowns() {
    $$('select').forEach(select => {
      if (select.dataset.dd) return;
      select.dataset.dd = '1';
      select.hidden = true;

      const wrap = document.createElement('div');
      wrap.className = 'dd';
      const button = document.createElement('button');
      button.type = 'button';
      const menu = document.createElement('ul');
      menu.className = 'dd-menu';
      let open = false;

      const sync = () => {
        const opt = select.selectedOptions[0];
        button.textContent = (opt ? opt.text : 'Select') + ' ▾';
        button.classList.toggle('empty', !select.value);
      };
      const closeMenu = () => { if (open) { menu.remove(); open = false; } };
      const place = () => {
        if (!open) return;
        const r = button.getBoundingClientRect();
        const w = Math.max(r.width, menu.offsetWidth || 0);
        menu.style.width = w + 'px';
        menu.style.left = clamp(r.left, 8, window.innerWidth - w - 8) + 'px';
        const h = menu.offsetHeight || 0;
        let top = r.bottom + 4;
        if (top + h > window.innerHeight - 8) top = Math.max(8, r.top - h - 4);
        menu.style.top = top + 'px';
      };

      button.addEventListener('click', (e) => {
        e.stopPropagation();
        if (open) { closeMenu(); return; }
        menu.replaceChildren(...Array.from(select.options).map(opt => {
          const li = document.createElement('li');
          li.textContent = opt.text;
          if (!opt.value) li.classList.add('empty');
          if (opt.selected) li.classList.add('on');
          li.addEventListener('click', (ev) => {
            ev.stopPropagation();
            select.value = opt.value;
            select.dispatchEvent(new Event('change', { bubbles: true }));
            sync();
            closeMenu();
          });
          return li;
        }));
        document.body.appendChild(menu);
        open = true;
        place();
        requestAnimationFrame(place);
      });

      select.addEventListener('dd-sync', sync);
      select.addEventListener('change', sync);
      document.addEventListener('click', closeMenu);
      window.addEventListener('resize', place);
      document.addEventListener('scroll', place, true);

      select.after(wrap);
      wrap.appendChild(button);
      sync();
    });
  }

  function syncSelects() {
    $$('select').forEach(s => s.dispatchEvent(new Event('dd-sync')));
  }


  function setupSlidingTabs(container, selector) {
    if (!container) return;
    if (!container.querySelector('.tabs-glider')) {
      const glider = document.createElement('span');
      glider.className = 'tabs-glider';
      container.prepend(glider);
    }
    container.dataset.gliderSelector = selector;
    requestAnimationFrame(() => placeGlider(container));
    window.addEventListener('resize', () => placeGlider(container));
  }

  function placeGlider(container) {
    if (!container) return;
    const glider = container.querySelector('.tabs-glider');
    const selector = container.dataset.gliderSelector || 'button.on';
    const active = container.querySelector(selector + '.on') || container.querySelector('button.on');
    if (!glider || !active) return;
    glider.style.width = active.offsetWidth + 'px';
    glider.style.height = active.offsetHeight + 'px';
    glider.style.transform = `translate(${active.offsetLeft}px, ${active.offsetTop}px)`;
    glider.classList.add('ready');
  }

  function placeVisibleGliders() {
    const dash = $('#dashTabs');
    const settings = $('#settingsTabs');
    const tx = $('#txTabs');
    if (tx && state.page === 'transfers') placeGlider(tx);
    if (dash && state.page === 'dashboard') placeGlider(dash);
    if (settings && state.page === 'settings') placeGlider(settings);
    moveNavGlider();
  }


  function setupAccountPill() {
    const pill = $('#accountPill');
    if (!pill) return;
    let pop = null;
    const close = () => { if (pop) { pop.remove(); pop = null; } };

    const item = (icon, label, fn, cls = '') => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = cls;
      b.innerHTML = `<span class="glyph">${window.ic ? window.ic(icon) : ''}</span><span>${label}</span>`;
      b.addEventListener('click', (e) => { e.stopPropagation(); close(); fn(); });
      return b;
    };

    pill.addEventListener('click', (e) => {
      e.stopPropagation();
      if (pop) { close(); return; }
      pop = document.createElement('div');
      pop.className = 'pop';
      pop.addEventListener('click', ev => ev.stopPropagation());

      const s = state.status;
      const signed = !!(s && s.signedIn);
      const paused = !!(s && s.settings && s.settings.paused);
      if (signed) {
        pop.append(
          item(paused ? 'play' : 'pause', paused ? 'Resume sync' : 'Pause sync', () => $('#btnPauseResume').click()),
          item('transfer', 'Upgrade storage', upgradeStorage),
          item('refresh', 'Check for updates', () => checkUpdates(true, true)),
          item('signout', 'Sign out', () => $('#btnLogout').click(), 'danger')
        );
      } else {
        pop.append(item('signin', 'Sign in to MEGA', () => requestPage('account')));
      }
      // Rendered on the page (not inside the pill) so the sidebar can neither size nor clip it.
      document.body.appendChild(pop);
      const r = pill.getBoundingClientRect();
      const collapsed = !!($('.shell') && $('.shell').classList.contains('side-collapsed'));
      if (collapsed) {
        // Icon rail: open to the right of it, bottom-aligned with the pill.
        pop.style.left = Math.round(r.right + 10) + 'px';
        pop.style.bottom = Math.max(8, Math.round(window.innerHeight - r.bottom)) + 'px';
      } else {
        // Expanded: sit directly above the pill, as wide as it is.
        pop.style.left = Math.round(r.left) + 'px';
        pop.style.minWidth = Math.round(r.width) + 'px';
        pop.style.bottom = Math.round(window.innerHeight - r.top + 8) + 'px';
      }
    });

    document.addEventListener('click', close);
    document.addEventListener('keydown', (e) => { if (e.key === 'Escape') close(); });
    window.addEventListener('resize', close);
  }


  function wire() {
    $$('.nav-item').forEach(b => b.addEventListener('click', () => requestPage(b.dataset.page)));

    on('#winMin', 'click', () => post('window.minimize').catch(() => { }));
    on('#winMax', 'click', () => post('window.maximize').catch(() => { }));
    on('#winClose', 'click', () => post('window.close').catch(() => { }));

    on('#titlebar', 'mousedown', (e) => {
      if (e.button !== 0 || e.target.closest('button')) return;
      post('window.drag').catch(() => { });
    });
    on('#titlebar', 'dblclick', (e) => {
      if (e.target.closest('button')) return;
      post('window.maximize').catch(() => { });
    });

    onEvent('window.state', (d) => {
      state.maximized = !!(d && d.maximized);
      if ($('#winMaxGlyph')) $('#winMaxGlyph').textContent = state.maximized ? '\uE923' : '\uE922';
      if ($('#winMax')) $('#winMax').title = state.maximized ? 'Restore' : 'Maximize';
    });
    // Global status events are sanitized for the tray popup; only the host-targeted event has the
    // full account payload needed by the main window.
    onEvent('status', (s) => { if (s && s.hostTarget === 'main') applyStatus(s); });
    onEvent('update.state', (r) => applyUpdateState(r));
    onEvent('navigate', async (d) => {
      if (!d) return;
      if (d.action === 'sessionExpired') { state.sessionNoticed = true; showSessionExpired(state.status); return; }
      if (d.page) await requestPage(d.page);
      if (d.action === 'addFolder') addFolderFlow();
    });
    on('#btnScanTransfers', 'click', () => post('app.scanNow').then((st) => { applyStatus(st); toast('Scan started', 'success'); }).catch(e => toast(e.message, 'error')));

    on('#btnExportDb', 'click', exportDbFlow);
    on('#btnImportDb', 'click', importDbFlow);
    on('#btnImportDbAccount', 'click', importDbFlow);
    onEvent('toast', (d) => { if (d && d.message) toast(d.message, d.kind || 'info', 8000); });
    on('#btnAddFolderTop', 'click', addFolderFlow);
    on('#btnAddFolderFiles', 'click', addFolderFlow);
    const sideButtonStamp = { 3: 0, 4: 0 };
    const handleSideButton = (dir) => {
      if (!dir) return;
      sideButtonStamp[dir < 0 ? 3 : 4] = Date.now() + 350;
      const modal = $('#versionsModal');
      if (modal && !modal.hidden) { if (dir < 0) closeVersions(); return; }
      closeFolderMenu();
      filesHistoryGo(dir);
    };
    document.addEventListener('mouseup', (e) => {
      if (e.button !== 3 && e.button !== 4) return;
      if (Date.now() < sideButtonStamp[e.button]) return;
      e.preventDefault();
      handleSideButton(e.button === 3 ? -1 : 1);
    });
    onEvent('nav.history', (d) => {
      const dir = Number(d && d.dir) || 0;
      if (!dir) return;
      handleSideButton(dir);
      sideButtonStamp[3] = sideButtonStamp[4] = Date.now() + 350;
    });
    on('#btnSessionSignIn', 'click', () => requestPage('account'));
    on('#binHead', 'click', (e) => {
      const b = e.target.closest('button[data-k]');
      if (!b) return;
      const k = b.dataset.k, cur = state.bin.sort;
      state.bin.sort = cur.key === k ? { key: k, dir: -cur.dir } : { key: k, dir: k === 'name' ? 1 : -1 };
      renderBin();
    });
    on('#binAll', 'change', (e) => {
      $$('#binL .brow input').forEach(x => { x.checked = e.target.checked; });
      updateBinBar();
    });
    on('#filesBack', 'click', () => {
      const fs = state.files;
      if (fs.folderId == null) return;
      const parent = fs.crumbs.length - 2;
      if (parent <= 0) resetFilesRoot();
      else goCrumb(parent);
    });
    on('#btnScanFiles', 'click', async () => {
      const btn = $('#btnScanFiles');
      if (btn) btn.disabled = true;
      try {
        applyStatus(await post('app.scanNow'));
        toast('Scan started', 'success');
      } catch (e) {
        toast(e.message, 'error');
      } finally {
        if (btn) btn.disabled = false;
      }
    });
    on('#btnScanNow', 'click', async () => {
      const btn = $('#btnScanNow');
      btn.disabled = true;
      try {
        applyStatus(await post('app.scanNow'));
        toast('Scan started', 'success');
      } catch (e) {
        toast(e.message, 'error');
      } finally {
        btn.disabled = false;
      }
    });
    on('#btnPauseResume', 'click', async () => {
      try {
        const paused = !!(state.status && state.status.settings && state.status.settings.paused);
        applyStatus(await post(paused ? 'app.resume' : 'app.pause'));
      } catch (e) {
        toast(e.message, 'error');
      }
    });

    const settingsPage = $('#page-settings');
    if (settingsPage) {
      settingsPage.addEventListener('input', refreshDirty);
      settingsPage.addEventListener('change', refreshDirty);
    }
    on('#btnSaveSettings', 'click', saveSettings);

    on('#viewList', 'click', () => setFilesView('list', true));
    on('#viewGrid', 'click', () => setFilesView('grid', true));
    setFilesView(state.files.view, false);
    on('#btnLogin', 'click', login);
    on('#btnLoginSession', 'click', loginSession);

    // Show/hide password. mousedown is cancelled so the input keeps focus and its caret.
    const revealBtn = $('#btnRevealPw');
    if (revealBtn) {
      revealBtn.addEventListener('mousedown', (e) => e.preventDefault());
      revealBtn.addEventListener('click', () => {
        const input = $('#loginPassword');
        const show = input.type === 'password';
        input.type = show ? 'text' : 'password';
        revealBtn.title = revealBtn.ariaLabel = show ? 'Hide password' : 'Show password';
        revealBtn.firstElementChild.innerHTML = show ? '&#xED1A;' : '&#xE7B3;';
        input.focus();
        const end = input.value.length;
        input.setSelectionRange(end, end);
      });
    }

    // Enter submits the sign-in form that is showing (Shift+Enter still adds a newline in the token box).
    const submitOnEnter = (sel, handler, needsShiftCheck) => {
      const el = $(sel);
      if (!el) return;
      el.addEventListener('keydown', (e) => {
        if (e.key !== 'Enter' || e.isComposing) return;
        if (needsShiftCheck && e.shiftKey) return;
        e.preventDefault();
        handler();
      });
    };
    submitOnEnter('#loginPassword', login);
    submitOnEnter('#loginCode', login);
    submitOnEnter('#loginEmail', () => {
      if ($('#loginPassword').value) login(); else $('#loginPassword').focus();
    });
    submitOnEnter('#sessionToken', loginSession, true);
    submitOnEnter('#sessionEmail', () => {
      if ($('#sessionToken').value.trim()) loginSession(); else $('#sessionToken').focus();
    });
    on('#btnLogout', 'click', logout);
    on('#btnUpgrade', 'click', upgradeStorage);
    on('#btnUpgradeBanner', 'click', upgradeStorage);
    on('#btnDismissBanner', 'click', () => { state.bannerHidden = true; $('#storageBanner').hidden = true; });
    on('#btnOpenLogs', 'click', openLogs);

    on('#btnUpdate', 'click', () => {
      if (state.update && state.update.available) applyUpdate();
      else checkUpdates(true, true);
    });

    on('#binD', 'change', async () => {
      try { await post('app.binDays', { days: Number($('#binD').value) }); }
      catch (e) { toast(e.message, 'error'); }
    });
    on('#binR', 'click', () => runBin('app.binRestore'));
    on('#binP', 'click', () => {
      if (!binIds().length) return;
      if (!state.binArmed) {
        state.binArmed = true;
        $('#binP').innerHTML = '<span class="glyph">&#xE74D;</span><span>Click again to delete</span>';
        clearTimeout(state.binTimer);
        state.binTimer = setTimeout(resetPurge, 3500);
        return;
      }
      resetPurge();
      runBin('app.binPurge');
    });

    $$('#signinSeg button').forEach(b => b.addEventListener('click', () => {
      $$('#signinSeg button').forEach(x => x.classList.toggle('on', x === b));
      const email = b.dataset.form === 'email';
      if ($('#formEmail')) $('#formEmail').hidden = !email;
      if ($('#formToken')) $('#formToken').hidden = email;
    }));

    document.addEventListener('click', closeFolderMenu);
    document.addEventListener('keydown', (e) => { if (e.key === 'Escape') closeFolderMenu(); });
    window.addEventListener('resize', closeFolderMenu);
    document.addEventListener('scroll', closeFolderMenu, true);
    window.addEventListener('resize', placeVisibleGliders);

    initSearch();
    document.addEventListener('keydown', (e) => {
      if (e.key !== 'Escape') return;
      const input = $('#filesSearch');
      if (state.search.active || (input && input === document.activeElement)) {
        clearSearch();
        if (input) input.blur();
      }
    });
  }


  async function init() {
    setupNavGlider();
    setupSidebarToggle();
    wire();
    setupTabs();
    setupDashTabs();
    setupTxTabs();
    setupDropdowns();
    setupDetailsModal();
    setupVersionModal();
    setupAccountPill();
    window.__confirmUnsavedClose = () => { handleCloseRequest(); };
    await refreshStatus();
    showImportNotice();
    try {
      state.logPath = await post('app.getLogPath');
      setText($('#acctLog'), state.logPath || '-');
    } catch { }
    checkUpdates(false);
    requestAnimationFrame(placeVisibleGliders);
    setInterval(refreshStatus, 5000);
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();