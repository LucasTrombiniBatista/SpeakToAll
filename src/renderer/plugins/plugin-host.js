// Host dos plugins (decisão D5): recebe do Rust o código do `main.js` de cada plugin ativo, avalia
// com um shim de `module.exports` e chama a factory `({ Plugin }) => class ...`.
//
// Rust -> página: `window.__pluginHost.receive(mensagem)` (o Rust usa `eval`; esta janela não
// escuta eventos do Tauri). Página -> Rust: só os comandos `plugin_*` que a capability da janela libera.
(function () {
  const { invoke } = window.__TAURI__.core;
  const { Plugin } = window.__pluginBase;

  const loaded = new Map(); // id → instância

  // Eventos do app que os plugins assinam (`registerEvent`).
  const listeners = new Map();
  const bus = {
    on(name, fn) { if (!listeners.has(name)) listeners.set(name, new Set()); listeners.get(name).add(fn); },
    off(name, fn) { listeners.get(name)?.delete(fn); },
    emit(name, payload) { for (const fn of [...(listeners.get(name) || [])]) fn(payload); },
  };

  const messageOf = (err) => (err && err.message) || String(err);
  const quiet = (promise) => promise.catch((err) => console.warn('[plugin-host]', err));

  // Comandos e processadores atuais de um plugin, avisados ao Rust (agrupados num só envio por rodada).
  const dirty = new Set();
  function reportState(id) {
    const instance = loaded.get(id);
    if (!instance) return Promise.resolve();
    const commands = [...instance._commands.values()].map(({ id: cid, name }) => ({ id: cid, name }));
    return quiet(invoke('plugin_host_state', { pluginId: id, commands, processors: instance._processors.length }));
  }

  const host = {
    bus,
    changed(instance) {
      const id = instance.manifest.id;
      if (dirty.has(id)) return;
      dirty.add(id);
      queueMicrotask(() => { dirty.delete(id); reportState(id); });
    },
    fail(instance, err) {
      console.error(`[plugin ${instance.manifest.id}]`, err);
      quiet(invoke('plugin_host_fail', { pluginId: instance.manifest.id, message: messageOf(err) }));
    },
    notify(instance, message) { quiet(invoke('plugin_notify', { pluginId: instance.manifest.id, message })); },
    loadData: (id) => invoke('plugin_data_load', { pluginId: id }),
    saveData: (id, data) => invoke('plugin_data_save', { pluginId: id, data }),
  };

  // Plugins da API 1 usavam módulos do Node. Aqui não existe `require`: falha com uma mensagem útil
  // (o `onload` não roda, o plugin aparece com o erro e o host segue de pé).
  function requireShim(name) {
    throw new Error(`require('${name}') não existe: os plugins da API 2 rodam num webview, sem módulos do Node. Veja o guia de migração em docs/plugins.md`);
  }

  // O objeto `app` entregue aos plugins: só o que eles podem usar. Só cresce.
  function createApi(appVersion) {
    return Object.freeze({
      version: appVersion,
      notes: Object.freeze({
        list: () => invoke('plugin_notes_list'),
        get: (id) => invoke('plugin_notes_get', { id }),
        create: (partial) => invoke('plugin_notes_create', { partial }),
        update: (id, patch) => invoke('plugin_notes_update', { id, patch }),
      }),
      getSettings: () => invoke('plugin_settings_get'),
    });
  }

  const reply = (id, ok, value) => quiet(invoke('plugin_host_reply', { id, ok, value }));

  function unload(id) {
    const instance = loaded.get(id);
    if (!instance) return;
    loaded.delete(id);
    instance._unload();
  }

  async function load({ reqId, pluginId, manifest, code, appVersion }) {
    unload(pluginId);
    let instance = null;
    try {
      const module = { exports: {} };
      // eslint-disable-next-line no-new-func
      const run = new Function('module', 'exports', 'require', `${code}\n//# sourceURL=plugin-${pluginId}.js`);
      run.call(undefined, module, module.exports, requireShim);
      const exported = module.exports;
      if (typeof exported !== 'function') throw new Error('main.js precisa exportar uma factory ({ Plugin }) => class extends Plugin');
      const Cls = exported.prototype instanceof Plugin ? exported : exported({ Plugin });
      if (typeof Cls !== 'function' || !(Cls.prototype instanceof Plugin)) throw new Error('main.js precisa exportar uma classe que estende Plugin');
      instance = new Cls(createApi(appVersion), Object.freeze(manifest), host);
      await instance.onload();
      loaded.set(pluginId, instance);
    } catch (err) {
      console.error(`[plugin ${pluginId}]`, err);
      if (instance) instance._unload();
      return reply(reqId, false, messageOf(err));
    }
    const commands = [...instance._commands.values()].map(({ id, name }) => ({ id, name }));
    await reply(reqId, true, { commands, processors: instance._processors.length });
    // Mudanças que chegaram enquanto a resposta ia: o Rust fica com o estado final.
    reportState(pluginId);
  }

  // Encadeia os processadores do plugin; um que falha não impede os seguintes (como na API 1).
  async function processText({ reqId, pluginId, text, ctx }) {
    const instance = loaded.get(pluginId);
    if (!instance) return reply(reqId, false, 'plugin não carregado');
    let out = text;
    for (const fn of [...instance._processors]) {
      try {
        const r = await fn(out, { ...ctx });
        if (typeof r === 'string') out = r;
      } catch (err) {
        host.fail(instance, err);
      }
    }
    return reply(reqId, true, { text: out });
  }

  async function runCommand({ reqId, pluginId, commandId }) {
    const command = loaded.get(pluginId)?._commands.get(commandId);
    if (!command) return reply(reqId, false, 'comando não encontrado');
    try {
      await command.run();
      return reply(reqId, true, null);
    } catch (err) {
      console.error(`[plugin ${pluginId}]`, err);
      return reply(reqId, false, messageOf(err));
    }
  }

  window.__pluginHost = {
    receive(message) {
      switch (message && message.type) {
        case 'load': load(message); break;
        case 'unload': unload(message.pluginId); break;
        case 'process': processText(message); break;
        case 'run-command': runCommand(message); break;
        case 'dispatch': bus.emit(message.event, message.payload); break;
        default: console.warn('[plugin-host] mensagem desconhecida', message);
      }
    },
  };

  // Só agora o Rust pode falar com a página.
  invoke('plugin_host_ready').catch((err) => console.error('[plugin-host] não foi possível avisar o app', err));
})();
