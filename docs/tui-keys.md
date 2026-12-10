# TUI: teclas

`copilot-hive tui [--config FILE] [--here]` (`--here` abre el directorio actual como pestaña extra; sin config, solo esa). Terminal mínima 60x20; el panel de agentes se oculta por debajo de 100 columnas.

| Modo | Tecla | Acción |
|------|-------|--------|
| Global | `Tab` / `Shift+Tab`, `Alt+1..9` | cambiar de proyecto dentro del grupo actual (el borrador se conserva por pestaña) |
| Normal | `}` / `{` | grupo siguiente / anterior (salta a su primera pestaña); sin efecto si no hay grupos. La barra muestra una fila con todos los grupos (nº de proyectos, `●` si trabajan, `!` rojo si hay un permiso pendiente; `!` salta a él) y, debajo, las pestañas del grupo actual (la barra se desplaza para mantener visible la activa) |
| Global | `Ctrl+C` | cancelar el turno en curso (`session/cancel`) |
| Normal | `Enter` / `i` | escribir un prompt |
| Normal | `f` | `/fleet`: abre el prompt con `/fleet ` ya escrito; tras el objetivo, Copilot reparte el trabajo en subagentes paralelos (visibles en el dashboard `d`/`s`). `/fleet` es un comando que Copilot anuncia por ACP, así que se envía tal cual |
| Normal | `Esc` | cancelar el turno en curso (pide confirmación) |
| Normal | `↑↓` / `j k`, `PgUp/PgDn`, `Home/End` | scroll del panel activo (`End` reanuda el autoscroll en la transcripción) |
| Normal | `]` / `[` | cambiar el foco entre los paneles visibles (transcripción, dashboard, Subagentes, MCP) |
| Ratón | Click izquierdo / rueda | enfocar un panel (sale del prompt si se pulsa en el sidebar) / scroll en el panel bajo el cursor |
| Normal | `d` | dashboard: mostrar / ocultar |
| Normal | `s` | vista completa de subagentes: abrir / cerrar |
| Normal | `v` | vista Git: grafo de commits, archivos modificados y visor de diff; si la carpeta contiene varios repos (workspace, hasta profundidad 2) o la pestaña es multiproyecto (`extra_dirs`), añade un panel izquierdo `Repos` para cambiar entre ellos (`↑↓`/`jk`/`PgUp`/`PgDn`/`Home`/`End` navegar/scroll, `[]`/`hl`/`←→` cambiar de panel, `Enter` avanzar de panel, `a` alternar todas las ramas/`HEAD`, `b` selector de ramas (búsqueda difusa; `Enter` cambia a la rama —las remotas crean una local con seguimiento—; si el texto no coincide con ninguna aparece «crear rama» desde `HEAD`; git rechaza el cambio si pisaría cambios locales y se muestra su error; `Esc` limpia/cierra), `r` refrescar y re-descubrir repos, `Esc` volver al grafo o cerrar, `v` cerrar; cambiar de pestaña recarga automáticamente los repositorios del proyecto activo) |
| Normal | `c` | navegador de código de solo lectura en el panel derecho (70 % del ancho), en lugar del dashboard (por pestaña, raíz = carpeta del proyecto; con menos de 100 columnas ocupa todo el cuerpo). Lista carpetas/archivos; los identificadores con definición conocida se subrayan y un **clic izquierdo** salta a ella (si hay varias, primero la del mismo archivo; clic de nuevo en el mismo símbolo recorre las demás). `Backspace`/`h`/`←`/clic derecho/clic en `‹` vuelven a la posición anterior (y luego al listado), `Enter`/`l`/`→`/clic abren, `↑↓ jk PgUp/PgDn Home/End`/rueda desplazan, `w` alterna el ajuste de línea (activo por defecto), `Esc` cierra el archivo (o devuelve el foco), `[`/`]` cambian de panel, `c` o `d` cierran. Las definiciones se indexan en segundo plano por heurística de texto (Rust, Python, JS/TS, Go, Java, C/C++, C# y similares; hasta 5000 archivos, sin `target`/`node_modules`/ocultos), sin tree-sitter ni LSP: no resuelve por tipos ni importaciones |
| Normal | `D` | consola de BD en el panel derecho (también el prompt `/db`; sustituye al navegador de código). Conexiones por proyecto en `~/.config/copilot-hive/databases.toml` (nombre, entorno dev/test/prod, motor postgres/mysql, `db_name`, `db_user`, puerto y comando de port-forward, p. ej. `d1` o `salestool.sh`); la **contraseña va al llavero de macOS** (`security`, servicio `copilot-hive-db`), nunca al archivo. En una sesión multiproyecto (`g`) la consola agrega las conexiones de todos los proyectos miembros (cada carpeta se asocia a su pestaña; sin pestaña, se usa el nombre de la carpeta); no hay conexiones propias del grupo: al añadir una eliges el proyecto dueño (campo `project`). El borde es verde/amarillo/rojo según dev/test/prod. Lista: `Enter` conecta (lanza el forward con `$SHELL -ic` y espera al puerto; si el puerto ya está ocupado se niega para no mezclar entornos) o abre una tabla/vista (`select … limit 100`), `a` añadir, `d d` borrar, `x` desconectar, `r` refrescar, `y` copia el error (o la tabla de resultados en TSV si no hay error; `Ctrl+Y` en la consola), `Tab` consola/resultados, `Esc` salir, `q` cerrar. Con el ratón capturado, el texto también se puede seleccionar con Option/Shift+arrastrar según la terminal. Consola: `Enter` ejecuta, `Alt+Enter`/`Ctrl+J` nueva línea; en prod, lo que no sea lectura pide `y`. Usa los clientes `psql`/`mysql` del PATH (Oracle: pendiente) |
| Global | `Ctrl+P` | ir a archivo: búsqueda difusa (nombre o ruta; gana la coincidencia en el nombre) entre los archivos de todas las carpetas de la sesión (no ocultos, sin `target`/`node_modules`…); `↑↓`/`Tab` mover, `Enter` abre el archivo en el visor de código (`c`) con la raíz del proyecto al que pertenece, `Esc` limpia/cierra. |
| Normal | `H` | historial: sesiones anteriores del proyecto (`↑↓` elegir, `Enter` abrir, `r` reanudar en una pestaña nueva (`session/load`), `Esc` volver/cerrar; en la conversación `↑↓ PgUp/PgDn Home/End`) |
| Normal | `g` | sesión multiproyecto: elige varios proyectos abiertos (`↑↓` mover, `/` búsqueda difusa por nombre o grupo (`Enter` sale de la caja y conserva el filtro, `Esc` lo limpia; `a` y `g` actúan solo sobre los resultados), `Espacio` elegir —el 1º es el `cwd`—, `a` elegir/quitar todos, `g` elegir/quitar todo el grupo, `c` limpiar, `n` poner un alias (nombre de la pestaña; Enter acepta, Esc cancela), `Enter` iniciar con ≥2 —siempre pide antes un alias, vacío = sin alias, `Esc` vuelve—, `Esc` cerrar; `G` abre directamente las guardadas). Abre una pestaña `a + b +N` en el grupo `Custom Grouping` (siempre el primero de la fila de grupos, aunque esté vacío; al seleccionarlo sin sesiones abiertas se muestra la lista de guardadas), con `copilot --acp --stdio --add-dir <resto>`: la sesión puede acceder a todas las carpetas, pero el contexto, el historial y los agentes/skills de proyecto son los del 1º. `/clear`, `/restart` y `H`→`r` conservan las carpetas extra. Cada sesión iniciada se guarda en `~/.config/copilot-hive/sessions.toml` (`[[sessions]]` con `name`, `alias` opcional, `dirs` —la 1ª es el `cwd`—; misma lista de carpetas = misma entrada); `Tab` en el selector alterna con las sesiones guardadas (`↑↓`, `Enter` abrir en una pestaña nueva, `r` poner/cambiar el alias —vacío lo quita—, `d` dos veces borra la sesión guardada; un alias ya guardado se conserva si reinicias la misma lista de carpetas). No se abren solas al arrancar |
| Normal | `/` | ir a proyecto: búsqueda difusa (nombre o grupo) entre las pestañas abiertas; escribe para filtrar, `↑↓`/`Tab` mover, `Enter` ir, `Esc` limpia/cierra. También lista, con `↺`, carpetas que no tienen pestaña pero sí sesiones pasadas (de `~/.copilot/session-state/`): `Enter` abre la carpeta en una pestaña nueva y muestra su historial (`H`) para reanudar una conversación |
| Normal | `r` | pestañas recientes: lista las otras pestañas abiertas por última vez mostradas (la más reciente primero); mismo selector que `/` (escribe para filtrar, `Enter` ir, `Esc` cerrar) |
| Normal | `` ` `` / `§` | alterna con la última pestaña mostrada (otra vez vuelve; solo salta entre las dos últimas) |
| Normal | `o` | abrir carpeta: explorador de directorios para abrir una nueva pestaña con sesión ACP nueva |
| Abrir | `↑↓` / `j k`, `PgUp/PgDn`, `Home/End` | mover selección en el explorador |
| Abrir | `Enter` / `→` / `l` | entrar en la carpeta seleccionada (o `..`; los archivos se muestran atenuados y no se abren) |
| Abrir | `Backspace` / `←` / `h` | subir al directorio padre |
| Abrir | `.` | mostrar / ocultar archivos y carpetas ocultos |
| Abrir | `~` | ir a `$HOME` |
| Abrir | `o` / `Esc` | abrir la carpeta actual en una nueva pestaña / cerrar |
| Normal | `S` | ajustes: tema (oscuro/claro), paleta (Tokyo Night/Catppuccin) e idioma (español/English); `↑↓` elegir, `Enter`/`←→` cambiar, `Esc` cerrar. Se guarda en `~/.config/copilot-hive/settings.toml` |
| Normal | `M` | servidores MCP del proyecto: `↑↓` elegir, `Espacio` activar/desactivar, `Enter` aplicar, `Esc` cancelar. Se guarda por carpeta en `~/.config/copilot-hive/mcp.toml` y se aplica reiniciando el proceso ACP con `--disable-mcp-server <n>` y recargando la sesión (`session/load`); allow all y modelo se restablecen. Lista los de `~/.copilot/mcp-config.json`, `.mcp.json` y `.github/mcp.json` |
| Normal | `p` | prompts guardados localmente (`~/.config/copilot-hive/prompts.toml`, compartidos entre proyectos): `↑↓` elegir, `Enter` aplicar al editor, `n` nuevo, `v` nuevo desde el portapapeles (luego solo pones nombre y `Enter`), `s` guardar borrador actual, `e` editar, `d` borrar, `Esc` cerrar; en el formulario `Ctrl+V` pega el portapapeles en el texto (solo macOS) |
| Normal | `A` | allow all on/off (pide confirmación al activar; también en el modal de permiso) |
| Normal | `m` / `e` | selector de modelo / reasoning effort de la sesión (`session/set_config_option`) |
| Subagentes | `Enter` | abre el prompt con «Usa el subagente <nombre> para: » (si el editor está vacío) para lanzar el agente elegido |
| Subagentes | `↑↓`, `m` | elegir agente; `m` fija su modelo obligatorio 🔒 |
| Normal | `!` | saltar al siguiente proyecto con permiso pendiente |
| Normal | `?` | ayuda |
| Normal | `C` / `R` | `/clear`: sesión ACP nueva en el mismo proyecto (contexto vacío) / `/restart`: reinicia el proceso y recarga la sesión (`session/load`) para aplicar cambios en agentes o MCP. Piden confirmación (`y`); allow all y modelo se restablecen. También se pueden escribir `/clear` o `/restart` como prompt (sin confirmación) |
| Normal | `t` | tutorial animado de 8 páginas (`←→`/`Enter` navegar, `1-8` ir a, `Esc` cerrar); no se abre solo |
| Normal | `x` | cerrar la pestaña actual (confirma si trabaja; la última no se cierra) |
| Normal | `q` | salir (confirma si hay agentes trabajando) |
| Escribiendo | `Enter` | enviar |
| Escribiendo | `Alt+Enter` / `Shift+Enter` / `Ctrl+J` | nueva línea |
| Escribiendo | `←→`, `Home/End`, `Ctrl+W`, `Ctrl+U` | edición |
| Escribiendo | `Ctrl+V` | pega una imagen (PNG) del portapapeles (solo macOS, vía `osascript`); se envía como bloque `image` de ACP con el siguiente prompt. `Backspace` con el editor vacío quita la última. Se ve como `📎 ×N` en el título del prompt |
| Escribiendo | `Ctrl+S` | guarda el borrador actual como prompt local reutilizable (abre el formulario con el texto precargado) |
| Escribiendo | `Esc` | salir del prompt (conserva el borrador); `↑↓`/`PgUp/PgDn` hacen scroll |
| Permiso | `y` / `n` / `a` | aprobar / rechazar / aprobar siempre (`Esc` rechaza) |

`Shift+Enter` solo se distingue de `Enter` en terminales con protocolo de teclado ampliado; `Alt+Enter` y `Ctrl+J` funcionan en todas.


## Allow all, modelos y dashboard

- **Rama git**: cada pestaña muestra `⎇ <rama>` (o el hash corto si HEAD está desacoplado) junto al nombre, y la pestaña activa también al inicio de la barra de info. Se lee de `.git/HEAD` (también en worktrees) y se refresca cada ~1 s; sin repositorio no se muestra nada. En sesiones multiproyecto se comprueban todas las carpetas: la pestaña muestra la rama si coincide en todas, o `N ramas` si difieren, y la barra de info detalla `carpeta:rama` por cada una.

- **Allow all**: envía `session/set_config_option allow_all on|off` a Copilot y, como respaldo, la TUI aprueba sola cada permiso (queda una nota `⚡ auto-aprobado` en la transcripción). Indicador `⚡ ALLOW ALL` parpadeante en la barra y `⚡` en la pestaña. Es por sesión.
- **Modelo / effort**: las listas salen de las `configOptions` de ACP; la UI se actualiza con `config_option_update`. `reasoning_effort` solo existe para modelos que lo soportan.
- **Modelo obligatorio por subagente** 🔒: se escribe en `~/.copilot/settings.json` → `subagents.agents.<nombre>` con `modelPolicy: "required"` (lo mismo que hace `/subagents`). Es **global del usuario**, no por proyecto. El `model:` del frontmatter de `.github/agents/*.md` es solo un valor por defecto: se muestra pero no se edita. Un cambio vale para subagentes que se lancen después; no está verificado que una sesión ya abierta relea el fichero.
- **Vista de subagentes** (`s`): todos los subagentes (custom + built-in + observados) con estado, modelo asignado vs usado (ámbar si difieren), ejecuciones, tool calls y tokens acumulados por tipo de agente.
- Cambios hechos desde la UI no se vuelven a escribir en el TOML. Ejemplo de config: `docs/config.example.toml`.
- **AI Credits**: se suman `copilotUsage.totalNanoAiu` de cada `session.usage_record` de `events.jsonl` (1e9 nano-AIU = 1 AI credit = 0,01 USD, según la doc de facturación de GitHub). Se muestran en la barra de info (sesión), en el sidebar y la vista de subagentes (por agente / tipo) y en el total. El USD es una estimación a tarifa de lista: no incluye créditos incluidos en tu plan ni descuentos.
