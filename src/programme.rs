//! Teetsh "programmes" (curriculums): the Discipline > Domaine > Sous-domaine >
//! Objectif d'apprentissage tree that séances, fiches de prep and séquences link to.
//!
//! A selection is stored on those objects as
//! `curriculum: { curriculumId, gradeFilters, nodes: [{nodeId, curriculumId, typeId}],
//! customLabels: [{typeId, label, parentNodeId}] }`; custom labels are free-text
//! entries (typically the teacher's own objectives).

use std::collections::{HashMap, HashSet};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::client::str_of;

/// The four levels, in the order of the programme's `nodeTypes`.
pub const LEVELS: [&str; 4] = ["discipline", "domaine", "sous_domaine", "objectifs"];

pub struct Node {
    pub id: String,
    pub parent: Option<String>,
    pub level: usize,
    pub name: String,
    pub grades: Vec<String>,
}

pub struct Programme {
    pub id: String,
    pub name: String,
    /// nodeType ids, index = level
    pub type_ids: Vec<String>,
    /// nodeType display names, index = level
    pub type_names: Vec<String>,
    /// grade level id -> name ("CP", "CE1", ...)
    pub grades: Vec<(String, String)>,
    pub nodes: Vec<Node>,
    by_id: HashMap<String, usize>,
}

/// Lowercase, accents and punctuation folded, for forgiving name matching.
pub fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.trim().to_lowercase().chars() {
        let c = match c {
            'à' | 'â' | 'ä' | 'á' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' | 'í' => 'i',
            'ô' | 'ö' | 'ó' => 'o',
            'ù' | 'û' | 'ü' | 'ú' => 'u',
            'ç' => 'c',
            '’' | '‘' | '`' => '\'',
            'œ' => {
                out.push_str("oe");
                continue;
            }
            c => c,
        };
        out.push(c);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Programme {
    /// Build from `GET /curriculums/{id}/nodes`.
    pub fn from_api(v: &Value) -> Result<Self> {
        let cur = &v["curriculum"];
        let types: Vec<&Value> = cur["config"]["nodeTypes"]
            .as_array()
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        if types.is_empty() {
            bail!("programme without levels");
        }
        let type_ids: Vec<String> = types.iter().map(|t| str_of(&t["id"])).collect();
        let type_names = types.iter().map(|t| str_of(&t["name"])).collect();
        let grades = cur["config"]["gradeLevels"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|g| (str_of(&g["id"]), str_of(&g["name"])))
            .collect();
        let mut nodes: Vec<(i64, Node)> = Vec::new();
        for n in v["nodes"].as_array().into_iter().flatten() {
            let Some(level) = type_ids.iter().position(|t| *t == str_of(&n["typeId"])) else {
                continue;
            };
            nodes.push((
                n["position"].as_i64().unwrap_or(0),
                Node {
                    id: str_of(&n["id"]),
                    parent: n["parentId"].as_str().map(str::to_string),
                    level,
                    name: str_of(&n["name"]).trim().to_string(),
                    grades: n["gradeLevelIds"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(str_of)
                        .collect(),
                },
            ));
        }
        nodes.sort_by_key(|(p, n)| (n.level, *p));
        let nodes: Vec<Node> = nodes.into_iter().map(|(_, n)| n).collect();
        let by_id = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.clone(), i))
            .collect();
        Ok(Self {
            id: str_of(&cur["id"]),
            name: str_of(&cur["name"]),
            type_ids,
            type_names,
            grades,
            nodes,
            by_id,
        })
    }

    pub fn node(&self, id: &str) -> Option<&Node> {
        self.by_id.get(id).map(|&i| &self.nodes[i])
    }

    pub fn ancestors(&self, n: &Node) -> Vec<&Node> {
        let mut out = Vec::new();
        let mut cur = n.parent.as_deref().and_then(|p| self.node(p));
        while let Some(p) = cur {
            out.push(p);
            cur = p.parent.as_deref().and_then(|x| self.node(x));
        }
        out
    }

    pub fn grade_names(&self, ids: &[String]) -> Vec<String> {
        ids.iter()
            .filter_map(|id| self.grades.iter().find(|(g, _)| g == id))
            .map(|(_, n)| n.clone())
            .collect()
    }

    /// Grade level ids matching names like "CP", "CE1" (unknown names ignored).
    pub fn grade_ids(&self, names: &[String]) -> Vec<String> {
        let wanted: Vec<String> = names.iter().map(|n| norm(n)).collect();
        self.grades
            .iter()
            .filter(|(_, n)| wanted.contains(&norm(n)))
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn is_under(&self, n: &Node, scope: &HashSet<&str>) -> bool {
        self.ancestors(n)
            .iter()
            .any(|a| scope.contains(a.id.as_str()))
    }

    /// Find the node of `level` named `want` (or with that id) inside `scope`
    /// (ids of selected nodes at upper levels; empty = anywhere), preferring
    /// nodes of the given grades. Ok(None) = no match at all.
    pub fn find(
        &self,
        level: usize,
        want: &str,
        scope: &HashSet<&str>,
        grades: &[String],
    ) -> Result<Option<&Node>> {
        if let Some(n) = self.node(want.trim())
            && n.level == level
        {
            return Ok(Some(n));
        }
        let w = norm(want);
        let in_grade = |n: &Node| {
            grades.is_empty() || n.grades.is_empty() || n.grades.iter().any(|g| grades.contains(g))
        };
        let pool: Vec<&Node> = self
            .nodes
            .iter()
            .filter(|n| n.level == level && (scope.is_empty() || self.is_under(n, scope)))
            .collect();
        // Try: same grade + exact, any grade + exact, same grade + contains, any grade + contains.
        for exact in [true, false] {
            for graded in [true, false] {
                let hits: Vec<&Node> = pool
                    .iter()
                    .copied()
                    .filter(|n| !graded || in_grade(n))
                    .filter(|n| {
                        let name = norm(&n.name);
                        if exact { name == w } else { name.contains(&w) }
                    })
                    .collect();
                match hits.len() {
                    0 => continue,
                    1 => return Ok(Some(hits[0])),
                    _ if exact => return Ok(Some(hits[0])),
                    _ => bail!(
                        "\"{want}\" matches several {}: {}. Use the exact name or an id (teetsh_search_programme).",
                        self.type_names[level],
                        hits.iter()
                            .take(8)
                            .map(|n| format!("\"{}\" ({})", n.name, n.id))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                }
            }
        }
        Ok(None)
    }

    /// Names (and custom labels) of a stored selection, grouped by level.
    pub fn describe(&self, sel: &Value) -> Value {
        let mut out = serde_json::Map::new();
        let mut push = |level: usize, name: String| {
            if let Some(key) = LEVELS.get(level) {
                out.entry(*key)
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .unwrap()
                    .push(json!(name));
            }
        };
        for n in sel["nodes"].as_array().into_iter().flatten() {
            let id = str_of(&n["nodeId"]);
            match self.node(&id) {
                Some(node) => push(node.level, node.name.clone()),
                None => {
                    if let Some(l) = self
                        .type_ids
                        .iter()
                        .position(|t| *t == str_of(&n["typeId"]))
                    {
                        push(l, id);
                    }
                }
            }
        }
        for c in sel["customLabels"].as_array().into_iter().flatten() {
            if let Some(l) = self
                .type_ids
                .iter()
                .position(|t| *t == str_of(&c["typeId"]))
            {
                push(l, str_of(&c["label"]));
            }
        }
        Value::Object(out)
    }
}

/// Requested change, one entry per level; None = leave that level unchanged.
pub type Changes = [Option<Vec<String>>; 4];

pub fn has_changes(ch: &Changes) -> bool {
    ch.iter().any(Option::is_some)
}

/// Apply `ch` to the stored selection `cur` (may be null). `default_grades` are
/// grade names used for matching when the selection has no grade filter yet.
pub fn apply(p: &Programme, cur: &Value, ch: &Changes, default_grades: &[String]) -> Result<Value> {
    let mut grades: Vec<String> = cur["gradeFilters"]
        .as_array()
        .into_iter()
        .flatten()
        .map(str_of)
        .collect();
    if grades.is_empty() {
        grades = p.grade_ids(default_grades);
    }
    let level_of_type = |t: &str| p.type_ids.iter().position(|x| x == t);
    // Current selection per level.
    let mut nodes: Vec<Vec<String>> = vec![Vec::new(); p.type_ids.len()];
    let mut customs: Vec<Vec<Value>> = vec![Vec::new(); p.type_ids.len()];
    for n in cur["nodes"].as_array().into_iter().flatten() {
        if let Some(l) = level_of_type(&str_of(&n["typeId"])) {
            nodes[l].push(str_of(&n["nodeId"]));
        }
    }
    for c in cur["customLabels"].as_array().into_iter().flatten() {
        if let Some(l) = level_of_type(&str_of(&c["typeId"])) {
            customs[l].push(c.clone());
        }
    }

    let last = p.type_ids.len().min(LEVELS.len()) - 1;
    for level in 0..=last {
        let Some(wanted) = &ch[level] else { continue };
        nodes[level].clear();
        customs[level].clear();
        for w in wanted.iter().map(|w| w.trim()).filter(|w| !w.is_empty()) {
            // Search under the deepest upper level that has a selection.
            let scope: HashSet<&str> = (0..level)
                .rev()
                .map(|l| nodes[l].iter().map(String::as_str).collect::<HashSet<_>>())
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            let hit = match p.find(level, w, &scope, &grades)? {
                Some(n) => Some(n),
                // Not under the chosen parents: accept a unique match elsewhere.
                None if !scope.is_empty() => p.find(level, w, &HashSet::new(), &grades)?,
                None => None,
            };
            match hit {
                Some(n) => {
                    let id = n.id.clone();
                    if !nodes[level].contains(&id) {
                        nodes[level].push(id);
                    }
                    // Fill the parent levels the caller didn't set explicitly.
                    for a in p.ancestors(n) {
                        if ch.get(a.level).is_some_and(Option::is_none)
                            && !nodes[a.level].contains(&a.id)
                        {
                            nodes[a.level].push(a.id.clone());
                        }
                    }
                }
                None if level == last => customs[level].push(json!({
                    "typeId": p.type_ids[level], "label": w, "parentNodeId": null,
                })),
                None => {
                    let pool: Vec<&str> = p
                        .nodes
                        .iter()
                        .filter(|n| n.level == level)
                        .filter(|n| scope.is_empty() || p.is_under(n, &scope))
                        .map(|n| n.name.as_str())
                        .take(40)
                        .collect();
                    return Err(anyhow!(
                        "No {} \"{w}\" in {}. Available: {}",
                        p.type_names[level],
                        p.name,
                        pool.join(" | ")
                    ));
                }
            }
        }
    }

    let mut out_nodes = Vec::new();
    for (l, ids) in nodes.iter().enumerate() {
        for id in ids {
            out_nodes.push(json!({ "nodeId": id, "curriculumId": p.id, "typeId": p.type_ids[l] }));
        }
    }
    // An empty selection (not null): fiches de prep ignore `curriculum: null`.
    let custom: Vec<Value> = customs.into_iter().flatten().collect();
    Ok(json!({
        "curriculumId": p.id,
        "gradeFilters": grades,
        "nodes": out_nodes,
        "customLabels": custom,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Programme {
        let v = json!({
            "curriculum": { "id": "cur", "name": "Prog", "config": {
                "nodeTypes": [{"id":"t0","name":"Discipline"},{"id":"t1","name":"Domaine"},{"id":"t2","name":"Sous-domaine"},{"id":"t3","name":"Objectif d’apprentissage"}],
                "gradeLevels": [{"id":"gcp","name":"CP"},{"id":"gce1","name":"CE1"}] } },
            "nodes": [
                {"id":"fr","parentId":null,"typeId":"t0","name":"Français","position":0},
                {"id":"ma","parentId":null,"typeId":"t0","name":"Mathématiques","position":1},
                {"id":"lec","parentId":"fr","typeId":"t1","name":"Lecture et compréhension de l’écrit","position":0},
                {"id":"num","parentId":"ma","typeId":"t1","name":"Nombres","position":0},
                {"id":"dec","parentId":"lec","typeId":"t2","name":"Décodage","position":0},
                {"id":"o1","parentId":"dec","typeId":"t3","name":"Lire des syllabes","position":0,"gradeLevelIds":["gcp"]},
                {"id":"o2","parentId":"dec","typeId":"t3","name":"Lire des syllabes","position":1,"gradeLevelIds":["gce1"]}
            ]
        });
        Programme::from_api(&v).unwrap()
    }

    fn ch(d: Option<&[&str]>, o: Option<&[&str]>) -> Changes {
        let f = |x: Option<&[&str]>| x.map(|a| a.iter().map(|s| s.to_string()).collect());
        [f(d), None, None, f(o)]
    }

    #[test]
    fn set_and_describe() {
        let p = sample();
        let sel = apply(
            &p,
            &Value::Null,
            &ch(
                Some(&["francais"]),
                Some(&["Lire des syllabes", "Mon objectif à moi"]),
            ),
            &["CP".into()],
        )
        .unwrap();
        assert_eq!(sel["gradeFilters"], json!(["gcp"]));
        let d = p.describe(&sel);
        assert_eq!(d["discipline"], json!(["Français"]));
        // objective picked for CP, parents filled in, free text kept as custom label
        assert_eq!(d["domaine"], json!(["Lecture et compréhension de l’écrit"]));
        assert_eq!(d["sous_domaine"], json!(["Décodage"]));
        assert_eq!(
            d["objectifs"],
            json!(["Lire des syllabes", "Mon objectif à moi"])
        );
        assert!(
            sel["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n["nodeId"] == "o1")
        );
    }

    #[test]
    fn unknown_discipline_errors_and_clear() {
        let p = sample();
        assert!(apply(&p, &Value::Null, &ch(Some(&["Musique"]), None), &[]).is_err());
        let sel = apply(&p, &Value::Null, &ch(Some(&["Math"]), None), &[]).unwrap();
        assert_eq!(p.describe(&sel)["discipline"], json!(["Mathématiques"]));
        let cleared = apply(&p, &sel, &ch(Some(&[]), None), &[]).unwrap();
        assert_eq!(cleared["nodes"], json!([]));
        assert!(p.describe(&cleared).as_object().unwrap().is_empty());
    }
}
