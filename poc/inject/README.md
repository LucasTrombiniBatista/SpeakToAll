# PoC Fase 0 — injeção de texto em Rust (`SendInput` + clipboard Win32)

Prova de conceito do item "Injeção" do plano `docs/migracao-tauri.md`: substitui `src/main/injector.js` + `injector.ps1`
(PowerShell persistente) por Rust puro com a crate `windows`, sem processo extra.
Crate isolada (`[workspace]` vazio no `Cargo.toml`); não toca em nada fora de `poc/inject/`.

## O que está implementado

| Item | Como |
|---|---|
| Modo `paste` | **Snapshot completo** do clipboard numa única seção `OpenClipboard` (`EnumClipboardFormats`, todos os formatos baseados em `HGLOBAL`, ver abaixo), grava o texto, espera 30 ms, solta modificadores presos, envia o atalho de colar e restaura 350 ms depois **no worker**, sem segurar o chamador (`inject()` volta assim que o atalho sai, igual ao `onPasted` do Electron). `OpenClipboard` com retry (25 x 12 ms). |
| Modo `type` | `SendInput` com `KEYEVENTF_UNICODE`, uma unidade UTF-16 por tecla (emoji = par substituto = 2 teclas), em lotes configuráveis (`Options::type_chunk_units`, padrão 32; pausa de 2 ms entre lotes). Um lote nunca separa um par substituto. `\n` vira Enter; `\r` e `\0` são descartados. |
| Fila serial | Um thread worker consome um canal; injeções concorrentes nunca se intercalam. A restauração do clipboard fica na fila (mesmo comportamento do Electron). O worker acorda por `MsgWaitForMultipleObjects` (evento sinalizado por `submit` + mensagens de janela), sem polling. Cada job roda sob `catch_unwind`; se o worker morrer, o próximo `submit` recria o worker. |
| Timeout | `inject_with`, `flush` e os helpers de clipboard esperam no máximo 30 s (`INJECT_TIMEOUT_MS`, como o Electron). Estourou: o worker é marcado como cancelado (jobs velhos dele são descartados se ele destravar), o handle do evento é fechado quando o worker sai, e o próximo `submit` cria um worker novo. |
| `sizeof(INPUT)` | `assert_eq!(size_of::<INPUT>(), 40)` no x64 (28 no x86), checado na criação da fila, no `--selftest` e em teste unitário. |
| Janela alvo | `Options::target` (HWND capturado na hora da hotkey). Antes de enviar teclas confere se o foreground é o alvo; se não, tenta `SetForegroundWindow` (150 ms) e senão devolve erro. Se o alvo tiver **integrity level maior** que o nosso (`TokenIntegrityLevel`, comparação de RIDs), devolve erro **sem tocar no clipboard**. Se a consulta falhar (processo protegido), registra em stderr e **tenta injetar mesmo assim**. `ensure_foreground` raramente consegue recuperar o foco (o Windows trava `SetForegroundWindow` de quem não é o foreground): o valor dele é **detectar** a perda de foco e devolver erro em vez de digitar na janela errada. O overlay do app precisa ser criado com `WS_EX_NOACTIVATE`, senão ele mesmo rouba o foreground do app de destino. Sem `target` usa o foreground do momento. |
| Atalho por janela | Padrão Ctrl+V. Mapa configurável por classe de janela ou nome do exe (`set_paste_combo`): `ConsoleWindowClass` (conhost legado e novo), `mintty` e `PuTTY` → Shift+Insert; `CASCADIA_HOSTING_WINDOW_CLASS` (Windows Terminal) → Ctrl+V. Também existe `CtrlShiftV`. |
| Modificadores presos | Antes de colar/digitar espera até 300 ms (com pump) as teclas Shift/Ctrl/Alt/Win saírem (`GetAsyncKeyState`); se continuarem, injeta KEYUP. Antes de soltar Alt/Win faz um toque em `VK_NONAME` (0xFC) para o Windows não abrir menu/Iniciar. |
| `SendInput` parcial | Se aceitar menos eventos que o lote, envia KEYUP de toda tecla que estava "down" no lote (Ctrl/V/Shift nunca ficam presos) e devolve o erro. |
| scan codes | Teclas virtuais levam `wScan` via `MapVirtualKeyW` (+ flag extended para Insert etc.). |
| Fora do Win+V | Toda gravação nossa leva `ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory=0` e `CanUploadToCloudClipboard=0`: o texto temporário não entra no histórico (Win+V) nem na nuvem. A restauração também leva as marcas (o conteúdo original, que já estava no histórico, não vira entrada duplicada). **Efeito colateral:** o conteúdo restaurado fica invisível para gerenciadores de clipboard como o Ditto (que respeitam essas marcas) e para o Win+V; se isso incomodar, restaurar sem as marcas (mas aí o conteúdo antigo reentra no histórico como item novo). |
| Restauração sem corrida | `restore_if_unchanged`: abre o clipboard, confere `GetClipboardSequenceNumber` **com ele aberto** e só então esvazia e grava, tudo na mesma seção crítica. Se o usuário copiou algo nos 350 ms, não restaura. |
| Robustez de memória | Blocos `GlobalAlloc` são liberados em falha de `GlobalLock`/`SetClipboardData`; a leitura limita a varredura do NUL ao `GlobalSize`; falha de `GlobalLock` na leitura é **erro** (nunca "vazio" que apagaria o clipboard); janela dona do clipboard que não pode ser criada propaga o erro (nenhum job é aceito com dono nulo). |

API (`src/lib.rs`): `inject(text, Mode)`, `inject_with(text, &Options)`, `inject_async[_with]` (devolve `Receiver`), `flush()`,
`set_paste_combo`, `clipboard_get/set`, `clipboard_get_formats/set_formats` (todos executam no worker).

### O worker precisa bombear mensagens

Quando outro app chama `EmptyClipboard`, o Windows envia `WM_DESTROYCLIPBOARD` (síncrono) à janela dona do clipboard.
Se a thread dona não bombeia mensagens, **o outro app trava até ~5 s** (reproduzido: um `inject()` levou 5,3 s porque o
dono anterior do clipboard era uma janela sem message loop). Por isso o worker é dono de uma janela message-only e
**todas** as esperas dele (30 ms, 350 ms, retry do clipboard, pausas entre lotes, espera por modificadores) usam
`sleep_pumping` (`MsgWaitForMultipleObjects` + `PeekMessage/DispatchMessage`); não há `thread::sleep` no worker.
No app Tauri isso precisa ser mantido (ou rodar o clipboard em thread própria com message loop).

### Formatos de clipboard

Salvos e restaurados: todos os formatos baseados em `HGLOBAL` (texto, HTML, RTF, `CF_DIB`/`CF_DIBV5`, `CF_HDROP`, `Preferred DropEffect`,
formatos registrados de apps como Office/Figma...), copiando `GlobalSize` bytes de cada.
**Não** copiados: handles GDI/metafile (`CF_BITMAP`, `CF_PALETTE`, `CF_ENHMETAFILE`, `CF_METAFILEPICT`; para imagem o Windows
recria `CF_BITMAP` a partir do `CF_DIB`), formatos sintetizados (`CF_TEXT`, `CF_OEMTEXT`, `CF_LOCALE`), variantes de exibição
(`0x80..0x8E`), faixa `GDIOBJ` (`0x300..0x3FF`) e nossas próprias marcas. Formatos de **renderização atrasada** são
materializados na hora do snapshot (o app dono recebe `WM_RENDERFORMAT`; pode ser lento para dados grandes). Formatos privados `CF_PRIVATEFIRST..LAST` (`0x200..0x2FF`) também são pulados (o handle pode não ser `HGLOBAL`). Teto de **64 MB**:
acima disso o snapshot cai para "só texto" (se não havia texto, o clipboard fica vazio depois). Como `GlobalSize` pode arredondar
para cima, o dado restaurado pode ter alguns bytes zero a mais no fim (inofensivo para DIB/HDROP/texto).
**Custo do snapshot:** há um orçamento de **150 ms** (`SNAPSHOT_BUDGET_MS`); se estourar, o que já foi lido é mantido, o snapshot é marcado como parcial (log) e a colagem segue (os formatos restantes não serão restaurados).
O último snapshot completo fica em **cache por `GetClipboardSequenceNumber`**: ditados seguidos sem o usuário copiar nada reaproveitam o snapshot (a restauração bem-sucedida também re-registra o cache), e snapshots parciais nunca são cacheados.
`prefetch_snapshot()` dispara o snapshot em segundo plano; **chame no aperto da hotkey** (enquanto o usuário fala) para o `paste` encontrar o snapshot pronto.
Se o formato lido falhar (`GlobalLock`), ele é descartado e o snapshot é marcado como parcial (log em stderr); se for o
texto, a colagem é abortada sem tocar no clipboard.

## Como rodar

```powershell
cd poc/inject
cargo test                                   # 12 testes unitários (+1 `#[ignore]` que mexe no clipboard real: `cargo test -- --ignored`)
cargo clippy --all-targets                   # sem avisos
cargo build --release
.\target\release\inject-poc.exe --selftest   # teste de ponta a ponta; exit 0 = PASS, 1 = FAIL
.\target\release\inject-poc.exe --text "olá 😀" --mode type --delay-ms 3000   # injeta no app em foco após 3 s
```

O `--selftest` cria uma janela Win32 própria (top-level com controle `EDIT` multilinha, mais confiável que o Notepad
empacotado do Windows 11), a coloca em foco, grava um clipboard sentinela e, para cada modo, injeta
`olá ção 你好 😀 "aspas"`, lê o controle com `WM_GETTEXT`, compara e confere que o clipboard voltou ao sentinela.
Também dispara 6 injeções concorrentes (3 `type` + 3 `paste`) e verifica que nenhum token foi intercalado.

## Saída real (Windows 11 10.0.26300, x64, release)

```
sizeof(INPUT) = 40 (ok)
[PASS] paste: janela de teste em foco
[PASS] paste: inject retornou Ok - Ok(())
[PASS] paste: texto no controle - inject()=45 ms, +16 ms ate o texto aparecer; lido="olá ção 你好 😀 \"aspas\"" (21 unid. UTF-16)
[PASS] paste: clipboard restaurado ao sentinel - total ate fila vazia=399 ms; clipboard=Some("SENTINEL-29832-clipboard ✓")
[PASS] type: janela de teste em foco
[PASS] type: inject retornou Ok - Ok(())
[PASS] type: texto no controle - inject()=31 ms, +36 ms ate o texto aparecer; lido="olá ção 你好 😀 \"aspas\"" (21 unid. UTF-16)
[PASS] type: clipboard restaurado ao sentinel - total ate fila vazia=68 ms; clipboard=Some("SENTINEL-29832-clipboard ✓")
[PASS] formatos: paste com clipboard = imagem DIB + arquivos HDROP - inject=Ok(()); texto colado=true
[PASS] formatos: DIB restaurado - 56 bytes
[PASS] formatos: HDROP restaurado - 68 bytes
[PASS] formatos: texto colado nao ficou no clipboard
[PASS] fila: 6 injecoes concorrentes sem intercalar - tentativa 1; 1468 ms; len=270/270; em foco ao final=true; texto="[T0:abcdefghijabcdefghijabcdefghijabcdefghij][T1:abcdefghijabcdefghijabcdefghijab..."
[PASS] fila: clipboard restaurado ao sentinel - clipboard=Some("SENTINEL-29832-clipboard ✓")
PASS
```

`cargo test`: `12 passed; 0 failed; 1 ignored` (o ignorado é `clipboard_roundtrip`, que mexe no clipboard real; rode com `-- --ignored`).
`cargo clippy --all-targets`: sem avisos. Selftest após as correções: 6 execuções seguidas com PASS (exit 0) depois que o Gerenciador de Tarefas saiu do primeiro plano.

### Tempos (selftest, texto de 21 unidades UTF-16)

| Modo | `inject()` volta em | Texto visível no controle | Fila livre (clipboard restaurado) |
|---|---|---|---|
| `paste` | ~35-45 ms (30 ms de espera + SendInput) | +15-20 ms depois | ~390-400 ms |
| `type` | ~30-55 ms | +35-70 ms depois | ~70-140 ms |

`type` em texto longo: 32 unidades por lote + 2 ms de pausa; não foi benchmarkado com ditados longos.

## Resultado honesto: o selftest é sensível ao foco do desktop

`SendInput` vai para a janela em foco, então o teste só é válido se a janela de teste **mantiver** o foco.
Durante esta revisão o **Gerenciador de Tarefas** (elevado, "sempre visível" por padrão) ficou em primeiro plano por vários minutos
e o selftest falhou em todas as execuções nesse período, nas verificações "janela de teste em foco" (o teste aborta antes de enviar
qualquer tecla): o Windows não deixa um processo não elevado tomar o foreground de um elevado, e o UIPI bloquearia o `SendInput`
de qualquer forma. Tentativas de contorno (`AttachThreadInput`, `SwitchToThisWindow`, clique de mouse na janela de teste) não
resolveram; o teste só voltou a passar quando o Gerenciador de Tarefas saiu do primeiro plano. Antes, em 10 execuções, 8 PASS e 2 FAIL pelo
mesmo motivo. Em outra rodada um espaço extra apareceu ao final do texto (`len=271/270`), quase certamente uma tecla do
usuário durante o teste. O teste concorrente repete até 3 vezes **somente** quando detecta perda de foco.
Para um resultado limpo: feche o Gerenciador de Tarefas e não mexa no teclado durante os ~5 s do teste.
Um toque em ALT para forçar o foco deixa a janela em modo de menu e engole o primeiro Ctrl+V; não usar (o fallback do teste usa VK_NONAME entre o down/up do clique, ver `main.rs`).

## Checklist manual (não automatizado)

Rodar `inject-poc.exe --text "olá ção 你好 😀 \"aspas\"" --mode paste --delay-ms 4000` (e `--mode type`) e, nos 4 s, clicar no campo de texto:

- [ ] Chrome: campo de texto de página e barra de endereço; também um `contenteditable` (Gmail/Docs).
- [ ] Discord (Electron): caixa de mensagem; emoji no modo `type` e no `paste`.
- [ ] VS Code: editor e terminal integrado (o terminal pode tratar Ctrl+V de forma diferente; testar os dois modos).
- [ ] Notepad (Win11 empacotado) e Bloco de Notas clássico/WordPad.
- [ ] Apps rodando **como administrador** (ex.: Gerenciador de Tarefas, cmd/PowerShell elevados, instaladores): **limitação UIPI** — um processo
      não elevado não consegue enviar `SendInput` para janela de integridade maior; os eventos são descartados silenciosamente
      (`SendInput` até retorna o nº de eventos, sem erro) e o texto simplesmente não aparece. Vale o mesmo para o Electron atual.
      Agora o injetor detecta alvo elevado (`TokenIntegrityLevel`) e devolve erro sem tocar no clipboard; a UI deveria avisar o usuário. Rodar o app elevado não é recomendado.
- [ ] Apps com `type` lento ou que perdem teclas (jogos, VMs/RDP, apps com hook de teclado): ajustar `TYPE_CHUNK_UNITS`/`TYPE_CHUNK_PAUSE_MS`.
- [ ] Clipboard: copiar uma imagem (print) e arquivos no Explorer, ditar com `paste`, conferir que voltam (o selftest cobre DIB + HDROP sintéticos).
- [ ] Win+V: o texto ditado **não** pode aparecer no histórico do clipboard.
- [ ] Terminais: Windows Terminal/cmd (Ctrl+V), mintty/PuTTY (Shift+Insert).
- [ ] Segurar a hotkey de ditado (ex.: Ctrl+Alt) enquanto o texto é colado: nenhum menu/Iniciar deve abrir e nenhuma tecla deve ficar presa.
- [ ] Copiar algo durante os 350 ms: a cópia do usuário deve ser preservada (restauração é ignorada).

## Problemas conhecidos / pendências

- A checklist manual acima **não foi executada** (Chrome, Discord, VS Code, terminais, apps elevados reais); só o selftest automatizado e os testes unitários rodaram.
  A lógica de modificadores presos (`release_held_modifiers`), o mapa Shift+Insert (mintty/PuTTY) e a detecção de alvo elevado estão cobertas só por teste unitário/compilação, não por um app real.
- Imagens com handles GDI sem versão DIB, formatos acima de 64 MB e formatos de renderização atrasada lentos continuam sendo limitações (ver "Formatos de clipboard").
- Alvo com integrity level maior devolve erro (antes de tocar no clipboard); se o token do alvo for inacessível, o injetor apenas registra e tenta injetar (UIPI pode descartar os eventos em silêncio nesse caso).
- Teste automatizado depende de desktop interativo e sem roubo de foco (não roda em CI headless).
