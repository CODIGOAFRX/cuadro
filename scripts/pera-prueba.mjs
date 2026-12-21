// Arranca o para PERA para probar el mapa: node scripts/pera-prueba.mjs arranca|para
// Mismos puertos y variables que PERA/scripts/start-local.ps1, pero admite espacios en la ruta
// (ese script pasa el JAR sin comillas) y limita la memoria de cada servicio.
// Necesita los JAR: mvn -f PERA/backend/pom.xml package -DskipTests
import { spawn, execFileSync, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, openSync, readFileSync, writeFileSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";

const pera = resolve(import.meta.dirname, "../../PERA");
const aqui = resolve(import.meta.dirname, "../.prueba");
const runtime = join(pera, ".runtime"), datos = join(runtime, "postgres");
const pg = (n) => join(process.env.PG_BIN ?? "C:/Program Files/PostgreSQL/18/bin", `${n}.exe`);
const pids = join(aqui, "pids.json");
const servicios = [["identity", 8081], ["master-data", 8082], ["sales", 8083], ["finance", 8084], ["operations", 8085], ["activity", 8086], ["licensing", 8087]];

if (process.argv[2] === "para") {
  if (existsSync(pids)) {
    for (const pid of JSON.parse(readFileSync(pids))) spawnSync("taskkill", ["/PID", String(pid), "/T", "/F"]);
    rmSync(pids);
  }
  spawnSync(pg("pg_ctl"), ["stop", "-D", datos, "-m", "fast", "-w"], { stdio: "inherit" });
  process.exit();
}
if (process.argv[2] !== "arranca") throw new Error("Usa: arranca | para");
if (existsSync(pids)) throw new Error("Ya hay una prueba en marcha: ejecuta antes «para».");

mkdirSync(runtime, { recursive: true });
mkdirSync(aqui, { recursive: true });
if (!existsSync(join(datos, "PG_VERSION")))
  execFileSync(pg("initdb"), ["-D", datos, "-U", "pera", "--auth=trust", "--encoding=UTF8", "--locale=C"], { stdio: "ignore" });
if (spawnSync(pg("pg_ctl"), ["status", "-D", datos]).status !== 0)
  execFileSync(pg("pg_ctl"), ["start", "-D", datos, "-l", join(runtime, "postgres.log"), "-o", "-p 15432 -h localhost", "-w"], { stdio: "ignore" });
const psql = ["-h", "localhost", "-p", "15432", "-U", "pera"];
for (const [s] of servicios) {
  const db = `pera_${s.replace("-", "_")}`;
  const hay = execFileSync(pg("psql"), [...psql, "-d", "postgres", "-tAc", `SELECT 1 FROM pg_database WHERE datname='${db}'`]).toString().trim();
  if (hay !== "1") execFileSync(pg("createdb"), [...psql, db]);
}

const env = {
  ...process.env,
  PERA_JWT_SECRET: randomBytes(48).toString("base64"),
  PERA_INTERNAL_SERVICE_KEY: randomBytes(48).toString("base64"),
  PERA_MAIL_ENCRYPTION_KEY: randomBytes(32).toString("base64"),
  PERA_LICENSE_HASH_PEPPER: randomBytes(48).toString("base64"),
  PERA_BOOTSTRAP_ADMIN_PASSWORD: "ChangeMe123!",
  PERA_DEMO_ENABLED: "true",
  PERA_LICENSE_ENFORCEMENT_ENABLED: "false",
  PERA_VERIFACTU_DEVELOPER_TAX_ID: "89890001K",
  PERA_VERIFACTU_DEVELOPER_NAME: "PERA ERP (desarrollo)",
  PERA_VERIFACTU_INSTALLATION_NUMBER: "PERA-LOCAL-DEV",
  PERA_COMPANY_LOGO_STORAGE_ROOT: join(runtime, "company-logos"),
  PERA_SHIPMENT_DOCUMENT_STORAGE_ROOT: join(runtime, "shipment-documents"),
  DB_USER: "pera",
  DB_PASSWORD: "pera_dev_password",
};
for (const [s, p] of servicios) env[`${s.replace("-", "_").toUpperCase()}_SERVICE_URL`] = `http://localhost:${p}`;

const vivos = [];
function lanza(nombre, programa, args, cwd, extra = {}) {
  const log = openSync(join(aqui, `${nombre}.log`), "w");
  const h = spawn(programa, args, { cwd, env: { ...env, ...extra }, detached: true, windowsHide: true, stdio: ["ignore", log, log] });
  h.unref();
  vivos.push(h.pid);
  writeFileSync(pids, JSON.stringify(vivos));
  console.log(`${nombre}: PID ${h.pid}`);
}
// Java abre un socket Unix en la carpeta temporal, y en AppData falla si se lanza desde una app empaquetada.
const java = (modulo) => [`-Djdk.net.unixdomain.tmpdir=${aqui}`, "-Xmx256m", "-XX:+UseSerialGC", "-XX:TieredStopAtLevel=1", "-jar", join(pera, "backend", modulo, "target", `${modulo}-0.1.0-SNAPSHOT.jar`)];
for (const [s, p] of servicios)
  lanza(s, "java", java(`${s}-service`), pera, { SERVER_PORT: String(p), DB_URL: `jdbc:postgresql://localhost:15432/pera_${s.replace("-", "_")}` });
lanza("gateway", "java", java("api-gateway"), pera, { SERVER_PORT: "8080" });
lanza("frontend", process.execPath, [join(pera, "frontend/node_modules/vite/bin/vite.js"), "--host", "127.0.0.1", "--port", "5173"], join(pera, "frontend"));

const urls = [8080, ...servicios.map((s) => s[1])].map((p) => `http://localhost:${p}/actuator/health`).concat("http://127.0.0.1:5173");
const fin = Date.now() + 180_000;
let faltan = urls;
while (faltan.length && Date.now() < fin) {
  const ok = await Promise.all(faltan.map((u) => fetch(u, { signal: AbortSignal.timeout(3000) }).then((r) => r.ok, () => false)));
  faltan = faltan.filter((_, i) => !ok[i]);
  if (faltan.length) await new Promise((r) => setTimeout(r, 1500));
}
console.log(faltan.length ? `Sin respuesta: ${faltan.join(", ")}` : "PERA está lista.");
process.exitCode = faltan.length ? 1 : 0;
