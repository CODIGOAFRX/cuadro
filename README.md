# Cuadro

**Enciende tu proyecto entero de una vez.** Cuadro es una aplicación de Windows para desarrolladores: dibuja sola lo que corre en tu PC, enseña qué servicio usa a cuál y pone un interruptor a cada uno.

**[Pruébalo en el navegador](https://www.pedrogomez.dev/proyecto/cuadro/)** · **[Descargar para Windows](https://github.com/CODIGOAFRX/cuadro/releases/latest/download/cuadro.exe)**

![Mapa de Cuadro con una tienda de siete servicios conectados](docs/cuadro.webp)

## Qué hace

- **Mapa automático.** Cada servicio con su nombre, proyecto, rama y puerto, y los cables con los que habla. Sin configurar nada y sin permisos de administrador.
- **Avisa de las caídas.** Un servicio que se apaga se queda en rojo y dice quién lo usaba.
- **Interruptores.** Apagar, encender y reiniciar, enseñando antes qué procesos se van a cerrar.
- **Escenas.** Guarda un proyecto en marcha y levántalo después con un botón, en orden: primero las bases de datos.
- **¿Qué usa el puerto 3000?** Escríbelo y te lleva a quien lo tiene.
- **Docker y WSL.** Muestra los contenedores, con sus dependencias de Compose, y lo que escucha dentro de WSL.

![Un servicio caído y el aviso de quién lo usa](docs/caida.webp)

## Compilar

Con [Rust](https://rustup.rs) en Windows de 64 bits:

```
cargo test
cargo build --release
target\release\cuadro.exe
```

Abre su ventana con Microsoft Edge y se cierra solo unos minutos después de cerrarla. Con `--sin-ventana` solo sirve la página en `http://127.0.0.1:4870`.

## Cómo está hecho

| Archivo | Qué hace |
|---|---|
| `src/sistema.rs` | Todo lo que habla con Windows: tabla TCP, procesos, variables, cifrado y cierre |
| `src/identidad.rs` | De «java.exe» a «sales-service · PERA · main» |
| `src/externos.rs` | Contenedores de Docker (por su tubería) y servicios en WSL |
| `src/mapa.rs` | Conexiones → servicios y enlaces, con memoria de la sesión. No depende de Windows |
| `src/control.rs` | Apagar, encender, reiniciar y escenas |
| `src/main.rs` | Bucle de lectura y servidor local |
| `ui/` | La interfaz, en HTML, CSS y JavaScript sin dependencias |
| `web/` | Página del producto y demo: la misma interfaz con un portátil inventado (`web/demo/fuente.js`) |

Mira las conexiones cada 50 ms y compone el mapa unas cuatro veces por segundo.

## Seguridad

- Solo escucha en `127.0.0.1`, comprueba la cabecera `Host` y pide una clave aleatoria en cada orden, para que ninguna web pueda usarlo.
- Antes de cerrar un proceso comprueba que sigue siendo el mismo, porque Windows recicla los PID. No toca servicios de Windows ni programas que no reconoce.
- Pide el cierre normal (Ctrl+C, o `pg_ctl` en PostgreSQL) y solo fuerza si no responde. No manda Ctrl+C a una consola que comparta con otros programas.
- Para encender algo igual que estaba necesita sus variables de entorno, que pueden llevar contraseñas. Nunca salen hacia la interfaz y las escenas se guardan cifradas con DPAPI para tu usuario de Windows.
- Los registros de lo que enciende quedan en `%LOCALAPPDATA%\Cuadro\registros`. No hay telemetría.

## Límites conocidos

- Windows de 64 bits, probado en Windows 11. El ejecutable no está firmado, así que Windows avisa de editor desconocido.
- Una llamada de menos de 50 ms puede no verse a la primera. Una vez visto, el enlace se recuerda.
- Un intento de conexión a un puerto donde Cuadro nunca ha visto a nadie no se detecta.
- Entre contenedores enseña lo que declara Compose, no el tráfico real.
- Lo que corre en WSL se ve, pero no se apaga desde aquí.
- «Conectado» significa conexión abierta, no tráfico.

## Licencia

MIT. La tipografía Barlow de la web lleva la licencia SIL OFL.
