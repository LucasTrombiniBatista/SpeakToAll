# Desenvolvimento

## Rodar

```bash
npm install     # Electron, uiohook-napi, opencc-js
npm start       # electron .
```

O hook de teclado (`uiohook-napi`) vem pré-compilado; não precisa de compilador C++.

## App Tauri (migração em andamento)

A versão em Tauri 2 (Rust) cresce em `src-tauri/`, ao lado do Electron, que continua sendo o app lançado. O plano e o estado de cada fase estão em [migracao-tauri.md](migracao-tauri.md).

```bash
cd src-tauri
SPEAKTOALL_DATA_DIR=/caminho/temporario cargo run   # abre a janela principal
cargo run -- --hidden                               # começa só na bandeja
cargo test                                          # inclui a paridade de config com o config.js (precisa do Node)
cargo clippy --all-targets -- -D warnings
```

- **Pasta de dados:** `%APPDATA%\speaktoall`, a mesma do Electron. Use `SPEAKTOALL_DATA_DIR` para não mexer nas configurações reais, principalmente com o Electron aberto.
- **Ponte:** `src/renderer/common/wp-tauri.js` cria o mesmo `window.wp` do preload, só quando `window.__TAURI__` existe. Canal `notes:get` → comando `notes_get`. O que ainda não foi migrado rejeita com "Não implementado na Fase N".
- **Barra de título:** sem `titleBarOverlay` no Tauri; os botões minimizar/maximizar/fechar são HTML e só aparecem com a classe `tauri` no `<html>`. F11 alterna a tela cheia e Esc sai dela.
- **Paridade no CI:** com `CI` ou `SPEAKTOALL_REQUIRE_NODE` definido, os testes de paridade falham se o Node não rodar.
- **Diferença intencional:** no Tauri, sair da tela cheia pelo F11/Esc grava `windowMode: 'windowed'`; no Electron o F11 não muda a preferência.

## Só a interface (sem Electron)

Abra `src/renderer/main/index.html` no navegador. Sem preload, `wp-mock.js` cria um `window.wp` falso com notas de exemplo e download/transcrição/chat simulados.

Overlay isolado: `src/renderer/overlay/overlay.html?preview=recording` (também `transcribing`, `done`). Segurar Espaço grava do microfone de verdade.

Dentro do app: **Configurações → Pré-visualizar overlay**.

## Testar partes do backend

Módulos sem Electron rodam em Node puro:

```bash
# instalar motor + modelo na pasta do app e subir o servidor
node -e "
const engine=require('./src/main/engine');
engine.init({dataDir: process.env.APPDATA+'/speaktoall'});
engine.install({model:'base'}, p=>console.log(p))
  .then(()=>engine.start({model:'base', language:'pt'}))
  .then(s=>{console.log(s); engine.stop();});
"
```

Gerar um WAV de teste com a voz do Windows (PowerShell):

```powershell
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
$s.SelectVoice('Microsoft Maria Desktop')
$f = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000, 'Sixteen', 'Mono')
$s.SetOutputToWaveFile("$PWD\teste.wav", $f); $s.Speak('Olá, isto é um teste.'); $s.Dispose()
```

Testar o servidor direto:

```bash
curl 127.0.0.1:<porta>/inference -F file=@teste.wav -F response_format=json
```

O injetor pode ser testado sozinho: `powershell -File src/main/injector.ps1`, digite `PING` (→ `OK`) e `SIZE` (→ `OK 40`).

### Teste de ponta a ponta realizado

Com o modelo `base` em CPU (i7-1185G7), um WAV de 9 s gerado por TTS foi transcrito em **~1,7 s** e injetado corretamente nos modos `paste` e `type`; a nota foi salva em `%APPDATA%\speaktoall\notes`. Erros de nomes próprios (ex.: "SpeakToAll") melhoram colocando a palavra no **prompt inicial** ou usando um modelo maior.

### Testar a integração com o Obsidian

`src/main/integrations/obsidian.js` roda em Node puro:

```bash
mkdir -p /tmp/vault/.obsidian
node -e "
const o=require('./src/main/integrations/obsidian');
console.log(o.scanVault('/tmp/vault'));
console.log(o.writeNote('/tmp/vault',{title:'Teste',folder:'Ideias',tags:['ideia'],body:'texto'},{createdAt:Date.now()}));
"
```

Para testar a interface no Electron enquanto outra instância do app está aberta, use outra pasta de dados (o bloqueio de instância única vale por pasta): `npx electron . --user-data-dir=<pasta-temporária>`.

## Armadilhas conhecidas

- **Overlay precisa de `focusable:false`** e `showInactive()`, senão o foco sai do app de destino e o Ctrl+V cai no lugar errado.
- **`SendInput` com struct errada retorna 0 em silêncio** — a union de `INPUT` precisa de `MOUSEINPUT` (40 bytes em x64). Verifique com `SIZE`.
- **O Whisper imita o estilo do prompt** — prompt sem pontuação gera texto sem pontuação.
- **Clipboard**: esperar ~350 ms antes de restaurar, senão o destino cola o conteúdo antigo.
- **Parar o servidor antes de reinstalar** — o Windows trava o `python.exe` e as DLLs em uso (`engine.install` espera o processo sair com `stopAndWait`).
- **Não declarar `const wp`** nos scripts do renderer: colide com o global `window.wp` do contextBridge (por isso `main.js` usa `api`).
- **Elementos com `display:flex` ignoram `hidden`** — `tokens.css` força `[hidden]{display:none!important}`.

## Pendências

- O motor roda só na CPU; o faster-whisper suporta CUDA, mas as bibliotecas da NVIDIA somam ~1 GB ao download.
- Cancelamento de download no meio não testado.
- **Empacotamento**: falta a seção `build` do `electron-builder` (NSIS + portable, `npmRebuild: false`) com `asarUnpack` para `node_modules/uiohook-napi/**` e `src/main/injector.ps1`.
- Integrações: só Obsidian por enquanto; Notion e outros estão planejados (ver [integracoes.md](integracoes.md)).
- O instalador do app não é assinado — o SmartScreen pode pedir "Executar assim mesmo".

## Capturas do README

As imagens e GIFs de `docs/media/` saem dos renderers com o mock (`wp-mock.js`, só dados falsos). Depois de mudar a interface, regenere e versione:

```bash
npx electron scripts/capturar-midia.js   # docs/media/*.png e *.gif
```

## Pílula com fundo preto

Se aparecer um retângulo preto em volta da pílula sobre algum app, confira em `src/main/windows.js` que a janela overlay tem `transparent: true` + `backgroundColor: '#00000000'` e que `showOverlay()` espera o `did-finish-load`. Se persistir só sobre apps com aceleração de GPU, teste rodar com `--disable-direct-composition`.

## Distribuição e atualizações

O instalador é gerado pelo [electron-builder](https://www.electron.build/) (NSIS, instala por usuário em `%LOCALAPPDATA%`, sem pedir admin) e as atualizações vêm do [electron-updater](https://www.electron.build/auto-update), que lê o `latest.yml` do último **GitHub Release** do repositório.

```bash
npm run dist      # gera dist/SpeakToAll Setup <versão>.exe localmente (não publica)
```

**Publicar uma versão** (o CI faz o resto em `.github/workflows/release.yml`):

```bash
npm version patch   # ou minor/major: sobe a versão, cria commit e tag vX.Y.Z
git push --follow-tags
```

A tag dispara o workflow: testes, criação do Release (antes do build, para o electron-builder não criar dois em paralelo), build e upload do instalador + `latest.yml` para o Release, que já sai publicado (`releaseType: "release"`; sem isso o electron-builder cria rascunho, e o app não enxerga rascunhos). Push comum na `main` **não** gera atualização. O repositório precisa ser público para o app ler os Releases.

**No app instalado:** checa no boot e a cada 6 h (desligável em Configurações). Se houver versão nova, baixa em segundo plano e mostra um aviso discreto no app (ou notificação do sistema, com a janela na bandeja); "Reiniciar agora" instala em modo silencioso (sem o assistente do NSIS) e reabre o app, e "Depois" instala ao sair. Também dá para checar pela bandeja ou pelo botão em Configurações. Com `npm start` o updater fica desligado.

Dados do usuário (configurações, notas, motor e modelos) ficam em `%APPDATA%\speaktoall` e sobrevivem às atualizações.

O ícone do instalador, desinstalador e executável é `build/icon.ico`, gerado de `assets/icon.svg` (veja [design-system.md](design-system.md#logo)).

Limitação atual: o instalador não é assinado (o SmartScreen mostra "editor desconhecido" na primeira instalação).

## Runtime do motor (faster-whisper)

O motor é o [faster-whisper](https://github.com/SYSTRAN/faster-whisper) rodando num Python embutido (o porquê está em [arquitetura.md](arquitetura.md#solução-de-problemas-motor)). O `python.exe` oficial é assinado, e o `ctranslate2.dll` é liberado pela reputação do arquivo.

- `src/main/fw/server.py`: servidor local (`/health`, `/inference`) e modo arquivo (`--file`), (segmentos `[hh:mm:ss.mmm --> …]`, `progress = N%` e um JSON no fim).
- `scripts/fw-runtime/build.ps1`: monta `sta-fw-runtime-win64.zip` (~96 MB), com o Python embutido 3.12, as dependências de `scripts/fw-runtime/requirements.txt` (versões **fixas**), o `server.py` e um `VERSION`.
- Publicar: `git tag fw-runtime-vN && git push origin fw-runtime-vN`. O workflow `.github/workflows/fw-runtime.yml` monta o pacote, faz um teste com o modelo `tiny` e cria um **pré-release** (o electron-updater ignora pré-releases). Depois, suba `RUNTIME_VERSION` em `src/main/engine.js`, e o app baixa o pacote novo uma vez.
- Antes de mudar qualquer versão em `requirements.txt`, teste num PC com o Controle Inteligente de Aplicativos ligado: um hash novo pode não ter reputação e ser bloqueado.

```powershell
powershell -File scripts/fw-runtime/build.ps1 -Out dist/fw-runtime   # monta localmente
```

## Testes automatizados

```bash
npm test        # node --test, sem Electron
```

Ficam em `test/`. O `scripts/e2e-notas.js` confere, com o motor real já instalado pelo app, que ditado, importação e reunião terminam numa nota salva (`node scripts/e2e-notas.js <arquivo.wav>`; usa uma pasta temporária e não altera os arquivos do app). O `uiohook-napi` é substituído por um stub em `test/hotkeys.test.js`. Bons próximos alvos: `engine.cleanTranscript`/`postProcess`, `config` (com pasta temporária), `notes.srtTime`, `dictation` com fakes.

## Desempenho da transcrição

- **Velocidade** (Configurações → Motor): *Rápido* (greedy, padrão) ou *Preciso* (beam search 5, de 3 a 5x mais lento na CPU).
- **Threads**: o motor usa os núcleos físicos (`os.cpus().length / 2`, máximo 8). Valores maiores salvos em `settings.json` são limitados, porque o hyperthreading deixa o whisper mais lento.
- **Modelo**: o `small` é o recomendado (rápido na CPU); o `large-v3-turbo` é mais preciso, mas leva quase o tempo do próprio áudio na CPU.
- **Palavras cortadas**: os segmentos são juntados com o texto cru do whisper (`engine.joinSegments`), para não aparecer "be m" no lugar de "bem".
