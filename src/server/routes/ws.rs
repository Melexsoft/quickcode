use axum::{
    extract::{State, WebSocketUpgrade},
    response::Response,
};
use axum::extract::ws::{Message, WebSocket};
use std::sync::Arc;
use futures::StreamExt;

use crate::server::AppState;

/// GET /ws — WebSocket endpoint delivering the same bus events as GET /event (SSE).
pub async fn ws_events(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: WebSocket, state: Arc<AppState>) {
    let mut bus_stream = state.bus.subscribe_stream();
    loop {
        tokio::select! {
            event = bus_stream.next() => {
                match event {
                    None => break,
                    Some(e) => {
                        let json = serde_json::to_string(&e).unwrap_or_default();
                        if socket.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
            msg = socket.recv() => {
                match msg {
                    None | Some(Err(_)) => break,
                    Some(Ok(Message::Close(_))) => break,
                    _ => {} // ignore pings/text from client
                }
            }
        }
    }
}
