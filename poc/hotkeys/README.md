# PoC Fase 0: hotkeys globais em Rust

Prova de conceito da migração Electron -> Tauri 2 (ver `docs/migracao-tauri.md` na branch `docs/plano-tauri`).
Substitui `src/main/hotkeys.js` (uiohook-napi) por um hook `WH_KEYBOARD_LL` via crate `windows`, sem mexer em nada fora de `poc/hotkeys/`.

## Estrutura

| Arquivo | O que é |
| --- | --- |
| `src/keys.rs` | Códigos no formato uiohook (a tabela de `UiohookKey`), rótulos ("Ctrl+Shift+Space"), parser da CLI e **mapeamento VK/scan code do Windows -> código uiohook**. Puro, sem Win32. |
| `src/machine.rs` | Máquina de estados portada de `hotkeys.js`: acorde de 1 a 3 teclas, hold/toggle, tap-to-lock (toque < 350 ms trava; novo acorde após 300 ms para), Esc cancela, lados esquerdo/direito equivalentes, poda de teclas "presas" pelas flags de modificador, `begin_capture` (até 3 teclas, 15 s, erro `typing`). Puro: o tempo entra por `t_ms`. |
| `src/win.rs` | Thread dedicada com `SetWindowsHookExW(WH_KEYBOARD_LL)` + loop `GetMessageW`. Hook **passivo** (sempre `CallNextHookEx`); o callback só converte o código, lê o estado dos modificadores e empurra um `RawEvent` num `mpsc::channel`. Também `send_key` (SendInput por scan code). |
| `src/watchdog.rs` | Decisão pura do watchdog do hook (`should_reinstall`). |
| `src/main.rs` | CLI e `--selftest`. |

## Como rodar

```powershell
cd poc\hotkeys
cargo test                                                    # lógica pura, não precisa de teclado
cargo run -- --keys Ctrl+Shift+Space --mode hold              # imprime start/stop/lock/cancel com tempo
cargo run -- --keys F9 --mode toggle --no-tap-lock
cargo run -- --keys 29+57 --verbose                           # aceita códigos uiohook numéricos; mostra cada tecla (vk/scan)
cargo run -- --capture                                        # captura a próxima combinação (como a tela de configurações)
cargo run -- --selftest                                       # injeta teclas com SendInput e confere os eventos (exit 0/1)
```

Opções: `--keys A+B+C` (1 a 3 teclas, nomes do `UiohookKey` ou números), `--mode hold|toggle`, `--no-tap-lock`, `--capture`, `--selftest`, `--verbose`, `--duration SEG`.

Exemplo de saída (hold, injetando Ctrl+Shift+Space por fora):

```
atalho: Ctrl+Shift+Space | modo: Hold | tap-to-lock: false | Ctrl+C para sair
[    1.602s] start   (hook->processado 0.141 ms)
[    2.153s] stop   (hook->processado 0.104 ms)
```

## Resultado real dos testes

`cargo test` (50 testes, 0 falhas; `cargo clippy --all-targets` sem avisos):

```
running 50 tests
... (keys, machine, watchdog, win::tests::start_stop_start)
test result: ok. 50 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

Revisão 2 (correções pedidas pela revisão): 
- **AltGr**: o Ctrl esquerdo "falso" (VK `0xA2` com bit `0x200` no scan code) é descartado em `from_windows`; AltGr vira só `AltRight`. Testes `altgr_vira_so_alt_direito`.
- **Watchdog do hook** (`win.rs`): a thread do hook hospeda uma janela oculta com `SetTimer` de 5 s e Raw Input de teclado (`RegisterRawInputDevices`, usage page 1 / usage 6, `RIDEV_INPUTSINK`; o `WM_INPUT` só guarda o tick). Se houve `WM_INPUT` de teclado e o hook não viu nenhum evento (>1 s de diferença), faz `UnhookWindowsHookEx` + reinstala e manda `Resync(Watchdog)`. O mouse não conta (antes usava `GetLastInputInfo`, que conta mouse). Também reinstala e manda `HookMsg::Resync` na retomada do PC (`PBT_APMRESUMEAUTOMATIC`) e no desbloqueio (`WTS_SESSION_UNLOCK` via `WTSRegisterSessionNotification`). A janela é de nível superior oculta, não message-only, porque mensagens de broadcast não chegam a message-only windows.
- **Teclas presas**: `Hotkeys::resync()` = `clear_pressed()` + cancela a gravação; o consumidor a chama em `Resync`. Além disso um keydown de tecla já pressionada sem nenhum evento dela há mais de 1500 ms (o maior atraso de repeat do Windows é 1 s) conta como novo aperto.
- **`start()`/`stop()`/`start()`**: `start()` é protegido por um `AtomicBool RUNNING` (`compare_exchange` no topo, liberado só quando a thread do hook sai); o canal é um `Mutex<Option<Sender>>` preenchido só depois que o hook instala e limpo no `stop`. Se a janela oculta, o Raw Input ou o `WTSRegister...` falharem, o `Hook::start` devolve o hook com `warnings` preenchido (e `log::warn!`), em vez de rodar sem watchdog em silêncio. Logs usam a crate `log` (a CLI instala um logger simples em stderr). Teste `win::tests::start_stop_start`. `stop()` checa o retorno de `PostThreadMessageW` (com `PeekMessageW(PM_NOREMOVE)` antes de sinalizar "pronto") e não trava se falhar.
- **Injeção do próprio app**: `keys::APP_INJECT_TAG` (reexportada em `win`); o hook descarta eventos com esse `dwExtraInfo` (`win::send_key_tagged` para injetar). Injeção de terceiros passa. O selftest usa outra marca (`SELFTEST_TAG`).
- **Premissa do `GetAsyncKeyState`** documentada no callback e em `machine.rs`; teste `flags_atrasadas_nao_removem_o_proprio_modificador`.
- **Configurações**: `keys::keys_from_config(hotkeyKeys, hotkeyKeycode legado, flags)` valida cada código como `u16` e migra o formato antigo. Como no JS, valor inválido não é erro: lista inválida cai para o formato antigo e, sem nenhum válido, devolve `None` (mantém o atalho atual, F9 por padrão), com `log::warn!` (testes).
- Pause (VK `0x13`) agora é ignorado de propósito (o uiohook não tem código para ele; antes cairia no `0x45` do NumLock); Shift direito "falso" (scan `0x36` + extended) filtrado.

Os testes portam todos os casos de `test/hotkeys.test.js` (reconfigurar travado emite cancel, acorde de 2 e 3 teclas, Ctrl direito, tecla extra bloqueia, toggle, modificador sem keyup limpo pelas flags, captura de até 3 teclas ordenada, `typing` para Space sozinho, F9 sozinho aceito, nova captura/cancelar devolvem `null`, formato legado) e acrescentam: tap-to-lock, guarda de 300 ms, Esc em held/locked, Esc na captura, limite de 3 teclas na captura, timeout de 15 s, `enabled=false`, normalização/limite de 3 teclas no `configure`, e o mapeamento VK/scan -> uiohook (F9=67, Space, Esc, letras, dígitos, Ctrl/Shift/Alt/Win esquerdo e direito, setas, Home/Delete, Enter vs Enter do numpad, F11, F13/F24, PrintScreen, ida e volta de toda a tabela do uiohook).

`cargo run -- --selftest` (execução que passou):

```
[ok]   hold: Ctrl+Shift+Space segura -> start, solta space -> stop
[ok]   hold: soltar qualquer tecla (Ctrl primeiro) encerra uma unica vez
[ok]   Esc durante a gravacao -> cancel (soltar depois nao gera stop)
[ok]   tap-to-lock: toque de 100 ms trava, novo acorde apos 400 ms para
[ok]   tap-to-lock: Esc cancela a gravacao travada
[ok]   toggle: primeiro acorde liga, segundo desliga
[ok]   Ctrl direito (extended) vale como Ctrl
[ok]   tecla extra (A) antes do acorde impede o start
[ok]   captura: Ctrl+Shift+Space -> rotulo, 3 teclas, typing=true
[ok]   captura: Space sozinho -> error typing
[ok]   captura: Esc -> null

latencia SendInput -> callback do hook: n=80 min=0.076 ms media=0.320 ms max=2.176 ms
selftest: 11/11 cenarios ok
RESULTADO: OK            (exit code 0)
```

### Honestidade sobre a estabilidade do selftest

O selftest **não é 100% reprodutível nesta máquina**. Em uma dezena de execuções ele passou 11/11 várias vezes, mas também houve execuções com falha (exit 1). Os sintomas, sempre em máquina compartilhada com outros agentes/processos que também injetam teclado e rodam `cargo`:

- o Windows às vezes simplesmente **não entrega a entrada injetada ao hook** por alguns segundos (0 eventos; confirmado também com `keybd_event` + `GetAsyncKeyState`, que ficou em 0 nesses períodos), ou entrega só o começo de uma sequência (por exemplo `start` sem o `lock`, porque os keyups sumiram);
- outros programas injetam teclas ao mesmo tempo (centenas de eventos "injetados por outros programas" numa execução).

Na revisão 2 o selftest voltou a falhar em todas as execuções que tentei com a máquina ocupada (entrada injetada indisponível por mais de 20 s; só os 3 primeiros cenários passaram numa execução), então **as mudanças de `win.rs` (janela, watchdog, canal) foram validadas por `cargo test` e `start_stop_start`, mas não por um selftest completo.** Mitigações no selftest: as teclas próprias levam `dwExtraInfo` = tag e eventos de terceiros são ignorados; há um "preflight" que injeta F15 até o hook enxergar; cada cenário tem até 3 tentativas, e a tentativa usada é impressa (`(na tentativa N)`). Falha em todas as tentativas continua reprovando (exit 1). Todas as falhas observadas foram "evento não chegou", nunca um evento errado, mas isso é uma interpretação (não provei a causa externa). Recomendação: repetir o selftest numa máquina ociosa antes de considerar a PoC fechada.

## Latência

Medida no selftest (build debug, máquina carregada): SendInput -> callback do hook, média 0,2 a 0,4 ms, máximo de 0,7 a 2 ms em execução calma (houve um pico isolado de ~150 ms sob carga de compilação); callback -> consumidor pelo canal, média ~0,3 a 1,5 ms. No modo normal, o campo `hook->processado` fica em 0,1 ms. Para o ditado (limiar de 350 ms de tap e 300 ms de guarda) é irrelevante.

Cuidados: o callback do LL hook tem limite de tempo (`LowLevelHooksTimeout`, 300 ms por padrão; estourando o Windows remove o hook sem avisar). Por isso o callback só faz: ler `KBDLLHOOKSTRUCT`, 4 chamadas de `GetAsyncKeyState` (para as flags de modificador) e `send` no canal. Não há alocação nem lock além do canal.

## Mapeamento VK/scan -> uiohook

O uiohook usa scan codes (posicional, independe do layout). A regra geral em `keys::from_windows`: scan code, com prefixo `0x0E00` se a tecla for "extended" (`0xE000` nas setas). Exceções por VK: Ctrl/Shift/Alt esquerdo e direito (`0xA0`-`0xA5`), Win (`0x5B`/`0x5C`), F13-F24 (scan code do Windows difere do código uiohook), PrintScreen, NumLock, ScrollLock, Numpad `/` e Numpad Enter. Se o scan vier 0 (injetores só com VK, como `keybd_event` sem scan, AutoHotkey, acesso remoto) o hook completa com `MapVirtualKeyW`. Assim `hotkeyKeys` salvos hoje (F9 = 67, etc.) continuam valendo sem migração.

## Checklist manual (não executado por mim: precisa de teclado físico)

- [ ] `cargo run -- --keys F9`: segurar F9 > 350 ms dá `start` e ao soltar `stop`; um toque rápido dá `start` + `lock`, e outro toque depois de 300 ms dá `stop`.
- [ ] Ctrl+Shift+Space no teclado físico: soltar qualquer uma das 3 teclas encerra; Ctrl/Shift/Alt/Win direitos funcionam.
- [ ] Win+L durante a gravação: ao voltar, o atalho funciona de novo (poda pelas flags).
- [ ] `--capture` com Ctrl+Shift+D, só Space (erro `typing`), só F9, e Esc.
- [ ] Jogo em tela cheia, app elevado (admin) em foco, RDP e terminal: o hook recebe as teclas? (App elevado em foco: o hook de um processo normal **não** recebe teclas pela UIPI.)
- [ ] Teclado ABNT2 e com layouts alternativos (a tecla `;` do ABNT2, AltGr).
- [ ] Deixar rodando algumas horas e conferir se o hook não foi removido (timeout) depois de suspender/retomar o PC.
- [ ] Comparar com o app Electron atual, lado a lado, os mesmos atalhos salvos em `hotkeyKeys`.

## Problemas conhecidos e pontos em aberto

- **Selftest instável** em ambiente concorrente (acima).
- **Teclas digitáveis** (Space, letras) continuam chegando ao app em foco, pois o hook é passivo (igual ao uiohook). O selftest injeta Ctrl+Shift+Space e Esc de verdade na janela em foco.
- **AltGr**: tratado (Ctrl falso descartado). Falta validar num teclado físico com AltGr.
- **Watchdog**: usa Raw Input de teclado, então o mouse não dispara reinstalação; a reinstalação do watchdog manda `Resync`. Não testado com o hook realmente removido (difícil de provocar); só a decisão pura (`watchdog.rs`) e o registro do Raw Input (sem warnings no `start_stop_start`) têm teste.
- **Hipótese para o selftest instável**: o Windows chama os hooks LL do mais novo para o mais antigo, e um hook de outro agente que não chame `CallNextHookEx` esconderia as teclas do nosso (o watchdog chegou a registrar "hook mudo com input recente"). Não confirmei.
- **Shift "falso"** que o Windows injeta ao redor de setas/Home/End com NumLock ligado é ignorado (`from_windows` devolve `None`).
- **Bloco numérico sem NumLock** (`NumpadEnd`, etc. = `0xEExx` no uiohook) chega do Windows como Home/End etc. sem extended e vira o código de `Numpad7`/`Numpad1`; se isso importar, precisa de decisão (o uiohook decide pelo estado do NumLock).
- **`isTyping` herdado do JS**: usa "rótulo de 1 caractere", então as setas (`←`, `↑`...) contam como teclas que digitam, igual ao `hotkeys.js`. Mantido por compatibilidade; vale decidir se é intencional.
- **Flags de modificador via `GetAsyncKeyState`** no callback: o Windows não entrega as flags no evento como o uiohook; se alguma tecla estiver "atrasada" no estado assíncrono, a poda pode remover uma tecla de verdade. Não observei isso nos testes.
- **Eventos injetados** por outros programas (AutoHotkey etc.) passam pelo hook como qualquer tecla; os do próprio app devem usar `APP_INJECT_TAG`.
- Só um hook por vez no processo; depois de `stop()` pode reiniciar.
- Sem `unhook` por Ctrl+C no modo normal (o processo morre e o Windows limpa); `--duration` e o selftest encerram a thread de forma limpa (`WM_QUIT`).
