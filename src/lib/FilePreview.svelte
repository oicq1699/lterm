<script lang="ts">
  import { invoke } from '@tauri-apps/api/core';
  import CodeEditor from './CodeEditor.svelte';
  import { languageDescFor } from './cmLanguage';

  type Props = {
    sid: string; path: string; name: string; nonce?: number; line?: number; active?: boolean;
    onSaved?: (path: string) => void;
    onEditingChange?: (editing: boolean) => void;
    onGit?: () => void;
  };
  let { sid, path, name, nonce = 0, line, active = false, onSaved, onEditingChange, onGit }: Props = $props();

  type Payload = {
    kind: 'text' | 'image' | 'binary' | 'too_large';
    data: string;
    mime: string | null;
    size: number | null;
    mtime: number;
    mode: number | null;
    truncated: boolean;
    encoding_hint: string | null;
  };
  type SaveOutcome = { conflict: boolean; size: number; mtime: number };
  type Encoding = 'utf-8' | 'utf-8-bom' | 'gbk' | 'gb18030' | 'shift_jis' | 'big5' | 'windows-1252' | 'utf-16le' | 'utf-16be' | 'lossy';
  type EncChoice = 'auto' | Exclude<Encoding, 'lossy'>;
  type Decoded = { text: string; enc: Encoding; bom: boolean };

  let payload = $state<Payload | null>(null);
  let loading = $state(false);
  let error = $state('');
  let zoom = $state<'fit' | 'actual'>('fit');
  let imgFailed = $state(false);
  let copied = $state(false);

  let selectedEncoding = $state<EncChoice>('auto');
  let lastPath = '';

  let editing = $state(false);
  let draft = $state('');
  let editOriginal = $state('');
  let editEol = $state('\n');
  let editEncoding = $state<Encoding>('utf-8');
  let editBom = $state(false);
  let saving = $state(false);
  let saveError = $state('');
  let saveNote = $state('');
  let conflict = $state<{ size: number; mtime: number } | null>(null);

  let seq = 0;

  function b64Bytes(s: string): Uint8Array {
    const bin = atob(s);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }

  function tryDecodeBytes(bytes: Uint8Array, label: string, fatal = false): string | null {
    try { return new TextDecoder(label, { fatal }).decode(bytes); } catch { return null; }
  }

  function startsWith(bytes: Uint8Array, prefix: number[]): boolean {
    return prefix.every((b, i) => bytes[i] === b);
  }

  function decodeAuto(bytes: Uint8Array, hint: string | null): Decoded {
    if (hint === 'utf-16le' || hint === 'utf-16be') {
      const s = tryDecodeBytes(bytes, hint);
      if (s !== null) return { text: s, enc: hint, bom: true };
    }
    if (startsWith(bytes, [0xef, 0xbb, 0xbf])) {
      const s = tryDecodeBytes(bytes, 'utf-8');
      if (s !== null) return { text: s, enc: 'utf-8-bom', bom: true };
    }
    if (startsWith(bytes, [0xff, 0xfe])) {
      const s = tryDecodeBytes(bytes, 'utf-16le');
      if (s !== null) return { text: s, enc: 'utf-16le', bom: true };
    }
    if (startsWith(bytes, [0xfe, 0xff])) {
      const s = tryDecodeBytes(bytes, 'utf-16be');
      if (s !== null) return { text: s, enc: 'utf-16be', bom: true };
    }
    const utf8 = tryDecodeBytes(bytes, 'utf-8', true);
    if (utf8 !== null) return { text: utf8, enc: 'utf-8', bom: false };
    const gbk = tryDecodeBytes(bytes, 'gbk');
    if (gbk !== null) return { text: gbk, enc: 'gbk', bom: false };
    return { text: new TextDecoder().decode(bytes), enc: 'lossy', bom: false };
  }

  type ManualSpec = { label: string; enc: Encoding; bom: boolean | 'preserve' };
  const MANUAL: Record<Exclude<EncChoice, 'auto'>, ManualSpec> = {
    'utf-8': { label: 'utf-8', enc: 'utf-8', bom: false },
    'utf-8-bom': { label: 'utf-8', enc: 'utf-8-bom', bom: true },
    'gbk': { label: 'gbk', enc: 'gbk', bom: false },
    'gb18030': { label: 'gb18030', enc: 'gb18030', bom: false },
    'shift_jis': { label: 'shift_jis', enc: 'shift_jis', bom: false },
    'big5': { label: 'big5', enc: 'big5', bom: false },
    'windows-1252': { label: 'windows-1252', enc: 'windows-1252', bom: false },
    'utf-16le': { label: 'utf-16le', enc: 'utf-16le', bom: 'preserve' },
    'utf-16be': { label: 'utf-16be', enc: 'utf-16be', bom: 'preserve' },
  };

  function decodeManual(bytes: Uint8Array, choice: Exclude<EncChoice, 'auto'>): Decoded {
    const spec = MANUAL[choice];
    const text = tryDecodeBytes(bytes, spec.label);
    if (text === null) return { text: new TextDecoder().decode(bytes), enc: 'lossy', bom: false };
    let bom = spec.bom;
    if (bom === 'preserve') {
      bom = choice === 'utf-16le' ? startsWith(bytes, [0xff, 0xfe]) : startsWith(bytes, [0xfe, 0xff]);
    }
    return { text, enc: spec.enc, bom };
  }

  function encLabel(e: Encoding): string {
    switch (e) {
      case 'utf-8': return 'UTF-8';
      case 'utf-8-bom': return 'UTF-8 BOM';
      case 'gbk': return 'GBK';
      case 'gb18030': return 'GB18030';
      case 'shift_jis': return 'Shift-JIS';
      case 'big5': return 'Big5';
      case 'windows-1252': return 'Latin-1';
      case 'utf-16le': return 'UTF-16LE';
      case 'utf-16be': return 'UTF-16BE';
      default: return '未知编码';
    }
  }

  async function load(p: string) {
    if (!p) return;
    const my = ++seq;
    loading = true;
    error = '';
    saveNote = '';
    payload = null;
    imgFailed = false;
    zoom = 'fit';
    try {
      const r = await invoke<Payload>('sftp_preview', { sid, path: p });
      if (my !== seq) return;
      payload = r;
    } catch (e) {
      if (my !== seq) return;
      error = String(e);
    } finally {
      if (my === seq) loading = false;
    }
  }

  $effect(() => {
    const p = path;
    void nonce;
    if (p !== lastPath) {
      lastPath = p;
      selectedEncoding = 'auto';
    }
    if (p) void load(p);
  });

  const decoded = $derived.by((): Decoded => {
    if (payload?.kind !== 'text') return { text: '', enc: 'utf-8', bom: false };
    const bytes = b64Bytes(payload.data);
    return selectedEncoding === 'auto' ? decodeAuto(bytes, payload.encoding_hint) : decodeManual(bytes, selectedEncoding);
  });
  const text = $derived(decoded.text);
  const editable = $derived(payload?.kind === 'text' && !payload.truncated && decoded.enc !== 'lossy');
  const dirty = $derived(editing && draft !== editOriginal);
  const encodingLabel = $derived(encLabel(decoded.enc));
  const editEncLabel = $derived(
    editEncoding === 'utf-8-bom' ? 'UTF-8 BOM' : `${encLabel(editEncoding)}${editBom ? ' BOM' : ''}`,
  );
  const languageName = $derived(payload?.kind === 'text' ? languageDescFor(path)?.name ?? '' : '');

  const fmtSize = (n: number | null) => n == null ? '—'
    : n >= 1073741824 ? (n / 1073741824).toFixed(2) + ' G'
    : n >= 1048576 ? (n / 1048576).toFixed(1) + ' M'
    : n >= 1024 ? (n / 1024).toFixed(0) + ' K' : `${n} B`;
  const fmtDate = (t: number) => t ? new Date(t * 1000).toLocaleString('zh-CN') : '—';
  const fmtMode = (m: number | null) => m == null ? '—' : '0' + (m & 0o7777).toString(8).padStart(3, '0');

  async function copyPath() {
    try {
      await invoke('clipboard_write', { text: path });
      copied = true;
      setTimeout(() => { copied = false; }, 1200);
    } catch { /* 忽略 */ }
  }

  function startEdit() {
    if (!editable) return;
    editEol = text.includes('\r\n') ? '\r\n' : '\n';
    editEncoding = decoded.enc;
    editBom = decoded.bom;
    draft = text.replace(/\r\n/g, '\n');
    editOriginal = draft;
    conflict = null;
    saveError = '';
    saveNote = '';
    editing = true;
  }

  function cancelEdit() {
    if (saving) return;
    if (dirty && !confirm('放弃未保存的修改？')) return;
    editing = false;
    conflict = null;
    saveError = '';
  }

  async function doSave(force: boolean) {
    const p = payload;
    if (!p || saving) return;
    saving = true;
    saveError = '';
    conflict = null;
    try {
      let out = draft;
      if (editEol === '\r\n') out = out.replace(/\n/g, '\r\n');
      const encForSave = editEncoding === 'utf-8-bom' ? 'utf-8' : editEncoding;
      const r = await invoke<SaveOutcome>('sftp_preview_save', {
        sid,
        path,
        text: out,
        encoding: encForSave,
        bom: editBom,
        expectMtime: p.mtime,
        expectSize: p.size ?? 0,
        force,
      });
      if (r.conflict) {
        conflict = { size: r.size, mtime: r.mtime };
        return;
      }
      editing = false;
      onSaved?.(path);
      await load(path);
      saveNote = '已保存';
    } catch (e) {
      saveError = String(e);
    } finally {
      saving = false;
    }
  }

  async function reloadRemote() {
    editing = false;
    conflict = null;
    saveError = '';
    await load(path);
  }

  let lastEditing = false;
  $effect(() => {
    const e = editing;
    if (e !== lastEditing) {
      lastEditing = e;
      onEditingChange?.(e);
    }
  });
</script>

{#if path}
  <div class="head">
    <div class="titles">
      <div class="hname" title={name}>{name}</div>
      <div class="hpath" title={path}>{path}</div>
    </div>
    {#if payload}
      <div class="chips">
        <span>{fmtSize(payload.size)}</span>
        <span>{fmtDate(payload.mtime)}</span>
        <span>{fmtMode(payload.mode)}</span>
        {#if languageName}<span>{languageName}</span>{/if}
        {#if editing}
          <span class="editchip">{dirty ? '有未保存修改' : '未修改'}</span>
          <span class="editchip">{editEncLabel}</span>
          <span class="editchip">{editEol === '\r\n' ? 'CRLF' : 'LF'}</span>
        {:else if payload.kind === 'text' && !editable}
          <span class="ro" title="只有未截断且能按所选编码解码的文本可以编辑">
            {payload.truncated ? '过大 · 只读' : '编码不可用 · 只读'}
          </span>
        {/if}
        {#if saveNote}<span class="saved">{saveNote}</span>{/if}
      </div>
    {/if}
    <div class="ops">
      {#if editing}
        <button class="primary" disabled={saving || !dirty || !!conflict} onclick={() => void doSave(false)}>
          {saving ? '保存中…' : '保存'}
        </button>
        <button disabled={saving} onclick={cancelEdit}>取消</button>
      {:else}
        {#if payload?.kind === 'text'}
          <select class="encsel" bind:value={selectedEncoding}
                  title="文本编码：自动判断错误时可手动切换，切换后按该编码重新显示" aria-label="文本编码">
            <option value="auto">自动（{encodingLabel}）</option>
            <option value="utf-8">UTF-8</option>
            <option value="utf-8-bom">UTF-8 BOM</option>
            <option value="gbk">GBK</option>
            <option value="gb18030">GB18030</option>
            <option value="shift_jis">Shift-JIS</option>
            <option value="big5">Big5</option>
            <option value="windows-1252">Latin-1</option>
            <option value="utf-16le">UTF-16LE</option>
            <option value="utf-16be">UTF-16BE</option>
          </select>
        {/if}
        {#if editable}
          <button class="primary" onclick={startEdit} title="编辑（按当前编码保存）">编辑</button>
        {/if}
        {#if payload?.kind === 'image'}
          <button onclick={() => (zoom = zoom === 'fit' ? 'actual' : 'fit')}>
            {zoom === 'fit' ? '原始尺寸' : '适应窗口'}
          </button>
        {/if}
        {#if onGit}
          <button onclick={onGit} title="查看该文件的 Git 提交记录与版本比较">Git 记录</button>
        {/if}
        <button onclick={() => void copyPath()}>{copied ? '已复制' : '复制路径'}</button>
        <button onclick={() => void load(path)} title="按当前编码重新读取">⟳</button>
      {/if}
    </div>
  </div>

  <div class="body">
    {#if loading}
      <div class="msg">加载中…</div>
    {:else if error}
      <div class="msg err">{error}</div>
    {:else if payload?.kind === 'binary'}
      <div class="msg">二进制文件，无法预览<span class="sub">{fmtSize(payload.size)}</span></div>
    {:else if payload?.kind === 'too_large'}
      <div class="msg">图片超过 8 MiB，无法预览<span class="sub">{fmtSize(payload.size)}</span></div>
    {:else if payload?.kind === 'image'}
      <div class="imgwrap" class:actual={zoom === 'actual'}>
        {#if imgFailed}
          <div class="msg">图片无法解码<span class="sub">{payload.mime ?? ''}</span></div>
        {:else}
          <img src={`data:${payload.mime};base64,${payload.data}`} alt={name} onerror={() => (imgFailed = true)} />
        {/if}
      </div>
    {:else if payload?.kind === 'text'}
      {#if editing}
        {#if conflict}
          <div class="conflict">
            <span>远端文件已被修改（{fmtSize(conflict.size)} · {fmtDate(conflict.mtime)}），保存会覆盖对方的改动。</span>
            <button class="danger" onclick={() => void doSave(true)}>覆盖保存</button>
            <button onclick={() => void reloadRemote()}>重新加载</button>
          </div>
        {:else if saveError}
          <div class="banner err">
            <span>{saveError}</span>
            <button onclick={() => (saveError = '')} aria-label="关闭提示">✕</button>
          </div>
        {/if}
        <div class="cmwrap"><CodeEditor value={draft} {path} {active} onChange={(v) => (draft = v)} /></div>
      {:else if payload.truncated}
        <div class="banner">文件较大，仅显示前 1 MiB（共 {fmtSize(payload.size)}）</div>
        <pre class="plaincode">{text}</pre>
      {:else if text.length === 0}
        <div class="msg">空文件</div>
      {:else}
        <div class="cmwrap"><CodeEditor value={text} {path} readOnly {active} {line} /></div>
      {/if}
    {/if}
  </div>
{:else}
  <div class="msg empty">选择左侧文件预览</div>
{/if}

<style>
  .head { display: flex; align-items: center; gap: 12px; padding: 8px 12px; background: #161616; border-bottom: 1px solid #2a2a2a; flex-shrink: 0; }
  .titles { min-width: 0; flex: 1; }
  .hname { color: #eee; font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .hpath { color: #777; font-size: 12px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; margin-top: 1px; }
  .chips { display: flex; gap: 10px; color: #888; font-size: 12px; flex-shrink: 1; min-width: 0; overflow: hidden; }
  .chips .ro { color: #e6a23c; }
  .chips .saved { color: #7cc47f; }
  .chips .editchip { color: #8ab4f8; }
  .ops { display: flex; gap: 6px; flex-shrink: 0; }
  .ops button { background: #232323; border: 1px solid #3a3a3a; color: #bbb; border-radius: 5px; padding: 3px 9px; font-size: 12px; cursor: pointer; }
  .ops button:hover { border-color: #8ab4f8; color: #8ab4f8; }
  .ops button.primary { border-color: #4c8bf5; background: #233a5c; color: #cfe1ff; }
  .ops button:disabled { opacity: .5; cursor: default; }
  .ops button:disabled:hover { border-color: #3a3a3a; color: #bbb; }
  .ops .encsel { background: #232323; border: 1px solid #3a3a3a; color: #bbb; border-radius: 5px; padding: 3px 4px; font-size: 12px; max-width: 130px; }
  .body { flex: 1; min-height: 0; display: flex; flex-direction: column; }
  .msg { flex: 1; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 6px; color: #888; font-size: 13px; }
  .msg.err { color: #e57373; }
  .msg.empty { height: 100%; }
  .sub { color: #666; font-size: 12px; }
  .imgwrap { flex: 1; min-height: 0; display: flex; align-items: center; justify-content: center; overflow: auto; padding: 12px; }
  .imgwrap.actual { align-items: flex-start; justify-content: flex-start; }
  .imgwrap img { max-width: 100%; max-height: 100%; object-fit: contain; }
  .imgwrap.actual img { max-width: none; max-height: none; }
  .cmwrap { flex: 1; min-height: 0; }
  .plaincode { flex: 1; min-height: 0; overflow: auto; margin: 0; padding: 12px 16px; white-space: pre; color: #ccc;
    font-family: var(--fe-font, ui-monospace, "JetBrains Mono", "Sarasa Mono SC", "Microsoft YaHei Mono", monospace);
    font-size: var(--fe-size, 12.5px); line-height: 1.5; }
  .banner { padding: 4px 12px; background: #3a2f18; color: #e6c07b; font-size: 12px; border-bottom: 1px solid #4a3c20; flex-shrink: 0; }
  .conflict { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; padding: 6px 12px; font-size: 12px;
    background: #3a2f18; color: #e6c07b; border-bottom: 1px solid #4a3c20; flex-shrink: 0; }
  .conflict button { background: #2a2a2a; border: 1px solid #5c4a26; color: #e6c07b; border-radius: 5px; padding: 2px 9px; font-size: 12px; cursor: pointer; }
  .conflict button.danger { background: #4a1d1d; border-color: #6b2b2b; color: #f0a0a0; }
  .banner.err { display: flex; justify-content: space-between; align-items: center; background: #4a1d1d; color: #f0a0a0; border-bottom-color: #6b2b2b; }
  .banner.err button { background: none; border: none; color: inherit; cursor: pointer; }
</style>