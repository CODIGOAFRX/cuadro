//! Lo que Windows no ve por sí solo: contenedores de Docker y servicios dentro de WSL.

use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::identidad;
use crate::mapa::Externo;

const TUBOS: [&str; 2] = [r"\\.\pipe\dockerDesktopLinuxEngine", r"\\.\pipe\docker_engine"];
pub const SIN_VENTANA: u32 = 0x0800_0000;

/// Pide algo al motor de Docker por su tubería. HTTP/1.0 para que la respuesta acabe al cerrarse.
fn docker(metodo: &str, ruta: &str) -> Option<(u16, Vec<u8>)> {
    let mut t = TUBOS.iter().find_map(|p| std::fs::OpenOptions::new().read(true).write(true).open(p).ok())?;
    write!(t, "{metodo} {ruta} HTTP/1.0\r\nHost: docker\r\nContent-Length: 0\r\n\r\n").ok()?;
    let mut todo = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    // Al cerrar, una tubería de Windows da error en vez de fin de archivo.
    while let Ok(n) = t.read(&mut buf) {
        if n == 0 {
            break;
        }
        todo.extend_from_slice(&buf[..n]);
    }
    let corte = todo.windows(4).position(|v| v == b"\r\n\r\n")?;
    let cabecera = String::from_utf8_lossy(&todo[..corte]).to_string();
    let codigo = cabecera.split(' ').nth(1)?.parse().ok()?;
    let mut cuerpo = todo[corte + 4..].to_vec();
    if cabecera.to_lowercase().contains("transfer-encoding: chunked") {
        cuerpo = junta(&cuerpo);
    }
    Some((codigo, cuerpo))
}

fn junta(mut resto: &[u8]) -> Vec<u8> {
    let mut sale = Vec::new();
    while let Some(i) = resto.windows(2).position(|v| v == b"\r\n") {
        let n = usize::from_str_radix(String::from_utf8_lossy(&resto[..i]).trim(), 16).unwrap_or(0);
        if n == 0 || resto.len() < i + 2 + n {
            break;
        }
        sale.extend_from_slice(&resto[i + 2..i + 2 + n]);
        resto = resto.get(i + 4 + n..).unwrap_or(&[]);
    }
    sale
}

pub fn contenedores() -> Vec<Externo> {
    match docker("GET", "/containers/json") {
        Some((200, c)) => serde_json::from_slice(&c).map(|v| de_docker(&v)).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// `accion`: start, stop o restart.
pub fn manda_contenedor(id: &str, accion: &str) -> Result<(), String> {
    match docker("POST", &format!("/containers/{id}/{accion}?t=10")) {
        // 304: ya estaba así.
        Some((200..=299 | 304, _)) => Ok(()),
        Some((_, c)) => Err(serde_json::from_slice::<Value>(&c)
            .ok()
            .and_then(|v| v["message"].as_str().map(String::from))
            .unwrap_or_else(|| "Docker ha rechazado la orden".into())),
        None => Err("Docker no responde".into()),
    }
}

fn tecnologia(imagen: &str) -> String {
    let base = imagen.rsplit('/').next().unwrap_or(imagen);
    let base = base.split([':', '@']).next().unwrap_or(base);
    match base {
        "postgres" | "postgis" | "pgvector" => "PostgreSQL".into(),
        "mysql" => "MySQL".into(),
        "mariadb" => "MariaDB".into(),
        "mongo" => "MongoDB".into(),
        "redis" | "valkey" => "Redis".into(),
        otra => {
            let mut letras = otra.chars();
            letras.next().map(|c| c.to_uppercase().chain(letras).collect()).unwrap_or_default()
        }
    }
}

fn de_docker(lista: &Value) -> Vec<Externo> {
    let vacia = Vec::new();
    let lista = lista.as_array().unwrap_or(&vacia);
    let etiqueta = |c: &Value, k: &str| c["Labels"][k].as_str().filter(|s| !s.is_empty()).map(String::from);
    let nombre = |c: &Value| c["Names"][0].as_str().unwrap_or("contenedor").trim_start_matches('/').to_string();
    // Se identifica por el nombre: al recrear un contenedor cambia su id, pero sigue siendo el mismo.
    let id = |c: &Value| format!("docker/{}", nombre(c));
    lista
        .iter()
        .map(|c| {
            let grupo = etiqueta(c, "com.docker.compose.project");
            let carpeta = etiqueta(c, "com.docker.compose.project.working_dir");
            let raiz = carpeta.as_deref().and_then(|c| identidad::raiz_del_repo(Path::new(c)));
            let usa = etiqueta(c, "com.docker.compose.depends_on").unwrap_or_default();
            let usa = usa
                .split(',')
                .filter_map(|d| d.split(':').next().filter(|s| !s.is_empty()))
                .filter_map(|s| {
                    lista
                        .iter()
                        .find(|o| {
                            etiqueta(o, "com.docker.compose.project") == grupo
                                && etiqueta(o, "com.docker.compose.service").as_deref() == Some(s)
                        })
                        .map(id)
                })
                .collect();
            Externo {
                id: id(c),
                nombre: etiqueta(c, "com.docker.compose.service").unwrap_or_else(|| nombre(c)),
                tecnologia: tecnologia(c["Image"].as_str().unwrap_or("")),
                origen: "Docker".into(),
                proyecto: raiz
                    .as_deref()
                    .and_then(|r| r.file_name())
                    .map(|s| s.to_string_lossy().to_string())
                    .or(grupo),
                raiz,
                carpeta,
                puertos: c["Ports"]
                    .as_array()
                    .unwrap_or(&vacia)
                    .iter()
                    .filter_map(|p| p["PublicPort"].as_u64())
                    .map(|p| p as u16)
                    .collect(),
                desde: c["Created"].as_u64(),
                usa,
            }
        })
        .collect()
}

fn wsl(args: &[&str]) -> Option<String> {
    let s = Command::new("wsl.exe").args(args).creation_flags(SIN_VENTANA).output().ok()?;
    s.status.success().then(|| String::from_utf8_lossy(&s.stdout).replace('\0', ""))
}

/// Pregunta a las distribuciones que ya están en marcha quién escucha. No despierta a las paradas.
pub fn en_wsl() -> Vec<Externo> {
    let distros = wsl(&["-l", "--running", "-q"]).unwrap_or_default();
    distros
        .lines()
        .map(str::trim)
        .filter(|d| !d.is_empty() && !d.starts_with("docker-desktop"))
        .flat_map(|d| {
            let orden = "ss -Hltnp; for p in $(ss -Hltnp | grep -o 'pid=[0-9]*' | cut -d= -f2 | sort -u); do echo \"cwd $p $(readlink /proc/$p/cwd)\"; done";
            de_ss(d, &wsl(&["-d", d, "-e", "sh", "-c", orden]).unwrap_or_default())
        })
        .collect()
}

fn de_ss(distro: &str, texto: &str) -> Vec<Externo> {
    let mut por_pid: HashMap<u32, (String, BTreeSet<u16>)> = HashMap::new();
    let mut carpetas: HashMap<u32, String> = HashMap::new();
    for l in texto.lines() {
        if let Some(r) = l.strip_prefix("cwd ") {
            if let Some((p, c)) = r.split_once(' ') {
                carpetas.insert(p.parse().unwrap_or(0), c.to_string());
            }
            continue;
        }
        let trozo = |a: &str, b: char| l.split_once(a).and_then(|(_, r)| r.split(b).next()).map(String::from);
        let puerto = l.split_whitespace().nth(3).and_then(|d| d.rsplit(':').next()).and_then(|p| p.parse().ok());
        if let (Some(prog), Some(pid), Some(puerto)) =
            (trozo("((\"", '"'), trozo("pid=", ',').and_then(|p| p.parse().ok()), puerto)
        {
            por_pid.entry(pid).or_insert_with(|| (prog, BTreeSet::new())).1.insert(puerto);
        }
    }
    por_pid
        .into_iter()
        .map(|(pid, (programa, puertos))| {
            let tecnologia = match programa.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.') {
                "python" => "Python",
                "node" => "Node.js",
                "java" => "Java",
                "postgres" => "PostgreSQL",
                "redis-server" => "Redis",
                _ => &programa,
            }
            .to_string();
            let carpeta = carpetas.get(&pid).cloned();
            // /mnt/c/x es C:\x; lo demás se ve desde Windows por \\wsl$.
            let en_windows = carpeta.as_deref().map(|c| match c.strip_prefix("/mnt/") {
                Some(r) if r.chars().nth(1) == Some('/') => {
                    PathBuf::from(format!("{}:{}", r[..1].to_uppercase(), r[1..].replace('/', "\\")))
                }
                _ => PathBuf::from(format!(r"\\wsl$\{distro}{}", c.replace('/', "\\"))),
            });
            let raiz = en_windows.as_deref().and_then(identidad::raiz_del_repo);
            let nombre = carpeta
                .as_deref()
                .and_then(|c| c.rsplit('/').next())
                .filter(|s| !s.is_empty())
                .unwrap_or(&tecnologia)
                .to_string();
            Externo {
                id: format!("wsl/{distro}/{nombre}/{}", puertos.first().unwrap()),
                nombre,
                tecnologia,
                origen: format!("WSL {distro}"),
                proyecto: raiz.as_deref().and_then(|r| r.file_name()).map(|s| s.to_string_lossy().to_string()),
                raiz,
                carpeta,
                puertos,
                desde: None,
                usa: Vec::new(),
            }
        })
        .collect()
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn entiende_un_compose() {
        let v: Value = serde_json::from_str(
            r#"[{"Names":["/tienda-api-1"],"Image":"tienda-api","Created":5,"Ports":[{"PrivatePort":80,"PublicPort":8000,"IP":"0.0.0.0"},{"PrivatePort":80,"PublicPort":8000,"IP":"::"}],
                "Labels":{"com.docker.compose.project":"tienda","com.docker.compose.service":"api","com.docker.compose.depends_on":"bd:service_healthy:false"}},
               {"Names":["/tienda-bd-1"],"Image":"docker.io/library/postgres:17-alpine","Ports":[{"PrivatePort":5432}],
                "Labels":{"com.docker.compose.project":"tienda","com.docker.compose.service":"bd"}}]"#,
        )
        .unwrap();
        let c = de_docker(&v);
        assert_eq!((c[0].nombre.as_str(), c[0].proyecto.as_deref()), ("api", Some("tienda")));
        assert_eq!(c[0].puertos, BTreeSet::from([8000]));
        assert_eq!(c[0].usa, ["docker/tienda-bd-1"]);
        assert_eq!((c[1].tecnologia.as_str(), c[1].puertos.len()), ("PostgreSQL", 0));
    }

    #[test]
    fn entiende_ss() {
        let t = "LISTEN 0 5 0.0.0.0:8000 0.0.0.0:* users:((\"python3\",pid=42,fd=3))\nLISTEN 0 9 127.0.0.53%lo:53 0.0.0.0:*\ncwd 42 /home/ana/tienda\n";
        let s = de_ss("Ubuntu", t);
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].id.as_str(), s[0].tecnologia.as_str()), ("wsl/Ubuntu/tienda/8000", "Python"));
    }

    #[test]
    fn junta_los_trozos() {
        assert_eq!(junta(b"4\r\nhola\r\n2\r\n!!\r\n0\r\n\r\n"), b"hola!!");
    }
}
