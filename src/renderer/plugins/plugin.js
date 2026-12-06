// Classe base dos plugins, no webview oculto `plugins` (porte de `src/main/plugins/plugin.js`).
// Tudo que o plugin registra é rastreado e desfeito no _unload(). O que mudou da API 1:
// não há `fs`/`path`: `loadData`/`saveData` passam pelo host (comandos do Rust).
(function () {
  const EVENTS = ['dictation:state', 'dictation:text', 'note:created', 'settings:changed'];

  class Plugin {
    constructor(app, manifest, host) {
      this.app = app;
      this.manifest = manifest;
      this._host = host;
      this._cleanups = [];
      this._commands = new Map();
      this._processors = [];
    }

    onload() {}
    onunload() {}

    // Comando exibido na aba Plugins e no menu da bandeja.
    addCommand({ id, name, run }) {
      if (!id || typeof run !== 'function') throw new Error('addCommand: id e run são obrigatórios');
      this._commands.set(id, { id, name: name || id, run });
      this._host.changed(this);
      this._cleanups.push(() => { this._commands.delete(id); this._host.changed(this); });
    }

    // fn(text, {source, language}) → texto (sync ou async). Roda antes de inserir/salvar.
    addTextProcessor(fn) {
      this._processors.push(fn);
      this._host.changed(this);
      this._cleanups.push(() => { this._processors = this._processors.filter((f) => f !== fn); });
    }

    registerEvent(name, fn) {
      if (!EVENTS.includes(name)) throw new Error(`evento desconhecido: ${name}`);
      const safe = (payload) => {
        try { const r = fn(payload); if (r && r.catch) r.catch((e) => this._host.fail(this, e)); } catch (e) { this._host.fail(this, e); }
      };
      this._host.bus.on(name, safe);
      this._cleanups.push(() => this._host.bus.off(name, safe));
    }

    registerInterval(fn, ms) {
      const h = setInterval(() => { try { const r = fn(); if (r && r.catch) r.catch((e) => this._host.fail(this, e)); } catch (e) { this._host.fail(this, e); } }, ms);
      this._cleanups.push(() => clearInterval(h));
      return h;
    }

    // Persistência isolada: plugin-data/<id>.json (sobrevive a atualizações do plugin).
    async loadData() { return this._host.loadData(this.manifest.id); }
    async saveData(data) { return this._host.saveData(this.manifest.id, data); }

    // Aviso curto na janela principal.
    notify(message) { this._host.notify(this, String(message)); }

    _unload() {
      try { this.onunload(); } catch (e) { console.error(`[plugin ${this.manifest.id}]`, e); }
      for (const fn of this._cleanups.reverse()) { try { fn(); } catch {} }
      this._cleanups = [];
    }
  }

  window.__pluginBase = { Plugin, EVENTS };
})();
