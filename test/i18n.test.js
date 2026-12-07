const test = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const path = require('path');

const ROOT = path.join(__dirname, '..');
const read = (p) => fs.readFileSync(path.join(ROOT, p), 'utf8');
const pt = JSON.parse(read('src/common/locales/pt-BR.json'));
const en = JSON.parse(read('src/common/locales/en.json'));
const vars = (s) => (s.match(/\{\w+\}/g) || []).sort().join();

test('pt-BR e en têm as mesmas chaves e variáveis', () => {
  assert.deepStrictEqual(Object.keys(en).sort(), Object.keys(pt).sort());
  for (const k of Object.keys(pt)) assert.strictEqual(vars(en[k]), vars(pt[k]), k);
});

test('toda chave usada na interface existe no dicionário', () => {
  const html = read('src/renderer/main/index.html');
  const used = [...html.matchAll(/data-i18n(?:-html|-placeholder|-title|-aria)?="([^"]+)"/g)].map((m) => m[1]);
  const js = ['src/renderer/main/main.js', 'src/renderer/overlay/overlay.js']
    .flatMap((f) => [...read(f).matchAll(/\bt\('([\w.-]+)'/g)].map((m) => m[1]));
  // O backend em Rust (bandeja, overlay, ditado...) pede as chaves (fora dos módulos de teste) por `.t("chave")` e `.t_vars("chave", ...)`.
  const rs = fs.readdirSync(path.join(ROOT, 'src-tauri/src'), { recursive: true })
    .filter((f) => f.endsWith('.rs'))
    .flatMap((f) => [...read(path.join('src-tauri/src', f)).split('#[cfg(test)]')[0].matchAll(/\.t(?:_vars)?\("([a-z][\w-]*\.[\w.-]+)"/g)].map((m) => m[1]));
  assert.ok(rs.length > 0, 'nenhuma chave encontrada nas fontes Rust');
  for (const k of [...used, ...js, ...rs]) assert.ok(k in pt, `chave ausente: ${k}`);
});
