# Mede Private Bytes (PrivateMemorySize64) somados na arvore de processos do app, mediana de 3 execucoes.
# Uso: .\measure.ps1 [-Exe .\target\release\overlay-poc.exe]
param([string]$Exe = "$PSScriptRoot\target\release\overlay-poc.exe", [int]$Wait = 30)

function Get-Tree($rootId) {
  $all = Get-CimInstance Win32_Process
  $ids = @($rootId); $queue = @($rootId)
  while ($queue.Count) { $cur, $queue = $queue; $kids = $all | ? { $_.ParentProcessId -eq $cur } | % ProcessId; $ids += $kids; $queue += $kids }
  $ids
}
function Get-PrivMB($rootId) {
  $sum = 0; foreach ($i in (Get-Tree $rootId)) { $p = Get-Process -Id $i -ea 0; if ($p) { $sum += $p.PrivateMemorySize64 } }
  [math]::Round($sum / 1MB, 1)
}
function Median($a) { ($a | Sort-Object)[1] }

$res = @{ 'so bandeja' = @(); 'janela principal aberta' = @(); 'apos fechar a janela' = @() }
1..3 | % {
  # bandeja
  $p = Start-Process $Exe -PassThru; Start-Sleep $Wait; $res['so bandeja'] += Get-PrivMB $p.Id; Stop-Process -Id $p.Id -Force
  # janela aberta + depois de fechada
  $p = Start-Process $Exe -ArgumentList '--open-main' -PassThru; Start-Sleep $Wait
  $res['janela principal aberta'] += Get-PrivMB $p.Id
  [void]$p.CloseMainWindow(); Start-Sleep $Wait
  $res['apos fechar a janela'] += Get-PrivMB $p.Id
  Stop-Process -Id $p.Id -Force; Start-Sleep 3
}
$res.GetEnumerator() | % { "{0}: amostras {1} MB -> mediana {2} MB" -f $_.Key, ($_.Value -join ' / '), (Median $_.Value) }
