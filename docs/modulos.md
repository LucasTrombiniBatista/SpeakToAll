# Módulos

## Backend — `src-tauri/src/`

Rust (edição 2021) sobre o Tauri 2. Cada módulo é um arquivo ou uma pasta; os comandos que a interface chama ficam em `commands.rs` (ou no `commands.rs` do módulo) e a lista completa está em [ipc.md](ipc.md). O que toca o sistema (microfone, motor, injetor, overlay, notas) fica atrás de *traits* para os testes usarem fakes: nenhum teste abre microfone nem injeta tecla.

### `lib.rs` e `main.rs`
Bootstrap: instância única (`tauri-plugin-single-instance`: abrir de novo traz a janela principal), plugins do Tauri, estado compartilhado, registro dos comandos (`generate_handler`) e ligação dos eventos dos módulos à UI.
- Mudança em `model`, `language`, `initialPrompt`, `threads`, `transcriptionQuality` → reinicia o motor (exceto durante instalação).
- Mudança em `hotkeyKeys`, `hotkeyMode`, `tapToLock` → reconfigura o atalho.
- `startWithWindows` (padrão ligado) → ver `autostart.rs`. Aberto pelo login (`--hidden`), o app fica na bandeja.
- Em build de release o `main.rs` não abre console (`windows_subsystem = "windows"`).

### `paths.rs`
`data_dir()` → `%APPDATA%\speaktoall` (ou a pasta de `SPEAKTOALL_DATA_DIR`). Nada usa o `app_data_dir()` do Tauri, para a pasta continuar a mesma de quem veio do Electron.

### `windows.rs` e `overlay.rs`
`windows.rs` cria a janela principal sob demanda (sem decoração, tema e modo `windowed`/`maximized`/`fullscreen` das configurações; fecha para a bandeja se `closeToTray`) e os comandos da barra de título. Todas as janelas usam os mesmos argumentos do WebView2 (`BROWSER_ARGS`, entre eles `--autoplay-policy=no-user-gesture-required` para os bipes). `overlay.rs` cria a pílula (transparente, sempre no topo, sem foco, fora da barra de tarefas), a posiciona centralizada embaixo do monitor do cursor e envia o `overlay:command`.

### `config.rs`
`Config` com `get()` e `set(patch)` → grava `settings.json` de forma atômica (duas casas de indentação, sem linha no final) e emite `settings:changed` só para chaves que mudaram. Os padrões (`defaults()`), as migrações de chaves antigas e as validações estão aqui; a paridade com a implementação de referência é testada em `tests/compat_config.rs`.

### `engine/`
Motor de reconhecimento (faster-whisper num Python embutido; o protocolo com o `server.py` não mudou desde o Electron).
| Parte | O que faz |
|---|---|
| `mod.rs` | `Paths` (`bin/fw`, `models/`), estado `{installed, ready, model}` e o evento `engine:status`; ao iniciar, apaga o whisper.cpp e os modelos ggml de versões antigas. `server.py` empacotado com o app vale mais que o do runtime baixado |
| `hardware.rs` | `detectHardware`: CPU/threads, RAM e GPU (só informativa) → modelo recomendado (`small`, ou `base` em PCs modestos); `threads_for` (núcleos físicos, máx. 8) |
| `download.rs` | Uma instalação por vez. Baixa o runtime do Release `fw-runtime-v1` (ou `STA_FW_RUNTIME_ZIP`) para `bin/fw` e o modelo (`MODELS`: ids da interface → repositórios CTranslate2 no Hugging Face) para `models/fw-<id>/`, com `.part`, progresso a cada 150 ms (`engine:progress`) e cancelamento |
| `server.rs` | `python server.py` numa porta livre mantido "quente" (POST `/inference` → `{text, segments, language}`; beam 1 no modo rápido, 5 no preciso) e `server.py --file` sob demanda (lê `[hh:mm:ss --> ...]` e `progress = N%` do stdout e o JSON final) com cancelamento |
| `job.rs` | Job Object do Windows com `KILL_ON_JOB_CLOSE`: o `python.exe` não sobra órfão |

### `text.rs`
`clean_transcript` (remove tags `[...]` e sons entre parênteses conhecidos, `♪`, junta numa linha), `join_segments` (texto cru dos segmentos, para não aparecer "be m" no lugar de "bem") e `post_process` (chinês: OpenCC `cn`↔`twp` + pontuação full-width). Paridade testada contra o JS em `tests/compat_text.rs`.

### `hotkeys/`
Atalho global (hook `WH_KEYBOARD_LL` passivo).
- `keys.rs`: códigos no formato do uiohook (o mesmo de `hotkeyKeys` nas configurações; F9 = 67) e rótulos; converte a partir de VK + scan code.
- `machine.rs`: a máquina de estados `idle → held → locked`, pura (o tempo entra por parâmetro). O atalho é uma lista de 1 a 3 teclas (`hotkeyKeys`); dispara quando todas estão apertadas e nenhuma outra; no modo segurar, soltar qualquer uma encerra. Lado direito de Ctrl/Alt/Shift/Win conta como o esquerdo. Toque < 350 ms com `tapToLock` trava; novo acorde após 300 ms para. Esc cancela.
- `service.rs`: liga o hook à máquina e entrega `start`, `stop`, `lock`, `cancel` ao ditado; `capture` junta até 3 teclas e termina quando todas são soltas → `{label, keys, typing}`, `{error:'typing'}` para uma tecla que digita sozinha (letra, Espaço) ou `null` com Esc.
- `win.rs`: o hook e a injeção de teclas; `watchdog.rs`: o Windows remove hooks sem avisar (timeout, troca de sessão, hibernação), então a cada ~5 s o último evento do hook é comparado com o do Raw Input e o hook é reinstalado se preciso.
- O hook é passivo: Espaço ou letras no atalho também chegam ao app em foco, por isso a tela avisa.

### `injector.rs`
Injeção de texto no app em foco, direto pela API do Windows (`SendInput` e clipboard Win32 via crate `windows`; antes era um PowerShell persistente). `inject(text, Paste | Type)` serializado em fila. `Paste` guarda uma foto de todo o clipboard, escreve o texto, aperta Ctrl+V e restaura depois de ~350 ms; `Type` digita com `KEYEVENTF_UNICODE`. O `INPUT` tem 40 bytes em x64 (conferido em teste).

### `audio/`
Captura e preparo de áudio (decisão D3: o WebView2 não entrega o áudio do sistema). Nenhum áudio passa pela ponte.
- `capture.rs`: WASAPI via `cpal`; uma thread de áudio é dona dos streams e o callback só escreve num ring buffer.
- `mic.rs`: lista de microfones (id do endpoint), escolha pelo `micDevice` (com a migração do id antigo do Chromium), gravação do ditado, detecção de mic mudo e níveis RMS (`audio:level`).
- `loopback.rs`: reunião (som do sistema + microfone em duas trilhas, gravadas em streaming; mixagem e normalização ao parar). `notify.rs` percebe a troca do dispositivo padrão do Windows.
- `decode.rs` e `import.rs`: mp3, m4a, wav, ogg, flac e mkv → WAV 16 kHz mono, pacote a pacote, com `symphonia`.
- `dsp.rs`, `trim.rs`, `wav.rs`: reamostragem, mixagem, corte de silêncio das pontas (folga de ~250 ms) e WAV PCM 16-bit.
- `commands.rs`: `mic_*`, `meeting_*`, `transcribe_pick_files`, `transcribe_import`.

### `dictation/`
Máquina de estados do ditado (ver [arquitetura.md](arquitetura.md#fluxo-de-um-ditado)): `idle → recording → transcribing → idle`. `mod.rs` tem a máquina e o trait `Host`; `host.rs` liga ao áudio, ao motor, ao injetor, ao overlay e às notas de verdade; `tests.rs` roda tudo com fakes. Emite `dictation:state` à UI e à bandeja. Ditados < 350 ms são descartados.

### `notes.rs`
Um `<id>.json` por nota, mesmas chaves e mesma ordem de sempre, `id` = `<milissegundos em base 36>-<6 caracteres>`. `create`, `get`, `list` (sem segmentos, mais recente primeiro), `update`, `delete` (apaga o áudio junto), `export(id, txt|md|srt)`. Emite `notes:changed`.

### `jobs.rs`
Fila **serial** de transcrição de arquivos. `enqueue` cria a nota na hora (o id devolvido é o id da nota e do job); os segmentos são gravados nela no fim e, se a transcrição demorar, a cada ~4 s. Emite `jobs:update` com `{id, name, status, progress, segments}`. O texto final passa pelos plugins antes de ser gravado.

### `ai.rs`
`summarize` → `{title, summary}` (JSON pedido ao modelo, extraído de forma robusta), `chat` (streaming SSE; cada pedaço vira `ai:chunk`, erros viram `{error}`), `categorize` → `{title, folder, tags, body}` para o Obsidian e `list_models` (`GET /models`). Mandam `Authorization: Bearer <aiApiKey>` quando há chave. `js.rs` reproduz a semântica do JavaScript que essas funções precisam para manter a paridade (teste de verdade, `trim`, contagem em UTF-16).

### `integrations/obsidian.rs`
`is_folder` (exigido para ler e gravar), `is_vault` (tem `.obsidian/`; só informativo), `scan_vault` → `{folders, tags}` (pastas até 3 níveis, tags do frontmatter por frequência), `write_note` → caminho relativo (nunca sobrescreve, nunca sai do vault), `build_markdown`, `open_uri`. Ver [integracoes.md](integracoes.md).

### `tray.rs`
Ícone de `assets/tray.png` / `tray-rec.png` (balão do logo; ondas vermelhas ao gravar). Menu: Abrir, Gravar/Parar, Plugins (comandos), Verificar atualizações (só no app instalado), Sair. Reabrir pela bandeja sempre mostra a aba Notas.

### `updater.rs`
Atualização do app pelo `tauri-plugin-updater`: lê o `latest.json` do Release, confere a assinatura minisign e instala em modo silencioso (`/S`). Estados `unsupported | idle | checking | latest | available | downloading | downloaded | error`; eventos `update:status` e `update:notice`. Checa no início e a cada 6 h (`autoCheckUpdates`) e baixa sozinho; instala quando o usuário pede ("Reiniciar e instalar"). Em `cargo run` fica `unsupported`. Ver [desenvolvimento.md](desenvolvimento.md#instalador-atualização-e-release).

### `autostart.rs`
Início com o Windows: grava o valor `SpeakToAll` (com `--hidden`) em `HKCU\...\Run` conforme `startWithWindows` e remove o valor que o Electron deixou. Só no app instalado.

### `plugins/`
Sistema de plugins (ver [plugins.md](plugins.md)); o código dos plugins roda na janela oculta `plugins`.
- `manifest.rs`: validação do `manifest.json` (`apiVersion`, `minAppVersion`, permissões) e `cmp_version`.
- `host.rs`: o gerenciador. Scan da pasta, ativar/desativar/recarregar, `process_text` encadeado (prazo de 2 s por plugin), `dispatch` de eventos, kill switch e modo restrito.
- `app.rs`: a ligação com o app de verdade (a janela oculta, os eventos para a janela principal e o submenu da bandeja); `commands.rs`: `plugins_*`, `store_*` e os comandos `plugin_*` da janela oculta.
- `store.rs`: `fetch_catalog` (com cache offline), `install`/`update`/`uninstall` a partir da última release do GitHub, `check_updates`.

### `i18n.rs`
`load(lang)` lê `src/common/locales/<lang>.json` (fallback `en`), `t(key)` e `t_vars(key, vars)` com `{var}`. Usado pela bandeja, notificações e rótulos do overlay (enviados com cada `overlay:command`). Os arquivos de idioma vão como recurso do instalador (`locales\`).

**Traduções da interface.** Toda a interface sai de `src/common/locales/pt-BR.json` e `en.json`, que precisam ter as mesmas chaves (`npm test` confere isso e que toda chave usada na interface e no Rust existe):
- HTML: `data-i18n` (texto), `data-i18n-html` (texto com `<kbd>`/`<br>`), `data-i18n-placeholder`, `data-i18n-title`, `data-i18n-aria`.
- JS do renderer: `t('chave', { var }, 'texto em português')`. No Rust: `i18n.t("chave")`.
- Trocar o idioma em Configurações chama `applyLanguage()`, que recarrega o dicionário e redesenha listas e status sem reiniciar.
- Novo idioma: copie `en.json` para `<lang>.json`, traduza e adicione a opção no select `uiLanguage`.

## Front-end — `src/renderer/`

| Arquivo | Papel |
|---|---|
| `common/tokens.css` | Design system (ver [design-system.md](design-system.md)) |
| `common/wp-tauri.js` | Cria `window.wp` sobre `invoke`/`listen` do Tauri: **a única** ponte do app (ver [ipc.md](ipc.md)) |
| `common/wp-mock.js` | `window.wp` falso (dados de exemplo) para abrir as páginas num navegador comum, sem o app: desenvolvimento da interface e as capturas do README. Só entra em ação quando `wp-tauri.js` não criou o `window.wp` |
| `common/audio.js` | Barras de nível (`drawBars`) e relógio (`fmtClock`) → `window.staAudio`. Não grava nem decodifica nada: isso é do Rust |
| `main/index.html · main.css · main.js` | Janela principal: notas, importar, reunião, configurações, onboarding, painel de IA, revisão do envio ao Obsidian |
| `main/jingle.js` | Jingle do lobby de abertura sintetizado com Web Audio → `window.staJingle.play()` (devolve `{ stop() }`) |
| `overlay/overlay.html · overlay.js` | Pílula: estados abrindo / gravando / transcrevendo / pronto / erro, barras RMS, bipes |
| `plugins/plugin-host.html · plugin-host.js · plugin-sandbox.js · plugin.js` | Página host dos plugins, o sandbox de cada iframe e a classe base `Plugin` |

## Testes de referência — `test/reference/`

Cópias congeladas do código JS do app Electron (`ai.js`, `config.js`, `notes.js`, `engine.js`, `audio.js`, `integrations/obsidian.js`, `plugins/*.js`). **Não fazem parte do app.** Os testes `src-tauri/tests/compat_*.rs` rodam estes arquivos no Node e comparam a saída com a dos módulos em Rust, para garantir que o texto no disco, as mensagens de erro e a lógica continuem iguais aos da versão que os usuários já tinham. Ver [desenvolvimento.md](desenvolvimento.md#testes-automatizados).
