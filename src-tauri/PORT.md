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

## Seguridad (tarea 12)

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
  por HTTP. Abrir el navegador transmite el token remoto por fragmento de URL.
- Toda mutación HTTP exige token, incluso desde loopback. La única excepción es
  `POST /api/hooks/event` local, que sólo registra eventos. Las lecturas públicas
  y SSE ocultan secretos y URLs de emparejamiento; el manifest público no lleva token.
- Foco, respuestas y acciones rápidas resuelven sus destinos desde el snapshot
  por identificador de sesión; ignoran PID y metadatos de destino del pedido.

## Arquitectura

- `src/main.rs`: shell Tauri (ventana, tray, modos pill/expanded, atajos, autoarranque).
- `src/server/`: HTTP (axum) con las mismas rutas que `src/server.js`, SSE en `/api/stream`,
  archivos estáticos de `src/public` embebidos con `rust-embed`.
- `src/config.rs`: carga/guardado de `config.json` igual que `server.js` (`AIPULSE_HOME` o la
  carpeta que contiene `config.example.json`, buscada hacia arriba desde el exe y el cwd).
- `src/collectors/*`, `src/services/*`: un archivo por módulo JS.
- Estado compartido: `Arc<AppState>` con `tokio::sync::RwLock`.

## Paridad

`scripts/parity.mjs` compara JSON de Node y de Rust por endpoint. Para Node se levanta una
copia aparte en otro puerto (nunca el 19876 en uso).

## Aislamiento (obligatorio en todo módulo que escriba archivos o hable hacia afuera)

Otras sesiones de Claude dependen del widget vivo y de `~/.claude/settings.json`.

- Toda ruta bajo `~/.claude/ai-pulse` sale de `paths::data_dir()`: env `AIPULSE_DATA_DIR` si está.
- Con `AIPULSE_SANDBOX=1`: `hooksManager` escribe en `<data_dir>/sandbox/claude-settings.json` y
  `<data_dir>/sandbox/gemini-hooks.json` en vez de `~/.claude/settings.json` / `~/.gemini/...`;
  ntfy, túnel, ssh remoto, notificaciones de escritorio y sonidos quedan apagados;
  `windowFocuser`/`remoteResponder` no escriben locks de presencia reales.
- Los tests nunca escriben en el home real (usar `tempfile`).
- Leer (`~/.claude/projects`, `~/.codex/sessions`, bases de AGY) sí está permitido.
