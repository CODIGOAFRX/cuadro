//! Convierte «java.exe, PID 18244» en «sales-service · PERA · main».

use std::path::{Path, PathBuf};

use crate::sistema::Detalle;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ficha {
    pub nombre: String,
    pub tecnologia: String,
    pub proyecto: Option<String>,
    pub raiz: Option<PathBuf>,
    pub carpeta: Option<String>,
    /// Programa típico de desarrollo (runtime, base de datos, proxy).
    pub conocido: bool,
    pub cliente: Option<String>,
    /// Nombre del servicio de Windows, si lo es.
    pub servicio: Option<String>,
}

/// Parte la línea de órdenes respetando las comillas.
pub fn trocea(orden: &str) -> Vec<String> {
    let (mut partes, mut actual, mut dentro) = (Vec::new(), String::new(), false);
    for c in orden.chars() {
        match c {
            '"' => dentro = !dentro,
            c if c.is_whitespace() && !dentro => {
                if !actual.is_empty() {
                    partes.push(std::mem::take(&mut actual));
                }
            }
            c => actual.push(c),
        }
    }
    if !actual.is_empty() {
        partes.push(actual);
    }
    partes
}

fn tecnologia(exe: &str) -> Option<&'static str> {
    Some(match exe.trim_end_matches(".exe") {
        "java" | "javaw" => "Java",
        "node" => "Node.js",
        "bun" => "Bun",
        "deno" => "Deno",
        "workerd" => "Cloudflare Workers",
        "python" | "pythonw" | "python3" | "py" => "Python",
        "php" | "php-cgi" => "PHP",
        "ruby" => "Ruby",
        "dotnet" => ".NET",
        "postgres" => "PostgreSQL",
        "mysqld" => "MySQL",
        "mariadbd" => "MariaDB",
        "mongod" => "MongoDB",
        "redis-server" | "memurai" => "Redis",
        "nginx" => "nginx",
        "httpd" => "Apache",
        "caddy" => "Caddy",
        "com.docker.backend" => "Docker",
        "wslrelay" => "WSL",
        _ => return None,
    })
}

fn cliente(exe: &str) -> Option<&'static str> {
    Some(match exe.trim_end_matches(".exe") {
        "chrome" => "Chrome",
        "msedge" => "Edge",
        "firefox" => "Firefox",
        "brave" => "Brave",
        "claude" => "Claude",
        "code" => "VS Code",
        "postman" => "Postman",
        "powershell" | "pwsh" => "PowerShell",
        "curl" => "curl",
        "psql" => "psql",
        "dbeaver" => "DBeaver",
        _ => return None,
    })
}

/// Sube desde una ruta hasta la carpeta que tiene `.git`.
pub fn raiz_del_repo(desde: &Path) -> Option<PathBuf> {
    desde.ancestors().find(|p| p.join(".git").exists()).map(Path::to_path_buf)
}

pub fn rama(raiz: &Path) -> Option<String> {
    let git = raiz.join(".git");
    let git = if git.is_file() {
        // Un worktree guarda aquí la ruta de su carpeta real.
        let texto = std::fs::read_to_string(&git).ok()?;
        raiz.join(texto.trim().strip_prefix("gitdir: ")?)
    } else {
        git
    };
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    Some(match head.strip_prefix("ref: refs/heads/") {
        Some(r) => r.to_string(),
        None => head.chars().take(7).collect(),
    })
}

/// «sales-service-0.1.0-SNAPSHOT.jar» → «sales-service»
fn nombre_del_jar(ruta: &str) -> String {
    let base = Path::new(ruta).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut partes = Vec::new();
    for p in base.split('-') {
        if !partes.is_empty() && p.starts_with(|c: char| c.is_ascii_digit()) {
            break;
        }
        partes.push(p);
    }
    partes.join("-")
}

fn ultima(ruta: &Path) -> Option<String> {
    ruta.file_name().map(|s| s.to_string_lossy().to_string())
}

fn absoluta(ruta: &str, carpeta: Option<&str>) -> PathBuf {
    let p = PathBuf::from(ruta.replace('/', "\\"));
    match carpeta {
        Some(c) if p.is_relative() => Path::new(c).join(p),
        _ => p,
    }
}

pub fn ficha(exe: &str, d: &Detalle) -> Ficha {
    let args = d.orden.as_deref().map(trocea).unwrap_or_default();
    let carpeta = d.carpeta.as_deref();
    let tras = |opcion: &str| {
        args.iter().position(|a| a == opcion).and_then(|i| args.get(i + 1)).map(|v| absoluta(v, carpeta))
    };
    let jar = tras("-jar");
    let datos = tras("-D");
    // Servidores que publican una carpeta distinta de aquella desde la que se lanzan.
    let servida = tras("--directory").or_else(|| tras("--cwd"));
    let guion = args.iter().skip(1).find(|a| {
        !a.starts_with('-') && [".js", ".mjs", ".cjs", ".ts", ".py", ".php"].iter().any(|e| a.ends_with(e))
    });

    // Lo que se ejecuta dice más del proyecto que la carpeta desde la que se lanzó.
    let pistas = [jar.clone(), datos, servida.clone(), carpeta.map(PathBuf::from), guion.map(|g| absoluta(g, carpeta))];
    let raiz = pistas.iter().flatten().find_map(|p| raiz_del_repo(p));

    let conocida = tecnologia(exe);
    let mut tec = conocida.unwrap_or_else(|| exe.trim_end_matches(".exe")).to_string();
    // MariaDB también instala su servidor como mysqld.exe.
    if tec == "MySQL" && [&d.ruta, &d.servicio].into_iter().flatten().any(|r| r.to_lowercase().contains("mariadb")) {
        tec = "MariaDB".into();
    }
    if let Some(g) = guion {
        let g = g.replace('\\', "/");
        for (marca, nombre) in [("/vite/", "Vite"), ("/next/", "Next.js"), ("/wrangler/", "Wrangler"), ("/astro/", "Astro")] {
            if g.contains(marca) {
                tec = nombre.to_string();
            }
        }
    }

    let es_base = ["PostgreSQL", "MySQL", "MariaDB", "MongoDB", "Redis", "Docker", "WSL"].contains(&tec.as_str());
    let nombre = if let Some(j) = &jar {
        nombre_del_jar(&j.to_string_lossy())
    } else if es_base || conocida.is_none() {
        tec.clone()
    } else {
        servida.as_deref().or(carpeta.map(Path::new)).and_then(ultima).unwrap_or_else(|| tec.clone())
    };

    Ficha {
        nombre,
        tecnologia: tec,
        proyecto: raiz.as_deref().and_then(ultima),
        raiz,
        carpeta: d.carpeta.clone(),
        conocido: conocida.is_some(),
        cliente: cliente(exe).map(String::from),
        servicio: d.servicio.clone(),
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn respeta_las_comillas() {
        assert_eq!(trocea(r#""C:\Con espacio\java.exe" -jar "C:\a b\x.jar""#), [r"C:\Con espacio\java.exe", "-jar", r"C:\a b\x.jar"]);
    }

    #[test]
    fn quita_la_version_del_jar() {
        assert_eq!(nombre_del_jar(r"C:\x\master-data-service-0.1.0-SNAPSHOT.jar"), "master-data-service");
        assert_eq!(nombre_del_jar("app.jar"), "app");
    }

    #[test]
    fn nombra_por_la_carpeta_servida() {
        let d = Detalle {
            orden: Some(r"python -m http.server 8048 --directory web/roma".into()),
            carpeta: Some(r"C:\code".into()),
            ..Default::default()
        };
        assert_eq!(ficha("python.exe", &d).nombre, "roma");
    }

    #[test]
    fn reconoce_vite() {
        let d = Detalle {
            orden: Some(r#"node "C:\web\node_modules\vite\bin\vite.js" --port 5173"#.into()),
            carpeta: Some(r"C:\web".into()),
            ..Default::default()
        };
        let f = ficha("node.exe", &d);
        assert_eq!((f.nombre.as_str(), f.tecnologia.as_str()), ("web", "Vite"));
    }
}
