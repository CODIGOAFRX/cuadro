//! Lo único que toca Windows: tabla TCP, lista de procesos y datos de cada uno.
//! Sin permisos de administrador. Lo único que cambia algo está al final: cerrar procesos.

use std::collections::HashMap;
use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use windows::core::{PCWSTR, PWSTR};
use windows::Wdk::System::Threading::{NtQueryInformationProcess, PROCESSINFOCLASS};
use windows::Win32::Foundation::{CloseHandle, LocalFree, FILETIME, HANDLE, HLOCAL, UNICODE_STRING};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
};
use windows::Win32::Security::Cryptography::{
    BCryptGenRandom, CryptProtectData, CryptUnprotectData, BCRYPT_ALG_HANDLE,
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, CRYPT_INTEGER_BLOB,
};
use windows::Win32::System::Console::{
    AttachConsole, FreeConsole, GenerateConsoleCtrlEvent, GetConsoleProcessList, SetConsoleCtrlHandler,
};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, EnumServicesStatusExW, OpenSCManagerW, ENUM_SERVICE_STATUS_PROCESSW,
    SC_ENUM_PROCESS_INFO, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_ACTIVE, SERVICE_WIN32,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, TerminateProcess, QueryFullProcessImageNameW, PROCESS_BASIC_INFORMATION,
    PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE, PROCESS_VM_READ,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Estado {
    Escucha,
    Abierta,
    Otro,
}

#[derive(Clone, Copy, Debug)]
pub struct Fila {
    pub local: SocketAddr,
    pub remoto: SocketAddr,
    pub estado: Estado,
    pub pid: u32,
}

#[derive(Clone, Debug)]
pub struct Proceso {
    pub padre: u32,
    pub exe: String,
}

#[derive(Clone, Debug, Default)]
pub struct Detalle {
    pub ruta: Option<String>,
    pub orden: Option<String>,
    pub carpeta: Option<String>,
    /// Nombre del servicio de Windows, si lo es.
    pub servicio: Option<String>,
}

fn estado(n: u32) -> Estado {
    match n {
        2 => Estado::Escucha,
        // CLOSE_WAIT cuenta: el cliente aún tiene el socket abierto.
        5 | 8 => Estado::Abierta,
        _ => Estado::Otro,
    }
}

fn puerto(n: u32) -> u16 {
    u16::from_be(n as u16)
}

/// Las conexiones IPv4 que llegan por un socket IPv6 se comparan como IPv4.
fn normaliza(ip: Ipv6Addr) -> IpAddr {
    ip.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(ip))
}

/// Buffer alineado a 4 bytes con la tabla (primer u32: número de filas).
fn tabla(familia: u32) -> Vec<u32> {
    let mut bytes = 64 * 1024u32;
    // La tabla puede crecer entre preguntar el tamaño y leerla.
    for _ in 0..6 {
        let mut buf = vec![0u32; bytes as usize / 4 + 1];
        let mut cabe = (buf.len() * 4) as u32;
        let r = unsafe {
            GetExtendedTcpTable(
                Some(buf.as_mut_ptr() as *mut c_void),
                &mut cabe,
                false,
                familia,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if r == 0 {
            return buf;
        }
        if r != 122 {
            break;
        }
        bytes = cabe + 16 * 1024;
    }
    vec![0]
}

pub fn conexiones() -> Vec<Fila> {
    let mut filas = Vec::new();
    let v4 = tabla(2);
    let base = unsafe { v4.as_ptr().add(1) } as *const MIB_TCPROW_OWNER_PID;
    for i in 0..v4[0] as usize {
        let f = unsafe { base.add(i).read_unaligned() };
        filas.push(Fila {
            local: (Ipv4Addr::from(f.dwLocalAddr.to_ne_bytes()), puerto(f.dwLocalPort)).into(),
            remoto: (Ipv4Addr::from(f.dwRemoteAddr.to_ne_bytes()), puerto(f.dwRemotePort)).into(),
            estado: estado(f.dwState),
            pid: f.dwOwningPid,
        });
    }
    let v6 = tabla(23);
    let base = unsafe { v6.as_ptr().add(1) } as *const MIB_TCP6ROW_OWNER_PID;
    for i in 0..v6[0] as usize {
        let f = unsafe { base.add(i).read_unaligned() };
        filas.push(Fila {
            local: (normaliza(Ipv6Addr::from(f.ucLocalAddr)), puerto(f.dwLocalPort)).into(),
            remoto: (normaliza(Ipv6Addr::from(f.ucRemoteAddr)), puerto(f.dwRemotePort)).into(),
            estado: estado(f.dwState),
            pid: f.dwOwningPid,
        });
    }
    filas
}

pub fn procesos() -> HashMap<u32, Proceso> {
    let mut lista = HashMap::new();
    unsafe {
        let Ok(foto) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return lista };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut hay = Process32FirstW(foto, &mut e).is_ok();
        while hay {
            let fin = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(260);
            lista.insert(
                e.th32ProcessID,
                Proceso {
                    padre: e.th32ParentProcessID,
                    exe: String::from_utf16_lossy(&e.szExeFile[..fin]).to_lowercase(),
                },
            );
            hay = Process32NextW(foto, &mut e).is_ok();
        }
        let _ = CloseHandle(foto);
    }
    lista
}

struct Asa(HANDLE);
impl Drop for Asa {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Segundos Unix en que arrancó. Junto al PID identifica al proceso, porque Windows recicla los PID.
pub fn arranque(pid: u32) -> Option<u64> {
    unsafe {
        let h = Asa(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let (mut a, mut b, mut c, mut d) =
            (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        GetProcessTimes(h.0, &mut a, &mut b, &mut c, &mut d).ok()?;
        let t = ((a.dwHighDateTime as u64) << 32) | a.dwLowDateTime as u64;
        Some((t / 10_000_000).saturating_sub(11_644_473_600))
    }
}

pub fn detalle(pid: u32) -> Detalle {
    let mut d = Detalle::default();
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let h = Asa(h);
            let mut buf = vec![0u16; 1024];
            let mut n = buf.len() as u32;
            if QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok() {
                d.ruta = Some(String::from_utf16_lossy(&buf[..n as usize]));
            }
            d.orden = orden(h.0);
        }
        if let Ok(h) = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid) {
            let h = Asa(h);
            d.carpeta = carpeta(h.0);
        }
    }
    if d.orden.is_none() {
        d.servicio = servicios().remove(&pid);
    }
    d
}

unsafe fn orden(h: HANDLE) -> Option<String> {
    const LINEA_DE_ORDENES: PROCESSINFOCLASS = PROCESSINFOCLASS(60);
    let mut buf = vec![0u64; 8 * 1024 + 2];
    let mut n = 0u32;
    let bytes = (buf.len() * 8) as u32;
    let r = NtQueryInformationProcess(h, LINEA_DE_ORDENES, buf.as_mut_ptr() as *mut c_void, bytes, &mut n);
    if r.is_err() {
        return None;
    }
    // Windows devuelve la cabecera y, detrás, el texto dentro del mismo buffer.
    let u = &*(buf.as_ptr() as *const UNICODE_STRING);
    if u.Buffer.is_null() {
        return None;
    }
    Some(String::from_utf16_lossy(std::slice::from_raw_parts(u.Buffer.0, u.Length as usize / 2)))
}

unsafe fn lee<T: Default>(h: HANDLE, donde: usize) -> Option<T> {
    let mut v = T::default();
    ReadProcessMemory(h, donde as *const c_void, &mut v as *mut T as *mut c_void, std::mem::size_of::<T>(), None)
        .ok()?;
    Some(v)
}

/// Carpeta de trabajo: PEB → ProcessParameters → CurrentDirectory (desplazamientos de 64 bits).
unsafe fn carpeta(h: HANDLE) -> Option<String> {
    let mut b = PROCESS_BASIC_INFORMATION::default();
    let mut n = 0u32;
    let tam = std::mem::size_of::<PROCESS_BASIC_INFORMATION>() as u32;
    let r = NtQueryInformationProcess(h, PROCESSINFOCLASS(0), &mut b as *mut _ as *mut c_void, tam, &mut n);
    if r.is_err() || b.PebBaseAddress.is_null() {
        return None;
    }
    let parametros: usize = lee(h, b.PebBaseAddress as usize + 0x20)?;
    let largo: u16 = lee(h, parametros + 0x38)?;
    let texto: usize = lee(h, parametros + 0x40)?;
    let mut buf = vec![0u16; largo as usize / 2];
    ReadProcessMemory(h, texto as *const c_void, buf.as_mut_ptr() as *mut c_void, buf.len() * 2, None).ok()?;
    Some(String::from_utf16_lossy(&buf).trim_end_matches('\\').to_string())
}

/// Variables de entorno con las que se lanzó. Hacen falta para volver a encenderlo igual; no salen
/// nunca hacia la interfaz.
pub fn entorno(pid: u32) -> Option<Vec<(String, String)>> {
    unsafe {
        let h = Asa(OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid).ok()?);
        let mut b = PROCESS_BASIC_INFORMATION::default();
        let mut n = 0u32;
        let tam = std::mem::size_of::<PROCESS_BASIC_INFORMATION>() as u32;
        let r = NtQueryInformationProcess(h.0, PROCESSINFOCLASS(0), &mut b as *mut _ as *mut c_void, tam, &mut n);
        if r.is_err() || b.PebBaseAddress.is_null() {
            return None;
        }
        let parametros: usize = lee(h.0, b.PebBaseAddress as usize + 0x20)?;
        let donde: usize = lee(h.0, parametros + 0x80)?;
        let bytes: usize = lee(h.0, parametros + 0x3F0)?;
        if bytes == 0 || bytes > 1024 * 1024 {
            return None;
        }
        let mut buf = vec![0u16; bytes / 2];
        ReadProcessMemory(h.0, donde as *const c_void, buf.as_mut_ptr() as *mut c_void, buf.len() * 2, None).ok()?;
        Some(parte_entorno(&buf))
    }
}

fn parte_entorno(buf: &[u16]) -> Vec<(String, String)> {
    buf.split(|c| *c == 0)
        .take_while(|v| !v.is_empty())
        .filter_map(|v| {
            let t = String::from_utf16_lossy(v);
            // Las que empiezan por «=» son apuntes internos de cmd.
            let i = t.find('=').filter(|i| *i > 0)?;
            Some((t[..i].to_string(), t[i + 1..].to_string()))
        })
        .collect()
}

/// PID → nombre de cada servicio de Windows en marcha.
fn servicios() -> HashMap<u32, String> {
    let mut lista = HashMap::new();
    unsafe {
        let Ok(gestor) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE) else {
            return lista;
        };
        // u64 para que las estructuras queden alineadas.
        let mut buf = vec![0u64; 32 * 1024];
        let (mut faltan, mut cuantos, mut sigue) = (0u32, 0u32, 0u32);
        loop {
            let bytes = std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8);
            let r = EnumServicesStatusExW(
                gestor, SC_ENUM_PROCESS_INFO, SERVICE_WIN32, SERVICE_ACTIVE, Some(bytes),
                &mut faltan, &mut cuantos, Some(&mut sigue), PCWSTR::null(),
            );
            let base = buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW;
            for i in 0..cuantos as usize {
                let s = &*base.add(i);
                lista.insert(s.ServiceStatusProcess.dwProcessId, s.lpServiceName.to_string().unwrap_or_default());
            }
            if r.is_ok() || sigue == 0 || cuantos == 0 {
                break;
            }
        }
        let _ = CloseServiceHandle(gestor);
    }
    lista
}

pub fn azar() -> String {
    let mut b = [0u8; 24];
    unsafe {
        let r = BCryptGenRandom(BCRYPT_ALG_HANDLE::default(), &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG);
        assert!(r.is_ok(), "Windows no da números aleatorios");
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Cifra (o descifra) con la clave de Windows de este usuario: otra cuenta no puede leerlo.
pub fn cifra(datos: &[u8], cifrar: bool) -> Option<Vec<u8>> {
    unsafe {
        let entra = CRYPT_INTEGER_BLOB { cbData: datos.len() as u32, pbData: datos.as_ptr() as *mut u8 };
        let mut sale = CRYPT_INTEGER_BLOB::default();
        const SIN_VENTANAS: u32 = 1;
        if cifrar {
            CryptProtectData(&entra, PCWSTR::null(), None, None, None, SIN_VENTANAS, &mut sale).ok()?;
        } else {
            CryptUnprotectData(&entra, None, None, None, None, SIN_VENTANAS, &mut sale).ok()?;
        }
        let v = std::slice::from_raw_parts(sale.pbData, sale.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(sale.pbData as *mut c_void));
        Some(v)
    }
}

/// Manda Ctrl+C a la consola de `pid`. Debe llamarse desde un proceso aparte, porque hay que cambiar
/// de consola. Si en ella hay alguien que no esté en `permitidos`, no hace nada: también lo recibiría.
pub fn ctrl_c(pid: u32, permitidos: &[u32]) -> bool {
    unsafe {
        let _ = FreeConsole();
        if AttachConsole(pid).is_err() {
            return false;
        }
        let mut lista = [0u32; 256];
        let n = GetConsoleProcessList(&mut lista) as usize;
        let yo = std::process::id();
        if n == 0 || n > lista.len() || lista[..n].iter().any(|p| *p != yo && !permitidos.contains(p)) {
            return false;
        }
        let _ = SetConsoleCtrlHandler(None, true);
        let ok = GenerateConsoleCtrlEvent(0, 0).is_ok();
        std::thread::sleep(std::time::Duration::from_millis(200));
        ok
    }
}

/// Cierra a la fuerza, solo si sigue siendo el mismo proceso que se miró.
pub fn mata(pid: u32, desde: Option<u64>) -> bool {
    if desde.is_none() || arranque(pid) != desde {
        return false;
    }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) else { return false };
        let h = Asa(h);
        TerminateProcess(h.0, 1).is_ok()
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn parte_las_variables() {
        let b: Vec<u16> = "=C:=C:\\x\0PORT=80\0URL=a=b\0\0basura=1\0".encode_utf16().collect();
        assert_eq!(parte_entorno(&b), [("PORT".into(), "80".into()), ("URL".into(), "a=b".into())]);
    }

    #[test]
    fn cifra_y_descifra() {
        let c = cifra(b"clave secreta", true).unwrap();
        assert!(!c.windows(5).any(|v| v == b"clave"));
        assert_eq!(cifra(&c, false).unwrap(), b"clave secreta");
    }

    #[test]
    fn no_mata_un_pid_reciclado() {
        assert!(!mata(std::process::id(), Some(1)));
        assert!(!mata(std::process::id(), None));
    }

    #[test]
    fn lee_su_propio_entorno() {
        std::env::set_var("CUADRO_PRUEBA", "si");
        let e = entorno(std::process::id()).unwrap();
        assert!(e.contains(&("CUADRO_PRUEBA".into(), "si".into())));
    }
}
