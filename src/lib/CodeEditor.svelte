<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { basicSetup } from 'codemirror';
  import { EditorView, keymap } from '@codemirror/view';
  import { Compartment } from '@codemirror/state';
  import { LanguageDescription } from '@codemirror/language';
  import { languages } from '@codemirror/language-data';
  import { indentWithTab } from '@codemirror/commands';
  import { oneDark } from '@codemirror/theme-one-dark';

  type Props = { value: string; path: string; onChange: (v: string) => void };
  let { value, path, onChange }: Props = $props();

  let host: HTMLDivElement | undefined = $state();
  let view: EditorView | undefined;
  let destroyed = false;
  const langComp = new Compartment();

  onMount(() => {
    view = new EditorView({
      parent: host!,
      doc: value,
      extensions: [
        basicSetup,
        oneDark,
        keymap.of([indentWithTab]),
        langComp.of([]),
        EditorView.contentAttributes.of({ spellcheck: 'false', autocapitalize: 'off' }),
        EditorView.updateListener.of((u) => {
          if (u.docChanged) onChange(u.state.doc.toString());
        }),
        EditorView.theme({
          '&': { height: '100%', backgroundColor: '#161616', fontSize: '12.5px' },
          '.cm-scroller': {
            fontFamily: 'ui-monospace, "JetBrains Mono", "Sarasa Mono SC", "Microsoft YaHei Mono", monospace',
            lineHeight: '1.5',
          },
          '.cm-gutters': { backgroundColor: '#1a1a1a', color: '#666', borderRight: '1px solid #2a2a2a' },
          '.cm-activeLine': { backgroundColor: '#1f1f1f' },
          '.cm-activeLineGutter': { backgroundColor: '#1f1f1f' },
        }, { dark: true }),
      ],
    });
    view.focus();

    // 语言包按需异步加载，避免把全部语法一次性塞进主 chunk
    const file = path.split('/').pop() || path;
    const desc = LanguageDescription.matchFilename(languages, file);
    if (desc) {
      desc.load().then((support) => {
        if (!destroyed) view?.dispatch({ effects: langComp.reconfigure(support ?? []) });
      }).catch(() => {});
    }
  });

  onDestroy(() => {
    destroyed = true;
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