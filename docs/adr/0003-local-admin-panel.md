# ADR 0003: Panel de administración local para editar la botonera

## Contexto
Definir botones a mano en `config.toml` es poco accesible. Pero editar la allowlist equivale a ejecutar comandos arbitrarios: si el teléfono pudiera hacerlo, un móvil perdido pasaría de "aprieta mis botones" a "controla el PC" (rompe ADR 0002).

## Decisión
1. El editor es un **proceso aparte**, `koudai admin`, en `127.0.0.1` con puerto efímero. El servidor del teléfono no gana ninguna ruta ni capacidad nueva.
2. No se confía en "la petición es local": `tailscale serve` también llega desde loopback (ver `peer_key`). El acceso exige un **token de un solo uso** impreso en la terminal (cookie `HttpOnly; SameSite=Strict`), `Host` exacto (anti DNS-rebinding) y `Origin` exacto en toda mutación (anti CSRF). La sesión del teléfono no sirve aquí ni al revés.
3. Se guarda reescribiendo solo las tablas `[[actions]]` (cabecera intacta, copia `config.toml.bak`, escritura atómica, validación previa: ids únicos `[a-z0-9_-]`, timeout 1–300).
4. El servidor del teléfono **recarga solo las acciones** al cambiar el `mtime` del archivo (cada 2 s). Un archivo inválido se ignora y se conserva la lista anterior. `bind`, `port` y `shared_dir` siguen requiriendo reinicio.

## Consecuencias
- Los comentarios colocados entre acciones se pierden al guardar desde el panel (queda la copia `.bak`).
- Un proceso local de otro usuario del mismo equipo no puede usar el panel sin el token; el token viaja por la terminal, no por argumentos de procesos.
