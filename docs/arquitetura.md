# Arquitetura

O app é um **Tauri 2**: o backend é Rust (`src-tauri/`) e a interface é HTML/CSS/JS puro rodando no WebView2 do Windows. Quem reconhece a voz é o **[faster-whisper](https://github.com/SYSTRAN/faster-whisper)** (CTranslate2), num Python embutido baixado na primeira execução; o app orquestra tudo por processos filhos e HTTP local em `127.0.0.1`. (Até a 0.1.12 o app era Electron; a história da troca está em [migracao-tauri.md](migracao-tauri.md).)

```
┌────────────────────────── Processo do app (Rust, src-tauri/src) ──────────────────────────┐
│                                                                                           │
│  hotkeys   ──(hook WH_KEYBOARD_LL)──► máquina de estados idle / held / locked             │
│       │ start · stop · lock · cancel                                                      │
│       ▼                                                                                   │
│  dictation   idle → recording → transcribing → idle                                       │
│       │ overlay:command ──────────────────────────────┐   ▲ níveis do microfone           │
│       ▼                                               ▼   │ (audio:level)                 │
│  audio (cpal/WASAPI)  mic → WAV 16 kHz mono     Janela OVERLAY (só exibe a pílula)        │
│       ▼                                                                                   │
│  engine ── POST /inference ──► python server.py (modelo carregado, porta livre)           │
│       │   └─ arquivos longos ─► python server.py --file (stdout em streaming)             │
│       ▼                                                                                   │
│  text: cleanTranscript + postProcess (tags de silêncio, uma linha, OpenCC p/ chinês)      │
│       ▼                                                                                   │
│  plugins.process_text  ──►  injector (SendInput + clipboard Win32, sem PowerShell)        │
│       ▼                                                                                   │
│  notes (1 JSON por nota)   jobs (fila serial)   ai (OpenAI-compatível)   integrations     │
│  config · i18n · tray · windows · updater · autostart                                     │
└───────────────────────────────────────────────────────────────────────────────────────────┘
        ▲ comandos `invoke` e eventos (window.wp, criado por wp-tauri.js)
┌───────── Janela PRINCIPAL (WebView2, HTML/CSS/JS puro) ─────────┐   ┌─ Janela oculta `plugins` ─┐
│ Notas · Importar áudio · Reunião · Configurações · Onboarding   │   │ um iframe por plugin       │
└─────────────────────────────────────────────────────────────────┘   └────────────────────────────┘
```

## Processos e janelas

| Peça | Onde | Papel |
|---|---|---|
| Processo do app | `src-tauri/src/lib.rs` | Instância única (`tauri-plugin-single-instance`), inicializa os módulos, registra os comandos e liga os eventos à UI |
| Janela principal | `src/renderer/main/` | Notas, importação, reunião, configurações, onboarding. Sem decoração nativa: a barra de título é HTML. Criada sob demanda e destruída ao fechar (o app continua na bandeja se `closeToTray`) |
| Janela overlay | `src/renderer/overlay/` | Só exibe a pílula de gravação (estados, barras de nível, bipes em Web Audio). Quem grava é o Rust. Transparente, sempre no topo, **sem foco** (a janela de destino do texto não perde o foco) |
| Janela oculta `plugins` | `src/renderer/plugins/` | Roda o código dos plugins, um `<iframe sandbox>` por plugin. Só nasce quando há plugin ativo |
| `python.exe server.py` | processo filho | faster-whisper (CPU, int8) com o modelo na memória → ditado quase instantâneo. `--threads` = núcleos físicos (máx. 8), `--beam 1` no modo **Rápido** ou `--beam 5` no **Preciso** (`transcriptionQuality`) |
| `python.exe server.py --file` | processo filho (sob demanda) | Arquivos longos (importação, reunião), com progresso e segmentos em streaming |

Todo processo do motor entra num Job Object do Windows com `KILL_ON_JOB_CLOSE`: se o app for morto, o `python.exe` morre junto.

## Fluxo de um ditado

1. **Tecla** — o módulo `hotkeys` observa o teclado (hook `WH_KEYBOARD_LL` passivo, não bloqueia a tecla) e emite `start` quando todas as teclas do atalho (1 a 3) estão apertadas.
2. **Checagem** — `dictation` confere o estado do motor. Sem motor: mostra erro no overlay e abre o onboarding.
3. **Gravação** — manda `{type:'start'}` ao overlay, que aparece sem roubar o foco, e o `audio` abre o microfone escolhido (id do endpoint do Windows): se o id salvo não existe mais, cai no padrão do sistema; se os primeiros ~700 ms vierem só com zeros, tenta de novo; se continuar mudo, mostra "Microfone sem sinal" ao soltar. O microfone abre numa thread própria (alguns drivers levam de 6 a 10 s): enquanto isso o overlay mostra "Abrindo microfone…", sem bipe nem onda, e só depois vira gravando. Os níveis RMS (um por bloco de 128 ms) chegam ao overlay pelo evento `audio:level`.
4. **Soltar** — `stop` → o Rust corta o silêncio do começo e do fim (folga de ~250 ms) e monta o WAV PCM 16-bit mono 16 kHz. O áudio vai para um arquivo temporário que nunca sai do Rust: nem o caminho chega ao renderer.
5. **Transcrição** — áudios < 350 ms (ou só silêncio) são descartados; o resto vai para o motor (POST `/inference`, `temperature` 0 sem fallback, para decodificar uma vez só).
6. **Limpeza** — `text::clean_transcript` remove `[BLANK_AUDIO]`, `(música)`, `♪` e junta tudo numa linha (evita Enter acidental em chats). Em seguida o texto passa pelos processadores dos plugins ativos.
7. **Injeção** — `injector`, direto pela API do Windows (`SendInput` e clipboard Win32, sem PowerShell):
   - `paste`: salva todo o clipboard → escreve o texto → 30 ms → Ctrl+V. O ditado termina aqui; a restauração do clipboard (após 350 ms) segue sem atrasar o ✓.
   - `type`: digita caractere a caractere com `KEYEVENTF_UNICODE`.
8. **Nota** — se `saveDictationNotes`, cria a nota (e guarda o WAV se `saveAudio`).
9. **Fim** — overlay mostra ✓ e some em 1 s.

## Importação e reunião

Nenhum áudio passa pela ponte entre o Rust e a interface: o renderer manda comandos e recebe níveis e ids de nota (contrato em [ipc.md](ipc.md)).

- **Importar**: o Rust decodifica o arquivo (mp3, m4a, wav, ogg, flac, mkv, com `symphonia`), reamostra para 16 kHz mono e enfileira em `jobs` → `server.py --file`. A nota é criada logo no início e recebe segmentos a cada ~4 s. Arrastar arquivos para a janela funciona pelo evento `tauri://drag-drop` (o Tauri trata o arraste antes do HTML).
- **Reunião**: o WebView2 não entrega o som do sistema, então o Rust captura o loopback do dispositivo de saída padrão (WASAPI) e o microfone opcional, em duas trilhas (L = microfone, R = sistema), gravadas em streaming. Ao parar, as trilhas são mixadas e normalizadas e viram um job com o áudio preservado. Limite de 4 h.

## Onde ficam os dados

Tudo em `%APPDATA%\speaktoall\` (a mesma pasta do app Electron, para as notas, o modelo e as configurações sobreviverem à troca; `SPEAKTOALL_DATA_DIR` troca a pasta em desenvolvimento e testes):

| Caminho | Conteúdo |
|---|---|
| `settings.json` | Configurações (merge sobre os padrões de `config.rs`) |
| `notes/<id>.json` | Uma nota por arquivo |
| `audio/` | WAVs guardados (reuniões, ditados com `saveAudio`) |
| `bin/fw/` | Runtime do motor: Python embutido, faster-whisper, `server.py` e `VERSION` |
| `models/fw-<id>/` | Modelos CTranslate2 baixados do Hugging Face (`model.bin`, `config.json`, tokenizer, vocabulário) |
| `tmp/` | WAVs temporários de jobs |
| `plugins/<id>/` | Plugins instalados (ver [plugins.md](plugins.md)) |
| `plugin-data/<id>.json` | Dados salvos por cada plugin |
| `plugins-catalog.json` | Último catálogo da loja |

O cache do WebView2 fica em `%LOCALAPPDATA%\com.lucastrombini.speaktoall` (é o único dado que o desinstalador do app apaga). O `server.py` e os arquivos de idioma vão como recursos do instalador, ao lado do executável (`fw\server.py` e `locales\`). Notas enviadas ao Obsidian são gravadas na pasta escolhida pelo usuário (de preferência um vault), fora da pasta de dados (ver [integracoes.md](integracoes.md)).

## Segurança

- Cada janela tem uma **capability** própria (`src-tauri/capabilities/`): a principal só chama os comandos listados nela, o overlay só escuta eventos e esconde a pílula, e a janela `plugins` só vê a API de plugins (`plugin_*`), sem `core:event` e sem nenhum comando geral do app.
- O código dos plugins roda em `<iframe sandbox="allow-scripts">` (origem opaca, sem `__TAURI__`): só fala com o app por `postMessage` e não vê a página host nem outros plugins (detalhes em [plugins.md](plugins.md)).
- `open_external` aceita apenas `http(s)://`. O `window.wp.on` só aceita os eventos da allowlist de `wp-tauri.js`.
- `aiApiKey` fica em `settings.json` em texto puro e não aparece em `getSettings()` dos plugins.
- A gravação no vault do Obsidian limpa os nomes, ignora `..` e confere se o destino está dentro da pasta escolhida.
- As atualizações do app são conferidas com uma assinatura minisign (chave pública em `tauri.conf.json`) antes de instalar. O instalador ainda não tem assinatura Authenticode (o SmartScreen mostra "editor desconhecido").

## Solução de problemas: microfone

- **Funciona sozinho, mas não com o Discord/Teams aberto**: o app abre o microfone em modo compartilhado do WASAPI, sem processamento. Se ainda falhar, abra *Painel de Som → Gravação → (seu mic) → Propriedades → Avançado* e desmarque **"Permitir que aplicativos assumam o controle exclusivo deste dispositivo"**.
- **Volume cai quando o Discord está em call**: em *Painel de Som → Comunicações*, escolha **"Não fazer nada"**.
- **Gravou o mic errado**: o mic escolhido não foi encontrado (o id mudou ao trocar de porta USB). Escolha de novo em Configurações.
- **O overlay fica em "Abrindo microfone…"**: alguns drivers (Intel Smart Sound) e antivírus (o Kaspersky pergunta antes de liberar o microfone) demoram para abrir o dispositivo. Responda ao aviso do antivírus; uma abertura presa não bloqueia as próximas tentativas.

## Solução de problemas: motor

- **Por que faster-whisper e não whisper.cpp**: até a 0.1.11 o motor era o `whisper-server.exe` do whisper.cpp. No Windows 11 com o *Controle Inteligente de Aplicativos* (Smart App Control) ligado, executáveis sem assinatura e sem reputação são bloqueados (código de saída `0xC0E90002`), e o ditado parava. O `python.exe` oficial é assinado pela Python Software Foundation e o `ctranslate2.dll` é liberado pela reputação do arquivo, por isso as versões do runtime são fixas (ver [desenvolvimento.md](desenvolvimento.md#runtime-do-motor-faster-whisper)). Ao atualizar de uma versão com o whisper.cpp, o app apaga `bin/whisper/` e os `models/ggml-*.bin` antigos e pede para baixar o motor novo.
- **"O Windows bloqueou o motor (Controle Inteligente de Aplicativos)"**: não deveria acontecer com o runtime atual. Se aparecer depois de mudar as versões em `scripts/fw-runtime/requirements.txt`, alguma DLL nova ainda não tem reputação: volte para as versões anteriores.
- **Só CPU**: o motor roda na CPU (int8). No modelo `small`, ~1,8 s para 7,6 s de áudio num notebook de 4 núcleos; o `large-v3-turbo` leva quase o tempo do próprio áudio.
- **Download com antivírus que inspeciona HTTPS**: o cliente HTTP usa as raízes de certificados do Windows, então a inspeção do antivírus costuma passar.
- **Instalação concorrente**: só existe uma instalação por vez (a segunda chamada recebe o resultado da primeira), e o motor não sobe durante a instalação.
