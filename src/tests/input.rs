use super::*;

#[test]
fn mouse_motion_and_release_use_sgr_button_codes() {
    let mode = TermMode::SGR_MOUSE | TermMode::MOUSE_DRAG;
    let modifiers = ModifiersState::CONTROL;
    assert_eq!(
        encode_mouse(
            MouseReport::Motion(Some(MouseButton::Left)),
            4,
            7,
            modifiers,
            mode
        )
        .as_deref(),
        Some(b"\x1b[<48;5;8M".as_slice())
    );
    assert_eq!(
        encode_mouse(
            MouseReport::Release(MouseButton::Left),
            4,
            7,
            modifiers,
            mode
        )
        .as_deref(),
        Some(b"\x1b[<16;5;8m".as_slice())
    );
}

#[test]
fn extended_mouse_buttons_keep_their_sgr_codes() {
    let mode = TermMode::SGR_MOUSE | TermMode::MOUSE_REPORT_CLICK;
    assert_eq!(
        encode_mouse(
            MouseReport::Press(MouseButton::Other(1)),
            0,
            0,
            ModifiersState::empty(),
            mode
        )
        .as_deref(),
        Some(b"\x1b[<9;1;1M".as_slice())
    );
}

#[test]
fn legacy_mouse_reports_respect_coordinate_encoding_limits() {
    let modifiers = ModifiersState::empty();
    let mode = TermMode::MOUSE_REPORT_CLICK;
    let release = MouseReport::Release(MouseButton::Right);
    assert_eq!(
        encode_mouse(release, 222, 0, modifiers, mode).as_deref(),
        Some(b"\x1b[M#\xff!".as_slice())
    );
    assert_eq!(encode_mouse(release, 223, 0, modifiers, mode), None);
    assert_eq!(
        encode_mouse(release, 223, 0, modifiers, mode | TermMode::UTF8_MOUSE).as_deref(),
        Some(b"\x1b[M#\xc4\x80!".as_slice())
    );
}

#[test]
fn control_letters_map_to_c0_codes() {
    assert_eq!(ctrl_byte('a'), Some(0x01));
    assert_eq!(ctrl_byte('C'), Some(0x03));
    assert_eq!(ctrl_byte('['), Some(0x1b));
    assert_eq!(ctrl_byte('?'), Some(0x7f));
    assert_eq!(ctrl_byte('1'), None);
}

#[test]
fn modifier_parameters_are_xterm_compatible() {
    assert_eq!(modifier_param(ModifiersState::empty()), 1);
    assert_eq!(modifier_param(ModifiersState::SHIFT), 2);
    assert_eq!(modifier_param(ModifiersState::ALT), 3);
    assert_eq!(modifier_param(ModifiersState::CONTROL), 5);
    assert_eq!(
        modifier_param(ModifiersState::SHIFT | ModifiersState::ALT | ModifiersState::CONTROL),
        8
    );
}

#[test]
fn shift_enter_sends_a_linefeed() {
    assert_eq!(enter(false, false), b"\r");
    assert_eq!(enter(true, false), b"\n");
    assert_eq!(enter(true, true), b"\x1b\n");
}

#[test]
fn arrows_follow_application_cursor_mode() {
    assert_eq!(arrow(b'A', 1, false), b"\x1b[A");
    assert_eq!(arrow(b'A', 1, true), b"\x1bOA");
    assert_eq!(arrow(b'A', 5, false), b"\x1b[1;5A");
}
