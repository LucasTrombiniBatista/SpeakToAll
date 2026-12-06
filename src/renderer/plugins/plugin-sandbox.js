// Roda DENTRO do iframe de um plugin (`<iframe sandbox="allow-scripts" srcdoc>`, origem opaca).
// O iframe não tem o `__TAURI__` nem acesso à página do host: tudo o que o plugin pode fazer (dados,
// notas, configurações, avisos) vai por `postMessage` ao host, que sabe quem enviou (`event.source`)
// e é o único que chama `invoke`, sempre com o id deste plugin.
(function () {
  const { Plugin } = window.__pluginBase;
  const toHost = (message) => parent.postMessage(message, '*');
  const messageOf = (err) => (err && err.message) || String(err);

  let instance = null;

  // Chamadas à API do app, respondidas pelo host.
  let nextRpc = 1;
  const rpcs = new Map();
  function rpc(method, ...args) {
    return new Promise((resolve, reject) => {
      const rid = nextRpc++;
      rpcs.set(rid, { resolve, reject });
      toHost({ k: 'rpc', rid, method, args });
    });
  }

  // Eventos do app que os plugins assinam (`registerEvent`).
  const listeners = new Map();
  const bus = {
    on(name, fn) { if (!listeners.has(name)) listeners.set(name, new Set()); listeners.get(name).add(fn); },
    off(name, fn) { listeners.get(name)?.delete(fn); },
    emit(name, payload) { for (const fn of [...(listeners.get(name) || [])]) fn(payload); },
  };

  // Comandos e processadores atuais, avisados ao host (agrupados num só envio por rodada).
  let dirty = false;
  function reportState() {
    if (!instance) return;
    const commands = [...instance._commands.values()].map(({ id, name }) => ({ id, name }));
    toHost({ k: 'state', commands, processors: instance._processors.length });
  }

  const host = {
    bus,
    changed() {
      if (dirty) return;
      dirty = true;
      queueMicrotask(() => { dirty = false; reportState(); });
    },
    fail(_instance, err) {
      console.error('[plugin]', err);
      rpc('fail', messageOf(err)).catch(() => {});
    },
    notify(_instance, message) { rpc('notify', message).catch(() => {}); },
    loadData: () => rpc('loadData'),
    saveData: (_id, data) => rpc('saveData', data),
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
        list: () => rpc('notes.list'),
        get: (id) => rpc('notes.get', id),
        create: (partial) => rpc('notes.create', partial),
        update: (id, patch) => rpc('notes.update', id, patch),
      }),
      getSettings: () => rpc('settings'),
    });
  }

  const reply = (reqId, ok, value) => toHost({ k: 'reply', reqId, ok, value });

  async function load({ reqId, manifest, code, appVersion }) {
    try {
      const module = { exports: {} };
      // eslint-disable-next-line no-new-func
      const run = new Function('module', 'exports', 'require', `${code}\n//# sourceURL=plugin-${manifest.id}.js`);
      run.call(undefined, module, module.exports, requireShim);
      const exported = module.exports;
      if (typeof exported !== 'function') throw new Error('main.js precisa exportar uma factory ({ Plugin }) => class extends Plugin');
      const Cls = exported.prototype instanceof Plugin ? exported : exported({ Plugin });
      if (typeof Cls !== 'function' || !(Cls.prototype instanceof Plugin)) throw new Error('main.js precisa exportar uma classe que estende Plugin');
      instance = new Cls(createApi(appVersion), Object.freeze(manifest), host);
      await instance.onload();
    } catch (err) {
      console.error(`[plugin ${manifest && manifest.id}]`, err);
      if (instance) instance._unload();
      instance = null;
      return reply(reqId, false, messageOf(err));
    }
    const commands = [...instance._commands.values()].map(({ id, name }) => ({ id, name }));
    reply(reqId, true, { commands, processors: instance._processors.length });
    // Mudanças que chegaram enquanto a resposta ia: o host fica com o estado final.
    reportState();
  }

  // Encadeia os processadores do plugin; um que falha não impede os seguintes (como na API 1).
  async function processText({ reqId, text, ctx }) {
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

  async function runCommand({ reqId, commandId }) {
    const command = instance && instance._commands.get(commandId);
    if (!command) return reply(reqId, false, 'comando não encontrado');
    try {
      await command.run();
      return reply(reqId, true, null);
    } catch (err) {
      console.error('[plugin]', err);
      return reply(reqId, false, messageOf(err));
    }
  }

  window.addEventListener('message', (event) => {
    // Só o host (a página que criou este iframe) fala com o plugin.
    if (event.source !== parent) return;
    const message = event.data;
    switch (message && message.type) {
      case 'load': load(message); break;
      case 'process': processText(message); break;
      case 'run-command': runCommand(message); break;
      case 'dispatch': bus.emit(message.event, message.payload); break;
      case 'unload': if (instance) { instance._unload(); instance = null; } break;
      case 'rpc-reply': {
        const pending = rpcs.get(message.rid);
        rpcs.delete(message.rid);
        if (pending) (message.ok ? pending.resolve(message.value) : pending.reject(new Error(String(message.value))));
        break;
      }
      default: break;
    }
  });

  toHost({ k: 'ready' });
})();
