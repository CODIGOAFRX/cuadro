//! Cuadro: lo que tienes corriendo en local, quién habla con quién y un interruptor para cada cosa.
//! Sirve la interfaz solo en 127.0.0.1 y la abre en una ventana propia.
#![windows_subsystem = "windows"]

mod control;
mod externos;
mod identidad;
mod mapa;
mod sistema;

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use control::{Control, FotoViva};
use mapa::{Conocido, Externo, Foto, Mapa};
use serde_json::{json, Value};
use sistema::Estado;

const PUERTO: u16 = 4870;
const CADA: Duration = Duration::from_millis(250);
/// Entre foto y foto se mira la tabla TCP varias veces para cazar las llamadas breves.
const MUESTRA: Duration = Duration::from_millis(50);
/// La lista de procesos cuesta mucho más que la tabla TCP: solo se relee si aparece un PID nuevo
/// o cada tantas lecturas, por si Windows ha reciclado alguno.
const REPASO: u32 = 8;
/// Sin ninguna ventana mirando durante este rato, Cuadro se cierra. Es largo porque el navegador
/// frena los temporizadores de una ventana minimizada hasta uno por minuto.
const SIN_NADIE: u64 = 200;

type Externos = Arc<Mutex<Vec<Externo>>>;

fn ahora() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn observa(foto: FotoViva, externos: Externos, control: Arc<Control>) {
    let yo = std::process::id();
    let mut mapa = Mapa::default();
    let mut fichas: HashMap<u32, Conocido> = HashMap::new();
    let mut procesos = HashMap::new();
    let mut vuelta = 0u32;
    loop {
        let inicio = Instant::now();
        let mut vistas = HashMap::new();
        let ultimas = loop {
            let filas = sistema::conexiones();
            for f in &filas {
                vistas.insert((f.local, f.remoto, f.estado == Estado::Escucha, f.pid), *f);
            }
            if inicio.elapsed() + MUESTRA > CADA {
                break filas;
            }
            std::thread::sleep(MUESTRA);
        };
        let filas: Vec<_> = vistas.into_values().collect();
        let calculo = Instant::now();
        let repasa = vuelta % REPASO == 0;
        vuelta = vuelta.wrapping_add(1);
        if repasa || filas.iter().any(|f| f.pid > 4 && !procesos.contains_key(&f.pid)) {
            procesos = sistema::procesos();
        }

        // Solo se mira por dentro a quien escucha o habla con algo local, y a sus padres.
        let mut interesan: HashSet<u32> = filas
            .iter()
            .filter(|f| f.estado == Estado::Escucha || f.remoto.ip().is_loopback() || f.remoto.ip() == f.local.ip())
            .map(|f| f.pid)
            .filter(|p| *p > 4 && *p != yo)
            .collect();
        for pid in interesan.clone() {
            let mut p = pid;
            for _ in 0..5 {
                let Some(padre) = procesos.get(&p).map(|x| x.padre).filter(|x| *x > 4) else { break };
                interesan.insert(padre);
                p = padre;
            }
        }
        fichas.retain(|pid, _| interesan.contains(pid));
        for pid in interesan {
            let Some(p) = procesos.get(&pid) else { continue };
            if !repasa && fichas.contains_key(&pid) {
                continue;
            }
            let desde = sistema::arranque(pid);
            if fichas.get(&pid).is_some_and(|c| c.desde == desde) {
                continue;
            }
            let ficha = identidad::ficha(&p.exe, &sistema::detalle(pid));
            fichas.insert(pid, Conocido { ficha, desde });
        }

        let conoce = |pid| fichas.get(&pid);
        let fuera = externos.lock().unwrap().clone();
        // Primero todo lo visto, para recordarlo; después solo la última lectura, que es lo abierto ahora.
        mapa.actualiza(ahora(), yo, &filas, &procesos, &fuera, conoce);
        let mut nueva = mapa.actualiza(ahora(), yo, &ultimas, &procesos, &fuera, conoce);
        control.anota(&mut nueva, &procesos, conoce);
        nueva.lectura_us = calculo.elapsed().as_micros() as u64;
        *foto.write().unwrap() = nueva;
        std::thread::sleep(MUESTRA);
    }
}

/// Docker se consulta cada dos segundos. A WSL, que es más caro, solo cuando publica puertos nuevos.
fn observa_externos(externos: Externos) {
    let mut wsl: Vec<Externo> = Vec::new();
    let mut puertos_wsl = HashSet::new();
    loop {
        let rele: HashSet<u32> =
            sistema::procesos().iter().filter(|(_, p)| p.exe == "wslrelay.exe").map(|(pid, _)| *pid).collect();
        let publica: HashSet<u16> = sistema::conexiones()
            .iter()
            .filter(|f| f.estado == Estado::Escucha && rele.contains(&f.pid))
            .map(|f| f.local.port())
            .collect();
        if publica != puertos_wsl {
            wsl = if publica.is_empty() { Vec::new() } else { externos::en_wsl() };
            wsl.retain(|x| x.puertos.iter().any(|p| publica.contains(p)));
            puertos_wsl = publica;
        }
        let mut todos = externos::contenedores();
        todos.extend(wsl.iter().cloned());
        *externos.lock().unwrap() = todos;
        std::thread::sleep(Duration::from_secs(2));
    }
}

struct Peticion {
    metodo: String,
    ruta: String,
    host: String,
    ficha: String,
    cuerpo: Vec<u8>,
}

fn lee_peticion(s: &TcpStream) -> std::io::Result<Peticion> {
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut lector = BufReader::new(s.try_clone()?).take(64 * 1024);
    let mut primera = String::new();
    lector.read_line(&mut primera)?;
    let mut partes = primera.split(' ');
    let mut p = Peticion {
        metodo: partes.next().unwrap_or("").into(),
        ruta: partes.next().unwrap_or("").into(),
        host: String::new(),
        ficha: String::new(),
        cuerpo: Vec::new(),
    };
    let mut largo = 0usize;
    loop {
        let mut l = String::new();
        if lector.read_line(&mut l)? == 0 || l == "\r\n" {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            match k.to_ascii_lowercase().as_str() {
                "host" => p.host = v.trim().into(),
                "x-cuadro" => p.ficha = v.trim().into(),
                "content-length" => largo = v.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    p.cuerpo = vec![0; largo.min(8 * 1024)];
    lector.read_exact(&mut p.cuerpo)?;
    Ok(p)
}

fn ordena(ruta: &str, cuerpo: &Value, foto: &FotoViva, control: &Arc<Control>) -> Result<Value, String> {
    let texto = |k: &str| cuerpo[k].as_str().ok_or_else(|| format!("Falta «{k}»"));
    let nodo = || {
        let id = texto("id")?;
        foto.read().unwrap().nodos.iter().find(|n| n.id == id).cloned().ok_or_else(|| "Ese servicio ya no está en el mapa".to_string())
    };
    let hecho = |()| json!({ "ok": true });
    match ruta {
        "/api/plan" => serde_json::to_value(control.plan(texto("id")?)?).map_err(|e| e.to_string()),
        "/api/apagar" => control.apaga(&nodo()?).map(hecho),
        "/api/encender" => control.enciende(&nodo()?, false).map(hecho),
        "/api/reiniciar" => control.enciende(&nodo()?, true).map(hecho),
        "/api/escena/guardar" => control.guarda_escena(texto("nombre")?, &foto.read().unwrap()).map(hecho),
        "/api/escena/encender" => control.enciende_escena(texto("nombre")?).map(hecho),
        "/api/escena/apagar" => control.apaga_escena(texto("nombre")?, &foto.read().unwrap()).map(hecho),
        "/api/escena/borrar" => control.borra_escena(texto("nombre")?).map(hecho),
        _ => Err("Orden desconocida".into()),
    }
}

fn atiende(mut s: TcpStream, foto: &FotoViva, control: &Arc<Control>, ficha: &str) -> std::io::Result<()> {
    let p = lee_peticion(&s)?;
    // Sin esto, una web cualquiera podría leer el mapa apuntando su dominio a 127.0.0.1.
    let de_casa = p.host == format!("127.0.0.1:{PUERTO}") || p.host == format!("localhost:{PUERTO}");
    let (codigo, tipo, cuerpo) = match (p.metodo.as_str(), p.ruta.as_str()) {
        _ if !de_casa => ("403 Forbidden", "text/plain", b"No permitido".to_vec()),
        ("GET", "/") => ("200 OK", "text/html", include_str!("../ui/index.html").replace("{{ficha}}", ficha).into_bytes()),
        ("GET", "/estilo.css") => ("200 OK", "text/css", include_bytes!("../ui/estilo.css").to_vec()),
        ("GET", "/transiciones.css") => ("200 OK", "text/css", include_bytes!("../ui/transiciones.css").to_vec()),
        ("GET", "/mapa.js") => ("200 OK", "text/javascript", include_bytes!("../ui/mapa.js").to_vec()),
        ("GET", "/fuente.js") => ("200 OK", "text/javascript", include_bytes!("../ui/fuente.js").to_vec()),
        ("GET", "/icono.svg") => ("200 OK", "image/svg+xml", include_bytes!("../ui/icono.svg").to_vec()),
        ("GET", "/api/estado") => {
            let mut v = serde_json::to_value(&*foto.read().unwrap())?;
            v.as_object_mut().unwrap().extend(serde_json::to_value(control.panel())?.as_object().unwrap().clone());
            ("200 OK", "application/json", serde_json::to_vec(&v)?)
        }
        // La ficha solo la conoce la página que sirve Cuadro: otra web no puede mandar órdenes.
        ("POST", _) if p.ficha != ficha => ("403 Forbidden", "text/plain", b"No permitido".to_vec()),
        ("POST", ruta) => {
            let cuerpo = serde_json::from_slice(&p.cuerpo).unwrap_or(Value::Null);
            match ordena(ruta, &cuerpo, foto, control) {
                Ok(v) => ("200 OK", "application/json", serde_json::to_vec(&v)?),
                Err(e) => ("409 Conflict", "application/json", serde_json::to_vec(&json!({ "error": e }))?),
            }
        }
        _ => ("404 Not Found", "text/plain", b"No existe".to_vec()),
    };
    write!(
        s,
        "HTTP/1.1 {codigo}\r\nContent-Type: {tipo}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Cuadro: si\r\nContent-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'\r\nConnection: close\r\n\r\n",
        cuerpo.len()
    )?;
    s.write_all(&cuerpo)
}

/// ¿Lo que ocupa el puerto es otro Cuadro?
fn ya_abierto() -> bool {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", PUERTO)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = write!(s, "GET /icono.svg HTTP/1.1\r\nHost: 127.0.0.1:{PUERTO}\r\n\r\n");
    let mut t = String::new();
    let _ = s.read_to_string(&mut t);
    t.contains("X-Cuadro: si")
}

/// Edge viene con Windows y abre la página como una ventana sin pestañas ni barra de direcciones.
fn abre_ventana() {
    let url = format!("http://127.0.0.1:{PUERTO}/");
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", "msedge", &format!("--app={url}"), "--window-size=1320,860"])
        .creation_flags(externos::SIN_VENTANA)
        .spawn();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--ctrl-c") {
        std::process::exit(control::ayudante(&args[1..]));
    }
    let con_ventana = !args.iter().any(|a| a == "--sin-ventana");
    let puerta = match TcpListener::bind(("127.0.0.1", PUERTO)) {
        Ok(p) => p,
        Err(_) if con_ventana && ya_abierto() => return abre_ventana(),
        Err(e) => {
            eprintln!("No se puede abrir el puerto {PUERTO}: {e}");
            std::process::exit(1);
        }
    };
    let foto: FotoViva = Arc::new(RwLock::new(Foto::default()));
    let externos: Externos = Default::default();
    let control = Arc::new(Control::nuevo());
    let ficha: Arc<str> = sistema::azar().into();
    let visita = Arc::new(AtomicU64::new(ahora()));
    {
        let (f, e, c) = (foto.clone(), externos.clone(), control.clone());
        std::thread::spawn(move || observa(f, e, c));
        std::thread::spawn(move || observa_externos(externos));
    }
    if con_ventana {
        abre_ventana();
        let (visita, control) = (visita.clone(), control.clone());
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            if !control.ocupado() && ahora().saturating_sub(visita.load(Ordering::Relaxed)) > SIN_NADIE {
                std::process::exit(0);
            }
        });
    }
    for s in puerta.incoming().flatten() {
        visita.store(ahora(), Ordering::Relaxed);
        let (foto, control, ficha) = (foto.clone(), control.clone(), ficha.clone());
        std::thread::spawn(move || atiende(s, &foto, &control, &ficha));
    }
}
