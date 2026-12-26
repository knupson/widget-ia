# Compila el widget Rust (release) y reemplaza en caliente "AI Pulse Widget.exe" en la raíz del repo.
# La tarea programada "AI Pulse Widget (elevado)" y los accesos directos apuntan a ese exe.
# Correr desde una consola elevada (el widget tiene que quedar con la misma elevación que Windows Terminal).
# Uso: pwsh -File scripts\instalar-widget.ps1 [-SinCompilar]
param([switch]$SinCompilar)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $repo 'AI Pulse Widget.exe'
# Ruta fija (no se toma de variables de entorno: este paso corre elevado).
$target = Join-Path $repo 'src-tauri\target'
$rel = Join-Path $target 'release\ai-pulse.exe'

if (-not $SinCompilar) {
  Push-Location (Join-Path $repo 'src-tauri')
  try { cargo build --release --target-dir $target; if ($LASTEXITCODE) { throw "cargo build falló ($LASTEXITCODE)" } } finally { Pop-Location }
}
if (-not (Test-Path $rel)) { throw "No existe $rel" }

# Cerrar el widget actual (Rust o Electron) de forma ordenada antes de reemplazar el ejecutable.
$electronIds = @(Get-CimInstance Win32_Process -Filter "Name='electron.exe'" |
  Where-Object { $_.ExecutablePath -like "$repo*" } |
  ForEach-Object { $_.ProcessId })
$procs = @(Get-Process | Where-Object { $_.Path -eq $exe -or $electronIds -contains $_.Id })
$cfgPath = Join-Path $repo 'config.json'
if ($procs.Count -gt 0 -and (Test-Path $cfgPath)) {
  try {
    $cfg = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $port = if ($cfg.port) { [int]$cfg.port } else { 19876 }
    if ($cfg.remoteAuthToken) {
      [void](Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:$port/api/admin/shutdown" -Headers @{ Authorization = "Bearer $($cfg.remoteAuthToken)" } -TimeoutSec 3)
    }
  } catch {}
}
foreach ($p in $procs) {
  try { if (-not $p.HasExited) { [void]$p.CloseMainWindow() } } catch {}
}
$sw = [System.Diagnostics.Stopwatch]::StartNew()
while ($sw.ElapsedMilliseconds -lt 5000) {
  if (@($procs | Where-Object { -not $_.HasExited }).Count -eq 0) { break }
  Start-Sleep -Milliseconds 100
}
$procs | Where-Object { -not $_.HasExited } | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 300
Copy-Item $rel $exe -Force
Start-Process $exe -WorkingDirectory $repo | Out-Null
foreach ($i in 1..40) {
  Start-Sleep -Milliseconds 500
  try { if ((Invoke-WebRequest -UseBasicParsing -TimeoutSec 3 http://127.0.0.1:19876/api/widget/compact).StatusCode -eq 200) { "Widget arriba en $($i/2) s"; exit 0 } } catch {}
}
throw 'El widget no respondió en 20 s en http://127.0.0.1:19876'
