<script lang="ts">
  import { onMount } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { getCurrentWindow } from '@tauri-apps/api/window';
  import GitPanel from '$lib/GitPanel.svelte';

  type Boot = { sid: string; root: string; branch: string; filePath: string | null };
  const initial = (window as any).__LTERM_GIT__ as Boot | undefined;
  let boot = $state<Boot | null>(initial ?? null);
  let openSeq = $state(1);

  onMount(() => {
    let un: (() => void) | undefined;
    listen<Boot>('git-open', (ev) => {
      if (!boot || ev.payload.sid !== boot.sid) return;
      boot = {
        sid: boot.sid,
        root: ev.payload.root,
        branch: ev.payload.branch ?? '',
        filePath: ev.payload.filePath ?? null,
      };
      openSeq++;
    }).then((fn) => { un = fn; }).catch(() => {});
    return () => un?.();
  });

  function closeWindow() {
    void getCurrentWindow().close();
  }

  function openInFiles(path: string) {
    if (!boot) return;
    void invoke('files_open_path', { sid: boot.sid, path }).catch(() => {});
  }
</script>

{#if boot}
  <div class="win">
    <GitPanel sid={boot.sid} root={boot.root} branch={boot.branch} filePath={boot.filePath}
               open={true} {openSeq} standalone onClose={closeWindow} onOpenFile={openInFiles} />
  </div>
{:else}
  <div class="bad">缺少窗口参数</div>
{/if}

<style>
  :global(html), :global(body) { margin: 0; height: 100%; background: #1e1e1e; }
  .win { height: 100vh; display: flex; }
  .bad { padding: 16px; color: #e5a05a; }
</style>
