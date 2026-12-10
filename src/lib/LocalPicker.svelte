<script lang="ts">
  import { invoke } from '@tauri-apps/api/core';
  import { SvelteSet } from 'svelte/reactivity';

  type Props = {
    mode: 'upload' | 'folder';
    onClose: () => void;
    onPick: (paths: string[]) => void;
  };
  let { mode, onClose, onPick }: Props = $props();

  type LEntry = { name: string; path: string; is_dir: boolean; size: number; modified: number; is_link?: boolean };

  let cur = $state('');
  let pathInput = $state('');
  let entries = $state.raw<LEntry[]>([]);
  let loading = $state(false);
  let error = $state('');
  const sel = new SvelteSet<string>();
  let seq = 0;

  async function load(path: string) {
    const my = ++seq;
    loading = true;
    error = '';
    try {
      const list = await invoke<LEntry[]>('local_list', { path });
      if (my !== seq) return;
      cur = path;
      pathInput = path;
      entries = list.slice().sort((a, b) =>
        a.is_dir === b.is_dir ? a.name.localeCompare(b.name) : a.is_dir ? -1 : 1,
      );
    } catch (e) {
      if (my === seq) error = String(e);
    } finally {
      if (my === seq) loading = false;
    }
  }

  async function init() {
    try {
      const home = await invoke<string>('local_home');
      await load(home);
    } catch (e) {
      error = String(e);
    }
  }
  void init();

  function sepOf(p: string): string {
    return p.includes('\\') && !p.includes('/') ? '\\' : '/';
  }

  function parentPath(p: string): string {
    const sep = sepOf(p);
    const i = p.lastIndexOf(sep);
    if (i < 0) return p;
    if (i === 0) return sep;
    let parent = p.slice(0, i);
    if (/^[A-Za-z]:$/.test(parent)) parent += sep;
    return parent || sep;
  }

  function visibleEntries(): LEntry[] {
    return mode === 'folder' ? entries.filter((e) => e.is_dir) : entries;
  }

  function toggle(path: string) {
    if (sel.has(path)) sel.delete(path);
    else sel.add(path);
  }

  function selectAll() {
    for (const e of visibleEntries()) sel.add(e.path);
  }

  function clearSel() {
    sel.clear();
  }

  function rowClick(e: LEntry) {
    if (mode === 'folder') {
      if (e.is_dir) void load(e.path);
      return;
    }
    toggle(e.path);
  }

  function rowDbl(e: LEntry) {
    if (e.is_dir) void load(e.path);
  }

  function confirm() {
    if (mode === 'folder') {
      if (cur) onPick([cur]);
      return;
    }
    if (!sel.size) return;
    onPick([...sel]);
  }
</script>

<svelte:window onkeydown={(e) => { if (e.key === 'Escape') { e.preventDefault(); onClose(); } }} />

<button class="lpmask" aria-label="关闭本地文件选择" onpointerdown={(e) => { e.preventDefault(); onClose(); }}
        onclick={onClose}></button>
<div class="lpdlg" role="dialog" aria-modal="true" aria-label={mode === 'upload' ? '选择要上传的文件或文件夹' : '选择下载目录'}>
  <header class="lphead">
    <span class="lptitle">{mode === 'upload' ? '上传：选择本地文件 / 文件夹' : '下载：选择本地目录'}</span>
    <span class="lpspacer"></span>
    <button class="lpx" type="button" onclick={onClose} aria-label="关闭">✕</button>
  </header>

  <div class="lpbar">
    <button type="button" onclick={() => void load(parentPath(cur))} title="上一级">↑</button>
    <button type="button" onclick={() => void init()} title="主目录">~</button>
    <input class="lppath" bind:value={pathInput} aria-label="本地路径"
           onkeydown={(e) => { if (e.key === 'Enter') void load(pathInput.trim()); }} />
    <button type="button" onclick={() => void load(pathInput.trim())} title="跳转">→</button>
    <button type="button" onclick={() => void load(cur)} title="刷新">⟳</button>
  </div>

  <div class="lplist" role="listbox" aria-multiselectable={mode === 'upload'}>
    {#if loading}
      <div class="lpmsg">读取中…</div>
    {:else if error}
      <div class="lpmsg err">{error}</div>
    {:else if !visibleEntries().length}
      <div class="lpmsg">{mode === 'folder' ? '该目录下没有子目录' : '空目录'}</div>
    {:else}
      {#if mode === 'upload'}
        <div class="lptools">
          <button type="button" onclick={selectAll}>全选</button>
          <button type="button" onclick={clearSel} disabled={!sel.size}>清空</button>
          <span class="lpselinfo">已选 {sel.size} 项</span>
        </div>
      {/if}
      {#each visibleEntries() as e (e.path)}
        {#if mode === 'upload'}
          <button type="button" class="lprow" class:on={sel.has(e.path)}
                  role="option" aria-selected={sel.has(e.path)}
                  onclick={() => rowClick(e)} ondblclick={() => rowDbl(e)} title={e.path}>
            <span class="lpck" class:checked={sel.has(e.path)}></span>
            <span class="lpicon">{e.is_dir ? '📁' : '📄'}</span>
            <span class="lpname">{e.name}</span>
            {#if e.is_link}<span class="lplink">↗</span>{/if}
          </button>
        {:else}
          <button type="button" class="lprow dir" onclick={() => rowClick(e)} ondblclick={() => rowDbl(e)} title={e.path}>
            <span class="lpicon">📁</span>
            <span class="lpname">{e.name}</span>
            {#if e.is_link}<span class="lplink">↗</span>{/if}
          </button>
        {/if}
      {/each}
    {/if}
  </div>

  <footer class="lpfoot">
    <span class="lpcur" title={cur}>{mode === 'folder' ? `下载到：${cur}` : `当前目录：${cur}`}</span>
    <span class="lpspacer"></span>
    <button type="button" onclick={onClose}>取消</button>
    <button type="button" class="primary" disabled={loading || (mode === 'folder' ? !cur : !sel.size)} onclick={confirm}>
      {mode === 'folder' ? '下载到当前目录' : `上传${sel.size ? ` ${sel.size} 项` : ''}`}
    </button>
  </footer>
</div>

<style>
  .lpmask { position: fixed; inset: 0; z-index: 130; padding: 0; border: none; background: rgba(0, 0, 0, .55); cursor: default; }
  .lpdlg { position: fixed; z-index: 131; left: 50%; top: 8vh; transform: translateX(-50%); width: 720px; max-width: 92vw; height: 70vh;
    display: flex; flex-direction: column; background: #1d1d1d; border: 1px solid #3a3a3a; border-radius: 8px;
    box-shadow: 0 12px 36px rgba(0, 0, 0, .6); overflow: hidden; }
  .lphead { display: flex; align-items: center; gap: 8px; padding: 8px 12px; border-bottom: 1px solid #2a2a2a; flex-shrink: 0; }
  .lptitle { color: #eee; font-weight: 600; font-size: 13px; }
  .lpspacer { flex: 1; }
  .lpx { background: none; border: none; color: #999; cursor: pointer; font-size: 14px; }
  .lpx:hover { color: #fff; }
  .lpbar { display: flex; gap: 5px; padding: 6px 10px; border-bottom: 1px solid #2a2a2a; flex-shrink: 0; }
  .lpbar button { background: #232323; border: 1px solid #3a3a3a; color: #bbb; border-radius: 5px; padding: 2px 9px; font-size: 12px; cursor: pointer; }
  .lpbar button:hover { border-color: #8ab4f8; color: #8ab4f8; }
  .lppath { flex: 1; min-width: 0; padding: 4px 8px; background: #262626; border: 1px solid #444; border-radius: 5px; color: #eee; font-size: 12px; outline: none; }
  .lppath:focus { border-color: #8ab4f8; }
  .lplist { flex: 1; min-height: 0; overflow: auto; padding: 4px 6px; }
  .lptools { display: flex; align-items: center; gap: 8px; padding: 2px 4px 6px; color: #888; font-size: 11.5px; }
  .lptools button { background: #232323; border: 1px solid #3a3a3a; color: #bbb; border-radius: 4px; padding: 1px 8px; font-size: 11.5px; cursor: pointer; }
  .lptools button:disabled { opacity: .5; cursor: default; }
  .lpselinfo { margin-left: auto; }
  .lprow { display: flex; align-items: center; gap: 8px; width: 100%; text-align: left; background: none; border: none;
    color: #ccc; padding: 5px 8px; border-radius: 5px; cursor: pointer; font: inherit; font-size: 12.5px; }
  .lprow:hover { background: #262626; }
  .lprow.on { background: #22304a; color: #cfe1ff; }
  .lpck { width: 13px; height: 13px; flex-shrink: 0; border: 1px solid #666; border-radius: 3px; background: #1a1a1a; position: relative; }
  .lpck.checked { background: #4c8bf5; border-color: #4c8bf5; }
  .lpck.checked::after { content: ''; position: absolute; left: 3px; top: 0px; width: 3px; height: 7px;
    border: solid #fff; border-width: 0 2px 2px 0; transform: rotate(45deg); }
  .lpicon { width: 16px; flex-shrink: 0; }
  .lpname { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .lplink { color: #8ab4f8; font-size: 11px; flex-shrink: 0; }
  .lpmsg { padding: 18px 12px; color: #888; font-size: 12.5px; }
  .lpmsg.err { color: #e57373; white-space: pre-wrap; }
  .lpfoot { display: flex; align-items: center; gap: 8px; padding: 8px 12px; border-top: 1px solid #2a2a2a; flex-shrink: 0; }
  .lpcur { color: #777; font-size: 11.5px; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .lpfoot button { background: #232323; border: 1px solid #3a3a3a; color: #bbb; border-radius: 5px; padding: 3px 12px; font-size: 12px; cursor: pointer; }
  .lpfoot button:hover:not(:disabled) { border-color: #8ab4f8; color: #8ab4f8; }
  .lpfoot button.primary { border-color: #4c8bf5; background: #233a5c; color: #cfe1ff; }
  .lpfoot button:disabled { opacity: .5; cursor: default; }
</style>
