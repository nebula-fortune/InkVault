const invoke = window.__TAURI__.core.invoke;

let allNotes = [];
let currentFolder = null;
let searchMode = false;
let currentNote = null; // { id, path, title, body, html }
let lastDraft = null;   // 草稿自动保存的基线
let historyOpen = false;
let trashMode = false;
let trashItems = [];

const $ = (id) => document.getElementById(id);

/* 状态栏消息：ttl 毫秒内不被空闲秒数轮询覆盖（同步结果这类要让人看清楚） */
let stickyUntil = 0;
function setStatus(text, ttl = 8000) {
  $('status').textContent = text;
  stickyUntil = Date.now() + ttl;
}

function showUnlock(msg) {
  exitEdit();
  $('conflict-bar').classList.add('hidden');
  $('btn-sync').classList.remove('busy');
  $('main-screen').classList.add('hidden');
  $('unlock-screen').classList.remove('hidden');
  $('unlock-error').textContent = msg || '';
}

function showMain() {
  $('unlock-screen').classList.add('hidden');
  $('main-screen').classList.remove('hidden');
}

async function openVault(useRecovery) {
  const path = $('vault-path').value.trim();
  const secret = $('vault-password').value;
  $('unlock-error').textContent = '';
  if (!path) { $('unlock-error').textContent = '请填写保管库文件路径'; return; }
  try {
    const summary = useRecovery
      ? await invoke('open_vault_recovery', { path, recovery: secret })
      : await invoke('open_vault', { path, password: secret });
    $('vault-password').value = '';
    showMain();
    setStatus(`笔记 ${summary.notes} · 版本 ${summary.versions}`);
    await loadNotes();
  } catch (e) {
    $('unlock-error').textContent = String(e);
  }
}

/* 新设备：从同步目标建库（解锁界面的入口）。先看目标上有哪些保管库，再下载最新同步包在本机展开 */
let cloneVaults = null; // null = 还没列过

function cloneForm() {
  const kind = $('clone-kind').value;
  const f = {
    kind,
    path: $('clone-path').value.trim() || null,
    url: $('clone-url').value.trim() || null,
    user: $('clone-user').value.trim() || null,
    password: $('clone-password').value || null,
  };
  if (kind === 'filesystem') { f.url = null; f.user = null; f.password = null; }
  return f;
}

function cloneKindChanged() {
  const webdav = $('clone-kind').value === 'webdav';
  $('clone-fs-fields').classList.toggle('hidden', webdav);
  $('clone-webdav-fields').classList.toggle('hidden', !webdav);
  cloneVaults = null; // 换了目标类型，之前列出的不算
}

function openClone() {
  ['clone-error', 'clone-list-result'].forEach((id) => { $(id).textContent = ''; });
  $('clone-password').value = '';
  $('clone-vault-password').value = '';
  $('clone-device').value = $('clone-user').value = $('clone-url').value = '';
  $('clone-path').value = '';
  $('clone-kind').value = 'filesystem';
  cloneKindChanged();
  // 解锁框里已经填了路径就沿用它，否则给个默认位置
  $('clone-new-path').value = $('vault-path').value.trim() || '~/notes.dtj';
  $('clone-overlay').classList.remove('hidden');
}

async function listCloneVaults() {
  const f = cloneForm();
  const out = $('clone-list-result');
  if (f.kind === 'filesystem' && !f.path) { out.textContent = '请先填写文件夹路径'; return null; }
  if (f.kind === 'webdav' && !f.url) { out.textContent = '请先填写 WebDAV 地址'; return null; }
  out.textContent = '正在查看…';
  out.style.color = 'var(--muted)';
  try {
    const r = await invoke('sync_list_vaults', f);
    if (!r.ok) {
      cloneVaults = null;
      $('clone-vault').classList.add('hidden');
      $('clone-vault-label').classList.add('hidden');
      out.textContent = r.message;
      out.style.color = 'var(--danger)';
      return null;
    }
    cloneVaults = r.vaults || [];
    const sel = $('clone-vault');
    sel.innerHTML = '';
    for (const v of cloneVaults) {
      const o = document.createElement('option');
      o.value = v.id;
      o.textContent = `${v.id}（${v.bundles} 个同步包）`;
      sel.appendChild(o);
    }
    const many = cloneVaults.length > 1;
    sel.classList.toggle('hidden', !many);
    $('clone-vault-label').classList.toggle('hidden', !many);
    if (!cloneVaults.length) {
      out.textContent = '目标里还没有墨匣同步数据：先在一台已有数据的设备上配好同步目标并同步一次';
      out.style.color = 'var(--danger)';
    } else if (many) {
      out.textContent = `目标上有 ${cloneVaults.length} 个保管库，请选择一个`;
    } else {
      out.textContent = `找到保管库 ${cloneVaults[0].id}（${cloneVaults[0].bundles} 个同步包）`;
    }
    return cloneVaults;
  } catch (e) {
    cloneVaults = null;
    out.textContent = String(e);
    out.style.color = 'var(--danger)';
    return null;
  }
}

async function doClone() {
  $('clone-error').textContent = '';
  const f = cloneForm();
  const newPath = $('clone-new-path').value.trim();
  const vaultPassword = $('clone-vault-password').value;
  if (f.kind === 'filesystem' && !f.path) { $('clone-error').textContent = '请填写同步目标的文件夹路径'; return; }
  if (f.kind === 'webdav' && !f.url) { $('clone-error').textContent = '请填写 WebDAV 地址'; return; }
  if (!newPath) { $('clone-error').textContent = '请填写新保管库文件的位置'; return; }
  if (!vaultPassword) { $('clone-error').textContent = '请填写主密码（别的设备上用的那个）'; return; }
  if (cloneVaults === null && !(await listCloneVaults())) return;
  if (!cloneVaults.length) { $('clone-error').textContent = '目标里还没有墨匣同步数据，建不了库'; return; }
  const vaultId = cloneVaults.length > 1 ? $('clone-vault').value : cloneVaults[0].id;
  const btn = $('btn-clone-go');
  btn.disabled = true;
  btn.textContent = '建库中…（下载并展开同步包）';
  try {
    const r = await invoke('sync_clone', {
      ...f, vaultId, newPath, vaultPassword, device: $('clone-device').value.trim() || null,
    });
    $('clone-vault-password').value = '';
    $('clone-password').value = '';
    $('clone-overlay').classList.add('hidden');
    $('vault-path').value = r.path;
    $('vault-password').value = '';
    showMain();
    setStatus(`已从同步目标建库：笔记 ${r.summary.notes} · 版本 ${r.summary.versions} · 用时 ${(r.elapsedMs / 1000).toFixed(1)} 秒`);
    await loadNotes();
  } catch (e) {
    $('clone-error').textContent = String(e);
  } finally {
    btn.disabled = false;
    btn.textContent = '建库并解锁';
  }
}

async function loadNotes() {
  allNotes = await invoke('list_notes', { folder: null });
  trashItems = await invoke('list_trashed');
  buildTree();
  renderList();
  refreshConflictBar();
}

/* 冲突提示条：同步时两边改了同一处的笔记，列出路径、点击打开。
   打开停在阅读视图：冲突块在那里分栏显示、每栏有「✓ 采用这边」；要手改标记再点编辑 */
let pendingConflicts = [];
let localDevice = '';
async function refreshConflictBar() {
  try {
    const st = await invoke('sync_status');
    pendingConflicts = st.pendingConflicts || [];
    localDevice = st.device || '';
  } catch (_) { pendingConflicts = []; }
  const bar = $('conflict-bar');
  if (!pendingConflicts.length) { bar.classList.add('hidden'); bar.innerHTML = ''; return; }
  bar.innerHTML = '';
  const head = document.createElement('span');
  head.textContent = `⚠ ${pendingConflicts.length} 篇笔记带冲突标记（两台设备改了同一处，已像 git 一样 <<<<<<< / >>>>>>> 保留双方），请手动处理：`;
  bar.appendChild(head);
  for (const p of pendingConflicts) {
    const a = document.createElement('span');
    a.className = 'cpath';
    a.textContent = p;
    a.onclick = () => { exitEdit(); openNote(p); };
    bar.appendChild(a);
  }
  bar.classList.remove('hidden');
}

/* 同步：按钮 / 设置浮层 / 事件 */
function syncForm() {
  const kind = $('sync-kind').value;
  const f = {
    kind,
    path: $('sync-path').value.trim() || null,
    url: $('sync-url').value.trim() || null,
    user: $('sync-user').value.trim() || null,
    password: $('sync-password').value || null,
  };
  if (kind === 'filesystem') { f.url = null; f.user = null; f.password = null; }
  return f;
}

async function openSyncSettings() {
  $('sync-error').textContent = '';
  $('sync-test-result').textContent = '';
  $('sync-password').value = '';
  try {
    const st = await invoke('sync_status');
    const t = st.target;
    $('sync-current').textContent = st.describe
      ? `当前目标：${st.describe} · 上次同步 ${st.lastSyncMs ? fmtTime(st.lastSyncMs) : '从未'}${st.syncing ? ' · 同步中…' : ''}`
      : '尚未配置同步目标。';
    $('sync-kind').value = t ? t.kind : 'filesystem';
    $('sync-path').value = t && t.kind === 'filesystem' ? t.path : '';
    $('sync-url').value = t && t.kind === 'webdav' ? t.url : '';
    $('sync-user').value = t && t.kind === 'webdav' ? t.user : '';
    $('sync-password').placeholder = t && t.hasPassword ? '已保存（留空沿用）' : '';
    $('sync-interval').value = st.intervalMinutes || 15;
    $('sync-device').value = st.device || '';
    if (t && t.kind === 'webdav' && !t.user) $('sync-user').value = '';
  } catch (e) {
    $('sync-current').textContent = '';
  }
  syncKindChanged();
  $('sync-overlay').classList.remove('hidden');
}

function syncKindChanged() {
  const webdav = $('sync-kind').value === 'webdav';
  $('sync-fs-fields').classList.toggle('hidden', webdav);
  $('sync-webdav-fields').classList.toggle('hidden', !webdav);
}

async function saveSyncSettings() {
  $('sync-error').textContent = '';
  const f = syncForm();
  const interval = parseInt($('sync-interval').value, 10);
  const device = $('sync-device').value.trim();
  if (f.kind === 'filesystem' && !f.path) { $('sync-error').textContent = '请填写文件夹路径'; return; }
  if (f.kind === 'webdav' && !f.url) { $('sync-error').textContent = '请填写 WebDAV 地址'; return; }
  if (!(interval >= 1)) { $('sync-error').textContent = '同步间隔至少 1 分钟'; return; }
  try {
    await invoke('sync_set_target', {
      kind: f.kind, path: f.path, url: f.url, user: f.user, password: f.password,
      intervalMinutes: interval, device: device || null,
    });
    $('sync-overlay').classList.add('hidden');
    setStatus('同步设置已保存，开始同步…');
    await invoke('sync_run');
  } catch (e) {
    $('sync-error').textContent = String(e);
  }
}

async function testSyncSettings() {
  $('sync-error').textContent = '';
  $('sync-test-result').textContent = '正在连接…';
  const f = syncForm();
  try {
    const r = await invoke('sync_test_target', { kind: f.kind, path: f.path, url: f.url, user: f.user, password: f.password });
    $('sync-test-result').textContent = r.message;
    $('sync-test-result').style.color = r.ok ? 'var(--fg)' : 'var(--danger)';
  } catch (e) {
    $('sync-test-result').textContent = String(e);
    $('sync-test-result').style.color = 'var(--danger)';
  }
}

async function clearSyncSettings() {
  $('sync-error').textContent = '';
  try {
    await invoke('sync_clear_target');
    $('sync-current').textContent = '已清除同步目标（本地数据不受影响）。';
    $('sync-path').value = ''; $('sync-url').value = ''; $('sync-user').value = ''; $('sync-password').value = '';
    setStatus('已清除同步目标');
  } catch (e) {
    $('sync-error').textContent = String(e);
  }
}

function describeSyncDone(p) {
  const parts = [];
  if (p.pulled > 0) {
    parts.push(`拉取并合并 ${p.pulled} 个同步包（新增 ${p.added} · 采用另一设备 ${p.applied} · 三路合并 ${p.merged} · 冲突 ${p.conflicted}）`);
  } else {
    parts.push('已是最新');
  }
  parts.push(p.pushed ? `已推送本机状态（${fmtSize(p.pushedBytes)}）` : '无变化，未推送');
  if (p.pruned > 0) parts.push(`清理旧包 ${p.pruned}`);
  return parts.join('，');
}

/* 同步后笔记内容可能变了：没在编辑就刷新列表和当前笔记；编辑中只提示 */
async function onNotesChanged() {
  if ($('main-screen').classList.contains('hidden')) return;
  if ($('editor')) {
    setStatus('已合并其他设备的修改；当前正在编辑，保存后重新打开笔记即可看到合并结果', 15000);
    await loadNotes();
    return;
  }
  await loadNotes();
  if (currentNote && !historyOpen) {
    try {
      await openNote(currentNote.path);
    } catch (_) {
      // 另一台设备把这篇笔记移进了回收站
      currentNote = null;
      $('view-body').innerHTML = '<div class="placeholder">← 这篇笔记已在其他设备上移入回收站</div>';
      $('view-toolbar').classList.add('hidden');
    }
  }
}

$('btn-sync').onclick = async () => {
  try {
    const st = await invoke('sync_status');
    if (!st.target) { openSyncSettings(); return; }
    await invoke('sync_run');
  } catch (_) { /* 锁定等情况忽略 */ }
};
$('btn-sync-settings').onclick = openSyncSettings;
$('btn-sync-close').onclick = () => $('sync-overlay').classList.add('hidden');
$('btn-sync-save').onclick = saveSyncSettings;
$('btn-sync-test').onclick = testSyncSettings;
$('btn-sync-clear').onclick = clearSyncSettings;
$('sync-kind').onchange = syncKindChanged;

(async () => {
  try {
    const { listen } = window.__TAURI__.event;
    await listen('sync-progress', (e) => {
      const btn = $('btn-sync');
      const stage = e.payload && e.payload.stage;
      if (stage === 'start' || stage === 'pull' || stage === 'push') {
        btn.classList.add('busy');
        setStatus(stage === 'pull' ? '同步中：拉取其他设备的修改…' : stage === 'push' ? '同步中：推送本机状态…' : '同步中…', 60000);
      } else if (stage === 'busy') {
        setStatus('同步正在进行中…');
      }
    });
    await listen('sync-done', async (e) => {
      $('btn-sync').classList.remove('busy');
      const p = e.payload;
      const pending = p.pendingConflicts || [];
      setStatus(describeSyncDone(p) + (pending.length ? ` · ⚠ ${pending.length} 篇笔记待处理冲突` : ''), pending.length ? 30000 : 12000);
      await refreshConflictBar();
    });
    await listen('sync-error', (e) => {
      $('btn-sync').classList.remove('busy');
      setStatus('同步失败: ' + (e.payload && e.payload.message), 30000);
    });
    await listen('notes-changed', onNotesChanged);
  } catch (_) {}
})();


/* 左栏：从笔记路径构建笔记本树（底部带回收站入口） */
function buildTree() {
  const folders = new Map();
  for (const n of allNotes) {
    const segs = n.path.split('/').slice(0, -1);
    for (let i = 1; i <= segs.length; i++) {
      const prefix = segs.slice(0, i).join('/');
      folders.set(prefix, (folders.get(prefix) || 0) + 1);
    }
  }
  const tree = $('folder-tree');
  tree.innerHTML = '';
  const all = document.createElement('div');
  all.className = 'folder' + (currentFolder === null && !trashMode ? ' active' : '');
  all.textContent = `全部笔记（${allNotes.length}）`;
  all.onclick = () => { currentFolder = null; trashMode = false; searchMode = false; buildTree(); renderList(); };
  tree.appendChild(all);
  const sorted = [...folders.keys()].sort(
    (a, b) => a.split('/').length - b.split('/').length || a.localeCompare(b)
  );
  for (const f of sorted) {
    const div = document.createElement('div');
    const depth = f.split('/').length - 1;
    div.className = 'folder' + (currentFolder === f && !trashMode ? ' active' : '');
    div.style.paddingLeft = 8 + depth * 14 + 'px';
    div.textContent = `📁 ${f.split('/').pop()}（${folders.get(f)}）`;
    div.onclick = () => { currentFolder = f; trashMode = false; searchMode = false; buildTree(); renderList(); };
    tree.appendChild(div);
  }
  if (trashItems.length > 0) {
    const trash = document.createElement('div');
    trash.className = 'folder trash' + (trashMode ? ' active' : '');
    trash.style.marginTop = '10px';
    trash.textContent = `🗑 回收站（${trashItems.length}）`;
    trash.onclick = () => { trashMode = true; searchMode = false; buildTree(); renderList(); };
    tree.appendChild(trash);
  }
}

/* 中栏：笔记列表（或回收站列表） */
function renderList() {
  const list = $('note-list');
  list.innerHTML = '';
  if (trashMode) {
    for (const t of trashItems) {
      const item = document.createElement('div');
      item.className = 'note-item';
      const title = document.createElement('div');
      title.textContent = (t.title || '(无标题)') + '（' + t.path.replace(/^.__trash\//, '') + '）';
      const sub = document.createElement('div');
      sub.className = 'muted small';
      sub.textContent = '原路径: ' + t.path.replace(/^.__trash\//, '');
      const restoreBtn = document.createElement('button');
      restoreBtn.className = 'ghost';
      restoreBtn.style.padding = '4px 10px';
      restoreBtn.style.fontSize = '12px';
      restoreBtn.textContent = '↩ 恢复';
      restoreBtn.onclick = async () => {
        const r = await invoke('restore_note', { noteId: t.id });
        $('status').textContent = `已恢复: ${r.path}`;
        await loadNotes();
      };
      item.appendChild(title);
      item.appendChild(sub);
      item.appendChild(restoreBtn);
      list.appendChild(item);
    }
    return;
  }
  if (searchMode) return; // 搜索结果已直接写入列表
  const notes = allNotes.filter((n) => !currentFolder || n.path.startsWith(currentFolder + '/'));
  for (const n of notes) {
    const item = document.createElement('div');
    item.className = 'note-item' + (currentNote && currentNote.path === n.path ? ' selected' : '');
    const title = document.createElement('div');
    title.textContent = (n.isTodo ? '☑ ' : '') + (n.title || '(无标题)');
    const sub = document.createElement('div');
    sub.className = 'muted small';
    sub.textContent = n.path;
    item.appendChild(title);
    item.appendChild(sub);
    item.onclick = () => openNote(n.path);
    list.appendChild(item);
  }
}

async function openNote(path) {
  exitEdit();
  historyOpen = false;
  trashMode = false;
  const note = await invoke('read_note', { path });
  currentNote = note;
  lastDraft = note.body;
  const conflicts = note.conflicts || 0;
  $('view-title').textContent = (note.title || '(无标题)') + (conflicts ? `  ⚠ ${conflicts} 处冲突` : '');
  setToolbar('view');
  const body = $('view-body');
  body.innerHTML = '';
  const meta = document.createElement('div');
  meta.className = 'muted small';
  meta.textContent = note.path;
  const rendered = document.createElement('div');
  rendered.className = 'rendered';
  rendered.innerHTML = note.html; // pulldown-cmark 渲染 + 附件 data URI + 笔记链接 + 冲突块
  body.appendChild(meta);
  body.appendChild(rendered);
  // 冲突块里属于本机的那一边标出来
  if (localDevice) {
    rendered.querySelectorAll('.conflict-label[data-device]').forEach((el) => {
      if (el.dataset.device === localDevice) el.textContent += '（本机）';
    });
  }
  renderList();
}

function setToolbar(mode) {
  $('view-toolbar').classList.remove('hidden');
  $('btn-edit').classList.toggle('hidden', mode !== 'view');
  $('btn-history').classList.toggle('hidden', mode !== 'view');
  $('btn-delete').classList.toggle('hidden', mode !== 'view');
  $('btn-save').classList.toggle('hidden', mode !== 'edit');
  $('btn-cancel').classList.toggle('hidden', mode !== 'edit');
  $('btn-back').classList.toggle('hidden', mode !== 'history');
}

function fmtTime(ms) {
  if (!ms) return '';
  const d = new Date(ms);
  const p = (x) => String(x).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/* 编辑模式 */
function enterEdit() {
  if (!currentNote) return;
  historyOpen = false;
  setToolbar('edit');
  lastDraft = $('editor') ? $('editor').value : currentNote.body;
  const body = $('view-body');
  body.innerHTML = '';
  const ta = document.createElement('textarea');
  ta.id = 'editor';
  ta.value = currentNote.body;
  body.appendChild(ta);
  ta.focus();
}

function exitEdit() {
  setToolbar('view');
  const ed = $('editor');
  if (ed) ed.remove();
}

async function saveEdit() {
  if (!currentNote) return;
  const newBody = $('editor').value;
  try {
    const r = await invoke('save_note', { noteId: currentNote.id, body: newBody });
    lastDraft = newBody;
    $('status').textContent = r.seq === 0 ? '内容未变化' : `已保存，版本 #${r.seq}`;
    await openNote(currentNote.path);
    await loadNotes();
  } catch (e) {
    $('status').textContent = '保存失败: ' + e;
  }
}

/* 历史面板：版本列表 → 彩色 diff → 一键恢复 */
async function openHistory() {
  if (!currentNote) return;
  historyOpen = true;
  exitEdit();
  setToolbar('history');
  const list = await invoke('list_note_versions', { noteId: currentNote.id });
  const body = $('view-body');
  body.innerHTML = '';
  const head = document.createElement('div');
  head.className = 'muted small';
  head.textContent = `版本历史（${list.length}）——点「对比」看该版本与当前正文的差异；恢复不会丢失任何历史`;
  body.appendChild(head);
  for (const v of list) {
    const row = document.createElement('div');
    row.className = 'ver-row';
    const info = document.createElement('div');
    info.className = 'ver-info';
    info.innerHTML = `<b>#${v.seq}</b> <span class="tag">${v.triggerKind}</span> ${v.name || ''}`;
    const time = document.createElement('div');
    time.className = 'muted small';
    time.textContent = `${fmtTime(v.createdTime)} · ${fmtSize(v.size)}`;
    const ops = document.createElement('div');
    ops.className = 'ver-ops';
    const bDiff = document.createElement('button');
    bDiff.textContent = '🔍 对比';
    bDiff.onclick = () => showVersionDiff(v.seq);
    const bRestore = document.createElement('button');
    bRestore.textContent = '↩ 恢复';
    bRestore.onclick = () => restoreVersion(v.seq);
    ops.appendChild(bDiff);
    ops.appendChild(bRestore);
    row.appendChild(info);
    row.appendChild(time);
    row.appendChild(ops);
    body.appendChild(row);
  }
  const diffBox = document.createElement('pre');
  diffBox.id = 'diff-box';
  diffBox.className = 'diff hidden';
  body.appendChild(diffBox);
}

function fmtSize(n) {
  if (n >= 1048576) return (n / 1048576).toFixed(1) + ' MB';
  if (n >= 1024) return (n / 1024).toFixed(1) + ' KB';
  return n + ' B';
}

async function showVersionDiff(seq) {
  const d = await invoke('diff_version', { noteId: currentNote.id, seq });
  const box = $('diff-box');
  box.classList.remove('hidden');
  box.innerHTML = '';
  for (const line of d.split('\n')) {
    const div = document.createElement('div');
    if (line.startsWith('+')) div.className = 'd-add';
    else if (line.startsWith('-')) div.className = 'd-del';
    else if (line.startsWith('@@')) div.className = 'd-hunk';
    div.textContent = line || ' ';
    box.appendChild(div);
  }
  box.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
}

async function restoreVersion(seq) {
  const r = await invoke('restore_version', { noteId: currentNote.id, seq });
  historyOpen = false;
  $('status').textContent = `已恢复到 #${seq}，生成新版本 #${r.newSeq}`;
  await loadNotes();
  await openNote(currentNote.path);
}

/* 草稿自动保存：每 20 秒把编辑器内容写进加密库（不生成版本；里程碑由保存/检查点产生） */
setInterval(async () => {
  if (!currentNote || historyOpen) return;
  const ed = $('editor');
  if (!ed || ed.value === lastDraft) return;
  const noteId = currentNote.id;
  const val = ed.value;
  try {
    const r = await invoke('autosave_note', { noteId, body: val });
    // 期间切换了笔记就丢弃这次结果
    if (currentNote && currentNote.id === noteId && r.changed) {
      lastDraft = val;
      $('status').textContent = '草稿已自动保存 ' + fmtTime(Date.now());
    }
  } catch (_) { /* 锁定等情况忽略 */ }
}, 20000);

/* 删除（软删除：进回收站，可恢复） */
async function deleteCurrent() {
  if (!currentNote) return;
  await invoke('delete_note', { noteId: currentNote.id });
  currentNote = null;
  $('status').textContent = '已移入回收站';
  $('view-body').innerHTML = '<div class="placeholder">← 选择一条笔记，或新建</div>';
  $('view-toolbar').classList.add('hidden');
  await loadNotes();
}

/* 新建笔记 */
function showNewOverlay() {
  $('new-overlay').classList.remove('hidden');
  $('new-path').value = currentFolder ? currentFolder + '/' : '';
  $('new-error').textContent = '';
  $('new-path').focus();
}

async function createNew() {
  const p = $('new-path').value.trim();
  if (!p) { $('new-error').textContent = '请填写路径'; return; }
  const title = p.split('/').pop().replace(/\.md$/i, '');
  try {
    const r = await invoke('create_note', {
      path: p,
      body: `# ${title}\n\n`,
    });
    $('new-overlay').classList.add('hidden');
    await loadNotes();
    await openNote(r.path);
    enterEdit();
    $('status').textContent = '已创建';
  } catch (e) {
    $('new-error').textContent = String(e);
  }
}

/* 渲染区内的笔记链接跳转（data-dtj-path 由 Rust 侧改写） */
document.addEventListener('click', (e) => {
  const a = e.target.closest('a[data-dtj-path]');
  if (a) {
    e.preventDefault();
    openNote(a.dataset.dtjPath);
  }
});

/* 冲突块：点「采用这边」→ 生成一个新版本（像保存一样），之后自动同步推给其他设备 */
document.addEventListener('click', async (e) => {
  const btn = e.target.closest('button.conflict-take');
  if (!btn || !currentNote) return;
  const block = Number(btn.dataset.block);
  const side = Number(btn.dataset.side);
  document.querySelectorAll('button.conflict-take').forEach((b) => { b.disabled = true; });
  try {
    const r = await invoke('sync_resolve_conflict', { noteId: currentNote.id, block, side });
    setStatus(r.remaining > 0 ? `已采用，还剩 ${r.remaining} 处冲突` : '冲突已处理完毕', 10000);
    await openNote(currentNote.path);
    await loadNotes();
  } catch (err) {
    setStatus('处理冲突失败: ' + err, 15000);
    document.querySelectorAll('button.conflict-take').forEach((b) => { b.disabled = false; });
  }
});

/* 搜索（300ms 防抖） */
let searchTimer = null;
$('search-box').addEventListener('input', () => {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(async () => {
    const q = $('search-box').value.trim();
    const list = $('note-list');
    if (!q) { searchMode = false; renderList(); return; }
    searchMode = true;
    const hits = await invoke('search_notes', { query: q, limit: 50 });
    list.innerHTML = '';
    const head = document.createElement('div');
    head.className = 'muted small';
    head.textContent = `搜索「${q}」：${hits.length} 条`;
    list.appendChild(head);
    for (const hit of hits) {
      const item = document.createElement('div');
      item.className = 'note-item';
      const t = document.createElement('div');
      t.textContent = hit.title || '(无标题)';
      const s = document.createElement('div');
      s.className = 'muted small';
      s.textContent = hit.path;
      item.appendChild(t); item.appendChild(s);
      item.onclick = () => openNote(hit.path);
      list.appendChild(item);
    }
  }, 300);
});

/* 按钮 */
$('btn-lock').onclick = async () => {
  const r = await invoke('lock');
  showUnlock(r.snapshotted > 0 ? `已锁定（${r.snapshotted} 条笔记做了检查点快照）` : '已锁定');
};
$('btn-open').onclick = () => openVault(false);
$('btn-recover-mode').onclick = () => openVault(true);
$('btn-clone-mode').onclick = openClone;
$('btn-clone-cancel').onclick = () => $('clone-overlay').classList.add('hidden');
$('btn-clone-go').onclick = doClone;
$('btn-clone-list').onclick = listCloneVaults;
$('clone-kind').onchange = cloneKindChanged;
// 目标改了，之前列出的保管库就不算数了
['clone-path', 'clone-url', 'clone-user', 'clone-password'].forEach((id) => {
  $(id).addEventListener('input', () => { cloneVaults = null; $('clone-list-result').textContent = ''; });
});
$('vault-password').addEventListener('keydown', (e) => { if (e.key === 'Enter') openVault(false); });
$('btn-edit').onclick = enterEdit;
$('btn-save').onclick = saveEdit;
$('btn-cancel').onclick = () => openNote(currentNote.path);
$('btn-history').onclick = openHistory;
$('btn-back').onclick = () => openNote(currentNote.path);
$('btn-delete').onclick = deleteCurrent;
$('btn-new').onclick = showNewOverlay;
$('btn-new-create').onclick = createNew;
$('btn-new-cancel').onclick = () => $('new-overlay').classList.add('hidden');
$('new-path').addEventListener('keydown', (e) => { if (e.key === 'Enter') createNew(); });

/* 更新检查与安装 */
let pendingUpdate = null;

async function checkUpdate() {
  const overlay = $('update-overlay');
  overlay.classList.remove('hidden');
  $('update-body').textContent = '正在检查更新…';
  $('btn-update-install').classList.add('hidden');
  try {
    const info = await invoke('check_update');
    if (info) {
      pendingUpdate = info;
      $('update-body').textContent =
        `发现新版本 ${info.version}（当前 ${info.current}）` +
        (info.notes ? `\n\n${info.notes}` : '');
      $('btn-update-install').classList.remove('hidden');
    } else {
      $('update-body').textContent = '已是最新版本 ✓';
    }
  } catch (e) {
    $('update-body').textContent = '检查失败: ' + e;
  }
}

$('btn-update').onclick = checkUpdate;
$('btn-update-close').onclick = () => $('update-overlay').classList.add('hidden');
$('btn-update-install').onclick = async () => {
  $('update-body').textContent = '下载安装中…（可能弹出系统授权窗口）完成后应用将自动重启';
  try {
    const msg = await invoke('update_install');
    $('update-body').textContent = msg;
  } catch (e) {
    $('update-body').textContent = '更新失败: ' + e;
  }
};

/* 启动静默检查结果：有新版本时弹提示 */
(async () => {
  try {
    const { listen } = window.__TAURI__.event;
    await listen('update-available', (e) => {
      pendingUpdate = e.payload;
      $('update-body').textContent =
        `发现新版本 ${e.payload.version}（当前 ${e.payload.current}）`;
      $('update-overlay').classList.remove('hidden');
      $('btn-update-install').classList.remove('hidden');
    });
  } catch (_) {}
})();

/* 启动：预填上次使用的保管库，光标聚焦到密码框 */
(async () => {
  try {
    const last = await invoke('default_vault');
    if (last) {
      $('vault-path').value = last;
      $('vault-password').focus();
    }
  } catch (_) { /* 首次使用无记录 */ }
})();

/* 状态轮询：空闲超时自动锁定后弹回解锁屏 */
setInterval(async () => {
  try {
    const st = await invoke('session_status');
    if (st.idleLimit != null) $('idle-limit').textContent = st.idleLimit;
    if (st.locked && !$('main-screen').classList.contains('hidden')) {
      showUnlock('空闲超时，已自动锁定（改动已做检查点）');
    } else if (!st.locked) {
      if (Date.now() >= stickyUntil) $('status').textContent = `空闲 ${st.idleSeconds}s / ${st.idleLimit}s`;
    }
  } catch (_) { /* 忽略轮询错误 */ }
}, 5000);
