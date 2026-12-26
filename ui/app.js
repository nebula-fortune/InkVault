const invoke = window.__TAURI__.core.invoke;

let allNotes = [];
let currentFolder = null;
let searchMode = false;

const $ = (id) => document.getElementById(id);

function showUnlock(msg) {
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
    item.className = 'note-item';
    const title = document.createElement('div');
    title.textContent = (n.isTodo ? '☑ ' : '') + (n.title || '(无标题)');
    const sub = document.createElement('div');
    sub.className = 'muted small';
    sub.textContent = n.path;
    item.appendChild(title);
    item.appendChild(sub);
    item.onclick = () => openNote(n.path, item);
    list.appendChild(item);
  }
}

async function openNote(path, el) {
  document.querySelectorAll('.note-item.selected').forEach((x) => x.classList.remove('selected'));
  if (el) el.classList.add('selected');
  const note = await invoke('read_note', { path });
  const view = $('note-view');
  view.innerHTML = '';
  const h = document.createElement('h1');
  h.textContent = note.title;
  const meta = document.createElement('div');
  meta.className = 'muted small';
  meta.textContent = note.path;
  const body = document.createElement('div');
  body.className = 'rendered';
  body.innerHTML = note.html; // pulldown-cmark 渲染结果（用户自己的笔记）
  view.appendChild(h);
  view.appendChild(meta);
  view.appendChild(body);
}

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
      item.onclick = () => openNote(hit.path, item);
      list.appendChild(item);
    }
  }, 300);
});

/* 锁定与状态轮询 */
$('btn-lock').onclick = async () => { await invoke('lock'); showUnlock('已锁定'); };
$('btn-open').onclick = () => openVault(false);
$('btn-recover-mode').onclick = () => openVault(true);
$('vault-password').addEventListener('keydown', (e) => { if (e.key === 'Enter') openVault(false); });

setInterval(async () => {
  try {
    const st = await invoke('session_status');
    if (st.idleLimit != null) $('idle-limit').textContent = st.idleLimit;
    if (st.locked && !$('main-screen').classList.contains('hidden')) {
      showUnlock('空闲超时，已自动锁定');
    } else if (!st.locked) {
      $('status').textContent = `空闲 ${st.idleSeconds}s / ${st.idleLimit}s`;
    }
  } catch (_) { /* 忽略轮询错误 */ }
}, 5000);
