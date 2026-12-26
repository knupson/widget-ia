# Port de AI Pulse Widget a Rust (Tauri 2)

Objetivo: reemplazo completo de Electron + Node. El binario Rust hace todo lo que hoy hacen
`main.js`, `preload.js`, `src/server.js`, `src/collectors/*` y `src/services/*`.
El frontend (`src/public/*`) NO se reescribe: se sirve igual y habla con la misma API HTTP.

## Reglas para quien porte un módulo

1. Leer el JS original completo del módulo antes de escribir. El JS es la especificación:
   mismas rutas, mismos campos JSON (nombres, tipos, null vs ausente), mismos archivos leídos,
   mismos umbrales, mismos textos en castellano.
2. Un módulo JS = un módulo Rust con el mismo nombre en snake_case
   (`src/collectors/claudeCollector.js` → `src-tauri/src/collectors/claude_collector.rs`).
3. Tests: portar los casos de `test/*.test.js` que cubran el módulo a `#[cfg(test)]`.
4. Sin red en el sandbox: compilar siempre con `cargo build --offline` / `cargo test --offline`.
   No agregar crates que no estén en `Cargo.toml`; si hace falta una, decirlo en el informe.
5. `CARGO_TARGET_DIR` apuntando a una carpeta fuera del repo (en otro disco si E: está justo)
   (si el sandbox no deja, usar el default `src-tauri/target` y avisarlo).
6. NUNCA leer `config.json` (tiene tokens). Usar `config.example.json`.
7. NUNCA abrir, escuchar ni hacer pedidos al puerto 19876: ahí corre el widget en uso por otras
   sesiones. El server Rust de desarrollo usa `AIPULSE_PORT=19877`. Con `AIPULSE_NO_HANDOVER=1`
   (default en debug) jamás manda `/api/admin/handover`.
8. No matar procesos `node`, `electron` ni `AI Pulse Widget`.

## Seguridad (tareas 12 y 13)

- PowerShell se resuelve con `GetSystemDirectoryW` y recibe los scripts por stdin;
  nunca se escriben scripts temporales para ejecutarlos.
- Los binarios del usuario (cloudflared, AGY, Codex y auxiliares CLI) se lanzan con
  el token no elevado del shell. Si falla la consulta o la des-elevación, se rechaza
  el lanzamiento. Los pipes, timeouts y la terminación siguen disponibles.
- Elevado, cloudflared no busca en el repo ni en PATH. Se descarga junto al exe
  instalado en Program Files, en `bin` protegido contra escritura de usuarios;
  se conserva la comprobación SHA256 publicada y se rechazan enlaces de descarga.
- El token local de UI es aleatorio por proceso, sólo vive en memoria y se inyecta
  como cookie de sesión en el preload de la ventana principal. Nunca se entrega
  por HTTP. El navegador recibe un código aleatorio de un solo uso (60 s) por
  fragmento y lo canjea por POST por una cookie HttpOnly de sesión independiente.
  El token persistente no se incluye al abrir el navegador.
- Toda mutación HTTP exige token, incluso desde loopback. La única excepción es
  `POST /api/hooks/event` local, que sólo registra eventos. Las lecturas públicas
  y SSE ocultan secretos y URLs de emparejamiento; el manifest público no lleva token.
- Foco, respuestas y acciones rápidas resuelven sus destinos desde el snapshot
  por identificador de sesión; ignoran PID y metadatos de destino del pedido.

- Elevado, `config.json` vive junto al ejecutable instalado en Program Files. Si
  falta, se migra una sola vez desde el home anterior; luego el repo puede ser
  reemplazado sin alterar la configuración instalada. El home apuntado por
  `aipulse-home.txt` sólo aporta assets y la ruta del hook. En desarrollo se
  conserva la ubicación anterior. Los datos de `~/.claude/ai-pulse` nunca se ejecutan.
- Elevado se ignoran todas las variables `AIPULSE_*`, incluso HOME, PORT,
  DATA_DIR, SANDBOX y NO_HANDOVER. Al inicio se eliminan además `WEBVIEW2_*`,
  las variables de profiler de COR/CORECLR/DOTNET, `COMPLUS_*` y los startup hooks.
- PowerShell elevado usa `env_clear()`, PATH de HKLM expandido sólo con valores
  de máquina, PSModulePath de sistema y TEMP/TMP en Windows\Temp; nunca usa
  perfiles, módulos ni compilación temporal elegidos mediante HKCU. Los scripts
  embebidos no lanzan ejecutables. Las URLs http/https se abren mediante Explorer
  absoluto con el token no elevado del shell. No hay lanzamientos elevados de
  binarios del usuario ni del repo.
- Los hijos des-elevados reciben `CreateEnvironmentBlock` del token del shell
  más los overrides explícitos del caller. Un mutex protege los pipes heredables;
  se cierran los extremos del hijo inmediatamente después del spawn. Un Job con
  KILL_ON_JOB_CLOSE termina todo el árbol al cancelar o vencer el timeout.
- Antes del handover se verifica con GetExtendedTcpTable y QueryFullProcessImageNameW
  el PID del listener y del socket conectado. Elevado exige el mismo ejecutable
  instalado; ante dudas no envía el bearer y mantiene los reintentos existentes.
- `/api/sessions/messages` exige token incluso en loopback. La UI usa la cookie
  `ai_pulse_ui_v2`; el navegador y el teléfono usan cookies distintas. Las respuestas
  de la ventana principal expiran la cookie antigua `ai_pulse_token`.
- El hook local abierto admite hasta 16 KiB y conserva como máximo 200 overrides,
  desalojando el más antiguo. Los avisos derivados de eventos sin autenticar llevan
  «no verificado» tanto en el toast como en ntfy, incluso sin texto privado.
- Las pruebas inyectan la política de elevación; no requieren ni suponen que la
  consola de tests esté elevada. Sólo usan fixtures para configuración y secretos.

## Arquitectura

- `src/main.rs`: shell Tauri (ventana, tray, modos pill/expanded, atajos, autoarranque).
- `src/server/`: HTTP (axum) con las mismas rutas que `src/server.js`, SSE en `/api/stream`,
  archivos estáticos de `src/public` embebidos con `rust-embed`.
- `src/config.rs`: carga/guardado de `config.json` igual que `server.js` (`AIPULSE_HOME` o la
  carpeta que contiene `config.example.json`, buscada hacia arriba desde el exe y el cwd
  en desarrollo; junto al exe instalado cuando corre elevado).
- `src/collectors/*`, `src/services/*`: un archivo por módulo JS.
- Estado compartido: `Arc<AppState>` con `tokio::sync::RwLock`.

## Paridad

`scripts/parity.mjs` compara JSON de Node y de Rust por endpoint. Para Node se levanta una
copia aparte en otro puerto (nunca el 19876 en uso).

## Aislamiento (obligatorio en todo módulo que escriba archivos o hable hacia afuera)

Otras sesiones de Claude dependen del widget vivo y de `~/.claude/settings.json`.

- Toda ruta bajo `~/.claude/ai-pulse` sale de `paths::data_dir()`: env `AIPULSE_DATA_DIR` si está y el proceso no corre elevado.
- Con `AIPULSE_SANDBOX=1`: `hooksManager` escribe en `<data_dir>/sandbox/claude-settings.json` y
  `<data_dir>/sandbox/gemini-hooks.json` en vez de `~/.claude/settings.json` / `~/.gemini/...`;
  ntfy, túnel, ssh remoto, notificaciones de escritorio y sonidos quedan apagados;
  `windowFocuser`/`remoteResponder` no escriben locks de presencia reales.
- Los tests nunca escriben en el home real (usar `tempfile`).
- Leer (`~/.claude/projects`, `~/.codex/sessions`, bases de AGY) sí está permitido.
