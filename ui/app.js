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

function showUnlock(msg) {
  exitEdit();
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
    $('status').textContent = `笔记 ${summary.notes} · 版本 ${summary.versions}`;
    await loadNotes();
  } catch (e) {
    $('unlock-error').textContent = String(e);
  }
}

async function loadNotes() {
  allNotes = await invoke('list_notes', { folder: null });
  trashItems = await invoke('list_trashed');
  buildTree();
  renderList();
}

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
  $('view-title').textContent = note.title || '(无标题)';
  setToolbar('view');
  const body = $('view-body');
  body.innerHTML = '';
  const meta = document.createElement('div');
  meta.className = 'muted small';
  meta.textContent = note.path;
  const rendered = document.createElement('div');
  rendered.className = 'rendered';
  rendered.innerHTML = note.html; // pulldown-cmark 渲染 + 附件 data URI + 笔记链接
  body.appendChild(meta);
  body.appendChild(rendered);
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
      $('status').textContent = `空闲 ${st.idleSeconds}s / ${st.idleLimit}s`;
    }
  } catch (_) { /* 忽略轮询错误 */ }
}, 5000);
