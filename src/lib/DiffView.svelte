<script lang="ts">
  type Props = { text: string };
  let { text }: Props = $props();

  type Line = {
    kind: 'hunk' | 'add' | 'del' | 'ctx' | 'meta' | 'note';
    text: string;
    oldNo: number | null;
    newNo: number | null;
  };

  const MAX_LINES = 6000;

  const parsed = $derived.by(() => {
    const out: Line[] = [];
    let oldNo = 0;
    let newNo = 0;
    let inHunk = false;
    let cut = false;
    const raw = text.split('\n');
    for (let i = 0; i < raw.length; i++) {
      const l = raw[i];
      if (l === '' && i === raw.length - 1) break;
      if (out.length >= MAX_LINES) {
        cut = true;
        break;
      }
      // 新文件的头部行：即使上一个 hunk 还没结束也要先切回文件头状态
      if (l.startsWith('diff --git')) {
        inHunk = false;
        out.push({ kind: 'meta', text: l, oldNo: null, newNo: null });
        continue;
      }
      if (!inHunk) {
        if (
          l.startsWith('index ') || l.startsWith('--- ') || l.startsWith('+++ ') ||
          l.startsWith('new file') || l.startsWith('deleted file') || l.startsWith('old mode') ||
          l.startsWith('new mode') || l.startsWith('similarity') || l.startsWith('rename ') ||
          l.startsWith('Binary files ')
        ) {
          out.push({ kind: 'meta', text: l, oldNo: null, newNo: null });
          continue;
        }
        if (l === '') continue;
      }
      if (inHunk && l.startsWith('\\')) {
        out.push({ kind: 'note', text: l, oldNo: null, newNo: null });
        continue;
      }
      const h = l.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
      if (h) {
        oldNo = Number(h[1]);
        newNo = Number(h[2]);
        inHunk = true;
        out.push({ kind: 'hunk', text: l, oldNo: null, newNo: null });
        continue;
      }
      if (!inHunk) {
        out.push({ kind: 'meta', text: l, oldNo: null, newNo: null });
      } else if (l.startsWith('+')) {
        out.push({ kind: 'add', text: l.slice(1), oldNo: null, newNo: newNo++ });
      } else if (l.startsWith('-')) {
        out.push({ kind: 'del', text: l.slice(1), oldNo: oldNo++, newNo: null });
      } else if (l.startsWith(' ')) {
        out.push({ kind: 'ctx', text: l.slice(1), oldNo: oldNo++, newNo: newNo++ });
      } else {
        out.push({ kind: 'meta', text: l, oldNo: null, newNo: null });
      }
    }
    return { lines: out, cut };
  });
</script>

<div class="diff">
  {#if parsed.lines.length === 0}
    <div class="empty">没有差异（两个版本内容相同）</div>
  {:else}
    <div class="rows">
      {#each parsed.lines as l}
        <div class="ln {l.kind}">
          <span class="no">{l.oldNo ?? ''}</span>
          <span class="no">{l.newNo ?? ''}</span>
          <span class="tx">{l.text || ' '}</span>
        </div>
      {/each}
    </div>
    {#if parsed.cut}
      <div class="cut">差异过长，仅显示前 {MAX_LINES} 行</div>
    {/if}
  {/if}
</div>

<style>
  .diff { flex: 1; min-height: 0; overflow: auto; background: #141414; }
  .rows { min-width: max-content; padding: 4px 0 12px; }
  .ln { display: flex; align-items: stretch; font-family: ui-monospace, "JetBrains Mono", "Sarasa Mono SC", monospace;
    font-size: 12px; line-height: 18px; white-space: pre; color: #bbb; }
  .no { width: 44px; flex-shrink: 0; text-align: right; padding: 0 6px; color: #5c5c5c; background: #171717;
    border-right: 1px solid #242424; user-select: none; }
  .tx { padding: 0 10px; min-width: 0; }
  .ln.add { background: rgba(46, 160, 67, .16); }
  .ln.add .tx { color: #b8e6b8; }
  .ln.del { background: rgba(248, 81, 73, .16); }
  .ln.del .tx { color: #f2b8b5; }
  .ln.hunk { background: #1c2a3d; }
  .ln.hunk .tx { color: #8ab4f8; }
  .ln.meta .tx { color: #7f7f7f; }
  .ln.note .tx { color: #999; font-style: italic; }
  .ln.ctx .tx { color: #b9b9b9; }
  .empty { padding: 24px; color: #888; text-align: center; }
  .cut { padding: 8px 14px; color: #e6a23c; font-size: 12px; }
</style>
