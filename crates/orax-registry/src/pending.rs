use super::{Error, Value};
use std::{
    collections::HashMap,
    future::Future,
    sync::{LazyLock, Mutex},
};
use tokio::sync::oneshot;

type Response = Result<Value, Error>;
type Waiters = Vec<oneshot::Sender<Response>>;
type Key = (String, String);
static READS: LazyLock<Mutex<HashMap<Key, Waiters>>> = LazyLock::new(Default::default);

struct Leader(Option<Key>);

impl Drop for Leader {
    fn drop(&mut self) {
        // Dropping the senders wakes followers even if the caller cancelled.
        if let Some(key) = self.0.take() {
            READS.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
        }
    }
}

pub(super) async fn read(
    origin: &str,
    path: &str,
    fetch: impl Future<Output = Response>,
) -> Response {
    let key = (origin.to_owned(), path.to_owned());
    loop {
        let follower = {
            let mut reads = READS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(waiters) = reads.get_mut(&key) {
                let (tx, rx) = oneshot::channel();
                waiters.push(tx);
                Some(rx)
            } else {
                reads.insert(key.clone(), Vec::new());
                None
            }
        };
        let Some(rx) = follower else { break };
        if let Ok(answer) = rx.await {
            return answer;
        }
    }
    let mut leader = Leader(Some(key));
    let result = fetch.await;
    let waiters = {
        let mut reads = READS.lock().unwrap_or_else(|e| e.into_inner());
        reads.remove(&leader.0.take().unwrap()).unwrap_or_default()
    };
    drop(leader);
    for tx in waiters {
        let copy = match &result {
            Ok(value) => Ok(value.clone()),
            Err(Error::Api {
                status,
                code,
                message,
            }) => Err(Error::Api {
                status: *status,
                code: code.clone(),
                message: message.clone(),
            }),
            Err(Error::TooLarge) => Err(Error::TooLarge),
            Err(Error::Decode(message)) => Err(Error::Decode(message.clone())),
            Err(Error::Http(err)) => Err(Error::Client(err.to_string())),
            Err(err) => Err(Error::Client(err.to_string())),
        };
        let _ = tx.send(copy);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_promotes_a_waiter_and_origins_are_isolated() {
        let leader = tokio::spawn(read("a", "/cancel", std::future::pending()));
        tokio::task::yield_now().await;
        let follower = tokio::spawn(read("a", "/cancel", async { Ok(Value::Bool(true)) }));
        tokio::task::yield_now().await;
        assert!(!follower.is_finished());
        assert_eq!(
            read("b", "/cancel", async { Ok(Value::Null) })
                .await
                .unwrap(),
            Value::Null
        );
        leader.abort();
        assert_eq!(follower.await.unwrap().unwrap(), Value::Bool(true));
    }
}
