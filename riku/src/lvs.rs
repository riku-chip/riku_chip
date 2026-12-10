//! LVS: el layout contra el esquemático, en una versión (ver `docs/lvs.md`).
//!
//! 1. La versión en el disco: el working tree, o los archivos de un commit en
//!    una carpeta temporal (Xschem y Netgen leen del disco).
//! 2. La netlist del esquemático con el netlister de `xschem-viewer-rust`
//!    (`spice::netlist`, modo LVS), con los símbolos del PDK y del proyecto
//!    de esa misma versión: no hace falta Xschem.
//! 3. La del layout con `riku_mod_layout::nets::layout_spice`, sin
//!    herramientas externas.
//! 4. Netgen con el `setup.tcl` de ese PDK; su `comp.json` se lee en un
//!    [`Report`].
//!
//! Qué esquemático va con qué layout: `[[lvs]]` en `.riku.toml` o, si no hay,
//! los de igual nombre (`ota-5t.sch` ↔ `ota-5t.gds`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::i18n::tr;
use crate::modules::xschem_pdk::{symbol_source_for, PdkSource};

pub const SCHEMA: &str = "riku-lvs/v1";

/// Un esquemático y su layout (rutas relativas a la raíz de la versión).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pair {
    pub schematic: String,
    pub layout: String,
    /// Celda del layout; `None`: la top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell: Option<String>,
}

pub mod annotate;
pub mod cache;
pub mod manual;
pub use cache::{Cache, CommitVersion, DiskVersion, RecordingFiles, Version};

// Los tipos que también ven `log --lvs` y `status --lvs` (sin estas features).
pub use crate::core::analysis::lvs_types::{Delta, Discrepancy, LvsState, Side, Transition, Verdict};

/// Lo mismo visto del lado del layout y del esquemático.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sides<T> {
    pub layout: T,
    pub schematic: T,
}

/// Un dispositivo emparejado con un parámetro distinto.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropertyError {
    pub model: String,
    /// Nombres de instancia (`M1` en el esquemático, `19` en el layout).
    pub layout: String,
    pub schematic: String,
    pub values: Vec<PropertyValue>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropertyValue {
    pub name: String,
    pub layout: String,
    pub schematic: String,
}

/// Lo que dijo Netgen, sin los datos del par.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    pub result: Verdict,
    /// Las últimas líneas de Netgen ("Final result: …").
    pub summary: Vec<String>,
    pub devices: Sides<BTreeMap<String, u64>>,
    pub nets: Sides<u64>,
    pub pins: Sides<Vec<String>>,
    /// Grupos de redes que no se pudieron emparejar.
    pub unmatched_nets: Vec<Sides<Vec<String>>>,
    /// Grupos de dispositivos que no se pudieron emparejar.
    pub unmatched_devices: Vec<Sides<Vec<String>>>,
    pub properties: Vec<PropertyError>,
}

impl Comparison {
    /// Lo que no coincide, cada cosa con su identidad (ver [`Discrepancy::key`]):
    /// cada parámetro distinto, cada grupo de redes o dispositivos sin pareja
    /// y cada pin de un solo lado.
    pub fn discrepancies(&self) -> Vec<Discrepancy> {
        let mut out: Vec<Discrepancy> = self
            .properties
            .iter()
            .flat_map(|p| {
                p.values.iter().filter(|v| v.layout != v.schematic).map(|v| Discrepancy::Property {
                    instance: p.schematic.clone(),
                    layout_instance: p.layout.clone(),
                    model: p.model.clone(),
                    param: v.name.clone(),
                    schematic: v.schematic.clone(),
                    layout: v.layout.clone(),
                })
            })
            .collect();
        let group = |g: &Sides<Vec<String>>| (g.schematic.clone(), g.layout.clone());
        out.extend(self.unmatched_nets.iter().map(group).map(|(schematic, layout)| Discrepancy::Nets { schematic, layout }));
        out.extend(
            self.unmatched_devices.iter().map(group).map(|(schematic, layout)| Discrepancy::Devices { schematic, layout }),
        );
        let only = |a: &[String], b: &[String], side: Side| -> Vec<Discrepancy> {
            a.iter()
                .filter(|p| !p.starts_with('(') && !b.contains(p))
                .map(|p| Discrepancy::Pin { name: p.clone(), only_in: side })
                .collect()
        };
        out.extend(only(&self.pins.schematic, &self.pins.layout, Side::Schematic));
        out.extend(only(&self.pins.layout, &self.pins.schematic, Side::Layout));
        out
    }
}

/// El LVS de un par en una versión.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    #[serde(flatten)]
    pub pair: Pair,
    /// La celda comparada del layout.
    pub layout_cell: String,
    pub pdk: String,
    #[serde(flatten)]
    pub comparison: Comparison,
    pub warnings: Vec<String>,
    /// Dónde está en el esquemático cada net y dispositivo de su netlist
    /// (para ir de lo que dice Netgen al dibujo). No va en el JSON.
    #[serde(skip)]
    pub places: xschem_viewer::spice::Places,
}

// ─── Herramientas ────────────────────────────────────────────────────────────

/// `netgen`: en el `PATH` o en `/foss/tools/bin` (iic-osic-tools). Es la
/// única herramienta externa del LVS.
pub struct Tools {
    pub netgen: PathBuf,
}

pub fn tools() -> Result<Tools, String> {
    Ok(Tools { netgen: find_tool("netgen").ok_or_else(|| tr!("lvs.no_tool", tool = "netgen"))? })
}

/// Dónde está una herramienta: en el `PATH` o en `/foss/tools/bin`.
pub fn find_tool(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .chain([PathBuf::from("/foss/tools/bin")])
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

// ─── Versión en el disco ─────────────────────────────────────────────────────

/// Una carpeta temporal que se borra al soltarla.
struct TempDir(PathBuf);

impl TempDir {
    fn new(what: &str) -> Result<Self, String> {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("riku-{what}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Los archivos de una versión en el disco.
pub struct Tree {
    pub root: PathBuf,
    _temp: Option<TempDir>,
}

impl Tree {
    /// El working tree (o cualquier carpeta).
    pub fn disk(root: &Path) -> Self {
        Self { root: root.to_path_buf(), _temp: None }
    }

    /// Los archivos de `rev` en una carpeta temporal. Los de más de
    /// [`LARGE_BLOB_THRESHOLD`](crate::core::domain::git_types::LARGE_BLOB_THRESHOLD)
    /// se saltean (no son esquemáticos ni layouts que se puedan comparar).
    pub fn commit(repo: &Path, rev: &str) -> Result<Self, String> {
        let r = git2::Repository::discover(repo).map_err(|e| e.message().to_string())?;
        let tree =
            r.revparse_single(rev).and_then(|o| o.peel_to_tree()).map_err(|_| tr!("git.commit_not_found", commit = rev))?;
        let temp = TempDir::new("lvs-tree")?;
        let limit = crate::core::domain::git_types::LARGE_BLOB_THRESHOLD;
        let mut failed = None;
        tree.walk(git2::TreeWalkMode::PreOrder, |dir, entry| {
            if entry.kind() != Some(git2::ObjectType::Blob) {
                return git2::TreeWalkResult::Ok;
            }
            let Ok(blob) = r.find_blob(entry.id()) else { return git2::TreeWalkResult::Ok };
            if blob.size() > limit {
                return git2::TreeWalkResult::Ok;
            }
            // Un árbol armado a mano puede traer `..`, rutas absolutas o
            // `\`: nada de eso puede escribir fuera de la carpeta temporal.
            let Ok(name) = entry.name() else { return git2::TreeWalkResult::Ok };
            let rel = Path::new(dir).join(name);
            if !is_safe_relative(&rel) {
                failed = Some(tr!("lvs.unsafe_path", path = rel.display().to_string()));
                return git2::TreeWalkResult::Abort;
            }
            let path = temp.0.join(rel);
            let written =
                path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&path, blob.content()));
            if let Err(e) = written {
                failed = Some(format!("{}: {e}", path.display()));
                return git2::TreeWalkResult::Abort;
            }
            git2::TreeWalkResult::Ok
        })
        .map_err(|e| e.message().to_string())?;
        if let Some(e) = failed {
            return Err(e);
        }
        Ok(Self { root: temp.0.clone(), _temp: Some(temp) })
    }
}

/// `rel` solo tiene componentes normales (ni `..`, ni `.`, ni raíz o
/// prefijo de unidad) y ningún `\` ni `:` en sus nombres, que en Windows
/// separan carpetas o nombran unidades y flujos.
fn is_safe_relative(rel: &Path) -> bool {
    let normal = |c: std::path::Component<'_>| match c {
        std::path::Component::Normal(name) => name.to_str().is_some_and(|n| !n.is_empty() && !n.contains(['\\', ':'])),
        _ => false,
    };
    rel.components().next().is_some() && rel.components().all(normal)
}

// ─── Pares ───────────────────────────────────────────────────────────────────

/// Los pares a comparar en `root`: los de `.riku.toml` o, si no hay, cada
/// esquemático de Xschem con el layout de igual nombre (`.gds`, `.oas` o
/// `.mag`, en ese orden si hay más de uno).
pub fn pairs(root: &Path, configured: &[Pair]) -> Vec<Pair> {
    pairs_checked(root, configured).0
}

/// Como [`pairs`], con un aviso por cada esquemático cuyo nombre coincide
/// con varios layouts (`amp.gds` y `amp.mag`): se elige uno, y conviene
/// fijarlo en `.riku.toml`.
pub fn pairs_checked(root: &Path, configured: &[Pair]) -> (Vec<Pair>, Vec<String>) {
    if !configured.is_empty() {
        return (configured.to_vec(), Vec::new());
    }
    let mut sch: Vec<String> = Vec::new();
    let mut layouts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    walk(root, root, &mut |rel| {
        let p = Path::new(rel);
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        match p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
            Some("sch") => sch.push(rel.to_string()),
            Some("gds" | "oas" | "mag") => layouts.entry(stem).or_default().push(rel.to_string()),
            _ => {}
        }
    });
    let rank = |p: &str| ["gds", "oas", "mag"].iter().position(|e| p.to_ascii_lowercase().ends_with(e)).unwrap_or(9);
    sch.sort();
    let (mut out, mut warnings) = (Vec::new(), Vec::new());
    for s in sch.into_iter().filter(|s| std::fs::read(root.join(s)).is_ok_and(|b| crate::modules::xschem::is_xschem(&b))) {
        let Some(stem) = Path::new(&s).file_stem().map(|x| x.to_string_lossy().to_string()) else { continue };
        let Some(candidates) = layouts.get(&stem) else { continue };
        let Some(layout) = candidates.iter().min_by_key(|l| (rank(l), (*l).clone())).cloned() else { continue };
        if candidates.len() > 1 {
            let others: Vec<&str> = candidates.iter().filter(|c| **c != layout).map(String::as_str).collect();
            warnings.push(tr!("lvs.ambiguous", schematic = s, layout = layout, others = others.join(", ")));
        }
        out.push(Pair { schematic: s, layout, cell: None });
    }
    (out, warnings)
}

/// El par al que pertenece `file` (su esquemático o su layout) y la raíz del
/// proyecto (la del repositorio, o su carpeta si no hay): los de
/// `.riku.toml` o, si no hay, por nombre.
pub fn pair_for(file: &Path) -> Option<(PathBuf, Pair)> {
    let dir = file.parent()?;
    let root = git2::Repository::discover(dir)
        .ok()
        .and_then(|r| r.workdir().map(Path::to_path_buf))
        .unwrap_or_else(|| dir.to_path_buf());
    let configured: Vec<Pair> = crate::core::config::load(Some(&root))
        .map(|c| c.lvs.into_iter().map(|c| Pair { schematic: c.schematic, layout: c.layout, cell: c.cell }).collect())
        .unwrap_or_default();
    let target = std::fs::canonicalize(file).ok()?;
    let same = |rel: &str| std::fs::canonicalize(root.join(rel)).is_ok_and(|p| p == target);
    pairs(&root, &configured).into_iter().find(|p| same(&p.schematic) || same(&p.layout)).map(|p| (root, p))
}

/// Archivos bajo `dir` (sin carpetas ocultas ni `target`), relativos a `root`.
fn walk(root: &Path, dir: &Path, f: &mut dyn FnMut(&str)) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name == "target" {
            continue;
        }
        if path.is_dir() {
            walk(root, &path, f);
        } else if let Ok(rel) = path.strip_prefix(root) {
            f(&rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

// ─── Correr ──────────────────────────────────────────────────────────────────

/// El PDK de los dispositivos del esquemático y su carpeta: el que tiene sus
/// símbolos (si el activo, `$PDK`, no los tiene, el que sí).
fn pdk_of(schematic: &str) -> Result<(String, PathBuf), String> {
    // `…/<pdk>/libs.tech/xschem` → (`<pdk>`, `…/<pdk>`).
    let dir = |xschem: &Path| {
        let pdk = xschem.parent()?.parent()?;
        Some((pdk.file_name()?.to_string_lossy().to_string(), pdk.to_path_buf()))
    };
    match symbol_source_for(schematic) {
        PdkSource::Env { path, extra } => match extra.first() {
            Some((_, p)) => dir(p),
            None => dir(&path),
        },
        PdkSource::Detected(found) => found.first().and_then(|(_, p)| dir(p)),
        PdkSource::Missing(reason) => return Err(tr!("lvs.no_pdk", reason = reason)),
    }
    .ok_or_else(|| tr!("lvs.no_pdk", reason = "?"))
}

/// El LVS de `pair` en `tree`.
pub fn run(tree: &Tree, pair: &Pair, tools: &Tools) -> Result<Report, String> {
    run_recorded(tree, pair, tools).0
}

/// [`run`] y todo lo que leyó del proyecto (para la caché, ver [`cache`]).
pub fn run_recorded(tree: &Tree, pair: &Pair, tools: &Tools) -> (Result<Report, String>, cache::Deps) {
    let rec = std::sync::Arc::new(RecordingFiles::new(std::sync::Arc::new(viewer_core::DiskFiles::new(tree.root.clone()))));
    let result = run_with(tree, pair, tools, rec.clone());
    (result, rec.deps())
}

/// La netlist del esquemático de un par, la que se compara con el layout.
pub struct SchematicNetlist {
    /// El PDK de sus dispositivos y su carpeta.
    pub pdk: String,
    pub pdk_dir: PathBuf,
    pub netlist: xschem_viewer::spice::Spice,
    /// El nombre del `.subckt` de arriba (el del archivo).
    pub stem: String,
}

/// [`SchematicNetlist`] de `pair`, con los archivos de `files` (una versión
/// del proyecto): el netlister propio en modo LVS, con su `.subckt`.
pub fn schematic_netlist(pair: &Pair, files: std::sync::Arc<dyn viewer_core::FileSource>) -> Result<SchematicNetlist, String> {
    let text = files
        .read(&pair.schematic)
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or_else(|| format!("{}: {}", pair.schematic, tr!("lvs.cannot_read")))?;
    let (pdk, pdk_dir) = pdk_of(&text)?;

    // Los símbolos y sub-esquemáticos del proyecto salen de esta misma
    // versión (de `files`); los del PDK, de donde los busca el visor.
    let stem = Path::new(&pair.schematic).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let (mut opts, _) = crate::modules::xschem::render_options_for(&text);
    let (from, symbols) = (pair.schematic.clone(), files.clone());
    opts = opts.with_symbol_lookup(std::sync::Arc::new(move |sym: &str| {
        let found = crate::modules::xschem_hier::find(sym, &from, symbols.as_ref(), false)?;
        symbols.read(&found).and_then(|b| String::from_utf8(b).ok())
    }));
    let lookup = |reference: &str, parent: &str| {
        let found = crate::modules::xschem_hier::find(reference, parent, files.as_ref(), true)?;
        Some((found.clone(), String::from_utf8(files.read(&found)?).ok()?))
    };
    // Las variables de los bloques de código (`.include $::SKYWATER_MODELS/…`),
    // del `xschemrc` del PDK. `PDK_ROOT` y `PDK`, los que fija `sak-pdk`; si
    // el esquemático es de otro PDK (o no hay entorno), los de la carpeta
    // del PDK de sus símbolos.
    let rc = std::fs::read_to_string(pdk_dir.join("libs.tech/xschem/xschemrc")).unwrap_or_default();
    let active = std::env::var("PDK").is_ok_and(|p| p == pdk);
    let root = std::env::var("PDK_ROOT")
        .ok()
        .filter(|_| active)
        .unwrap_or_else(|| pdk_dir.parent().map(|p| p.display().to_string()).unwrap_or_default());
    let pdk_name = pdk.clone();
    let env = move |n: &str| match n.trim_start_matches("env(").trim_end_matches(')') {
        "PDK_ROOT" => Some(root.clone()),
        "PDK" => Some(pdk_name.clone()),
        other => std::env::var(other).ok(),
    };
    let vars = xschem_viewer::tcleval::rc_vars(&rc, &env);
    let lvs_mode = xschem_viewer::spice::SpiceOptions {
        lvs: true,
        top_subckt: true,
        vars: Some(std::sync::Arc::new(move |n: &str| vars.get(n).cloned().or_else(|| env(n)))),
    };
    let netlist = xschem_viewer::spice::netlist(&text, &pair.schematic, &stem, &opts, lvs_mode, &lookup)?;
    Ok(SchematicNetlist { pdk, pdk_dir, netlist, stem })
}

fn run_with(_tree: &Tree, pair: &Pair, tools: &Tools, rec: std::sync::Arc<RecordingFiles>) -> Result<Report, String> {
    use viewer_core::FileSource as _;
    let work = TempDir::new("lvs")?;
    let mut warnings = Vec::new();

    // Esquemático: el netlister propio (ver [`schematic_netlist`]).
    let files: std::sync::Arc<dyn viewer_core::FileSource> = rec.clone();
    let SchematicNetlist { pdk, pdk_dir, netlist, stem } = schematic_netlist(pair, files)?;
    warnings.extend(netlist.warnings.iter().map(|w| tr!("lvs.missing_symbol", line = w)));
    std::fs::write(work.0.join("schematic.spice"), &netlist.text).map_err(|e| e.to_string())?;

    // Layout: la netlist que extrae riku. SKY130 usa `.option scale=1e-6`:
    // W y L sin sufijo, como su netlist de Xschem.
    let bytes = rec.read(&pair.layout).ok_or_else(|| format!("{}: {}", pair.layout, tr!("lvs.cannot_read")))?;
    let unit = if pdk.starts_with("sky130") { "" } else { "u" };
    let layout = riku_mod_layout::nets::layout_spice(&bytes, &pair.layout, Some(rec.as_ref()), pair.cell.as_deref(), unit)?;
    warnings.extend(layout.warnings.iter().cloned());
    std::fs::write(work.0.join("layout.spice"), &layout.spice).map_err(|e| e.to_string())?;

    // Netgen con el setup del PDK: el layout es el circuito 1.
    let setup = pdk_dir.join(format!("libs.tech/netgen/{pdk}_setup.tcl"));
    if !setup.is_file() {
        return Err(tr!("lvs.no_setup", path = setup.display()));
    }
    for cell in [&layout.cell, &stem] {
        if !is_spice_name(cell) {
            return Err(tr!("lvs.bad_cell_name", cell = cell));
        }
    }
    let netgen_arg = |file: &str, cell: &str| format!("{file} {}", tcl_list_element(cell));
    let out = Command::new(&tools.netgen)
        .args(["-batch", "lvs", &netgen_arg("layout.spice", &layout.cell), &netgen_arg("schematic.spice", &stem)])
        .arg(&setup)
        .args(["comp.out", "-json"])
        .current_dir(&work.0)
        .output()
        .map_err(|e| tr!("lvs.tool_failed", tool = "netgen", error = e))?;
    // `RIKU_LVS_KEEP=<carpeta>`: las netlists y el reporte de Netgen, para
    // revisarlos a mano.
    if let Some(keep) = std::env::var_os("RIKU_LVS_KEEP").map(PathBuf::from) {
        let _ = std::fs::create_dir_all(&keep);
        for f in ["schematic.spice", "layout.spice", "comp.out", "comp.json"] {
            let _ = std::fs::copy(work.0.join(f), keep.join(f));
        }
    }
    let (json, text) = (std::fs::read_to_string(work.0.join("comp.json")), std::fs::read_to_string(work.0.join("comp.out")));
    let comparison = match (json, text) {
        (Ok(json), Ok(text)) => parse_netgen(&json, &text)?,
        // Sin JSON (p. ej. las celdas de arriba no se pudieron emparejar):
        // el veredicto del texto, que es "no coinciden".
        (Err(_), Ok(text)) if text.contains("Final result") => from_text(&text),
        _ => return Err(tr!("lvs.tool_failed", tool = "netgen", error = tail(&out.stdout))),
    };
    Ok(Report { pair: pair.clone(), layout_cell: layout.cell, pdk, comparison, warnings, places: netlist.places })
}

/// Las últimas líneas de la salida de una herramienta, para un error.
fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(6)..].join(" | ")
}

// ─── Historial ───────────────────────────────────────────────────────────────

/// Cómo quedó el LVS de un par en un commit.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StepResult {
    /// El esquemático o el layout no están en ese commit.
    Missing,
    Error {
        error: String,
    },
    Done {
        #[serde(flatten)]
        report: Box<Report>,
        /// El par no cambió desde otro commit ya comparado: su resultado.
        reused: bool,
    },
}

impl StepResult {
    pub fn verdict(&self) -> Option<Verdict> {
        match self {
            StepResult::Done { report, .. } => Some(report.comparison.result),
            _ => None,
        }
    }
}

/// Un commit del historial.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Step {
    pub commit: String,
    pub summary: String,
    pub author: String,
    pub time: i64,
    #[serde(flatten)]
    pub result: StepResult,
    /// Respecto del commit anterior (más viejo) con resultado: ver
    /// [`Transition`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transition: Option<Transition>,
    /// Qué apareció, se arregló o cambió respecto de ese mismo commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta: Option<Delta>,
}

/// Qué pasó en cada commit (del más nuevo al más viejo) respecto del
/// anterior con resultado: dónde dejó de coincidir o volvió a coincidir, y
/// qué discrepancias aparecieron, se arreglaron o cambiaron. Los commits sin
/// resultado (sin el par, o con error) no cortan la comparación.
pub fn mark_transitions(steps: &mut [Step]) {
    for i in 0..steps.len() {
        let before = steps[i + 1..].iter().find_map(|s| match &s.result {
            StepResult::Done { report, .. } => Some(report.comparison.clone()),
            _ => None,
        });
        let (transition, delta) = match (&before, &steps[i].result) {
            (Some(b), StepResult::Done { report, .. }) => {
                let now = &report.comparison;
                (
                    Transition::between(b.result, now.result),
                    Some(Delta::between_results((b.result, &b.discrepancies()), (now.result, &now.discrepancies()))),
                )
            }
            _ => (None, None),
        };
        steps[i].transition = transition;
        steps[i].delta = delta.filter(|d| !d.is_empty());
    }
}

/// El LVS de `pair` en la versión `v`: de la caché si nada de lo que lo
/// determina cambió (ver [`cache`]); si no, se corre en `materialize()` (la
/// versión escrita en el disco) y se guarda. Es el único camino a un
/// resultado para `--log`, `log --lvs` y `status --lvs`.
pub fn result_at(
    v: &dyn Version,
    materialize: &dyn Fn() -> Result<Tree, String>,
    pair: &Pair,
    tools: &Tools,
    cache: &mut Cache,
) -> StepResult {
    let Some(schematic) = v.read(&pair.schematic) else { return StepResult::Missing };
    if v.blob_id(&pair.layout).is_none() {
        return StepResult::Missing;
    }
    let env = cache::env_print(&String::from_utf8_lossy(&schematic), tools);
    let cached = env.as_deref().and_then(|e| cache.lookup(pair, e, v));
    let (result, reused) = match cached {
        Some(r) => (r, true),
        None => {
            cache.runs += 1;
            let (result, deps) = match materialize() {
                Ok(tree) => run_recorded(&tree, pair, tools),
                Err(e) => (Err(e), cache::Deps::new()),
            };
            if let Some(e) = &env {
                cache.store(pair, e, deps, &result);
            }
            (result, false)
        }
    };
    match result {
        Ok(report) => StepResult::Done { report: Box::new(report), reused },
        Err(error) => StepResult::Error { error },
    }
}

/// El LVS de cada par en los últimos `limit` commits desde `from` (por el
/// primer padre, del más nuevo al más viejo). Lo que ya se calculó (en este
/// historial o en otra corrida) sale de la caché.
pub fn history(
    repo_path: &Path,
    from: &str,
    limit: usize,
    pairs: &[Pair],
    tools: &Tools,
    cache: &mut Cache,
) -> Result<Vec<(Pair, Vec<Step>)>, String> {
    let repo = git2::Repository::discover(repo_path).map_err(|e| e.message().to_string())?;
    let start =
        repo.revparse_single(from).and_then(|o| o.peel_to_commit()).map_err(|_| tr!("git.commit_not_found", commit = from))?;
    let mut commits = vec![start];
    while commits.len() < limit {
        let Ok(parent) = commits[commits.len() - 1].parent(0) else { break };
        commits.push(parent);
    }

    let mut out = Vec::new();
    for pair in pairs {
        let mut steps = Vec::new();
        for c in &commits {
            let id = c.id().to_string();
            let result = match c.tree() {
                Ok(tree) => {
                    let v = CommitVersion { repo: &repo, tree };
                    result_at(&v, &|| Tree::commit(repo_path, &id), pair, tools, cache)
                }
                Err(e) => StepResult::Error { error: e.message().to_string() },
            };
            steps.push(Step {
                commit: id[..7.min(id.len())].to_string(),
                summary: String::from_utf8_lossy(c.summary_bytes().unwrap_or_default()).into_owned(),
                author: String::from_utf8_lossy(c.author().name_bytes()).into_owned(),
                time: c.time().seconds(),
                result,
                transition: None,
                delta: None,
            });
        }
        mark_transitions(&mut steps);
        out.push((pair.clone(), steps));
    }
    Ok(out)
}

// ─── Netgen ──────────────────────────────────────────────────────────────────

/// Un nombre que cabe en una netlist SPICE como un solo token: no vacío y
/// sin espacios ni caracteres de control (`.subckt mi amp …` sería la celda
/// `mi` con un puerto `amp`).
fn is_spice_name(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// `name` como un elemento de lista Tcl: Netgen lee `"archivo celda"` con
/// `lindex`, y una llave suelta o un `\` romperían la lista. Con cada
/// carácter especial precedido de `\`, `lindex` devuelve el nombre tal cual.
fn tcl_list_element(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '{' | '}' | '[' | ']' | '$' | '"' | '\\' | ';' | '#') || c.is_whitespace() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Lee el `comp.json` de Netgen (circuito 1: el layout; 2: el esquemático) y
/// el veredicto de su `comp.out`.
pub fn parse_netgen(json: &str, out: &str) -> Result<Comparison, String> {
    let all: Value = serde_json::from_str(json).map_err(|e| tr!("lvs.bad_json", error = e))?;
    // Una entrada por celda comparada; la última es la de arriba.
    let top = all.as_array().and_then(|a| a.last()).ok_or_else(|| tr!("lvs.bad_json", error = "[]"))?;
    let side = |v: &Value, i: usize| v.get(i).cloned().unwrap_or(Value::Null);

    let devices = |v: &Value| -> BTreeMap<String, u64> {
        v.as_array().into_iter().flatten().filter_map(|d| Some((d.get(0)?.as_str()?.to_string(), d.get(1)?.as_u64()?))).collect()
    };
    let strings = |v: &Value| -> Vec<String> {
        v.as_array().into_iter().flatten().map(|s| s.as_str().map_or_else(|| s.to_string(), str::to_string)).collect()
    };
    // Una red o un dispositivo sin pareja: `[nombre, conexiones]`.
    let names = |v: &Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.get(0)?.as_str())
            .filter(|n| !n.starts_with('('))
            .map(instance)
            .filter(|n| !n.is_empty())
            .collect()
    };
    let groups = |key: &str| -> Vec<Sides<Vec<String>>> {
        top.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|g| Sides { layout: names(&side(g, 0)), schematic: names(&side(g, 1)) })
            .collect()
    };

    let properties = top
        .get("properties")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let (l, s) = (p.get(0)?, p.get(1)?);
            let (l_name, s_name) = (l.get(0)?.as_str()?, s.get(0)?.as_str()?);
            let props = |v: &Value| -> BTreeMap<String, String> {
                v.get(1)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|kv| Some((kv.get(0)?.as_str()?.to_lowercase(), value_text(kv.get(1)?))))
                    .collect()
            };
            let (lp, sp) = (props(l), props(s));
            let keys: std::collections::BTreeSet<&String> = lp.keys().chain(sp.keys()).collect();
            let values = keys
                .into_iter()
                .map(|k| PropertyValue {
                    name: k.clone(),
                    layout: lp.get(k).cloned().unwrap_or_default(),
                    schematic: sp.get(k).cloned().unwrap_or_default(),
                })
                .collect();
            Some(PropertyError {
                model: l_name.rsplit_once(':').map_or(l_name, |(m, _)| m).to_string(),
                layout: instance(l_name),
                schematic: instance(s_name),
                values,
            })
        })
        .collect::<Vec<_>>();

    let (unmatched_nets, unmatched_devices) = (groups("badnets"), groups("badelements"));
    let failed = out.contains("Netlists do not match")
        || out.contains("failed")
        || !unmatched_nets.is_empty()
        || !unmatched_devices.is_empty();
    let result = if failed {
        Verdict::Mismatch
    } else if !properties.is_empty() || out.contains("Property errors were found") {
        Verdict::PropertyErrors
    } else {
        Verdict::Match
    };
    let summary = summary_of(out);
    Ok(Comparison {
        result,
        summary,
        devices: Sides {
            layout: devices(&side(top.get("devices").unwrap_or(&Value::Null), 0)),
            schematic: devices(&side(top.get("devices").unwrap_or(&Value::Null), 1)),
        },
        nets: Sides {
            layout: top.get("nets").and_then(|n| n.get(0)).and_then(Value::as_u64).unwrap_or(0),
            schematic: top.get("nets").and_then(|n| n.get(1)).and_then(Value::as_u64).unwrap_or(0),
        },
        pins: Sides {
            layout: strings(&side(top.get("pins").unwrap_or(&Value::Null), 0)),
            schematic: strings(&side(top.get("pins").unwrap_or(&Value::Null), 1)),
        },
        unmatched_nets,
        unmatched_devices,
        properties,
    })
}

/// Un resultado de Netgen del que solo hay texto: no coinciden, y por qué.
fn from_text(out: &str) -> Comparison {
    Comparison {
        result: Verdict::Mismatch,
        summary: summary_of(out),
        devices: Sides::default(),
        nets: Sides::default(),
        pins: Sides::default(),
        unmatched_nets: Vec::new(),
        unmatched_devices: Vec::new(),
        properties: Vec::new(),
    }
}

/// "Final result: …" y lo que le sigue hasta la primera línea en blanco.
fn summary_of(out: &str) -> Vec<String> {
    out.lines()
        .skip_while(|l| !l.starts_with("Final result"))
        .take_while(|l| !l.trim().is_empty())
        .map(str::trim)
        .filter(|l| *l != "." && *l != "Final result:")
        .map(str::to_string)
        .collect()
}

/// `sky130_fd_pr__pfet_01v8:M1` → `M1` (el nombre de la instancia).
fn instance(name: &str) -> String {
    name.rsplit_once(':').map_or(name, |(_, n)| n).to_string()
}

/// Un valor de propiedad de Netgen como texto (`"2.0"` → `2`).
fn value_text(v: &Value) -> String {
    let s = v.as_str().map_or_else(|| v.to_string(), str::to_string);
    match s.parse::<f64>() {
        Ok(x) if x.fract() == 0.0 && x.abs() < 1e15 => format!("{}", x as i64),
        Ok(x) => format!("{x}"),
        Err(_) => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROPS: &str = r#"[{"name":["ota","ota"],"devices":[[["sky130_fd_pr__pfet_01v8",2],["sky130_fd_pr__nfet_01v8",7]],[["sky130_fd_pr__pfet_01v8",2],["sky130_fd_pr__nfet_01v8",7]]],"nets":[7,7],"badnets":[],"badelements":[],"properties":[[["sky130_fd_pr__pfet_01v8:19",[["W","2.0"]]],["sky130_fd_pr__pfet_01v8:M1",[["W","4.0"]]]]],"pins":[["Vout","Ib"],["Vout","Ib"]]}]"#;

    #[test]
    fn parametros_distintos() {
        let c = parse_netgen(PROPS, "Final result: Circuits match uniquely.\nProperty errors were found.\n").unwrap();
        assert_eq!(c.result, Verdict::PropertyErrors);
        assert_eq!(c.nets, Sides { layout: 7, schematic: 7 });
        assert_eq!(c.devices.schematic.get("sky130_fd_pr__nfet_01v8"), Some(&7));
        let p = &c.properties[0];
        assert_eq!((p.model.as_str(), p.layout.as_str(), p.schematic.as_str()), ("sky130_fd_pr__pfet_01v8", "19", "M1"));
        assert_eq!(p.values, vec![PropertyValue { name: "w".into(), layout: "2".into(), schematic: "4".into() }]);
        assert_eq!(c.summary, vec!["Final result: Circuits match uniquely.", "Property errors were found."]);
    }

    #[test]
    fn redes_y_dispositivos_sin_pareja() {
        let json = r#"[{"name":["a","a"],"devices":[[],[]],"nets":[8,7],
            "badnets":[[[["n4",[["x","1|3",5]]],["Ib",[]]],[["Vp",[]]]]],
            "badelements":[[[["sky130_fd_pr__nfet_01v8:0",[]]],[["sky130_fd_pr__nfet_01v8:M6",[]],["(no matching instance)",[["",0]]]]]],
            "pins":[[],[]]}]"#;
        let c = parse_netgen(json, "Netlists do not match.\nFinal result: Top level cell failed pin matching.\n").unwrap();
        assert_eq!(c.result, Verdict::Mismatch);
        assert_eq!(c.unmatched_nets, vec![Sides { layout: vec!["n4".into(), "Ib".into()], schematic: vec!["Vp".into()] }]);
        assert_eq!(c.unmatched_devices, vec![Sides { layout: vec!["0".into()], schematic: vec!["M6".into()] }]);
    }

    #[test]
    fn sin_json_es_que_no_coinciden() {
        let c = from_text(
            "Final result: 
Top level cell failed pin matching.

LVS Done.
",
        );
        assert_eq!((c.result, c.summary), (Verdict::Mismatch, vec!["Top level cell failed pin matching.".to_string()]));
    }

    fn step(v: Option<Verdict>) -> Step {
        let result = match v {
            None => StepResult::Missing,
            Some(v) => StepResult::Done {
                report: Box::new(Report {
                    pair: Pair { schematic: "a.sch".into(), layout: "a.gds".into(), cell: None },
                    layout_cell: "a".into(),
                    pdk: "sky130A".into(),
                    comparison: Comparison {
                        result: v,
                        summary: vec![],
                        devices: Sides::default(),
                        nets: Sides::default(),
                        pins: Sides::default(),
                        unmatched_nets: vec![],
                        unmatched_devices: vec![],
                        properties: vec![],
                    },
                    warnings: vec![],
                    places: Default::default(),
                }),
                reused: false,
            },
        };
        Step {
            commit: String::new(),
            summary: String::new(),
            author: String::new(),
            time: 0,
            result,
            transition: None,
            delta: None,
        }
    }

    #[test]
    fn marca_donde_se_rompio_y_donde_se_arreglo() {
        use Verdict::*;
        // Del más nuevo al más viejo.
        let mut steps: Vec<Step> = [Some(Match), Some(PropertyErrors), Some(Mismatch), None, Some(PropertyErrors), Some(Match)]
            .into_iter()
            .map(step)
            .collect();
        mark_transitions(&mut steps);
        let t: Vec<Option<Transition>> = steps.iter().map(|s| s.transition).collect();
        use Transition::*;
        assert_eq!(t, vec![Some(Fixed), Some(Better), Some(Worse), None, Some(Broke), None]);
    }

    fn with_property(mut s: Step, inst: &str, s_val: &str, l_val: &str) -> Step {
        if let StepResult::Done { report, .. } = &mut s.result {
            report.comparison.properties.push(PropertyError {
                model: "pfet".into(),
                layout: "19".into(),
                schematic: inst.into(),
                values: vec![
                    PropertyValue { name: "l".into(), layout: "1".into(), schematic: "1".into() },
                    PropertyValue { name: "w".into(), layout: l_val.into(), schematic: s_val.into() },
                ],
            });
        }
        s
    }

    #[test]
    fn las_discrepancias_tienen_identidad_y_cada_commit_su_delta() {
        let mut c = step(Some(Verdict::PropertyErrors));
        c = with_property(c, "M1", "4", "2");
        let StepResult::Done { report, .. } = &mut c.result else { unreachable!() };
        report.comparison.unmatched_nets.push(Sides { layout: vec!["Vout".into()], schematic: vec!["Vout".into(), "Vp".into()] });
        report.comparison.pins =
            Sides { layout: vec!["A".into(), "(no matching pin)".into()], schematic: vec!["A".into(), "Ib".into()] };
        let keys: Vec<String> = report.comparison.discrepancies().iter().map(Discrepancy::key).collect();
        assert_eq!(keys, ["P:M1:w", "N:Vout,Vp", "pin:Schematic:Ib"], "l es igual en los dos lados: no es una discrepancia");

        // Del más nuevo al más viejo: coincide, M1 y M3, solo M1.
        let mut steps = vec![
            step(Some(Verdict::Match)),
            with_property(with_property(step(Some(Verdict::PropertyErrors)), "M1", "4", "2"), "M3", "18", "19"),
            with_property(step(Some(Verdict::PropertyErrors)), "M1", "4", "2"),
        ];
        mark_transitions(&mut steps);
        let fixed = steps[0].delta.as_ref().expect("se arreglaron las dos");
        assert_eq!((fixed.fixed.len(), fixed.appeared.len()), (2, 0));
        let appeared = steps[1].delta.as_ref().expect("apareció M3");
        assert_eq!(appeared.appeared.iter().map(Discrepancy::key).collect::<Vec<_>>(), ["P:M3:w"]);
        assert_eq!(steps[1].transition, None, "mismo veredicto, pero con delta");
        assert_eq!(steps[2].delta, None, "el más viejo no tiene con qué comparar");
    }

    #[test]
    fn coincide() {
        let json = r#"[{"name":["a","a"],"devices":[[],[]],"nets":[3,3],"badnets":[],"badelements":[],"pins":[[],[]]}]"#;
        assert_eq!(parse_netgen(json, "Final result: Circuits match uniquely.\n").unwrap().result, Verdict::Match);
    }

    #[test]
    fn empareja_por_nombre() {
        let dir = std::env::temp_dir().join(format!("riku-lvs-pairs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (p, body) in [
            ("xschem/ota.sch", "v {xschem version=3.4.5 file_version=1.2}\n"),
            ("xschem/tb.sch", "v {xschem version=3.4.5 file_version=1.2}\n"),
            ("layout/ota.gds", ""),
            ("layout/ota.mag", "magic\n"),
            ("kicad/ota.sch", "EESchema Schematic File Version 4\n"),
        ] {
            let path = dir.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let (got, warnings) = pairs_checked(&dir, &[]);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, vec![Pair { schematic: "xschem/ota.sch".into(), layout: "layout/ota.gds".into(), cell: None }]);
        assert_eq!(warnings.len(), 1, "ota.gds y ota.mag: se avisa cuál se eligió");
        assert!(warnings[0].contains("layout/ota.gds") && warnings[0].contains("layout/ota.mag"), "{warnings:?}");
        let cfg = vec![Pair { schematic: "a.sch".into(), layout: "b.mag".into(), cell: Some("c".into()) }];
        assert_eq!(pairs_checked(Path::new("."), &cfg), (cfg, Vec::new()), "configurado: sin avisos");
    }

    #[test]
    fn el_par_de_un_archivo_abierto() {
        let dir = std::env::temp_dir().join(format!("riku-lvs-pair-for-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        git2::Repository::init(&dir).unwrap();
        for (p, body) in [
            ("xschem/ota.sch", "v {xschem version=3.4.5 file_version=1.2}\n"),
            ("layout/ota.gds", ""),
            ("xschem/tb.sch", "v {xschem version=3.4.5 file_version=1.2}\n"),
        ] {
            let path = dir.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let want = Pair { schematic: "xschem/ota.sch".into(), layout: "layout/ota.gds".into(), cell: None };
        // Desde el esquemático o desde el layout, el mismo par; el testbench no tiene.
        let from_sch = pair_for(&dir.join("xschem/ota.sch")).map(|(_, p)| p);
        let from_gds = pair_for(&dir.join("layout/ota.gds")).map(|(_, p)| p);
        let tb = pair_for(&dir.join("xschem/tb.sch"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(from_sch.as_ref(), Some(&want));
        assert_eq!(from_gds.as_ref(), Some(&want));
        assert!(tb.is_none());
    }

    #[test]
    fn nombres_para_netgen() {
        assert!(is_spice_name("ota_v2$1"));
        for bad in ["", "mi amp", "a\tb", "a\nb"] {
            assert!(!is_spice_name(bad), "{bad:?}");
        }
        assert_eq!(tcl_list_element("inv_1"), "inv_1");
        assert_eq!(tcl_list_element("a{b"), "a\\{b");
        assert_eq!(tcl_list_element("$x[y]"), "\\$x\\[y\\]");
        assert_eq!(tcl_list_element("a\\b\""), "a\\\\b\\\"");
    }

    #[test]
    fn rutas_seguras() {
        assert!(is_safe_relative(Path::new("xschem/ota.sch")));
        for bad in ["../x", "a/../../x", "/etc/x", "./x", "a\\..\\x", "C:x", ""] {
            assert!(!is_safe_relative(Path::new(bad)), "{bad}");
        }
    }

    /// Un árbol escrito a mano con `..` (Git y libgit2 no lo arman, pero un
    /// repositorio ajeno puede traerlo): Tree::commit no escribe fuera de la
    /// carpeta temporal y avisa.
    #[test]
    fn arbol_con_punto_punto_no_sale_de_la_carpeta() {
        let dir = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(dir.path()).unwrap();
        let odb = repo.odb().unwrap();
        let blob = repo.blob(b"pwned").unwrap();
        let name = format!("riku-escape-{}", std::process::id());
        let tree_with = |entries: &[(&str, &str, git2::Oid)]| {
            let mut raw = Vec::new();
            for (mode, name, oid) in entries {
                raw.extend_from_slice(format!("{mode} {name}\0").as_bytes());
                raw.extend_from_slice(oid.as_bytes());
            }
            odb.write(git2::ObjectType::Tree, &raw).unwrap()
        };
        let inner = tree_with(&[("100644", name.as_str(), blob)]);
        let root = tree_with(&[("40000", "..", inner)]);
        let tree = repo.find_tree(root).unwrap();
        let sig = git2::Signature::now("t", "t@t").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "evil", &tree, &[]).unwrap();

        let result = Tree::commit(dir.path(), "HEAD");
        assert!(result.is_err());
        assert!(!std::env::temp_dir().join(&name).exists());
    }
}
