// Ponte de window.wp para o Tauri 2 (mesma interface de src/preload/main-preload.js).
//
// Só existe quando o Tauri injetou o `__TAURI__` (withGlobalTauri). No Electron e no navegador
// comum este arquivo não faz nada, então `wp-mock.js` e o preload continuam funcionando igual.
//
// Convenção de comandos: o canal `notes:get` vira o comando `notes_get`. Os eventos mantêm o
// nome do canal (`settings:changed`, `jobs:update`...).
(function () {
  const tauri = window.__TAURI__;
  if (!tauri) return;

  const invoke = tauri.core.invoke;
  const listen = tauri.event.listen;

  // A mesma allowlist do preload: evento fora dela é erro de programação, não um no-op.
  const EVENTS = ['settings:changed', 'engine:progress', 'engine:status', 'jobs:update', 'notes:changed', 'ai:chunk', 'dictation:state', 'plugins:changed', 'plugins:notice', 'update:status', 'update:notice', 'window:fullscreen', 'window:shown', 'audio:level', 'meeting:ended'];
  const EDIT_COMMANDS = ['cut', 'copy', 'paste', 'selectAll', 'undo', 'redo'];

  // Métodos que ainda não existem no Rust falham com uma mensagem clara, para a
  // interface abrir sem erro e o usuário saber o que ainda não existe.
  const notImplemented = (name) => () => Promise.reject(new Error(`Ainda não implementado: ${name}`));

  // O WAV chega do renderer como ArrayBuffer. O invoke do Tauri 2 manda ArrayBuffer/typed array
  // como corpo cru (application/octet-stream); os outros argumentos vão em cabeçalhos ASCII.
  function wavBody(wav) {
    if (wav instanceof ArrayBuffer) return wav;
    if (ArrayBuffer.isView(wav)) return wav;
    return new Uint8Array(wav || 0);
  }

  function uploadHeaders(name, nameHeader, durationMs) {
    return {
      [nameHeader]: encodeURIComponent(String(name || '')),
      'x-duration-ms': String(Number(durationMs) || 0),
    };
  }

  // Insere no campo focado como um usuário digitando: `execCommand` quando funciona e, se não,
  // `setRangeText` + evento `input` (o handler da interface escuta `input`, não `paste`).
  function insertText(text) {
    if (document.execCommand('insertText', false, text)) return;
    const el = document.activeElement;
    if (el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') && typeof el.setRangeText === 'function') {
      const start = el.selectionStart ?? el.value.length;
      const end = el.selectionEnd ?? start;
      el.setRangeText(text, start, end, 'end');
      el.dispatchEvent(new Event('input', { bubbles: true }));
      return;
    }
    if (el && el.isContentEditable) {
      const selection = getSelection();
      if (!selection || !selection.rangeCount) return;
      const range = selection.getRangeAt(0);
      range.deleteContents();
      const node = document.createTextNode(text);
      range.insertNode(node);
      range.setStartAfter(node);
      range.collapse(true);
      selection.removeAllRanges();
      selection.addRange(range);
      el.dispatchEvent(new Event('input', { bubbles: true }));
    }
  }

  window.wp = {
    isMock: false,
    isTauri: true,

    i18n: () => invoke('i18n_get'),
    getSettings: () => invoke('settings_get'),
    setSettings: (patch) => invoke('settings_set', { patch }),

    // Abre só http/https. O Rust valida de novo antes de chamar o tauri-plugin-opener.
    openExternal: (url) => {
      if (!/^https?:\/\//i.test(String(url))) return Promise.resolve();
      return invoke('open_external', { url: String(url) });
    },

    // O WebView2 não expõe o webContents do Electron; os comandos de edição do navegador
    // (`document.execCommand`) cobrem o menu do botão direito. Colar é a exceção: testado no
    // WebView2, `execCommand('paste')` devolve false e `navigator.clipboard.readText()` abre um
    // pedido de permissão do Edge. Por isso o texto vem do `tauri-plugin-clipboard-manager`
    // (permissão `clipboard-manager:allow-read-text`) e é inserido no campo focado.
    editCommand: async (cmd) => {
      if (!EDIT_COMMANDS.includes(cmd)) return;
      if (cmd !== 'paste') {
        document.execCommand(cmd);
        return;
      }
      if (document.execCommand('paste')) return;
      let text;
      try {
        text = await invoke('plugin:clipboard-manager|read_text');
      } catch (pluginError) {
        // Último recurso: a API do navegador (pode pedir permissão ou falhar de vez).
        try {
          text = await navigator.clipboard.readText();
        } catch (error) {
          console.warn('[wp-tauri] não foi possível colar: o WebView2 não liberou a área de transferência.', pluginError, error);
          return;
        }
      }
      if (text) insertText(text);
    },

    // Motor de reconhecimento (Fase 3). O progresso da instalação chega pelo evento `engine:progress`.
    engineStatus: () => invoke('engine_status'),
    detectHardware: () => invoke('engine_hardware'),
    installEngine: (opts) => invoke('engine_install', { model: opts && opts.model }),
    cancelInstall: () => invoke('engine_cancel'),

    // Stubs de fases futuras: devolvem o formato certo para as telas abrirem sem erro.

    // Notas e transcrição (Fase 2).
    listNotes: () => invoke('notes_list'),
    getNote: (id) => invoke('notes_get', { id }),
    updateNote: (id, patch) => invoke('notes_update', { id, patch }),
    deleteNote: (id) => invoke('notes_delete', { id }),
    exportNote: (id, fmt) => invoke('notes_export', { id, format: fmt }),
    transcribeFile: (name, wav, durationMs = 0) =>
      invoke('transcribe_start', wavBody(wav), { headers: uploadHeaders(name, 'x-name', durationMs) }),
    meetingDone: (wav, meta = {}) =>
      invoke('meeting_done', wavBody(wav), { headers: uploadHeaders(meta.title, 'x-title', meta.durationMs) }),

    // Áudio em Rust (Fase 4): o WebView2 não entrega o som do sistema, então microfone, reunião e
    // importação rodam no Rust e nenhum áudio passa pela ponte. Os níveis chegam pelo evento `audio:level`
    // (`{source: 'dictation' | 'meeting' | 'test', level}`, um por bloco de 128 ms).
    listMics: () => invoke('mic_list'), // {devices: [{id, name, default}], selected}
    micTestStart: (device) => invoke('mic_test_start', { device: device ?? null }),
    micTestStop: () => invoke('mic_test_stop'),
    // O ditado com atalho (Fase 5) roda inteiro no Rust: o renderer não inicia nem para gravações.
    meetingStart: ({ mic = true } = {}) => invoke('meeting_start', { mic: !!mic }),
    meetingStatus: () => invoke('meeting_status'), // {active, elapsedMs}
    meetingStop: ({ title = '' } = {}) => invoke('meeting_stop', { title }), // {id, warning} ou null
    meetingCancel: () => invoke('meeting_cancel'),
    pickAudioFiles: () => invoke('transcribe_pick_files'), // null (cancelou) ou [{name, id} | {name, error}]
    importAudioPaths: (paths) => invoke('transcribe_import', { paths }),
    // Arquivos soltos na janela chegam como caminhos (o Tauri trata o arraste antes do HTML).
    onFilesDropped: ({ enter, leave, drop }) => {
      const offs = [];
      const add = (name, cb) => listen(name, (e) => cb(e.payload)).then((fn) => offs.push(fn));
      if (enter) add('tauri://drag-enter', enter);
      if (leave) add('tauri://drag-leave', leave);
      if (drop) add('tauri://drag-drop', (p) => drop((p && p.paths) || []));
      return () => offs.forEach((fn) => fn());
    },

    // IA e Obsidian (Fase 2). O chat devolve na hora; a resposta chega pelo evento `ai:chunk`.
    summarize: (id) => invoke('ai_summarize', { id }),
    chat: (id, messages) => invoke('ai_chat', { id, messages }),
    listModels: () => invoke('ai_models'),
    pickObsidianVault: () => invoke('obsidian_pick_vault'),
    obsidianStatus: () => invoke('obsidian_status'),
    obsidianSuggest: (id) => invoke('obsidian_suggest', { id }),
    obsidianWrite: (id, data) => invoke('obsidian_write', { id, data }),
    openInObsidian: (rel) => invoke('obsidian_open', { rel }),

    // Atalho global e overlay (Fase 5).
    captureHotkey: () => invoke('hotkey_capture'), // {label, typing} | {error: 'typing', label} | null
    cancelHotkeyCapture: () => invoke('hotkey_cancel_capture'),
    previewOverlay: (state) => invoke('overlay_preview', { state }),

    // Só a janela do overlay usa estes: comandos da pílula, níveis do microfone e esconder.
    onCommand: (cb) => { listen('overlay:command', (e) => cb(e.payload)); },
    onLevel: (cb) => { listen('audio:level', (e) => { if (e.payload && e.payload.source === 'dictation') cb(e.payload.level); }); },
    hide: () => invoke('overlay_hide'),

    // Plugins e loja (Fase 6). O código dos plugins roda numa janela oculta própria; esta ponte só
    // fala com o gerenciador e a loja no Rust.
    listPlugins: () => invoke('plugins_list'), // [{id, manifest, enabled, loaded, error, needsUpdate, commands}]
    enablePlugin: (id) => invoke('plugins_enable', { id }),
    disablePlugin: (id) => invoke('plugins_disable', { id }),
    reloadPlugins: () => invoke('plugins_reload'),
    runPluginCommand: (pluginId, commandId) => invoke('plugins_run_command', { pluginId, commandId }),
    openPluginsFolder: () => invoke('plugins_open_folder'),
    storeCatalog: () => invoke('store_catalog'), // {plugins, offline, unavailable}
    installPlugin: (id) => invoke('store_install', { id }),
    uninstallPlugin: (id) => invoke('store_uninstall', { id }),
    checkPluginUpdates: () => invoke('store_updates'),
    updatePlugin: (id) => invoke('store_update', { id }),

    // Atualização do app (Fase 7): estados e eventos `update:status`/`update:notice` do updater.js.
    updateStatus: () => invoke('update_status'), // {state, version, percent, error}
    checkUpdates: () => invoke('update_check'),
    downloadUpdate: () => invoke('update_download'),
    installUpdate: () => invoke('update_install'),

    // Extras só do Tauri: a barra de título desenhada em HTML precisa destes comandos.
    windowMinimize: () => invoke('window_minimize'),
    windowToggleMaximize: () => invoke('window_toggle_maximize'),
    windowClose: () => invoke('window_close'),
    windowToggleFullscreen: () => invoke('window_toggle_fullscreen'),
    windowIsFullscreen: () => invoke('window_is_fullscreen'),
    windowIsMaximized: () => invoke('window_is_maximized'),

    on: (event, cb) => {
      if (!EVENTS.includes(event)) throw new Error(`evento não permitido: ${event}`);
      let unlisten = null;
      const pending = listen(event, (e) => cb(e.payload))
        .then((fn) => { unlisten = fn; })
        .catch((error) => console.error(`[wp-tauri] falha ao ouvir ${event}`, error));
      return () => {
        if (unlisten) {
          unlisten();
          unlisten = null;
          return;
        }
        pending.then(() => { if (unlisten) { unlisten(); unlisten = null; } });
      };
    },
  };
})();
