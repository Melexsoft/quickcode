use axum::{
    extract::{Query, State},
    response::{sse::Event, Sse},
};
use futures::StreamExt;
use serde::Deserialize;
use std::sync::Arc;

use crate::server::AppState;

#[derive(Deserialize)]
pub struct DirectoryParam {
    pub directory: Option<String>,
}

/// GET /event — subscribe to all bus events as SSE
pub async fn sse_events(
    State(state): State<Arc<AppState>>,
    Query(_params): Query<DirectoryParam>,
) -> Sse<impl futures::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let bus_stream = state.bus.subscribe_stream();

    let sse_stream = bus_stream.map(|event| {
        let data = serde_json::to_string(&event).unwrap_or_default();
        Ok::<Event, std::convert::Infallible>(Event::default().data(data))
    });

    Sse::new(sse_stream).keep_alive(
        axum::response::sse::KeepAlive::new()
            .interval(std::time::Duration::from_secs(15))
            .text("keep-alive"),
    )
}
