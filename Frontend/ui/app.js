(() => {
  const host = window.chrome && window.chrome.webview ? window.chrome.webview : null;
  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => Array.from(r.querySelectorAll(s));

  const state = {
    status: null,
    selectedFolderId: null,
    selectedFileId: null,
    maximized: false,
    logPath: null
  };

  function post(type, payload = {}) {
    if (!host) return Promise.reject(new Error('WebView2 host not available'));
    const id = 'm_' + Math.random().toString(36).slice(2) + Date.now().toString(36);
    return new Promise((resolve, reject) => {
      const handler = (ev) => {
        const msg = ev.data;
        if (!msg || msg.id !== id) return;
        host.removeEventListener('message', handler);
        if (msg.ok) resolve(msg.result);
        else reject(new Error(msg.error || 'Unknown error'));
      };
      host.addEventListener('message', handler);
      host.postMessage({ id, type, ...payload });
      setTimeout(() => {
        try { host.removeEventListener('message', handler); } catch {}
        reject(new Error('Request timed out'));
      }, 30000);
    });
  }

  function onEvent(type, fn) {
    if (!host) return;
    host.addEventListener('message', (ev) => {
      const msg = ev.data;
      if (msg && msg.kind === 'event' && msg.type === type) fn(msg.data);
    });
  }

  function toast(message, kind = 'info') {
    const wrap = $('#toastWrap');
    const el = document.createElement('div');
    el.className = `toast ${kind}`;
    el.textContent = message;
    wrap.appendChild(el);
    setTimeout(() => {
      el.style.opacity = '0';
      el.style.transition = 'opacity 180ms ease';
      setTimeout(() => el.remove(), 200);
    }, 3200);
  }

  function fmtBytes(n) {
    n = Number(n || 0);
    if (n < 1024) return n + ' B';
    const units = ['KB', 'MB', 'GB', 'TB'];
    let u = -1;
    let v = n;
    do { v /= 1024; u++; } while (v >= 1024 && u < units.length - 1);
    return v.toFixed(v >= 10 ? 1 : 2) + ' ' + units[u];
  }

  function fmtDate(iso) {
    if (!iso) return 'never';
    const d = new Date(iso);
    if (isNaN(d.getTime())) return iso;
    return d.toLocaleString();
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

  function setPage(name) {
    $$('.nav-item').forEach(b => b.classList.toggle('active', b.dataset.page === name));
    $$('.page').forEach(p => p.classList.toggle('active', p.id === 'page-' + name));
    if (name === 'files') refreshFilesPage();
  }

  function applyStatus(s) {
    state.status = s;
    if (!s) return;
    $('#titleStatus').textContent = s.statusText || 'Idle';
    $('#statStatus').textContent = s.statusText || 'Idle';
    $('#statLastSync').textContent = 'Last sync: ' + (s.lastSyncUtc ? relTime(s.lastSyncUtc) : 'never');
    $('#statFolders').textContent = String((s.folders || []).length);
    $('#statPending').textContent = String(s.pendingCount || 0);
    $('#pauseLabel').textContent = s.settings?.paused ? 'Resume' : 'Pause';
    $('#pauseGlyph').textContent = s.settings?.paused ? '\uE768' : '\uE769';

    const signed = !!s.signedIn;
    $('#accountLabel').textContent = signed ? (s.accountEmail || 'Signed in') : 'Not signed in';
    $('#accountDot').className = 'dot ' + (signed ? (s.status === 3 ? 'dot-err' : s.status === 1 ? 'dot-sync' : 'dot-on') : 'dot-off');
    $('#acctSignedIn').textContent = signed ? 'Yes' : 'No';
    $('#acctEmail').textContent = s.accountEmail || '-';
    $('#acctRemote').textContent = s.settings?.remoteRoot || '/Apps/MegaSyncVault';

    renderFolders(s.folders || []);
    renderActivity(s.recent || []);
    fillFolderSelects(s.folders || []);
    if (s.settings) fillSettings(s.settings);
  }

  function renderFolders(folders) {
    const list = $('#folderList');
    const empty = $('#foldersEmpty');
    list.innerHTML = '';
    if (!folders.length) {
      list.appendChild(empty);
      empty.style.display = 'block';
      return;
    }
    empty.style.display = 'none';
    folders.forEach(f => {
      const row = document.createElement('div');
      row.className = 'folder-row';
      row.innerHTML = `
        <div class="folder-icon"><span class="glyph">&#xE8B7;</span></div>
        <div class="folder-info">
          <div class="folder-path" title="${esc(f.localPath)}">${esc(f.localPath)}</div>
          <div class="folder-meta">Remote: ${esc(f.remoteRoot || '')} · ${f.enabled ? 'Enabled' : 'Disabled'}</div>
        </div>
        <div class="folder-actions">
          <button class="icon-btn" data-act="open" title="Open folder"><span class="glyph">&#xE838;</span></button>
          <button class="icon-btn danger" data-act="remove" title="Remove from watch list"><span class="glyph">&#xE74D;</span></button>
        </div>`;
      row.querySelector('[data-act="open"]').addEventListener('click', () => post('app.openPath', { path: f.localPath }).catch(e => toast(e.message, 'error')));
      row.querySelector('[data-act="remove"]').addEventListener('click', async () => {
        if (!confirm('Remove this folder from the watch list? Existing MEGA backups will be kept.')) return;
        try {
          applyStatus(await post('app.removeFolder', { id: f.id }));
          toast('Folder removed');
        } catch (e) {
          toast(e.message, 'error');
        }
      });
      list.appendChild(row);
    });
  }

  function renderActivity(items) {
    const list = $('#activityList');
    const empty = $('#activityEmpty');
    list.innerHTML = '';
    if (!items.length) {
      list.appendChild(empty);
      empty.style.display = 'block';
      return;
    }
    empty.style.display = 'none';
    items.forEach(it => {
      const row = document.createElement('div');
      row.className = 'activity-item';
      const level = (it.level || 'info').toLowerCase();
      row.innerHTML = `
        <div class="activity-dot ${level}"></div>
        <div class="activity-main">
          <div class="activity-msg">${esc(it.message)}</div>
          <div class="activity-meta">${esc(relTime(it.timeUtc))}${it.path ? ' · ' + esc(it.path) : ''}</div>
        </div>`;
      list.appendChild(row);
    });
  }

  function fillFolderSelects(folders) {
    const sel = $('#fileFolderSelect');
    const rew = $('#rewindFolderSelect');
    const prev = state.selectedFolderId;
    const makeOpts = (el) => {
      el.innerHTML = '';
      if (!folders.length) {
        const o = document.createElement('option');
        o.value = '';
        o.textContent = 'No watched folders';
        el.appendChild(o);
        return;
      }
      folders.forEach(f => {
        const o = document.createElement('option');
        o.value = String(f.id);
        o.textContent = f.localPath;
        el.appendChild(o);
      });
    };
    makeOpts(sel);
    makeOpts(rew);
    if (folders.length) {
      const found = folders.find(f => f.id === prev) || folders[0];
      state.selectedFolderId = found.id;
      sel.value = String(found.id);
      rew.value = String(found.id);
    } else {
      state.selectedFolderId = null;
    }
  }

  function fillSettings(s) {
    $('#setDebounce').value = s.debounceSeconds ?? 45;
    $('#setCooldown').value = s.snapshotCooldownMinutes ?? 5;
    $('#setRecentPerDay').value = s.recentVersionsPerDay ?? 20;
    $('#setRetentionDays').value = s.dailyRetentionDays ?? 30;
    $('#setConcurrency').value = s.maxConcurrentUploads ?? 2;
    $('#setRemoteRoot').value = s.remoteRoot ?? '/Apps/MegaSyncVault';
    $('#setBackupExeDll').checked = !!s.backupExeDll;
    $('#setStartMinimized').checked = !!s.startMinimized;
    $('#setStartWithWindows').checked = !!s.startWithWindows;
    $('#setExcludeFolders').value = (s.excludeFolders || []).join(', ');
    $('#setExcludePatterns').value = (s.excludePatterns || []).join(', ');
  }

  async function refreshStatus() {
    try {
      applyStatus(await post('app.getStatus'));
    } catch (e) {
      console.error(e);
    }
  }

  async function addFolderFlow() {
    try {
      const picked = await post('app.pickFolder');
      if (!picked) return;
      applyStatus(await post('app.addFolder', { path: picked }));
      toast('Folder added');
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  async function refreshFilesPage() {
    const folderId = Number($('#fileFolderSelect').value || state.selectedFolderId || 0);
    if (!folderId) {
      renderFiles([]);
      renderVersions([]);
      return;
    }
    state.selectedFolderId = folderId;
    try {
      const files = await post('app.listFiles', { folderId });
      renderFiles(files || []);
      if (state.selectedFileId) {
        const exists = (files || []).some(f => f.id === state.selectedFileId);
        if (exists) await loadVersions(state.selectedFileId);
        else {
          state.selectedFileId = null;
          renderVersions([]);
        }
      } else {
        renderVersions([]);
      }
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  function renderFiles(files) {
    const list = $('#fileList');
    const empty = $('#filesEmpty');
    list.innerHTML = '';
    if (!files.length) {
      list.appendChild(empty);
      empty.style.display = 'block';
      return;
    }
    empty.style.display = 'none';
    files.forEach(f => {
      const row = document.createElement('div');
      row.className = 'file-row' + (f.id === state.selectedFileId ? ' selected' : '');
      const badge = f.deletedLocal
        ? '<span class="badge warn">deleted locally</span>'
        : f.state === 'Synced'
          ? '<span class="badge ok">synced</span>'
          : f.state === 'Error'
            ? '<span class="badge err">error</span>'
            : '<span class="badge">' + esc(f.state) + '</span>';
      row.innerHTML = `
        <div class="row-main">
          <div class="row-title" title="${esc(f.relPath)}">${esc(f.relPath)}</div>
          <div class="row-sub">${fmtBytes(f.size)} · ${f.versionCount} version(s) · last snapshot ${esc(relTime(f.lastSnapshotUtc))}</div>
        </div>
        ${badge}
        <div class="folder-actions">
          <button class="icon-btn" data-act="snapshot" title="Snapshot now"><span class="glyph">&#xE898;</span></button>
        </div>`;
      row.querySelector('[data-act="snapshot"]').addEventListener('click', async (e) => {
        e.stopPropagation();
        try {
          await post('app.snapshotNow', { fileId: f.id });
          toast('Snapshot created/queued');
          await refreshStatus();
          await refreshFilesPage();
        } catch (err) {
          toast(err.message, 'error');
        }
      });
      row.addEventListener('click', () => {
        state.selectedFileId = f.id;
        $$('.file-row', list).forEach(r => r.classList.remove('selected'));
        row.classList.add('selected');
        loadVersions(f.id).catch(e => toast(e.message, 'error'));
      });
      list.appendChild(row);
    });
  }

  async function loadVersions(fileId) {
    const versions = await post('app.listVersions', { fileId });
    renderVersions(versions || []);
  }

  function renderVersions(versions) {
    const list = $('#versionList');
    const empty = $('#versionsEmpty');
    const sub = $('#versionsSub');
    list.innerHTML = '';
    if (!state.selectedFileId) {
      sub.textContent = 'Select a file to see its versions.';
      list.appendChild(empty);
      empty.style.display = 'block';
      return;
    }
    sub.textContent = versions.length ? `${versions.length} version(s)` : 'No versions yet for this file.';
    if (!versions.length) {
      list.appendChild(empty);
      empty.style.display = 'block';
      const t = empty.querySelector('.empty-title');
      const x = empty.querySelector('.empty-text');
      if (t) t.textContent = 'No versions yet';
      if (x) x.textContent = 'Snapshots will appear here after the file is backed up.';
      return;
    }
    empty.style.display = 'none';
    versions.forEach(v => {
      const row = document.createElement('div');
      row.className = 'version-row';
      const reason = v.isDailyCheckpoint ? `${esc(v.reason)} · daily checkpoint` : esc(v.reason || 'snapshot');
      row.innerHTML = `
        <div class="row-main">
          <div class="row-title">${esc(fmtDate(v.createdUtc))}</div>
          <div class="row-sub">${reason} · ${fmtBytes(v.size)} · ${esc((v.hash || '').slice(0, 12))}</div>
        </div>
        <div class="folder-actions">
          <button class="btn subtle" data-act="restore"><span class="glyph">&#xE777;</span><span>Restore</span></button>
        </div>`;
      row.querySelector('[data-act="restore"]').addEventListener('click', async (e) => {
        e.stopPropagation();
        try {
          const res = await post('app.restoreVersion', { versionId: v.id, destinationPath: null });
          if (res && res.cancelled) return;
          toast('Version restored to ' + (res.path || 'selected location'), 'success');
        } catch (err) {
          toast(err.message, 'error');
        }
      });
      list.appendChild(row);
    });
  }

  async function saveSettings() {
    try {
      const settings = {
        debounceSeconds: Number($('#setDebounce').value || 45),
        snapshotCooldownMinutes: Number($('#setCooldown').value || 5),
        recentVersionsPerDay: Number($('#setRecentPerDay').value || 20),
        dailyRetentionDays: Number($('#setRetentionDays').value || 30),
        maxConcurrentUploads: Number($('#setConcurrency').value || 2),
        remoteRoot: $('#setRemoteRoot').value.trim() || '/Apps/MegaSyncVault',
        backupExeDll: $('#setBackupExeDll').checked,
        startMinimized: $('#setStartMinimized').checked,
        startWithWindows: $('#setStartWithWindows').checked,
        excludeFolders: $('#setExcludeFolders').value.split(',').map(s => s.trim()).filter(Boolean),
        excludePatterns: $('#setExcludePatterns').value.split(',').map(s => s.trim()).filter(Boolean),
        paused: !!(state.status && state.status.settings && state.status.settings.paused)
      };
      applyStatus(await post('app.saveSettings', { settings }));
      toast('Settings saved', 'success');
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  async function login() {
    const email = $('#loginEmail').value.trim();
    const password = $('#loginPassword').value;
    if (!email || !password) {
      toast('Enter email and password.', 'error');
      return;
    }
    const btn = $('#btnLogin');
    btn.disabled = true;
    try {
      applyStatus(await post('app.login', { email, password }));
      $('#loginPassword').value = '';
      toast('Signed in to MEGA', 'success');
    } catch (e) {
      toast(e.message, 'error');
    } finally {
      btn.disabled = false;
    }
  }

  async function loginSession() {
    const session = $('#sessionToken').value.trim();
    const email = $('#sessionEmail').value.trim();
    if (!session) {
      toast('Paste a session token.', 'error');
      return;
    }
    const btn = $('#btnLoginSession');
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
      applyStatus(await post('app.logout'));
      toast('Signed out');
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  async function rewind() {
    const folderId = Number($('#rewindFolderSelect').value || 0);
    const dt = $('#rewindDate').value;
    if (!folderId) { toast('Select a folder.', 'error'); return; }
    if (!dt) { toast('Pick a date and time.', 'error'); return; }
    const local = new Date(dt);
    if (isNaN(local.getTime())) { toast('Invalid date/time.', 'error'); return; }
    const targetUtc = local.toISOString();
    const btn = $('#btnRewind');
    btn.disabled = true;
    try {
      const res = await post('app.rewindToDate', { folderId, targetUtc, restoreRoot: null });
      if (res && res.cancelled) return;
      toast(`Restored ${res.restored || 0} file(s) to ${res.restoreRoot}`, 'success');
    } catch (e) {
      toast(e.message, 'error');
    } finally {
      btn.disabled = false;
    }
  }

  function wire() {
    $$('.nav-item').forEach(btn => btn.addEventListener('click', () => setPage(btn.dataset.page)));

    $('#winMin').addEventListener('click', () => post('window.minimize').catch(() => {}));
    $('#winMax').addEventListener('click', () => post('window.maximize').catch(() => {}));
    $('#winClose').addEventListener('click', () => post('window.close').catch(() => {}));

    $('#dragRegion').addEventListener('mousedown', (e) => {
      if (e.button !== 0) return;
      if (e.target.closest('button')) return;
      post('window.drag').catch(() => {});
    });
    $('#dragRegion').addEventListener('dblclick', (e) => {
      if (e.target.closest('button')) return;
      post('window.maximize').catch(() => {});
    });

    onEvent('window.state', (d) => {
      state.maximized = !!(d && d.maximized);
      $('#winMaxGlyph').textContent = state.maximized ? '\uE923' : '\uE922';
      $('#winMax').title = state.maximized ? 'Restore' : 'Maximize';
    });
    onEvent('status', applyStatus);

    $('#btnAddFolder').addEventListener('click', addFolderFlow);
    $('#btnAddFolderTop').addEventListener('click', addFolderFlow);
    $('#btnScanNow').addEventListener('click', async () => {
      const btn = $('#btnScanNow');
      btn.disabled = true;
      try {
        applyStatus(await post('app.scanNow'));
        toast('Scan completed');
        await refreshFilesPage();
      } catch (e) { toast(e.message, 'error'); }
      finally { btn.disabled = false; }
    });
    $('#btnPauseResume').addEventListener('click', async () => {
      try {
        const paused = !!(state.status && state.status.settings && state.status.settings.paused);
        applyStatus(await post(paused ? 'app.resume' : 'app.pause'));
      } catch (e) {
        toast(e.message, 'error');
      }
    });

    $('#btnRefreshFiles').addEventListener('click', refreshFilesPage);
    $('#fileFolderSelect').addEventListener('change', () => { state.selectedFileId = null; refreshFilesPage(); });

    $('#btnSaveSettings').addEventListener('click', saveSettings);
    $('#btnLogin').addEventListener('click', login);
    $('#btnLoginSession').addEventListener('click', loginSession);
    $('#btnLogout').addEventListener('click', logout);
    $('#btnRewind').addEventListener('click', rewind);
    $('#btnOpenLogs').addEventListener('click', async () => {
      try {
        const p = state.logPath || await post('app.getLogPath');
        state.logPath = p;
        const dir = p ? p.replace(/[\\/][^\\/]*$/, '') : null;
        if (dir) await post('app.openPath', { path: dir });
      } catch (e) {
        toast(e.message, 'error');
      }
    });
  }

  async function init() {
    wire();
    await refreshStatus();
    try {
      state.logPath = await post('app.getLogPath');
      $('#acctLog').textContent = state.logPath || '-';
    } catch {}
    const now = new Date();
    const pad = n => String(n).padStart(2, '0');
    $('#rewindDate').value = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}T${pad(now.getHours())}:${pad(now.getMinutes())}`;
    setInterval(refreshStatus, 5000);
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();

;(()=>{
const call=(type,x={})=>new Promise((ok,no)=>{const h=window.chrome.webview,id='b'+Math.random(),f=e=>{if(e.data?.id!==id)return;h.removeEventListener('message',f);e.data.ok?ok(e.data.result):no(Error(e.data.error))};h.addEventListener('message',f);h.postMessage({id,type,...x})});
const el=(t,p={})=>Object.assign(document.createElement(t),p);
function dd(s){s.hidden=true;const w=el('div',{className:'dd'}),b=el('button',{type:'button'}),u=el('ul',{hidden:true});w.append(b,u);s.after(w);
const sync=()=>b.textContent=(s.selectedOptions[0]?.text||'Select')+' ▾';
b.onclick=()=>{u.replaceChildren(...[...s.options].map(o=>el('li',{textContent:o.text,onclick:()=>{s.value=o.value;s.dispatchEvent(new Event('change',{bubbles:true}));u.hidden=true;sync()}})));u.hidden=!u.hidden};
document.addEventListener('click',e=>{if(!w.contains(e.target))u.hidden=true});setInterval(sync,300);return w}
const nav=document.querySelector('.nav'),last=document.querySelector('#page-account');
const tab=el('button',{className:'nav-item',innerHTML:'<span class="glyph">\ue74d</span><span>Recycle bin</span>'}),page=el('section',{className:'page',id:'page-bin'});
nav.append(tab);last.after(page);
page.innerHTML='<h2>Recycle bin</h2><p><button id="binR" hidden>Restore</button> <button id="binP" hidden>Delete permanently</button> Auto-delete after <select id="binD"><option value="1">1 day</option><option value="7">1 week</option><option value="30">30 days</option><option value="0">Never</option></select></p><p id="binMsg"></p><div id="binL"></div>';
const $=i=>page.querySelector('#'+i),ids=()=>[...$('binL').querySelectorAll(':checked')].map(c=>+c.value),upd=()=>$('binR').hidden=$('binP').hidden=!ids().length;
async function load(){const r=await call('app.bin');$('binD').value=r.days;$('binL').replaceChildren(...r.files.map(f=>{const l=el('label');l.style.display='block';l.style.padding='8px';l.append(el('input',{type:'checkbox',value:f.id,onchange:upd}),` ${f.path} (deleted ${new Date(f.at).toLocaleString()})`);return l}));$('binMsg').textContent=r.files.length?'':'No deleted files';upd()}
const run=async type=>{$('binMsg').textContent='Working…';try{await call(type,{ids:ids()});await load()}catch(e){$('binMsg').textContent=e.message}};
$('binR').onclick=()=>run('app.binRestore');
let armed=false;$('binP').onclick=()=>{if(!armed){armed=true;$('binP').textContent='Click again to delete';return}armed=false;$('binP').textContent='Delete permanently';run('app.binPurge')};
$('binD').onchange=()=>call('app.binDays',{days:+$('binD').value});
tab.onclick=()=>{document.querySelectorAll('.page,.nav-item').forEach(n=>n.classList.remove('active'));tab.classList.add('active');page.classList.add('active');load()};
nav.addEventListener('click',e=>{if(!tab.contains(e.target)){tab.classList.remove('active');page.classList.remove('active')}});
document.querySelectorAll('select').forEach(dd);
})();

;(()=>{
const h=window.chrome.webview,q=s=>document.querySelector(s),el=(t,p={})=>Object.assign(document.createElement(t),p);
const page=q('#page-settings'),grid=page.querySelector('.settings-grid'),bar=el('div',{className:'tabs'}),body=el('div');
const panes={};['⚙ General','👤 Account','🗀 File management','🌐 Network'].forEach((n,i)=>{const k=n.slice(n.indexOf(' ')+1),p=panes[k]=el('div',{className:'pane',hidden:i>0}),b=el('button',{innerHTML:`<span class="ico">${n.split(' ')[0]}</span> ${k}`,className:i?'':'on'});
b.onclick=()=>{Object.values(panes).forEach(x=>x.hidden=x!==p);[...bar.children].forEach(x=>x.classList.toggle('on',x===b))};bar.append(b);body.append(p)});
const move=(k,...ids)=>ids.forEach(i=>panes[k].append(q('#'+i).closest('label')));
move('General','setStartWithWindows','setStartMinimized');
move('File management','setDebounce','setCooldown','setRecentPerDay','setRetentionDays');
move('File management','setRemoteRoot','setBackupExeDll','setExcludeFolders','setExcludePatterns');
move('Network','setConcurrency');
grid.replaceWith(bar,body);
const who=el('h3'),use=el('p'),meter=el('progress',{max:1,value:0});const go=el('button',{className:'btn primary',textContent:'Sign in to MEGA',onclick:()=>q('[data-page=account]').click()}),warn=el('div',{className:'warn',hidden:true}),binMsg=q('#binMsg')||{},empty=el('p',{className:'empty',textContent:'No transfers'});document.body.prepend(warn);panes.Account.append(who,use,meter,go,q('#btnLogout'));
const tr=el('section',{className:'page',id:'page-transfers'}),tab=el('button',{className:'nav-item',innerHTML:'<span class="glyph">\uea6a</span><span>Transfers</span>'}),table=el('table',{className:'tr'});
tr.append(el('h2',{textContent:'Completed transfers'}),table,empty);page.before(tr);q('.nav').append(tab);
tab.onclick=()=>{document.querySelectorAll('.page,.nav-item').forEach(n=>n.classList.remove('active'));tab.classList.add('active');tr.classList.add('active')};
q('.nav').addEventListener('click',e=>{if(!tab.contains(e.target)){tab.classList.remove('active');tr.classList.remove('active')}});
const row=(cells,t='td')=>{const r=el('tr');r.append(...cells.map(c=>el(t,{textContent:c})));return r};
h.addEventListener('message',e=>{const s=e.data.type==='status'?e.data.data:e.data.result;if(!s?.statusText)return;const c=s.settings,gb=n=>(n/2**30).toFixed(2)+' GB';
const on=!!s.signedIn;q('#btnLogout').hidden=!on;go.hidden=on;who.textContent=on?s.accountEmail||'Signed in':'You are not signed in';warn.hidden=!(c.storageTotal&&c.storageUsed/c.storageTotal>=.9);warn.textContent='⚠ MEGA storage is '+Math.round(c.storageUsed*100/(c.storageTotal||1))+'% full. New versions may fail to upload — free space or delete old versions.';binMsg.textContent=on?'':'Sign in to restore or permanently delete files.';use.textContent=c.storageTotal?`Storage space: ${gb(c.storageUsed)} of ${gb(c.storageTotal)} used`:'Storage space: checking…';meter.value=c.storageTotal?c.storageUsed/c.storageTotal:0;
const tx=s.recent.filter(x=>x.path);table.replaceChildren(row(['Name','Status','Time'],'th'),...tx.map(x=>row([x.path,x.message,new Date(x.timeUtc).toLocaleString()])));empty.hidden=tx.length>0});
})();
