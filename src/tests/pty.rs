use super::*;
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
