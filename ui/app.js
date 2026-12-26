const invoke = window.__TAURI__.core.invoke;

let allNotes = [];
let currentFolder = null;
let searchMode = false;
let currentNote = null; // { id, path, title, body, html }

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
  buildTree();
  renderList();
}

/* 左栏：从笔记路径构建笔记本树 */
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
  all.className = 'folder' + (currentFolder === null ? ' active' : '');
  all.textContent = `全部笔记（${allNotes.length}）`;
  all.onclick = () => { currentFolder = null; searchMode = false; buildTree(); renderList(); };
  tree.appendChild(all);
  const sorted = [...folders.keys()].sort(
    (a, b) => a.split('/').length - b.split('/').length || a.localeCompare(b)
  );
  for (const f of sorted) {
    const div = document.createElement('div');
    const depth = f.split('/').length - 1;
    div.className = 'folder' + (currentFolder === f ? ' active' : '');
    div.style.paddingLeft = 8 + depth * 14 + 'px';
    div.textContent = `📁 ${f.split('/').pop()}（${folders.get(f)}）`;
    div.onclick = () => { currentFolder = f; searchMode = false; buildTree(); renderList(); };
    tree.appendChild(div);
  }
}

/* 中栏：笔记列表 */
function renderList() {
  const list = $('note-list');
  list.innerHTML = '';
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
  const note = await invoke('read_note', { path });
  currentNote = note;
  $('view-title').textContent = note.title || '(无标题)';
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
  $('view-toolbar').classList.remove('hidden');
  $('btn-edit').classList.remove('hidden');
  renderList();
}

/* 编辑模式 */
function enterEdit() {
  if (!currentNote) return;
  $('btn-edit').classList.add('hidden');
  $('btn-save').classList.remove('hidden');
  $('btn-cancel').classList.remove('hidden');
  const body = $('view-body');
  body.innerHTML = '';
  const ta = document.createElement('textarea');
  ta.id = 'editor';
  ta.value = currentNote.body;
  body.appendChild(ta);
  ta.focus();
}

function exitEdit() {
  $('btn-save').classList.add('hidden');
  $('btn-cancel').classList.add('hidden');
  const ed = $('editor');
  if (ed) ed.remove();
}

async function saveEdit() {
  if (!currentNote) return;
  const newBody = $('editor').value;
  try {
    const r = await invoke('save_note', { noteId: currentNote.id, body: newBody });
    if (r.seq === 0) {
      $('status').textContent = '内容未变化';
    } else {
      $('status').textContent = `已保存，版本 #${r.seq}`;
    }
    await openNote(currentNote.path);
    await loadNotes();
  } catch (e) {
    $('status').textContent = '保存失败: ' + e;
  }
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
$('btn-new').onclick = showNewOverlay;
$('btn-new-create').onclick = createNew;
$('btn-new-cancel').onclick = () => $('new-overlay').classList.add('hidden');
$('new-path').addEventListener('keydown', (e) => { if (e.key === 'Enter') createNew(); });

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
