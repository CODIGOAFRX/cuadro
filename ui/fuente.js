// De dónde sale la foto y a quién se mandan las órdenes. La demo web cambia solo este archivo.
const ficha = document.querySelector("meta[name=cuadro]").content;

export async function estado() {
  const r = await fetch("api/estado");
  if (!r.ok) throw new Error(r.status);
  return r.json();
}

/** Devuelve la respuesta o lanza un error con un texto que se puede enseñar. */
export async function ordena(ruta, datos) {
  const r = await fetch(`api/${ruta}`, { method: "POST", headers: { "X-Cuadro": ficha }, body: JSON.stringify(datos) });
  if (r.status === 403) {
    // Cuadro se ha vuelto a abrir y esta página es de la vez anterior.
    location.reload();
    throw new Error("Cuadro se ha reiniciado. Vuelve a intentarlo.");
  }
  const d = await r.json();
  if (!r.ok) throw new Error(d.error);
  return d;
}

export const CADA = 1000;
