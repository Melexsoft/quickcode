use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::errors::QuickcodeError;
use crate::server::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub session_id: String,
    pub prompt: String,
}

#[derive(Deserialize)]
pub struct AnswerBody {
    pub answer: String,
}

/// GET /question — returns pending user-input questions
pub async fn list_questions(
    State(state): State<Arc<AppState>>,
) -> Json<Vec<Question>> {
    let pending = state.questions.list().await;
    let questions = pending
        .into_iter()
        .map(|(id, session_id, prompt)| Question {
            id,
            session_id: session_id.0,
            prompt,
        })
        .collect();
    Json(questions)
}

/// POST /question/:id — submit an answer for a pending question
pub async fn answer_question(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<AnswerBody>,
) -> Result<Json<bool>, QuickcodeError> {
    let found = state.questions.respond(&id, body.answer).await;
    Ok(Json(found))
}
