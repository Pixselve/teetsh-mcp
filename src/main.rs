//! Unofficial MCP server for Teetsh (teetsh.com).

mod client;
mod programme;
mod setup;

use std::{collections::HashMap, sync::Arc};

use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, Duration, Utc};
use client::{ClassInfo, Teetsh, html_to_text, str_of, text_to_html};
use programme::Programme;
use rmcp::{
    ErrorData as McpError, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig},
    transport::stdio,
};
use rmcp_macros::{tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use uuid::Uuid;

const INSTRUCTIONS: &str = "Unofficial Teetsh (teetsh.com) MCP for a primary-school teacher.

Vocabulary:
- Classe: tools take `classe` (name like \"CP\" or id); call teetsh_list_classes if unsure.
- Séance (cahier journal): one slot of a day's plan. When the teacher opens a séance in the cahier journal she sees its déroulé (contenu) and the fields Discipline, Domaine, Sous-domaine, Objectif d'apprentissage and Matériel. Teachers sometimes call this a \"fiche\" too: if she talks about the séance/fiche of a given day or time slot, it is a séance of the cahier journal.
- Fiche de prep: a separate lesson-plan document, usually inside a séquence (teetsh_list_sequences), with phases. A séance can link to one (`fiches_de_prep` in its readout).
- Matière (`matiere`) = the coloured label/étiquette of a séance (teetsh_list_matieres). It is NOT the programme Discipline.
- Programme fields `discipline`, `domaine`, `sous_domaine`, `objectifs` = Teetsh's Discipline > Domaine > Sous-domaine > Objectif d'apprentissage, from the official programme (teetsh_search_programme gives exact names; free-text objectives are allowed).

Editing a séance: 1) teetsh_get_cahier_journal for that date to find the séance and its `id`; 2) if needed, teetsh_search_programme for exact names; 3) teetsh_update_seance with seance_id, date and only the fields to change. Readouts always show `programme` and `materiel`, empty when unset.

Times are local (Europe/Paris by default) as YYYY-MM-DDTHH:MM. Content fields accept plain text (blank line = paragraph, '- ' = bullet, **gras**, *italique*, __souligné__, ~~barré~~), mixed with inline HTML for colors and fonts (<span style=\"color: #e03e2d\">), or full HTML.";

fn reply(r: Result<Value>) -> Result<CallToolResult, McpError> {
    Ok(match r {
        Ok(v) => {
            let text = match v {
                Value::String(s) => s,
                v => serde_json::to_string_pretty(&v).unwrap_or_default(),
            };
            CallToolResult::success(vec![ContentBlock::text(text)])
        }
        Err(e) => CallToolResult::error(vec![ContentBlock::text(e.to_string())]),
    })
}

// ============================================================ parameter types

#[derive(Deserialize, JsonSchema)]
struct ListClassesArgs {
    /// Also list the matières/tags of each class (default false)
    with_matieres: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
struct ClasseArgs {
    /// Class name (e.g. "CP") or class id. Optional if only one class exists this year.
    classe: Option<String>,
}

#[derive(Deserialize, JsonSchema, Clone, Copy, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Format {
    #[default]
    Text,
    Html,
}

#[derive(Deserialize, JsonSchema)]
struct GetCahierJournalArgs {
    /// Class name (e.g. "CP") or class id
    classe: Option<String>,
    /// Start date YYYY-MM-DD
    from: String,
    /// End date YYYY-MM-DD (inclusive, default = from)
    to: Option<String>,
    /// Séance content as plain text (default) or raw HTML
    format: Option<Format>,
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum SeanceType {
    Classic,
    Rituel,
    Break,
    Rappel,
}

impl SeanceType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Rituel => "rituel",
            Self::Break => "break",
            Self::Rappel => "rappel",
        }
    }
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Statut {
    Open,
    Done,
}

impl Statut {
    fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Done => "done",
        }
    }
}

/// Link to the official programme (Teetsh "Programmes"). Each field replaces that
/// level; omit it to keep it, [] to clear it. Names are matched ignoring case and
/// accents (see teetsh_search_programme); ids work too.
#[derive(Deserialize, JsonSchema, Default)]
struct ProgrammeArgs {
    /// Teetsh field "Discipline" (programme), e.g. ["Français"]
    discipline: Option<Vec<String>>,
    /// Teetsh field "Domaine", e.g. ["Lecture et compréhension de l'écrit"]
    domaine: Option<Vec<String>>,
    /// Teetsh field "Sous-domaine", e.g. ["Apprendre à écrire en écriture cursive"]
    sous_domaine: Option<Vec<String>>,
    /// Teetsh field "Objectif d'apprentissage" (several allowed): an objective of the programme (name or id), or free text
    /// that is saved as a personal objective. Choosing an objective also fills its discipline,
    /// domaine and sous-domaine when those are not given.
    objectifs: Option<Vec<String>>,
}

impl ProgrammeArgs {
    fn changes(&self) -> programme::Changes {
        [
            self.discipline.clone(),
            self.domaine.clone(),
            self.sous_domaine.clone(),
            self.objectifs.clone(),
        ]
    }
}

#[derive(Deserialize, JsonSchema)]
struct CreateSeanceArgs {
    /// Class name (e.g. "CP") or class id
    classe: Option<String>,
    /// Local start date-time, e.g. 2026-12-01T08:30
    start: String,
    /// Duration in minutes
    duree_min: u32,
    titre: String,
    /// Déroulé. Plain text (blank line = paragraph, '- ' = bullet, **gras**, *italique*, __souligné__, ~~barré~~) or HTML for colors/fonts: <span style="color: #e03e2d">, <span style="background-color: #fbeeb8">, <span style="font-size: 1.5rem">, <span style="font-family: Arial">, <p style="text-align: center">, <h2>-<h4>, lists, tables.
    contenu: Option<String>,
    /// Matière = the coloured label (étiquette) of the séance, title or id from teetsh_list_matieres; not the programme Discipline (see teetsh_list_matieres)
    matiere: Option<String>,
    /// Default classic
    r#type: Option<SeanceType>,
    statut: Option<Statut>,
    /// Due date YYYY-MM-DD (for devoirs/rappels)
    pour_le: Option<String>,
    /// Classroom names/ids (default: all classrooms of the class)
    classrooms: Option<Vec<String>>,
    /// Teetsh field "Matériel", one entry per item, e.g. ["Fichier élève p.70", "Ardoises"]. Replaces the list; [] clears it.
    materiel: Option<Vec<String>>,
    #[serde(flatten)]
    programme: ProgrammeArgs,
}

#[derive(Deserialize, JsonSchema)]
struct UpdateSeanceArgs {
    /// Class name (e.g. "CP") or class id
    classe: Option<String>,
    seance_id: String,
    /// Date of the séance as shown by teetsh_get_cahier_journal (YYYY-MM-DD), used to find it
    date: String,
    /// New local start date-time (moves the séance), e.g. 2026-12-01T10:15
    start: Option<String>,
    duree_min: Option<u32>,
    titre: Option<String>,
    /// Replaces the whole déroulé; same format as in teetsh_create_seance. Plain-text readback drops colors/fonts, so to keep them read with format=html and send HTML back.
    contenu: Option<String>,
    /// Matière = the coloured label (étiquette) of the séance, title or id from teetsh_list_matieres; not the programme Discipline; empty string removes it
    matiere: Option<String>,
    r#type: Option<SeanceType>,
    statut: Option<Statut>,
    /// Due date YYYY-MM-DD; empty string removes it
    pour_le: Option<String>,
    /// Teetsh field "Matériel", one entry per item, e.g. ["Fichier élève p.70", "Ardoises"]. Replaces the list; [] clears it.
    materiel: Option<Vec<String>>,
    #[serde(flatten)]
    programme: ProgrammeArgs,
}

#[derive(Deserialize, JsonSchema)]
struct SeanceRefArgs {
    /// Class name (e.g. "CP") or class id
    classe: Option<String>,
    seance_id: String,
}

#[derive(Deserialize, JsonSchema)]
struct DayStatusArgs {
    /// Class name (e.g. "CP") or class id
    classe: Option<String>,
    /// Date YYYY-MM-DD
    date: String,
    statut: Statut,
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
enum Genre {
    F,
    M,
}

impl Genre {
    fn as_str(self) -> &'static str {
        match self {
            Self::F => "F",
            Self::M => "M",
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct NewEleve {
    prenom: String,
    nom: String,
    genre: Option<Genre>,
    /// Date de naissance YYYY-MM-DD
    date_naissance: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct AddElevesArgs {
    /// Class name (e.g. "CP") or class id
    classe: Option<String>,
    /// Classroom name/id (default: the first classroom of the class)
    classroom: Option<String>,
    eleves: Vec<NewEleve>,
}

#[derive(Deserialize, JsonSchema)]
struct UpdateEleveArgs {
    /// Class name (e.g. "CP") or class id
    classe: Option<String>,
    eleve_id: String,
    prenom: Option<String>,
    nom: Option<String>,
    genre: Option<Genre>,
    commentaire: Option<String>,
    /// Move to this classroom (name or id)
    classroom: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct EleveRefArgs {
    /// Class name (e.g. "CP") or class id
    classe: Option<String>,
    eleve_id: String,
}

#[derive(Deserialize, JsonSchema)]
struct NoArgs {}

#[derive(Deserialize, JsonSchema)]
struct GetSequenceArgs {
    sequence_id: String,
    format: Option<Format>,
}

#[derive(Deserialize, JsonSchema)]
struct GetFicheArgs {
    fiche_id: String,
    /// Séquence id if the fiche belongs to one
    sequence_id: Option<String>,
    format: Option<Format>,
}

#[derive(Deserialize, JsonSchema)]
struct CreateSequenceArgs {
    titre: String,
    /// Folder id (see teetsh_list_sequences)
    dossier_id: Option<String>,
    /// e.g. ["CP"]
    niveaux: Option<Vec<String>>,
    /// e.g. "Cycle 2"
    cycle: Option<String>,
    #[serde(flatten)]
    programme: ProgrammeArgs,
}

#[derive(Deserialize, JsonSchema)]
struct UpdateSequenceArgs {
    sequence_id: String,
    titre: Option<String>,
    niveaux: Option<Vec<String>>,
    cycle: Option<String>,
    #[serde(flatten)]
    programme: ProgrammeArgs,
}

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum ProgrammeLevel {
    Discipline,
    Domaine,
    SousDomaine,
    Objectif,
}

#[derive(Deserialize, JsonSchema)]
struct SearchProgrammeArgs {
    /// Words to look for in names (case and accents ignored), e.g. "syllabes"
    recherche: Option<String>,
    /// Only this level
    r#type: Option<ProgrammeLevel>,
    /// Only items under this discipline/domaine/sous-domaine (name or id)
    parent: Option<String>,
    /// Only items for these grades, e.g. ["CP"]
    niveaux: Option<Vec<String>>,
    /// Max results (default 40)
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct Phase {
    titre: String,
    duree_min: u32,
    /// Plain text (blank line = paragraph, '- ' = bullet, **gras**, *italique*, __souligné__, ~~barré~~) or HTML for colors/fonts (<span style="color: ...">, <span style="background-color: ...">, <span style="font-size: 1.5rem">, headings, lists, tables).
    contenu: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct CreateFicheArgs {
    /// Séquence to add the fiche to; omit to create a standalone fiche
    sequence_id: Option<String>,
    /// Folder for a standalone fiche (see teetsh_list_sequences)
    dossier_id: Option<String>,
    titre: String,
    phases: Option<Vec<Phase>>,
    niveaux: Option<Vec<String>>,
    /// Teetsh field "Matériel", one entry per item, e.g. ["Fichier élève p.70", "Ardoises"]. Replaces the list; [] clears it.
    materiel: Option<Vec<String>>,
    #[serde(flatten)]
    programme: ProgrammeArgs,
}

#[derive(Deserialize, JsonSchema)]
struct UpdateFicheArgs {
    /// Séquence id if the fiche belongs to one; omit for a standalone fiche (type "fiche_seule" in teetsh_list_sequences)
    sequence_id: Option<String>,
    fiche_id: String,
    titre: Option<String>,
    /// Replaces all phases
    phases: Option<Vec<Phase>>,
    niveaux: Option<Vec<String>>,
    /// Teetsh field "Matériel", one entry per item, e.g. ["Fichier élève p.70", "Ardoises"]. Replaces the list; [] clears it.
    materiel: Option<Vec<String>>,
    #[serde(flatten)]
    programme: ProgrammeArgs,
}

#[derive(Deserialize, JsonSchema)]
struct SequenceRefArgs {
    sequence_id: String,
}

#[derive(Deserialize, JsonSchema)]
struct FicheRefArgs {
    /// Séquence id if the fiche belongs to one; omit for a standalone fiche (type "fiche_seule" in teetsh_list_sequences)
    sequence_id: Option<String>,
    fiche_id: String,
}

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq)]
#[serde(rename_all = "UPPERCASE")]
enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

#[derive(Deserialize, JsonSchema)]
struct ApiRequestArgs {
    method: HttpMethod,
    /// Path starting with /, e.g. /schoolyears/{id}/schools/{id}/periodes
    path: String,
    /// JSON body for writes
    body: Option<Value>,
}

// ================================================================== helpers

/// Free-text fields used by older séances/fiches for discipline, domaine,
/// sous-domaine and objectifs (before the programme picker).
const LEGACY: [&str; 4] = ["matiere", "domaine", "competence", "goals"];

fn fiche_path(sequence_id: Option<&str>, fiche_id: &str) -> String {
    match sequence_id.filter(|s| !s.is_empty()) {
        Some(s) => format!("/sequences/{s}/fiches-de-prep/{fiche_id}"),
        None => format!("/fiches-de-prep/{fiche_id}"),
    }
}

fn arr(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn phases_body(phases: &[Phase]) -> Value {
    Value::Array(
        phases
            .iter()
            .map(|p| {
                json!({
                    "id": Uuid::new_v4().to_string(),
                    "title": p.titre,
                    "dureeInMinute": p.duree_min,
                    "flow": text_to_html(p.contenu.as_deref().unwrap_or("")),
                    "types": [],
                    "dispositifs": [],
                    "customFields": null,
                })
            })
            .collect(),
    )
}

fn format_fiche(f: &Value, fmt: Format) -> Value {
    let phases: Vec<Value> = arr(&f["phases"])
        .map(|p| {
            let flow = p["flow"].as_str().unwrap_or("");
            json!({
                "id": p["id"],
                "titre": p["title"],
                "duree_min": p["dureeInMinute"],
                "contenu": if fmt == Format::Html { flow.to_string() } else { html_to_text(flow) },
            })
        })
        .collect();
    let total: i64 = arr(&f["phases"])
        .filter_map(|p| p["dureeInMinute"].as_i64())
        .sum();
    json!({ "id": f["id"], "titre": f["title"], "niveaux": f["niveaux"], "duree_totale_min": total, "phases": phases })
}

/// Normalise a fiche before sending it back (the API rejects null arrays).
fn fiche_body(mut f: Value) -> Value {
    for k in ["attachments", "materials", "niveaux"] {
        if f[k].is_null() {
            f[k] = json!([]);
        }
    }
    let phases: Vec<Value> = arr(&f["phases"])
        .map(|p| {
            let mut p = p.clone();
            for k in ["types", "dispositifs"] {
                if p[k].is_null() {
                    p[k] = json!([]);
                }
            }
            p
        })
        .collect();
    f["phases"] = Value::Array(phases);
    f
}

// =================================================================== server

#[derive(Clone)]
struct TeetshServer {
    api: Arc<Teetsh>,
    /// Programmes loaded so far, by curriculum id (they are ~2 MB each).
    programmes: Arc<Mutex<HashMap<String, Arc<Programme>>>>,
    tool_router: ToolRouter<Self>,
}

impl TeetshServer {
    fn new(api: Teetsh) -> Self {
        Self {
            api: Arc::new(api),
            programmes: Arc::default(),
            tool_router: Self::tool_router(),
        }
    }

    /// A programme by id, or the one chosen in the user's Teetsh settings.
    async fn programme(&self, id: Option<&str>) -> Result<Arc<Programme>> {
        let id = match id.filter(|s| !s.is_empty()) {
            Some(id) => id.to_string(),
            None => {
                if let Some(id) = self.programmes.lock().await.get("").map(|p| p.id.clone()) {
                    id
                } else {
                    let user = self.api.request("GET", "/user", None).await?;
                    str_of(&user["curriculumId"])
                }
            }
        };
        if id.is_empty() {
            bail!("No programme selected in your Teetsh settings");
        }
        if let Some(p) = self.programmes.lock().await.get(&id) {
            return Ok(p.clone());
        }
        let v = self
            .api
            .request("GET", &format!("/curriculums/{id}/nodes"), None)
            .await?;
        let p = Arc::new(Programme::from_api(&v)?);
        let mut cache = self.programmes.lock().await;
        cache.insert(id, p.clone());
        Ok(p)
    }

    async fn user_programme(&self) -> Result<Arc<Programme>> {
        let p = self.programme(None).await?;
        self.programmes
            .lock()
            .await
            .insert(String::new(), p.clone());
        Ok(p)
    }

    /// Apply programme changes and the matériel list to a séance/fiche/séquence object.
    async fn apply_programme(
        &self,
        obj: &mut Value,
        prog: &ProgrammeArgs,
        materiel: Option<&Vec<String>>,
        default_grades: &[String],
    ) -> Result<()> {
        if let Some(m) = materiel {
            obj["materials"] = json!(
                m.iter()
                    .map(|x| x.trim())
                    .filter(|x| !x.is_empty())
                    .collect::<Vec<_>>()
            );
        }
        let ch = prog.changes();
        if programme::has_changes(&ch) {
            let cur = obj["curriculum"].clone();
            let has_sel = |k: &str| cur[k].as_array().is_some_and(|a| !a.is_empty());
            // Older items keep these four fields as free text: edit them in place.
            if !has_sel("nodes")
                && !has_sel("customLabels")
                && LEGACY
                    .iter()
                    .any(|k| obj[*k].as_array().is_some_and(|a| !a.is_empty()))
            {
                for (k, v) in LEGACY.iter().zip(ch.iter()) {
                    if let Some(v) = v {
                        obj[*k] = json!(
                            v.iter()
                                .map(|x| x.trim())
                                .filter(|x| !x.is_empty())
                                .collect::<Vec<_>>()
                        );
                    }
                }
                return Ok(());
            }
            let p = match cur["curriculumId"].as_str() {
                Some(id) => self.programme(Some(id)).await?,
                None => self.user_programme().await?,
            };
            obj["curriculum"] = programme::apply(&p, &cur, &ch, default_grades)?;
        }
        Ok(())
    }

    /// Add readable `programme` and `materiel` fields to a formatted object.
    async fn add_programme_fields(&self, out: &mut Value, src: &Value) {
        let cur = &src["curriculum"];
        if (cur["nodes"].as_array().is_some_and(|a| !a.is_empty())
            || cur["customLabels"]
                .as_array()
                .is_some_and(|a| !a.is_empty()))
            && let Ok(p) = self.programme(cur["curriculumId"].as_str()).await
        {
            out["programme"] = p.describe(cur);
        } else {
            let mut legacy = serde_json::Map::new();
            for (k, out_k) in LEGACY.iter().zip(programme::LEVELS) {
                if src[*k].as_array().is_some_and(|a| !a.is_empty()) {
                    legacy.insert(out_k.to_string(), src[*k].clone());
                }
            }
            if !legacy.is_empty() {
                out["programme"] = Value::Object(legacy);
            }
        }
        // Always show the four fields so callers know they exist.
        let prog = out["programme"].as_object().cloned().unwrap_or_default();
        out["programme"] = Value::Object(
            programme::LEVELS
                .iter()
                .map(|k| (k.to_string(), prog.get(*k).cloned().unwrap_or(json!([]))))
                .collect(),
        );
        out["materiel"] = if src["materials"].is_array() {
            src["materials"].clone()
        } else {
            json!([])
        };
    }

    fn class_grades(c: &ClassInfo) -> Vec<String> {
        let mut g = vec![c.name.clone()];
        g.extend(c.classrooms.iter().filter_map(|r| r.degree.clone()));
        g
    }

    async fn class(&self, r: &Option<String>) -> Result<ClassInfo> {
        self.api.resolve_class(r.as_deref()).await
    }

    async fn tags(&self, c: &ClassInfo) -> Result<Vec<Value>> {
        let res = self
            .api
            .request("GET", &format!("{}/classrooms", c.path()), None)
            .await?;
        let mut tags: Vec<Value> = Vec::new();
        for cl in arr(&res["data"]) {
            for t in arr(&cl["tags"]) {
                if !tags.iter().any(|x| x["id"] == t["id"]) {
                    tags.push(t.clone());
                }
            }
        }
        Ok(tags)
    }

    /// None = leave unchanged, Some(Null) = remove, Some(id) = set.
    async fn resolve_tag(&self, c: &ClassInfo, r: Option<&str>) -> Result<Option<Value>> {
        let Some(r) = r else { return Ok(None) };
        if r.trim().is_empty() {
            return Ok(Some(Value::Null));
        }
        let tags = self.tags(c).await?;
        let norm = |s: &str| {
            s.trim()
                .to_lowercase()
                .replace(['é', 'è', 'ê', 'ë'], "e")
                .replace(['à', 'â'], "a")
                .replace(['î', 'ï'], "i")
                .replace(['ô'], "o")
                .replace(['ù', 'û'], "u")
                .replace('ç', "c")
        };
        let want = norm(r);
        let hit = tags
            .iter()
            .find(|t| t["id"] == r)
            .or_else(|| {
                tags.iter()
                    .find(|t| norm(t["title"].as_str().unwrap_or("")) == want)
            })
            .or_else(|| {
                tags.iter()
                    .find(|t| norm(t["title"].as_str().unwrap_or("")).starts_with(&want))
            });
        match hit {
            Some(t) => Ok(Some(t["id"].clone())),
            None => bail!(
                "Unknown matière/tag \"{r}\". Available: {}",
                tags.iter()
                    .map(|t| str_of(&t["title"]).trim().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    fn format_seance(&self, s: &Value, fmt: Format) -> Value {
        let start = str_of(&s["start"]);
        let (date, debut, jour) = self.api.utc_to_local(&start);
        let lasting = s["lasting"].as_i64().unwrap_or(0);
        let fin = DateTime::parse_from_rfc3339(&start)
            .map(|d| {
                self.api
                    .local_parts(&(d.with_timezone(&Utc) + Duration::minutes(lasting)))
                    .1
            })
            .unwrap_or_default();
        let flow = s["flow"].as_str().unwrap_or("");
        let mut o = json!({
            "id": s["id"], "date": date, "jour": jour, "debut": debut, "fin": fin,
            "duree_min": lasting, "titre": s["title"],
            "matiere": s["tag"]["title"].as_str().map(str::trim),
            "type": s["type"], "statut": s["status"],
            "contenu": if fmt == Format::Html { flow.to_string() } else { html_to_text(flow) },
        });
        if !s["dueDate"].is_null() {
            o["pour_le"] = s["dueDate"].clone();
        }
        for (k, out) in [
            ("linkedFichesDePrep", "fiches_de_prep"),
            ("attachments", "pieces_jointes"),
            ("ateliers", "ateliers"),
        ] {
            if s[k].as_array().is_some_and(|a| !a.is_empty()) {
                o[out] = s[k].clone();
            }
        }
        o
    }

    async fn read_days(&self, c: &ClassInfo, from: &str, to: &str) -> Result<Vec<Value>> {
        let res = self
            .api
            .request(
                "GET",
                &format!("{}/cahier-journal?from={from}&to={to}", c.path()),
                None,
            )
            .await?;
        let mut v: Vec<Value> = arr(&res["data"]).cloned().collect();
        v.sort_by(|a, b| {
            str_of(&a["start"])
                .cmp(&str_of(&b["start"]))
                .then(a["order"].as_i64().cmp(&b["order"].as_i64()))
        });
        Ok(v)
    }

    /// The body Teetsh's own front-end sends to create/update a séance.
    fn seance_body(&self, s: &Value) -> Result<Value> {
        let start = DateTime::parse_from_rfc3339(&str_of(&s["start"]))
            .map_err(|_| anyhow!("invalid séance start"))?
            .with_timezone(&Utc);
        let or = |k: &str, d: Value| if s[k].is_null() { d } else { s[k].clone() };
        let tag_id = if s.get("tagId").is_some() {
            s["tagId"].clone()
        } else {
            s["tag"]["id"].clone()
        };
        Ok(json!({
            "id": s["id"], "classroomIds": s["classroomIds"],
            "flow": or("flow", json!("")), "status": or("status", json!("open")),
            "lasting": s["lasting"],
            "start": start.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "clientTzOffsetMin": self.api.offset_min(&start),
            "title": or("title", json!("")),
            "matiere": or("matiere", json!([])), "domaine": or("domaine", json!([])),
            "competence": or("competence", json!([])), "goals": or("goals", json!([])),
            "materials": or("materials", json!([])),
            "type": or("type", json!("classic")), "dueDate": s["dueDate"], "tagId": tag_id,
            "attachments": or("attachments", json!([])),
            "linkedFichesDePrep": or("linkedFichesDePrep", json!([])),
            "programmationItemId": s["programmationItemId"], "order": or("order", json!(0)),
            "cycle": s["cycle"], "customFields": or("customFields", json!([])),
            "ateliers": or("ateliers", json!([])), "curriculum": s["curriculum"],
            "eleveIds": or("eleveIds", json!([])),
        }))
    }

    fn classroom<'a>(c: &'a ClassInfo, r: &str) -> Result<&'a client::Classroom> {
        c.classrooms
            .iter()
            .find(|x| x.id == r || x.name.to_lowercase() == r.to_lowercase())
            .ok_or_else(|| anyhow!("Unknown classroom \"{r}\" in {}", c.name))
    }

    async fn eleves(&self, c: &ClassInfo) -> Result<Vec<Value>> {
        let res = self
            .api
            .request("GET", &format!("{}/eleves", c.path()), None)
            .await?;
        Ok(arr(&res["data"]).cloned().collect())
    }
}

#[tool_router]
impl TeetshServer {
    // -------------------------------------------------------------- classes

    #[tool(
        description = "List your Teetsh classes (per school year) with their ids, classrooms and optionally matières. Also shows the write-guard configuration.",
        annotations(read_only_hint = true)
    )]
    async fn teetsh_list_classes(
        &self,
        Parameters(a): Parameters<ListClassesArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(async {
            let mut out = Vec::new();
            for c in self.api.list_classes(true).await? {
                let mut o = json!({
                    "classe": c.name, "classe_id": c.school_id, "annee": c.schoolyear_label,
                    "classrooms": c.classrooms.iter().map(|r| r.name.clone()).collect::<Vec<_>>(),
                });
                if a.with_matieres.unwrap_or(false) {
                    o["matieres"] = self.tags(&c).await?.iter().map(|t| str_of(&t["title"]).trim().to_string()).collect();
                }
                out.push(o);
            }
            Ok(json!({ "classes": out, "write_guard": self.api.guard_info() }))
        }.await)
    }

    #[tool(
        description = "List the matières (colored tags) available for séances in a class.",
        annotations(read_only_hint = true)
    )]
    async fn teetsh_list_matieres(
        &self,
        Parameters(a): Parameters<ClasseArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(async {
            let c = self.class(&a.classe).await?;
            Ok(self.tags(&c).await?.iter()
                .map(|t| json!({ "id": t["id"], "titre": str_of(&t["title"]).trim(), "couleur": t["color"] }))
                .collect())
        }.await)
    }

    #[tool(
        description = "Get the API base path (/schoolyears/{id}/schools/{id}) of a class, to use with teetsh_api_request.",
        annotations(read_only_hint = true)
    )]
    async fn teetsh_class_api_path(
        &self,
        Parameters(a): Parameters<ClasseArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(async {
            let c = self.class(&a.classe).await?;
            Ok(json!({
                "classe": c.name, "path": c.path(),
                "classrooms": c.classrooms.iter().map(|r| json!({"id": r.id, "name": r.name})).collect::<Vec<_>>(),
            }))
        }.await)
    }

    // ------------------------------------------------------- cahier journal

    #[tool(
        description = "Read the cahier journal of a class for a day or a date range: every séance with its id, time, titre, matière (coloured label), déroulé (contenu), programme fields (discipline, domaine, sous_domaine, objectifs), matériel and linked fiches de prep. Use it to find the séance id before teetsh_update_seance.",
        annotations(read_only_hint = true)
    )]
    async fn teetsh_get_cahier_journal(
        &self,
        Parameters(a): Parameters<GetCahierJournalArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                let c = self.class(&a.classe).await?;
                let to = a.to.clone().unwrap_or_else(|| a.from.clone());
                let fmt = a.format.unwrap_or_default();
                let mut seances = Vec::new();
                for s in self.read_days(&c, &a.from, &to).await? {
                    let mut o = self.format_seance(&s, fmt);
                    self.add_programme_fields(&mut o, &s).await;
                    seances.push(o);
                }
                Ok(json!({ "classe": c.name, "from": a.from, "to": to, "seances": seances }))
            }
            .await,
        )
    }

    #[tool(
        description = "Add a séance to the cahier journal of a class, optionally with its déroulé, matière (coloured label), programme fields (Discipline, Domaine, Sous-domaine, Objectif d'apprentissage) and matériel."
    )]
    async fn teetsh_create_seance(
        &self,
        Parameters(a): Parameters<CreateSeanceArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                let c = self.class(&a.classe).await?;
                self.api.assert_can_write_class(&c)?;
                let classroom_ids: Vec<String> = match &a.classrooms {
                    Some(list) if !list.is_empty() => list
                        .iter()
                        .map(|r| Self::classroom(&c, r).map(|x| x.id.clone()))
                        .collect::<Result<_>>()?,
                    _ => c.classrooms.iter().map(|x| x.id.clone()).collect(),
                };
                let (start, _) = self.api.local_to_utc(&a.start)?;
                let tag = self
                    .resolve_tag(&c, a.matiere.as_deref())
                    .await?
                    .unwrap_or(Value::Null);
                let mut s = json!({
                    "id": Uuid::new_v4().to_string(), "classroomIds": classroom_ids,
                    "flow": text_to_html(a.contenu.as_deref().unwrap_or("")),
                    "status": a.statut.map_or("open", Statut::as_str), "lasting": a.duree_min,
                    "start": start.to_rfc3339(), "title": a.titre,
                    "type": a.r#type.map_or("classic", SeanceType::as_str),
                    "dueDate": a.pour_le, "tagId": tag,
                });
                self.apply_programme(
                    &mut s,
                    &a.programme,
                    a.materiel.as_ref(),
                    &Self::class_grades(&c),
                )
                .await?;
                let res = self
                    .api
                    .request(
                        "POST",
                        &format!("{}/cahier-journal/seances", c.path()),
                        Some(json!({ "seances": [self.seance_body(&s)?] })),
                    )
                    .await?;
                let mut created = Vec::new();
                for r in arr(&res["data"]) {
                    let mut o = self.format_seance(r, Format::Text);
                    self.add_programme_fields(&mut o, r).await;
                    created.push(o);
                }
                Ok(json!({ "created": created }))
            }
            .await,
        )
    }

    #[tool(
        description = "Modify a séance of the cahier journal (what the teacher sees when she opens a séance, sometimes called its fiche): titre, horaire, durée, déroulé (contenu, with formatting), matière (coloured label), Discipline, Domaine, Sous-domaine, Objectif d'apprentissage, Matériel, statut. Only the fields you pass change. Needs the séance id and its date, both from teetsh_get_cahier_journal."
    )]
    async fn teetsh_update_seance(
        &self,
        Parameters(a): Parameters<UpdateSeanceArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                let c = self.class(&a.classe).await?;
                self.api.assert_can_write_class(&c)?;
                let cur = self
                    .read_days(&c, &a.date, &a.date)
                    .await?
                    .into_iter()
                    .find(|s| s["id"] == a.seance_id.as_str())
                    .ok_or_else(|| {
                        anyhow!(
                            "Séance {} not found on {} in {}",
                            a.seance_id,
                            a.date,
                            c.name
                        )
                    })?;
                let mut next = cur.clone();
                if let Some(st) = &a.start {
                    next["start"] = json!(self.api.local_to_utc(st)?.0.to_rfc3339());
                }
                if let Some(d) = a.duree_min {
                    next["lasting"] = json!(d);
                }
                if let Some(t) = &a.titre {
                    next["title"] = json!(t);
                }
                if let Some(t) = &a.contenu {
                    next["flow"] = json!(text_to_html(t));
                }
                if let Some(t) = a.r#type {
                    next["type"] = json!(t.as_str());
                }
                if let Some(s) = a.statut {
                    next["status"] = json!(s.as_str());
                }
                if let Some(p) = &a.pour_le {
                    next["dueDate"] = if p.is_empty() { Value::Null } else { json!(p) };
                }
                if let Some(tag) = self.resolve_tag(&c, a.matiere.as_deref()).await? {
                    next["tagId"] = tag;
                }
                self.apply_programme(
                    &mut next,
                    &a.programme,
                    a.materiel.as_ref(),
                    &Self::class_grades(&c),
                )
                .await?;
                let mut res = self
                    .api
                    .request(
                        "PATCH",
                        &format!("{}/cahier-journal/seances/{}", c.path(), a.seance_id),
                        Some(self.seance_body(&next)?),
                    )
                    .await?;
                if res["tag"].is_null() && next.get("tagId").is_none() {
                    res["tag"] = cur["tag"].clone();
                }
                let mut o = self.format_seance(&res, Format::Text);
                let src = if res.get("curriculum").is_some() {
                    &res
                } else {
                    &next
                };
                self.add_programme_fields(&mut o, src).await;
                Ok(json!({ "updated": o }))
            }
            .await,
        )
    }

    #[tool(
        description = "Delete a séance from the cahier journal (it goes to the Teetsh trash).",
        annotations(destructive_hint = true)
    )]
    async fn teetsh_delete_seance(
        &self,
        Parameters(a): Parameters<SeanceRefArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                let c = self.class(&a.classe).await?;
                self.api.assert_can_write_class(&c)?;
                self.api
                    .request(
                        "DELETE",
                        &format!("{}/cahier-journal/seances/{}", c.path(), a.seance_id),
                        None,
                    )
                    .await?;
                Ok(json!({ "deleted": a.seance_id }))
            }
            .await,
        )
    }

    #[tool(
        description = "Mark every séance of a day as done (fait) or open in the cahier journal."
    )]
    async fn teetsh_set_day_status(
        &self,
        Parameters(a): Parameters<DayStatusArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                let c = self.class(&a.classe).await?;
                self.api.assert_can_write_class(&c)?;
                self.api
                    .request(
                        "PATCH",
                        &format!("{}/cahier-journal/seances/status", c.path()),
                        Some(json!({ "date": a.date, "status": a.statut.as_str() })),
                    )
                    .await?;
                Ok(json!({ "date": a.date, "statut": a.statut.as_str() }))
            }
            .await,
        )
    }

    // ------------------------------------------------------ emploi du temps

    #[tool(
        description = "Read the emploi(s) du temps (weekly timetable) of a class.",
        annotations(read_only_hint = true)
    )]
    async fn teetsh_get_emploi_du_temps(
        &self,
        Parameters(a): Parameters<ClasseArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(async {
            let c = self.class(&a.classe).await?;
            let list = self.api.request("GET", &format!("{}/emplois-du-temps", c.path()), None).await?;
            let mut out = Vec::new();
            for e in arr(&list["data"]) {
                let full = self.api.request("GET", &format!("{}/emplois-du-temps/{}", c.path(), str_of(&e["id"])), None).await?;
                let mut events: Vec<&Value> = arr(&full["events"]).collect();
                events.sort_by_key(|ev| str_of(&ev["start"]));
                let mut week = serde_json::Map::new();
                for ev in events {
                    let start = str_of(&ev["start"]);
                    let (_, debut, jour) = self.api.utc_to_local(&start);
                    let fin = DateTime::parse_from_rfc3339(&start)
                        .map(|d| self.api.local_parts(&(d.with_timezone(&Utc) + Duration::minutes(ev["lasting"].as_i64().unwrap_or(0)))).1)
                        .unwrap_or_default();
                    week.entry(jour).or_insert_with(|| json!([])).as_array_mut().unwrap().push(json!({
                        "debut": debut, "fin": fin, "titre": ev["title"],
                        "matiere": ev["tag"]["title"].as_str().map(str::trim), "type": ev["type"],
                    }));
                }
                out.push(json!({ "id": e["id"], "nom": e["name"], "statut": e["status"], "semaine": week }));
            }
            Ok(json!({ "classe": c.name, "emplois_du_temps": out }))
        }.await)
    }

    // --------------------------------------------------------------- élèves

    #[tool(
        description = "List the élèves of a class.",
        annotations(read_only_hint = true)
    )]
    async fn teetsh_list_eleves(
        &self,
        Parameters(a): Parameters<ClasseArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(async {
            let c = self.class(&a.classe).await?;
            Ok(self.eleves(&c).await?.iter().map(|e| {
                let mut o = json!({
                    "id": e["id"], "prenom": e["givenName"], "nom": e["familyName"], "genre": e["gender"],
                    "classroom": arr(&e["classroomNames"]).filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
                    "groupes": e["groupNames"], "parti": e["isGone"],
                });
                if e["comment"].as_str().is_some_and(|s| !s.is_empty()) { o["commentaire"] = e["comment"].clone(); }
                o
            }).collect())
        }.await)
    }

    #[tool(description = "Add one or more élèves to a class.")]
    async fn teetsh_add_eleves(
        &self,
        Parameters(a): Parameters<AddElevesArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(async {
            if a.eleves.is_empty() { bail!("eleves must not be empty"); }
            let c = self.class(&a.classe).await?;
            self.api.assert_can_write_class(&c)?;
            let room = match &a.classroom {
                Some(r) => Self::classroom(&c, r)?.clone(),
                None => c.classrooms.first().cloned().ok_or_else(|| anyhow!("{} has no classroom", c.name))?,
            };
            let before: Vec<Value> = self.eleves(&c).await?.iter().map(|e| e["id"].clone()).collect();
            let body = json!([{
                "id": room.id, "name": room.name, "degree": room.degree.clone().unwrap_or(room.name.clone()), "cycle": "Cycle 2",
                "eleves": a.eleves.iter().map(|e| json!({
                    "id": Uuid::new_v4().to_string(), "givenName": e.prenom, "familyName": e.nom,
                    "gender": e.genre.map(Genre::as_str),
                    "birthday": e.date_naissance.as_ref().map(|d| format!("{d}T00:00:00Z")),
                })).collect::<Vec<_>>(),
            }]);
            self.api.request("POST", &format!("{}/eleves/import", c.path()), Some(body)).await?;
            let added: Vec<Value> = self.eleves(&c).await?.iter()
                .filter(|e| !before.contains(&e["id"]))
                .map(|e| json!({ "id": e["id"], "prenom": e["givenName"], "nom": e["familyName"] }))
                .collect();
            Ok(json!({ "added": added }))
        }.await)
    }

    #[tool(
        description = "Update an élève (name, gender, comment, classroom). Only given fields change."
    )]
    async fn teetsh_update_eleve(
        &self,
        Parameters(a): Parameters<UpdateEleveArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(async {
            let c = self.class(&a.classe).await?;
            self.api.assert_can_write_class(&c)?;
            let e = self.eleves(&c).await?.into_iter().find(|e| e["id"] == a.eleve_id.as_str())
                .ok_or_else(|| anyhow!("Élève {} not found in {}", a.eleve_id, c.name))?;
            let classroom_id = match &a.classroom { Some(r) => json!(Self::classroom(&c, r)?.id), None => e["classroomId"].clone() };
            let pick = |new: &Option<String>, k: &str| new.as_ref().map_or(e[k].clone(), |v| json!(v));
            let res = self.api.request("PATCH", &format!("{}/eleves/{}", c.path(), a.eleve_id), Some(json!({
                "id": e["id"], "classroomId": classroom_id,
                "givenName": pick(&a.prenom, "givenName"), "familyName": pick(&a.nom, "familyName"),
                "gender": a.genre.map_or(e["gender"].clone(), |g| json!(g.as_str())),
                "comment": pick(&a.commentaire, "comment"),
                "decloisonement": e["decloisonement"], "customFields": e["customFields"], "groups": e["groups"],
            }))).await?;
            Ok(json!({ "updated": { "id": res["id"], "prenom": res["givenName"], "nom": res["familyName"], "genre": res["gender"], "commentaire": res["comment"] } }))
        }.await)
    }

    #[tool(
        description = "Remove an élève from a class.",
        annotations(destructive_hint = true)
    )]
    async fn teetsh_delete_eleve(
        &self,
        Parameters(a): Parameters<EleveRefArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                let c = self.class(&a.classe).await?;
                self.api.assert_can_write_class(&c)?;
                self.api
                    .request(
                        "DELETE",
                        &format!("{}/eleves/{}", c.path(), a.eleve_id),
                        None,
                    )
                    .await?;
                Ok(json!({ "deleted": a.eleve_id }))
            }
            .await,
        )
    }

    // ------------------------------------------------------------ programme

    #[tool(
        description = "Search the official programme set in your Teetsh settings (Discipline > Domaine > Sous-domaine > Objectif d'apprentissage) to find the exact names/ids to put in the discipline/domaine/sous_domaine/objectifs fields of séances, fiches de prep and séquences. With no argument, lists the disciplines.",
        annotations(read_only_hint = true)
    )]
    async fn teetsh_search_programme(
        &self,
        Parameters(a): Parameters<SearchProgrammeArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                let p = self.user_programme().await?;
                let level = a.r#type.map(|t| t as usize);
                let parent = match a.parent.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
                    None => None,
                    Some(r) => {
                        let w = programme::norm(r);
                        let found = p
                            .node(r)
                            .or_else(|| {
                                p.nodes
                                    .iter()
                                    .find(|n| n.level < 3 && programme::norm(&n.name) == w)
                            })
                            .or_else(|| {
                                p.nodes
                                    .iter()
                                    .find(|n| n.level < 3 && programme::norm(&n.name).contains(&w))
                            });
                        Some(found.ok_or_else(|| {
                            anyhow!(
                                "No discipline/domaine/sous-domaine named \"{r}\" in {}",
                                p.name
                            )
                        })?)
                    }
                };
                let grades = p.grade_ids(a.niveaux.as_deref().unwrap_or(&[]));
                let words: Vec<String> = a
                    .recherche
                    .as_deref()
                    .map(programme::norm)
                    .unwrap_or_default()
                    .split_whitespace()
                    .map(str::to_string)
                    .collect();
                let level = level.or(if words.is_empty() {
                    Some(parent.map_or(0, |x| x.level + 1))
                } else {
                    None
                });
                let limit = a.limit.unwrap_or(40).max(1);
                let mut total = 0;
                let mut results = Vec::new();
                for n in &p.nodes {
                    if level.is_some_and(|l| n.level != l) {
                        continue;
                    }
                    if let Some(par) = parent
                        && !p.ancestors(n).iter().any(|x| x.id == par.id)
                    {
                        continue;
                    }
                    if !grades.is_empty()
                        && !n.grades.is_empty()
                        && !n.grades.iter().any(|g| grades.contains(g))
                    {
                        continue;
                    }
                    let name = programme::norm(&n.name);
                    if !words.iter().all(|w| name.contains(w.as_str())) {
                        continue;
                    }
                    total += 1;
                    if results.len() < limit {
                        let mut o = json!({
                            "id": n.id,
                            "type": programme::LEVELS[n.level.min(3)],
                            "nom": n.name,
                        });
                        if n.level > 0 {
                            let mut up: Vec<&str> =
                                p.ancestors(n).iter().map(|x| x.name.as_str()).collect();
                            up.reverse();
                            o["chemin"] = json!(up.join(" > "));
                        }
                        if !n.grades.is_empty() {
                            o["niveaux"] = json!(p.grade_names(&n.grades));
                        }
                        results.push(o);
                    }
                }
                Ok(json!({ "programme": p.name, "total": total, "resultats": results }))
            }
            .await,
        )
    }

    // ------------------------------------------- séquences & fiches de prep

    #[tool(
        description = "List your séquences and fiches de prep as a folder tree (account-wide).",
        annotations(read_only_hint = true)
    )]
    async fn teetsh_list_sequences(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        fn walk(nodes: &Value) -> Value {
            arr(nodes)
                .map(|n| {
                    let t = match n["type"].as_str().unwrap_or("") {
                        "fdp" => "fiche",
                        "fdp_standalone" => "fiche_seule",
                        o => o,
                    };
                    let mut o =
                        json!({ "type": t, "id": n["id"], "titre": str_of(&n["title"]).trim() });
                    if n["children"].as_array().is_some_and(|c| !c.is_empty()) {
                        o["enfants"] = walk(&n["children"]);
                    }
                    o
                })
                .collect()
        }
        reply(
            async {
                Ok(walk(
                    &self
                        .api
                        .request("GET", "/sequences/hierarchy", None)
                        .await?["data"],
                ))
            }
            .await,
        )
    }

    #[tool(
        description = "Read a séquence with all its fiches de prep (phases and déroulé).",
        annotations(read_only_hint = true)
    )]
    async fn teetsh_get_sequence(
        &self,
        Parameters(a): Parameters<GetSequenceArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(async {
            let s = self.api.request("GET", &format!("/sequences/{}", a.sequence_id), None).await?;
            let fmt = a.format.unwrap_or_default();
            // The séquence endpoint returns phases without their content: load each fiche in full.
            let mut fiches = Vec::new();
            for f in arr(&s["fichesDePrep"]) {
                let full = self
                    .api
                    .request("GET", &format!("/sequences/{}/fiches-de-prep/{}", a.sequence_id, str_of(&f["id"])), None)
                    .await?;
                let mut o = format_fiche(&full, fmt);
                self.add_programme_fields(&mut o, &full).await;
                fiches.push(o);
            }
            let mut out = json!({
                "id": s["id"], "titre": s["title"], "niveaux": s["niveaux"], "cycle": s["cycle"], "dossier_id": s["folderId"],
            });
            self.add_programme_fields(&mut out, &s).await;
            out["fiches_de_prep"] = json!(fiches);
            Ok(out)
        }.await)
    }

    #[tool(
        description = "Read one fiche de prep (inside a séquence or standalone).",
        annotations(read_only_hint = true)
    )]
    async fn teetsh_get_fiche_de_prep(
        &self,
        Parameters(a): Parameters<GetFicheArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                let path = fiche_path(a.sequence_id.as_deref(), &a.fiche_id);
                let f = self.api.request("GET", &path, None).await?;
                let mut o = format_fiche(&f, a.format.unwrap_or_default());
                self.add_programme_fields(&mut o, &f).await;
                Ok(o)
            }
            .await,
        )
    }

    #[tool(
        description = "Create a new séquence (optionally inside a folder, see teetsh_list_sequences)."
    )]
    async fn teetsh_create_sequence(
        &self,
        Parameters(a): Parameters<CreateSequenceArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                self.api.assert_can_write_user()?;
                let created = self
                    .api
                    .request(
                        "POST",
                        "/sequences",
                        Some(json!({ "folderId": a.dossier_id })),
                    )
                    .await?;
                let id = str_of(&created["id"]);
                let mut full = self
                    .api
                    .request("GET", &format!("/sequences/{id}"), None)
                    .await?;
                full["title"] = json!(a.titre);
                if let Some(n) = &a.niveaux {
                    full["niveaux"] = json!(n);
                }
                if let Some(cy) = &a.cycle {
                    full["cycle"] = json!(cy);
                }
                let grades = a.niveaux.clone().unwrap_or_default();
                self.apply_programme(&mut full, &a.programme, None, &grades)
                    .await?;
                if let Some(o) = full.as_object_mut() {
                    for k in ["fichesDePrep", "permission", "peers", "pendingInvitations"] {
                        o.remove(k);
                    }
                }
                self.api
                    .request("PATCH", &format!("/sequences/{id}"), Some(full.clone()))
                    .await?;
                let mut out = json!({ "id": id, "titre": a.titre });
                self.add_programme_fields(&mut out, &full).await;
                Ok(out)
            }
            .await,
        )
    }

    #[tool(description = "Rename or edit a séquence (only given fields change).")]
    async fn teetsh_update_sequence(
        &self,
        Parameters(a): Parameters<UpdateSequenceArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                self.api.assert_can_write_user()?;
                let mut full = self
                    .api
                    .request("GET", &format!("/sequences/{}", a.sequence_id), None)
                    .await?;
                if let Some(o) = full.as_object_mut() {
                    for k in ["fichesDePrep", "permission", "peers", "pendingInvitations"] {
                        o.remove(k);
                    }
                }
                if let Some(t) = &a.titre {
                    full["title"] = json!(t);
                }
                if let Some(n) = &a.niveaux {
                    full["niveaux"] = json!(n);
                }
                if let Some(cy) = &a.cycle {
                    full["cycle"] = json!(cy);
                }
                let grades: Vec<String> = arr(&full["niveaux"]).map(str_of).collect();
                self.apply_programme(&mut full, &a.programme, None, &grades)
                    .await?;
                self.api
                    .request(
                        "PATCH",
                        &format!("/sequences/{}", a.sequence_id),
                        Some(full.clone()),
                    )
                    .await?;
                let mut out = json!({ "updated": a.sequence_id });
                self.add_programme_fields(&mut out, &full).await;
                Ok(out)
            }
            .await,
        )
    }

    #[tool(
        description = "Create a fiche de prep (in a séquence, or standalone without sequence_id) with its phases, matériel and programme fields (Discipline / Domaine / Sous-domaine / Objectif d'apprentissage)."
    )]
    async fn teetsh_create_fiche_de_prep(
        &self,
        Parameters(a): Parameters<CreateFicheArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                self.api.assert_can_write_user()?;
                let seq = a.sequence_id.as_deref().filter(|s| !s.is_empty());
                let created = match seq {
                    Some(s) => {
                        self.api
                            .request(
                                "POST",
                                &format!("/sequences/{s}/fiches-de-prep"),
                                Some(json!({})),
                            )
                            .await?
                    }
                    None => self
                        .api
                        .request(
                            "POST",
                            "/fiches-de-prep",
                            Some(json!({
                                "title": a.titre, "niveaux": a.niveaux.clone().unwrap_or_default(),
                                "attachments": [], "materials": [], "matiere": [], "domaine": [],
                                "competence": [], "goals": [], "cycle": "Cycle 2", "phases": [],
                                "curriculum": null, "folderId": a.dossier_id,
                            })),
                        )
                        .await?,
                };
                let id = str_of(&created["id"]);
                let path = fiche_path(seq, &id);
                let mut f = self.api.request("GET", &path, None).await?;
                f["title"] = json!(a.titre);
                if let Some(n) = &a.niveaux {
                    f["niveaux"] = json!(n);
                }
                f["phases"] = phases_body(a.phases.as_deref().unwrap_or(&[]));
                let grades: Vec<String> = arr(&f["niveaux"]).map(str_of).collect();
                self.apply_programme(&mut f, &a.programme, a.materiel.as_ref(), &grades)
                    .await?;
                let res = self
                    .api
                    .request("PATCH", &path, Some(fiche_body(f)))
                    .await?;
                let mut o = format_fiche(&res, Format::Text);
                self.add_programme_fields(&mut o, &res).await;
                Ok(json!({ "created": o }))
            }
            .await,
        )
    }

    #[tool(
        description = "Edit a fiche de prep (in a séquence, or standalone without sequence_id): title, niveaux, phases (replaces all), matériel, and the programme fields Discipline / Domaine / Sous-domaine / Objectif d'apprentissage."
    )]
    async fn teetsh_update_fiche_de_prep(
        &self,
        Parameters(a): Parameters<UpdateFicheArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                self.api.assert_can_write_user()?;
                let path = fiche_path(a.sequence_id.as_deref(), &a.fiche_id);
                let mut f = self.api.request("GET", &path, None).await?;
                if let Some(t) = &a.titre {
                    f["title"] = json!(t);
                }
                if let Some(n) = &a.niveaux {
                    f["niveaux"] = json!(n);
                }
                if let Some(p) = &a.phases {
                    f["phases"] = phases_body(p);
                }
                let grades: Vec<String> = arr(&f["niveaux"]).map(str_of).collect();
                self.apply_programme(&mut f, &a.programme, a.materiel.as_ref(), &grades)
                    .await?;
                let res = self
                    .api
                    .request("PATCH", &path, Some(fiche_body(f)))
                    .await?;
                let mut o = format_fiche(&res, Format::Text);
                self.add_programme_fields(&mut o, &res).await;
                Ok(json!({ "updated": o }))
            }
            .await,
        )
    }

    #[tool(
        description = "Delete a séquence and its fiches de prep (goes to the Teetsh trash).",
        annotations(destructive_hint = true)
    )]
    async fn teetsh_delete_sequence(
        &self,
        Parameters(a): Parameters<SequenceRefArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                self.api.assert_can_write_user()?;
                self.api
                    .request("DELETE", &format!("/sequences/{}", a.sequence_id), None)
                    .await?;
                Ok(json!({ "deleted": a.sequence_id }))
            }
            .await,
        )
    }

    #[tool(
        description = "Delete a fiche de prep (in a séquence, or standalone without sequence_id). It goes to the Teetsh trash.",
        annotations(destructive_hint = true)
    )]
    async fn teetsh_delete_fiche_de_prep(
        &self,
        Parameters(a): Parameters<FicheRefArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                self.api.assert_can_write_user()?;
                self.api
                    .request(
                        "DELETE",
                        &fiche_path(a.sequence_id.as_deref(), &a.fiche_id),
                        None,
                    )
                    .await?;
                Ok(json!({ "deleted": a.fiche_id }))
            }
            .await,
        )
    }

    // --------------------------------------------------------- escape hatch

    #[tool(
        description = "Raw call to the Teetsh web-app API (https://api.teetsh.com/v0) for anything the other tools don't cover (carnets de notes, programmations, appel, périodes, réunions...). Class-scoped paths look like /schoolyears/{schoolyearId}/schools/{classeId}/... (see teetsh_class_api_path). Writes respect the same guard as the other tools."
    )]
    async fn teetsh_api_request(
        &self,
        Parameters(a): Parameters<ApiRequestArgs>,
    ) -> Result<CallToolResult, McpError> {
        reply(
            async {
                let method = match a.method {
                    HttpMethod::Get => "GET",
                    HttpMethod::Post => "POST",
                    HttpMethod::Put => "PUT",
                    HttpMethod::Patch => "PATCH",
                    HttpMethod::Delete => "DELETE",
                };
                if a.method != HttpMethod::Get {
                    self.api.assert_can_write_path(&a.path).await?;
                }
                let data = self.api.request(method, &a.path, a.body).await?;
                let text = serde_json::to_string(&data)?;
                Ok(if text.len() > 60_000 {
                    let cut = (0..=60_000)
                        .rev()
                        .find(|i| text.is_char_boundary(*i))
                        .unwrap_or(0);
                    Value::String(format!("{}\n…[truncated]", &text[..cut]))
                } else if data.is_null() {
                    json!({ "ok": true })
                } else {
                    data
                })
            }
            .await,
        )
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for TeetshServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("teetsh", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = setup::run_cli(&args).await {
        std::process::exit(code);
    }
    let service = TeetshServer::new(Teetsh::from_env()?)
        .serve(stdio())
        .await?;
    service.waiting().await?;
    Ok(())
}
