<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import { SearchAddon } from '@xterm/addon-search';
  import { Unicode11Addon } from '@xterm/addon-unicode11';
  import { WebglAddon } from '@xterm/addon-webgl';
  import { readText } from '@tauri-apps/plugin-clipboard-manager';
  import { openUrl } from '@tauri-apps/plugin-opener';
  import '@xterm/xterm/css/xterm.css';
  import { termTheme } from './termPalette';
  import Icon from './Icon.svelte';
  import SftpBrowser from './SftpBrowser.svelte';

  type Props = {
    sessionId: string;
    profileId: string;
    sessionPassword: string | null;
    fontFamily: string;
    active: boolean;
    fontSize: number;
    /** ANSI 调色板：tango | xterm | high | campbell | gruvbox | dracula | solarized | catppuccin */
    prefPalette: string;
    /** 增亮档位 0..3，直接把配色表数值乘亮 */
    prefBright: number;
    /** SFTP 路径框历史目录条数 */
    prefSftpHist: number;
    /** SFTP 打开方式：embedded=内嵌面板 | window=独立窗口 */
    prefSftpWindow?: string;
    /** 会话对应的服务器名称，用于独立窗口标题 */
    profileName?: string;
    /** 本次连接已收集的口令（按跳 id），打开独立窗口的 SFTP 时复用 */
    sessionPasswords?: Record<string, string>;
    /** SFTP 面板删除前是否弹确认 */
    prefConfirmSftpDelete?: boolean;
    /** SFTP 传输遇到同名文件时是否弹确认 */
    prefConfirmSftpOverwrite?: boolean;
    prefCopyOnSelect: boolean;
    prefConfirmMultiLine: boolean;
    prefContextMenu: boolean;
    /** Ctrl+Enter 发送的字节：'newline'（等价 Alt+Enter）| 'csiu'（Kitty 编码）| 'same'（不拦截） */
    prefCtrlEnter: string;
    /** Shift+Enter 是否按 Ctrl+Enter 的偏好一起改写 */
    prefShiftEnter?: boolean;
    /** 反转复制/粘贴：Ctrl+C/V 走应用复制粘贴，Ctrl+Shift+C/V 发原始 \x03/\x16 */
    prefSwapCopyPaste: boolean;
    /** 软件渲染：不加载 WebGL 插件，走 xterm 自带 DOM 渲染器（Windows GPU 花屏/丢字时救急） */
    prefSoftwareRender?: boolean;
    /** 本地终端会话：隐藏 SFTP/端口转发工具，禁克隆 */
    isLocal?: boolean;
    onClosed: (normalExit: boolean) => void;
    onClone?: () => void;
    /** 面板收起/关闭时请求把焦点交还终端（xterm 输入框只能有一个持有者） */
    onFocusBack?: () => void;
    onResize: (cols: number, rows: number) => void;
    registerFit: (fn: () => void) => void;
    registerApi: (sid: string, api: { writeLine: (t: string) => void }) => void;
  };
  let {
    sessionId, profileId, sessionPassword, fontFamily, active, fontSize, prefPalette,
    prefBright, prefSftpHist,
    prefSftpWindow = 'embedded', profileName = '', sessionPasswords = {},
    prefConfirmSftpDelete = true, prefConfirmSftpOverwrite = false,
    prefCopyOnSelect, prefConfirmMultiLine,
    prefContextMenu, prefCtrlEnter, prefShiftEnter = true, prefSwapCopyPaste, prefSoftwareRender = false, isLocal = false, onClosed, onClone, onFocusBack, onResize, registerFit, registerApi,
  }: Props = $props();

  let term: Terminal | undefined;
  let termReady = $state(false);
  let fit: FitAddon | undefined;
  let searchAddon: SearchAddon | undefined;
  let unlistenAll: UnlistenFn[] = [];
  let termHost: HTMLDivElement | undefined = $state();
  let showSearch = $state(false);
  let showSftp = $state(false);
  let sftpMounted = $state(false);
  let sftpActiveTransfers = $state(0);
  let sftpOpening = $state(false);
  let filesOpening = $state(false);

  async function openSftpWindow() {
    if (sftpOpening) return;
    sftpOpening = true;
    try {
      await invoke('sftp_open', { sid: sessionId, profileId, password: sessionPassword, proxyPasswords: sessionPasswords });
      await invoke('open_sftp_window', { sid: sessionId, profileId, title: `SFTP · ${profileName || profileId}` });
    } catch (e) { alert(String(e)); }
    finally { sftpOpening = false; }
  }

  async function openFilesWindow() {
    if (filesOpening) return;
    filesOpening = true;
    try {
      await invoke('sftp_open', { sid: sessionId, profileId, password: sessionPassword, proxyPasswords: sessionPasswords });
      await invoke('open_files_window', { sid: sessionId, profileId, title: `远程文件浏览 · ${profileName || profileId}` });
    } catch (e) { alert(String(e)); }
    finally { filesOpening = false; }
  }
  let sftpW = $state(580);
  // 详情列（权限/所有者）随面板实际宽度出现，拖拽和「详情」按钮不会互相矛盾
  const sftpWide = $derived(sftpW >= 900);
  const sftpMinW = 420;
  const sftpMaxW = () => Math.max(sftpMinW, window.innerWidth - 80);
  const clampSftpW = (w: number) => Math.min(sftpMaxW(), Math.max(sftpMinW, w));

  function toggleSftpCols() {
    sftpW = clampSftpW(sftpWide ? 580 : 980);
  }

  function startSftpResize(e: PointerEvent) {
    e.preventDefault();
    const startX = e.clientX;
    const startW = sftpW;
    const move = (ev: PointerEvent) => { sftpW = clampSftpW(startW + (startX - ev.clientX)); };
    const up = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  }
  let searchTerm = $state('');
  let dead = $state(false);

  function fontStack() {
    return fontFamily
      ? `"${fontFamily}", JetBrains Mono, Sarasa Mono SC, Microsoft YaHei Mono, monospace`
      : 'JetBrains Mono, Sarasa Mono SC, Microsoft YaHei Mono, monospace';
  }

  function b64ToBytes(s: string): Uint8Array {
    const bin = atob(s);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }
  function bytesToB64(b: Uint8Array): string {
    let s = '';
    for (const x of b) s += String.fromCharCode(x);
    return btoa(s);
  }

  async function copySelection() {
    const sel = term?.getSelection();
    if (!sel) return;
    // 走 Rust 侧通道：webview 的 navigator.clipboard 在失焦/无权限时会静默失败
    try { await invoke('clipboard_write', { text: sel }); } catch { /* 忽略 */ }
  }

  async function pasteClipboard() {
    if (!term || dead) return;
    let text: string;
    try { text = await readText(); } catch { return; }
    if (!text) return;
    if (prefConfirmMultiLine && /[\r\n]/.test(text)) {
      const lines = text.split(/\r?\n/).filter((l, i, a) => l !== '' || i < a.length - 1).length;
      if (!confirm(`剪贴板包含 ${lines} 行文本，确认粘贴到终端？`)) return;
    }
    term.paste(text);
  }

  // ---- 右键菜单 ----
  const CTX_W = 152, CTX_H = 106;
  let ctx = $state<{ x: number; y: number } | null>(null);
  let ctxEl: HTMLDivElement | undefined = $state();
  let hasSel = $state(false);
  function openCtx(e: MouseEvent) {
    ctx = {
      x: Math.max(4, Math.min(e.clientX, window.innerWidth - CTX_W)),
      y: Math.max(4, Math.min(e.clientY, window.innerHeight - CTX_H)),
    };
  }
  function closeCtx() { ctx = null; }
  function onWinPointerDown(e: PointerEvent) {
    if (ctx && ctxEl && !ctxEl.contains(e.target as Node)) closeCtx();
  }
  function onWinKeydown(e: KeyboardEvent) { if (e.key === 'Escape') closeCtx(); }
  function doFit() {    fit?.fit();
    if (term && !dead) onResize(term.cols, term.rows);
  }

  // ---- 端口转发 ----
  type Fwd = { local: number; host: string; port: number };
  let showFwd = $state(false);
  let forwards = $state<Fwd[]>([]);
  // 按 profileId 记住的成功转发历史，形状与活动转发一致（Rust 侧 FwdRecord）
  let fwdHist = $state<Fwd[]>([]);
  let fwdLocal = $state('');
  // 目标主机绝大多数时候就是远端本机，默认填好省得每次输入
  let fwdHost = $state('127.0.0.1');
  let fwdRemote = $state('');
  let fwdError = $state('');
  let fwdTab = $state<'local' | 'proxy'>('local');
  type Proxy = { local: number };
  let proxies = $state<Proxy[]>([]);
  let proxyLocal = $state('');
  let proxyError = $state('');

  async function refreshForwards() {
    try { forwards = await invoke<Fwd[]>('forward_list', { id: sessionId }); } catch { forwards = []; }
  }
  async function loadFwdHist() {
    try { fwdHist = await invoke<Fwd[]>('get_fwd_hist', { profileId }); } catch { fwdHist = []; }
  }
  async function addForward() {
    fwdError = '';
    const local = Number(fwdLocal), port = Number(fwdRemote), host = fwdHost.trim();
    if (!local || !port || !host) { fwdError = '请填写本地端口 / 目标主机 / 目标端口'; return; }
    try {
      await invoke('forward_add', { id: sessionId, local, host, port });
      await invoke('note_fwd', { profileId, local, host, port }).catch(() => {});
      fwdLocal = ''; fwdHost = '127.0.0.1'; fwdRemote = '';
      await refreshForwards();
      await loadFwdHist();
    } catch (e) { fwdError = String(e); }
  }
  async function openForwardInBrowser(local: number) {
    fwdError = '';
    try { await openUrl(`http://127.0.0.1:${local}/`); }
    catch (e) { fwdError = String(e); }
  }
  async function delForward(local: number) {
    fwdError = '';
    try { await invoke('forward_del', { id: sessionId, local }); } catch (e) { fwdError = String(e); }
    await refreshForwards();
  }
  // 历史条目直接重新建立转发，不预填表单
  async function retune(h: Fwd) {
    fwdError = '';
    try {
      await invoke('forward_add', { id: sessionId, local: h.local, host: h.host, port: h.port });
      await invoke('note_fwd', { profileId, local: h.local, host: h.host, port: h.port }).catch(() => {});
      await refreshForwards();
      await loadFwdHist();
    } catch (e) { fwdError = String(e); }
  }
  async function dropHist(h: Fwd) {
    fwdError = '';
    try {
      await invoke('drop_fwd', { profileId, local: h.local, host: h.host, port: h.port });
      await loadFwdHist();
    } catch (e) { fwdError = String(e); }
  }
  async function refreshProxies() {
    try { proxies = await invoke<Proxy[]>('proxy_list', { id: sessionId }); } catch { proxies = []; }
  }
  async function addProxy() {
    proxyError = '';
    const local = Number(proxyLocal);
    if (!local) { proxyError = '请填写本地端口'; return; }
    try {
      await invoke('proxy_add', { id: sessionId, local });
      proxyLocal = '';
      await refreshProxies();
    } catch (e) { proxyError = String(e); }
  }
  async function delProxy(local: number) {
    proxyError = '';
    try { await invoke('proxy_del', { id: sessionId, local }); } catch (e) { proxyError = String(e); }
    await refreshProxies();
  }
  $effect(() => { if (showFwd) { void refreshForwards(); void loadFwdHist(); void refreshProxies(); } });

  // 配色/增亮改动即时作用到已开着的终端。
  // 不要在这里再手动 clearTextureAtlas()：xterm 的 WebGL 渲染器自己监听 option/theme 变化并重建图集，
  // 额外清一次会和它当帧的重绘撞车，表现为整屏花屏。
  let appliedTheme = '';
  $effect(() => {
    if (!termReady) return;
    const key = `${prefPalette}:${prefBright}`;
    if (key === appliedTheme) return;
    appliedTheme = key;
    term!.options.theme = termTheme(prefPalette, prefBright);
  });

  let webglAddon: WebglAddon | undefined;
  // webglcontextlost 捕获监听的拆除函数，随卸载一起清掉
  let webglLostCleanup: (() => void) | undefined;

  // 幂等卸载：拆监听 + dispose 插件 + 清引用。onContextLoss 兜底和 onDestroy 都走这里
  function unloadWebgl() {
    webglLostCleanup?.();
    webglLostCleanup = undefined;
    try { webglAddon?.dispose(); } catch { /* 已释放 */ }
    webglAddon = undefined;
  }

  // WebGL 渲染器：修复 DOM 渲染器下 TUI 边框竖线断续问题（不可用时自动回退）
  // 软件渲染下卸载插件即回 DOM；dispose 后清空引用，保证再次关闭软件渲染时能重新加载
  function applyRenderer(software: boolean) {
    if (software) {
      // 卸载 WebGL 渲染器，xterm 自动回 DOM；花屏/丢字时可救
      unloadWebgl();
      return;
    }
    if (webglAddon || !term || !termHost) return;
    const host = termHost;
    try {
      const g = new WebglAddon();
      // 上下文丢失的恢复路径在 addon-webgl 0.18 里有脏对象风暴（restore 后向已失效上下文删对象刷屏、残留花屏），
      // 所以捕获阶段抢在插件自己的处理之前直接卸载回 DOM 渲染，脏帧不再有机会显示。
      // webglcontextlost 不冒泡，但挂在祖先上的捕获监听仍会先于 canvas 自身监听执行
      const onLost = () => unloadWebgl();
      host.addEventListener('webglcontextlost', onLost, true);
      webglLostCleanup = () => host.removeEventListener('webglcontextlost', onLost, true);
      g.onContextLoss(() => {
        // 兜底：万一捕获监听没赶上（如插件先收到事件并已自行恢复失败）
        unloadWebgl();
      });
      term.loadAddon(g);
      webglAddon = g;
    } catch { /* 无 WebGL 环境，保持默认渲染器 */ }
  }

  // 软件渲染开关即时作用到已开着的终端：只换渲染器，不重建终端
  $effect(() => {
    const software = prefSoftwareRender;
    if (!termReady || !term || dead) return;
    applyRenderer(software);
  });

  onMount(async () => {
    term = new Terminal({
      fontFamily: fontStack(),
      fontSize,
      scrollback: 10000,
      cursorBlink: true,
      allowProposedApi: true,
      theme: termTheme(prefPalette, prefBright),
    });
    fit = new FitAddon();
    searchAddon = new SearchAddon();
    const u11 = new Unicode11Addon();
    term.loadAddon(fit);
    term.loadAddon(searchAddon);
    term.loadAddon(u11);
    term.unicode.activeVersion = '11';
    // OSC 52：zellij 等 TUI 请求写系统剪贴板（webview 的 navigator.clipboard 会被权限拦截）
    term.parser.registerOscHandler(52, (data) => {
      const semi = data.indexOf(';');
      const payload = semi >= 0 ? data.slice(semi + 1) : data;
      if (semi < 0 || payload === '' || payload === '?') return true; // 清空/查询请求：不支持，仅吞掉
      try {
        const text = new TextDecoder().decode(b64ToBytes(payload));
        invoke('clipboard_write', { text }).catch(() => {});
      } catch { /* base64 非法，忽略 */ }
      return true;
    });

    term.open(termHost!);
    // 跟踪应用启用的 xterm modifyOtherKeys（CSI > 4 ; level m）：
    // pi 等 TUI 收到 DA 后会开启它，此时 Shift+Enter/Ctrl+Enter 应发 modifyOtherKeys 序列，
    // 否则默认的 ESC+CR 在 legacy 下会被当作 Alt+Enter（pi 默认绑定为发送跟进消息）。
    let modifyOtherKeys = 0;
    const disposeOtherKeys = term.parser.registerCsiHandler({ prefix: '>', final: 'm' }, (params) => {
      if (params[0] === 4) modifyOtherKeys = typeof params[1] === 'number' ? params[1] : 0;
      return false;
    });
    // 跟踪 Kitty 键盘协议标志（CSI > flags u 压栈、CSI < n u 出栈、CSI = flags u 直接设置）。
    // zellij 等中间层会向宿主终端请求它，收到后 Shift+Enter 必须发 CSI-u 而不是 legacy 字节，
    // 否则 0.46.2 会把它重新编码成其他按键（表现为换行失效）。
    let kittyFlags = 0;
    const kittyStack: number[] = [];
    const disposeKittyPush = term.parser.registerCsiHandler({ prefix: '>', final: 'u' }, (params) => {
      const flags = typeof params[0] === 'number' ? params[0] : 0;
      kittyStack.push(flags);
      kittyFlags = flags;
      return false;
    });
    const disposeKittyPop = term.parser.registerCsiHandler({ prefix: '<', final: 'u' }, (params) => {
      const n = typeof params[0] === 'number' && params[0] > 0 ? params[0] : 1;
      for (let i = 0; i < n; i++) kittyFlags = kittyStack.pop() ?? 0;
      return false;
    });
    const disposeKittySet = term.parser.registerCsiHandler({ prefix: '=', final: 'u' }, (params) => {
      kittyFlags = typeof params[0] === 'number' ? params[0] : 0;
      return false;
    });
    unlistenAll.push(() => {
      disposeOtherKeys.dispose();
      disposeKittyPush.dispose(); disposeKittyPop.dispose(); disposeKittySet.dispose();
    });
    // 捕获阶段先于 xterm 的处理；面板保留焦点时点终端（焦点没变化）也能收起
    termHost!.addEventListener('pointerdown', hideSftpPanel, true);
    termHost!.addEventListener('focusin', hideSftpPanel);

    // IME 接管（仅 Linux/WebKitGTK+fcitx）：fcitx 在后续候选提交时不发 compositionstart，
    // 且 xterm 与目标元素上的监听先于同元素后注册者执行——所以拦截必须挂在父节点(termHost)
    // 捕获阶段才能先于 xterm。compositionend.data 权威上屏，恰好发一次。
    //
    // Windows/WebView2 不启用接管：实测接管逻辑会让中文输入法卡死输入（切回英文也打不进），
    // 而 xterm 自带的 CompositionHelper 在 WebView2 下工作正常。
    const helperTa = term.element?.querySelector<HTMLTextAreaElement>('.xterm-helper-textarea');
    const imeTakeover = !/Windows/i.test(navigator.userAgent);
    let imeDbg = false;
    try { imeDbg = localStorage.getItem('lterm-ime-debug') === '1'; } catch { /* ignore */ }
    let compActive = false;
    let compBuffer = '';
    let lastCommitAt = 0;
    let last229At = 0;
    // 同一份提交可能以 compositionend 和 input(insertFromComposition) 两种通道到达，
    // 先后顺序因 WebKit 版本而异；用「物理按键序号 + 内容」判定是否同一份，
    // 只放行一份——不能只看时间窗，否则快速连按两个相同标点会被误判为重复。
    let keySeq = 0;
    let endSentText = '';
    let endSentSeq = -1;
    let endSentAt = 0;
    let fbSentText = '';
    let fbSentSeq = -1;
    let fbSentAt = 0;
    // 229 只作**有时效**的证据（每次 229 刷新），绝不永久置位：
    // 否则一次无配对的 229（如切输入法时的 Shift）就会把后续所有按键吞掉。
    // 组合一旦提交就清掉 229 证据，避免提交后紧接着的真实回车落进残留窗口被吞。
    // 残留窗口只拦同一次按键事件的同步余波，窗口必须短——
    // 过宽会把用户提交后快速按下的回车/方向键吃掉。
    const RESIDUAL_MS = 30;
    const inResidualWindow = () =>
      Date.now() - last229At < 250 || Date.now() - lastCommitAt < RESIDUAL_MS;
    const isPrintableKey = (ev: KeyboardEvent) =>
      ev.key.length === 1 && !ev.ctrlKey && !ev.metaKey && !ev.altKey;
    const hasModifier = (ev: KeyboardEvent) =>
      ev.ctrlKey || ev.shiftKey || ev.altKey || ev.metaKey;
    const isModifierKey = (ev: KeyboardEvent) =>
      ev.key === 'Shift' || ev.key === 'Control' || ev.key === 'Alt' || ev.key === 'Meta'
      || ev.key === 'AltGraph' || ev.key === 'CapsLock';
    let sendQ: Promise<void> = Promise.resolve();
    function sendText(s: string) {
      if (!term || dead) { if (imeDbg) console.warn('[ime] sendText skipped: term?', !!term, 'dead=', dead); return; }
      // 大内容分块串行写入：避免超大单条 IPC 被丢，也适配远端 pty 的反压
      const bytes = new TextEncoder().encode(s);
      const CHUNK = 24 * 1024;
      sendQ = sendQ.then(async () => {
        for (let i = 0; i < bytes.length; i += CHUNK) {
          const b64 = bytesToB64(bytes.subarray(i, Math.min(i + CHUNK, bytes.length)));
          await invoke('write_input', { id: sessionId, dataBase64: b64 });
        }
        if (imeDbg) console.log('[ime] write ok', bytes.length, 'bytes in', Math.max(1, Math.ceil(bytes.length / CHUNK)), 'chunks');
      }).catch((e) => { if (imeDbg) console.warn('[ime] write FAIL', String(e)); });
    }

    // ---- 内联图片（OSC 1337 / iTerm2 协议） ----
    // xterm.js 没有内联图片支持：在 .xterm-screen 上叠一层 pointer-events:none 的图层，
    // 解析应用发来的 OSC 1337;File=... 并按当时的光标位置放置 <img>。
    // 本地终端已给子进程设置 PI_IMAGE_PROTOCOL=iterm2，pi 会走这条路径渲染图片。
    const xtermScreen = term.element?.querySelector<HTMLElement>('.xterm-screen');
    let scanProtoOutput: ((bytes: Uint8Array) => void) | undefined;
    if (xtermScreen) {
      const gfxLayer = document.createElement('div');
      gfxLayer.style.cssText = 'position:absolute;left:0;top:0;width:100%;height:100%;overflow:hidden;pointer-events:none;z-index:4;';
      xtermScreen.appendChild(gfxLayer);
      type GfxDim = { kind: 'cells' | 'px' | 'auto'; value: number };
      type GfxImage = { el: HTMLImageElement; row: number; col: number; w: GfxDim; h: GfxDim; rows: number };
      const gfxImages = new Set<GfxImage>();
      const parseGfxDim = (v: string | undefined): GfxDim => {
        if (!v || v === 'auto') return { kind: 'auto', value: 0 };
        const px = /^([0-9.]+)px$/i.exec(v);
        if (px) return { kind: 'px', value: Number(px[1]) };
        const pct = /^([0-9.]+)%$/.exec(v);
        if (pct) return { kind: 'auto', value: 0 };
        const num = Number(v);
        return Number.isFinite(num) && num > 0 ? { kind: 'cells', value: num } : { kind: 'auto', value: 0 };
      };
      const gfxCellSize = () => {
        const cols = term?.cols || 1, rows = term?.rows || 1;
        const w = parseFloat(xtermScreen.style.width) || xtermScreen.clientWidth || cols * 9;
        const h = parseFloat(xtermScreen.style.height) || xtermScreen.clientHeight || rows * 17;
        return { w: w / cols, h: h / rows };
      };
      // xterm.js 会吞掉 CSI 16t（单元格像素尺寸查询）且不回复，这里从原始输出流里识别并上报
      const latin1 = new TextDecoder('latin1');
      let protoTail = '';
      scanProtoOutput = (bytes) => {
        if (!protoTail && bytes.indexOf(0x1b) < 0) return;
        const scan = protoTail + latin1.decode(bytes);
        const hits = scan.split('\x1b[16t').length - 1;
        if (hits > 0) {
          const { w, h } = gfxCellSize();
          const reply = `\x1b[6;${Math.max(1, Math.round(h))};${Math.max(1, Math.round(w))}t`;
          for (let i = 0; i < hits; i++) sendText(reply);
        }
        protoTail = scan.slice(-4);
      };
      const layoutGfx = () => {
        if (!term) return;
        const { w: cw, h: ch } = gfxCellSize();
        const viewTop = term.buffer.active.viewportY;
        const totalW = cw * term.cols;
        for (const im of gfxImages) {
          im.el.style.left = `${im.col * cw}px`;
          im.el.style.top = `${(im.row - viewTop) * ch}px`;
          let wpx: number;
          if (im.w.kind === 'cells') wpx = im.w.value * cw;
          else if (im.w.kind === 'px') wpx = im.w.value;
          else wpx = Math.min(im.el.naturalWidth || totalW, totalW);
          im.el.style.width = `${wpx}px`;
          let hpx: number | null = null;
          if (im.h.kind === 'cells') hpx = im.h.value * ch;
          else if (im.h.kind === 'px') hpx = im.h.value;
          if (hpx != null) im.el.style.height = `${hpx}px`;
          else {
            im.el.style.height = 'auto';
            if (im.el.naturalWidth > 0 && wpx > 0) hpx = (wpx * im.el.naturalHeight) / im.el.naturalWidth;
          }
          im.rows = Math.max(1, Math.ceil((hpx ?? ch) / ch));
        }
      };
      const removeGfx = (im: GfxImage) => { gfxImages.delete(im); im.el.remove(); };
      const clearGfx = () => { for (const im of [...gfxImages]) removeGfx(im); };
      const clearGfxRow = (row: number) => {
        for (const im of [...gfxImages]) if (im.row === row) removeGfx(im);
      };
      const imageMime = (b64: string) =>
        b64.startsWith('/9j/') ? 'image/jpeg'
        : b64.startsWith('iVBORw0KGgo') ? 'image/png'
        : b64.startsWith('R0lGOD') ? 'image/gif'
        : b64.startsWith('UklGR') ? 'image/webp'
        : b64.startsWith('Qk') ? 'image/bmp'
        : 'image/png';
      const drawItermImage = (data: string) => {
        if (!term || !data.startsWith('File=')) return;
        const colon = data.indexOf(':');
        if (colon < 0) return;
        const ps = data.slice(5, colon);
        const b64 = data.slice(colon + 1);
        if (!b64) return;
        const params: Record<string, string> = {};
        for (const kv of ps.split(';')) {
          const eq = kv.indexOf('=');
          if (eq > 0) params[kv.slice(0, eq)] = kv.slice(eq + 1);
        }
        if (params.inline === '0') return;
        const b = term.buffer.active;
        const row = b.baseY + b.cursorY;
        const col = b.cursorX;
        // 同一锚点重绘（如主屏模式重写图片行）时先移除旧图
        for (const im of [...gfxImages]) if (im.row === row && im.col === col) removeGfx(im);
        const img = new Image();
        img.alt = '';
        img.draggable = false;
        img.style.position = 'absolute';
        img.style.display = 'block';
        img.style.pointerEvents = 'none';
        img.onload = () => layoutGfx();
        img.src = `data:${imageMime(b64)};base64,${b64}`;
        const item: GfxImage = { el: img, row, col, w: parseGfxDim(params.width), h: parseGfxDim(params.height), rows: 1 };
        gfxImages.add(item);
        gfxLayer.appendChild(img);
        layoutGfx();
      };
      const disposeOscImg = term.parser.registerOscHandler(1337, (data) => {
        if (data.startsWith('File=')) drawItermImage(data);
        return true;
      });
      const disposeEraseDisplay = term.parser.registerCsiHandler({ final: 'J' }, (params) => {
        const mode = typeof params[0] === 'number' ? params[0] : 0;
        if (mode === 2 || mode === 3) clearGfx();
        return false;
      });
      const disposeEraseLine = term.parser.registerCsiHandler({ final: 'K' }, (params) => {
        const mode = typeof params[0] === 'number' ? params[0] : 0;
        if (mode === 2 && term) {
          const b = term.buffer.active;
          clearGfxRow(b.baseY + b.cursorY);
        }
        return false;
      });
      const isAltMode = (params: (number | number[])[]) =>
        params.some((p) => p === 1049 || p === 1047 || p === 47);
      const disposeAltOn = term.parser.registerCsiHandler({ prefix: '?', final: 'h' }, (params) => {
        if (isAltMode(params)) clearGfx();
        return false;
      });
      const disposeAltOff = term.parser.registerCsiHandler({ prefix: '?', final: 'l' }, (params) => {
        if (isAltMode(params)) clearGfx();
        return false;
      });
      const gfxRo = new ResizeObserver(() => layoutGfx());
      gfxRo.observe(xtermScreen);
      const disposeScroll = term.onScroll(() => layoutGfx());
      const disposeResize = term.onResize(() => requestAnimationFrame(layoutGfx));
      unlistenAll.push(() => {
        disposeOscImg.dispose(); disposeEraseDisplay.dispose();
        disposeEraseLine.dispose(); disposeAltOn.dispose(); disposeAltOff.dispose();
        disposeScroll.dispose(); disposeResize.dispose();
        gfxRo.disconnect();
        scanProtoOutput = undefined;
        clearGfx();
        gfxLayer.remove();
      });
    }

    // Ctrl+Enter / Shift+Enter 在终端协议里和 Enter 是同一字节（\r），TUI 分不出来，
    // 所以按偏好改写成：csiu=Kitty CSI-u；newline=ESC+CR（等价 Alt+Enter），
    // 但若应用已启用 xterm modifyOtherKeys，则改发 Shift+Enter 序列（pi 等 TUI 只把
    // Shift+Enter/Ctrl+J 绑成换行，Ctrl+Enter 未绑定时会被忽略；ESC+CR 在 pi 里则是
    // Alt+Enter，会触发“发送跟进消息”）。
    const newlineBytesFor = (ev: KeyboardEvent): string | null => {
      if (prefCtrlEnter === 'same') return null;
      const k = ev.key.toLowerCase();
      const ctrlNewline = ev.ctrlKey && !ev.shiftKey && !ev.metaKey && k === 'enter';
      const shiftNewline = prefShiftEnter && ev.shiftKey && !ev.ctrlKey && !ev.metaKey && !ev.altKey && k === 'enter';
      if (!ctrlNewline && !shiftNewline) return null;
      if (prefCtrlEnter === 'csiu') return shiftNewline ? '\x1b[13;2u' : '\x1b[13;5u';
      if (modifyOtherKeys >= 2) return '\x1b[27;2;13~';
      // 宿主启用了 Kitty 键盘协议（如 zellij 0.44+/0.46+）：发 Shift+Enter 的 CSI-u，
      // 该序列在 zellij 里原样转发给内层 TUI；旧版 ESC+CR 会被 0.46.2 重编码成 Alt+Enter。
      if (kittyFlags > 0) return '\x1b[13;2u';
      return '\x1b\r';
    };
    if (helperTa && imeTakeover) {
      const dbgEv = (name: string, e: Event) => {
        if (!imeDbg) return;
        const ev = e as InputEvent & KeyboardEvent & CompositionEvent;
        console.log('[ime]', name, JSON.stringify({
          key: ev.key, keyCode: ev.keyCode, inputType: ev.inputType,
          data: typeof ev.data === 'string' ? ev.data : undefined,
          compActive, ta: helperTa.value.slice(-10), ms: new Date().getMilliseconds(),
        }));
      };
      const isCompInput = (ev: InputEvent) =>
        ev.inputType === 'insertCompositionText' || ev.inputType === 'insertFromComposition';

      termHost!.addEventListener('compositionstart', (e) => {
        dbgEv('compositionstart', e);
        compActive = true; compBuffer = '';
        e.stopPropagation(); e.preventDefault();
      }, true);
      termHost!.addEventListener('compositionupdate', (e) => {
        dbgEv('compositionupdate', e);
        const d = (e as CompositionEvent).data;
        if (typeof d === 'string') compBuffer = d;
        e.stopPropagation(); e.preventDefault();
      }, true);
      termHost!.addEventListener('compositionend', (e) => {
        dbgEv('compositionend', e);
        e.stopPropagation();
        compActive = false;
        lastCommitAt = Date.now();
        last229At = 0;
        const final = (e as CompositionEvent).data || compBuffer;
        compBuffer = '';
        helperTa.value = '';
        if (final) {
          if (final === fbSentText && keySeq === fbSentSeq && Date.now() - fbSentAt < 500) {
            if (imeDbg) console.log('[ime] skip duplicate end', JSON.stringify(final));
          } else {
            endSentText = final;
            endSentSeq = keySeq;
            endSentAt = Date.now();
            if (imeDbg) console.log('[ime] COMMIT', JSON.stringify(final));
            sendText(final);
          }
        }
      }, true);
      termHost!.addEventListener('keydown', (e) => {
        const ev = e as KeyboardEvent;
        keySeq++;
        // 换行改写优先于 IME 拦截：输入法激活时 Ctrl+Enter / Shift+Enter 也要稳定发出去
        const nl = newlineBytesFor(ev);
        if (nl) {
          dbgEv('keydown(newline)', ev);
          ev.stopPropagation(); ev.preventDefault();
          sendText(nl);
          return;
        }
        if (ev.keyCode === 229) {
          // 229 是 IME 处理中的键：xterm 自身也跳过它，但会顺带读取 textarea，
          // 放行会走它的另一条发送路径造成重复，所以始终拦下。
          // 纯修饰键（切输入法时的 Shift 等）不当作周期证据，否则紧随其后的回车会被吞。
          if (!isModifierKey(ev)) last229At = Date.now();
          dbgEv('keydown(blocked,229)', ev);
          ev.stopPropagation(); ev.preventDefault();
          return;
        }
        if (compActive) {
          dbgEv('keydown(blocked,comp)', ev);
          ev.stopPropagation(); ev.preventDefault();
          return;
        }
        // 提交后的残留窗口只拦无修饰键的候选确认键（回车/方向键等），
        // 以及提交瞬间可能残留的空格（选词键）；标点/字母/数字必须放行，
        // 带修饰键的是终端快捷键，也不能拦。
        const fastAfterCommit = Date.now() - lastCommitAt < 50;
        if (!hasModifier(ev) && inResidualWindow() && (!isPrintableKey(ev) || (ev.key === ' ' && fastAfterCommit))) {
          dbgEv('keydown(blocked,residual)', ev);
          ev.stopPropagation(); ev.preventDefault();
        }
      }, true);
      termHost!.addEventListener('keypress', (e) => {
        const ev = e as KeyboardEvent;
        if (compActive || (ev.key === ' ' && Date.now() - lastCommitAt < 50)) {
          dbgEv('keypress(blocked)', ev);
          ev.stopPropagation(); ev.preventDefault();
        }
      }, true);
      termHost!.addEventListener('beforeinput', (e) => {
        const ev = e as InputEvent;
        if (compActive || isCompInput(ev)) { dbgEv('beforeinput(blocked)', ev); ev.stopPropagation(); }
      }, true);
      termHost!.addEventListener('input', (e) => {
        const ev = e as InputEvent;
        if (ev.inputType !== 'insertFromComposition') {
          // 组合预览（拼音）不能漏给 xterm，否则会中途上屏；普通 insertText 交给 xterm
          if (isCompInput(ev)) {
            dbgEv('input(blocked)', ev);
            helperTa.value = '';
            ev.stopPropagation();
          }
          return;
        }
        // insertFromComposition 本身就是「已提交」的文本。fcitx 有时不发 compositionend，
        // 只走这条通道；此时必须自己发送，否则紧随中文的标点会静默丢失。
        // 仍有组合周期（compActive）时交给 compositionend 统一上屏，避免同一句重复。
        ev.stopPropagation();
        const final = ev.data || helperTa.value;
        helperTa.value = '';
        if (!final || compActive) return;
        if (final === endSentText && keySeq === endSentSeq && Date.now() - endSentAt < 500) {
          if (imeDbg) console.log('[ime] skip duplicate input', JSON.stringify(final));
          return;
        }
        if (final === fbSentText && keySeq === fbSentSeq && Date.now() - fbSentAt < 500) {
          if (imeDbg) console.log('[ime] skip repeated input', JSON.stringify(final));
          return;
        }
        fbSentText = final;
        fbSentSeq = keySeq;
        fbSentAt = Date.now();
        lastCommitAt = Date.now();
        last229At = 0;
        if (imeDbg) console.log('[ime] COMMIT(input)', JSON.stringify(final));
        sendText(final);
      }, true);
      // 失焦即视为组合周期结束，避免 compositionend 缺失时状态卡死
      helperTa.addEventListener('blur', () => { compActive = false; compBuffer = ''; last229At = 0; }, true);
    }
    // WebGL 渲染器：修复 DOM 渲染器下 TUI 边框竖线断续问题（不可用时自动回退）
    applyRenderer(prefSoftwareRender);
    termReady = true;
    requestAnimationFrame(() => {
      doFit();
      term?.focus();
    });

    registerFit(() => { doFit(); term?.focus(); });
    registerApi(sessionId, { writeLine: (t: string) => term?.writeln(t) });

    term.onData((d) => {
      if (dead) return;
      if (imeDbg) console.log('[ime] onData', JSON.stringify(d), 'compActive=', compActive);
      sendText(d);
    });
    term.onSelectionChange(() => {
      hasSel = !!term?.hasSelection();
      if (prefCopyOnSelect) copySelection();
    });

    // 捕获阶段：xterm 处理 Escape 时会 stopPropagation，冒泡阶段的 window 监听收不到
    window.addEventListener('keydown', onWinKeydown, true);
    termHost!.addEventListener('contextmenu', (e) => {
      e.preventDefault();
      const ev = e as MouseEvent;
      if (prefContextMenu) { openCtx(ev); return; }
      if (term?.hasSelection()) copySelection();
      else pasteClipboard();
    });
    termHost!.addEventListener('wheel', (e: WheelEvent) => {
      if (!e.ctrlKey) return;
      e.preventDefault();
      // 交给父级统一调整字号（共享偏好）
      window.dispatchEvent(new CustomEvent('lterm-zoom', { detail: e.deltaY < 0 ? 1 : -1 }));
    }, { passive: false });

    term.attachCustomKeyEventHandler((e) => {
      // F12 优先拦截：否则 xterm 把功能键当转义序列发送并吞掉事件，window 层监听收不到
      if (e.type === 'keydown' && e.key === 'F12') {
        e.preventDefault();
        invoke('toggle_devtools').catch(() => {});
        return false;
      }
      if (e.type !== 'keydown') return true;
      const k = e.key.toLowerCase();
      // Linux 下由 termHost 捕获层优先处理（见 newlineBytesFor），这里兜底 Windows/WebView2
      const nl = newlineBytesFor(e);
      if (nl) {
        e.preventDefault();
        sendText(nl);
        return false;
      }
      if (!e.ctrlKey) return true;
      // preventDefault：屏蔽 WebView2 原生 Ctrl+Shift+C/V 快捷键，避免与手动 paste 叠加成双份
      if (prefSwapCopyPaste) {
        // 反转模式：Ctrl+C/V = 复制/粘贴；Ctrl+Shift+C/V = 直接发原始 \x03/\x16 给 PTY
        if (!e.shiftKey && k === 'c') { e.preventDefault(); copySelection(); return false; }
        if (!e.shiftKey && k === 'v') { e.preventDefault(); pasteClipboard(); return false; }
        if (e.shiftKey && k === 'c') { e.preventDefault(); sendText('\x03'); return false; }
        if (e.shiftKey && k === 'v') { e.preventDefault(); sendText('\x16'); return false; }
      } else {
        if (e.shiftKey && k === 'c') { e.preventDefault(); copySelection(); return false; }
        if (e.shiftKey && k === 'v') { e.preventDefault(); pasteClipboard(); return false; }
      }
      if (!e.shiftKey && k === 'f') { e.preventDefault(); showSearch = true; return false; }
      if (k === '=' || k === '+') { e.preventDefault(); window.dispatchEvent(new CustomEvent('lterm-zoom', { detail: 1 })); return false; }
      if (k === '-') { e.preventDefault(); window.dispatchEvent(new CustomEvent('lterm-zoom', { detail: -1 })); return false; }
      if (k === '0') { e.preventDefault(); window.dispatchEvent(new CustomEvent('lterm-zoom', { detail: 999 })); return false; }
      return true;
    });

    // 注意：不要拦截/停止传播 paste 事件——中文 IME 候选词上屏在 WebView2 下经由 paste 提交，
    // 拦截会导致 xterm 隐藏输入框不清空、后续输入整串重复。双份粘贴已由 keydown preventDefault 解决。

    unlistenAll.push(await listen<{ id: string; data: string }>('pty-output', (ev) => {
      if (ev.payload.id !== sessionId) return;
      const bytes = b64ToBytes(ev.payload.data);
      scanProtoOutput?.(bytes);
      term?.write(bytes);
    }));
    unlistenAll.push(await listen<{ id: string; reason: string; normal_exit: boolean }>('pty-closed', (ev) => {
      if (ev.payload.id !== sessionId) return;
      dead = true;
      term?.writeln('\r\n\x1b[33m' + ev.payload.reason + '\x1b[0m');
      onClosed(ev.payload.normal_exit === true);
    }));
  });

  // active 切换回本会话时重新 fit
  $effect(() => { if (active) requestAnimationFrame(doFit); });

  // 字号/字体变化同步
  $effect(() => {
    if (term) {
      term.options.fontSize = fontSize;
      term.options.fontFamily = fontStack();
      if (active) doFit();
    }
  });

  function closeSearch() {
    showSearch = false;
    searchTerm = '';
    searchAddon?.clearDecorations();
    term?.focus();
  }

  // 图标按钮/面板关闭按钮：按下不抢焦点，收起面板后把焦点交还终端输入框
  const noFocus = (e: MouseEvent) => e.preventDefault();
  // 点击终端或焦点回到终端时收起内嵌 SFTP 面板；有传输进行中时不收，避免看不到任务
  function hideSftpPanel() {
    if (showSftp && sftpActiveTransfers === 0 && prefSftpWindow !== 'window') showSftp = false;
  }

  function toggleSftpPanel() {
    if (prefSftpWindow === 'window') { void openSftpWindow(); return; }
    if (!showSftp) sftpMounted = true;
    showSftp = !showSftp;
  }
  // 只在面板从“开”变“关”时回收焦点；active 等只懒读，避免切标签时误触发
  let prevSftp = false, prevFwd = false;
  $effect(() => {
    const s = showSftp, f = showFwd;
    const closed = (prevSftp && !s) || (prevFwd && !f);
    prevSftp = s; prevFwd = f;
    if (closed && !s && !f) {
      queueMicrotask(() => {
        if (onFocusBack) onFocusBack();
        else if (active) term?.focus();
      });
    }
  });

  onDestroy(() => {
    window.removeEventListener('keydown', onWinKeydown, true);
    termHost?.removeEventListener('pointerdown', hideSftpPanel, true);
    termHost?.removeEventListener('focusin', hideSftpPanel);
    for (const u of unlistenAll) u();
    // 显式释放 GPU 上下文，避免每关一个标签漏一份（顺带拆掉 webglcontextlost 捕获监听）
    unloadWebgl();
    term?.dispose();
  });
</script>

<svelte:window onpointerdown={onWinPointerDown} />
<div class="term-wrap" class:hidden={!active}>
  <div class="term-col">
    {#if showSearch}
      <div class="findbar">
        <input placeholder="搜索输出内容…" bind:value={searchTerm}
               aria-label="搜索输出内容"
               onkeydown={(e) => {
                 if (e.key === 'Enter') e.shiftKey ? searchAddon?.findNext(searchTerm) : searchAddon?.findPrevious(searchTerm);
                 if (e.key === 'Escape') closeSearch();
               }} />
        <button onclick={() => searchAddon?.findPrevious(searchTerm)}>↑</button>
        <button onclick={() => searchAddon?.findNext(searchTerm)}>↓</button>
        <button onclick={closeSearch}>✕</button>
      </div>
    {/if}
    <div class="term" bind:this={termHost}></div>
  </div>
  {#if (showSftp || sftpMounted) && prefSftpWindow !== 'window'}
    <div class="sftp-side" class:hidden={!showSftp} style:width={`${sftpW}px`}>
      <button
        class="sftp-grip"
        aria-label="拖动调整面板宽度（也可聚焦后按左右方向键）"
        title="拖动调整宽度"
        onpointerdown={startSftpResize}
        onkeydown={(e) => {
          if (e.key === 'ArrowLeft') { sftpW = clampSftpW(sftpW + 40); e.preventDefault(); }
          else if (e.key === 'ArrowRight') { sftpW = clampSftpW(sftpW - 40); e.preventDefault(); }
        }}
      ></button>
      <div class="sftp-head">
        <span>SFTP 文件</span>
        <button onmousedown={noFocus} onclick={toggleSftpCols} title="显示/隐藏权限与所有者两列">{sftpWide ? '精简' : '详情'}</button>
        <button onmousedown={noFocus} onclick={() => showSftp = false} aria-label="关闭文件面板">✕</button>
      </div>
      <SftpBrowser sid={sessionId} {profileId} password={sessionPassword} wide={sftpWide} histMax={prefSftpHist}
                   confirmDelete={prefConfirmSftpDelete} confirmOverwrite={prefConfirmSftpOverwrite}
                   onActiveTransfersChange={(n) => (sftpActiveTransfers = n)} />
    </div>
  {/if}
  {#if showFwd}
    <div class="fwd-side" style:right={showSftp ? `${34 + sftpW}px` : '34px'}>
      <div class="sftp-head">
        <span>端口转发（本会话）</span>
        <button onmousedown={noFocus} onclick={() => showFwd = false} aria-label="关闭转发面板">✕</button>
      </div>
      <div class="fwd-tabs" role="tablist">
        <button role="tab" aria-selected={fwdTab === 'local'} class:on={fwdTab === 'local'} onclick={() => fwdTab = 'local'}>本地转发</button>
        <button role="tab" aria-selected={fwdTab === 'proxy'} class:on={fwdTab === 'proxy'} onclick={() => fwdTab = 'proxy'}>动态代理</button>
      </div>
      {#if fwdTab === 'local'}
        <div class="fwd-form">
          <div class="frow"><label for="fl-{sessionId}">本地端口</label><input id="fl-{sessionId}" type="number" placeholder="如 8080" bind:value={fwdLocal} /></div>
          <div class="frow"><label for="fh-{sessionId}">目标主机</label><input id="fh-{sessionId}" placeholder="默认 127.0.0.1" bind:value={fwdHost} /></div>
          <div class="frow"><label for="fp-{sessionId}">目标端口</label><input id="fp-{sessionId}" type="number" placeholder="如 3306" bind:value={fwdRemote} /></div>
          <button class="fadd" onclick={addForward}>添加转发</button>
        </div>
        {#if fwdError}<div class="fwd-err">{fwdError} <button onclick={() => fwdError = ''} aria-label="关闭提示">✕</button></div>{/if}
        <ul class="fwd-list">
          {#each forwards as f (f.local)}
            <li>
              <div class="fwd-info">
                <div class="fwd-main">127.0.0.1:{f.local} → {f.host}:{f.port}</div>
                <div class="fwd-sub">经当前 SSH 会话转发</div>
              </div>
              <button onmousedown={noFocus} onclick={() => void openForwardInBrowser(f.local)}
                      title={`用默认浏览器打开 http://127.0.0.1:${f.local}/`} aria-label="用默认浏览器打开">🌐</button>
              <button onclick={() => delForward(f.local)}>停止</button>
            </li>
          {:else}
            <li class="fwd-empty">暂无转发。把本机端口映射到远端可达的地址，等效 ssh -L；关闭标签自动停止。</li>
          {/each}
        </ul>
        <div class="fwdhist">
          <div class="fwh">历史记录（双击重新转发）</div>
          {#if !fwdHist.length}<div class="fwnone">暂无历史</div>{/if}
          {#each fwdHist as h (h.local + ':' + h.host + ':' + h.port)}
            <div class="fwr" role="button" tabindex="0"
                 ondblclick={() => void retune(h)}
                 onkeydown={(e) => { if (e.key === 'Enter') void retune(h); }}
                 title="双击按此配置重新转发">
              <span class="fwl">{h.local} → {h.host}:{h.port}</span>
              <button onmousedown={noFocus} onclick={() => void retune(h)} title="重新转发" aria-label="重新转发">↺</button>
              <button onmousedown={noFocus} onclick={() => void dropHist(h)} title="从历史移除" aria-label="从历史移除">×</button>
            </div>
          {/each}
        </div>
      {:else}
        <div class="fwd-form">
          <div class="frow"><label for="pl-{sessionId}">本地端口</label><input id="pl-{sessionId}" type="number" placeholder="如 1080" bind:value={proxyLocal} /></div>
          <button class="fadd" onclick={addProxy}>开启代理</button>
        </div>
        {#if proxyError}<div class="fwd-err">{proxyError} <button onclick={() => proxyError = ''} aria-label="关闭提示">✕</button></div>{/if}
        <ul class="fwd-list">
          {#each proxies as p (p.local)}
            <li>
              <div class="fwd-info">
                <div class="fwd-main">127.0.0.1:{p.local} · SOCKS5 / HTTP</div>
                <div class="fwd-sub">所有请求经当前 SSH 会话发出</div>
              </div>
              <button onclick={() => delProxy(p.local)}>停止</button>
            </li>
          {:else}
            <li class="fwd-empty">本机监听一个端口作代理，连上来的请求都从远端主机发出，等效 ssh -D；支持 SOCKS5 与 HTTP 代理，关闭标签自动停止。</li>
          {/each}
        </ul>
        <div class="fwdhist">
          <div class="fwh">用法示例</div>
          <div class="fwnone">浏览器代理设为 SOCKS5 127.0.0.1:端口；<br />命令行：curl -x socks5h://127.0.0.1:端口 https://目标地址</div>
        </div>
      {/if}
    </div>
  {/if}
  {#if !isLocal}
  <div class="tools-rail">
    <button class="ptool" class:open={showSftp && prefSftpWindow !== 'window'} class:busy={!showSftp && sftpActiveTransfers > 0}
            onmousedown={noFocus}
            onclick={toggleSftpPanel}
            disabled={sftpOpening}
            title={prefSftpWindow === 'window' ? 'SFTP 独立窗口'
              : sftpActiveTransfers > 0 ? `${sftpActiveTransfers} 个传输进行中` : '文件传输面板'}>📁</button>
    <button class="ptool" class:open={showFwd} onmousedown={noFocus} onclick={() => showFwd = !showFwd} title="端口转发面板">⇄</button>
    <div class="rail-gap" aria-hidden="true"></div>
    <button class="ptool" onmousedown={noFocus} onclick={() => void openFilesWindow()}
            disabled={filesOpening} title="远程文件浏览器（独立窗口）" aria-label="远程文件浏览器"><Icon name="files" size={16} /></button>
  </div>
  {/if}
  {#if ctx}
    <div class="ctxmenu" bind:this={ctxEl} role="menu" style:left={`${ctx.x}px`} style:top={`${ctx.y}px`}>
      <button role="menuitem" class:off={!hasSel} onmousedown={noFocus} onclick={() => { if (hasSel) void copySelection(); closeCtx(); }}>复制</button>
      <button role="menuitem" onmousedown={noFocus} onclick={() => { void pasteClipboard(); closeCtx(); }}>粘贴</button>
      {#if onClone && !isLocal}
        <button role="menuitem" onmousedown={noFocus} onclick={() => { onClone(); closeCtx(); }}>克隆此连接</button>
      {/if}
    </div>
  {/if}
</div>

<style>
  /* 隐藏用 class 而不是 style:display：内联 display 会盖掉这里的 flex，竖排图标条会掉到终端下面 */
  .term-wrap { height: 100%; flex: 1; min-width: 0; position: relative; display: flex; }
  .term-wrap.hidden { display: none !important; }
  .ctxmenu { position: fixed; z-index: 60; min-width: 136px; background: #262626; border: 1px solid #454545; border-radius: 6px; padding: 4px; display: flex; flex-direction: column; gap: 1px; box-shadow: 0 6px 18px rgba(0, 0, 0, 0.55); }
  .ctxmenu button { display: block; width: 100%; text-align: left; background: none; border: none; color: #ddd; padding: 5px 10px; border-radius: 4px; cursor: pointer; font-size: 13px; }
  .ctxmenu button:hover { background: #363636; }
  .ctxmenu button.off { color: #666; cursor: default; }
  .ctxmenu button.off:hover { background: none; }
  .term-col { flex: 1; display: flex; flex-direction: column; min-width: 0; height: 100%; }
  .term { flex: 1; padding: 6px; min-height: 0; }
  .findbar { display: flex; gap: 4px; padding: 4px 8px; background: #222; border-bottom: 1px solid #333; }
  .findbar input { flex: 1; padding: 4px 8px; border-radius: 5px; border: 1px solid #444; background: #2a2a2a; color: #eee; }
  .findbar button { padding: 2px 10px; }
  /* 面板让开图标列（30px）+ 4px 缝，否则盖住图标右半边 */
  .sftp-side { position: absolute; right: 34px; top: 0; bottom: 0; width: 580px; min-width: 420px; border-left: 1px solid #333; display: flex; flex-direction: column; background: #161616; z-index: 20; box-shadow: -8px 0 20px rgba(0, 0, 0, 0.4); }
  .sftp-side.hidden { display: none; }
  .sftp-grip { position: absolute; left: -4px; top: 0; bottom: 0; width: 8px; cursor: ew-resize; z-index: 1;
    padding: 0; border: none; background: none; }
  .sftp-grip:hover, .sftp-grip:focus-visible { background: #8ab4f855; outline: none; }
  .sftp-head { display: flex; justify-content: space-between; align-items: center; gap: 8px; padding: 4px 10px; border-bottom: 1px solid #2a2a2a; color: #999; font-size: 12px; }
  .sftp-head span { flex: 1; }
  .sftp-head button { background: none; border: none; color: #999; cursor: pointer; }
  .ptool { width: 100%; box-sizing: border-box; text-align: center; background: #222c; border: 1px solid #3a3a3a; color: #8ab4f8; cursor: pointer; border-radius: 6px; padding: 3px 0; font-size: 13px; }
  .ptool :global(svg) { display: block; margin: 0 auto; }
  .ptool.open { color: #101010; background: #8ab4f8; }
  .ptool.busy { position: relative; }
  .ptool.busy::after { content: ''; position: absolute; top: 1px; right: 2px; width: 6px; height: 6px; border-radius: 50%; background: #4fd6be; }
  .ptool:hover { border-color: #8ab4f8; }
  /* 图标改竖排、与终端并排占独立一列（定宽 30px），不再悬在文字上方 */
  .tools-rail { flex-shrink: 0; width: 30px; display: flex; flex-direction: column; gap: 4px; padding: 6px 0 0; }
  /* 端口转发与远程文件浏览器之间空出两个按钮位，避免误点 */
  .rail-gap { height: 46px; flex-shrink: 0; }
  .fwd-side { position: absolute; top: 0; bottom: 0; width: 360px; border-left: 1px solid #333; display: flex; flex-direction: column; background: #161616; z-index: 22; box-shadow: -8px 0 20px rgba(0, 0, 0, 0.4); }
  .fwd-tabs { display: flex; gap: 4px; padding: 4px 8px; border-bottom: 1px solid #2a2a2a; background: #181818; }
  .fwd-tabs button { flex: 1; padding: 4px 0; border-radius: 4px; border: 1px solid transparent; background: none; color: #999; cursor: pointer; font-size: 12px; }
  .fwd-tabs button.on { color: #cfe1ff; background: #233a5c; border-color: #4c8bf5; }
  .fwd-tabs button:hover { color: #ddd; }
  .fwd-form { display: flex; flex-direction: column; gap: 6px; padding: 8px 10px; border-bottom: 1px solid #2a2a2a; }
  .frow { display: flex; align-items: center; gap: 8px; }
  .frow label { width: 56px; color: #aaa; font-size: 12px; flex-shrink: 0; }
  .frow input { flex: 1; min-width: 0; padding: 4px 6px; border-radius: 5px; border: 1px solid #444; background: #2a2a2a; color: #eee; font-size: 12px; }
  .fadd { padding: 5px 12px; border-radius: 5px; border: 1px solid #4c8bf5; background: #233a5c; color: #cfe1ff; cursor: pointer; font-size: 12px; }
  .fadd:hover { background: #2c4870; }
  .fwd-err { display: flex; justify-content: space-between; padding: 4px 8px; background: #4a1d1d; color: #f0a0a0; font-size: 12px; }
  .fwd-err button { background: none; border: none; color: #f0a0a0; cursor: pointer; }
  .fwd-list { list-style: none; margin: 0; padding: 0; overflow-y: auto; flex: 1; }
  .fwd-list li { display: flex; justify-content: space-between; align-items: center; gap: 8px; padding: 7px 10px; border-bottom: 1px solid #262626; }
  .fwd-list li:hover { background: #1d1d1d; }
  .fwd-info { min-width: 0; }
  .fwd-main { font-size: 12px; color: #ddd; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .fwd-sub { font-size: 11px; color: #777; margin-top: 1px; }
  .fwd-list li button { padding: 2px 10px; font-size: 11px; border-radius: 4px; border: 1px solid #444; background: #2a2a2a; color: #ccc; cursor: pointer; }
  .fwd-list li button:hover { color: #e57373; border-color: #e57373; }
  .fwd-empty { color: #666; font-size: 12px; padding: 10px; display: block; line-height: 1.6; border-bottom: none !important; }
  /* 历史记录固定在面板底部：最多约 5 行，超出滚动，表头吸顶 */
  .fwdhist { flex-shrink: 0; max-height: 156px; overflow-y: auto; border-top: 1px solid #2a2a2a; background: #141414; }
  .fwh { position: sticky; top: 0; padding: 5px 10px; background: #141414; border-bottom: 1px solid #2a2a2a; color: #999; font-size: 12px; }
  .fwnone { color: #666; font-size: 12px; padding: 6px 10px; }
  .fwr { display: flex; align-items: center; gap: 6px; padding: 3px 10px; border-bottom: 1px solid #262626; cursor: pointer; }
  .fwr:hover { background: #1d1d1d; }
  .fwr:focus-visible { outline: 1px solid #8ab4f8; outline-offset: -1px; }
  .fwl { flex: 1; min-width: 0; font-size: 12px; color: #ccc; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .fwr button { padding: 1px 7px; font-size: 11px; border-radius: 4px; border: 1px solid #444; background: #2a2a2a; color: #ccc; cursor: pointer; }
  .fwr button:hover { color: #8ab4f8; border-color: #8ab4f8; }
</style>
