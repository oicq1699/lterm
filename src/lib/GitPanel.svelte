<script lang="ts">
  import { invoke } from '@tauri-apps/api/core';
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
  };
  let { sid, root, branch = '', filePath = null, open, openSeq, onClose, onOpenFile }: Props = $props();

  // 部分 WebView 在列表项获得焦点或原生 tooltip 刚消失时会丢掉随后的 click；
  // 关闭同时挂 pointerdown，不把能否关窗押在 click 是否送达上。
  function closeOnPointer(e: PointerEvent) {
    e.preventDefault();
    e.stopPropagation();
    onClose();
  }

  type Commit = {
    hash: string; short: string; author: string; email: string;
    time: number; subject: string; message: string;
  };
  type FileChange = { status: string; path: string; old_path: string | null };
  type CommitFiles = { files: FileChange[]; truncated: boolean };
  type DiffOut = { text: string; truncated: boolean };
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

  let files = $state.raw<FileChange[]>([]);
  let filesTruncated = $state(false);
  let filesLoading = $state(false);
  let filesError = $state('');
  let filesSeq = 0;

  let diff = $state<DiffOut | null>(null);
  let diffTitle = $state('');
  let diffLoading = $state(false);
  let diffError = $state('');
  let diffSeq = 0;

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

  async function selectCommit(c: Commit) {
    detailCommit = c;
    diff = null;
    diffError = '';
    diffTitle = '';
    diffSeq++;
    files = [];
    filesTruncated = false;
    filesError = '';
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

  function prevOf(c: Commit): Commit | null {
    const i = idxOf(c.hash);
    return i >= 0 && i + 1 < commits.length ? commits[i + 1] : null;
  }

  async function showDiff(load: () => Promise<DiffOut>, title: string) {
    const my = ++diffSeq;
    diffLoading = true;
    diffError = '';
    diff = null;
    diffTitle = title;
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
    );
  }

  function comparePrev(c: Commit) {
    const prev = prevOf(c);
    if (!prev || !filePath) return;
    void showDiff(
      () => invoke<DiffOut>('sftp_git_diff', { sid, root: trimRoot, from: prev.hash, to: c.hash, path: filePath }),
      `${prev.short} → ${c.short} · ${rel(filePath)}`,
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
    );
  }

  function openCommitFile(f: FileChange) {
    if (!detailCommit) return;
    const abs = `${trimRoot}/${f.path}`;
    void showDiff(
      () => invoke<DiffOut>('sftp_git_commit_diff', { sid, root: trimRoot, rev: detailCommit!.hash, path: abs }),
      `${detailCommit.short} · ${f.path}（与父提交比较）`,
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
  }

  function resetForOpen() {
    scope = filePath ? 'file' : 'repo';
    follow = true;
    commits = [];
    exhausted = false;
    error = '';
    selected = [];
    logSeq++;
    resetDetail();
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
  if (open && e.key === 'Escape') { e.preventDefault(); onClose(); }
}} />

<button class="gmask" class:hidden={!open} inert={!open} aria-hidden={!open}
        aria-label="关闭 Git 记录" onpointerdown={closeOnPointer} onclick={onClose}></button>
<div class="gdlg" class:hidden={!open} inert={!open} role="dialog" aria-modal="true" aria-label="Git 记录">
  <header class="ghead">
    <div class="gtitle">
      <span class="gname">Git 记录</span>
      <span class="groot" title={trimRoot}>{trimRoot}</span>
    </div>
    {#if branch}<span class="gbranch" title="当前分支">⎇ {branch}</span>{/if}
    <span class="gspacer"></span>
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
    <span class="gspacer"></span>
    <button class="greload" onclick={reload} title="重新读取">⟳</button>
    <button class="gx2" type="button" onpointerdown={closeOnPointer} onclick={onClose} aria-label="关闭 Git 记录">关闭</button>
  </div>

  <div class="gbody">
    <div class="glist">
      {#if loading && !commits.length}
        <div class="gmsg">读取中…</div>
      {:else if error}
        <div class="gmsg err">{error}</div>
      {:else if !commits.length}
        <div class="gmsg">{scope === 'file' ? '该文件还没有提交记录' : '仓库还没有提交记录'}</div>
      {:else}
        {#each commits as c (c.hash)}
          <div class="gc" class:active={detailCommit?.hash === c.hash} role="button" tabindex="0"
               onclick={() => void selectCommit(c)}
               onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); void selectCommit(c); } }}>
            {#if scope === 'file'}
              <input class="gck" type="checkbox" checked={selected.includes(c.hash)}
                     title="勾选两个提交进行比较"
                     onclick={(e) => e.stopPropagation()}
                     onchange={() => toggleSelect(c)} />
            {/if}
            <div class="gcmain">
              <div class="gcsubj" title={c.subject}>{c.subject || '（无提交信息）'}</div>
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

    <div class="gdetail">
      {#if scope === 'file'}
        <div class="gtools">
          {#if selected.length === 2}
            <button class="primary" onclick={compareSelected}>比较所选两个版本</button>
          {:else if detailCommit}
            <button class="primary" onclick={() => compareWorking(detailCommit!)}>与工作区比较</button>
            <button disabled={!prevOf(detailCommit)} onclick={() => comparePrev(detailCommit!)}>与上一版比较</button>
          {:else}
            <span class="ghint2">点选提交可与工作区/上一版比较；勾选两个提交可直接比较</span>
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
            <button class="dback" onclick={closeDiff}>返回提交详情</button>
          </div>
          <DiffView text={diff.text} />
        {:else if detailCommit}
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
          <div class="gempty">点击左侧提交查看改动详情；在「当前文件」下可比较版本</div>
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
  .ghead { position: relative; z-index: 2; display: flex; align-items: center; gap: 10px; padding: 8px 12px; border-bottom: 1px solid #2a2a2a; flex-shrink: 0; }
  .gtitle { display: flex; align-items: baseline; gap: 10px; min-width: 0; }
  .gname { color: #eee; font-weight: 600; }
  .groot { color: #777; font-size: 11.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 420px; }
  .gbranch { color: #8ab4f8; font-size: 12px; flex-shrink: 0; }
  .gspacer { flex: 1; }
  .gx { background: none; border: none; color: #999; cursor: pointer; font-size: 14px; }
  .gx:hover { color: #fff; }
  .gtabs { position: relative; z-index: 2; display: flex; align-items: center; gap: 8px; padding: 6px 12px; border-bottom: 1px solid #2a2a2a; flex-shrink: 0; }
  .gtabs > button { background: none; border: 1px solid transparent; color: #999; border-radius: 5px; padding: 3px 10px; font-size: 12.5px; cursor: pointer; }
  .gtabs > button:hover:not(:disabled) { color: #cfe1ff; }
  .gtabs > button.on { background: #233a5c; border-color: #4c8bf5; color: #cfe1ff; }
  .gtabs > button:disabled { color: #555; cursor: default; }
  .gsub { color: #8ab4f8; font-size: 12px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 360px; }
  .gfollow { display: flex; align-items: center; gap: 5px; color: #999; font-size: 12px; cursor: pointer; flex-shrink: 0; }
  .greload { margin-left: auto; }
  .gx2 { background: #232323; border: 1px solid #3a3a3a; color: #bbb; border-radius: 5px; padding: 3px 10px; font-size: 12px; cursor: pointer; flex-shrink: 0; }
  .gx2:hover { border-color: #8ab4f8; color: #8ab4f8; }
  .gbody { flex: 1; min-height: 0; display: flex; overflow: hidden; }
  .glist { width: 400px; flex-shrink: 0; border-right: 1px solid #2a2a2a; overflow-y: auto; padding: 0 4px 8px; }
  .gc { display: flex; align-items: flex-start; gap: 6px; padding: 7px 8px; border-radius: 5px; cursor: pointer; }
  .gc:hover { background: #262626; }
  .gc.active { background: #22304a; }
  .gck { margin-top: 3px; flex-shrink: 0; cursor: pointer; }
  .gcmain { min-width: 0; flex: 1; }
  .gcsubj { color: #ddd; font-size: 12.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .gc.active .gcsubj { color: #eef4ff; }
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
