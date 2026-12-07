# Contrato IPC (`window.wp`)

As páginas do app não têm acesso ao sistema. Tudo passa por `window.wp`, criado por `src/renderer/common/wp-tauri.js` sobre o `invoke` e o `listen` do Tauri (`withGlobalTauri`). A convenção: o canal `notes:get` vira o comando Rust `notes_get`; os eventos mantêm o nome do canal (`settings:changed`, `jobs:update`...). Cada comando precisa estar na capability da janela (`src-tauri/capabilities/`) e no `build.rs`. Fora do app (num navegador comum), `src/renderer/common/wp-mock.js` cria um `window.wp` falso com a mesma interface, só para desenvolver a interface.

## Janela principal — chamadas (`invoke`)

| `window.wp.` | Canal | Retorno |
|---|---|---|
| `i18n()` | `i18n:get` | dicionário do idioma da interface |
| `getSettings()` | `settings:get` | objeto de configurações |
| `setSettings(patch)` | `settings:set` | configurações atualizadas |
| `engineStatus()` | `engine:status` | `{installed, ready, model}` |
| `detectHardware()` | `engine:hardware` | `{cpu, ramGb, gpu, recommendedModel}` |
| `installEngine({model})` | `engine:install` | status após instalar e subir o servidor |
| `cancelInstall()` | `engine:cancel` | — |
| `listNotes()` | `notes:list` | notas sem `segments` |
| `getNote(id)` | `notes:get` | nota completa |
| `updateNote(id, patch)` | `notes:update` | nota |
| `deleteNote(id)` | `notes:delete` | — |
| `exportNote(id, fmt)` | `notes:export` | abre diálogo "Salvar como"; `true` se salvou |
| `transcribeFile(name, wav, durationMs)` | `transcribe:start` | id do job/nota (WAV binário no corpo do `invoke`; a interface não usa: veja `pickAudioFiles` abaixo) |
| `meetingDone(wav, {title, durationMs})` | `meeting:done` | id do job/nota (idem; a interface usa `meetingStop`) |
| `summarize(id)` | `ai:summarize` | `{title, summary}` (já salvo na nota) |
| `chat(id, messages)` | `ai:chat` | — (resposta chega por `ai:chunk`) |
| `listModels()` | `ai:models` | ids de `GET /models` do endpoint configurado |
| `pickObsidianVault()` | `obsidian:pick-vault` | `{path, isVault}` (caminho já salvo em `obsidianVault`) ou `null`; qualquer pasta é aceita |
| `obsidianStatus()` | `obsidian:status` | `{exists, isVault}` da pasta configurada (`isVault` = tem `.obsidian/`) |
| `obsidianSuggest(id)` | `obsidian:suggest` | `{folders, tags, presets, suggestion: {title, folder, tags, body}, aiError}`: com a IA fora do ar, `suggestion` traz os padrões e `aiError` traz a mensagem |
| `obsidianWrite(id, {title, folder, tags, body})` | `obsidian:write` | `{path, uri}`: caminho relativo à pasta e link `obsidian://` (`null` se a pasta não for um vault) (o caminho fica salvo em `obsidianPath` na nota) |
| `openInObsidian(relPath)` | `obsidian:open` | abre a nota no Obsidian |
| `captureHotkey()` | `hotkey:capture` | `{label, typing}` (ex.: `"Ctrl+Shift+Space"`; já salvo em `hotkey`/`hotkeyKeys`), `{error:'typing', label}` ou `null` |
| `cancelHotkeyCapture()` | `hotkey:cancel-capture` | cancela a captura em andamento (a captura também desiste sozinha após 15 s) |
| `editCommand(cmd)` | `edit:command` | executa `cut`/`copy`/`paste`/`selectAll`/`undo`/`redo` no campo focado (menu do botão direito; o `paste` lê o clipboard pelo `tauri-plugin-clipboard-manager`) |
| `previewOverlay(state)` | `overlay:preview` | mostra o overlay no estado pedido |
| `openExternal(url)` | `open-external` | só `http(s)://` |
| `listPlugins()` | `plugins:list` | `[{id, manifest, enabled, loaded, error, commands}]` |
| `enablePlugin(id)` / `disablePlugin(id)` | `plugins:enable` / `plugins:disable` | lista atualizada |
| `reloadPlugins()` | `plugins:reload` | lista atualizada |
| `runPluginCommand(pluginId, commandId)` | `plugins:run-command` | — |
| `openPluginsFolder()` | `plugins:open-folder` | — |
| `storeCatalog()` | `store:catalog` | `{plugins, offline, unavailable}` |
| `installPlugin(id)` / `updatePlugin(id)` | `store:install` / `store:update` | manifest instalado |
| `uninstallPlugin(id)` | `store:uninstall` | lista atualizada |
| `checkPluginUpdates()` | `store:updates` | `[{id, name, current, latest, minAppVersion, compatible}]` |
| `updateStatus()` | `update:status` | `{state, version, percent, error}` |
| `update:notice` | `{kind: 'downloaded' | 'latest' | 'error', ...status}` — banner/toast no app (sem diálogo nativo) |
| `window:fullscreen` | `boolean` — esconde a faixa da barra de título em tela cheia |
| `window:shown` | — janela principal reaberta (tray/atalho); o app volta para a aba Notas |
| `checkUpdates()` / `downloadUpdate()` | `update:check` / `update:download` | status atual |
| `installUpdate()` | `update:install` | — (fecha, instala em silêncio e reabre) |
| `windowMinimize()` · `windowToggleMaximize()` · `windowClose()` · `windowToggleFullscreen()` | `window_*` | a barra de título é HTML, estes são os botões dela |
| `windowIsFullscreen()` · `windowIsMaximized()` | `window_is_*` | `boolean` |
| `on(event, cb)` | — | função para remover o listener |

## Janela principal — eventos (`wp.on`)

Só os eventos desta lista são aceitos (allowlist em `wp-tauri.js`; um nome fora dela lança erro).

| Evento | Payload |
|---|---|
| `settings:changed` | configurações completas |
| `engine:progress` | `{stage: 'engine' \| 'model' \| 'starting', percent, totalMb}` |
| `engine:status` | `{installed, ready, model}` |
| `jobs:update` | `{id, name, status: 'queued' \| 'running' \| 'done' \| 'error', progress, segments, error?}` |
| `notes:changed` | — |
| `ai:chunk` | `{delta}` · `{error}` · `{done: true}` |
| `dictation:state` | `{state: 'idle' \| 'recording' \| 'transcribing' \| 'needs-setup'}` |
| `plugins:changed` | — |
| `plugins:notice` | `{pluginId, name, message}` |
| `update:status` | `{state: 'unsupported' \| 'idle' \| 'checking' \| 'latest' \| 'available' \| 'downloading' \| 'downloaded' \| 'error', version, percent, error}` |

## Comandos de áudio

O áudio é capturado e decodificado em Rust (o WebView2 não entrega o som do sistema) e **nenhum áudio passa pela ponte**: o renderer manda comandos e recebe níveis e ids de nota.

| `window.wp.` | Comando | Retorno |
|---|---|---|
| `listMics()` | `mic_list` | `{devices: [{id, name, default}], selected}`. `id` é o do endpoint do Windows (`wasapi:{...}`); se o `micDevice` salvo for um id antigo do Chromium, é migrado pelo nome ou volta para `default` |
| `micTestStart(device?)` | `mic_test_start` | `{device, fellBack}`; níveis em `audio:level` (`source: 'test'`). `device` ausente usa o `micDevice` salvo; o teste do onboarding passa o valor do `#ob-mic-select` (a escolha pode ainda não estar salva) |
| `micTestStop()` | `mic_test_stop` | — |
| `meetingStart({mic})` | `meeting_start` | `{alreadyRunning: false, micDevice, micFellBack, systemDevice}`; com uma reunião em andamento não abre nada e devolve `{alreadyRunning: true, elapsedMs}` (a interface recarregou); níveis com `source: 'meeting'`. Erro "Nenhuma fonte de áudio disponível" sem mic nem saída de áudio |
| `meetingStatus()` | `meeting_status` | `{active, elapsedMs}`; a interface usa ao abrir para voltar ao modo ao vivo |
| `meetingStop({title})` | `meeting_stop` | `{id, warning}` (`warning` não é nulo se a captura falhou no meio e só parte foi guardada) ou `null` se nada foi gravado. A reunião entra na fila com `source: 'meeting'` e o áudio guardado, como o `meeting:done` |
| `meetingCancel()` | `meeting_cancel` | — |
| `pickAudioFiles()` | `transcribe_pick_files` | diálogo nativo; `null` se cancelou, senão `[{name, id}` ou `{name, error}]` por arquivo |
| `importAudioPaths(paths)` | `transcribe_import` | o mesmo, só para caminhos que o Tauri entregou num arraste na janela há menos de 2 min (uso único); recusa UNC/dispositivo, não-arquivos e extensões desconhecidas |
| `onFilesDropped({enter, leave, drop})` | evento `tauri://drag-drop` | `drop(paths)`; o Tauri trata o arraste antes do HTML, então o `drop` do DOM não dispara |

Eventos extras: `meeting:ended` `{reason: 'limit' | 'error', message}` quando a reunião termina sozinha (limite de 4 h ou erro de captura); a interface então chama `meetingStop` para guardar o que foi gravado. `audio:level` com `{source: 'dictation' | 'meeting' | 'test', level}`, o RMS de cada bloco de 128 ms.

## Overlay

| Direção | Canal | Conteúdo |
|---|---|---|
| Rust → overlay | `overlay:command` | `{type: 'start', sounds, opening?, preview?}` · `recording` · `stop` · `cancel` · `lock` · `transcribing` · `done` · `error` (+ `message`), todos com `labels` (textos no idioma da interface) |
| Rust → overlay | `audio:level` | `{source: 'dictation', level}` |
| overlay → Rust | `overlay_hide` (`wp.hide()`) | a pílula terminou a animação de saída |

O overlay só exibe: quem grava, descarta gravações < 350 ms e transcreve é o módulo `dictation` do Rust.

## Formatos

**Nota** (`%APPDATA%\speaktoall\notes\<id>.json`)

```json
{
  "id": "mvn4whwn-rdybkw",
  "createdAt": 1793000000000,
  "title": "Olá, este é um teste de ditado…",
  "text": "Olá, este é um teste de ditado…",
  "segments": [{ "t0": 0, "t1": 4200, "text": "…" }],
  "durationMs": 9156,
  "language": "pt",
  "source": "dictation",
  "audioFile": null,
  "summary": null,
  "obsidianPath": null
}
```

`source`: `dictation` · `import` · `meeting`. Tempos em milissegundos. `obsidianPath` só existe depois de enviar a nota ao Obsidian.

**Configurações** — chaves de `settings.json` (padrões em `src-tauri/src/config.rs`): `hotkey`, `hotkeyKeys` (1 a 3 keycodes; `hotkeyCode`/`hotkeyModifiers` antigos são migrados), `hotkeyMode`, `tapToLock`, `micDevice`, `language`, `model`, `threads`, `initialPrompt`, `injectMode`, `sounds`, `saveDictationNotes`, `saveAudio`, `aiBaseUrl`, `aiModel`, `aiApiKey`, `obsidianVault`, `obsidianFolder`, `obsidianCategories` (uma por linha), `obsidianAutoDetect`, `theme`, `uiLanguage`, `startWithWindows` (padrão `true`; `autostartMigrated` marca a migração única da 0.1.9), `closeToTray`, `onboarded`, `chineseVariant`, `enabledPlugins`, `restrictedMode`, `pluginCatalogUrl`.

### Ditado, atalho e overlay

O ditado inteiro (atalho global, gravação, transcrição, injeção, nota) roda no Rust; o renderer não inicia nem para gravações. O ditado consome o clipe dentro do Rust, nunca por um caminho vindo do renderer.

| `window.wp.` | Comando | Retorno |
|---|---|---|
| `captureHotkey()` | `hotkey_capture` | `{label, typing}` (já salvo em `hotkey` e `hotkeyKeys`), `{error: 'typing', label}` ou `null`. Desiste sozinho em 15 s |
| `cancelHotkeyCapture()` | `hotkey_cancel_capture` | — |
| `previewOverlay(state)` | `overlay_preview` | `recording` (níveis inventados, some em 4 s), `transcribing`, `done` ou `error` |
| `hide()` (só no overlay) | `overlay_hide` | a pílula terminou a animação de saída |

O overlay (janela `overlay`, capability própria com só `listen`/`unlisten` e `overlay_hide`) recebe `overlay:command`; `start` com `opening: true` (o microfone ainda abre: texto "Abrindo microfone…", sem bipe nem onda) seguido de `recording` (abriu: bipe e onda). Soltar o atalho antes disso mostra `error` com "O microfone demorou, tente de novo". A pré-visualização manda `start` com `preview: true` e os níveis pelo evento `audio:level` (`source: 'dictation'`). Os bipes são Web Audio na própria página; ela não abre microfone. `dictation:state` segue `{state: 'idle' | 'recording' | 'transcribing' | 'needs-setup'}` (`recording` só depois de o microfone abrir). Todas as janelas do app, a principal também, usam `--autoplay-policy=no-user-gesture-required` (`windows::BROWSER_ARGS`): o WebView2 exige o mesmo ambiente em todas e o overlay precisa tocar os bipes sem clique.

### Plugins e loja

A lista de plugins traz `needsUpdate` (plugin da API 1: aparece com o aviso e não pode ser ativado). As falhas chegam como texto no `catch` do `invoke`.

| `window.wp.` | Comando | Retorno |
|---|---|---|
| `listPlugins()` | `plugins_list` | `[{id, manifest, enabled, loaded, error, needsUpdate, commands}]` |
| `enablePlugin(id)` / `disablePlugin(id)` | `plugins_enable` / `plugins_disable` | lista atualizada |
| `reloadPlugins()` | `plugins_reload` | lista atualizada |
| `runPluginCommand(pluginId, commandId)` | `plugins_run_command` | — (erro do plugin vira erro do comando) |
| `openPluginsFolder()` | `plugins_open_folder` | — |
| `storeCatalog()` | `store_catalog` | `{plugins, offline, unavailable}` |
| `installPlugin(id)` / `updatePlugin(id)` | `store_install` / `store_update` | manifest instalado |
| `uninstallPlugin(id)` | `store_uninstall` | lista atualizada |
| `checkPluginUpdates()` | `store_updates` | `[{id, name, current, latest, minAppVersion, compatible}]` (`compatible` também exige a API 2) |

O código dos plugins roda na janela oculta `plugins` (`src/renderer/plugins/plugin-host.html`), criada só quando há plugin para carregar. Ela tem uma capability própria, **sem `core:event` e sem nenhum comando geral do app**; a janela principal, por sua vez, não chama os comandos `plugin_*`. As mensagens do Rust para a página vão por `eval` (`window.__pluginHost.receive(msg)`), nunca por eventos, para o código de um plugin não conseguir assinar `settings:changed` (que carrega a chave da IA).

| Comando da janela `plugins` | Para quê |
|---|---|
| `plugin_host_ready` | a página carregou e escuta o Rust |
| `plugin_host_reply(id, ok, value)` | resposta a um pedido do Rust: `load`, `process`, `run-command`, `ping` |
| `plugin_host_state(pluginId, commands, processors)` | comandos e processadores atuais de um plugin |
| `plugin_host_fail(pluginId, message)` | erro em evento, intervalo ou processador |
| `plugin_notify(pluginId, message)` | toast na janela principal (`plugins:notice`) |
| `plugin_settings_get` | `app.getSettings()`: só `uiLanguage`, `language`, `injectMode`, `theme`, `hotkey`, `hotkeyMode` |
| `plugin_data_load(pluginId)` / `plugin_data_save(pluginId, data)` | `loadData`/`saveData` |
| `plugin_notes_list`, `plugin_notes_get(id)`, `plugin_notes_create(partial)`, `plugin_notes_update(id, patch)` | `app.notes.*` |

Mensagens do Rust para a página (`{type, reqId?, ...}`): `load` (`pluginId`, `manifest`, `code`, `appVersion`), `unload`, `process` (`pluginId`, `text`, `ctx`), `run-command`, `dispatch` (`event`, `payload`) e `ping`. Cada pedido tem prazo: 2 s por plugin no `process`, 10 s no `load`, 60 s num comando. Estourar o prazo deixa o texto como estava e registra o erro no plugin; se a página também não responde a um `ping`, ela está presa num laço do plugin: a janela é recriada, o plugin fica de fora até ser ativado de novo e os outros recarregam.

Variável de ambiente para testes: `STA_GITHUB_API` troca `https://api.github.com` (servidor falso). `SPEAKTOALL_PLUGINS_SELFTEST=<id>` (só em build de desenvolvimento) instala o plugin pela loja, ativa, processa um texto de exemplo sem microfone, roda o comando dele e imprime o submenu da bandeja no stderr.
