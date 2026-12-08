; Ganchos do instalador NSIS do Tauri (referenciados em src-tauri/tauri.conf.json).
;
; Transição Electron -> Tauri (docs/migracao-tauri.md, D7): o instalador do Tauri remove a instalação
; do Electron antes de copiar os arquivos novos. A pasta de dados do usuário (%APPDATA%\speaktoall)
; nunca é tocada: o desinstalador do Electron roda com /KEEP_APP_DATA e --updated, e este arquivo
; não apaga nada fora da pasta de instalação do Electron.
;
; O desinstalador do Tauri também não toca em %APPDATA%\speaktoall: a caixa "apagar dados" dele só
; limpa as pastas com o identificador do app (com.lucastrombini.speaktoall), que guardam o cache do WebView2.

!include "LogicLib.nsh"

; Chave de desinstalação do Electron: o electron-builder usa um UUID v5 do appId
; (com.lucastrombini.speaktoall) como nome da chave, em HKCU porque a instalação é por usuário.
; Os testes trocam este valor (makensis /DELECTRON_UNINSTALL_GUID=...) para usar um Electron falso.
!ifndef ELECTRON_UNINSTALL_GUID
  !define ELECTRON_UNINSTALL_GUID "3ec74274-66a8-519e-9e96-f771a1fd0f15"
!endif
; Nome do valor do Electron em ...\CurrentVersion\Run (o Tauri grava o dele como "SpeakToAll").
!ifndef ELECTRON_RUN_VALUE
  !define ELECTRON_RUN_VALUE "com.lucastrombini.speaktoall"
!endif
; Nome dos atalhos do Electron (o mesmo do Tauri: productName).
!ifndef ELECTRON_SHORTCUT
  !define ELECTRON_SHORTCUT "SpeakToAll.lnk"
!endif
!ifndef ELECTRON_EXE_NAME
  !define ELECTRON_EXE_NAME "SpeakToAll.exe"
!endif

!macro NSIS_HOOK_PREINSTALL
  Call SpeakToAllRemoveElectron
!macroend

; Ponte de atualização: o electron-updater (clientes 0.1.x) baixa este instalador pelo latest.yml do
; Release e o roda com `--updated /S` (e `--force-run` quando o usuário clica em reiniciar para atualizar).
; O NSIS do Tauri ignora esses argumentos (e só reabre o app com `/R`), então tratamos aqui:
; instalação silenciosa com `--force-run` abre o app novo no fim, como o electron-builder faria.
; Roda como o usuário (RunAsUser), no mesmo molde do `.onInstSuccess` do instalador do Tauri.
!macro NSIS_HOOK_POSTINSTALL
  ${If} ${Silent}
    Push $R9
    ${GetOptions} $CMDLINE "--force-run" $R9
    ${IfNot} ${Errors}
      nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" ""
    ${EndIf}
    Pop $R9
  ${EndIf}
!macroend

; Remove a instalação por usuário do Electron, se existir. Falhas não impedem a instalação nova.
Function SpeakToAllRemoveElectron
  InitPluginsDir
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4

  ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${ELECTRON_UNINSTALL_GUID}" "UninstallString"
  ${If} $0 == ""
    Goto electron_done
  ${EndIf}

  ; UninstallString vem como: "C:\...\Uninstall SpeakToAll.exe" /currentuser
  StrCpy $1 $0 1
  ${If} $1 == '"'
    StrCpy $2 1
    StrCpy $1 ""
    electron_scan:
      StrCpy $3 $0 1 $2
      ${If} $3 == ""
      ${OrIf} $3 == '"'
        Goto electron_scanned
      ${EndIf}
      StrCpy $1 "$1$3"
      IntOp $2 $2 + 1
      Goto electron_scan
    electron_scanned:
  ${Else}
    ; Sem aspas: o caminho vai até o primeiro " /" (ex.: C:\...\Uninstall SpeakToAll.exe /currentuser).
    StrCpy $2 0
    StrCpy $1 ""
    electron_scan_plain:
      StrCpy $3 $0 1 $2
      ${If} $3 == ""
        Goto electron_scanned_plain
      ${EndIf}
      StrCpy $3 $0 2 $2
      ${If} $3 == " /"
        Goto electron_scanned_plain
      ${EndIf}
      StrCpy $3 $0 1 $2
      StrCpy $1 "$1$3"
      IntOp $2 $2 + 1
      Goto electron_scan_plain
    electron_scanned_plain:
  ${EndIf}

  ; Pasta da instalação = pasta do desinstalador.
  StrCpy $2 $1
  electron_dir:
    StrCpy $3 $2 1 -1
    ${If} $3 == "\"
      StrCpy $2 $2 -1
      Goto electron_dir_done
    ${EndIf}
    StrCpy $2 $2 -1
    ${If} $2 != ""
      Goto electron_dir
    ${EndIf}
  electron_dir_done:

  ; Sem o desinstalador e sem a pasta, não há o que remover. Se a pasta ficou sem o desinstalador
  ; (a 0.2.0 apagava o desinstalador mesmo quando ele abortava), cai na remoção manual abaixo.
  ${IfNot} ${FileExists} "$1"
  ${AndIfNot} ${FileExists} "$2\LICENSE.electron.txt"
    DetailPrint "Electron: instalação não encontrada ($2), nada a remover"
    Goto electron_done
  ${EndIf}

  DetailPrint "Removendo a instalação anterior (Electron) em $2"

  ; Fecha o Electron se estiver aberto: encerra só os processos que rodam de dentro da pasta dele
  ; (o mesmo critério do electron-builder), sem tocar em outros programas.
  ; $4 = pasta com ' dobrado, para caber entre aspas simples no PowerShell.
  nsis_tauri_utils::StrReplace "$2" "'" "''"
  Pop $4
  nsExec::Exec `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -C "Get-CimInstance -ClassName Win32_Process | ? {$$_.Path -and $$_.Path.StartsWith('$4\', 'CurrentCultureIgnoreCase')} | % { Stop-Process -Id $$_.ProcessId -Force -ErrorAction SilentlyContinue }"`
  Pop $3
  Sleep 1000

  ; /KEEP_APP_DATA e --updated: o desinstalador do Electron não apaga %APPDATA%\speaktoall.
  ; `_?=` faz ele não se copiar e o ExecWait esperar o fim. Ele roda de uma cópia em $PLUGINSDIR: com
  ; --updated ele move cada arquivo da pasta para fora antes de apagar e, rodando de dentro dela, não
  ; conseguia mover a si mesmo, abortava e restaurava tudo (foi o que aconteceu na 0.2.0).
  StrCpy $3 "-1"
  ${If} ${FileExists} "$1"
    CopyFiles /SILENT "$1" "$PLUGINSDIR\electron-uninstall.exe"
    ExecWait '"$PLUGINSDIR\electron-uninstall.exe" /S /KEEP_APP_DATA /currentuser --updated _?=$2' $3
    Delete "$PLUGINSDIR\electron-uninstall.exe"
    ${If} $3 != 0
      DetailPrint "Electron: o desinstalador terminou com o código $3"
    ${EndIf}
  ${EndIf}

  ; Se o desinstalador falhou ou não existe mais, remove a pasta à mão. Só quando ela é mesmo do
  ; Electron (tem o LICENSE.electron.txt) e não é a pasta onde o app novo está sendo instalado.
  ${If} $3 != 0
  ${AndIf} ${FileExists} "$2\LICENSE.electron.txt"
  ${AndIf} $2 != $INSTDIR
    DetailPrint "Electron: removendo a pasta $2"
    RMDir /r "$2"
  ${EndIf}

  ; Sem o exe do Electron, a chave de desinstalação não pode ficar apontando para o nada.
  ${IfNot} ${FileExists} "$2\${ELECTRON_EXE_NAME}"
    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${ELECTRON_UNINSTALL_GUID}"
  ${EndIf}
  RMDir "$2"

  ; Atalhos órfãos: só os que apontam para um exe da pasta antiga (menu Iniciar e área de trabalho).
  nsExec::Exec `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -C "$$sh = New-Object -ComObject WScript.Shell; foreach ($$f in @('$SMPROGRAMS\${ELECTRON_SHORTCUT}', '$DESKTOP\${ELECTRON_SHORTCUT}')) { if (Test-Path -LiteralPath $$f) { $$t = $$sh.CreateShortcut($$f).TargetPath; if ($$t -and $$t.StartsWith('$4\', 'CurrentCultureIgnoreCase')) { Remove-Item -LiteralPath $$f -Force } } }"`
  Pop $3

  ; O Electron registrava o início com o Windows com outro nome; o app novo grava o dele ao abrir.
  ReadRegStr $4 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${ELECTRON_RUN_VALUE}"
  ${If} $4 == '"$2\${ELECTRON_EXE_NAME}" --hidden'
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${ELECTRON_RUN_VALUE}"
  ${EndIf}

  electron_done:
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
FunctionEnd
