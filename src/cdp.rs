// =============================================================================
//  Title        : atb Chrome DevTools Protocol client
//  File         : src/cdp.rs
//  Description  : Sends calls to Chrome and hands out its answers and events.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.0
//  Created      : 2026-12-27
//  Updated      : 2026-12-27
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Rust 2024 edition, macOS, Google Chrome 144 or later
// =============================================================================
//! Chrome DevTools Protocol client.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};

pub struct Event {
    pub session: String,
    pub method: String,
    pub params: Value,
}

type Reply = oneshot::Sender<Result<Value>>;

struct Inner {
    tx: mpsc::UnboundedSender<String>,
    pending: RefCell<HashMap<u64, Reply>>,
    next: Cell<u64>,
}

#[derive(Clone)]
pub struct Cdp(Rc<Inner>);

impl Cdp {
    /// Speaks through the shared connection. Must run inside a `LocalSet`. An event with an empty
    /// method means the connection ended.
    pub fn over(stream: BufReader<UnixStream>, events: mpsc::UnboundedSender<Event>) -> Cdp {
        let (reader, mut writer) = tokio::io::split(stream);
        let mut lines = BufReader::new(reader).lines();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let inner = Rc::new(Inner { tx, pending: RefCell::default(), next: Cell::new(0) });
        tokio::task::spawn_local(async move {
            while let Some(m) = rx.recv().await {
                if writer.write_all((m + "\n").as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let weak = Rc::downgrade(&inner);
        tokio::task::spawn_local(async move {
            while let Ok(Some(t)) = lines.next_line().await {
                let Ok(mut v) = serde_json::from_str::<Value>(&t) else { continue };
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
        Cdp(inner)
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
        let _ = self.0.tx.send(m.to_string());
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
