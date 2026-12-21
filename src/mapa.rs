//! Lógica del mapa: de filas TCP a servicios y enlaces, con memoria de lo visto en la sesión.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr};

use serde::Serialize;

use crate::identidad::{self, Ficha};
use crate::sistema::{Estado, Fila, Proceso};

const OLVIDA_CLIENTE: u64 = 15;
const OLVIDA_APAGADO: u64 = 1800;

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Tipo {
    Servicio,
    /// Programa del proyecto que usa otros servicios sin escuchar en ningún puerto.
    Proceso,
    Cliente,
}

#[derive(Clone, Debug, Serialize)]
pub struct Nodo {
    pub id: String,
    pub tipo: Tipo,
    pub nombre: String,
    pub tecnologia: String,
    pub proyecto: Option<String>,
    pub rama: Option<String>,
    pub carpeta: Option<String>,
    pub puertos: BTreeSet<u16>,
    pub pid: u32,
    pub desde: Option<u64>,
    pub vivo: bool,
    pub visto: u64,
    /// «Docker», «WSL Ubuntu» o «Servicio de Windows».
    pub origen: Option<String>,
    /// Si se puede apagar o encender desde aquí lo decide `control`.
    pub apagable: bool,
    pub encendible: bool,
}

/// Lo que corre dentro de Docker o WSL: Windows solo ve al intermediario que publica sus puertos.
#[derive(Clone, Debug, Default)]
pub struct Externo {
    pub id: String,
    pub nombre: String,
    pub tecnologia: String,
    pub origen: String,
    pub raiz: Option<std::path::PathBuf>,
    pub proyecto: Option<String>,
    pub carpeta: Option<String>,
    pub puertos: BTreeSet<u16>,
    pub desde: Option<u64>,
    /// Ids de los que dice depender (Compose).
    pub usa: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Enlace {
    pub de: String,
    pub a: String,
    pub puerto: u16,
    /// Conexiones abiertas en la última lectura.
    pub abiertas: u32,
    pub visto: u64,
    /// Quien lo usa sigue en marcha, pero al otro lado ya no hay nadie.
    pub roto: bool,
    /// Escrito en Compose; desde Windows no se puede ver si hablan de verdad.
    pub declarado: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Otro {
    pub nombre: String,
    pub puertos: BTreeSet<u16>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Foto {
    pub ahora: u64,
    pub lectura_us: u64,
    pub nodos: Vec<Nodo>,
    pub enlaces: Vec<Enlace>,
    /// Programas que escuchan pero no parecen de desarrollo.
    pub otros: Vec<Otro>,
}

pub struct Conocido {
    pub ficha: Ficha,
    pub desde: Option<u64>,
}

#[derive(Default)]
pub struct Mapa {
    nodos: BTreeMap<String, Nodo>,
    enlaces: BTreeMap<(String, String, u16), Enlace>,
}

fn es_local(f: &Fila) -> bool {
    f.remoto.ip().is_loopback() || (f.remoto.ip() == f.local.ip() && !f.remoto.ip().is_unspecified())
}

/// ¿Atiende este oyente a quien llama a `destino`?
fn atiende(oyente: &SocketAddr, destino: &SocketAddr) -> bool {
    oyente.port() == destino.port()
        && match oyente.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => destino.is_ipv4(),
            IpAddr::V6(ip) if ip.is_unspecified() => destino.is_ipv6(),
            ip => ip == destino.ip(),
        }
}

fn intermediario(tecnologia: &str) -> bool {
    matches!(tecnologia, "Docker" | "WSL")
}

impl Mapa {
    /// `conoce` da la ficha de un PID; se inyecta para poder probar sin Windows.
    pub fn actualiza<'a>(
        &mut self,
        ahora: u64,
        yo: u32,
        filas: &[Fila],
        procesos: &HashMap<u32, Proceso>,
        externos: &[Externo],
        conoce: impl Fn(u32) -> Option<&'a Conocido>,
    ) -> Foto {
        let mut otros: BTreeMap<String, BTreeSet<u16>> = BTreeMap::new();
        for n in self.nodos.values_mut() {
            n.vivo = false;
        }
        for e in self.enlaces.values_mut() {
            e.abiertas = 0;
        }

        // 1. Quién escucha.
        let mut puertos: BTreeMap<u32, BTreeSet<u16>> = BTreeMap::new();
        let mut oyentes = Vec::new();
        for f in filas.iter().filter(|f| f.estado == Estado::Escucha && f.pid != yo) {
            puertos.entry(f.pid).or_default().insert(f.local.port());
            oyentes.push((f.local, f.pid));
        }
        for x in externos {
            self.pon_externo(x, ahora);
        }
        for x in externos {
            for a in &x.usa {
                if self.nodos.contains_key(a) {
                    self.enlace(x.id.clone(), a.clone(), 0).declarado = true;
                }
            }
        }
        let mut id_de: HashMap<u32, String> = HashMap::new();
        let mut id_de_puerto: HashMap<(u32, u16), String> = HashMap::new();
        for (pid, suyos) in &puertos {
            let Some(c) = conoce(*pid) else { continue };
            let mut suyos = suyos.clone();
            if intermediario(&c.ficha.tecnologia) {
                for p in suyos.clone() {
                    if let Some(x) = externos.iter().find(|x| x.puertos.contains(&p)) {
                        id_de_puerto.insert((*pid, p), x.id.clone());
                        suyos.remove(&p);
                    }
                }
                // Docker abre además puertos para sus cosas.
                if suyos.is_empty() || c.ficha.tecnologia == "Docker" {
                    continue;
                }
            }
            if !(c.ficha.conocido || (c.ficha.proyecto.is_some() && c.ficha.cliente.is_none())) {
                let nombre = c.ficha.cliente.clone().unwrap_or_else(|| c.ficha.nombre.clone());
                otros.entry(nombre).or_default().extend(suyos);
                continue;
            }
            let id = format!(
                "{}/{}/{}",
                c.ficha.proyecto.as_deref().unwrap_or("-"),
                c.ficha.nombre,
                suyos.first().unwrap()
            );
            self.pon(&id, Tipo::Servicio, c, *pid, suyos.clone(), ahora);
            self.asciende(*pid, &id);
            id_de.insert(*pid, id);
        }

        // 2. Quién llama a quién.
        for f in filas.iter().filter(|f| f.pid != yo && f.pid != 0 && es_local(f)) {
            if f.estado != Estado::Abierta {
                continue;
            }
            // Cada conexión local sale dos veces; esta es la mitad del que atiende.
            if oyentes.iter().any(|(o, pid)| *pid == f.pid && atiende(o, &f.local)) {
                continue;
            }
            let Some((_, d)) = oyentes.iter().find(|(o, _)| atiende(o, &f.remoto)) else { continue };
            let destino = id_de_puerto.get(&(*d, f.remoto.port())).or_else(|| id_de.get(d));
            let Some(a) = destino.cloned() else { continue };
            let Some(de) = self.origen(f.pid, &mut id_de, procesos, &conoce, ahora) else { continue };
            if de == a {
                continue;
            }
            let e = self.enlace(de, a, f.remoto.port());
            e.visto = ahora;
            e.abiertas += 1;
        }

        // 3. Olvidar lo que ya no aporta.
        self.nodos.retain(|_, n| {
            n.vivo
                || ahora.saturating_sub(n.visto)
                    < match n.tipo {
                        Tipo::Servicio => OLVIDA_APAGADO,
                        _ => OLVIDA_CLIENTE,
                    }
        });
        let nodos = &self.nodos;
        self.enlaces.retain(|_, e| nodos.contains_key(&e.de) && nodos.contains_key(&e.a));
        for e in self.enlaces.values_mut() {
            e.roto = nodos[&e.de].vivo && !nodos[&e.a].vivo;
        }

        Foto {
            ahora,
            lectura_us: 0,
            nodos: self.nodos.values().cloned().collect(),
            enlaces: self.enlaces.values().cloned().collect(),
            otros: otros.into_iter().map(|(nombre, puertos)| Otro { nombre, puertos }).collect(),
        }
    }

    /// Un servicio suele conectar con su base de datos antes de abrir su puerto: hasta entonces era
    /// un «proceso» suelto. Al abrirlo hereda sus enlaces en vez de salir dos veces.
    fn asciende(&mut self, pid: u32, id: &str) {
        let viejos: Vec<String> = self
            .nodos
            .values()
            .filter(|n| n.pid == pid && n.tipo == Tipo::Proceso)
            .map(|n| n.id.clone())
            .collect();
        for viejo in viejos {
            let suyos: Vec<Enlace> = self.enlaces.values().filter(|e| e.de == viejo).cloned().collect();
            for e in suyos {
                let nuevo = self.enlace(id.to_string(), e.a, e.puerto);
                nuevo.visto = nuevo.visto.max(e.visto);
            }
            self.quita(&viejo);
        }
    }

    fn quita(&mut self, id: &str) {
        self.nodos.remove(id);
        self.enlaces.retain(|_, e| e.a != id && e.de != id);
    }

    fn enlace(&mut self, de: String, a: String, puerto: u16) -> &mut Enlace {
        self.enlaces.entry((de.clone(), a.clone(), puerto)).or_insert(Enlace {
            de,
            a,
            puerto,
            abiertas: 0,
            visto: 0,
            roto: false,
            declarado: false,
        })
    }

    fn pon(&mut self, id: &str, tipo: Tipo, c: &Conocido, pid: u32, puertos: BTreeSet<u16>, ahora: u64) {
        let rama = match self.nodos.get(id) {
            Some(n) if n.pid == pid && n.visto == ahora => n.rama.clone(),
            _ => c.ficha.raiz.as_deref().and_then(identidad::rama),
        };
        self.nodos.insert(
            id.to_string(),
            Nodo {
                id: id.to_string(),
                nombre: match (&tipo, &c.ficha.cliente) {
                    (Tipo::Cliente, Some(n)) => n.clone(),
                    _ => c.ficha.nombre.clone(),
                },
                tecnologia: if tipo == Tipo::Cliente { "Cliente".into() } else { c.ficha.tecnologia.clone() },
                proyecto: if tipo == Tipo::Cliente { None } else { c.ficha.proyecto.clone() },
                rama: if tipo == Tipo::Cliente { None } else { rama },
                carpeta: c.ficha.carpeta.clone(),
                tipo,
                puertos,
                pid,
                desde: c.desde,
                vivo: true,
                visto: ahora,
                origen: c.ficha.servicio.as_ref().map(|_| "Servicio de Windows".to_string()),
                apagable: false,
                encendible: false,
            },
        );
    }

    fn pon_externo(&mut self, x: &Externo, ahora: u64) {
        self.nodos.insert(
            x.id.clone(),
            Nodo {
                id: x.id.clone(),
                tipo: Tipo::Servicio,
                nombre: x.nombre.clone(),
                tecnologia: x.tecnologia.clone(),
                proyecto: x.proyecto.clone(),
                rama: x.raiz.as_deref().and_then(identidad::rama),
                carpeta: x.carpeta.clone(),
                puertos: x.puertos.clone(),
                pid: 0,
                desde: x.desde,
                vivo: true,
                visto: ahora,
                origen: Some(x.origen.clone()),
                apagable: false,
                encendible: false,
            },
        );
    }

    /// Nodo al que pertenece quien llama: él mismo, un antepasado del mismo programa o un cliente nuevo.
    fn origen<'a>(
        &mut self,
        pid: u32,
        id_de: &mut HashMap<u32, String>,
        procesos: &HashMap<u32, Proceso>,
        conoce: &impl Fn(u32) -> Option<&'a Conocido>,
        ahora: u64,
    ) -> Option<String> {
        if let Some(id) = id_de.get(&pid) {
            return Some(id.clone());
        }
        let yo = procesos.get(&pid)?;
        let (mut hijo, mut padre) = (pid, yo.padre);
        for _ in 0..4 {
            let Some(p) = procesos.get(&padre) else { break };
            // Un padre más joven que su hijo es un PID reciclado.
            let edad = |x| conoce(x).and_then(|c| c.desde);
            if p.exe != yo.exe || edad(padre) > edad(hijo) {
                break;
            }
            if let Some(id) = id_de.get(&padre).cloned() {
                id_de.insert(pid, id.clone());
                return Some(id);
            }
            (hijo, padre) = (padre, p.padre);
        }
        let c = conoce(pid)?;
        if intermediario(&c.ficha.tecnologia) {
            return None;
        }
        let (tipo, id) = match &c.ficha.proyecto {
            Some(p) if c.ficha.conocido => (Tipo::Proceso, format!("{p}/{}/{pid}", c.ficha.nombre)),
            _ => {
                let n = c.ficha.cliente.as_ref().unwrap_or(&c.ficha.nombre);
                (Tipo::Cliente, format!("cliente/{n}"))
            }
        };
        self.pon(&id, tipo, c, pid, BTreeSet::new(), ahora);
        id_de.insert(pid, id.clone());
        Some(id)
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn fila(local: &str, remoto: &str, estado: Estado, pid: u32) -> Fila {
        Fila { local: local.parse().unwrap(), remoto: remoto.parse().unwrap(), estado, pid }
    }
    fn conocido(nombre: &str, proyecto: Option<&str>, es: bool) -> Conocido {
        Conocido {
            ficha: Ficha {
                nombre: nombre.into(),
                proyecto: proyecto.map(String::from),
                conocido: es,
                ..Default::default()
            },
            desde: Some(1),
        }
    }
    fn gente() -> HashMap<u32, Conocido> {
        HashMap::from([
            (10, conocido("pasarela", Some("tienda"), true)),
            (20, conocido("ventas", Some("tienda"), true)),
            (30, conocido("navegador", None, false)),
            (40, conocido("musica", None, false)),
        ])
    }
    fn escuchan() -> Vec<Fila> {
        vec![
            fila("0.0.0.0:8080", "0.0.0.0:0", Estado::Escucha, 10),
            fila("[::]:8083", "[::]:0", Estado::Escucha, 20),
        ]
    }
    fn lee(m: &mut Mapa, t: u64, filas: &[Fila]) -> Foto {
        let g = gente();
        let p = g.keys().map(|k| (*k, Proceso { padre: 0, exe: k.to_string() })).collect();
        m.actualiza(t, 99, filas, &p, &[], |pid| g.get(&pid))
    }

    #[test]
    fn una_conexion_da_un_solo_enlace_en_el_sentido_correcto() {
        let mut f = escuchan();
        f.push(fila("[::1]:50000", "[::1]:8083", Estado::Abierta, 10));
        f.push(fila("[::1]:8083", "[::1]:50000", Estado::Abierta, 20));
        let foto = lee(&mut Mapa::default(), 100, &f);
        assert_eq!(foto.enlaces.len(), 1);
        assert_eq!(foto.enlaces[0].de, "tienda/pasarela/8080");
        assert_eq!(foto.enlaces[0].a, "tienda/ventas/8083");
        assert_eq!(foto.enlaces[0].abiertas, 1);
    }

    #[test]
    fn recuerda_una_conexion_que_ya_se_cerro() {
        let mut m = Mapa::default();
        let mut f = escuchan();
        f.push(fila("[::1]:50000", "[::1]:8083", Estado::Abierta, 10));
        lee(&mut m, 100, &f);
        let foto = lee(&mut m, 130, &escuchan());
        assert_eq!((foto.enlaces.len(), foto.enlaces[0].abiertas, foto.enlaces[0].visto), (1, 0, 100));
        assert!(!foto.enlaces[0].roto);
    }

    #[test]
    fn un_servicio_caido_se_queda_y_rompe_su_enlace() {
        let mut m = Mapa::default();
        let mut f = escuchan();
        f.push(fila("[::1]:50000", "[::1]:8083", Estado::Abierta, 10));
        lee(&mut m, 100, &f);
        let foto = lee(&mut m, 101, &escuchan()[..1]);
        assert!(!foto.nodos.iter().find(|n| n.nombre == "ventas").unwrap().vivo);
        assert!(foto.enlaces[0].roto);
        let foto = lee(&mut m, 102, &f);
        assert!(!foto.enlaces[0].roto, "al volver, el enlace se recupera");
    }

    #[test]
    fn ignora_internet_y_los_programas_ajenos() {
        let mut f = escuchan();
        f.push(fila("192.168.1.5:50001", "1.1.1.1:8083", Estado::Abierta, 10));
        f.push(fila("127.0.0.1:7000", "0.0.0.0:0", Estado::Escucha, 40));
        let foto = lee(&mut Mapa::default(), 100, &f);
        assert!(foto.enlaces.is_empty());
        assert_eq!(foto.nodos.len(), 2);
        assert_eq!(foto.otros, [Otro { nombre: "musica".into(), puertos: BTreeSet::from([7000]) }]);
    }

    #[test]
    fn un_servicio_que_arranca_no_sale_dos_veces() {
        let mut m = Mapa::default();
        let llama = fila("[::1]:50000", "[::1]:8083", Estado::Abierta, 10);
        let foto = lee(&mut m, 100, &[escuchan()[1], llama]);
        assert!(foto.nodos.iter().any(|n| n.tipo == Tipo::Proceso && n.nombre == "pasarela"));
        let foto = lee(&mut m, 101, &escuchan());
        assert_eq!(foto.nodos.iter().filter(|n| n.nombre == "pasarela").count(), 1);
        assert_eq!((foto.enlaces.len(), foto.enlaces[0].de.as_str()), (1, "tienda/pasarela/8080"));
    }

    #[test]
    fn un_contenedor_ocupa_el_sitio_de_docker() {
        let mut g = gente();
        let mut docker = conocido("Docker", None, true);
        docker.ficha.tecnologia = "Docker".into();
        g.insert(50, docker);
        let p: HashMap<_, _> = g.keys().map(|k| (*k, Proceso { padre: 0, exe: k.to_string() })).collect();
        let bd = Externo { id: "docker/bd".into(), nombre: "bd".into(), puertos: BTreeSet::from([5433]), ..Default::default() };
        let api = Externo { id: "docker/api".into(), nombre: "api".into(), usa: vec!["docker/bd".into()], ..Default::default() };
        let mut f = escuchan();
        f.push(fila("0.0.0.0:5433", "0.0.0.0:0", Estado::Escucha, 50));
        f.push(fila("0.0.0.0:6000", "0.0.0.0:0", Estado::Escucha, 50));
        f.push(fila("127.0.0.1:50000", "127.0.0.1:5433", Estado::Abierta, 20));
        let foto = Mapa::default().actualiza(100, 99, &f, &p, &[bd, api], |pid| g.get(&pid));
        assert!(foto.nodos.iter().all(|n| n.nombre != "Docker"));
        let e: Vec<_> = foto.enlaces.iter().map(|e| (e.de.as_str(), e.a.as_str(), e.declarado)).collect();
        assert_eq!(e, [("docker/api", "docker/bd", true), ("tienda/ventas/8083", "docker/bd", false)]);
    }

    #[test]
    fn el_cliente_desaparece_al_rato() {
        let mut m = Mapa::default();
        let mut f = escuchan();
        f.push(fila("127.0.0.1:50002", "127.0.0.1:8080", Estado::Abierta, 30));
        assert_eq!(lee(&mut m, 100, &f).nodos.len(), 3);
        assert_eq!(lee(&mut m, 120, &escuchan()).nodos.len(), 2);
    }
}
