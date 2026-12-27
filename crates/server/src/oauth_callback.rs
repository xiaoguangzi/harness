use anyhow::{Context, Result, bail};
use axum::{
    Router,
    extract::Query,
    http::{HeaderMap, StatusCode},
    routing::get,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, sync::oneshot};

pub async fn callback(listener: TcpListener, state: &str) -> Result<HashMap<String, String>> {
    let host = listener.local_addr()?.to_string();
    let state = state.to_owned();
    let (tx, rx) = oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(tx)));
    let app = Router::new().route(
        "/callback",
        get(
            move |headers: HeaderMap, Query(query): Query<HashMap<String, String>>| async move {
                if headers.get("host").and_then(|h| h.to_str().ok()) != Some(&host)
                    || query.get("state") != Some(&state)
                    || (!query.contains_key("code") && !query.contains_key("error"))
                {
                    return (StatusCode::BAD_REQUEST, "Invalid callback.");
                }
                if let Some(tx) = sender.lock().unwrap().take() {
                    let _ = tx.send(query);
                }
                (
                    StatusCode::OK,
                    "Return to Harness to check the result. You can close this tab.",
                )
            },
        ),
    );
    let (stop, stopped) = oneshot::channel();
    let server = axum::serve(listener, app).with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let wait = async {
        let params = rx.await?;
        let _ = stop.send(());
        Ok::<_, anyhow::Error>(params)
    };
    // Bound graceful shutdown too: a stray idle connection must not hold
    // up a successful login. Dropping this future closes the listener.
    let mut server = std::pin::pin!(std::future::IntoFuture::into_future(server));
    let params = tokio::select! {
        result = &mut server => { result?; bail!("callback listener stopped"); }
        result = tokio::time::timeout(Duration::from_secs(300), wait) => result.context("sign-in timed out")??,
    };
    let _ = tokio::time::timeout(Duration::from_secs(1), server).await;
    Ok(params)
}
