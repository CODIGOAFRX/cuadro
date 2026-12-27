// Copia la web y la demo al portfolio: node scripts/lleva-web.mjs
// La demo usa la misma interfaz que la aplicación; solo cambia fuente.js.
import { cpSync, mkdirSync } from "node:fs";
import { resolve } from "node:path";
const aqui = resolve(import.meta.dirname, ".."), destino = resolve(aqui, "../portfolio/proyecto/cuadro");
mkdirSync(`${destino}/demo`, { recursive: true });
cpSync(`${aqui}/web`, destino, { recursive: true });
for (const f of ["mapa.js", "estilo.css", "transiciones.css", "icono.svg"]) cpSync(`${aqui}/ui/${f}`, `${destino}/demo/${f}`);
cpSync(`${aqui}/ui/icono.svg`, `${destino}/icono.svg`);
