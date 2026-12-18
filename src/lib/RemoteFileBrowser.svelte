<script lang="ts">
  import { tick, onMount, onDestroy } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { SvelteSet } from 'svelte/reactivity';
  import FilePreview from './FilePreview.svelte';
  import LocalPicker from './LocalPicker.svelte';

  type Props = { sid: string; profileId?: string };
  let { sid, profileId = '' }: Props = $props();

  type Entry = {
    name: string; path: string; size: number; is_dir: boolean;
    is_link?: boolean | null;
  };
  type Row = {
    path: string; name: string; depth: number; isDir: boolean; isLink: boolean; note?: string;
  };
  type SearchHit = { path: string; name: string; size: number; line: number | null; snippet: string | null };
  type SearchOutcome = { hits: SearchHit[]; truncated: boolean; cancelled: boolean; scanned: number; skipped: number };
  type SearchMode = 'name' | 'text';
  type FileTab = { id: number; path: string; name: string; line?: number };
  type PathInfo = { path: string; name: string; is_dir: boolean };
  type GitInfo = { is_repo: boolean; root: string; branch: string };
  type SelItem = { path: string; name: string; isDir: boolean };
  type CtxState = { x: number; y: number; row: Row };
  type Clipboard = { mode: 'copy' | 'cut'; paths: string[] };
  type PickerState =
    | { mode: 'upload'; targetDir: string }
    | { mode: 'folder'; refs: SelItem[] };

  const MAX_ROWS_PER_DIR = 3000;
  const MAX_DEPTH = 32;

  // 文本预览/编辑的字号与字体来自主界面设置；本地缓存并跟随 settings-changed 即时更新
  let fileFontSize = $state(13);
  let fileFontFamily = $state('');
  const fileFontCss = $derived(
    fileFontFamily.trim()
      ? `"${fileFontFamily.trim().replace(/["\\;{}<>]/g, '')}", JetBrains Mono, Sarasa Mono SC, Microsoft YaHei Mono, monospace`
      : 'ui-monospace, "JetBrains Mono", "Sarasa Mono SC", "Microsoft YaHei Mono", monospace',
  );
  type FileFontPrefs = { fileFontSize?: number; fileFontFamily?: string };
  function applyFilePrefs(s: FileFontPrefs) {
    const fz = Number(s.fileFontSize);
    fileFontSize = Number.isFinite(fz) ? Math.min(32, Math.max(9, Math.round(fz))) : 13;
    fileFontFamily = typeof s.fileFontFamily === 'string' ? s.fileFontFamily : '';
  }

  let rootEntries = $state.raw<Entry[]>([]);
  let childEntries = $state.raw<Record<string, Entry[]>>({});
  let errors = $state.raw<Record<string, string>>({});
  const expanded = new SvelteSet<string>();
  const loading = new SvelteSet<string>();
  let activePath = $state<string | null>(null);
  let fileTabs = $state<FileTab[]>([]);
  let activeTabId = $state<number | null>(null);
  let nextTabId = 1;
  let ftabsEl: HTMLDivElement | undefined = $state();
  const activeFileTab = $derived(fileTabs.find((t) => t.id === activeTabId) ?? null);
  let homePath = $state<string | null>(null);
  let ready = $state(false);
  let fatal = $state('');
  const editingTabs = new SvelteSet<number>();
  let jumpPath = $state('');
  let jumpError = $state('');
  let jumping = $state(false);

  let searchOpen = $state(false);
  let searchMode = $state<SearchMode>('name');
  let searchQuery = $state('');
  let searchPath = $state('/');
  let searchFilter = $state('');
  let searchBinary = $state(false);
  let searchCase = $state(false);
  let searchWhole = $state(false);
  let searchRecursive = $state(false);
  let searchEncoding = $state('utf-8');
  let searchSel = $state('');
  let searching = $state(false);
  let searchDone = $state(false);
  let searchCancelled = $state(false);
  let stopping = $state(false);
  let searchError = $state('');
  let searchHits = $state.raw<SearchHit[]>([]);
  let searchTruncated = $state(false);
  let searchScanned = $state(0);
  let searchSkipped = $state(0);
  let searchId = '';
  let searchInputEl: HTMLInputElement | undefined = $state();
  let searchSeq = 0;
  const expandedGroups = new SvelteSet<string>();

  let workdir = $state('');
  let workdirHist = $state<string[]>([]);
  let histOpen = $state(false);
  let gitInfo = $state<GitInfo | null>(null);
  let workdirErr = $state('');
  let workdirChecking = $state(false);

  // ---- 树多选 / 右键菜单 / 站内复制粘贴 / 上传下载 ----
  const selectedPaths = new SvelteSet<string>();
  let selAnchor = $state<string | null>(null);
  let ctx = $state<CtxState | null>(null);
  let ctxEl: HTMLDivElement | undefined = $state();
  let renaming = $state<{ path: string; name: string } | null>(null);
  let renameEl: HTMLInputElement | undefined = $state();
  let clipboard = $state<Clipboard | null>(null);
  let picker = $state<PickerState | null>(null);
  let toast = $state('');
  let toastTimer: ReturnType<typeof setTimeout> | undefined;
  let xferActive = $state(0);
  const xferDirs = new Map<string, string>();
  // 会话实例固定，前缀只取一次
  // svelte-ignore state_referenced_locally
  const XFER_PREFIX = `files-${sid}-`;

  // 左侧目录树宽度可拖动，记住上次设置
  let sideW = $state(300);
  try {
    const saved = Number(localStorage.getItem('lterm.files.sideW'));
    if (Number.isFinite(saved) && saved >= 160) sideW = saved;
  } catch { /* localStorage 不可用就用默认值 */ }

  function startSideResize(e: PointerEvent) {
    e.preventDefault();
    const el = e.currentTarget as HTMLElement;
    const startX = e.clientX;
    const startW = sideW;
    el.setPointerCapture(e.pointerId);
    document.body.style.userSelect = 'none';
    const move = (ev: PointerEvent) => {
      const max = Math.max(240, window.innerWidth - 260);
      sideW = Math.min(max, Math.max(160, startW + ev.clientX - startX));
    };
    const end = () => {
      el.removeEventListener('pointermove', move);
      el.removeEventListener('pointerup', end);
      el.removeEventListener('pointercancel', end);
      document.body.style.userSelect = '';
      try { localStorage.setItem('lterm.files.sideW', String(sideW)); } catch { /* ignore */ }
    };
    el.addEventListener('pointermove', move);
    el.addEventListener('pointerup', end);
    el.addEventListener('pointercancel', end);
  }

  const hitGroups = $derived.by(() => {
    const map = new Map<string, { path: string; name: string; size: number; hits: SearchHit[] }>();
    for (const h of searchHits) {
      const g = map.get(h.path);
      if (g) g.hits.push(h);
      else map.set(h.path, { path: h.path, name: h.name, size: h.size, hits: [h] });
    }
    return [...map.values()];
  });

  function noteRow(parent: string, depth: number, text: string): Row {
    return { path: `${parent}#note`, name: text, depth, isDir: false, isLink: false, note: text };
  }

  function pushNode(en: Entry, depth: number, out: Row[]) {
    out.push({ path: en.path, name: en.name, depth, isDir: en.is_dir, isLink: !!en.is_link });
    if (!en.is_dir || !expanded.has(en.path)) return;
    if (depth >= MAX_DEPTH) {
      out.push(noteRow(en.path, depth + 1, '层级过深，不再展开'));
      return;
    }
    if (loading.has(en.path)) {
      out.push(noteRow(en.path, depth + 1, '加载中…'));
      return;
    }
    const err = errors[en.path];
    if (err) {
      out.push(noteRow(en.path, depth + 1, `加载失败：${err}`));
      return;
    }
    const kids = childEntries[en.path];
    if (!kids) {
      out.push(noteRow(en.path, depth + 1, '加载中…'));
      return;
    }
    if (!kids.length) {
      out.push(noteRow(en.path, depth + 1, '空目录'));
      return;
    }
    for (const k of kids.slice(0, MAX_ROWS_PER_DIR)) pushNode(k, depth + 1, out);
    if (kids.length > MAX_ROWS_PER_DIR) {
      out.push(noteRow(en.path, depth + 1, `仅显示前 ${MAX_ROWS_PER_DIR} 项`));
    }
  }

  const rows = $derived.by(() => {
    const out: Row[] = [{ path: '/', name: '/', depth: 0, isDir: true, isLink: false }];
    if (!rootEntries.length) {
      out.push(noteRow('/', 1, '空目录'));
      return out;
    }
    for (const en of rootEntries.slice(0, MAX_ROWS_PER_DIR)) pushNode(en, 1, out);
    if (rootEntries.length > MAX_ROWS_PER_DIR) {
      out.push(noteRow('/', 1, `仅显示前 ${MAX_ROWS_PER_DIR} 项`));
    }
    return out;
  });

  async function listDir(path: string): Promise<Entry[]> {
    return await invoke<Entry[]>('sftp_list', { sid, path });
  }

  async function scrollToPath(path: string) {
    await tick();
    const el = document.querySelector<HTMLElement>(`[data-path="${CSS.escape(path)}"]`);
    el?.scrollIntoView({ block: 'nearest' });
  }

  async function expandTo(home: string) {
    if (!home || home === '/') return;
    const segs = home.split('/').filter(Boolean);
    let cur = '';
    for (const seg of segs) {
      cur += '/' + seg;
      if (cur === home) break;
      if (!childEntries[cur]) {
        try {
          const list = await listDir(cur);
          childEntries = { ...childEntries, [cur]: list };
        } catch {
          return;
        }
      }
      expanded.add(cur);
    }
    activePath = home;
    await scrollToPath(home);
  }

  async function init() {
    fatal = '';
    ready = false;
    try {
      rootEntries = await listDir('/');
      expanded.add('/');
      ready = true;
      let home = '/';
      try {
        home = await invoke<string>('sftp_canonicalize', { sid, path: '.' });
      } catch { /* 拿不到 home 就停在根 */ }
      if (home && home !== '/') {
        homePath = home;
        await expandTo(home);
      }
    } catch (e) {
      fatal = String(e);
    } finally {
      ready = true;
    }
  }

  // 展开目录后，如果该层只有一个可见子目录（隐藏项不计），继续往下展开，
  // 直到出现多个条目或唯一项不是目录为止
  async function autoExpandSingle(dir: string) {
    let cur = dir;
    let moved = false;
    for (let guard = 0; guard < 32; guard++) {
      if (!expanded.has(cur)) break;
      const kids = childEntries[cur];
      if (!kids) break;
      const visible = kids.filter((k) => !k.name.startsWith('.'));
      if (visible.length !== 1) break;
      const only = visible[0];
      if (!only.is_dir || expanded.has(only.path)) break;
      expanded.add(only.path);
      if (!childEntries[only.path]) {
        loading.add(only.path);
        try {
          const list = await listDir(only.path);
          childEntries = { ...childEntries, [only.path]: list };
        } catch (e) {
          errors = { ...errors, [only.path]: String(e) };
          break;
        } finally {
          loading.delete(only.path);
        }
      }
      activePath = only.path;
      cur = only.path;
      moved = true;
    }
    if (moved) {
      selectOnly(cur);
      await scrollToPath(cur);
    }
  }

  async function toggle(path: string) {
    if (path === '/') return;
    if (expanded.has(path) && !errors[path]) {
      expanded.delete(path);
      // 折叠后把落在该子树里的选中项一起清掉，避免操作到看不见的条目
      for (const p of [...selectedPaths]) {
        if (p === path || p.startsWith(`${path}/`)) selectedPaths.delete(p);
      }
      return;
    }
    expanded.add(path);
    if (childEntries[path]) {
      void autoExpandSingle(path);
      return;
    }
    loading.add(path);
    if (errors[path]) errors = { ...errors, [path]: '' };
    try {
      const list = await listDir(path);
      childEntries = { ...childEntries, [path]: list };
    } catch (e) {
      errors = { ...errors, [path]: String(e) };
    } finally {
      loading.delete(path);
    }
    if (expanded.has(path)) void autoExpandSingle(path);
  }

  function rowByPath(p: string): Row | undefined {
    return rows.find((r) => r.path === p);
  }

  function selectOnly(p: string) {
    selectedPaths.clear();
    selectedPaths.add(p);
    selAnchor = p;
    activePath = p;
  }

  function selectToggle(p: string) {
    if (selectedPaths.has(p)) selectedPaths.delete(p);
    else selectedPaths.add(p);
    selAnchor = p;
    activePath = p;
  }

  function selectRange(p: string) {
    const visible = rows.filter((r) => !r.note && r.path !== '/');
    const a = selAnchor ? visible.findIndex((r) => r.path === selAnchor) : -1;
    const b = visible.findIndex((r) => r.path === p);
    if (a < 0 || b < 0) {
      selectOnly(p);
      return;
    }
    selectedPaths.clear();
    for (const r of visible.slice(Math.min(a, b), Math.max(a, b) + 1)) selectedPaths.add(r.path);
    activePath = p;
  }

  function selectedItems(): SelItem[] {
    const out: SelItem[] = [];
    for (const p of selectedPaths) {
      const r = rowByPath(p);
      if (r && !r.note && r.path !== '/') out.push({ path: r.path, name: r.name, isDir: r.isDir });
    }
    return out;
  }

  function onRow(row: Row, e?: MouseEvent) {
    if (row.note) return;
    if (row.path === '/') {
      if (!e || (!e.ctrlKey && !e.metaKey && !e.shiftKey)) selectOnly('/');
      return;
    }
    if (e?.shiftKey) {
      selectRange(row.path);
      return;
    }
    if (e && (e.ctrlKey || e.metaKey)) {
      selectToggle(row.path);
      return;
    }
    selectOnly(row.path);
    if (row.isDir) {
      void toggle(row.path);
      return;
    }
    openFile(row.path, row.name);
  }

  function showToast(msg: string, ms = 2600) {
    toast = msg;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { toast = ''; }, ms);
  }

  function baseName(p: string): string {
    return p.split(/[\\/]/).pop() || p;
  }

  function joinRemote(dir: string, name: string): string {
    return dir === '/' ? `/${name}` : `${dir.replace(/\/+$/, '')}/${name}`;
  }

  function joinLocal(dir: string, name: string): string {
    const sep = dir.includes('\\') && !dir.includes('/') ? '\\' : '/';
    return dir.endsWith(sep) ? `${dir}${name}` : `${dir}${sep}${name}`;
  }

  // 相对工作目录计算 POSIX 路径（也处理位于工作目录之外的项）
  function relPath(base: string, target: string): string {
    const norm = (p: string) => p.replace(/\/+/g, '/').replace(/\/$/, '') || '/';
    const b = norm(base);
    const t = norm(target);
    if (b === t) return '.';
    const bp = b.split('/').filter(Boolean);
    const tp = t.split('/').filter(Boolean);
    let i = 0;
    while (i < bp.length && i < tp.length && bp[i] === tp[i]) i++;
    const up = bp.slice(i).map(() => '..');
    const down = tp.slice(i);
    return [...up, ...down].join('/') || '.';
  }

  function targetDirOf(row: Row): string {
    return row.isDir ? row.path : parentDirOf(row.path);
  }

  function conflictPrompt(action: string, names: string[]): boolean {
    const shown = names.slice(0, 5).join('、');
    const more = names.length > 5 ? `… 共 ${names.length} 项` : '';
    return confirm(`${action}会覆盖同名 ${names.length} 项：${shown}${more}。是否继续？`);
  }

  function onRowContext(row: Row, e: MouseEvent) {
    e.preventDefault();
    if (row.note) return;
    if (!selectedPaths.has(row.path)) selectOnly(row.path);
    else activePath = row.path;
    const mw = 200;
    const mh = 340;
    ctx = {
      x: Math.min(e.clientX, window.innerWidth - mw),
      y: Math.min(e.clientY, window.innerHeight - mh),
      row,
    };
  }

  async function menuRename() {
    const items = selectedItems();
    ctx = null;
    if (items.length !== 1) return;
    const it = items[0];
    renaming = { path: it.path, name: it.name };
    await tick();
    renameEl?.focus();
    renameEl?.select();
  }

  async function commitRename() {
    const r = renaming;
    if (!r) return;
    renaming = null;
    const name = r.name.trim();
    if (!name || name === baseName(r.path)) return;
    if (name === '.' || name === '..' || /[\\/]/.test(name)) {
      showToast('名称不能包含路径分隔符，也不能是 . 或 ..', 5000);
      return;
    }
    const parent = parentDirOf(r.path);
    const to = joinRemote(parent, name);
    try {
      await invoke('sftp_rename', { sid, from: r.path, to });
    } catch (e) {
      showToast(`重命名失败：${e}`, 5000);
      return;
    }
    const remap = (p: string) => (p === r.path ? to : p.startsWith(r.path + '/') ? to + p.slice(r.path.length) : p);
    fileTabs = fileTabs.map((t) => {
      const np = remap(t.path);
      return np === t.path ? t : { ...t, path: np, name: t.path === r.path ? name : t.name };
    });
    if (activePath) activePath = remap(activePath);
    if (selAnchor) selAnchor = remap(selAnchor);
    if (selectedPaths.size) {
      const next = [...selectedPaths].map(remap);
      selectedPaths.clear();
      for (const p of next) selectedPaths.add(p);
    }
    if (expanded.has(r.path)) expanded.delete(r.path);
    for (const k of [...expanded]) if (k.startsWith(r.path + '/')) expanded.delete(k);
    const stale = Object.keys(childEntries).filter((k) => k === r.path || k.startsWith(r.path + '/'));
    if (stale.length) {
      const next: Record<string, Entry[]> = { ...childEntries };
      for (const k of stale) delete next[k];
      childEntries = next;
    }
    if (workdir && (workdir === r.path || workdir.startsWith(r.path + '/'))) {
      const wd = remap(workdir);
      workdirHist = workdirHist.map((p) => (p === r.path || p.startsWith(r.path + '/') ? remap(p) : p));
      await checkWorkdir(wd, { persist: true });
    }
    await refreshDirs([parent]);
    showToast(`已重命名为 ${name}`);
  }

  function menuSetClipboard(mode: 'copy' | 'cut') {
    const items = selectedItems();
    ctx = null;
    if (!items.length) return;
    clipboard = { mode, paths: items.map((x) => x.path) };
    showToast(mode === 'copy' ? `已复制 ${items.length} 项` : `已剪切 ${items.length} 项`);
  }

  function menuCopyNames() {
    const items = selectedItems();
    ctx = null;
    if (!items.length) return;
    invoke('clipboard_write', { text: items.map((x) => x.name).join('\n') })
      .then(() => showToast(`已复制 ${items.length} 个文件名`))
      .catch((e) => showToast(`复制失败：${e}`, 5000));
  }

  function menuCopyPath(kind: 'abs' | 'rel') {
    const items = selectedItems();
    ctx = null;
    if (!items.length) return;
    if (kind === 'rel' && !workdir) return;
    const text = kind === 'abs'
      ? items.map((x) => x.path).join('\n')
      : items.map((x) => relPath(workdir, x.path)).join('\n');
    invoke('clipboard_write', { text })
      .then(() => showToast(kind === 'abs' ? `已复制 ${items.length} 个文件路径` : `已复制 ${items.length} 个相对路径`))
      .catch((e) => showToast(`复制失败：${e}`, 5000));
  }

  function menuDownload() {
    const items = selectedItems();
    const row = ctx?.row;
    ctx = null;
    if (!row || !items.length) return;
    picker = { mode: 'folder', refs: items };
  }

  function menuUpload() {
    const row = ctx?.row;
    ctx = null;
    if (!row) return;
    picker = { mode: 'upload', targetDir: targetDirOf(row) };
  }

  async function refreshDirs(dirs: string[]) {
    for (const d of [...new Set(dirs)]) {
      try {
        if (d === '/') rootEntries = await listDir('/');
        else if (childEntries[d]) childEntries = { ...childEntries, [d]: await listDir(d) };
      } catch { /* 刷新失败不影响操作结果 */ }
    }
  }

  async function doPaste() {
    const cb = clipboard;
    const row = ctx?.row;
    ctx = null;
    if (!cb || !row) return;
    const dest = targetDirOf(row);
    const tasks = cb.paths
      .map((from) => ({ from, name: baseName(from), to: joinRemote(dest, baseName(from)) }))
      .filter((t) => t.to !== t.from);
    if (!tasks.length) {
      showToast('目标目录与源相同');
      return;
    }
    if (tasks.some((t) => dest === t.from || dest.startsWith(`${t.from}/`))) {
      showToast('不能复制/移动到自身或其子目录');
      return;
    }
    const conflicts: string[] = [];
    for (const t of tasks) {
      try {
        await invoke('sftp_stat', { sid, path: t.to });
        conflicts.push(t.name);
      } catch { /* 不存在 */ }
    }
    if (conflicts.length && !conflictPrompt(cb.mode === 'cut' ? '移动' : '复制', conflicts)) return;
    const fails: string[] = [];
    for (const t of tasks) {
      try {
        // 覆盖：先删掉同名目标，避免 cp 把目录拷进已存在的同名目录里
        if (conflicts.includes(t.name)) {
          await invoke('sftp_remove', { sid, path: t.to, recursive: true }).catch(() => {});
        }
        if (cb.mode === 'cut') {
          await invoke('sftp_rename', { sid, from: t.from, to: t.to });
        } else {
          await invoke('sftp_copy_path', { sid, from: t.from, to: t.to });
        }
      } catch (e) {
        fails.push(`${t.name}: ${e}`);
      }
    }
    if (cb.mode === 'cut') clipboard = null;
    await refreshDirs([dest, ...tasks.map((t) => parentDirOf(t.from))]);
    if (fails.length) showToast(`部分失败：${fails[0]}`, 6000);
    else showToast(`已${cb.mode === 'cut' ? '移动' : '复制'} ${tasks.length} 项`);
  }

  function startTransfer(from: string, to: string, download: boolean, label: string, refreshDir?: string) {
    const id = `${XFER_PREFIX}${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`;
    if (refreshDir) xferDirs.set(id, refreshDir);
    xferActive++;
    invoke('sftp_transfer', { req: { sid, transfer_id: id, from, to }, download })
      .catch((e) => {
        xferActive = Math.max(0, xferActive - 1);
        showToast(`${label} 失败：${e}`, 6000);
      });
  }

  async function downloadTo(p: Extract<PickerState, { mode: 'folder' }>, localDir: string) {
    picker = null;
    if (!localDir) return;
    const items = p.refs;
    let existing: string[] = [];
    try {
      const list = await invoke<{ name: string }[]>('local_list', { path: localDir });
      existing = list.map((e) => e.name);
    } catch { /* 目录不可读时交给传输给出错误 */ }
    const conflicts = items.map((x) => x.name).filter((n) => existing.includes(n));
    if (conflicts.length && !conflictPrompt('下载', conflicts)) return;
    for (const it of items) startTransfer(it.path, joinLocal(localDir, it.name), true, it.name);
    showToast(`开始下载 ${items.length} 项`);
  }

  async function uploadPicked(p: Extract<PickerState, { mode: 'upload' }>, paths: string[]) {
    picker = null;
    // 去掉被另一个已选目录包含的路径，避免同一份内容传两遍
    const sorted = [...paths].sort((a, b) => a.length - b.length);
    const roots: string[] = [];
    for (const path of sorted) {
      const inside = roots.some((r) => {
        const sep = r.includes('\\') && !r.includes('/') ? '\\' : '/';
        return path === r || path.startsWith(r.endsWith(sep) ? r : `${r}${sep}`);
      });
      if (!inside) roots.push(path);
    }
    let remoteNames: string[] = [];
    try {
      const list = await invoke<Entry[]>('sftp_list', { sid, path: p.targetDir });
      remoteNames = list.map((e) => e.name);
    } catch { /* 目录读不到时交给传输给出错误 */ }
    const conflicts = roots.map(baseName).filter((n) => remoteNames.includes(n));
    if (conflicts.length && !conflictPrompt('上传', conflicts)) return;
    for (const path of roots) {
      const name = baseName(path);
      startTransfer(path, joinRemote(p.targetDir, name), false, name, p.targetDir);
    }
    showToast(`开始上传 ${roots.length} 项`);
  }

  $effect(() => {
    if (!ctx) return;
    const away = (e: PointerEvent) => {
      if (ctxEl && e.target instanceof Node && ctxEl.contains(e.target)) return;
      ctx = null;
    };
    const esc = (e: KeyboardEvent) => { if (e.key === 'Escape') ctx = null; };
    const close = () => { ctx = null; };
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

  onMount(() => {
    let un: (() => void) | undefined;
    let unSettings: (() => void) | undefined;
    let unOpen: (() => void) | undefined;
    void invoke<FileFontPrefs>('get_settings').then(applyFilePrefs).catch(() => {});
    listen<FileFontPrefs>('settings-changed', (ev) => applyFilePrefs(ev.payload))
      .then((fn) => { unSettings = fn; }).catch(() => {});
    listen<{ path: string }>('files-open-path', (ev) => {
      const p = ev.payload.path;
      if (!p) return;
      openFile(p, p.split('/').pop() || p);
    }).then((fn) => { unOpen = fn; }).catch(() => {});
    listen<{ id: string; ok: boolean; error: string }>('sftp-done', (ev) => {
      const id = ev.payload.id;
      if (!id.startsWith(XFER_PREFIX)) return;
      xferActive = Math.max(0, xferActive - 1);
      const d = xferDirs.get(id);
      if (d) {
        xferDirs.delete(id);
        void refreshDirs([d]);
      }
      if (ev.payload.ok) showToast('传输完成', 1800);
      else showToast(`传输失败：${ev.payload.error}`, 6000);
    }).then((fn) => { un = fn; }).catch(() => {});
    return () => { un?.(); unSettings?.(); unOpen?.(); };
  });

  const ctxItems = $derived.by(() => (ctx ? selectedItems() : []));


  function openFile(path: string, name: string, line?: number) {
    const existing = fileTabs.find((t) => t.path === path);
    if (existing) {
      existing.line = line;
      activeTabId = existing.id;
    } else {
      const tab: FileTab = { id: nextTabId++, path, name, line };
      fileTabs = [...fileTabs, tab];
      activeTabId = tab.id;
    }
    activePath = path;
    const id = activeTabId;
    requestAnimationFrame(() => {
      ftabsEl?.querySelector<HTMLElement>(`[data-ftab="${id}"]`)?.scrollIntoView({ inline: 'nearest', block: 'nearest' });
    });
  }

  function activateTab(id: number) {
    activeTabId = id;
    const t = fileTabs.find((x) => x.id === id);
    if (t) activePath = t.path;
  }

  function closeFileTab(id: number) {
    if (editingTabs.has(id)) return; // 有编辑会话的标签先保存/取消
    const idx = fileTabs.findIndex((t) => t.id === id);
    if (idx < 0) return;
    const next = [...fileTabs];
    next.splice(idx, 1);
    fileTabs = next;
    if (activeTabId === id) {
      const nid = next[Math.min(idx, next.length - 1)]?.id ?? null;
      activeTabId = nid;
      const nt = next.find((t) => t.id === nid);
      if (nt) activePath = nt.path;
    }
  }

  async function refresh() {
    childEntries = {};
    errors = {};
    loading.clear();
    expanded.clear();
    expanded.add('/');
    activePath = null;
    selectedPaths.clear();
    selAnchor = null;
    ctx = null;
    renaming = null;
    await init();
    if (workdir) await revealDir(workdir);
  }

  // ---- 工作目录 / Git ----
  async function checkWorkdir(dir: string, opts: { persist?: boolean; reveal?: boolean } = {}) {
    workdir = dir;
    workdirErr = '';
    gitInfo = null;
    workdirChecking = true;
    try {
      const info = await invoke<GitInfo>('sftp_git_info', { sid, dir });
      if (workdir !== dir) return;
      gitInfo = info;
      if (!info.is_repo) workdirErr = '该目录下没有 .git，Git 功能未启用';
    } catch (e) {
      if (workdir === dir) workdirErr = String(e);
    } finally {
      if (workdir === dir) workdirChecking = false;
    }
    if (workdir !== dir) return;
    if (opts.persist && profileId) {
      try {
        await invoke('set_workdir', { profileId, path: dir });
        workdirHist = [dir, ...workdirHist.filter((p) => p !== dir)].slice(0, 10);
      } catch { /* 记录失败不影响当前会话 */ }
    }
    // 与 sftp 目录历史一致：切到工作目录时，文件树也跟着定位过去
    if (opts.reveal) await revealDir(dir);
  }

  function clearWorkdir() {
    workdir = '';
    gitInfo = null;
    workdirErr = '';
    workdirChecking = false;
    histOpen = false;
    if (profileId) void invoke('set_workdir', { profileId, path: null }).catch(() => {});
  }

  function applyWorkdir(dir: string) {
    histOpen = false;
    if (dir === workdir) {
      void revealDir(dir);
      return;
    }
    void checkWorkdir(dir, { persist: true, reveal: true });
  }

  function revealWorkdir() {
    if (workdir) void revealDir(workdir);
  }

  function selectedDir(): string | null {
    if (activePath === '/') return '/';
    const row = rows.find((r) => r.path === activePath);
    if (row) return row.isDir ? row.path : parentDirOf(row.path);
    const p = activeFileTab?.path ?? activePath;
    return p ? parentDirOf(p) : null;
  }

  function setWorkdirFromSelection() {
    const dir = selectedDir();
    if (!dir) {
      workdirErr = '先在左侧选中一个目录或文件';
      return;
    }
    histOpen = false;
    void checkWorkdir(dir, { persist: true });
  }

  function inRepo(p: string): boolean {
    if (!gitInfo?.is_repo) return false;
    const root = gitInfo.root.replace(/\/+$/, '');
    return p === root || p.startsWith(root + '/');
  }

  function openGit(file: string | null = null) {
    if (!gitInfo?.is_repo) return;
    const base = gitInfo.root.split('/').filter(Boolean).pop() || gitInfo.root;
    const title = file
      ? `Git 记录 · ${file.split('/').pop() || file} · ${base}`
      : `Git 日志 · ${base}`;
    void invoke('open_git_window', {
      sid, root: gitInfo.root, branch: gitInfo.branch, filePath: file, title,
    }).catch((e) => showToast(`打开 Git 窗口失败：${e}`, 5000));
  }

  async function loadSavedWorkdir() {
    if (!profileId) return;
    try {
      const st = await invoke<{ path: string | null; hist: string[] }>('get_workdir_state', { profileId });
      workdirHist = st.hist ?? [];
      if (st.path) {
        if (!workdirHist.includes(st.path)) workdirHist = [st.path, ...workdirHist].slice(0, 10);
        await checkWorkdir(st.path, { reveal: true });
      }
    } catch { /* 没有记录或读取失败时保持未设置 */ }
  }

  async function boot() {
    await init();
    await loadSavedWorkdir();
  }
  void boot();

  // 应用内保存后大小/时间会变，重载文件所在目录让树里的元数据跟上
  async function refreshParentDir(file: string) {
    const i = file.lastIndexOf('/');
    const dir = i <= 0 ? '/' : file.slice(0, i);
    try {
      if (dir === '/') {
        rootEntries = await listDir('/');
      } else if (childEntries[dir]) {
        childEntries = { ...childEntries, [dir]: await listDir(dir) };
      }
    } catch { /* 刷新失败不影响编辑结果 */ }
  }

  // ---- 搜索（文件名 / 文本内容）----
  function parentDirOf(p: string) {
    const i = p.lastIndexOf('/');
    return i <= 0 ? '/' : p.slice(0, i);
  }

  // 展开目标目录的所有祖先并展开目录自身，用于“输入完整路径定位”
  async function revealDir(dir: string) {
    if (!dir || dir === '/') {
      activePath = '/';
      await scrollToPath('/');
      return;
    }
    const segs = dir.split('/').filter(Boolean);
    let cur = '';
    for (const seg of segs) {
      cur += '/' + seg;
      if (!childEntries[cur]) {
        try {
          const list = await listDir(cur);
          childEntries = { ...childEntries, [cur]: list };
        } catch {
          break;
        }
      }
      expanded.add(cur);
    }
    activePath = dir;
    await scrollToPath(dir);
  }

  async function jumpToPath() {
    const raw = jumpPath.trim();
    if (!raw || jumping) return;
    const p = raw.startsWith('/') || !workdir ? raw : joinRemote(workdir, raw);
    jumping = true;
    jumpError = '';
    try {
      const info = await invoke<PathInfo>('sftp_stat', { sid, path: p });
      if (info.is_dir) {
        await revealDir(info.path);
      } else {
        await revealDir(parentDirOf(info.path));
        openFile(info.path, info.name);
        await scrollToPath(info.path);
      }
    } catch (e) {
      jumpError = String(e);
    } finally {
      jumping = false;
    }
  }

  // 默认搜索当前选中目录：选中的是目录就用它，是文件就用其父目录
  function currentSearchDir(): string {
    const active = rows.find((r) => r.path === activePath);
    if (active?.isDir) return active.path;
    const tabPath = activeFileTab?.path;
    if (tabPath) return parentDirOf(tabPath);
    if (activePath) return parentDirOf(activePath);
    return '/';
  }

  const fmtSearchSize = (n: number) => n >= 1073741824 ? (n / 1073741824).toFixed(2) + ' G'
    : n >= 1048576 ? (n / 1048576).toFixed(1) + ' M'
    : n >= 1024 ? (n / 1024).toFixed(0) + ' K' : `${n} B`;

  async function openSearch() {
    searchPath = currentSearchDir();
    searchOpen = true;
    searchError = '';
    searchHits = [];
    searchDone = false;
    searchScanned = 0;
    searchSkipped = 0;
    searchTruncated = false;
    searchCancelled = false;
    stopping = false;
    searchSel = '';
    expandedGroups.clear();
    await tick();
    searchInputEl?.focus();
    searchInputEl?.select();
  }

  function closeSearch() {
    if (searching && searchId) void invoke('sftp_search_cancel', { searchId }).catch(() => {});
    searchOpen = false;
    searching = false;
    stopping = false;
    searchSeq++;
  }

  function stopSearch() {
    if (!searching || !searchId || stopping) return;
    stopping = true;
    void invoke('sftp_search_cancel', { searchId }).catch(() => {});
  }

  function setSearchMode(m: SearchMode) {
    if (searchMode === m) return;
    searchMode = m;
    if (searching && searchId) void invoke('sftp_search_cancel', { searchId }).catch(() => {});
    searchSeq++;
    searching = false;
    stopping = false;
    searchHits = [];
    searchDone = false;
    searchCancelled = false;
    searchError = '';
    searchScanned = 0;
    searchSkipped = 0;
    searchTruncated = false;
    searchSel = '';
    expandedGroups.clear();
  }

  async function runSearch() {
    const q = searchQuery.trim();
    if (!q || searching) return;
    const my = ++searchSeq;
    const id = crypto.randomUUID();
    searchId = id;
    searching = true;
    stopping = false;
    searchDone = false;
    searchCancelled = false;
    searchError = '';
    searchHits = [];
    searchTruncated = false;
    searchScanned = 0;
    searchSkipped = 0;
    searchSel = '';
    expandedGroups.clear();
    try {
      const root = searchPath.trim() || '/';
      const common = {
        sid, searchId: id, root, query: q,
        caseSensitive: searchCase, wholeMatch: searchWhole, recursive: searchRecursive,
      };
      const r = searchMode === 'name'
        ? await invoke<SearchOutcome>('sftp_search_files', common)
        : await invoke<SearchOutcome>('sftp_search_text', {
            ...common, filter: searchFilter, includeBinary: searchBinary, encoding: searchEncoding,
          });
      if (my !== searchSeq) return;
      searchHits = r.hits;
      searchTruncated = r.truncated;
      searchCancelled = r.cancelled;
      searchScanned = r.scanned;
      searchSkipped = r.skipped;
      searchDone = true;
      if (searchMode === 'text') {
        for (const h of r.hits) expandedGroups.add(h.path);
      }
    } catch (e) {
      if (my === searchSeq) {
        searchError = String(e);
        searchDone = true;
      }
    } finally {
      if (my === searchSeq) {
        searching = false;
        stopping = false;
      }
    }
  }

  function toggleGroup(path: string) {
    if (expandedGroups.has(path)) expandedGroups.delete(path);
    else expandedGroups.add(path);
  }

  function openHit(h: SearchHit) {
    openFile(h.path, h.name, h.line ?? undefined);
    // 结果只有一个时才顺手关窗，多个结果保持打开方便继续点
    if (searchHits.length <= 1) {
      searchOpen = false;
      searching = false;
      searchSeq++;
    }
  }

  function onSearchKeydown(e: KeyboardEvent) {
    if ((e.ctrlKey || e.metaKey) && e.shiftKey && !e.altKey && e.key.toLowerCase() === 'f') {
      e.preventDefault();
      if (searchOpen) {
        searchInputEl?.focus();
        searchInputEl?.select();
      } else {
        void openSearch();
      }
      return;
    }
    if (e.key === 'Escape' && searchOpen) {
      e.preventDefault();
      closeSearch();
    }
  }

  onMount(() => {
    window.addEventListener('keydown', onSearchKeydown, true);
  });
  onDestroy(() => {
    window.removeEventListener('keydown', onSearchKeydown, true);
  });
</script>

<div class="wrap" style={`--fe-size: ${fileFontSize}px; --fe-font: ${fileFontCss}`}>
  <aside class="side" style:width={`${sideW}px`}>
    <div class="side-head">
      <span class="ttl">远程文件</span>
      <button title="搜索文件/文本 (Ctrl+Shift+F)" onclick={() => void openSearch()}>🔍</button>
      {#if homePath}
        <button title="定位到主目录" onclick={() => void scrollToPath(homePath ?? '/')}>~</button>
      {/if}
      <button title="刷新目录" onclick={() => void refresh()}>⟳</button>
    </div>
    <div class="jumpbar">
      <input class="jumpin" bind:value={jumpPath} placeholder="完整路径，或工作目录相对路径，回车定位/打开"
             aria-label="按路径定位或打开（相对路径以工作目录为基准）"
             onkeydown={(e) => { if (e.key === 'Enter') void jumpToPath(); }} />
      <button class="jumpbtn" disabled={jumping} onclick={() => void jumpToPath()} title="定位或打开">{jumping ? '…' : '→'}</button>
    </div>
    {#if jumpError}<div class="jumperr">{jumpError}</div>{/if}
    <div class="wbar" title="Git 功能以工作目录为范围；目录下有 .git 时自动启用">
      <span class="wlab">工作目录</span>
      {#if workdir}
        <button class="wpath" title={`点击定位到 ${workdir}`} onclick={revealWorkdir}>{workdir}</button>
        <button class="wx" onclick={clearWorkdir} title="清除工作目录" aria-label="清除工作目录">✕</button>
      {:else}
        <span class="wnone">未设置</span>
      {/if}
      {#if workdirHist.length}
        <button class="whbtn" class:on={histOpen} onclick={() => (histOpen = !histOpen)}
                title="历史工作目录" aria-label="历史工作目录" aria-expanded={histOpen}>▾</button>
      {/if}
      <span class="wspacer"></span>
      <button class="wset" disabled={workdirChecking} onclick={setWorkdirFromSelection}
              title="把当前选中的目录设为工作目录（选中的是文件则用其所在目录）">设为当前目录</button>
      {#if workdirChecking}
        <span class="wspin" title="检测 Git 仓库中…"></span>
      {:else if gitInfo?.is_repo}
        <button class="wgit" onclick={() => openGit(null)} title="查看整个仓库的提交记录">Git 日志</button>
      {/if}
      {#if histOpen}
        <button class="whmask" aria-label="关闭历史工作目录" onclick={() => (histOpen = false)}></button>
        <div class="whist" role="listbox" aria-label="历史工作目录">
          {#each workdirHist as h (h)}
            <button class="whitem" class:cur={h === workdir} title={h} onclick={() => applyWorkdir(h)}>
              <span class="whp">{h}</span>
              {#if h === workdir}<span class="whcur">当前</span>{/if}
            </button>
          {/each}
        </div>
      {/if}
    </div>
    {#if workdirErr}<div class="werr">{workdirErr}</div>{/if}
    {#if fatal}
      <div class="side-err">
        <div>{fatal}</div>
        <button onclick={() => void refresh()}>重试</button>
      </div>
    {:else if !ready}
      <div class="side-msg">加载中…</div>
    {:else}
      <div class="tree" role="tree" aria-label="远端文件树">
        {#each rows as row}
          {#if row.note}
            <div class="row note" style:padding-left={`${8 + row.depth * 14}px`}>{row.name}</div>
          {:else if renaming?.path === row.path}
            <div class="row editing" style:padding-left={`${8 + row.depth * 14}px`}>
              <span class="tw">{row.isDir && row.path !== '/' ? (expanded.has(row.path) ? '▾' : '▸') : ''}</span>
              <span class="ic">{row.isDir ? '📁' : '📄'}</span>
              <input class="renamein" bind:this={renameEl} bind:value={renaming.name}
                     aria-label="新名称"
                     onkeydown={(e) => {
                       if (e.key === 'Enter') { e.preventDefault(); void commitRename(); }
                       else if (e.key === 'Escape') { e.preventDefault(); renaming = null; }
                     }}
                     onblur={() => void commitRename()} />
              {#if row.isLink}<span class="lk">↗</span>{/if}
            </div>
          {:else}
            <button type="button" role="treeitem" aria-level={row.depth + 1}
                    aria-selected={selectedPaths.has(row.path)}
                    aria-expanded={row.isDir ? expanded.has(row.path) : undefined}
                    class="row" class:dir={row.isDir} class:active={row.path === activePath}
                    class:selected={selectedPaths.has(row.path)}
                    class:root={row.path === '/'}
                    data-path={row.path}
                    title={row.path}
                    style:padding-left={`${8 + row.depth * 14}px`}
                    onclick={(e) => onRow(row, e)}
                    oncontextmenu={(e) => onRowContext(row, e)}>
              <span class="tw">{row.isDir && row.path !== '/' ? (expanded.has(row.path) ? '▾' : '▸') : ''}</span>
              <span class="ic">{row.isDir ? '📁' : '📄'}</span>
              <span class="nm">{row.name}</span>
              {#if row.isLink}<span class="lk">↗</span>{/if}
            </button>
          {/if}
        {/each}
      </div>
    {/if}
    <div class="pathbar" title={activePath ?? ''}>
      {#if selectedPaths.size > 1}<span class="pbcount">已选 {selectedPaths.size} 项</span>{/if}
      <span class="pbpath">{activePath ?? '未选择'}</span>
    </div>
  </aside>
  <div class="vsplit" role="separator" aria-orientation="vertical" title="拖动调整宽度"
       onpointerdown={startSideResize}></div>
  <main class="main">
    {#if fileTabs.length}
      <div class="ftabs" bind:this={ftabsEl}>
        {#each fileTabs as t (t.id)}
          <div class="ftab" class:active={t.id === activeTabId} data-ftab={t.id}>
            <button class="ftab-main" onclick={() => activateTab(t.id)} title={t.path}>
              {#if editingTabs.has(t.id)}<span class="fdot" title="编辑中"></span>{/if}
              <span class="ftab-name">{t.name}</span>
            </button>
            <button class="ftab-x" disabled={editingTabs.has(t.id)}
                    title={editingTabs.has(t.id) ? '先保存或取消，再关闭' : '关闭'}
                    onclick={() => closeFileTab(t.id)} aria-label={`关闭 ${t.name}`}>×</button>
          </div>
        {/each}
      </div>
    {/if}
    <div class="fpanes">
      {#if fileTabs.length}
        {#each fileTabs as t (t.id)}
          <div class="fpane" class:active={t.id === activeTabId}>
            <FilePreview {sid} path={t.path} name={t.name} line={t.line} active={t.id === activeTabId}
                         onSaved={(p) => void refreshParentDir(p)}
                         onGit={inRepo(t.path) ? () => openGit(t.path) : undefined}
                         onEditingChange={(v) => { if (v) editingTabs.add(t.id); else editingTabs.delete(t.id); }} />
          </div>
        {/each}
      {:else}
        <div class="fpane active"><FilePreview {sid} path="" name="" /></div>
      {/if}
    </div>
  </main>

  {#if searchOpen}
    <button class="searchmask" aria-label="关闭搜索" onclick={() => closeSearch()}></button>
    <div class="searchdlg" role="dialog" aria-modal="true" aria-label="搜索远端文件">
      <div class="searchhead">
        <div class="stabs">
          <button class:on={searchMode === 'name'} onclick={() => setSearchMode('name')}>文件名</button>
          <button class:on={searchMode === 'text'} onclick={() => setSearchMode('text')}>文本内容</button>
        </div>
        <span class="spacer"></span>
        <button class="sx" onclick={() => closeSearch()} aria-label="关闭搜索">✕</button>
      </div>
      <div class="searchform">
        <input class="sq" bind:this={searchInputEl} bind:value={searchQuery}
               placeholder={searchMode === 'name' ? '按文件名搜索…' : '搜索文本内容…'}
               aria-label="搜索内容"
               onkeydown={(e) => { if (e.key === 'Enter') void runSearch(); }} />
        <button class="sbtn" disabled={searching || !searchQuery.trim()} onclick={() => void runSearch()}>
          {searching ? '搜索中…' : '搜索'}
        </button>
      </div>
      <div class="searchopts">
        <label>路径
          <input class="spath" bind:value={searchPath} aria-label="搜索路径"
                 onkeydown={(e) => { if (e.key === 'Enter') void runSearch(); }} />
        </label>
        <label class="ck2"><input type="checkbox" bind:checked={searchRecursive} /> 包含子目录</label>
        {#if searchMode === 'text'}
          <label>过滤
            <input class="sfilter" bind:value={searchFilter} placeholder="*.txt,*.java（留空=全部）"
                   aria-label="文件名过滤"
                   onkeydown={(e) => { if (e.key === 'Enter') void runSearch(); }} />
          </label>
          <label>编码
            <select class="senc" bind:value={searchEncoding} aria-label="文本编码">
              <option value="utf-8">UTF-8</option>
              <option value="gbk">GBK</option>
              <option value="gb18030">GB18030</option>
              <option value="shift_jis">Shift-JIS</option>
              <option value="big5">Big5</option>
              <option value="windows-1252">Latin-1</option>
              <option value="utf-16le">UTF-16LE</option>
              <option value="utf-16be">UTF-16BE</option>
            </select>
          </label>
          <label class="ck2"><input type="checkbox" bind:checked={searchBinary} /> 包含二进制文件</label>
        {/if}
        <label class="ck2"><input type="checkbox" bind:checked={searchCase} /> 区分大小写</label>
        <label class="ck2" title={searchMode === 'name' ? '文件名与关键词完全相等' : '按整词匹配'}>
          <input type="checkbox" bind:checked={searchWhole} /> 完整匹配
        </label>
      </div>
      <div class="searchhint">文件名搜索使用 fd/find，文本内容使用 rg/grep；推荐安装 ripgrep + fd（更快，且支持 GBK 等编码）。</div>
      <div class="searchstatus">
        {#if searching}
          <span class="spin2"></span>
          <span>远端执行中…（文件名走 fd/find，内容走 rg/grep）</span>
          <span class="spacer2"></span>
          <button class="stopbtn" disabled={stopping} onclick={stopSearch}>{stopping ? '停止中…' : '停止'}</button>
        {:else if searchError}
          <span class="serr">{searchError}</span>
        {:else if searchDone}
          <span>
            {#if searchCancelled}<span class="serr">已停止</span> · {/if}
            {#if searchHits.length}
              {searchMode === 'text' ? `${searchHits.length} 处匹配 · ${hitGroups.length} 个文件` : `${searchHits.length} 个文件`}
            {:else}没有匹配结果{/if}
            {searchTruncated ? ' · 达到上限，结果可能不完整' : ''}
          </span>
        {:else}
          <span>Ctrl+Shift+F 打开；默认只搜当前目录，可勾选包含子目录</span>
        {/if}
      </div>
      <div class="searchlist">
        {#if searchMode === 'name'}
          {#each searchHits as h (h.path)}
            <button type="button" class="hit" class:sel={searchSel === h.path}
                    onclick={() => (searchSel = h.path)}
                    ondblclick={() => openHit(h)}
                    title={`双击打开：${h.path}`}>
              <span class="hicon">📄</span>
              <span class="hmain">
                <span class="hname">{h.name}</span>
                <span class="hpath">{h.path}</span>
              </span>
              {#if h.size > 0}<span class="hsz">{fmtSearchSize(h.size)}</span>{/if}
            </button>
          {/each}
        {:else}
          {#each hitGroups as g (g.path)}
            <div class="grp">
              <button type="button" class="ghead" onclick={() => toggleGroup(g.path)} title={g.path}>
                <span class="tw">{expandedGroups.has(g.path) ? '▾' : '▸'}</span>
                <span class="hicon">📄</span>
                <span class="hmain">
                  <span class="hname">{g.name}</span>
                  <span class="hpath">{g.path}</span>
                </span>
                <span class="hcount">{g.hits.length} 处</span>
                {#if g.size > 0}<span class="hsz">{fmtSearchSize(g.size)}</span>{/if}
              </button>
              {#if expandedGroups.has(g.path)}
                {#each g.hits as h (h.path + ':' + (h.line ?? 0))}
                  <button type="button" class="hit line" onclick={() => openHit(h)}
                          title={`点击打开并跳转到第 ${h.line} 行`}>
                    <span class="hln">行 {h.line}</span>
                    <span class="hsnip">{h.snippet || '（空行）'}</span>
                  </button>
                {/each}
              {/if}
            </div>
          {/each}
        {/if}
      </div>
    </div>
  {/if}

  {#if ctx}
    <div class="tctx" bind:this={ctxEl} role="menu" aria-label="文件操作"
         style:left={`${ctx.x}px`} style:top={`${ctx.y}px`}>
      <button role="menuitem" disabled={ctxItems.length !== 1} onclick={() => void menuRename()}>重命名</button>
      <div class="tsep"></div>
      <button role="menuitem" disabled={!ctxItems.length} onclick={() => menuSetClipboard('copy')}>复制</button>
      <button role="menuitem" disabled={!ctxItems.length} onclick={() => menuSetClipboard('cut')}>剪切</button>
      <button role="menuitem" disabled={!clipboard} onclick={() => void doPaste()}>粘贴</button>
      <div class="tsep"></div>
      <button role="menuitem" disabled={!ctxItems.length} onclick={menuCopyNames}>复制文件名</button>
      <button role="menuitem" disabled={!ctxItems.length} onclick={() => menuCopyPath('abs')}>复制文件路径</button>
      <button role="menuitem" disabled={!ctxItems.length || !workdir}
              title={workdir ? `相对 ${workdir}` : '先设置工作目录'}
              onclick={() => menuCopyPath('rel')}>复制相对路径</button>
      <div class="tsep"></div>
      <button role="menuitem" disabled={!ctxItems.length} onclick={menuDownload}>下载</button>
      <button role="menuitem" onclick={menuUpload}>上传</button>
    </div>
  {/if}

  {#if picker}
    <LocalPicker mode={picker.mode}
                 onClose={() => (picker = null)}
                 onPick={(paths) => {
                   const p = picker;
                   if (!p) return;
                   if (p.mode === 'upload') void uploadPicked(p, paths);
                   else void downloadTo(p, paths[0] ?? '');
                 }} />
  {/if}

  {#if toast || xferActive}
    <div class="xtoast" role="status">
      {#if xferActive}<span class="xspin"></span><span>{xferActive} 个传输进行中</span>{/if}
      {#if toast}<span>{toast}</span>{/if}
    </div>
  {/if}
</div>

<style>
  .wrap { display: flex; height: 100vh; background: #1e1e1e; color: #ddd; font-family: system-ui, sans-serif; font-size: 13px; }
  .side { min-width: 160px; flex-shrink: 0; display: flex; flex-direction: column; background: #161616; border-right: 1px solid #333; }
  .vsplit { width: 5px; flex-shrink: 0; cursor: col-resize; background: #262626; }
  .vsplit:hover, .vsplit:active { background: #4c8bf5; }
  .side-head { display: flex; align-items: center; gap: 6px; padding: 6px 10px; border-bottom: 1px solid #2a2a2a; }
  .side-head .ttl { flex: 1; color: #999; font-size: 12px; }
  .side-head button { background: none; border: none; color: #8ab4f8; cursor: pointer; font-size: 13px; padding: 2px 6px; border-radius: 4px; }
  .side-head button:hover:not(:disabled) { background: #232323; }
  .side-head button:disabled { color: #555; cursor: default; }
  .jumpbar { display: flex; gap: 4px; padding: 4px 6px; border-bottom: 1px solid #2a2a2a; }
  .jumpin { flex: 1; min-width: 0; padding: 3px 6px; background: #222; border: 1px solid #444; border-radius: 4px; color: #ddd; font-size: 11px; outline: none; }
  .jumpin:focus { border-color: #8ab4f8; }
  .jumpbtn { padding: 2px 8px; border-radius: 4px; border: 1px solid #444; background: #2a2a2a; color: #8ab4f8; cursor: pointer; font-size: 12px; }
  .jumpbtn:disabled { opacity: .5; cursor: default; }
  .jumperr { padding: 2px 8px; color: #e57373; font-size: 11px; word-break: break-all; }
  .wbar { position: relative; display: flex; align-items: center; gap: 5px; flex-wrap: wrap; padding: 4px 6px; border-bottom: 1px solid #2a2a2a; font-size: 11px; }
  .wlab { color: #777; flex-shrink: 0; }
  .wpath { flex: 1 1 90px; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: #bbb;
    background: none; border: none; padding: 0; font: inherit; text-align: left; cursor: pointer; }
  .wpath:hover { color: #8ab4f8; }
  .wnone { color: #666; flex: 1; }
  .wspacer { flex: 1 0 0; }
  .wx { background: none; border: none; color: #888; cursor: pointer; padding: 0 2px; font-size: 11px; flex-shrink: 0; }
  .wx:hover { color: #e57373; }
  .whbtn { background: none; border: 1px solid transparent; color: #8ab4f8; cursor: pointer; padding: 0 4px; font-size: 11px; border-radius: 4px; flex-shrink: 0; }
  .whbtn:hover { background: #232323; }
  .whbtn.on { background: #233a5c; border-color: #4c8bf5; color: #cfe1ff; }
  .whmask { position: fixed; inset: 0; z-index: 8; padding: 0; border: none; background: transparent; cursor: default; }
  .whist { position: absolute; z-index: 9; top: 100%; left: 6px; right: 6px; max-height: 260px; overflow-y: auto;
    background: #202020; border: 1px solid #3a3a3a; border-radius: 5px; box-shadow: 0 6px 18px rgba(0, 0, 0, .5); padding: 3px; }
  .whitem { display: flex; align-items: center; gap: 6px; width: 100%; background: none; border: none; color: #ccc;
    font: inherit; font-size: 11px; text-align: left; padding: 4px 6px; border-radius: 4px; cursor: pointer; }
  .whitem:hover { background: #2a2a2a; }
  .whitem.cur { color: #cfe1ff; }
  .whp { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .whcur { flex-shrink: 0; color: #8ab4f8; font-size: 10px; }
  .wset { background: #232323; border: 1px solid #3a3a3a; color: #bbb; border-radius: 4px; padding: 2px 7px; font-size: 11px; cursor: pointer; flex-shrink: 0; }
  .wset:hover:not(:disabled) { border-color: #8ab4f8; color: #8ab4f8; }
  .wset:disabled { opacity: .5; cursor: default; }
  .wgit { background: #233a5c; border: 1px solid #4c8bf5; color: #cfe1ff; border-radius: 4px; padding: 2px 8px; font-size: 11px; cursor: pointer; flex-shrink: 0; }
  .wgit:hover { background: #2c4a73; }
  .wspin { width: 10px; height: 10px; border: 2px solid #445; border-top-color: #8ab4f8; border-radius: 50%; display: inline-block; animation: wspin .8s linear infinite; flex-shrink: 0; }
  @keyframes wspin { to { transform: rotate(360deg); } }
  .werr { padding: 2px 8px 4px; color: #e6a23c; font-size: 11px; word-break: break-all; }
  .side-msg { padding: 14px; color: #777; }
  .side-err { padding: 14px; color: #e57373; display: flex; flex-direction: column; gap: 10px; }
  .side-err button { align-self: flex-start; background: #232323; border: 1px solid #3a3a3a; color: #ccc; border-radius: 5px; padding: 3px 10px; cursor: pointer; }
  .tree { flex: 1; overflow: auto; padding: 4px 0 12px; }
  .pathbar { flex-shrink: 0; display: flex; align-items: center; gap: 8px; min-height: 26px; padding: 4px 8px;
    border-top: 1px solid #2a2a2a; background: #141414; color: #8a8a8a; font-size: 11.5px; }
  .pbcount { flex-shrink: 0; color: #8ab4f8; }
  .pbpath { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; user-select: text; }
  .row { display: flex; align-items: center; gap: 4px; width: max-content; min-width: calc(100% - 8px); margin: 0 4px; padding: 2px 6px; box-sizing: border-box;
    background: none; border: none; color: #ccc; font: inherit; text-align: left; cursor: pointer; border-radius: 4px; white-space: nowrap; }
  .row:hover { background: #232323; }
  .row.active { background: #22304a; color: #cfe1ff; }
  .row.selected { background: #22304a; color: #cfe1ff; }
  .row.active.selected { box-shadow: inset 0 0 0 1px #4c8bf5; }
  .row.editing { background: #22304a; box-shadow: inset 0 0 0 1px #4c8bf5; }
  .renamein { flex: 1; min-width: 0; background: #1a1a1a; border: 1px solid #4c8bf5; border-radius: 3px; color: #eee;
    font: inherit; font-size: 12px; padding: 1px 4px; outline: none; }
  .row.root { color: #999; }
  .row.note { color: #777; font-style: italic; cursor: default; }
  .row.note:hover { background: none; }
  .tw { width: 12px; flex-shrink: 0; color: #888; }
  .ic { width: 16px; flex-shrink: 0; }
  .nm { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; }
  .lk { color: #8ab4f8; font-size: 11px; flex-shrink: 0; }
  .main { flex: 1; min-width: 0; display: flex; flex-direction: column; }
  .fpanes { flex: 1; min-height: 0; position: relative; }
  .fpane { position: absolute; inset: 0; display: flex; flex-direction: column; visibility: hidden; pointer-events: none; z-index: 0; }
  .fpane.active { visibility: visible; pointer-events: auto; z-index: 1; }
  .ftabs { display: flex; align-items: stretch; flex-shrink: 0; background: #181818; border-bottom: 1px solid #2a2a2a; overflow-x: auto; }
  .ftabs::-webkit-scrollbar { display: none; }
  .ftab { display: flex; align-items: center; border-right: 1px solid #262626; max-width: 210px; }
  .ftab.active { background: #101010; box-shadow: inset 0 2px 0 0 #4fd6be; }
  .ftab-main { display: flex; align-items: center; min-width: 0; padding: 5px 4px 5px 10px; background: none; border: none; color: #999; font: inherit; font-size: 12.5px; cursor: pointer; }
  .ftab.active .ftab-main { color: #eee; }
  .ftab-main:disabled { opacity: .5; cursor: default; }
  .ftab-name { max-width: 160px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .fdot { width: 6px; height: 6px; border-radius: 50%; background: #8ab4f8; flex-shrink: 0; }
  .ftab-x { background: none; border: none; color: #888; cursor: pointer; padding: 0 8px 0 2px; font-size: 12px; }
  .ftab-x:hover:not(:disabled) { color: #fff; }
  .ftab-x:disabled { color: #555; cursor: default; }

  .searchmask { position: fixed; inset: 0; z-index: 118; padding: 0; border: none; background: rgba(0, 0, 0, .55); cursor: default; }
  .searchdlg { position: fixed; z-index: 119; left: 50%; top: 8vh; transform: translateX(-50%); width: 780px; max-width: 94vw; max-height: 76vh;
    display: flex; flex-direction: column; background: #1d1d1d; border: 1px solid #3a3a3a; border-radius: 8px;
    box-shadow: 0 12px 36px rgba(0, 0, 0, .6); }
  .searchhead { display: flex; align-items: center; gap: 8px; padding: 8px 10px; border-bottom: 1px solid #2a2a2a; }
  .stabs { display: flex; gap: 4px; }
  .stabs button { background: none; border: 1px solid transparent; color: #999; border-radius: 5px; padding: 3px 10px; font-size: 12.5px; cursor: pointer; }
  .stabs button:hover { color: #cfe1ff; }
  .stabs button.on { background: #233a5c; border-color: #4c8bf5; color: #cfe1ff; }
  .searchhead .spacer { flex: 1; }
  .sx { background: none; border: none; color: #999; cursor: pointer; font-size: 14px; }
  .sx:hover { color: #fff; }
  .searchform { display: flex; gap: 8px; padding: 10px 12px 0; }
  .sq { flex: 1; min-width: 0; padding: 7px 10px; background: #262626; border: 1px solid #444; border-radius: 6px; color: #eee; font: inherit; font-size: 13px; outline: none; }
  .sq:focus { border-color: #8ab4f8; }
  .sbtn { padding: 4px 16px; border-radius: 6px; border: 1px solid #4c8bf5; background: #233a5c; color: #cfe1ff; cursor: pointer; font-size: 12.5px; }
  .sbtn:disabled { opacity: .5; cursor: default; }
  .searchopts { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; padding: 8px 12px; color: #999; font-size: 12px; }
  .searchopts label { display: flex; align-items: center; gap: 6px; color: #999; }
  .spath { width: 320px; max-width: 42vw; padding: 4px 8px; background: #262626; border: 1px solid #444; border-radius: 5px; color: #eee; font-size: 12px; outline: none; }
  .sfilter { width: 220px; max-width: 34vw; padding: 4px 8px; background: #262626; border: 1px solid #444; border-radius: 5px; color: #eee; font-size: 12px; outline: none; }
  .spath:focus, .sfilter:focus { border-color: #8ab4f8; }
  .senc { padding: 4px 6px; background: #262626; border: 1px solid #444; border-radius: 5px; color: #eee; font-size: 12px; outline: none; }
  .senc:focus { border-color: #8ab4f8; }
  .ck2 { cursor: pointer; }
  .searchstatus { padding: 4px 12px 8px; color: #888; font-size: 12px; display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
  .searchhint { padding: 0 12px 4px; color: #666; font-size: 11px; }
  .serr { color: #e57373; white-space: pre-wrap; }
  .spacer2 { flex: 1; }
  .stopbtn { padding: 2px 10px; border-radius: 5px; border: 1px solid #6b2b2b; background: #4a1d1d; color: #f0a0a0; font-size: 12px; cursor: pointer; }
  .stopbtn:disabled { opacity: .5; cursor: default; }
  .spin2 { width: 10px; height: 10px; border: 2px solid #445; border-top-color: #8ab4f8; border-radius: 50%; display: inline-block; animation: sspin .8s linear infinite; }
  @keyframes sspin { to { transform: rotate(360deg); } }
  .searchlist { flex: 1; min-height: 0; overflow-y: auto; padding: 0 6px 8px; }
  .hit { display: flex; align-items: flex-start; gap: 8px; width: 100%; text-align: left; background: none; border: none; color: #ccc; padding: 6px 8px; border-radius: 5px; cursor: pointer; }
  .hit:hover { background: #262626; }
  .hit.sel { background: #22304a; }
  .hicon { flex-shrink: 0; }
  .hmain { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 1px; }
  .hname { color: #ddd; font-size: 12.5px; }
  .hpath { color: #777; font-size: 11.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .hit.line { align-items: center; padding-left: 36px; gap: 8px; }
  .grp { margin-bottom: 2px; }
  .ghead { display: flex; align-items: flex-start; gap: 6px; width: 100%; text-align: left; background: none; border: none; color: #ccc; padding: 6px 8px; border-radius: 5px; cursor: pointer; }
  .ghead:hover { background: #262626; }
  .ghead .tw { width: 12px; flex-shrink: 0; color: #888; }
  .hcount { color: #8ab4f8; font-size: 11px; flex-shrink: 0; }
  .hln { width: 54px; flex-shrink: 0; text-align: right; color: #8ab4f8; font-size: 11.5px; font-family: ui-monospace, monospace; }
  .hsnip { flex: 1; min-width: 0; color: #cfe1ff; font-size: 11.5px; font-family: ui-monospace, monospace; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .hsz { color: #777; font-size: 11px; flex-shrink: 0; }

  .tctx { position: fixed; z-index: 140; min-width: 180px; background: #262626; border: 1px solid #454545;
    border-radius: 6px; padding: 4px; box-shadow: 0 8px 24px rgba(0, 0, 0, .55); }
  .tctx button { display: block; width: 100%; text-align: left; background: none; border: none; color: #ccc;
    padding: 6px 10px; border-radius: 4px; font: inherit; font-size: 12.5px; cursor: pointer; }
  .tctx button:hover:not(:disabled) { background: #363636; color: #fff; }
  .tctx button:disabled { color: #666; cursor: default; }
  .tsep { height: 1px; margin: 4px 6px; background: #3a3a3a; }
  .xtoast { position: fixed; z-index: 135; right: 14px; bottom: 14px; display: flex; align-items: center; gap: 8px;
    max-width: 70vw; background: #24303f; border: 1px solid #3d5a7a; color: #cfe1ff; border-radius: 7px;
    padding: 6px 12px; font-size: 12px; box-shadow: 0 6px 20px rgba(0, 0, 0, .5); }
  .xspin { width: 10px; height: 10px; border: 2px solid #445; border-top-color: #8ab4f8; border-radius: 50%;
    display: inline-block; animation: xspin .8s linear infinite; }
  @keyframes xspin { to { transform: rotate(360deg); } }
</style>