// Host dos plugins (decisão D5), na janela oculta `plugins`.
//
// Cada plugin ativo roda no PRÓPRIO iframe `sandbox="allow-scripts"` (origem opaca, sem `allow-same-origin`):
// o código do plugin não enxerga esta página, não tem o `__TAURI__` nem acessa o IPC do Tauri, e não
// alcança o iframe de outro plugin. A conversa é só por `postMessage`; esta página identifica o plugin
// por `event.source` e é a única que chama `invoke`, sempre com o id do iframe de onde a mensagem veio.
//
// Rust -> página: `window.__pluginHost.receive(mensagem)` (o Rust usa `eval`; esta janela não escuta
// eventos do Tauri). Página -> Rust: só os comandos `plugin_*` que a capability da janela libera.
(function () {
  const { invoke } = window.__TAURI__.core;

  const frames = new Map(); // id do plugin → frame atual
  const bySource = new Map(); // WindowProxy do iframe → frame (inclui os que estão saindo)
  const UNLOAD_GRACE_MS = 500;

  const messageOf = (err) => (err && err.message) || String(err);
  const quiet = (promise) => promise.catch((err) => console.warn('[plugin-host]', err));
  const reply = (id, ok, value) => quiet(invoke('plugin_host_reply', { id, ok, value }));

  // Código do iframe: a classe `Plugin` e o runtime do sandbox, lidos uma vez.
  let sources = null;
  function loadSources() {
    if (!sources) {
      const text = (url) => fetch(url).then((response) => { if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`); return response.text(); });
      sources = Promise.all([text('plugin.js'), text('plugin-sandbox.js')]).then(([base, sandbox]) => {
        const inline = (code) => `<script>${code.replace(/<\/script/gi, '<\\/script')}</script>`;
        return `<!doctype html><meta charset="utf-8">${inline(base)}${inline(sandbox)}`;
      });
      sources.catch(() => { sources = null; });
    }
    return sources;
  }

  async function createFrame(id) {
    const html = await loadSources();
    const el = document.createElement('iframe');
    el.setAttribute('sandbox', 'allow-scripts');
    el.style.display = 'none';
    el.srcdoc = html;
    let markReady;
    const frame = { id, el, win: null, pending: new Set(), ready: new Promise((resolve) => { markReady = resolve; }), markReady };
    document.body.append(el);
    frame.win = el.contentWindow;
    bySource.set(frame.win, frame);
    frames.set(id, frame);
    return frame;
  }

  function unload(id) {
    const frame = frames.get(id);
    if (!frame) return;
    frames.delete(id);
    frame.win.postMessage({ type: 'unload' }, '*');
    // Dá um instante para o `onunload` (que pode salvar dados) e remove o iframe: timers e fetch morrem com ele.
    setTimeout(() => { bySource.delete(frame.win); frame.el.remove(); }, UNLOAD_GRACE_MS);
  }

  // Manda um pedido ao plugin; a resposta volta como `reply` e é repassada ao Rust com o mesmo id.
  function forward(frame, message) {
    frame.pending.add(message.reqId);
    frame.win.postMessage(message, '*');
  }

  async function load(message) {
    unload(message.pluginId);
    try {
      const frame = await createFrame(message.pluginId);
      await frame.ready;
      forward(frame, { type: 'load', reqId: message.reqId, manifest: message.manifest, code: message.code, appVersion: message.appVersion });
    } catch (err) {
      console.error(`[plugin ${message.pluginId}]`, err);
      reply(message.reqId, false, messageOf(err));
    }
  }

  function toPlugin(message) {
    const frame = frames.get(message.pluginId);
    if (!frame) return reply(message.reqId, false, message.type === 'process' ? 'plugin não carregado' : 'comando não encontrado');
    return forward(frame, { type: message.type, reqId: message.reqId, text: message.text, ctx: message.ctx, commandId: message.commandId });
  }

  // API que o plugin pode chamar, sempre com o id do iframe de onde veio o pedido. O que o plugin manda
  // (argumentos) é dado dele; o que decide a quem pertence é o iframe.
  const API = {
    loadData: (frame) => invoke('plugin_data_load', { pluginId: frame.id }),
    saveData: (frame, data) => invoke('plugin_data_save', { pluginId: frame.id, data }),
    notify: (frame, message) => invoke('plugin_notify', { pluginId: frame.id, message: String(message) }),
    fail: (frame, message) => invoke('plugin_host_fail', { pluginId: frame.id, message: String(message) }),
    settings: () => invoke('plugin_settings_get'),
    'notes.list': () => invoke('plugin_notes_list'),
    'notes.get': (_frame, id) => invoke('plugin_notes_get', { id: String(id) }),
    'notes.create': (_frame, partial) => invoke('plugin_notes_create', { partial }),
    'notes.update': (_frame, id, patch) => invoke('plugin_notes_update', { id: String(id), patch }),
  };

  function onRpc(frame, { rid, method, args }) {
    // Iframe que já saiu só pode terminar de salvar; nada de avisar erro ou notificar em nome de um plugin recarregado.
    const current = frames.get(frame.id) === frame;
    const allowed = Object.prototype.hasOwnProperty.call(API, method) && (current || method === 'saveData' || method === 'loadData');
    const result = allowed ? Promise.resolve().then(() => API[method](frame, ...(Array.isArray(args) ? args : []))) : Promise.reject(new Error(`chamada não permitida: ${method}`));
    result.then(
      (value) => frame.win.postMessage({ type: 'rpc-reply', rid, ok: true, value }, '*'),
      (err) => frame.win.postMessage({ type: 'rpc-reply', rid, ok: false, value: messageOf(err) }, '*'),
    );
  }

  window.addEventListener('message', (event) => {
    const frame = bySource.get(event.source);
    if (!frame) return; // não veio de um iframe de plugin
    const message = event.data;
    const current = frames.get(frame.id) === frame;
    switch (message && message.k) {
      case 'ready': frame.markReady(); break;
      // Só respostas a pedidos que este host mandou a este iframe.
      case 'reply': if (current && frame.pending.delete(message.reqId)) reply(message.reqId, !!message.ok, message.value); break;
      case 'state': {
        if (!current) break;
        const commands = Array.isArray(message.commands) ? message.commands.filter((c) => c && typeof c.id === 'string' && typeof c.name === 'string').map((c) => ({ id: c.id, name: c.name })) : [];
        quiet(invoke('plugin_host_state', { pluginId: frame.id, commands, processors: Math.max(0, Number(message.processors) | 0) }));
        break;
      }
      case 'rpc': onRpc(frame, message); break;
      default: break;
    }
  });

  window.__pluginHost = {
    receive(message) {
      switch (message && message.type) {
        case 'load': load(message); break;
        case 'unload': unload(message.pluginId); break;
        case 'process': toPlugin(message); break;
        case 'run-command': toPlugin(message); break;
        case 'dispatch': for (const frame of frames.values()) frame.win.postMessage({ type: 'dispatch', event: message.event, payload: message.payload }, '*'); break;
        // Responder já prova que a página não está presa (o Rust usa isto para saber se precisa recriá-la).
        case 'ping': reply(message.reqId, true, null); break;
        default: console.warn('[plugin-host] mensagem desconhecida', message);
      }
    },
  };

  // Só agora o Rust pode falar com a página.
  invoke('plugin_host_ready').catch((err) => console.error('[plugin-host] não foi possível avisar o app', err));
})();
