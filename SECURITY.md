# Política de Seguridad (`SECURITY.md`)

**AI Pulse Widget** lee la telemetría de tus herramientas en tu máquina. Este documento describe **sólo lo que el código hace hoy**. Si algo acá no coincide con el código, el código manda y conviene reportarlo.

---

## 🛡️ Arquitectura de seguridad

### 1. Servidor local y `bindHost`
- El servidor (`src-tauri/src/server/`) escucha en `bindHost`. Si el `config.json` no tiene `bindHost`, el valor es **`127.0.0.1`** (sólo loopback). El código **nunca** reescribe `bindHost` a `0.0.0.0` por su cuenta.
- Escuchar en la LAN requiere que **vos** escribas `"bindHost": "0.0.0.0"` (o una IP) en `config.json`. Al arrancar con una IP no loopback, el servidor deja un aviso en consola. En ese modo, los clientes de la LAN necesitan token, salvo la vinculación por aprobación y la descarga del APK (ver puntos 2 y 7).
- El túnel Cloudflare (si lo activás) siempre apunta a `http://127.0.0.1:<port>`, sin importar `bindHost`.

### 2. Autenticación
El widget instalado corre **elevado** (tiene que enfocar y escribir en un Windows Terminal elevado) y los demás procesos de tu usuario no. Por eso ningún pedido local puede actuar sin token, aunque venga de `127.0.0.1`.
- **Toda petición `/api/` que modifica algo (POST/PUT/DELETE/PATCH) exige token, también desde loopback.** Lo mismo `GET /api/sessions/messages` (contenido de conversaciones) y todo lo que devuelva datos sensibles, salvo el canje de una solicitud de vinculación previamente aprobada.
- Excepción para hooks: `POST /api/hooks/event`, que usan los hooks de Claude y AGY (`src/scripts/local-hook.mjs`, sin token). Sólo se acepta desde loopback, **sin** `Origin` ni `Sec-Fetch-Site` (una página web abierta en el navegador sí los manda y queda rechazada), con cuerpo de hasta 16 KiB y un máximo de 200 estados guardados. Sólo registra eventos: no enfoca, no responde ni cambia la configuración. Los avisos de permiso que llegan sólo por esta vía se muestran como «no verificado».
- **Vinculación Android sin QR ni escritura de claves**: el celular usa su base LAN para `POST /api/pair/request` con el modelo del dispositivo. Sólo se admiten **otros dispositivos de la LAN privada IPv4**: se rechazan loopback (`127.0.0.1`, `::1`, `::ffff:127.0.0.1`) y cualquier IP que pertenezca a las interfaces propias de la PC, además de cualquier pedido con `cf-connecting-ip`, `x-forwarded-for`, `Origin` o `Sec-Fetch-Site`. El header `Host` debe ser una IP privada o loopback con el puerto del servidor (nunca un nombre de host arbitrario). El servidor sanea el nombre del dispositivo (quita cualquier texto con aspecto de IP o paréntesis/corchetes y limita a 40 caracteres), genera un ID aleatorio de 128 bits y un **código numérico aleatorio de 6 dígitos** que vence a los 120 s, y lo devuelve al celular (`Código: 123456 — aprobá en la PC si coincide`). La cola admite como máximo una solicitud pendiente por IP y tres en total (si está llena responde HTTP 429 **sin desalojar** otras solicitudes), con límite de cinco intentos por IP cada diez minutos.
- El panel de la PC consulta `GET /api/pair/pending` con autenticación local y muestra la tarjeta con el código grande (`📱 <dispositivo> pide vincularse — código 123456`), la IP real del socket vista por el servidor y los botones **Aceptar / Rechazar**. La UI actualiza las tarjetas por ID sin recrearlas cada 2 s, mantiene **Aceptar** deshabilitado durante los primeros 2 s desde que aparece la tarjeta y autoexpande el panel desde modo píldora como máximo una vez cada 60 s. `POST /api/pair/approve` y `/api/pair/reject` exigen token. Los IDs y códigos no se incluyen en snapshots, SSE ni notificaciones. La notificación de escritorio sólo anuncia el nombre saneado del dispositivo (hasta 40 caracteres).
- `GET /api/pair/status?id=...` aplica las mismas restricciones de red y de `Host`, y sólo responde al peer IP que creó la solicitud comparando el ID en tiempo constante. Tras aprobar, sigue entregando el token remoto vigente, el tópico ntfy y las bases LAN/túnel al mismo peer e ID hasta que vence la solicitud (120 s, por si el celular pierde una respuesta) y luego la elimina; usa `Cache-Control: no-store`. Rechazadas o vencidas no entregan secretos. En Android el sondeo tolera errores/timeouts transitorios y sigue consultando hasta el vencimiento.
- Android guarda esos datos en sus preferencias privadas (`android:allowBackup="false"`). Cualquier respuesta 2xx restablece `authRequired = false`. Tocar la insignia de estado sólo inicia la vinculación si no hay token o si `authRequired` es `true`. Si recibe 401, ofrece volver a vincular y hace como máximo un intento automático por inicio del proceso de la app. La PC debe estar accesible por LAN para vincular o recuperar acceso después de rotar el token.
- Al extraer credenciales de `Cookie`, el servidor considera como máximo la primera aparición de cada nombre de cookie.
- Las lecturas sin datos sensibles (`/api/widget/compact`, `/api/state`, `/api/stream`, uso) siguen abiertas para loopback.
- **Token local de la ventana**: al arrancar se genera uno aleatorio que vive sólo en memoria (nunca en disco, en una respuesta HTTP ni en el log). La ventana del widget lo recibe por el script de inicio de Tauri, como cookie `ai_pulse_ui_v2`. `GET /` ya no entrega ninguna cookie y además expira la vieja `ai_pulse_token`.
- **Abrir en el navegador**: se pasa un código de un solo uso que vence a los 60 s; la página lo canjea por la cookie. El token persistente nunca va en una URL ni en una línea de comandos.
- **Celular, LAN y túnel**: usan `remoteAuthToken` en `Authorization: Bearer`, `X-Auth-Token` o `?token=` (la UI lo usa para SSE y para los enlaces/QR; ese formato queda en el historial del navegador).
- **Rate limit**: 10 intentos fallidos por IP en 10 minutos bloquean esa IP (HTTP 429) por el resto de la ventana. Por el túnel la IP se toma de `cf-connecting-ip`.
- Para regenerar `remoteAuthToken`: borrá ese campo de `config.json` (ver punto 4) y volvé a emparejar el celular.

### 2b. Lectura de credenciales de Antigravity (AGY)
- `src/collectors/agyQuotaStatus.js` lee el access token OAuth de tu sesión local de Antigravity y lo envía **sólo** a `businessaicode.googleapis.com` (cabecera `Authorization`) para leer tu cuota oficial. Es el único caso en que el widget usa un token ajeno a `remoteAuthToken`.
### 3. Validación de Host y Origin (anti DNS-rebinding y CSRF)
- `Host` debe ser exactamente `127.0.0.1:<port>` o `localhost:<port>` para considerarse loopback. Otros valores se tratan como remotos (exigen token).
- `Origin` debe ser exactamente `http://127.0.0.1:<port>` o `http://localhost:<port>` (mismo puerto). Cualquier otro origen recibe **HTTP 403** desde loopback.
- No se usa `Access-Control-Allow-Origin: *`.

### 4. Token: dónde viaja y dónde NO
- **Nunca se envía a ntfy.sh.** El aviso de túnel activo y las alertas push llevan sólo la URL pública, sin token. El celular ya tiene su clave guardada.
- El watchdog del túnel consulta `/api/widget/compact` con `Authorization: Bearer` (no en la URL).
- `/api/state` y el stream SSE **no incluyen `remoteAuthToken`**. Las URLs de acceso móvil (`mobileAccess`) incluyen el token **sólo** para clientes loopback autenticados (la ventana local conserva sus enlaces/QR); para LAN, túnel y lecturas sin autenticar se entregan sin `token=`. La app Android se vincula por aprobación, sin QR.
- **El APK no contiene token ni tópico ntfy**: el build sólo inyecta la base LAN y una base de túnel vacía. No lee configuración ni consulta al widget y puede compilar sin elevación. Las credenciales se obtienen mediante la aprobación en la PC; la vinculación HTTP en la LAN requiere una red de confianza.
- `config.json` guarda el token en texto plano. En la instalación elevada vive en `C:\Program Files\AI Pulse Widget\config.json` con acceso **sólo para Administradores y SYSTEM** (el widget lo fija en cada arranque). Una copia vieja en el repo se migra una vez **sin** el token (se genera uno nuevo) y el instalador la borra. Cuando el widget corre elevado ignora todas las variables `AIPULSE_*`, porque cualquier proceso del usuario las puede definir en `HKCU\Environment`.

### 5. Comandos de respuesta por ntfy: firmados
- Un `remote_reply` recibido por ntfy se ejecuta **sólo si**: trae `sig` (HMAC-SHA256 con `remoteAuthToken`), `ts` está a ±2 minutos del reloj local y la firma no fue usada antes (cache en memoria).
- El formato exacto está en el comentario al inicio de `src/collectors/remoteManager.js`.
- Un comando que no cumple cualquiera de esas reglas se descarta sin responder.
- Si el `sessionId` no coincide con una sesión abierta, no se hace ningún fallback a "la primera sesión en espera".
- **Limitación conocida**: los mensajes de *estado* (no comandos) que llegan por ntfy (`ntfy` relay de CLIs remotos) **no van firmados**. Quien conozca el tópico puede inyectar sesiones falsas en el panel. Por eso el tópico debe ser largo y aleatorio (8 a 64 caracteres `[A-Za-z0-9_-]`).
- Los textos de los comandos viajan por ntfy codificados en Base64 (no cifrados). Ver `PRIVACY.md`.

### 6. Endpoints y datos
- `POST /api/remote/report` exige token (ya no es público). Las sesiones remotas tienen tope de 200 y expiran a los 5 minutos sin recibir novedades.
- `POST /api/remote/test` está **desactivado** salvo que `config.devMode` sea `true` (devuelve 404).
- `POST /api/config` valida `ntfyTopic` con `^[A-Za-z0-9_-]{8,64}$`.
- Los cuerpos JSON están limitados a 256 KB (HTTP 413). Los errores internos devuelven 500 sin detalle.
- `POST /api/admin/handover` exige token. Antes de mandarlo, el widget que arranca verifica que el proceso que escucha en el puerto sea el mismo ejecutable instalado.

### 7. Archivos estáticos y APK
- La raíz estática (`src/public`) **no sirve** `.apk`, archivos que empiecen con punto ni `config*.json`. Responden 404.
- El APK se sirve únicamente por `GET /api/apk`: sin token sólo a peers de LAN privada o loopback sin headers de proxy; por túnel o desde una IP pública exige autenticación, con límite de 20 descargas por IP cada 10 minutos (HTTP 429).
- Cuando el widget corre **elevado**, sirve **exclusivamente** `<directorio del exe instalado>\apk\ai-pulse.apk` (en `C:\Program Files\AI Pulse Widget\apk\ai-pulse.apk`, copiado allí por `scripts/instalar-widget.ps1`, bajo ACL de escritura sólo para administradores) y jamás lee el APK desde el repositorio escribible por el usuario. Sin elevación (desarrollo y tests) usa `config.home/apk/ai-pulse.apk`. No existe fallback a `src/public/ai-pulse.apk`, ni ventana temporal, ni `/api/apk/open`.
- Al abrir el APK se rechazan enlaces simbólicos y reparse points en cada componente de la ruta (`symlink_metadata` / `FILE_ATTRIBUTE_REPARSE_POINT` y `FILE_FLAG_OPEN_REPARSE_POINT`), se comprueba con `GetFinalPathNameByHandleW` que el archivo abierto coincida con la ruta esperada, se lee con tope de 50 MB y sin retener el lock de escritura del estado global.

### 8. Sondeo SSH (`src/collectors/remoteManager.js`)
- Se usa `child_process.execFile('ssh', ...)` sin shell local.
- `target` debe cumplir `^[a-zA-Z0-9._-]+(@[a-zA-Z0-9._-]+)?$`. `port` debe ser entero entre 1 y 65535. `keyPath` no puede empezar con `-`, no puede tener caracteres de control y debe existir como archivo. Si falla, el host queda en error y no se ejecuta `ssh`.
- Se pasa `--` antes del destino para evitar inyección de opciones.
- Opciones fijas: `BatchMode=yes`, `ConnectTimeout=5`, `StrictHostKeyChecking=accept-new`. **`accept-new`** significa que la primera conexión acepta la clave del host sin preguntar (TOFU); las siguientes sí se verifican.
- El script que corre en el host remoto (`sh`, codificado en Base64) sólo lee `~/.claude/sessions`, `~/.gemini/antigravity-cli/brain` y la lista de procesos del usuario.

### 9. cloudflared (túnel)
- El binario se descarga sólo por HTTPS desde `github.com`, `objects.githubusercontent.com` o `release-assets.githubusercontent.com`. Cualquier otro host en una redirección se rechaza.
- Si GitHub publica el SHA256 del asset de la última release (campo `digest` de la API), la descarga se verifica contra ese hash antes de usarla. **Si GitHub no lo publica, la descarga NO se verifica** y queda un aviso en consola (TODO en el código).
- Orden de búsqueda: `bin/cloudflared.exe` (descargado), luego `Program Files`, y sólo al final `where.exe` (PATH), aceptando únicamente una ruta absoluta llamada `cloudflared.exe`.

### 10. Aislamiento de la ventana (Tauri, `src-tauri/`)
- La interfaz se carga desde `http://127.0.0.1:<puerto>` y sólo puede invocar los comandos que lista `src-tauri/permissions/widget-shell.toml` (`set_mode`, `get_mode`, `set_always_on_top`, `set_opacity`, `open_external`, `copy_text`, `hide_to_tray`, `quit_app`), habilitados por `src-tauri/capabilities/remote.json`.
- `open_external` sólo abre URLs que empiezan con `http://` o `https://`.
- El ejecutable se instala en `C:\Program Files\AI Pulse Widget\` (sólo escribible por administradores) porque corre elevado.
- **Nada de código del usuario con privilegios elevados**:
  - `cloudflared`, `agy` y `codex` se lanzan **sin elevación**, con el token de la sesión de Explorer, y en un Job que termina todo el árbol al cortarlos. Si no se puede bajar la elevación, no se lanzan. `cloudflared` elevado sólo se busca o descarga en `C:\Program Files\AI Pulse Widget\bin\`.
  - Los enlaces se abren con `explorer.exe` sin elevación.
  - Los scripts de PowerShell se pasan por stdin a `powershell.exe` de System32 (sin archivos `.ps1` temporales), con un entorno armado a mano: `PATH` y `PSModulePath` sólo del sistema y `TEMP` en una carpeta de la máquina.
  - Al arrancar elevado se borran del entorno `WEBVIEW2_*`, `COR_*`, `COMPLUS_*`, `CORECLR_*` y `DOTNET_STARTUP_HOOKS`.

### 11. Binarios versionados
El repositorio **sí versiona un ejecutable** (`git ls-files "*.exe"`):
- `src/services/fullscreenWatcher.exe`: lo usa sólo el servidor Node anterior (`src/server.js`); el widget Rust no lo necesita. No pude verificar acá cómo se compila.

El ejecutable del widget no se versiona: se compila desde `src-tauri` con `scripts/instalar-widget.ps1`.

Para verificarlos: calculá el hash (`Get-FileHash -Algorithm SHA256 <archivo>`) y comparalo con el de un build propio desde el código fuente, o con el que publique el autor. No confíes en un `.exe` de terceros sin comprobar su hash.

Los binarios que **no** se versionan: `bin/cloudflared.exe` (descargado, ver punto 9) y `apk/ai-pulse.apk` (build local, ignorado por Git).

---

## 🚨 Reporte de vulnerabilidades

Si descubrís una vulnerabilidad de seguridad en este repositorio:

1. **No abras un Issue público** si el reporte incluye un exploit funcional.
2. Enviá el reporte a través de [GitHub Security Advisories](https://github.com/knupson/widget-ia/security/advisories/new) en el repositorio `knupson/widget-ia`.
3. Incluí los pasos para reproducir el problema y el impacto potencial. Recibirás respuesta y parche a la brevedad.
