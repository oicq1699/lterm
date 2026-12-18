<script lang="ts">
  import { invoke } from '@tauri-apps/api/core';
  import { tick } from 'svelte';
  import DiffView from './DiffView.svelte';

  type Props = {
    sid: string;
    root: string;
    branch?: string;
    filePath?: string | null;
    /** 关闭只隐藏、不卸载：部分 WebKit 在销毁提交详情这棵 DOM 时会崩成白屏 */
    open: boolean;
    /** 每次打开递增，用来重新读取日志并重置状态 */
    openSeq: number;
    onClose: () => void;
    onOpenFile?: (path: string) => void;
    /** 独立窗口模式：铺满整个窗口，无遮罩，不响应外部点击关闭 */
    standalone?: boolean;
  };
  let { sid, root, branch = '', filePath = null, open, openSeq, onClose, onOpenFile, standalone = false }: Props = $props();

  // 部分 WebView 在列表项获得焦点或原生 tooltip 刚消失时会丢掉随后的 click；
  // 关闭同时挂 pointerdown，不把能否关窗押在 click 是否送达上。
  function closeOnPointer(e: PointerEvent) {
    e.preventDefault();
    e.stopPropagation();
    onClose();
  }

  type Commit = {
    hash: string; short: string; parents: string[]; author: string; email: string;
    time: number; subject: string; refs: string[]; message: string;
  };
  type FileChange = { status: string; path: string; old_path: string | null };
  type CommitFiles = { files: FileChange[]; truncated: boolean };
  type DiffOut = { text: string; truncated: boolean };
  type GitRef = { name: string; kind: string; hash: string };
  type Scope = 'repo' | 'file';

  const PAGE = 100;

  // 打开面板时传进来的文件决定初始页签，之后由用户切换
  // svelte-ignore state_referenced_locally
  let scope = $state<Scope>(filePath ? 'file' : 'repo');
  let follow = $state(true);
  let commits = $state.raw<Commit[]>([]);
  let loading = $state(false);
  let exhausted = $state(false);
  let error = $state('');
  let logSeq = 0;

  let selected = $state<string[]>([]);
  let detailCommit = $state<Commit | null>(null);
  // 单文件模式下默认看文件差异；需要时再切到该提交的完整改动文件列表
  let showCommitFiles = $state(false);

  let files = $state.raw<FileChange[]>([]);
  let filesTruncated = $state(false);
  let filesLoading = $state(false);
  let filesError = $state('');
  let filesSeq = 0;

  let diff = $state<DiffOut | null>(null);
  let diffTitle = $state('');
  let diffPath = $state('');
  let diffLoading = $state(false);
  let diffError = $state('');
  let diffSeq = 0;
  let diffNav = $state<{ total: number; current: number; prevDisabled: boolean; nextDisabled: boolean }>({
    total: 0, current: 0, prevDisabled: true, nextDisabled: true,
  });
  let navSeq = 0;
  let navCmd = $state<{ dir: 'prev' | 'next'; seq: number } | null>(null);

  function resetNav() {
    diffNav = { total: 0, current: 0, prevDisabled: true, nextDisabled: true };
    navCmd = null;
  }

  function requestNav(dir: 'prev' | 'next') {
    navSeq++;
    navCmd = { dir, seq: navSeq };
  }

  let maximized = $state(false);
  let refs = $state.raw<GitRef[]>([]);
  let refsLoading = $state(false);
  let jumping = $state(false);
  let listEl: HTMLDivElement | undefined = $state();

  // 左侧提交列表宽度可拖动，记住上次设置
  let listW = $state(480);
  try {
    const saved = Number(localStorage.getItem('lterm.git.listW'));
    if (Number.isFinite(saved) && saved >= 240) listW = saved;
  } catch { /* localStorage 不可用就用默认值 */ }

  function startListResize(e: PointerEvent) {
    e.preventDefault();
    const el = e.currentTarget as HTMLElement;
    const dlg = el.closest('.gdlg') as HTMLElement | null;
    const total = dlg?.getBoundingClientRect().width ?? window.innerWidth;
    const max = Math.max(260, total - 280);
    const startX = e.clientX;
    const startW = listW;
    el.setPointerCapture(e.pointerId);
    document.body.style.userSelect = 'none';
    const move = (ev: PointerEvent) => {
      listW = Math.min(max, Math.max(240, startW + ev.clientX - startX));
    };
    const end = () => {
      el.removeEventListener('pointermove', move);
      el.removeEventListener('pointerup', end);
      el.removeEventListener('pointercancel', end);
      document.body.style.userSelect = '';
      try { localStorage.setItem('lterm.git.listW', String(listW)); } catch { /* ignore */ }
    };
    el.addEventListener('pointermove', move);
    el.addEventListener('pointerup', end);
    el.addEventListener('pointercancel', end);
  }

  // ---- 提交图：按 --all 的拓扑顺序给每条历史分 lane，渲染分叉/合并 ----
  const LANE_W = 14;
  const ROW_H = 50;
  const LANE_COLORS = ['#4c8bf5', '#4fd6be', '#e6a23c', '#c8a6f0', '#f0a0a0', '#9fe0a8', '#8ab4f8', '#e6c07b', '#7cc47f', '#d2a8ff'];
  const laneColor = (i: number) => LANE_COLORS[i % LANE_COLORS.length];

  type GraphPath = { d: string; color: string };
  type GraphRow = { nodeX: number; nodeColor: string; paths: GraphPath[] };

  const graph = $derived.by(() => {
    const rows: GraphRow[] = [];
    // 每个 lane 等待的提交 hash；null 表示空闲
    let lanes: (string | null)[] = [];
    let maxLanes = 1;
    const col = (i: number) => i * LANE_W + LANE_W / 2;
    const half = ROW_H / 2;

    for (const c of commits) {
      let nodeLane = lanes.indexOf(c.hash);
      if (nodeLane < 0) {
        const free = lanes.indexOf(null);
        if (free >= 0) {
          lanes[free] = c.hash;
          nodeLane = free;
        } else {
          lanes.push(c.hash);
          nodeLane = lanes.length - 1;
        }
      }
      const before = lanes.slice();
      // 本提交可能占用多个 lane（两条历史在这里汇合），全部清空后由父提交接管
      lanes = lanes.map((h) => (h === c.hash ? null : h));

      const parentLanes: number[] = [];
      for (let pi = 0; pi < c.parents.length; pi++) {
        const p = c.parents[pi];
        let lane = lanes.indexOf(p);
        if (lane < 0 && pi === 0) {
          lane = nodeLane;
          lanes[lane] = p;
        } else if (lane < 0) {
          const free = lanes.indexOf(null);
          if (free >= 0) {
            lanes[free] = p;
            lane = free;
          } else {
            lanes.push(p);
            lane = lanes.length - 1;
          }
        }
        parentLanes.push(lane);
      }
      while (lanes.length && lanes[lanes.length - 1] === null) lanes.pop();
      maxLanes = Math.max(maxLanes, before.length, lanes.length, nodeLane + 1);

      const nodeX = col(nodeLane);
      const paths: GraphPath[] = [];
      // 上半：等待中的 lane 从顶部下行到中点；多个 lane 都等本提交时向节点收拢
      for (let i = 0; i < before.length; i++) {
        const h = before[i];
        if (!h) continue;
        const x = col(i);
        if (h === c.hash && i !== nodeLane) {
          paths.push({ d: `M${x} 0 L${x} ${half - 8} Q${x} ${half - 2} ${nodeX} ${half}`, color: laneColor(i) });
        } else {
          paths.push({ d: `M${x} 0 L${x} ${half}`, color: laneColor(i) });
        }
      }
      // 下半：原本就存在的 lane 继续向下
      for (let i = 0; i < lanes.length; i++) {
        if (!lanes[i]) continue;
        if (before[i] || i === nodeLane) {
          const x = col(i);
          paths.push({ d: `M${x} ${half} L${x} ${ROW_H}`, color: laneColor(i) });
        }
      }
      // 除第一父提交外，其余父提交从节点拉一条曲线到目标 lane
      for (const lane of parentLanes) {
        if (lane === nodeLane) continue;
        const x = col(lane);
        paths.push({ d: `M${nodeX} ${half} Q${nodeX} ${half + 10} ${x} ${ROW_H}`, color: laneColor(lane) });
      }
      rows.push({ nodeX, nodeColor: laneColor(nodeLane), paths });
    }
    return { rows, width: maxLanes * LANE_W + 8 };
  });

  type RefChip = { label: string; kind: 'head' | 'branch' | 'remote' | 'tag' };
  function refChips(refs: string[]): RefChip[] {
    const out: RefChip[] = [];
    for (const r of refs) {
      if (r.startsWith('tag: ')) out.push({ label: r.slice(5), kind: 'tag' });
      else if (r.startsWith('HEAD -> ')) out.push({ label: r.slice(8), kind: 'head' });
      else if (r === 'HEAD') out.push({ label: 'HEAD', kind: 'head' });
      else if (r.includes('HEAD -> ')) out.push({ label: r.split('HEAD -> ')[1], kind: 'remote' });
      else if (r.includes('/')) out.push({ label: r, kind: 'remote' });
      else out.push({ label: r, kind: 'branch' });
    }
    return out;
  }

  const refGroups = $derived.by(() => {
    const defs = [
      { label: '本地分支', kind: 'branch' },
      { label: '标签', kind: 'tag' },
      { label: '远端分支', kind: 'remote' },
    ];
    return defs
      .map((d) => ({ ...d, items: refs.filter((r) => r.kind === d.kind) }))
      .filter((g) => g.items.length);
  });

  async function loadRefs() {
    refsLoading = true;
    try {
      refs = await invoke<GitRef[]>('sftp_git_refs', { sid, root: trimRoot });
    } catch {
      refs = [];
    } finally {
      refsLoading = false;
    }
  }

  // 选中分支/tag 后滚到它的提交；目标不在当前页就继续向后加载，最多 10 页
  async function jumpToRef(hash: string) {
    if (!hash || jumping) return;
    jumping = true;
    error = '';
    try {
      let idx = commits.findIndex((c) => c.hash === hash);
      for (let pages = 0; idx < 0 && !exhausted && pages < 10; pages++) {
        const before = commits.length;
        await loadLog(true);
        if (commits.length === before) break;
        idx = commits.findIndex((c) => c.hash === hash);
      }
      if (idx < 0) {
        error = '该分支/标签的提交不在已加载的历史里';
        return;
      }
      void selectCommit(commits[idx]);
      await tick();
      listEl?.querySelector<HTMLElement>(`[data-gc="${hash}"]`)?.scrollIntoView({ block: 'center' });
    } finally {
      jumping = false;
    }
  }

  const trimRoot = $derived(root.replace(/\/+$/, '') || '/');

  const MESSAGE_MAX = 100_000;
  const detailMsg = $derived.by(() => {
    const m = detailCommit?.message ?? '';
    return m.length > MESSAGE_MAX ? `${m.slice(0, MESSAGE_MAX)}\n…（提交信息过长，已截断）` : m;
  });

  function rel(p: string): string {
    const r = trimRoot;
    return p.startsWith(r + '/') ? p.slice(r.length + 1) : p;
  }

  function fmtTime(t: number): string {
    const d = new Date(t * 1000);
    const p = (n: number) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
  }

  async function loadLog(more = false) {
    const my = ++logSeq;
    loading = true;
    error = '';
    try {
      const r = await invoke<Commit[]>('sftp_git_log', {
        sid,
        root: trimRoot,
        path: scope === 'file' ? filePath : null,
        follow: scope === 'file' ? follow : false,
        limit: PAGE,
        skip: more ? commits.length : 0,
      });
      if (my !== logSeq) return;
      commits = more ? [...commits, ...r] : r;
      exhausted = r.length < PAGE;
    } catch (e) {
      if (my === logSeq) error = String(e);
    } finally {
      if (my === logSeq) loading = false;
    }
  }

  function resetDetail() {
    detailCommit = null;
    showCommitFiles = false;
    files = [];
    filesTruncated = false;
    filesError = '';
    filesLoading = false;
    filesSeq++;
    diff = null;
    diffError = '';
    diffLoading = false;
    diffTitle = '';
    diffSeq++;
  }

  function switchScope(s: Scope) {
    if (scope === s) return;
    if (s === 'file' && !filePath) return;
    scope = s;
    selected = [];
    commits = [];
    exhausted = false;
    error = '';
    resetDetail();
    if (s === 'repo' && !refs.length) void loadRefs();
    void loadLog();
  }

  function reload() {
    commits = [];
    exhausted = false;
    selected = [];
    resetDetail();
    void loadLog();
  }

  function toggleFollow() {
    follow = !follow;
    commits = [];
    exhausted = false;
    selected = [];
    resetDetail();
    void loadLog();
  }

  async function loadCommitFiles(c: Commit) {
    files = [];
    filesTruncated = false;
    filesError = '';
    filesLoading = false;
    const my = ++filesSeq;
    filesLoading = true;
    try {
      const r = await invoke<CommitFiles>('sftp_git_files', { sid, root: trimRoot, rev: c.hash });
      if (my !== filesSeq) return;
      files = r.files;
      filesTruncated = r.truncated;
    } catch (e) {
      if (my === filesSeq) filesError = String(e);
    } finally {
      if (my === filesSeq) filesLoading = false;
    }
  }

  async function selectCommit(c: Commit) {
    detailCommit = c;
    showCommitFiles = false;
    diff = null;
    diffError = '';
    diffTitle = '';
    diffSeq++;
    files = [];
    filesTruncated = false;
    filesError = '';
    filesLoading = false;
    filesSeq++;

    // 单文件日志：点一行直接显示与上一版的差异，不展示提交正文/改动文件
    if (scope === 'file' && filePath) {
      const prev = prevHash(c);
      if (prev) {
        await showDiff(
          () => invoke<DiffOut>('sftp_git_diff', { sid, root: trimRoot, from: prev, to: c.hash, path: filePath }),
          `${prev.slice(0, 7)} → ${c.short} · ${rel(filePath)}`,
          filePath,
        );
      } else {
        await showDiff(
          () => invoke<DiffOut>('sftp_git_commit_diff', { sid, root: trimRoot, rev: c.hash, path: filePath }),
          `${c.short} · ${rel(filePath)}（首个版本）`,
          filePath,
        );
      }
      return;
    }

    await loadCommitFiles(c);
  }

  // 单文件模式下查看该提交的完整改动文件列表（改名历史、合并等情况下 diff 可能为空）
  async function toggleCommitFiles() {
    const c = detailCommit;
    if (!c) return;
    if (showCommitFiles) {
      await selectCommit(c);
      return;
    }
    showCommitFiles = true;
    diff = null;
    diffError = '';
    diffTitle = '';
    diffLoading = false;
    diffSeq++;
    if (!files.length && !filesLoading) await loadCommitFiles(c);
  }

  function toggleSelect(c: Commit) {
    const i = selected.indexOf(c.hash);
    if (i >= 0) {
      selected = selected.filter((h) => h !== c.hash);
      return;
    }
    const next = [...selected, c.hash];
    if (next.length > 2) next.shift();
    selected = next;
  }

  function idxOf(hash: string): number {
    return commits.findIndex((c) => c.hash === hash);
  }

  // 日志按所有分支混排，「上一版」必须取第一父提交，不能按列表下一行
  function prevHash(c: Commit): string | null {
    return c.parents[0] ?? null;
  }

  async function showDiff(load: () => Promise<DiffOut>, title: string, path = '') {
    const my = ++diffSeq;
    diffLoading = true;
    diffError = '';
    diff = null;
    diffTitle = title;
    diffPath = path;
    resetNav();
    try {
      const out = await load();
      if (my !== diffSeq) return;
      diff = out;
    } catch (e) {
      if (my === diffSeq) diffError = String(e);
    } finally {
      if (my === diffSeq) diffLoading = false;
    }
  }

  function compareWorking(c: Commit) {
    if (!filePath) return;
    void showDiff(
      () => invoke<DiffOut>('sftp_git_diff', { sid, root: trimRoot, from: c.hash, to: null, path: filePath }),
      `${c.short} → 工作区 · ${rel(filePath)}`,
      filePath,
    );
  }

  function comparePrev(c: Commit) {
    const prev = prevHash(c);
    if (!prev || !filePath) return;
    void showDiff(
      () => invoke<DiffOut>('sftp_git_diff', { sid, root: trimRoot, from: prev, to: c.hash, path: filePath }),
      `${prev.slice(0, 7)} → ${c.short} · ${rel(filePath)}`,
      filePath,
    );
  }

  function compareSelected() {
    if (selected.length !== 2 || !filePath) return;
    const sorted = [...selected].sort((a, b) => idxOf(b) - idxOf(a));
    const older = commits.find((c) => c.hash === sorted[0]);
    const newer = commits.find((c) => c.hash === sorted[1]);
    if (!older || !newer) return;
    void showDiff(
      () => invoke<DiffOut>('sftp_git_diff', { sid, root: trimRoot, from: older.hash, to: newer.hash, path: filePath }),
      `${older.short} → ${newer.short} · ${rel(filePath)}`,
      filePath,
    );
  }

  function openCommitFile(f: FileChange) {
    if (!detailCommit) return;
    const abs = `${trimRoot}/${f.path}`;
    void showDiff(
      () => invoke<DiffOut>('sftp_git_commit_diff', { sid, root: trimRoot, rev: detailCommit!.hash, path: abs }),
      `${detailCommit.short} · ${f.path}（与父提交比较）`,
      abs,
    );
  }

  function openWorktreeFile(f: FileChange) {
    if (f.status.startsWith('D')) return;
    onOpenFile?.(`${trimRoot}/${f.path}`);
  }

  function statusLetter(s: string): string {
    if (s.startsWith('R')) return 'R';
    if (s.startsWith('C')) return 'C';
    return s.charAt(0) || '?';
  }

  function closeDiff() {
    diff = null;
    diffError = '';
    diffLoading = false;
    diffTitle = '';
    diffSeq++;
    resetNav();
  }

  function resetForOpen() {
    scope = filePath ? 'file' : 'repo';
    // 工作目录日志默认最大化；单文件历史保持普通窗口
    maximized = !standalone && !filePath;
    follow = true;
    commits = [];
    exhausted = false;
    error = '';
    selected = [];
    refs = [];
    logSeq++;
    resetDetail();
    if (!filePath) void loadRefs();
    void loadLog();
  }

  let lastOpenSeq = -1;
  $effect(() => {
    const n = openSeq;
    if (!open || n === lastOpenSeq) return;
    lastOpenSeq = n;
    resetForOpen();
  });
</script>

<svelte:window onkeydown={(e) => {
  if (!open || e.key !== 'Escape') return;
  e.preventDefault();
  if (diff || diffLoading || diffError) { closeDiff(); return; }
  if (!standalone) onClose();
}} />

{#if !standalone}
  <button class="gmask" class:hidden={!open} inert={!open} aria-hidden={!open}
          aria-label="关闭 Git 记录" onpointerdown={closeOnPointer} onclick={onClose}></button>
{/if}
<div class="gdlg" class:hidden={!open} class:maximized={maximized} class:standalone
     inert={!open} role="dialog" aria-modal={!standalone} aria-label="Git 记录">
  <header class="ghead">
    <div class="gtitle">
      <span class="gname">Git 记录</span>
      <span class="groot" title={trimRoot}>{trimRoot}</span>
    </div>
    {#if branch}<span class="gbranch" title="当前分支">⎇ {branch}</span>{/if}
    <span class="gspacer"></span>
    {#if !standalone}
      <button class="gmax" type="button" onpointerdown={(e) => e.preventDefault()}
              onclick={() => (maximized = !maximized)}
              aria-label={maximized ? '还原窗口' : '最大化'}
              title={maximized ? '还原窗口' : '最大化'}>{maximized ? '⤡' : '⤢'}</button>
    {/if}
    <button class="gx" type="button" onpointerdown={closeOnPointer} onclick={onClose} aria-label="关闭">✕</button>
  </header>

  <div class="gtabs">
    <button class:on={scope === 'repo'} onclick={() => switchScope('repo')}>仓库日志</button>
    <button class:on={scope === 'file'} disabled={!filePath} onclick={() => switchScope('file')}
            title={filePath ? filePath : '没有打开的文件'}>
      当前文件
    </button>
    {#if scope === 'file' && filePath}
      <span class="gsub" title={filePath}>{rel(filePath)}</span>
      <label class="gfollow"><input type="checkbox" checked={follow} onchange={toggleFollow} /> 跟随重命名</label>
    {/if}
    {#if scope === 'repo'}
      <select class="grefsel" disabled={refsLoading || jumping} aria-label="跳转到分支或标签"
              onchange={(e) => { const v = e.currentTarget.value; e.currentTarget.value = ''; void jumpToRef(v); }}>
        <option value="">跳转到分支 / tag…</option>
        {#each refGroups as g (g.kind)}
          <optgroup label={g.label}>
            {#each g.items as r (r.kind + r.name)}
              <option value={r.hash}>{r.name}</option>
            {/each}
          </optgroup>
        {/each}
      </select>
    {/if}
    <span class="gspacer"></span>
    <button class="greload" onclick={reload} title="重新读取">⟳</button>
  </div>

  <div class="gbody">
    <div class="glist" bind:this={listEl} style:width={`${listW}px`}>
      {#if loading && !commits.length}
        <div class="gmsg">读取中…</div>
      {:else if error}
        <div class="gmsg err">{error}</div>
      {:else if !commits.length}
        <div class="gmsg">{scope === 'file' ? '该文件还没有提交记录' : '仓库还没有提交记录'}</div>
      {:else}
        {#each commits as c, i (c.hash)}
          <div class="gc" class:active={detailCommit?.hash === c.hash} role="button" tabindex="0" data-gc={c.hash}
               onclick={() => void selectCommit(c)}
               onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); void selectCommit(c); } }}>
            {#if scope === 'file'}
              <input class="gck" type="checkbox" checked={selected.includes(c.hash)}
                     title="勾选两个提交进行比较"
                     onclick={(e) => e.stopPropagation()}
                     onchange={() => toggleSelect(c)} />
            {/if}
            {#if scope === 'repo'}
              <svg class="graph" width={graph.width} height={ROW_H} aria-hidden="true">
                {#each graph.rows[i]?.paths ?? [] as p}
                  <path d={p.d} stroke={p.color} />
                {/each}
                <circle cx={graph.rows[i]?.nodeX ?? 0} cy={ROW_H / 2} r="4.5"
                        fill={graph.rows[i]?.nodeColor ?? '#888'} stroke="#101010" stroke-width="1.5" />
              </svg>
            {/if}
            <div class="gcmain">
              <div class="gcsubj" title={c.subject}>
                {#each refChips(c.refs) as r}
                  <span class="ref {r.kind}">{r.label}</span>
                {/each}
                <span class="subj">{c.subject || '（无提交信息）'}</span>
              </div>
              <div class="gcmeta">
                <span class="ghash">{c.short}</span>
                <span class="gwho">{c.author}</span>
                <span class="gtime">{fmtTime(c.time)}</span>
              </div>
            </div>
          </div>
        {/each}
        {#if loading}
          <div class="gmsg">读取中…</div>
        {:else if !exhausted}
          <button class="gmore" onclick={() => void loadLog(true)}>加载更多</button>
        {/if}
      {/if}
    </div>

    <div class="gsplit" role="separator" aria-orientation="vertical" title="拖动调整宽度"
         onpointerdown={startListResize}></div>

    <div class="gdetail">
      {#if scope === 'file'}
        <div class="gtools">
          {#if selected.length === 2}
            <button class="primary" onclick={compareSelected}>比较所选两个版本</button>
          {:else if detailCommit}
            {#if showCommitFiles}
              <button class="primary" onclick={() => void toggleCommitFiles()}>返回版本差异</button>
            {:else}
              <button class="primary" onclick={() => compareWorking(detailCommit!)}>与工作区比较</button>
              <button onclick={() => void toggleCommitFiles()}>查看改动文件</button>
              {#if diff && !diff.text.trim()}
                <span class="ghint2">当前路径在这个提交中没有变化；若文件改过名，点「查看改动文件」可看该提交的实际改动。</span>
              {/if}
            {/if}
          {:else}
            <span class="ghint2">点选提交查看与上一版的差异；勾选两个提交可直接比较</span>
          {/if}
        </div>
      {/if}

      <svelte:boundary>
        {#if diffLoading}
          <div class="gmsg">生成差异…</div>
        {:else if diffError}
          <div class="gmsg err">{diffError}</div>
        {:else if diff}
          <div class="dhead">
            <span class="dtitle" title={diffTitle}>{diffTitle}</span>
            {#if diff.truncated}<span class="dwarn">输出过大，已截断</span>{/if}
            <span class="gspacer"></span>
            {#if diffNav.total > 0}
              <div class="dnavh">
                <button type="button" disabled={diffNav.prevDisabled} onclick={() => requestNav('prev')} title="上一个差异">上一处</button>
                <span class="dcount">{diffNav.current} / {diffNav.total}</span>
                <button type="button" disabled={diffNav.nextDisabled} onclick={() => requestNav('next')} title="下一个差异">下一处</button>
              </div>
            {/if}
            {#if scope === 'repo' || showCommitFiles}
              <button class="dback" onclick={closeDiff}>返回提交详情</button>
            {/if}
          </div>
          <DiffView text={diff.text} path={diffPath} navCmd={navCmd} onNav={(s) => (diffNav = s)} />
        {:else if detailCommit && (scope === 'repo' || showCommitFiles)}
          <div class="det">
            <div class="dsubj">{detailCommit.subject || '（无提交信息）'}</div>
            <div class="dmeta">
              {detailCommit.author} &lt;{detailCommit.email}&gt; · {fmtTime(detailCommit.time)} · {detailCommit.hash}
            </div>
            {#if detailMsg}<pre class="dmsg">{detailMsg}</pre>{/if}
            <div class="dflabel">改动文件 · {filesLoading ? '…' : files.length}</div>
            {#if filesError}
              <div class="gmsg err">{filesError}</div>
            {:else if filesLoading}
              <div class="gmsg">读取中…</div>
            {:else if !files.length}
              <div class="gmsg">没有文件改动</div>
            {:else}
              <div class="dfiles">
                {#each files as f (f.status + ':' + f.path)}
                  <button class="dfile" onclick={() => openCommitFile(f)} ondblclick={() => openWorktreeFile(f)}
                          title="点击查看这个文件在该提交中的改动；双击打开工作区文件">
                    <span class="st" class:st-a={statusLetter(f.status) === 'A'}
                          class:st-m={statusLetter(f.status) === 'M'}
                          class:st-d={statusLetter(f.status) === 'D'}
                          class:st-r={statusLetter(f.status) === 'R'}>{statusLetter(f.status)}</span>
                    <span class="dp" title={f.path}>
                      {#if f.old_path && f.old_path !== f.path}<span class="oldp">{f.old_path}</span> → {/if}{f.path}
                    </span>
                  </button>
                {/each}
              </div>
              {#if filesTruncated}<div class="dwarn trunc">改动文件过多，仅列出前 {files.length} 个</div>{/if}
            {/if}
          </div>
        {:else}
          <div class="gempty">
            {scope === 'file' ? '点击左侧提交查看与上一版的差异；勾选两个提交可比较' : '点击左侧提交查看改动详情'}
          </div>
        {/if}

        {#snippet failed(error, reset)}
          <div class="gmsg err">
            内容渲染失败：{error}
            <button class="gmore" onclick={reset}>重试</button>
          </div>
        {/snippet}
      </svelte:boundary>
    </div>
  </div>
</div>

<style>
  .gmask { position: fixed; inset: 0; z-index: 120; padding: 0; border: none; background: rgba(0, 0, 0, .55); cursor: default; }
  /* 关闭时只做透明隐藏：销毁详情 DOM 在部分 WebKit 上会导致窗口白屏 */
  .gmask.hidden, .gdlg.hidden { opacity: 0; pointer-events: none; }
  .gdlg { position: fixed; z-index: 121; left: 50%; top: 6vh; transform: translateX(-50%); width: 1080px; max-width: 95vw; height: 80vh;
    display: flex; flex-direction: column; background: #1d1d1d; border: 1px solid #3a3a3a; border-radius: 8px;
    box-shadow: 0 12px 36px rgba(0, 0, 0, .6); overflow: hidden; }
  .gdlg.maximized { left: 0; top: 0; width: 100vw; height: 100vh; max-width: none; transform: none; border-radius: 0; border: none; }
  .gdlg.standalone { left: 0; top: 0; width: 100vw; height: 100vh; max-width: none; transform: none; border-radius: 0; border: none; box-shadow: none; }
  .ghead { position: relative; z-index: 2; display: flex; align-items: center; gap: 10px; padding: 8px 12px; border-bottom: 1px solid #2a2a2a; flex-shrink: 0; }
  .gtitle { display: flex; align-items: baseline; gap: 10px; min-width: 0; }
  .gname { color: #eee; font-weight: 600; }
  .groot { color: #777; font-size: 11.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 420px; }
  .gbranch { color: #8ab4f8; font-size: 12px; flex-shrink: 0; }
  .gspacer { flex: 1; }
  .gx { background: none; border: none; color: #999; cursor: pointer; font-size: 14px; }
  .gx:hover { color: #fff; }
  .gmax { background: none; border: none; color: #999; cursor: pointer; font-size: 15px; padding: 0 4px; line-height: 1; }
  .gmax:hover { color: #cfe1ff; }
  .gtabs { position: relative; z-index: 2; display: flex; align-items: center; gap: 8px; padding: 6px 12px; border-bottom: 1px solid #2a2a2a; flex-shrink: 0; }
  .gtabs > button { background: none; border: 1px solid transparent; color: #999; border-radius: 5px; padding: 3px 10px; font-size: 12.5px; cursor: pointer; }
  .gtabs > button:hover:not(:disabled) { color: #cfe1ff; }
  .gtabs > button.on { background: #233a5c; border-color: #4c8bf5; color: #cfe1ff; }
  .gtabs > button:disabled { color: #555; cursor: default; }
  .gsub { color: #8ab4f8; font-size: 12px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 360px; }
  .grefsel { background: #232323; border: 1px solid #3a3a3a; color: #bbb; border-radius: 5px; padding: 3px 6px;
    font-size: 12px; max-width: 210px; min-width: 0; flex-shrink: 1; }
  .grefsel:disabled { opacity: .55; }
  .gfollow { display: flex; align-items: center; gap: 5px; color: #999; font-size: 12px; cursor: pointer; flex-shrink: 0; }
  .greload { margin-left: auto; }
  .gbody { flex: 1; min-height: 0; display: flex; overflow: hidden; }
  .glist { flex-shrink: 0; min-width: 240px; max-width: calc(100% - 280px); border-right: 1px solid #2a2a2a; overflow-y: auto; padding: 0 4px 8px; }
  .gsplit { width: 5px; flex-shrink: 0; cursor: col-resize; background: #262626; }
  .gsplit:hover, .gsplit:active { background: #4c8bf5; }
  .gc { display: flex; align-items: center; gap: 6px; height: 50px; box-sizing: border-box; padding: 4px 8px; border-radius: 5px; cursor: pointer; }
  .gc:hover { background: #262626; }
  .gc.active { background: #22304a; }
  .gck { flex-shrink: 0; cursor: pointer; }
  .graph { flex-shrink: 0; display: block; margin-right: 2px; }
  .graph path { fill: none; stroke-width: 1.8; stroke-linecap: round; }
  .gcmain { min-width: 0; flex: 1; }
  .gcsubj { display: flex; align-items: center; gap: 5px; min-width: 0; color: #ddd; font-size: 12.5px; }
  .gc.active .gcsubj { color: #eef4ff; }
  .subj { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .ref { flex-shrink: 0; max-width: 120px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
    font-size: 10.5px; line-height: 15px; padding: 0 5px; border-radius: 8px; border: 1px solid transparent; }
  .ref.head { background: #17463f; border-color: #2d7a6c; color: #7fe6d3; }
  .ref.branch { background: #233a5c; border-color: #3d6394; color: #a9c8f5; }
  .ref.remote { background: #2c2c2c; border-color: #454545; color: #b8b8b8; }
  .ref.tag { background: #4a3a17; border-color: #7a5f24; color: #e6c07b; }
  .gcmeta { display: flex; align-items: center; gap: 8px; margin-top: 2px; color: #777; font-size: 11px; }
  .ghash { color: #8ab4f8; font-family: ui-monospace, monospace; }
  .gwho { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 140px; }
  .gtime { flex-shrink: 0; }
  .gmsg { padding: 16px 12px; color: #888; font-size: 12.5px; }
  .gmsg.err { color: #e57373; white-space: pre-wrap; }
  .gmore { display: block; margin: 8px auto; background: #232323; border: 1px solid #3a3a3a; color: #bbb; border-radius: 5px; padding: 3px 14px; font-size: 12px; cursor: pointer; }
  .gmore:hover { border-color: #8ab4f8; color: #8ab4f8; }
  .gdetail { flex: 1; min-width: 0; display: flex; flex-direction: column; }
  .gtools { display: flex; align-items: center; gap: 8px; padding: 8px 12px; border-bottom: 1px solid #2a2a2a; flex-shrink: 0; }
  .gtools button { background: #232323; border: 1px solid #3a3a3a; color: #bbb; border-radius: 5px; padding: 3px 12px; font-size: 12px; cursor: pointer; }
  .gtools button:hover:not(:disabled) { border-color: #8ab4f8; color: #8ab4f8; }
  .gtools button.primary { border-color: #4c8bf5; background: #233a5c; color: #cfe1ff; }
  .gtools button:disabled { opacity: .45; cursor: default; }
  .ghint2 { color: #777; font-size: 12px; }
  .det { flex: 1; min-height: 0; overflow-y: auto; padding: 12px 14px; }
  .dhead { display: flex; align-items: center; gap: 10px; padding: 8px 12px; border-bottom: 1px solid #2a2a2a; flex-shrink: 0; }
  .dnavh { display: flex; align-items: center; gap: 4px; flex-shrink: 0; padding: 1px 4px; background: #262626;
    border: 1px solid #444; border-radius: 5px; }
  .dnavh button { height: 20px; padding: 0 9px; background: #233a5c; border: 1px solid #4c8bf5; color: #cfe1ff;
    border-radius: 4px; cursor: pointer; font-size: 11.5px; white-space: nowrap; }
  .dnavh button:hover:not(:disabled) { background: #2c4a73; color: #fff; }
  .dnavh button:disabled { opacity: .35; cursor: default; }
  .dcount { min-width: 38px; text-align: center; color: #8ab4f8; font-size: 11px; white-space: nowrap; }
  .dtitle { color: #cfe1ff; font-size: 12.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-family: ui-monospace, monospace; }
  .dwarn { color: #e6a23c; font-size: 11.5px; flex-shrink: 0; }
  .dwarn.trunc { display: block; padding: 6px 2px; }
  .dback { background: #232323; border: 1px solid #3a3a3a; color: #bbb; border-radius: 5px; padding: 2px 10px; font-size: 12px; cursor: pointer; flex-shrink: 0; }
  .dback:hover { border-color: #8ab4f8; color: #8ab4f8; }
  .dsubj { color: #eee; font-size: 15px; font-weight: 600; }
  .dmeta { color: #888; font-size: 12px; margin-top: 4px; word-break: break-all; }
  .dmsg { margin: 10px 0 0; padding: 8px 10px; background: #171717; border: 1px solid #2a2a2a; border-radius: 6px;
    color: #bbb; font-size: 12.5px; white-space: pre-wrap; word-break: break-word; max-height: 140px; overflow-y: auto; }
  .dflabel { margin-top: 14px; color: #999; font-size: 12px; border-bottom: 1px solid #2a2a2a; padding-bottom: 6px; }
  .dfiles { margin-top: 4px; }
  .dfile { display: flex; align-items: center; gap: 8px; width: 100%; text-align: left; background: none; border: none;
    color: #ccc; padding: 5px 6px; border-radius: 5px; cursor: pointer; font: inherit; font-size: 12.5px; }
  .dfile:hover { background: #262626; }
  .st { width: 18px; height: 18px; flex-shrink: 0; display: inline-flex; align-items: center; justify-content: center;
    border-radius: 4px; font-size: 11px; font-weight: 600; color: #ddd; background: #333; }
  .st.st-a { background: #1f4d2b; color: #9fe0a8; }
  .st.st-m { background: #4d3f1f; color: #e6c07b; }
  .st.st-d { background: #4d1f1f; color: #f0a0a0; }
  .st.st-r { background: #35204d; color: #c8a6f0; }
  .dp { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-family: ui-monospace, monospace; font-size: 12px; }
  .oldp { color: #777; }
  .gempty { flex: 1; display: flex; align-items: center; justify-content: center; color: #777; font-size: 12.5px; padding: 20px; text-align: center; }
</style>
