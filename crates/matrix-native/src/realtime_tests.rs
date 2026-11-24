use super::realtime::*;

#[test]
fn decode_documented_and_observed_event_shapes() {
    let payload=serde_json::json!({"v":1,"kind":"sync.changed","position":"unique-123"});
    let text=serde_json::Value::String(payload.to_string());
    for event in [payload,text.clone(),serde_json::json!([text])] {
        assert_eq!(event_position(&event).as_deref(),Some("unique-123"));
    }
    assert_eq!(event_position(&serde_json::json!("invalid JSON")),None);
    assert_eq!(event_position(&serde_json::json!({"kind":"other","position":"1"})),None);
}

#[tokio::test]
async fn watch_fans_out_and_latches_racing_notifications() {
    let (tx, mut first) = tokio::sync::watch::channel(0u64);
    let mut second = tx.subscribe();
    first.borrow_and_update();
    second.borrow_and_update();
    tx.send_modify(|generation| *generation += 1);
    tokio::time::timeout(std::time::Duration::from_millis(100), first.changed()).await.unwrap().unwrap();
    tokio::time::timeout(std::time::Duration::from_millis(100), second.changed()).await.unwrap().unwrap();
    assert_eq!(*first.borrow(), 1);
    assert_eq!(*second.borrow(), 1);
}

#[test]
fn readiness_is_independent_of_notification_generation() {
    // Readiness starts false; a watch notification cannot assert subscription ACK.
    let (tx, _) = tokio::sync::watch::channel(0u64);
    tx.send_modify(|generation| *generation += 1);
    assert!(!READY.load(std::sync::atomic::Ordering::Relaxed));
}
