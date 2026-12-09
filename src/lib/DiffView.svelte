<script lang="ts">
  type Props = { text: string };
  let { text }: Props = $props();

  type Cell = { no: number | null; text: string; kind: 'ctx' | 'add' | 'del' | 'empty' };
  type Row =
    | { kind: 'meta'; text: string }
    | { kind: 'hunk'; text: string }
    | { kind: 'pair'; left: Cell; right: Cell };

  const MAX_ROWS = 4000;

  // 把 unified diff 拆成左右两栏：连续的删除/新增按位置配对，多出来的行另一侧留空。
  const parsed = $derived.by(() => {
    const out: Row[] = [];
    const raw = text.split('\n');
    let oldNo = 0;
    let newNo = 0;
    let inHunk = false;
    let cut = false;
    let dels: Cell[] = [];
    let adds: Cell[] = [];
    const flush = () => {
      const n = Math.max(dels.length, adds.length);
      for (let i = 0; i < n; i++) {
        out.push({
          kind: 'pair',
          left: dels[i] ?? { no: null, text: '', kind: 'empty' },
          right: adds[i] ?? { no: null, text: '', kind: 'empty' },
        });
      }
      dels = [];
      adds = [];
    };

    for (let i = 0; i < raw.length; i++) {
      if (out.length >= MAX_ROWS) {
        cut = true;
        break;
      }
      const l = raw[i];
      if (l === '' && i === raw.length - 1) break;
      if (l.startsWith('diff --git')) {
        flush();
        inHunk = false;
        out.push({ kind: 'meta', text: l });
        continue;
      }
      if (l.startsWith('@@')) {
        flush();
        inHunk = true;
        const m = l.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
        if (m) {
          oldNo = Number(m[1]);
          newNo = Number(m[2]);
        }
        out.push({ kind: 'hunk', text: l });
        continue;
      }
      if (!inHunk) {
        // index / --- / +++ 只是文件头噪音，diff --git 已经给出文件信息
        if (l.startsWith('index ') || l.startsWith('--- ') || l.startsWith('+++ ')) continue;
        if (l === '') continue;
        out.push({ kind: 'meta', text: l });
        continue;
      }
      if (l.startsWith('\\')) {
        flush();
        out.push({ kind: 'meta', text: l });
        continue;
      }
      if (l.startsWith('-')) {
        dels.push({ no: oldNo++, text: l.slice(1), kind: 'del' });
        continue;
      }
      if (l.startsWith('+')) {
        adds.push({ no: newNo++, text: l.slice(1), kind: 'add' });
        continue;
      }
      if (l.startsWith(' ')) {
        flush();
        const lineText = l.slice(1);
        out.push({
          kind: 'pair',
          left: { no: oldNo++, text: lineText, kind: 'ctx' },
          right: { no: newNo++, text: lineText, kind: 'ctx' },
        });
        continue;
      }
      // hunk 之后出现文件头（罕见）或无法识别的行，按整行提示处理
      flush();
      out.push({ kind: 'meta', text: l });
    }
    flush();
    return { rows: out, cut };
  });
</script>

<div class="diff">
  {#if parsed.rows.length === 0}
    <div class="empty">没有差异（两个版本内容相同）</div>
  {:else}
    <div class="colhead">
      <span>旧版本</span>
      <span>新版本</span>
    </div>
    <div class="body">
      {#each parsed.rows as r}
        {#if r.kind === 'meta'}
          <div class="meta">{r.text || ' '}</div>
        {:else if r.kind === 'hunk'}
          <div class="hunkrow">{r.text}</div>
        {:else}
          <div class="pair">
            <div class="side {r.left.kind}">
              <span class="no">{r.left.no ?? ''}</span>
              <span class="tx">{r.left.text || ' '}</span>
            </div>
            <div class="side {r.right.kind}">
              <span class="no">{r.right.no ?? ''}</span>
              <span class="tx">{r.right.text || ' '}</span>
            </div>
          </div>
        {/if}
      {/each}
    </div>
    {#if parsed.cut}
      <div class="cut">差异过长，仅显示前 {MAX_ROWS} 行</div>
    {/if}
  {/if}
</div>

<style>
  .diff { flex: 1; min-height: 0; overflow: auto; background: #141414;
    font-family: ui-monospace, "JetBrains Mono", "Sarasa Mono SC", monospace; font-size: 12px; line-height: 18px; }
  .body { display: flex; flex-direction: column; }
  .colhead { position: sticky; top: 0; z-index: 2; display: flex; background: #1b1b1b; border-bottom: 1px solid #303030; }
  .colhead span { flex: 1 1 50%; min-width: 0; padding: 3px 10px; color: #888; font-size: 11.5px; }
  .colhead span + span { border-left: 1px solid #303030; }
  .pair { display: flex; align-items: stretch; border-bottom: 1px solid #191919; }
  .side { flex: 1 1 50%; min-width: 0; display: flex; align-items: flex-start; background: #141414; }
  .side + .side { border-left: 1px solid #303030; }
  .no { width: 44px; flex-shrink: 0; text-align: right; padding: 0 6px; color: #5c5c5c; background: #171717;
    border-right: 1px solid #242424; user-select: none; }
  .tx { flex: 1; min-width: 0; padding: 0 10px; white-space: pre-wrap; overflow-wrap: anywhere; color: #b9b9b9; }
  .side.add { background: rgba(46, 160, 67, .14); }
  .side.add .tx { color: #b8e6b8; }
  .side.del { background: rgba(248, 81, 73, .14); }
  .side.del .tx { color: #f2b8b5; }
  .side.empty { background: #151515; }
  .side.empty .tx { color: transparent; }
  .hunkrow { padding: 2px 10px; background: #1c2a3d; color: #8ab4f8; }
  .meta { padding: 2px 10px; color: #7f7f7f; white-space: pre-wrap; overflow-wrap: anywhere; }
  .empty { padding: 24px; color: #888; text-align: center; }
  .cut { padding: 8px 14px; color: #e6a23c; font-size: 12px; }
</style>
