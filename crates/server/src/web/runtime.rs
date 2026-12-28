//! Protocol v1 has a separate cursor from the transcript. Reading a snapshot,
//! waiting or cancelling never takes the agent (model) mutex.
use super::*;
use harness_core::runtime::{TaskEvent, TaskManager, TaskView, VERSION, WaitMode, WaitOutcome};
use std::{collections::VecDeque, time::Duration};

fn manager(state: &AppState, id: u64) -> ApiResult<Arc<TaskManager>> {
    Ok(find_task(state, id)?.runtime.manager().clone())
}

pub(super) async fn snapshot(
    State(state): State<Shared>,
    Path(id): Path<u64>,
) -> ApiResult<Json<Value>> {
    let manager = manager(&state, id)?;
    let snapshot = manager.snapshot();
    manager.flush().await.map_err(bad_request)?;
    let mut result = json!(&snapshot);
    result["processes"] = json!(
        snapshot
            .tasks
            .iter()
            .filter(|t| !t.state.terminal()
                && t.handle.as_deref().is_some_and(|h| h.starts_with("shell_")))
            .collect::<Vec<_>>()
    );
    Ok(Json(result))
}

pub(super) async fn metrics(
    State(state): State<Shared>,
    Path(id): Path<u64>,
) -> ApiResult<Json<Value>> {
    let manager = manager(&state, id)?;
    Ok(Json(json!({"v": VERSION, "metrics": manager.metrics()})))
}

fn missing() -> (StatusCode, Json<Value>) {
    api_error(StatusCode::NOT_FOUND, "unknown runtime task")
}

pub(super) async fn output(
    State(state): State<Shared>,
    Path((id, task)): Path<(u64, String)>,
) -> ApiResult<Json<Value>> {
    let output = manager(&state, id)?
        .process_output(&task)
        .map_err(|_| missing())?;
    Ok(Json(
        json!({"v": VERSION, "task_id": task, "output": output}),
    ))
}

pub(super) async fn cancel(
    State(state): State<Shared>,
    Path((id, task)): Path<(u64, String)>,
) -> ApiResult<Json<TaskView>> {
    // The client may request cancellation, never override the tool policy.
    let manager = manager(&state, id)?;
    let view = manager.cancel(&task).ok_or_else(missing)?;
    manager.flush().await.map_err(bad_request)?;
    Ok(Json(view))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Recover {
    task_id: String,
    action: String,
}

pub(super) async fn recover(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    Json(request): Json<Recover>,
) -> ApiResult<Json<TaskView>> {
    let manager = manager(&state, id)?;
    let view = match request.action.as_str() {
        "adopt" => find_task(&state, id)?
            .runtime
            .adopt(&request.task_id)
            .map_err(bad_request)?,
        "acknowledge" => manager.acknowledge(&request.task_id).map_err(bad_request)?,
        _ => return Err(bad_request("unknown runtime recovery action")),
    };
    manager.flush().await.map_err(bad_request)?;
    Ok(Json(view))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Wait {
    task_ids: Vec<String>,
    #[serde(default)]
    mode: WaitMode,
    timeout_ms: Option<u64>,
}

pub(super) async fn wait(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    Json(request): Json<Wait>,
) -> ApiResult<Json<WaitOutcome>> {
    let ids = &request.task_ids;
    if !(1..=64).contains(&ids.len())
        || ids.iter().collect::<std::collections::HashSet<_>>().len() != ids.len()
    {
        return Err(bad_request("expected 1 to 64 different task_ids"));
    }
    let timeout = Duration::from_millis(request.timeout_ms.unwrap_or(30_000).min(600_000));
    let manager = manager(&state, id)?;
    let result = manager
        .wait(ids, request.mode, timeout)
        .await
        .ok_or_else(missing)?;
    manager.flush().await.map_err(bad_request)?;
    Ok(Json(result))
}

pub(super) async fn events(
    State(state): State<Shared>,
    Path(id): Path<u64>,
    Query(query): Query<EventsQuery>,
    headers: HeaderMap,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let manager = manager(&state, id)?;
    let after = headers
        .get("last-event-id")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<u64>().ok())
        .or(query.after.map(|n| n as u64))
        .unwrap_or_default();
    let cursor = (
        Arc::downgrade(&manager),
        manager.subscribe(),
        after,
        VecDeque::<Arc<TaskEvent>>::new(),
    );
    let stream = futures::stream::unfold(
        cursor,
        |(weak, mut changes, mut after, mut batch)| async move {
            loop {
                if let Some(event) = batch.pop_front() {
                    after = event.seq;
                    let frame = Event::default()
                        .id(after.to_string())
                        .json_data(&*event)
                        .ok()?;
                    return Some((Ok(frame), (weak, changes, after, batch)));
                }
                changes.borrow_and_update();
                {
                    let manager = weak.upgrade()?;
                    match manager.replay(after) {
                        None => {
                            let snapshot = manager.snapshot();
                            after = snapshot.seq;
                            let data = json!({"v": VERSION, "type": "runtime.reset", "seq": after,
                            "at": harness_core::runtime::now_ms(), "session_id": snapshot.session_id, "snapshot": snapshot});
                            let frame = Event::default()
                                .id(after.to_string())
                                .json_data(data)
                                .ok()?;
                            return Some((Ok(frame), (weak, changes, after, batch)));
                        }
                        Some(events) if !events.is_empty() => {
                            batch = events.into();
                            continue;
                        }
                        _ => {}
                    }
                }
                changes.changed().await.ok()?;
            }
        },
    );
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}
