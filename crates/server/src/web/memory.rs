//! The user's side of memory: see, edit and delete what is saved, and turn it
//! off. The model has tools of its own (`harness_core::memory`).
mod learning;
use super::*;
use harness_core::memory::{self, Conflict, Draft, Kind, Scope, Store};
pub(super) use learning::{forget_source, recall, snapshot, start};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/memory", get(list).put(save))
        .route("/api/memory/forget", post(learning::forget))
        .route("/api/memory/run", post(learning::run))
        .route("/api/memory/learning", post(configure))
        .route("/api/memory/delete", post(remove))
        .route("/api/memory/enabled", post(enable))
}

fn store() -> ApiResult<Store> {
    Store::here().ok_or_else(|| api_error(StatusCode::NOT_FOUND, "没有可保存记忆的主目录"))
}

fn failed(e: anyhow::Error) -> (StatusCode, Json<Value>) {
    if e.is::<Conflict>() {
        api_error(
            StatusCode::CONFLICT,
            "记忆已被更新，请复制需要的内容，取消后重新编辑",
        )
    } else {
        bad_request(format!("{e:#}"))
    }
}

async fn list(State(state): State<Shared>) -> ApiResult<Json<Value>> {
    let store = store()?;
    Ok(Json(json!({
        "enabled": memory::enabled(),
        "learning":state.history.as_ref().map(|h|learning::status(h)).transpose().map_err(failed)?,
        "project": store.project,
        "folders": { "user": store.dir(Scope::User), "project": store.dir(Scope::Project) },
        "memories": store.list(),
    })))
}

/// The memory the user opened, as they saw it.
#[derive(Deserialize)]
struct Seen {
    scope: Scope,
    id: String,
    version: String,
}

#[derive(Deserialize)]
struct Edit {
    memory: Draft,
    original: Option<Seen>,
}

async fn save(Json(edit): Json<Edit>) -> ApiResult<Json<Value>> {
    let original = edit
        .original
        .as_ref()
        .map(|o| (o.scope, o.id.as_str(), o.version.as_str()));
    let saved = store()?.edit(&edit.memory, original).map_err(failed)?;
    Ok(Json(json!(saved)))
}

async fn remove(Json(seen): Json<Seen>) -> ApiResult<Json<Value>> {
    store()?
        .delete(seen.scope, &seen.id, Some(&seen.version))
        .map_err(failed)?;
    Ok(Json(json!({"deleted": true})))
}

#[derive(Deserialize)]
struct Enable {
    enabled: bool,
}

/// Applies to the conversations started from now on.
async fn enable(State(state): State<Shared>, Json(req): Json<Enable>) -> ApiResult<Json<Value>> {
    settings::edit(|root| {
        root.insert("memory".into(), req.enabled.into());
        Ok(())
    })
    .map_err(bad_request)?;
    memory::set_enabled(req.enabled);
    list(State(state)).await
}

/// Moves what earlier versions kept into memory files, once: the notes in
/// the database (which stay there, marked as replaced) and the workspace's
/// own `MEMORY.md`. `workspace` is the id its folder had.
pub fn import(home: &std::path::Path, workspace: &str) -> Result<()> {
    let cwd = std::env::current_dir()?;
    import_into(
        &Store::at(home, &cwd),
        home,
        &cwd.display().to_string(),
        workspace,
    )
}

fn import_into(store: &Store, home: &std::path::Path, cwd: &str, workspace: &str) -> Result<()> {
    use rusqlite::{Connection, params};
    let folder = home.join("memory/workspaces").join(workspace);
    let file = folder.join("MEMORY.md");
    if let Ok(text) = std::fs::read_to_string(&file) {
        if !text.trim().is_empty() {
            add(store, "工作区说明", Kind::Project, &text)?;
        }
        std::fs::remove_file(&file)?;
    }
    let _ = std::fs::remove_file(folder.join(".memory.lock"));
    // Both only go if nothing else is in them.
    let _ = std::fs::remove_dir(&folder);
    let _ = std::fs::remove_dir(home.join("memory/workspaces"));

    let mut db = Connection::open(home.join("data.db"))?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if !tx
        .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='project_notes'")?
        .exists([])?
    {
        return Ok(());
    }
    // Oldest first, so that the files sort by age as the notes did.
    let notes = tx
        .prepare(
            "SELECT n.id,n.project,n.title,n.kind,n.body FROM project_notes n
             LEFT JOIN project_preferences p ON p.cwd=n.cwd AND p.project=n.project
             WHERE n.cwd=? AND n.active=1 AND ifnull(p.enabled,1)=1 ORDER BY n.id",
        )?
        .query_map([cwd], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, project, title, kind, body) in &notes {
        let kind = match kind.as_str() {
            "feedback" | "preference" => Kind::Feedback,
            "reference" => Kind::Reference,
            _ => Kind::Project,
        };
        // One that is refused now, say for a key in it, stays in the database.
        if let Err(e) = add(store, title, kind, body) {
            eprintln!("memory not imported: {title}: {e:#}");
            continue;
        }
        tx.execute("UPDATE project_notes SET active=0 WHERE id=?", params![id])?;
        // The copy earlier versions wrote for reading, unless it was edited.
        let key = harness_workspace::files::digest(format!("{cwd}\0{project}").as_bytes());
        let copies = home.join("memory/projects").join(key);
        let copy = copies.join(format!("note-{id}.md"));
        if std::fs::read_to_string(&copy).is_ok_and(|text| text == format!("# {title}\n\n{body}\n"))
        {
            std::fs::remove_file(&copy)?;
        }
        let _ = std::fs::remove_file(copies.join("MEMORY.md"));
        let _ = std::fs::remove_dir(&copies);
    }
    let _ = std::fs::remove_dir(home.join("memory/projects"));
    tx.commit()?;
    Ok(())
}

/// Saves an imported note under `title`, or a numbered one if it is taken by
/// another text.
fn add(store: &Store, title: &str, kind: Kind, body: &str) -> Result<()> {
    let title = crate::util::ellipsize(title.trim(), 70);
    for n in 1.. {
        let name = if n == 1 {
            title.clone()
        } else {
            format!("{title} {n}")
        };
        match store.get(&name, Some(Scope::Project)) {
            Some(taken) if taken.body == body.trim() => return Ok(()),
            Some(_) => continue,
            None => {}
        }
        store.save(&Draft {
            scope: Scope::Project,
            name,
            description: memory::describe(body),
            kind,
            body: body.into(),
        })?;
        break;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_notes_become_files_once() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let old = home.join("memory/workspaces/ws");
        let copies = home
            .join("memory/projects")
            .join(harness_workspace::files::digest(b"/w\0p"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&copies).unwrap();
        std::fs::write(old.join("MEMORY.md"), "use Chinese\n").unwrap();
        std::fs::write(copies.join("MEMORY.md"), "index").unwrap();
        std::fs::write(copies.join("note-1.md"), "# Port\n\nold\n").unwrap();
        std::fs::write(copies.join("note-2.md"), "edited by hand").unwrap();
        let db = rusqlite::Connection::open(home.join("data.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE project_preferences(cwd,project,enabled);
             CREATE TABLE project_notes(id INTEGER PRIMARY KEY,cwd,project,title,kind,body,active);
             INSERT INTO project_preferences VALUES('/w','off',0);
             INSERT INTO project_notes VALUES
              (1,'/w','p','Port','feedback','old',1),(2,'/w','p','Theme','decision','dark',1),
              (3,'/w','q','port','decision','another',1),(4,'/w','p','Gone','decision','x',0),
              (5,'/w','off','Off','decision','x',1),(6,'/else','p','Else','decision','x',1);",
        )
        .unwrap();
        let store = Store::at(&home, dir.path());
        for _ in 0..2 {
            import_into(&store, &home, "/w", "ws").unwrap();
            let mut names: Vec<_> = store.list().into_iter().map(|m| (m.name, m.body)).collect();
            names.sort();
            let expected = [
                ("Port", "old"),
                ("Theme", "dark"),
                ("port 2", "another"),
                ("工作区说明", "use Chinese"),
            ];
            assert_eq!(names, expected.map(|(a, b)| (a.to_string(), b.to_string())));
        }
        assert_eq!(store.get("port", None).unwrap().kind, Kind::Feedback);
        assert!(!old.exists() && !copies.join("note-1.md").exists());
        assert!(copies.join("note-2.md").exists());
        let left: i64 = db
            .query_row("SELECT count(*) FROM project_notes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 6);
    }
}

#[derive(Deserialize)]
struct LearningConfig {
    enabled: bool,
    model: Option<String>,
    limit: u32,
}
async fn configure(
    State(state): State<Shared>,
    Json(req): Json<LearningConfig>,
) -> ApiResult<Json<Value>> {
    settings::edit(|root| {
        root.insert("memory_learning".into(), req.enabled.into());
        root.insert("memory_daily_limit".into(), req.limit.into());
        root.insert("memory_model".into(), json!(req.model));
        Ok(())
    })
    .map_err(bad_request)?;
    list(State(state)).await
}
