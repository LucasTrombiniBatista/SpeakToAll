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
  const EVENTS = ['settings:changed', 'engine:progress', 'engine:status', 'jobs:update', 'notes:changed', 'ai:chunk', 'dictation:state', 'plugins:changed', 'plugins:notice', 'update:status', 'update:notice', 'window:fullscreen', 'window:shown'];
  const EDIT_COMMANDS = ['cut', 'copy', 'paste', 'selectAll', 'undo', 'redo'];

  // Métodos que a Fase 1 ainda não implementa no Rust falham com uma mensagem clara, para a
  // interface abrir sem erro e o usuário saber o que ainda não existe.
  const notImplemented = (name) => () => Promise.reject(new Error(`Não implementado na Fase 1: ${name}`));

  async function settingsSnapshot() {
    return invoke('settings_get');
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
    // (`document.execCommand`) cobrem o menu do botão direito. Colar pode ser bloqueado pelo
    // WebView2 sem permissão de área de transferência; nesse caso tentamos ler o clipboard pela
    // API do navegador e inserir no campo focado. Se as duas vias falharem, o menu não cola
    // (limitação conhecida da Fase 1).
    editCommand: async (cmd) => {
      if (!EDIT_COMMANDS.includes(cmd)) return;
      if (cmd !== 'paste') {
        document.execCommand(cmd);
        return;
      }
      if (document.execCommand('paste')) return;
      try {
        const text = await navigator.clipboard.readText();
        if (text) document.execCommand('insertText', false, text);
      } catch (error) {
        console.warn('[wp-tauri] não foi possível colar: o WebView2 não liberou a área de transferência.', error);
      }
    },

    // Stubs desta fase: devolvem o formato certo para as telas abrirem sem erro.
    listNotes: async () => [],
    engineStatus: async () => {
      const settings = await settingsSnapshot();
      return { installed: false, ready: false, model: settings.model };
    },
    listPlugins: async () => [],
    updateStatus: async () => ({ state: 'unsupported' }),
    checkPluginUpdates: async () => [],
    detectHardware: async () => ({ cpu: '', ramGb: 0, gpu: null, recommendedModel: 'small' }),

    installEngine: notImplemented('installEngine'),
    cancelInstall: notImplemented('cancelInstall'),
    getNote: notImplemented('getNote'),
    updateNote: notImplemented('updateNote'),
    deleteNote: notImplemented('deleteNote'),
    exportNote: notImplemented('exportNote'),
    transcribeFile: notImplemented('transcribeFile'),
    meetingDone: notImplemented('meetingDone'),
    summarize: notImplemented('summarize'),
    chat: notImplemented('chat'),
    listModels: notImplemented('listModels'),
    pickObsidianVault: notImplemented('pickObsidianVault'),
    obsidianStatus: notImplemented('obsidianStatus'),
    obsidianSuggest: notImplemented('obsidianSuggest'),
    obsidianWrite: notImplemented('obsidianWrite'),
    openInObsidian: notImplemented('openInObsidian'),
    captureHotkey: notImplemented('captureHotkey'),
    cancelHotkeyCapture: notImplemented('cancelHotkeyCapture'),
    previewOverlay: notImplemented('previewOverlay'),
    enablePlugin: notImplemented('enablePlugin'),
    disablePlugin: notImplemented('disablePlugin'),
    reloadPlugins: notImplemented('reloadPlugins'),
    runPluginCommand: notImplemented('runPluginCommand'),
    openPluginsFolder: notImplemented('openPluginsFolder'),
    storeCatalog: notImplemented('storeCatalog'),
    installPlugin: notImplemented('installPlugin'),
    uninstallPlugin: notImplemented('uninstallPlugin'),
    updatePlugin: notImplemented('updatePlugin'),
    checkUpdates: notImplemented('checkUpdates'),
    downloadUpdate: notImplemented('downloadUpdate'),
    installUpdate: notImplemented('installUpdate'),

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
