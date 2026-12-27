//! Chrome DevTools Protocol client over one WebSocket.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

pub struct Event {
    pub session: String,
    pub method: String,
    pub params: Value,
}

type Reply = oneshot::Sender<Result<Value>>;

struct Inner {
    tx: mpsc::UnboundedSender<Message>,
    pending: RefCell<HashMap<u64, Reply>>,
    next: Cell<u64>,
}

#[derive(Clone)]
pub struct Cdp(Rc<Inner>);

/// JavaScript strings may hold half of a surrogate pair. Chrome passes it on as an escape that is
/// not valid JSON, and without this one such character would lose the whole message.
fn mend(json: &str) -> String {
    let b = json.as_bytes();
    let unit = |i: usize| {
        let hex = b.get(i..i + 6).filter(|h| h.starts_with(b"\\u"))?;
        u16::from_str_radix(std::str::from_utf8(&hex[2..]).ok()?, 16).ok()
    };
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let n = match unit(i) {
            Some(0xd800..=0xdbff) if matches!(unit(i + 6), Some(0xdc00..=0xdfff)) => 12,
            Some(0xd800..=0xdfff) => {
                out.extend_from_slice(b"\\ufffd");
                i += 6;
                continue;
            }
            Some(_) => 6,
            None if b[i] == b'\\' => 2.min(b.len() - i),
            None => 1,
        };
        out.extend_from_slice(&b[i..i + n]);
        i += n;
    }
    String::from_utf8(out).unwrap_or_default()
}

impl Cdp {
    /// Must run inside a `LocalSet`. An event with an empty method means the connection closed.
    pub async fn connect(url: &str, events: mpsc::UnboundedSender<Event>) -> Result<Cdp> {
        // Full-page screenshots pass the default 16 MiB frame limit.
        let config = WebSocketConfig::default().max_message_size(None).max_frame_size(None);
        let (ws, _) = tokio_tungstenite::connect_async_with_config(url, Some(config), true).await?;
        let (mut sink, mut stream) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        let inner = Rc::new(Inner { tx, pending: RefCell::default(), next: Cell::new(0) });
        tokio::task::spawn_local(async move {
            while let Some(m) = rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
        });
        let weak = Rc::downgrade(&inner);
        tokio::task::spawn_local(async move {
            while let Some(Ok(m)) = stream.next().await {
                let Message::Text(t) = m else { continue };
                let parsed = serde_json::from_str::<Value>(&t).or_else(|_| serde_json::from_str(&mend(&t)));
                let Ok(mut v) = parsed else { continue };
                let Some(inner) = weak.upgrade() else { break };
                if let Some(id) = v["id"].as_u64() {
                    let Some(reply) = inner.pending.borrow_mut().remove(&id) else { continue };
                    let _ = reply.send(match v.get("error") {
                        Some(e) => Err(anyhow!("{}", e["message"].as_str().unwrap_or("Chrome refused the request"))),
                        None => Ok(v["result"].take()),
                    });
                } else {
                    let _ = events.send(Event {
                        session: v["sessionId"].as_str().unwrap_or_default().into(),
                        method: v["method"].as_str().unwrap_or_default().into(),
                        params: v["params"].take(),
                    });
                }
            }
            if let Some(inner) = weak.upgrade() {
                inner.pending.borrow_mut().clear();
            }
            let _ = events.send(Event { session: String::new(), method: String::new(), params: Value::Null });
        });
        Ok(Cdp(inner))
    }

    /// Queues a command without waiting, for replies nobody needs.
    pub fn send(&self, session: &str, method: &str, params: Value) {
        self.post(session, method, params, None);
    }

    fn post(&self, session: &str, method: &str, params: Value, reply: Option<Reply>) -> u64 {
        let id = self.0.next.get() + 1;
        self.0.next.set(id);
        if let Some(r) = reply {
            self.0.pending.borrow_mut().insert(id, r);
        }
        let mut m = json!({ "id": id, "method": method, "params": params });
        if !session.is_empty() {
            m["sessionId"] = session.into();
        }
        let _ = self.0.tx.send(Message::text(m.to_string()));
        id
    }

    pub async fn call(&self, session: &str, method: &str, params: Value) -> Result<Value> {
        self.call_for(session, method, params, 15).await
    }

    pub async fn call_for(&self, session: &str, method: &str, params: Value, secs: u64) -> Result<Value> {
        let (tx, rx) = oneshot::channel();
        let id = self.post(session, method, params, Some(tx));
        match tokio::time::timeout(Duration::from_secs(secs), rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => bail!("Chrome closed the connection"),
            Err(_) => {
                self.0.pending.borrow_mut().remove(&id);
                bail!("Chrome did not answer {method} within {secs} s")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mend;

    #[test]
    fn half_characters() {
        // (JSON as Chrome sends it, the string it should mean)
        for (json, want) in [
            (r#""a\ud83d b""#, "a\u{fffd} b"),
            (r#""a\udc4d""#, "a\u{fffd}"),
            (r#""\ud83d\ud83d\udc4d""#, "\u{fffd}\u{1f44d}"),
            (r#""\ud83d\udc4d ok""#, "\u{1f44d} ok"),
            (r#""back\\ud83d slash""#, "back\\ud83d slash"),
            (r#""caf\u00e9 日本""#, "café 日本"),
        ] {
            assert_eq!(serde_json::from_str::<String>(&mend(json)).unwrap(), want, "{json}");
        }
    }
}
