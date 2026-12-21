//! Apagar, encender y reiniciar. Cada orden vuelve a comprobar a quién va dirigida antes de actuar.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::externos::{self, SIN_VENTANA};
use crate::mapa::{Conocido, Foto, Nodo, Tipo};
use crate::sistema::{self, Estado, Proceso};

const ESPERA_CIERRE: Duration = Duration::from_secs(8);
const ESPERA_ARRANQUE: Duration = Duration::from_secs(180);

/// Todo lo necesario para volver a encender algo exactamente igual.
#[derive(Clone, Serialize, Deserialize)]
pub enum Receta {
    Programa { ruta: String, argumentos: String, carpeta: Option<String>, entorno: Vec<(String, String)> },
    Contenedor { nombre: String },
}

#[derive(Clone)]
struct Objetivo {
    /// Proceso del mapa para el que se calculó.
    de: (u32, Option<u64>),
    pid: u32,
    desde: Option<u64>,
    receta: Receta,
}

#[derive(Clone, Serialize, Deserialize)]
struct Pieza {
    id: String,
    nombre: String,
    puertos: BTreeSet<u16>,
    receta: Receta,
}

#[derive(Clone, Serialize, Deserialize)]
struct Escena {
    /// Grupos en orden: cada uno espera a que el anterior esté en marcha.
    grupos: Vec<Vec<Pieza>>,
}

#[derive(Clone, Serialize)]
pub struct ResumenEscena {
    nombre: String,
    piezas: Vec<String>,
}

#[derive(Clone, Serialize)]
pub struct Tarea {
    texto: String,
    hechas: usize,
    total: usize,
}

#[derive(Clone, Serialize)]
pub struct Aviso {
    texto: String,
    error: bool,
    /// Últimas líneas del registro del programa que ha fallado.
    registro: Option<String>,
    cuando: u64,
}

#[derive(Clone, Serialize)]
pub struct Plan {
    procesos: Vec<Afectado>,
    contenedor: bool,
}

#[derive(Clone, Serialize)]
struct Afectado {
    exe: String,
    pid: u32,
}

#[derive(Clone, Default, Serialize)]
pub struct Panel {
    pub escenas: Vec<ResumenEscena>,
    pub tarea: Option<Tarea>,
    pub aviso: Option<Aviso>,
}

#[derive(Default)]
pub struct Control {
    objetivos: Mutex<HashMap<String, Objetivo>>,
    escenas: Mutex<BTreeMap<String, Escena>>,
    tarea: Mutex<Option<Tarea>>,
    aviso: Mutex<Option<Aviso>>,
}

type Resultado<T> = Result<T, String>;

fn ahora() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn casa() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Cuadro")
}

/// Separa el programa del resto de la línea de órdenes, que se conserva tal cual.
fn argumentos(orden: &str) -> &str {
    let o = orden.trim_start();
    let corte = match o.strip_prefix('"') {
        Some(r) => r.find('"').map(|i| i + 2),
        None => o.find(char::is_whitespace),
    };
    corte.and_then(|i| o.get(i..)).unwrap_or("").trim_start()
}

/// Hijos, nietos… de `pid`, sin caer en la trampa de los PID reciclados.
fn arbol(pid: u32, procesos: &HashMap<u32, Proceso>) -> Vec<u32> {
    let mut lista = vec![pid];
    let mut i = 0;
    while i < lista.len() {
        let padre = lista[i];
        let nacio = sistema::arranque(padre);
        for (hijo, p) in procesos {
            if p.padre == padre && !lista.contains(hijo) && sistema::arranque(*hijo) >= nacio {
                lista.push(*hijo);
            }
        }
        i += 1;
    }
    lista
}

fn antepasados(pid: u32, procesos: &HashMap<u32, Proceso>) -> Vec<u32> {
    let mut lista = Vec::new();
    let mut hijo = pid;
    while let Some(p) = procesos.get(&hijo) {
        let edad = sistema::arranque(p.padre);
        if p.padre <= 4 || lista.contains(&p.padre) || edad.is_none() || edad > sistema::arranque(hijo) {
            break;
        }
        lista.push(p.padre);
        hijo = p.padre;
    }
    lista
}

/// El programa que hay que cerrar para que `pid` no vuelva: `npm run dev` antes que su `node`.
/// Solo sube mientras sea del mismo proyecto y no arrastre a otro servicio.
fn cabeza<'a>(
    pid: u32,
    proyecto: &Option<String>,
    escuchan: &HashSet<u32>,
    procesos: &HashMap<u32, Proceso>,
    conoce: &impl Fn(u32) -> Option<&'a Conocido>,
) -> u32 {
    let mut elegido = pid;
    for a in antepasados(pid, procesos) {
        if procesos.get(&a).is_some_and(|p| p.exe == "cmd.exe") {
            continue;
        }
        let del_proyecto = conoce(a).is_some_and(|c| c.ficha.conocido && c.ficha.proyecto == *proyecto);
        if proyecto.is_none() || !del_proyecto || arbol(a, procesos).iter().any(|p| *p != pid && escuchan.contains(p)) {
            break;
        }
        elegido = a;
    }
    elegido
}

/// Orden de encendido: primero lo que no necesita a nadie, al final lo que usa a los demás.
fn niveles(ids: &[String], enlaces: &[(String, String)]) -> Vec<Vec<String>> {
    fn mide(id: &str, e: &[(String, String)], hecho: &mut HashMap<String, usize>, curso: &mut HashSet<String>) -> usize {
        if let Some(n) = hecho.get(id) {
            return *n;
        }
        if !curso.insert(id.to_string()) {
            return 0;
        }
        let n = e.iter().filter(|(de, a)| de == id && a != id).map(|(_, a)| mide(a, e, hecho, curso) + 1).max().unwrap_or(0);
        curso.remove(id);
        hecho.insert(id.to_string(), n);
        n
    }
    let dentro: Vec<_> = enlaces.iter().filter(|(d, a)| ids.contains(d) && ids.contains(a)).cloned().collect();
    let (mut hecho, mut curso) = (HashMap::new(), HashSet::new());
    let mut grupos: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for id in ids {
        grupos.entry(mide(id, &dentro, &mut hecho, &mut curso)).or_default().push(id.clone());
    }
    grupos.into_values().collect()
}

fn escuchando() -> HashSet<u16> {
    sistema::conexiones().iter().filter(|f| f.estado == Estado::Escucha).map(|f| f.local.port()).collect()
}

fn ruta_registro(nombre: &str) -> PathBuf {
    let limpio: String = nombre.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' }).collect();
    casa().join("registros").join(format!("{limpio}.log"))
}

fn cola(ruta: &Path) -> Option<String> {
    let t = String::from_utf8_lossy(&std::fs::read(ruta).ok()?).to_string();
    let l: Vec<&str> = t.lines().filter(|l| !l.trim().is_empty()).collect();
    (!l.is_empty()).then(|| l[l.len().saturating_sub(12)..].join("\n"))
}

impl Control {
    pub fn nuevo() -> Self {
        let c = Self::default();
        if let Some(e) = std::fs::read(casa().join("escenas.dat"))
            .ok()
            .and_then(|b| sistema::cifra(&b, false))
            .and_then(|b| serde_json::from_slice(&b).ok())
        {
            *c.escenas.lock().unwrap() = e;
        }
        c
    }

    fn guarda_escenas(&self) -> Resultado<()> {
        let b = serde_json::to_vec(&*self.escenas.lock().unwrap()).map_err(|e| e.to_string())?;
        let b = sistema::cifra(&b, true).ok_or("Windows no ha podido cifrar la escena")?;
        std::fs::create_dir_all(casa()).map_err(|e| e.to_string())?;
        // Se escribe aparte y se cambia de golpe, para no dejar un archivo a medias.
        let nuevo = casa().join("escenas.nuevo");
        std::fs::write(&nuevo, b).map_err(|e| e.to_string())?;
        std::fs::rename(nuevo, casa().join("escenas.dat")).map_err(|e| e.to_string())
    }

    pub fn panel(&self) -> Panel {
        Panel {
            escenas: self
                .escenas
                .lock()
                .unwrap()
                .iter()
                .map(|(n, e)| ResumenEscena { nombre: n.clone(), piezas: e.grupos.iter().flatten().map(|p| p.id.clone()).collect() })
                .collect(),
            tarea: self.tarea.lock().unwrap().clone(),
            aviso: self.aviso.lock().unwrap().clone(),
        }
    }

    pub fn ocupado(&self) -> bool {
        self.tarea.lock().unwrap().is_some()
    }

    /// Apunta cómo volver a encender cada nodo y dice cuáles se pueden manejar.
    pub fn anota<'a>(&self, foto: &mut Foto, procesos: &HashMap<u32, Proceso>, conoce: impl Fn(u32) -> Option<&'a Conocido>) {
        let escuchan: HashSet<u32> =
            foto.nodos.iter().filter(|n| n.vivo && n.tipo == Tipo::Servicio && n.pid != 0).map(|n| n.pid).collect();
        let mios: HashSet<u32> = antepasados(std::process::id(), procesos).into_iter().collect();
        let mut objetivos = self.objetivos.lock().unwrap();
        objetivos.retain(|id, _| foto.nodos.iter().any(|n| n.id == *id));
        for n in foto.nodos.iter_mut().filter(|n| n.tipo != Tipo::Cliente) {
            if let Some(nombre) = n.id.strip_prefix("docker/") {
                let receta = Receta::Contenedor { nombre: nombre.into() };
                objetivos.entry(n.id.clone()).or_insert(Objetivo { de: (0, None), pid: 0, desde: None, receta });
            } else if n.vivo && n.pid != 0 && n.origen.is_none() && objetivos.get(&n.id).map(|o| o.de) != Some((n.pid, n.desde)) {
                let pid = cabeza(n.pid, &n.proyecto, &escuchan, procesos, &conoce);
                let desde = sistema::arranque(pid);
                let d = sistema::detalle(pid);
                match (d.ruta, d.orden, sistema::entorno(pid)) {
                    (Some(ruta), Some(orden), Some(entorno)) if !mios.contains(&pid) => {
                        let argumentos = argumentos(&orden).to_string();
                        let receta = Receta::Programa { ruta, argumentos, carpeta: d.carpeta, entorno };
                        objetivos.insert(n.id.clone(), Objetivo { de: (n.pid, n.desde), pid, desde, receta });
                    }
                    // Sin poder leerlo por dentro no es nuestro: no se toca.
                    _ => {
                        objetivos.remove(&n.id);
                    }
                }
            }
            let hay = objetivos.contains_key(&n.id);
            n.apagable = hay && n.vivo;
            n.encendible = hay && !n.vivo;
        }
    }

    fn objetivo(&self, id: &str) -> Resultado<Objetivo> {
        self.objetivos.lock().unwrap().get(id).cloned().ok_or_else(|| "Cuadro no puede manejar este servicio".into())
    }

    pub fn plan(&self, id: &str) -> Resultado<Plan> {
        let o = self.objetivo(id)?;
        if let Receta::Contenedor { .. } = o.receta {
            return Ok(Plan { procesos: vec![], contenedor: true });
        }
        let procesos = sistema::procesos();
        let lista = arbol(o.pid, &procesos)
            .into_iter()
            .filter_map(|pid| procesos.get(&pid).map(|p| Afectado { exe: p.exe.clone(), pid }))
            .filter(|a| a.exe != "conhost.exe")
            .collect();
        Ok(Plan { procesos: lista, contenedor: false })
    }

    /// Lanza una tarea en segundo plano; solo una a la vez.
    fn tarea(self: &Arc<Self>, texto: String, total: usize, f: impl FnOnce(&Self) -> Result<String, (String, Option<String>)> + Send + 'static) -> Resultado<()> {
        let mut t = self.tarea.lock().unwrap();
        if t.is_some() {
            return Err("Espera a que termine lo que está en marcha".into());
        }
        *t = Some(Tarea { texto, hechas: 0, total });
        drop(t);
        *self.aviso.lock().unwrap() = None;
        let yo = self.clone();
        std::thread::spawn(move || {
            let (texto, error, registro) = match f(&yo) {
                Ok(t) => (t, false, None),
                Err((t, r)) => (t, true, r),
            };
            *yo.aviso.lock().unwrap() = Some(Aviso { texto, error, registro, cuando: ahora() });
            *yo.tarea.lock().unwrap() = None;
        });
        Ok(())
    }

    fn avanza(&self, n: usize) {
        if let Some(t) = self.tarea.lock().unwrap().as_mut() {
            t.hechas += n;
        }
    }

    pub fn apaga(self: &Arc<Self>, n: &Nodo) -> Resultado<()> {
        let (o, nombre) = (self.objetivo(&n.id)?, n.nombre.clone());
        self.tarea(format!("Apagando {nombre}"), 1, move |_| match cierra(&o) {
            Ok(true) => Ok(format!("{nombre} se ha cerrado.")),
            Ok(false) => Ok(format!("{nombre} no respondía al cierre normal y se ha cerrado a la fuerza.")),
            Err(e) => Err((e, None)),
        })
    }

    pub fn enciende(self: &Arc<Self>, n: &Nodo, reinicia: bool) -> Resultado<()> {
        let o = self.objetivo(&n.id)?;
        let p = Pieza { id: n.id.clone(), nombre: n.nombre.clone(), puertos: n.puertos.clone(), receta: o.receta.clone() };
        let verbo = if reinicia { "Reiniciando" } else { "Encendiendo" };
        self.tarea(format!("{verbo} {}", p.nombre), 1, move |yo| {
            if reinicia {
                cierra(&o).map_err(|e| (e, None))?;
            }
            yo.enciende_grupo(std::slice::from_ref(&p))?;
            Ok(format!("{} está en marcha.", p.nombre))
        })
    }

    fn enciende_grupo(&self, grupo: &[Pieza]) -> Result<(), (String, Option<String>)> {
        let ocupados = escuchando();
        let mut esperan: Vec<(&Pieza, Option<Child>)> = Vec::new();
        for p in grupo {
            // Ya estaba en marcha.
            if p.puertos.first().is_some_and(|x| ocupados.contains(x)) {
                self.avanza(1);
                continue;
            }
            let hijo = lanza(p).map_err(|e| (format!("{} no ha arrancado: {e}", p.nombre), None))?;
            esperan.push((p, hijo));
        }
        let fin = Instant::now() + ESPERA_ARRANQUE;
        while !esperan.is_empty() {
            std::thread::sleep(Duration::from_millis(200));
            let abiertos = escuchando();
            let mut siguen = Vec::new();
            for (p, mut hijo) in esperan {
                let listo = match p.puertos.first() {
                    Some(x) => abiertos.contains(x),
                    None => true,
                };
                if listo {
                    self.avanza(1);
                } else if let Some(Ok(Some(_))) = hijo.as_mut().map(|h| h.try_wait()) {
                    return Err((format!("{} se ha cerrado nada más arrancar.", p.nombre), cola(&ruta_registro(&p.nombre))));
                } else {
                    siguen.push((p, hijo));
                }
            }
            esperan = siguen;
            if Instant::now() > fin {
                if let Some((p, _)) = esperan.first() {
                    let puerto = p.puertos.first().unwrap_or(&0);
                    return Err((format!("{} no ha abierto el puerto {puerto} en tres minutos.", p.nombre), cola(&ruta_registro(&p.nombre))));
                }
            }
        }
        Ok(())
    }

    /// Guarda lo que hay en marcha en un proyecto, en el orden en que debe encenderse.
    pub fn guarda_escena(&self, proyecto: &str, foto: &Foto) -> Resultado<()> {
        let nodos: Vec<&Nodo> =
            foto.nodos.iter().filter(|n| n.proyecto.as_deref() == Some(proyecto) && n.apagable && n.tipo == Tipo::Servicio).collect();
        if nodos.is_empty() {
            return Err("No hay nada en marcha que se pueda guardar".into());
        }
        let ids: Vec<String> = nodos.iter().map(|n| n.id.clone()).collect();
        let enlaces: Vec<_> = foto.enlaces.iter().map(|e| (e.de.clone(), e.a.clone())).collect();
        let mut grupos = Vec::new();
        for g in niveles(&ids, &enlaces) {
            let mut piezas = Vec::new();
            for id in g {
                let n = nodos.iter().find(|n| n.id == id).unwrap();
                piezas.push(Pieza { receta: self.objetivo(&id)?.receta, id, nombre: n.nombre.clone(), puertos: n.puertos.clone() });
            }
            grupos.push(piezas);
        }
        self.escenas.lock().unwrap().insert(proyecto.into(), Escena { grupos });
        self.guarda_escenas()?;
        *self.aviso.lock().unwrap() =
            Some(Aviso { texto: format!("Escena {proyecto} guardada con {} servicios.", ids.len()), error: false, registro: None, cuando: ahora() });
        Ok(())
    }

    pub fn borra_escena(&self, nombre: &str) -> Resultado<()> {
        self.escenas.lock().unwrap().remove(nombre).ok_or("Esa escena ya no existe")?;
        self.guarda_escenas()
    }

    fn escena(&self, nombre: &str) -> Resultado<Escena> {
        self.escenas.lock().unwrap().get(nombre).cloned().ok_or_else(|| "Esa escena ya no existe".into())
    }

    pub fn enciende_escena(self: &Arc<Self>, nombre: &str) -> Resultado<()> {
        let (e, nombre) = (self.escena(nombre)?, nombre.to_string());
        let total = e.grupos.iter().map(Vec::len).sum();
        self.tarea(format!("Encendiendo {nombre}"), total, move |yo| {
            let t = Instant::now();
            for g in &e.grupos {
                yo.enciende_grupo(g)?;
            }
            Ok(format!("{nombre} está en marcha: {total} servicios en {} s.", t.elapsed().as_secs().max(1)))
        })
    }

    pub fn apaga_escena(self: &Arc<Self>, nombre: &str, foto: &Foto) -> Resultado<()> {
        let (e, nombre) = (self.escena(nombre)?, nombre.to_string());
        // Al revés: primero quien usa a los demás. Solo lo que sigue siendo lo que se guardó.
        let grupos: Vec<Vec<(String, Objetivo)>> = e
            .grupos
            .iter()
            .rev()
            .map(|g| {
                g.iter()
                    .filter(|p| foto.nodos.iter().any(|n| n.id == p.id && n.apagable))
                    .filter_map(|p| self.objetivo(&p.id).ok().map(|o| (p.nombre.clone(), o)))
                    .collect()
            })
            .collect();
        let total = grupos.iter().map(Vec::len).sum();
        if total == 0 {
            return Err(format!("{nombre} ya está apagada"));
        }
        self.tarea(format!("Apagando {nombre}"), total, move |yo| {
            for g in grupos {
                let fallos: Vec<String> = std::thread::scope(|s| {
                    let hilos: Vec<_> = g
                        .iter()
                        .map(|(n, o)| {
                            s.spawn(move || {
                                let r = cierra(o).err().map(|e| format!("{n}: {e}"));
                                yo.avanza(1);
                                r
                            })
                        })
                        .collect();
                    hilos.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
                });
                if !fallos.is_empty() {
                    return Err((fallos.join(". "), None));
                }
            }
            Ok(format!("{nombre} está apagada."))
        })
    }
}

fn lanza(p: &Pieza) -> Resultado<Option<Child>> {
    match &p.receta {
        Receta::Contenedor { nombre } => externos::manda_contenedor(nombre, "start").map(|_| None),
        Receta::Programa { ruta, argumentos, carpeta, entorno } => {
            let registro = ruta_registro(&p.nombre);
            std::fs::create_dir_all(registro.parent().unwrap()).map_err(|e| e.to_string())?;
            let sale = File::create(&registro).map_err(|e| e.to_string())?;
            let mut c = Command::new(ruta);
            c.raw_arg(argumentos)
                .env_clear()
                .envs(entorno.iter().map(|(k, v)| (k, v)))
                .stdin(Stdio::null())
                .stderr(sale.try_clone().map_err(|e| e.to_string())?)
                .stdout(sale)
                // Consola propia y oculta: así más tarde se le puede pedir un cierre normal.
                .creation_flags(SIN_VENTANA);
            if let Some(d) = carpeta {
                c.current_dir(if d.ends_with(':') { format!("{d}\\") } else { d.clone() });
            }
            c.spawn().map(Some).map_err(|e| e.to_string())
        }
    }
}

/// Devuelve si se ha cerrado por las buenas.
fn cierra(o: &Objetivo) -> Resultado<bool> {
    if let Receta::Contenedor { nombre } = &o.receta {
        return externos::manda_contenedor(nombre, "stop").map(|_| true);
    }
    if o.desde.is_none() || sistema::arranque(o.pid) != o.desde {
        return Err("Ese proceso ya no está en marcha".into());
    }
    let procesos = sistema::procesos();
    let lista: Vec<(u32, Option<u64>)> = arbol(o.pid, &procesos).into_iter().map(|p| (p, sistema::arranque(p))).collect();
    let yo = std::process::id();
    if lista.iter().any(|(p, _)| *p == yo || *p <= 4) {
        return Err("Cuadro no puede cerrarse a sí mismo".into());
    }
    let quedan = || lista.iter().filter(|(p, d)| d.is_some() && sistema::arranque(*p) == *d && sigue(*p)).count();

    if pide_cierre(o, &lista, &procesos) {
        let fin = Instant::now() + ESPERA_CIERRE;
        while Instant::now() < fin {
            if quedan() == 0 {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    for (p, d) in &lista {
        sistema::mata(*p, *d);
    }
    let fin = Instant::now() + Duration::from_secs(3);
    while Instant::now() < fin {
        if quedan() == 0 {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("Windows no ha dejado cerrarlo".into())
}

/// Un proceso ya cerrado puede seguir abriéndose si alguien guarda su asa: manda la lista de Windows.
fn sigue(pid: u32) -> bool {
    sistema::procesos().contains_key(&pid)
}

fn pide_cierre(o: &Objetivo, lista: &[(u32, Option<u64>)], procesos: &HashMap<u32, Proceso>) -> bool {
    if let Receta::Programa { ruta, argumentos, carpeta, .. } = &o.receta {
        // Cortar PostgreSQL en seco le obliga a repararse al volver: tiene su propia orden de cierre.
        if ruta.to_lowercase().ends_with("\\postgres.exe") {
            let args = crate::identidad::trocea(argumentos);
            let datos = args.iter().position(|a| a == "-D").and_then(|i| args.get(i + 1));
            if let Some(d) = datos {
                let mut c = Command::new(Path::new(ruta).with_file_name("pg_ctl.exe"));
                c.args(["stop", "-m", "fast", "-W", "-D", d]).creation_flags(SIN_VENTANA);
                if let Some(x) = carpeta {
                    c.current_dir(x);
                }
                return c.output().is_ok_and(|s| s.status.success());
            }
        }
    }
    // Quien puede recibir el Ctrl+C sin sorpresa: el propio árbol y la terminal desde la que se lanzó.
    let permitidos: Vec<String> =
        lista.iter().map(|(p, _)| *p).chain(antepasados(o.pid, procesos)).map(|p| p.to_string()).collect();
    let Ok(yo) = std::env::current_exe() else { return false };
    Command::new(yo)
        .args(["--ctrl-c", &o.pid.to_string(), &permitidos.join(",")])
        .creation_flags(SIN_VENTANA)
        .status()
        .is_ok_and(|s| s.success())
}

/// Punto de entrada de `cuadro --ctrl-c PID permitidos`.
pub fn ayudante(args: &[String]) -> i32 {
    let pid = args.first().and_then(|p| p.parse().ok()).unwrap_or(0);
    let permitidos: Vec<u32> = args.get(1).map(|l| l.split(',').filter_map(|p| p.parse().ok()).collect()).unwrap_or_default();
    if pid > 4 && sistema::ctrl_c(pid, &permitidos) { 0 } else { 2 }
}

/// Para la interfaz y las órdenes: todos comparten la misma foto.
pub type FotoViva = Arc<RwLock<Foto>>;

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn separa_el_programa_de_sus_argumentos() {
        assert_eq!(argumentos(r#""C:\a b\java.exe" -jar "C:\x y\z.jar""#), r#"-jar "C:\x y\z.jar""#);
        assert_eq!(argumentos("node  server.js"), "server.js");
        assert_eq!(argumentos("node"), "");
    }

    #[test]
    fn enciende_primero_lo_que_no_necesita_a_nadie() {
        let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let e = |l: &[(&str, &str)]| l.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        let g = niveles(
            &v(&["web", "api", "ventas", "bd"]),
            &e(&[("web", "api"), ("api", "ventas"), ("ventas", "bd"), ("navegador", "web")]),
        );
        assert_eq!(g, [v(&["bd"]), v(&["ventas"]), v(&["api"]), v(&["web"])]);
        // Dos que se llaman entre sí no bloquean el cálculo.
        assert_eq!(niveles(&v(&["a", "b"]), &e(&[("a", "b"), ("b", "a")])).concat().len(), 2);
    }

    #[test]
    fn la_cabeza_no_arrastra_a_otro_servicio() {
        // Procesos reales: este test y su padre. Basta con comprobar que sin proyecto no sube.
        let p = sistema::procesos();
        let yo = std::process::id();
        assert_eq!(cabeza(yo, &None, &HashSet::new(), &p, &|_| None), yo);
    }
}
