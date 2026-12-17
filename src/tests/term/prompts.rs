use super::*;
use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::term::Config;

use crate::term::GridSize;
use crate::term::program_status::ProgramStatus;

fn make_harness(
    cols: usize,
    lines: usize,
    scrollback: usize,
) -> (
    Term<VoidListener>,
    ansi::Processor,
    ProgramStatus,
    PromptTracker,
    usize,
) {
    let size = GridSize { cols, lines };
    let cfg = Config {
        scrolling_history: scrollback,
        ..Config::default()
    };
    let term = Term::new(cfg, &size, VoidListener);
    let parser = ansi::Processor::new();
    let status = ProgramStatus::default();
    let tracker = PromptTracker::new(lines);
    (term, parser, status, tracker, scrollback)
}

#[test]
fn tracks_prompts_and_extracts_last_command_output_across_scrollback_eviction() {
    let (mut term, mut parser, mut status, mut tracker, limit) = make_harness(40, 4, 8);

    // Emit 15 commands so scrollback fills up (limit=8) and evicts early prompts.
    for i in 1..=15 {
        let seq = format!(
            "\x1b]133;A\x07$ \x1b]133;B\x07cmd {i}\x1b]133;C\x07\r\nout {i} line A\r\nout {i} line B\r\n\x1b]133;D;0\x07"
        );
        feed_tracked(
            &mut term,
            &mut parser,
            &mut status,
            &mut tracker,
            limit,
            seq.as_bytes(),
        );
    }
    // Fresh prompt waiting for input at bottom.
    feed_tracked(
        &mut term,
        &mut parser,
        &mut status,
        &mut tracker,
        limit,
        b"\x1b]133;A\x07$ \x1b]133;B\x07",
    );

    // Output of command 15 must be extracted cleanly despite full scrollback eviction.
    let output = tracker.last_command_output(&term).unwrap();
    assert_eq!(output, "out 15 line A\nout 15 line B");

    // Jump backward across surviving prompts in scrollback, then forward back to bottom.
    let mut visited = Vec::new();
    while let Some(offset) = tracker.prev_prompt_offset(&term) {
        let delta = offset as i32 - term.grid().display_offset() as i32;
        term.scroll_display(Scroll::Delta(delta));
        visited.push(offset);
    }
    assert!(
        visited.len() >= 2,
        "expected multiple prompt stops, got {visited:?}"
    );
    assert!(visited.windows(2).all(|w| w[1] > w[0]));

    while let Some(offset) = tracker.next_prompt_offset(&term) {
        let delta = offset as i32 - term.grid().display_offset() as i32;
        term.scroll_display(Scroll::Delta(delta));
    }
    assert_eq!(term.grid().display_offset(), 0);
}

#[test]
fn ignores_alt_screen_and_secondary_prompts() {
    let (mut term, mut parser, mut status, mut tracker, limit) = make_harness(40, 4, 32);

    // Primary prompt + output.
    feed_tracked(
        &mut term,
        &mut parser,
        &mut status,
        &mut tracker,
        limit,
        b"\x1b]133;A;cl=m\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07alpha\r\n\x1b]133;D;0\x07",
    );
    // Secondary prompt (`k=s`) and right prompt (`k=r`) must be ignored.
    feed_tracked(
        &mut term,
        &mut parser,
        &mut status,
        &mut tracker,
        limit,
        b"\x1b]133;A;k=s\x07> \x1b]133;A;k=r\x0712:00",
    );
    assert_eq!(tracker.marks().len(), 1);

    // Alt-screen enters, emits stray marks, and leaves: primary marks stay untouched.
    feed_tracked(
        &mut term,
        &mut parser,
        &mut status,
        &mut tracker,
        limit,
        b"\x1b[?1049h\x1b]133;A\x07alt\r\n\x1b[?1049l",
    );
    assert_eq!(tracker.marks().len(), 1);
    assert_eq!(tracker.last_command_output(&term).as_deref(), Some("alpha"));
}

#[test]
fn remaps_marks_across_resize_and_reflow() {
    let (mut term, mut parser, mut status, mut tracker, limit) = make_harness(30, 5, 64);

    feed_tracked(
        &mut term,
        &mut parser,
        &mut status,
        &mut tracker,
        limit,
        b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x070123456789abcdefghij\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ",
    );
    assert_eq!(
        tracker.last_command_output(&term).as_deref(),
        Some("0123456789abcdefghij")
    );

    // Narrow to 10 columns so the output line soft-wraps into 2 physical rows.
    let snap = tracker.snapshot_for_resize(&term);
    term.resize(GridSize { cols: 10, lines: 5 });
    tracker.apply_resize_snapshot(&term, snap, 5);
    assert_eq!(
        tracker.last_command_output(&term).as_deref(),
        Some("0123456789abcdefghij")
    );

    // Widen back to 40 columns and grow height.
    let snap = tracker.snapshot_for_resize(&term);
    term.resize(GridSize {
        cols: 40,
        lines: 10,
    });
    tracker.apply_resize_snapshot(&term, snap, 10);
    assert_eq!(
        tracker.last_command_output(&term).as_deref(),
        Some("0123456789abcdefghij")
    );
}

#[test]
fn handles_clear_screen_and_ris_reset() {
    let (mut term, mut parser, mut status, mut tracker, limit) = make_harness(40, 4, 32);

    feed_tracked(
        &mut term,
        &mut parser,
        &mut status,
        &mut tracker,
        limit,
        b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n\x1b]133;C\x07hi\r\n\x1b]133;D;0\x07",
    );
    // CSI 2 J scrolls viewport into scrollback; previous output stays intact in scrollback.
    feed_tracked(
        &mut term,
        &mut parser,
        &mut status,
        &mut tracker,
        limit,
        b"\x1b[2J\x1b[H\x1b]133;A\x07$ ",
    );
    assert_eq!(tracker.last_command_output(&term).as_deref(), Some("hi"));

    // CSI 3 J clears saved scrollback, pruning old prompt marks in scrollback.
    feed_tracked(
        &mut term,
        &mut parser,
        &mut status,
        &mut tracker,
        limit,
        b"\x1b[3J",
    );
    assert_eq!(tracker.marks().len(), 1);

    // ESC c resets everything.
    feed_tracked(
        &mut term,
        &mut parser,
        &mut status,
        &mut tracker,
        limit,
        b"\x1bc",
    );
    assert!(tracker.marks().is_empty());
    assert_eq!(tracker.scrolled_lines(), 0);
}
