//! End-to-end test through the MCP protocol against the live Teetsh API.
//!
//! Needs a valid token, so it is ignored by default:
//!     cargo test --test smoke -- --ignored --nocapture
//!
//! It writes ONLY to the class named by TEST_CLASSE (default "TEST CLASSE"),
//! and checks that writes to REAL_CLASSE (default "CP") are refused by the guard.

use rmcp::{
    ServiceExt,
    model::CallToolRequestParams,
    service::{RoleClient, RunningService},
    transport::{ConfigureCommandExt, TokioChildProcess},
};
use serde_json::{Value, json};

struct Ctx {
    client: RunningService<RoleClient, ()>,
    fails: usize,
}

impl Ctx {
    async fn call(&mut self, name: &'static str, args: Value, expect_error: bool) -> Value {
        let res = self
            .client
            .call_tool(
                CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .expect("transport error");
        let text = res
            .content
            .first()
            .and_then(|c| c.as_text())
            .map(|t| t.text.clone())
            .unwrap_or_default();
        let is_err = res.is_error.unwrap_or(false);
        let bad = is_err != expect_error;
        if bad {
            self.fails += 1;
        }
        let short: String = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(200)
            .collect();
        println!(
            "{} {name}{}: {short}",
            if bad { "✗" } else { "✓" },
            if expect_error {
                " (expect refusal)"
            } else {
                ""
            }
        );
        serde_json::from_str(&text).unwrap_or(Value::String(text))
    }

    fn check(&mut self, ok: bool, what: &str) {
        if !ok {
            self.fails += 1;
            println!("✗ {what}");
        }
    }
}

#[tokio::test]
#[ignore = "hits the live Teetsh API; run with --ignored"]
async fn smoke() -> anyhow::Result<()> {
    let test = std::env::var("TEST_CLASSE").unwrap_or_else(|_| "TEST CLASSE".into());
    let real = std::env::var("REAL_CLASSE").unwrap_or_else(|_| "CP".into());
    let guard = test.clone();
    let transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_teetsh-mcp")).configure(move |cmd| {
            cmd.env("TEETSH_WRITE_SCHOOLS", &guard);
        }),
    )?;
    let client = ().serve(transport).await?;
    let tools = client.list_all_tools().await?;
    println!("{} tools", tools.len());
    let create_schema = tools
        .iter()
        .find(|t| t.name == "teetsh_create_seance")
        .map(|t| serde_json::to_value(&t.input_schema).unwrap())
        .unwrap_or_default();
    let mut t = Ctx { client, fails: 0 };
    t.check(
        [
            "discipline",
            "domaine",
            "sous_domaine",
            "objectifs",
            "materiel",
        ]
        .iter()
        .all(|k| !create_schema["properties"][k].is_null()),
        "programme/materiel fields missing from the create_seance schema",
    );

    t.call("teetsh_list_classes", json!({}), false).await;
    let tags = t
        .call("teetsh_list_matieres", json!({ "classe": test }), false)
        .await;
    t.call(
        "teetsh_get_cahier_journal",
        json!({ "classe": real, "from": "2026-11-23" }),
        false,
    )
    .await;
    t.call(
        "teetsh_get_emploi_du_temps",
        json!({ "classe": real }),
        false,
    )
    .await;

    // cahier journal on TEST
    let day = "2026-12-02";
    let created = t
        .call(
            "teetsh_create_seance",
            json!({
                "classe": test, "start": format!("{day}T09:00"), "duree_min": 45, "titre": "MCP smoke test",
                "contenu": "Découverte\n\n- point 1\n- point 2", "matiere": tags[0]["titre"],
            }),
            false,
        )
        .await;
    let sid = created["created"][0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    t.call(
        "teetsh_update_seance",
        json!({ "classe": test, "seance_id": sid, "date": day, "titre": "MCP smoke test (modifiée)", "start": format!("{day}T10:15"), "duree_min": 30 }),
        false,
    )
    .await;
    t.call(
        "teetsh_set_day_status",
        json!({ "classe": test, "date": day, "statut": "done" }),
        false,
    )
    .await;
    let read = t
        .call(
            "teetsh_get_cahier_journal",
            json!({ "classe": test, "from": day }),
            false,
        )
        .await;
    let s = &read["seances"][0];
    t.check(
        s["debut"] == "10:15"
            && s["fin"] == "10:45"
            && s["statut"] == "done"
            && s["contenu"] == "Découverte\n\n- point 1\n- point 2",
        "cahier journal readback mismatch",
    );

    // programme, matériel and formatting
    let disc = t.call("teetsh_search_programme", json!({}), false).await;
    t.check(
        disc["resultats"]
            .as_array()
            .is_some_and(|a| a.iter().any(|r| r["nom"] == "Français")),
        "programme disciplines not listed",
    );
    let found = t
        .call(
            "teetsh_search_programme",
            json!({ "recherche": "syllabes", "type": "objectif", "niveaux": ["CP"], "limit": 3 }),
            false,
        )
        .await;
    let objectif = found["resultats"][0]["nom"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    t.check(!objectif.is_empty(), "no CP objective found for 'syllabes'");
    t.call(
        "teetsh_update_seance",
        json!({ "classe": test, "seance_id": sid, "date": day,
            "objectifs": [objectif, "Mon objectif perso"],
            "materiel": ["Ardoises", "Fichier p.12"],
            "contenu": "**Important** puis *calme*\n\n<span style=\"color: #e03e2d\">x</span>" }),
        false,
    )
    .await;
    let mixed = t
        .call(
            "teetsh_get_cahier_journal",
            json!({ "classe": test, "from": day, "format": "html" }),
            false,
        )
        .await;
    t.check(
        mixed["seances"][0]["contenu"]
            == "<p><strong>Important</strong> puis <em>calme</em></p><p><span style=\"color: #e03e2d\">x</span></p>",
        "markdown + inline HTML not combined",
    );
    t.call(
        "teetsh_update_seance",
        json!({ "classe": test, "seance_id": sid, "date": day,
            "contenu": "<p><strong>Important</strong> <span style=\"color: #e03e2d\">rouge</span></p>" }),
        false,
    )
    .await;
    let read = t
        .call(
            "teetsh_get_cahier_journal",
            json!({ "classe": test, "from": day, "format": "html" }),
            false,
        )
        .await;
    let s = &read["seances"][0];
    t.check(
        s["programme"]["discipline"] == json!(["Français"])
            && s["programme"]["objectifs"] == json!([objectif, "Mon objectif perso"])
            && s["materiel"] == json!(["Ardoises", "Fichier p.12"])
            && s["contenu"]
                .as_str()
                .is_some_and(|c| c.contains("color: #e03e2d") && c.contains("<strong>")),
        "programme/matériel/format readback mismatch",
    );
    t.call(
        "teetsh_update_seance",
        json!({ "classe": test, "seance_id": sid, "date": day, "discipline": ["Musique inexistante"] }),
        true,
    )
    .await;
    let cleared = t
        .call(
            "teetsh_update_seance",
            json!({ "classe": test, "seance_id": sid, "date": day, "discipline": [], "domaine": [], "sous_domaine": [], "objectifs": [], "materiel": [] }),
            false,
        )
        .await;
    t.check(
        cleared["updated"]["programme"]["discipline"] == json!([])
            && cleared["updated"]["programme"]["objectifs"] == json!([])
            && cleared["updated"]["materiel"] == json!([]),
        "programme/matériel not cleared",
    );

    t.call(
        "teetsh_delete_seance",
        json!({ "classe": test, "seance_id": sid }),
        false,
    )
    .await;
    let after = t
        .call(
            "teetsh_get_cahier_journal",
            json!({ "classe": test, "from": day }),
            false,
        )
        .await;
    t.check(
        after["seances"].as_array().is_some_and(|a| a.is_empty()),
        "séance not deleted",
    );

    // guard: writes to the real class must be refused
    t.call("teetsh_create_seance", json!({ "classe": real, "start": format!("{day}T09:00"), "duree_min": 5, "titre": "should not exist" }), true).await;
    t.call(
        "teetsh_add_eleves",
        json!({ "classe": real, "eleves": [{ "prenom": "X", "nom": "Y" }] }),
        true,
    )
    .await;

    // élèves on TEST
    let added = t.call("teetsh_add_eleves", json!({ "classe": test, "eleves": [{ "prenom": "Alice", "nom": "Mcp", "genre": "F" }] }), false).await;
    let eid = added["added"][0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    t.call(
        "teetsh_update_eleve",
        json!({ "classe": test, "eleve_id": eid, "commentaire": "test MCP" }),
        false,
    )
    .await;
    let list = t
        .call("teetsh_list_eleves", json!({ "classe": test }), false)
        .await;
    t.check(
        list[0]["commentaire"] == "test MCP",
        "élève update not visible",
    );
    t.call(
        "teetsh_delete_eleve",
        json!({ "classe": test, "eleve_id": eid }),
        false,
    )
    .await;

    // séquences (account-wide): throwaway, then delete
    let seq = t
        .call(
            "teetsh_create_sequence",
            json!({ "titre": "MCP smoke test séquence", "niveaux": ["CP"] }),
            false,
        )
        .await;
    let seq_id = seq["id"].as_str().unwrap_or_default().to_string();
    let fiche = t
        .call(
            "teetsh_create_fiche_de_prep",
            json!({ "sequence_id": seq_id, "titre": "Séance 1", "discipline": ["Mathématiques"], "materiel": ["Cubes"], "phases": [
                { "titre": "Découverte", "duree_min": 15, "contenu": "Lecture de l'album" },
                { "titre": "Trace écrite", "duree_min": 10 } ] }),
            false,
        )
        .await;
    t.check(
        fiche["created"]["duree_totale_min"] == 25
            && fiche["created"]["programme"]["discipline"] == json!(["Mathématiques"])
            && fiche["created"]["materiel"] == json!(["Cubes"]),
        "fiche phases not saved",
    );
    let fid = fiche["created"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    t.call(
        "teetsh_update_fiche_de_prep",
        json!({ "sequence_id": seq_id, "fiche_id": fid, "titre": "Séance 1 (v2)" }),
        false,
    )
    .await;
    t.call(
        "teetsh_update_sequence",
        json!({ "sequence_id": seq_id, "titre": "MCP smoke test séquence (v2)" }),
        false,
    )
    .await;
    let got = t
        .call(
            "teetsh_get_sequence",
            json!({ "sequence_id": seq_id }),
            false,
        )
        .await;
    t.check(
        got["titre"] == "MCP smoke test séquence (v2)"
            && got["fiches_de_prep"][0]["titre"] == "Séance 1 (v2)"
            && got["fiches_de_prep"][0]["phases"][0]["contenu"] == "Lecture de l'album",
        "séquence readback mismatch",
    );
    t.call(
        "teetsh_delete_sequence",
        json!({ "sequence_id": seq_id }),
        false,
    )
    .await;

    // standalone fiche, first with the programme picker, then with the older free-text fields
    let solo = t
        .call(
            "teetsh_create_fiche_de_prep",
            json!({ "titre": "MCP smoke fiche seule", "niveaux": ["CP"], "discipline": ["Français"], "objectifs": ["Objectif libre"] }),
            false,
        )
        .await;
    let solo_id = solo["created"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    t.check(
        solo["created"]["programme"]["discipline"] == json!(["Français"])
            && solo["created"]["programme"]["objectifs"] == json!(["Objectif libre"]),
        "standalone fiche programme mismatch",
    );
    let cleared = t
        .call(
            "teetsh_update_fiche_de_prep",
            json!({ "fiche_id": solo_id, "discipline": [], "domaine": [], "sous_domaine": [], "objectifs": [] }),
            false,
        )
        .await;
    t.check(
        cleared["updated"]["programme"]["discipline"] == json!([]),
        "fiche programme not cleared",
    );
    t.call(
        "teetsh_delete_fiche_de_prep",
        json!({ "fiche_id": solo_id }),
        false,
    )
    .await;

    // Older fiches keep the four fields as free text (curriculum null): create one like that.
    let old = t
        .call(
            "teetsh_api_request",
            json!({ "method": "POST", "path": "/fiches-de-prep", "body": {
                "title": "MCP smoke fiche ancienne", "niveaux": ["CP"], "attachments": [], "materials": [],
                "matiere": ["Mathématiques"], "domaine": ["Nombres et calculs"], "competence": [], "goals": [],
                "cycle": "Cycle 2", "phases": [], "curriculum": null, "folderId": null } }),
            false,
        )
        .await;
    let solo_id = old["id"].as_str().unwrap_or_default().to_string();
    t.call(
        "teetsh_update_fiche_de_prep",
        json!({ "fiche_id": solo_id, "sous_domaine": ["Calculer avec des nombres entiers"], "objectifs": ["Ajouter 10"], "materiel": ["Cubes"] }),
        false,
    )
    .await;
    let got = t
        .call(
            "teetsh_get_fiche_de_prep",
            json!({ "fiche_id": solo_id }),
            false,
        )
        .await;
    let raw = t
        .call(
            "teetsh_api_request",
            json!({ "method": "GET", "path": format!("/fiches-de-prep/{solo_id}") }),
            false,
        )
        .await;
    t.check(
        got["programme"]
            == json!({ "discipline": ["Mathématiques"], "domaine": ["Nombres et calculs"],
                "sous_domaine": ["Calculer avec des nombres entiers"], "objectifs": ["Ajouter 10"] })
            && got["materiel"] == json!(["Cubes"])
            && raw["curriculum"].is_null(),
        "free-text programme fields not edited in place",
    );
    t.call(
        "teetsh_delete_fiche_de_prep",
        json!({ "fiche_id": solo_id }),
        false,
    )
    .await;

    // raw API
    let p = t
        .call("teetsh_class_api_path", json!({ "classe": test }), false)
        .await;
    t.call(
        "teetsh_api_request",
        json!({ "method": "GET", "path": format!("{}/periodes", p["path"].as_str().unwrap()) }),
        false,
    )
    .await;
    let rp = t
        .call("teetsh_class_api_path", json!({ "classe": real }), false)
        .await;
    t.call(
        "teetsh_api_request",
        json!({ "method": "POST", "path": format!("{}/cahier-journal/seances", rp["path"].as_str().unwrap()), "body": { "seances": [] } }),
        true,
    )
    .await;

    let fails = t.fails;
    t.client.cancel().await?;
    assert_eq!(fails, 0, "{fails} smoke-test failure(s)");
    println!("\nALL OK");
    Ok(())
}
