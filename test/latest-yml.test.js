const test = require('node:test');
const assert = require('node:assert');
const crypto = require('crypto');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { execFileSync } = require('child_process');
const { latestYml } = require('../scripts/gerar-latest-yml');

const SCRIPT = path.join(__dirname, '..', 'scripts', 'gerar-latest-yml.js');
const tmp = () => fs.mkdtempSync(path.join(os.tmpdir(), 'sta-latest-'));

// Interpretação mínima do YAML do electron-builder (só o que o arquivo usa).
function parse(yml) {
  const out = { files: [] };
  let item = null;
  for (const line of yml.split('\n')) {
    let m;
    if ((m = line.match(/^(\w+): ?(.*)$/)) && m[2] !== '') out[m[1]] = m[2].replace(/^'|'$/g, '');
    else if (line === 'files:') continue;
    else if ((m = line.match(/^  - (\w+): (.*)$/))) { item = { [m[1]]: m[2] }; out.files.push(item); }
    else if ((m = line.match(/^    (\w+): (.*)$/))) item[m[1]] = m[2];
  }
  return out;
}

test('latest.yml traz sha512 (base64) e tamanho do instalador e o formato do electron-builder', () => {
  const dir = tmp();
  const setup = path.join(dir, 'SpeakToAll_0.2.0_x64-setup.exe');
  const bytes = crypto.randomBytes(3 * 1024 * 1024 + 17); // maior que o bloco de leitura
  fs.writeFileSync(setup, bytes);
  const yml = latestYml({ setupPath: setup, version: '0.2.0', releaseDate: '2026-12-07T00:00:00.000Z' });
  const info = parse(yml);
  const sha = crypto.createHash('sha512').update(bytes).digest('base64');
  assert.strictEqual(info.version, '0.2.0');
  assert.strictEqual(info.path, 'SpeakToAll_0.2.0_x64-setup.exe');
  assert.strictEqual(info.sha512, sha);
  assert.strictEqual(info.releaseDate, '2026-12-07T00:00:00.000Z');
  assert.deepStrictEqual(info.files, [{ url: 'SpeakToAll_0.2.0_x64-setup.exe', sha512: sha, size: String(bytes.length) }]);
  assert.ok(yml.endsWith('\n'));
});

test('a linha de comando escreve o arquivo e usa a versão do tauri.conf.json por padrão', () => {
  const dir = tmp();
  const setup = path.join(dir, 'SpeakToAll_0.2.0_x64-setup.exe');
  fs.writeFileSync(setup, 'x');
  const out = path.join(dir, 'latest.yml');
  execFileSync(process.execPath, [SCRIPT, setup, out]);
  const conf = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'src-tauri', 'tauri.conf.json'), 'utf8'));
  assert.strictEqual(parse(fs.readFileSync(out, 'utf8')).version, conf.version);
});

test('recusa nome com espaço, arquivo que não é .exe e versão inválida', () => {
  const dir = tmp();
  const bom = path.join(dir, 'a b.exe');
  const dll = path.join(dir, 'a.dll');
  const exe = path.join(dir, 'a.exe');
  for (const f of [bom, dll, exe]) fs.writeFileSync(f, 'x');
  assert.throws(() => latestYml({ setupPath: bom, version: '0.2.0' }), /nome de instalador/);
  assert.throws(() => latestYml({ setupPath: dll, version: '0.2.0' }), /nome de instalador/);
  assert.throws(() => latestYml({ setupPath: exe, version: 'v0.2' }), /versão inválida/);
});
