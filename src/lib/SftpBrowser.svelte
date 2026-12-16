<script lang="ts">
  import { tick, onDestroy } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import { hopPromptLabel, type ChainHop } from '$lib/chainPrompt';

  type Props = {
    sid: string; profileId: string; password: string | null; wide?: boolean; histMax?: number;
    /** 删除前弹确认（多选只问一次） */
    confirmDelete?: boolean;
    /** 传输遇同名文件弹确认；关掉就是静默覆盖 */
    confirmOverwrite?: boolean;
    /** 后端已在校验通过后打开 SFTP（独立窗口场景），跳过认证 */
    preAuthenticated?: boolean;
    /** 运行中的传输数量变化（内嵌面板据此避免自动收起） */
    onActiveTransfersChange?: (n: number) => void;
  };
  let { sid, profileId, password, wide = false, histMax = 8, confirmDelete = true, confirmOverwrite = false, preAuthenticated = false, onActiveTransfersChange }: Props = $props();

  const instanceTag = crypto.randomUUID();

  type Entry = {
    name: string; path: string; size: number; is_dir: boolean; modified: number;
    /** 自身是软链接；is_dir 已反映链接指向的目标 */
    is_link?: boolean | null;
    mode?: number | null; uid?: number | null; gid?: number | null;
    user?: string | null; group?: string | null;
  };
  type Transfer = {
    id: string; label: string; dir: 'up' | 'down'; done: number; total: number; state: 'run' | 'ok' | 'err'; error?: string;
    /** 发起传输时两侧所在目录，成功后才进历史 */
    fromLocal: string; fromRemote: string;
  };
  type DirState = { local: string | null; remote: string | null; localHist: string[]; remoteHist: string[] };
  type EditStatus = 'synced' | 'syncing' | 'conflict' | 'error' | 'missing';
  type EditInfo = {
    edit_id: string; remote: string; local_path: string; status: EditStatus;
    size: number; mtime: number; message: string;
  };
  type EditUploadOutcome = { conflict: boolean; size: number; mtime: number; mode: number | null };

  const cap = () => Math.min(30, Math.max(1, Math.round(histMax) || 8));
  const withHist = (list: string[], path: string) => [path, ...list.filter((p) => p !== path)].slice(0, cap());

  let ready = $state(false);
  let error = $state('');
  let localPath = $state('');
  let remotePath = $state('.');
  let localEntries = $state<Entry[]>([]);
  let remoteEntries = $state<Entry[]>([]);
  type SortKey = 'name' | 'size' | 'time' | 'owner';
  type SortState = { key: SortKey; dir: 1 | -1 };
  let localSort = $state<SortState>({ key: 'name', dir: 1 });
  let remoteSort = $state<SortState>({ key: 'name', dir: 1 });
  const localView = $derived(sortEntries(localEntries, localSort));
  const remoteView = $derived(sortEntries(remoteEntries, remoteSort));
  let localSel = $state<Set<string>>(new Set());
  let remoteSel = $state<Set<string>>(new Set());
  let localAnchor = $state<string | null>(null);
  let remoteAnchor = $state<string | null>(null);
  let transfers = $state<Transfer[]>([]);
  let lastActiveTransfers = -1;
  $effect(() => {
    const n = transfers.filter((t) => t.state === 'run').length;
    if (n !== lastActiveTransfers) {
      lastActiveTransfers = n;
      onActiveTransfersChange?.(n);
    }
  });
  let localHist = $state<string[]>([]);
  let remoteHist = $state<string[]>([]);
  let openHist = $state<'' | 'local' | 'remote'>('');
  let edits = $state<EditInfo[]>([]);
  type MenuState = { x: number; y: number; which: 'local' | 'remote'; entry: Entry };
  let menu = $state<MenuState | null>(null);
  let emptyMenu = $state<{ x: number; y: number; which: 'local' | 'remote' } | null>(null);
  let menuEl: HTMLDivElement | undefined = $state();
  let unlisten: UnlistenFn[] = [];

  type Clip = { side: 'local' | 'remote'; mode: 'copy' | 'cut'; paths: string[] };
  let clip = $state<Clip | null>(null);
  let renaming = $state<{ side: 'local' | 'remote'; path: string; name: string } | null>(null);
  let renameEl: HTMLInputElement | undefined = $state();

  const FAV_LOCAL_KEY = 'lterm.sftp.fav.local';
  // profileId 在组件生命周期内固定
  // svelte-ignore state_referenced_locally
  const FAV_REMOTE_KEY = `lterm.sftp.fav.remote.${profileId}`;
  function normFav(p: string): string {
    const t = p.replace(/[\\/]+$/, '');
    if (!t) return localSep(p);
    if (/^[A-Za-z]:$/.test(t)) return t + localSep(p);
    return t;
  }
  function readFavs(key: string): string[] {
    try {
      const raw = localStorage.getItem(key);
      const arr = raw ? JSON.parse(raw) : [];
      if (!Array.isArray(arr)) return [];
      return [...new Set(arr.filter((x): x is string => typeof x === 'string' && !!x).map(normFav))];
    } catch {
      return [];
    }
  }
  let localFavs = $state<string[]>(readFavs(FAV_LOCAL_KEY));
  let remoteFavs = $state<string[]>(readFavs(FAV_REMOTE_KEY));
  function setFavs(which: 'local' | 'remote', list: string[]) {
    if (which === 'local') localFavs = list;
    else remoteFavs = list;
    try { localStorage.setItem(which === 'local' ? FAV_LOCAL_KEY : FAV_REMOTE_KEY, JSON.stringify(list)); } catch { /* ignore */ }
  }

  // 上方文件区 / 下方收藏区的垂直比例（默认 7:3），可拖动
  let favPct = $state(30);
  try {
    const saved = Number(localStorage.getItem('lterm.sftp.favPct'));
    if (Number.isFinite(saved) && saved >= 10 && saved <= 60) favPct = saved;
  } catch { /* ignore */ }
  function startFavResize(e: PointerEvent) {
    e.preventDefault();
    const el = e.currentTarget as HTMLElement;
    const area = el.parentElement;
    const h = Math.max(1, area?.getBoundingClientRect().height ?? 400);
    const startY = e.clientY;
    const startPct = favPct;
    el.setPointerCapture(e.pointerId);
    document.body.style.userSelect = 'none';
    const move = (ev: PointerEvent) => {
      const delta = ((ev.clientY - startY) / h) * 100;
      favPct = Math.min(60, Math.max(10, startPct - delta));
    };
    const end = () => {
      el.removeEventListener('pointermove', move);
      el.removeEventListener('pointerup', end);
      el.removeEventListener('pointercancel', end);
      document.body.style.userSelect = '';
      try { localStorage.setItem('lterm.sftp.favPct', String(favPct)); } catch { /* ignore */ }
    };
    el.addEventListener('pointermove', move);
    el.addEventListener('pointerup', end);
    el.addEventListener('pointercancel', end);
  }

  const fmtSize = (n: number) => n >= 1073741824 ? (n / 1073741824).toFixed(2) + 'G'
    : n >= 1048576 ? (n / 1048576).toFixed(1) + 'M'
    : n >= 1024 ? (n / 1024).toFixed(0) + 'K' : String(n);
  const fmtDate = (t: number) => t ? new Date(t * 1000).toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' }) : '';

  // ls 风格的 rwx 九位；setuid/sticky 等特定位在 title 的八进制里体现
  const fmtRwx = (mode: number | null | undefined, kind: string) => {
    if (mode == null) return '';
    const bits = 'rwxrwxrwx';
    let s = '';
    for (let i = 0; i < 9; i++) s += (mode >> (8 - i)) & 1 ? bits[i] : '-';
    return kind + s;
  };
  const kindOf = (en: Entry) => en.is_link ? 'l' : en.is_dir ? 'd' : '-';
  const iconOf = (en: Entry) => en.is_dir ? '📁' : '📄';
  const linkTip = (en: Entry) => '软链接' + (en.is_dir ? '（指向目录）' : '（目标类型未能确认，双击会先按目录尝试）');
  const fmtOctal = (mode: number | null | undefined) => (mode == null ? '' : '0' + (mode & 0o7777).toString(8).padStart(3, '0'));
  const fmtOwner = (en: Entry) => en.user ?? (en.uid != null ? String(en.uid) : '');
  const fmtGroup = (en: Entry) => en.group ?? (en.gid != null ? String(en.gid) : '');

  // 目录始终排在文件前并按名称排列；点击表头只在文件之间切换排序
  function cmpName(a: Entry, b: Entry) {
    return a.name.localeCompare(b.name, 'zh-CN', { numeric: true, sensitivity: 'base' });
  }
  function sortEntries(list: Entry[], sort: SortState): Entry[] {
    return [...list].sort((a, b) => {
      if (a.is_dir && b.is_dir) return cmpName(a, b);
      if (a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
      let r = 0;
      if (sort.key === 'name') r = cmpName(a, b);
      else if (sort.key === 'size') r = a.size - b.size;
      else if (sort.key === 'owner') r = fmtOwner(a).localeCompare(fmtOwner(b), 'zh-CN', { numeric: true, sensitivity: 'base' });
      else r = a.modified - b.modified;
      if (r === 0) return cmpName(a, b);
      return r * sort.dir;
    });
  }
  function toggleSort(which: 'local' | 'remote', key: SortKey) {
    const cur = which === 'local' ? localSort : remoteSort;
    const next: SortState = { key, dir: cur.key === key ? (cur.dir === 1 ? -1 : 1) : 1 };
    if (which === 'local') localSort = next;
    else remoteSort = next;
  }
  const sortMark = (s: SortState, key: SortKey) => (s.key === key ? (s.dir === 1 ? ' ▲' : ' ▼') : '');

  function localSep(p: string) { return /^[a-zA-Z]:|\\/.test(p) ? '\\' : '/'; }
  function joinLocal(dir: string, name: string) {
    const sep = localSep(dir);
    return dir.endsWith(sep) ? dir + name : dir + sep + name;
  }
  function joinPosix(dir: string, name: string) {
    return dir.endsWith('/') ? dir + name : dir + '/' + name;
  }
  function parentLocal(p: string) {
    const sep = localSep(p);
    const trimmed = p.replace(/[\\/]+$/, '');
    const i = trimmed.lastIndexOf(sep);
    if (i <= 0) return trimmed + sep;
    return trimmed.slice(0, i + 1);
  }
  function parentPosix(p: string) {
    const t = p.replace(/\/+$/, '');
    const i = t.lastIndexOf('/');
    return i <= 0 ? '/' : t.slice(0, i + 1);
  }
  function base(p: string) { return p.split(/[\\/]/).filter(Boolean).pop() ?? p; }

  async function ensureOpen() {
    if (ready) return;
    if (preAuthenticated) { ready = true; return; }
    const chain = await invoke<ChainHop[]>('get_proxy_chain', { profileId });
    const pwMap: Record<string, string> = {};
    if (password) pwMap[profileId] = password;
    for (const h of chain) {
      if (h.id === profileId && password) continue;
      if (h.has_saved_secret) continue;
      const label = hopPromptLabel(h);
      if (!label) continue;
      const pw = prompt(label);
      if (pw === null) throw new Error('已取消');
      pwMap[h.id] = pw;
    }
    await invoke('sftp_open', { sid, profileId, password, proxyPasswords: pwMap });
    ready = true;
  }

  function saveState() {
    invoke('set_dir_state', { profileId, local: localPath || null, remote: remotePath || null }).catch(() => {});
  }

  async function loadLocal(path?: string, quiet = false): Promise<boolean> {
    const p = path ?? localPath;
    menu = null;
    emptyMenu = null;
    renaming = null;
    try {
      const r = await invoke<{ name: string; path: string; size: number; is_dir: boolean; modified: number }[]>('local_list', { path: p });
      localPath = p;
      localEntries = r as Entry[];
      localSel = new Set();
      localAnchor = null;
      saveState();
      return true;
    } catch (e) { if (!quiet) error = String(e); return false; }
  }

  async function loadRemote(path?: string, quiet = false): Promise<boolean> {
    const p = path ?? remotePath;
    menu = null;
    emptyMenu = null;
    renaming = null;
    try {
      const r = await invoke<Entry[]>('sftp_list', { sid, path: p });
      remotePath = p;
      remoteEntries = r;
      remoteSel = new Set();
      remoteAnchor = null;
      saveState();
      return true;
    } catch (e) { if (!quiet) error = String(e); return false; }
  }

  async function init() {
    error = '';
    try {
      await ensureOpen();
      const st = await invoke<DirState>('get_dir_state', { profileId });
      localHist = st.localHist ?? [];
      remoteHist = st.remoteHist ?? [];
      if (!(st.local && await loadLocal(st.local, true))) {
        await loadLocal(await invoke<string>('local_home'));
      }
      let startOk = false;
      if (st.remote) startOk = await loadRemote(st.remote, true);
      if (!startOk) {
        startOk = await loadRemote('.', true);
        if (startOk) {
          try { remotePath = await invoke<string>('sftp_canonicalize', { sid, path: remotePath }); } catch { /* 保留原路径 */ }
        }
      }
    } catch (e) { error = String(e); }
  }
  init();
  // 面板重开后恢复编辑会话列表（不依赖 SFTP 已打开）
  function restoreEdits() {
    invoke<EditInfo[]>('sftp_edit_list', { sid }).then((r) => { edits = r; }).catch(() => {});
  }
  restoreEdits();

  listen<{ id: string; done: number; total: number }>('sftp-progress', (ev) => {
    const t = transfers.find((x) => x.id === ev.payload.id);
    if (t) { t.done = ev.payload.done; t.total = ev.payload.total; }
  }).then((u) => unlisten.push(u));
  listen<{ id: string; ok: boolean; error: string }>('sftp-done', (ev) => {
    const t = transfers.find((x) => x.id === ev.payload.id);
    if (t) {
      t.state = ev.payload.ok ? 'ok' : 'err';
      t.error = ev.payload.error;
      if (ev.payload.ok) {
        // 传成功才算历史目录，浏览路过不算
        localHist = withHist(localHist, t.fromLocal);
        remoteHist = withHist(remoteHist, t.fromRemote);
        invoke('note_transfer_dirs', { profileId, local: t.fromLocal, remote: t.fromRemote, keep: cap() }).catch(() => {});
        refreshAfter(t);
      }
    }
  }).then((u) => unlisten.push(u));
  listen<EditInfo>('sftp-edit-status', (ev) => {
    const prev = edits.find((e) => e.edit_id === ev.payload.edit_id);
    upsertEdit(ev.payload);
    // 同步回远端后刷当前目录的 mtime/size（400ms 内的多次事件合并成一次）
    const changed = !prev || prev.status !== 'synced' || prev.mtime !== ev.payload.mtime;
    if (ev.payload.status === 'synced' && changed && inShownRemoteDir(ev.payload.remote)) {
      clearTimeout(editRefreshTimer);
      editRefreshTimer = setTimeout(() => { void loadRemote(undefined, true); }, 400);
    }
  }).then((u) => unlisten.push(u));

  // 传输成功后刷「目标那一端」：上传刷远端、下载刷本地，省得手工点 ⟳
  let refreshTimer: ReturnType<typeof setTimeout> | undefined;
  function refreshAfter(t: Transfer) {
    clearTimeout(refreshTimer);
    // 批量传输合并成一次刷新
    refreshTimer = setTimeout(() => {
      // 只在用户仍停在发起传输的那个目录时刷，否则会把人从别处拽回去
      if (t.dir === 'up' && remotePath === t.fromRemote) void loadRemote(undefined, true);
      else if (t.dir === 'down' && localPath === t.fromLocal) void loadLocal(undefined, true);
    }, 300);
  }

  // ---- 远端临时文件编辑会话 ----
  let editRefreshTimer: ReturnType<typeof setTimeout> | undefined;
  function upsertEdit(info: EditInfo) {
    const i = edits.findIndex((e) => e.edit_id === info.edit_id);
    if (i >= 0) edits[i] = info; else edits = [...edits, info];
  }
  // 文件所在远端目录是否就是当前显示目录
  function inShownRemoteDir(file: string) {
    const norm = (p: string) => p.replace(/\/+$/, '') || '/';
    return norm(parentPosix(file)) === norm(remotePath);
  }
  function statusLabel(ed: EditInfo) {
    switch (ed.status) {
      case 'synced': return `已同步 ${new Date(ed.mtime * 1000).toLocaleTimeString('zh-CN', { hour12: false })}`;
      case 'syncing': return '同步中…';
      case 'conflict': return '⚠ 远端已变化';
      case 'error': return `✗ ${ed.message || '同步失败'}`;
      case 'missing': return '⚠ 临时文件不存在';
      default: return ed.status;
    }
  }
  async function openEdit(ed: EditInfo) {
    try { await invoke('open_with_editor', { path: ed.local_path }); } catch (e) { error = String(e); }
  }
  async function syncEdit(ed: EditInfo, force = false) {
    try {
      const out = await invoke<EditUploadOutcome>('sftp_edit_upload', { sid, editId: ed.edit_id, force });
      if (out.conflict) { upsertEdit({ ...ed, status: 'conflict', message: '远端文件已被修改' }); }
    } catch (e) { error = String(e); }
  }
  const forceSync = (ed: EditInfo) => syncEdit(ed, true);
  async function endEdit(ed: EditInfo, finalUpload: boolean) {
    try {
      await invoke('sftp_edit_end', { sid, editId: ed.edit_id, finalUpload });
      edits = edits.filter((x) => x.edit_id !== ed.edit_id);
    } catch (e) { error = String(e); } // 冲突时后端保留会话，别从列表里删掉
  }

  function pickHist(which: 'local' | 'remote', path: string) {
    openHist = '';
    which === 'local' ? loadLocal(path) : loadRemote(path);
  }

  const entriesOf = (which: 'local' | 'remote') => (which === 'local' ? localView : remoteView);

  function setSel(which: 'local' | 'remote', next: Set<string>, anchor: string | null) {
    if (which === 'local') { localSel = next; localAnchor = anchor; }
    else { remoteSel = next; remoteAnchor = anchor; }
  }

  // ---- 文件右键菜单（两侧列表共用） ----
  const CTX_W = 180, CTX_H = 360;
  function openMenu(e: MouseEvent, which: 'local' | 'remote', en: Entry) {
    e.preventDefault();
    e.stopPropagation();
    const sel = which === 'local' ? localSel : remoteSel;
    // 右键未选中的行：选择切到这一行；右键已选中的行：保留多选
    if (!sel.has(en.path)) setSel(which, new Set([en.path]), en.path);
    emptyMenu = null;
    menu = {
      x: Math.max(4, Math.min(e.clientX, window.innerWidth - CTX_W)),
      y: Math.max(4, Math.min(e.clientY, window.innerHeight - CTX_H)),
      which, entry: en,
    };
  }

  // 右键空白处：只给「新建目录 / 粘贴」，粘贴到该侧当前目录
  function openEmptyMenu(e: MouseEvent, which: 'local' | 'remote') {
    e.preventDefault();
    e.stopPropagation();
    menu = null;
    emptyMenu = {
      x: Math.max(4, Math.min(e.clientX, window.innerWidth - CTX_W)),
      y: Math.max(4, Math.min(e.clientY, window.innerHeight - 90)),
      which,
    };
  }

  async function menuEdit() {
    const m = menu;
    if (!m || m.entry.is_dir) return;
    menu = null;
    error = '';
    try {
      if (m.which === 'local') {
        await invoke('open_with_editor', { path: m.entry.path });
        return;
      }
      await ensureOpen();
      const info = await invoke<EditInfo>('sftp_edit_begin', { sid, remote: m.entry.path });
      upsertEdit(info);
      await invoke('open_with_editor', { path: info.local_path });
    } catch (e) { error = String(e); }
  }

  function menuOpenLocalExplorer() {
    const m = menu;
    menu = null;
    if (!m || m.which !== 'local') return;
    invoke('open_in_file_manager', { path: m.entry.path }).catch((e) => { error = String(e); });
  }

  function menuCopy(kind: 'name' | 'path') {
    const m = menu;
    if (!m) return;
    menu = null;
    const sel = m.which === 'local' ? localSel : remoteSel;
    const items = entriesOf(m.which).filter((x) => sel.has(x.path));
    const list = items.length ? items : [m.entry];
    const text = list.map((x) => (kind === 'name' ? x.name : x.path)).join('\n');
    invoke('clipboard_write', { text }).catch((e) => { error = String(e); });
  }

  // ---- 站内复制/剪切/粘贴 ----
  function menuClip(mode: 'copy' | 'cut') {
    const m = menu;
    menu = null;
    if (!m) return;
    const sel = m.which === 'local' ? localSel : remoteSel;
    const items = entriesOf(m.which).filter((e) => sel.has(e.path));
    if (!items.length) return;
    clip = { side: m.which, mode, paths: items.map((e) => e.path) };
  }

  async function namesIn(side: 'local' | 'remote', dir: string): Promise<string[]> {
    try {
      if (side === 'local') {
        const list = await invoke<{ name: string }[]>('local_list', { path: dir });
        return list.map((e) => e.name);
      }
      const list = await invoke<Entry[]>('sftp_list', { sid, path: dir });
      return list.map((e) => e.name);
    } catch {
      return [];
    }
  }

  async function menuPaste() {
    const m = menu;
    const em = emptyMenu;
    menu = null;
    emptyMenu = null;
    const c = clip;
    const which = m?.which ?? em?.which;
    if (!c || !which || c.side !== which) return;
    const side = which;
    const dest = m
      ? (m.entry.is_dir ? m.entry.path : (side === 'local' ? parentLocal(m.entry.path) : parentPosix(m.entry.path)))
      : (side === 'local' ? localPath : remotePath);
    const join = side === 'local' ? joinLocal : joinPosix;
    const sepOf = (p: string) => (side === 'local' ? localSep(p) : '/');
    const inside = (parent: string, child: string) => {
      const sep = sepOf(parent);
      return child === parent || child.startsWith(parent.endsWith(sep) ? parent : parent + sep);
    };
    const tasks = c.paths
      .map((from) => ({ from, name: base(from), to: join(dest, base(from)) }))
      .filter((t) => t.to !== t.from);
    if (!tasks.length) { error = '目标目录与源相同'; return; }
    if (tasks.some((t) => inside(t.from, dest))) {
      error = '不能复制/移动到自身或其子目录';
      return;
    }
    const existing = await namesIn(side, dest);
    const conflicts = tasks.map((t) => t.name).filter((n) => existing.includes(n));
    if (conflicts.length) {
      const names = conflicts.slice(0, 5).join('、') + (conflicts.length > 5 ? `… 共 ${conflicts.length} 项` : '');
      if (!confirm(`粘贴会覆盖同名 ${conflicts.length} 项：${names}。是否继续？`)) return;
    }
    const fails: string[] = [];
    for (const t of tasks) {
      try {
        if (conflicts.includes(t.name)) {
          if (side === 'local') await invoke('local_remove', { path: t.to, recursive: true });
          else await invoke('sftp_remove', { sid, path: t.to, recursive: true });
        }
        if (c.mode === 'cut') {
          if (side === 'local') await invoke('local_rename', { from: t.from, to: t.to });
          else await invoke('sftp_rename', { sid, from: t.from, to: t.to });
        } else if (side === 'local') {
          await invoke('local_copy_path', { from: t.from, to: t.to });
        } else {
          await invoke('sftp_copy_path', { sid, from: t.from, to: t.to });
        }
      } catch (e) {
        fails.push(`${t.name}: ${e}`);
      }
    }
    if (c.mode === 'cut') clip = null;
    if (side === 'local') await loadLocal(); else await loadRemote();
    if (fails.length) error = `部分操作失败：${fails[0]}`;
  }

  // ---- 其余菜单动作（把原先底部按钮收进右键菜单） ----
  function menuMkdir() {
    const w = menu?.which ?? emptyMenu?.which;
    menu = null;
    emptyMenu = null;
    if (w === 'local') void mkdirLocal();
    else if (w === 'remote') void mkdirRemote();
  }
  function menuDelete() {
    const w = menu?.which;
    menu = null;
    if (w) void del(w);
  }
  function menuRename() {
    const w = menu?.which;
    menu = null;
    if (w) void rename(w);
  }
  function menuTransfer() {
    const w = menu?.which;
    menu = null;
    if (w === 'local') uploadSelected();
    else if (w === 'remote') downloadSelected();
  }

  // ---- 收藏文件夹（本地全局，远端按 profile 存） ----
  function favTargets(which: 'local' | 'remote', fallback: string): string[] {
    const sel = which === 'local' ? localSel : remoteSel;
    const dirs = entriesOf(which).filter((e) => sel.has(e.path) && e.is_dir).map((e) => e.path);
    const list = dirs.length ? dirs : [fallback];
    return [...new Set(list.map(normFav))];
  }
  function menuFavAll(which: 'local' | 'remote', fallback: string): boolean {
    const cur = which === 'local' ? localFavs : remoteFavs;
    const targets = favTargets(which, fallback);
    return targets.length > 0 && targets.every((t) => cur.includes(t));
  }
  function menuFavorite() {
    const m = menu;
    menu = null;
    if (!m) return;
    const fallback = m.which === 'local' ? localPath : remotePath;
    const targets = favTargets(m.which, fallback);
    const cur = m.which === 'local' ? localFavs : remoteFavs;
    const missing = targets.filter((t) => !cur.includes(t));
    if (missing.length) setFavs(m.which, [...new Set([...missing, ...cur])]);
  }
  function removeFav(which: 'local' | 'remote', path: string) {
    const cur = which === 'local' ? localFavs : remoteFavs;
    setFavs(which, cur.filter((p) => p !== path));
  }
  function openFav(which: 'local' | 'remote', path: string) {
    if (which === 'local') void loadLocal(path);
    else void loadRemote(path);
  }

  $effect(() => {
    if (!menu && !emptyMenu) return;
    // 捕获阶段：菜单开着时点别处、按 Esc、滚动或窗口尺寸变化都要能关
    const close = () => { menu = null; emptyMenu = null; };
    const away = (e: PointerEvent) => {
      const t = e.target as HTMLElement | null;
      if (menuEl && t && menuEl.contains(t)) return;
      close();
    };
    const esc = (e: KeyboardEvent) => { if (e.key === 'Escape') close(); };
    window.addEventListener('pointerdown', away, true);
    window.addEventListener('keydown', esc, true);
    window.addEventListener('resize', close);
    window.addEventListener('scroll', close, true);
    return () => {
      window.removeEventListener('pointerdown', away, true);
      window.removeEventListener('keydown', esc, true);
      window.removeEventListener('resize', close);
      window.removeEventListener('scroll', close, true);
    };
  });

  function toggleSel(which: 'local' | 'remote', path: string, e: MouseEvent) {
    const sel = which === 'local' ? localSel : remoteSel;
    const anchor = which === 'local' ? localAnchor : remoteAnchor;
    const paths = entriesOf(which).map((x) => x.path);
    const a = anchor ? paths.indexOf(anchor) : -1;
    if (e.shiftKey && a >= 0) {
      // Shift 是「从锚点拉到这一行」：整段替换当前选择，锚点不动，方便接着往下拉
      const b = paths.indexOf(path);
      setSel(which, new Set(paths.slice(Math.min(a, b), Math.max(a, b) + 1)), anchor);
      return;
    }
    const next = new Set(sel);
    if (e.ctrlKey || e.metaKey) {
      if (next.has(path)) next.delete(path); else next.add(path);
    } else {
      next.clear(); next.add(path);
    }
    setSel(which, next, path);
  }

  function selectAll(which: 'local' | 'remote') {
    const paths = entriesOf(which).map((x) => x.path);
    setSel(which, new Set(paths), paths[0] ?? null);
  }

  // Ctrl+A 只挂在列表子树上：终端里的 Ctrl+A 由 xterm 自己的输入区收，
  // 路径框里的 Ctrl+A 仍是浏览器原生的全选文字
  function listKey(e: KeyboardEvent, which: 'local' | 'remote') {
    if (e.key === 'F2') { e.preventDefault(); rename(which); return; }
    if (!(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== 'a') return;
    if ((e.target as HTMLElement | null)?.tagName === 'INPUT') return;
    e.preventDefault();
    selectAll(which);
  }

  function entryDbl(which: 'local' | 'remote', en: Entry) {
    if (en.is_dir) {
      which === 'local' ? loadLocal(en.path) : loadRemote(en.path);
    } else if (which === 'local') {
      uploadSelected();
    } else if (en.is_link) {
      // 列表里没能解析出链接目标类型时（老服务端 / 目录权限受限），先按目录进，
      // 进不去再按文件下载，两头都不会卡住
      void loadRemote(en.path, true).then((ok) => {
        if (ok) return;
        remoteSel = new Set([en.path]);
        remoteAnchor = en.path;
        downloadSelected();
      });
    } else {
      downloadSelected();
    }
  }

  function newTransfer(id: string, path: string, dir: 'up' | 'down'): Transfer {
    const t: Transfer = { id, label: base(path), dir, done: 0, total: 0, state: 'run', fromLocal: localPath, fromRemote: remotePath };
    transfers = [...transfers.filter((x) => x.id !== id), t];
    return t;
  }

  // 后端遇到同名文件是直接截断覆盖的，所以起传输前拿对面那份已加载的列表比一次名字
  function askOverwrite(dir: 'up' | 'down', names: string[]): boolean {
    if (!confirmOverwrite) return true;
    const exist = dir === 'up' ? remoteEntries : localEntries;
    const hit = names.filter((n) => exist.some((e) => e.name === n));
    if (!hit.length) return true;
    return confirm(`${dir === 'up' ? '上传' : '下载'}会覆盖同名 ${hit.length} 项：${hit.slice(0, 5).join('、')}${hit.length > 5 ? '…' : ''}。要继续吗？`);
  }

  async function uploadSelected() {
    error = '';
    const items = [...localSel].map((p) => localEntries.find((x) => x.path === p)).filter((x): x is Entry => !!x);
    if (!items.length || !askOverwrite('up', items.map((e) => e.name))) return;
    try { await ensureOpen(); } catch (e) { error = String(e); return; }
    for (const en of items) {
      const target = joinPosix(remotePath, en.name);
      const id = `${instanceTag}:${target}`;
      newTransfer(id, target, 'up');
      invoke('sftp_transfer', { req: { sid, transfer_id: id, from: en.path, to: target }, download: false })
        .catch((e) => { const t = transfers.find((x) => x.id === id); if (t) { t.state = 'err'; t.error = String(e); } });
    }
  }

  async function downloadSelected() {
    error = '';
    const items = [...remoteSel].map((p) => remoteEntries.find((x) => x.path === p)).filter((x): x is Entry => !!x);
    if (!items.length || !askOverwrite('down', items.map((e) => e.name))) return;
    try { await ensureOpen(); } catch (e) { error = String(e); return; }
    for (const en of items) {
      const target = joinLocal(localPath, en.name);
      const id = `${instanceTag}:${target}`;
      newTransfer(id, target, 'down');
      invoke('sftp_transfer', { req: { sid, transfer_id: id, from: en.path, to: target }, download: true })
        .catch((e) => { const t = transfers.find((x) => x.id === id); if (t) { t.state = 'err'; t.error = String(e); } });
    }
  }

  async function cancelTransfer(t: Transfer) {
    try { await invoke('sftp_cancel', { sid, transferId: t.id }); } catch (e) { error = String(e); }
  }

  function dirNamePrompt(): string | null {
    const name = prompt('新建目录名：')?.trim();
    if (!name) return null;
    if (name === '.' || name === '..' || /[\\/]/.test(name)) {
      error = '目录名不能包含路径分隔符，也不能是 . 或 ..';
      return null;
    }
    return name;
  }

  async function mkdirRemote() {
    const name = dirNamePrompt();
    if (!name) return;
    try {
      await invoke('sftp_mkdir', { sid, path: joinPosix(remotePath, name) });
      await loadRemote();
    } catch (e) { error = String(e); }
  }

  async function mkdirLocal() {
    const name = dirNamePrompt();
    if (!name) return;
    try {
      await invoke('local_mkdir', { path: joinLocal(localPath, name) });
      await loadLocal();
    } catch (e) { error = String(e); }
  }

  async function del(which: 'local' | 'remote') {
    const sel = which === 'local' ? localSel : remoteSel;
    const entries = entriesOf(which);
    const items = [...sel].map((p) => entries.find((x) => x.path === p)).filter((x): x is Entry => !!x);
    if (!items.length) return;
    if (confirmDelete) {
      // 多选只问一次，所以要把「有多少项、里面有目录」讲清楚
      const dirs = items.filter((e) => e.is_dir).length;
      const names = items.slice(0, 5).map((e) => e.name).join('、');
      const more = items.length > 5 ? `… 共 ${items.length} 项` : '';
      if (!confirm(`删除 ${names}${more}${dirs ? `（其中 ${dirs} 个目录连内容一起删）` : ''}？`)) return;
    }
    for (const en of items) {
      try {
        if (which === 'remote') await invoke('sftp_remove', { sid, path: en.path, recursive: en.is_dir });
        else await invoke('local_remove', { path: en.path, recursive: en.is_dir });
      } catch (e) { error = String(e); }
    }
    which === 'local' ? await loadLocal() : await loadRemote();
  }

  async function rename(which: 'local' | 'remote') {
    const sel = which === 'local' ? localSel : remoteSel;
    if (sel.size !== 1) { error = '请选择一个条目重命名'; return; }
    const p = [...sel][0];
    const en = entriesOf(which).find((e) => e.path === p);
    if (!en) { error = '请选择一个条目重命名'; return; }
    menu = null;
    emptyMenu = null;
    renaming = { side: which, path: en.path, name: en.name };
    await tick();
    renameEl?.focus();
    renameEl?.select();
  }

  async function commitRename() {
    const r = renaming;
    if (!r) return;
    renaming = null;
    const name = r.name.trim();
    if (!name || name === base(r.path)) return;
    if (name === '.' || name === '..' || /[\\/]/.test(name)) {
      error = '名称不能包含路径分隔符，也不能是 . 或 ..';
      return;
    }
    try {
      if (r.side === 'remote') await invoke('sftp_rename', { sid, from: r.path, to: joinPosix(parentPosix(r.path), name) });
      else await invoke('local_rename', { from: r.path, to: joinLocal(parentLocal(r.path), name) });
      r.side === 'local' ? await loadLocal() : await loadRemote();
    } catch (e) {
      error = String(e);
    }
  }

  // 拖拽上传：Tauri 窗口级事件提供 native 文件路径
  import { getCurrentWindow } from '@tauri-apps/api/window';
  getCurrentWindow().onDragDropEvent((ev) => {
    if (ev.payload.type === 'drop') {
      if (!askOverwrite('up', ev.payload.paths.map((p) => base(p)))) return;
      for (const path of ev.payload.paths) {
        const name = base(path);
        const target = joinPosix(remotePath, name);
        const id = `${instanceTag}:${target}`;
        newTransfer(id, target, 'up');
        ensureOpen()
          .then(() => invoke('sftp_transfer', { req: { sid, transfer_id: id, from: path, to: target }, download: false }))
          .catch((e) => { const t = transfers.find((x) => x.id === id); if (t) { t.state = 'err'; t.error = String(e); } });
      }
    }
  }).then((u) => unlisten.push(u));

  onDestroy(() => {
    clearTimeout(refreshTimer);
    clearTimeout(editRefreshTimer);
    for (const u of unlisten) u();
  });
</script>

<div class="browser">
  {#if error}
    <div class="err">{error} <button onclick={() => error = ''} aria-label="关闭提示">✕</button></div>
  {/if}
  <div class="workspace">
  <div class="panes" style:flex={`${100 - favPct} 1 0`}>
    <div class="pane">
      <div class="pathbar">
        <span class="tag">本地</span>
        <button onclick={() => loadLocal(parentLocal(localPath))} title="上一级">↑</button>
        <input class="path" value={localPath} aria-label="本地路径"
               onkeydown={(e) => e.key === 'Enter' && loadLocal((e.target as HTMLInputElement).value)} />
        <button onclick={() => loadLocal()} title="刷新">⟳</button>
        <button class="hbtn" disabled={!localHist.length} title="历史目录（传过的）" aria-label="本地历史目录"
                onclick={() => openHist = openHist === 'local' ? '' : 'local'}>▾</button>
        {#if openHist === 'local'}
          <div class="histscrim" role="presentation" onclick={() => openHist = ''}></div>
          <ul class="histpop" role="menu" aria-label="本地历史目录">
            {#each localHist as p (p)}
              <li role="menuitem" tabindex={0} onclick={() => pickHist('local', p)}
                  onkeydown={(e) => e.key === 'Enter' && pickHist('local', p)} title={p}>{p}</li>
            {/each}
          </ul>
        {/if}
      </div>
      <div class="colhead">
        <span class="ico"></span>
        {#if wide}
          <span class="fperm">权限</span>
          <button type="button" class="ch fown" class:on={localSort.key === 'owner'}
                  onclick={() => toggleSort('local', 'owner')} title="按所有者排序（再点切换顺序/倒序）">所有者{sortMark(localSort, 'owner')}</button>
        {/if}
        <button type="button" class="ch ch-name" class:on={localSort.key === 'name'}
                onclick={() => toggleSort('local', 'name')} title="按名称排序（再点切换顺序/倒序）">名称{sortMark(localSort, 'name')}</button>
        <button type="button" class="ch fsize" class:on={localSort.key === 'size'}
                onclick={() => toggleSort('local', 'size')} title="按大小排序（再点切换顺序/倒序）">大小{sortMark(localSort, 'size')}</button>
        <button type="button" class="ch fdate" class:on={localSort.key === 'time'}
                onclick={() => toggleSort('local', 'time')} title="按修改时间排序（再点切换顺序/倒序）">时间{sortMark(localSort, 'time')}</button>
      </div>
      <ul role="listbox" aria-label="本地文件列表" onkeydown={(e) => listKey(e, 'local')}
          oncontextmenu={(e) => openEmptyMenu(e, 'local')}>
        {#each localView as en (en.path)}
          <li class:selected={localSel.has(en.path)} role="option" aria-selected={localSel.has(en.path)} tabindex={0}
              oncontextmenu={(e) => openMenu(e, 'local', en)}
              onclick={(e) => toggleSel('local', en.path, e)}
              onkeydown={(e) => e.key === 'Enter' && entryDbl('local', en)}
              ondblclick={() => entryDbl('local', en)}>
            <span class="ico" class:link={en.is_link} title={en.is_link ? linkTip(en) : undefined}>{iconOf(en)}</span>
            {#if wide}
              <span class="fperm" title={fmtOctal(en.mode)}>{fmtRwx(en.mode, kindOf(en))}</span>
              <span class="fown" title={`${fmtOwner(en)}:${fmtGroup(en)}`}>{fmtOwner(en)}</span>
            {/if}
            {#if renaming && renaming.side === 'local' && renaming.path === en.path}
              <input class="renamein" bind:this={renameEl} bind:value={renaming.name}
                     onkeydown={(e) => { e.stopPropagation(); if (e.key === 'Enter') { e.preventDefault(); void commitRename(); } else if (e.key === 'Escape') { e.preventDefault(); renaming = null; } }}
                     onblur={() => void commitRename()}
                     onclick={(e) => e.stopPropagation()} onmousedown={(e) => e.stopPropagation()} ondblclick={(e) => e.stopPropagation()} />
            {:else}
              <span class="fname" title={en.path}>{en.name}</span>
            {/if}
            <span class="fsize">{en.is_dir ? '' : fmtSize(en.size)}</span>
            <span class="fdate">{fmtDate(en.modified)}</span>
          </li>
        {/each}
      </ul>
    </div>
    <div class="pane">
      <div class="pathbar">
        <span class="tag">远端</span>
        <button onclick={() => loadRemote(parentPosix(remotePath))} title="上一级">↑</button>
        <input class="path" value={remotePath} aria-label="远端路径"
               onkeydown={(e) => e.key === 'Enter' && loadRemote((e.target as HTMLInputElement).value)} />
        <button onclick={() => loadRemote()} title="刷新">⟳</button>
        <button class="hbtn" disabled={!remoteHist.length} title="历史目录（传过的）" aria-label="远端历史目录"
                onclick={() => openHist = openHist === 'remote' ? '' : 'remote'}>▾</button>
        {#if openHist === 'remote'}
          <div class="histscrim" role="presentation" onclick={() => openHist = ''}></div>
          <ul class="histpop" role="menu" aria-label="远端历史目录">
            {#each remoteHist as p (p)}
              <li role="menuitem" tabindex={0} onclick={() => pickHist('remote', p)}
                  onkeydown={(e) => e.key === 'Enter' && pickHist('remote', p)} title={p}>{p}</li>
            {/each}
          </ul>
        {/if}
      </div>
      <div class="colhead">
        <span class="ico"></span>
        {#if wide}
          <span class="fperm">权限</span>
          <button type="button" class="ch fown" class:on={remoteSort.key === 'owner'}
                  onclick={() => toggleSort('remote', 'owner')} title="按所有者排序（再点切换顺序/倒序）">所有者{sortMark(remoteSort, 'owner')}</button>
        {/if}
        <button type="button" class="ch ch-name" class:on={remoteSort.key === 'name'}
                onclick={() => toggleSort('remote', 'name')} title="按名称排序（再点切换顺序/倒序）">名称{sortMark(remoteSort, 'name')}</button>
        <button type="button" class="ch fsize" class:on={remoteSort.key === 'size'}
                onclick={() => toggleSort('remote', 'size')} title="按大小排序（再点切换顺序/倒序）">大小{sortMark(remoteSort, 'size')}</button>
        <button type="button" class="ch fdate" class:on={remoteSort.key === 'time'}
                onclick={() => toggleSort('remote', 'time')} title="按修改时间排序（再点切换顺序/倒序）">时间{sortMark(remoteSort, 'time')}</button>
      </div>
      <ul role="listbox" aria-label="远端文件列表" onkeydown={(e) => listKey(e, 'remote')}
          oncontextmenu={(e) => openEmptyMenu(e, 'remote')}>
        {#each remoteView as en (en.path)}
          <li class:selected={remoteSel.has(en.path)} role="option" aria-selected={remoteSel.has(en.path)} tabindex={0}
              oncontextmenu={(e) => openMenu(e, 'remote', en)}
              onclick={(e) => toggleSel('remote', en.path, e)}
              onkeydown={(e) => e.key === 'Enter' && entryDbl('remote', en)}
              ondblclick={() => entryDbl('remote', en)}>
            <span class="ico" class:link={en.is_link} title={en.is_link ? linkTip(en) : undefined}>{iconOf(en)}</span>
            {#if wide}
              <span class="fperm" title={fmtOctal(en.mode)}>{fmtRwx(en.mode, kindOf(en))}</span>
              <span class="fown" title={`${fmtOwner(en)}:${fmtGroup(en)}`}>{fmtOwner(en)}</span>
            {/if}
            {#if renaming && renaming.side === 'remote' && renaming.path === en.path}
              <input class="renamein" bind:this={renameEl} bind:value={renaming.name}
                     onkeydown={(e) => { e.stopPropagation(); if (e.key === 'Enter') { e.preventDefault(); void commitRename(); } else if (e.key === 'Escape') { e.preventDefault(); renaming = null; } }}
                     onblur={() => void commitRename()}
                     onclick={(e) => e.stopPropagation()} onmousedown={(e) => e.stopPropagation()} ondblclick={(e) => e.stopPropagation()} />
            {:else}
              <span class="fname" title={en.path}>{en.name}</span>
            {/if}
            <span class="fsize">{en.is_dir ? '' : fmtSize(en.size)}</span>
            <span class="fdate">{fmtDate(en.modified)}</span>
          </li>
        {:else}
          <li class="empty">…</li>
        {/each}
      </ul>
    </div>
  </div>
  <div class="hsplit" role="separator" aria-orientation="horizontal" title="拖动调整收藏区高度"
       onpointerdown={startFavResize}></div>
  <div class="favs" style:flex={`${favPct} 1 0`} aria-label="收藏文件夹">
    <div class="favcol">
      <div class="favhead">本地收藏</div>
      <div class="favlist">
        {#if !localFavs.length}<span class="favempty">右键文件夹可收藏，双击跳转</span>{/if}
        {#each localFavs as p (p)}
          <div class="favitem" title={`本地：${p}`}>
            <button type="button" class="favmain" ondblclick={() => openFav('local', p)}
                    onkeydown={(e) => { if (e.key === 'Enter') openFav('local', p); }}
                    title="双击转到该本地目录"><span class="favp">{p}</span></button>
            <button type="button" class="favx" onclick={() => removeFav('local', p)} title="取消收藏" aria-label={`取消收藏 ${p}`}>×</button>
          </div>
        {/each}
      </div>
    </div>
    <div class="favcol">
      <div class="favhead">远端收藏</div>
      <div class="favlist">
        {#if !remoteFavs.length}<span class="favempty">右键文件夹可收藏，双击跳转</span>{/if}
        {#each remoteFavs as p (p)}
          <div class="favitem" title={`远端：${p}`}>
            <button type="button" class="favmain" ondblclick={() => openFav('remote', p)}
                    onkeydown={(e) => { if (e.key === 'Enter') openFav('remote', p); }}
                    title="双击转到该远端目录"><span class="favp">{p}</span></button>
            <button type="button" class="favx" onclick={() => removeFav('remote', p)} title="取消收藏" aria-label={`取消收藏 ${p}`}>×</button>
          </div>
        {/each}
      </div>
    </div>
  </div>
  </div>

  {#if transfers.length}
    <div class="transfers">
      {#each transfers as t (t.id)}
        <div class="tr">
          <span class="dir">{t.dir === 'up' ? '↑' : '↓'}</span>
          <span class="label" title={t.id}>{t.label}</span>
          {#if t.state === 'run'}
            <div class="bar"><div class="fill" style:width={t.total ? (100 * t.done / t.total).toFixed(1) + '%' : '0%'}></div></div>
            <span class="pct">{t.total ? Math.round(100 * t.done / t.total) + '%' : fmtSize(t.done)}</span>
            <button onclick={() => cancelTransfer(t)}>取消</button>
          {:else if t.state === 'ok'}
            <span class="ok">✓ 完成</span>
            <button onclick={() => transfers = transfers.filter((x) => x !== t)}>✕</button>
          {:else}
            <span class="fail" title={t.error}>✗ {t.error || '失败'}</span>
            <button onclick={() => transfers = transfers.filter((x) => x !== t)}>✕</button>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
  {#if edits.length}
    <div class="edits">
      {#each edits as ed (ed.edit_id)}
        <div class="ed">
          <span class="ed-name" title={ed.remote}>{base(ed.remote)}</span>
          <span class="ed-status" class:ok={ed.status === 'synced'} class:warn={ed.status === 'conflict' || ed.status === 'error'} class:busy={ed.status === 'syncing'}>
            {statusLabel(ed)}
          </span>
          <button onclick={() => openEdit(ed)}>打开</button>
          {#if ed.status === 'conflict'}
            <button onclick={() => forceSync(ed)}>强制覆盖</button>
            <button onclick={() => endEdit(ed, false)}>放弃并结束</button>
          {:else if ed.status === 'error'}
            <button onclick={() => syncEdit(ed)}>重试</button>
            <button onclick={() => endEdit(ed, false)}>结束</button>
          {:else if ed.status === 'missing'}
            <button onclick={() => endEdit(ed, false)}>结束</button>
          {:else}
            <button disabled={ed.status === 'syncing'} onclick={() => syncEdit(ed)}>同步</button>
            <button onclick={() => endEdit(ed, true)}>结束编辑</button>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
  {#if menu}
    <div class="ctxmenu" role="menu" aria-label="文件操作" bind:this={menuEl}
         style:left={menu.x + 'px'} style:top={menu.y + 'px'}>
      <button role="menuitem" class:off={menu.entry.is_dir} disabled={menu.entry.is_dir}
              title={menu.entry.is_dir ? '目录不能编辑' : '用外部编辑器打开'}
              onclick={menuEdit}>编辑（文本）</button>
      {#if menu.which === 'local'}
        <button role="menuitem" onclick={menuOpenLocalExplorer}>在资源管理器中打开</button>
      {/if}
      <div class="msep"></div>
      <button role="menuitem" onclick={() => menuClip('copy')}>复制</button>
      <button role="menuitem" onclick={() => menuClip('cut')}>剪切</button>
      <button role="menuitem" class:off={!clip || clip.side !== menu.which} disabled={!clip || clip.side !== menu.which}
              onclick={() => void menuPaste()}>粘贴</button>
      <button role="menuitem" onclick={() => menuCopy('name')}>复制文件名</button>
      <button role="menuitem" onclick={() => menuCopy('path')}>复制路径</button>
      {#if !menuFavAll(menu.which, menu.which === 'local' ? localPath : remotePath)}
        <button role="menuitem" onclick={menuFavorite}>收藏文件夹</button>
      {/if}
      <div class="msep"></div>
      <button role="menuitem" onclick={menuTransfer}>{menu.which === 'local' ? '上传' : '下载'}</button>
      <button role="menuitem" onclick={menuMkdir}>新建目录</button>
      <button role="menuitem" onclick={menuRename} title="重命名选中项（F2）">重命名</button>
      <button role="menuitem" onclick={menuDelete}>删除</button>
    </div>
  {:else if emptyMenu}
    <div class="ctxmenu" role="menu" aria-label="目录操作" bind:this={menuEl}
         style:left={emptyMenu.x + 'px'} style:top={emptyMenu.y + 'px'}>
      <button role="menuitem" onclick={menuMkdir}>新建目录</button>
      <button role="menuitem" class:off={!clip || clip.side !== emptyMenu.which}
              disabled={!clip || clip.side !== emptyMenu.which}
              onclick={() => void menuPaste()}>粘贴</button>
    </div>
  {/if}
</div>

<style>
  .browser { flex: 1; display: flex; flex-direction: column; min-height: 0; color: #ccc; font-size: 12px; }
  .err { padding: 4px 8px; background: #4a1d1d; color: #f0a0a0; display: flex; justify-content: space-between; }
  .err button { background: none; border: none; color: #f0a0a0; cursor: pointer; }
  .pane { flex: 1; display: flex; flex-direction: column; min-width: 0; border-right: 1px solid #2a2a2a; }
  .pane:last-child { border-right: none; }
  .pathbar { display: flex; gap: 3px; padding: 4px; border-bottom: 1px solid #2a2a2a; align-items: center; position: relative; }
  .tag { color: #8ab4f8; font-size: 11px; }
  .path { flex: 1; min-width: 0; padding: 3px 6px; border-radius: 4px; border: 1px solid #444; background: #222; color: #ddd; font-size: 11px; }
  .pathbar button { padding: 2px 7px; font-size: 11px; border-radius: 4px; border: 1px solid #444; background: #2a2a2a; color: #ccc; cursor: pointer; }
  .pane ul { list-style: none; margin: 0; padding: 0; overflow-y: auto; flex: 1; }
  .pane li { display: flex; gap: 6px; padding: 2px 8px; cursor: pointer; align-items: baseline; }
  .pane li:hover { background: #232323; }
  .pane li.selected { background: #2d4f60; }
  .pane li:focus-visible { outline: 2px solid #8ab4f8; outline-offset: -2px; }
  .ico { width: 14px; flex-shrink: 0; }
  /* 软链接：不换图标，在类型图标右下角叠一个小箭头角标，目录/文件都适用 */
  .ico.link { position: relative; }
  .ico.link::after { content: '↗\00FE0E'; position: absolute; right: -2px; bottom: -2px;
    font-size: 9px; line-height: 1; color: #8ab4f8; }
  .fname { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .renamein { flex: 1; min-width: 0; background: #1a1a1a; border: 1px solid #4c8bf5; border-radius: 3px; color: #eee;
    font: inherit; font-size: 12px; padding: 1px 4px; outline: none; }
  .fsize { width: 52px; flex-shrink: 0; text-align: right; color: #888; }
  .fperm { width: 78px; color: #86b386; font-family: monospace; flex-shrink: 0; }
  .fown { width: 88px; color: #8a93a6; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex-shrink: 0; }
  .colhead { display: flex; gap: 6px; padding: 2px 8px; color: #666; font-size: 11px; border-bottom: 1px solid #262626; }
  .colhead span { flex-shrink: 0; }
  .colhead .ch-name { flex: 1; }
  .colhead .ch { flex-shrink: 0; background: none; border: none; padding: 0; font: inherit; font-size: 11px; color: #888; cursor: pointer; }
  .colhead .ch:hover { color: #cfe1ff; }
  .colhead .ch.on { color: #8ab4f8; }
  .colhead .ch.ch-name { flex: 1; min-width: 0; text-align: left; }
  .colhead .ch.fown { text-align: left; }
  .fdate { width: 76px; flex-shrink: 0; text-align: right; color: #666; }
  .empty { color: #666; padding: 8px; }
  .workspace { flex: 1; min-height: 0; display: flex; flex-direction: column; }
  .panes { display: flex; min-height: 80px; }
  .hsplit { height: 5px; flex-shrink: 0; cursor: row-resize; background: #262626; border-top: 1px solid #1a1a1a; border-bottom: 1px solid #1a1a1a; }
  .hsplit:hover, .hsplit:active { background: #4c8bf5; }
  .favs { display: flex; min-height: 60px; background: #1b1b1b; border-top: 1px solid #333; overflow: hidden; }
  .favcol { flex: 1; min-width: 0; display: flex; flex-direction: column; }
  .favcol + .favcol { border-left: 1px solid #333; }
  .favhead { flex-shrink: 0; padding: 3px 8px; font-size: 11px; color: #8ab4f8; background: #181818; border-bottom: 1px solid #2a2a2a; }
  .favlist { flex: 1; min-height: 0; overflow-y: auto; overflow-x: hidden; padding: 3px 4px; display: flex; flex-direction: column; gap: 2px; }
  .favempty { padding: 6px 4px; color: #777; font-size: 11px; }
  .favitem { display: flex; align-items: center; flex-shrink: 0; background: #242424; border: 1px solid #343434; border-radius: 4px; }
  .favitem:hover { border-color: #4a4a4a; }
  .favmain { flex: 1; min-width: 0; display: flex; align-items: center; background: none; border: none; color: #ccc; font: inherit; font-size: 11.5px; padding: 3px 6px; cursor: pointer; text-align: left; }
  .favmain:hover { color: #fff; }
  .favp { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .favx { background: none; border: none; color: #888; cursor: pointer; padding: 0 6px; font-size: 12px; flex-shrink: 0; }
  .favx:hover { color: #e57373; }
  .msep { height: 1px; margin: 3px 4px; background: #3a3a3a; }
  .transfers { border-top: 1px solid #333; max-height: 130px; overflow-y: auto; padding: 4px; }
  .tr { display: flex; gap: 6px; align-items: center; padding: 2px 4px; }
  .dir { color: #8ab4f8; }
  .label { flex: 0 0 120px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .bar { flex: 1; height: 8px; background: #2a2a2a; border-radius: 4px; overflow: hidden; }
  .fill { height: 100%; background: #4c8bf5; }
  .pct { width: 40px; text-align: right; }
  .ok { color: #7cc47f; }
  .fail { color: #e57373; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 1; }
  .tr button { padding: 1px 8px; font-size: 11px; }
  /* 历史目录浮层：.pane ul / .pathbar button 的优先级更高，这里必须带上父级选择器 */
  .pathbar .hbtn { padding: 2px 6px; }
  .pathbar .hbtn:disabled { color: #555; cursor: default; }
  .histscrim { position: fixed; inset: 0; z-index: 30; }
  .pathbar .histpop { position: absolute; top: 30px; left: 4px; right: 4px; z-index: 31; margin: 0; padding: 2px;
    list-style: none; background: #232323; border: 1px solid #4a4a4a; border-radius: 6px;
    box-shadow: 0 8px 20px rgba(0, 0, 0, .5); max-height: 190px; overflow-y: auto; }
  .pathbar .histpop li { display: block; padding: 4px 8px; font-size: 11px; color: #ccc; cursor: pointer;
    white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .pathbar .histpop li:hover, .pathbar .histpop li:focus-visible { background: #2d4f60; outline: none; }
  .edits { border-top: 1px solid #333; max-height: 110px; overflow-y: auto; padding: 4px; }
  .ed { display: flex; gap: 6px; align-items: center; padding: 2px 4px; }
  .ed-name { flex: 0 0 120px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .ed-status { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: #999; }
  .ed-status.ok { color: #7cc47f; }
  .ed-status.warn { color: #e5a05a; }
  .ed-status.busy { color: #8ab4f8; }
  .ed button { padding: 1px 8px; font-size: 11px; }
  .ctxmenu { position: fixed; z-index: 70; min-width: 160px; max-height: calc(100vh - 12px); overflow-y: auto; background: #262626; border: 1px solid #454545;
    border-radius: 6px; padding: 4px; display: flex; flex-direction: column; gap: 1px;
    box-shadow: 0 6px 18px rgba(0, 0, 0, .55); }
  .ctxmenu button { display: block; width: 100%; text-align: left; background: none; border: none;
    color: #ddd; padding: 5px 10px; border-radius: 4px; cursor: pointer; font-size: 12px; }
  .ctxmenu button:hover { background: #363636; }
  .ctxmenu button.off { color: #666; cursor: default; }
  .ctxmenu button.off:hover { background: none; }
</style>
