// Gera o `latest.yml` no formato do electron-builder para o Release do app Tauri.
//
// Por quê: os clientes 0.1.x (Electron) atualizam com o `electron-updater`, que lê o `latest.yml` do
// último Release do GitHub e baixa o instalador apontado nele. Anexando este arquivo ao Release 0.2.x,
// quem está no Electron recebe o instalador NSIS do Tauri como se fosse uma atualização comum, e o
// gancho `build/installer-hooks.nsh` remove a instalação antiga (ver docs/migracao-tauri.md, D7).
//
// Uso: node scripts/gerar-latest-yml.js <setup.exe> [saida=latest.yml] [versao]
//   A versão padrão é a do src-tauri/tauri.conf.json. O `url` é só o nome do arquivo: o electron-updater
//   o resolve em releases/download/<tag>/<nome>.
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');

// sha512 em base64 (é o que o electron-updater compara) e tamanho em bytes, lidos do arquivo.
function digest(file) {
  const hash = crypto.createHash('sha512');
  let size = 0;
  const fd = fs.openSync(file, 'r');
  try {
    const buf = Buffer.allocUnsafe(1 << 20);
    for (let n; (n = fs.readSync(fd, buf, 0, buf.length, null)) > 0;) { hash.update(buf.subarray(0, n)); size += n; }
  } finally { fs.closeSync(fd); }
  return { sha512: hash.digest('base64'), size };
}

function latestYml({ setupPath, version, releaseDate = new Date().toISOString() }) {
  const name = path.basename(setupPath);
  // O electron-updater troca espaços por "-" ao montar a URL; um nome com espaço nunca seria achado.
  if (/\s/.test(name) || !/\.exe$/i.test(name)) throw new Error(`nome de instalador inválido: ${name}`);
  if (!/^\d+\.\d+\.\d+([-+][\w.-]+)?$/.test(version)) throw new Error(`versão inválida: ${version}`);
  const { sha512, size } = digest(setupPath);
  return [
    `version: ${version}`,
    'files:',
    `  - url: ${name}`,
    `    sha512: ${sha512}`,
    `    size: ${size}`,
    `path: ${name}`,
    `sha512: ${sha512}`,
    `releaseDate: '${releaseDate}'`,
    '',
  ].join('\n');
}

function main(argv) {
  const [setupPath, out = 'latest.yml', versionArg] = argv;
  if (!setupPath) {
    console.error('uso: node scripts/gerar-latest-yml.js <setup.exe> [saida=latest.yml] [versao]');
    return 2;
  }
  const version = versionArg || require('../src-tauri/tauri.conf.json').version;
  fs.writeFileSync(out, latestYml({ setupPath, version }));
  console.log(`${out} (${version}, ${path.basename(setupPath)})`);
  return 0;
}

module.exports = { latestYml, digest };
if (require.main === module) process.exit(main(process.argv.slice(2)));
