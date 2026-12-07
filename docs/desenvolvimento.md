# Desenvolvimento

O app é um Tauri 2 (Rust + WebView2). Requisitos: Windows 10/11 x64, [Rust](https://rustup.rs) estável com o alvo MSVC, o `tauri-cli` (`cargo install tauri-cli --version "^2" --locked`) e Node.js 22+ (o projeto usa 24, ver `.nvmrc`) só para os testes e para a paridade com o código de referência.

## Rodar

```bash
npm install                 # só ferramentas de teste (gifenc, opencc-js); o app não tem dependências de Node
cd src-tauri
SPEAKTOALL_DATA_DIR=/caminho/temporario cargo tauri dev   # abre a janela principal (ou: cargo run)
cargo run -- --hidden       # começa só na bandeja
cargo test                  # inclui a paridade com o código de referência (precisa do Node)
cargo clippy --all-targets -- -D warnings
```

Em máquinas com pouca memória, limite os compiladores: `cargo test -j 2`, `CARGO_BUILD_JOBS=2 cargo tauri build ...`.

- **Pasta de dados:** `%APPDATA%\speaktoall`. Use `SPEAKTOALL_DATA_DIR` para não mexer nas configurações reais (nem nas do app instalado, que usa a mesma pasta). Na primeira execução o assistente detecta o hardware e baixa o motor e o modelo para lá.
- **Ponte:** `src/renderer/common/wp-tauri.js` cria o `window.wp` (a única ponte do app; contrato em [ipc.md](ipc.md)). Canal `notes:get` → comando `notes_get`. Comando novo = função `#[tauri::command]` + `generate_handler` em `lib.rs` + `build.rs` + capability em `src-tauri/capabilities/` + método em `wp-tauri.js` (e no mock).
- **Barra de título:** a janela não tem decoração nativa; os botões minimizar/maximizar/fechar são HTML e só aparecem com a classe `tauri` no `<html>`. F11 alterna a tela cheia e Esc sai dela; sair da tela cheia por aí grava `windowMode: 'windowed'`.
- **Paridade no CI:** com `CI` ou `SPEAKTOALL_REQUIRE_NODE` definido, os testes de paridade falham se o Node não rodar (sem isso, ficam sem efeito).

## Só a interface (sem o app)

Abra `src/renderer/main/index.html` num navegador. Sem o `__TAURI__`, o `wp-mock.js` cria um `window.wp` falso com notas de exemplo e download/transcrição/chat/reunião simulados. A faixa da barra de título aparece, mas os botões não fazem nada.

Overlay isolado: `src/renderer/overlay/overlay.html?preview=recording` (também `transcribing`, `done`). Dentro do app: **Configurações → Pré-visualizar overlay**.

## Instalador, atualização e release

```bash
cd src-tauri
# Chave privada do atualizador (fora do repositório). Sem senha, a variável fica vazia.
export TAURI_SIGNING_PRIVATE_KEY_PATH="$USERPROFILE/.tauri/speaktoall.key" TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
CARGO_BUILD_JOBS=2 cargo tauri build --bundles nsis
```

Gera, em `src-tauri/target/release/bundle/nsis/`, o `SpeakToAll_<versão>_x64-setup.exe` e o `.exe.sig` (assinatura minisign que o app confere antes de instalar). Sem a chave, o build falha no fim, depois de criar o instalador.

- **Instalador NSIS** (`bundle.windows.nsis` em `tauri.conf.json`): por usuário (`%LOCALAPPDATA%\SpeakToAll`, sem admin), escolha de pasta, atalhos no menu Iniciar e na área de trabalho com o nome `SpeakToAll`, "Executar SpeakToAll" no fim, ícone e imagem lateral de `build/` (`installerSidebar.bmp`, 164x314), idioma pelo do Windows (pt-BR, en ou zh-CN). WebView2 ausente é baixado pelo bootstrapper da Microsoft. O `fw/server.py` (de `src-tauri/resources/`) e os `locales/` vão como recursos (`bundle.resources`).
- **Transição do Electron** (`build/installer-hooks.nsh`, hook `NSIS_HOOK_PREINSTALL`): se existir a instalação por usuário do Electron (chave de desinstalação `3ec74274-66a8-519e-9e96-f771a1fd0f15`, o UUID v5 do appId), o instalador encerra os processos dela, roda o `Uninstall SpeakToAll.exe /S /KEEP_APP_DATA --updated` esperando o fim e remove a pasta. `%APPDATA%\speaktoall` nunca é tocado, nem pelo desinstalador do app (a caixa "apagar dados" dele só limpa as pastas `com.lucastrombini.speaktoall`, que guardam o cache do WebView2).
- **Início com o Windows:** o valor do Electron em `HKCU\...\Run` (`com.lucastrombini.speaktoall`) é removido por `src-tauri/src/autostart.rs` e o do app (`SpeakToAll` com `--hidden`) é gravado de acordo com `startWithWindows`. Só no app instalado; `cargo run` não mexe no registro.
- **Atualizador** (`src-tauri/src/updater.rs`): lê `https://github.com/LucasTrombiniBatista/SpeakToAll/releases/latest/download/latest.json`, checa no início e a cada 6 h (`autoCheckUpdates`), baixa sozinho e confere a assinatura; "Reiniciar e instalar" roda o instalador em modo silencioso (`/S`) e reabre o app. Não instala ao sair, só quando o usuário pede. Em `cargo run` fica `unsupported`; para testar com um `latest.json` local use um build de debug com `SPEAKTOALL_UPDATE_URL=http://127.0.0.1:<porta>/latest.json` (a variável é ignorada nos builds de release).
- **Chave de atualização:** o par minisign é gerado com `cargo tauri signer generate -w %USERPROFILE%\.tauri\speaktoall.key`. A chave pública está em `plugins.updater.pubkey` do `tauri.conf.json`; a privada **nunca** entra no repositório. Perdê-la impede publicar atualizações para quem já instalou (seria preciso um instalador novo com outra chave pública). Isto não substitui a assinatura Authenticode (o instalador continua sem assinatura: o SmartScreen mostra "editor desconhecido" na primeira instalação).
- **Release** (`.github/workflows/release-tauri.yml`): disparado por tag `v0.2.*` (ou manualmente). Confere que a tag, o `tauri.conf.json` e o `Cargo.toml` têm a mesma versão, roda os testes, e o `tauri-apps/tauri-action` publica instalador, `.sig` e `latest.json` no Release; depois o workflow gera e anexa o `latest.yml` (ponte, abaixo). Secrets do repositório: `TAURI_SIGNING_PRIVATE_KEY` (o **conteúdo** do arquivo `speaktoall.key`) e `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` (vazio se a chave não tem senha). Para publicar: subir a versão em `tauri.conf.json`, `Cargo.toml` e `package.json`, abrir a PR, e criar a tag no merge commit. Push comum na `main` **não** gera atualização. O repositório precisa ser público para o app ler os Releases.
- **Versão:** o Tauri começou na `0.2.0`; as tags `v0.2.*` são do `release-tauri.yml`.

Dados do usuário (configurações, notas, motor e modelos) ficam em `%APPDATA%\speaktoall` e sobrevivem às atualizações.

### Ponte para quem está no Electron (`latest.yml`)

Os clientes 0.1.x (Electron) atualizam pelo `electron-updater`, que lê o `latest.yml` do último Release do GitHub e roda o instalador apontado nele. Sem lançar uma nova versão Electron, o `release-tauri.yml` anexa ao mesmo Release um `latest.yml` no formato do electron-builder apontando para o `SpeakToAll_<v>_x64-setup.exe` do Tauri:

```bash
node scripts/gerar-latest-yml.js src-tauri/target/release/bundle/nsis/SpeakToAll_0.2.0_x64-setup.exe latest.yml
```

O script (`scripts/gerar-latest-yml.js`, testado em `test/latest-yml.test.js`) escreve `version`, `files[url, sha512 (base64), size]`, `path`, `sha512` e `releaseDate`. O `url` é só o nome do arquivo: o `electron-updater` o resolve em `releases/download/<tag>/<nome>`. O que foi conferido no `electron-updater` 6.8.11 (`NsisUpdater`):

- O download é verificado pelo `sha512` do `latest.yml`. Sem blockmap (`.blockmap` não existe para o instalador do Tauri), ele tenta o download diferencial, falha e cai no download completo (no log aparece um erro de blockmap; é esperado).
- A verificação de assinatura do instalador só acontece se o `app-update.yml` do app instalado tiver `publisherName`; o app não é assinado, então não tem (o mesmo vale para o instalador novo).
- O instalador é executado com `--updated`, `/S` (atualização silenciosa) e, quando o usuário clica em "Reiniciar agora", `--force-run`. O NSIS do Tauri ignora `--updated` e aceita `/S`; só reabre o app com `/R`, por isso `build/installer-hooks.nsh` (hook `NSIS_HOOK_POSTINSTALL`) abre o app quando a instalação silenciosa recebe `--force-run`. Sem `--force-run` (atualização "ao sair") o app não reabre, como no electron-builder.
- O hook `NSIS_HOOK_PREINSTALL` remove o Electron (processos, desinstalador com `/KEEP_APP_DATA`, atalhos e o valor do Run) antes de copiar os arquivos novos.

Testar o hook sem tocar na instalação real: compile um `.nsi` mínimo com o macro `NSIS_HOOK_POSTINSTALL` (trocando o `nsis_tauri_utils::RunAsUser` por um arquivo marcador) com o `makensis` do cache do Tauri (`%LOCALAPPDATA%\tauri\NSIS`) e rode com `--updated /S --force-run`. **Nunca** rode o instalador gerado sobre a instalação real: o hook remove o Electron e o instalador grava os atalhos e o `Run` do usuário.

## Testar partes do backend

Os módulos Rust têm testes unitários e de integração (`cargo test`). Para o motor de reconhecimento, o `server.py` pode ser testado sozinho com o runtime instalado pelo app (`%APPDATA%\speaktoall\bin\fw`):

Gerar um WAV de teste com a voz do Windows (PowerShell):

```powershell
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
$s.SelectVoice('Microsoft Maria Desktop')
$f = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000, 'Sixteen', 'Mono')
$s.SetOutputToWaveFile("$PWD\teste.wav", $f); $s.Speak('Olá, isto é um teste.'); $s.Dispose()
```

Testar o servidor direto (suba o `python server.py --model <pasta do modelo> --port <porta>` e):

```bash
curl 127.0.0.1:<porta>/inference -F file=@teste.wav -F response_format=json
```

### Testar a integração com o Obsidian

`src-tauri/src/integrations/obsidian.rs` tem testes com pastas temporárias (`cargo test obsidian`). Na interface, aponte a pasta para um vault de teste (`mkdir -p /tmp/vault/.obsidian`).

## Armadilhas conhecidas

- **Overlay precisa de janela sem foco** (`focusable(false)`, mostrar sem ativar), senão o foco sai do app de destino e o Ctrl+V cai no lugar errado.
- **`SendInput` com struct errada retorna 0 em silêncio**: a union de `INPUT` precisa de `MOUSEINPUT` (40 bytes em x64). Há um teste que confere o tamanho.
- **O Whisper imita o estilo do prompt**: prompt sem pontuação gera texto sem pontuação.
- **Clipboard**: esperar ~350 ms antes de restaurar, senão o destino cola o conteúdo antigo.
- **Parar o servidor antes de reinstalar**: o Windows trava o `python.exe` e as DLLs em uso (a instalação espera o processo sair).
- **Elementos com `display:flex` ignoram `hidden`**: `tokens.css` força `[hidden]{display:none!important}`.
- **Todas as janelas do app precisam dos mesmos argumentos do WebView2** (`windows::BROWSER_ARGS`) na mesma pasta de dados; senão a segunda janela não abre.

## Pendências

- O motor roda só na CPU; o faster-whisper suporta CUDA, mas as bibliotecas da NVIDIA somam ~1 GB ao download.
- Cancelamento de download no meio não testado.
- O instalador não tem assinatura Authenticode (D8 em [migracao-tauri.md](migracao-tauri.md)): o SmartScreen pode pedir "Executar assim mesmo".
- Integrações: só Obsidian por enquanto; Notion e outros estão planejados (ver [integracoes.md](integracoes.md)).

## Capturas do README

As imagens e GIFs de `docs/media/` saem dos renderers com o mock (`wp-mock.js`, só dados falsos). O script usa o Electron só como navegador de captura offscreen (não é dependência do projeto). Depois de mudar a interface, regenere e versione:

```bash
npm ci
npx -p electron electron scripts/capturar-midia.js   # docs/media/*.png e *.gif
```

## Pílula com fundo preto

Se aparecer um retângulo preto em volta da pílula sobre algum app, confira em `src-tauri/src/overlay.rs` que a janela overlay é transparente (`transparent(true)`, sem sombra) e que ela só é mostrada depois de carregar. Se persistir só sobre apps com aceleração de GPU, teste os argumentos do WebView2 em `windows::BROWSER_ARGS`.

## Runtime do motor (faster-whisper)

O motor é o [faster-whisper](https://github.com/SYSTRAN/faster-whisper) rodando num Python embutido (o porquê está em [arquitetura.md](arquitetura.md#solução-de-problemas-motor)). O `python.exe` oficial é assinado, e o `ctranslate2.dll` é liberado pela reputação do arquivo.

- `src-tauri/resources/fw/server.py`: servidor local (`/health`, `/inference`) e modo arquivo (`--file`), (segmentos `[hh:mm:ss.mmm --> …]`, `progress = N%` e um JSON no fim). Vai dentro do instalador (`fw\server.py`) e vale mais que o do runtime baixado.
- `scripts/fw-runtime/build.ps1`: monta `sta-fw-runtime-win64.zip` (~96 MB), com o Python embutido 3.12, as dependências de `scripts/fw-runtime/requirements.txt` (versões **fixas**), o `server.py` e um `VERSION`.
- Publicar: `git tag fw-runtime-vN && git push origin fw-runtime-vN`. O workflow `.github/workflows/fw-runtime.yml` monta o pacote, faz um teste com o modelo `tiny` e cria um **pré-release** (o `/releases/latest` ignora pré-releases, então o atualizador do app não o confunde com uma versão). Depois, suba `RUNTIME_VERSION` em `src-tauri/src/engine/mod.rs`, e o app baixa o pacote novo uma vez.
- Antes de mudar qualquer versão em `requirements.txt`, teste num PC com o Controle Inteligente de Aplicativos ligado: um hash novo pode não ter reputação e ser bloqueado.

```powershell
powershell -File scripts/fw-runtime/build.ps1 -Out dist/fw-runtime   # monta localmente
```

## Testes automatizados

```bash
npm test                      # node --test test/*.test.js: dicionários de idioma, catálogo, latest.yml, lógica de referência
cd src-tauri && cargo test    # unitários, integração e paridade com o código de referência
cargo clippy --all-targets -- -D warnings
```

- `test/*.test.js`: `i18n` (as chaves de `pt-BR.json` e `en.json` batem e toda chave usada na interface e no Rust existe), `latest-yml` (o gerador da ponte) e testes da lógica de referência (`ai`, `catalogo`, `engine`, `obsidian`).
- `test/reference/`: **cópia congelada do código JS do app Electron** (`ai.js`, `config.js`, `notes.js`, `engine.js`, `audio.js`, `integrations/obsidian.js`, `plugins/*.js`). Não faz parte do app. Os `src-tauri/tests/compat_*.rs` rodam estes arquivos no Node e comparam com a saída dos módulos Rust (texto gravado em disco, mensagens de erro, corte de silêncio e WAV byte a byte, validação de manifest...). Ficaram como arquivos de referência, e não como valores fixos, porque a comparação cobre entradas geradas na hora; não os edite (um teste de paridade que muda junto com o código não prova nada).
- `src-tauri/tests/` também tem testes com servidores falsos (motor, GitHub, atualizador) e com a janela dos plugins; nenhum abre microfone nem injeta tecla.

## Desempenho da transcrição

- **Velocidade** (Configurações → Motor): *Rápido* (greedy, padrão) ou *Preciso* (beam search 5, de 3 a 5x mais lento na CPU).
- **Threads**: o motor usa os núcleos físicos (`núcleos lógicos / 2`, máximo 8). Valores maiores salvos em `settings.json` são limitados, porque o hyperthreading deixa o whisper mais lento.
- **Modelo**: o `small` é o recomendado (rápido na CPU); o `large-v3-turbo` é mais preciso, mas leva quase o tempo do próprio áudio na CPU.
- **Palavras cortadas**: os segmentos são juntados com o texto cru do whisper (`text::join_segments`), para não aparecer "be m" no lugar de "bem".
