# Plano de migração: Electron → Tauri 2 (Rust)

> **Status:** migração concluída no código (Fases 0 a 7, versão 0.2.0): o Electron foi removido do repositório. Falta validar a ponte de atualização com uma instalação real da 0.1.12 e a assinatura Authenticode (ver Fase 7). Este documento agora é o histórico e a justificativa das decisões; a descrição atual do app está em [arquitetura.md](arquitetura.md) e [modulos.md](modulos.md). As seções abaixo (inclusive a tabela "Electron hoje") descrevem o ponto de partida, e os caminhos `src/main`, `src/preload` e o `wp-mock` do Electron citados nelas já não existem (o JS de referência ficou em `test/reference/`).

## 1. Objetivo

Trocar a casca Electron (Node + Chromium embutido) por **Tauri 2**: backend em Rust e interface no **WebView2**, que já vem no Windows 10/11. O resultado precisa fazer **tudo o que a versão 0.1.12 faz**, com a mesma experiência para o usuário e os mesmos dados em disco.

### O que ganhamos

| | Electron hoje | Tauri (estimativa) |
|---|---|---|
| Instalador | ~90 MB (Chromium + Node) | ~1,2 MB medido no PoC |
| App instalado | ~250 MB | ~15–25 MB |
| RAM da casca (sem o motor) | ~457 MB medidos na 0.1.12 | ~170–190 MB na bandeja, ~220–280 MB com a janela aberta (+~40 MB com a webview de plugins) |
| Injeção de texto | PowerShell persistente + `injector.ps1` | `SendInput` direto em Rust, sem processo extra |
| Hook de teclado | `uiohook-napi` (módulo nativo, rebuild a cada Electron) | Win32 `WH_KEYBOARD_LL` direto |

### O que **não** muda

- **O WebView2 não compartilha RAM com o Edge.** Ele divide só o disco; cada app sobe os próprios processos. O ganho de RAM da casca fica em 40–60%, não de 4–5 vezes.
- **A RAM do modelo continua igual.** O faster-whisper (Python + CTranslate2) com o modelo `small` carregado usa algumas centenas de MB, e é ele que domina o consumo de memória durante o uso. A migração deixa a *casca* leve. O motor continua sendo o que é.
- Formato das notas, `settings.json`, pastas em `%APPDATA%\speaktoall\`, integração com o Obsidian, catálogo de plugins.
- HTML/CSS da interface (design system, `tokens.css`, telas). A interface continua em HTML/CSS/JS puro.

### Não objetivos

- Trocar o motor de transcrição (ver [decisão D2](#d2-motor-continua-python--faster-whisper)).
- Reescrever a interface num framework (React, Svelte etc.). Pode ser feito depois, separado.
- Suporte a macOS/Linux. O Tauri facilita, mas hotkeys, injeção e áudio de sistema são específicos do Windows e ficam fora deste plano.

## 2. Inventário: o que existe hoje e para onde vai

Tamanho atual: ~4.400 linhas de JS no app (`src/main` ~2.300, renderer ~1.700) + `server.py` (153).

| Módulo atual | Linhas | Destino no Tauri | Dificuldade |
|---|---|---|---|
| `main.js` (bootstrap, ~45 handlers IPC) | 291 | `src-tauri/src/lib.rs` + `commands/*.rs` (`#[tauri::command]`) | Média (volume) |
| `windows.js` (janela principal + overlay) | 151 | `windows.rs` + `tauri.conf.json` | **Alta** (overlay sem foco) |
| `config.js` | 85 | `config.rs` (serde, gravação atômica) | Baixa |
| `engine.js` (download, sidecar Python, HTTP) | 396 | `engine/` (reqwest, `std::process`, zip) | Média |
| `hotkeys.js` (uiohook-napi) | 244 | `hotkeys.rs` (`SetWindowsHookExW` numa thread própria) | Média |
| `injector.js` + `injector.ps1` | 120 + ps1 | `injector.rs` (crate `windows`: `SendInput`, clipboard Win32) | Média |
| `dictation.js` | 95 | `dictation.rs` (máquina de estados) | Baixa |
| `notes.js` | 122 | `notes.rs` | Baixa |
| `jobs.js` | 118 | `jobs.rs` (fila serial com tokio) | Baixa |
| `ai.js` (OpenAI-compatível, SSE) | 182 | `ai.rs` (reqwest + stream SSE) | Média |
| `integrations/obsidian.js` | 122 | `integrations/obsidian.rs` | Baixa |
| `tray.js` | 64 | `tray.rs` (API de tray nativa do Tauri 2) | Baixa |
| `updater.js` (electron-updater) | 95 | `tauri-plugin-updater` | Média (transição) |
| `i18n.js` | 25 | `i18n.rs` (lê os mesmos JSON) | Baixa |
| `plugins/*` (plugins em Node) | 454 | **Host de plugins num webview oculto** | **Alta** (quebra de API) |
| `preload/*` + `wp-mock.js` | — | `wp-tauri.js` (mesma interface `window.wp`) | Baixa |
| `renderer/common/audio.js` + worklet | 195 | Captura de áudio vai para Rust (`audio.rs`) | **Alta** |
| `renderer/main/*`, `overlay/*` | ~1.250 | Mantidos, só trocam a ponte | Baixa |
| `fw/server.py` | 153 | Sem mudança | — |

## 3. Arquitetura alvo

```
┌──────────────────────────── Processo Tauri (Rust, tokio) ────────────────────────────┐
│                                                                                       │
│  hotkeys.rs ──(WH_KEYBOARD_LL, thread dedicada)──► idle / held / locked               │
│       ▼                                                                               │
│  dictation.rs  idle → recording → transcribing → idle                                 │
│       │                                                                               │
│  audio.rs ── cpal/WASAPI: microfone (16 kHz mono) + loopback do sistema (reunião)     │
│       │  níveis RMS ──emit──► overlay (barras)                                         │
│       ▼                                                                               │
│  engine.rs ── POST /inference ──► python server.py (inalterado)                        │
│       ▼                                                                               │
│  text.rs  cleanTranscript + postProcess (OpenCC) ──► plugin host (webview oculto)       │
│       ▼                                                                               │
│  injector.rs ── SendInput + clipboard Win32 (sem PowerShell)                           │
│       ▼                                                                               │
│  notes.rs · jobs.rs · ai.rs · obsidian.rs · config.rs · i18n.rs · tray.rs              │
└───────────────────────────────────────────────────────────────────────────────────────┘
        ▲ invoke / emit (window.wp → wp-tauri.js)
┌─ Webview principal ─┐  ┌─ Webview overlay ─┐  ┌─ Webview "plugins" (oculto) ─┐
│ mesmo HTML/CSS/JS    │  │ só exibe a pílula │  │ roda o main.js dos plugins    │
└──────────────────────┘  └───────────────────┘  └───────────────────────────────┘
```

Estrutura de pastas proposta:

```
src-tauri/
  Cargo.toml
  tauri.conf.json
  capabilities/          # permissões por janela (main, overlay, plugins)
  src/
    main.rs  lib.rs  state.rs  error.rs
    commands/            # um arquivo por domínio: settings, engine, notes, ai, obsidian, plugins, update...
    config.rs  i18n.rs  notes.rs  jobs.rs  dictation.rs  text.rs
    engine/  (mod.rs, download.rs, server.rs, hardware.rs)
    audio/   (mic.rs, loopback.rs, wav.rs, trim.rs)
    hotkeys.rs  injector.rs  tray.rs  windows.rs  updater.rs
    integrations/obsidian.rs
    plugins/ (host.rs, store.rs, manifest.rs)
src/                     # front-end atual (renderer), servido como frontendDist
  common/wp-tauri.js     # substitui os preloads
  common/locales/*.json  # continuam aqui, lidos pelo Rust e pela UI
  fw/server.py           # empacotado como resource
```

## 4. Decisões de arquitetura

### D1. Interface: manter o HTML/CSS/JS e trocar só a ponte

A UI conversa com o backend só por `window.wp` (ver [ipc.md](ipc.md)), e o `wp-mock.js` prova que dá para trocar a implementação sem mexer nas telas. Vamos criar `src/common/wp-tauri.js`, que expõe **a mesma interface** usando `invoke` e `listen` de `@tauri-apps/api`:

```js
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
window.wp = {
  getSettings: () => invoke('settings_get'),
  setSettings: (patch) => invoke('settings_set', { patch }),
  // ... um por canal de ipc.md
  on: (event, cb) => { const p = listen(event, (e) => cb(e.payload)); return () => p.then((un) => un()); },
};
```

Convenção: o canal `notes:get` vira o comando `notes_get`. Os eventos mantêm o mesmo nome (`notes:changed`, `jobs:update`...).

Usar `withGlobalTauri: true` dispensa bundler. Se depois quisermos `import`, adicionamos Vite. Não é necessário para a migração.

### D2. Motor continua Python + faster-whisper

Tentação óbvia: usar `whisper-rs` (whisper.cpp) ou `ct2rs` (CTranslate2 em Rust) e eliminar o Python. **Não faremos isso nesta migração.** A 0.1.12 trocou o whisper.cpp pelo faster-whisper justamente porque o **Controle Inteligente de Aplicativos** do Windows 11 bloqueia executáveis e DLLs sem assinatura e sem reputação. O `python.exe` da PSF é assinado e o `ctranslate2.dll` já tem reputação. Embutir o motor no binário Rust nos colocaria de volta no problema.

`engine.rs` só reimplementa o que `engine.js` faz: baixar o runtime e o modelo, subir `server.py` numa porta livre, `POST /inference`, ler o stdout no modo `--file`. O protocolo com o Python não muda.

### D3. Captura de áudio vai para o Rust

Hoje o microfone e o som do sistema são capturados no renderer (`getUserMedia`, `getDisplayMedia` com `audio: 'loopback'`, AudioWorklet). No WebView2 isso não se sustenta:

- `getDisplayMedia` com loopback de áudio do sistema é um recurso do **Electron** (`setDisplayMediaRequestHandler`). O WebView2 mostra o seletor de tela do Edge e não entrega o áudio do sistema do mesmo jeito. **A gravação de reunião quebraria.**
- O overlay **não pode ter foco**, e mesmo assim teria que abrir o microfone. No WebView2 isso também dispara um prompt de permissão, que exige tratar `PermissionRequested` via `ICoreWebView2`.

Decisão: `audio.rs` usa **cpal** (WASAPI) para o microfone e **WASAPI loopback** para o som do sistema (crate `wasapi`, ou cpal com o dispositivo de saída em modo loopback). Ele reamostra para 16 kHz mono (`rubato`), corta o silêncio das pontas e gera o WAV (`hound`). O overlay passa a só **exibir**: recebe os níveis RMS por evento e desenha as barras.

Regras do `audio.js` atual que precisam ser portadas com fidelidade:
- escolher o dispositivo exato pelo id salvo e cair no padrão se ele sumiu;
- detectar ~700 ms de zeros e reabrir o dispositivo uma vez; depois disso, "Microfone sem sinal";
- corte de silêncio com folga de ~250 ms;
- sempre devolver um WAV (mesmo vazio) no `stop`, para o ditado não ficar preso em `transcribing`;
- reunião: somar mic + loopback, limite de 4 h.

Efeito colateral: os ids de `micDevice` mudam (WASAPI em vez do `deviceId` do Chromium). Na primeira execução, migrar pelo **nome** do dispositivo e, se não achar, usar o padrão.

**Importação de arquivos**: hoje `decodeAudioData` + `OfflineAudioContext` no renderer. Duas opções: (a) manter no webview (o WebView2 tem Web Audio) e mandar o WAV por `invoke` com payload binário; (b) decodificar em Rust com **symphonia**. Recomendado (b): evita trafegar áudios de horas pela ponte IPC e trata os formatos de forma consistente.

### D4. Overlay sem foco

Requisito: aparecer **sem roubar o foco** do app onde o texto vai entrar. Senão, o Ctrl+V cai no lugar errado. Isso exige transparência, ficar sempre no topo, ficar fora da barra de tarefas e não ser ativável.

- `tauri.conf.json`: `transparent: true`, `decorations: false`, `alwaysOnTop: true`, `skipTaskbar: true`, `focus: false`, `shadow: false`.
- Isso não garante "não ativável". Em Rust, pegar o `HWND` (`window.hwnd()`) e aplicar `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` com `SetWindowLongPtrW`, e mostrar com `ShowWindow(hwnd, SW_SHOWNOACTIVATE)` em vez de `window.show()`.
- Ignorar cliques: `set_ignore_cursor_events(true)`.
- Posicionar embaixo, no centro do monitor do cursor (`GetCursorPos` + `MonitorFromPoint`).
- **Protótipo obrigatório na Fase 0**, testado com Bloco de Notas, navegador, Discord e VS Code.

### D5. Plugins: host em webview oculto

Hoje um plugin é um `main.js` CommonJS que roda **no processo Node** com acesso total. No Tauri não existe Node. Opções:

| Opção | Prós | Contras |
|---|---|---|
| **A. Webview oculto "plugins"** (recomendada) | JS de verdade, `fetch`, timers, async, isolado do backend, permissões aplicáveis pela capability da janela | Plugins que usam `require('fs')` etc. quebram |
| B. Motor JS embutido (`rquickjs`/`boa`) | Leve, sem janela | Sem `fetch`/timers nativos, API reimplementada à mão |
| C. Node como sidecar | Compatibilidade total | Volta o Node (~70 MB) e o problema de reputação do executável; contradiz o objetivo |

Com a opção A, o webview `plugins` carrega `plugin-host.html`. Ele lê o `main.js` de cada plugin ativo (o Rust entrega o código por comando), avalia com um shim de `module.exports` e chama a factory `({ Plugin }) => class ...`. A classe `Plugin` (`plugin.js`) é portada quase sem mudanças para esse webview:
- `addTextProcessor`: o Rust chama `invoke` no host, ou emite um evento e espera a resposta com id e timeout de 2 s. Se der timeout, o texto segue sem alteração, que é o mesmo comportamento de erro de hoje.
- `loadData`/`saveData`, `notes.*`, `getSettings`, `notify` → comandos Rust.
- `registerEvent` → eventos emitidos pelo Rust só para a janela `plugins`.

**Quebra de compatibilidade:** plugins que usam módulos do Node param de funcionar. A capability da janela `plugins` deve liberar só os comandos da API de plugins. Na prática, isso implementa o "sandbox com permissões aplicadas" que já estava nos próximos passos de [plugins.md](plugins.md). Ações:
- subir a API para `apiVersion: 2` no manifest; plugins sem `apiVersion: 2` aparecem como "precisa de atualização";
- portar o exemplo `examples/plugins/maiuscula-inicial`;
- documentar a mudança em `plugins.md`.

### D6. Pasta de dados idêntica

O Tauri usa por padrão `%APPDATA%\<identifier>`, ou seja, `com.lucastrombini.speaktoall`. Isso **perderia as notas** de quem atualizar. Resolver com um `data_dir()` próprio que retorna `%APPDATA%\speaktoall` (via `dirs::config_dir()`), usado por todos os módulos. Nada de `app.path().app_data_dir()`.

### D7. Atualização e transição do Electron

- Novo updater: `tauri-plugin-updater` com `latest.json` nos GitHub Releases. Ele exige um par de chaves de assinatura de atualização (minisign). **Isso não substitui a assinatura Authenticode**, que continua no roadmap. A chave privada vai para um secret do repositório.
- **Ponte de transição:** a última versão Electron (ex.: `0.1.x`) recebe a primeira versão Tauri (`0.2.0`) pelo `electron-updater`, que baixa e roda o **instalador NSIS do Tauri**. O instalador Tauri precisa:
  1. desinstalar o app Electron (o NSIS antigo é per-user, `oneClick:false`; chamar o `Uninstall SpeakToAll.exe /S` dele com hook NSIS `NSIS_HOOK_PREINSTALL`),
  2. **preservar** `%APPDATA%\speaktoall` (o Electron já usa `deleteAppDataOnUninstall: false`),
  3. manter o mesmo nome de atalho e a entrada de início com o Windows.
- Testar a transição com uma instalação real da 0.1.12 com notas, modelo baixado e plugin instalado.

### D8. Smart App Control (risco principal)

O `SpeakToAll.exe` em Rust é um **executável novo, sem assinatura e sem reputação**. Foi exatamente isso que derrubou o `whisper-server.exe`. Hoje o executável do Electron passa porque herda reputação dos binários do Electron. Um exe Rust novo pode ser bloqueado no primeiro uso em máquinas com o Controle Inteligente de Aplicativos ligado.

**Mitigação obrigatória antes de lançar:** assinar o instalador e o exe com certificado Authenticode (item já aberto no roadmap, #22). Opções baratas para open source: **SignPath Foundation** (gratuito para projetos OSS) ou **Azure Trusted Signing**. Validar na Fase 0 rodando um exe Tauri vazio, sem assinatura, numa máquina com SAC ligado. Se ele for bloqueado, a assinatura vira **pré-requisito** da migração.

## 5. Mapa de dependências

| Necessidade | Electron/Node hoje | Tauri/Rust |
|---|---|---|
| Instância única | `requestSingleInstanceLock` | `tauri-plugin-single-instance` |
| Iniciar com o Windows (`--hidden`) | `setLoginItemSettings` | `tauri-plugin-autostart` (args `["--hidden"]`) |
| Bandeja | `Tray` | `tauri::tray::TrayIconBuilder` + `menu` |
| Diálogos salvar/abrir pasta | `dialog` | `tauri-plugin-dialog` |
| Abrir link / `obsidian://` | `shell.openExternal` | `tauri-plugin-opener` |
| Notificações | `Notification` | `tauri-plugin-notification` (hoje são toasts na UI; manter na UI) |
| Auto-update | `electron-updater` | `tauri-plugin-updater` |
| HTTP (downloads, IA, loja) | `fetch` do Node + `net.fetch` | `reqwest` com `rustls-tls-native-roots` (lê as raízes do Windows, resolve o caso de antivírus com inspeção HTTPS) |
| Zip do runtime | — | `zip` |
| Processo Python | `child_process.spawn` | `tokio::process::Command` (`CREATE_NO_WINDOW`) |
| Hook de teclado | `uiohook-napi` | crate `windows` (`SetWindowsHookExW`, `WH_KEYBOARD_LL`) |
| Injeção | PowerShell + `SendInput` | crate `windows` (`SendInput`, `OpenClipboard`, `SetClipboardData`), ou `arboard` para o clipboard |
| Áudio | Web Audio / getUserMedia | `cpal`, `wasapi`, `rubato`, `hound`, `symphonia` |
| OpenCC (chinês) | `opencc-js` | `ferrous-opencc` (Rust puro). **Validar** paridade com `cn`↔`twp`; alternativa: rodar `opencc-js` no webview de plugins |
| Detecção de hardware | `os` + PowerShell/WMI | `sysinfo` + `wmi` (GPU, apenas informativo) |
| Configuração/JSON | `fs` | `serde`, `serde_json`, gravação atômica (`tempfile` + `persist`) |
| Testes | `node --test` | `cargo test` (+ manter o teste de i18n em Node ou portar) |

## 6. Fases

Cada fase termina com o app **rodando de verdade** (ver [desenvolvimento.md](desenvolvimento.md)) e uma PR própria. Até a Fase 7, o Electron continua na `main` e é o que vai para os usuários. O Tauri cresce em paralelo em `src-tauri/`.

### Fase 0: Prova de conceito dos riscos (1 semana)
Nada de migrar telas. Só responder às perguntas que podem matar o plano:
- [ ] Exe Tauri sem assinatura numa máquina com Smart App Control ligado → roda ou é bloqueado? (D8)
- [ ] Overlay transparente que aparece sem roubar o foco, testado com Bloco de Notas, navegador, Discord e VS Code (D4)
- [ ] `WH_KEYBOARD_LL` numa thread Rust detectando acorde de 3 teclas
- [ ] `SendInput` colando "olá ção 你好" no Bloco de Notas
- [ ] cpal gravando o mic escolhido e WASAPI loopback gravando o som do sistema
- [ ] Medir RAM e tamanho do instalador do esqueleto

**Saída:** um parágrafo por item neste documento (seção 10, "Resultados da Fase 0") e decisão de seguir ou não.

### Fase 1: Esqueleto e ponte
- [ ] `src-tauri/` com Tauri 2, `tauri.conf.json`, as duas janelas, capabilities
- [ ] `data_dir()` apontando para `%APPDATA%\speaktoall` (D6)
- [ ] `config.rs` (mesmos `DEFAULTS`, migrações de chaves antigas, evento `settings:changed` só com chaves alteradas)
- [ ] `i18n.rs` lendo `src/common/locales/*.json`
- [ ] `wp-tauri.js` com todos os métodos de [ipc.md](ipc.md); os não implementados retornam erro claro
- [ ] Instância única, bandeja básica (Abrir, Sair), fechar para a bandeja
- **Pronto quando:** a janela principal abre, lê e grava configurações, e troca tema e idioma.

### Fase 2: Notas, jobs, IA e Obsidian (Rust puro, sem Win32)
- [x] `notes.rs` (CRUD, `list` sem segments, exportar `txt`/`md`/`srt` com o diálogo de salvar; formato em disco idêntico, paridade testada contra o `notes.js`)
- [x] `jobs.rs` (fila serial, evento `jobs:update`, WAV por IPC binário, temporários apagados ao sair; o transcritor real chega na Fase 3)
- [x] `ai.rs`: `summarize`, `chat` com SSE em streaming (`ai:chunk`), `categorize`, `listModels`
- [x] `obsidian.rs`: `scanVault`, `writeNote` (nunca sobrescreve, nunca sai da pasta, nem por junction), `buildMarkdown`, `openUri`
- [x] Testes `cargo test` portando `obsidian.test.js` e `ai.test.js`, servidor de IA falso e paridade com o JS via Node
- Pendente: exercitar à mão o seletor de vault, o "Salvar como" e a abertura do `obsidian://`
- **Pronto quando:** abrir, editar, excluir, exportar, resumir, conversar e enviar ao Obsidian funcionam com notas reais da versão Electron.

### Fase 3: Motor
- [x] `engine/download.rs`: runtime `fw-runtime-v1` e modelos do Hugging Face, com progresso (inclusive sem `content-length`), cancelamento, uma instalação por vez e extração atômica (`bin/fw.tmp` → `bin/fw`)
- [x] `engine/server.rs`: porta livre, `server.py` com threads/beam, espera de até 120 s, `transcribe` (`/inference`, timeout de 120 s), `transcribe_file` (`--file` com stdout em streaming); os `python.exe` ficam num Job Object e morrem junto com o app, mesmo se ele for encerrado à força
- [x] `engine/hardware.rs`: CPU, núcleos físicos (`threadsFor`), RAM, GPU, modelo recomendado
- [x] `text.rs`: `cleanTranscript`, `joinSegments`, `postProcess` (OpenCC via `ferrous-opencc`: 121 de 124 conversões de referência iguais ao `opencc-js`; as 3 diferenças são de dicionário, como 硬盤/硬碟, e ficam fixadas no teste)
- [x] Reiniciar o motor quando mudarem `model`, `language`, `initialPrompt`, `threads` ou `transcriptionQuality` (com espera de 500 ms entre mudanças seguidas)
- [x] Portar `engine.test.js` e cobrir `cleanTranscript`/`postProcess` (item de testes do roadmap)
- Diferença intencional: na importação, o Tauri aplica o `postProcess` também aos segmentos finais (o Electron salva a nota em chinês sem a conversão)
- Se o `server.py` passar a depender de algo novo do faster-whisper, suba o `RUNTIME_VERSION`: o Tauri usa o `server.py` empacotado com o app
- **Pronto quando:** o onboarding instala o motor do zero e a importação de um arquivo de 10 min gera nota com segmentos.

### Fase 4: Áudio
- [x] `audio/mic.rs`: listar dispositivos, abrir pelo id/nome, fallback para o padrão, detecção de mic mudo (700 ms de zeros reabre uma vez), níveis RMS por bloco de 128 ms no evento `audio:level`
- [x] `audio/loopback.rs`: som do sistema + mic em duas trilhas (mic mestre, deriva do loopback corrigida por PI), mixagem offline com normalização por trilha, limite de 4 h
- [x] `audio/wav.rs` + `trim.rs`: 16 kHz mono PCM 16-bit e corte de silêncio com folga, com paridade com o `audio.js` testada via Node (`tests/compat_audio.rs`)
- [x] Importação de arquivos com `symphonia` (mp3, m4a/AAC-LC, wav, ogg/vorbis, flac, mkv): decodifica em Rust, em streaming para disco, e enfileira sem trafegar áudio pela ponte
- [x] Migração de `micDevice`: `mic_list` converte o valor salvo (id novo, ou nome/rótulo do dispositivo). O `deviceId` antigo do Chromium é um hash sem tradução e o Electron não guardava o nome, então ele volta para o padrão do sistema e o usuário escolhe de novo
- [x] Reunião, importação, seletor de mic e teste de mic do onboarding usam os comandos novos (só no caminho Tauri; o Electron segue igual)
- [x] Comandos `dictation_start/stop/cancel` prontos (o WAV vai direto para o disco, sem passar pelo webview); o ditado com hotkey é da Fase 5
- Código do PoC (`poc/audio`) trazido para `src-tauri/src/audio/` com os testes; o `dsp.rs` do PoC foi dividido em `dsp.rs`, `trim.rs` e `wav.rs`. A captura é injetável (`capture::Backend`): os testes usam `Synthetic` e nunca abrem um dispositivo real
- Limitação aceita: importar opus/webm com Opus e HE-AAC mostra um erro claro (converter o arquivo antes); ver "Cobertura de decodificação" em `poc/audio/README.md`
- Diferenças intencionais: o mic cru não tem o AEC/NS/AGC do Chromium (a normalização antes do Whisper compensa o ganho); a trilha estéreo bruta da reunião é apagada depois da mixagem (o áudio guardado é o mono normalizado); a importação não normaliza o volume, como o `fileToWav`
- Validado no hardware (i7-1185G7, mic Intel Smart Sound): reunião de 60 s com voz no alto-falante virou nota completa (trilha do sistema e do mic gravadas), teste de mic com níveis e ditado. **Com o SpeakToAll Electron aberto, o microfone não abre no Tauri** (o driver trava ou recusa a segunda aplicação): rode um de cada vez. Esse driver às vezes leva de 6 a 10 s para abrir, por isso o timeout de abertura é de 15 s
- **Pronto quando:** dá para gravar uma reunião de 30 min com som do sistema + mic e a nota sai completa.

### Fase 5: Ditado (o coração do app)
- [x] `hotkeys/`: PoC aprovado em `src-tauri/src/hotkeys/` (hook `WH_KEYBOARD_LL` passivo, máquina `idle/held/locked`, `tapToLock`, Esc, `captureNext` de 15 s com erro `typing`, mesmo formato de `hotkeyKeys`) e `service.rs` ligando hook, máquina e app. Os testes do PoC (porte de `hotkeys.test.js`) vieram junto
- [x] `injector.rs`: `paste` (clipboard salvo, 30 ms, Ctrl+V, restauração após 350 ms em segundo plano) e `type` (`KEYEVENTF_UNICODE`), fila serial num worker com message loop. As teclas do injetor levam `APP_INJECT_TAG`: o próprio hook as ignora
- [x] `dictation/`: máquina igual à do `dictation.js` atrás de um `Host` (testada com fakes), descarte < 350 ms, mic mudo, nota opcional, `dictation:state`. Os plugins (`processText`) entraram na Fase 6
- [x] `overlay.rs`: janela sem foco (`WS_EX_NOACTIVATE`/`WS_EX_TOOLWINDOW` por último, subclasse com `WM_DPICHANGED` e `RemoveWindowSubclass`, memória `LOW` quando escondida), barras por `audio:level`, bipes por Web Audio, `overlay:preview`
- [x] Bandeja completa (Gravar/Parar, ícone de gravação, Verificar atualizações levando à página de Releases até a Fase 7, submenu de plugins, preenchido na Fase 6)
- Todas as janelas, a principal também, passam a usar os mesmos `additional_browser_args` (`windows::BROWSER_ARGS`), com `--autoplay-policy=no-user-gesture-required` para os bipes (o jingle da abertura toca sem clique, como no Electron)
- Microfone lento: o overlay mostra "Abrindo microfone…" (sem bipe nem onda) até o dispositivo abrir; só então vira gravando (bipe, onda, ícone vermelho). Soltar antes mostra "O microfone demorou, tente de novo"
- O microfone abre numa thread própria, em ordem: soltar o atalho antes de o driver abrir (6 a 10 s no Intel Smart Sound) espera a abertura, e o ditado é descartado por ser curto
- **Validado no hardware:** ditado segurando F9 numa janela de teste nos modos `paste` (clipboard restaurado) e `type`, com o foco mantido; `tapToLock`, Esc cancelando, captura do atalho nas Configurações e o overlay abrindo → gravando → inserido. O texto aparece de 0,5 a 0,9 s depois de soltar (modelo `tiny`).
- **Antivírus:** o Kaspersky segura a abertura do microfone até o usuário responder ao aviso dele (era a causa dos "travamentos do driver" nas Fases 4 e 5). O overlay mostra "Abrindo microfone…" e uma abertura presa não bloqueia as próximas tentativas.
- Pendente: ícone da bandeja durante a gravação, Chrome/Discord/VS Code e dois monitores com DPI diferente
- **Pronto quando:** dá para ditar segurando F9 no Bloco de Notas, no Chrome, no Discord e no VS Code, nos dois modos de injeção, sem roubar o foco.

### Fase 6: Plugins e loja
- [x] Janela oculta `plugins` + `plugin-host.html` + classe `Plugin` portada (D5); a janela só nasce quando há plugin ativo para carregar
- [x] `plugins/host.rs`: scan, validação do manifest (`apiVersion`), enable/disable/reload, `processText` encadeado com prazo de 2 s por plugin, `dispatch` de eventos, kill switch, modo restrito, `loadData`/`saveData`, `notes.*`, `getSettings`, `notify`, comandos na bandeja
- [x] `plugins/store.rs`: catálogo com cache offline, install/update/uninstall pelos Releases (assets `manifest.json` e `main.js`, ou um zip extraído com cuidado), `checkUpdates`
- [x] Capability da janela `plugins` com só os comandos da API (sem eventos); a janela principal não chama esses comandos
- [x] `Host::process_text` do ditado chama os plugins; `dictation:state`, `dictation:text`, `note:created` e `settings:changed` chegam aos plugins
- [x] Exemplo `maiuscula-inicial` na API 2; `plugins.md` com a API v2 e o guia de migração da v1
- Plugin que trava a página (laço infinito): depois do prazo e de um `ping` sem resposta, a janela é recriada, o plugin fica de fora e os outros recarregam
- O `processText` também vale para importações e reuniões (`jobs`): o texto final passa pelos plugins antes de ser gravado, como no Electron
- **Validado rodando** (pasta de dados temporária, GitHub falso em `127.0.0.1`): o exemplo instalou pela loja, foi ativado, processou o texto sem microfone, o comando alterou o resultado e entrou no submenu da bandeja (conferido pelo modelo do menu; o clique no menu desenhado do Windows não foi automatizado); a aba Plugins/Loja funcionou pela interface; modo restrito descarrega tudo e volta; plugin com `require(fs)` e plugin da API 1 aparecem com a mensagem; plugin que não responde (2 s) e plugin que lança erro deixam o texto intacto; timers e `registerInterval` rodam normalmente na janela oculta
- **Pronto quando:** o exemplo instala pela loja, processa o ditado e o comando aparece na bandeja.

### Fase 7: Empacotamento, atualização e lançamento
- [x] NSIS do Tauri com ícones, sidebar (`build/installerSidebar.bmp`), atalho, escolha de pasta, executar ao terminar
- [x] Hook NSIS que remove o app Electron preservando `%APPDATA%\speaktoall` (D7)
- [x] `tauri-plugin-updater` + `latest.json` no release + chave de assinatura no secret do repositório
- [ ] Assinatura Authenticode (D8): **não feita** (precisa de um certificado de assinatura de código, que o projeto ainda não tem); o instalador e o executável seguem sem assinatura e o SmartScreen mostra "editor desconhecido"
- [x] `autostart` com `--hidden` e migração do estado de `startWithWindows`
- [x] GitHub Action de release (`tauri-apps/tauri-action`)
- [x] Ponte (parte 2), **sem lançar nova versão Electron**: o `release-tauri.yml` gera e anexa ao Release um `latest.yml` no formato do electron-builder (`scripts/gerar-latest-yml.js`, com `sha512` em base64 e `size` do `SpeakToAll_<v>_x64-setup.exe`). O `electron-updater` dos clientes 0.1.x lê o `latest.yml` do último Release e roda o instalador do Tauri com `--updated /S` (e `--force-run` ao reiniciar pelo aviso); o NSIS do Tauri aceita `/S`, ignora `--updated` e o hook `NSIS_HOOK_POSTINSTALL` reabre o app com `--force-run`. Não há `publisherName` no `app-update.yml` (app sem assinatura), então o `electron-updater` não exige assinatura do instalador. Conferido no código do `electron-updater` 6.8.11 e com o macro do hook compilado à parte; **não testado de ponta a ponta** com uma instalação real da 0.1.12 baixando de um Release (nunca instalado sobre a instalação real)
- [x] Remover `src/main`, `src/preload`, `electron`, `electron-builder`, `electron-updater`, `uiohook-napi` e o `release.yml` do Electron (isso também zera os alertas do Dependabot de `tar`/`minimatch`). O `server.py` foi para `src-tauri/resources/fw/`; o JS usado pelos testes de paridade do Rust ficou em `test/reference/` (ver [desenvolvimento.md](desenvolvimento.md#testes-automatizados)); o `wp-mock.js` ficou, porque as capturas do README e o desenvolvimento da interface num navegador ainda o usam
- [x] Atualizar **toda** a documentação: `arquitetura.md`, `modulos.md`, `ipc.md`, `desenvolvimento.md`, `plugins.md`, `integracoes.md`, os três READMEs
- **Pronto quando:** uma máquina com a 0.1.12 instalada atualiza sozinha para a 0.2.0, mantém notas, modelo e configurações, e dita na primeira tentativa.

## 7. Checklist de paridade (teste manual antes do lançamento)

- [ ] Onboarding do zero: idioma, mic com teste de nível, hardware detectado, escolha CPU/CUDA, download do motor e do modelo com barra, cancelar no meio
- [ ] Ditado: segurar, alternar (toggle), toque para travar, Esc cancela, atalho de 1, 2 e 3 teclas, captura de atalho
- [ ] Injeção `paste` e `type`; clipboard restaurado; acentos, emoji e chinês
- [ ] Overlay não rouba o foco; aparece no monitor do cursor; mic mudo mostra erro
- [ ] Notas: listar, abrir, editar, excluir (apaga o áudio), exportar txt/md/srt
- [ ] Importar mp3/m4a/wav longo com progresso e segmentos em streaming
- [ ] Reunião com som do sistema + mic
- [ ] IA: resumo, chat em streaming, listar modelos, erro com endpoint fora do ar
- [ ] Obsidian: escolher pasta, sugestão por IA e sem IA, gravar, abrir no Obsidian
- [ ] Plugins: loja, instalar, ativar, comando na bandeja, kill switch, modo restrito
- [ ] Configurações: tema, idioma da interface, iniciar com o Windows, fechar para a bandeja, qualidade rápido/preciso
- [ ] Reabrir pela bandeja volta para a aba Notas
- [ ] Menu do botão direito próprio, tela cheia esconde a faixa da barra de título
- [ ] Atualização: verificar, baixar, instalar e reabrir
- [ ] Medir e registrar aqui: tamanho do instalador, RAM ociosa, RAM durante o ditado, tempo de abertura

## 8. Riscos

| Risco | Impacto | Mitigação |
|---|---|---|
| Exe Rust bloqueado pelo Smart App Control | Alto: o app nem abre | Fase 0 valida; assinatura Authenticode antes de lançar (D8) |
| Overlay rouba o foco | Alto: o texto cai no lugar errado | Protótipo na Fase 0 com `WS_EX_NOACTIVATE` (D4) |
| Plugins de terceiros quebram | Médio (ecossistema ainda pequeno) | API v2 com guia; avisar no catálogo |
| WebView2 ausente (Windows 10 antigo/LTSC) | Baixo | Instalador NSIS do Tauri com `webviewInstallMode: downloadBootstrapper` |
| Diferenças de render entre Chromium do Electron e WebView2 | Baixo (ambos Chromium) | Revisar telas e animações na Fase 1 |
| Transição Electron → Tauri falha e o usuário fica sem app | Alto | Hook NSIS testado com instalação real; release notes com link manual |
| OpenCC em Rust com resultado diferente | Baixo | Testes com frases de referência; fallback no webview |
| Esforço maior que o previsto | Médio | Fases independentes; o Electron segue sendo lançado até a Fase 7 |

## 9. Como dividir o trabalho entre modelos

O plano foi pensado para ser executado por agentes:

- **Opus (arquiteto e revisor):** mantém este documento; detalha cada fase em tarefas antes de começar; decide os pontos marcados como "validar"; revisa cada PR contra a checklist de paridade e a documentação; escreve a documentação final (Fase 7).
- **Sonnet (implementação):** recebe **uma tarefa por vez**, com:
  1. o arquivo JS de origem (ex.: `src/main/notes.js`) e o contrato em [ipc.md](ipc.md)/[modulos.md](modulos.md);
  2. o destino em Rust e a assinatura dos comandos;
  3. os testes que precisam passar (portados do `test/*.test.js` ou novos);
  4. o critério de pronto da fase.
  Regras para o Sonnet: não mudar o contrato de `window.wp` sem atualizar `ipc.md`, não mudar formatos em disco, commits atômicos em Conventional Commits em português, rodar o app antes da PR.

Sugestão de ordem para paralelizar: Fase 2 e Fase 3 podem andar juntas depois da Fase 1; Fase 4 e a parte de hotkeys/injeção da Fase 5 também.

## 10. Resultados da Fase 0

Protótipos na pasta `poc/` (branch `poc/tauri-fase0`). Cada um foi escrito por um agente Sonnet e revisado por um agente Opus até a aprovação; o README de cada pasta traz as saídas reais, o checklist manual e as pendências para o porte.

| Item | Protótipo | Resultado |
|---|---|---|
| Overlay sem foco (D4) | `poc/overlay` | **Aprovado com ressalvas.** `focusable(false)` + `WS_EX_NOACTIVATE`/`WS_EX_TOOLWINDOW` aplicados por último e protegidos por subclasse; teste com caso positivo e controle negativo. Falta o checklist manual entre processos e dois monitores com DPI diferente |
| Hook de teclado | `poc/hotkeys` | **Aprovado.** Paridade com `hotkeys.js` (50 testes), mapeamento para os códigos do uiohook, AltGr, vigia que reinstala o hook, resume/unlock. Falta o teste com teclado físico |
| Injeção | `poc/inject` | **Aprovado.** `SendInput` + clipboard Win32 sem PowerShell; restaura todos os formatos (imagem, arquivos), fora do histórico do Win+V, janela alvo verificada. Falta o teste em apps reais |
| Áudio | `poc/audio` | **Aprovado.** cpal + loopback WASAPI, reunião em duas trilhas com correção de deriva (simulada em 4 h), normalização, troca do dispositivo padrão, decode com symphonia. Falta o teste em hardware (o serviço de áudio da máquina de testes degradou) |
| Tamanho e RAM | `poc/overlay` | Instalador 1,2 MB, exe 3,3 MB. RAM (Private Bytes, sem o Python): 173 MB na bandeja, 216 MB com a janela aberta, contra 457 MB do Electron 0.1.12 com a interface real |
| Smart App Control (D8) | — | Assinatura descartada como pré-requisito por decisão do dono do projeto |

Decisões do dono do projeto (dezembro de 2026):
- **Assinatura:** não é pré-requisito da migração.
- **Opus/webm e HE-AAC na importação:** aceitar a limitação por enquanto (sem ffmpeg nem libopus); esses formatos mostram erro claro.
