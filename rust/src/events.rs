//! Шина событий для SSE: одно сообщение — всем открытым окнам.

use once_cell::sync::Lazy;
use serde_json::Value;
use tokio::sync::broadcast;

pub const CHANNEL_CAPACITY: usize = 256;

/// (имя события, json-полезная нагрузка)
pub type Event = (String, String);

static SENDER: Lazy<broadcast::Sender<Event>> = Lazy::new(|| broadcast::channel(CHANNEL_CAPACITY).0);

pub fn subscribe() -> broadcast::Receiver<Event> {
    SENDER.subscribe()
}

pub fn emit(name: &str, data: Value) {
    let payload = serde_json::to_string(&data).unwrap_or_else(|_| "null".to_string());
    // Ошибка отправки значит «нет ни одного открытого окна» — это нормально.
    let _ = SENDER.send((name.to_string(), payload));
}
