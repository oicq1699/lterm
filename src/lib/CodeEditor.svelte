<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { basicSetup } from 'codemirror';
  import { EditorView, keymap } from '@codemirror/view';
  import { Compartment, EditorState } from '@codemirror/state';
  import { indentWithTab } from '@codemirror/commands';
  import { openSearchPanel } from '@codemirror/search';
  import { oneDark } from '@codemirror/theme-one-dark';
  import { languageDescFor } from './cmLanguage';

  type Props = { value: string; path: string; readOnly?: boolean; active?: boolean; onChange?: (v: string) => void; line?: number };
  let { value, path, readOnly = false, active = false, onChange, line }: Props = $props();

  let host: HTMLDivElement | undefined = $state();
  let ready = $state(false);
  let view: EditorView | undefined;
  let destroyed = false;
  const langComp = new Compartment();

  // Ctrl+F 在当前活动标签的预览/编辑器里统一打开 CodeMirror 的文件内搜索
  function onSearchKey(e: KeyboardEvent) {
    if (!active || !view) return;
    if (!(e.ctrlKey || e.metaKey) || e.shiftKey || e.altKey) return;
    if (e.key.toLowerCase() !== 'f') return;
    if (document.querySelector('.searchdlg')) return; // 远端搜索弹窗打开时不抢 Ctrl+F
    e.preventDefault();
    openSearchPanel(view);
  }

  onMount(() => {
    window.addEventListener('keydown', onSearchKey, true);
    view = new EditorView({
      parent: host!,
      doc: value,
      extensions: [
        basicSetup,
        oneDark,
        keymap.of([indentWithTab]),
        EditorState.readOnly.of(readOnly),
        EditorView.editable.of(!readOnly),
        langComp.of([]),
        EditorView.contentAttributes.of({ spellcheck: 'false', autocapitalize: 'off' }),
        EditorView.updateListener.of((u) => {
          if (u.docChanged) onChange?.(u.state.doc.toString());
        }),
        EditorView.theme({
          '&': { height: '100%', backgroundColor: '#161616', fontSize: 'var(--fe-size, 12.5px)' },
          '.cm-scroller': {
            fontFamily: 'var(--fe-font, ui-monospace, "JetBrains Mono", "Sarasa Mono SC", "Microsoft YaHei Mono", monospace)',
            lineHeight: '1.5',
          },
          '.cm-gutters': { backgroundColor: '#1a1a1a', color: '#666', borderRight: '1px solid #2a2a2a' },
          '.cm-activeLine': { backgroundColor: '#1f1f1f' },
          '.cm-activeLineGutter': { backgroundColor: '#1f1f1f' },
          '.cm-panels': { backgroundColor: '#1a1a1a', color: '#ddd', fontFamily: 'system-ui, sans-serif' },
          '.cm-panels.cm-panels-top': { borderBottom: '1px solid #333' },
          '.cm-panels.cm-panels-bottom': { borderTop: '1px solid #333' },
          '.cm-search': { fontSize: '13px' },
          '.cm-search input': { fontSize: '13px', padding: '3px 6px', background: '#262626', color: '#eee', border: '1px solid #444', borderRadius: '4px' },
          '.cm-search button': { fontSize: '12.5px', padding: '3px 8px', background: '#2a2a2a', color: '#ccc', border: '1px solid #444', borderRadius: '4px', backgroundImage: 'none' },
          '.cm-search label': { fontSize: '12.5px', color: '#aaa' },
          '.cm-searchMatch': { backgroundColor: '#3d5a3d' },
          '.cm-searchMatch.cm-searchMatch-selected': { backgroundColor: '#5a4a1f' },
        }, { dark: true }),
      ],
    });
    if (!readOnly) view.focus();

    // 语言包按需异步加载；预览与编辑共用同一识别逻辑，保证高亮一致
    const desc = languageDescFor(path);
    if (desc) {
      desc.load().then((support) => {
        if (!destroyed) view?.dispatch({ effects: langComp.reconfigure(support ?? []) });
      }).catch(() => {});
    }
    ready = true;
  });

  // 切换编码/刷新后外部文本会变；只读预览跟着替换。编辑时 onChange 已回写，doc 通常一致。
  $effect(() => {
    void ready;
    const v = value;
    const ed = view;
    if (!ed) return;
    if (ed.state.doc.toString() !== v) {
      ed.dispatch({ changes: { from: 0, to: ed.state.doc.length, insert: v } });
    }
  });

  // 搜索结果跳转：滚到指定行并落一个光标
  $effect(() => {
    const ln = line;
    void ready;
    const ed = view;
    if (!ed || !ln) return;
    const l = Math.max(1, Math.min(Math.round(ln), ed.state.doc.lines));
    const pos = ed.state.doc.line(l).from;
    ed.dispatch({ selection: { anchor: pos }, effects: EditorView.scrollIntoView(pos, { y: 'center' }) });
  });

  onDestroy(() => {
    destroyed = true;
    window.removeEventListener('keydown', onSearchKey, true);
    view?.destroy();
    view = undefined;
  });
</script>

<div class="host" bind:this={host}></div>

<style>
  .host { height: 100%; min-height: 0; }
  :global(.cm-editor) { height: 100%; }
  :global(.cm-scroller) { overflow: auto; }
  :global(.cm-editor.cm-focused) { outline: none; }
</style>