# ⚡ AI Pulse Widget — Claude, Google Antigravity (AGY) & Codex HUD

![License: MIT](https://img.shields.io/badge/License-MIT-e09f3e.svg)
![Platform: Windows](https://img.shields.io/badge/Platform-Windows%2010%2F11-f59e0b.svg)
![Tauri](https://img.shields.io/badge/Tauri-2-14100c.svg)
![Security: Local-First](https://img.shields.io/badge/Security-127.0.0.1%20Loopback-10b981.svg)

**AI Pulse Widget** es un HUD flotante *Always-on-Top* y centro de telemetría en tiempo real para Windows, diseñado con estética **Obsidian, Ochre & Amber** para desarrolladores que trabajan en simultáneo con **Claude (Code CLI & Desktop App)**, **Google Antigravity (`AGY` CLI & IDE)**, **OpenAI Codex (CLI)** y agentes en **servidores remotos (SSH / Webhooks / ntfy.sh)**.

---

## ✨ Características Principales

### 💊 1. Doble Modo con Ancho Unificado (`736px`) y Always-on-Top Real
- **Modo Píldora Compacta (`736 × 56 px`)**:
  - Se acopla discretamente en la esquina superior derecha de tu pantalla.
  - Muestra en vivo el estado de actividad global, alertas pendientes y bloques dedicados con separación visual clara:
    - **CLAUDE**: Porcentaje de cuota de sesión (`5h`) y semanal (`7d`), indicador de regalo/reseteo de cuota semanal vigente (`🎁`) y tokens efectivos del día.
    - **AGY**: Porcentaje de cuota de ventana de `5h` y semanal (`7d`) más tokens efectivos del día.
    - **CODEX**: Porcentaje de cuota de `5h` y `7d` informado por Codex, con tokens del día.
  - **Botón Diana (`🎯`)**: Enfoca con un clic la ventana exacta que requiere tu atención (diferenciando consolas de Windows Terminal / PowerShell mediante coincidencia del árbol de procesos padre-hijo y título de pestaña) **sin perder jamás el nivel `screen-saver` Always-on-Top** sobre Chrome u otras aplicaciones.
- **Modo Panel Expandido (`736 × 640 px`)**:
  - Se despliega conservando exactamente el mismo ancho (`736px`) que la píldora contraída.
  - **Sin icono en la barra de tareas** (`skipTaskbar: true`), operando limpiamente desde el área de notificaciones (System Tray) con menú contextual completo.

### 🧠 2. Detección en Tiempo Real (Claude, AGY y Codex)
- **Claude Desktop App (Windows)**:
  - Decodifica en tiempo real los bloques comprimidos con Snappy y los registros en vivo `antalytics_queue_v1` de LevelDB (`%APPDATA%\Claude\Local Storage\leveldb`) junto con `%APPDATA%\Claude\logs\main.log`.
  - Detecta al instante cuando Claude Desktop está **pensando / generando respuesta (`⚡ Activa`)** y cuando acaba de responder y queda **esperando tu respuesta (`💬 Lista`)**, evitando falsos positivos de conversaciones inactivas.
- **Claude Code CLI, Google Antigravity (`AGY`) y Codex**:
  - Monitoreo híbrido por inspección de transcripts JSONL (`~/.claude/projects`, `~/.gemini/antigravity-cli`, `~/.codex/sessions`), sesiones activas por PID y **Hooks instantáneos** (`Stop`, `Notification`, `PreToolUse`) para Claude y AGY.
  - **Codex**: lee de forma incremental los rollouts JSONL locales (respeta `CODEX_HOME`). Agrega tokens por sesión y por día y toma el uso de `5h`/`7d` de los eventos `rate_limits` de esos mismos archivos. No lee `auth.json` y no llama a modelos.
  - **AGY**: detecta en los logs locales los errores de cuota agotada (429) y el plazo de reset que informa el propio CLI. No deduce qué ventana se agotó.

### 📊 3. Telemetría de Cuotas (`5h` / `7d`), Cuenta Regresiva de Resets y Detección de Bonus (`🎁`)
- Barras duales de consumo para la ventana rotativa de **5 horas** y el límite **semanal de 7 días**, para **Claude**, **AGY** y **Codex**.
- **Cuenta regresiva exacta de reseteo** (`⏱ 3h 42m` / `⏱ 4d 11h`) visible directamente en los encabezados de cuota.
- **Detector de Regalos / Resets Semanales de Claude (`🎁`)**:
  - Detecta caídas abruptas en el consumo semanal (`7d`) fuera de la fecha programada de renovación.
  - Muestra el badge `🎁` **únicamente mientras el beneficio corresponde al ciclo semanal vigente**, ocultando automáticamente reseteos históricos de semanas pasadas.
- **Lectura vencida de Claude (`ant.`)**:
  - Claude Desktop escribe su historial de cuota cada ~15 minutos. Si deja de hacerlo, el último valor puede ser de una semana anterior, así que el widget **no lo presenta como actual**.
  - Con la lectura vencida, los porcentajes aparecen como `--%` con el marcador `ant.`, las barras se muestran como una pista punteada (nunca como un `0%` real) y el tooltip indica cuándo fue la última lectura y cuál era su valor. Abrí Claude Desktop para actualizarla.
  - Campos de la API: `planQuota.stale` (`true` cuando la lectura está vencida), `lastKnownFiveHourPct` / `lastKnownSevenDayPct` (último valor conocido) y `updatedAt`.
- **Pestañas actualizadas sólo cuando cambia algo**: tablas, gráficos y listas se reconstruyen únicamente si cambian los datos visibles, así no se pierden clics, selección ni scroll.
- **Pestaña "Uso" (Historial, Actividad de 6 Meses y Proyectos)**:
  - **Evolución de cuota oficial (`1h` / `24h` / `7d` / `30d`)**: persiste muestras oficiales de Claude (`5h`/`7d`) y Codex (`5h`/`7d`) en `~/.claude/ai-pulse/usage-history.json` (máximo una cada ~5 min, retenidas por 30 días, sin inventar ceros cuando el dato es desconocido) y las grafica en SVG nativo (`/api/usage/history`).
  - **Mapa de calor de actividad (6 meses / 26 semanas)**: calendario estilo GitHub con intensidad diaria de tokens y hora pico local.
  - **Uso y costo estimado por proyecto**: agrega desde los transcripts locales de Claude y sesiones de Codex los tokens (`entrada`, `salida`, `lectura/escritura de caché`) y un costo estimado en USD según tarifas de lista de API por familia (`opus`, `sonnet`, `haiku`, `codex`), con caché incremental por `mtime` y tamaño de archivo (`/api/usage/projects`).

### 🌐 4. Monitoreo de CLIs Remotos (SSH con Llave Privada, `ntfy.sh` y Webhook)
- **Sondeo SSH con soporte de llave privada (`-i`)**: Configurá servidores remotos (`usuario@ip`, puerto y ruta a tu clave privada como `~/.ssh/id_ed25519` o `C:\Keys\server.pem`) para monitorear sesiones remotas sin instalar agentes adicionales.
- **Relay `ntfy.sh` opcional, sin abrir puertos**: Recibí notificaciones instantáneas cuando un agente remoto en un contenedor o VPS termina su tarea o solicita permisos. Es un canal opcional: si no lo activás, no se conecta.

### 📱 5. Acceso desde el Celular (PWA y Widget Android)
- La interfaz web se sirve desde el mismo servidor local y se puede instalar como PWA (`manifest.json` con iconos `any` y `maskable`).
- El Service Worker (`sw.js`) es **mínimo a propósito**: sólo habilita la instalación. No guarda caché, porque el servidor responde con `no-cache` (estado en vivo, SSE y API).
- Si el widget no puede mostrar una URL válida desde el cliente actual (por ejemplo, porque el servidor no entrega el token a clientes que no son loopback), indica *"no disponible desde este cliente"* en lugar de imprimir valores vacíos o `undefined`.

---

## 🚀 Instalación y Uso Rápido

### Requisitos Previos
- **Windows 10 / 11** (64-bit)
- **Rust** estable (`cargo`) para compilar el widget.
- **Node.js 18+** sólo para los hooks locales, la línea de estado de Claude y las pruebas de `src/`.

### 1. Clonar
```powershell
git clone https://github.com/knupson/widget-ia.git
cd widget-ia
```

### 2. Compilar e instalar el widget
Desde una consola elevada (el widget tiene que tener la misma elevación que Windows Terminal para enfocar sus pestañas):
```powershell
pwsh -File scripts\instalar-widget.ps1
```
Compila `src-tauri` en release, copia el ejecutable a `C:\Program Files\AI Pulse Widget\`, deja al lado `aipulse-home.txt` con la ruta del repo (ahí siguen `config.json`, `assets` y `src/scripts`), actualiza la tarea programada `AI Pulse Widget (elevado)` y el acceso directo del menú Inicio, y lo arranca. `-SinCompilar` reinstala el último build.

### 3. Desarrollo y pruebas
```powershell
cd src-tauri
cargo test
cargo run              # debug: puerto 19877, nunca el 19876 del widget instalado
cargo run -- --headless
```
Las reglas para probar sin tocar el widget en uso (`AIPULSE_PORT`, `AIPULSE_HOME`, `AIPULSE_DATA_DIR`, `AIPULSE_SANDBOX`) están en [`src-tauri/PORT.md`](src-tauri/PORT.md).

```powershell
npm run check
npm test
```
- `npm run check` corre `node --check` sobre `src/**/*.js` y `test/**/*.js`.
- `npm test` ejecuta las pruebas de los módulos Node de `src/` (`node --test test/`), sin dependencias externas.

---

## 🗂️ Estructura del Proyecto

| Archivo / Directorio | Descripción |
| :--- | :--- |
| [`src-tauri/`](src-tauri/) | El widget: app Tauri 2 en Rust. Ventana de `736px` (píldora `56px`, panel `640px`), `Always-on-Top`, bandeja del sistema, servidor local `127.0.0.1:19876` (axum, SSE) y todos los colectores. Carga la interfaz de `src/public/` sin cambios. |
| [`scripts/instalar-widget.ps1`](scripts/instalar-widget.ps1) | Compila e instala el widget en `Program Files` (ver arriba). |
| [`src/server.js`](src/server.js) | Versión Node anterior del servidor local (`127.0.0.1:19876`), stream SSE (`/api/stream`), agregador de cuotas y protección de origen. |
| [`src/collectors/claudeCollector.js`](src/collectors/claudeCollector.js) | Recolector de Claude Code CLI y decodificador LevelDB/Snappy + `antalytics_queue_v1` de Claude Desktop App. Marca como vencida la lectura de cuota antigua. |
| [`src/collectors/agyCollector.js`](src/collectors/agyCollector.js) | Recolector de sesiones, subagentes, modelos y cuotas de Google Antigravity (`AGY`). |
| [`src/collectors/agyQuotaStatus.js`](src/collectors/agyQuotaStatus.js) | Lectura de los logs locales de AGY: errores 429 de cuota agotada y plazo de reset informado. |
| [`src/collectors/codexCollector.js`](src/collectors/codexCollector.js) | Recolector de Codex: rollouts JSONL locales (`CODEX_HOME` o `~/.codex`), tokens por sesión y día, cuota `5h`/`7d` de `rate_limits`. |
| [`src/collectors/remoteManager.js`](src/collectors/remoteManager.js) | Gestor de sesiones remotas por stream `ntfy.sh`, Webhook HTTP y sondeo SSH seguro con soporte `-i`. |
| [`src/services/conversationReader.js`](src/services/conversationReader.js) | Lector del historial conversacional del chat en vivo. |
| [`src/services/windowFocuser.js`](src/services/windowFocuser.js) | Motor Win32 (`user32.dll` + árbol de procesos CIM) para enfocar la consola o ventana exacta de cada sesión. |
| [`src/services/hooksManager.js`](src/services/hooksManager.js) | Instalador en 1 clic de hooks locales para `~/.claude/settings.json` y `~/.gemini/antigravity-cli/hooks.json`. |
| [`src/services/usageHistory.js`](src/services/usageHistory.js) | Persistencia del historial de porcentaje de cuota oficial (`5h`/`7d` de Claude y Codex, muestreo cada ~5 min, poda a 30 días). |
| [`src/services/projectUsage.js`](src/services/projectUsage.js) | Agregador incremental (caché por `mtime`/`size`) de actividad diaria de 6 meses y tokens + costo estimado en USD por proyecto. |
| [`src/public/`](src/public/) | Interfaz de usuario (HTML5, CSS3 con tema *Obsidian & Ochre*, gráficas SVG, [`usage.js`](src/public/usage.js) y audio WebAudio sintetizado). Incluye la PWA: `manifest.json`, `sw.js` e iconos. |
| [`test/`](test/) | Suite de pruebas unitarias nativas (`node --test`) para colectores, historial de cuota, agregador de proyectos y helpers de UI. |
| [`scripts/check.js`](scripts/check.js) | Chequeo de sintaxis de todos los JS del proyecto (`npm run check`). |

---

## 🔒 Seguridad, Privacidad y Licencia

- **Seguridad ([`SECURITY.md`](SECURITY.md))**: El servidor escucha en `127.0.0.1` (loopback) por defecto, valida las cabeceras `Host`/`Origin` contra DNS Rebinding y CSRF, sanitiza los argumentos SSH y la interfaz sólo accede a los comandos de Tauri que expone el widget.
- **Privacidad ([`PRIVACY.md`](PRIVACY.md))**: Sin telemetría propia. El widget lee en modo de solo lectura los archivos locales de Claude, AGY y Codex. Los canales externos (ntfy, SSH, túnel) son opcionales. Si hay credenciales locales de Antigravity, el widget consulta la cuota oficial de AGY en Google con tu access token de sesión (ver el detalle en PRIVACY.md). Tu archivo `config.json` está excluido del control de versiones (`.gitignore`).
- **Licencia ([`LICENSE`](LICENSE))**: Distribuido bajo la licencia **MIT**.
