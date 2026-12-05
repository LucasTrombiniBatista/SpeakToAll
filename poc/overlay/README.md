# PoC Fase 0: overlay sem foco (Tauri 2)

Prova de conceito do item D4 de `docs/migracao-tauri.md`: overlay transparente que aparece **sem roubar o foco**. Crate isolado (`[workspace]` vazio, `target/` próprio); não mexe no app Electron.

## Como rodar

Pré-requisitos: Rust (MSVC), WebView2 e `cargo install tauri-cli --version "^2" --locked`.

```powershell
cd poc/overlay
cargo build --release                      # ou: cargo tauri build (gera também o instalador NSIS)
.\target\release\overlay-poc.exe           # só bandeja; menu da bandeja: Abrir / Sair
.\target\release\overlay-poc.exe --open-main   # abre a janela principal ao iniciar
```

Na janela principal: **Mostrar overlay em 3 s** (dá tempo de clicar em outro app) e **Esconder**.

```powershell
# Teste automático de foco (stdout só aparece com redirecionamento)
$o="$env:TEMP\st.txt"
Start-Process .\target\release\overlay-poc.exe -ArgumentList '--selftest' -RedirectStandardOutput $o -Wait -PassThru
Get-Content $o                      # exit code 0 = SELFTEST OK
.\measure.ps1                       # memória (Private Bytes), mediana de 3, ~30 s por amostra
```

## Como funciona

- Overlay criado em Rust: 360x110 lógicos, `transparent`, sem decorações, sempre no topo, fora da barra de tarefas, sem sombra, oculto, `focusable(false)`, `set_ignore_cursor_events(true)`.
- Os estilos `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` são aplicados **por último** (depois dos setters do tao) e o `HWND` é **subclassado** (`SetWindowSubclass`): em `WM_STYLECHANGING` os bits são reinseridos, e `WM_MOUSEACTIVATE` devolve `MA_NOACTIVATE`. Assim nenhum setter posterior do tao consegue removê-los.
- Mostrar: `SetWindowPos(SWP_NOACTIVATE | SWP_NOOWNERZORDER)` e depois `ShowWindow(SW_SHOWNOACTIVATE)`. Esconder: `ShowWindow(SW_HIDE)`.
- Posição/tamanho físicos a partir de `GetDpiForMonitor(MDT_EFFECTIVE_DPI)` do monitor do cursor: 360x110 e margem de 29 px lógicos (referência do Electron) multiplicados por `dpi/96`, centro inferior da área útil.
- Níveis falsos (16 barras) a cada 50 ms, enviados com `emit_to("overlay", ...)` só enquanto o overlay está visível; a thread para ao sair.
- Janela principal criada sob demanda (flag `--open-main` ou menu da bandeja) e destruída ao fechar; o app continua na bandeja. Todas as janelas usam os mesmos `additional_browser_args` e a mesma pasta de dados, e pedem `MemoryUsageTargetLevel = LOW` ao WebView2.
- Segurança: `capabilities/main.json` só permite `allow-show-overlay` e `allow-hide-overlay` (comandos declarados com `AppManifest` em `build.rs`); `capabilities/overlay.json` só permite `event:allow-listen/unlisten`. CSP restritiva em `tauri.conf.json`.

## Verificado automaticamente (saída real do `--selftest`, exit code 0)

O alvo é uma janela `EDIT` do próprio processo (com foco e cursor de texto). Para trazê-la à frente o processo envia uma tecla neutra (`VK_NONAME` 0xFC) via `SendInput`, para virar o último a receber entrada, e chama `SetForegroundWindow`. Confere-se `GetForegroundWindow()` **e** `GetGUIThreadInfo` (`hwndFocus`/`hwndCaret` do alvo) em +500 ms e +2 s, e que o `GWL_EXSTYLE` do overlay tem os bits depois de mostrar.

```
Caso positivo (overlay: focusable(false) + NOACTIVATE + SW_SHOWNOACTIVATE):
  alvo 0x1609b8 em primeiro plano; foco/cursor de texto iniciais: (1444280, 1444280)
  +500ms: fg=0x1609b8 (igual=true) foco/caret=(1444280, 1444280) (igual=true) overlay_visivel=true exstyle_tem_NOACTIVATE|TOOLWINDOW=true
  +2000ms: fg=0x1609b8 (igual=true) foco/caret=(1444280, 1444280) (igual=true) overlay_visivel=true exstyle_tem_NOACTIVATE|TOOLWINDOW=true
  resultado: PASS
Controle negativo (janela comum + SW_SHOW + SetForegroundWindow; precisa FALHAR para o teste ser valido):
  alvo 0x50d44 em primeiro plano; foco/cursor de texto iniciais: (331076, 331076)
  +500ms: fg=0x150d92 (igual=false) foco/caret=(0, 0) (igual=false) overlay_visivel=true exstyle_tem_NOACTIVATE|TOOLWINDOW=false
  +2000ms: fg=0x150d92 (igual=false) foco/caret=(0, 0) (igual=false) overlay_visivel=true exstyle_tem_NOACTIVATE|TOOLWINDOW=false
  resultado: FAIL (esperado)
SELFTEST OK
```

Limites honestos do teste:
- O alvo é do **mesmo processo** que o overlay; isso dá direitos de foreground confiáveis, mas não é um app de terceiros (Notepad, Discord, VS Code, Chrome). Esses ficam no checklist manual. O teste anterior com o Bloco de Notas não foi repetido: ele é instância única com abas e o usuário já tinha um aberto (não foi tocado).
- Num primeiro controle, `ShowWindow(SW_SHOW)` puro **não** roubou o foco neste ambiente (o teste dava PASS e era inválido). O controle passou a usar `SW_SHOW + SetForegroundWindow` (o que um `show()` + `focus()` ingênuo faz), que o teste detecta. Ou seja, o teste prova que detecta roubo explícito de foco, não que `SW_SHOW` sozinho roubaria.
- Não foram testados: aparência visual (sem captura de tela), vários monitores com DPI diferentes, e o clique atravessando o overlay.

## Medições (release, Windows 11, x64)

| Item | Valor |
|---|---|
| exe `overlay-poc.exe` | 3.346.944 bytes (3,2 MB) |
| instalador NSIS | 1.175.878 bytes (1,12 MB) |

### Memória: Private Bytes somados na árvore de processos, mediana de 3 execuções, ~30 s após iniciar

| Cenário | Amostras (MB) | Mediana |
|---|---|---|
| Tauri PoC, só bandeja (overlay oculto, sem janela principal) | 176,6 / 172,8 / 173,0 | **173 MB** |
| Tauri PoC, janela principal aberta | 216,1 / 215,5 / 231,7 | **216 MB** |
| Tauri PoC, após fechar a janela principal | 190,2 / 191,3 / 150,9 | **190 MB** |
| SpeakToAll Electron instalado (em execução agora), sem o python | 456,7 / 456,7 / 456,7 | **457 MB** |

Electron: 7 processos (`SpeakToAll.exe` raiz + filhos); o processo `python.exe` do motor faster-whisper (2.563 MB privados, modelo carregado) foi **excluído**. Medição somente leitura (`Get-Process`), sem reiniciar o app.

Ressalvas da comparação:
- O Electron do usuário roda a UI real, plugins e estado de uso (com janela provavelmente aberta e histórico carregado); o PoC é uma página HTML mínima. A comparação **não é equivalente**: o PoC só mostra o piso do Tauri/WebView2 (cada WebView2 sobe vários processos, ~170 MB com um webview oculto), não o que o app migrado consumiria.
- As amostras do Electron foram tiradas em sequência (5 s), com o app ocioso, não 3 execuções separadas.
- Depois de fechar a janela, a memória não volta ao patamar da bandeja (190 vs 173 MB, com variação grande: 150,9 numa execução); o WebView2 mantém caches. `MemoryUsageTargetLevel = LOW` está aplicado, mas não medi o efeito isolado (sem A/B).
- A medição anterior (working set) superestimava por contar páginas compartilhadas; Private Bytes é a métrica usada acima.

## Checklist manual (para o humano)

Rodar `target\release\overlay-poc.exe --open-main`, clicar em **Mostrar overlay em 3 s** e, em seguida, clicar no app alvo e digitar. Para cada app, conferir: o overlay aparece embaixo no centro, o cursor de texto continua piscando no app, o que se digita continua entrando nele, o clique atravessa o overlay e ele não aparece no Alt+Tab nem na barra de tarefas.

- [ ] Bloco de Notas
- [ ] Discord
- [ ] VS Code
- [ ] Chrome (campo de texto e também tela cheia, F11)
- [ ] Segundo monitor com DPI diferente: mover o cursor para ele antes do contador acabar; tamanho e posição devem ficar corretos
- [ ] **Smart App Control (D8):** em máquina com SAC ligado, executar o `overlay-poc.exe` e o instalador NSIS **sem assinatura**; anotar se roda, se é bloqueado e a mensagem. Não foi testado aqui.

## Problemas encontrados

- `windows` crate: o Tauri 2.13 usa `windows` 0.62; versões diferentes geram erro de `HWND` duplicado.
- Foreground lock do Windows: de fora do processo, trazer outra janela à frente falhou (o foreground era o Gerenciador de Tarefas, elevado). Por isso o alvo agora é do próprio processo e o direito de foreground vem do `SendInput` neutro. Sem injeção de Alt.
- Windows 11: Bloco de Notas é instância única; não automatizar sem risco para a janela do usuário.
- Com `windows_subsystem = "windows"`, `println!` só aparece com saída redirecionada; a mensagem `Failed to unregister class Chrome_WidgetWin_0` no encerramento é ruído do Chromium.
- `cargo tauri icon` gerou pastas android/ios (removidas); o ícone é um quadrado azul provisório. A bandeja usa esse ícone.
- Primeira compilação do `cargo-tauri` leva ~12 min.

## Pendências da revisão final (Opus) para o porte

- `MemoryUsageTargetLevel=LOW` só em webviews ocultas: não aplicar na `main`; no overlay, `NORMAL` no show e `LOW` no hide.
- `RemoveWindowSubclass` em `WM_NCDESTROY`; tratar `WM_DPICHANGED` na subclasse em vez do duplo `SetWindowPos`.
- Menu da bandeja com `match` explícito.
- Nunca chamar `win.show()`/`set_focus` do Tauri no overlay: a garantia de não roubar foco depende disso.
- Confirmar que não há vazamento: abrir e fechar a `main` 5 vezes e ver se a RAM estabiliza em ~190 MB.
- Manuais: Bloco de Notas, Discord, VS Code, Chrome em F11; dois monitores com DPI diferente; Smart App Control (D8) com o exe sem assinatura.
