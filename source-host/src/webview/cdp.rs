use std::collections::HashMap;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::{Result, WebViewError, string};

type Reply = oneshot::Sender<Result<Value>>;

enum Command {
    Send(serde_json::Map<String, Value>, Reply),
    Subscribe(String, Subscription),
}

struct Subscription {
    events: mpsc::Sender<Value>,
    target: Option<String>,
    closed: CancellationToken,
    guard: Option<crate::net_guard::NetGuard>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if self.target.is_some() {
            self.closed.cancel();
        }
    }
}

#[derive(Clone)]
pub(super) struct Cdp {
    tx: mpsc::Sender<Command>,
    timeout: Duration,
}

async fn websocket_url(endpoint: &str) -> Result<String> {
    let mut url = Url::parse(endpoint)?;
    match url.scheme() {
        "ws" | "wss" => Ok(endpoint.to_owned()),
        "http" | "https" => {
            url.set_path("/json/version");
            let version = reqwest::get(url)
                .await?
                .error_for_status()?
                .json::<Value>()
                .await?;
            string(&version, "webSocketDebuggerUrl")
        }
        _ => Err(WebViewError::Protocol(
            "Invalid CDP endpoint scheme".to_owned(),
        )),
    }
}

impl Cdp {
    pub(crate) async fn connect(endpoint: &str, timeout: Duration) -> Result<Self> {
        let url = websocket_url(endpoint).await?;
        let (mut socket, _) = connect_async(url)
            .await
            .map_err(|e| WebViewError::Protocol(e.to_string()))?;
        let (tx, mut rx) = mpsc::channel(128);
        tokio::spawn(async move {
            let mut pending = HashMap::new();
            let mut sessions = HashMap::new();
            let mut id = 0_u64;
            loop {
                tokio::select! {
                    cmd = rx.recv() => match cmd {
                        None => break,
                        Some(Command::Subscribe(session,events)) => { sessions.insert(session,events); }
                        Some(Command::Send(mut payload,reply)) => {
                            id += 1;
                            payload.insert("id".to_owned(),json!(id));
                            pending.retain(|_,sender: &mut Reply| !sender.is_closed());
                            pending.insert(id,reply);
                            let message = Message::Text(Value::Object(payload).to_string().into());
                            if !matches!(tokio::time::timeout(timeout,socket.send(message)).await, Ok(Ok(()))) { break }
                        }
                    },
                    message = socket.next() => match message {
                        Some(Ok(Message::Text(text))) => {
                            let Ok(value) = parse_message(&text) else { break };
                            route(value,&mut pending,&mut sessions);
                        }
                        Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                        _ => {}
                    },
                }
            }
        });
        Ok(Self { tx, timeout })
    }

    pub(crate) async fn closed(&self) {
        self.tx.closed().await;
    }

    pub(crate) fn disconnected(&self) -> bool {
        self.tx.is_closed()
    }

    pub(crate) async fn subscribe(
        &self,
        session: String,
        target: Option<String>,
        closed: CancellationToken,
        guard: Option<crate::net_guard::NetGuard>,
    ) -> Result<mpsc::Receiver<Value>> {
        let (tx, rx) = mpsc::channel(1024);
        self.tx
            .send(Command::Subscribe(
                session,
                Subscription {
                    events: tx,
                    target,
                    closed,
                    guard,
                },
            ))
            .await?;
        Ok(rx)
    }

    pub(crate) async fn call(
        &self,
        session: Option<&str>,
        method: &'static str,
        params: Value,
    ) -> Result<Value> {
        let mut cmd = serde_json::Map::new();
        cmd.insert("method".to_owned(), json!(method));
        cmd.insert("params".to_owned(), params);
        if let Some(session) = session {
            cmd.insert("sessionId".to_owned(), json!(session));
        }
        let (tx, rx) = oneshot::channel();
        tokio::time::timeout(self.timeout, async {
            self.tx.send(Command::Send(cmd, tx)).await?;
            rx.await?
        })
        .await
        .or(Err(WebViewError::Timeout(method)))?
    }
}

fn hex4(bytes: &[u8]) -> Option<u16> {
    let mut value = 0_u16;
    for &byte in bytes.get(..4)? {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return None,
        };
        value = (value << 4) | u16::from(digit);
    }
    Some(value)
}

fn sanitize_surrogates(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut in_string = false;
    let mut start = 0;
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        if !in_string {
            if byte == b'"' {
                in_string = true;
            }
            i += 1;
            continue;
        }
        if byte == b'"' {
            in_string = false;
            i += 1;
            continue;
        }
        if byte != b'\\' {
            i += 1;
            continue;
        }
        if i + 1 >= bytes.len() {
            break;
        }
        if bytes.get(i + 1) != Some(&b'u') {
            i += 2;
            continue;
        }
        let Some(code) = hex4(bytes.get(i + 2..).unwrap_or_default()) else {
            i += 2;
            continue;
        };
        if (0xD800..=0xDBFF).contains(&code) {
            if bytes.get(i + 6..i + 8) == Some(b"\\u")
                && hex4(bytes.get(i + 8..).unwrap_or_default())
                    .is_some_and(|low| (0xDC00..=0xDFFF).contains(&low))
            {
                i += 12;
                continue;
            }
            if out.is_empty() {
                out.reserve(text.len());
            }
            out.push_str(&text[start..i]);
            out.push_str("\\uFFFD");
            i += 6;
            start = i;
        } else if (0xDC00..=0xDFFF).contains(&code) {
            if out.is_empty() {
                out.reserve(text.len());
            }
            out.push_str(&text[start..i]);
            out.push_str("\\uFFFD");
            i += 6;
            start = i;
        } else {
            i += 6;
        }
    }
    if start == 0 {
        return None;
    }
    out.push_str(&text[start..]);
    Some(out)
}

fn parse_message(text: &str) -> std::result::Result<Value, serde_json::Error> {
    serde_json::from_str(text).or_else(|err| match sanitize_surrogates(text) {
        Some(sanitized) => serde_json::from_str(&sanitized),
        None => Err(err),
    })
}

fn route(
    mut event: Value,
    pending: &mut HashMap<u64, Reply>,
    sessions: &mut HashMap<String, Subscription>,
) {
    if let Some(id) = event.get("id").and_then(serde_json::Value::as_u64) {
        if let Some(reply) = pending.remove(&id) {
            let result = if let Some(error) = event.get("error") {
                Err(WebViewError::Protocol(error.to_string()))
            } else {
                Ok(event.get_mut("result").map_or(Value::Null, Value::take))
            };
            drop(reply.send(result));
        }
    } else if event.get("method").and_then(serde_json::Value::as_str)
        == Some("Target.detachedFromTarget")
    {
        if let Some(id) = event
            .pointer("/params/sessionId")
            .and_then(serde_json::Value::as_str)
        {
            sessions.remove(id);
        }
    } else {
        if matches!(
            event.get("method").and_then(serde_json::Value::as_str),
            Some("Target.targetDestroyed" | "Target.targetCrashed")
        ) && let Some(target) = event
            .pointer("/params/targetId")
            .and_then(serde_json::Value::as_str)
        {
            sessions.retain(|_, sub| sub.target.as_deref() != Some(target));
        }
        let id = event
            .get("sessionId")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let Some(sub) = sessions.get(&id) else { return };
        if super::events::terminal(&event, sub.guard.as_ref())
            || sub.events.try_send(event).is_err()
        {
            sub.closed.cancel();
            sessions.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_events_cancel_before_any_later_reply() {
        for event in [
            json!({"method":"Network.responseReceived","sessionId":"main","params":{"response":{"remoteIPAddress":"127.0.0.1"}}}),
            json!({"method":"Inspector.targetCrashed","sessionId":"main"}),
            json!({"method":"Target.targetDestroyed","params":{"targetId":"tab"}}),
            json!({"method":"Target.detachedFromTarget","params":{"sessionId":"main"}}),
        ] {
            let closed = CancellationToken::new();
            let (events, mut rx) = mpsc::channel(1);
            let mut sessions = HashMap::from([(
                "main".to_owned(),
                Subscription {
                    events,
                    target: Some("tab".to_owned()),
                    closed: closed.clone(),
                    guard: Some(crate::net_guard::NetGuard::default()),
                },
            )]);
            route(event, &mut HashMap::new(), &mut sessions);
            assert!(closed.is_cancelled());
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn parses_cdp_messages_with_lone_surrogates() {
        let raw = concat!(
            r#"{"method":"Fetch.requestPaused","params":{"#,
            r#""a":"\uD83D","#,
            r#""b":"\uDC00","#,
            r#""pair":"\uD83D\uDE00","#,
            r#""hhl":"\uD83D\uD83D\uDE00","#,
            r#""hh":"\uD83D\uD83E","#,
            r#""escaped":"\\uD800","#,
            r#""quote":"\"x\uD800\"","#,
            r#""utf8":"日本語\uD800é","#,
            r#""ok":"plain"}}"#,
        );
        let parsed = parse_message(raw).unwrap();
        assert_eq!(*parsed.pointer("/params/a").unwrap(), "\u{FFFD}");
        assert_eq!(*parsed.pointer("/params/b").unwrap(), "\u{FFFD}");
        assert_eq!(*parsed.pointer("/params/pair").unwrap(), "\u{1F600}");
        assert_eq!(*parsed.pointer("/params/hhl").unwrap(), "\u{FFFD}\u{1F600}");
        assert_eq!(*parsed.pointer("/params/hh").unwrap(), "\u{FFFD}\u{FFFD}");
        assert_eq!(*parsed.pointer("/params/escaped").unwrap(), r"\uD800");
        assert_eq!(*parsed.pointer("/params/quote").unwrap(), "\"x\u{FFFD}\"");
        assert_eq!(*parsed.pointer("/params/utf8").unwrap(), "日本語\u{FFFD}é");
        assert_eq!(*parsed.pointer("/params/ok").unwrap(), "plain");

        for invalid in [
            r#"{"a":"\u12"}"#,
            r#"{"a":"\uZZZZ"}"#,
            r#"{"a":"\"#,
            "{\"a\":\"\\é\"}",
            r#"{"a":"\uD800"#,
        ] {
            assert!(parse_message(invalid).is_err(), "{invalid}");
        }
        assert!(sanitize_surrogates(r#"{"a":"plain"}"#).is_none());
    }
}
