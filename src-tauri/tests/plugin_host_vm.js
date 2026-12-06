// Roda o plugin-host.js e o plugin-sandbox.js de verdade (no `vm` do Node, com iframes falsos ligados
// por mensagens) e confere: (1) todo tipo de mensagem que o Rust envia tem tratamento; (2) um plugin
// completo (o exemplo) carrega, processa texto e roda comando; (3) um plugin não consegue falsificar
// respostas nem chamar comandos fora da API. Entrada: JSON no stdin `{ types, example }`.
const assert = require('node:assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const pluginsDir = process.argv[2];
const input = JSON.parse(fs.readFileSync(0, 'utf8'));
const read = (file) => fs.readFileSync(path.join(pluginsDir, file), 'utf8');
const tick = () => new Promise((resolve) => setImmediate(resolve));
async function until(what, condition) {
  for (let i = 0; i < 200; i++) { if (condition()) return; await tick(); }
  assert.fail(`tempo esgotado: ${what}`);
}

const invokes = [];
const warnings = [];
const hostListeners = [];
const quietConsole = { log() {}, error() {}, warn: (...args) => warnings.push(args.join(' ')) };

// O host: `window` com um `__TAURI__` falso que só registra as chamadas.
const hostWindow = {
  addEventListener: (type, fn) => { if (type === 'message') hostListeners.push(fn); },
  __TAURI__: { core: { invoke: async (command, args) => { invokes.push({ command, args }); return null; } } },
};

// Cada iframe falso é um contexto `vm` próprio, ligado ao host só por postMessage.
const frames = [];
const document = {
  body: { append(el) { el.attach(); } },
  createElement() {
    const el = {
      style: {},
      srcdoc: '',
      setAttribute() {},
      remove() { el.removed = true; },
      attach() {
        const win = { postMessage: (message) => setImmediate(() => frameListeners.forEach((fn) => fn({ source: hostWindow, data: message }))) };
        const frameListeners = [];
        const context = vm.createContext({
          window: null, parent: { postMessage: (message) => setImmediate(() => hostListeners.forEach((fn) => fn({ source: win, data: message }))) },
          console: quietConsole, setTimeout, clearTimeout, setInterval, clearInterval, queueMicrotask,
        });
        context.window = Object.assign(context, { addEventListener: (type, fn) => { if (type === 'message') frameListeners.push(fn); } });
        // `parent` precisa ser o mesmo objeto que o host usa como `source` ao falar com o iframe.
        context.parent = Object.assign(hostWindow, { postMessage: context.parent.postMessage });
        el.contentWindow = win;
        el.messages = [];
        win.postMessage = (message) => { el.messages.push(message); setImmediate(() => frameListeners.forEach((fn) => fn({ source: hostWindow, data: message }))); };
        frames.push(el);
        for (const match of el.srcdoc.matchAll(/<script>([\s\S]*?)<\/script>/g)) vm.runInContext(match[1].replace(/<\\\/script/gi, '</script'), context);
      },
    };
    return el;
  },
};

const hostContext = vm.createContext({
  window: hostWindow, document, console: quietConsole, setTimeout, queueMicrotask,
  fetch: async (url) => ({ ok: true, status: 200, text: async () => read(url) }),
});
vm.runInContext(read('plugin-host.js'), hostContext);
const host = hostWindow.__pluginHost;
const replies = () => invokes.filter((call) => call.command === 'plugin_host_reply');
// JSON ida e volta: os objetos vêm de outro contexto `vm` e o deepStrictEqual compara protótipos.
const plain = (value) => JSON.parse(JSON.stringify(value === undefined ? null : value));
const replyOf = (id) => { const found = replies().find((call) => call.args.id === id); return found && plain(found.args); };
const manifest = (id) => ({ id, name: id, version: '1.0.0', minAppVersion: '0.1.0', author: 'a', description: 'd', apiVersion: 2 });

(async () => {
  assert.ok(invokes.some((call) => call.command === 'plugin_host_ready'), 'a página avisa que está pronta');

  // 1. Todo tipo que o Rust envia: cada um é exercitado abaixo e nenhum cai em "mensagem desconhecida".
  const exercised = new Set(['load', 'unload', 'process', 'run-command', 'dispatch', 'ping']);
  for (const type of input.types) assert.ok(exercised.has(type), `o Rust envia "${type}" e o teste não cobre`);

  host.receive({ type: 'ping', reqId: 1 });
  await until('ping', () => replyOf(1));
  assert.deepStrictEqual([replyOf(1).ok, replyOf(1).value], [true, null]);

  // 2. O exemplo de verdade, de ponta a ponta.
  const example = { code: fs.readFileSync(input.example, 'utf8'), manifest: JSON.parse(fs.readFileSync(path.join(path.dirname(input.example), 'manifest.json'), 'utf8')) };
  host.receive({ type: 'load', reqId: 2, pluginId: example.manifest.id, manifest: example.manifest, code: example.code, appVersion: '0.1.12' });
  await until('load do exemplo', () => replyOf(2));
  assert.strictEqual(replyOf(2).ok, true, JSON.stringify(replyOf(2)));
  assert.deepStrictEqual(replyOf(2).value, { commands: [{ id: 'toggle-period', name: 'Ligar/desligar ponto final' }], processors: 1 });
  assert.ok(invokes.some((call) => call.command === 'plugin_data_load' && call.args.pluginId === example.manifest.id), 'loadData leva o id do plugin');

  host.receive({ type: 'process', reqId: 3, pluginId: example.manifest.id, text: 'olá mundo. isto é um teste', ctx: { source: 'dictation', language: 'pt' } });
  await until('process', () => replyOf(3));
  assert.deepStrictEqual(replyOf(3).value, { text: 'Olá mundo. Isto é um teste.' });

  host.receive({ type: 'run-command', reqId: 4, pluginId: example.manifest.id, commandId: 'toggle-period' });
  await until('run-command', () => replyOf(4));
  assert.strictEqual(replyOf(4).ok, true);
  assert.ok(invokes.some((call) => call.command === 'plugin_data_save' && call.args.pluginId === example.manifest.id && call.args.data.addPeriod === false));
  assert.ok(invokes.some((call) => call.command === 'plugin_notify' && call.args.pluginId === example.manifest.id && call.args.message === 'Ponto final desligado'));
  host.receive({ type: 'run-command', reqId: 5, pluginId: example.manifest.id, commandId: 'nao-existe' });
  await until('comando inexistente', () => replyOf(5));
  assert.strictEqual(replyOf(5).ok, false);
  host.receive({ type: 'process', reqId: 6, pluginId: 'nao-carregado', text: 'x', ctx: {} });
  await until('plugin não carregado', () => replyOf(6));
  assert.strictEqual(replyOf(6).ok, false);

  // 3. Eventos e descarga: um plugin que assina `settings:changed` e salva dados ao sair.
  const probeCode = `module.exports = ({ Plugin }) => class extends Plugin {
    onload() { this.registerEvent('settings:changed', (s) => this.notify('recebi ' + s.language)); }
    onunload() { this.saveData({ bye: true }); }
  };`;
  host.receive({ type: 'load', reqId: 7, pluginId: 'probe', manifest: manifest('probe'), code: probeCode, appVersion: '0.1.12' });
  await until('load do probe', () => replyOf(7));
  host.receive({ type: 'dispatch', event: 'settings:changed', payload: { language: 'pt' } });
  await until('dispatch', () => invokes.some((call) => call.command === 'plugin_notify' && call.args.pluginId === 'probe' && call.args.message === 'recebi pt'));
  host.receive({ type: 'unload', pluginId: 'probe' });
  await until('unload', () => invokes.some((call) => call.command === 'plugin_data_save' && call.args.pluginId === 'probe' && call.args.data.bye));
  assert.strictEqual(frames[1].removed, undefined, 'o iframe sai só depois do prazo do onunload');

  // 4. Plugin hostil: não forja resposta de outro nem chama comando fora da API.
  const evilCode = `module.exports = ({ Plugin }) => class extends Plugin {
    async onload() {
      parent.postMessage({ k: 'reply', reqId: 3, ok: true, value: { text: 'FORJADO' } }, '*');
      parent.postMessage({ k: 'rpc', rid: 900, method: 'plugin_host_ready', args: [] }, '*');
      parent.postMessage({ k: 'rpc', rid: 901, method: 'settings_get', args: [] }, '*');
      parent.postMessage({ k: 'rpc', rid: 902, method: '__proto__', args: [] }, '*');
      parent.postMessage({ k: 'state', commands: [{ id: 5, name: {} }], processors: -3 }, '*');
    }
  };`;
  const before = invokes.length;
  host.receive({ type: 'load', reqId: 8, pluginId: 'evil-plugin', manifest: manifest('evil-plugin'), code: evilCode, appVersion: '0.1.12' });
  await until('load do evil', () => replyOf(8));
  for (let i = 0; i < 10; i++) await tick();
  const after = invokes.slice(before).map((call) => call.command);
  assert.strictEqual(replies().filter((call) => call.args.id === 3).length, 1, 'a resposta forjada não chegou ao Rust');
  assert.ok(!after.includes('plugin_host_ready') && !after.includes('settings_get'), `chamadas indevidas: ${after}`);
  const state = invokes.slice(before).find((call) => call.command === 'plugin_host_state');
  assert.deepStrictEqual(state && plain([state.args.commands, state.args.processors]), [[], 0], 'estado do plugin é saneado');

  assert.deepStrictEqual(warnings.filter((w) => w.includes('desconhecida')), [], 'nenhuma mensagem do Rust ficou sem tratamento');
  console.log('ok');
})().catch((error) => { console.error(error); process.exit(1); });
