use std::collections::HashMap;

use tokio::sync::Mutex;

use crate::models::SessionId;

pub struct QuestionManager {
    /// Maps question id → (session_id, prompt, sender)
    pending: Mutex<HashMap<String, (SessionId, String, tokio::sync::oneshot::Sender<String>)>>,
}

impl QuestionManager {
    pub fn new() -> Self {
        QuestionManager {
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// Ask a question and wait for an answer. Returns the answer string.
    pub async fn ask(
        &self,
        session_id: SessionId,
        prompt: String,
    ) -> crate::errors::Result<String> {
        let id = ulid::Ulid::new().to_string().to_lowercase();
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();

        {
            let mut map = self.pending.lock().await;
            map.insert(id.clone(), (session_id, prompt, tx));
        }

        // Await user response. If sender side is dropped, treat as rejected.
        rx.await.map_err(|_| crate::errors::QuickcodeError::QuestionRejected)
    }

    /// Called by the API handler to answer a pending question.
    /// Returns true if a pending question with that id existed.
    pub async fn respond(&self, id: &str, answer: String) -> bool {
        let mut map = self.pending.lock().await;
        if let Some((_, _, tx)) = map.remove(id) {
            let _ = tx.send(answer);
            true
        } else {
            false
        }
    }

    /// List all pending questions as (id, session_id, prompt).
    pub async fn list(&self) -> Vec<(String, SessionId, String)> {
        let map = self.pending.lock().await;
        map.iter()
            .map(|(id, (session_id, prompt, _))| (id.clone(), session_id.clone(), prompt.clone()))
            .collect()
    }
}

impl Default for QuestionManager {
    fn default() -> Self {
        Self::new()
    }
}
