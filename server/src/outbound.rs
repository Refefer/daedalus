//! The send side of a device WebSocket, shared by the session, turns and the pacer.

use std::sync::Arc;

use bytes::Bytes;
use tokio::sync::mpsc;

use crate::protocol::ServerMessage;

#[derive(Debug)]
pub enum WsOut {
    Text(String),
    Binary(Bytes),
    Close,
}

#[derive(Clone)]
pub struct Outbound {
    tx: mpsc::Sender<WsOut>,
    session_id: Arc<str>,
}

impl Outbound {
    pub fn new(tx: mpsc::Sender<WsOut>, session_id: Arc<str>) -> Self {
        Self { tx, session_id }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Returns `false` once the connection is gone.
    pub async fn send(&self, msg: &ServerMessage) -> bool {
        self.tx.send(WsOut::Text(msg.to_json(&self.session_id))).await.is_ok()
    }

    pub async fn audio(&self, frame: Bytes) -> bool {
        self.tx.send(WsOut::Binary(frame)).await.is_ok()
    }

    pub async fn close(&self) {
        let _ = self.tx.send(WsOut::Close).await;
    }
}
