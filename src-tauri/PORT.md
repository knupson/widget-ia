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

## Seguridad (tareas 12, 13 y 14)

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
- Toda mutación HTTP exige token, incluso desde loopback. Las excepciones son
  `POST /api/hooks/event` local, que sólo registra eventos, y la solicitud de
  vinculación LAN sin credenciales (no autoriza ninguna acción por sí sola).
  Las lecturas públicas y SSE ocultan secretos y URLs de emparejamiento;
  el manifest público no lleva token.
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

### Vinculación del celular (tareas 14 y 15)

- El APK no contiene token ni tópico ntfy. `scripts/build-android-apk.js` sólo
  inyecta la IP LAN local con puerto 19876 y túnel vacío; no lee configuración
  ni hace pedidos al widget. `--compile-only` valida las fuentes con Java 8 sin
  resolver ni usar el keystore. El build no necesita elevación. En Android no se
  usan clases internas anónimas ni privadas para compatibilidad con D8, y el
  manifest declara `android:allowBackup="false"`.
- El celular solicita `POST /api/pair/request` sólo desde **otro dispositivo** en
  la LAN privada IPv4: se rechazan loopback y cualquier IP propia de las
  interfaces de la PC (reutilizando el descubrimiento de IPs locales). También se
  rechazan headers de proxy, `Origin` y `Sec-Fetch-Site` (incluso vacíos), y se
  exige que `Host` sea una IP privada o loopback con el puerto del servidor.
- Nombre del dispositivo saneado (sin IPs ni paréntesis/corchetes, hasta 40
  caracteres), ID aleatorio de 128 bits, código de verificación aleatorio de 6
  dígitos, vencimiento de 120 s, una solicitud pendiente por IP, cola máxima de
  tres solicitudes sin desalojar otras (429 si se llena) y cinco intentos por IP
  cada diez minutos.
- El panel consulta `/api/pair/pending` sólo con autenticación local y muestra
  `📱 <device> pide vincularse — código 123456` junto con la IP real del peer y
  Aceptar/Rechazar. Las tarjetas se actualizan por ID sin recrearlas cada 2 s,
  Aceptar permanece deshabilitado 2 s al aparecer la tarjeta y la autoexpansión
  desde modo píldora ocurre como máximo una vez cada 60 s. Ambas mutaciones
  exigen token; el aviso de escritorio usa el callback existente sin ID ni código.
  Snapshots y SSE no incluyen solicitudes, códigos ni IDs.
- El celular muestra `Código: 123456 — aprobá en la PC si coincide` y sondea
  `/api/pair/status` cada 2 s por hasta 120 s tolerando errores o timeouts
  transitorios hasta el vencimiento. El ID se compara en tiempo constante y se
  vincula al peer original. Aprobado, sigue entregando el token vigente, tópico y
  bases al mismo peer e ID hasta vencer (120 s) y luego se elimina. No se cachean
  respuestas de vinculación. En Android `authRequired` vuelve a `false` ante
  cualquier 2xx y tocar la insignia de estado sólo inicia vinculación si falta
  token o `authRequired` es `true`.
- Al leer cookies en `candidate_tokens` y `extract_token` sólo se toma como
  máximo la primera aparición de cada nombre de cookie.
- `/api/apk` sirve el APK sin token sólo a peers privados o loopback sin headers
  de proxy (con tope de 20 descargas por IP cada 10 min y tamaño máximo de 50 MB),
  liberando el lock de escritura antes de leer el disco. Elevado sirve
  exclusivamente `<dir del exe>\apk\ai-pulse.apk` (copiado por
  `scripts/instalar-widget.ps1` a `Program Files`), rechazando reparse points en
  cada componente de la ruta y verificando `GetFinalPathNameByHandleW` contra la
  ruta esperada; sin elevación usa `config.home/apk/ai-pulse.apk`. Se eliminan el
  fallback `src/public/ai-pulse.apk`, la ventana de cinco minutos, `/api/apk/open`
  y el botón del panel. No probar el puerto 19876.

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
