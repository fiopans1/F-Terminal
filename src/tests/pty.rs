use super::*;
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn pty_output_coalesces_wakes_and_delivers_eof_after_data() {
    let output = PtyOutput::default();
    assert_eq!(output.push(b"one"), Some(true));
    assert_eq!(output.push(b"two"), Some(false));
    assert!(!output.finish());
    assert_eq!(output.take(), Some((b"onetwo".to_vec(), true)));
}

#[test]
fn pty_output_at_capacity_unblocks_when_drained() {
    let output = Arc::new(PtyOutput::default());
    assert_eq!(output.push(&vec![0; OUTPUT_LIMIT]), Some(true));
    let (result, received) = mpsc::channel();
    let reader = Arc::clone(&output);
    let producer = std::thread::spawn(move || {
        result.send(reader.push(b"next")).unwrap();
    });

    assert!(matches!(
        received.recv_timeout(Duration::from_millis(10)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(output.take().unwrap().0.len(), OUTPUT_LIMIT);
    assert_eq!(
        received.recv_timeout(Duration::from_secs(2)),
        Ok(Some(true))
    );
    assert_eq!(output.take(), Some((b"next".to_vec(), false)));
    producer.join().unwrap();
}

#[test]
fn pty_output_at_capacity_unblocks_when_cancelled() {
    let output = Arc::new(PtyOutput::default());
    assert_eq!(output.push(&vec![0; OUTPUT_LIMIT]), Some(true));
    let (result, received) = mpsc::channel();
    let reader = Arc::clone(&output);
    let producer = std::thread::spawn(move || {
        result.send(reader.push(b"next")).unwrap();
    });

    output.stop();

    assert_eq!(received.recv_timeout(Duration::from_secs(2)), Ok(None));
    producer.join().unwrap();
}

#[test]
fn pty_input_preserves_order_and_caps_the_queue() {
    let input = PtyInput::default();
    assert!(input.push(b"one"));
    assert!(input.push(b"two"));
    assert_eq!(input.pop(), Some(b"one".to_vec()));
    assert_eq!(input.pop(), Some(b"two".to_vec()));
    assert!(input.push(&vec![0; INPUT_LIMIT]));
    assert!(!input.push(b"overflow"));

    assert_eq!(input.pop().map(|chunk| chunk.len()), Some(INPUT_LIMIT));
    input.stop();
    assert_eq!(input.pop(), None);
}

#[test]
fn pty_input_stop_discards_pending_bytes_and_wakes_waiters() {
    let input = Arc::new(PtyInput::default());
    assert!(input.push(b"pending"));
    let stopper = Arc::clone(&input);
    let waiter = std::thread::spawn(move || stopper.pop());

    input.stop();

    assert_eq!(input.pop(), None);
    assert_eq!(waiter.join().unwrap(), None);
}
