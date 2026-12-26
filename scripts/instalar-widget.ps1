# Compila el widget Rust (release) y lo instala en "C:\Program Files\AI Pulse Widget".
# El exe corre elevado: vive en una carpeta que sólo un administrador puede escribir.
# config.json vive al lado del exe (sólo Administradores y SYSTEM); assets y src/scripts siguen
# en el repo, que el exe encuentra por "aipulse-home.txt". Actualiza la tarea programada "AI Pulse Widget (elevado)"
# y el acceso directo del menú Inicio.
# Correr desde una consola elevada (el widget tiene que quedar con la misma elevación que Windows Terminal).
# Uso: pwsh -File scripts\instalar-widget.ps1 [-SinCompilar]
param([switch]$SinCompilar)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
# Rutas fijas (no se toman de variables de entorno: este paso corre elevado).
$installDir = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'AI Pulse Widget'
$exe = Join-Path $installDir 'AI Pulse Widget.exe'
$oldExe = Join-Path $repo 'AI Pulse Widget.exe'
$taskName = 'AI Pulse Widget (elevado)'
$target = Join-Path $repo 'src-tauri\target'
$rel = Join-Path $target 'release\ai-pulse.exe'

$principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
  throw 'Correr desde una consola elevada.'
}

if (-not $SinCompilar) {
  Push-Location (Join-Path $repo 'src-tauri')
  try { cargo build --release --target-dir $target; if ($LASTEXITCODE) { throw "cargo build falló ($LASTEXITCODE)" } } finally { Pop-Location }
}
if (-not (Test-Path $rel)) { throw "No existe $rel" }

# Cerrar el widget actual (instalado o el exe viejo del repo) de forma ordenada antes de reemplazarlo.
$procs = @(Get-Process | Where-Object { $_.Path -eq $exe -or $_.Path -eq $oldExe })
$repoCfg = Join-Path $repo 'config.json'
$cfgPath = Join-Path $installDir 'config.json'
$tokenCfg = if (Test-Path $cfgPath) { $cfgPath } else { $repoCfg }
if ($procs.Count -gt 0 -and (Test-Path $tokenCfg)) {
  try {
    $cfg = Get-Content -LiteralPath $tokenCfg -Raw -Encoding UTF8 | ConvertFrom-Json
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

New-Item -ItemType Directory -Force $installDir | Out-Null
Copy-Item $rel $exe -Force
$repoApk = Join-Path $repo 'apk\ai-pulse.apk'
# El repo lo escribe cualquier proceso del usuario: se abre una sola vez (sin permitir escritura ni borrado),
# se valida sobre ese mismo handle (ruta final, sin enlaces, tamaño, cabecera zip) y se copia desde ahí.
$apkDirItem = Get-Item -LiteralPath (Join-Path $repo 'apk') -Force -ErrorAction SilentlyContinue
if ($apkDirItem -and -not ($apkDirItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -and (Test-Path -LiteralPath $repoApk)) {
  $fs = [IO.File]::Open($repoApk, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
  try {
    # Ruta final del handle abierto: cubre enlaces en cualquier carpeta del camino, no sólo en el archivo.
    Add-Type -Namespace AiPulse -Name Fh -MemberDefinition '[DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)] public static extern uint GetFinalPathNameByHandleW(Microsoft.Win32.SafeHandles.SafeFileHandle h, System.Text.StringBuilder p, uint n, uint f);'
    $sb = New-Object System.Text.StringBuilder 1024
    [void][AiPulse.Fh]::GetFinalPathNameByHandleW($fs.SafeFileHandle, $sb, 1024, 0)
    $final = $sb.ToString() -replace '^\\\\\?\\', ''
    $expected = [IO.Path]::GetFullPath($repoApk)
    $hdr = New-Object byte[] 2; [void]$fs.Read($hdr, 0, 2)
    $ok = ($final -ieq $expected) -and
          $fs.Length -lt 50MB -and $hdr[0] -eq 0x50 -and $hdr[1] -eq 0x4B
    if ($ok) {
      $installApkDir = Join-Path $installDir 'apk'
      New-Item -ItemType Directory -Force $installApkDir | Out-Null
      [void]$fs.Seek(0, 'Begin')
      $out = [IO.File]::Create((Join-Path $installApkDir 'ai-pulse.apk'))
      try { $fs.CopyTo($out) } finally { $out.Close() }
    } else { Write-Warning "apk\ai-pulse.apk no parece un APK válido: no se copia" }
  } finally { $fs.Close() }
}
Set-Content -LiteralPath (Join-Path $installDir 'aipulse-home.txt') -Value $repo -Encoding utf8NoBOM -NoNewline

# Tarea programada y acceso directo apuntan al exe instalado; arrancan en la carpeta protegida.
if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
  $action = New-ScheduledTaskAction -Execute $exe -WorkingDirectory $installDir
  Set-ScheduledTask -TaskName $taskName -Action $action | Out-Null
}
$lnk = Join-Path ([Environment]::GetFolderPath('Programs')) 'AI Pulse Widget.lnk'
if (Test-Path $lnk) {
  $sh = New-Object -ComObject WScript.Shell
  $s = $sh.CreateShortcut($lnk); $s.TargetPath = $exe; $s.WorkingDirectory = $installDir; $s.Save()
}
if (Test-Path $oldExe) { Remove-Item -LiteralPath $oldExe -Force }

Start-Process $exe -WorkingDirectory $installDir | Out-Null
foreach ($i in 1..40) {
  Start-Sleep -Milliseconds 500
  try {
    if ((Invoke-WebRequest -UseBasicParsing -TimeoutSec 3 http://127.0.0.1:19876/api/widget/compact).StatusCode -eq 200) {
      # El exe ya migró config.json junto a sí (sin el token viejo, sólo Administradores y SYSTEM):
      # la copia del repo, legible por cualquier proceso del usuario, se borra.
      if ((Test-Path $cfgPath) -and (Test-Path $repoCfg)) { Remove-Item -LiteralPath $repoCfg -Force }
      "Widget arriba en $($i/2) s ($exe)"; exit 0
    }
  } catch {}
}
throw 'El widget no respondió en 20 s en http://127.0.0.1:19876'
