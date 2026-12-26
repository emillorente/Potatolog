# Validación de entrega — PotatoLog

## Estado: NO TERMINADA (falta evidencia exacta de copia)
La automatización de **GUI nativa y portapapeles** no estaba disponible en este entorno (`AX=false`, `post=false`). Ese bloqueo histórico se refería únicamente a la automatización, no al uso manual de la app. **No modificar la configuración del paquete ni habilitar debug** (ni depuración remota de WebKit). El smoke de arranque/firma/HTTP documentado abajo **no** es prueba de controles ni de copia.

Sigue pendiente la evidencia exacta de que la acción de copiar un mensaje deje en el portapapeles el contenido esperado; por tanto no se declara cierre funcional completo.

## Prueba manual reportada por el usuario
El 2026-12-26, tras revisar el paquete local macOS, el usuario reportó: «Ya lo he probado y parece que funciona todo». Se registra como prueba manual reportada por el usuario, no automatizada. No se infieren pasos concretos, formatos de archivo probados ni confirmación exacta del contenido del portapapeles, y no se concedieron permisos de Accesibilidad ni se habilitó debug para esta prueba.

## Artefacto y firma local
- Bundle (relativo a la raíz del repo): `target/release/bundle/macos/PotatoLog.app`
- SHA del ejecutable: `18727c3fa10d1ce6a4c43266f7c3afe9765d2f4fd6805e24dd843ab2384ad0af`
- Firma local válida (sin notarización), construida desde `src-tauri` con Tauri 2.13.1:
  `APPLE_SIGNING_IDENTITY=- tauri build --ci --bundles app -- --locked`
  Verificación: `codesign --verify --deep --strict target/release/bundle/macos/PotatoLog.app`.

## Smoke de arranque (no equivale a prueba de controles/copia)
- Lanzamiento: `open -n target/release/bundle/macos/PotatoLog.app` → PID 9121 desde el bundle, ventana visible.
- Se comprobaron los hashes y CSP de los tres assets servidos (`/`, `/api.js`, `/app.js`).
- El HTTP embebido (127.0.0.1:8731) sube, filtra y pagina, y devuelve mensajes de fixtures sintéticos de ambos formatos.
- Cierre normal por AppKit: proceso finalizado y puerto 8731 liberado.

## Pruebas ejecutadas
- Workspace: **28/28** pruebas debug + release; `fmt` y `build` OK.
- Chromium/Brave headless por CDP (solo fixtures sintéticos; scripts y evidencias temporales fuera del repo, no versionados):
  - `node ui_test.mjs`: **46 checks** (23 en 1024×768 y 23 en 1366×768), sin excepciones JS no esperadas.
  - `node potatolog-race-test.mjs`: **6 pruebas deterministas** (`loadGeneration`).
  - `node browser_race_test.mjs`: **3 carreras reales** de dos selecciones en navegador.
- Revisión: GLM-5.3 aprobó técnicamente el diff y el bundle, **pero no el cierre funcional**.

## Comparación release final (rendimiento)
3 procesos por formato, 200k filas (1/4 needle); carga HTTP + primera consulta `limit=100&msg=needle`; 30 consultas idénticas calientes por proceso; pico RSS con `/usr/bin/time -l`:
- CORE (fixture 25.42 MiB): apertura 541–548 ms, p50 con caché 3.8–4.1 ms, pico RSS 332.3–332.5 MiB.
- REU (fixture 25.03 MiB): apertura 741–746 ms, p50 con caché 3.6–3.8 ms, pico RSS 326.0–326.7 MiB.

## Windows (separado)
Cross-check MSVC CLI/lib OK; desktop falta `llvm-rc`; sin Windows nativo.

## Pendientes para cerrar la validación
1. Aportar evidencia exacta de copia desde el **bundle exacto** indicado arriba y sin habilitar debug: contenido final del portapapeles frente al mensaje seleccionado. No se da por confirmada la copia a partir del reporte manual.
2. Cualquier automatización adicional de la GUI requiere Accesibilidad concedida explícitamente por el usuario; no se concedió en esta validación.
3. Criterios funcionales a documentar con evidencia (sin inferir pasos del reporte manual): abrir, filtrar, paginar, abrir/copiar mensaje y cerrar, usando fixtures sintéticos. Referencias: `synthetic_205_pagination.out` (CORE, fixture temporal de evidencias fuera del repo, no versionado) y `tests/fixtures/reu_synthetic.out` (REU, relativo al repo).
