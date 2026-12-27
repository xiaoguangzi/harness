//! Persisted user-created tasks. Only an open workspace server dispatches them,
//! using the normal conversation entry point and its normal permission checks.
use super::*;
use anyhow::ensure;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use std::{collections::HashMap, path::Path as FsPath, sync::Weak, time::Duration};

const MAX_TASKS: usize = 100;
const LEASE_SECONDS: u64 = 30;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Debug, Serialize)]
pub struct Schedule {
    pub id: String,
    pub version: u64,
    pub title: String,
    pub prompt: String,
    pub model: Option<String>,
    pub next_run_at: u64,
    pub interval_seconds: Option<u64>,
    pub enabled: bool,
    pub created_at: u64,
    pub updated_at: u64,
    pub last_run_at: Option<u64>,
    pub last_task_id: Option<u64>,
    pub last_session_id: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Clone, Deserialize)]
struct Input {
    title: String,
    prompt: String,
    model: Option<String>,
    next_run_at: u64,
    interval_seconds: Option<u64>,
    #[serde(default = "enabled")]
    enabled: bool,
}
fn enabled() -> bool {
    true
}

impl Input {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.title.trim().is_empty() && self.title.len() <= 1024,
            "任务名称需为 1 到 1024 字节"
        );
        ensure!(
            !self.prompt.trim().is_empty() && self.prompt.len() <= 32768,
            "任务指令需为 1 到 32768 字节"
        );
        ensure!(
            self.model
                .as_ref()
                .is_none_or(|m| !m.trim().is_empty() && m.len() <= 512),
            "模型名称无效"
        );
        ensure!(
            self.next_run_at > 0 && self.next_run_at <= MAX_SAFE_INTEGER,
            "执行时间无效"
        );
        ensure!(
            self.interval_seconds
                .is_none_or(|n| (60..=MAX_SAFE_INTEGER).contains(&n)),
            "重复间隔至少 60 秒"
        );
        ensure!(
            !self.title.contains('\0') && !self.prompt.contains('\0'),
            "任务内容必须是文本"
        );
        Ok(())
    }
}

pub struct Store {
    db: Mutex<Connection>,
    workspace: String,
    owner: String,
    active: Mutex<HashMap<String, u64>>,
}

fn schedule(row: &Row<'_>) -> rusqlite::Result<Schedule> {
    let natural = |key| -> rusqlite::Result<u64> {
        let value: i64 = row.get(key)?;
        u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, value))
    };
    let optional = |key| -> rusqlite::Result<Option<u64>> {
        let value: Option<i64> = row.get(key)?;
        value
            .map(|n| u64::try_from(n).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, n)))
            .transpose()
    };
    Ok(Schedule {
        id: row.get("id")?,
        version: natural("version")?,
        title: row.get("title")?,
        prompt: row.get("prompt")?,
        model: row.get("model")?,
        next_run_at: natural("next_run_at")?,
        interval_seconds: optional("interval_seconds")?,
        enabled: row.get("enabled")?,
        created_at: natural("created_at")?,
        updated_at: natural("updated_at")?,
        last_run_at: optional("last_run_at")?,
        last_task_id: optional("live_task_id")?,
        last_session_id: row.get("last_session_id")?,
        last_error: row.get("last_error")?,
    })
}

impl Store {
    pub fn open(home: &FsPath, workspace: String) -> Result<Self> {
        let db = Connection::open(home.join("data.db"))?;
        db.busy_timeout(Duration::from_secs(2))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS scheduled_tasks(
                id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, version INTEGER NOT NULL,
                title TEXT NOT NULL, prompt TEXT NOT NULL, model TEXT,
                next_run_at INTEGER NOT NULL, interval_seconds INTEGER, enabled INTEGER NOT NULL,
                created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
                last_run_at INTEGER, last_task_id INTEGER, last_session_id TEXT, last_error TEXT,
                last_owner TEXT, running_owner TEXT, running_until INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS scheduled_workspace ON scheduled_tasks(workspace_id,enabled,next_run_at);",
        )?;
        Ok(Self {
            db: Mutex::new(db),
            workspace,
            owner: crate::util::random_token(),
            active: Mutex::default(),
        })
    }

    fn select() -> &'static str {
        "SELECT *, CASE WHEN last_owner=?2 THEN last_task_id ELSE NULL END AS live_task_id
         FROM scheduled_tasks WHERE workspace_id=?1"
    }

    pub fn list(&self) -> Result<Vec<Schedule>> {
        let db = self.db.lock().unwrap();
        let mut stmt = db.prepare(&format!(
            "{} ORDER BY created_at DESC,id DESC",
            Self::select()
        ))?;
        Ok(stmt
            .query_map(params![self.workspace, self.owner], schedule)?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn get(&self, id: &str) -> Result<Schedule> {
        let db = self.db.lock().unwrap();
        Ok(db.query_row(
            &format!("{} AND id=?3", Self::select()),
            params![self.workspace, self.owner, id],
            schedule,
        )?)
    }

    fn create(&self, input: Input, now: u64) -> Result<Schedule> {
        input.validate()?;
        ensure!(input.next_run_at > now, "请选择未来的执行时间");
        let id = crate::util::random_token();
        {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let count: i64 = tx.query_row(
                "SELECT count(*) FROM scheduled_tasks WHERE workspace_id=?",
                [&self.workspace],
                |r| r.get(0),
            )?;
            ensure!(
                count < MAX_TASKS as i64,
                "每个工作区最多保留 100 个定时任务"
            );
            tx.execute(
                "INSERT INTO scheduled_tasks(id,workspace_id,version,title,prompt,model,next_run_at,interval_seconds,enabled,created_at,updated_at)
                 VALUES(?,?,1,?,?,?,?,?,?,?,?)",
                params![id, self.workspace, input.title.trim(), input.prompt.trim(), input.model, input.next_run_at as i64, input.interval_seconds.map(|n| n as i64), input.enabled, now as i64, now as i64],
            )?;
            tx.commit()?;
        }
        self.get(&id)
    }

    fn update(&self, id: &str, version: u64, input: Input, now: u64) -> Result<Option<Schedule>> {
        input.validate()?;
        let changed = self.db.lock().unwrap().execute(
            "UPDATE scheduled_tasks SET version=version+1,title=?,prompt=?,model=?,next_run_at=?,interval_seconds=?,enabled=?,updated_at=?
             WHERE id=? AND workspace_id=? AND version=?",
            params![input.title.trim(), input.prompt.trim(), input.model, input.next_run_at as i64, input.interval_seconds.map(|n| n as i64), input.enabled, now as i64, id, self.workspace, version as i64],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get(id).map(Some)
    }

    fn remove(&self, id: &str, version: u64) -> Result<bool> {
        Ok(self.db.lock().unwrap().execute(
            "DELETE FROM scheduled_tasks WHERE id=? AND workspace_id=? AND version=?",
            params![id, self.workspace, version as i64],
        )? == 1)
    }

    /// Claim one due slot atomically. A once-only task is disabled before launch.
    /// Repeating tasks skip elapsed slots, so reopening never starts a backlog.
    fn claim(&self, now: u64) -> Result<Option<Schedule>> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let due = tx.query_row(
            &format!("{} AND enabled=1 AND next_run_at<=?3 AND running_until<?3 ORDER BY next_run_at,id LIMIT 1", Self::select()),
            params![self.workspace, self.owner, now as i64], schedule,
        ).optional()?;
        let Some(mut due) = due else { return Ok(None) };
        let next = due.interval_seconds.and_then(|interval| {
            let slots = now.saturating_sub(due.next_run_at) / interval + 1;
            due.next_run_at
                .checked_add(slots.checked_mul(interval)?)
                .filter(|n| *n <= i64::MAX as u64)
        });
        tx.execute(
            "UPDATE scheduled_tasks SET version=version+1, enabled=?, next_run_at=?, last_run_at=?,
             updated_at=?, running_owner=?, running_until=?, last_error=NULL WHERE id=? AND workspace_id=?",
            params![next.is_some(), next.unwrap_or(due.next_run_at) as i64, now as i64, now as i64, self.owner, now.saturating_add(LEASE_SECONDS) as i64, due.id, self.workspace],
        )?;
        tx.commit()?;
        due.version += 1;
        due.next_run_at = next.unwrap_or(due.next_run_at);
        due.enabled = next.is_some();
        due.last_run_at = Some(now);
        Ok(Some(due))
    }

    fn dispatched(&self, id: &str, result: &ApiResult<Json<Value>>) -> Result<()> {
        let (task, live_task, session, error) = match result {
            Ok(Json(summary)) => {
                let task = summary["id"].as_u64();
                (
                    task.map(|n| n as i64),
                    task,
                    summary["session_id"].as_str().map(String::from),
                    None,
                )
            }
            Err((_, Json(error))) => (
                None,
                None,
                None,
                Some(
                    error["error"]
                        .as_str()
                        .unwrap_or("无法创建定时会话")
                        .chars()
                        .take(2000)
                        .collect::<String>(),
                ),
            ),
        };
        let changed = self.db.lock().unwrap().execute(
            "UPDATE scheduled_tasks SET last_task_id=?,last_session_id=?,last_owner=?,last_error=?,
             running_until=CASE WHEN ? IS NULL THEN 0 ELSE running_until END
             WHERE id=? AND workspace_id=? AND running_owner=?",
            params![
                task,
                session,
                self.owner,
                error,
                task,
                id,
                self.workspace,
                self.owner
            ],
        )?;
        if changed == 1
            && let Some(task) = live_task
        {
            self.active.lock().unwrap().insert(id.into(), task);
        }
        Ok(())
    }

    fn renew(&self, tasks: &BTreeMap<u64, Arc<Task>>, now: u64) -> Result<()> {
        let mut active = self.active.lock().unwrap();
        let db = self.db.lock().unwrap();
        let mut completed = Vec::new();
        for (id, task) in active.iter() {
            let running = tasks.get(task).is_some_and(|t| t.is_active());
            db.execute(
                "UPDATE scheduled_tasks SET running_until=? WHERE id=? AND workspace_id=? AND running_owner=?",
                params![if running { now.saturating_add(LEASE_SECONDS) as i64 } else { 0_i64 }, id, self.workspace, self.owner],
            )?;
            if !running {
                completed.push(id.clone());
            }
        }
        for id in completed {
            active.remove(&id);
        }
        Ok(())
    }
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/schedules", get(list).post(create))
        .route(
            "/api/schedules/{id}",
            axum::routing::put(update).delete(remove),
        )
}
fn store(state: &AppState) -> ApiResult<Arc<Store>> {
    state
        .schedules
        .clone()
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "此入口没有定时任务"))
}
async fn list(State(state): State<Shared>) -> ApiResult<Json<Vec<Schedule>>> {
    store(&state)?.list().map(Json).map_err(bad_request)
}
async fn create(
    State(state): State<Shared>,
    Json(input): Json<Input>,
) -> ApiResult<Json<Schedule>> {
    store(&state)?
        .create(input, crate::session::now())
        .map(Json)
        .map_err(bad_request)
}
#[derive(Deserialize)]
struct Update {
    version: u64,
    #[serde(flatten)]
    input: Input,
}
async fn update(
    State(state): State<Shared>,
    Path(id): Path<String>,
    Json(input): Json<Update>,
) -> ApiResult<Json<Schedule>> {
    store(&state)?
        .update(&id, input.version, input.input, crate::session::now())
        .map_err(bad_request)?
        .map(Json)
        .ok_or_else(|| api_error(StatusCode::CONFLICT, "定时任务已更新，请刷新后重试"))
}
#[derive(Deserialize)]
struct Version {
    version: u64,
}
async fn remove(
    State(state): State<Shared>,
    Path(id): Path<String>,
    Query(input): Query<Version>,
) -> ApiResult<Json<Value>> {
    if !store(&state)?
        .remove(&id, input.version)
        .map_err(bad_request)?
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            "定时任务已更新，请刷新后重试",
        ));
    }
    Ok(Json(json!({})))
}

pub async fn run(state: Weak<AppState>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let Some(state) = state.upgrade() else { return };
        let Some(store) = state.schedules.clone() else {
            return;
        };
        let now = crate::session::now();
        if let Err(e) = store.renew(&state.tasks.lock().unwrap(), now) {
            eprintln!("schedule refresh failed ({e})");
            continue;
        }
        // One dispatch per tick keeps a large saved list from blocking startup.
        match store.claim(now) {
            Ok(Some(due)) => {
                let result =
                    super::start_scheduled_task(state, due.title, due.prompt, due.model).await;
                if let Err(e) = store.dispatched(&due.id, &result) {
                    eprintln!("schedule result failed ({e})");
                }
            }
            Ok(None) => (),
            Err(e) => eprintln!("schedule dispatch failed ({e})"),
        }
    }
}
