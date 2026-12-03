use super::*;
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn rejects_an_oversized_bracketed_paste_without_enqueuing_a_prefix() {
    use alacritty_terminal::term::TermMode;

    let input = PtyInput::default();
    let text = "x".repeat(INPUT_LIMIT - 11);
    let encoded = crate::input::encode_paste(text, TermMode::BRACKETED_PASTE);
    assert!(!input.push(&encoded));
    assert!(input.push(b"next"));
    assert_eq!(input.pop().as_deref(), Some(b"next".as_slice()));
}

#[test]
fn pty_output_coalesces_wakes_and_delivers_eof_after_data() {
    let output = PtyOutput::default();
    let mut bytes = Vec::new();
    assert_eq!(output.push(b"one"), Some(true));
    assert_eq!(output.push(b"two"), Some(false));
    assert!(!output.finish());
    assert_eq!(output.take(&mut bytes), Some(true));
    assert_eq!(bytes, b"onetwo");
}

#[test]
fn pty_output_at_capacity_unblocks_when_drained() {
    let output = Arc::new(PtyOutput::default());
    let mut bytes = Vec::new();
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
    assert_eq!(output.take(&mut bytes), Some(false));
    assert_eq!(bytes.len(), OUTPUT_LIMIT);
    assert_eq!(
        received.recv_timeout(Duration::from_secs(2)),
        Ok(Some(true))
    );
    assert_eq!(output.take(&mut bytes), Some(false));
    assert_eq!(bytes, b"next");
    producer.join().unwrap();
}

#[test]
fn pty_output_reuses_its_buffers_after_warmup() {
    let output = PtyOutput::default();
    let mut bytes = Vec::new();
    let mut payload = vec![0; READ_BYTES];
    let mut buffers = [None; 2];

    for batch in 0..64 {
        payload[0] = batch as u8;
        assert_eq!(output.push(&payload), Some(true));
        assert_eq!(output.take(&mut bytes), Some(false));
        assert_eq!(bytes, payload);
        let address = bytes.as_ptr();
        let expected = buffers[batch % 2].get_or_insert(address);
        assert_eq!(address, *expected);
    }

    assert_ne!(buffers[0], buffers[1]);
}

#[cfg(unix)]
#[test]
fn native_pty_delivers_sustained_output_in_order_before_eof() {
    const RECORDS: usize = 131_072;
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let reader = pair.master.try_clone_reader().unwrap();
    let mut command = CommandBuilder::new("/bin/sh");
    command.args([
        "-c",
        &format!("exec awk 'BEGIN {{ for (i=0;i<{RECORDS};i++) printf \"%08d,\", i }}'"),
    ]);
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);

    let output = Arc::new(PtyOutput::default());
    let reader_output = Arc::clone(&output);
    let (wake, ready) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        forward_output(reader, &reader_output, || wake.send(()).is_ok());
    });

    let result = (|| -> Result<Vec<u8>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut captured = Vec::with_capacity(RECORDS * 9);
        let mut bytes = Vec::new();
        loop {
            ready.recv_timeout(deadline.saturating_duration_since(Instant::now()))?;
            let finished = output.take(&mut bytes).context("PTY output unavailable")?;
            anyhow::ensure!(bytes.len() <= OUTPUT_LIMIT, "PTY batch exceeded the limit");
            captured.extend_from_slice(&bytes);
            if finished {
                return Ok(captured);
            }
        }
    })();

    if result.is_err() {
        output.stop();
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    worker.join().unwrap();

    let captured = result.unwrap();
    assert!(status.success());
    assert_eq!(captured.len(), RECORDS * 9);
    for (index, record) in captured.as_chunks::<9>().0.iter().enumerate() {
        assert_eq!(record, format!("{index:08},").as_bytes());
    }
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
