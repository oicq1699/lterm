<script lang="ts">
  import { EditorState } from '@codemirror/state';
  import { HighlightStyle, ensureSyntaxTree, syntaxTree, type Language } from '@codemirror/language';
  import { tags, highlightTree } from '@lezer/highlight';
  import { languageDescFor } from './cmLanguage';

  type Props = { text: string; path?: string };
  let { text, path = '' }: Props = $props();

  type Cell = {
    no: number | null; text: string; kind: 'ctx' | 'add' | 'del' | 'empty';
    /** 在左侧/右侧完整文件中的行号（0 起），用于取高亮 token */
    li: number | null;
    ri: number | null;
  };
  type Row =
    | { kind: 'meta'; text: string }
    | { kind: 'hunk'; text: string }
    | { kind: 'pair'; left: Cell; right: Cell };

  const MAX_ROWS = 8000;
  // 高亮有成本：超大文件/超长内容直接退回纯文本，保证大 diff 不卡死
  const HL_MAX_LINES = 4000;
  const HL_MAX_CHARS = 400_000;

  const highlightStyle = HighlightStyle.define([
    { tag: [tags.keyword, tags.controlKeyword, tags.moduleKeyword, tags.definitionKeyword, tags.operatorKeyword], class: 'tok-kw' },
    { tag: [tags.name, tags.variableName, tags.self, tags.macroName, tags.labelName, tags.constant(tags.name), tags.standard(tags.name), tags.local(tags.name)], class: 'tok-var' },
    { tag: [tags.propertyName, tags.attributeName, tags.attributeValue], class: 'tok-prop' },
    { tag: [tags.function(tags.variableName), tags.function(tags.propertyName)], class: 'tok-fn' },
    { tag: [tags.typeName, tags.className, tags.namespace], class: 'tok-type' },
    { tag: [tags.number, tags.integer, tags.float, tags.bool, tags.null, tags.atom, tags.unit, tags.color], class: 'tok-num' },
    { tag: [tags.string, tags.docString, tags.character, tags.special(tags.string)], class: 'tok-str' },
    { tag: [tags.regexp, tags.escape], class: 'tok-re' },
    { tag: [tags.comment, tags.lineComment, tags.blockComment, tags.docComment], class: 'tok-comment' },
    { tag: [tags.operator, tags.derefOperator, tags.arithmeticOperator, tags.logicOperator, tags.bitwiseOperator, tags.compareOperator, tags.updateOperator, tags.definitionOperator, tags.typeOperator, tags.controlOperator], class: 'tok-op' },
    { tag: [tags.punctuation, tags.separator, tags.bracket, tags.angleBracket, tags.squareBracket, tags.paren, tags.brace], class: 'tok-punc' },
    { tag: [tags.meta, tags.documentMeta, tags.annotation, tags.processingInstruction], class: 'tok-meta' },
    { tag: [tags.tagName], class: 'tok-tag' },
    { tag: [tags.heading, tags.heading1, tags.heading2, tags.heading3, tags.heading4, tags.heading5, tags.heading6], class: 'tok-heading' },
    { tag: [tags.strong], class: 'tok-strong' },
    { tag: [tags.emphasis], class: 'tok-em' },
    { tag: [tags.link, tags.url], class: 'tok-link' },
    { tag: [tags.invalid], class: 'tok-invalid' },
  ]);

  type Token = { text: string; cls: string };
  type HlLine = { tokens: Token[] };
  let hl = $state<{ left: HlLine[]; right: HlLine[] } | null>(null);
  let hlSeq = 0;

  // 把 unified diff 拆成左右两栏：连续的删除/新增按位置配对，多出来的行另一侧留空。
  // 同时把两侧内容还原成完整文件文本，后面按行对齐语法高亮。
  const parsed = $derived.by(() => {
    const out: Row[] = [];
    const raw = text.split('\n');
    const leftLines: string[] = [];
    const rightLines: string[] = [];
    let oldNo = 0;
    let newNo = 0;
    let inHunk = false;
    let cut = false;
    let dels: Cell[] = [];
    let adds: Cell[] = [];
    const empty = (): Cell => ({ no: null, text: '', kind: 'empty', li: null, ri: null });
    const flush = () => {
      const n = Math.max(dels.length, adds.length);
      for (let i = 0; i < n; i++) {
        out.push({ kind: 'pair', left: dels[i] ?? empty(), right: adds[i] ?? empty() });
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
        const lineText = l.slice(1);
        const li = leftLines.length;
        leftLines.push(lineText);
        dels.push({ no: oldNo++, text: lineText, kind: 'del', li, ri: null });
        continue;
      }
      if (l.startsWith('+')) {
        const lineText = l.slice(1);
        const ri = rightLines.length;
        rightLines.push(lineText);
        adds.push({ no: newNo++, text: lineText, kind: 'add', li: null, ri });
        continue;
      }
      if (l.startsWith(' ')) {
        flush();
        const lineText = l.slice(1);
        const li = leftLines.length;
        const ri = rightLines.length;
        leftLines.push(lineText);
        rightLines.push(lineText);
        out.push({
          kind: 'pair',
          left: { no: oldNo++, text: lineText, kind: 'ctx', li, ri },
          right: { no: newNo++, text: lineText, kind: 'ctx', li, ri },
        });
        continue;
      }
      // hunk 之后出现文件头（罕见）或无法识别的行，按整行提示处理
      flush();
      out.push({ kind: 'meta', text: l });
    }
    flush();
    return {
      rows: out,
      cut,
      leftText: leftLines.join('\n'),
      rightText: rightLines.join('\n'),
      lineCount: Math.max(leftLines.length, rightLines.length),
    };
  });

  function highlightSide(source: string, lang: Language): HlLine[] {
    const state = EditorState.create({ doc: source, extensions: [lang] });
    const tree = ensureSyntaxTree(state, source.length, 300) ?? syntaxTree(state);
    const lines = source.split('\n');
    const starts: number[] = [];
    let off = 0;
    for (const line of lines) {
      starts.push(off);
      off += line.length + 1;
    }
    const ranges: { from: number; to: number; cls: string }[][] = lines.map(() => []);
    highlightTree(tree, highlightStyle, (from, to, classes) => {
      let li = state.doc.lineAt(from).number - 1;
      while (li >= 0 && li < lines.length) {
        const ls = starts[li];
        const le = ls + lines[li].length;
        if (ls >= to) break;
        const a = Math.max(from, ls) - ls;
        const b = Math.min(to, le) - ls;
        if (b > a) ranges[li].push({ from: a, to: b, cls: classes });
        if (le >= to) break;
        li++;
      }
    });
    return lines.map((line, i) => {
      const tokens: Token[] = [];
      let pos = 0;
      for (const r of ranges[i].sort((x, y) => x.from - y.from)) {
        if (r.from > pos) tokens.push({ text: line.slice(pos, r.from), cls: '' });
        tokens.push({ text: line.slice(r.from, r.to), cls: r.cls });
        pos = Math.max(pos, r.to);
      }
      if (pos < line.length) tokens.push({ text: line.slice(pos), cls: '' });
      if (!tokens.length) tokens.push({ text: line, cls: '' });
      return { tokens };
    });
  }

  $effect(() => {
    const p = path;
    const data = parsed;
    const my = ++hlSeq;
    hl = null;
    if (!p || data.lineCount === 0) return;
    if (data.lineCount > HL_MAX_LINES || data.leftText.length > HL_MAX_CHARS || data.rightText.length > HL_MAX_CHARS) return;
    const desc = languageDescFor(p);
    if (!desc) return;
    (async () => {
      try {
        const support = await desc.load();
        const left = highlightSide(data.leftText, support.language);
        const right = highlightSide(data.rightText, support.language);
        if (my === hlSeq) hl = { left, right };
      } catch {
        // 语言包加载/解析失败就保持纯文本，不影响比较功能
      }
    })();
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
              <span class="tx">
                {#if r.left.text === ''}{' '}
                {:else if r.left.li != null && hl?.left[r.left.li]}
                  {#each hl.left[r.left.li].tokens as t}<span class={t.cls}>{t.text}</span>{/each}
                {:else}{r.left.text}{/if}
              </span>
            </div>
            <div class="side {r.right.kind}">
              <span class="no">{r.right.no ?? ''}</span>
              <span class="tx">
                {#if r.right.text === ''}{' '}
                {:else if r.right.ri != null && hl?.right[r.right.ri]}
                  {#each hl.right[r.right.ri].tokens as t}<span class={t.cls}>{t.text}</span>{/each}
                {:else}{r.right.text}{/if}
              </span>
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

  :global(.tok-kw) { color: #c678dd; }
  :global(.tok-var) { color: #e06c75; }
  :global(.tok-prop) { color: #e06c75; }
  :global(.tok-fn) { color: #61afef; }
  :global(.tok-type) { color: #e5c07b; }
  :global(.tok-num) { color: #d19a66; }
  :global(.tok-str) { color: #98c379; }
  :global(.tok-re) { color: #56b6c2; }
  :global(.tok-comment) { color: #7f848e; font-style: italic; }
  :global(.tok-op) { color: #abb2bf; }
  :global(.tok-punc) { color: #abb2bf; }
  :global(.tok-meta) { color: #7f848e; }
  :global(.tok-tag) { color: #e06c75; }
  :global(.tok-heading) { color: #e06c75; font-weight: 600; }
  :global(.tok-strong) { font-weight: 700; }
  :global(.tok-em) { font-style: italic; }
  :global(.tok-link) { color: #61afef; text-decoration: underline; }
  :global(.tok-invalid) { color: #e06c75; text-decoration: underline wavy; }
</style>
